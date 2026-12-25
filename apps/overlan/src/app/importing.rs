//! Adding games from the application: files dragged onto the window (or
//! picked), copied into the games folder on a thread of their own while
//! the window shows how far it is, then a short summary.
//!
//! The window reports every dropped file separately; files dropped together
//! arrive within a moment and are taken as one drop.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use iced::Task;
use overlan_ui::widget::toast;

use super::switching::setup_error;
use super::{App, Message};
use crate::action::Tab;
use crate::i18n::{Key, Lang};
use crate::play::bios::{self, BiosError};
use crate::play::import::{self, Progress, Reason, Report};
use crate::play::switch::Setup;
use crate::screen::play::problem::{Fix, Look, Problem};
use crate::screen::play::{self as screen, Event};

/// How long after a dropped file the drop is taken as complete.
const DROP_SETTLE: Duration = Duration::from_millis(250);
/// The least time between two progress updates.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
/// Game titles named in a summary before "and N more".
const NAMED: usize = 3;

/// News from the copy.
#[derive(Debug, Clone)]
pub(crate) enum ImportUpdate {
    Progress(Progress),
    Done(Box<Report>),
}

impl App {
    /// Files are being dragged over the window.
    pub(super) fn files_hovered(&mut self, on: bool) -> Task<Message> {
        self.hovering = on;
        Task::none()
    }

    /// A file was dropped: wait a moment for the rest of the drop.
    pub(super) fn file_dropped(&mut self, path: PathBuf) -> Task<Message> {
        self.hovering = false;
        let first = self.dropped.is_empty();
        self.dropped.push(path);
        if first {
            Task::perform(tokio::time::sleep(DROP_SETTLE), |()| Message::DropSettled)
        } else {
            Task::none()
        }
    }

    pub(super) fn drop_settled(&mut self) -> Task<Message> {
        let files = std::mem::take(&mut self.dropped);
        self.import(files)
    }

    /// Asks for games to add.
    pub(super) fn pick_games(&self) -> Task<Message> {
        let title = self.lang.t(Key::AddGamesDialog).to_owned();
        Task::perform(
            async move {
                rfd::AsyncFileDialog::new()
                    .set_title(title)
                    .pick_files()
                    .await
                    .map(|files| files.into_iter().map(|f| f.path().to_path_buf()).collect())
            },
            Message::GamesPicked,
        )
    }

    /// Asks for the folder of a game kept as one.
    pub(super) fn pick_game_folder(&self) -> Task<Message> {
        let title = self.lang.t(Key::AddGameFolderDialog).to_owned();
        Task::perform(
            async move {
                rfd::AsyncFileDialog::new()
                    .set_title(title)
                    .pick_folder()
                    .await
                    .map(|folder| vec![folder.path().to_path_buf()])
            },
            Message::GamesPicked,
        )
    }

