//! The Switch and the Switch 2 from the application: setting up the user's
//! keys and firmware, and starting a game in Ryubing or in Lichii.
//!
//! Setting up looks in the games folder first and asks with a file dialog
//! only for what it does not find. Starting checks the game against the
//! keys, prepares the emulator's configuration (both off the UI thread; a
//! program is run briefly to list the controllers) and then opens the game.

use std::path::{Path, PathBuf};

use iced::Task;
use overlan_ui::widget::toast;

use super::playing::{Running, blocking};
use super::{App, Message};
use crate::i18n::{Key, Lang};
use crate::play::catalog::Console;
use crate::play::components;
use crate::play::launch::{self, Way};
use crate::play::library::Game;
use crate::play::switch::content::{self, UpdateError};
use crate::play::switch::firmware::FirmwareError;
use crate::play::switch::keys::KeysError;
use crate::play::switch::{self, GameError, Missing, Setup, SetupError, lichii, ryubing, session};
use crate::screen::play::problem::{Fix, Problem};
use crate::screen::play::{self as screen, Event};

/// A file the Switch set-up asked the user for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SwitchFile {
    Keys,
    Firmware,
}

/// Why a Switch game did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SwitchStartError {
    Game(GameError),
    /// The game's update cannot be played.
    Update(UpdateError),
    /// The emulator's folder could not be prepared.
    Disk(String),
}

/// A game made ready to start: for a shared one in Lichii, the port of the
/// friends' controllers.
pub(crate) type SwitchReady = Option<u16>;

impl App {
    /// Notes what the Switch has of the user's files.
    pub(super) fn load_switch(&mut self) {
        if let Some(data) = &self.play_data {
            let status = switch::status(data);
            self.play.update(screen::Msg::Event(Event::SwitchStatus(status)));
        }
    }

    /// Puts the keys and firmware in place: `keys` and `firmware` are files
    /// the user picked; what is not given is looked for in the games folder.
    pub(super) fn set_up_switch(
        &mut self,
        keys: Option<PathBuf>,
        firmware: Option<PathBuf>,
    ) -> Task<Message> {
        let Some(data) = self.play_data.clone() else {
            return self.show_toast(toast::Kind::Err, Key::PlayInstallFailedDisk);
        };
        self.play.update(screen::Msg::Event(Event::SettingUpSwitch(true)));
        let games = self.prefs.games_dir.clone();
        Task::perform(
            blocking(move || {
                let result = switch::set_up(&data, games.as_deref(), keys, firmware);
                (switch::status(&data), result)
            }),
            |outcome| {
                let (status, result) = outcome
                    .unwrap_or_else(|| (switch::Status::default(), Err(SetupError::Keys(KeysError::Disk))));
                Message::SwitchSetUp(Box::new(status), result)
            },
        )
    }

    pub(super) fn switch_set_up(
        &mut self,
        status: switch::Status,
        result: Result<Setup, SetupError>,
    ) -> Task<Message> {
        self.play.update(screen::Msg::Event(Event::SwitchStatus(status)));
        // With keys in place, the Switch games' icons can be read, and their
        // updates and DLCs told apart from them (a new scan loads the covers
        // too).
        let has_switch = self.play.games.iter().any(|game| game.console.is_switch());
        let refresh = if has_switch {
            self.scan_games()
        } else {
            self.load_covers()
        };
        let next = self.after_set_up(result);
        Task::batch([refresh, next])
    }

    fn after_set_up(&mut self, result: Result<Setup, SetupError>) -> Task<Message> {
        let ask = match result {
            Ok(Setup::NeedKeys) => SwitchFile::Keys,
            Ok(Setup::NeedFirmware) => SwitchFile::Firmware,
            Ok(Setup::Done(status)) => {
                self.play
                    .update(screen::Msg::Event(Event::SettingUpSwitch(false)));
                let text = match status.version() {
                    Some(version) => self.lang.tf(Key::SwitchSetUpDone, &[("version", version)]),
                    None => self.lang.t(Key::SwitchSetUpDonePlain).to_owned(),
                };
                return self.show_text_toast(toast::Kind::Ok, text);
            }
            Err(error) => {
                self.play
                    .update(screen::Msg::Event(Event::SettingUpSwitch(false)));
                let text = setup_error(self.lang, error);
                return self.show_text_toast(toast::Kind::Err, text);
            }
        };
        let (title, filter, extensions): (Key, &str, &[&str]) = match ask {
            SwitchFile::Keys => (Key::SwitchPickKeys, "prod.keys", &["keys"]),
            SwitchFile::Firmware => (Key::SwitchPickFirmware, "Firmware", &["zip"]),
        };
        let title = self.lang.t(title).to_owned();
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(title)
            .add_filter(filter, extensions);
        if let Some(folder) = &self.prefs.games_dir {
            dialog = dialog.set_directory(folder);
        }
        Task::perform(
            async move { dialog.pick_file().await.map(|file| file.path().to_path_buf()) },
            move |path| Message::SwitchFilePicked(ask, path),
        )
    }

