//! What this program tells the owner of the network when something goes
//! wrong (see `docs/ARCHITECTURE.md`, "Diagnostic reports").
//!
//! Overlan starts Overlan Play with `OVERLAN_DIAG_DIR` set when the member
//! allows diagnostics; without it nothing here does anything. Three things
//! are written into that queue (Overlan sends them later, never while a
//! game runs):
//!
//! - a summary of every game session ([`Recorder`]): written once, when the
//!   game ends, from numbers the player measures anyway;
//! - a crash report with a minidump (see `overlan_diag::crash`), when the
//!   program dies;
//! - the desyncs and the encoders that failed, which both of those carry.
//!
//! The only per-frame work is [`Recorder::frame`]: one counter in a fixed
//! table. Everything else runs every few seconds or at the end.

// Figures are told, not computed with: a frame rate or a count to a float
// loses nothing a report needs.
#![allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use overlan_diag::{Desync, Gpu, Kind, Machine, Outbox, PeerStats, Report, Rollback, Session, scrub};

use crate::nerd::{Insight, Kind as Mode};
use crate::route::Routes;

/// Width of one bucket of the frame time table, in microseconds.
const BUCKET_US: u64 = 100;
/// Buckets: frames up to 51 ms are told apart, slower ones share the last.
const BUCKETS: usize = 512;
/// A gap between frames longer than this was a pause, not a frame.
const PAUSE: Duration = Duration::from_millis(500);
/// Sessions shorter than this are not worth a report.
const SHORTEST: Duration = Duration::from_secs(20);
/// How often the slow numbers (peers, routes) are looked at.
const EVERY: Duration = Duration::from_secs(5);
/// Round trips kept per player (one per look: over an hour).
const MAX_PINGS: usize = 720;
/// Desyncs kept.
const MAX_DESYNCS: usize = 8;
/// The most characters of a player's description of a problem.
const MAX_PROBLEM: usize = 300;
/// How much of the log a report of a problem carries.
const LOG_BYTES: u64 = 16 * 1024;

/// What a report needs to know about the program right now, for a crash
/// report written by a thread that cannot ask the player.
#[derive(Debug, Default)]
struct Live {
    game: String,
    console: Option<String>,
    core: Option<String>,
    fps: Option<f32>,
}

static LIVE: Mutex<Live> = Mutex::new(Live {
    game: String::new(),
    console: None,
    core: None,
    fps: None,
});
/// The computer's facts, found on a thread at the start.
static MACHINE: OnceLock<Machine> = OnceLock::new();
static PADS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The OpenGL renderer and vendor, noted once when the window opens.
static RENDERER: OnceLock<String> = OnceLock::new();
/// Things that happened that the session summary should tell.
static NOTES: Mutex<Notes> = Mutex::new(Notes {
    fallbacks: Vec::new(),
    desyncs: Vec::new(),
});

#[derive(Debug)]
struct Notes {
    fallbacks: Vec<String>,
    desyncs: Vec<Desync>,
}

/// An encoder that could not be used, and why.
// Only the Windows encoders report failures.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn note_fallback(encoder: &str, reason: &str) {
    if let Ok(mut notes) = NOTES.lock()
        && notes.fallbacks.len() < 8
    {
        notes
            .fallbacks
            .push(format!("{encoder}: {}", scrub::text(reason)));
    }
}

/// The games stopped matching: the frame and both fingerprints.
pub(crate) fn note_desync(frame: i32, local: Option<u128>, remote: Option<u128>) {
    let show = |sum: Option<u128>| sum.map_or_else(|| "none".to_owned(), |s| format!("{s:032x}"));
    if let Ok(mut notes) = NOTES.lock()
        && notes.desyncs.len() < MAX_DESYNCS
    {
        notes.desyncs.push(Desync {
            frame,
            checksums: vec![
                format!("local {}", show(local)),
                format!("remote {}", show(remote)),
            ],
        });
    }
}

