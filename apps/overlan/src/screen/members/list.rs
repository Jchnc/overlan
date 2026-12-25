//! The list part: this PC's connection, the game it announces, everyone in
//! the network, and the chat under them.

use iced::widget::{column, container, responsive, row, space, text};
use iced::{Alignment, Color, Element, Length, Padding};
use overlan_ipc::{Hosting, Member, PathKind, Role, SelfInfo, Status, Transport, TransportChoice};
use overlan_ui::icon::Icon;
use overlan_ui::style::container as shapes;
use overlan_ui::theme::metrics::{SPACE_LG, SPACE_MD, SPACE_SM, SPACE_XL, SPACE_XS};
use overlan_ui::theme::{color, font};
use overlan_ui::widget::avatar::playing;
use overlan_ui::widget::button::{Size, Variant, button, icon_button};
use overlan_ui::widget::cover::{cover, icon_tile};
use overlan_ui::widget::hug::beside;
use overlan_ui::widget::input::field;
use overlan_ui::widget::kit::{Tone, chip, chip_dot};
use overlan_ui::widget::list::{Row, blank, columns, list_row, rows};
use overlan_ui::widget::menu::{anchored, right_click};
use overlan_ui::widget::ping::{meter, ping, quantity};
use overlan_ui::widget::plane::card;
use overlan_ui::widget::property::help;
use overlan_ui::widget::say;
use overlan_ui::widget::scroll::scroll;
use overlan_ui::widget::section::{empty, heading, rule};
use overlan_ui::widget::skeleton::skeleton;
use overlan_ui::widget::status::Quality;
use overlan_ui::widget::tooltip::{Position, explain_with, tip};
use overlan_ui::widget::truncate::truncate;

use super::{Msg, State, View, copy_text, hosted_address, nat_key, route_look};
use crate::action::Purpose;
use crate::app::Message;
use crate::format;
use crate::i18n::Key;
use crate::roster;
use crate::screen::{chat, play, shell, tint_of};

/// The least room the chat keeps under a long list.
const DOCK_MIN: f32 = 230.0;
/// A list narrower than this has a strip with only the values.
const TIGHT: f32 = 480.0;

/// The whole list part.
pub(super) fn pane<'a>(state: &'a State, v: View<'a>, shown: Option<u32>) -> Element<'a, Message> {
    let mine = |element: Element<'a, Msg>| element.map(Message::Members);
    let mut top = column![mine(header(state, v))];
    if let Some(card) = announced(state, v) {
        top = top.push(mine(inset(v, card, SPACE_MD)));
    }
    if v.snapshot.status == Status::Disconnected {
        return top.push(container(mine(offline(v))).center(Length::Fill)).into();
    }
    if let Some(strip) = connection(v) {
        top = top.push(mine(inset(v, strip, 0.0)));
    }
    let ground = color::PANEL;
    let rest: Element<'a, Message> = if v.docks_chat() {
        // The list takes what it needs, and the chat the rest.
        responsive(move |size| {
            column![
                container(mine(people(v, shown))).max_height((size.height - DOCK_MIN).max(0.0)),
                container(rule()).padding([0.0, SPACE_SM]),
                chat::dock(v.chat, &v.ctx, v.snapshot, ground).map(Message::Chat),
            ]
            .into()
        })
        .into()
    } else {
        container(mine(people(v, shown))).height(Length::Fill).into()
    };
    top.push(rest).into()
}

/// Lines `content` up with the title of the page.
fn inset<'a>(v: View<'_>, content: Element<'a, Msg>, below: f32) -> Element<'a, Msg> {
    container(content)
        .padding(Padding::from([0.0, v.ctx.frame.m.pad]).bottom(below))
        .into()
}

