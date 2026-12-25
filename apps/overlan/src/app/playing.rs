//! Overlan Play from the application: picking the games folder, scanning
//! it, installing consoles, starting the player and joining friends' games.
//!
//! Slow work (dialogs, scans, downloads, looking into a game room) runs off
//! the UI thread and comes back as a [`Message`].

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

use iced::Task;
use overlan_ipc::{Hosting, RequestKind};
use overlan_lobby::{Offer, Refusal};
use overlan_ui::widget::toast;

use super::{App, Message};
use crate::action::Purpose;
use crate::i18n::{Key, Lang};
use crate::play::bios::{self, BiosError};
use crate::play::catalog::Console;
use crate::play::close;
use crate::play::components::{self, InstallError};
use crate::play::covers;
use crate::play::join::{self, Choice, Pick};
use crate::play::launch::{self, Stopped, Way};
use crate::play::library::{self, Game};
use crate::play::settings::PlaySettings;
use crate::play::switch;
use crate::screen::play::choose;
use crate::screen::play::problem::{Fix, Problem};
use crate::screen::play::{self as screen, Event, Request};
use crate::validate::MAX_GAME_CHARS;

/// The game Overlan Play (or a Switch emulator) is running.
#[derive(Debug)]
pub(crate) struct Running {
    child: Child,
    pub(crate) title: String,
    /// Its room is announced to the network.
    pub(crate) hosting: bool,
    /// Since when the user wants it closed (from the app).
    stopping: Option<Instant>,
    /// It heard that it should close.
    asked: bool,
    /// Who is in the room, the host included (from the local room query).
    pub(crate) players: Vec<overlan_lobby::Member>,
    /// A room query is in flight.
    querying: bool,
    /// Room queries in a row without an answer.
    misses: u8,
    /// A Switch game in its emulator alone: the app keeps its session summary.
    pub(super) switch: Option<switch::session::Recorder>,
}

/// Unanswered room queries after which the list of players is dropped.
const ROOM_MISSES: u8 = 3;

/// How long a friend's room that does not answer is asked again: it is
/// announced a little before it opens.
const JOIN_PATIENCE: Duration = Duration::from_secs(8);
/// The wait before it is asked again.
const JOIN_AGAIN: Duration = Duration::from_secs(1);

/// The room this device announces while no game of this app runs: its game
/// may still be open, started by an earlier run of the app, or be gone.
#[derive(Debug, Default)]
pub(crate) struct RoomWatch {
    /// What this device announced before the last game (put back after it).
    before: Option<Hosting>,
    querying: bool,
    /// Queries in a row without an answer.
    misses: u8,
    /// The room answered the last query.
    open: bool,
}

/// Whether it is a room of Overlan Play's, not something the user typed.
fn is_play_room(hosting: &Hosting) -> bool {
    hosting.port == Some(overlan_lobby::ROOM_PORT)
}

impl Running {
    /// A game played without a room of Overlan's.
    pub(super) const fn new(child: Child, title: String) -> Self {
        Self {
            child,
            title,
            hosting: false,
            stopping: None,
            asked: false,
            players: Vec::new(),
            querying: false,
            misses: 0,
            switch: None,
        }
    }

    /// A Switch game in its emulator alone, whose summary the app keeps.
    pub(super) fn with_switch(mut self, recorder: switch::session::Recorder) -> Self {
        self.switch = Some(recorder);
        self
    }

    /// Closes the game politely, so that it saves; it is ended only when it
    /// is still there after [`close::GRACE`]. Called again until it is gone.
    fn close(&mut self, now: Instant) {
        let since = *self.stopping.get_or_insert(now);
        if now.duration_since(since) >= close::GRACE {
            tracing::warn!(game = %self.title, "the game did not close: ending it");
            let _ = self.child.kill();
        } else if !self.asked {
            self.asked = close::ask(&mut self.child);
        }
    }

    /// The room of `game` (a process id) answered who is in it, or could not
    /// be reached. A late answer for an earlier game says nothing of this one.
    fn heard(&mut self, game: u32, members: Option<Vec<overlan_lobby::Member>>) {
        if self.child.id() != game {
            return;
        }
        self.querying = false;
        if let Some(members) = members {
            self.players = members;
            self.misses = 0;
            return;
        }
        self.misses = self.misses.saturating_add(1);
        if self.misses == ROOM_MISSES {
            tracing::debug!("the game's room stopped answering");
            self.players.clear();
        }
    }
}

/// What of Overlan Play is in place on this PC, read at start-up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlayFound {
    installed: BTreeSet<Console>,
    /// Installed consoles whose emulator has a newer build: updated in the
    /// background (the earlier build serves meanwhile).
    outdated: Vec<Console>,
    /// Consoles with their BIOS in place, with a description of it.
    bios: BTreeMap<Console, String>,
    switch: switch::Status,
}

impl PlayFound {
    /// Reads it (blocking).
    fn read(data: &Path) -> Self {
        let outdated: Vec<Console> = Console::ALL
            .into_iter()
            .filter(|&c| components::is_outdated(data, c))
            .collect();
        for console in Console::ALL {
            components::tidy(data, console);
        }
        switch::lichii::clear_content(&switch::lichii::folder(data));
        Self {
            installed: Console::ALL
                .into_iter()
                .filter(|&c| components::is_installed(data, c) || outdated.contains(&c))
                .collect(),
            outdated,
            bios: Console::ALL
                .into_iter()
                .filter(|&c| c.bios_dir().is_some() && bios::is_ready(data, c))
                .map(|c| (c, bios::describe(data, c).unwrap_or_default()))
                .collect(),
            switch: switch::status(data),
        }
    }
}

/// Why joining a friend's game did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JoinError {
    Gone,
    Full,
    /// The game has started: nobody can join it any more.
    Started,
    /// The room speaks another version; `friend_newer` says whose Overlan
    /// is behind, when the room told.
    Version {
        friend_newer: Option<bool>,
    },
}

impl App {
    /// Scans the games folder at start-up and notes the installed consoles.
    /// The files are read off the UI thread (a BIOS is checked whole), so
    /// the window opens at once; the scan follows.
    pub(super) fn start_play(&mut self) -> Task<Message> {
        let Some(data) = self.play_data.clone() else {
            return self.scan_games();
        };
        Task::perform(blocking(move || PlayFound::read(&data)), |found| {
            Message::PlayFound(found.map(Box::new))
        })
    }

    /// What is in place was read: shown, then the games folder is scanned.
    pub(super) fn play_found(&mut self, found: Option<PlayFound>) -> Task<Message> {
        if let Some(found) = found {
            self.play.installed = found.installed;
            self.play.bios = found.bios;
            self.play
                .update(screen::Msg::Event(Event::SwitchStatus(found.switch)));
            if let Some(data) = self.play_data.clone() {
                let updates = found.outdated.into_iter().map(|console| {
                    let data = data.clone();
                    Task::perform(
                        blocking(move || components::install(&data, console)),
                        move |result| {
                            Message::PlayUpdated(console, result.unwrap_or(Err(InstallError::Disk)))
                        },
                    )
                });
                return Task::batch(updates.chain([self.scan_games()]));
            }
        }
        self.scan_games()
    }