    pub(super) fn switch_file_picked(&mut self, file: SwitchFile, path: Option<PathBuf>) -> Task<Message> {
        match (file, path) {
            (_, None) => {
                self.play
                    .update(screen::Msg::Event(Event::SettingUpSwitch(false)));
                Task::none()
            }
            (SwitchFile::Keys, Some(path)) => self.set_up_switch(Some(path), None),
            (SwitchFile::Firmware, Some(path)) => self.set_up_switch(None, Some(path)),
        }
    }

    /// Checks the game and prepares its emulator, then starts it
    /// ([`Self::switch_prepared`]): on its own, or shared through Overlan Play
    /// (`way` [`Way::Share`]).
    pub(super) fn start_switch(&mut self, game: &Game, way: Way) -> Task<Message> {
        let Some(data) = self.play_data.clone() else {
            return self.show_toast(toast::Kind::Err, Key::PlayInstallFailedDisk);
        };
        let emulator = game.runs_on();
        let Some(program) = components::program(&data, emulator) else {
            let title = self
                .lang
                .tf(Key::ProblemInstallTitle, &[("console", emulator.name())]);
            let problem = Problem::new(title, self.lang.t(Key::PlayInstallNote)).fix(Fix::Install(emulator));
            return self.show_problem(problem);
        };
        if emulator == Console::Switch2
            && let Some(setup) = lichii::missing_runtime(&program)
        {
            let problem = Problem::new(
                self.lang.t(Key::LichiiRuntimeTitle),
                self.lang.t(Key::LichiiRuntimeText),
            )
            .fix(Fix::InstallRuntime(setup));
            return self.show_problem(problem);
        }
        if let Some(missing) = self.play.files_missing(game) {
            let problem = switch_problem(
                self.lang,
                &SwitchStartError::Game(GameError::Missing(missing)),
                game,
            );
            return self.show_problem(problem);
        }
        if self.preparing {
            return Task::none();
        }
        self.preparing = true;
        let name = self.player_name();
        let spanish = self.lang == Lang::Es;
        let volume = if self.play_settings.muted {
            0
        } else {
            self.play_settings.volume
        };
        let extras = game.extras.clone();
        let disabled = self.play_settings.disabled_dlc.clone();
        let game = game.clone();
        let started = game.clone();
        let prepare = move || {
            switch::check_game(&data, &game.path).map_err(SwitchStartError::Game)?;
            let root = switch::root(&data);
            let newest = switch::status(&data).keys;
            let disk = |error: std::io::Error| SwitchStartError::Disk(error.to_string());
            if let Some(extras) = extras.as_ref().filter(|_| game.needs_switch_files()) {
                content::check(extras, newest).map_err(SwitchStartError::Update)?;
            }
            if emulator == Console::Switch2 {
                let content = extras
                    .as_ref()
                    .map(|extras| content::files(extras, &disabled, newest))
                    .unwrap_or_default();
                let settings = lichii::Prepare {
                    name: &name,
                    spanish,
                    volume,
                    pads: &[],
                    friends: None,
                    content: &content,
                };
                let players = (way == Way::Share).then(|| game.share_players().max(2));
                return prepare_lichii(&program, &data, settings, players).map_err(disk);
            }
            if let Some(extras) = &extras {
                content::hand_over(&root, extras, &disabled, newest).map_err(disk)?;
            }
            let settings = ryubing::Prepare {
                name: &name,
                spanish,
                volume,
            };
            ryubing::prepare(&program, &root, settings).map_err(disk)?;
            Ok(None)
        };
        Task::perform(blocking(prepare), move |result| {
            Message::SwitchPrepared(
                Box::new(started.clone()),
                way,
                result.unwrap_or_else(|| Err(SwitchStartError::Disk("stopped".to_owned()))),
            )
        })
    }