fn header<'a>(state: &State, v: View<'_>) -> Element<'a, Msg> {
    let lang = v.ctx.lang;
    let frame = &v.ctx.frame;
    let snapshot = v.snapshot;
    let connected = snapshot.status == Status::Connected;
    let note = match snapshot.status {
        Status::Disconnected => String::new(),
        Status::Connecting => lang.t(Key::StatusConnecting).to_owned(),
        _ if snapshot.members.is_empty() => lang.t(Key::MembersSummaryAlone).to_owned(),
        _ => lang.tf(
            Key::MembersSummary,
            &[
                ("online", &v.online().count().to_string()),
                ("total", &snapshot.members.len().to_string()),
            ],
        ),
    };
    let mut actions: Vec<Element<'a, Msg>> = Vec::new();
    if snapshot.hosting.is_none() && v.room.is_none_or(|room| !room.hosting) && !state.form_open {
        actions.push(explain_with(
            button(lang.t(Key::HostCta))
                .icon(Icon::Megaphone)
                .metrics(&frame.m)
                .folded(frame.list < 740.0)
                .on_press_maybe(connected.then_some(Msg::OpenForm)),
            Some(Icon::Megaphone),
            lang.t(Key::HostCta),
            lang.t(if connected {
                Key::HostCtaTip
            } else {
                Key::HostNeedsConnection
            }),
            Position::Bottom,
        ));
    }
    if v.is_owner() {
        let invite = button(lang.t(Key::InviteAction))
            .icon(Icon::UserPlus)
            .metrics(&frame.m)
            .folded(frame.list < 540.0)
            .on_press(Msg::Invite);
        actions.push(if frame.list < 540.0 {
            tip(invite, lang.t(Key::InviteAction), Position::Bottom)
        } else {
            invite.into()
        });
    }
    shell::head(frame, lang.t(Key::NavMembers), note, actions)
}

/// This device is not in the network: how to enter it.
pub(super) fn offline<'a>(v: View<'_>) -> Element<'a, Msg> {
    let lang = v.ctx.lang;
    let m = &v.ctx.frame.m;
    let connecting = v.ctx.loading(|p| *p == Purpose::Connect);
    column![
        icon_tile(Icon::Power, 44.0),
        space().height(SPACE_SM),
        say::lead(m, lang.t(Key::EmptyOfflineTitle)),
        say::quiet(m, lang.t(Key::EmptyOfflineText)),
        space().height(SPACE_SM),
        button(lang.t(Key::PowerConnect))
            .icon(Icon::Power)
            .variant(Variant::Primary)
            .metrics(m)
            .loading_maybe(connecting)
            .on_press_maybe(connecting.is_none().then_some(Msg::Connect)),
    ]
    .spacing(SPACE_XS)
    .align_x(Alignment::Center)
    .into()
}

// ----- the announced game --------------------------------------------------

/// The game this device announces, or the form to announce one.
fn announced<'a>(state: &'a State, v: View<'_>) -> Option<Element<'a, Msg>> {
    match &v.snapshot.hosting {
        // The room of a running game has the bar and the inspector.
        Some(_) if v.room.is_some_and(|room| room.hosting) => None,
        Some(hosting) => Some(hosting_card(v, hosting)),
        None if state.form_open && v.snapshot.status == Status::Connected => Some(form(state, v)),
        None => None,
    }
}

fn hosting_card<'a>(v: View<'_>, hosting: &Hosting) -> Element<'a, Msg> {
    let lang = v.ctx.lang;
    let m = &v.ctx.frame.m;
    let address = v.snapshot.me.as_ref().map(|me| match hosting.port {
        Some(port) => format!("{}:{port}", me.address),
        None => me.address.to_string(),
    });
    let mut line = row![
        icon_tile(Icon::Megaphone, 44.0),
        column![
            truncate(lang.tf(Key::HostingNow, &[("game", &hosting.game)]))
                .size(m.lead)
                .line(22.0)
                .font(font::BOLD),
            row![say::quiet(m, lang.t(Key::HostingShareShort))]
                .push(address.clone().map(|address| say::plain(m, address)))
                .spacing(6)
                .wrap(),
        ]
        .width(Length::Fill),
    ]
    .spacing(SPACE_LG)
    .align_y(Alignment::Center);
    if let Some(address) = address {
        line = line.push(tip(
            icon_button(Icon::Copy).metrics(m).on_press(Msg::Copy(address)),
            lang.t(Key::CopyAddress),
            Position::Bottom,
        ));
    }
    line = line.push(
        button(lang.t(Key::HostStop))
            .metrics(m)
            .on_press(Msg::StopHosting),
    );
    card(container(line).padding(Padding::new(SPACE_MD).right(SPACE_LG))).into()
}

