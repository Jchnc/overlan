//! Settings: the sections, the settings of the open one, and an inspector
//! that explains the chosen setting.
//!
//! Every option says in one line what it does; options that are only
//! about diagnosing problems live under "Help and diagnostics". This module
//! has the state and the frame; each section draws itself in a module of its
//! own.

mod about;
mod connection;
mod consoles;
mod games;
mod general;
mod parts;
mod profile;
mod support;
mod updates;

use iced::widget::{button, column, container, row};
use iced::{Alignment, Element, Length, Padding, Pixels};
use overlan_ipc::{
    AdminCommand, ConnectionPrefs, PathChoice, RequestKind, Snapshot, TransportChoice, UpdateChannel,
};
use overlan_ui::icon::Icon;
use overlan_ui::style::{button as button_style, light};
use overlan_ui::theme::metrics::{INSET, RADIUS, SPACE_LG, SPACE_MD, SPACE_SM, SPACE_XL, TEXT_SMALL};
use overlan_ui::theme::{color, font};
use overlan_ui::widget::hug::hug;
use overlan_ui::widget::say;
use overlan_ui::widget::scroll::scroll;
use overlan_ui::widget::section::rule;

use super::shell::{Frame, PAGE, Subject, head, inspector, panel, split};
use super::{Ctx, chat, network, play};
use crate::action::{Action, Dialog, Purpose, Tab};
use crate::app::{MAX_PROBLEM_CHARS, Message};
use crate::i18n::{Key, Lang};
use crate::play::catalog::Console;
use crate::play::settings::{Filter, PlaySettings, Quality};
use crate::prefs::Prefs;
use crate::screen::play::Request;
use crate::validate;

/// The version of this application.
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// The least height of the chat under the settings.
const CHAT_UNDER_LIST: f32 = 300.0;
/// The least height of the chat under the inspector.
const CHAT_UNDER_DETAIL: f32 = 220.0;

/// A page of the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub(crate) enum Page {
    #[default]
    Profile,
    Network,
    General,
    Games,
    Consoles,
    Updates,
    Diagnostics,
    About,
}

impl Page {
    const fn icon(self) -> Icon {
        match self {
            Self::Profile => Icon::User,
            Self::Network => Icon::Globe,
            Self::General => Icon::Sliders,
            Self::Games => Icon::Gamepad,
            Self::Consoles => Icon::Cpu,
            Self::Updates => Icon::Download,
            Self::Diagnostics => Icon::Stethoscope,
            Self::About => Icon::Info,
        }
    }

    const fn key(self) -> Key {
        match self {
            Self::Profile => Key::SettingsProfile,
            Self::Network => Key::SettingsNetwork,
            Self::General => Key::SettingsGeneral,
            Self::Games => Key::SettingsGames,
            Self::Consoles => Key::SettingsComponents,
            Self::Updates => Key::UpdatesSection,
            Self::Diagnostics => Key::SettingsTroubleshooting,
            Self::About => Key::AboutSection,
        }
    }

    /// What the page is about.
    const fn text(self) -> Key {
        match self {
            Self::Profile => Key::SettingsProfileText,
            Self::Network => Key::SettingsNetworkText,
            Self::General => Key::SettingsGeneralText,
            Self::Games => Key::SettingsGamesText,
            Self::Consoles => Key::SettingsComponentsText,
            Self::Updates => Key::UpdatesPageText,
            Self::Diagnostics => Key::DiagnosticsPageText,
            Self::About => Key::AboutText,
        }
    }

    /// The setting the inspector explains until another one is chosen.
    const fn first(self) -> Item {
        match self {
            Self::Profile => Item::Name,
            Self::Network => Item::Path,
            Self::General => Item::Language,
            Self::Games => Item::Folder,
            Self::Consoles => Item::Console(Console::Nes),
            Self::Updates => Item::Status,
            Self::Diagnostics => Item::Report,
            Self::About => Item::App,
        }
    }

    /// Its list needs the whole height: the chat goes under the inspector.
    const fn long(self) -> bool {
        matches!(self, Self::Games | Self::About)
    }
}

