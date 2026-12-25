//! Play: the game library, each game's page, friends' open games and the
//! first-run console picker.
//!
//! The screen keeps what it shows (the library, the covers, what is being
//! installed, the open game, the filters); the application does the slow
//! work (folder dialog, scanning, downloads, covers, starting Overlan Play)
//! and reports back through [`Event`]s.

mod adding;
pub(crate) mod choose;
mod consoles;
mod game;
mod library;
pub(crate) mod problem;

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use iced::widget::row;
use iced::{Alignment, Element, Rectangle};
use overlan_ipc::{Member, Snapshot};
use overlan_ui::icon::Icon;
use overlan_ui::theme::color;
use overlan_ui::theme::metrics::{ICON, ICON_SMALL, INSET, SPACE_SM};
use overlan_ui::widget::kit::Tone;
use overlan_ui::widget::say;
use overlan_ui::widget::stacked::stacked;
use overlan_ui::widget::tooltip::{Position, explain_with};
use overlan_ui::widget::truncate::truncate;

pub(crate) use adding::drop_overlay;
pub(crate) use game::play_way;

use super::Ctx;
use super::shell::{panel, split, wrapped};
use crate::action::{Action, MenuTarget};
use crate::app::Message;
use crate::i18n::{Key, Lang};
use crate::play::catalog::{Console, Together};
use crate::play::components::InstallError;
use crate::play::covers::Cover;
use crate::play::import::Progress;
use crate::play::launch::Way;
use crate::play::library::Game;
use crate::play::switch::{self, Missing};

/// What the screen asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Request {
    /// Open the folder dialog.
    PickFolder,
    /// Choose games to copy into the library.
    PickGames,
    /// Choose the folder of a game kept as a folder.
    PickGameFolder,
    /// Stop copying games into the library.
    CancelImport,
    /// Scan the games folder again.
    Rescan,
    Install(Console),
    Remove(Console),
    /// Ask for the console's BIOS file.
    PickBios(Console),
    /// Put the Switch keys and firmware in place.
    SetUpSwitch,
    Start(Box<Game>, Way),
    /// Join the game room of a member.
    Join {
        address: IpAddr,
    },
    /// Close the running game.
    Stop,
    /// The first-run console picker is done.
    FinishSetup,
    /// Show a file in the system's file manager.
    Reveal(PathBuf),
    /// Keep the number of players the user set for a game (`None`: back to
    /// what the app knows), under `key` (see `Game::choice_key`).
    Players {
        key: String,
        players: Option<u8>,
    },
    /// Keep that the Switch game under `key` runs in Lichii, or in Ryubing.
    Lichii {
        key: String,
        on: bool,
    },
    /// Keep the Switch DLCs the user switched off (see
    /// `switch::content::addon_key`).
    DisabledDlc(BTreeSet<String>),
}

/// Results of the application's work.
#[derive(Debug, Clone)]
pub(crate) enum Event {
    Scanning,
    /// Games are being copied into the library (how far), or no longer.
    Importing(Option<Progress>),
    Scanned(Vec<Game>),
    Installing(Console),
    Installed(Console, Result<(), InstallError>),
    Removed(Console),
    /// The console's BIOS is in place (with a short description).
    BiosAdded(Console, String),
    /// The Switch keys and firmware being set up (`true`) or done.
    SettingUpSwitch(bool),
    /// What the Switch has of the user's files.
    SwitchStatus(switch::Status),
    Joining(Option<IpAddr>),
    /// The cover of the game at a path, or `None` when it has none.
    Cover(PathBuf, Option<Cover>),
}

/// How the library is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum View {
    /// One compact row per game.
    #[default]
    Rows,
    /// A table with every detail.
    List,
    /// Cards with large covers.
    Cards,
}

/// The order of the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Sort {
    #[default]
    Name,
    Console,
    Players,
}