    pub(super) fn play_request(&mut self, request: Request) -> Task<Message> {
        match request {
            Request::PickFolder => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .pick_folder()
                        .await
                        .map(|folder| folder.path().to_path_buf())
                },
                Message::FolderPicked,
            ),
            Request::PickGames => self.pick_games(),
            Request::PickGameFolder => self.pick_game_folder(),
            Request::CancelImport => self.cancel_import(),
            Request::Rescan => self.scan_games(),
            Request::Install(console) => self.install(console),
            Request::PickBios(console) => self.pick_bios(console),
            Request::SetUpSwitch => self.set_up_switch(None, None),
            // A console's emulator can be a large folder: removed off the UI
            // thread.
            Request::Remove(console) => {
                self.play.update(screen::Msg::Event(Event::Removed(console)));
                let Some(data) = self.play_data.clone() else {
                    return Task::none();
                };
                Task::future(blocking(move || {
                    if let Err(error) = components::remove(&data, console) {
                        tracing::warn!(%error, "cannot remove the component");
                    }
                }))
                .discard()
            }
            Request::Start(game, way) => self.start_game(&game, way),
            Request::Join { address } => self.join(address),
            Request::Stop => {
                if let Some(running) = &mut self.running {
                    running.close(Instant::now());
                }
                Task::none()
            }
            Request::Reveal(path) => {
                reveal(&path);
                Task::none()
            }
            Request::Players { key, players } => {
                self.set_players(key, players);
                Task::none()
            }
            Request::Lichii { key, on } => {
                self.set_lichii(key, on);
                Task::none()
            }
            Request::DisabledDlc(disabled) => {
                self.set_disabled_dlc(disabled);
                Task::none()
            }
            Request::FinishSetup => {
                self.prefs.play_picked = true;
                self.save_prefs();
                Task::none()
            }
        }
    }

    pub(super) fn folder_picked(&mut self, folder: Option<PathBuf>) -> Task<Message> {
        let Some(folder) = screen::remembered(folder) else {
            return Task::none();
        };
        self.prefs.games_dir = Some(folder);
        self.save_prefs();
        self.scan_games()
    }

    /// Keeps the number of players the user set for a game (or takes it
    /// back). The file is read again first: the player may have changed
    /// its own settings since this app loaded them.
    fn set_players(&mut self, key: String, players: Option<u8>) {
        let Some(data) = &self.play_data else {
            return;
        };
        let mut settings = PlaySettings::load(data);
        match players {
            Some(n) => settings.game_players.insert(key, n),
            None => settings.game_players.remove(&key),
        };
        if let Err(error) = settings.store(data) {
            tracing::warn!(%error, "cannot save the number of players");
        }
        self.play_settings.game_players = settings.game_players;
    }

    /// Keeps which emulator the user picked for a Switch game (the file is
    /// read again first, as for the number of players).
    fn set_lichii(&mut self, key: String, on: bool) {
        let Some(data) = &self.play_data else {
            return;
        };
        let mut settings = PlaySettings::load(data);
        if on {
            settings.lichii_games.insert(key);
        } else {
            settings.lichii_games.remove(&key);
        }
        if let Err(error) = settings.store(data) {
            tracing::warn!(%error, "cannot save the emulator of a game");
        }
        self.play_settings.lichii_games = settings.lichii_games;
    }

    /// Keeps the Switch DLCs the user switched off (the file is read again
    /// first, as for the number of players). Ryubing is told at the next
    /// start.
    fn set_disabled_dlc(&mut self, disabled: BTreeSet<String>) {
        if let Some(data) = &self.play_data {
            let mut settings = PlaySettings::load(data);
            settings.disabled_dlc.clone_from(&disabled);
            if let Err(error) = settings.store(data) {
                tracing::warn!(%error, "cannot save the DLCs switched off");
            }
        }
        self.play_settings.disabled_dlc = disabled;
    }

    pub(super) fn scan_games(&mut self) -> Task<Message> {
        let Some(folder) = self.prefs.games_dir.clone() else {
            return Task::none();
        };
        self.scan += 1;
        let scan = self.scan;
        self.play.update(screen::Msg::Event(Event::Scanning));
        let choices = self.play_settings.game_players.clone();
        let lichii = self.play_settings.lichii_games.clone();
        let data = self.play_data.clone();
        Task::perform(
            blocking(move || library::scan(&folder, data.as_deref(), &choices, &lichii)),
            move |games| Message::LibraryScanned(scan, games.unwrap_or_default()),
        )
    }

    /// Shows the scanned library and its covers. A scan that a later one
    /// overtook (another folder was picked) is ignored.
    pub(super) fn library_scanned(&mut self, scan: u64, games: Vec<Game>) -> Task<Message> {
        if scan != self.scan {
            return Task::none();
        }
        self.play.update(screen::Msg::Event(Event::Scanned(games)));
        self.load_covers()
    }

    /// Shows the covers already fetched and fetches the missing ones, when
    /// the user allows it.
    pub(super) fn load_covers(&mut self) -> Task<Message> {
        let Some(data) = self.play_data.clone() else {
            return Task::none();
        };
        if !self.prefs.covers {
            self.play.covers.clear();
            return Task::none();
        }
        let games: Vec<Game> = self
            .play
            .games
            .iter()
            .filter(|game| !self.play.covers.contains_key(&game.path))
            .cloned()
            .collect();
        if games.is_empty() {
            return Task::none();
        }
        Task::run(cover_lookups(&data, games), |(path, cover)| {
            Message::CoverFetched(path, Some(cover))
        })
    }

    fn install(&mut self, console: Console) -> Task<Message> {
        let Some(data) = self.play_data.clone() else {
            return self.show_toast(toast::Kind::Err, Key::PlayInstallFailedDisk);
        };
        if self.play.installing.contains(&console) {
            return Task::none();
        }
        self.play.update(screen::Msg::Event(Event::Installing(console)));
        Task::perform(
            blocking(move || components::install(&data, console)),
            move |result| Message::PlayInstalled(console, result.unwrap_or(Err(InstallError::Disk))),
        )
    }

    pub(super) fn installed(&mut self, console: Console, result: Result<(), InstallError>) -> Task<Message> {
        self.play
            .update(screen::Msg::Event(Event::Installed(console, result)));
        match result {
            Ok(()) => {
                if let Some((game, way)) = self.pending_start.take_if(|(game, _)| game.runs_on() == console) {
                    return self.start_game(&game, way);
                }
                let text = self.lang.tf(Key::PlayInstalled, &[("console", console.name())]);
                self.show_text_toast(toast::Kind::Ok, text)
            }
            Err(error) => {
                self.pending_start = None;
                let key = match error {
                    InstallError::Network => Key::PlayInstallFailedNetwork,
                    InstallError::Damaged => Key::PlayInstallFailedDamaged,
                    InstallError::Disk => Key::PlayInstallFailedDisk,
                };
                let title = self
                    .lang
                    .tf(Key::ProblemInstallTitle, &[("console", console.name())]);
                self.show_problem(Problem::new(title, self.lang.t(key)).fix(Fix::Install(console)))
            }
        }
    }

    /// Shows a problem with its fix (in place of any other).
    pub(super) fn show_problem(&mut self, problem: Problem) -> Task<Message> {
        self.problem = Some(problem);
        Task::none()
    }

    /// Does what a problem's button offers.
    pub(super) fn fix_problem(&mut self, fix: Fix) -> Task<Message> {
        match fix {
            Fix::Install(console) => self.install(console),
            Fix::PickBios(console) => self.pick_bios(console),
            Fix::SetUpSwitch => self.set_up_switch(None, None),
            Fix::InstallRuntime(setup) => {
                // Microsoft's own installer: it asks for the rights it needs
                // and shows how far it is.
                let started = std::process::Command::new(setup)
                    .args(["/install", "/passive", "/norestart"])
                    .spawn();
                match started {
                    Ok(_) => self.show_toast(toast::Kind::Info, Key::LichiiRuntimeRunning),
                    Err(error) => {
                        tracing::warn!(%error, "cannot run the installer of Lichii's libraries");
                        self.show_toast(toast::Kind::Err, Key::LichiiRuntimeFailed)
                    }
                }
            }
            Fix::AddGames => self.pick_games(),
            Fix::Retry(game, way) => self.start_game(&game, way),
            Fix::CheckUpdates => self.send(RequestKind::CheckForUpdates, Purpose::CheckUpdate),
        }
    }

    /// The BIOS is missing: say so, with the button that adds it.
    fn bios_problem(&mut self, console: Console) -> Task<Message> {
        let lang = self.lang;
        self.show_problem(
            Problem::new(
                lang.tf(Key::ProblemBiosTitle, &[("console", console.name())]),
                lang.tf(Key::BiosNeededText, &[("console", console.name())]),
            )
            .fix(Fix::PickBios(console)),
        )
    }

    /// The game could not start: why, the technical text and a retry.
    pub(super) fn start_problem(
        &mut self,
        game: Option<(&Game, Way)>,
        title: &str,
        error: &str,
    ) -> Task<Message> {
        let lang = self.lang;
        let mut problem = Problem::new(
            lang.tf(Key::ProblemStartTitle, &[("game", title)]),
            lang.t(Key::ProblemStartText),
        )
        .details(error);
        if let Some((game, way)) = game {
            problem = problem.fix(Fix::Retry(Box::new(game.clone()), way));
        }
        self.show_problem(problem)
    }

    /// Asks for the console's BIOS file and adds it.
    fn pick_bios(&mut self, console: Console) -> Task<Message> {
        let Some(data) = self.play_data.clone() else {
            return self.show_toast(toast::Kind::Err, Key::PlayInstallFailedDisk);
        };
        let title = self.lang.tf(Key::BiosPickTitle, &[("console", console.name())]);
        Task::perform(
            async move {
                let file = rfd::AsyncFileDialog::new()
                    .set_title(title)
                    // Windows matches any case; GTK only the one listed.
                    .add_filter(
                        "BIOS",
                        if cfg!(windows) {
                            &["bin", "zip"]
                        } else {
                            &["bin", "BIN", "zip", "ZIP"]
                        },
                    )
                    .pick_file()
                    .await?;
                let source = file.path().to_path_buf();
                let added = blocking(move || {
                    bios::import(&data, console, &source)
                        .map(|_| bios::describe(&data, console).unwrap_or_default())
                })
                .await;
                Some(added.unwrap_or(Err(BiosError::Disk)))
            },
            move |result| Message::BiosAdded(console, result),
        )
    }

    pub(super) fn bios_added(
        &mut self,
        console: Console,
        result: Option<Result<String, BiosError>>,
    ) -> Task<Message> {
        match result {
            None => Task::none(),
            Some(Ok(label)) => {
                self.play
                    .update(screen::Msg::Event(Event::BiosAdded(console, label)));
                let text = self.lang.tf(Key::BiosAdded, &[("console", console.name())]);
                self.show_text_toast(toast::Kind::Ok, text)
            }
            Some(Err(BiosError::NotBios)) => {
                let text = self.lang.tf(Key::BiosNotBios, &[("console", console.name())]);
                self.show_text_toast(toast::Kind::Err, text)
            }
            Some(Err(BiosError::Disk)) => self.show_toast(toast::Kind::Err, Key::PlayInstallFailedDisk),
        }
    }

    fn join(&mut self, address: IpAddr) -> Task<Message> {
        self.play
            .update(screen::Msg::Event(Event::Joining(Some(address))));
        self.join_until = Some(Instant::now() + JOIN_PATIENCE);
        self.look_into(address, Duration::ZERO)
    }

    /// Asks the room at `address`, after `wait`.
    fn look_into(&self, address: IpAddr, wait: Duration) -> Task<Message> {
        let games = self.play.games.clone();
        let data = self.play_data.clone().unwrap_or_default();
        let disabled = self.play_settings.disabled_dlc.clone();
        Task::perform(
            async move {
                tokio::time::sleep(wait).await;
                blocking(move || find_game(address, &games, &data, &disabled)).await
            },
            move |result| Message::JoinResolved(address, result.unwrap_or(Err(JoinError::Gone))),
        )
    }

    /// The friend's room answered: ask how to join it, or say why not.
    pub(super) fn join_resolved(
        &mut self,
        address: IpAddr,
        result: Result<Box<Choice>, JoinError>,
    ) -> Task<Message> {
        // A room that has just been announced may not be open yet.
        if matches!(result, Err(JoinError::Gone))
            && self.join_until.is_some_and(|until| Instant::now() < until)
            && self.announces_room(address)
        {
            return self.look_into(address, JOIN_AGAIN);
        }
        self.join_until = None;
        self.play.update(screen::Msg::Event(Event::Joining(None)));
        match result {
            Ok(choice) => {
                self.choosing = Some(*choice);
                Task::none()
            }
            Err(error) => {
                if let Some(problem) = join_problem(self.lang, &error) {
                    return self.show_problem(problem);
                }
                let key = match error {
                    JoinError::Full => Key::PlayJoinFull,
                    JoinError::Started => Key::PlayJoinStarted,
                    JoinError::Version { .. } | JoinError::Gone => Key::PlayJoinGone,
                };
                self.show_toast(toast::Kind::Err, key)
            }
        }
    }

    /// Whether the member at `address` still announces a room.
    fn announces_room(&self, address: IpAddr) -> bool {
        self.snapshot.as_ref().is_some_and(|s| {
            s.members
                .iter()
                .any(|m| IpAddr::V4(m.address) == address && screen::has_room(m))
        })
    }

    /// The user answered the box that asks how to join.
    pub(super) fn choose_message(&mut self, msg: choose::Msg) -> Task<Message> {
        match msg {
            choose::Msg::Close => {
                self.choosing = None;
                Task::none()
            }
            choose::Msg::AddGames => {
                self.choosing = None;
                self.pick_games()
            }
            choose::Msg::Pick(pick) => {
                let Some(choice) = self.choosing.take() else {
                    return Task::none();
                };
                match (pick, choice.game()) {
                    (Pick::Screen, _) if choice.screen.is_ok() => {
                        self.start_watching(choice.address, choice.title, choice.helper)
                    }
                    (Pick::Copy, Some(game)) => {
                        let game = game.clone();
                        self.start_game(&game, Way::Join(choice.address))
                    }
                    // A way that was off (the box does not offer a button).
                    _ => Task::none(),
                }
            }
        }
    }

    /// Whether a game is open: this app's, or one an earlier run of the app
    /// started, whose room still answers.
    pub(super) fn game_open(&self) -> bool {
        self.running.is_some() || (self.lone_room() && self.room.open)
    }

    pub(super) fn start_game(&mut self, game: &Game, way: Way) -> Task<Message> {
        if self.game_open() {
            return self.show_toast(toast::Kind::Err, Key::PlayBusy);
        }
        // A console not installed yet is installed first, then the game
        // opens (one press for the user).
        let console = game.runs_on();
        if !self.play.installed.contains(&console) && !launch::uses_builtin(game, way) {
            self.pending_start = Some((game.clone(), way));
            let text = self
                .lang
                .tf(Key::InstallingThenPlay, &[("console", console.name())]);
            let note = self.show_text_toast(toast::Kind::Info, text);
            return Task::batch([note, self.install(console)]);
        }
        // Known since start-up (and kept up to date): no file is read here.
        if self.play.needs_bios(game.console) {
            return self.bios_problem(game.console);
        }
        self.last_start = Some((game.clone(), way));
        // Switch games open in an emulator of their own (Ryubing finds the
        // other players itself: every way to start is the same).
        if game.console.is_switch() && game.archive.is_none() {
            return self.start_switch(game, way);
        }
        let (Some(player), Some(data)) = (launch::player(), self.play_data.clone()) else {
            return self.player_problem();
        };
        // A game in an archive starts from its unpacked copy.
        let unpacked;
        let game = match game.playable(&data) {
            Some(path) if game.archive.is_some() => {
                let (data, archive, file) = (data.clone(), game.path.clone(), path.clone());
                std::thread::spawn(move || {
                    if let Err(error) = crate::play::archive::free_copies(&data, &archive, &file) {
                        tracing::warn!(%error, "cannot free the space of a second copy");
                    }
                });
                unpacked = Game {
                    path,
                    archive: None,
                    ..game.clone()
                };
                &unpacked
            }
            Some(_) => game,
            None => return self.unpack(game, way, data),
        };
        if game.console.is_switch() {
            return self.start_switch(game, way);
        }
        let me = self.player_name();
        let child = match launch::start(
            &player,
            &data,
            game,
            way,
            launch::Player {
                name: &me,
                lang: self.lang,
                diagnostics: self.prefs.diagnostics,
                debug: self.prefs.debug,
                address: self.player_address(),
            },
        ) {
            Ok(child) => child,
            Err(error) => {
                tracing::warn!(%error, "cannot start Overlan Play");
                let retry = self.last_start.clone();
                return self.start_problem(
                    retry.as_ref().map(|(g, w)| (g, *w)),
                    &game.title,
                    &error.to_string(),
                );
            }
        };
        if matches!(way, Way::Host | Way::Share) {
            return self.run_hosted(child, &game.title);
        }
        self.running = Some(Running::new(child, game.title.clone()));
        Task::none()
    }

    /// Keeps `child` as the running game, whose room (on Overlan Play's
    /// usual port) is announced to the network while it runs.
    pub(super) fn run_hosted(&mut self, child: Child, title: &str) -> Task<Message> {
        let announced = self.snapshot.as_ref().and_then(|s| s.hosting.clone());
        // (An earlier game's room, not withdrawn yet, is not put back.)
        if !announced.as_ref().is_some_and(is_play_room) {
            self.room.before = announced;
        }
        self.running = Some(Running {
            hosting: true,
            ..Running::new(child, title.to_owned())
        });
        let room = Hosting {
            game: title.chars().take(MAX_GAME_CHARS).collect(),
            port: Some(overlan_lobby::ROOM_PORT),
        };
        self.send(
            RequestKind::SetHosting { hosting: Some(room) },
            Purpose::SetHosting,
        )
    }

    /// Starts the player to watch the screen of the room at `address`; with
    /// `helper`, a helper on the host's PC plays the seat.
    fn start_watching(&mut self, address: IpAddr, title: String, helper: bool) -> Task<Message> {
        if self.game_open() {
            return self.show_toast(toast::Kind::Err, Key::PlayBusy);
        }
        let (Some(player), Some(data)) = (launch::player(), self.play_data.clone()) else {
            return self.player_problem();
        };
        let me = self.player_name();
        self.last_start = None;
        match launch::watch(
            &player,
            &data,
            address,
            &title,
            helper,
            launch::Player {
                name: &me,
                lang: self.lang,
                diagnostics: self.prefs.diagnostics,
                debug: self.prefs.debug,
                address: None,
            },
        ) {
            Ok(child) => {
                self.running = Some(Running::new(child, title));
                Task::none()
            }
            Err(error) => {
                tracing::warn!(%error, "cannot start Overlan Play");
                self.start_problem(None, &title, &error.to_string())
            }
        }
    }

    /// Overlan Play is not next to the app.
    pub(super) fn player_problem(&mut self) -> Task<Message> {
        let lang = self.lang;
        self.show_problem(Problem::new(
            lang.t(Key::ProblemPlayerTitle),
            lang.t(Key::PlayMissingPlayer),
        ))
    }

    /// Notices when the game has closed.
    pub(super) fn play_tick(&mut self) -> Task<Message> {
        let Some(running) = &mut self.running else {
            return self.watch_room();
        };
        let stopped = match running.child.try_wait() {
            Ok(None) => {
                if running.stopping.is_some() {
                    running.close(Instant::now());
                }
                if let (Some(recorder), Some(snapshot)) = (running.switch.as_mut(), self.snapshot.as_ref()) {
                    recorder.sample(&snapshot.members);
                }
                // While a room is open, ask it who has taken a seat.
                if running.hosting && !running.querying {
                    running.querying = true;
                    let game = running.child.id();
                    return Task::perform(
                        blocking(|| {
                            let room = overlan_lobby::room_address(IpAddr::V4(Ipv4Addr::LOCALHOST));
                            overlan_lobby::query(room).ok().map(|offer| offer.members)
                        }),
                        move |members| Message::RoomMembers(game, members.flatten()),
                    );
                }
                return Task::none();
            }
            // Closed from the app. The player's 1 still counts: it could not
            // write the save (ending it gives 1 as well, on Windows).
            Ok(Some(status))
                if running
                    .stopping
                    .is_some_and(|since| status.code() != Some(1) || since.elapsed() >= close::GRACE) =>
            {
                Stopped::Done
            }
            Ok(Some(status)) => Stopped::from_code(status.code()),
            Err(_) => Stopped::Done,
        };
        let Some(running) = self.running.take() else {
            return Task::none();
        };
        tracing::info!(game = %running.title, ?stopped, "Overlan Play closed");
        let mut tasks = Vec::new();
        if let Some(data) = self.play_data.clone() {
            tasks.push(
                Task::future(blocking(move || {
                    switch::lichii::clear_content(&switch::lichii::folder(&data));
                }))
                .discard(),
            );
        }
        // (With the service away, `watch_room` withdraws it once it is back.)
        if running.hosting && self.handle.is_some() {
            tasks.push(self.send(
                RequestKind::SetHosting {
                    hosting: self.room.before.clone(),
                },
                Purpose::SetHosting,
            ));
        }
        if let Some(recorder) = running.switch {
            tasks.push(self.keep_switch_session(recorder));
        }
        let log = self.play_data.as_deref().and_then(log_tail);
        let retry = self.last_start.take();
        match stopped_problem(self.lang, stopped, &running.title, retry, log) {
            Told::Nothing => {}
            Told::Toast(key) => tasks.push(self.show_toast(toast::Kind::Err, key)),
            Told::Problem(problem) => tasks.push(self.show_problem(*problem)),
        }
        Task::batch(tasks)
    }

    /// The local room answered who is in it (or could not be reached).
    pub(super) fn room_members(
        &mut self,
        game: u32,
        members: Option<Vec<overlan_lobby::Member>>,
    ) -> Task<Message> {
        if let Some(running) = &mut self.running {
            running.heard(game, members);
        }
        Task::none()
    }

    /// Whether this device announces a room of Overlan Play's while this app
    /// runs no game: an earlier run of the app started it, or it ended while
    /// the service was away.
    pub(super) fn lone_room(&self) -> bool {
        self.running.is_none()
            && self.handle.is_some()
            && self
                .snapshot
                .as_ref()
                .and_then(|s| s.hosting.as_ref())
                .is_some_and(is_play_room)
    }

    /// Asks a room announced without a game of this app whether it is still
    /// open ([`Self::room_checked`]).
    pub(super) fn watch_room(&mut self) -> Task<Message> {
        if self.room.querying || !self.lone_room() {
            return Task::none();
        }
        self.room.querying = true;
        Task::perform(
            blocking(|| {
                let room = overlan_lobby::room_address(IpAddr::V4(Ipv4Addr::LOCALHOST));
                !matches!(overlan_lobby::query(room), Err(overlan_lobby::Error::Io(_)))
            }),
            |open| Message::RoomChecked(open.unwrap_or(false)),
        )
    }

    /// The announced room answered, or did not: after a few times without an
    /// answer its game is gone, and the announcement is withdrawn.
    pub(super) fn room_checked(&mut self, open: bool) -> Task<Message> {
        self.room.querying = false;
        self.room.open = open;
        if open || !self.lone_room() {
            self.room.misses = 0;
            return Task::none();
        }
        self.room.misses += 1;
        if self.room.misses < ROOM_MISSES || self.pending.any(|p| *p == Purpose::SetHosting) {
            return Task::none();
        }
        self.room.misses = 0;
        tracing::info!("the announced room is gone: withdrawing it");
        let hosting = self.room.before.clone();
        self.send(RequestKind::SetHosting { hosting }, Purpose::SetHosting)
    }

    /// Unpacks an archived game (once), then starts it.
    fn unpack(&mut self, game: &Game, way: Way, data: PathBuf) -> Task<Message> {
        if self.unpacking {
            return self.show_toast(toast::Kind::Info, Key::PlayUnpacking);
        }
        self.unpacking = true;
        let text = self.lang.tf(Key::PlayUnpackingGame, &[("game", &game.title)]);
        let toast = self.show_text_toast(toast::Kind::Info, text);
        let game = game.clone();
        let work = {
            let game = game.clone();
            move || match &game.archive {
                Some(inside) => crate::play::archive::unpack(&data, &game.path, inside)
                    .inspect(|file| {
                        if game.console.is_switch() {
                            switch::content::is_switch2(&data, file);
                        }
                    })
                    .map_err(|e| e.to_string()),
                None => Ok(game.path.clone()),
            }
        };
        let unpack = Task::perform(blocking(work), move |result| {
            Message::GameUnpacked(
                Box::new(game.clone()),
                way,
                result.unwrap_or_else(|| Err("stopped".to_owned())),
            )
        });
        Task::batch([toast, unpack])
    }

    pub(super) fn game_unpacked(
        &mut self,
        game: Game,
        way: Way,
        result: Result<PathBuf, String>,
    ) -> Task<Message> {
        self.unpacking = false;
        match result {
            Ok(path) => {
                let mut game = Game {
                    path,
                    archive: None,
                    ..game
                };
                // Inside its archive a Switch 2 game looked like a Switch one
                // (looked at while it was unpacked: no file is read here).
                if game.console == Console::Switch
                    && cfg!(windows)
                    && self
                        .play_data
                        .as_deref()
                        .is_some_and(|data| switch::content::is_switch2(data, &game.path))
                {
                    game.console = Console::Switch2;
                    game.together = game.console.together();
                }
                self.start_game(&game, way)
            }
            Err(error) => {
                tracing::warn!(%error, "cannot unpack the game");
                let lang = self.lang;
                let problem = Problem::new(
                    lang.tf(Key::ProblemUnpackTitle, &[("game", &game.title)]),
                    lang.t(Key::PlayUnpackFailed),
                )
                .details(error)
                .fix(Fix::Retry(Box::new(game), way));
                self.show_problem(problem)
            }
        }
    }

    /// This PC's address in the Overlan network, while connected.
    pub(super) fn player_address(&self) -> Option<IpAddr> {
        self.snapshot
            .as_ref()
            .and_then(|s| s.me.as_ref())
            .map(|me| IpAddr::V4(me.address))
    }

    /// This user's name in the network, shown to the other players.
    pub(super) fn player_name(&self) -> String {
        self.snapshot
            .as_ref()
            .and_then(|s| s.me.as_ref())
            .map(|me| me.name.clone())
            .unwrap_or_default()
    }

    pub(super) fn play_setup(&self) -> screen::Setup<'_> {
        screen::Setup {
            folder: self.prefs.games_dir.as_deref(),
            picked: self.prefs.play_picked,
            running: self.running.as_ref().map(|r| (r.title.as_str(), r.hosting)),
            unpacking: self.unpacking,
            preparing: self.preparing,
            online: self.status() == Some(overlan_ipc::Status::Connected),
        }
    }
}

