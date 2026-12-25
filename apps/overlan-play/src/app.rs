//! The window and the frame loop.
//!
//! Frames run on a fixed clock at the core's rate (stretched a little while
//! this game is ahead of the others'), independent of the display's
//! refresh rate. The picture is redrawn after every frame that produced one
//! and whenever the overlay changes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement as _;
use winit::window::{Fullscreen, Icon, Window as OsWindow, WindowId};

use crate::audio::Audio;
use crate::bot::Bot;
use crate::clock::{self, Percentiles, Spread, Waiter};
use crate::diag;
use crate::filter::{self, Filter};
use crate::gamepad::{Controller, Event as PadEvent};
use crate::gl::GlPresenter;
use crate::i18n::{Key, t, tf, tn};
use crate::input::{Input, stick_is_dpad};
use crate::keymap::{self, KeyMap};
use crate::libretro::host::Frame;
use crate::libretro::{Core, GameGeometry, SystemAvInfo, button, host, hw};
use crate::nerd::{self, Nerd};
use crate::overlay::{self, Facts, Item, Menu, Overlay, Page, QualityNote, Rect};
use crate::pad::Pad;
use crate::pointer::{Aim, Buttons, Mouse, Touch};
use crate::quit;
use crate::remap;
use crate::route::Watcher;
use crate::runahead::{Ran, RunAhead};
use crate::save::SaveFile;
use crate::session::speed::Meter;
use crate::session::{News, Session, Status};
use crate::settings::Settings;
use crate::share::preference::Preference;
use crate::share::quality::Quality;
use crate::video::Presenter;
use crate::wiimote::Style;

mod mouse;

/// How the picture reaches the window.
#[derive(Debug)]
enum Screen {
    /// Software pictures, scaled on the CPU.
    Soft(Presenter),
    /// The core draws with OpenGL.
    Gl(Box<GlPresenter>),
}

/// What the window needs besides the game.
#[derive(Debug)]
pub(crate) struct Window {
    /// The game's name.
    pub(crate) title: String,
    pub(crate) settings: Settings,
    /// Where the settings are saved when they change.
    pub(crate) settings_path: Option<PathBuf>,
    /// The console's short id.
    pub(crate) console: Option<String>,
    /// A host's helper: no window shown, no sound played, no controls read
    /// and nothing reported or saved on this PC (see `session::Helper`).
    pub(crate) hidden: bool,
}

/// The Overlan icon, 64 px straight RGBA.
const ICON: &[u8] = include_bytes!("../../../assets/icon/overlan-64.rgba");
/// Falling this many frames behind (a stall, a dragged window) resets the
/// clock instead of fast-forwarding to catch up.
const MAX_BEHIND: u32 = 5;
/// While watching, the controls are looked at this often between frames.
const PRESS_EVERY: Duration = Duration::from_millis(4);
/// The most characters of a report of a problem.
const MAX_REPORT_CHARS: usize = 200;
/// Initial window scale of the game's native resolution.
const INITIAL_SCALE: f64 = 3.0;
/// The first window fits common screens (logical pixels).
const MAX_INITIAL_WIDTH: f64 = 1280.0;
const MAX_INITIAL_HEIGHT: f64 = 900.0;
/// A viewer's first window takes this much of the screen: the size of the
/// host's pictures is not known yet, and a shared game is worth a big one.
const VIEWER_SCREEN_SHARE: f64 = 0.8;
/// How long a passing status message stays on screen.
const STATUS_FRESH: Duration = Duration::from_secs(6);
/// Steps of the volume in the menu.
const VOLUME_STEP: u8 = 10;

/// A menu command from the keyboard or a gamepad.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nav {
    Toggle,
    Up,
    Down,
    Left,
    Right,
    Accept,
    Back,
}

/// What the gamepads' buttons do to the menu, and what the game gets of them.
#[derive(Debug, Default)]
struct PadMenu {
    /// Buttons on the previous frame (menu presses are edges).
    held: u16,
    guide_held: bool,
    /// Buttons that acted on the menu and are still down: the game gets them
    /// once they are let go and pressed again.
    spent: u16,
}

impl PadMenu {
    /// Menu commands of a frame: Guide, or Select and Start together, opens
    /// and closes it; inside it (`open`), the d-pad moves, the bottom face
    /// button accepts and the right one goes back.
    fn commands(&mut self, buttons: u16, guide_down: bool, open: bool) -> Vec<Nav> {
        let pressed = buttons & !self.held;
        self.held = buttons;
        let guide = guide_down && !self.guide_held;
        self.guide_held = guide_down;
        let bit = |id: u16| 1u16 << id;
        let both = bit(button::SELECT) | bit(button::START);
        let together = buttons & both == both && pressed & both != 0;
        self.spent &= buttons;
        if open {
            self.spent |= pressed;
        }
        if together {
            self.spent |= both;
        }
        if guide || together {
            return vec![Nav::Toggle];
        }
        if !open {
            return Vec::new();
        }
        [
            (button::UP, Nav::Up),
            (button::DOWN, Nav::Down),
            (button::LEFT, Nav::Left),
            (button::RIGHT, Nav::Right),
            (button::B, Nav::Accept),
            (button::START, Nav::Accept),
            (button::A, Nav::Back),
        ]
        .into_iter()
        .filter(|(id, _)| pressed & bit(*id) != 0)
        .map(|(_, nav)| nav)
        .collect()
    }

    /// `pad` as the game gets it: without what the menu used.
    fn for_game(&self, pad: Pad) -> Pad {
        Pad {
            buttons: pad.buttons & !self.spent,
            ..pad
        }
    }
}

/// The running player. Fields drop in order: the session (which may still
/// talk to the core) goes before the core.
#[allow(clippy::struct_excessive_bools)] // independent switches of one window
pub(crate) struct App {
    session: Session,
    /// The emulator; a viewer of a shared screen has none.
    core: Option<Core>,
    /// Timing and picture shape: the core's, or the shared screen's.
    av: SystemAvInfo,
    input: Input,
    /// The mouse: the DS touch screen, and the Wii remote's pointer.
    mouse: Mouse,
    /// Whether the mouse or the right stick aims the Wii remote.
    aim: Aim,
    /// When the mouse last moved (the "Menu" button and the cursor go away
    /// after a while, see `mouse.rs`).
    pointer_moved: Option<Instant>,
    /// The track of the volume slider being dragged.
    drag: Option<Rect>,
    /// A click on a button of the overlay presses Start on the next frame
    /// (the waiting room, going on without a player who dropped).
    click_start: bool,
    /// Wheel travel that is not a whole notch yet.
    wheel_travel: f32,
    /// The cursor is hidden over the picture (the game draws its own).
    cursor_hidden: bool,
    audio: Audio,
    game: String,
    save: Option<SaveFile>,
    settings: Settings,
    settings_path: Option<PathBuf>,
    overlay: Overlay,
    /// A viewer's window still has to take the shape of the host's pictures.
    fit_window: bool,
    menu: Option<Menu>,
    pad_menu: PadMenu,
    /// Drops before the window: an OpenGL context needs its window.
    screen: Option<Screen>,
    window: Option<Arc<OsWindow>>,
    frame_time: Duration,
    /// Catches a core that reports twice the frame rate it makes sound for.
    rate_watch: RateWatch,
    next_frame: Instant,
    title: String,
    last_status: Option<Status>,
    /// When the status last changed.
    status_since: Instant,
    /// How fast the game really runs (debug log, slowness warning) and how
    /// fast this PC manages on its own (told to the other players).
    speed: Speed,
    /// Pictures of a shared screen shown since the last tick (watching).
    presented: u32,
    /// When the player was last told the game runs slowly.
    slow_warned: Option<Instant>,
    /// The test player (see [`Bot`]).
    bot: Option<Bot>,
    /// Run-ahead (see `runahead.rs`).
    ahead: RunAhead,
    /// Precise waits for the next frame.
    waiter: Waiter,
    /// The advanced "stats for nerds" panel (see `nerd.rs`); idle unless on.
    nerd: Nerd,
    /// How Overlan carries the traffic to each player (see `route.rs`); it
    /// only runs while the advanced panel is shown.
    routes: Watcher,
    /// How each of the four Wii remotes is held.
    wiimotes: [Style; 4],
    /// The console's short id.
    console: Option<String>,
    /// See [`Window::hidden`].
    hidden: bool,
    /// Control is held (Ctrl+F3 is the advanced panel, F3 alone the speeds).
    ctrl: bool,
    error: Option<anyhow::Error>,
    /// For tests: changes of the viewer's picture quality at given seconds
    /// (`OVERLAN_PLAY_TEST_QUALITY=8:max,16:saver,24:auto`), the time since
    /// the window opened, and how many were made.
    quality_script: (Vec<(Duration, Step)>, Instant, usize),
    /// Measures the session for its diagnostic report; none unless the
    /// member allows diagnostics (see `diag.rs`).
    diag: Option<diag::Recorder>,
    /// What the player is writing on the report page.
    report_text: String,
}

