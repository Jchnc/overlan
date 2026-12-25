//! The list part of the library: the search and the order, what is being
//! copied, friends' games in progress, then every game in one of three
//! views (compact rows, a list with details, or cards with large covers).

use std::fmt;
use std::net::IpAddr;

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Element, Length, Padding};
use overlan_ipc::{Member, Snapshot};
use overlan_ui::icon::Icon;
use overlan_ui::theme::metrics::{ICON, Metrics, SPACE_LG, SPACE_MD, SPACE_SM, SPACE_XS};
use overlan_ui::theme::{color, font};
use overlan_ui::widget::button::{Size, button, icon_button};
use overlan_ui::widget::cover::{cover, icon_tile, standing};
use overlan_ui::widget::dropdown::dropdown;
use overlan_ui::widget::field::search_box;
use overlan_ui::widget::kit::{Choice as ViewChoice, Tone, dot_of, player_marks, view_switch};
use overlan_ui::widget::list::{ROW_PADDING, blank, columns, list_row, rows};
use overlan_ui::widget::menu::{anchored, more_button, right_click};
use overlan_ui::widget::plane::card;
use overlan_ui::widget::say;
use overlan_ui::widget::scroll::scroll;
use overlan_ui::widget::section::heading;
use overlan_ui::widget::skeleton::skeleton;
use overlan_ui::widget::text::{ellipsize, width as text_width};
use overlan_ui::widget::tooltip::{Position, tip};
use overlan_ui::widget::truncate::truncate;

use super::adding::import_card;
use super::game::{play_way, together_way};
use super::{Msg, Setup, Sort, State, View, busy_note, game_readiness, has_room, mode_mark, players_long};
use crate::i18n::{Key, Lang};
use crate::play::catalog::Console;
use crate::play::library::Game;
use crate::screen::shell::{PAGE, head};
use crate::screen::{Ctx, tint_of};

/// A list narrower than this shows its smaller buttons without a label.
const WORDS_FROM: f32 = 740.0;
/// ... and the filters without theirs, and only the number of players.
const LABELS_FROM: f32 = 640.0;
/// A list at least this wide keeps room for the quick actions.
const ROOMY_FROM: f32 = 960.0;
/// A list narrower than this has room for little more than the names.
const TIGHT_BELOW: f32 = 500.0;
/// Width of the cell of a cover.
const COVER_CELL: f32 = 56.0;
/// Height of a compact row.
const COMPACT_ROW: f32 = 42.0;
/// Space between two cards.
const GAP: f32 = 8.0;

/// A labelled option of a drop-down.
#[derive(Debug, Clone, PartialEq)]
struct Choice<T> {
    value: T,
    label: String,
}

impl<T> fmt::Display for Choice<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

fn console_choices(state: &State, lang: Lang) -> Vec<Choice<Option<Console>>> {
    let mut choices = vec![Choice {
        value: None,
        label: lang.t(Key::FilterAll).to_owned(),
    }];
    for console in Console::ALL {
        let count = state.games.iter().filter(|g| g.console == console).count();
        if count > 0 {
            choices.push(Choice {
                value: Some(console),
                label: format!("{} ({count})", console.name()),
            });
        }
    }
    choices
}

fn sort_choices(lang: Lang) -> Vec<Choice<Sort>> {
    [
        (Sort::Name, Key::SortName),
        (Sort::Console, Key::SortConsole),
        (Sort::Players, Key::SortPlayers),
    ]
    .into_iter()
    .map(|(value, key)| Choice {
        value,
        label: lang.t(key).to_owned(),
    })
    .collect()
}

/// The list part, with the game shown in the inspector marked.
pub(super) fn view<'a>(
    state: &'a State,
    ctx: &Ctx<'_>,
    snapshot: &'a Snapshot,
    setup: Setup<'a>,
    shown: &[usize],
    chosen: Option<usize>,
) -> Element<'a, Msg> {
    let m = &ctx.frame.m;
    let aside = |content: Element<'a, Msg>| {
        container(content)
            .padding(Padding::from([0.0, m.pad]).bottom(SPACE_LG))
            .width(Length::Fill)
    };
    let games: Element<'a, Msg> = if state.scanning && state.games.is_empty() {
        waiting(ctx)
    } else if shown.is_empty() {
        no_match(ctx)
    } else if state.view == View::Cards {
        cards(state, ctx, shown, chosen)
    } else {
        table(state, ctx, setup, shown, chosen)
    };
    column![title_bar(state, ctx, setup), aside(tools(state, ctx))]
        .push(import_card(state, ctx).map(aside))
        .push(rooms(state, ctx, snapshot, setup).map(aside))
        .push(container(games).width(Length::Fill).height(Length::Fill))
        .into()
}