/// Shows `path` in the system's file manager.
pub(super) fn reveal(path: &Path) {
    #[cfg(windows)]
    let result = {
        let mut select = std::ffi::OsString::from("/select,");
        select.push(path.as_os_str());
        std::process::Command::new("explorer").arg(select).spawn()
    };
    #[cfg(not(windows))]
    let result = std::process::Command::new("xdg-open")
        .arg(path.parent().unwrap_or(path))
        .spawn();
    if let Err(error) = result {
        tracing::warn!(%error, "cannot open the file manager");
    }
}

/// Looks into the member's room: the ways to join it, and which of them
/// work with the games in this library.
fn find_game(
    address: IpAddr,
    games: &[Game],
    data: &Path,
    disabled: &BTreeSet<String>,
) -> Result<Box<Choice>, JoinError> {
    let offer = overlan_lobby::query(overlan_lobby::room_address(address)).map_err(|error| match error {
        overlan_lobby::Error::Refused(Refusal::Version) => JoinError::Version { friend_newer: None },
        overlan_lobby::Error::Refused(Refusal::Full) => JoinError::Full,
        overlan_lobby::Error::Refused(Refusal::Started) => JoinError::Started,
        _ => JoinError::Gone,
    })?;
    if offer.version != overlan_lobby::VERSION {
        return Err(JoinError::Version {
            friend_newer: Some(offer.version > overlan_lobby::VERSION),
        });
    }
    if let Some(error) = no_seat(&offer) {
        return Err(error);
    }
    let found = join::find_local_copy(&offer, games, data);
    Ok(Box::new(Choice::new(address, &offer, found, disabled)))
}