/// A setting, or something else with a line of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Item {
    Name,
    Address,
    Role,
    NetworkName,
    Repair,
    Transport,
    Path,
    Leave,
    Language,
    Folder,
    Covers,
    Volume,
    Mute,
    Quality,
    ShowPlayers,
    /// The picture filter of a console, or of a shared screen.
    Filter(Option<Console>),
    Console(Console),
    Version,
    Channel,
    Status,
    Notes,
    /// The report to copy.
    Report,
    Diagnostics,
    Debug,
    Problem,
    App,
    Service,
    /// A project Overlan is built on, by its place in the list.
    Credit(usize),
}

/// The open page, and the display and network names being edited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct State {
    page: Page,
    /// The setting in the inspector; the first of the page until one is
    /// chosen.
    chosen: Option<Item>,
    /// Where only one part fits, the inspector is the one that shows.
    detail: bool,
    name: String,
    network: String,
    /// The game settings changed and must be saved.
    play_changed: bool,
    /// The connection choices just asked for, shown at once while the
    /// service applies them (the service's answer wins afterwards).
    asked: Option<ConnectionPrefs>,
    /// What the member wrote about a problem, not yet sent.
    problem: String,
}

#[derive(Debug, Clone)]
pub(crate) enum Msg {
    Open(Page),
    /// Show a setting in the inspector.
    Choose(Item),
    /// Back from the inspector to the list, where only one of them fits.
    Back,
    Copy(String),
    /// Open the page of a game, by its place in the library.
    ShowGame(usize),
    Name(String),
    SaveName,
    Network(String),
    SaveNetwork,
    Language(Lang),
    Repair,
    Leave,
    CheckUpdates,
    Channel(UpdateChannel),
    InstallUpdate(RequestKind),
    CopyReport,
    ChooseFolder,
    Component(Console, bool),
    PickBios(Console),
    SetUpSwitch,
    Covers(bool),
    Diagnostics(bool),
    Debug(bool),
    SaveDebug,
    ProblemText(String),
    SendProblem,
    Volume(f32),
    Muted(bool),
    Quality(Quality),
    Filter(Option<Console>, Filter),
    ShowPlayers(bool),
    Transport(TransportChoice),
    Path(PathChoice),
    Noop,
}

impl State {
    /// Resets the drafts to the current values.
    pub(crate) fn sync(&mut self, snapshot: Option<&Snapshot>) {
        own_name(snapshot).unwrap_or_default().clone_into(&mut self.name);
        network_name(snapshot)
            .unwrap_or_default()
            .clone_into(&mut self.network);
    }

    /// Opens `page` the next time the settings are shown.
    pub(crate) fn open(&mut self, page: Page) {
        self.page = page;
        self.chosen = None;
        self.detail = false;
    }

    /// The open page.
    pub(crate) fn page(&self) -> Page {
        self.page
    }

    /// The setting in the inspector.
    pub(crate) fn item(&self) -> Item {
        self.chosen.unwrap_or(self.page.first())
    }

    /// Leaves the inspector for the list, where only one of them fits.
    pub(crate) fn close_detail(&mut self) {
        self.detail = false;
    }

    /// Whether the game settings changed since the last call.
    pub(crate) fn take_play_changed(&mut self) -> bool {
        std::mem::take(&mut self.play_changed)
    }

    /// The name to save, when it is valid and different from `current`.
    fn pending_name(&self, current: Option<&str>) -> Option<String> {
        let name = validate::display_name(&self.name).ok()?;
        (Some(name.as_str()) != current).then_some(name)
    }

