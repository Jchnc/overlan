//! The session summary of a Switch game played in Ryubing, or of a game
//! played in Lichii.
//!
//! Overlan Play writes the summary of the games it runs. A Switch game
//! played with the member's own copy runs in Ryubing alone, so the app keeps
//! its summary instead: how long it ran, how the connection to each friend
//! went meanwhile (sampled from the service once a second), and what
//! Ryubing's log says about the speed of the game (Lichii's says nothing of
//! it, only which card it drew with and what went wrong). Without it, the
//! report of a problem after such a game carried an older game's summary.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use overlan_diag::{Kind, Machine, PeerStats, Report, Session, scrub};
use overlan_ipc::{Member, PathKind};

use crate::play::catalog::Console;
use crate::play::library::Game;

/// The session's mode name in reports.
pub(crate) const MODE: &str = "switch";
/// The most round trips kept per friend: four hours, one a second.
const MAX_SAMPLES: usize = 4 * 3600;
/// The most friends a summary lists, those seen longest first.
const MAX_PEERS: usize = 8;
/// How much of Ryubing's log is read from its end: hours of a game.
const MAX_LOG_READ: u64 = 16 * 1024 * 1024;
/// How much of what Ryubing logged a report carries.
const TAIL_BYTES: usize = 12 * 1024;
/// A log file written this long before the game started is an older one.
const LOG_SLACK: Duration = Duration::from_secs(10);
/// What starts the line Overlan's build of Ryubing writes every ten seconds
/// with `--overlan-stats` (see `third_party/ryubing/README.md`).
const STATS: &str = "Overlan stats:";
/// What starts Ryubing's line naming the graphics card.
const GPU: &str = "PrintGpuInformation:";
/// Ryubing's lines saying the game waited for the graphics card.
const STALLS: [&str; 2] = ["GPU processing thread is too slow", "took more than 1000ms"];

/// What starts Lichii's line naming the graphics card, and what marks its
/// lines about something wrong.
const LICHII_GPU: &str = "Report: Device: ";
const LICHII_TROUBLE: [&str; 2] = ["<Error>", "<Critical>"];

/// Where an emulator logs.
#[derive(Debug, Clone)]
enum Log {
    /// Ryubing's `Logs` folder, with a file per run.
    Ryubing(PathBuf),
    /// Lichii's file, started afresh every run.
    Lichii(PathBuf),
}

/// A Switch game running in its emulator, as the report will tell it.
#[derive(Debug, Clone)]
pub(crate) struct Recorder {
    title: String,
    started: Instant,
    wall: SystemTime,
    /// The console's id.
    console: &'static str,
    log: Log,
    /// The emulator's build (`ryujinx-1.4.0-overlan4-win_x64`).
    core: Option<String>,
    peers: BTreeMap<u32, Seen>,
}

/// How one friend's connection went.
#[derive(Debug, Clone, Default)]
struct Seen {
    name: String,
    rtts: Vec<u32>,
    jitter_sum: u64,
    loss_sum: u64,
    samples: u64,
    route: Option<PathKind>,
}

/// What Ryubing's log said.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct LogFacts {
    /// The graphics card the emulator drew with.
    pub(crate) renderer: Option<String>,
    /// Frames per second, one figure per ten seconds.
    fps: Vec<f32>,
    /// The lowest one-second figure.
    low: Option<f32>,
    /// Times the game waited for the graphics card.
    stalls: u64,
    /// Warnings, errors and figures, the newest last.
    tail: String,
}

impl Recorder {
    /// A game of `program`'s (Ryubing's executable) starting now.
    pub(crate) fn new(title: String, program: &Path) -> Self {
        let folder = program.parent().unwrap_or(program);
        let log = Log::Ryubing(folder.join("Logs"));
        Self::with(title, Console::Switch, log, build(program, "ryujinx-"))
    }

    /// `game` starting now in Lichii (`program`), which logs to `log`.
    pub(crate) fn lichii(game: &Game, program: &Path, log: PathBuf) -> Self {
        Self::with(
            game.title.clone(),
            game.console,
            Log::Lichii(log),
            build(program, "lichii-"),
        )
    }

    fn with(title: String, console: Console, log: Log, core: Option<String>) -> Self {
        Self {
            title,
            console: console.id(),
            started: Instant::now(),
            wall: SystemTime::now(),
            log,
            core,
            peers: BTreeMap::new(),
        }
    }