/// The graphics driver's own name for itself (`GL_RENDERER`, `GL_VENDOR`),
/// asked once when the first window opens (never per frame). Without
/// diagnostics nothing is kept.
pub(crate) fn note_renderer(renderer: &str, vendor: &str) {
    if crate::debug::tells() {
        crate::debug::fact("card", scrub::text(renderer));
    }
    if overlan_diag::outbox_from_env().is_some() {
        let _ = RENDERER.set(scrub::text(&format!("{renderer} ({vendor})")));
    }
}

/// Sets up what the member allowed: the crash handler and the facts about
/// this computer.
pub(crate) fn init() {
    let Some(outbox) = overlan_diag::outbox_from_env() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("overlan-machine".to_owned())
        .spawn(|| {
            let _ = MACHINE.set(machine());
        });
    #[cfg(windows)]
    overlan_diag::crash::install(overlan_diag::crash::Setup {
        outbox,
        log: std::env::var_os(overlan_diag::ENV_LOG).map(Into::into),
        context: crash_context,
        in_driver: || crate::share::encoder::encoder_notes().1,
    });
    #[cfg(not(windows))]
    drop(outbox);
}

/// A report with what is known about the program and the computer.
fn base(kind: Kind) -> Report {
    let mut report = Report::new(kind);
    env!("CARGO_PKG_VERSION").clone_into(&mut report.versions.play);
    report.machine = MACHINE.get().cloned().unwrap_or_else(|| Machine {
        os: std::env::consts::OS.to_owned(),
        ..Machine::default()
    });
    let (dead, _) = crate::share::encoder::encoder_notes();
    report.machine.failed_encoders.extend(dead);
    // `try_lock`: a crash report must not wait for a thread that died holding it.
    if let Ok(pads) = PADS.try_lock() {
        report.machine.pads.clone_from(&pads);
    }
    report.machine.renderer = RENDERER.get().cloned();
    report
}

/// The report of a crash, before the handler adds the crash itself. It
/// never waits for a lock the crashed thread may hold.
#[cfg(windows)]
fn crash_context() -> Report {
    let mut report = base(Kind::Crash);
    if let Ok(live) = LIVE.try_lock() {
        report.game.clone_from(&live.game);
        report.console.clone_from(&live.console);
        report.versions.core.clone_from(&live.core);
        report.crash = Some(overlan_diag::Crash {
            last_fps: live.fps,
            ..overlan_diag::Crash::default()
        });
    }
    if let Ok(notes) = NOTES.try_lock() {
        report.desyncs.clone_from(&notes.desyncs);
    }
    report
}

/// The computer: Windows build and graphics cards.
fn machine() -> Machine {
    Machine {
        os: overlan_diag::os_version(),
        gpus: crate::share::encoder::graphics_cards()
            .into_iter()
            .map(|(name, driver)| Gpu {
                name,
                driver: Some(driver),
            })
            .collect(),
        ..Machine::default()
    }
}

/// A test hook: `OVERLAN_PLAY_TEST_CRASH=<seconds>:<access|panic>` makes the
/// player die on purpose, to see the crash report it leaves.
#[derive(Debug, Clone, Copy)]
struct TestCrash {
    at: Duration,
    panic: bool,
}

impl TestCrash {
    fn from_env() -> Option<Self> {
        Self::parse(&std::env::var("OVERLAN_PLAY_TEST_CRASH").ok()?)
    }

    fn parse(text: &str) -> Option<Self> {
        let (secs, how) = text.split_once(':')?;
        Some(Self {
            at: Duration::from_secs(secs.parse().ok()?),
            panic: how == "panic",
        })
    }

    #[allow(unsafe_code)]
    fn fire(self) {
        assert!(!self.panic, "OVERLAN_PLAY_TEST_CRASH: a panic on purpose");
        // SAFETY: not valid at all: a write through a null pointer is the
        // crash this hook exists to cause.
        unsafe { std::ptr::null_mut::<u8>().write_volatile(1) };
    }
}