    /// The network name to save, when it is valid and different.
    fn pending_network(&self, current: Option<&str>) -> Option<String> {
        let name = validate::network_name(&self.network).ok()?;
        (Some(name.as_str()) != current).then_some(name)
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn update(
        &mut self,
        msg: Msg,
        snapshot: Option<&Snapshot>,
        game: &mut PlaySettings,
    ) -> Option<Action> {
        match msg {
            Msg::Open(page) => {
                self.open(page);
                Some(Action::Navigate(Tab::Settings))
            }
            Msg::Choose(item) => {
                self.chosen = Some(item);
                self.detail = true;
                None
            }
            Msg::Back => {
                self.close_detail();
                None
            }
            Msg::Copy(text) => Some(Action::Copy(text)),
            Msg::ShowGame(index) => Some(Action::ShowGame(index)),
            Msg::Name(name) => {
                self.name = validate::limit(&name, validate::MAX_NAME_CHARS);
                None
            }
            Msg::SaveName => self
                .pending_name(own_name(snapshot))
                .map(|name| Action::Send(RequestKind::SetName { name }, Purpose::SetName)),
            Msg::Network(name) => {
                self.network = validate::limit_network_name(&name);
                None
            }
            Msg::SaveNetwork => self.pending_network(network_name(snapshot)).map(|name| {
                Action::Send(
                    RequestKind::Admin {
                        request: AdminCommand::RenameNetwork { name },
                    },
                    Purpose::RenameNetwork,
                )
            }),
            Msg::Language(lang) => Some(Action::SetLanguage(lang)),
            Msg::Repair => Some(Action::Send(RequestKind::RepairNetwork, Purpose::Repair)),
            Msg::Leave => Some(Action::Ask(Dialog::LeaveNetwork)),
            Msg::CheckUpdates => Some(Action::Send(RequestKind::CheckForUpdates, Purpose::CheckUpdate)),
            Msg::Channel(channel) => snapshot
                .and_then(|s| s.update_channel)
                .filter(|current| *current != channel)
                .map(|_| {
                    Action::Send(
                        RequestKind::SetUpdateChannel { channel },
                        Purpose::SetUpdateChannel,
                    )
                }),
            Msg::InstallUpdate(request) => snapshot
                .and_then(Snapshot::install_request)
                .filter(|current| *current == request)
                .map(|current| Action::Send(current, Purpose::ApplyUpdate)),
            Msg::CopyReport => snapshot.map(|s| Action::Copy(crate::report::build(s, APP_VERSION))),
            Msg::ChooseFolder => Some(Action::Play(vec![Request::PickFolder])),
            Msg::Component(console, true) => Some(Action::Play(vec![Request::Install(console)])),
            Msg::Component(console, false) => Some(Action::Play(vec![Request::Remove(console)])),
            Msg::PickBios(console) => Some(Action::Play(vec![Request::PickBios(console)])),
            Msg::SetUpSwitch => Some(Action::Play(vec![Request::SetUpSwitch])),
            Msg::Covers(on) => Some(Action::SetCovers(on)),
            Msg::Diagnostics(on) => Some(Action::SetDiagnostics(on)),
            Msg::Debug(on) => Some(Action::SetDebug(on)),
            Msg::SaveDebug => {
                Some(Action::SaveDebug(snapshot.map_or_else(String::new, |s| {
                    crate::report::build(s, APP_VERSION)
                })))
            }
            Msg::ProblemText(text) => {
                self.problem = text.chars().take(MAX_PROBLEM_CHARS).collect();
                None
            }
            Msg::SendProblem => {
                let description = std::mem::take(&mut self.problem);
                (!description.trim().is_empty()).then_some(Action::ReportProblem(description))
            }
            Msg::Volume(volume) => {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let volume = (volume.clamp(0.0, 1.0) * 100.0).round() as u8;
                if game.volume != volume {
                    game.volume = volume;
                    self.play_changed = true;
                }
                None
            }
            Msg::Muted(on) => {
                game.muted = on;
                self.play_changed = true;
                None
            }
            Msg::Quality(quality) => {
                game.quality = quality;
                self.play_changed = true;
                None
            }
            Msg::Filter(console, filter) => {
                game.set_filter(console, filter);
                self.play_changed = true;
                None
            }
            Msg::ShowPlayers(on) => {
                game.show_players = on;
                self.play_changed = true;
                None
            }
            Msg::Transport(transport) => self.change_connection(snapshot, |c| c.transport = transport),
            Msg::Path(path) => self.change_connection(snapshot, |c| c.path = path),
            Msg::Noop => None,
        }
    }
}

impl State {
    /// Sends the connection choices with `change` applied, when it changes
    /// anything.
    fn change_connection(
        &mut self,
        snapshot: Option<&Snapshot>,
        change: impl FnOnce(&mut ConnectionPrefs),
    ) -> Option<Action> {
        let current = snapshot?.connection?;
        let mut connection = current;
        change(&mut connection);
        if connection == current {
            return None;
        }
        self.asked = Some(connection);
        Some(Action::Send(
            RequestKind::SetConnection { connection },
            Purpose::SetConnection,
        ))
    }
}

/// The page: the sections, the settings of the open one, and the inspector
/// about the chosen setting.
pub(crate) fn view<'a>(
    state: &'a State,
    ctx: &Ctx<'_>,
    snapshot: &'a Snapshot,
    play: &'a play::State,
    game: &'a PlaySettings,
    prefs: &'a Prefs,
    chat: &'a chat::State,
) -> Element<'a, Message> {
    let page = &parts::Page {
        state,
        ctx,
        snapshot,
        play,
        game,
        prefs,
    };
    let frame = &ctx.frame;
    let settings: Element<'a, Msg> =
        container(row![nav(page), scroll(section_view(page)).id(PAGE)].spacing(page.nav_gap()))
            .padding(Padding::ZERO.left(frame.m.pad - SPACE_SM))
            .into();
    let settings = settings.map(Message::Settings);
    let dock = |ground| chat::dock(chat, ctx, snapshot, ground).map(Message::Chat);
    let list: Element<'a, Message> = if frame.very_tall() && !state.page.long() {
        let under = column![container(rule()).padding([0.0, SPACE_SM]), dock(color::PANEL)];
        hug(settings, under, 0.0, CHAT_UNDER_LIST)
    } else {
        settings
    };
    let list = column![
        head(
            frame,
            ctx.lang.t(Key::NavSettings),
            ctx.lang.t(Key::SettingsLead).to_owned(),
            Vec::new(),
        ),
        list,
    ];
    let detail = detail_view(page).map(Message::Settings);
    let detail = if frame.tall() && state.page.long() {
        hug(detail, panel(dock(color::PANEL_LOW)), INSET, CHAT_UNDER_DETAIL)
    } else {
        detail
    };
    split(frame, list, Some(detail), state.detail)
}