/// The title, how many games there are, and the buttons that bring more.
pub(super) fn title_bar<'a>(state: &'a State, ctx: &Ctx<'_>, setup: Setup<'a>) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let ready = state
        .games
        .iter()
        .filter(|g| game_readiness(state, g).1 == Key::StatusReady)
        .count();
    // Until the first scan ends, "0 games" would be wrong.
    let summary = if state.scanning && state.games.is_empty() {
        lang.t(Key::LibraryScanning).to_owned()
    } else {
        lang.tf(
            Key::LibrarySummary,
            &[
                ("n", &state.games.len().to_string()),
                ("ready", &ready.to_string()),
            ],
        )
    };
    let refresh = tip(
        icon_button(Icon::Refresh)
            .metrics(m)
            .loading_maybe(state.scanning.then_some(ctx.seconds))
            .on_press_maybe((!state.scanning).then_some(Msg::Rescan)),
        lang.t(Key::PlayRescan),
        Position::Bottom,
    );
    let folder = tip(
        button(lang.t(Key::GamesFolder))
            .icon(Icon::Folder)
            .metrics(m)
            .folded(ctx.frame.list < WORDS_FROM)
            .on_press(Msg::PickFolder),
        folder_tip(lang, setup),
        Position::Bottom,
    );
    let add = button(lang.t(Key::AddGames))
        .icon(Icon::Plus)
        .metrics(m)
        .folded(ctx.frame.list < 540.0);
    let add = tip(
        // Only Windows runs the console whose games are folders.
        if cfg!(windows) {
            anchored(add.on_press(Msg::PickGames), Msg::AddMenu)
        } else {
            add.on_press(Msg::PickGames).into()
        },
        lang.t(Key::AddGamesTip),
        Position::Bottom,
    );
    head(
        &ctx.frame,
        lang.t(Key::NavLibrary),
        summary,
        vec![refresh, folder, add],
    )
}

/// What the folder button does and which folder it is now.
fn folder_tip(lang: Lang, setup: Setup<'_>) -> String {
    let name = lang.t(Key::GamesFolder);
    setup.folder.map_or_else(
        || name.to_owned(),
        |folder| format!("{name}: {}", folder.display()),
    )
}

/// The search, the filters and the three views.
fn tools<'a>(state: &'a State, ctx: &Ctx<'_>) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let frame = &ctx.frame;
    let m = &frame.m;
    let labels = frame.list >= LABELS_FROM;
    let consoles = console_choices(state, lang);
    let console = consoles.iter().find(|c| c.value == state.filter).cloned();
    let sorts = sort_choices(lang);
    let sort = sorts.iter().find(|c| c.value == state.sort).cloned();
    let view = |icon, key, view| ViewChoice {
        icon,
        label: lang.t(key).to_owned(),
        selected: state.view == view,
        on_press: Msg::View(view),
    };
    let views = view_switch(vec![
        view(Icon::Rows, Key::ViewRows, View::Rows),
        view(Icon::List, Key::ViewList, View::List),
        view(Icon::Cards, Key::ViewCards, View::Cards),
    ]);
    let search = search_box(m, lang.t(Key::PlaySearch), &state.query, Msg::Search);
    let filters = row![
        dropdown(
            m,
            labels.then(|| lang.t(Key::FilterConsole)),
            consoles,
            console,
            |c: Choice<Option<Console>>| Msg::Filter(c.value)
        ),
        dropdown(
            m,
            labels.then(|| lang.t(Key::FilterOrder)),
            sorts,
            sort,
            |c: Choice<Sort>| Msg::Sort(c.value)
        ),
    ]
    .spacing(SPACE_SM)
    .align_y(Alignment::Center);
    // The name of a console leaves the search too little room beside it.
    let two_lines = frame.list < TIGHT_BELOW || (state.filter.is_some() && frame.list < 760.0);
    if two_lines {
        column![
            search,
            row![filters, space::horizontal(), views].align_y(Alignment::Center)
        ]
        .spacing(SPACE_SM)
        .into()
    } else {
        row![search, filters, views]
            .spacing(SPACE_SM)
            .align_y(Alignment::Center)
            .into()
    }
}