/// What one other player measured like, over the session.
#[derive(Debug, Default)]
struct Seen {
    name: String,
    pings: Vec<u32>,
    loss_permille: Option<u16>,
    jitter: (f64, u32),
    route: Option<String>,
}

/// Measures a game session for its summary.
#[derive(Debug)]
pub(crate) struct Recorder {
    outbox: Outbox,
    started: Instant,
    last_frame: Option<Instant>,
    /// Frame intervals by length (see [`BUCKET_US`]).
    gaps: Box<[u32; BUCKETS]>,
    frames: u64,
    next_look: Instant,
    peers: BTreeMap<usize, Seen>,
    insight: Insight,
    /// How fast the game ran in the last few seconds.
    fps: Option<f32>,
    test_crash: Option<TestCrash>,
}

impl Recorder {
    /// A recorder, when the member allows diagnostics.
    pub(crate) fn from_env() -> Option<Self> {
        let outbox = overlan_diag::outbox_from_env()?;
        let now = Instant::now();
        Some(Self {
            outbox,
            started: now,
            last_frame: None,
            gaps: Box::new([0; BUCKETS]),
            frames: 0,
            next_look: now + EVERY,
            peers: BTreeMap::new(),
            insight: Insight::default(),
            fps: None,
            test_crash: TestCrash::from_env(),
        })
    }

    /// One game frame began at `at`. The only call made for every frame.
    pub(crate) fn frame(&mut self, at: Instant) {
        if let Some(last) = self.last_frame.replace(at) {
            self.gap(at.saturating_duration_since(last));
        }
        self.frames += 1;
    }

    fn gap(&mut self, gap: Duration) {
        if gap < PAUSE {
            let bucket = usize::try_from(gap.as_micros() as u64 / BUCKET_US).unwrap_or(BUCKETS);
            self.gaps[bucket.min(BUCKETS - 1)] += 1;
        }
    }

    /// The speed of the last few seconds.
    pub(crate) fn speed(&mut self, fps: f64) {
        self.fps = Some(fps as f32);
    }

    /// The game was paused or the window lost its frames: the time until
    /// the next frame is no frame time.
    pub(crate) fn pause(&mut self) {
        self.last_frame = None;
    }

    /// Whether [`Recorder::look`] is due.
    pub(crate) fn due(&self, now: Instant) -> bool {
        now >= self.next_look
    }

    /// Looks at the slow numbers: every few seconds, never per frame.
    pub(crate) fn look(&mut self, now: Instant, state: &Look, insight: Insight, routes: Option<&Routes>) {
        self.next_look = now + EVERY;
        if let Ok(mut live) = LIVE.lock() {
            live.game.clone_from(&state.game);
            live.console.clone_from(&state.console);
            live.core.clone_from(&state.core);
            live.fps = self.fps;
        }
        if let Ok(mut pads) = PADS.lock() {
            pads.clone_from(&state.pads);
        }
        self.add(&insight, routes);
        self.insight = insight;
        if let Some(crash) = self.test_crash
            && self.started.elapsed() >= crash.at
        {
            crash.fire();
        }
    }

    fn add(&mut self, insight: &Insight, routes: Option<&Routes>) {
        for peer in &insight.peers {
            let seen = self.peers.entry(peer.number).or_default();
            if seen.name != peer.name {
                seen.name.clone_from(&peer.name);
            }
            if let Some(ping) = peer.ping_ms
                && seen.pings.len() < MAX_PINGS
            {
                seen.pings.push(ping);
            }
            if let Some(loss) = peer.loss_permille {
                seen.loss_permille = Some(seen.loss_permille.map_or(loss, |worst| worst.max(loss)));
            }
            if let Some(route) = peer.addr.and_then(|a| routes?.find(a)) {
                seen.route = Some(route.label());
            }
        }
        if let Some(jitter) = insight.rewinds.as_ref().and_then(|r| r.jitter_ms) {
            for seen in self.peers.values_mut() {
                seen.jitter.0 += jitter;
                seen.jitter.1 += 1;
            }
        }
    }