/// Frames run and the time they took, logged every few seconds; and this
/// PC's own speed, measured every second (see [`Meter`]).
#[derive(Debug)]
struct Speed {
    since: Instant,
    frames: u32,
    busy: Duration,
    /// The slowest frame.
    worst: Duration,
    meter: Meter,
    /// How late frames started (after the time they were due) and how old
    /// the buttons were when the frame began, this window.
    late: Spread,
    age: Spread,
    /// Frames that showed a picture from ahead.
    ahead: u32,
}

impl Speed {
    const EVERY: Duration = Duration::from_secs(5);

    fn new() -> Self {
        Self {
            since: Instant::now(),
            frames: 0,
            busy: Duration::ZERO,
            worst: Duration::ZERO,
            meter: Meter::new(Instant::now()),
            late: Spread::default(),
            age: Spread::default(),
            ahead: 0,
        }
    }

    /// Starts the log's figures over, keeping the meter.
    fn restart(&mut self) {
        let meter = std::mem::replace(&mut self.meter, Meter::new(Instant::now()));
        *self = Self { meter, ..Self::new() };
    }

    /// Counts a frame; every few seconds, returns how many frames a second
    /// really ran.
    fn frame(&mut self, took: Duration, audio: &Audio, ahead: bool) -> Option<f64> {
        self.frames += 1;
        self.ahead += u32::from(ahead);
        self.busy += took;
        self.worst = self.worst.max(took);
        let elapsed = self.since.elapsed();
        if elapsed >= Self::EVERY {
            let fps = f64::from(self.frames) / elapsed.as_secs_f64();
            let per_frame = self.busy.as_secs_f64() * 1000.0 / f64::from(self.frames.max(1));
            let (new, same) = host::with(|h| std::mem::take(&mut h.pictures));
            let (underruns, breaks, queued_ms) = audio.take_stats();
            let late = self.late.take().unwrap_or(Percentiles::ZERO);
            let age = self.age.take().unwrap_or(Percentiles::ZERO);
            tracing::info!(
                late_us = format!("{}/{}/{}", late.p50, late.p95, late.p99),
                late_max_us = late.max,
                input_age_us = format!("{}/{}/{}", age.p50, age.p95, age.p99),
                ahead = self.ahead,
                fps = format!("{fps:.1}"),
                ms_per_frame = format!("{per_frame:.1}"),
                worst_ms = format!("{:.1}", self.worst.as_secs_f64() * 1000.0),
                new,
                same,
                underruns,
                breaks,
                sound_ms = format!("{queued_ms:.0}"),
                "speed"
            );
            self.restart();
            return Some(fps);
        }
        None
    }
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("game", &self.game)
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

impl App {
    #[allow(clippy::too_many_lines)] // one struct literal with every field of the app
    pub(crate) fn new(
        session: Session,
        mut core: Option<Core>,
        av: SystemAvInfo,
        window: Window,
        mut save: Option<SaveFile>,
    ) -> Self {
        if let Some(save) = &mut save
            && let Some(core) = &mut core
        {
            save.load(core);
        }
        let mut window = window;
        if let Some(view) = std::env::var("OVERLAN_PLAY_NERD")
            .ok()
            .filter(|v| !v.is_empty() && v != "0")
        {
            // For tests: the panel on from the start (not saved).
            window.settings.nerd = true;
            window.settings.nerd_compact = view == "compact";
        }
        let fps = av.timing.fps;
        let mut audio = if window.hidden {
            Audio::silent(av.timing.sample_rate)
        } else {
            Audio::new(av.timing.sample_rate, fps)
        };
        audio.set_gain(window.settings.gain());
        let mut session = session;
        let ahead = RunAhead::new(
            window.console.as_deref(),
            core.as_ref().is_some_and(Core::can_run_ahead),
            window.settings.run_ahead,
        );
        if let Some(share) = session.share_host() {
            share.set_quality(window.settings.quality);
        }
        if let Some(viewer) = session.share_viewer() {
            viewer.set_preference(window.settings.watch_quality);
            // Asked of the host once it says it plays Wii remotes; the default
            // too, since the port may still be held as its last player chose.
            viewer.set_remote(window.settings.wiimote_style.byte());
        }
        if window.console.as_deref() == Some("wii")
            && let Some(share) = session.share_host()
        {
            share.offer_remotes();
        }
        let mut wiimotes = [Style::default(); 4];
        wiimotes[0] = window.settings.wiimote_style;
        if window.console.as_deref() == Some("wii")
            && let Some(core) = &mut core
            && wiimotes[0] != Style::default()
        {
            core.plug_wiimote(0, wiimotes[0]);
        }
        tracing::debug!(console = ?window.console, "window ready");
        Self {
            session,
            core,
            av,
            input: if window.hidden {
                Input::none()
            } else {
                Input::new(
                    &window.settings.pad_mappings,
                    KeyMap::from_saved(&window.settings.key_bindings),
                )
            },
            mouse: Mouse::default(),
            aim: Aim::default(),
            pointer_moved: None,
            drag: None,
            click_start: false,
            wheel_travel: 0.0,
            cursor_hidden: false,
            audio,
            game: window.title,
            save,
            settings: window.settings,
            settings_path: window.settings_path,
            overlay: Overlay::new(),
            fit_window: false,
            menu: None,
            pad_menu: PadMenu::default(),
            screen: None,
            window: None,
            frame_time: frame_time(fps),
            rate_watch: RateWatch::default(),
            next_frame: Instant::now(),
            title: String::new(),
            last_status: None,
            status_since: Instant::now(),
            speed: Speed::new(),
            presented: 0,
            slow_warned: None,
            bot: (!window.hidden).then(Bot::from_env).flatten(),
            ahead,
            waiter: Waiter::new(),
            nerd: Nerd::new(),
            routes: Watcher::new(),
            wiimotes,
            console: window.console,
            hidden: window.hidden,
            ctrl: false,
            error: None,
            quality_script: (quality_script(), Instant::now(), 0),
            diag: (!window.hidden).then(diag::Recorder::from_env).flatten(),
            report_text: String::new(),
        }
    }

    /// The error that ended the session early, if any.
    pub(crate) fn into_error(mut self) -> Option<anyhow::Error> {
        self.finish();
        self.error.take()
    }

    /// Looks at the slow numbers for the diagnostic report, now and then.
    fn look_for_report(&mut self, now: Instant) {
        if !self.diag.as_ref().is_some_and(|diag| diag.due(now)) {
            return;
        }
        let insight = self.session.insight();
        if insight.peers.iter().any(|p| p.addr.is_some()) {
            self.routes.want();
        }
        let routes = self.routes.current();
        let look = self.report_look();
        if let Some(diag) = &mut self.diag {
            diag.look(now, &look, insight, routes.as_deref());
        }
    }

    /// What the diagnostic report needs from the player.
    fn report_look(&self) -> diag::Look {
        diag::Look {
            game: self.game.clone(),
            console: self.console.clone(),
            core: self
                .core
                .as_ref()
                .map(|c| format!("{} {}", c.info.name, c.info.version)),
            pads: self
                .input
                .controllers()
                .map(|pads| pads.iter().map(|p| p.name.clone()).collect())
                .unwrap_or_default(),
            target_fps: 1.0 / self.frame_time.as_secs_f64(),
        }
    }

    /// Writes the save during play when it changed (see `save.rs`).
    fn keep_save(&mut self, now: Instant) {
        let (Some(save), Some(core)) = (&mut self.save, &mut self.core) else {
            return;
        };
        let failing = save.look(now, core, self.session.local_player());
        if let Some(file) = save.take_notice() {
            self.overlay.toast(tf(Key::ToastSaveAside, &[("file", &file)]));
        }
        if failing {
            self.overlay.toast(t(Key::ToastSaveFails).to_owned());
        }
    }

    fn finish(&mut self) {
        // First of all: what follows runs the core's and the driver's code.
        if let (Some(mut save), Some(core)) = (self.save.take(), &mut self.core) {
            let rescue = self.settings_path.as_deref().and_then(Path::parent);
            if let Err(error) = save.finish(core, self.session.local_player(), rescue) {
                match &self.error {
                    // Only one error is told; this one stays in the log.
                    Some(_) => tracing::error!("{error:#}"),
                    None => self.error = Some(error),
                }
            }
        }
        self.write_report();
        if matches!(self.screen, Some(Screen::Gl(_))) {
            hw::context_destroy();
        }
    }

    /// Queues the session's summary for the network's owner.
    fn write_report(&mut self) {
        let Some(diag) = self.diag.take() else {
            return;
        };
        let stats = self.audio.stats();
        let look = self.report_look();
        diag.finish(&look, &self.session.insight(), (stats.underruns, stats.breaks));
    }