/// The form that announces a game played over the network.
fn form<'a>(state: &'a State, v: View<'_>) -> Element<'a, Msg> {
    let lang = v.ctx.lang;
    let m = &v.ctx.frame.m;
    let feedback = match state.error {
        Some(key) => say::small(m, lang.t(key)).color(color::DANGER_TEXT),
        None => say::small(m, lang.t(Key::HostPortHint)),
    };
    let game = field(lang.t(Key::HostGamePlaceholder), &state.game)
        .on_input(Msg::Game)
        .on_submit(Msg::Announce)
        .width(Length::Fill);
    let port = field(lang.t(Key::HostPortPlaceholder), &state.port)
        .on_input(Msg::Port)
        .on_submit(Msg::Announce)
        .width(110);
    let cancel = button(lang.t(Key::Cancel))
        .variant(Variant::Ghost)
        .metrics(m)
        .on_press(Msg::CloseForm);
    let announce = button(lang.t(Key::HostAnnounce))
        .variant(Variant::Primary)
        .metrics(m)
        .on_press(Msg::Announce);
    let body = column![
        say::strong(m, lang.t(Key::HostCta)),
        row![game, port, cancel, announce]
            .spacing(SPACE_SM)
            .align_y(Alignment::Center),
        feedback,
    ]
    .spacing(10);
    card(container(body).padding(SPACE_LG)).into()
}

// ----- this device's connection --------------------------------------------

/// One value of the strip: its label with a help mark, and what it means.
struct Cell<'a> {
    label: Key,
    help: Key,
    value: Element<'a, Msg>,
    note: Key,
}

/// This device's connection, as a strip of values. A short window has no
/// room for it, unless it has something to say.
fn connection<'a>(v: View<'_>) -> Option<Element<'a, Msg>> {
    let lang = v.ctx.lang;
    let frame = &v.ctx.frame;
    let m = &frame.m;
    let snapshot = v.snapshot;
    let me = snapshot.me.as_ref()?;
    let connected = snapshot.status == Status::Connected;
    let chosen = snapshot
        .connection
        .is_some_and(|c| c.transport == TransportChoice::Tcp);
    let blocked = snapshot.transport == Some(Transport::Tcp) && !chosen;
    if frame.short() && connected && !blocked {
        return None;
    }
    let value = |label: &'static str, tone: Color| -> Element<'a, Msg> {
        truncate(label)
            .size(m.lead)
            .line(22.0)
            .font(font::BOLD)
            .color(tone)
            .into()
    };
    let dash = || value("\u{2014}", color::MUTED);
    // While reconnecting the last ping is stale: the server is not
    // answering, so no number is shown.
    let (server, server_note) = match snapshot.server_quality.rtt_ms.filter(|_| connected) {
        Some(ms) => (
            row![quantity(ms.to_string(), "ms", m.lead, color::TEXT)]
                .push((frame.list >= TIGHT).then(|| meter(ms, v.meter())))
                .spacing(10)
                .align_y(Alignment::Center)
                .into(),
            band(ms),
        ),
        None if connected => (value(lang.t(Key::Measuring), color::TEXT_2), Key::Measuring),
        None => (dash(), Key::StatusConnecting),
    };
    let (transport, transport_help, transport_note) = match snapshot.transport {
        Some(Transport::Udp) => (
            value(lang.t(Key::TransportUdp), color::TEXT),
            Key::TransportUdpTip,
            Key::NoteUdp,
        ),
        Some(Transport::Tcp) if chosen => (
            value(lang.t(Key::TransportTcpChosen), color::TEXT),
            Key::TransportTcpChosenTip,
            Key::NoteTcpChosen,
        ),
        Some(Transport::Tcp) => (
            value(lang.t(Key::TransportTcp), color::WARN),
            Key::TransportTcpTip,
            Key::NoteTcp,
        ),
        None => (dash(), Key::TransportUdpTip, Key::StatusConnecting),
    };
    let strict = snapshot.nat_strict == Some(true);
    let router = value(
        lang.t(nat_key(snapshot.nat_strict)),
        if strict { color::WARN } else { color::TEXT },
    );
    let cells = [
        Cell {
            label: Key::ServerLabel,
            help: Key::QualityTip,
            value: server,
            note: server_note,
        },
        Cell {
            label: Key::StatTransport,
            help: transport_help,
            value: transport,
            note: transport_note,
        },
        Cell {
            label: Key::YourRouter,
            help: Key::RouterHelp,
            value: router,
            note: router_note(snapshot.nat_strict),
        },
        Cell {
            label: Key::PropAddress,
            help: Key::PropAddressHelp,
            value: address(v, me),
            note: Key::NoteAddress,
        },
    ];
    Some(strip(v, cells))
}

