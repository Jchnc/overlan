//! The app's part of the diagnostic reports (see `docs/ARCHITECTURE.md`,
//! "Diagnostic reports").
//!
//! Overlan Play and the app only write reports into a queue folder of the
//! user's. This module hands them to the service, one at a time, when the
//! network's server takes reports and no game is running, and keeps what
//! could not be sent for later. The service (which runs as the system, not
//! as the user) never reads that folder itself.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use iced::Task;
use overlan_diag::{Entry, Kind, Outbox, Report, scrub};
use overlan_ipc::{ReportKind, ReportUpload, RequestKind, Status};
use overlan_ui::widget::toast;

use super::{App, Message, playing};
use crate::action::Purpose;
use crate::i18n::Key;
use crate::play::switch::session;

/// How often the app looks at its queue of reports.
pub(super) const LOOK_EVERY: Duration = Duration::from_secs(10);
/// How long to wait after the service said "not now" (a game is open, the
/// server is busy): the game ends soon, and asking costs a message.
const SOON: Duration = Duration::from_secs(30);
/// How long to wait after a report could not be sent.
const RETRY: Duration = Duration::from_secs(300);
/// The most characters of a member's description of a problem.
pub(crate) const MAX_PROBLEM_CHARS: usize = 300;
/// How much of the player's log a report of a problem carries.
const LOG_BYTES: u64 = 16 * 1024;
/// A game summary older than this is left out of the report of a problem:
/// the member speaks of a game played since.
const FRESH: Duration = Duration::from_hours(6);

/// The queue of reports waiting for the service.
#[derive(Debug)]
pub(super) struct Queue {
    outbox: Option<Outbox>,
    /// The report being read or sent.
    busy: Option<Entry>,
    next: Instant,
}

/// What became of a report that was handed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The server has it.
    Sent,
    /// It can never be sent (the service refused it as malformed).
    Refused,
    /// Not now (a game is open, the server is busy): try again soon.
    Soon,
    /// The server or the service failed: try again later.
    Later,
}

impl Queue {
    pub(super) fn new(data: Option<&Path>) -> Self {
        Self {
            outbox: data.map(Outbox::in_data_dir),
            busy: None,
            next: Instant::now(),
        }
    }

    /// The oldest report to send now, if it is time and none is on its way.
    /// With `automatic` off (the member turned diagnostics off) only what the
    /// member wrote themselves is sent, and the rest is thrown away.
    fn take(&mut self, now: Instant, automatic: bool) -> Option<(Outbox, Entry)> {
        if self.busy.is_some() || now < self.next {
            return None;
        }
        let outbox = self.outbox.clone()?;
        if !automatic {
            outbox.discard_automatic();
        }
        let Some(entry) = outbox.entries().into_iter().next() else {
            // Nothing waits: look again in a while.
            self.next = now + Duration::from_secs(30);
            return None;
        };
        self.busy = Some(entry.clone());
        Some((outbox, entry))
    }

    /// The report on its way has had its answer.
    pub(super) fn finished(&mut self, outcome: Outcome, now: Instant) {
        let Some(entry) = self.busy.take() else {
            return;
        };
        match outcome {
            Outcome::Sent | Outcome::Refused => {
                if let Some(outbox) = &self.outbox {
                    outbox.remove(&entry);
                }
                self.next = now;
            }
            Outcome::Soon => self.next = now + SOON,
            Outcome::Later => self.next = now + RETRY,
        }
    }

    /// Puts a report into the queue, to go as soon as it may.
    fn push(&mut self, report: &Report) -> std::io::Result<()> {
        let Some(outbox) = &self.outbox else {
            return Err(std::io::Error::other("no data folder"));
        };
        outbox.push(report, None)?;
        self.next = Instant::now();
        Ok(())
    }

    /// The queue, for the report of a problem.
    fn outbox(&self) -> Option<&Outbox> {
        self.outbox.as_ref()
    }
}