    fn open_window(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let geometry = self.av.geometry;
        let (width, height) = (
            f64::from(geometry.base_width.max(160)),
            f64::from(geometry.base_height.max(144)),
        );
        let scale = INITIAL_SCALE
            .min(MAX_INITIAL_WIDTH / width)
            .min(MAX_INITIAL_HEIGHT / height)
            .max(1.0);
        // Never smaller than the overlay's panels need (the smallest size its
        // snapshots draw).
        let min = LogicalSize::new(width.max(480.0), height.max(432.0));
        let mut first = LogicalSize::new((width * scale).max(min.width), (height * scale).max(min.height));
        if self.core.is_none() && self.session.share_viewer().is_some() {
            let screen = event_loop
                .primary_monitor()
                .or_else(|| event_loop.available_monitors().next())
                .map(|monitor| monitor.size().to_logical::<f64>(monitor.scale_factor()));
            let (width, height) = viewer_window(screen.map(|size| (size.width, size.height)));
            first = LogicalSize::new(width.max(min.width), height.max(min.height));
            self.fit_window = true;
        }
        let attributes = OsWindow::default_attributes()
            .with_title(title(&self.game, &self.session.status()))
            .with_visible(!self.hidden)
            .with_inner_size(first)
            .with_min_inner_size(min)
            .with_window_icon(Icon::from_rgba(ICON.to_vec(), 64, 64).ok());
        if let Some(request) = hw::request() {
            let max = (
                geometry.max_width.max(geometry.base_width),
                geometry.max_height.max(geometry.base_height),
            );
            let (window, presenter) = GlPresenter::open(event_loop, attributes, &request, max)?;
            presenter.hand_over();
            self.screen = Some(Screen::Gl(Box::new(presenter)));
            self.window = Some(window);
            // The context exists: the core may set up its graphics now.
            hw::context_reset();
        } else {
            // A core that draws in software, or a viewer: OpenGL too, so the
            // picture filters work and a viewer with the graphics card's video
            // decoder shows its pictures without a copy. Without OpenGL it
            // goes on with the plain window (no filters; the card's pictures
            // are read back).
            let max = (
                geometry.max_width.max(geometry.base_width),
                geometry.max_height.max(geometry.base_height),
            );
            let plain = if no_gl() {
                Err(anyhow::anyhow!("OVERLAN_PLAY_TEST_NO_GL is set"))
            } else {
                GlPresenter::open_plain(event_loop, attributes.clone(), max)
            };
            match plain {
                Ok((window, mut presenter)) => {
                    if self.core.is_none() {
                        presenter.set_viewer();
                    }
                    self.screen = Some(Screen::Gl(Box::new(presenter)));
                    self.window = Some(window);
                }
                Err(error) => {
                    tracing::info!("no OpenGL window: {error:#}");
                    crate::share::decoder::set_interop(false);
                    let window = Arc::new(event_loop.create_window(attributes)?);
                    self.screen = Some(Screen::Soft(Presenter::new(&window)?));
                    self.window = Some(window);
                }
            }
        }
        self.next_frame = Instant::now();
        Ok(())
    }

    /// Runs every frame that is due.
    #[allow(clippy::too_many_lines)]
    fn tick(&mut self, event_loop: &ActiveEventLoop) {
        let precise = clock::enabled();
        let mut now = Instant::now();
        if precise && now < self.next_frame && self.next_frame - now <= clock::WAKE_EARLY {
            // Woken a little early (see `clock`): the last stretch is
            // waited for exactly, so the frame starts on time.
            self.waiter.wait_until(self.next_frame);
            now = Instant::now();
        }
        let mut ran = false;
        let mut frames = 0;
        while now >= self.next_frame && frames < MAX_BEHIND {
            let late = if frames == 0 {
                now - self.next_frame
            } else {
                Duration::ZERO
            };
            if frames == 0 {
                self.speed.late.add(late);
            }
            self.input.stick_is_dpad = stick_is_dpad(self.console.as_deref(), self.my_remote());
            let pad = self.input.poll();
            let mut polled = Instant::now();
            let open = self.menu.is_some();
            // The left stick moves around the menu whatever it does in the game.
            let menu_buttons = pad.buttons | self.input.stick;
            for nav in self.pad_menu.commands(menu_buttons, self.input.guide, open) {
                self.navigate(nav, event_loop);
            }
            self.sync_cursor();
            self.follow_viewers();
            // The menu takes the controls; alone, it also pauses the game.
            let paused = self.menu.is_some() && self.session.can_pause();
            let mut counted = None;
            if !paused {
                self.update_pointing(pad);
                // The buttons are read as late as possible: right before
                // the frame, not at the start of the tick.
                let pad = if precise {
                    let fresh = self.input.poll();
                    polled = Instant::now();
                    fresh
                } else {
                    pad
                };
                let pad = self.pad_menu.for_game(pad);
                let pad = match &mut self.bot {
                    Some(bot) => {
                        let auto = bot.next();
                        Pad {
                            buttons: pad.buttons | auto.buttons,
                            ..pad
                        }
                    }
                    None => pad,
                };
                // A click on a button of the waiting room (or of a pause for a
                // missing player) is a press of Start for this frame.
                let pad = if std::mem::take(&mut self.click_start) {
                    Pad {
                        buttons: pad.buttons | 1 << button::START,
                        ..pad
                    }
                } else {
                    pad
                };
                let local = if self.menu.is_some() { Pad::default() } else { pad };
                let started = Instant::now();
                self.speed.age.add(started - polled);
                if let Some(diag) = &mut self.diag {
                    diag.frame(started);
                }
                let frames_run = match self.session.step(self.core.as_mut(), local) {
                    Ok(count) => count,
                    Err(error) => {
                        tracing::error!(%error, "the session stopped");
                        self.error = Some(error);
                        event_loop.exit();
                        return;
                    }
                };
                let real = started.elapsed();
                let ahead = frames_run > 0 && self.run_ahead(real, frames_run);
                if let Some(fps) = self.speed.frame(started.elapsed(), &self.audio, ahead) {
                    if let Some(diag) = &mut self.diag {
                        diag.speed(fps);
                    }
                    self.warn_if_slow(fps, now);
                }
                let sound = self.after_frame();
                self.watch_rate(frames_run, sound.len() / 2);
                // Show the picture before the work of sharing it.
                if precise
                    && !self.hidden
                    && !(self.session.shares() && matches!(self.screen, Some(Screen::Gl(_))))
                {
                    self.present_now();
                }
                if let Err(error) = self.share_frame(&sound) {
                    tracing::warn!(%error, "sharing the picture failed");
                }
                // A viewer runs no game: its frames are the pictures it shows.
                counted = Some(frames_run + std::mem::take(&mut self.presented));
                if self.settings.nerd {
                    self.nerd.frame(
                        counted.unwrap_or(0),
                        started,
                        late,
                        started - polled,
                        started.elapsed(),
                        self.frame_time,
                    );
                }
                ran = true;
            }
            if paused {
                // A pause is not slowness.
                self.speed = Speed::new();
                if let Some(diag) = &mut self.diag {
                    diag.pause();
                }
            }
            let pace = self.session.pace();
            self.audio.set_pace(pace);
            let slot = self.frame_time.mul_f64(pace);
            if let Some(count) = counted {
                let waits = self.session.waits_for_others();
                self.speed.meter.tick(count, slot, self.frame_time, waits);
            }
            self.next_frame += slot;
            frames += 1;
        }
        if !ran {
            self.press_between_frames();
        }
        self.keep_save(now);
        self.look_for_report(now);
        if let Some(fps) = self.speed.meter.sample(now) {
            let nominal = 1.0 / self.frame_time.as_secs_f64();
            tracing::debug!(fps = ?fps.map(|f| format!("{f:.1}")), "own speed");
            self.session.report_speed(fps, nominal);
        }
        if now >= self.next_frame {
            self.next_frame = now + self.frame_time; // too far behind: resync
        }
        if host::with(|h| h.shutdown) || self.session.finished() {
            event_loop.exit();
            return;
        }
        self.follow_session();
        self.follow_pads();
        self.run_quality_script(now);
        self.follow_session();
        if !self.hidden
            && let Some(window) = self.window.clone()
        {
            let overlay_changed = self.update_overlay(&window, now);
            if (ran && host::with(|h| h.frame_ready)) || overlay_changed {
                window.request_redraw();
            }
            let title = title(&self.game, &self.session.status());
            if title != self.title {
                window.set_title(&title);
                self.title = title;
            }
        }
        let wake = if precise {
            self.next_frame
                .checked_sub(clock::WAKE_EARLY)
                .unwrap_or(self.next_frame)
        } else {
            self.next_frame
        };
        let wake = if matches!(self.session, Session::View(_)) {
            wake.min(now + PRESS_EVERY)
        } else {
            wake
        };
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
    }

    /// Someone who watches runs no game, so a button need not wait for the
    /// next frame to leave.
    fn press_between_frames(&mut self) {
        const MENU: u16 = (1 << button::SELECT) | (1 << button::START);
        if self.menu.is_some() || self.bot.is_some() {
            return;
        }
        if let Session::View(viewer) = &mut self.session {
            let pad = self.input.poll();
            // Both together open the menu at the next frame.
            if pad.buttons & MENU != MENU {
                viewer.press(self.pad_menu.for_game(pad));
            }
        }
    }

    /// Runs the extra frames of run-ahead after a real frame; true when the
    /// picture now comes from ahead.
    fn run_ahead(&mut self, took: Duration, frames: u32) -> bool {
        let Some(core) = &mut self.core else {
            return false;
        };
        if !self.session.allows_run_ahead() || !core.can_run_ahead() {
            return false;
        }
        let ran = Ran {
            took,
            slot: self.frame_time,
            frames,
            rewound: self.session.rewound(),
        };
        self.ahead.after_frame(core, ran)
    }