/// Lays the cells of the strip side by side, with lines between them.
fn strip<'a>(v: View<'_>, cells: [Cell<'a>; 4]) -> Element<'a, Msg> {
    let frame = &v.ctx.frame;
    let notes = frame.list >= 960.0;
    // The address must show whole at any width.
    let (widths, padding): ([u16; 4], [f32; 2]) = match frame.list {
        width if width < TIGHT => ([86, 90, 90, 138], [10.0, 8.0]),
        width if width < 740.0 => ([108, 120, 100, 132], [10.0, 12.0]),
        _ => ([125, 100, 100, 125], [12.0, 16.0]),
    };
    let mut line = row![].align_y(Alignment::Center);
    for (index, (cell, width)) in cells.into_iter().zip(widths).enumerate() {
        if index > 0 {
            line = line.push(
                container(space())
                    .width(1)
                    .height(40)
                    .style(|_theme| shapes::filled(color::white(0.07), 0.0)),
            );
        }
        let mut texts = column![
            help(v.ctx.lang.t(cell.label), v.ctx.lang.t(cell.help)),
            container(cell.value)
                .height(24)
                .align_y(Alignment::Center)
                .width(Length::Fill),
        ]
        .spacing(1);
        if notes {
            texts = texts.push(say::small(&frame.m, v.ctx.lang.t(cell.note)));
        }
        line = line.push(
            container(texts)
                .padding(padding)
                .width(Length::FillPortion(width))
                .clip(true),
        );
    }
    card(line).into()
}

fn address<'a>(v: View<'_>, me: &SelfInfo) -> Element<'a, Msg> {
    let address = me.address.to_string();
    row![
        truncate(address.clone())
            .size(v.ctx.frame.m.lead)
            .line(22.0)
            .font(font::BOLD)
            .width(Length::Fill),
        tip(
            icon_button(Icon::Copy)
                .size(Size::Small)
                .on_press(Msg::Copy(address)),
            v.ctx.lang.t(Key::CopyAddress),
            Position::Bottom,
        ),
    ]
    .align_y(Alignment::Center)
    .into()
}

/// What a ping means for playing.
pub(super) const fn band(ms: u32) -> Key {
    match Quality::from_ping_ms(ms) {
        Quality::Good => Key::BandGood,
        Quality::Mid => Key::BandMid,
        Quality::Bad => Key::BandBad,
    }
}

/// What a kind of router means for the routes.
pub(super) const fn router_note(strict: Option<bool>) -> Key {
    match strict {
        Some(true) => Key::NoteRouterStrict,
        Some(false) => Key::NoteRouterNormal,
        None => Key::NatChecking,
    }
}

// ----- everyone ------------------------------------------------------------

/// The columns that fit the list, and their widths.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Columns {
    name: Length,
    activity: Option<Length>,
    ping: f32,
    route: f32,
    address: Option<f32>,
    /// Free room at the end for the quick actions.
    actions: Option<f32>,
    spacing: f32,
}

impl Columns {
    /// The columns for a list `width` wide whose longest name has `longest`
    /// characters.
    fn new(width: f32, longest: usize) -> Self {
        if width < 540.0 {
            Self {
                name: Length::Fill,
                activity: None,
                ping: 92.0,
                route: 78.0,
                address: None,
                actions: None,
                spacing: SPACE_MD,
            }
        } else if width < 740.0 {
            // Short names leave more room to what people play.
            #[allow(clippy::cast_precision_loss)]
            let name = 44.0 + longest.min(60) as f32 * 8.0;
            Self {
                name: Length::Fixed(name.clamp(88.0, (width * 0.32).max(88.0))),
                activity: Some(Length::Fill),
                ping: 96.0,
                route: 78.0,
                address: None,
                actions: None,
                spacing: SPACE_MD,
            }
        } else if width < 960.0 {
            Self {
                name: Length::FillPortion(100),
                activity: Some(Length::FillPortion(135)),
                ping: 104.0,
                route: 84.0,
                address: Some(92.0),
                actions: None,
                spacing: SPACE_LG,
            }
        } else {
            Self {
                name: Length::FillPortion(100),
                activity: Some(Length::FillPortion(140)),
                ping: 124.0,
                route: 92.0,
                address: Some(96.0),
                actions: Some(104.0),
                spacing: SPACE_XL,
            }
        }
    }
}

