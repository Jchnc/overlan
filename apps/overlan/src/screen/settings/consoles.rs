//! The emulators Overlan Play downloads, one line per console.

use iced::widget::{column, container, row};
use iced::{Alignment, Element, Length, Padding};
use overlan_ui::icon::Icon;
use overlan_ui::theme::color;
use overlan_ui::theme::font;
use overlan_ui::theme::metrics::{SPACE_LG, SPACE_MD, SPACE_SM};
use overlan_ui::widget::button::{Button, Variant};
use overlan_ui::widget::cover::{badge_tile, cover, icon_tile_in};
use overlan_ui::widget::kinds::kind;
use overlan_ui::widget::kit::dot_of;
use overlan_ui::widget::plane::{Material, card, plane};
use overlan_ui::widget::property::{fact, facts};
use overlan_ui::widget::rich::{rich, rich_card};
use overlan_ui::widget::say;
use overlan_ui::widget::section::{divider, section};
use overlan_ui::widget::truncate::truncate;

use super::games::filter_choice;
use super::parts::{Detail, Line, Page, group};
use super::{Item, Msg};
use crate::i18n::Key;
use crate::play::catalog::Console;
use crate::play::switch::Missing;
use crate::screen::{network, play};

/// Side of the tile with the console's short name.
const TILE: f32 = 32.0;
/// Inspectors narrower than this list the facts in one column.
const TWO_COLUMNS_FROM: f32 = 600.0;
/// Room the name of a console needs beside its controls.
const NAME: f32 = 130.0;

/// How far a console is from being ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    NotInstalled,
    Installing,
    /// The user's own files are missing.
    NeedsBios,
    NeedsFiles(Missing),
    Ready,
}

fn stage(page: &Page<'_, '_>, console: Console) -> Stage {
    let play = page.play;
    if play.installing.contains(&console) {
        Stage::Installing
    } else if !play.installed.contains(&console) {
        Stage::NotInstalled
    } else if play.needs_bios(console) {
        Stage::NeedsBios
    } else if let Some(missing) = play.switch_missing(console) {
        Stage::NeedsFiles(missing)
    } else {
        Stage::Ready
    }
}

/// The state of a console in a few words.
fn state_text(page: &Page<'_, '_>, console: Console) -> String {
    let lang = page.lang();
    match stage(page, console) {
        Stage::NotInstalled => lang.t(Key::StatusNotInstalled).to_owned(),
        Stage::Installing => lang.t(Key::StatusInstalling).to_owned(),
        Stage::NeedsBios => lang.t(Key::BiosMissingShort).to_owned(),
        Stage::NeedsFiles(_) => lang.t(Key::SwitchMissingShort).to_owned(),
        Stage::Ready if console.is_switch() => match page.play.switch.version() {
            Some(version) => lang.tf(Key::SwitchReady, &[("version", version)]),
            None => lang.t(Key::SwitchReadyPlain).to_owned(),
        },
        Stage::Ready if console.bios_dir().is_some() => match page.play.bios.get(&console) {
            Some(name) if !name.is_empty() => lang.tf(Key::BiosReady, &[("name", name)]),
            _ => lang.t(Key::BiosReadyPlain).to_owned(),
        },
        Stage::Ready => lang.t(Key::ConsoleInstalled).to_owned(),
    }
}

fn install(page: &Page<'_, '_>, console: Console) -> Button<Msg> {
    let installing = page.play.installing.contains(&console);
    page.button(if installing {
        Key::StatusInstalling
    } else {
        Key::ComponentInstall
    })
    .icon(Icon::Download)
    .loading_maybe(installing.then_some(page.ctx.seconds))
    .on_press_maybe((!installing).then_some(Msg::Component(console, true)))
}

/// The button that puts the Switch keys and firmware in place.
fn set_up(page: &Page<'_, '_>, label: Key) -> Button<Msg> {
    let busy = page.play.setting_up_switch;
    let missing = page.play.switch_missing(Console::Switch).is_some();
    page.button(label)
        .variant(if missing && !busy {
            Variant::Primary
        } else {
            Variant::Secondary
        })
        .loading_maybe(busy.then_some(page.ctx.seconds))
        .on_press_maybe((!busy).then_some(Msg::SetUpSwitch))
}

