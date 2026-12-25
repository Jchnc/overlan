//! The command menu (Ctrl+K): one box to find a game, a member, a page of
//! the settings or a common action, and go there with Enter.

use iced::widget::{button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Element, Length, Padding, border};
use overlan_ipc::Member;
use overlan_ui::icon::Icon;
use overlan_ui::style::button as button_style;
use overlan_ui::style::light::lit;
use overlan_ui::theme::color;
use overlan_ui::theme::metrics::{
    ICON, Metrics, RADIUS, SPACE_LG, SPACE_MD, SPACE_SM, SPACE_XL, SPACE_XS, TEXT_SMALL,
};
use overlan_ui::widget::avatar::{Presence, avatar};
use overlan_ui::widget::cover::cover;
use overlan_ui::widget::keycap::kbd;
use overlan_ui::widget::plane::{Material, plane};
use overlan_ui::widget::say;
use overlan_ui::widget::section::divider;
use overlan_ui::widget::truncate::truncate;

use super::settings::Page;
use super::{Ctx, play};
use crate::action::Tab;
use crate::app::Message;
use crate::i18n::{Key, Lang};
use crate::play::library::Game;

/// The id of the search box, to focus it when the menu opens.
pub(crate) const INPUT: &str = "command-menu";
/// The id of the results list, to keep the highlighted result in view.
pub(crate) const LIST: &str = "command-menu-results";
/// Most results shown.
const MAX_RESULTS: usize = 9;
/// Width of the menu.
const WIDTH: f32 = 640.0;
/// Corner radius of the menu.
const CORNER: f32 = 14.0;
/// Height of a result.
const RESULT: f32 = 38.0;
/// Room for the mark of a result.
const SLOT: f32 = 24.0;

/// What the search typed and the highlighted result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct State {
    query: String,
    selected: usize,
}

#[derive(Debug, Clone)]
pub(crate) enum Msg {
    Query(String),
    /// Move the highlight by this many results.
    Move(i32),
    Submit,
    Pick(usize),
    Close,
}

/// Where a result leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Tab(Tab),
    Game(usize),
    Member(u32),
    Settings(Page),
    Invite,
    CopyAddress,
    CheckUpdates,
    ChooseFolder,
    Rescan,
}

/// The group a result is listed under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Games,
    Members,
    Go,
    Actions,
}

/// One result.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    group: Group,
    icon: Icon,
    title: String,
    detail: String,
    pub(crate) target: Target,
}

impl State {
    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    /// The index of the highlighted result.
    pub(crate) const fn selected(&self) -> usize {
        self.selected
    }

    /// Applies `msg`; returns the result to open, if any.
    pub(crate) fn update(&mut self, msg: Msg, results: usize) -> Option<usize> {
        match msg {
            Msg::Query(query) => {
                self.query = query.chars().take(80).collect();
                self.selected = 0;
                None
            }
            Msg::Move(step) => {
                if results > 0 {
                    let last = results - 1;
                    self.selected = if step < 0 {
                        self.selected.checked_sub(1).unwrap_or(last)
                    } else if self.selected >= last {
                        0
                    } else {
                        self.selected + 1
                    };
                }
                None
            }
            Msg::Submit => results.checked_sub(1).map(|last| self.selected.min(last)),
            Msg::Pick(index) => (index < results).then_some(index),
            // The application closes the menu.
            Msg::Close => None,
        }
    }
}

/// Whether `text` matches every word of `query`.
fn matches(text: &str, query: &[String]) -> bool {
    let text = text.to_lowercase();
    query.iter().all(|word| text.contains(word.as_str()))
}