/// Why the room has no seat for this player, if it has none.
fn no_seat(offer: &Offer) -> Option<JoinError> {
    // A started game that goes on from a saved state takes players back, but
    // only as many as it started with: with players missing, it is not full.
    if offer.started && (!offer.rejoin || (!offer.open && offer.players < offer.max_players)) {
        return Some(JoinError::Started);
    }
    (!offer.open).then_some(JoinError::Full)
}

/// A friend's room that refuses, when there is something to do about it.
pub(crate) fn join_problem(lang: Lang, error: &JoinError) -> Option<Problem> {
    let title = lang.t(Key::ProblemJoinTitle);
    match error {
        JoinError::Version {
            friend_newer: Some(false),
        } => Some(Problem::new(title, lang.t(Key::PlayJoinFriendOlder))),
        JoinError::Version { friend_newer } => {
            let text = if friend_newer.is_some() {
                Key::PlayJoinFriendNewer
            } else {
                Key::PlayJoinVersion
            };
            Some(Problem::new(title, lang.t(text)).fix(Fix::CheckUpdates))
        }
        JoinError::Full | JoinError::Started | JoinError::Gone => None,
    }
}

/// How the end of a game is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Told {
    Nothing,
    /// Nothing to fix: a note.
    Toast(Key),
    Problem(Box<Problem>),
}