/// Whether the page shows the chat: under a short section, or under the
/// inspector of a long one. As [`view`] puts it.
pub(crate) fn docks_chat(state: &State, frame: &Frame) -> bool {
    if state.page.long() {
        frame.tall() && (!frame.narrow || state.detail)
    } else {
        frame.very_tall() && !(frame.narrow && state.detail)
    }
}

/// The open section: its title and its groups.
fn section_view<'a>(page: &parts::Page<'a, '_>) -> Element<'a, Msg> {
    let m = page.m();
    let open = page.state.page;
    let groups = match open {
        Page::Profile => profile::groups(page),
        Page::Network => connection::groups(page),
        Page::General => general::groups(page),
        Page::Games => games::groups(page),
        Page::Consoles => consoles::groups(page),
        Page::Updates => updates::groups(page),
        Page::Diagnostics => support::groups(page),
        Page::About => about::groups(page),
    };
    container(
        column![
            parts::heading(page, open.key(), Some(open.text())),
            column(groups).spacing(SPACE_XL),
        ]
        .spacing(SPACE_MD),
    )
    .padding(Padding::ZERO.top(2.0).right(m.pad).bottom(m.pad))
    .width(Length::Fill)
    .into()
}

/// The inspector: the chosen setting, then what surrounds it.
fn detail_view<'a>(page: &parts::Page<'a, '_>) -> Element<'a, Msg> {
    let (state, ctx, snapshot) = (page.state, page.ctx, page.snapshot);
    let item = state.item();
    let detail = match state.page {
        Page::Profile => profile::detail(page, item),
        Page::Network => Some(connection::detail(page, item)),
        Page::General => Some(general::detail(page)),
        Page::Games => Some(games::detail(page, item)),
        Page::Consoles => Some(consoles::detail(
            page,
            if let Item::Console(console) = item {
                console
            } else {
                Console::Nes
            },
        )),
        Page::Updates => Some(updates::detail(page, item)),
        Page::Diagnostics => Some(support::detail(page, item)),
        Page::About => Some(about::detail(page, item)),
    };
    // Without an identity there is nothing to say about the profile.
    let detail = detail
        .unwrap_or_else(|| parts::Detail::new(Icon::User, ctx.lang.t(state.page.key()), "", Vec::new()));

    let mut body = column(detail.body).spacing(ctx.frame.m.gap);
    let large = ctx.frame.large();
    let map = || network::ways(ctx, snapshot, Key::InUseWithEach);
    match state.page {
        Page::Consoles => {}
        Page::Games => {
            if large && item != Item::Covers {
                body = body.push(games::covers_section(page));
            }
        }
        Page::About => {
            if large {
                body = body.push(about::versions(page));
            }
        }
        Page::Network => {
            body = body.push(network::your_connection(ctx, snapshot));
            if item != Item::Path {
                body = body.push(map());
            }
            if large {
                body = body.push(network::good_to_know(ctx));
            }
        }
        Page::Profile | Page::General | Page::Updates | Page::Diagnostics => {
            if large {
                body = body
                    .push(network::your_connection(ctx, snapshot))
                    .push(map())
                    .push(network::good_to_know(ctx));
            }
        }
    }
    let back = ctx
        .frame
        .narrow
        .then(|| (ctx.lang.t(Key::NavSettings).to_owned(), Msg::Back));
    inspector(
        &ctx.frame,
        Subject {
            mark: Some(detail.mark),
            title: detail.title,
            line: vec![(detail.line, color::TEXT_2)],
            actions: Vec::new(),
            back,
        },
        body,
    )
}