    /// Copies `files` into the games folder (choosing one when there is
    /// none yet), or queues them behind the copy in progress.
    pub(super) fn import(&mut self, files: Vec<PathBuf>) -> Task<Message> {
        if files.is_empty() {
            return Task::none();
        }
        if self.import_cancel.is_some() {
            self.import_queue.extend(files);
            return self.show_toast(toast::Kind::Info, Key::ImportQueued);
        }
        let mut created = None;
        let root = if let Some(root) = self.prefs.games_dir.clone() {
            root
        } else {
            let Some(root) = import::default_root(self.lang.t(Key::DefaultGamesFolder)) else {
                return self.show_toast(toast::Kind::Err, Key::PlayInstallFailedDisk);
            };
            if let Err(error) = std::fs::create_dir_all(&root) {
                tracing::warn!(%error, "cannot create the games folder");
                return self.show_toast(toast::Kind::Err, Key::PlayInstallFailedDisk);
            }
            self.prefs.games_dir = Some(root.clone());
            self.save_prefs();
            created = Some(root.clone());
            root
        };
        self.created_folder = created;
        // Show the library, where the copy and then the games appear.
        self.play.update(screen::Msg::Back);
        let navigate = self.navigate(Tab::Library);
        self.play
            .update(screen::Msg::Event(Event::Importing(Some(Progress::default()))));
        let cancel = Arc::new(AtomicBool::new(false));
        self.import_cancel = Some(Arc::clone(&cancel));
        let data = self.play_data.clone();
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        let spawned = std::thread::Builder::new().name("import".into()).spawn(move || {
            let mut last: Option<Instant> = None;
            let mut added = 0;
            let report = import::run(&files, &root, data.as_deref(), &cancel, &mut |progress| {
                let due = last.is_none_or(|at| at.elapsed() >= PROGRESS_EVERY);
                if due || progress.copied == progress.total || progress.added != added {
                    added = progress.added;
                    last = Some(Instant::now());
                    let _ = sender.unbounded_send(ImportUpdate::Progress(progress.clone()));
                }
            });
            let _ = sender.unbounded_send(ImportUpdate::Done(Box::new(report)));
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "cannot start copying");
            self.import_cancel = None;
            self.play.update(screen::Msg::Event(Event::Importing(None)));
            return self.show_toast(toast::Kind::Err, Key::PlayInstallFailedDisk);
        }
        Task::batch([navigate, Task::run(receiver, Message::Import)])
    }

    pub(super) fn cancel_import(&mut self) -> Task<Message> {
        if let Some(cancel) = &self.import_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        self.import_queue.clear();
        Task::none()
    }

    pub(super) fn import_update(&mut self, update: ImportUpdate) -> Task<Message> {
        match update {
            ImportUpdate::Progress(progress) => {
                if self.import_cancel.is_none() {
                    return Task::none();
                }
                // A game copied completely shows up in the library at once.
                let before = self.play.importing.as_ref().map_or(0, |p| p.added);
                let added = progress.added > before;
                self.play
                    .update(screen::Msg::Event(Event::Importing(Some(progress))));
                if added { self.scan_games() } else { Task::none() }
            }
            ImportUpdate::Done(report) => self.imported(&report),
        }
    }

    /// The copy ended: the library is scanned again and the user told what
    /// happened.
    fn imported(&mut self, report: &Report) -> Task<Message> {
        self.import_cancel = None;
        self.play.update(screen::Msg::Event(Event::Importing(None)));
        if let Some(data) = &self.play_data {
            for (console, result) in &report.bios {
                if result.is_ok() {
                    let label = bios::describe(data, *console).unwrap_or_default();
                    self.play
                        .update(screen::Msg::Event(Event::BiosAdded(*console, label)));
                }
            }
        }
        if report.switch.is_some() || report.titles {
            self.load_switch();
        }
        let created = self.created_folder.take();
        let summary = summary(self.lang, report, created.as_ref());
        let tell = match summary {
            Summary::Toast(kind, text) => self.show_text_toast(kind, text),
            Summary::Box(problem) => {
                self.problem = Some(*problem);
                Task::none()
            }
        };
        let scan = self.scan_games();
        let next = if self.import_queue.is_empty() {
            Task::none()
        } else {
            let files = std::mem::take(&mut self.import_queue);
            self.import(files)
        };
        Task::batch([scan, tell, next])
    }
}

/// How a drop's outcome is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Summary {
    /// All went well: a short note.
    Toast(toast::Kind, String),
    /// Something was left out or failed: a box that lists it.
    Box(Box<Problem>),
}

/// Titles for a sentence: "A, B, C and 2 more".
fn names(lang: Lang, titles: &[String]) -> String {
    let shown = titles.iter().take(NAMED).cloned().collect::<Vec<_>>().join(", ");
    if titles.len() > NAMED {
        lang.tf(
            Key::ImportAndMore,
            &[("games", &shown), ("n", &(titles.len() - NAMED).to_string())],
        )
    } else {
        shown
    }
}

