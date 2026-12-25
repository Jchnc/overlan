//! Where the games are and how they play.

use iced::widget::{column, container, row};
use iced::{Alignment, Element, Length};
use overlan_ipc::Snapshot;
use overlan_ui::icon::Icon;
use overlan_ui::style::container as shapes;
use overlan_ui::theme::metrics::{Metrics, RADIUS, SPACE_LG, SPACE_MD, SPACE_SM};
use overlan_ui::theme::{color, font};
use overlan_ui::widget::cover::cover;
use overlan_ui::widget::field::{select, selectable, slider};
use overlan_ui::widget::plane::card;
use overlan_ui::widget::radio::{Choice, radios};
use overlan_ui::widget::rich::rich_card;
use overlan_ui::widget::say;
use overlan_ui::widget::section::{empty, section};
use overlan_ui::widget::shot::{Look, shot};
use overlan_ui::widget::toggle::toggle;
use overlan_ui::widget::truncate::truncate;

use super::parts::{Detail, Line, Page, group};
use super::{Item, Msg};
use crate::i18n::Key;
use crate::play::catalog::Console;
use crate::play::settings::{Filter, Quality};
use crate::screen::play::game_readiness;

/// Side of the covers in the inspector.
const COVER: f32 = 72.0;
/// The tallest picture of a screen.
const SCREEN: f32 = 420.0;
/// How many other players the example of the panel lists.
const PANEL_PLAYERS: usize = 3;

/// A labelled value, for a drop-down.
#[derive(Debug, Clone, PartialEq)]
struct Named<T> {
    value: T,
    label: String,
}

impl<T> std::fmt::Display for Named<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

pub(super) fn groups<'a>(page: &Page<'a, '_>) -> Vec<Element<'a, Msg>> {
    let (lang, m, game) = (page.lang(), page.m(), page.game);
    let folder = Line::new(Item::Folder, lang.t(Key::GamesFolder));
    let folder = match &page.prefs.games_dir {
        Some(dir) => folder.detail(
            selectable(&dir.display().to_string(), m.small, false, Msg::Noop)
                .width(Length::Fill)
                .style(|theme, status| iced::widget::text_input::Style {
                    value: color::TEXT_2,
                    ..overlan_ui::style::input::plain(theme, status)
                }),
        ),
        None => folder.note(m, lang.t(Key::GamesFolderNone)),
    };
    let qualities = Quality::ALL.map(|value| Named {
        value,
        label: lang.t(quality_key(value)).to_owned(),
    });
    let current = qualities.iter().find(|q| q.value == game.quality).cloned();
    let quality = select(qualities.to_vec(), current, |choice: Named<Quality>| {
        Msg::Quality(choice.value)
    });
    let filters = Console::ALL
        .into_iter()
        .filter(|console| !console.is_switch())
        .map(|console| {
            Line::new(Item::Filter(Some(console)), console.name())
                .control(filter_select(page, Some(console)))
                .slim()
        })
        .chain([Line::new(Item::Filter(None), lang.t(Key::FilterViewer))
            .note(m, lang.t(Key::FilterViewerText))
            .control(filter_select(page, None))
            .keep()])
        .collect();
    vec![
        group(
            page,
            Some(Key::NavLibrary),
            None,
            vec![
                folder.control(change_folder(page)),
                Line::new(Item::Covers, lang.t(Key::CoversTitle))
                    .note(m, lang.t(Key::CoversText))
                    .control(toggle(page.prefs.covers, Msg::Covers))
                    .keep(),
            ],
        ),
        group(
            page,
            Some(Key::SettingsInGame),
            None,
            vec![
                Line::new(Item::Volume, lang.t(Key::VolumeTitle))
                    .note(m, lang.t(Key::VolumeText))
                    .control(volume(page)),
                Line::new(Item::Mute, lang.t(Key::MuteTitle))
                    .note(m, lang.t(Key::MuteText))
                    .control(toggle(game.muted, Msg::Muted))
                    .keep(),
                Line::new(Item::Quality, lang.t(Key::QualityTitle))
                    .note(m, lang.t(Key::QualityText))
                    .control(quality)
                    .keep(),
                Line::new(Item::ShowPlayers, lang.t(Key::ShowPlayersTitle))
                    .note(m, lang.t(Key::ShowPlayersText))
                    .control(toggle(game.show_players, Msg::ShowPlayers))
                    .keep(),
            ],
        ),
        group(page, Some(Key::FilterTitle), None, filters),
    ]
}

fn change_folder(page: &Page<'_, '_>) -> overlan_ui::widget::button::Button<Msg> {
    page.button(Key::PlayChangeFolder)
        .icon(Icon::Folder)
        .on_press(Msg::ChooseFolder)
}

