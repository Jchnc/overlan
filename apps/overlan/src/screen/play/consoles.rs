//! The consoles, before the library has anything to choose: which ones
//! Overlan plays, and the first-run choice of what to download.

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Element, Length, Padding};
use overlan_ui::icon::Icon;
use overlan_ui::theme::metrics::{Metrics, SPACE_LG, SPACE_MD, SPACE_SM, SPACE_XL};
use overlan_ui::theme::{color, font};
use overlan_ui::widget::button::{Variant, button};
use overlan_ui::widget::cover::{cover, icon_tile};
use overlan_ui::widget::kit::Tone;
use overlan_ui::widget::list::{list_row, rows};
use overlan_ui::widget::plane::{Material, card, plane};
use overlan_ui::widget::property::{fact, facts};
use overlan_ui::widget::say;
use overlan_ui::widget::scroll::scroll;
use overlan_ui::widget::section::{divider, section};
use overlan_ui::widget::skeleton::skeleton;
use overlan_ui::widget::toggle::toggle;
use overlan_ui::widget::tooltip::rich_body;
use overlan_ui::widget::truncate::truncate;

use super::game::{kind, missing, text_divider};
use super::{Msg, State, megabytes, mode_look, mode_mark, readiness};
use crate::i18n::Key;
use crate::play::catalog::Console;
use crate::screen::Ctx;
use crate::screen::shell::{PAGE, Subject, head, inspector, panel, wrapped};

/// Side of the tile that stands for a console in a list.
const TILE: f32 = 32.0;

/// The tile of a console: its short name.
fn tile<'a>(console: Console, side: f32) -> Element<'a, Msg> {
    let letters = if side > TILE { 13.0 } else { 10.0 };
    plane(
        Material::Block,
        container(
            text(console.badge())
                .size(letters)
                .line_height(1.0)
                .font(font::BOLD)
                .color(color::TEXT_SOFT)
                .wrapping(text::Wrapping::None),
        )
        .center(Length::Fixed(side)),
    )
    .radius(side / 4.0)
    .into()
}

/// The inspector of an empty library: every console Overlan plays and how
/// it plays with friends.
pub(super) fn playable<'a>(ctx: &Ctx<'_>) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let list = Console::ALL.into_iter().map(|console| {
        list_row(
            row![
                tile(console, TILE),
                truncate(console.name())
                    .size(m.body)
                    .font(font::SEMIBOLD)
                    .width(Length::Fill),
                mode_mark(ctx, console, true),
            ]
            .spacing(SPACE_MD)
            .align_y(Alignment::Center),
        )
        .height(if ctx.frame.large() { 56.0 } else { 52.0 })
    });
    inspector(
        &ctx.frame,
        Subject {
            mark: Some(icon_tile(Icon::Gamepad, 44.0)),
            title: lang.t(Key::EmptyConsoles).to_owned(),
            line: vec![(lang.t(Key::PlayIntroTitle).to_owned(), color::TEXT_2)],
            actions: Vec::new(),
            back: None,
        },
        card(rows(list.collect())),
    )
}

/// The list part of the first run: the consoles, with a switch for each,
/// and how much the chosen ones download.
pub(super) fn picker<'a>(state: &'a State, ctx: &Ctx<'_>) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let picks = state.picks();
    let looked = state.looked_at();
    let mut total = 0;
    let mut list = Vec::new();
    for console in Console::ALL {
        let games = state.games.iter().filter(|g| g.console == console).count();
        let size = console.core().file().size;
        let on = picks.contains(&console);
        let installed = state.installed.contains(&console);
        if on && !installed {
            total += size;
        }
        let detail = match games {
            0 => megabytes(size),
            1 => format!("{} \u{b7} {}", lang.t(Key::PlayPickerOneGame), megabytes(size)),
            n => format!(
                "{} \u{b7} {}",
                lang.tf(Key::PlayPickerGames, &[("n", &n.to_string())]),
                megabytes(size)
            ),
        };
        let control: Element<'a, Msg> = if installed {
            say::small(m, lang.t(Key::ConsoleInstalled)).into()
        } else {
            toggle(on, move |on| Msg::Pick(console, on))
        };
        let line = list_row(
            row![
                tile(console, TILE),
                column![
                    truncate(console.name()).size(m.body).font(font::SEMIBOLD),
                    truncate(detail).size(m.small).line(18.0).color(color::TEXT_2),
                ]
                .width(Length::Fill),
                control,
            ]
            .spacing(SPACE_LG)
            .align_y(Alignment::Center),
        )
        .height(if ctx.frame.large() { 60.0 } else { 56.0 });
        // In a narrow window there is no inspector to show it in.
        list.push(if ctx.frame.narrow {
            line
        } else {
            line.selected(looked == Some(console))
                .on_press(Msg::Look(console))
        });
    }
    let actions = row![
        button(lang.t(Key::PlayPickerSkip))
            .variant(Variant::Ghost)
            .metrics(m)
            .on_press(Msg::SkipPicker),
        space::horizontal(),
        button(lang.tf(Key::PlayPickerDownload, &[("size", &megabytes(total))]))
            .variant(Variant::Primary)
            .icon(Icon::Download)
            .metrics(m)
            .on_press(Msg::ConfirmPicker),
    ]
    .align_y(Alignment::Center);
    column![
        head(
            &ctx.frame,
            lang.t(Key::PlayPickerTitle),
            String::new(),
            Vec::new()
        ),
        scroll(
            container(
                column![
                    wrapped(say::quiet(m, lang.t(Key::PlayPickerText))),
                    card(rows(list)),
                ]
                .spacing(SPACE_MD),
            )
            .padding(Padding::from([2.0, m.pad]).bottom(m.pad)),
        )
        .id(PAGE)
        .height(Length::Fill),
        divider(),
        container(actions).padding([SPACE_MD, m.pad]),
    ]
    .into()
}

