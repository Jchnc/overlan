//! Sharing another program's window: the picture source for emulators
//! that run as programs of their own (Ryubing for the Switch, Lichii for
//! the Switch 2).
//!
//! Overlan Play opens the game room, then starts the program and streams
//! its window and its sound to the viewers exactly as it streams a core's
//! frames: the viewers are plain shared-screen viewers. Their controls go
//! to the program over a private loopback connection (see [`pads`], and
//! [`dsu`] for Lichii, which is not changed for Overlan); the host plays
//! with their own controller in the program's window. Sharing ends when the
//! program closes.

#[cfg(windows)]
mod capture;
// Used by the Windows host only; tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
mod dsu;
mod ending;
// Used by the Windows host only; tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
mod frames;
// Used by the Windows host only; tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
mod pads;
#[cfg(windows)]
mod sound;
#[cfg(windows)]
mod usage;
#[cfg(windows)]
mod window;

use std::ffi::OsString;
use std::path::Path;

use anyhow::Result;

use crate::settings::Settings;

/// What is shared and how.
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct Shared<'a> {
    /// The program to start.
    pub(crate) program: &'a Path,
    /// Its arguments (the game among them).
    pub(crate) args: &'a [OsString],
    /// The program is Lichii and reads the friends' controllers from this UDP
    /// port; without it, it is Overlan's Ryubing.
    pub(crate) pads_port: Option<u16>,
    /// The game file, named in the game room.
    pub(crate) game: &'a Path,
    pub(crate) title: &'a str,
    pub(crate) console: Option<&'a str>,
    /// Players, the host included.
    pub(crate) players: u8,
    pub(crate) host_name: &'a str,
    pub(crate) room_port: u16,
    pub(crate) udp_port: u16,
    /// What the game has on top of itself, told in the room.
    pub(crate) content: Option<&'a overlan_lobby::Content>,
}

/// Shares the program's window until the program closes.
#[cfg(windows)]
pub(crate) fn run(shared: &Shared<'_>, settings: &Settings) -> Result<()> {
    host::run(shared, settings)
}

#[cfg(not(windows))]
pub(crate) fn run(_shared: &Shared<'_>, _settings: &Settings) -> Result<()> {
    anyhow::bail!("sharing another program's window needs Windows")
}