    /// Draws the newest picture at once, instead of when the window asks
    /// for it.
    fn present_now(&mut self) {
        if host::with(|h| h.frame_ready) {
            self.redraw();
        }
    }

    /// Tells the player, at most once a minute, when the game runs well below
    /// its speed: on a link that is the connection, otherwise this PC.
    fn warn_if_slow(&mut self, fps: f64, now: Instant) {
        const QUIET: Duration = Duration::from_secs(60);
        const SETTLE: Duration = Duration::from_secs(10);
        let target = 1.0 / self.frame_time.as_secs_f64();
        let playing = matches!(
            self.last_status,
            Some(Status::Solo | Status::Playing { .. } | Status::Sharing { .. })
        ) && !matches!(self.session, Session::View(_));
        let settled = now.duration_since(self.status_since) >= SETTLE;
        let quiet = self.slow_warned.is_none_or(|t| now.duration_since(t) >= QUIET);
        if !(is_slow(fps, target) && playing && settled && quiet) {
            return;
        }
        self.slow_warned = Some(now);
        let fps = fps.round();
        let text = if matches!(self.session, Session::Link(_)) {
            tf(Key::ToastSlowLink, &[("fps", &fps.to_string())])
        } else {
            tf(Key::ToastSlowPc, &[("fps", &fps.to_string())])
        };
        tracing::warn!(fps, target, "the game runs slowly");
        self.overlay.toast(text);
    }

    /// Turns what happened in the session into notices.
    fn follow_session(&mut self) {
        for news in self.session.take_news() {
            let text = match news {
                News::Joined(name) => tf(Key::ToastJoined, &[("name", &name)]),
                News::Left(name) => tf(Key::ToastLeft, &[("name", &name)]),
                News::LeftIdle(name) => tf(Key::ToastLeftIdle, &[("name", &name)]),
                News::HostClosed => t(Key::ToastHostClosed).to_owned(),
                News::Quality(text) => text,
                News::Seat { name, me, port } => match (me, port) {
                    (true, Some(port)) => tn(Key::ToastSeatPlaysYou, port + 1),
                    (true, None) => t(Key::ToastSeatWatchesYou).to_owned(),
                    (false, Some(port)) => tf(
                        Key::ToastSeatPlays,
                        &[("name", &name), ("n", &(port + 1).to_string())],
                    ),
                    (false, None) => tf(Key::ToastSeatWatches, &[("name", &name)]),
                },
            };
            self.overlay.toast(text);
        }
        let status = self.session.status();
        let previous = self.last_status.replace(status.clone());
        if previous.as_ref().map(std::mem::discriminant) != Some(std::mem::discriminant(&status)) {
            self.status_since = Instant::now();
        }
        let started = matches!(previous, Some(Status::Lobby { .. } | Status::Connecting))
            && matches!(status, Status::Playing { .. });
        if started {
            self.overlay.toast(t(Key::ToastGo).to_owned());
        }
    }

    fn update_overlay(&mut self, window: &OsWindow, now: Instant) -> bool {
        let size = window.inner_size();
        let wiimote_count = self.wiimote_count();
        let nerd = if self.settings.nerd {
            if self.nerd.due(now) {
                let (width, height) = host::with(|h| (h.frame.width, h.frame.height));
                let speeds = self.session.speeds();
                let mut insight = self.session.insight();
                insight.consoles = self
                    .core
                    .as_ref()
                    .and_then(Core::link_cost)
                    .map(|(ms, handover_us)| nerd::ConsoleCost { ms, handover_us });
                // Ask the service for routes only while the panel shows
                // them and there is somebody to ask about.
                let ask_routes =
                    !self.settings.nerd_compact && insight.peers.iter().any(|p| p.addr.is_some());
                if ask_routes {
                    self.routes.want();
                }
                let routes = ask_routes.then(|| self.routes.current()).flatten();
                let sources = nerd::Sources {
                    console: self.console.as_deref(),
                    core: self
                        .core
                        .as_ref()
                        .map(|c| (c.info.name.as_str(), c.info.version.as_str())),
                    game: &self.game,
                    resolution: (width, height),
                    target_fps: 1.0 / self.frame_time.as_secs_f64(),
                    audio: self.audio.stats(),
                    run_ahead: self.core.is_some().then(|| self.ahead.state()),
                    insight,
                    routes: routes.as_deref(),
                    speeds: &speeds,
                };
                self.nerd.refresh(now, &sources, self.settings.nerd_compact);
            }
            self.nerd.view()
        } else {
            None
        };
        let seats = self.session.seat_rows();
        let facts = Facts {
            title: self.game.clone(),
            status: self.session.status(),
            players: self.session.players(),
            speeds: self.session.speeds(),
            settings: self.settings.clone(),
            items: self.menu_items(),
            seats,
            filter: self.picture_filter(),
            menu: self.menu,
            fullscreen: window.fullscreen().is_some(),
            paused: self.menu.is_some() && self.session.can_pause(),
            fresh: now.duration_since(self.status_since) < STATUS_FRESH,
            controllers: self
                .input
                .controllers()
                .map(|pads| pads.iter().map(Controller::label).collect()),
            setup: self.input.setup_view(now),
            keys: self.input.keymap().clone(),
            nerd,
            quality: if self.menu.is_some() {
                self.quality_note()
            } else {
                QualityNote::default()
            },
            report: self.report_text.clone(),
            styles: self.viewer_remote().map_or_else(
                || self.wiimotes[..wiimote_count].to_vec(),
                |(port, style)| {
                    let mut styles = vec![Style::default(); usize::from(port)];
                    styles.push(style);
                    styles
                },
            ),
            hover: self.hovered(),
            menu_button: self.menu.is_none()
                && self.pointer_awake(now)
                && self.menu_button_fits(size.width, size.height),
        };
        self.overlay
            .update(&facts, (size.width, size.height), window.scale_factor(), now)
    }

    /// What the settings key of the picture filter is: the console, or the
    /// viewer's own for a shared screen.
    fn filter_key(&self) -> &str {
        if self.session.watches() {
            filter::VIEWER
        } else {
            self.console.as_deref().unwrap_or_default()
        }
    }

    /// The picture filter in use.
    fn picture_filter(&self) -> Filter {
        self.settings.filter(self.filter_key())
    }

    /// Whether the window can filter the picture (OpenGL took the shader).
    fn filters_available(&self) -> bool {
        matches!(&self.screen, Some(Screen::Gl(presenter)) if presenter.filters())
    }

    /// The menu's entries for this session: "Report a problem" only when
    /// diagnostics are on.
    fn menu_items(&self) -> Vec<Item> {
        let screen = if self.session.shares() {
            overlay::Screen::Sharing
        } else if self.session.watches() {
            overlay::Screen::Watching
        } else {
            overlay::Screen::Own
        };
        overlay::items(overlay::Offers {
            screen,
            seats: !self.session.seat_rows().is_empty(),
            enhance: matches!(&self.screen, Some(Screen::Gl(presenter)) if presenter.enhances()),
            filters: self.filters_available(),
            reporting: self.diag.is_some(),
            wiimotes: self.wiimote_count(),
            my_remote: self.viewer_remote().map(|(port, _)| port),
        })
    }

    /// Queues what the player wrote on the report page and leaves it; when
    /// that fails the page stays, with the text, to try again.
    fn send_report(&mut self) {
        let look = self.report_look();
        let stats = self.audio.stats();
        let insight = self.session.insight();
        let text = &self.report_text;
        if !text.trim().is_empty()
            && let Some(diag) = &mut self.diag
        {
            match diag.problem(text, &look, &insight, (stats.underruns, stats.breaks)) {
                Ok(()) => self.overlay.toast(t(Key::ToastReportSent).to_owned()),
                Err(error) => {
                    tracing::warn!(%error, "the report of a problem could not be queued");
                    self.overlay.toast(t(Key::ToastReportFailed).to_owned());
                    return;
                }
            }
        }
        self.report_text.clear();
        if let Some(menu) = &mut self.menu {
            menu.page = Page::Entries;
        }
    }

    /// A key on the report page: letters are typed, Enter sends it.
    fn type_report(&mut self, event: &KeyEvent) {
        match event.physical_key {
            PhysicalKey::Code(KeyCode::Enter | KeyCode::NumpadEnter) => self.send_report(),
            PhysicalKey::Code(KeyCode::Backspace) => {
                self.report_text.pop();
            }
            _ => {
                let typed = event.text.iter().flat_map(|text| text.chars());
                for c in typed.filter(|c| !c.is_control()) {
                    if self.report_text.chars().count() < MAX_REPORT_CHARS {
                        self.report_text.push(c);
                    }
                }
            }
        }
    }