#[derive(Debug, Clone)]
pub(crate) enum Msg {
    PickFolder,
    PickGames,
    PickGameFolder,
    /// Offer what can be added, in a menu under the button.
    AddMenu(Rectangle),
    CancelImport,
    Rescan,
    Search(String),
    Filter(Option<Console>),
    Sort(Sort),
    View(View),
    /// Open a game's page.
    Open(usize),
    /// Back to the library from a game's page.
    Back,
    Menu(Rectangle, usize),
    /// Show a console of the first-run picker in the inspector.
    Look(Console),
    Pick(Console, bool),
    ConfirmPicker,
    SkipPicker,
    Install(Console),
    PickBios(Console),
    SetUpSwitch,
    Start(usize, Way),
    Reveal(usize),
    /// The user's own number of players for a game, or `None` for the
    /// app's.
    Players(usize, Option<u8>),
    /// Run a Switch game in Lichii, or in Ryubing.
    Lichii(usize, bool),
    /// Switch a game's DLC (by title id) on or off.
    Dlc(u64, bool),
    /// Show or hide the list of a Switch game's updates and DLCs.
    Extras(bool),
    Join(IpAddr),
    Event(Event),
}

/// What the application knows that the screen shows.
#[derive(Debug, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Setup<'a> {
    pub(crate) folder: Option<&'a Path>,
    /// The first-run console picker was answered.
    pub(crate) picked: bool,
    /// The running game, if any, and whether its room is open.
    pub(crate) running: Option<(&'a str, bool)>,
    /// A game is being unpacked from its archive.
    pub(crate) unpacking: bool,
    /// A game is being made ready to start (the Switch's).
    pub(crate) preparing: bool,
    /// This device is connected: friends can join a room it opens.
    pub(crate) online: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct State {
    pub(crate) games: Vec<Game>,
    pub(crate) installed: BTreeSet<Console>,
    pub(crate) installing: BTreeSet<Console>,
    /// Consoles that need the user's BIOS and have it (with a description).
    pub(crate) bios: BTreeMap<Console, String>,
    /// The Switch keys and firmware in place.
    pub(crate) switch: switch::Status,
    /// They are being set up.
    pub(crate) setting_up_switch: bool,
    /// The Switch DLCs the user switched off.
    pub(crate) disabled_dlc: BTreeSet<String>,
    /// The open game's updates and DLCs are listed.
    extras_open: bool,
    /// Games being copied into the library: how far.
    pub(crate) importing: Option<Progress>,
    /// Fetched covers, by game file.
    pub(crate) covers: BTreeMap<PathBuf, Cover>,
    scanning: bool,
    /// The game whose page is open.
    open: Option<usize>,
    query: String,
    filter: Option<Console>,
    sort: Sort,
    view: View,
    /// The picker's selection; `None` until it is first shown.
    picks: Option<BTreeSet<Console>>,
    /// The console of the picker shown in the inspector.
    looked: Option<Console>,
    joining: Option<IpAddr>,
}

impl State {
    #[allow(clippy::too_many_lines)] // one short arm for each message
    pub(crate) fn update(&mut self, msg: Msg) -> Option<Action> {
        let request = match msg {
            Msg::PickFolder => Request::PickFolder,
            Msg::PickGames => Request::PickGames,
            Msg::PickGameFolder => Request::PickGameFolder,
            Msg::AddMenu(at) => return Some(Action::OpenMenu(at, MenuTarget::AddGames)),
            Msg::CancelImport => Request::CancelImport,
            Msg::Rescan => Request::Rescan,
            Msg::Search(query) => {
                self.query = query.chars().take(60).collect();
                return None;
            }
            Msg::Filter(console) => {
                self.filter = console;
                return None;
            }
            Msg::View(view) => {
                self.view = view;
                return None;
            }
            Msg::Sort(sort) => {
                self.sort = sort;
                return None;
            }
            Msg::Open(index) => {
                self.open = (index < self.games.len()).then_some(index);
                self.extras_open = false;
                return None;
            }
            Msg::Back => {
                self.open = None;
                return None;
            }
            Msg::Menu(at, index) => return Some(Action::OpenMenu(at, MenuTarget::Game(index))),
            Msg::Look(console) => {
                self.looked = Some(console);
                return None;
            }
            Msg::Pick(console, on) => {
                let current = self.picks();
                let picks = self.picks.get_or_insert(current);
                if on {
                    picks.insert(console);
                } else {
                    picks.remove(&console);
                }
                return None;
            }
            Msg::ConfirmPicker => {
                // What the switches show, touched or not.
                let picks = self.picks();
                self.picks = None;
                let mut actions: Vec<Request> = picks
                    .into_iter()
                    .filter(|c| !self.installed.contains(c))
                    .map(Request::Install)
                    .collect();
                actions.push(Request::FinishSetup);
                return Some(Action::Play(actions));
            }
            Msg::SkipPicker => Request::FinishSetup,
            Msg::Install(console) => Request::Install(console),
            Msg::PickBios(console) => Request::PickBios(console),
            Msg::SetUpSwitch => Request::SetUpSwitch,
            Msg::Start(index, way) => {
                let game = self.games.get(index)?.clone();
                Request::Start(Box::new(game), way)
            }
            Msg::Reveal(index) => Request::Reveal(self.games.get(index)?.path.clone()),
            Msg::Players(index, chosen) => {
                let game = self.games.get_mut(index)?;
                game.players.choose(chosen, game.console);
                Request::Players {
                    key: game.choice_key(),
                    players: game.players.chosen(),
                }
            }
            Msg::Lichii(index, on) => {
                let game = self.games.get_mut(index).filter(|game| game.picks_emulator())?;
                game.pick_lichii(on);
                Request::Lichii {
                    key: game.choice_key(),
                    on,
                }
            }
            Msg::Dlc(id, on) => {
                let key = switch::content::addon_key(id);
                if on {
                    self.disabled_dlc.remove(&key);
                } else {
                    self.disabled_dlc.insert(key);
                }
                Request::DisabledDlc(self.disabled_dlc.clone())
            }
            Msg::Extras(open) => {
                self.extras_open = open;
                return None;
            }
            Msg::Join(address) => Request::Join { address },
            Msg::Event(event) => {
                self.apply(event);
                return None;
            }
        };
        Some(Action::Play(vec![request]))
    }

    fn apply(&mut self, event: Event) {
        match event {
            Event::Scanning => self.scanning = true,
            Event::Importing(progress) => self.importing = progress,
            Event::Scanned(games) => {
                self.scanning = false;
                // Keep the open page on the same game when it is still there.
                let open = self.open.and_then(|i| self.games.get(i)).map(|g| g.path.clone());
                self.games = games;
                self.open = open.and_then(|path| self.games.iter().position(|g| g.path == path));
                if self
                    .filter
                    .is_some_and(|c| !self.games.iter().any(|g| g.console == c))
                {
                    self.filter = None;
                }
            }
            Event::Installing(console) => {
                self.installing.insert(console);
            }
            Event::Installed(console, result) => {
                self.installing.remove(&console);
                if result.is_ok() {
                    self.installed.insert(console);
                }
            }
            Event::Removed(console) => {
                self.installed.remove(&console);
            }
            Event::BiosAdded(console, label) => {
                self.bios.insert(console, label);
            }
            Event::SettingUpSwitch(on) => self.setting_up_switch = on,
            Event::SwitchStatus(status) => self.switch = status,
            Event::Joining(address) => self.joining = address,
            Event::Cover(path, cover) => {
                if let Some(cover) = cover {
                    self.covers.insert(path, cover);
                }
            }
        }
    }

    /// The game whose page is open.
    pub(crate) fn open_game(&self) -> Option<usize> {
        self.open
    }

    /// The game of the library called `title`.
    pub(crate) fn game_titled(&self, title: &str) -> Option<&Game> {
        self.games.iter().find(|game| game.title == title)
    }

    /// The cover of the game called `title`, when the library has both.
    pub(crate) fn art_of(&self, title: &str) -> Option<&Path> {
        let game = self.game_titled(title)?;
        self.covers.get(&game.path).map(|cover| cover.art.as_path())
    }

    /// The console needs the user's BIOS and does not have it yet.
    pub(crate) fn needs_bios(&self, console: Console) -> bool {
        console.bios_dir().is_some() && !self.bios.contains_key(&console)
    }

    /// What the Switch still needs of the user's files (for other
    /// consoles, nothing).
    pub(crate) fn switch_missing(&self, console: Console) -> Option<Missing> {
        console.is_switch().then(|| self.switch.missing()).flatten()
    }

    /// What `game` still needs of the user's Switch files.
    pub(crate) fn files_missing(&self, game: &Game) -> Option<Missing> {
        game.needs_switch_files().then(|| self.switch.missing()).flatten()
    }

    /// Something is downloading or a game room is being looked into (the
    /// buttons show a spinner).
    pub(crate) fn busy(&self) -> bool {
        // Looking at dropped files has no known end: its bar moves too.
        let checking = self.importing.as_ref().is_some_and(|at| at.games == 0);
        !self.installing.is_empty()
            || self.setting_up_switch
            || self.joining.is_some()
            || self.scanning
            || checking
    }

    /// The game the inspector shows: the open one, or else the first of `shown`
    /// (what [`Self::shown`] gave: a page that draws many games asks for it
    /// once, not once per game).
    fn chosen_in(&self, shown: &[usize]) -> Option<usize> {
        self.open
            .or_else(|| shown.first().copied())
            .or_else(|| (!self.games.is_empty()).then_some(0))
    }

    /// The console of the picker the inspector shows: the one pressed, or
    /// else the first with games.
    fn looked_at(&self) -> Option<Console> {
        self.looked.or_else(|| {
            Console::ALL
                .into_iter()
                .find(|console| self.games.iter().any(|g| g.console == *console))
        })
    }

    /// The picker's selection: what the user chose, or the consoles that
    /// have games.
    fn picks(&self) -> BTreeSet<Console> {
        self.picks
            .clone()
            .unwrap_or_else(|| self.games.iter().map(|g| g.console).collect())
    }

    /// The games shown, by index, after the search, filter and order.
    fn shown(&self) -> Vec<usize> {
        let query = self.query.trim().to_lowercase();
        let mut shown: Vec<usize> = (0..self.games.len())
            .filter(|&i| {
                let game = &self.games[i];
                self.filter.is_none_or(|c| c == game.console)
                    && (query.is_empty() || game.title.to_lowercase().contains(&query))
            })
            .collect();
        // Lowercasing allocates: once per game, not once per comparison.
        let games = &self.games;
        match self.sort {
            Sort::Name => shown.sort_by_cached_key(|&i| games[i].title.to_lowercase()),
            Sort::Console => shown.sort_by_cached_key(|&i| (games[i].console, games[i].title.to_lowercase())),
            Sort::Players => shown.sort_by_cached_key(|&i| {
                (
                    std::cmp::Reverse(games[i].max_players()),
                    games[i].title.to_lowercase(),
                )
            }),
        }
        shown
    }
}

/// The least room the chat keeps under the inspector.
const CHAT_MIN: f32 = 214.0;

/// The section: the list of games and, beside it, the chosen one, with the
/// `chat` under it when there is room. In a narrow window a game is a page
/// of its own.
pub(crate) fn view<'a>(
    state: &'a State,
    ctx: &Ctx<'_>,
    snapshot: &'a Snapshot,
    setup: Setup<'a>,
    data: Option<&Path>,
    chat: Option<Element<'a, Message>>,
) -> Element<'a, Message> {
    let picking = setup.folder.is_some()
        && !setup.picked
        && !state.games.is_empty()
        && state.importing.is_none()
        && state.open.is_none();
    let empty = setup.folder.is_none() || (state.games.is_empty() && !state.scanning);
    // Worked out once: every card of a long library asks which is chosen.
    let shown = if picking || empty {
        Vec::new()
    } else {
        state.shown()
    };
    let chosen_index = state.chosen_in(&shown);
    let list = if picking {
        consoles::picker(state, ctx)
    } else if empty {
        adding::view(state, ctx, setup)
    } else {
        // Narrow, the list is alone: nothing in it is the chosen game.
        library::view(
            state,
            ctx,
            snapshot,
            setup,
            &shown,
            chosen_index.filter(|_| !ctx.frame.narrow),
        )
    };
    let chosen = chosen_index.and_then(|index| Some((index, state.games.get(index)?)));
    let subject = if picking {
        state
            .looked_at()
            .map(|console| consoles::about(state, ctx, console))
    } else if empty {
        Some(consoles::playable(ctx))
    } else if let Some((index, game)) = chosen {
        // The first run goes on where the game was opened from.
        let back = ctx.frame.narrow || !setup.picked;
        Some(game::view(state, ctx, index, game, setup, data, back))
    } else {
        Some(consoles::waiting(ctx))
    };
    let right = subject.map(|subject| {
        let subject = subject.map(Message::Play);
        match chat {
            Some(chat) => stacked(subject, panel(chat), INSET, CHAT_MIN),
            None => subject,
        }
    });
    split(
        &ctx.frame,
        list.map(Message::Play),
        right,
        state.open.is_some() && !empty,
    )
}

