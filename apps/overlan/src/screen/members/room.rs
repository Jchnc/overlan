//! The inspector about the room this device hosts: the game, the seats and
//! who else could join.

use iced::widget::{column, container, row};
use iced::{Alignment, Element, Length};
use overlan_ui::icon::Icon;
use overlan_ui::theme::metrics::{SPACE_LG, SPACE_MD, SPACE_SM, SPACE_XL, SPACE_XM};
use overlan_ui::theme::{color, font};
use overlan_ui::widget::avatar::{Presence, avatar, playing};
use overlan_ui::widget::button::button;
use overlan_ui::widget::cover::cover;
use overlan_ui::widget::ping::quantity;
use overlan_ui::widget::plane::{card, vacant};
use overlan_ui::widget::property::{Fact, fact, facts};
use overlan_ui::widget::route::route_mark;
use overlan_ui::widget::say;
use overlan_ui::widget::section::{divider, heading, section};
use overlan_ui::widget::tooltip::{Position, tip};
use overlan_ui::widget::truncate::truncate;

use super::{Msg, State, View};
use crate::i18n::Key;
use crate::screen::play;
use crate::screen::shell::{self, Room, Subject, player_name, wrapped};

/// Height of a seat.
const SEAT: f32 = 64.0;

/// The inspector about `room`.
pub(super) fn inspector<'a>(state: &State, v: View<'a>, room: Room<'a>) -> Element<'a, Msg> {
    let lang = v.ctx.lang;
    let frame = &v.ctx.frame;
    let m = &frame.m;
    let address = v.snapshot.me.as_ref().map(|me| me.address.to_string());
    let mut line = vec![
        (lang.t(Key::RoomOpen).to_owned(), color::SUCCESS),
        (lang.t(Key::RoomYours).to_owned(), color::TEXT_2),
    ];
    if !room.players.is_empty() {
        line.push((room.count(lang), color::TEXT_2));
    }
    let copy = address.clone().map(|address| {
        tip(
            button(lang.t(Key::CopyAddress))
                .icon(Icon::Copy)
                .metrics(m)
                .folded(frame.folds_inspector())
                .on_press(Msg::Copy(address)),
            lang.t(Key::CopyAddress),
            Position::Bottom,
        )
    });
    let subject = Subject {
        mark: None,
        title: room.title.to_owned(),
        line,
        actions: copy.into_iter().collect(),
        back: (frame.narrow && state.open).then(|| (lang.t(Key::NavMembers).to_owned(), Msg::Back)),
    };
    let body = column![game(v, room, address), seats(v, room)]
        .push(others(v))
        .push(ways(v))
        .spacing(m.gap);
    shell::inspector(frame, subject, body)
}

/// The game: its cover, and what friends need to know.
fn game<'a>(v: View<'a>, room: Room<'a>, address: Option<String>) -> Element<'a, Msg> {
    let lang = v.ctx.lang;
    let m = &v.ctx.frame.m;
    let wide = v.ctx.frame.inspector >= 700.0;
    let mut list = vec![Fact {
        label: say::quiet(m, lang.t(Key::PropStatus)).into(),
        value: say::strong(m, lang.t(Key::RoomOpen)).color(color::SUCCESS).into(),
        note: String::new(),
    }];
    if let Some(game) = v.library.game_titled(room.title) {
        let (_, mode, _) = play::mode_look(game.runs_on());
        list.push(fact(m, lang.t(Key::PropConsole), game.console.name(), ""));
        list.push(fact(m, lang.t(Key::PropOnline), lang.t(mode), ""));
    }
    if let Some(address) = address {
        list.push(fact(m, lang.t(Key::HostingShareShort), address, ""));
    }
    let side = match (room.art, wide) {
        (None, _) => 96.0,
        (Some(_), false) => 148.0,
        (Some(_), true) => 220.0,
    };
    let (padding, spacing) = if wide {
        (SPACE_XM, SPACE_XL)
    } else {
        (SPACE_LG, SPACE_LG)
    };
    card(
        container(
            row![cover(room.art, side, side), facts(m, list, 1, 0.0)]
                .spacing(spacing)
                .align_y(Alignment::Center),
        )
        .padding(padding),
    )
    .tint(room.tint)
    .into()
}