/// The state of a console and what can be done with it, with about how wide
/// that is.
fn control<'a>(page: &Page<'a, '_>, console: Console) -> (Element<'a, Msg>, f32) {
    let stage = stage(page, console);
    if matches!(stage, Stage::NotInstalled | Stage::Installing) {
        return (install(page, console).view(), 112.0);
    }
    let tone = if stage == Stage::Ready {
        color::SUCCESS
    } else {
        color::WARN
    };
    let mut parts = row![
        dot_of(tone),
        say::plain(page.m(), state_text(page, console)).wrapping(iced::widget::text::Wrapping::None),
    ]
    .spacing(SPACE_SM)
    .align_y(Alignment::Center);
    let mut width = 180.0;
    if console.is_switch() {
        parts = parts.push(set_up(page, Key::SwitchSetUpShort));
        width = 340.0;
    } else if stage == Stage::NeedsBios {
        parts = parts.push(
            page.button(Key::BiosPickShort)
                .variant(Variant::Primary)
                .on_press(Msg::PickBios(console)),
        );
        width = 340.0;
    } else if console.bios_dir().is_some() {
        width = 340.0;
    }
    let remove = page
        .button(Key::ComponentRemove)
        .variant(Variant::Ghost)
        .on_press(Msg::Component(console, false));
    (parts.push(remove).into(), width)
}

/// The emulator, its size and how many games it has.
fn summary(page: &Page<'_, '_>, console: Console) -> String {
    let lang = page.lang();
    let core = console.core();
    let mut line = format!("{} \u{b7} {}", core.name, play::megabytes(core.file().size));
    match page
        .play
        .games
        .iter()
        .filter(|game| game.console == console)
        .count()
    {
        0 => {}
        1 => line = format!("{line} \u{b7} {}", lang.t(Key::PlayPickerOneGame)),
        n => {
            let games = lang.tf(Key::PlayPickerGames, &[("n", &n.to_string())]);
            line = format!("{line} \u{b7} {games}");
        }
    }
    line
}

pub(super) fn groups<'a>(page: &Page<'a, '_>) -> Vec<Element<'a, Msg>> {
    let room = page.width() - SPACE_LG * 4.0 - TILE - NAME;
    let lines = Console::ALL
        .into_iter()
        .map(|console| {
            let (control, width) = control(page, console);
            Line::new(Item::Console(console), console.name())
                .mark(badge_tile(console.badge(), TILE))
                .note(page.m(), summary(page, console))
                .control(control)
                .slim()
                .under(width > room)
        })
        .collect();
    vec![group(page, None, None, lines)]
}

pub(super) fn detail<'a>(page: &Page<'a, '_>, console: Console) -> Detail<'a> {
    let (lang, m) = (page.lang(), page.m());
    let core = console.core();
    let stage = stage(page, console);
    let players = match console.max_players() {
        1 => lang.t(Key::PlayersOne).to_owned(),
        n => lang.tf(Key::PlayersUpTo, &[("n", &n.to_string())]),
    };
    let shown = state_text(page, console);
    let short = match stage {
        Stage::Ready if console.is_switch() => lang.t(Key::SwitchReadyPlain).to_owned(),
        Stage::Ready if console.bios_dir().is_some() => lang.t(Key::BiosReadyPlain).to_owned(),
        _ => shown.clone(),
    };
    let list = vec![
        fact(m, lang.t(Key::PropEmulator), core.name, ""),
        fact(m, lang.t(Key::PropSize), play::megabytes(core.file().size), ""),
        fact(m, lang.t(Key::PropPlayers), players, ""),
        fact(m, lang.t(Key::PropStatus), short, ""),
    ];
    let columns = if page.ctx.frame.inspector < TWO_COLUMNS_FROM {
        1
    } else {
        2
    };
    let mut body: Vec<Element<'a, Msg>> = needs(page, console, stage).into_iter().collect();
    body.push(card(facts(m, list, columns, SPACE_LG)).into());

    let (icon, mode, help) = play::mode_look(console);
    let how = column![
        kind(m, icon, lang.t(mode), ""),
        container(rich(m, lang.t(help))).padding(Padding::from([0.0, SPACE_LG]).left(62.0).bottom(SPACE_LG)),
    ];
    body.push(section(m, lang.t(Key::PropOnline), card(how)));
    body.extend(games(page, console));
    body.push(rich_card(m, lang.t(Key::PlayInstallNote)));
    if console == Console::Switch2 {
        body.push(rich_card(m, lang.t(Key::Switch2Experimental)));
    }
    if console.is_switch() {
        body.push(section(
            m,
            lang.t(Key::ExtrasTitle),
            rich_card(m, lang.t(Key::ExtrasHowTo)),
        ));
    }
    if page.ctx.frame.large() {
        if console.is_switch() {
            body.push(network::your_connection(page.ctx, page.snapshot));
        } else {
            body.push(section(
                m,
                lang.t(Key::FilterTitle),
                filter_choice(page, Some(console)),
            ));
            if !page.play.games.iter().any(|game| game.console == console) {
                body.extend(network::ways(page.ctx, page.snapshot, Key::InUseWithEach));
            }
        }
    }
    Detail {
        mark: badge_tile(console.badge(), 44.0),
        title: console.name().to_owned(),
        line: shown,
        body,
    }
}