    /// Notes the connection to each friend online now.
    pub(crate) fn sample(&mut self, members: &[Member]) {
        for member in members.iter().filter(|m| m.online) {
            let Some(rtt) = member.quality.rtt_ms else {
                continue;
            };
            let seen = self.peers.entry(member.node_id).or_default();
            member.name.clone_into(&mut seen.name);
            if seen.rtts.len() < MAX_SAMPLES {
                seen.rtts.push(rtt);
            }
            seen.jitter_sum += u64::from(member.quality.jitter_ms.unwrap_or(0));
            seen.loss_sum += u64::from(member.quality.loss_pct.unwrap_or(0));
            seen.samples += 1;
            seen.route = member.path.or(seen.route);
        }
    }

    /// Reads the emulator's log of this game (blocking: call it off the UI).
    pub(crate) fn read_log(&self) -> LogFacts {
        let since = self.wall.checked_sub(LOG_SLACK).unwrap_or(self.wall);
        match &self.log {
            Log::Ryubing(folder) => newest_log(folder, since).and_then(|path| read_log(&path, MAX_LOG_READ)),
            Log::Lichii(path) => std::fs::metadata(path)
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified >= since)
                .then(|| read_lichii_log(path, MAX_LOG_READ))
                .flatten(),
        }
        .unwrap_or_default()
    }

    /// The summary so far. `machine` is what is known about the computer
    /// (from Overlan Play's last summary); Ryubing's log adds the card it
    /// drew with.
    pub(crate) fn report(&self, facts: LogFacts, mut machine: Machine) -> Report {
        let mut report = Report::new(Kind::Session);
        report.game.clone_from(&self.title);
        report.console = Some(self.console.to_owned());
        env!("CARGO_PKG_VERSION").clone_into(&mut report.versions.play);
        report.versions.app = Some(env!("CARGO_PKG_VERSION").to_owned());
        report.versions.core.clone_from(&self.core);
        machine.os = overlan_diag::os_version();
        if facts.renderer.is_some() {
            machine.renderer = facts.renderer;
        }
        report.machine = machine;
        let mut peers: Vec<&Seen> = self.peers.values().collect();
        peers.sort_by_key(|seen| std::cmp::Reverse(seen.samples));
        let (fps_median, fps_low1) = fps_figures(&facts.fps, facts.low);
        report.session = Some(Session {
            mode: MODE.to_owned(),
            secs: u32::try_from(self.started.elapsed().as_secs()).unwrap_or(u32::MAX),
            fps_median,
            fps_low1,
            target_fps: if facts.fps.is_empty() { 0.0 } else { 60.0 },
            peers: peers.into_iter().take(MAX_PEERS).map(Seen::stats).collect(),
            stalls: facts.stalls,
            ..Session::default()
        });
        report.log_tail = (!facts.tail.is_empty()).then(|| scrub::text(&facts.tail));
        report
    }
}

impl Seen {
    fn stats(&self) -> PeerStats {
        let mut sorted = self.rtts.clone();
        sorted.sort_unstable();
        let samples = self.samples.max(1);
        PeerStats {
            name: self.name.clone(),
            ping_ms: sorted.last().map(|&worst| (sorted[sorted.len() / 2], worst)),
            #[allow(clippy::cast_precision_loss)]
            jitter_ms: Some(self.jitter_sum as f32 / samples as f32),
            // Percent to per thousand.
            loss_permille: u16::try_from(self.loss_sum * 10 / samples).ok(),
            route: self.route.map(|path| {
                match path {
                    PathKind::Direct => "direct",
                    PathKind::Relay => "relay",
                    PathKind::Shortcut => "shortcut",
                }
                .to_owned()
            }),
        }
    }
}

/// The median of the ten-second figures, and the lowest second.
fn fps_figures(fps: &[f32], low: Option<f32>) -> (f32, f32) {
    let mut sorted = fps.to_vec();
    sorted.sort_by(f32::total_cmp);
    let Some(&lowest) = sorted.first() else {
        return (0.0, 0.0);
    };
    (sorted[sorted.len() / 2], low.unwrap_or(lowest))
}

/// The build in the path of an emulator's program: the folder whose name
/// starts with `start`.
fn build(program: &Path, start: &str) -> Option<String> {
    program
        .ancestors()
        .filter_map(|dir| dir.file_name()?.to_str())
        .find(|name| name.starts_with(start))
        .map(str::to_owned)
}