    /// Carries out a menu command.
    fn navigate(&mut self, nav: Nav, event_loop: &ActiveEventLoop) {
        let items = self.menu_items();
        let Some(menu) = &mut self.menu else {
            if nav == Nav::Toggle {
                self.input.release_keys();
                self.menu = Some(Menu {
                    selected: 0,
                    page: Page::Entries,
                });
            }
            return;
        };
        match menu.page {
            Page::Controls => {
                if matches!(nav, Nav::Back | Nav::Accept | Nav::Toggle) {
                    menu.page = Page::Entries;
                }
                return;
            }
            Page::Setup => {
                let nav = match nav {
                    Nav::Toggle => return self.input.setup_toggle(),
                    Nav::Up => remap::Nav::Up,
                    Nav::Down => remap::Nav::Down,
                    Nav::Left => remap::Nav::Left,
                    Nav::Right => remap::Nav::Right,
                    Nav::Accept => remap::Nav::Accept,
                    Nav::Back => remap::Nav::Back,
                };
                self.input.setup_nav(nav);
                return;
            }
            Page::Seats => {
                self.navigate_seats(nav, &items);
                return;
            }
            Page::Report => {
                match nav {
                    Nav::Accept => self.send_report(),
                    Nav::Back | Nav::Toggle => menu.page = Page::Entries,
                    Nav::Up | Nav::Down | Nav::Left | Nav::Right => {}
                }
                return;
            }
            Page::Entries => {}
        }
        let count = items.len();
        let item = items.get(menu.selected).copied();
        match nav {
            Nav::Toggle | Nav::Back => self.menu = None,
            Nav::Up => menu.selected = (menu.selected + count - 1) % count,
            Nav::Down => menu.selected = (menu.selected + 1) % count,
            Nav::Left | Nav::Right | Nav::Accept => {
                let Some(item) = item else { return };
                self.use_item(item, nav, event_loop);
            }
        }
    }

    /// Commands on the seats page: pick a player, then change the
    /// controller they play on.
    fn navigate_seats(&mut self, nav: Nav, items: &[Item]) {
        let rows = self.session.seat_rows().len() + 1;
        let Some(menu) = &mut self.menu else { return };
        let leave = |menu: &mut Menu| {
            menu.page = Page::Entries;
            menu.selected = items.iter().position(|item| *item == Item::Seats).unwrap_or(0);
        };
        match nav {
            Nav::Toggle | Nav::Back => leave(menu),
            Nav::Up => menu.selected = (menu.selected + rows - 1) % rows,
            Nav::Down => menu.selected = (menu.selected + 1) % rows,
            Nav::Accept if menu.selected + 1 >= rows => leave(menu),
            Nav::Left | Nav::Right | Nav::Accept => {
                let row = menu.selected;
                self.session.move_seat(row, nav != Nav::Left);
            }
        }
    }

    /// Notices and saved buttons for what happened to the controllers, and
    /// back to the list when the wizard ends.
    fn follow_pads(&mut self) {
        for event in self.input.take_events() {
            let text = match event {
                PadEvent::Connected(label) => tf(Key::ToastPadConnected, &[("name", &label)]),
                PadEvent::Disconnected(label) => tf(Key::ToastPadDisconnected, &[("name", &label)]),
                PadEvent::Configured { label, guid, mapping } => {
                    self.settings.pad_mappings.insert(guid, mapping);
                    self.settings_changed();
                    tf(Key::ToastPadConfigured, &[("name", &label)])
                }
                PadEvent::Reset { label, guid } => {
                    self.settings.pad_mappings.remove(&guid);
                    self.settings_changed();
                    tf(Key::ToastPadReset, &[("name", &label)])
                }
            };
            self.overlay.toast(text);
        }
        if let Some(keys) = self.input.take_saved_keys() {
            self.settings.key_bindings = keys.to_saved();
            self.settings_changed();
            self.overlay.toast(t(Key::ToastKeysSaved).to_owned());
        }
        let on_setup = self.menu.as_ref().is_some_and(|menu| menu.page == Page::Setup);
        if !on_setup {
            self.input.close_setup();
        } else if !self.input.setup_open() {
            let items = self.menu_items();
            if let Some(menu) = &mut self.menu {
                menu.page = Page::Entries;
                menu.selected = items.iter().position(|item| *item == Item::PadSetup).unwrap_or(0);
            }
        }
    }

    fn use_item(&mut self, item: Item, nav: Nav, event_loop: &ActiveEventLoop) {
        let forward = nav != Nav::Left;
        match item {
            Item::Resume if nav == Nav::Accept => self.menu = None,
            Item::Volume => {
                let volume = self.settings.volume;
                self.settings.volume = if forward {
                    volume.saturating_add(VOLUME_STEP).min(100)
                } else {
                    volume.saturating_sub(VOLUME_STEP)
                };
                self.settings.muted = false;
                self.settings_changed();
            }
            Item::Mute => {
                self.settings.muted = !self.settings.muted;
                self.settings_changed();
            }
            Item::Quality => {
                self.settings.quality = overlay::next_quality(self.settings.quality, forward);
                self.overlay.toast(tf(
                    Key::ToastQuality,
                    &[("quality", self.settings.quality.label())],
                ));
                self.settings_changed();
            }
            Item::Filter => {
                let key = self.filter_key().to_owned();
                let next = self.picture_filter().step(&key, forward);
                self.settings.filters.insert(key, next);
                self.overlay
                    .toast(tf(Key::ToastFilter, &[("filter", next.label())]));
                self.settings_changed();
            }
            Item::WatchQuality => {
                let unavailable = self
                    .session
                    .share_viewer()
                    .is_some_and(|v| v.quality().supported == Some(false));
                if unavailable {
                    self.overlay.toast(t(Key::ToastHostOld).to_owned());
                } else {
                    self.choose_preference(self.settings.watch_quality.step(forward));
                }
            }
            Item::Enhance => {
                self.settings.enhance = !self.settings.enhance;
                self.settings_changed();
            }
            Item::ShowPlayers => {
                self.settings.show_players = !self.settings.show_players;
                self.settings_changed();
            }
            Item::ShowFps => {
                self.settings.show_fps = !self.settings.show_fps;
                self.settings_changed();
            }
            Item::Nerd => {
                self.cycle_nerd(forward);
                self.settings_changed();
            }
            Item::RunAhead => {
                self.settings.run_ahead = !self.settings.run_ahead;
                self.settings_changed();
            }
            Item::Fullscreen => self.toggle_fullscreen(),
            Item::Controls if nav == Nav::Accept => {
                if let Some(menu) = &mut self.menu {
                    menu.page = Page::Controls;
                }
            }
            Item::Report if nav == Nav::Accept => {
                self.report_text.clear();
                if let Some(menu) = &mut self.menu {
                    menu.page = Page::Report;
                }
            }
            Item::PadSetup if nav == Nav::Accept && self.input.open_setup() => {
                if let Some(menu) = &mut self.menu {
                    menu.page = Page::Setup;
                    menu.selected = 0;
                }
            }
            Item::Seats if nav == Nav::Accept => {
                if let Some(menu) = &mut self.menu {
                    menu.page = Page::Seats;
                    menu.selected = 0;
                }
            }
            Item::Wiimote(port) => self.change_wiimote(usize::from(port), forward),
            Item::Quit if nav == Nav::Accept => event_loop.exit(),
            Item::Resume | Item::Controls | Item::Report | Item::PadSetup | Item::Seats | Item::Quit => {}
        }
    }

    /// How many Wii remotes the menu lists: one for each player of a Wii
    /// game (none for any other game).
    fn wiimote_count(&self) -> usize {
        if self.console.as_deref() != Some("wii") || self.core.is_none() {
            return 0;
        }
        let last = self.session.players().iter().map(|p| p.number).max().unwrap_or(1);
        last.clamp(1, self.wiimotes.len())
    }

    /// The controller port and the Wii remote style of this PC's player when
    /// it watches a Wii game on the host's screen and the host lets it choose.
    fn viewer_remote(&self) -> Option<(u8, Style)> {
        let viewer = self.session.share_viewer()?;
        let port = viewer.port()?;
        Some((port, Style::from_byte(viewer.remote()?)))
    }

    /// How this PC's player holds its Wii remote, when it is known.
    fn my_remote(&self) -> Option<Style> {
        if self.core.is_some() {
            Some(self.wiimotes[0])
        } else {
            self.viewer_remote().map(|(_, style)| style)
        }
    }

    /// Holds the Wii remote of `port` another way: the host's own, a
    /// viewer's (the host plugs it) or, for a viewer, this PC's.
    fn change_wiimote(&mut self, port: usize, forward: bool) {
        if self.core.is_none() {
            if let Some((_, style)) = self.viewer_remote()
                && let Some(viewer) = self.session.share_viewer()
            {
                let style = style.step(forward);
                viewer.set_remote(style.byte());
                self.settings.wiimote_style = style;
                self.settings_changed();
            }
            return;
        }
        let Some(style) = self.wiimotes.get(port).map(|s| s.step(forward)) else {
            return;
        };
        self.hold_wiimote(port, style);
        if let (Some(share), Ok(port)) = (self.session.share_host(), u8::try_from(port)) {
            share.set_viewer_remote(port, style.byte());
        }
        if port == 0 {
            self.settings.wiimote_style = style;
            self.settings_changed();
        }
    }