/// Friends' open game rooms, each with a join button.
fn rooms<'a>(
    state: &'a State,
    ctx: &Ctx<'_>,
    snapshot: &'a Snapshot,
    setup: Setup<'_>,
) -> Option<Element<'a, Msg>> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let open: Vec<&Member> = snapshot.members.iter().filter(|m| has_room(m)).collect();
    if open.is_empty() || (state.scanning && state.games.is_empty()) {
        return None;
    }
    let list = column(
        open.into_iter()
            .map(|member| room_card(state, ctx, setup, member)),
    )
    .spacing(SPACE_SM);
    // Many rooms scroll on their own, so the games stay on screen.
    let most = if ctx.frame.short() { 180.0 } else { 270.0 };
    let mut block = column![
        heading(m, lang.t(Key::PlayRooms), None, None),
        container(scroll(list)).max_height(most),
    ]
    .spacing(SPACE_SM);
    // Why the buttons are off.
    if setup.running.is_some() {
        block = block.push(busy_note(ctx, setup));
    }
    Some(block.into())
}

/// One friend's room.
fn room_card<'a>(state: &'a State, ctx: &Ctx<'_>, setup: Setup<'_>, member: &'a Member) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let title = member.hosting.as_ref().map_or("", |h| h.game.as_str());
    let address = IpAddr::V4(member.address);
    let joining = state.joining == Some(address);
    let free = setup.running.is_none() && state.joining.is_none();
    let game = state.games.iter().find(|g| g.title.eq_ignore_ascii_case(title));
    let mut facts = row![
        truncate(lang.tf(Key::PlayRoomBy, &[("name", &member.name)]))
            .size(m.body)
            .color(color::TEXT_2),
        row![
            dot_of(color::SUCCESS),
            say::plain(m, lang.t(Key::RoomLive)).color(color::SUCCESS)
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    ]
    .spacing(SPACE_MD)
    .align_y(Alignment::Center);
    if let Some(game) = game {
        facts = facts.push(mode_mark(ctx, game.runs_on(), true));
    }
    let art = game.and_then(|game| state.covers.get(&game.path));
    let line = row![
        cover(art.map(|cover| cover.art.as_path()), 84.0, 60.0),
        column![
            truncate(title.to_owned())
                .size(m.lead)
                .line(22.0)
                .font(font::BOLD),
            facts.wrap().vertical_spacing(2),
        ]
        .width(Length::Fill),
        button(lang.t(Key::PlayJoin))
            .icon(Icon::Play)
            .metrics(m)
            .loading_maybe(joining.then_some(ctx.seconds))
            .on_press_maybe(free.then_some(Msg::Join(address))),
    ]
    .spacing(SPACE_LG)
    .align_y(Alignment::Center);
    card(
        container(line)
            .padding(Padding::new(SPACE_MD).right(SPACE_LG))
            .width(Length::Fill),
    )
    .tint(tint_of(state, title))
    .into()
}

/// The console's name, and for a Switch game the update and DLCs it plays
/// with ("Nintendo Switch · v3.0.3 · 2 DLC").
fn console_line(lang: Lang, game: &Game) -> String {
    let mut line = game.console.name().to_owned();
    if let Some(extras) = &game.extras {
        if let Some(version) = extras.update().and(extras.version_name()) {
            line.push_str(" \u{b7} v");
            line.push_str(version);
        }
        if !extras.addons.is_empty() {
            line.push_str(" \u{b7} ");
            line.push_str(&lang.tf(Key::ExtrasDlcCount, &[("n", &extras.addons.len().to_string())]));
        }
    }
    line
}