    pub(super) fn switch_prepared(
        &mut self,
        game: Game,
        way: Way,
        result: Result<SwitchReady, SwitchStartError>,
    ) -> Task<Message> {
        self.preparing = false;
        let pads = match result {
            Ok(pads) => pads,
            Err(error) => {
                if let SwitchStartError::Disk(error) = &error {
                    tracing::warn!(%error, "cannot prepare the Switch emulator");
                }
                let problem = switch_problem(self.lang, &error, &game);
                return self.show_problem(problem);
            }
        };
        if self.game_open() {
            return self.show_toast(toast::Kind::Err, Key::PlayBusy);
        }
        let (Some(data), Some(program)) = (
            self.play_data.clone(),
            self.play_data
                .as_deref()
                .and_then(|data| components::program(data, game.runs_on())),
        ) else {
            return self.start_problem(Some((&game, Way::Host)), &game.title.clone(), "");
        };
        if way == Way::Share {
            return self.share_switch(&game, &program, &data, pads);
        }
        if game.runs_on() == Console::Switch2 {
            tracing::info!(game = %game.title, "starting Lichii");
            return match lichii::start(&program, &data, &game.path) {
                Ok(child) => {
                    let recorder = session::Recorder::lichii(&game, &program, lichii::log_file(&data));
                    self.running = Some(Running::new(child, game.title).with_switch(recorder));
                    Task::none()
                }
                Err(error) => {
                    tracing::warn!(%error, "cannot start Lichii");
                    self.start_problem(Some((&game, way)), &game.title.clone(), &error.to_string())
                }
            };
        }
        tracing::info!(game = %game.title, "starting Ryubing");
        // An earlier build may still serve while the current one downloads.
        let stats = components::is_installed(&data, Console::Switch);
        match ryubing::start(&program, &switch::root(&data), &game.path, stats) {
            Ok(child) => {
                let recorder = session::Recorder::new(game.title.clone(), &program);
                self.running = Some(Running::new(child, game.title).with_switch(recorder));
                Task::none()
            }
            Err(error) => {
                tracing::warn!(%error, "cannot start Ryubing");
                self.start_problem(Some((&game, Way::Host)), &game.title.clone(), &error.to_string())
            }
        }
    }
}

impl App {
    /// Starts Overlan Play sharing the emulator's window: Overlan Play opens
    /// the room and starts the emulator, and friends play as players 2 and up
    /// (Lichii reads their controllers from the port `pads`).
    fn share_switch(&mut self, game: &Game, program: &Path, data: &Path, pads: Option<u16>) -> Task<Message> {
        let Some(player) = launch::player() else {
            return self.player_problem();
        };
        let me = self.player_name();
        let in_ryubing = game.runs_on() == Console::Switch;
        let arguments = if in_ryubing {
            ryubing::arguments(&switch::root(data), &game.path)
        } else {
            lichii::arguments(data, &game.path)
        };
        // Friends who join with their own copy compare it with this one.
        let content = game
            .extras
            .as_ref()
            .filter(|_| in_ryubing)
            .map(|extras| extras.content(&self.play_settings.disabled_dlc));
        tracing::info!(game = %game.title, "sharing the emulator's screen");
        match launch::share_program(
            &player,
            data,
            game,
            content.as_ref(),
            launch::Program {
                path: program,
                arguments,
                pads,
            },
            launch::Player {
                name: &me,
                lang: self.lang,
                diagnostics: self.prefs.diagnostics,
                debug: self.prefs.debug,
                address: None,
            },
        ) {
            Ok(child) => self.run_hosted(child, &game.title),
            Err(error) => {
                tracing::warn!(%error, "cannot start Overlan Play");
                self.start_problem(Some((game, Way::Share)), &game.title.clone(), &error.to_string())
            }
        }
    }
}

/// Prepares Lichii (`program`) with the controllers connected now and, for a
/// game shared with `players`, the friends' (blocking).
fn prepare_lichii(
    program: &Path,
    data: &Path,
    settings: lichii::Prepare<'_>,
    players: Option<u8>,
) -> std::io::Result<SwitchReady> {
    let friends = players
        .map(|players| lichii::free_port().map(|port| lichii::Friends { port, players }))
        .transpose()?;
    let pads = launch::player().map_or_else(Vec::new, |player| {
        lichii::connected(&player, &launch::settings_file(data)).unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot list the controllers for the Switch 2");
            Vec::new()
        })
    });
    lichii::prepare(
        program,
        data,
        lichii::Prepare {
            pads: &pads,
            friends,
            ..settings
        },
    )?;
    Ok(friends.map(|friends| friends.port))
}

/// Why a Switch game did not start, with what fixes it.
pub(crate) fn switch_problem(lang: Lang, error: &SwitchStartError, game: &Game) -> Problem {
    let unreadable = lang.t(Key::ProblemSwitchGameTitle);
    match error {
        SwitchStartError::Game(GameError::Missing(Missing::NewerKeys)) => {
            Problem::new(lang.t(Key::SwitchNewerTitle), lang.t(Key::SwitchNewerText)).fix(Fix::SetUpSwitch)
        }
        SwitchStartError::Game(GameError::Missing(Missing::Keys | Missing::Firmware)) => {
            Problem::new(lang.t(Key::SwitchNeededTitle), lang.t(Key::SwitchNeededText)).fix(Fix::SetUpSwitch)
        }
        SwitchStartError::Game(GameError::KeysTooOld) => {
            Problem::new(unreadable, lang.t(Key::SwitchGameKeysTooOld)).fix(Fix::SetUpSwitch)
        }
        SwitchStartError::Game(GameError::Unreadable) => {
            Problem::new(unreadable, lang.t(Key::SwitchGameUnreadable)).fix(Fix::SetUpSwitch)
        }
        SwitchStartError::Update(UpdateError::KeysTooOld) => {
            Problem::new(unreadable, lang.t(Key::SwitchUpdateKeysTooOld)).fix(Fix::SetUpSwitch)
        }
        SwitchStartError::Disk(error) => Problem::new(
            lang.tf(Key::ProblemStartTitle, &[("game", &game.title)]),
            lang.t(Key::ProblemStartText),
        )
        .details(error.as_str())
        .fix(Fix::Retry(
            Box::new(game.clone()),
            crate::screen::play::play_way(game.runs_on()),
        )),
    }
}