/// What the service is told about a queued report.
fn upload(outbox: &Outbox, entry: &Entry) -> std::io::Result<ReportUpload> {
    let loaded = outbox.load(entry)?;
    let game = loaded.report.as_ref().map(|r| r.game.clone()).unwrap_or_default();
    let json = String::from_utf8(loaded.json).map_err(std::io::Error::other)?;
    Ok(ReportUpload {
        id: entry.id,
        kind: match entry.kind {
            Kind::Session => ReportKind::Session,
            Kind::Crash => ReportKind::Crash,
            Kind::Problem => ReportKind::Problem,
        },
        game,
        json,
        dump: loaded.dump.unwrap_or_default(),
    })
}

/// A member's report of a problem: what they wrote, the facts about the
/// computer, and the newest game summary with the end of its log, when that
/// game was recent (an older one would describe another evening). The
/// summary of a Switch game carries Ryubing's log; otherwise the player's
/// `log` goes. Texts are scrubbed of personal paths.
pub(super) fn problem_report(
    last_session: Option<Report>,
    description: &str,
    log: Option<&str>,
    now: u64,
) -> Report {
    let mut report = Report::new(Kind::Problem);
    let mut log = log.map(str::to_owned);
    if let Some(last) = last_session {
        report.machine = last.machine;
        if now.saturating_sub(last.created) <= FRESH.as_secs() {
            if last.session.as_ref().is_some_and(|s| s.mode == session::MODE) {
                log = last.log_tail;
            }
            report.game = last.game;
            report.console = last.console;
            report.versions = last.versions;
            report.session = last.session;
            report.desyncs = last.desyncs;
        }
    }
    report.versions.app = Some(env!("CARGO_PKG_VERSION").to_owned());
    let description: String = description.trim().chars().take(MAX_PROBLEM_CHARS).collect();
    report.problem = Some(scrub::text(&description));
    report.log_tail = log.as_deref().map(scrub::text);
    report
}

impl App {
    /// Whether reports may go now: the service is there, the server takes
    /// them, this device is connected, and no game is running (nothing is
    /// sent while one is).
    fn reports_may_go(&self) -> bool {
        self.running.is_none()
            && self.handle.is_some()
            && self
                .snapshot
                .as_ref()
                .is_some_and(|s| s.reports && s.status == Status::Connected)
    }

    /// Hands the next waiting report to the service when it is time.
    pub(super) fn report_tick(&mut self) -> Task<Message> {
        if !self.reports_may_go() {
            return Task::none();
        }
        let Some((outbox, entry)) = self.reports.take(Instant::now(), self.prefs.diagnostics) else {
            return Task::none();
        };
        Task::perform(
            async move {
                let read = tokio::task::spawn_blocking({
                    let entry = entry.clone();
                    move || upload(&outbox, &entry).map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
                (entry, read)
            },
            |(entry, read)| Message::ReportRead(entry, read),
        )
    }

    /// A queued report was read from disk: send it.
    pub(super) fn report_read(&mut self, entry: &Entry, read: Result<ReportUpload, String>) -> Task<Message> {
        match read {
            Ok(report) => self.send(RequestKind::SubmitReport { report }, Purpose::SubmitReport),
            Err(error) => {
                tracing::warn!(%error, "cannot read a queued report");
                // A report that cannot be read never will be.
                if self.reports.busy.as_ref() == Some(entry) {
                    self.reports.finished(Outcome::Refused, Instant::now());
                }
                Task::none()
            }
        }
    }

    /// The service answered for the report on its way.
    pub(super) fn report_answered(&mut self, outcome: Outcome) {
        self.reports.finished(outcome, Instant::now());
    }

    /// The member turned diagnostics off: what was collected for them is
    /// thrown away now, not when the next report is due.
    pub(super) fn diagnostics_off(&self) {
        if let Some(outbox) = self.reports.outbox() {
            outbox.discard_automatic();
        }
    }

    /// The member's report of a problem goes into the queue.
    pub(super) fn report_problem(&mut self, description: &str) -> Task<Message> {
        let last = self.reports.outbox().and_then(Outbox::last_session);
        // A Switch game running now: its summary so far, read off the UI
        // (Ryubing's log can be long).
        if let Some(recorder) = self.running.as_ref().and_then(|r| r.switch.clone()) {
            let machine = last.map(|r| r.machine).unwrap_or_default();
            let description = description.to_owned();
            return Task::perform(
                playing::blocking(move || {
                    let session = recorder.report(recorder.read_log(), machine);
                    problem_report(Some(session), &description, None, overlan_diag::now_unix())
                }),
                |report| Message::QueueReport(Box::new(report.unwrap_or_default()), true),
            );
        }
        let log = self.play_data.as_deref().and_then(|data| {
            let path = data.join("logs").join("overlan-play.log");
            // The player's log of an older game would mislead as well.
            let recent = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age <= FRESH));
            recent
                .then(|| overlan_diag::log::tail(&path, LOG_BYTES))
                .flatten()
        });
        let report = problem_report(last, description, log.as_deref(), overlan_diag::now_unix());
        self.queue_report(&report, true)
    }