/// What keeps the game from starting, if anything, in its color.
fn attention<'a>(state: &State, ctx: &Ctx<'_>, game: &Game) -> Option<Element<'a, Msg>> {
    let (tone, key) = game_readiness(state, game);
    let tone = match tone {
        Tone::Success => return None,
        Tone::Neutral => color::TEXT_SOFT,
        tone => tone.color(),
    };
    Some(
        truncate(ctx.lang.t(key))
            .size(ctx.frame.m.small)
            .line(18.0)
            .color(tone)
            .into(),
    )
}

/// A game's name and, under or after it, its console and what it lacks.
fn name<'a>(state: &'a State, ctx: &Ctx<'_>, game: &'a Game, compact: bool) -> Element<'a, Msg> {
    let m = &ctx.frame.m;
    let title = truncate(game.title.as_str()).size(m.body).font(font::SEMIBOLD);
    let small = |content: String| truncate(content).size(m.small).line(18.0).color(color::TEXT_2);
    let missing = attention(state, ctx, game);
    if compact {
        let rest = missing.unwrap_or_else(|| small(console_line(ctx.lang, game)).into());
        return row![title, rest]
            .spacing(SPACE_MD)
            .align_y(Alignment::Center)
            .into();
    }
    let line = match missing {
        Some(missing) => row![small(format!("{} \u{b7} ", game.console.name())), missing],
        None => row![small(console_line(ctx.lang, game))],
    };
    column![title, line].into()
}

/// The covers of the games and what each one is, in rows.
fn table<'a>(
    state: &'a State,
    ctx: &Ctx<'_>,
    setup: Setup<'_>,
    shown: &[usize],
    chosen: Option<usize>,
) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let frame = &ctx.frame;
    let m = &frame.m;
    let compact = state.view == View::Rows;
    let marks = frame.list >= LABELS_FROM;
    let roomy = frame.list >= ROOMY_FROM;
    let spacing = if marks { SPACE_LG } else { SPACE_MD };
    let height = if compact { COMPACT_ROW } else { m.game_row };
    let art_height = if compact { 32.0 } else { m.game_row - 14.0 };
    // The narrowest list keeps its words for the names and what they lack.
    let tight = frame.list < TIGHT_BELOW;
    let (name_width, mode_width) = if tight {
        (Length::Fill, Length::Fixed(ICON))
    } else {
        // The way to play has the longest words: it keeps its room, and a
        // name is cut first.
        let (name, mode) = match (marks, roomy) {
            (false, _) => (13, 11),
            (true, false) => (14, 10),
            (true, true) => (13, 10),
        };
        (Length::FillPortion(name), Length::FillPortion(mode))
    };
    let players_width = Length::Fixed(if marks { 92.0 } else { 62.0 });

    let online = if tight { "" } else { lang.t(Key::PropOnline) }.to_owned();
    let mut names = vec![
        (
            lang.t(Key::ColumnName).to_owned(),
            COVER_CELL.into(),
            Alignment::Start,
        ),
        (String::new(), name_width, Alignment::Start),
        (online, mode_width, Alignment::Start),
        (lang.t(Key::PropPlayers).to_owned(), players_width, Alignment::End),
    ];
    if roomy {
        names.push((String::new(), 84.0.into(), Alignment::Start));
    }
    let list = shown.iter().map(|&index| {
        let game = &state.games[index];
        let art = state.covers.get(&game.path).map(|cover| cover.art.as_path());
        let count = game.max_players();
        let players = row![]
            .push(marks.then(|| player_marks(count)))
            .push(say::plain(m, count.to_string()).width(18).align_x(Alignment::End))
            .spacing(10)
            .align_y(Alignment::Center);
        let mut cells = row![
            cover(art, COVER_CELL, art_height),
            container(name(state, ctx, game, compact)).width(name_width),
            container(mode_mark(ctx, game.runs_on(), !tight)).width(mode_width),
            container(tip(players, players_long(lang, game), Position::Top))
                .width(players_width)
                .align_x(Alignment::End),
        ]
        .spacing(spacing)
        .height(Length::Fill)
        .align_y(Alignment::Center);
        if roomy {
            cells = cells.push(blank(84));
        }
        list_row(right_click(cells, move |at| Msg::Menu(at, index)))
            .height(height)
            .line_from(ROW_PADDING + COVER_CELL + spacing)
            .selected(chosen == Some(index))
            .actions(quick_actions(state, ctx, setup, index, game))
            .room_for_actions(roomy)
            .on_press(Msg::Open(index))
    });
    let side = m.pad - ROW_PADDING;
    column![
        container(columns(m, spacing, names)).padding([0.0, side]),
        scroll(container(rows(list.collect())).padding(Padding::from([0.0, side]).bottom(SPACE_MD)))
            .id(PAGE)
            .height(Length::Fill),
    ]
    .into()
}