/// Whether a game can start, and if not, what is missing.
pub(crate) fn readiness(state: &State, console: Console) -> (Tone, Key) {
    readiness_with(state, console, state.switch_missing(console))
}

/// Whether `game` can start, and if not, what is missing.
pub(crate) fn game_readiness(state: &State, game: &Game) -> (Tone, Key) {
    readiness_with(state, game.runs_on(), state.files_missing(game))
}

fn readiness_with(state: &State, console: Console, files: Option<Missing>) -> (Tone, Key) {
    if state.installing.contains(&console) {
        (Tone::Neutral, Key::StatusInstalling)
    } else if !state.installed.contains(&console) {
        (Tone::Warn, Key::StatusNotInstalled)
    } else if state.needs_bios(console) {
        (Tone::Warn, Key::StatusNeedsBios)
    } else if let Some(missing) = files {
        match missing {
            Missing::NewerKeys => (Tone::Warn, Key::StatusNeedsNewerKeys),
            Missing::Keys | Missing::Firmware => (Tone::Warn, Key::StatusNeedsSwitchFiles),
        }
    } else {
        (Tone::Success, Key::StatusReady)
    }
}

/// How a console plays with friends: its icon, short name and the rich
/// explanation of its tooltip.
pub(crate) const fn mode_look(console: Console) -> (Icon, Key, Key) {
    match console.together() {
        Together::Rollback if matches!(console, Console::Gba) => {
            (Icon::Cable, Key::ModeLink, Key::ModeLinkHelp)
        }
        Together::Rollback if matches!(console, Console::Ds) => {
            (Icon::Wifi, Key::ModeDsWireless, Key::ModeDsWirelessHelp)
        }
        Together::Rollback => (Icon::Users, Key::ModeRollback, Key::ModeRollbackHelp),
        Together::Share => (Icon::Monitor, Key::ModeShare, Key::ModeShareHelp),
        Together::Lan => (Icon::Network, Key::ModeLan, Key::ModeLanHelp),
        Together::Adhoc => (Icon::Signal, Key::ModeAdhoc, Key::ModeAdhocHelp),
        Together::Alone => (Icon::User, Key::ModeAlone, Key::ModeAloneHelp),
    }
}