/// What the console still needs from its owner, with the way to give it.
fn needs<'a>(page: &Page<'a, '_>, console: Console, stage: Stage) -> Option<Element<'a, Msg>> {
    let (lang, m) = (page.lang(), page.m());
    let (title, text, button) = match stage {
        Stage::NeedsBios => (
            Key::BiosNeededTitle,
            lang.tf(Key::BiosNeededText, &[("console", console.name())]),
            page.button(Key::BiosPick)
                .variant(Variant::Primary)
                .icon(Icon::Folder)
                .on_press(Msg::PickBios(console)),
        ),
        Stage::NeedsFiles(Missing::NewerKeys) => (
            Key::SwitchNewerTitle,
            lang.t(Key::SwitchNewerText).to_owned(),
            set_up(page, Key::SwitchSetUp),
        ),
        Stage::NeedsFiles(Missing::Keys | Missing::Firmware) => (
            Key::SwitchNeededTitle,
            lang.t(Key::SwitchNeededText).to_owned(),
            set_up(page, Key::SwitchSetUp).icon(Icon::Folder),
        ),
        Stage::NotInstalled | Stage::Installing | Stage::Ready => return None,
    };
    let texts = column![
        say::lead(m, lang.t(title)),
        say::quiet(m, text).wrapping(iced::widget::text::Wrapping::WordOrGlyph),
    ]
    .width(Length::Fill);
    let head = row![icon_tile_in(Icon::Key, 44.0, color::WARN), texts]
        .spacing(SPACE_LG)
        .align_y(Alignment::Center);
    let content: Element<'a, Msg> = if page.ctx.frame.folds_inspector() {
        column![head, button.stretched(true).view()]
            .spacing(SPACE_MD)
            .into()
    } else {
        head.push(button.view()).into()
    };
    Some(
        plane(
            Material::Tinted(color::WARN),
            container(content).padding(SPACE_MD).width(Length::Fill),
        )
        .into(),
    )
}

/// The games of the console in the library.
fn games<'a>(page: &Page<'a, '_>, console: Console) -> Option<Element<'a, Msg>> {
    let (lang, m) = (page.lang(), page.m());
    let mut list = column![];
    let mut any = false;
    for (index, game) in page
        .play
        .games
        .iter()
        .enumerate()
        .filter(|(_, game)| game.console == console)
    {
        if std::mem::replace(&mut any, true) {
            list = list.push(container(divider()).padding(Padding::ZERO.left(62.0).right(SPACE_LG)));
        }
        let art = page.play.covers.get(&game.path).map(|found| found.art.as_path());
        let line = row![
            cover(art, 36.0, 36.0),
            truncate(game.title.as_str())
                .size(m.body)
                .font(font::SEMIBOLD)
                .width(Length::Fill),
            page.button(Key::MenuDetails).on_press(Msg::ShowGame(index)),
        ]
        .spacing(SPACE_MD)
        .align_y(Alignment::Center);
        list = list.push(container(line).padding([SPACE_SM, SPACE_LG]));
    }
    any.then(|| section(m, lang.t(Key::PaletteGames), card(list)))
}