/// What a row offers under the pointer: starting the game, when nothing is
/// missing, and its menu.
fn quick_actions<'a>(
    state: &State,
    ctx: &Ctx<'_>,
    setup: Setup<'_>,
    index: usize,
    game: &Game,
) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let mut actions = row![].spacing(2).align_y(Alignment::Center);
    if game_readiness(state, game).1 == Key::StatusReady {
        let small = |icon, key, way: Option<_>| {
            tip(
                icon_button(icon)
                    .size(Size::Small)
                    .on_press_maybe(way.map(|way| Msg::Start(index, way))),
                lang.t(key),
                Position::Top,
            )
        };
        let free = setup.running.is_none() && !setup.unpacking;
        actions = actions.push(small(
            Icon::Play,
            Key::WaySoloButton,
            free.then(|| play_way(game.runs_on())),
        ));
        if let Some(way) = together_way(game.runs_on()) {
            actions = actions.push(small(
                Icon::Users,
                Key::PlayCreate,
                (free && setup.online).then_some(way),
            ));
        }
    }
    actions
        .push(more_button(lang.t(Key::MenuMore), move |at| Msg::Menu(at, index)))
        .into()
}

/// How the cards fill the list.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Grid {
    columns: usize,
    /// Width of a card.
    card: f32,
    /// Side of the square a cover stands in.
    art: f32,
}

impl Grid {
    /// As many cards as fit `width`, larger on a large window.
    fn new(m: &Metrics, width: f32) -> Self {
        let (least, art) = if *m == Metrics::LARGE {
            (210.0, 184.0)
        } else {
            (156.0, 132.0)
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let columns = (((width + GAP) / (least + GAP)).floor() as usize).max(1);
        #[allow(clippy::cast_precision_loss)]
        let card = ((width - GAP * (columns as f32 - 1.0)) / columns as f32).floor();
        Self { columns, card, art }
    }
}

/// The cards view: large covers in as many columns as fit.
fn cards<'a>(state: &'a State, ctx: &Ctx<'_>, shown: &[usize], chosen: Option<usize>) -> Element<'a, Msg> {
    let side = ctx.frame.m.pad - ROW_PADDING;
    let grid = Grid::new(&ctx.frame.m, ctx.frame.list - side * 2.0);
    let lines = shown.chunks(grid.columns).map(|chunk| {
        let texts: Vec<CardText> = chunk
            .iter()
            .map(|&index| CardText::new(state, ctx, &state.games[index], grid.card - ROW_PADDING * 2.0))
            .collect();
        // Every card of a line is as high as its tallest.
        let height = texts.iter().map(CardText::height).fold(0.0, f32::max) + grid.art + SPACE_MD * 3.0;
        row(chunk
            .iter()
            .zip(texts)
            .map(|(&index, texts)| card_view(state, ctx, index, grid, texts, height, chosen == Some(index))))
        .spacing(GAP)
        .into()
    });
    scroll(
        container(column(lines).spacing(GAP))
            .padding(Padding::from([0.0, side]).top(SPACE_XS).bottom(SPACE_MD))
            .width(Length::Fill),
    )
    .id(PAGE)
    .height(Length::Fill)
    .into()
}

/// The words of a card, fitted to its width.
struct CardText {
    title: String,
    /// The title takes two lines.
    wraps: bool,
    /// The title is cut even so.
    cut: bool,
    attention: bool,
}

/// Height of a line of a card.
const CARD_LINE: f32 = 18.0;

impl CardText {
    fn new(state: &State, ctx: &Ctx<'_>, game: &Game, room: f32) -> Self {
        let width = text_width(&game.title, ctx.frame.m.body, font::SEMIBOLD);
        // Lines break between words, so two of them hold less than twice
        // the width.
        let two = room * 1.6;
        let title = if width > two {
            #[allow(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss
            )]
            let fits = (game.title.chars().count() as f32 * two / width) as usize;
            ellipsize(&game.title, fits)
        } else {
            game.title.clone()
        };
        Self {
            cut: title != game.title,
            // Shaping rounds: a title that just fits may still wrap.
            wraps: width + 2.0 > room,
            title,
            attention: game_readiness(state, game).0 != Tone::Success,
        }
    }

    fn height(&self) -> f32 {
        let lines = 2 + u8::from(self.wraps) + u8::from(self.attention);
        f32::from(lines) * CARD_LINE + 2.0
    }
}