    /// Plugs the Wii remote of `port` as `style` says.
    fn hold_wiimote(&mut self, port: usize, style: Style) {
        if let Some(core) = &mut self.core {
            core.plug_wiimote(port, style);
            self.wiimotes[port] = style;
        }
    }

    /// Holds each viewer's remote the way the viewer chose.
    fn follow_viewers(&mut self) {
        if self.wiimote_count() == 0 {
            return;
        }
        let Some(share) = self.session.share_host() else {
            return;
        };
        for (port, byte) in share.viewer_remotes() {
            let (port, style) = (usize::from(port), Style::from_byte(byte));
            if port > 0 && self.wiimotes.get(port).is_some_and(|held| *held != style) {
                self.hold_wiimote(port, style);
            }
        }
    }

    /// Off, compact, full: the next one (or the one before).
    fn cycle_nerd(&mut self, forward: bool) {
        let state = match (self.settings.nerd, self.settings.nerd_compact) {
            (false, _) => 0,
            (true, true) => 1,
            (true, false) => 2,
        };
        let next = if forward { (state + 1) % 3 } else { (state + 2) % 3 };
        self.set_nerd(next != 0, next == 1);
    }

    /// Shows or hides the advanced panel.
    fn set_nerd(&mut self, on: bool, compact: bool) {
        if on && !self.settings.nerd {
            self.nerd.reset();
        }
        self.settings.nerd = on;
        self.settings.nerd_compact = compact;
    }

    /// The viewer picks a quality: kept, sent to the host and told to the player.
    fn choose_preference(&mut self, pref: Preference) {
        if pref == self.settings.watch_quality {
            return;
        }
        tracing::info!(?pref, "picture quality chosen");
        self.settings.watch_quality = pref;
        self.overlay
            .toast(tf(Key::ToastQuality, &[("quality", pref.label())]));
        self.settings_changed();
    }

    /// Test knob: makes the scripted changes of quality that are due.
    fn run_quality_script(&mut self, now: Instant) {
        let (script, born, done) = &self.quality_script;
        let Some(&(at, step)) = script.get(*done) else {
            return;
        };
        if now.duration_since(*born) < at {
            return;
        }
        self.quality_script.2 += 1;
        match step {
            Step::Watch(pref) if self.session.watches() => self.choose_preference(pref),
            Step::Host(quality) if self.session.shares() => {
                self.settings.quality = quality;
                self.overlay
                    .toast(tf(Key::ToastQuality, &[("quality", quality.label())]));
                self.settings_changed();
            }
            Step::Menu => {
                let items = self.menu_items();
                let selected = items
                    .iter()
                    .position(|i| matches!(i, Item::Quality | Item::WatchQuality))
                    .unwrap_or(0);
                self.menu = Some(Menu {
                    selected,
                    page: Page::Entries,
                });
            }
            _ => {}
        }
    }

    /// What the menu says about the picture quality.
    fn quality_note(&mut self) -> QualityNote {
        if let Some(viewer) = self.session.share_viewer() {
            return overlay::viewer_note(&viewer.quality());
        }
        if let Some(share) = self.session.share_host() {
            return overlay::host_note(&share.viewer_qualities());
        }
        QualityNote::default()
    }

    /// Applies and keeps the settings.
    fn settings_changed(&mut self) {
        self.ahead.set_enabled(self.settings.run_ahead);
        self.audio.set_gain(self.settings.gain());
        let quality = self.settings.quality;
        if let Some(share) = self.session.share_host() {
            share.set_quality(quality);
        }
        if let Some(viewer) = self.session.share_viewer() {
            viewer.set_preference(self.settings.watch_quality);
        }
        if let Some(path) = &self.settings_path {
            self.settings.store(path);
        }
    }

    fn toggle_fullscreen(&self) {
        if let Some(window) = &self.window {
            let fullscreen = window
                .fullscreen()
                .is_none()
                .then_some(Fullscreen::Borderless(None));
            window.set_fullscreen(fullscreen);
        }
    }

    /// Hands the core this PC's mouse for the coming frame (nothing while
    /// the menu is open): the touch on a DS, where the pointer aims and
    /// which buttons are held on a Wii.
    fn update_pointing(&mut self, pad: Pad) {
        let Some(window) = &self.window else { return };
        let size = window.inner_size();
        let geometry = self.av.geometry;
        let open = self.menu.is_some();
        let motion = self.mouse.take_motion();
        let wii = self.wii_pointer();
        let mouse = &self.mouse;
        let aim = &mut self.aim;
        host::with(|h| {
            let aspect = shown_aspect(geometry, &h.frame);
            h.touch = if open || wii {
                Touch::default()
            } else {
                mouse.touch(size.width, size.height, aspect)
            };
            (h.aim, h.mouse) = if wii && !open {
                let cursor = mouse.position(size.width, size.height, aspect);
                let stick = (pad.sticks[2], pad.sticks[3]);
                (aim.follow(motion, cursor, stick), mouse.buttons())
            } else {
                (None, Buttons::default())
            };
        });
    }

    /// The mouse points the Wii remote of this PC's player.
    fn wii_pointer(&self) -> bool {
        self.console.as_deref() == Some("wii") && self.core.is_some()
    }

    /// Takes the empty sides off a viewer's window, once, when the host's
    /// first picture says what shape it is. It never grows.
    fn fit_window_to(&self, aspect: f32) {
        let Some(window) = &self.window else { return };
        if window.fullscreen().is_some() || window.is_maximized() {
            return;
        }
        let size = window.inner_size();
        if let Some(width) = fitted_width((size.width, size.height), aspect) {
            // The answer is the size it got, or none yet: `Resized` follows.
            let _ = window.request_inner_size(PhysicalSize::new(width, size.height));
        }
    }

    /// Picks up what the core produced during a frame and plays its sound;
    /// returns that sound, which a shared game also sends to its viewers.
    fn after_frame(&mut self) -> Vec<i16> {
        let (audio, av_info, geometry) =
            host::with(|h| (host::take_audio(h), h.av_info.take(), h.geometry.take()));
        if let Some(info) = av_info {
            tracing::debug!(?info, "the core changed its timing or picture");
            self.av = info;
            if let Some(core) = &mut self.core {
                core.av = info;
            }
            self.frame_time = frame_time(info.timing.fps);
            if self.rate_watch.doubled {
                self.fix_timing();
            }
            self.audio.set_input_rate(info.timing.sample_rate);
        }
        if let Some(geometry) = geometry {
            if std::mem::take(&mut self.fit_window) {
                self.fit_window_to(geometry.aspect_ratio);
            }
            self.av.geometry = geometry;
            if let Some(core) = &mut self.core {
                core.av.geometry = geometry;
            }
        }
        self.audio.push(&audio);
        audio
    }

    /// A core that reports twice the frame rate it makes sound for (Dolphin
    /// says 119.88 and mixes 800 frames of sound on every run, a 59.94 Hz
    /// frame's worth) runs its game at double speed when paced by what it
    /// reports, and makes twice as much sound as the device can take. The
    /// sound is the core's own clock: pace by that.
    fn watch_rate(&mut self, runs: u32, audio_frames: usize) {
        if self.core.is_none() || !rate_watch_on() {
            return;
        }
        let fps = self.av.timing.fps;
        let rate = self.av.timing.sample_rate;
        match self.rate_watch.look(runs, audio_frames, fps, rate) {
            RateVerdict::Waiting | RateVerdict::Fine => {}
            RateVerdict::Doubled => {
                tracing::info!(
                    fps,
                    "the core makes sound for half the frame rate it reports; pacing by the sound"
                );
                self.fix_timing();
            }
        }
    }

    /// Halves the reported frame rate of a core found to report double.
    fn fix_timing(&mut self) {
        self.av.timing.fps /= 2.0;
        if let Some(core) = &mut self.core {
            core.av.timing.fps = self.av.timing.fps;
        }
        self.frame_time = frame_time(self.av.timing.fps);
    }

    /// Sends the frame to the viewers when sharing; an OpenGL picture is
    /// read back from the graphics card first.
    fn share_frame(&mut self, sound: &[i16]) -> Result<()> {
        if !self.session.shares() {
            return Ok(());
        }
        if let Some(Screen::Gl(presenter)) = &mut self.screen {
            host::with(|h| presenter.read_back(&mut h.frame, h.serial));
        }
        self.session.send_shared(self.core.as_ref(), sound)
    }

    fn redraw(&mut self) {
        if self.hidden {
            return;
        }
        let (Some(window), Some(screen)) = (&self.window, &mut self.screen) else {
            return;
        };
        let geometry = self.av.geometry;
        let layer = self.overlay.layer();
        let watching = matches!(self.session, Session::View(_));
        let filter = self.settings.filter(if watching {
            filter::VIEWER
        } else {
            self.console.as_deref().unwrap_or_default()
        });
        let enhance = self.settings.enhance && enhance_on();
        let mut fresh = false;
        let result = host::with(|h| {
            fresh = h.frame_ready;
            h.frame_ready = false;
            let aspect = shown_aspect(geometry, &h.frame);
            match screen {
                Screen::Soft(presenter) => presenter.draw(window, &h.frame, aspect, layer),
                Screen::Gl(presenter) => {
                    presenter.set_enhance(enhance);
                    presenter.set_filter(filter);
                    presenter.present(window, &h.frame, h.serial, h.surface.as_ref(), aspect, layer)
                }
            }
        });
        if let Err(error) = result {
            tracing::warn!(%error, "drawing failed");
        } else if fresh && watching {
            // What a viewer really shows (see `tick`).
            self.presented += 1;
        }
    }