    /// Puts a report into the queue; `asked`: the member asked for it, and
    /// is told how that went.
    pub(super) fn queue_report(&mut self, report: &Report, asked: bool) -> Task<Message> {
        // A report the work behind it could not finish.
        if report.id == 0 {
            return if asked {
                self.show_toast(toast::Kind::Err, Key::FailInternal)
            } else {
                Task::none()
            };
        }
        match (self.reports.push(report), asked) {
            (Ok(()), true) => self.show_toast(toast::Kind::Ok, Key::ReportQueued),
            (Ok(()), false) => Task::none(),
            (Err(error), asked) => {
                tracing::warn!(%error, kind = report.kind.slug(), "cannot queue a report");
                if asked {
                    self.show_toast(toast::Kind::Err, Key::FailInternal)
                } else {
                    Task::none()
                }
            }
        }
    }

    /// A Switch game in Ryubing ended: its summary goes into the queue, like
    /// the ones Overlan Play writes, when the member has diagnostics on.
    pub(super) fn keep_switch_session(&self, recorder: session::Recorder) -> Task<Message> {
        if !self.prefs.diagnostics || self.reports.outbox().is_none() {
            return Task::none();
        }
        let machine = self
            .reports
            .outbox()
            .and_then(Outbox::last_session)
            .map(|r| r.machine)
            .unwrap_or_default();
        Task::perform(
            playing::blocking(move || recorder.report(recorder.read_log(), machine)),
            |report| Message::QueueReport(Box::new(report.unwrap_or_default()), false),
        )
    }

    /// The owner asked to keep a report: a folder is asked for.
    pub(super) fn save_report(id: String, json: String, dump: Vec<u8>) -> Task<Message> {
        Task::perform(
            async {
                rfd::AsyncFileDialog::new()
                    .pick_folder()
                    .await
                    .map(|folder| folder.path().to_path_buf())
            },
            move |folder| Message::ReportFolder(folder, id.clone(), json.clone(), dump.clone()),
        )
    }

    /// Writes the debug file to the desktop (or the home folder).
    pub(super) fn save_debug(&self, report: String) -> Task<Message> {
        let to = directories::UserDirs::new().map(|dirs| {
            dirs.desktop_dir()
                .filter(|desktop| desktop.is_dir())
                .unwrap_or(dirs.home_dir())
                .to_path_buf()
        });
        let (Some(data), Some(to)) = (self.play_data.clone(), to) else {
            return Task::done(Message::DebugSaved(None));
        };
        Task::perform(
            playing::blocking(move || {
                crate::debug::save(&data, &report, &to, overlan_diag::now_unix())
                    .inspect_err(|error| tracing::warn!(%error, "cannot write the debug file"))
                    .ok()
            }),
            |path| Message::DebugSaved(path.flatten()),
        )
    }