/// The list of sections, in groups.
fn nav<'a>(page: &parts::Page<'a, '_>) -> Element<'a, Msg> {
    let m = page.m();
    let lang = page.lang();
    let current = page.state.page;
    let height = m.control;
    let label = |key: Key, top: f32| {
        container(
            iced::widget::text(lang.t(key))
                .size(TEXT_SMALL)
                .line_height(Pixels(16.0))
                .color(color::MUTED),
        )
        .padding(Padding::from([0.0, SPACE_SM]).top(top).bottom(6.0))
    };
    let item = |target: Page| {
        let selected = current == target;
        let (tone, icon_tone, weight) = if selected {
            (color::TEXT, color::TEXT, font::SEMIBOLD)
        } else {
            (color::TEXT_SOFT, color::MUTED, font::BODY)
        };
        button(
            row![
                target.icon().glyph(16.0, icon_tone),
                // Long names take a second line instead of being cut.
                say::plain(m, lang.t(target.key()))
                    .font(weight)
                    .color(tone)
                    .width(Length::Fill),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([(height - 20.0) / 2.0, SPACE_SM])
        .on_press(Msg::Open(target))
        .style(move |_theme, status| {
            let mut style = button_style::row(selected, RADIUS, status);
            if selected {
                let look = light::chosen(RADIUS);
                style.background = Some(light::lit(look.top, look.bottom, color::white(0.13), 1.0, height));
            }
            style
        })
    };
    let list = column![
        label(Key::SettingsGroupAccount, 4.0),
        item(Page::Profile),
        item(Page::Network),
        label(Key::SettingsGroupApp, SPACE_LG),
        item(Page::General),
        item(Page::Games),
        item(Page::Consoles),
        item(Page::Updates),
        label(Key::SettingsGroupSupport, SPACE_LG),
        item(Page::Diagnostics),
        item(Page::About),
    ]
    .spacing(2)
    .padding(Padding::ZERO.bottom(m.pad));
    // It hangs a little out to the left, so its names line up with the title.
    container(scroll(list)).width(page.nav_width() + SPACE_SM).into()
}

fn own_name(snapshot: Option<&Snapshot>) -> Option<&str> {
    snapshot.and_then(|s| s.me.as_ref()).map(|me| me.name.as_str())
}

fn network_name(snapshot: Option<&Snapshot>) -> Option<&str> {
    snapshot.and_then(|s| s.network_name.as_deref())
}

#[cfg(test)]
mod tests {
    use overlan_ipc::{Quality as LinkQuality, Role, SelfInfo, Status, Transport};
    use overlan_ui::theme::color;

    use super::connection::transport_now;
    use super::*;

    fn snapshot(name: &str, network: &str, role: Role) -> Snapshot {
        Snapshot {
            service_version: "0.1.0".into(),
            status: Status::Connected,
            network_name: Some(network.into()),
            me: Some(SelfInfo {
                node_id: 1,
                name: name.into(),
                address: std::net::Ipv4Addr::new(10, 88, 0, 2),
                role,
            }),
            transport: None,
            reports: false,
            server_quality: LinkQuality::default(),
            server_address: None,
            public_address: None,
            nat_strict: None,
            members: Vec::new(),
            hosting: None,
            chat: Vec::new(),
            problem: None,
            update: None,
            update_channel: None,
            connection: Some(overlan_ipc::ConnectionPrefs::default()),
            udp_retry_in_secs: None,
        }
    }

    #[test]
    fn channel_selection_requires_support_and_installs_name_the_offer() {
        let mut current = snapshot("Ana", "Friday", Role::Member);
        let mut state = State::default();
        let mut game = PlaySettings::default();
        let channel = UpdateChannel::Nightly;
        let select = Msg::Channel(channel);
        assert_eq!(state.update(select.clone(), Some(&current), &mut game), None);
        current.update_channel = Some(UpdateChannel::Stable);
        assert_eq!(
            state.update(select.clone(), Some(&current), &mut game),
            Some(Action::Send(
                RequestKind::SetUpdateChannel { channel },
                Purpose::SetUpdateChannel
            ))
        );
        current.update_channel = Some(channel);
        assert_eq!(state.update(select, Some(&current), &mut game), None);
        assert_eq!(current.install_request(), None);
        current.update = Some(overlan_ipc::UpdateInfo {
            ready: true,
            version: "1.2.3".into(),
            notes: String::new(),
        });
        assert_eq!(
            current.install_request(),
            Some(RequestKind::ApplyRelease {
                channel,
                version: "1.2.3".into()
            })
        );
        current.update_channel = Some(UpdateChannel::Stable);
        assert_eq!(
            current.install_request(),
            Some(RequestKind::ApplyRelease {
                channel: UpdateChannel::Stable,
                version: "1.2.3".into()
            })
        );
        current.update_channel = None;
        assert_eq!(current.install_request(), Some(RequestKind::ApplyUpdate));
        assert_eq!(
            state.update(
                Msg::InstallUpdate(RequestKind::ApplyRelease {
                    channel,
                    version: "1.2.3".into()
                }),
                Some(&current),
                &mut game
            ),
            None
        );
    }

    #[test]
    fn connection_choices_are_sent_only_when_they_change() {
        let mut current = snapshot("Ana", "Friday", Role::Member);
        let mut game = PlaySettings::default();
        let mut state = State::default();
        assert_eq!(
            state.update(Msg::Transport(TransportChoice::Tcp), Some(&current), &mut game),
            Some(Action::Send(
                RequestKind::SetConnection {
                    connection: ConnectionPrefs {
                        transport: TransportChoice::Tcp,
                        path: PathChoice::Auto,
                    }
                },
                Purpose::SetConnection
            ))
        );
        assert_eq!(
            state.update(Msg::Path(PathChoice::Auto), Some(&current), &mut game),
            None
        );
        // A service too old for the choices gets nothing.
        current.connection = None;
        assert_eq!(
            state.update(Msg::Path(PathChoice::Relay), Some(&current), &mut game),
            None
        );
    }

    #[test]
    fn the_live_transport_line_follows_the_engine() {
        let mut current = snapshot("Ana", "Friday", Role::Member);
        let auto = ConnectionPrefs::default();
        current.transport = Some(Transport::Tcp);
        current.udp_retry_in_secs = Some(40);
        let (line, tone) = transport_now(Lang::Es, &current, auto);
        assert_eq!(
            line,
            "Ahora: TCP. Tu red parece bloquear UDP; se vuelve a probar UDP en 40 s."
        );
        assert_eq!(tone, color::WARN);
        let tcp = ConnectionPrefs {
            transport: TransportChoice::Tcp,
            ..auto
        };
        assert_eq!(
            transport_now(Lang::En, &current, tcp).0,
            "Now: TCP, as you chose."
        );
        current.transport = Some(Transport::Udp);
        assert_eq!(transport_now(Lang::En, &current, auto).0, "Now: UDP.");
        current.status = Status::Connecting;
        assert_eq!(transport_now(Lang::En, &current, auto).0, "Now: not connected.");
    }

    #[test]
    fn renaming_the_network_requires_a_valid_changed_name() {
        let current = snapshot("Ana", "Friday", Role::Owner);
        let mut game = PlaySettings::default();
        let mut state = State::default();
        state.sync(Some(&current));
        assert_eq!(state.update(Msg::SaveNetwork, Some(&current), &mut game), None);

        state.update(Msg::Network(" Saturday LAN ".into()), Some(&current), &mut game);
        assert_eq!(
            state.update(Msg::SaveNetwork, Some(&current), &mut game),
            Some(Action::Send(
                RequestKind::Admin {
                    request: AdminCommand::RenameNetwork {
                        name: "Saturday LAN".into()
                    }
                },
                Purpose::RenameNetwork
            ))
        );
    }

    #[test]
    fn saving_requires_a_valid_changed_name() {
        let current = snapshot("Ana", "Friday", Role::Member);
        let current = Some(&current);
        let mut game = PlaySettings::default();
        let mut state = State::default();
        state.sync(current);
        assert_eq!(state.update(Msg::SaveName, current, &mut game), None);
        state.update(Msg::Name("Ana Maria".into()), current, &mut game);
        assert_eq!(
            state.update(Msg::SaveName, current, &mut game),
            Some(Action::Send(
                RequestKind::SetName {
                    name: "Ana Maria".into()
                },
                Purpose::SetName
            ))
        );
    }

    #[test]
    fn game_settings_change_and_ask_to_be_saved() {
        let mut game = PlaySettings::default();
        let mut state = State::default();
        state.update(Msg::Volume(0.426), None, &mut game);
        assert_eq!(game.volume, 43);
        assert!(state.take_play_changed());
        assert!(!state.take_play_changed());
        state.update(Msg::Quality(Quality::Low), None, &mut game);
        assert_eq!(game.quality, Quality::Low);
        assert!(state.take_play_changed());
    }

    #[test]
    fn opening_a_page_goes_to_the_settings() {
        let mut game = PlaySettings::default();
        let mut state = State::default();
        assert_eq!(
            state.update(Msg::Open(Page::Network), None, &mut game),
            Some(Action::Navigate(Tab::Settings))
        );
        assert_eq!(state.page, Page::Network);
    }

    #[test]
    fn a_chosen_setting_opens_the_inspector_until_another_page_is_opened() {
        let mut game = PlaySettings::default();
        let mut state = State::default();
        state.open(Page::Games);
        assert_eq!(state.item(), Item::Folder, "the first of the page");
        assert_eq!(state.update(Msg::Choose(Item::Volume), None, &mut game), None);
        assert!(state.detail && state.item() == Item::Volume);
        state.update(Msg::Back, None, &mut game);
        assert!(!state.detail && state.item() == Item::Volume);
        state.update(Msg::Open(Page::About), None, &mut game);
        assert_eq!(state.item(), Item::App);
    }

    #[test]
    fn leaving_asks_for_confirmation() {
        let mut game = PlaySettings::default();
        let mut state = State::default();
        assert_eq!(
            state.update(Msg::Leave, None, &mut game),
            Some(Action::Ask(Dialog::LeaveNetwork))
        );
    }

    #[test]
    fn a_network_name_that_can_be_typed_can_be_saved() {
        let mut state = State::default();
        let mut game = PlaySettings::default();
        for (typed, kept) in [
            ("\u{1F3AE}".repeat(9), "\u{1F3AE}".repeat(8)),
            ("x".repeat(40), "x".repeat(32)),
            // The last letter would end at byte 33.
            (format!("{}\u{f1}", "x".repeat(31)), "x".repeat(31)),
        ] {
            state.update(Msg::Network(typed), None, &mut game);
            assert_eq!(validate::network_name(&state.network), Ok(kept));
        }
    }
}