/// What to tell the user when setting the Switch up failed.
pub(super) fn setup_error(lang: Lang, error: SetupError) -> String {
    match error {
        SetupError::Keys(KeysError::NotKeys) => lang.t(Key::SwitchNotKeys).to_owned(),
        SetupError::Firmware(FirmwareError::NotFirmware) => lang.t(Key::SwitchNotFirmware).to_owned(),
        SetupError::Firmware(FirmwareError::KeysTooOld { needed, have }) => lang.tf(
            Key::SwitchKeysTooOld,
            &[("needed", &needed.to_string()), ("have", &have.to_string())],
        ),
        SetupError::Firmware(FirmwareError::WrongKeys) => lang.t(Key::SwitchWrongKeys).to_owned(),
        SetupError::Keys(KeysError::Disk) | SetupError::Firmware(FirmwareError::Disk) => {
            lang.t(Key::PlayInstallFailedDisk).to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Starts a real game in the Lichii installed in `OVERLAN_TEST_DATA` the way
    /// the app does (`OVERLAN_TEST_GAME`, a `.nup` or homebrew renamed to
    /// one) and closes it. Run it on a desktop where a window may open.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs Lichii installed and a game"]
    #[allow(clippy::print_stdout)] // a report for the person running it
    fn real_start_and_close() {
        use std::time::{Duration, Instant};

        use iced::futures::StreamExt as _;
        use iced_runtime::Action;

        use crate::app::snapshots::app_with;
        use crate::screen::play::Request;

        let var = |name: &str| std::env::var_os(name).map_or_else(|| panic!("set {name}"), PathBuf::from);
        let (data, path) = (var("OVERLAN_TEST_DATA"), var("OVERLAN_TEST_GAME"));
        let runtime = tokio::runtime::Runtime::new().unwrap_or_else(|e| panic!("{e}"));
        let _inside = runtime.enter();
        let folder = path.parent().unwrap_or(&path);
        let games = crate::play::library::scan(
            folder,
            Some(&data),
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeSet::new(),
        );
        let game = games
            .into_iter()
            .find(|game| game.path == path)
            .unwrap_or_else(|| panic!("the library does not list it"));
        println!("listed as {:?}, runs on {:?}", game.console, game.runs_on());
        let mut app = app_with(Lang::Es, None);
        app.play_data = Some(data.clone());
        app.play_settings.volume = 0;
        app.play.installed = [Console::Switch2].into();
        let mut tasks = vec![app.start_game(&game, Way::Alone)];
        // Runs what the app asks for, and what comes of it.
        while let Some(task) = tasks.pop() {
            let Some(mut stream) = iced_runtime::task::into_stream(task) else {
                continue;
            };
            while let Some(action) = runtime.block_on(stream.next()) {
                if let Action::Output(message @ Message::SwitchPrepared(..)) = action {
                    tasks.push(app.update(message));
                }
            }
        }
        assert_eq!(app.problem, None);
        assert!(app.running.is_some(), "it started");
        std::thread::sleep(Duration::from_secs(8));
        drop(app.play_tick());
        assert!(app.running.is_some(), "it still runs");
        let start = Instant::now();
        drop(app.play_request(Request::Stop));
        while app.running.is_some() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(50));
            drop(app.play_tick());
        }
        assert!(app.running.is_none(), "it closed");
        assert_eq!(app.problem, None, "closing it is no crash");
        println!("closed in {:.1} s", start.elapsed().as_secs_f32());
        let log = std::fs::read_to_string(lichii::log_file(&data)).unwrap_or_default();
        assert!(
            log.contains("Closing frontend after emulation cleanup"),
            "by itself"
        );
    }

    #[test]
    fn too_old_keys_say_which_generations() {
        let text = setup_error(
            Lang::En,
            SetupError::Firmware(FirmwareError::KeysTooOld {
                needed: 0x16,
                have: 0x13,
            }),
        );
        assert!(text.contains("22") && text.contains("19"), "{text}");
    }
}