    /// Shows the debug file, ready to be sent to somebody.
    pub(super) fn debug_saved(&mut self, path: Option<&std::path::Path>) -> Task<Message> {
        let Some(path) = path else {
            return self.show_toast(toast::Kind::Err, Key::FailInternal);
        };
        playing::reveal(path);
        self.show_toast(toast::Kind::Ok, Key::DebugSaved)
    }

    /// Writes a report (and its dump) into the folder picked.
    pub(super) fn write_report(
        &mut self,
        folder: Option<PathBuf>,
        id: &str,
        json: &str,
        dump: &[u8],
    ) -> Task<Message> {
        let Some(folder) = folder else {
            return Task::none();
        };
        // The id is `<node>/<stamp>_<kind>`: one file name.
        let name = id.replace(['/', '\\'], "_");
        let wrote = std::fs::write(folder.join(format!("{name}.json")), json).and_then(|()| {
            if dump.is_empty() {
                Ok(())
            } else {
                std::fs::write(folder.join(format!("{name}.dmp")), dump)
            }
        });
        match wrote {
            Ok(()) => self.show_toast(toast::Kind::Ok, Key::ReportSaved),
            Err(error) => {
                tracing::warn!(%error, "cannot save the report");
                self.show_toast(toast::Kind::Err, Key::FailInternal)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("overlan-app-reports-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn session(game: &str) -> Report {
        let mut report = Report::new(Kind::Session);
        report.game = game.to_owned();
        report.machine.os = "Windows 11".to_owned();
        report
    }

    #[test]
    fn a_problem_report_carries_the_last_game_and_scrubs_what_was_written() {
        let last = session("Contra");
        let now = last.created;
        let report = problem_report(
            Some(last),
            "  it froze, see C:\\Users\\Ana\\Games\\log.txt  ",
            Some("opened C:\\Users\\Ana\\AppData\\x"),
            now,
        );
        assert_eq!(report.kind, Kind::Problem);
        assert_eq!(report.game, "Contra");
        assert_eq!(report.machine.os, "Windows 11");
        let problem = report.problem.unwrap_or_default();
        assert!(problem.starts_with("it froze"), "{problem}");
        assert!(!problem.contains("Ana"), "{problem}");
        assert!(!report.log_tail.unwrap_or_default().contains("Ana"));
        assert_eq!(report.versions.app.as_deref(), Some(env!("CARGO_PKG_VERSION")));
        // Without a game before it, only the description and the version.
        let bare = problem_report(None, &"x".repeat(1000), None, now);
        assert_eq!(bare.problem.map(|p| p.chars().count()), Some(MAX_PROBLEM_CHARS));
    }

    #[test]
    fn a_problem_report_leaves_out_a_game_of_another_evening() {
        // Akira's case: a share watched three days earlier came along with
        // a report about a Switch game played that night.
        let last = session("Mario Kart 8 Deluxe");
        let later = last.created + FRESH.as_secs() + 1;
        let report = problem_report(Some(last), "lag", Some("an old log"), later);
        assert_eq!((report.game.as_str(), report.session), ("", None));
        assert_eq!(report.machine.os, "Windows 11", "the computer is the same");
        assert_eq!(report.log_tail.as_deref(), Some("an old log"));
    }

    #[test]
    fn a_problem_report_after_a_switch_game_carries_ryubings_log() {
        let mut last = session("Mario Kart 8 Deluxe");
        last.session = Some(overlan_diag::Session {
            mode: session::MODE.to_owned(),
            stalls: 12,
            ..overlan_diag::Session::default()
        });
        last.log_tail = Some("|W| GPU processing thread is too slow".to_owned());
        let now = last.created + 60;
        let report = problem_report(Some(last), "lag", Some("the player's log"), now);
        assert_eq!(report.game, "Mario Kart 8 Deluxe");
        assert_eq!(report.session.map(|s| s.stalls), Some(12));
        assert_eq!(
            report.log_tail.as_deref(),
            Some("|W| GPU processing thread is too slow")
        );
    }

    #[test]
    fn the_queue_sends_one_at_a_time_and_keeps_what_could_not_go() {
        let dir = temp("queue");
        let mut queue = Queue::new(Some(&dir));
        let now = Instant::now();
        assert!(queue.take(now, true).is_none(), "nothing waits");
        queue.push(&session("A")).unwrap_or_else(|e| panic!("{e}"));
        queue.next = now;
        let Some((outbox, first)) = queue.take(now, true) else {
            panic!("a report waits");
        };
        assert!(queue.take(now, true).is_none(), "one at a time");
        let sent = upload(&outbox, &first).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((sent.id, sent.game.as_str()), (first.id, "A"));
        assert_eq!(sent.kind, ReportKind::Session);

        queue.finished(Outcome::Later, now);
        assert!(queue.take(now, true).is_none(), "waits before trying again");
        assert_eq!(outbox.entries().len(), 1, "kept");

        queue.next = now;
        assert!(queue.take(now, true).is_some(), "again");
        // "Not now" (a game is open) is asked again much sooner than a failure.
        queue.finished(Outcome::Soon, now);
        assert!(queue.take(now + Duration::from_secs(10), true).is_none());
        assert!(queue.take(now + SOON + Duration::from_secs(1), true).is_some());

        queue.finished(Outcome::Sent, now);
        assert!(outbox.entries().is_empty(), "removed once sent");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- the hand-over to the service, driven through the app itself ----

    use futures::StreamExt;
    use overlan_diag::now_unix;
    use overlan_ipc::{Failure, FailureCode, Request, Response, ServiceMessage, Snapshot};
    use tokio::sync::mpsc::UnboundedReceiver;

    use crate::app::playing::Running;
    use crate::app::snapshots::{app_with, snapshot};
    use crate::ipc::{self, Handle};
    use crate::play::settings::PlaySettings;
    use crate::prefs::Prefs;

    /// An app connected to a "service" the test plays, with its own queue.
    struct Rig {
        app: App,
        service: UnboundedReceiver<Request>,
        outbox: Outbox,
        dir: PathBuf,
    }

    fn rig(name: &str, diagnostics: bool) -> Rig {
        let dir = temp(name);
        let prefs = Prefs {
            diagnostics,
            diagnostics_noticed: true,
            ..Prefs::default()
        };
        let mut app = App::with(prefs, None, Some(dir.clone()), PlaySettings::default());
        let mut connected: Snapshot = snapshot(Status::Connected);
        connected.reports = true;
        app.snapshot = Some(connected);
        let (handle, service) = Handle::detached();
        app.handle = Some(handle);
        Rig {
            app,
            service,
            outbox: Outbox::in_data_dir(&dir),
            dir,
        }
    }

    impl Rig {
        /// Runs a task of the app until it has nothing more to say.
        async fn messages(task: Task<Message>) -> Vec<Message> {
            let Some(mut stream) = iced_runtime::task::into_stream(task) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            while let Ok(Some(action)) = tokio::time::timeout(Duration::from_millis(400), stream.next()).await
            {
                if let iced_runtime::Action::Output(message) = action {
                    out.push(message);
                }
            }
            out
        }

        /// One tick of the app: the report it hands over, if any.
        async fn tick(&mut self) -> Option<Request> {
            let task = self.app.update(Message::ReportTick);
            for message in Self::messages(task).await {
                // The request's own timeout task is not waited for.
                drop(self.app.update(message));
            }
            self.service.try_recv().ok()
        }

        /// The service answers a request.
        fn answer(&mut self, request: &Request, response: Response) {
            let message = ServiceMessage::Response {
                id: request.id,
                response,
            };
            drop(self.app.update(Message::Ipc(ipc::Event::Message(message))));
            // The wait before the next attempt is not part of what is tested.
            self.app.reports.next = Instant::now();
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn failure(code: FailureCode) -> Response {
        Response::Error(Failure {
            code,
            detail: String::new(),
        })
    }

    fn crash_report(game: &str) -> Report {
        let mut report = Report::new(Kind::Crash);
        report.game = game.to_owned();
        report.created = now_unix();
        report
    }

    #[tokio::test]
    async fn a_report_leaves_the_queue_only_after_the_service_stored_it() {
        let mut rig = rig("handoff", true);
        let crash = crash_report("Zelda");
        rig.outbox
            .push(&crash, Some(b"MDMP dump"))
            .unwrap_or_else(|e| panic!("{e}"));
        let on_disk = rig.outbox.entries();

        // Handed over once, with exactly what is on disk.
        let request = rig.tick().await.unwrap_or_else(|| panic!("handed over"));
        let overlan_ipc::RequestKind::SubmitReport { report } = &request.command else {
            panic!("{:?}", request.command);
        };
        let loaded = rig.outbox.load(&on_disk[0]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(report.id, crash.id);
        assert_eq!(report.json.as_bytes(), loaded.json.as_slice());
        assert_eq!(report.dump, b"MDMP dump");
        assert_eq!(report.game, "Zelda");
        assert!(rig.tick().await.is_none(), "one at a time");
        assert_eq!(
            rig.outbox.entries().len(),
            1,
            "still queued while the service works"
        );

        // Not now (the server is busy, a game opened): it stays, and is tried again.
        rig.answer(&request, failure(FailureCode::Busy));
        assert_eq!(rig.outbox.entries().len(), 1);
        let again = rig.tick().await.unwrap_or_else(|| panic!("tried again"));
        rig.answer(&again, failure(FailureCode::Unreachable));
        assert_eq!(rig.outbox.entries().len(), 1);

        // Stored: only now it goes.
        let third = rig.tick().await.unwrap_or_else(|| panic!("tried again"));
        rig.answer(&third, Response::Ok);
        assert_eq!(rig.outbox.entries(), Vec::new());
        assert!(rig.tick().await.is_none());
    }

    #[tokio::test]
    async fn a_report_the_service_refuses_as_malformed_is_dropped_and_the_next_goes() {
        let mut rig = rig("refused", true);
        let (first, second) = (crash_report("A"), crash_report("B"));
        rig.outbox.push(&first, None).unwrap_or_else(|e| panic!("{e}"));
        rig.outbox.push(&second, None).unwrap_or_else(|e| panic!("{e}"));
        let request = rig.tick().await.unwrap_or_else(|| panic!("handed over"));
        rig.answer(&request, failure(FailureCode::InvalidInput));
        assert_eq!(rig.outbox.entries().len(), 1);
        assert!(rig.tick().await.is_some(), "the next one goes");
    }

    #[tokio::test]
    async fn nothing_is_handed_over_while_a_game_runs_or_the_server_cannot_take_it() {
        let mut rig = rig("waits", true);
        rig.outbox
            .push(&crash_report("Zelda"), None)
            .unwrap_or_else(|e| panic!("{e}"));
        // A game started from the app is running.
        let child = std::process::Command::new(std::env::current_exe().unwrap_or_default())
            .arg("--list")
            .spawn()
            .unwrap_or_else(|e| panic!("{e}"));
        rig.app.running = Some(Running::new(child, "Zelda".into()));
        assert!(rig.tick().await.is_none(), "a game runs");
        assert_eq!(rig.outbox.entries().len(), 1);
        rig.app.running = None;
        // The server does not announce reports (an older one).
        if let Some(snapshot) = rig.app.snapshot.as_mut() {
            snapshot.reports = false;
        }
        assert!(rig.tick().await.is_none(), "the server does not take reports");
        // Not connected to the network.
        if let Some(snapshot) = rig.app.snapshot.as_mut() {
            snapshot.reports = true;
            snapshot.status = Status::Connecting;
        }
        assert!(rig.tick().await.is_none(), "not connected");
        if let Some(snapshot) = rig.app.snapshot.as_mut() {
            snapshot.status = Status::Connected;
        }
        assert!(rig.tick().await.is_some(), "now it goes");
    }

    #[tokio::test]
    async fn turning_diagnostics_off_stops_and_throws_away_everything_automatic() {
        let mut rig = rig("off", true);
        rig.outbox
            .push(&session("Contra"), None)
            .unwrap_or_else(|e| panic!("{e}"));
        rig.outbox
            .push(&crash_report("Zelda"), Some(b"dump"))
            .unwrap_or_else(|e| panic!("{e}"));
        let mut problem = Report::new(Kind::Problem);
        problem.problem = Some("it froze".into());
        rig.outbox.push(&problem, None).unwrap_or_else(|e| panic!("{e}"));

        // From the settings toggle: at once, without waiting for a connection.
        drop(rig.app.perform(crate::action::Action::SetDiagnostics(false)));
        assert!(!rig.app.prefs.diagnostics);
        let left = rig.outbox.entries();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].kind, Kind::Problem, "what the member wrote stays");
        assert_eq!(rig.outbox.last_session(), None);

        // A crash of the app written afterwards (its handler lives until the
        // next start) is never sent.
        rig.outbox
            .push(&crash_report("App"), None)
            .unwrap_or_else(|e| panic!("{e}"));
        let request = rig.tick().await.unwrap_or_else(|| panic!("the problem goes"));
        let overlan_ipc::RequestKind::SubmitReport { report } = &request.command else {
            panic!("{:?}", request.command);
        };
        assert_eq!(report.kind, ReportKind::Problem);
        rig.answer(&request, Response::Ok);
        assert!(rig.tick().await.is_none());
        assert_eq!(rig.outbox.entries(), Vec::new(), "the crash was thrown away too");
    }

    #[test]
    fn the_one_time_notice_is_shown_once_and_can_turn_diagnostics_off() {
        let mut app = app_with(crate::i18n::Lang::En, Some(snapshot(Status::Connected)));
        app.prefs.diagnostics_noticed = false;
        app.prefs.diagnostics = true;
        // Got it: kept on, and the notice is gone for good.
        drop(app.update(Message::DiagnosticsNotice(false)));
        assert!(app.prefs.diagnostics_noticed && app.prefs.diagnostics);
        // Turn off, from the notice.
        app.prefs.diagnostics_noticed = false;
        drop(app.update(Message::DiagnosticsNotice(true)));
        assert!(app.prefs.diagnostics_noticed && !app.prefs.diagnostics);
    }

    #[tokio::test]
    async fn a_report_caught_by_a_service_stop_goes_once_it_is_back() {
        let mut rig = rig("service-stop", true);
        rig.outbox
            .push(&crash_report("Zelda"), None)
            .unwrap_or_else(|e| panic!("{e}"));
        let stop = || Message::Ipc(ipc::Event::Disconnected(ipc::LinkIssue::NotRunning));

        // The service stops with the report on its way.
        assert!(rig.tick().await.is_some(), "handed over");
        drop(rig.app.update(stop()));
        // While it is away nothing is taken, and the user is told nothing.
        rig.app.reports.next = Instant::now();
        assert!(rig.tick().await.is_none());
        assert!(rig.app.toast.is_none());

        let (handle, service) = Handle::detached();
        rig.service = service;
        drop(rig.app.update(Message::Ipc(ipc::Event::Connected(handle))));
        rig.app.reports.next = Instant::now();
        assert!(rig.tick().await.is_some(), "handed over again");
    }

    #[tokio::test]
    async fn a_report_whose_request_cannot_be_written_is_tried_again() {
        let mut rig = rig("closed-handle", true);
        rig.outbox
            .push(&crash_report("Zelda"), None)
            .unwrap_or_else(|e| panic!("{e}"));
        rig.service.close();
        assert!(rig.tick().await.is_none(), "the connection is gone");

        let (handle, service) = Handle::detached();
        rig.service = service;
        drop(rig.app.update(Message::Ipc(ipc::Event::Connected(handle))));
        rig.app.reports.next = Instant::now();
        assert!(rig.tick().await.is_some(), "handed over again");
    }
}