fn volume<'a>(page: &Page<'a, '_>) -> Element<'a, Msg> {
    row![
        Icon::Signal.glyph(16.0, color::MUTED),
        slider(0.0..=1.0, f32::from(page.game.volume) / 100.0, Msg::Volume),
        say::plain(page.m(), page.game.volume.to_string())
            .width(28)
            .align_x(Alignment::End),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .into()
}

/// The filters `console` offers (`None`: a shared screen's viewer, which
/// cannot know the console).
fn filters_of(console: Option<Console>) -> &'static [Filter] {
    console.map_or(
        &[Filter::Original, Filter::Smooth, Filter::Crt][..],
        Filter::choices,
    )
}

fn filter_select<'a>(page: &Page<'a, '_>, console: Option<Console>) -> Element<'a, Msg> {
    let choices: Vec<Named<Filter>> = filters_of(console)
        .iter()
        .map(|&value| Named {
            value,
            label: page.lang().t(filter_key(value)).to_owned(),
        })
        .collect();
    let used = page.game.filter(console);
    let current = choices.iter().find(|choice| choice.value == used).cloned();
    select(choices, current, move |choice: Named<Filter>| {
        Msg::Filter(console, choice.value)
    })
}

const fn filter_key(filter: Filter) -> Key {
    match filter {
        Filter::Original => Key::FilterOriginal,
        Filter::Smooth => Key::FilterSmooth,
        Filter::Crt => Key::FilterCrt,
        Filter::Lcd => Key::FilterLcd,
    }
}

const fn quality_key(quality: Quality) -> Key {
    match quality {
        Quality::Auto => Key::QualityAuto,
        Quality::High => Key::QualityHigh,
        Quality::Medium => Key::QualityMedium,
        Quality::Low => Key::QualityLow,
    }
}

pub(super) fn detail<'a>(page: &Page<'a, '_>, item: Item) -> Detail<'a> {
    let (lang, m, game) = (page.lang(), page.m(), page.game);
    match item {
        Item::Covers => Detail::new(
            Icon::Library,
            lang.t(Key::CoversTitle),
            "libretro-thumbnails",
            covers(page),
        ),
        Item::Volume => Detail::new(
            Icon::Signal,
            lang.t(Key::VolumeTitle),
            if game.muted {
                lang.t(Key::MuteTitle).to_owned()
            } else {
                game.volume.to_string()
            },
            vec![
                card(
                    container(
                        column![volume(page), say::quiet(m, lang.t(Key::VolumeText))].spacing(SPACE_MD),
                    )
                    .padding(SPACE_LG)
                    .width(Length::Fill),
                )
                .into(),
            ],
        ),
        Item::Mute => {
            let line = row![
                say::strong(m, lang.t(Key::MuteTitle)).width(Length::Fill),
                toggle(game.muted, Msg::Muted),
            ]
            .align_y(Alignment::Center);
            Detail::new(
                Icon::Signal,
                lang.t(Key::MuteTitle),
                lang.t(Key::MuteText),
                vec![card(container(line).padding(SPACE_LG)).into()],
            )
        }
        Item::Quality => {
            let choices = Quality::ALL.map(|value| Choice {
                label: lang.t(quality_key(value)).to_owned(),
                note: String::new(),
                value,
            });
            Detail::new(
                Icon::Monitor,
                lang.t(Key::QualityTitle),
                lang.t(quality_key(game.quality)),
                vec![
                    radios(m, choices, &game.quality, Msg::Quality),
                    rich_card(m, lang.t(Key::QualityText)),
                ],
            )
        }
        Item::ShowPlayers => {
            let panel = game.show_players.then(|| players_panel(page));
            let body = match picture(page, None, Look::Smooth, panel) {
                Some(picture) => picture,
                None => rich_card(m, lang.t(Key::ShowPlayersText)),
            };
            Detail::new(
                Icon::Users,
                lang.t(Key::ShowPlayersTitle),
                lang.t(Key::ShowPlayersText),
                vec![body],
            )
        }
        Item::Filter(console) => {
            let mut body = vec![filter_choice(page, console)];
            body.push(rich_card(m, lang.t(Key::FilterViewerText)));
            Detail::new(
                Icon::Monitor,
                console.map_or(lang.t(Key::FilterViewer), Console::name),
                lang.t(filter_key(game.filter(console))),
                body,
            )
        }
        _ => folder_detail(page),
    }
}