/// The results for `query`, best groups first.
#[allow(clippy::too_many_lines)]
pub(crate) fn items(lang: Lang, query: &str, games: &[Game], members: &[Member], owner: bool) -> Vec<Item> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut items = Vec::new();
    for (index, game) in games.iter().enumerate() {
        if !words.is_empty() && matches(&game.title, &words) {
            items.push(Item {
                group: Group::Games,
                icon: Icon::Gamepad,
                title: game.title.clone(),
                detail: game.console.name().to_owned(),
                target: Target::Game(index),
            });
        }
    }
    for member in members {
        if !words.is_empty()
            && (matches(&member.name, &words) || matches(&member.address.to_string(), &words))
        {
            items.push(Item {
                group: Group::Members,
                icon: Icon::User,
                title: member.name.clone(),
                detail: if member.online {
                    lang.t(Key::StatusOnline).to_owned()
                } else {
                    lang.t(Key::StatusOffline).to_owned()
                },
                target: Target::Member(member.node_id),
            });
        }
    }
    let mut places = vec![
        (Icon::Library, lang.t(Key::NavLibrary), Target::Tab(Tab::Library)),
        (Icon::Users, lang.t(Key::NavMembers), Target::Tab(Tab::Members)),
        (Icon::Chat, lang.t(Key::NavChat), Target::Tab(Tab::Chat)),
        (
            Icon::User,
            lang.t(Key::SettingsProfile),
            Target::Settings(Page::Profile),
        ),
        (
            Icon::Globe,
            lang.t(Key::SettingsNetwork),
            Target::Settings(Page::Network),
        ),
        (
            Icon::Sliders,
            lang.t(Key::SettingsGeneral),
            Target::Settings(Page::General),
        ),
        (
            Icon::Gamepad,
            lang.t(Key::SettingsGames),
            Target::Settings(Page::Games),
        ),
        (
            Icon::Cpu,
            lang.t(Key::SettingsComponents),
            Target::Settings(Page::Consoles),
        ),
        (
            Icon::Download,
            lang.t(Key::UpdatesSection),
            Target::Settings(Page::Updates),
        ),
        (
            Icon::Stethoscope,
            lang.t(Key::SettingsTroubleshooting),
            Target::Settings(Page::Diagnostics),
        ),
    ];
    if owner {
        places.insert(
            3,
            (Icon::Shield, lang.t(Key::NavManage), Target::Tab(Tab::Manage)),
        );
    }
    for (icon, title, target) in places {
        if words.is_empty() || matches(title, &words) {
            let detail = match target {
                Target::Settings(_) => lang.t(Key::NavSettings),
                _ => lang.t(Key::PaletteGoTo),
            };
            items.push(Item {
                group: Group::Go,
                icon,
                title: title.to_owned(),
                detail: detail.to_owned(),
                target,
            });
        }
    }
    let mut actions = vec![
        (Icon::Copy, lang.t(Key::MenuCopyMyAddress), Target::CopyAddress),
        (Icon::Refresh, lang.t(Key::PlayRescan), Target::Rescan),
        (Icon::Folder, lang.t(Key::PlayChangeFolder), Target::ChooseFolder),
        (Icon::Download, lang.t(Key::UpdatesCheck), Target::CheckUpdates),
    ];
    if owner {
        actions.insert(0, (Icon::UserPlus, lang.t(Key::InviteAction), Target::Invite));
    }
    for (icon, title, target) in actions {
        if words.is_empty() || matches(title, &words) {
            items.push(Item {
                group: Group::Actions,
                icon,
                title: title.to_owned(),
                detail: String::new(),
                target,
            });
        }
    }
    items.sort_by_key(|item| item.group);
    items.truncate(MAX_RESULTS);
    items
}

const fn group_key(group: Group) -> Key {
    match group {
        Group::Games => Key::PaletteGames,
        Group::Members => Key::NavMembers,
        Group::Go => Key::PaletteGo,
        Group::Actions => Key::PaletteActions,
    }
}

/// What stands before a result: a cover, a face or an icon.
fn mark<'a>(item: &Item, library: &'a play::State, members: &[Member]) -> Element<'a, Message> {
    let icon = || item.icon.glyph(ICON, color::TEXT_2);
    let mark = match item.target {
        Target::Game(index) => library
            .games
            .get(index)
            .map_or_else(icon, |game| cover(library.art_of(&game.title), SLOT, SLOT)),
        Target::Member(node) => {
            members
                .iter()
                .find(|member| member.node_id == node)
                .map_or_else(icon, |member| {
                    let presence = if member.online {
                        Presence::Plain
                    } else {
                        Presence::Offline
                    };
                    avatar(&member.name, 20.0, presence)
                })
        }
        _ => icon(),
    };
    container(mark).center_x(SLOT).into()
}

/// One result of the list, the highlighted one on a lighter ground.
fn result<'a>(
    m: &Metrics,
    index: usize,
    item: Item,
    selected: bool,
    mark: Element<'a, Message>,
) -> Element<'a, Message> {
    let line = row![
        mark,
        truncate(item.title).size(m.body).width(Length::Fill),
        say::small(m, item.detail).wrapping(text::Wrapping::None),
    ]
    .spacing(SPACE_MD)
    .align_y(Alignment::Center)
    .height(Length::Fill);
    button(line)
        .height(RESULT)
        .width(Length::Fill)
        .padding([0.0, SPACE_SM])
        .on_press(Message::Palette(Msg::Pick(index)))
        .style(move |_theme, status| {
            let mut style = button_style::row(false, RADIUS, status);
            if selected {
                style.background = Some(lit(
                    color::white(0.07),
                    color::white(0.07),
                    color::white(0.12),
                    1.0,
                    RESULT,
                ));
            }
            style
        })
        .into()
}