/// What to tell when Overlan Play stopped (its exit code, see
/// [`Stopped`]): `retry` is how the game was started, `log` the end of its
/// log.
pub(crate) fn stopped_problem(
    lang: Lang,
    stopped: Stopped,
    title: &str,
    retry: Option<(Game, Way)>,
    log: Option<String>,
) -> Told {
    let join = lang.t(Key::ProblemJoinTitle);
    match stopped {
        Stopped::Done => Told::Nothing,
        Stopped::Full => Told::Toast(Key::PlayJoinFull),
        Stopped::Started => Told::Toast(Key::PlayJoinStarted),
        Stopped::Unreachable => Told::Toast(Key::PlayJoinGone),
        Stopped::Version | Stopped::DifferentCore => Told::Problem(Box::new(
            Problem::new(join, lang.t(Key::PlayJoinVersion)).fix(Fix::CheckUpdates),
        )),
        Stopped::DifferentGame => Told::Problem(Box::new(
            Problem::new(join, lang.t(Key::ProblemDifferentText)).fix(Fix::AddGames),
        )),
        Stopped::Failed => {
            let mut problem = Problem::new(
                lang.tf(Key::ProblemCrashTitle, &[("game", title)]),
                lang.t(Key::ProblemCrashText),
            )
            .details(log.unwrap_or_default());
            if let Some((game, way)) = retry {
                problem = problem.fix(Fix::Retry(Box::new(game), way));
            }
            Told::Problem(Box::new(problem))
        }
    }
}