    fn key(&mut self, event: &KeyEvent, event_loop: &ActiveEventLoop) {
        if self.hidden {
            return;
        }
        let PhysicalKey::Code(code) = event.physical_key else {
            return;
        };
        let pressed = event.state == ElementState::Pressed;
        if pressed && !event.repeat {
            keymap::learn(code, &event.key_without_modifiers());
            match code {
                KeyCode::F11 => {
                    self.toggle_fullscreen();
                    return;
                }
                KeyCode::F3 if self.ctrl => {
                    let (on, compact) = (!self.settings.nerd, self.settings.nerd_compact);
                    self.set_nerd(on, compact);
                    self.settings_changed();
                    return;
                }
                KeyCode::F3 => {
                    self.settings.show_fps = !self.settings.show_fps;
                    self.settings_changed();
                    return;
                }
                KeyCode::F4 if self.settings.nerd => {
                    let compact = !self.settings.nerd_compact;
                    self.set_nerd(true, compact);
                    self.settings_changed();
                    return;
                }
                KeyCode::Escape if self.menu.as_ref().is_some_and(|menu| menu.page == Page::Setup) => {
                    self.input.setup_back();
                    return;
                }
                KeyCode::Escape => {
                    self.navigate(Nav::Toggle, event_loop);
                    return;
                }
                _ => {}
            }
        }
        if self.menu.as_ref().is_some_and(|menu| menu.page == Page::Report) {
            if pressed {
                self.type_report(event);
            }
            return;
        }
        if self.menu.as_ref().is_some_and(|menu| menu.page == Page::Setup) {
            self.input.setup_key(code, pressed, event.repeat);
            return;
        }
        if self.menu.is_some() {
            if pressed {
                let nav = match code {
                    KeyCode::ArrowUp => Some(Nav::Up),
                    KeyCode::ArrowDown => Some(Nav::Down),
                    KeyCode::ArrowLeft => Some(Nav::Left),
                    KeyCode::ArrowRight => Some(Nav::Right),
                    KeyCode::Enter | KeyCode::Space | KeyCode::KeyX => Some(Nav::Accept),
                    KeyCode::Backspace | KeyCode::KeyZ => Some(Nav::Back),
                    _ => None,
                };
                if let Some(nav) = nav {
                    self.navigate(nav, event_loop);
                }
            }
            return;
        }
        // A key still down from the menu only repeats: the game waits for a
        // new press.
        if !event.repeat {
            self.input.key(code, pressed);
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none()
            && let Err(error) = self.open_window(event_loop)
        {
            tracing::error!(%error, "cannot open the window");
            self.error = Some(error);
            event_loop.exit();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::Resized(size) => {
                if let Some(Screen::Gl(presenter)) = &self.screen {
                    presenter.resize(size.width, size.height);
                }
                if let Some(window) = self.window.clone() {
                    self.update_overlay(&window, Instant::now());
                    window.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => self.ctrl = modifiers.state().control_key(),
            WindowEvent::Focused(false) => {
                self.input.release_keys();
                self.mouse.release();
            }
            WindowEvent::CursorMoved { position, .. } => self.cursor_moved(position.x, position.y),
            WindowEvent::CursorLeft { .. } => self.mouse.left(),
            WindowEvent::MouseWheel { delta, .. } => self.wheel(delta, event_loop),
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => self.left_button(state == ElementState::Pressed, event_loop),
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Right,
                ..
            } => self.mouse.right_button(state == ElementState::Pressed),
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Middle,
                ..
            } => self.mouse.middle_button(state == ElementState::Pressed),
            WindowEvent::KeyboardInput { event, .. } => self.key(&event, event_loop),
            _ => {}
        }
    }

    /// A shared screen's picture is ready: show it now, not at the next
    /// frame of this window's clock.
    fn user_event(&mut self, _event_loop: &ActiveEventLoop, (): ()) {
        if self.session.collect_picture()
            && let Some(window) = &self.window
        {
            window.request_redraw();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if quit::asked() {
            event_loop.exit();
        } else if self.window.is_some() {
            self.tick(event_loop);
        }
    }
}

/// The shape the picture is shown at: the core's aspect ratio, or the
/// frame's own when the core gives none.
/// Whether `fps` is clearly below the `target` speed (a quarter or more).
fn is_slow(fps: f64, target: f64) -> bool {
    fps < target * 0.75
}

/// The first window (logical pixels) of a viewer on a screen of this size:
/// 16:9, which most shared consoles are.
fn viewer_window(screen: Option<(f64, f64)>) -> (f64, f64) {
    let Some((width, height)) = screen.filter(|(w, h)| *w > 0.0 && *h > 0.0) else {
        return (1280.0, 720.0);
    };
    let height = (height * VIEWER_SCREEN_SHARE).min(width * VIEWER_SCREEN_SHARE * 9.0 / 16.0);
    (height * 16.0 / 9.0, height)
}

/// The width without empty sides for a window of this `size`, when that is
/// clearly narrower.
fn fitted_width(size: (u32, u32), aspect: f32) -> Option<u32> {
    if !aspect.is_finite() || aspect <= 0.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a window's width
    let width = (f64::from(size.1) * f64::from(aspect)).round() as u32;
    (f64::from(width) < f64::from(size.0) * 0.98).then_some(width)
}

fn shown_aspect(geometry: GameGeometry, frame: &Frame) -> f32 {
    if geometry.aspect_ratio > 0.0 {
        geometry.aspect_ratio
    } else {
        #[allow(clippy::cast_precision_loss)] // picture sizes are small
        let ratio = frame.width as f32 / frame.height.max(1) as f32;
        ratio
    }
}

/// Test knob `OVERLAN_PLAY_TEST_NO_GL=1`: act as if no OpenGL window could be made, to
/// run the software presenter.
fn no_gl() -> bool {
    std::env::var_os("OVERLAN_PLAY_TEST_NO_GL").is_some_and(|v| v == "1")
}

/// Knob `OVERLAN_PLAY_ENHANCE=off`: a friend's game is shown as it arrives.
fn enhance_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("OVERLAN_PLAY_ENHANCE").is_none_or(|v| v != "off"))
}

/// Test knob `OVERLAN_PLAY_RATE_WATCH=off`: pace by what the core reports.
fn rate_watch_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("OVERLAN_PLAY_RATE_WATCH").is_none_or(|v| v != "off"))
}

/// Runs counted before judging a core's frame rate by its sound (about
/// two seconds at 60 Hz: long enough for a core's start-up bursts to even out).
const RATE_WATCH_RUNS: u32 = 180;
/// Frame rates above this are the ones worth checking (screens show 60).
const RATE_WATCH_FPS: f64 = 90.0;

/// What [`RateWatch::look`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RateVerdict {
    Waiting,
    /// The sound agrees with the frame rate (or the rate is an ordinary one).
    Fine,
    /// Twice as much sound per run as the frame rate says.
    Doubled,
}

/// Compares the sound a core makes per run with the frame rate it reports.
#[derive(Debug, Default)]
struct RateWatch {
    runs: u32,
    frames: u64,
    done: bool,
    /// The core was found to report double: its later reports are halved too.
    doubled: bool,
}

impl RateWatch {
    /// One loop's `runs` and the sound frames they made.
    fn look(&mut self, runs: u32, audio_frames: usize, fps: f64, rate: f64) -> RateVerdict {
        if self.done || fps < RATE_WATCH_FPS || !rate.is_finite() || rate <= 0.0 {
            return RateVerdict::Fine;
        }
        self.runs += runs;
        self.frames += audio_frames as u64;
        if self.runs < RATE_WATCH_RUNS {
            return RateVerdict::Waiting;
        }
        self.done = true;
        let expected = rate / fps * f64::from(self.runs);
        #[allow(clippy::cast_precision_loss)] // a few thousand frames
        let ratio = self.frames as f64 / expected;
        if (1.8..=2.2).contains(&ratio) {
            self.doubled = true;
            RateVerdict::Doubled
        } else {
            RateVerdict::Fine
        }
    }
}

fn frame_time(fps: f64) -> Duration {
    let fps = if fps.is_finite() && fps >= 1.0 { fps } else { 60.0 };
    Duration::from_secs_f64(1.0 / fps)
}