/// The keys that work in the menu.
fn keys<'a>(lang: Lang) -> Element<'a, Message> {
    let key = |keys: &str, does: Key| {
        row![
            kbd(keys),
            text(lang.t(does)).size(TEXT_SMALL).color(color::TEXT_2),
        ]
        .spacing(SPACE_SM)
        .align_y(Alignment::Center)
    };
    container(
        row![
            key("\u{2191} \u{2193}", Key::PaletteMove),
            key("Enter", Key::PaletteOpen),
            key("Esc", Key::PaletteClose),
        ]
        .spacing(SPACE_LG)
        .align_y(Alignment::Center),
    )
    .height(40)
    .width(Length::Fill)
    .padding([0.0, SPACE_LG])
    .align_y(Alignment::Center)
    .style(|_theme| container::Style {
        background: Some(color::black(0.3).into()),
        border: border::rounded(border::bottom(CORNER)),
        ..container::Style::default()
    })
    .into()
}

/// The menu.
pub(crate) fn view<'a>(
    state: &'a State,
    ctx: &Ctx<'_>,
    library: &'a play::State,
    members: &'a [Member],
    owner: bool,
) -> Element<'a, Message> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let results = items(lang, &state.query, &library.games, members, owner);
    let input = row![
        Icon::Search.glyph(ICON, color::TEXT_2),
        text_input(lang.t(Key::PalettePlaceholder), &state.query)
            .id(INPUT)
            .on_input(|q| Message::Palette(Msg::Query(q)))
            .on_submit(Message::Palette(Msg::Submit))
            .size(m.lead)
            .padding(0)
            .style(overlan_ui::style::input::plain),
    ]
    .spacing(SPACE_MD)
    .align_y(Alignment::Center)
    .height(54);

    let mut list = column![];
    if results.is_empty() {
        list = list.push(container(say::lead(m, lang.t(Key::PaletteNothing))).padding(SPACE_MD));
    }
    let mut group = None;
    for (index, item) in results.into_iter().enumerate() {
        if group != Some(item.group) {
            group = Some(item.group);
            list = list.push(
                container(say::small(m, lang.t(group_key(item.group))).color(color::MUTED))
                    .padding(Padding::from([SPACE_XS, SPACE_SM]).top(SPACE_MD)),
            );
        }
        let mark = mark(&item, library, members);
        list = list.push(result(m, index, item, index == state.selected, mark));
    }

    let height = (ctx.window.height * 0.55).min(460.0);
    let menu = column![
        container(input).padding([0.0, SPACE_LG]),
        divider(),
        container(
            scrollable(container(list).padding(Padding::new(SPACE_SM).top(0.0)))
                .id(LIST)
                .direction(overlan_ui::style::scrollable::direction())
                .style(overlan_ui::style::scrollable::scrollable)
                .height(Length::Shrink),
        )
        .max_height(height),
        keys(lang),
    ];
    // The menu sits in the upper part of the window, as is usual.
    container(iced::widget::opaque(
        container(plane(Material::Panel, menu).radius(CORNER)).max_width(WIDTH),
    ))
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(Padding::from([0.0, SPACE_XL]).top((ctx.window.height * 0.14).min(180.0)))
    .align_x(Alignment::Center)
    .align_y(Alignment::Start)
    .into()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::play::catalog::Console;

    fn game(title: &str) -> Game {
        Game {
            path: PathBuf::from(title),
            title: title.into(),
            console: Console::Snes,
            size: 1,
            together: Console::Snes.together(),
            archive: None,
            players: crate::play::players::Players::default(),
            extras: None,
            lichii: false,
        }
    }

    #[test]
    fn games_are_found_by_every_word() {
        let games = [game("Mario Kart"), game("Super Mario World"), game("Zelda")];
        let found = items(Lang::En, "mar kar", &games, &[], false);
        assert!(matches!(found.first().map(|i| i.target), Some(Target::Game(0))));
        assert_eq!(found.iter().filter(|i| i.group == Group::Games).count(), 1);
    }

    #[test]
    fn an_empty_query_lists_places_and_actions() {
        let found = items(Lang::En, "", &[game("Zelda")], &[], true);
        assert!(found.iter().all(|i| i.group != Group::Games));
        assert!(found.iter().any(|i| i.target == Target::Tab(Tab::Manage)));
        assert!(found.len() <= MAX_RESULTS);
    }

    #[test]
    fn the_highlight_wraps_around() {
        let mut state = State::default();
        state.update(Msg::Move(-1), 3);
        assert_eq!(state.selected, 2);
        state.update(Msg::Move(1), 3);
        assert_eq!(state.selected, 0);
        assert_eq!(state.update(Msg::Submit, 3), Some(0));
        assert_eq!(state.update(Msg::Submit, 0), None);
        state.update(Msg::Query("x".into()), 3);
        assert_eq!(state.selected, 0);
    }
}