/// The last lines of Overlan Play's log, for the details of a crash.
fn log_tail(data: &Path) -> Option<String> {
    const LINES: usize = 25;
    let text = std::fs::read_to_string(data.join("logs").join("overlan-play.log")).ok()?;
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(LINES);
    Some(lines[start..].join("\n"))
}

/// How many covers are looked up at the same time.
const COVER_WORKERS: usize = 4;

/// The covers of `games`, as they are found: those already on disk, then
/// those fetched. The disk checks and downloads run on a few threads of
/// their own, so neither a large library nor a slow network holds up the
/// window, and the collection gets a handful of requests at a time.
fn cover_lookups(
    data: &Path,
    games: Vec<Game>,
) -> iced::futures::channel::mpsc::UnboundedReceiver<(PathBuf, covers::Cover)> {
    let (sender, receiver) = iced::futures::channel::mpsc::unbounded();
    let queue = std::sync::Arc::new(std::sync::Mutex::new(games.into_iter()));
    for _ in 0..COVER_WORKERS {
        let (queue, sender, data) = (queue.clone(), sender.clone(), data.to_path_buf());
        std::thread::spawn(move || {
            loop {
                let next = queue.lock().ok().and_then(|mut games| games.next());
                let Some(game) = next else { break };
                let cover = if let Some(cover) = covers::cached(&data, &game) {
                    Some(cover)
                } else if covers::wanted(&data, &game) {
                    match covers::fetch(&data, &game) {
                        Ok(cover) => Some(cover),
                        Err(covers::CoverError::Failed(error)) => {
                            tracing::debug!(%error, "cannot fetch a cover");
                            None
                        }
                        Err(covers::CoverError::Missing) => None,
                    }
                } else {
                    None
                };
                // Nobody listens any more (the window closed): stop.
                if let Some(cover) = cover
                    && sender.unbounded_send((game.path, cover)).is_err()
                {
                    break;
                }
            }
        });
    }
    receiver
}