/// Reads Lichii's log: the card, named in the first seconds, and the last of
/// what went wrong. Only its first `max` bytes: a game that keeps failing
/// repeats itself.
fn read_lichii_log(path: &Path, max: u64) -> Option<LogFacts> {
    let mut facts = LogFacts::default();
    let mut kept: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let mut kept_bytes = 0;
    let mut reader = BufReader::new(File::open(path).ok()?.take(max));
    let mut raw = Vec::new();
    while reader.read_until(b'\n', &mut raw).ok()? > 0 {
        let line = String::from_utf8_lossy(&raw).trim_end().to_owned();
        raw.clear();
        if facts.renderer.is_none()
            && let Some((_, gpu)) = line.split_once(LICHII_GPU)
        {
            facts.renderer = Some(gpu.trim().to_owned());
        }
        if LICHII_TROUBLE.iter().any(|mark| line.contains(mark)) {
            kept_bytes += line.len() + 1;
            kept.push_back(line);
            while kept_bytes > TAIL_BYTES {
                let Some(old) = kept.pop_front() else { break };
                kept_bytes -= old.len() + 1;
            }
        }
    }
    facts.tail = kept.into_iter().collect::<Vec<_>>().join("\n");
    Some(facts)
}

/// The newest `.log` in `folder` written since `since`.
fn newest_log(folder: &Path, since: SystemTime) -> Option<PathBuf> {
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("log"))
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .filter(|(modified, _)| *modified >= since)
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

/// Reads up to the last `max` bytes of a Ryubing log. Its first lines (the
/// graphics card) are read too when the rest is cut.
pub(crate) fn read_log(path: &Path, max: u64) -> Option<LogFacts> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut facts = LogFacts::default();
    if len > max {
        // The card is named in the first seconds.
        let head = BufReader::new(File::open(path).ok()?).take(64 * 1024);
        for line in head.lines().map_while(Result::ok) {
            if let Some(gpu) = renderer(&line) {
                facts.renderer = Some(gpu);
                break;
            }
        }
        file.seek(SeekFrom::Start(len - max)).ok()?;
    }
    let mut kept = std::collections::VecDeque::new();
    let mut kept_bytes = 0;
    // Bytes, not lines: a log is not always valid UTF-8.
    let mut reader = BufReader::new(file);
    let mut raw = Vec::new();
    let mut first = len > max;
    while reader.read_until(b'\n', &mut raw).ok()? > 0 {
        let line = String::from_utf8_lossy(&raw).trim_end().to_owned();
        raw.clear();
        if std::mem::take(&mut first) {
            // Cut in the middle of a line.
            continue;
        }
        facts.note(&line);
        if worth_keeping(&line) {
            kept_bytes += line.len() + 1;
            kept.push_back(line);
            while kept_bytes > TAIL_BYTES {
                let Some(old) = kept.pop_front() else { break };
                kept_bytes -= old.len() + 1;
            }
        }
    }
    facts.tail = kept.into_iter().collect::<Vec<_>>().join("\n");
    Some(facts)
}

impl LogFacts {
    fn note(&mut self, line: &str) {
        if self.renderer.is_none()
            && let Some(gpu) = renderer(line)
        {
            self.renderer = Some(gpu);
        }
        if STALLS.iter().any(|stall| line.contains(stall)) {
            self.stalls += 1;
        }
        if let Some((_, figures)) = line.split_once(STATS) {
            let figure = |key: &str| {
                figures
                    .split_whitespace()
                    .filter_map(|pair| pair.split_once('='))
                    .find(|(k, _)| *k == key)
                    .and_then(|(_, value)| value.trim_end_matches('%').parse::<f32>().ok())
            };
            // Loading (no frame in ten seconds) says nothing about the speed.
            if let Some(fps) = figure("fps").filter(|&fps| fps > 0.0) {
                self.fps.push(fps);
                if let Some(low) = figure("low") {
                    self.low = Some(self.low.map_or(low, |lowest| lowest.min(low)));
                }
            }
        }
    }
}

/// `AMD Radeon(TM) 610M (Vulkan v1.3.260, Driver: ...)` from Ryubing's line.
fn renderer(line: &str) -> Option<String> {
    let (_, gpu) = line.split_once(GPU)?;
    let gpu = gpu.trim();
    (!gpu.is_empty() && !gpu.starts_with("GPU Memory")).then(|| gpu.to_owned())
}