    /// Writes the summary of the session into the queue.
    pub(crate) fn finish(mut self, state: &Look, insight: &Insight, audio: (u64, u64)) {
        if self.started.elapsed() < SHORTEST || self.frames == 0 {
            return;
        }
        let report = self.report(Kind::Session, state, insight, audio);
        if let Err(error) = self.outbox.push(&report, None) {
            tracing::warn!(%error, "the diagnostic report could not be queued");
        }
    }

    /// Queues a report of a problem the player described, with the numbers
    /// of the game so far and the end of the log.
    pub(crate) fn problem(
        &mut self,
        description: &str,
        state: &Look,
        insight: &Insight,
        audio: (u64, u64),
    ) -> std::io::Result<()> {
        let mut report = self.report(Kind::Problem, state, insight, audio);
        let description: String = description.trim().chars().take(MAX_PROBLEM).collect();
        report.problem = Some(scrub::text(&description));
        report.log_tail = std::env::var_os(overlan_diag::ENV_LOG)
            .and_then(|log| overlan_diag::log::tail(log.as_ref(), LOG_BYTES))
            .map(|tail| scrub::text(&tail));
        self.outbox.push(&report, None)
    }

    /// A report of `kind` with what this session measured so far.
    fn report(&mut self, kind: Kind, state: &Look, insight: &Insight, audio: (u64, u64)) -> Report {
        self.add(insight, None);
        let mut report = base(kind);
        report.game.clone_from(&state.game);
        report.console.clone_from(&state.console);
        report.versions.core.clone_from(&state.core);
        report.machine.pads.clone_from(&state.pads);
        let fallbacks = match NOTES.lock() {
            Ok(notes) => {
                report.desyncs.clone_from(&notes.desyncs);
                notes.fallbacks.clone()
            }
            Err(_) => Vec::new(),
        };
        let (median, low) = self.fps();
        report.session = Some(Session {
            mode: mode_name(insight.kind).to_owned(),
            secs: u32::try_from(self.started.elapsed().as_secs()).unwrap_or(u32::MAX),
            frames: self.frames,
            target_fps: state.target_fps as f32,
            fps_median: median,
            fps_low1: low,
            peers: self.peers.values().map(Seen::stats).collect(),
            rollback: insight.rewinds.as_ref().map(|r| Rollback {
                rewinds: r.rewinds,
                deepest: r.deepest,
                stalled: r.stalled,
                delay: r.input_delay,
            }),
            audio: overlan_diag::Audio {
                underruns: audio.0,
                breaks: audio.1,
            },
            encoder: insight.hosting.as_ref().and_then(|h| h.encoder.clone()),
            decoder: insight.watching.as_ref().and_then(|w| w.decoder.clone()),
            fallbacks,
            stalls: 0,
        });
        report
    }

    /// The median frame rate and the rate of the slowest one per cent of
    /// the frames (the "1% low": the average of those frames), from the
    /// table of frame intervals.
    fn fps(&self) -> (f32, f32) {
        let total: u64 = self.gaps.iter().map(|&n| u64::from(n)).sum();
        if total == 0 {
            return (0.0, 0.0);
        }
        let middle_us = |bucket: usize| (bucket as u64 * BUCKET_US + BUCKET_US / 2) as f64;
        let half = total.div_ceil(2);
        let mut seen = 0;
        let mut median = 0.0;
        for (bucket, &n) in self.gaps.iter().enumerate() {
            seen += u64::from(n);
            if seen >= half {
                median = 1_000_000.0 / middle_us(bucket);
                break;
            }
        }
        // The slowest per cent: from the longest interval down.
        let worst = total.div_ceil(100);
        let (mut taken, mut spent_us) = (0, 0.0);
        for (bucket, &n) in self.gaps.iter().enumerate().rev() {
            let take = u64::from(n).min(worst - taken);
            taken += take;
            spent_us += take as f64 * middle_us(bucket);
            if taken == worst {
                break;
            }
        }
        (median as f32, (1_000_000.0 * taken as f64 / spent_us) as f32)
    }
}