/// Runs `work` on the blocking thread pool.
pub(super) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::net::Ipv4Addr;

    use overlan_lobby::{Mode, Room, Table};

    use super::*;

    #[test]
    fn the_player_list_follows_this_game_and_goes_when_its_room_is_silent() {
        let child = std::env::current_exe()
            .and_then(|exe| {
                std::process::Command::new(exe)
                    .arg("--list")
                    .stdout(std::process::Stdio::null())
                    .spawn()
            })
            .unwrap_or_else(|error| panic!("a child process: {error}"));
        let game = child.id();
        let mut running = Running::new(child, "Game".into());
        let member = |name: &str| overlan_lobby::Member {
            player: 2,
            name: name.into(),
            screen: false,
        };
        running.querying = true;
        running.heard(game.wrapping_add(1), Some(vec![member("Old")]));
        assert!(running.players.is_empty(), "another game's answer");
        assert!(running.querying, "this game's query is still out");
        running.heard(game, Some(vec![member("Lena")]));
        assert!(!running.querying);
        for _ in 1..ROOM_MISSES {
            running.heard(game, None);
        }
        assert_eq!(running.players, [member("Lena")], "a short silence keeps it");
        running.heard(game, None);
        assert!(running.players.is_empty(), "a silent room has no players");
        let _ = running.child.wait();
    }

    #[test]
    fn a_version_mismatch_says_whose_overlan_is_behind() {
        let older = join_problem(
            Lang::En,
            &JoinError::Version {
                friend_newer: Some(false),
            },
        );
        let older = older.unwrap_or_else(|| panic!("a problem"));
        assert!(older.body.contains("older"), "{}", older.body);
        assert_eq!(older.fix, None, "only the friend can fix it");
        let newer = join_problem(
            Lang::En,
            &JoinError::Version {
                friend_newer: Some(true),
            },
        );
        let newer = newer.unwrap_or_else(|| panic!("a problem"));
        assert!(newer.body.contains("newer"), "{}", newer.body);
        assert_eq!(newer.fix, Some(Fix::CheckUpdates));
        let unknown = join_problem(Lang::En, &JoinError::Version { friend_newer: None });
        assert_eq!(unknown.map(|p| p.fix), Some(Some(Fix::CheckUpdates)));
    }

    fn game() -> Game {
        Game {
            path: PathBuf::from("Kart.sfc"),
            title: "Kart".into(),
            console: Console::Snes,
            size: 4,
            together: Console::Snes.together(),
            archive: None,
            players: crate::play::players::Players::default(),
            extras: None,
            lichii: false,
        }
    }

    #[test]
    fn a_crash_offers_to_start_the_game_again_with_its_log() {
        let told = stopped_problem(
            Lang::Es,
            Stopped::Failed,
            "Kart",
            Some((game(), Way::Host)),
            Some("boom".into()),
        );
        let Told::Problem(problem) = told else {
            panic!("a problem");
        };
        assert_eq!(problem.title, "Kart se cerr\u{f3} por un error");
        assert_eq!(problem.details.as_deref(), Some("boom"));
        assert_eq!(problem.fix, Some(Fix::Retry(Box::new(game()), Way::Host)));
        assert_eq!(
            stopped_problem(Lang::Es, Stopped::Done, "Kart", None, None),
            Told::Nothing
        );
        assert_eq!(
            stopped_problem(Lang::Es, Stopped::Full, "Kart", None, None),
            Told::Toast(Key::PlayJoinFull)
        );
    }

    #[test]
    fn refusals_offer_what_fixes_them() {
        let version = stopped_problem(Lang::En, Stopped::Version, "Kart", None, None);
        assert!(matches!(version, Told::Problem(p) if p.fix == Some(Fix::CheckUpdates)));
        let different = stopped_problem(Lang::En, Stopped::DifferentGame, "Kart", None, None);
        assert!(matches!(different, Told::Problem(p) if p.fix == Some(Fix::AddGames)));
        assert_eq!(join_problem(Lang::Es, &JoinError::Full), None);
    }

    #[test]
    fn joining_finds_the_local_copy_of_the_offered_game() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("overlan-join-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("Kart.sfc"), b"kart")?;
        std::fs::write(dir.join("Other.sfc"), b"else")?;
        let games = library::scan(&dir, None, &BTreeMap::new(), &BTreeSet::new());
        let table = Table {
            title: "Super Mario Kart".into(),
            console: Some("snes".into()),
            game: overlan_lobby::fingerprint(&dir.join("Kart.sfc"))?,
            size: 4,
            core: "core".into(),
            mode: Mode::Rollback,
            udp_port: 7310,
            delay: 2,
            options: BTreeMap::new(),
            seats: 1,
            host_name: "Jean".into(),
            screens: false,
            content: None,
        };
        let room = Room::open(overlan_lobby::ROOM_PORT, table)?;
        let local = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let found = find_game(local, &games, &dir, &BTreeSet::new());
        assert!(matches!(&found, Ok(c) if c.game().is_some_and(|g| g.title == "Kart")));
        // An older host: watching is shown, off, and says why.
        assert!(matches!(&found, Ok(c) if c.screen == Err(join::Unavailable::FriendOld)));
        let lacking = find_game(local, &games[..0], &dir, &BTreeSet::new());
        assert!(matches!(&lacking, Ok(c) if c.game().is_none() && c.title == "Super Mario Kart"));
        drop(room);
        std::fs::remove_dir_all(&dir)
    }

    // ---- the announced room, closing and joining, through the app ----

    use overlan_ipc::{Request as ServiceRequest, Status};
    use tokio::sync::mpsc::UnboundedReceiver;

    use crate::app::snapshots::{app_with, member, snapshot};
    use crate::ipc::{self, Handle};

    fn play_room() -> Hosting {
        Hosting {
            game: "Kart".into(),
            port: Some(overlan_lobby::ROOM_PORT),
        }
    }

    /// An app whose device announces `hosting`, and what it asks the service.
    fn announcing(hosting: Option<Hosting>) -> (App, UnboundedReceiver<ServiceRequest>) {
        let mut state = snapshot(Status::Connected);
        state.hosting = hosting;
        let mut app = app_with(Lang::En, Some(state));
        let (handle, service) = Handle::detached();
        app.handle = Some(handle);
        (app, service)
    }

    /// The rooms the service was told to announce.
    fn announced(service: &mut UnboundedReceiver<ServiceRequest>) -> Vec<Option<Hosting>> {
        std::iter::from_fn(|| service.try_recv().ok())
            .filter_map(|request| match request.command {
                RequestKind::SetHosting { hosting } => Some(hosting),
                _ => None,
            })
            .collect()
    }

    fn toast_text(app: &App) -> Option<&str> {
        app.toast.as_ref().map(|t| t.text.as_str())
    }

    fn ended_child() -> Child {
        let mut child = std::env::current_exe()
            .and_then(|exe| {
                std::process::Command::new(exe)
                    .arg("--list")
                    .stdout(std::process::Stdio::null())
                    .spawn()
            })
            .unwrap_or_else(|error| panic!("a child process: {error}"));
        let _ = child.wait();
        child
    }

    #[tokio::test]
    async fn a_room_that_still_answers_stays_announced_and_blocks_a_second_game() {
        // The app was closed and opened again while its game went on.
        let (mut app, mut service) = announcing(None);
        let mut state = snapshot(Status::Connected);
        state.hosting = Some(play_room());
        app.snapshot = None;
        drop(app.apply_snapshot(state));
        for _ in 0..5 {
            drop(app.update(Message::RoomChecked(true)));
        }
        assert_eq!(announced(&mut service), [], "friends still see the room");
        drop(app.start_game(&game(), Way::Host));
        assert_eq!(toast_text(&app), Some(Lang::En.t(Key::PlayBusy)));
        // The game ends: its room goes, and another game may start.
        for _ in 0..ROOM_MISSES {
            assert_eq!(announced(&mut service), [], "a short silence keeps it");
            drop(app.update(Message::RoomChecked(false)));
        }
        assert_eq!(announced(&mut service), [None]);
        assert!(!app.game_open());
    }

    #[tokio::test]
    async fn a_game_that_ended_while_the_service_was_away_is_withdrawn_afterwards() {
        let typed = Hosting {
            game: "Minecraft".into(),
            port: Some(25_565),
        };
        let (mut app, mut service) = announcing(Some(typed.clone()));
        drop(app.run_hosted(ended_child(), "Kart"));
        assert_eq!(announced(&mut service), [Some(play_room())]);
        if let Some(state) = &mut app.snapshot {
            state.hosting = Some(play_room());
        }
        drop(app.update(Message::Ipc(ipc::Event::Disconnected(ipc::LinkIssue::NotRunning))));
        drop(app.update(Message::PlayTick));
        assert!(app.running.is_none(), "the game closed");
        let (handle, mut service) = Handle::detached();
        drop(app.update(Message::Ipc(ipc::Event::Connected(handle))));
        for _ in 0..ROOM_MISSES {
            drop(app.update(Message::PlayTick));
            drop(app.update(Message::RoomChecked(false)));
        }
        assert_eq!(
            announced(&mut service),
            [Some(typed)],
            "what was announced before is back"
        );
    }

    #[test]
    fn an_earlier_scan_does_not_replace_the_latest_one() {
        let mut app = app_with(Lang::En, None);
        app.prefs.games_dir = Some(PathBuf::from("a"));
        drop(app.scan_games());
        let first = app.scan;
        app.prefs.games_dir = Some(PathBuf::from("b"));
        drop(app.scan_games());
        let latest = Game {
            title: "Latest".into(),
            ..game()
        };
        drop(app.update(Message::LibraryScanned(app.scan, vec![latest])));
        drop(app.update(Message::LibraryScanned(first, vec![game()])));
        let titles: Vec<&str> = app.play.games.iter().map(|g| g.title.as_str()).collect();
        assert_eq!(titles, ["Latest"]);
    }

    #[tokio::test]
    async fn a_friends_room_is_asked_again_while_it_is_still_announced() {
        let address = Ipv4Addr::new(10, 77, 0, 9);
        let (mut app, _service) = announcing(None);
        if let Some(state) = &mut app.snapshot {
            state.members = vec![overlan_ipc::Member {
                address,
                hosting: Some(play_room()),
                ..member(0, "Lena", true)
            }];
        }
        let address = IpAddr::V4(address);
        drop(app.play_request(Request::Join { address }));
        drop(app.update(Message::JoinResolved(address, Err(JoinError::Gone))));
        assert_eq!(toast_text(&app), None, "still trying");
        assert!(app.play.busy(), "the button still turns");
        if let Some(state) = &mut app.snapshot {
            state.members[0].hosting = None;
        }
        drop(app.update(Message::JoinResolved(address, Err(JoinError::Gone))));
        assert_eq!(toast_text(&app), Some(Lang::En.t(Key::PlayJoinGone)));
        assert!(!app.play.busy());
    }

    #[test]
    fn a_game_that_started_with_players_missing_is_not_called_full() {
        let offer = |players, started, rejoin, open| Offer {
            title: "Kart".into(),
            console: None,
            game: String::new(),
            size: 0,
            core: String::new(),
            mode: Mode::Rollback,
            open,
            version: overlan_lobby::VERSION,
            players,
            max_players: 5,
            started,
            members: Vec::new(),
            rejoin,
            screens: false,
            content: None,
        };
        assert_eq!(no_seat(&offer(2, true, true, false)), Some(JoinError::Started));
        assert_eq!(no_seat(&offer(5, true, true, false)), Some(JoinError::Full));
        assert_eq!(no_seat(&offer(5, false, false, false)), Some(JoinError::Full));
        assert_eq!(no_seat(&offer(2, true, false, false)), Some(JoinError::Started));
        assert_eq!(no_seat(&offer(2, true, true, true)), None);
        assert_eq!(no_seat(&offer(2, false, false, true)), None);
    }

    /// A game that runs `script`, once it says it is ready.
    #[cfg(unix)]
    fn scripted(name: &str, script: &str, input: std::process::Stdio) -> (Running, PathBuf) {
        let dir = std::env::temp_dir().join(format!("overlan-close-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let child = std::process::Command::new("sh")
            .args(["-c", script])
            .current_dir(&dir)
            .stdin(input)
            .spawn()
            .unwrap_or_else(|e| panic!("sh: {e}"));
        wait_until("the game to open", || dir.join("ready").exists());
        (Running::new(child, "Kart".into()), dir)
    }

    #[cfg(unix)]
    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn close_game_lets_the_game_save_first() {
        use std::process::Stdio;
        let by_signal = "trap 'echo x > saved; exit 0' TERM; : > ready; while :; do sleep 0.02; done";
        // One that shares another program's window has none of its own: it
        // reads its input.
        let by_line = ": > ready; read line; [ \"$line\" = close ] && echo x > saved";
        for (name, script, input) in [
            ("signal", by_signal, Stdio::null()),
            ("line", by_line, Stdio::piped()),
        ] {
            let (running, dir) = scripted(name, script, input);
            let mut app = app_with(Lang::En, None);
            app.running = Some(running);
            drop(app.play_request(Request::Stop));
            wait_until("the game to close", || {
                drop(app.play_tick());
                app.running.is_none()
            });
            assert!(dir.join("saved").exists(), "{name}: ended before it saved");
            assert_eq!(app.problem, None, "{name}: closing it is no crash");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_game_that_could_not_save_as_it_closed_says_so() {
        // The player ends with 1 when it could not write the save.
        let script = "trap 'exit 1' TERM; : > ready; while :; do sleep 0.02; done";
        let (running, dir) = scripted("unsaved", script, std::process::Stdio::null());
        let mut app = app_with(Lang::En, None);
        app.running = Some(running);
        drop(app.play_request(Request::Stop));
        wait_until("the game to close", || {
            drop(app.play_tick());
            app.running.is_none()
        });
        assert!(app.problem.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_game_that_does_not_close_is_ended_after_the_grace() {
        let script = "trap '' TERM; : > ready; while :; do sleep 0.02; done";
        let (mut running, dir) = scripted("deaf", script, std::process::Stdio::null());
        let now = Instant::now();
        running.close(now);
        running.close(now + close::GRACE.saturating_sub(Duration::from_millis(1)));
        std::thread::sleep(Duration::from_millis(100));
        assert!(matches!(running.child.try_wait(), Ok(None)), "it has its time");
        running.close(now + close::GRACE);
        wait_until("the game to end", || {
            !matches!(running.child.try_wait(), Ok(None))
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