/// The table of people: online first.
fn people<'a>(v: View<'a>, shown: Option<u32>) -> Element<'a, Msg> {
    let lang = v.ctx.lang;
    let frame = &v.ctx.frame;
    let m = &frame.m;
    let snapshot = v.snapshot;
    let side = m.pad - SPACE_MD;
    // Right under the head there is no need for more room.
    let above = if connection(v).is_some() { m.gap } else { 0.0 };
    let place = |content: Element<'a, Msg>| {
        container(content)
            .width(Length::Fill)
            .padding(Padding::from([0.0, side]).top(above).bottom(SPACE_MD))
    };
    let title = container(heading(m, lang.t(Key::MembersTitle), None, None))
        .padding(Padding::from([0.0, SPACE_MD]).bottom(SPACE_XS));
    if snapshot.members.is_empty() {
        let body: Element<'a, Msg> = if snapshot.status == Status::Connecting {
            column((0..4).map(|_| waiting_row(v))).into()
        } else {
            container(card(empty(
                m,
                Icon::Users,
                lang.t(Key::EmptyAloneTitle),
                lang.t(Key::EmptyAloneText),
                None,
            )))
            .padding([SPACE_SM, SPACE_MD])
            .into()
        };
        return place(column![title, body].into()).into();
    }

    let people = roster::sorted(&snapshot.members);
    let longest = people.iter().map(|p| p.name.chars().count()).max().unwrap_or(0);
    let cols = Columns::new(frame.list, longest);
    let start = |key: Key, width: Length| (lang.t(key).to_owned(), width, Alignment::Start);
    let mut names = vec![start(Key::ColumnName, cols.name)];
    names.extend(cols.activity.map(|width| start(Key::ColumnActivity, width)));
    names.push((
        lang.t(Key::ColumnPing).to_owned(),
        cols.ping.into(),
        Alignment::End,
    ));
    names.push(start(Key::ColumnRoute, cols.route.into()));
    names.extend(cols.address.map(|width| start(Key::PropAddress, width.into())));
    names.extend(
        cols.actions
            .map(|width| (String::new(), width.into(), Alignment::Start)),
    );
    let list = people
        .into_iter()
        .map(|member| person(v, cols, member, shown == Some(member.node_id)))
        .collect();
    let table = column![title, columns(m, cols.spacing, names), rows(list)];
    scroll(place(table.into())).id(shell::PAGE).into()
}

fn waiting_row<'a>(v: View<'_>) -> Element<'a, Msg> {
    let t = v.ctx.seconds;
    container(
        row![
            skeleton(32, 32, t),
            skeleton(140, 12, t),
            space::horizontal(),
            skeleton(80, 12, t)
        ]
        .spacing(SPACE_MD)
        .align_y(Alignment::Center),
    )
    .padding([0.0, SPACE_MD])
    .height(v.ctx.frame.m.row)
    .align_y(Alignment::Center)
    .into()
}