/// The way a console plays with friends, with its explanation on hover. On
/// one line, cut where its room ends.
fn mode_mark<'a>(ctx: &Ctx<'_>, console: Console, with_label: bool) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let (icon, name, help) = mode_look(console);
    let label = with_label.then(|| {
        truncate(lang.t(name))
            .size(ctx.frame.m.body)
            .color(color::TEXT_SOFT)
    });
    let content = row![icon.view(ICON, color::MUTED)]
        .push(label)
        .spacing(SPACE_SM)
        .align_y(Alignment::Center);
    explain_with(content, Some(icon), lang.t(name), lang.t(help), Position::Top)
}

/// Whether a member has an Overlan Play room open.
pub(crate) fn has_room(member: &Member) -> bool {
    member.online
        && member
            .hosting
            .as_ref()
            .is_some_and(|h| h.port == Some(overlan_lobby::ROOM_PORT))
}

/// A short line explaining why the play buttons are off.
fn busy_note<'a>(ctx: &Ctx<'_>, setup: Setup<'_>) -> Option<Element<'a, Msg>> {
    let key = if setup.running.is_some() {
        Key::PlayBusy
    } else if setup.unpacking {
        Key::PlayUnpacking
    } else if setup.preparing {
        Key::PlayPreparing
    } else {
        return None;
    };
    Some(note_line(ctx, ctx.lang.t(key)))
}