/// Ryubing logs its level as `|W|`; stubs (`|S|`) and guest output repeat
/// for nothing, plain information is kept only for the figures and the card.
fn worth_keeping(line: &str) -> bool {
    let level = line.split('|').nth(1).unwrap_or("");
    matches!(level, "W" | "E" | "N") || line.contains(STATS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use overlan_ipc::{Quality, Role};
    use std::net::Ipv4Addr;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("overlan-switch-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        dir
    }

    const LOG: &str = "\
00:00:00.558 |I| Configuration LogValueChange: PreferredGpu set to: \n\
00:00:01.373 |I| Loader Start: Application Loaded: Mario Kart 8 Deluxe v1.0.0 [0100152000022000] [32-bit]\n\
00:00:02.031 |N| GUI.RenderThread Gpu PrintGpuInformation: AMD Radeon(TM) 610M (Vulkan v1.3.260, Driver: AMD 24.1)\n\
00:00:02.032 |N| GUI.RenderThread Gpu PrintGpuInformation: GPU Memory: 512 MiB\n\
00:00:06.000 |I| .NET TP Worker Application : Overlan stats: fps=0.0 low=0.0 speed=0% frame_ms=0.0 worst_ms=0.0 fifo=0%\n\
00:00:04.401 |S| {Nv} ServiceNv SetErrorNotifier: Stubbed. \n\
00:00:08.505 |W| {Nv} ServiceNv Wait: GPU processing thread is too slow, waiting on CPU...\n\
00:00:10.000 |I| Overlan.Stats Application Log: Overlan stats: fps=41.0 low=30.5 speed=68% frame_ms=24.4 worst_ms=95.0 fifo=99%\n\
00:00:19.640 |E| {Nv} Gpu WaitOnSyncpoint: Wait on syncpoint 1 for threshold 23138 took more than 1000ms, resuming execution...\n\
00:00:20.000 |I| Overlan.Stats Application Log: Overlan stats: fps=48.0 low=33.0 speed=80% frame_ms=20.8 worst_ms=60.0 fifo=97%\n\
00:00:30.000 |I| Overlan.Stats Application Log: Overlan stats: fps=55.0 low=50.0 speed=92% frame_ms=18.2 worst_ms=40.0 fifo=90%\n";

    #[test]
    fn ryubings_log_tells_the_card_the_speed_and_the_stalls() {
        let dir = temp("log");
        let path = dir.join("Ryujinx_1.4.0.log");
        std::fs::write(&path, LOG).unwrap_or_else(|e| panic!("{e}"));
        let facts = read_log(&path, MAX_LOG_READ).unwrap_or_default();
        assert_eq!(
            facts.renderer.as_deref(),
            Some("AMD Radeon(TM) 610M (Vulkan v1.3.260, Driver: AMD 24.1)")
        );
        assert_eq!(facts.fps, vec![41.0, 48.0, 55.0]);
        assert_eq!(facts.low, Some(30.5));
        assert_eq!(facts.stalls, 2);
        assert!(facts.tail.contains("too slow") && facts.tail.contains("Overlan stats: fps=55.0"));
        assert!(
            !facts.tail.contains("Stubbed") && !facts.tail.contains("Loader Start"),
            "{}",
            facts.tail
        );

        // A long log is read from its end, and its card from its start.
        let long = (0..200).fold(LOG.to_owned(), |text, n| {
            text + &format!(
                "00:01:{n:02}.000 |I| Overlan.Stats Application Log: Overlan stats: fps=60.0 low=58.0\n"
            )
        });
        std::fs::write(&path, &long).unwrap_or_else(|e| panic!("{e}"));
        let facts = read_log(&path, 4096).unwrap_or_default();
        assert!(
            facts
                .renderer
                .is_some_and(|gpu| gpu.starts_with("AMD Radeon(TM) 610M"))
        );
        assert!(facts.fps.iter().all(|&fps| (fps - 60.0).abs() < f32::EPSILON));
        assert_eq!(facts.stalls, 0, "the stalls were before the part read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn member(id: u32, name: &str, rtt: u32, path: PathKind) -> Member {
        Member {
            node_id: id,
            name: name.to_owned(),
            address: Ipv4Addr::new(10, 88, 0, 2),
            role: Role::Member,
            online: true,
            last_seen: 0,
            hosting: None,
            path: Some(path),
            quality: Quality {
                rtt_ms: Some(rtt),
                loss_pct: Some(1),
                jitter_ms: Some(4),
            },
            server_rtt_ms: None,
            paths: Vec::new(),
            route: None,
            direct: overlan_ipc::DirectState::default(),
            nat_strict: None,
            racing: false,
            up_to_date: None,
            version: None,
            note: None,
        }
    }

    #[test]
    fn the_summary_tells_the_game_the_speed_and_each_friends_connection() {
        let dir = temp("recorder");
        let program = dir
            .join("ryujinx-1.4.0-overlan4-win_x64")
            .join("publish")
            .join("Ryujinx.exe");
        std::fs::create_dir_all(program.parent().unwrap_or(&dir).join("Logs"))
            .unwrap_or_else(|e| panic!("{e}"));
        let mut recorder = Recorder::new("Mario Kart 8 Deluxe".into(), &program);
        std::fs::write(program.with_file_name("Logs").join("Ryujinx.log"), LOG)
            .unwrap_or_else(|e| panic!("{e}"));
        for rtt in [130, 150, 900] {
            recorder.sample(&[
                member(1, "Jean", rtt, PathKind::Direct),
                member(4, "Maryory", 60, PathKind::Relay),
            ]);
        }
        let mut offline = member(5, "Ana", 40, PathKind::Direct);
        offline.online = false;
        recorder.sample(&[offline, member(4, "Maryory", 62, PathKind::Relay)]);

        let report = recorder.report(recorder.read_log(), Machine::default());
        assert_eq!(
            (report.kind, report.game.as_str()),
            (Kind::Session, "Mario Kart 8 Deluxe")
        );
        assert_eq!(report.console.as_deref(), Some("switch"));
        assert_eq!(
            report.versions.core.as_deref(),
            Some("ryujinx-1.4.0-overlan4-win_x64")
        );
        assert!(report.machine.renderer.is_some_and(|gpu| gpu.contains("610M")));
        let session = report.session.unwrap_or_default();
        assert_eq!(session.mode, MODE);
        assert_eq!(
            (session.fps_median, session.fps_low1, session.stalls),
            (48.0, 30.5, 2)
        );
        let names: Vec<_> = session.peers.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            ["Maryory", "Jean"],
            "seen longest first, never who was offline"
        );
        let jean = &session.peers[1];
        assert_eq!(jean.ping_ms, Some((150, 900)));
        assert_eq!(
            (jean.loss_permille, jean.route.as_deref()),
            (Some(10), Some("direct"))
        );
        assert!(report.log_tail.is_some_and(|tail| tail.contains("too slow")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A real log: `OVERLAN_TEST_RYUBING_LOGS` names the `Logs` folder of a
    /// Ryubing that ran a game with `--overlan-stats`.
    #[test]
    #[ignore = "needs a real Ryubing log"]
    fn a_real_ryubing_log_reads() {
        let Some(logs) = std::env::var_os("OVERLAN_TEST_RYUBING_LOGS") else {
            return;
        };
        let path = newest_log(Path::new(&logs), SystemTime::UNIX_EPOCH).unwrap_or_else(|| panic!("no log"));
        let facts = read_log(&path, MAX_LOG_READ).unwrap_or_else(|| panic!("unreadable"));
        eprintln!("{facts:#?}");
        assert!(facts.renderer.is_some(), "the card is named");
        assert!(!facts.fps.is_empty(), "figures were read");
    }

    #[test]
    fn lichiis_log_tells_the_card_and_what_went_wrong() {
        let dir = temp("lichii");
        let log = dir.join("eden_log.txt");
        std::fs::write(
            &log,
            "[   0.1] Frontend <Info> main_window.cpp:1:BootGame: Lichii starting...\n\
             [   2.3] Render.Vulkan <Info> renderer_vulkan.cpp:488:Report: Device: NVIDIA GeForce RTX 4070\n\
             [   2.7] Debug <Critical> service.cpp:184:operator(): assert Unknown function\n\
             [   3.0] Render.Vulkan <Warning> vk_present_manager.cpp:707: The surface changed size\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let program = dir.join("lichii-build-731-win_x64").join("lichii.exe");
        let game = Game {
            path: "Kart.nup".into(),
            title: "Kart".into(),
            console: Console::Switch,
            size: 1,
            together: Console::Switch.together(),
            archive: None,
            players: crate::play::players::Players::default(),
            extras: None,
            lichii: false,
        };
        let recorder = Recorder::lichii(&game, &program, log);
        let report = recorder.report(recorder.read_log(), Machine::default());
        assert_eq!(report.versions.core.as_deref(), Some("lichii-build-731-win_x64"));
        assert_eq!(
            report.machine.renderer.as_deref(),
            Some("NVIDIA GeForce RTX 4070")
        );
        let tail = report.log_tail.unwrap_or_default();
        assert!(
            tail.contains("Unknown function") && !tail.contains("surface"),
            "{tail}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_figures_the_speed_is_left_out() {
        assert_eq!(fps_figures(&[], None), (0.0, 0.0));
        assert_eq!(fps_figures(&[60.0, 30.0, 59.0], None), (59.0, 30.0));
    }
}