/// One person: face and name, what they do, ping, route, address.
fn person<'a>(v: View<'a>, cols: Columns, member: &'a Member, chosen: bool) -> Row<'a, Msg> {
    let lang = v.ctx.lang;
    let m = &v.ctx.frame.m;
    let node = member.node_id;
    let name = row![
        playing(&member.name, 32.0, member.online, v.plays(member).is_some()),
        truncate(member.name.clone())
            .size(m.body)
            .font(font::SEMIBOLD)
            .color(if member.online { color::TEXT } else { color::MUTED })
            .width(Length::Fill),
    ]
    .spacing(SPACE_MD)
    .align_y(Alignment::Center);

    let ping_cell: Element<'a, Msg> = match (member.online, member.quality.rtt_ms) {
        (true, Some(ms)) => ping(m, ms, v.meter()),
        (true, None) => truncate(lang.t(Key::Measuring))
            .size(m.small)
            .color(color::TEXT_2)
            .into(),
        _ => blank(0),
    };
    let route: Element<'a, Msg> = match member.path.filter(|_| member.online) {
        Some(kind) => {
            let (icon, key) = route_look(kind);
            let tone = if kind == PathKind::Shortcut {
                color::ACCENT_TEXT
            } else {
                color::MUTED
            };
            row![
                icon.glyph(16.0, tone),
                truncate(lang.t(key))
                    .size(m.body)
                    .color(color::TEXT_SOFT)
                    .width(Length::Fill)
            ]
            .spacing(SPACE_SM)
            .align_y(Alignment::Center)
            .into()
        }
        None => blank(0),
    };
    let mut line = row![container(name).width(cols.name)]
        .spacing(cols.spacing)
        .align_y(Alignment::Center);
    if let Some(width) = cols.activity {
        line = line.push(container(activity(v, member)).width(width));
    }
    line = line
        .push(container(ping_cell).align_right(cols.ping))
        .push(container(route).width(cols.route));
    if let Some(width) = cols.address {
        line = line.push(
            truncate(member.address.to_string())
                .size(m.body)
                .color(if member.online {
                    color::TEXT_SOFT
                } else {
                    color::MUTED
                })
                .width(width),
        );
    }
    line = line.push(cols.actions.map(blank));
    // The whole width of the row opens the menu, not only its cells.
    let cells = right_click(
        container(line)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::Center),
        move |at| Msg::Menu(at, node),
    );
    let press = if v.ctx.frame.narrow {
        Msg::Open(node)
    } else {
        Msg::Select(node)
    };
    list_row(cells)
        .height(m.row)
        .selected(chosen)
        .actions(quick_actions(v, member))
        .room_for_actions(cols.actions.is_some())
        .on_press(press)
}

/// What the person is doing: the game they play, or since when they are
/// away. While this device is still connecting nobody's state is known.
fn activity<'a>(v: View<'a>, member: &'a Member) -> Element<'a, Msg> {
    let lang = v.ctx.lang;
    let m = &v.ctx.frame.m;
    let quiet = |content: String| -> Element<'a, Msg> {
        truncate(content)
            .size(m.body)
            .color(color::TEXT_2)
            .width(Length::Fill)
            .into()
    };
    if !member.online {
        return quiet(if v.snapshot.status == Status::Connecting {
            lang.t(Key::StatusConnecting).to_owned()
        } else {
            let ago = format::ago(lang, format::unix_now(), member.last_seen);
            lang.tf(Key::LastSeen, &[("ago", &ago)])
        });
    }
    let Some(title) = v.plays(member) else {
        return blank(0);
    };
    let mark: Element<'a, Msg> = match v.library.art_of(title) {
        Some(art) => cover(Some(art), 36.0, 28.0),
        None => container(Icon::Gamepad.glyph(16.0, color::MUTED))
            .center_x(36)
            .into(),
    };
    let name = truncate(title.to_owned()).size(m.body).color(color::TEXT_SOFT);
    let name: Element<'a, Msg> = if play::has_room(member) {
        let open = if v.ctx.frame.list < 740.0 {
            tip(chip_dot(Tone::Success), lang.t(Key::RoomOpen), Position::Top)
        } else {
            chip(m, Tone::Success, lang.t(Key::RoomOpen), true)
        };
        beside(name, open, SPACE_SM)
    } else {
        name.into()
    };
    row![mark, name]
        .spacing(SPACE_SM)
        .align_y(Alignment::Center)
        .into()
}

/// The buttons a row shows under the pointer.
fn quick_actions<'a>(v: View<'_>, member: &Member) -> Element<'a, Msg> {
    let lang = v.ctx.lang;
    let node = member.node_id;
    let small = |icon: Icon, message: Msg| icon_button(icon).size(Size::Small).on_press(message);
    let mut buttons = row![].spacing(2).align_y(Alignment::Center);
    // Where the actions have their own column there is no room for a word:
    // the inspector and the menu offer to join.
    if play::has_room(member) && v.ctx.frame.list < 960.0 {
        buttons = buttons.push(
            button(lang.t(Key::PlayJoin))
                .size(Size::Small)
                .on_press(Msg::Join(std::net::IpAddr::V4(member.address))),
        );
    }
    if member.online {
        buttons = buttons.push(tip(
            small(Icon::AtSign, Msg::Mention(member.name.clone())),
            lang.t(Key::MenuMention),
            Position::Top,
        ));
    }
    buttons
        .push(tip(
            small(Icon::Copy, Msg::Copy(copy_text(member))),
            lang.t(Key::CopyAddress),
            Position::Top,
        ))
        .push(tip(
            anchored(small(Icon::More, Msg::Noop), move |at| Msg::Menu(at, node)),
            lang.t(Key::MenuMore),
            Position::Top,
        ))
        .into()
}