/// A short quiet line with an info mark, under the ways to play.
fn note_line<'a>(ctx: &Ctx<'_>, body: &str) -> Element<'a, Msg> {
    row![
        Icon::Info.view(ICON_SMALL, color::TEXT_2),
        wrapped(say::small(&ctx.frame.m, body.to_owned()))
    ]
    .spacing(7)
    .align_y(Alignment::Center)
    .into()
}

/// "Up to 4 players" for a game whose number is its console's top, "2 players"
/// for one whose number is known.
fn players_long(lang: Lang, game: &Game) -> String {
    let n = game.max_players().to_string();
    let key = if game.players.is_exact() {
        Key::PlayersExact
    } else {
        Key::PlayersUpToLong
    };
    lang.tf(key, &[("n", &n)])
}

/// A download size for people: whole megabytes, at least 1.
pub(crate) fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1024 * 1024).max(1))
}

/// The folder a picked path should be remembered as.
pub(crate) fn remembered(folder: Option<PathBuf>) -> Option<PathBuf> {
    folder.filter(|p| p.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(title: &str, console: Console) -> Game {
        Game {
            path: PathBuf::from(title),
            title: title.into(),
            console,
            size: 1,
            together: console.together(),
            archive: None,
            players: crate::play::players::Players::default(),
            extras: None,
            lichii: false,
        }
    }

    #[test]
    fn the_picker_starts_with_the_consoles_that_have_games() {
        let mut state = State::default();
        state.update(Msg::Event(Event::Scanned(vec![
            game("Zelda", Console::Snes),
            game("Emerald", Console::Gba),
        ])));
        assert_eq!(state.picks(), BTreeSet::from([Console::Snes, Console::Gba]));
        state.update(Msg::Pick(Console::Gba, false));
        state.update(Msg::Pick(Console::Nes, true));
        assert_eq!(state.picks(), BTreeSet::from([Console::Nes, Console::Snes]));
    }

    #[test]
    fn confirming_the_picker_installs_what_is_missing() {
        let mut state = State::default();
        state.installed.insert(Console::Snes);
        state.update(Msg::Pick(Console::Snes, true));
        state.update(Msg::Pick(Console::Gba, true));
        assert_eq!(
            state.update(Msg::ConfirmPicker),
            Some(Action::Play(vec![
                Request::Install(Console::Gba),
                Request::FinishSetup
            ]))
        );
    }

    #[test]
    fn confirming_an_untouched_picker_installs_the_consoles_it_shows_on() {
        let mut state = State::default();
        state.update(Msg::Event(Event::Scanned(vec![
            game("Zelda", Console::Snes),
            game("Emerald", Console::Gba),
        ])));
        assert_eq!(
            state.update(Msg::ConfirmPicker),
            Some(Action::Play(vec![
                Request::Install(Console::Snes),
                Request::Install(Console::Gba),
                Request::FinishSetup
            ]))
        );
    }

    #[test]
    fn the_inspector_follows_the_order_of_the_list() {
        let mut state = State::default();
        state.update(Msg::Event(Event::Scanned(vec![
            game("Zelda", Console::Snes),
            game("Contra", Console::Nes),
        ])));
        state.update(Msg::Sort(Sort::Console));
        assert_eq!(
            state.chosen_in(&state.shown()),
            Some(1),
            "the NES comes before the SNES"
        );
    }

    #[test]
    fn a_game_page_opens_follows_a_rescan_and_closes() {
        let mut state = State::default();
        state.update(Msg::Event(Event::Scanned(vec![
            game("Zelda", Console::Snes),
            game("Contra", Console::Nes),
        ])));
        state.update(Msg::Open(1));
        assert_eq!(state.open, Some(1));
        state.update(Msg::Event(Event::Scanned(vec![game("Contra", Console::Nes)])));
        assert_eq!(state.open, Some(0));
        state.update(Msg::Back);
        assert_eq!(state.open, None);
        state.update(Msg::Open(7));
        assert_eq!(state.open, None);
    }

    #[test]
    fn search_filter_and_order_pick_the_games_shown() {
        let mut state = State::default();
        state.update(Msg::Event(Event::Scanned(vec![
            game("Zelda", Console::Snes),
            game("Contra", Console::Nes),
            game("Mario Kart", Console::Snes),
        ])));
        assert_eq!(state.shown(), vec![1, 2, 0]);
        state.update(Msg::Filter(Some(Console::Snes)));
        assert_eq!(state.shown(), vec![2, 0]);
        state.update(Msg::Search("zel".into()));
        assert_eq!(state.shown(), vec![0]);
        state.update(Msg::Search(String::new()));
        state.update(Msg::Filter(None));
        state.update(Msg::Sort(Sort::Players));
        assert_eq!(state.shown(), vec![2, 0, 1]);
    }

    #[test]
    fn the_inspector_shows_the_first_game_until_one_is_chosen() {
        let mut state = State::default();
        assert_eq!(state.chosen_in(&state.shown()), None);
        state.update(Msg::Event(Event::Scanned(vec![
            game("Zelda", Console::Snes),
            game("Contra", Console::Nes),
        ])));
        assert_eq!(
            state.chosen_in(&state.shown()),
            Some(1),
            "the first of the list as ordered"
        );
        state.update(Msg::Open(0));
        assert_eq!(state.chosen_in(&state.shown()), Some(0));
        state.update(Msg::Back);
        state.update(Msg::Search("nothing like it".into()));
        assert!(
            state.chosen_in(&state.shown()).is_some(),
            "a search without results keeps a game"
        );
    }

    #[test]
    fn the_picker_looks_at_a_console_with_games_first() {
        let mut state = State::default();
        assert_eq!(state.looked_at(), None);
        state.update(Msg::Event(Event::Scanned(vec![game("Emerald", Console::Gba)])));
        assert_eq!(state.looked_at(), Some(Console::Gba));
        state.update(Msg::Look(Console::Wii));
        assert_eq!(state.looked_at(), Some(Console::Wii));
    }

    #[test]
    fn starting_sends_the_game() {
        let mut state = State::default();
        state.update(Msg::Event(Event::Scanned(vec![game("Zelda", Console::Snes)])));
        assert_eq!(
            state.update(Msg::Start(0, Way::Host)),
            Some(Action::Play(vec![Request::Start(
                Box::new(game("Zelda", Console::Snes)),
                Way::Host
            )]))
        );
        assert_eq!(state.update(Msg::Start(5, Way::Host)), None);
    }

    #[test]
    fn ps2_needs_its_bios_until_one_is_added() {
        let mut state = State::default();
        assert!(state.needs_bios(Console::Ps2));
        assert!(!state.needs_bios(Console::Snes));
        state.update(Msg::Event(Event::BiosAdded(Console::Ps2, "PAL v2.00".into())));
        assert!(!state.needs_bios(Console::Ps2));
    }

    #[test]
    fn the_switch_needs_its_files_until_they_are_set_up() {
        let mut state = State::default();
        assert!(state.switch_missing(Console::Switch).is_some());
        assert!(state.switch_missing(Console::Snes).is_none());
        state.installed.insert(Console::Switch);
        assert_eq!(readiness(&state, Console::Switch).1, Key::StatusNeedsSwitchFiles);
        state.update(Msg::Event(Event::SwitchStatus(switch::Status {
            keys: Some(0x13),
            firmware: None,
        })));
        assert_eq!(state.switch_missing(Console::Switch), Some(Missing::Firmware));
        assert_eq!(
            state.update(Msg::SetUpSwitch),
            Some(Action::Play(vec![Request::SetUpSwitch]))
        );
    }

    #[cfg(windows)]
    #[test]
    fn picking_an_emulator_changes_what_the_game_needs_and_is_kept() {
        let mut state = State::default();
        state.installed.insert(Console::Switch);
        state.switch.keys = Some(0x13);
        state.update(Msg::Event(Event::Scanned(vec![
            game("Kart", Console::Switch),
            game("Zelda", Console::Snes),
        ])));
        assert_eq!(
            state.update(Msg::Lichii(0, true)),
            Some(Action::Play(vec![Request::Lichii {
                key: "switch/kart".into(),
                on: true
            }]))
        );
        let kart = state.games[0].clone();
        assert_eq!(kart.runs_on(), Console::Switch2);
        assert_eq!(
            game_readiness(&state, &kart).1,
            Key::StatusNotInstalled,
            "Lichii is not here"
        );
        state.update(Msg::Lichii(0, false));
        assert_eq!(state.games[0], game("Kart", Console::Switch), "as it was");
        assert_eq!(state.update(Msg::Lichii(1, true)), None, "a SNES game has one");
    }

    #[test]
    fn sizes_round_up_to_whole_megabytes() {
        assert_eq!(megabytes(848_384), "1 MB");
        assert_eq!(megabytes(8_942_011), "9 MB");
    }
}