const fn reason_key(reason: Reason) -> Key {
    match reason {
        Reason::NotAGame => Key::ReasonNotAGame,
        Reason::LooseTrack => Key::ReasonLooseTrack,
        Reason::MissingTrack => Key::ReasonMissingTrack,
        Reason::ArchiveNoGame => Key::ReasonArchiveNoGame,
        Reason::TitleKeysAlone => Key::ReasonTitleKeysAlone,
        Reason::Unreadable => Key::ReasonUnreadable,
    }
}

/// The files left out of a drop, with why.
fn left_out(lang: Lang, report: &Report) -> Vec<(String, String)> {
    let mut list: Vec<(String, String)> = Vec::new();
    list.extend(
        report
            .failed
            .iter()
            .map(|(title, _)| (title.clone(), lang.t(Key::ReasonCopyFailed).to_owned())),
    );
    list.extend(
        report
            .skipped
            .iter()
            .map(|(name, reason)| (name.clone(), lang.t(reason_key(*reason)).to_owned())),
    );
    list.extend(
        report
            .duplicates
            .iter()
            .map(|title| (title.clone(), lang.t(Key::ReasonDuplicate).to_owned())),
    );
    list
}

/// What to tell the user about a drop (pure).
pub(crate) fn summary(lang: Lang, report: &Report, created: Option<&PathBuf>) -> Summary {
    let added: Vec<String> = report.added.iter().map(|(title, _)| title.clone()).collect();
    let mut sentences = Vec::new();
    match added.len() {
        0 => {}
        1 => sentences.push(lang.tf(Key::ImportAddedOne, &[("game", &added[0])])),
        n => sentences.push(lang.tf(
            Key::ImportAddedMany,
            &[("n", &n.to_string()), ("games", &names(lang, &added))],
        )),
    }
    let mut fix = None;
    for (console, result) in &report.bios {
        match result {
            Ok(_) => sentences.push(lang.tf(Key::BiosAdded, &[("console", console.name())])),
            Err(BiosError::NotBios) => {
                sentences.push(lang.tf(Key::BiosNotBios, &[("console", console.name())]));
                fix = Some(Fix::PickBios(*console));
            }
            Err(BiosError::Disk) => sentences.push(lang.t(Key::PlayInstallFailedDisk).to_owned()),
        }
    }
    match &report.switch {
        None => {}
        Some(Ok(Setup::Done(status))) => sentences.push(match status.version() {
            Some(version) => lang.tf(Key::SwitchSetUpDone, &[("version", version)]),
            None => lang.t(Key::SwitchSetUpDonePlain).to_owned(),
        }),
        Some(Ok(Setup::NeedKeys | Setup::NeedFirmware)) => {
            sentences.push(lang.t(Key::SwitchNeededText).to_owned());
            fix = Some(Fix::SetUpSwitch);
        }
        Some(Err(error)) => {
            sentences.push(setup_error(lang, *error));
            fix = Some(Fix::SetUpSwitch);
        }
    }
    if report.titles {
        sentences.push(lang.t(Key::ImportTitlesAdded).to_owned());
    }
    if let Some(folder) = created
        && !added.is_empty()
    {
        sentences.push(lang.tf(
            Key::ImportFolderCreated,
            &[("folder", &folder.display().to_string())],
        ));
    }
    if report.clean() {
        if !report.duplicates.is_empty() {
            sentences.push(lang.tf(
                Key::ImportDuplicates,
                &[("games", &names(lang, &report.duplicates))],
            ));
        }
        let kind = if added.is_empty() && report.bios.is_empty() && report.switch.is_none() && !report.titles
        {
            toast::Kind::Info
        } else {
            toast::Kind::Ok
        };
        if sentences.is_empty() {
            sentences.push(lang.t(Key::ImportNothing).to_owned());
        }
        return Summary::Toast(kind, sentences.join(" "));
    }
    if report.cancelled {
        sentences.push(lang.t(Key::ImportCancelled).to_owned());
    }
    let list = left_out(lang, report);
    let title = match added.len() {
        0 => lang.t(Key::ImportTitleNone).to_owned(),
        1 => lang.t(Key::ImportTitleOne).to_owned(),
        n => lang.tf(Key::ImportTitleAdded, &[("n", &n.to_string())]),
    };
    // Files that were not games are fine; a copy that failed is not.
    let look = if added.is_empty() || !report.failed.is_empty() {
        Look::Problem
    } else {
        Look::Done
    };
    let details: Vec<String> = report
        .failed
        .iter()
        .map(|(title, error)| format!("{title}: {error}"))
        .collect();
    // The title gives the count: the text only names the games.
    if !added.is_empty() {
        sentences[0] = format!("{}.", names(lang, &added));
    }
    let mut problem = Problem::new(title, sentences.join(" "))
        .look(look)
        .list(lang.t(Key::ImportLeftOut), list)
        .details(details.join("\n"));
    if let Some(fix) = fix {
        problem = problem.fix(fix);
    }
    Summary::Box(Box::new(problem))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::play::catalog::Console;

    fn report(added: &[&str]) -> Report {
        Report {
            added: added.iter().map(|t| ((*t).to_owned(), Console::Snes)).collect(),
            ..Report::default()
        }
    }

    #[test]
    fn a_clean_drop_is_a_short_note_naming_the_games() {
        let summary = summary(Lang::Es, &report(&["Zelda", "Contra", "Mario"]), None);
        assert_eq!(
            summary,
            Summary::Toast(
                toast::Kind::Ok,
                "3 juegos agregados: Zelda, Contra, Mario.".to_owned()
            )
        );
        let summary = super::summary(Lang::En, &report(&["A", "B", "C", "D", "E"]), None);
        assert!(
            matches!(&summary, Summary::Toast(_, text) if text == "5 games added: A, B, C and 2 more."),
            "{summary:?}"
        );
    }

    #[test]
    fn duplicates_alone_say_they_are_already_there() {
        let mut only = report(&[]);
        only.duplicates = vec!["Zelda".into()];
        assert_eq!(
            summary(Lang::Es, &only, None),
            Summary::Toast(
                toast::Kind::Info,
                "Ya est\u{e1} en tu biblioteca: Zelda.".to_owned()
            )
        );
        assert!(matches!(
            summary(Lang::Es, &report(&[]), None),
            Summary::Toast(toast::Kind::Info, _)
        ));
    }

    #[test]
    fn left_out_files_are_listed_with_why() {
        let mut mixed = report(&["Zelda"]);
        mixed.skipped = vec![("notes.txt".into(), Reason::NotAGame)];
        mixed.duplicates = vec!["Contra".into()];
        let Summary::Box(problem) = summary(Lang::En, &mixed, None) else {
            panic!("a box");
        };
        assert_eq!(problem.title, "1 game added to your library");
        assert_eq!(problem.look, Look::Done);
        let mut broken = mixed.clone();
        broken.failed = vec![("Mario".into(), "disk full".into())];
        let Summary::Box(warned) = summary(Lang::En, &broken, None) else {
            panic!("a box");
        };
        assert_eq!(warned.look, Look::Problem, "a failed copy is a warning");
        let Some((_, items)) = problem.list else {
            panic!("a list");
        };
        assert_eq!(
            items,
            vec![
                (
                    "notes.txt".to_owned(),
                    "not a game of a console Overlan plays".to_owned()
                ),
                ("Contra".to_owned(), "already in your library".to_owned()),
            ]
        );
    }

    #[test]
    fn switch_files_without_their_partner_offer_the_set_up() {
        let mut firmware_only = report(&[]);
        firmware_only.switch = Some(Ok(Setup::NeedKeys));
        let Summary::Box(problem) = summary(Lang::Es, &firmware_only, None) else {
            panic!("a box");
        };
        assert_eq!(problem.fix, Some(Fix::SetUpSwitch));
    }
}