/// The role of someone in the network.
pub(super) const fn role_key(role: Role) -> Key {
    match role {
        Role::Owner => Key::RoleOwner,
        Role::Member => Key::RoleMember,
    }
}

/// A person's game on a card: its cover, whose it is and how to enter.
pub(super) fn game_card<'a>(v: View<'a>, member: &'a Member) -> Option<Element<'a, Msg>> {
    let lang = v.ctx.lang;
    let m = &v.ctx.frame.m;
    let title = v.plays(member)?;
    let connected = v.snapshot.status == Status::Connected;
    let with_me = v.in_my_room(member);
    let open = with_me || play::has_room(member);
    let owner = if with_me {
        v.snapshot.me.as_ref().map_or("", |me| me.name.as_str())
    } else {
        &member.name
    };
    let quiet = |content: String| say::quiet(m, content).wrapping(text::Wrapping::None);
    let mut about = row![].spacing(SPACE_MD).align_y(Alignment::Center);
    if open {
        about = about
            .push(quiet(lang.tf(Key::PlayRoomBy, &[("name", owner)])))
            .push(
                row![
                    overlan_ui::widget::kit::dot_of(color::SUCCESS),
                    quiet(lang.t(Key::RoomOpen).to_owned()).color(color::SUCCESS)
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );
        if let Some(game) = v.library.game_titled(title) {
            let (icon, mode, _) = play::mode_look(game.runs_on());
            let players = lang.tf(Key::PlayersUpToLong, &[("n", &game.max_players().to_string())]);
            about = about
                .push(
                    row![icon.glyph(16.0, color::TEXT_2), quiet(lang.t(mode).to_owned())]
                        .spacing(6)
                        .align_y(Alignment::Center),
                )
                .push(quiet(players));
        }
    } else {
        about = about
            .push(quiet(lang.t(Key::HostingShareShort).to_owned()))
            .push(quiet(hosted_address(member)).color(color::TEXT_SOFT));
    }
    let action = if with_me {
        button(lang.t(Key::RoomView)).on_press(Msg::Room)
    } else if open {
        button(lang.t(Key::PlayJoin))
            .icon(Icon::Play)
            .variant(Variant::Primary)
            .on_press_maybe(connected.then_some(Msg::Join(std::net::IpAddr::V4(member.address))))
    } else {
        button(lang.t(Key::CopyAddress))
            .icon(Icon::Copy)
            .on_press(Msg::Copy(copy_text(member)))
    };
    let (width, height) = if v.library.art_of(title).is_some() {
        (124.0, 88.0)
    } else {
        (64.0, 64.0)
    };
    let texts = column![
        say::lead(m, lang.tf(Key::PlayingNow, &[("game", title)])).wrapping(text::Wrapping::WordOrGlyph),
        about.wrap().vertical_spacing(2),
    ]
    .spacing(2)
    .width(Length::Fill);
    let line = row![
        cover(v.library.art_of(title), width, height),
        texts,
        action.metrics(m)
    ]
    .spacing(SPACE_LG)
    .align_y(Alignment::Center);
    let card = card(container(line).padding(Padding::new(SPACE_MD).right(SPACE_LG)));
    Some(card.tint(tint_of(v.library, title)).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_leave_in_order_as_the_list_narrows() {
        let of = |width| Columns::new(width, 5);
        assert!(of(1200.0).actions.is_some() && of(1200.0).address.is_some());
        assert!(of(860.0).actions.is_none() && of(860.0).address.is_some());
        assert!(of(560.0).address.is_none() && of(560.0).activity.is_some());
        assert!(of(430.0).activity.is_none());
    }

    #[test]
    fn long_names_get_more_room_but_never_all_of_it() {
        assert_eq!(Columns::new(560.0, 4).name, Length::Fixed(88.0));
        assert_eq!(Columns::new(560.0, 60).name, Length::Fixed(560.0 * 0.32));
    }

    #[test]
    fn a_ping_is_told_in_words() {
        assert_eq!(band(69), Key::BandGood);
        assert_eq!(band(70), Key::BandMid);
        assert_eq!(band(150), Key::BandBad);
    }
}