/// Everyone in the room, then the free seats.
fn seats<'a>(v: View<'a>, room: Room<'a>) -> Element<'a, Msg> {
    let lang = v.ctx.lang;
    let m = &v.ctx.frame.m;
    let me = v.snapshot.me.as_ref().map_or("", |me| me.name.as_str());
    let mut cells: Vec<Element<'a, Msg>> = Vec::new();
    for player in room.players {
        let name = player_name(lang, player);
        let host = player.player == 1;
        let how = lang.t(match (host, player.screen) {
            (true, _) => Key::PlayerHost,
            (false, true) => Key::PlayerScreen,
            (false, false) => Key::PlayerOwnCopy,
        });
        let ping = v
            .online()
            .find(|member| member.name == name)
            .and_then(|member| member.quality.rtt_ms);
        let end: Option<Element<'a, Msg>> = if host && name == me {
            Some(say::quiet(m, lang.t(Key::ThisDevice)).into())
        } else {
            ping.map(|ms| quantity(ms.to_string(), "ms", m.body, color::TEXT))
        };
        let texts = column![
            truncate(name.clone()).size(m.body).font(font::SEMIBOLD),
            truncate(how).size(m.small).line(18.0).color(color::TEXT_2),
        ]
        .width(Length::Fill);
        cells.push(
            card(seat(
                row![playing(&name, 36.0, Presence::Plain, true), texts].push(end),
            ))
            .into(),
        );
    }
    for number in room.players.len() + 1..=room.seats.map_or(0, usize::from) {
        let ring = vacant(container(Icon::User.glyph(16.0, color::MUTED)).center(36)).radius(18.0);
        let label = lang.tf(Key::PlayerNumber, &[("n", &number.to_string())]);
        cells.push(vacant(seat(row![ring, say::plain(m, label).color(color::MUTED)])).into());
    }
    let columns = if v.ctx.frame.inspector >= 820.0 { 4 } else { 2 };
    let mut grid = column![].spacing(SPACE_SM);
    let mut cells = cells.into_iter().peekable();
    while cells.peek().is_some() {
        let mut line: Vec<Element<'a, Msg>> = cells.by_ref().take(columns).collect();
        line.resize_with(columns, || iced::widget::space().width(Length::Fill).into());
        grid = grid.push(row(line).spacing(SPACE_SM));
    }
    let count = if room.players.is_empty() {
        lang.t(Key::RoomOpening).to_owned()
    } else {
        room.count(lang)
    };
    column![heading(m, lang.t(Key::RoomPlayers), Some(count), None), grid]
        .spacing(SPACE_MD)
        .into()
}

fn seat(content: iced::widget::Row<'_, Msg>) -> iced::widget::Container<'_, Msg> {
    container(content.spacing(SPACE_MD).align_y(Alignment::Center))
        .padding([0.0, 14.0])
        .height(SEAT)
        .width(Length::Fill)
        .align_y(Alignment::Center)
}

/// Who is online and not in the game, to call them.
fn others(v: View<'_>) -> Option<Element<'_, Msg>> {
    let lang = v.ctx.lang;
    let m = &v.ctx.frame.m;
    let mut list = column![];
    let mut any = false;
    for member in crate::roster::sorted(&v.snapshot.members) {
        if !member.online || v.in_my_room(member) {
            continue;
        }
        if std::mem::replace(&mut any, true) {
            list = list.push(divider());
        }
        let ping = member
            .quality
            .rtt_ms
            .map(|ms| quantity(ms.to_string(), "ms", m.body, color::TEXT_SOFT));
        list = list.push(
            container(
                row![
                    avatar(&member.name, 32.0, true),
                    truncate(member.name.clone())
                        .size(m.body)
                        .font(font::SEMIBOLD)
                        .width(Length::Fill),
                ]
                .push(ping)
                .push(
                    button(lang.t(Key::Mention))
                        .icon(Icon::AtSign)
                        .metrics(m)
                        .on_press(Msg::Mention(member.name.clone())),
                )
                .spacing(SPACE_MD)
                .align_y(Alignment::Center),
            )
            .padding(iced::Padding::from([0.0, SPACE_LG]).right(SPACE_MD))
            .height(52)
            .align_y(Alignment::Center),
        );
    }
    any.then(|| section(m, lang.t(Key::RoomOthers), card(list)))
}

/// How a friend can play: with their own copy, or watching this screen.
fn ways<'a>(v: View<'_>) -> Element<'a, Msg> {
    let lang = v.ctx.lang;
    let m = &v.ctx.frame.m;
    let way = |icon: Icon, name: Key, what: Key| {
        container(
            row![
                route_mark(icon, false),
                column![say::strong(m, lang.t(name)), wrapped(say::quiet(m, lang.t(what)))]
                    .width(Length::Fill),
            ]
            .spacing(14)
            .align_y(Alignment::Center),
        )
        .padding([SPACE_MD, SPACE_LG])
    };
    section(
        m,
        lang.t(Key::GameHowToPlay),
        card(column![
            way(Icon::Network, Key::PlayerOwnCopy, Key::WayOwnCopyText),
            divider(),
            way(Icon::Monitor, Key::PlayerScreen, Key::WayScreenText),
        ]),
    )
}