fn card_view<'a>(
    state: &'a State,
    ctx: &Ctx<'_>,
    index: usize,
    grid: Grid,
    texts: CardText,
    height: f32,
    selected: bool,
) -> Element<'a, Msg> {
    let m = &ctx.frame.m;
    let game = &state.games[index];
    let art = state.covers.get(&game.path).map(|cover| cover.art.as_path());
    let title = say::strong(m, texts.title)
        .line_height(iced::Pixels(CARD_LINE))
        .wrapping(text::Wrapping::WordOrGlyph);
    let content = column![
        standing(art, grid.art, grid.art),
        space().height(SPACE_MD),
        title,
        space().height(2),
        truncate(console_line(ctx.lang, game))
            .size(m.small)
            .line(CARD_LINE)
            .color(color::TEXT_2),
    ]
    .push(attention(state, ctx, game));
    let item = list_row(right_click(
        container(content)
            .padding([SPACE_MD, 0.0])
            .width(Length::Fill)
            .height(Length::Fill),
        move |at| Msg::Menu(at, index),
    ))
    .height(height)
    .divider(false)
    .selected(selected)
    .on_press(Msg::Open(index));
    let item = container(item).width(grid.card);
    if texts.cut {
        tip(item, game.title.clone(), Position::Bottom)
    } else {
        item.into()
    }
}

/// No game passes the search and the filter.
fn no_match<'a>(ctx: &Ctx<'_>) -> Element<'a, Msg> {
    let m = &ctx.frame.m;
    container(
        column![
            icon_tile(Icon::Search, 44.0),
            space().height(SPACE_SM),
            say::lead(m, ctx.lang.t(Key::LibraryNoMatchTitle)).align_x(Alignment::Center),
            say::quiet(m, ctx.lang.t(Key::LibraryNoMatchText)).align_x(Alignment::Center),
        ]
        .spacing(SPACE_XS)
        .align_x(Alignment::Center),
    )
    .padding(SPACE_LG)
    .center(Length::Fill)
    .into()
}

/// Placeholder rows while the folder is scanned.
fn waiting<'a>(ctx: &Ctx<'_>) -> Element<'a, Msg> {
    /// Widths of the names, so the rows do not look alike.
    const NAMES: [f32; 9] = [150.0, 187.0, 224.0, 170.0, 208.0, 155.0, 192.0, 229.0, 176.0];
    let m = &ctx.frame.m;
    let list = NAMES.map(|width| {
        list_row(
            row![
                skeleton(44, 44, ctx.seconds),
                column![skeleton(width, 13, ctx.seconds), skeleton(96, 11, ctx.seconds)].spacing(7),
                space::horizontal(),
                skeleton(110, 12, ctx.seconds),
            ]
            .spacing(SPACE_MD)
            .align_y(Alignment::Center),
        )
        .height(m.game_row)
        .line_from(ROW_PADDING + COVER_CELL)
    });
    scroll(container(rows(list.into())).padding([0.0, m.pad - ROW_PADDING]))
        .height(Length::Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_fill_the_width_of_the_list() {
        for width in [404.0, 546.0, 660.0, 1196.0] {
            for m in [Metrics::REGULAR, Metrics::LARGE] {
                let grid = Grid::new(&m, width);
                #[allow(clippy::cast_precision_loss)]
                let columns = grid.columns as f32;
                let used = grid.card * columns + GAP * (columns - 1.0);
                assert!(used <= width && width - used < columns, "{width}: {grid:?}");
                assert!(grid.card >= grid.art, "{width}: {grid:?}");
            }
        }
        assert_eq!(Grid::new(&Metrics::REGULAR, 100.0).columns, 1);
    }
}