fn folder_detail<'a>(page: &Page<'a, '_>) -> Detail<'a> {
    let lang = page.lang();
    let games = &page.play.games;
    let ready = games
        .iter()
        .filter(|game| game_readiness(page.play, game).1 == Key::StatusReady)
        .count();
    let summary = lang.tf(
        Key::LibrarySummary,
        &[("n", &games.len().to_string()), ("ready", &ready.to_string())],
    );
    let folder = page.prefs.games_dir.as_ref().map_or_else(
        || lang.t(Key::GamesFolderNone).to_owned(),
        |dir| dir.display().to_string(),
    );
    Detail::new(
        Icon::Folder,
        lang.t(Key::GamesFolder),
        folder,
        vec![
            card(empty(
                page.m(),
                Icon::Folder,
                summary,
                lang.t(Key::EmptyDropText),
                Some(change_folder(page).view()),
            ))
            .into(),
        ],
    )
}

/// The covers in the library, and where they come from.
fn covers<'a>(page: &Page<'a, '_>) -> Vec<Element<'a, Msg>> {
    let wall: Vec<Element<'a, Msg>> = page
        .play
        .games
        .iter()
        .filter_map(|game| page.play.covers.get(&game.path))
        .filter(|_| page.prefs.covers)
        .map(|found| cover(Some(&found.art), COVER, COVER))
        .collect();
    let mut blocks = Vec::new();
    if !wall.is_empty() {
        let wall = row(wall).spacing(SPACE_MD).align_y(Alignment::End).wrap();
        blocks.push(card(container(wall).padding(SPACE_LG).width(Length::Fill)).into());
    }
    blocks.push(rich_card(page.m(), page.lang().t(Key::CoversText)));
    blocks
}

/// The covers, under another setting of the games.
pub(super) fn covers_section<'a>(page: &Page<'a, '_>) -> Element<'a, Msg> {
    section(
        page.m(),
        page.lang().t(Key::CoversTitle),
        column(covers(page)).spacing(SPACE_SM),
    )
}

const fn look_of(filter: Filter) -> Look {
    match filter {
        Filter::Original => Look::Raw,
        Filter::Smooth => Look::Smooth,
        Filter::Crt => Look::Scanlines,
        Filter::Lcd => Look::Grid,
    }
}

/// A picture of a game of `console` on a screen. There is none while the
/// library has no cover.
fn picture<'a>(
    page: &Page<'a, '_>,
    console: Option<Console>,
    look: Look,
    over: Option<Element<'a, Msg>>,
) -> Option<Element<'a, Msg>> {
    let art = page.art(console).or_else(|| page.art(None))?;
    let width = page.ctx.frame.inspector - (page.m().pad - 2.0) * 2.0;
    Some(shot(art, look, (width * 9.0 / 16.0).min(SCREEN), over))
}

/// The filters of `console` to choose from, under a picture with the one in
/// use.
pub(super) fn filter_choice<'a>(page: &Page<'a, '_>, console: Option<Console>) -> Element<'a, Msg> {
    let used = page.game.filter(console);
    let choices = filters_of(console).iter().map(|&value| Choice {
        label: page.lang().t(filter_key(value)).to_owned(),
        note: String::new(),
        value,
    });
    column![]
        .push(picture(page, console, look_of(used), None))
        .push(radios(page.m(), choices, &used, move |filter| {
            Msg::Filter(console, filter)
        }))
        .spacing(page.m().gap)
        .into()
}

/// The panel with who is playing, as the game draws it in its corner.
fn players_panel<'a>(page: &Page<'a, '_>) -> Element<'a, Msg> {
    let m = page.m();
    let list = playing(page.snapshot)
        .into_iter()
        .map(|(name, ping)| panel_line(m, name, ping));
    let panel = column![
        say::small(m, page.lang().t(Key::PropPlayers))
            .font(font::SEMIBOLD)
            .color(color::TEXT)
    ]
    .extend(list)
    .spacing(3)
    .width(116);
    container(
        container(panel)
            .padding([10.0, SPACE_MD])
            .style(|_theme| shapes::filled(color::with_alpha(color::BG, 0.9), RADIUS)),
    )
    .padding(14)
    .align_right(Length::Fill)
    .into()
}

fn panel_line<'a>(m: &Metrics, name: &'a str, ping: Option<u32>) -> Element<'a, Msg> {
    row![
        truncate(name).size(m.small).line(18.0).width(Length::Fill),
        say::small(m, ping.map_or_else(String::new, |ms| format!("{ms} ms"))).color(color::TEXT_SOFT),
    ]
    .spacing(SPACE_SM)
    .into()
}

/// This member and a few who are online, with their ping.
fn playing(snapshot: &Snapshot) -> Vec<(&str, Option<u32>)> {
    let me = snapshot.me.iter().map(|me| (me.name.as_str(), None));
    let others = snapshot
        .members
        .iter()
        .filter(|member| member.online)
        .take(PANEL_PLAYERS)
        .map(|member| (member.name.as_str(), member.quality.rtt_ms));
    me.chain(others).collect()
}