#[cfg(windows)]
mod host {
    use std::collections::VecDeque;
    use std::fmt::Write as _;
    use std::os::windows::io::AsRawHandle;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, bail};
    use overlan_lobby::{Mode as RoomMode, Room, Table};
    use rand::RngCore as _;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };

    use super::Shared;
    use super::capture::{Capture, Captured, max_size};
    use super::dsu::PadServer;
    use super::ending::{CloseRequest, Program};
    use super::frames::{COMMAND_STOP, COMMAND_USE_PIXELS, Frames, Message, Mode, Setup};
    use super::pads::{LAST_PLAYER, PadBridge};
    use super::sound::{SAMPLE_RATE, Sound};
    use super::{usage, window};
    use crate::libretro::host::Frame;
    use crate::pad::Pad;
    use crate::settings::Settings;
    use crate::share::{ShareHost, scale};

    /// How long the loop waits for a picture before it looks at the
    /// network again: friends' controls reach the program at most this late
    /// (plus the time a picture takes to encode).
    const WAIT: Duration = Duration::from_millis(2);
    /// How often the program's window is looked for while it has none.
    const LOOK_EVERY: Duration = Duration::from_millis(250);
    /// A viewer waiting for a key frame gets the last picture again after
    /// this long without a new one (a still screen sends nothing).
    const RESEND_AFTER: Duration = Duration::from_millis(100);
    /// Sound goes out in blocks of at least this many samples (10 ms).
    const SOUND_BLOCK: usize = (SAMPLE_RATE as usize / 100) * 2;
    /// How often the speed is logged.
    const LOG_EVERY: Duration = Duration::from_secs(5);

    #[allow(clippy::too_many_lines)]
    pub(super) fn run(shared: &Shared<'_>, settings: &Settings) -> Result<()> {
        // Window positions in real pixels, whatever the display scaling.
        // SAFETY: a process-wide setting made before any window exists.
        #[allow(unsafe_code)]
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        // The waits below end on time (1 ms ticks), not up to 15.6 ms late.
        let _timing = crate::clock::init();
        let close = app_input();
        let players = shared.players.clamp(2, LAST_PLAYER);
        let mut pads = Controls::open(shared.pads_port, players)?;
        let render = pads.render_title();
        let mut share = open_room(shared, settings, players)?;
        share.game_runs_apart();

        // Only Overlan's Ryubing hands its own pictures over.
        let secret = match &pads {
            Controls::Bridge(_) => frames_secret(),
            Controls::Server(_) => None,
        };
        let mut child = start_program(shared, &pads, players, secret.as_deref())?;
        pads.started(child.id());
        let sound = Sound::start(child.id())
            .inspect_err(|error| tracing::warn!("{error:#}; sharing without sound"))
            .ok();
        let mut capture: Option<Capture> = None;
        let mut last_look: Option<Instant> = None;
        let mut last: Option<(Frame, Instant)> = None;
        let mut samples = Vec::new();
        let mut speed = Speed::new(&child);
        let mut source = Source::new(secret);
        loop {
            if let Some(status) = child.try_wait()? {
                tracing::info!(%status, "the shared program closed");
                if status.success() {
                    return Ok(());
                }
                bail!("the shared program stopped unexpectedly ({status})");
            }
            if close.asked() {
                tracing::info!("asked to close: the shared program closes first");
                // Friends are told at once; `child` is closed on the way out.
                drop(share);
                return Ok(());
            }
            if let Controls::Bridge(bridge) = &mut pads {
                source.hear(bridge, &child);
            }
            if capture
                .as_ref()
                .is_some_and(|c| c.closed() || !c.target().render.alive())
            {
                tracing::info!("the program's game window closed");
                capture = None;
            }
            // The window is captured until the program's own pictures flow
            // (and again whenever they stop: loading screens, a paused game).
            if source.live() && !source.compare {
                capture = None;
            } else if capture.is_none() && last_look.is_none_or(|t| t.elapsed() >= LOOK_EVERY) {
                last_look = Some(Instant::now());
                capture = window::find(child.id(), render).and_then(|target| {
                    Capture::start(target)
                        .inspect_err(|error| tracing::warn!("{error:#}"))
                        .ok()
                });
            }
            let program = source.next(WAIT);
            let window = match &capture {
                Some(capture) if !capture.target().minimized() => {
                    // Waits only when the program has no pictures to wait for.
                    let wait = if source.waiting() { Duration::ZERO } else { WAIT };
                    capture.next(wait)
                }
                _ => {
                    if !source.waiting() {
                        std::thread::sleep(WAIT);
                    }
                    None
                }
            };
            if let Some(window) = &window
                && let Some((age, compose)) = source.window_latency(window)
            {
                speed.window_measured(age, compose);
            }
            let captured = match program {
                Some(picture) => Some((picture, Via::Program)),
                // (Comparing the two ways, the window only measures.)
                None if source.compare && source.live() => None,
                None => window.map(|picture| (picture, Via::Window)),
            };

            share.poll();
            pads.update(players, &share.sample_pads(Some(Instant::now())));

            // A new picture goes out; so does the last one again when a
            // viewer waits for a key frame and the screen stands still.
            let mut new = None;
            if let Some((
                Captured {
                    frame,
                    arrived,
                    copy,
                    age,
                    fork,
                    ..
                },
                via,
            )) = captured
            {
                speed.captured(copy, via, age, fork);
                share.saw_picture(arrived);
                // (The program hands over 1080p whatever this side encodes.)
                let mut fitting = Frame::default();
                let frame = if scale::fit(&frame, max_size(), &mut fitting) {
                    fitting
                } else {
                    frame
                };
                new = Some(arrived);
                last = Some((frame, Instant::now()));
            } else if share.wants_key()
                && let Some((_, shown)) = &mut last
                && shown.elapsed() >= RESEND_AFTER
            {
                *shown = Instant::now();
                new = Some(*shown);
            }
            if let Some(sound) = &sound {
                sound.take(&mut samples);
            }
            let block: &[i16] = if samples.len() >= SOUND_BLOCK {
                &samples
            } else {
                &[]
            };
            let start = Instant::now();
            let picture = new.and(last.as_ref()).map(|(frame, _)| (frame, 0.0));
            share.send_media(picture, f64::from(SAMPLE_RATE), block)?;
            if let Some(arrived) = new {
                speed.sent(arrived, start.elapsed());
            }
            if !block.is_empty() {
                samples.clear();
            }
            if let Some(report) = speed.report(&child, capture.as_ref(), pads.connected(), &source) {
                tracing::info!("{report}");
            }
        }
    }

    /// How the friends' controls reach the program.
    enum Controls {
        /// Overlan's Ryubing connects and takes them.
        Bridge(PadBridge),
        /// Lichii reads them from a DSU server.
        Server(PadServer),
    }

    impl Controls {
        fn open(port: Option<u16>, players: u8) -> Result<Self> {
            Ok(match port {
                Some(port) => Self::Server(
                    PadServer::open(port, players)
                        .with_context(|| format!("cannot open the controls port {port}"))?,
                ),
                None => Self::Bridge(PadBridge::open().context("cannot open the controls connection")?),
            })
        }

        /// The title of the window the program draws the game in.
        fn render_title(&self) -> &'static str {
            match self {
                Self::Bridge(_) => window::RYUBING,
                Self::Server(_) => window::LICHII,
            }
        }

        /// The program runs, as process `pid`.
        fn started(&mut self, pid: u32) {
            if let Self::Server(server) = self {
                server.serve(pid);
            }
        }

        fn update(&mut self, last: u8, held: &[(u8, Pad)]) {
            match self {
                Self::Bridge(bridge) => bridge.update(last, held),
                Self::Server(server) => server.update(held),
            }
        }

        fn connected(&self) -> bool {
            match self {
                Self::Bridge(bridge) => bridge.connected(),
                Self::Server(server) => server.connected(),
            }
        }
    }

    /// What the app says over this process's input (see `ending`).
    #[allow(unsafe_code)]
    fn app_input() -> CloseRequest {
        use std::os::windows::io::AsHandle as _;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetStdHandle(which: u32, handle: *mut std::ffi::c_void) -> i32;
        }
        const STD_INPUT_HANDLE: u32 = (-10_i32).cast_unsigned();

        let Ok(input) = std::io::stdin().as_handle().try_clone_to_owned() else {
            return CloseRequest::default();
        };
        // While a read waits on a pipe, every question about it waits too, and
        // libraries (video drivers) ask about the standard input as they load:
        // from here on they find none.
        // SAFETY: a plain call; the handle itself stays open.
        unsafe { SetStdHandle(STD_INPUT_HANDLE, std::ptr::null_mut()) };
        CloseRequest::listen(std::fs::File::from(input))
    }

    /// The secret the program hands its pictures over under: random, unless
    /// `OVERLAN_PLAY_FRAMES=off` says to capture the window as before (a
    /// switch for comparing the two ways).
    fn frames_secret() -> Option<String> {
        if std::env::var("OVERLAN_PLAY_FRAMES").is_ok_and(|v| v.eq_ignore_ascii_case("off")) {
            tracing::info!(
                "the program's own pictures are off (OVERLAN_PLAY_FRAMES=off): capturing its window"
            );
            return None;
        }
        let mut bytes = [0u8; 12];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        Some(bytes.iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        }))
    }

    /// The latest of `presents` (ascending) not after `composed`.
    fn latest_before(presents: &VecDeque<i64>, composed: i64) -> Option<i64> {
        presents.iter().rev().find(|&&p| p <= composed).copied()
    }

    /// Where a picture came from.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Via {
        Program,
        Window,
    }

    /// The program's own pictures: asked for at its start, announced over
    /// the controls connection, opened here, and given up (for the window
    /// capture) when they cannot be opened or stop coming.
    #[allow(clippy::struct_excessive_bools)]
    struct Source {
        secret: Option<String>,
        frames: Option<Frames>,
        setup: Option<Setup>,
        /// The program was asked for pixels already.
        asked_pixels: bool,
        /// No more pictures from the program this run.
        off: bool,
        last_picture: Option<Instant>,
        silent_logged: bool,
        /// `OVERLAN_PLAY_FRAMES=compare`: the window is captured as well, only to
        /// measure how much later than the program's own pictures it delivers.
        compare: bool,
        /// When the program presented its latest pictures (clock ticks).
        presents: VecDeque<i64>,
        clock_offset: i64,
    }

    /// The program's pictures count as flowing for this long after the last.
    const SILENT_AFTER: Duration = Duration::from_millis(1500);

    impl Source {
        fn new(secret: Option<String>) -> Self {
            Self {
                off: secret.is_none(),
                secret,
                frames: None,
                setup: None,
                asked_pixels: false,
                last_picture: None,
                silent_logged: false,
                compare: std::env::var("OVERLAN_PLAY_FRAMES")
                    .is_ok_and(|v| v.eq_ignore_ascii_case("compare")),
                presents: VecDeque::new(),
                clock_offset: i64::MAX,
            }
        }

        /// How late the window's picture is (since the program presented what it
        /// shows, and of that how much the compositor took), when comparing.
        fn window_latency(&mut self, window: &Captured) -> Option<(Duration, Duration)> {
            let freq = self.frames.as_ref()?.frequency();
            let composed = window.composed? * freq / 10_000_000;
            // The compositor's clock has an offset from this one that is not known:
            // the quickest delivery seen is taken to have been immediate.
            let offset = self.clock_offset.min(Frames::now() - composed);
            self.clock_offset = offset;
            let composed = composed + offset;
            let present = latest_before(&self.presents, composed)?;
            #[allow(clippy::cast_precision_loss)] // ticks of seconds, far below 2^52
            let ticks = |t: i64| Duration::from_secs_f64(t.max(0) as f64 / freq as f64);
            Some((ticks(Frames::now() - present), ticks(composed - present)))
        }

        /// Reads what the program says about its pictures.
        fn hear(&mut self, pads: &mut PadBridge, child: &Child) {
            let Some(secret) = self.secret.clone() else {
                return;
            };
            for message in pads.messages() {
                match message {
                    Message::Setup(setup) => {
                        if self.off || (self.frames.is_some() && self.setup.as_ref() == Some(&setup)) {
                            continue;
                        }
                        let process = HANDLE(child.as_raw_handle());
                        match Frames::open(&secret, &setup, process) {
                            Ok((frames, records)) => {
                                for record in &records {
                                    pads.send_record(record);
                                }
                                tracing::info!(
                                    mode = ?frames.mode(),
                                    slots = setup.slots,
                                    "the shared program hands its pictures over"
                                );
                                self.frames = Some(frames);
                                self.setup = Some(setup);
                                self.last_picture = None;
                                self.silent_logged = false;
                            }
                            Err(error) => {
                                self.frames = None;
                                self.setup = None;
                                if setup.mode == Mode::Texture && !self.asked_pixels {
                                    tracing::warn!("{error:#}; asking the program for pixels instead");
                                    self.asked_pixels = true;
                                    pads.command(COMMAND_USE_PIXELS);
                                } else {
                                    tracing::warn!("{error:#}; capturing the program's window instead");
                                    self.off = true;
                                    pads.command(COMMAND_STOP);
                                }
                            }
                        }
                    }
                    Message::Stopped => {
                        if !self.off {
                            tracing::warn!(
                                "the shared program stopped handing pictures over; capturing its window"
                            );
                        }
                        self.frames = None;
                        self.off = true;
                    }
                }
            }
        }

        /// Whether the program's pictures are flowing.
        fn live(&self) -> bool {
            self.frames.is_some() && self.last_picture.is_some_and(|t| t.elapsed() < SILENT_AFTER)
        }

        /// Whether there are program pictures to wait for.
        fn waiting(&self) -> bool {
            self.frames.is_some()
        }

        fn next(&mut self, wait: Duration) -> Option<Captured> {
            let frames = self.frames.as_mut()?;
            let picture = frames.next(wait);
            if let Some(present) = picture.as_ref().and_then(|p| p.present) {
                self.presents.push_back(present);
                if self.presents.len() > 256 {
                    self.presents.pop_front();
                }
            }
            if picture.is_some() {
                self.last_picture = Some(Instant::now());
                self.silent_logged = false;
            } else if !self.silent_logged && self.last_picture.is_some_and(|t| t.elapsed() >= SILENT_AFTER) {
                self.silent_logged = true;
                tracing::info!("no picture from the program for a while: its window is captured meanwhile");
            }
            picture
        }

        fn label(&self) -> &'static str {
            match self.frames.as_ref().map(Frames::mode) {
                Some(Mode::Texture) => "program texture",
                Some(Mode::Pixels) => "program pixels",
                None => "window",
            }
        }
    }

    /// Opens the game room for `players` (the host included).
    fn open_room(shared: &Shared<'_>, settings: &Settings, players: u8) -> Result<ShareHost> {
        let size = std::fs::metadata(shared.game)
            .context("cannot read the game")?
            .len();
        let name = |path: Option<&std::ffi::OsStr>| {
            path.map_or_else(String::new, |f| f.to_string_lossy().into_owned())
        };
        let table = Table {
            title: shared.title.to_owned(),
            console: shared.console.map(str::to_owned),
            // Nobody needs the game to watch, so it is named, not hashed
            // (a Switch game is gigabytes).
            game: format!("{}:{size}", name(shared.game.file_name())),
            size,
            core: format!("program:{}", name(shared.program.file_stem())),
            mode: RoomMode::Share,
            udp_port: shared.udp_port,
            delay: 0,
            options: std::collections::BTreeMap::new(),
            seats: players - 1,
            host_name: shared.host_name.to_owned(),
            screens: false,
            content: shared.content.cloned(),
        };
        let room = Room::open(shared.room_port, table)
            .with_context(|| format!("cannot open the game room on port {}", shared.room_port))?;
        ShareHost::start(room, shared.udp_port, settings.quality, shared.host_name)
    }

    fn start_program(
        shared: &Shared<'_>,
        pads: &Controls,
        players: u8,
        frames: Option<&str>,
    ) -> Result<Program> {
        let mut command = Command::new(shared.program);
        // (Lichii was told in its settings where the controls are.)
        if let Controls::Bridge(bridge) = pads {
            command
                .arg("--overlan-pads")
                .arg(bridge.port()?.to_string())
                .arg("--overlan-token")
                .arg(bridge.token())
                .arg("--overlan-players")
                .arg(players.to_string());
        }
        // Only a program that knows the option takes it; an older one reads it as a
        // path to open, which the game given last replaces.
        if let Some(secret) = frames {
            command.arg("--overlan-frames").arg(secret);
        }
        command
            .args(shared.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Ryubing refuses to run from under Program Files, which may be the
        // inherited working directory.
        if let Some(folder) = shared.program.parent().filter(|f| !f.as_os_str().is_empty()) {
            command.current_dir(folder);
        }
        let child = command
            .spawn()
            .map(Program::new)
            .with_context(|| format!("cannot start {}", shared.program.display()))?;
        tracing::info!(pid = child.id(), "started the shared program");
        Ok(child)
    }

    /// Speed and cost of sharing, logged every few seconds.
    struct Speed {
        since: Instant,
        captured: u32,
        copy: Duration,
        sent: u32,
        encode: Duration,
        /// From the picture's arrival to its last packet sent.
        latency: Duration,
        own_cpu: Duration,
        program_cpu: Duration,
        /// Pictures handed over by the program, and how long they took from its
        /// Present to being in memory here (and in the program alone).
        handed: u32,
        age: Duration,
        age_max: Duration,
        fork: Duration,
        /// Comparing: the window's pictures, since the program presented them.
        window: u32,
        window_age: Duration,
        window_compose: Duration,
    }

    impl Speed {
        fn new(child: &Child) -> Self {
            Self {
                since: Instant::now(),
                captured: 0,
                copy: Duration::ZERO,
                sent: 0,
                encode: Duration::ZERO,
                latency: Duration::ZERO,
                own_cpu: usage::own(),
                program_cpu: usage::of(child),
                handed: 0,
                age: Duration::ZERO,
                age_max: Duration::ZERO,
                fork: Duration::ZERO,
                window: 0,
                window_age: Duration::ZERO,
                window_compose: Duration::ZERO,
            }
        }

        fn captured(&mut self, copy: Duration, via: Via, age: Option<Duration>, fork: Option<Duration>) {
            self.captured += 1;
            self.copy += copy;
            if via == Via::Program {
                self.handed += 1;
                self.age += age.unwrap_or_default();
                self.age_max = self.age_max.max(age.unwrap_or_default());
                self.fork += fork.unwrap_or_default();
            }
        }

        fn window_measured(&mut self, age: Duration, compose: Duration) {
            self.window += 1;
            self.window_age += age;
            self.window_compose += compose;
        }

        fn sent(&mut self, arrived: Instant, encode: Duration) {
            self.sent += 1;
            self.encode += encode;
            self.latency += arrived.elapsed();
        }

        fn report(
            &mut self,
            child: &Child,
            capture: Option<&Capture>,
            controls: bool,
            source: &Source,
        ) -> Option<String> {
            let elapsed = self.since.elapsed();
            if elapsed < LOG_EVERY {
                return None;
            }
            let seconds = elapsed.as_secs_f64();
            let ms = |total: Duration, count: u32| total.as_secs_f64() * 1000.0 / f64::from(count.max(1));
            // Percent of one core.
            let cpu = |used: Duration| used.as_secs_f64() * 100.0 / seconds;
            let (own, program) = (usage::own(), usage::of(child));
            let report = format!(
                "sharing [{}]: captured {:.1}/s (copy {:.2} ms, {} replaced; present to encoder {}), sent {:.1}/s \
                 (encode+send {:.2} ms, capture to sent {:.2} ms), cpu: overlan-play {:.0}%, program {:.0}%, \
                 friends' controls {}",
                source.label(),
                f64::from(self.captured) / seconds,
                ms(self.copy, self.captured),
                capture.map_or(0, Capture::take_dropped),
                if self.handed == 0 {
                    "n/a".to_owned()
                } else {
                    format!(
                        "{:.2} ms avg, {:.2} max, {:.2} in the program, {} pictures",
                        ms(self.age, self.handed),
                        self.age_max.as_secs_f64() * 1000.0,
                        ms(self.fork, self.handed),
                        self.handed
                    )
                },
                f64::from(self.sent) / seconds,
                ms(self.encode, self.sent),
                ms(self.latency, self.sent),
                cpu(own.saturating_sub(self.own_cpu)),
                cpu(program.saturating_sub(self.program_cpu)),
                if controls { "connected" } else { "waiting" },
            );
            let report = if self.window == 0 {
                report
            } else {
                format!(
                    "{report}; window capture for comparison: present to encoder {:.2} ms avg (compositor {:.2} ms), {} pictures",
                    ms(self.window_age, self.window),
                    ms(self.window_compose, self.window),
                    self.window
                )
            };
            *self = Self::new(child);
            Some(report)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use openh264::OpenH264API;
    use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, RateControlMode, UsageType};
    use openh264::formats::{ArgbSliceU32, YUVBuffer};

    use crate::libretro::host::Frame;
    use crate::share::encoder::VideoEncoder;

    fn busy(width: u32, height: u32, i: u32) -> Frame {
        let pixels = (0..width * height)
            .map(|p| p.wrapping_mul(2_654_435_761).wrapping_add(i * 7919) & 0x00FF_FFFF)
            .collect();
        Frame {
            width,
            height,
            pixels,
        }
    }

    /// What encoding a 720p picture costs (run with `--release`).
    #[test]
    #[ignore = "a measurement"]
    #[allow(clippy::print_stdout)]
    fn encode_cost() -> anyhow::Result<()> {
        let (w, h) = (1280, 704);
        let frames: Vec<Frame> = (0..30).map(|i| busy(w, h, i)).collect();
        let mut encoder =
            VideoEncoder::for_frame(None, &frames[0], 1.0)?.ok_or_else(|| anyhow::anyhow!("no"))?;
        let start = Instant::now();
        for (i, f) in frames.iter().enumerate() {
            encoder.encode(f, i == 0)?;
        }
        println!("VideoEncoder: {:?}/frame", start.elapsed() / 30);
        let mut yuv = YUVBuffer::new(w as usize, h as usize);
        let start = Instant::now();
        for f in &frames {
            yuv.read_rgb(ArgbSliceU32::new(&f.pixels, (w as usize, h as usize)));
        }
        println!("read_rgb: {:?}/frame", start.elapsed() / 30);
        for threads in [1u16, 4] {
            let config = EncoderConfig::new()
                .bitrate(BitRate::from_bps(4_500_000))
                .max_frame_rate(FrameRate::from_hz(60.0))
                .usage_type(UsageType::ScreenContentRealTime)
                .rate_control_mode(RateControlMode::Bitrate)
                .skip_frames(false)
                .num_threads(threads);
            let mut enc = Encoder::with_api_config(OpenH264API::from_source(), config)?;
            let mut total = Duration::ZERO;
            for f in &frames {
                yuv.read_rgb(ArgbSliceU32::new(&f.pixels, (w as usize, h as usize)));
                let t = Instant::now();
                enc.encode(&yuv)?;
                total += t.elapsed();
            }
            println!("encode only, {threads} threads: {:?}/frame", total / 30);
        }
        Ok(())
    }
}