/// The inspector of the first run: the console looked at.
pub(super) fn about<'a>(state: &'a State, ctx: &Ctx<'_>, console: Console) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let (tone, status) = readiness(state, console);
    let players = match console.max_players() {
        1 => lang.t(Key::PlayersOne).to_owned(),
        max => lang.tf(Key::PlayersUpTo, &[("n", &max.to_string())]),
    };
    let core = console.core();
    let (icon, mode, help) = mode_look(console);
    let what = facts(
        m,
        vec![
            fact(m, lang.t(Key::PropEmulator), core.name, ""),
            fact(m, lang.t(Key::PropSize), megabytes(core.file().size), ""),
            fact(m, lang.t(Key::PropPlayers), players, ""),
            fact(m, lang.t(Key::PropStatus), lang.t(status), ""),
        ],
        if ctx.frame.folds_inspector() { 1 } else { 2 },
        SPACE_LG,
    );
    let online = column![
        kind(m, icon, lang.t(mode).to_owned(), space().height(0).into(), None),
        container(rich_body(lang.t(help))).padding(Padding::new(SPACE_LG).top(0.0).left(62.0)),
    ];
    let mut games = column![];
    let mut has_games = false;
    for (index, game) in state
        .games
        .iter()
        .enumerate()
        .filter(|(_, g)| g.console == console)
    {
        if std::mem::replace(&mut has_games, true) {
            games = games.push(text_divider());
        }
        let art = state.covers.get(&game.path).map(|cover| cover.art.as_path());
        games = games.push(
            container(
                row![
                    cover(art, 36.0, 32.0),
                    truncate(game.title.as_str())
                        .size(m.body)
                        .font(font::SEMIBOLD)
                        .width(Length::Fill),
                    button(lang.t(Key::MenuDetails))
                        .metrics(m)
                        .on_press(Msg::Open(index)),
                ]
                .spacing(SPACE_MD)
                .align_y(Alignment::Center),
            )
            .padding([SPACE_SM, SPACE_LG]),
        );
    }
    let body = column![card(what)]
        .push(
            (status != Key::StatusReady && status != Key::StatusNotInstalled)
                .then(|| missing(state, ctx, console, state.switch_missing(console)))
                .flatten(),
        )
        .push(section(m, lang.t(Key::PropOnline), card(online)))
        .push(has_games.then(|| section(m, lang.t(Key::SettingsGames), card(games))))
        .push(card(
            container(wrapped(say::plain(m, lang.t(Key::PlayInstallNote)))).padding(SPACE_LG),
        ))
        .spacing(m.gap);
    let tone = if tone == Tone::Warn && status != Key::StatusNotInstalled {
        color::WARN
    } else {
        color::TEXT_2
    };
    inspector(
        &ctx.frame,
        Subject {
            mark: Some(tile(console, 44.0)),
            title: console.name().to_owned(),
            line: vec![(lang.t(status).to_owned(), tone)],
            actions: Vec::new(),
            back: None,
        },
        body,
    )
}

/// The inspector while the first scan runs: the shape of what comes.
pub(super) fn waiting<'a>(ctx: &Ctx<'_>) -> Element<'a, Msg> {
    let m: &Metrics = &ctx.frame.m;
    let line = |width| skeleton(width, 12, ctx.seconds);
    let art = if ctx.frame.folds_inspector() { 148 } else { 180 };
    let summary = row![
        skeleton(art, art, ctx.seconds),
        column![
            line(Length::Fill),
            line(Length::Fill),
            line(Length::Fill),
            line(Length::Fixed(140.0)),
        ]
        .spacing(SPACE_XL)
        .width(Length::Fill),
    ]
    .spacing(SPACE_LG)
    .align_y(Alignment::Center);
    panel(
        column![
            column![skeleton(220, 20, ctx.seconds), skeleton(120, 12, ctx.seconds)].spacing(9),
            card(container(summary).padding(SPACE_LG).width(Length::Fill)),
        ]
        .spacing(m.gap)
        .padding(m.pad),
    )
}