impl Seen {
    fn stats(&self) -> PeerStats {
        let mut pings = self.pings.clone();
        pings.sort_unstable();
        PeerStats {
            name: scrub::text(&self.name),
            ping_ms: pings.get(pings.len() / 2).map(|&m| (m, pings[pings.len() - 1])),
            jitter_ms: (self.jitter.1 > 0).then(|| (self.jitter.0 / f64::from(self.jitter.1)) as f32),
            loss_permille: self.loss_permille,
            route: self.route.clone(),
        }
    }
}

/// What the player knows that the recorder does not.
#[derive(Debug)]
pub(crate) struct Look {
    pub(crate) game: String,
    pub(crate) console: Option<String>,
    /// The core's name and version.
    pub(crate) core: Option<String>,
    pub(crate) pads: Vec<String>,
    pub(crate) target_fps: f64,
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Solo => "solo",
        Mode::Rollback => "rollback",
        Mode::Lockstep => "pair",
        Mode::Link => "link",
        Mode::ShareHost => "share_host",
        Mode::ShareView => "share_view",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorder() -> Recorder {
        let dir = std::env::temp_dir().join(format!("overlan-play-diag-{}", std::process::id()));
        Recorder {
            outbox: Outbox::new(dir),
            started: Instant::now(),
            last_frame: None,
            gaps: Box::new([0; BUCKETS]),
            frames: 0,
            next_look: Instant::now(),
            peers: BTreeMap::new(),
            insight: Insight::default(),
            fps: None,
            test_crash: None,
        }
    }

    #[test]
    fn steady_frames_give_their_rate_and_a_hitch_lowers_the_slowest_one_per_cent() {
        let mut rec = recorder();
        for _ in 0..990 {
            rec.gap(Duration::from_micros(16_667));
        }
        for _ in 0..10 {
            rec.gap(Duration::from_millis(40));
        }
        let (median, low) = rec.fps();
        assert!((median - 60.0).abs() < 1.0, "{median}");
        assert!((24.0..26.0).contains(&low), "{low}");
    }

    #[test]
    fn pauses_and_slow_gaps_do_not_overflow_the_table() {
        let mut rec = recorder();
        rec.gap(Duration::from_secs(3));
        rec.gap(Duration::from_millis(300));
        assert_eq!(rec.gaps.iter().map(|&n| u64::from(n)).sum::<u64>(), 1);
        assert_eq!(rec.gaps[BUCKETS - 1], 1);
        rec.pause();
        let at = Instant::now();
        rec.frame(at);
        rec.frame(at + Duration::from_millis(16));
        assert_eq!(rec.frames, 2);
    }

    #[test]
    fn a_players_round_trips_are_told_as_median_and_worst() {
        let seen = Seen {
            name: "Ana".into(),
            pings: vec![30, 10, 20, 90, 20],
            loss_permille: Some(4),
            jitter: (6.0, 3),
            route: Some("direct".into()),
        };
        let stats = seen.stats();
        assert_eq!(stats.ping_ms, Some((20, 90)));
        assert_eq!(stats.jitter_ms, Some(2.0));
        assert_eq!(stats.loss_permille, Some(4));
    }

    #[test]
    fn the_test_crash_hook_reads_seconds_and_how() {
        let hook = TestCrash::parse("7:panic");
        assert_eq!(
            hook.map(|h| (h.at, h.panic)),
            Some((Duration::from_secs(7), true))
        );
        assert_eq!(TestCrash::parse("3:access").map(|h| h.panic), Some(false));
        assert!(TestCrash::parse("soon").is_none());
    }
}