/// The window title: the game and how the session is going.
fn title(game: &str, status: &Status) -> String {
    let with_game = |key| tf(key, &[("game", game)]);
    match status {
        Status::Solo => with_game(Key::TitleSolo),
        Status::Connecting => with_game(Key::TitleConnecting),
        Status::Lobby { players, max, .. } => tf(
            Key::TitleLobby,
            &[("game", game), ("n", &format!("{players}/{max}"))],
        ),
        Status::Waiting => with_game(Key::TitleWaiting),
        Status::Playing { ping_ms: Some(ms) } | Status::Watching { ping_ms: Some(ms) } => {
            tf(Key::TitlePlayingPing, &[("game", game), ("ms", &ms.to_string())])
        }
        Status::Playing { ping_ms: None } | Status::Watching { ping_ms: None } => {
            with_game(Key::TitlePlaying)
        }
        Status::Sharing { viewers: 1 } => with_game(Key::TitleSharingOne),
        Status::Sharing { viewers } => tf(
            Key::TitleSharingMany,
            &[("game", game), ("n", &viewers.to_string())],
        ),
        Status::Unstable => with_game(Key::TitleUnstable),
        Status::Paused { waiting, .. } => tf(
            Key::TitlePaused,
            &[("game", game), ("names", &waiting.join(", "))],
        ),
        Status::Reconnecting { .. } => with_game(Key::TitleReconnecting),
        Status::Resuming => with_game(Key::TitleResuming),
        Status::Stalled { name, .. } => tf(Key::TitleStalled, &[("game", game), ("name", name)]),
        Status::Left => with_game(Key::TitleLeft),
        Status::Closed => with_game(Key::TitleClosed),
        Status::HostLeft => with_game(Key::TitleHostLeft),
        Status::Dropped => with_game(Key::TitleDropped),
        Status::Desynced => with_game(Key::TitleDesynced),
    }
}

/// A scripted change of quality (see [`quality_script`]).
#[derive(Debug, Clone, Copy)]
enum Step {
    Watch(Preference),
    Host(Quality),
    /// Opens the menu on the quality entry (for screenshots).
    Menu,
}

/// Test knob `OVERLAN_PLAY_TEST_QUALITY=<seconds>:<auto|max|saver|host-auto|host-high|host-medium|host-low>,…`:
/// the viewer's (or the host's) quality changes as if chosen from the menu at
/// those seconds.
fn quality_script() -> Vec<(Duration, Step)> {
    let Ok(text) = std::env::var("OVERLAN_PLAY_TEST_QUALITY") else {
        return Vec::new();
    };
    let mut script: Vec<(Duration, Step)> = text
        .split(',')
        .filter_map(|step| {
            let (seconds, name) = step.split_once(':')?;
            let step = match name.trim() {
                "auto" => Step::Watch(Preference::Auto),
                "max" => Step::Watch(Preference::Max),
                "saver" => Step::Watch(Preference::Saver),
                "host-auto" => Step::Host(Quality::Auto),
                "host-high" => Step::Host(Quality::High),
                "host-medium" => Step::Host(Quality::Medium),
                "host-low" => Step::Host(Quality::Low),
                "menu" => Step::Menu,
                _ => return None,
            };
            Some((Duration::from_secs_f64(seconds.trim().parse().ok()?), step))
        })
        .collect();
    script.sort_by_key(|(at, _)| *at);
    script
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_viewers_window_is_large_and_loses_only_empty_sides() {
        assert_eq!(viewer_window(Some((2560.0, 1440.0))), (2048.0, 1152.0));
        // Never wider or taller than its share of an odd screen.
        let (width, height) = viewer_window(Some((1080.0, 1920.0)));
        assert!((width - 864.0).abs() < 0.01 && (height - 486.0).abs() < 0.01);
        assert_eq!(viewer_window(None), (1280.0, 720.0));
        assert_eq!(viewer_window(Some((0.0, 0.0))), (1280.0, 720.0));

        // A 4:3 game takes its sides off, a 16:9 one stays as it is, and a
        // wider one does not make the window grow.
        assert_eq!(fitted_width((2048, 1152), 4.0 / 3.0), Some(1536));
        assert_eq!(fitted_width((2048, 1152), 16.0 / 9.0), None);
        assert_eq!(fitted_width((2048, 1152), 1920.0 / 1022.0), None);
        assert_eq!(fitted_width((2048, 1152), 0.0), None);
        assert_eq!(fitted_width((2048, 1152), f32::NAN), None);
    }

    #[test]
    fn a_core_that_mixes_a_frames_sound_per_double_rate_run_is_caught() {
        // Dolphin: 119.88 reported, 800 frames of 48 kHz sound a run.
        let mut watch = RateWatch::default();
        let mut verdict = RateVerdict::Waiting;
        for _ in 0..RATE_WATCH_RUNS {
            verdict = watch.look(1, 800, 119.88, 48_000.0);
        }
        assert_eq!(verdict, RateVerdict::Doubled);
        assert!(watch.doubled);
    }

    #[test]
    fn honest_cores_and_ordinary_rates_are_left_alone() {
        // A real 120 Hz core makes 400 frames a run.
        let mut watch = RateWatch::default();
        let mut verdict = RateVerdict::Waiting;
        for _ in 0..RATE_WATCH_RUNS {
            verdict = watch.look(1, 400, 119.88, 48_000.0);
        }
        assert_eq!(verdict, RateVerdict::Fine);
        // 60 Hz is never looked at, even with odd sound.
        let mut watch = RateWatch::default();
        for _ in 0..1000 {
            assert_eq!(watch.look(1, 1600, 59.94, 48_000.0), RateVerdict::Fine);
        }
        // Frames that run in a burst and then not at all average out.
        let mut watch = RateWatch::default();
        for _ in 0..RATE_WATCH_RUNS / 2 {
            verdict = watch.look(2, 800, 119.88, 48_000.0);
        }
        assert_eq!(verdict, RateVerdict::Fine);
    }

    /// What the game gets of `buttons` in a frame that began with the menu
    /// `open`, and the commands of that frame.
    fn frame(menu: &mut PadMenu, buttons: u16, open: bool) -> (u16, Vec<Nav>) {
        let commands = menu.commands(buttons, false, open);
        let pad = Pad {
            buttons,
            ..Pad::default()
        };
        (menu.for_game(pad).buttons, commands)
    }

    #[test]
    fn a_button_that_closed_the_menu_reaches_the_game_only_when_pressed_again() {
        const RIGHT: u16 = 1 << button::RIGHT;
        for (id, nav) in [
            (button::START, Nav::Accept),
            (button::B, Nav::Accept),
            (button::A, Nav::Back),
        ] {
            let (mut menu, press) = (PadMenu::default(), 1 << id);
            frame(&mut menu, 0, true);
            // The press closes the menu within its own frame.
            assert_eq!(frame(&mut menu, press, true), (0, vec![nav]));
            assert_eq!(frame(&mut menu, press, false).0, 0, "still held");
            assert_eq!(
                frame(&mut menu, press | RIGHT, false).0,
                RIGHT,
                "the others work at once"
            );
            assert_eq!(frame(&mut menu, 0, false).0, 0);
            assert_eq!(frame(&mut menu, press, false).0, press, "a new press");
        }
    }

    #[test]
    fn select_and_start_stay_with_the_menu_until_each_is_let_go() {
        const SELECT: u16 = 1 << button::SELECT;
        const START: u16 = 1 << button::START;
        let mut menu = PadMenu::default();
        // Select alone is the game's; with Start it opens the menu.
        assert_eq!(frame(&mut menu, SELECT, false), (SELECT, vec![]));
        assert_eq!(frame(&mut menu, SELECT | START, false).1, [Nav::Toggle]);
        frame(&mut menu, SELECT, true);
        // Start again, Select never let go: it closes.
        assert_eq!(frame(&mut menu, SELECT | START, true), (0, vec![Nav::Toggle]));
        assert_eq!(frame(&mut menu, SELECT | START, false).0, 0);
        assert_eq!(frame(&mut menu, SELECT, false).0, 0);
        assert_eq!(frame(&mut menu, 0, false).0, 0);
        assert_eq!(frame(&mut menu, START, false).0, START);
    }

    #[test]
    fn what_the_game_held_before_the_menu_goes_on_after_it() {
        // The accelerator, held while the menu opens and closes by Guide.
        const GAS: u16 = 1 << button::R2;
        let mut menu = PadMenu::default();
        assert_eq!(frame(&mut menu, GAS, false).0, GAS);
        frame(&mut menu, GAS, true);
        assert_eq!(frame(&mut menu, GAS, false).0, GAS);
    }

    #[test]
    fn only_a_clear_drop_counts_as_slow() {
        assert!(!is_slow(59.0, 60.0));
        assert!(!is_slow(46.0, 60.0));
        assert!(is_slow(44.0, 60.0));
        assert!(is_slow(3.5, 60.0));
    }

    #[test]
    fn the_title_says_what_is_happening() {
        assert_eq!(title("Mario", &Status::Solo), "Mario · Overlan Play");
        assert_eq!(
            title(
                "Mario",
                &Status::Lobby {
                    players: 2,
                    max: 4,
                    hosting: true
                }
            ),
            "Sala de espera (2/4) · Mario"
        );
        assert_eq!(
            title("Mario", &Status::Playing { ping_ms: Some(46) }),
            "Mario · Jugando juntos · 46 ms"
        );
    }

    #[test]
    fn a_broken_frame_rate_falls_back_to_sixty() {
        assert_eq!(frame_time(0.0), Duration::from_secs_f64(1.0 / 60.0));
        assert_eq!(frame_time(f64::NAN), Duration::from_secs_f64(1.0 / 60.0));
    }
}
