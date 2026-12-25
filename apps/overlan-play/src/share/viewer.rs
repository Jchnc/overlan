//! The watching side: shows the host's picture, plays its sound and sends
//! this player's buttons. No emulator runs here.
//!
//! A thread of its own receives, repairs and decodes the pictures as they
//! arrive and wakes the window ([`ShareViewer::set_waker`]), so a picture is
//! shown as soon as it is ready rather than at the next frame of the
//! viewer's own clock. The frame loop only sends the buttons and picks up
//! what the thread produced.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use overlan_lobby::{FrameRate, Heard, Listener, Member, NO_PORT, Notice};

use super::adpcm;
use super::decoder::{Surface, ViewerDecoder};
use super::encoder::Codec;
use super::exact;
use super::opus;
use super::preference::{Preference, State};
use super::profile::Why;
use super::repair::{Counts, Repair};
use super::slow::Pace;
use super::stats::{self, Spread, Timing};
use super::stream::Which;
use super::wire::{self, Binding, Coding, Packet};
use crate::i18n::{Key, t, tf, tn};
use crate::libretro::host::{self, Frame};
use crate::libretro::{GameGeometry, SystemAvInfo, SystemTiming};
use crate::nerd::{Insight, Kind, Peer, Watching};
use crate::pad::Pad;
use crate::session::netsim::Udp;
use crate::session::speed::{Rates, SpeedView};
use crate::session::{News, PlayerView, RECONNECT_FOR, Reconnect, Rejoiner, Signal, Status};

/// A viewer that lost the game tries to take its seat again this often.
const TRY_AGAIN_EVERY: Duration = Duration::from_millis(500);
/// Announce ourselves this often (keeps the host's seat and NAT mapping).
const HELLO_EVERY: Duration = Duration::from_secs(1);
/// Ask for a key frame at most this often.
/// Hosts drop a request that comes within 300 ms of the last key frame: a
/// little over that, or every second request goes unanswered.
const KEY_REQUEST_EVERY: Duration = Duration::from_millis(350);
/// Repeat an offer this often while the host has not confirmed the seat.
const OFFER_RETRY: Duration = Duration::from_millis(100);
/// Nothing heard for this long, or no picture while one is waited for: the
/// connection is shaky.
const QUIET_UNSTABLE: Duration = Duration::from_secs(2);
/// No packet at all for this long: the host is gone.
const QUIET_GONE: Duration = Duration::from_secs(10);
/// How often the viewer measures its ping.
const PING_EVERY: Duration = Duration::from_secs(1);
/// How often the viewer tells the host how the pictures arrive.
const REPORT_EVERY: Duration = Duration::from_millis(500);
/// The receiving thread checks for repairs to ask for at least this often.
const RECEIVE_WAIT: Duration = Duration::from_millis(4);
/// Ping assumed before it is measured.
const DEFAULT_PING_MS: u32 = 100;
/// Datagrams read in one go before decoding: more than the socket holds.
const READ_AHEAD: usize = 2048;
/// More complete pictures than this waiting for the decoder, for this long:
/// it does not keep up. A burst after a hiccup or a late repair is as many,
/// but a decoder that keeps up is soon through it.
const BEHIND: usize = 15;
const BEHIND_FOR: Duration = Duration::from_secs(1);
/// Pictures are skipped to catch up at most this often.
const CATCH_UP_EVERY: Duration = Duration::from_secs(5);
/// A long-term reference mark is sent this many times, this far apart: it
/// is the only way the host learns the viewer holds it, and it travels over
/// UDP.
const MARK_COPIES: u8 = 3;
const MARK_GAP: Duration = Duration::from_millis(80);
/// Whether the PC keeps up is told as many times when it changes, and again
/// this often while it does not.
const SLOW_EVERY: Duration = Duration::from_secs(1);
/// Two HEVC pictures this close that fail for no lost picture: the decoder
/// does not do.
const HEVC_ERRORS_WITHIN: Duration = Duration::from_secs(5);
/// HEVC pictures that take longer than this on average, over this many, are
/// no gain.
const HEVC_SLOW: Duration = Duration::from_millis(10);
const HEVC_PICTURES: u32 = 60;
/// HEVC still comes after it was taken back: the host is told again this often.
const HELLO_AGAIN: Duration = Duration::from_millis(100);
/// Pictures queuing up this much (ms) on the way are late for no fault of
/// this PC.
const LATE_MS: u16 = 40;
/// After decoding for this long the packets waiting say how long this PC
/// took, not the way.
const OWN_DELAY: Duration = Duration::from_millis(8);
/// A request to go on from a long-term reference is asked for this many
/// times before a key frame is asked for instead.
const RECOVER_TRIES: u32 = 1;

/// The choice of quality is sent again this often until the host holds it.
/// How often the way the Wii remote is held is asked of the host again.
const REMOTE_EVERY: Duration = Duration::from_millis(250);
const PREFER_EVERY: (Duration, Duration) = (Duration::from_millis(80), Duration::from_millis(300));
/// Pictures a second and bit rate are measured over this long.
const MEASURE_EVERY: Duration = Duration::from_secs(1);

/// Sound rates a host can mean. Resampling from a far lower one makes
/// thousands of samples out of each.
const SOUND_RATES: std::ops::RangeInclusive<u32> = 8_000..=192_000;

/// Wakes the window when a picture is ready.
pub(crate) type Waker = Box<dyn Fn() + Send>;

/// A decoded picture waiting to be shown.
#[derive(Debug, Default)]
struct Picture {
    frame: Frame,
    /// The picture itself, when the graphics card holds it (`frame` has
    /// only the size then).
    surface: Option<Surface>,
    aspect_milli: u16,
    /// When the host made it ([`wire::wall_ms`]).
    stamp: u32,
}

/// What the receiving thread hands to the frame loop.
#[derive(Default)]
struct Inbox {
    client: u64,
    challenge: Option<u64>,
    /// The host accepted this seat and its bound controls.
    confirmed: bool,
    picture: Option<Picture>,
    /// A picture's pixels given back, to decode the next one into.
    spare: Vec<u32>,
    sound: Vec<i16>,
    /// The host's sound rate, once heard.
    rate: u32,
    last_packet: Option<Instant>,
    last_picture: Option<Instant>,
    /// Nothing can be shown until the host sends a picture to start from.
    waiting: bool,
    ping_ms: Option<u32>,
    waker: Option<Waker>,
    /// Pictures decoded but replaced by a newer one before being shown.
    skipped: u32,
    /// Counters since the start, for the advanced panel.
    totals: Watching,
    /// The quickest a picture arrived lately (see `Delays`).
    quickest_ms: Option<i32>,
    quality: QualityView,
    /// The choice this viewer wants the host to hold, and its number.
    want: (Preference, u8),
    /// How its Wii remote is held.
    remote: Remote,
    /// What this viewer announces it can do (see [`wire::CAP_OPUS`]); `None`
    /// until the decoders are up, which decides about HEVC.
    caps: Option<u8>,
    /// Notices about the quality, for the window to show.
    notes: Vec<String>,
}

/// How a viewer holds its Wii remote: its own choice until the host says it
/// holds it, then what the host says (it may change it for the viewer).
#[derive(Debug, Clone, Copy, Default)]
struct Remote {
    /// A style byte (see [`Packet::Remote`]) and the number of the choice.
    style: u8,
    seq: u8,
    /// The host has not confirmed `style` yet.
    pending: bool,
    /// The host plays Wii remotes and takes a choice.
    offered: bool,
}

impl Remote {
    /// The host's word: it answers this viewer's choice (`seq` is the one
    /// asked), or it changed the style itself.
    fn hear(&mut self, style: u8, seq: u8) {
        if !self.pending || seq == self.seq {
            *self = Self {
                style,
                seq,
                pending: false,
                ..*self
            };
        }
    }
}

/// What this viewer knows about the picture quality it gets.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct QualityView {
    /// The choice this viewer made.
    pub(crate) pref: Preference,
    /// Whether the host can honour a choice (`None`: it has not been heard yet).
    pub(crate) supported: Option<bool>,
    /// What the host says this viewer gets.
    pub(crate) state: Option<State>,
    /// The host holds the choice this viewer made.
    pub(crate) acked: bool,
    /// The picture on screen, in pixels.
    pub(crate) size: Option<(u16, u16)>,
    /// Pictures a second shown and the video the host sends, in megabits a
    /// second, over the last second or so.
    pub(crate) fps: f64,
    pub(crate) mbps: f64,
}

impl QualityView {
    /// The choice and the stream, in a few words (the advanced panel).
    pub(crate) fn summary(&self) -> String {
        if self.supported == Some(false) {
            return t(Key::QualityHostOldShort).to_owned();
        }
        let stream = match self.state.map(|s| s.stream) {
            Some(Which::Low) => light_stream(self.state.and_then(|s| s.why)),
            Some(Which::Main) => t(Key::StreamMain),
            None => t(Key::StreamWaiting),
        };
        format!("{} \u{b7} {stream}", self.pref.label())
    }
}

/// The lighter stream, and why the host chose it, in a few words.
pub(crate) fn light_stream(why: Option<Why>) -> &'static str {
    t(match why {
        None => Key::StreamLight,
        Some(Why::Link) => Key::StreamLightLink,
        Some(Why::SlowPc) => Key::StreamLightSlowPc,
        Some(Why::NoHevc) => Key::StreamLightNoHevc,
    })
}

/// Watching a shared game.
pub(crate) struct ShareViewer {
    socket: Udp,
    host: SocketAddr,
    inbox: Arc<Mutex<Inbox>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    started: Instant,
    last_hello: Option<Instant>,
    last_offer_retry: Option<Instant>,
    seq: u32,
    /// The buttons sent last.
    sent_buttons: u16,
    joining_buttons: u16,
    /// What this viewer can do whatever its graphics card does.
    caps: u8,
    rate: u32,
    status: Status,
    /// The seat in the host's room: closes when the host stops sharing.
    seat: Option<Listener>,
    /// The seat closed (the host dropped this viewer, or the network did).
    seat_lost: bool,
    /// How to take a seat again after a drop, and the try in progress.
    who: Rejoiner,
    again: Option<Reconnect>,
    /// The shared game ended for good (the host left or never came back).
    host_gone: bool,
    /// When the connection came back last (how long it has been quiet is
    /// counted from the later of this and the last packet).
    back: Instant,
    /// The host's name, this player's and their number.
    names: (String, String, u8),
    /// Everyone in the room, as the host tells upgraded viewers.
    roster: Vec<Member>,
    /// The controller port this viewer plays on (`None`: only watching).
    port: Option<u8>,
    /// Every seat's controller port, as the host last told them.
    ports: Vec<u8>,
    /// Changes of controller since the window last asked.
    changes: Vec<News>,
    /// From the host making a picture to it being handed to the window
    /// (only meaningful when both clocks agree, as in tests on one PC).
    latency: Spread,
    latency_since: Instant,
    /// How many pictures a second this viewer shows, and how many the
    /// stream sends (from the host).
    own_rate: Option<FrameRate>,
    stream: Option<FrameRate>,
    /// The host's speed.
    rates: Rates,
}

impl std::fmt::Debug for ShareViewer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShareViewer")
            .field("host", &self.host)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// The Opus decoder, unless it cannot start or the test knob
/// `OVERLAN_PLAY_SHARE_ADPCM` says this viewer is to behave like v0.14.x.
fn new_opus() -> Option<opus::Receiver> {
    if std::env::var_os("OVERLAN_PLAY_SHARE_ADPCM").is_some() {
        return None;
    }
    match opus::Receiver::new() {
        Ok(receiver) => Some(receiver),
        Err(error) => {
            tracing::warn!(%error, "no Opus sound, asking for the old one");
            None
        }
    }
}

fn lock(inbox: &Mutex<Inbox>) -> MutexGuard<'_, Inbox> {
    inbox.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ShareViewer {
    /// Watches the game shared from `host`, receiving on UDP `port`;
    /// `seat` is the connection of the seat taken in the host's room; `who`
    /// is how to take one again when the connection drops.
    pub(crate) fn start(
        host: SocketAddr,
        port: u16,
        seat: std::net::TcpStream,
        who: Rejoiner,
    ) -> Result<Self> {
        let socket =
            UdpSocket::bind(("0.0.0.0", port)).with_context(|| format!("cannot use UDP port {port}"))?;
        super::roomy(&socket);
        crate::net_priority::mark_inputs(&socket);
        let socket = Udp::new(socket);
        let receiving = socket.try_clone()?;
        receiving.set_read_timeout(Some(RECEIVE_WAIT))?;
        tracing::info!(%host, port, "watching a shared game");
        let inbox = Arc::new(Mutex::new(Inbox {
            client: rand::random(),
            ..Inbox::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let opus = new_opus();
        let caps = wire::CAP_QUALITY
            | wire::CAP_REMOTE
            | (if opus.is_some() { wire::CAP_OPUS } else { 0 })
            | if super::keys_only() {
                0
            } else {
                wire::CAP_RECOVER | wire::CAP_PROFILES
            };
        let worker = {
            let (inbox, stop) = (inbox.clone(), stop.clone());
            let decoder = ViewerDecoder::new()?;
            thread::Builder::new()
                .name("share-viewer".into())
                .spawn(move || Receiver::new(receiving, host, decoder, opus, inbox, caps).run(&stop))?
        };
        Ok(Self {
            socket,
            host,
            inbox,
            stop,
            worker: Some(worker),
            started: Instant::now(),
            last_hello: None,
            last_offer_retry: None,
            seq: 0,
            sent_buttons: 0,
            joining_buttons: 0,
            caps,
            rate: 0,
            status: Status::Connecting,
            seat: Listener::new(seat)
                .map_err(|error| tracing::warn!(%error, "cannot keep the seat"))
                .ok(),
            seat_lost: false,
            who,
            again: None,
            host_gone: false,
            back: Instant::now(),
            names: (String::new(), String::new(), 2),
            roster: Vec::new(),
            port: Some(1),
            ports: Vec::new(),
            changes: Vec::new(),
            latency: Spread::default(),
            latency_since: Instant::now(),
            own_rate: None,
            stream: None,
            rates: Rates::default(),
        })
    }

    /// Who shares the screen and who watches it here (player `number`).
    pub(crate) fn with_players(mut self, host: &str, me: &str, number: u8) -> Self {
        let host = if host.is_empty() {
            t(Key::DefaultHostName)
        } else {
            host
        };
        let me = if me.is_empty() {
            tn(Key::DefaultPlayerName, number)
        } else {
            me.to_owned()
        };
        self.names = (host.to_owned(), me, number);
        self.port = Some(number.saturating_sub(1));
        self
    }

    /// Chooses the picture quality this viewer gets (the host is told until
    /// it confirms).
    pub(crate) fn set_preference(&self, pref: Preference) {
        let mut inbox = lock(&self.inbox);
        if inbox.want.0 != pref {
            inbox.want = (pref, inbox.want.1.wrapping_add(1));
            // Until the host says it holds this one, the last answer is stale.
            inbox.quality.acked = false;
        }
    }

    /// The controller port this viewer plays on (`None`: only watching).
    pub(crate) fn port(&self) -> Option<u8> {
        self.port
    }

    /// How this viewer holds its Wii remote, when the host plays them and
    /// takes the choice: a style byte.
    pub(crate) fn remote(&self) -> Option<u8> {
        let inbox = lock(&self.inbox);
        inbox.remote.offered.then_some(inbox.remote.style)
    }

    /// Holds the Wii remote another way (the host is told until it confirms).
    pub(crate) fn set_remote(&self, style: u8) {
        let mut inbox = lock(&self.inbox);
        let remote = &mut inbox.remote;
        // The first choice is told even when it is the default.
        if remote.style != style || remote.pending || remote.seq == 0 {
            *remote = Remote {
                style,
                seq: remote.seq.wrapping_add(1),
                pending: true,
                ..*remote
            };
        }
    }

    /// What this viewer gets now.
    pub(crate) fn quality(&self) -> QualityView {
        let inbox = lock(&self.inbox);
        QualityView {
            pref: inbox.want.0,
            ..inbox.quality
        }
    }

    /// Notices about the quality since the last call.
    pub(crate) fn take_news(&mut self) -> Vec<News> {
        let mut news = std::mem::take(&mut self.changes);
        news.extend(
            std::mem::take(&mut lock(&self.inbox).notes)
                .into_iter()
                .map(News::Quality),
        );
        news
    }

    /// Wakes the window whenever a new picture is ready.
    pub(crate) fn set_waker(&self, waker: Waker) {
        lock(&self.inbox).waker = Some(waker);
    }

    /// The player number shown for the seat `player`: the controller it plays
    /// on (0: only watching).
    fn number_of(&self, player: u8) -> usize {
        let port = if player == self.names.2 {
            self.port
        } else {
            match self.ports.get(usize::from(player).saturating_sub(1)) {
                Some(&port) => (port != NO_PORT).then_some(port),
                None => Some(player.saturating_sub(1)),
            }
        };
        port.map_or(0, |port| usize::from(port) + 1)
    }

    /// The roster by seat: each member, the name to show and whether it is
    /// this player.
    fn everyone(&self) -> impl Iterator<Item = (&Member, &str, bool)> {
        let (host, me, number) = &self.names;
        self.roster.iter().map(move |member| {
            let mine = member.player == *number;
            let name = if member.player == 1 {
                host
            } else if mine {
                me
            } else {
                &member.name
            };
            (member, name.as_str(), mine)
        })
    }

    /// Everyone in the room: the host, this player and every other friend.
    pub(crate) fn players(&self) -> Vec<PlayerView> {
        let (host, me, _) = &self.names;
        let ping_ms = lock(&self.inbox).ping_ms;
        let number = self.port.map_or(0, |port| usize::from(port) + 1);
        let host_signal = if self.host_gone {
            Signal::Left
        } else if self.status == Status::Unstable || self.again.is_some() {
            Signal::Unstable
        } else {
            Signal::Good { ping_ms }
        };
        if !self.roster.is_empty() {
            return self
                .everyone()
                .map(|(member, name, mine)| PlayerView {
                    number: self.number_of(member.player),
                    name: name.to_owned(),
                    me: mine,
                    signal: if mine {
                        Signal::Me
                    } else if member.player == 1 {
                        host_signal
                    } else {
                        Signal::Good { ping_ms: None }
                    },
                })
                .collect();
        }
        vec![
            PlayerView {
                number: 1,
                name: host.clone(),
                me: false,
                signal: host_signal,
            },
            PlayerView {
                number,
                name: me.clone(),
                me: true,
                signal: Signal::Me,
            },
        ]
    }

    /// The timing a viewer starts with (the host's sound rate arrives with
    /// its first sound).
    pub(crate) fn initial_av() -> SystemAvInfo {
        SystemAvInfo {
            geometry: GameGeometry {
                base_width: 256,
                base_height: 224,
                max_width: 1920,
                max_height: 1080,
                aspect_ratio: 4.0 / 3.0,
            },
            timing: SystemTiming {
                fps: 60.0,
                sample_rate: 48_000.0,
            },
        }
    }

    /// A look at the controls between two frames: a button pressed or let go
    /// leaves at once, without waiting for the next [`Self::step`]. Sticks do
    /// wait: they tremble, and would send a packet every time.
    pub(crate) fn press(&mut self, local: Pad) {
        if local.buttons != self.sent_buttons {
            self.send_controls(local, Instant::now());
        }
    }

    fn send_controls(&mut self, mut local: Pad, now: Instant) {
        self.sent_buttons = local.buttons;
        self.seq = self.seq.wrapping_add(1);
        let (client, binding, unconfirmed) = {
            let inbox = lock(&self.inbox);
            let binding = inbox
                .challenge
                .map_or(Binding::Offer(inbox.client), |seat| Binding::Bound {
                    client: inbox.client,
                    seat,
                });
            (
                inbox.client,
                binding,
                inbox.challenge.is_some() && !inbox.confirmed,
            )
        };
        // An upgraded host ignores offers until the seat is verified.
        // Carry a tap across the initial round trip without replaying old
        // input after a long outage or stretching input to legacy hosts.
        if now.duration_since(self.started) < HELLO_EVERY {
            if matches!(binding, Binding::Offer(_)) {
                self.joining_buttons |= local.buttons;
            } else {
                local.buttons |= std::mem::take(&mut self.joining_buttons);
            }
        }
        self.send(&Packet::Input {
            binding,
            seq: self.seq,
            pad: local,
            stamp: wire::wall_ms(),
        });
        // A lost confirmation or a reordered challenge recovers within a
        // bounded retry interval; bound controls stay usable meanwhile.
        if unconfirmed
            && self
                .last_offer_retry
                .is_none_or(|t| now.duration_since(t) >= OFFER_RETRY)
        {
            self.last_offer_retry = Some(now);
            self.send(&Packet::Input {
                binding: Binding::Offer(client),
                seq: self.seq,
                pad: local,
                stamp: wire::wall_ms(),
            });
        } else if !unconfirmed {
            self.last_offer_retry = None;
        }
    }

    /// Sends this player's buttons and picks up what arrived.
    pub(crate) fn step(&mut self, local: Pad) {
        let now = Instant::now();
        self.send_controls(local, now);
        if self
            .last_hello
            .is_none_or(|t| now.duration_since(t) >= HELLO_EVERY)
        {
            // Not before the decoders are up: the host would settle on H.264
            // for everybody, or a lighter stream, for a moment. A graphics
            // driver that hangs is not waited for.
            let known = lock(&self.inbox).caps;
            let late = now.duration_since(self.started) >= HELLO_EVERY;
            if let Some(caps) = known.or(late.then_some(self.caps)) {
                self.last_hello = Some(now);
                self.send(&Packet::Hello { caps });
            }
        }
        self.watch_seat(now);
        self.follow_reconnect(now);
        self.collect();
        let (last_packet, last_picture, waiting, ping_ms) = {
            let inbox = lock(&self.inbox);
            (
                inbox.last_packet,
                inbox.last_picture,
                inbox.waiting,
                inbox.ping_ms,
            )
        };
        let quiet = now.duration_since(last_packet.unwrap_or(self.started).max(self.back));
        if !self.host_gone && self.again.is_none() && (self.seat_lost || quiet >= QUIET_GONE) {
            tracing::warn!(
                quiet_ms = quiet.as_millis(),
                seat_lost = self.seat_lost,
                "the shared game is out of reach: coming back"
            );
            self.again = Some(Reconnect::start(self.who.clone(), TRY_AGAIN_EVERY));
        }
        self.status = if self.host_gone {
            Status::HostLeft
        } else if let Some(again) = &self.again {
            Status::Reconnecting {
                secs: u32::try_from(again.waited().as_secs()).unwrap_or(u32::MAX),
            }
        // A screen that stands still sends no pictures, on a good link too.
        } else if last_picture.is_some_and(|t| now.duration_since(t) >= QUIET_UNSTABLE)
            && (waiting || last_packet.is_none_or(|t| now.duration_since(t) >= QUIET_UNSTABLE))
        {
            Status::Unstable
        } else if last_picture.is_some() {
            Status::Watching { ping_ms }
        } else {
            self.status.clone()
        };
        if stats::due(self.latency_since, now) {
            let skipped = std::mem::take(&mut lock(&self.inbox).skipped);
            tracing::info!(latency_ms = self.latency.show(), skipped, "share viewer display");
            self.latency = Spread::default();
            self.latency_since = now;
        }
    }

    /// Moves a decoded picture (and the sound) to the window; `true` when
    /// there is a new picture to draw.
    pub(crate) fn collect(&mut self) -> bool {
        let (picture, sound, rate) = {
            let mut inbox = lock(&self.inbox);
            (inbox.picture.take(), std::mem::take(&mut inbox.sound), inbox.rate)
        };
        if rate != self.rate && SOUND_RATES.contains(&rate) {
            tracing::info!(rate, "sound from the host");
            self.rate = rate;
            let mut info = Self::initial_av();
            info.timing.sample_rate = f64::from(rate);
            host::with(|h| h.av_info = Some(info));
        }
        if !sound.is_empty() {
            host::with(|h| h.audio.extend_from_slice(&sound));
        }
        let Some(mut picture) = picture else {
            return false;
        };
        #[allow(clippy::cast_possible_wrap)] // a small difference, either sign
        let latency = wire::wall_ms().wrapping_sub(picture.stamp) as i32;
        self.latency.add(f64::from(latency));
        host::with(|h| {
            std::mem::swap(&mut h.frame, &mut picture.frame);
            h.surface = picture.surface.take();
            h.frame_ready = true;
            let (width, height) = (h.frame.width, h.frame.height);
            h.geometry = Some(GameGeometry {
                base_width: width,
                base_height: height,
                max_width: width,
                max_height: height,
                aspect_ratio: f32::from(picture.aspect_milli) / 1000.0,
            });
        });
        // The old picture's pixels go back for the next one.
        lock(&self.inbox).spare = std::mem::take(&mut picture.frame.pixels);
        true
    }

    /// Follows the seat: the host leaving, and how fast everyone goes.
    fn watch_seat(&mut self, now: Instant) {
        let Some(seat) = &self.seat else { return };
        let me = self.names.2;
        let mut moved = None;
        while let Some(heard) = seat.next() {
            match heard {
                Heard::Notice(Notice::End) => {
                    tracing::info!("the host stopped sharing");
                    self.seat = None;
                    self.host_gone = true;
                    return;
                }
                // The host drops a viewer it lost sight of, and a network that
                // drops closes the seat as well: not the end of the game.
                Heard::Gone => {
                    tracing::info!("the seat closed");
                    self.seat = None;
                    self.seat_lost = true;
                    return;
                }
                Heard::Rates(rates) => {
                    // This viewer's own line says what the stream sends.
                    if let Some(stream) = rates.iter().find(|r| r.player == me) {
                        self.stream = Some(*stream);
                    }
                    self.rates.hear(&rates, me, now);
                }
                Heard::Notice(Notice::Roster { mut players, .. }) => {
                    players.sort_by_key(|member| member.player);
                    self.roster = players;
                }
                Heard::Notice(Notice::Seats { ports, .. }) => moved = Some(ports),
                Heard::Notice(_) => {}
            }
        }
        if let Some(ports) = moved {
            self.hear_ports(&ports);
        }
    }

    /// Takes the seat the host gave back after a drop, or gives up when the
    /// host is not there any more.
    fn follow_reconnect(&mut self, now: Instant) {
        let Some(again) = &self.again else { return };
        if again.room_closed() || again.waited() > RECONNECT_FOR {
            tracing::info!("the host is gone for good");
            self.host_gone = true;
            self.again = None;
            return;
        }
        let Some((seat, stream)) = again.seat() else {
            return;
        };
        let listener = match Listener::new(stream) {
            Ok(listener) => listener,
            Err(error) => {
                tracing::warn!(%error, "cannot keep the new seat");
                return;
            }
        };
        tracing::info!(
            player = seat.player,
            after_ms = again.waited().as_millis(),
            "back in the shared game"
        );
        if seat.player != self.names.2 {
            self.names.2 = seat.player;
            self.port = Some(seat.player.saturating_sub(1));
            // Both name the old seat; the host tells them again.
            self.roster.clear();
            self.ports.clear();
        }
        self.seat = Some(listener);
        self.seat_lost = false;
        self.again = None;
        self.back = now;
        // The host may have made a new place for this viewer: it learns how
        // the Wii remote is held again.
        lock(&self.inbox).remote.pending = true;
        // Say we are here and ask for a picture without waiting for the
        // next hello.
        self.last_hello = None;
        self.send(&Packet::KeyRequest);
    }

    /// The host moved controllers: where this viewer plays now.
    fn hear_ports(&mut self, ports: &[u8]) {
        self.ports = ports.to_vec();
        let at = usize::from(self.names.2).saturating_sub(1);
        let port = ports.get(at).copied().map(|p| (p != NO_PORT).then_some(p));
        if let Some(port) = port
            && port != self.port
        {
            self.port = port;
            self.changes.push(News::Seat {
                name: self.names.1.clone(),
                me: true,
                port,
            });
        }
    }

    /// Tells the host how many pictures a second this viewer shows.
    pub(crate) fn report_speed(&mut self, fps: Option<f64>) {
        self.own_rate = fps.map(|fps| FrameRate::new(self.names.2, fps, 0.0));
        if let Some(seat) = &self.seat {
            seat.report(self.own_rate.into_iter().collect());
        }
    }

    /// Everyone's speed: the host's, other viewers' and this viewer's
    /// pictures a second next to what the stream sends.
    pub(crate) fn speeds(&self) -> Vec<SpeedView> {
        let (host, me, _) = &self.names;
        let now = Instant::now();
        if !self.roster.is_empty() {
            return self
                .everyone()
                .map(|(member, name, mine)| {
                    let number = self.number_of(member.player);
                    if mine {
                        return SpeedView::new(
                            number,
                            name,
                            true,
                            self.own_rate.map(|r| r.fps()),
                            self.stream.and_then(|r| r.nominal()),
                        );
                    }
                    SpeedView::heard(number, name, self.rates.get(member.player, now), None)
                })
                .collect();
        }
        let host_rate = self.rates.get(1, now);
        vec![
            SpeedView::heard(1, host, host_rate, None),
            SpeedView::new(
                self.port.map_or(0, |port| usize::from(port) + 1),
                me,
                true,
                self.own_rate.map(|r| r.fps()),
                self.stream.and_then(|r| r.nominal()),
            ),
        ]
    }

    fn send(&self, packet: &Packet<'_>) {
        let _ = self.socket.send_to(&packet.encode(), self.host);
    }

    pub(crate) fn status(&self) -> Status {
        self.status.clone()
    }

    /// What the advanced panel shows about the shared screen being watched.
    pub(crate) fn insight(&self) -> Insight {
        let (host, _, _) = &self.names;
        let quality = self.quality();
        let (ping_ms, quickest_ms, mut watching) = {
            let inbox = lock(&self.inbox);
            (inbox.ping_ms, inbox.quickest_ms, inbox.totals.clone())
        };
        watching.latency_ms = quickest_ms
            .zip(ping_ms)
            .and_then(|(quickest, ping)| self.latency.estimate(quickest, ping));
        watching.quality = Some(quality.summary());
        Insight {
            kind: Kind::ShareView,
            peers: vec![Peer {
                number: 1,
                name: host.clone(),
                ping_ms,
                addr: Some(self.host.ip()),
                ..Peer::default()
            }],
            watching: Some(watching),
            ..Insight::default()
        }
    }
}

impl Drop for ShareViewer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        match lock(&self.inbox).challenge {
            Some(seat) => self.send(&Packet::Leave { seat }),
            None => self.send(&Packet::Bye),
        }
    }
}

/// The receiving thread.
struct Receiver {
    socket: Udp,
    host: SocketAddr,
    decoder: ViewerDecoder,
    repair: Repair,
    inbox: Arc<Mutex<Inbox>>,
    epoch: Instant,
    ping_ms: Option<u32>,
    last_ping: Option<Instant>,
    last_key_request: Option<Instant>,
    /// The decoder failed: a key frame is needed.
    broken: bool,
    /// Whose references are good: the codec of the pictures decoded since the
    /// last key one (`None`: a key picture is needed first; exact pictures
    /// are independent, never references).
    chain: Option<Codec>,
    /// The number of the last picture decoded.
    decoded: u32,
    /// What the host said it can do ([`wire::CAP_RECOVER`]...).
    host_caps: u8,
    /// What this viewer announces it can do.
    caps: u8,
    /// The host was told whether this viewer decodes HEVC.
    introduced: bool,
    /// When HEVC was last refused.
    refused: Option<Instant>,
    hevc: HevcWatch,
    /// Whether this PC keeps up, and the news of it still to be told: its
    /// number, the copies left and when the next one is due.
    pace: Pace,
    pace_told: (u8, u8, Option<Instant>),
    /// How long this PC decoded before it read the packets it reads now.
    busy: Duration,
    /// How late the pictures were in the last report.
    queued_ms: u16,
    /// A request to go on from a long-term reference: when it was last made
    /// and how many times.
    recovering: Option<(Instant, u32)>,
    /// Since when the decoder is behind, and when it last caught up.
    behind: Option<Instant>,
    caught_up: Option<Instant>,
    /// The newest long-term reference mark decoded, still to be sent again.
    mark: Option<(Packet<'static>, u8, Instant)>,
    /// How late pictures arrive (see [`Delays`]).
    delays: Delays,
    sound: Gaps,
    /// Decodes Opus sound (none: this viewer announced it cannot).
    opus: Option<opus::Receiver>,
    audio: AudioFigures,
    last_report: Instant,
    reported: Counts,
    figures: Figures,
    /// The counters the window can read (see `Inbox::totals`) and when
    /// they were last handed over.
    totals: Watching,
    published: Instant,
    /// The number of the choice sent to the host, and when it was last sent.
    prefer_sent: Option<Instant>,
    /// When the way the Wii remote is held was last asked of the host.
    remote_sent: Option<Instant>,
    /// The picture on screen and what the last second showed and received.
    live: Live,
    /// The change of quality being timed (for the log), and the number of the
    /// choice it is about.
    change: Option<Change>,
    change_seq: u8,
    /// When the host was heard again after a long quiet (until the first
    /// picture after it).
    starting_over: Option<Instant>,
}

/// Whether the HEVC decoder does.
#[derive(Debug, Default)]
struct HevcWatch {
    /// The pictures decoded since the last look, and the time they took.
    pictures: u32,
    spent: Duration,
    /// The last failure that no lost picture explains.
    failed: Option<Instant>,
    /// The pictures given up on when the last key one was decoded: with more
    /// of them, a failure may be the network's.
    given_up: u32,
}

/// A change of quality, timed from the moment it was asked for.
#[derive(Debug)]
struct Change {
    asked: Instant,
    pref: Preference,
    acked: Option<Duration>,
    /// When the first key picture came after it.
    key: Option<Duration>,
    /// The longest wait between two pictures since.
    max_gap: Duration,
    last_picture: Option<Instant>,
}

/// A change of quality is judged over this long.
const CHANGE_WINDOW: Duration = Duration::from_millis(1500);

/// What the picture quality figures are made from.
#[derive(Debug)]
struct Live {
    size: Option<(u16, u16)>,
    since: Instant,
    shown: u32,
    video_bytes: u64,
    /// When the last picture was decoded.
    last_picture: Option<Instant>,
    fps: f64,
    mbps: f64,
}

/// What the viewer logs about the sound every [`stats::EVERY`].
#[derive(Debug, Default)]
struct AudioFigures {
    packets: u32,
    bytes: u64,
    /// Sound packets that did not arrive and were not made up.
    lost: u32,
    /// Lost packets whose sound came again in the next one (Opus).
    recovered: u32,
    /// Lost frames Opus made up.
    concealed: u32,
    /// From the host making the sound to it being decoded, in milliseconds
    /// (only meaningful when both clocks agree, as in tests on one PC).
    latency: Spread,
    /// From the host making the sound to it being heard: the above plus the
    /// queue and the device. Against the picture's display latency this is the
    /// sound's offset from the picture (one figure per burst, its first block).
    play: Spread,
    /// The stamp of the last burst counted in `play`.
    last_stamp: Option<u32>,
    /// The loudest sample decoded: tells sound from silence in a muted test.
    peak: u16,
    /// Whether Opus or ADPCM was heard in this window.
    opus_heard: bool,
    adpcm_heard: bool,
}

/// What the viewer logs every [`stats::EVERY`].
#[derive(Debug)]
struct Figures {
    since: Instant,
    shown: u32,
    key_requests: u32,
    nacks: u32,
    /// Requests to go on from a long-term reference, and pictures that did.
    recover_requests: u32,
    recovered: u32,
    bytes: u64,
    decode: Timing,
    /// Time between two pictures decoded, in milliseconds.
    gaps: Spread,
    last_shown: Option<Instant>,
    counts: Counts,
}

impl Figures {
    fn new(now: Instant, counts: Counts, last_shown: Option<Instant>) -> Self {
        Self {
            since: now,
            shown: 0,
            key_requests: 0,
            nacks: 0,
            recover_requests: 0,
            recovered: 0,
            bytes: 0,
            decode: Timing::default(),
            gaps: Spread::default(),
            last_shown,
            counts,
        }
    }
}

/// How late pictures arrive compared with the quickest lately: a growing
/// difference is a queue filling up somewhere on the way.
#[derive(Debug, Default)]
struct Delays {
    /// The quickest delay in each of the last few windows.
    windows: [Option<i32>; 5],
    window_started: Option<Instant>,
    /// Delays since the last report.
    recent: Vec<i32>,
}

impl Delays {
    const WINDOW: Duration = Duration::from_secs(2);

    /// A picture made at host time `stamp` arrived now.
    fn add(&mut self, stamp: u32, now: Instant) {
        #[allow(clippy::cast_possible_wrap)] // a small difference, either sign
        let delay = wire::wall_ms().wrapping_sub(stamp) as i32;
        if self
            .window_started
            .is_none_or(|t| now.duration_since(t) >= Self::WINDOW)
        {
            self.windows.rotate_right(1);
            self.windows[0] = None;
            self.window_started = Some(now);
        }
        self.windows[0] = Some(self.windows[0].map_or(delay, |d| d.min(delay)));
        self.recent.push(delay);
    }

    /// The quickest delay of the last seconds.
    fn quickest(&self) -> Option<i32> {
        self.windows.iter().flatten().min().copied()
    }

    /// How much later than the quickest the pictures arrived since the
    /// last call, in milliseconds.
    fn queued(&mut self) -> u16 {
        let quickest = self.quickest();
        let recent = std::mem::take(&mut self.recent);
        let (Some(quickest), false) = (quickest, recent.is_empty()) else {
            return 0;
        };
        let count = i64::try_from(recent.len()).unwrap_or(i64::MAX);
        let average = recent.iter().map(|&d| i64::from(d)).sum::<i64>() / count;
        u16::try_from((average - i64::from(quickest)).max(0)).unwrap_or(u16::MAX)
    }
}

/// Fills the gaps lost sound packets leave, so the sound keeps its timing
/// (a lost packet would otherwise drain the sound buffer until it runs dry).
#[derive(Debug, Default)]
struct Gaps {
    last: Option<u32>,
    /// The last block, to stand in for one lost right after it.
    previous: Vec<i16>,
}

impl Gaps {
    /// Most packets in a row made up for (a longer gap is a stall: silence
    /// would only add delay).
    const MAX_FILL: u32 = 4;

    /// Sound packet `seq` brought `block`: appends it to `out`, after
    /// standing in for any packets missing before it.
    fn receive(&mut self, seq: u32, block: &[i16], out: &mut Vec<i16>) {
        if let Some(last) = self.last {
            let ahead = seq.wrapping_sub(last);
            if ahead == 0 || ahead > u32::MAX / 2 {
                return; // a copy, or too late: its place was filled
            }
            let missing = ahead - 1;
            if (1..=Self::MAX_FILL).contains(&missing) {
                for gap in 0..missing {
                    // The block before, softer, then silence.
                    let gain = if gap == 0 { 0.5 } else { 0.0 };
                    #[allow(clippy::cast_possible_truncation)] // scaled down
                    out.extend(self.previous.iter().map(|&s| (f32::from(s) * gain) as i16));
                }
            }
        }
        self.last = Some(seq);
        out.extend_from_slice(block);
        self.previous.clear();
        self.previous.extend_from_slice(block);
    }
}

impl Receiver {
    fn new(
        socket: Udp,
        host: SocketAddr,
        decoder: ViewerDecoder,
        opus: Option<opus::Receiver>,
        inbox: Arc<Mutex<Inbox>>,
        caps: u8,
    ) -> Self {
        let now = Instant::now();
        Self {
            socket,
            host,
            decoder,
            repair: Repair::default(),
            inbox,
            epoch: now,
            ping_ms: None,
            last_ping: None,
            last_key_request: None,
            broken: false,
            chain: None,
            decoded: 0,
            host_caps: 0,
            caps,
            introduced: false,
            refused: None,
            hevc: HevcWatch::default(),
            pace: Pace::default(),
            pace_told: (0, 0, None),
            busy: Duration::ZERO,
            queued_ms: 0,
            recovering: None,
            behind: None,
            caught_up: None,
            mark: None,
            delays: Delays::default(),
            sound: Gaps::default(),
            opus,
            audio: AudioFigures::default(),
            last_report: now,
            reported: Counts::default(),
            figures: Figures::new(now, Counts::default(), None),
            totals: Watching::default(),
            published: now,
            prefer_sent: None,
            remote_sent: None,
            change: None,
            change_seq: 0,
            starting_over: None,
            live: Live {
                size: None,
                since: now,
                shown: 0,
                video_bytes: 0,
                last_picture: None,
                fps: 0.0,
                mbps: 0.0,
            },
        }
    }

    fn run(mut self, stop: &AtomicBool) {
        // The card's decoders are started on the thread that uses them.
        self.decoder.start();
        let mut buffer = [0u8; 2048];
        while !stop.load(Ordering::Relaxed) {
            let begun = Instant::now();
            let received = self.socket.recv_from(&mut buffer);
            if begun.elapsed() >= Duration::from_millis(1) {
                self.busy = Duration::ZERO; // it waited for this one
            }
            match received {
                Ok((len, from)) if from.ip() == self.host.ip() => {
                    self.handle(&buffer[..len]);
                    self.read_ahead(&mut buffer);
                    let now = Instant::now();
                    self.catch_up(now);
                    self.decode_ready(now);
                    self.busy = now.elapsed();
                }
                // Timeouts, strangers, and ports reported closed (Windows
                // reports them here): keep going.
                Ok(_) | Err(_) => {}
            }
            self.housekeeping(Instant::now());
        }
    }

    /// Reads everything that came while the last pictures were decoded, so a
    /// decoder that does not keep up shows here and not as an ever longer
    /// queue in the socket.
    fn read_ahead(&mut self, buffer: &mut [u8]) {
        // The window's thread sends on the same socket: its packets are small
        // and the send buffer is roomy, so not waiting does not hurt them.
        if self.socket.set_nonblocking(true).is_err() {
            return;
        }
        for _ in 0..READ_AHEAD {
            match self.socket.recv_from(buffer) {
                Ok((len, from)) if from.ip() == self.host.ip() => self.handle(&buffer[..len]),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        if let Err(error) = self.socket.set_nonblocking(false) {
            tracing::warn!(%error, "cannot wait for packets");
        }
    }

    /// Skips the pictures that wait when the decoder stays behind.
    fn catch_up(&mut self, now: Instant) {
        let ready = self.repair.ready();
        if ready <= BEHIND {
            self.behind = None;
            return;
        }
        let since = *self.behind.get_or_insert(now);
        if now.duration_since(since) < BEHIND_FOR
            || self
                .caught_up
                .is_some_and(|t| now.duration_since(t) < CATCH_UP_EVERY)
        {
            return;
        }
        tracing::info!(ready, "pictures come faster than they are decoded: skipping");
        self.behind = None;
        self.caught_up = Some(now);
        if !self.decoder.comparing() && self.pace.behind(self.queued_ms < LATE_MS) {
            self.pace_changed(now);
        }
        let requests = self.repair.skip();
        if let Some(newest) = requests.recover {
            self.ask_to_recover(newest, now);
        }
        if requests.key {
            self.request_key(now);
        }
    }

    /// Takes in one packet of the host (pictures wait for
    /// [`Self::decode_ready`]).
    fn handle(&mut self, datagram: &[u8]) {
        let now = Instant::now();
        self.figures.bytes += datagram.len() as u64;
        self.totals.bytes += datagram.len() as u64;
        let before = lock(&self.inbox).last_packet.replace(now);
        if let Some(quiet) = before
            .map(|t| now.duration_since(t))
            .filter(|q| *q >= QUIET_UNSTABLE)
        {
            self.start_over(quiet, now);
        }
        match Packet::decode(datagram) {
            Some(Packet::Challenge { client, seat }) => {
                let mut inbox = lock(&self.inbox);
                if client == inbox.client && inbox.challenge != Some(seat) {
                    inbox.challenge = Some(seat);
                    inbox.confirmed = false;
                }
            }
            Some(Packet::Confirmed { client, seat }) => {
                let mut inbox = lock(&self.inbox);
                if client == inbox.client && inbox.challenge == Some(seat) {
                    inbox.confirmed = true;
                }
            }
            Some(Packet::Video { fragment, data }) => {
                if fragment.exact() && lock(&self.inbox).challenge.is_none() {
                    return;
                }
                if matches!(fragment.coding, Coding::Hevc { .. }) && self.caps & wire::CAP_HEVC == 0 {
                    // The host has not heard. Pictures go on meanwhile if
                    // there is still a decoder for them.
                    if self.introduced {
                        self.refuse_hevc(now);
                    }
                    if !self.decoder.takes_hevc() {
                        return;
                    }
                }
                self.live.video_bytes += datagram.len() as u64;
                if fragment.index == 0 && !fragment.resent && self.busy < OWN_DELAY {
                    // A frame's first piece: how long the way takes now.
                    self.delays.add(fragment.stamp, now);
                }
                self.repair.push(&fragment, data, now);
            }
            Some(Packet::Audio { seq, rate, data }) => {
                let mut block = Vec::new();
                if !SOUND_RATES.contains(&rate) || !adpcm::decode(data, &mut block) {
                    tracing::debug!("sound block lost");
                    return;
                }
                self.audio.packets += 1;
                self.audio.bytes += datagram.len() as u64;
                self.audio.adpcm_heard = true;
                let mut sound = Vec::with_capacity(block.len() * 2);
                self.sound.receive(seq, &block, &mut sound);
                self.deliver(rate, &sound);
            }
            Some(Packet::AudioOpus { seq, stamp, frames }) => {
                let Some(opus) = &mut self.opus else {
                    return; // not announced, so not expected
                };
                let mut sound = Vec::with_capacity(opus::FRAME * 4);
                let outcome = opus.receive(seq, &frames, &mut sound);
                #[allow(clippy::cast_possible_wrap)] // a small difference, either sign
                let latency = wire::wall_ms().wrapping_sub(stamp) as i32;
                let audio = &mut self.audio;
                audio.packets += 1;
                audio.bytes += datagram.len() as u64;
                audio.lost += outcome.lost;
                audio.recovered += outcome.recovered;
                audio.concealed += outcome.concealed;
                audio.opus_heard = true;
                audio.latency.add(f64::from(latency));
                let fresh = audio.last_stamp.replace(stamp) != Some(stamp);
                if let Some(ahead) = self.deliver(opus::RATE, &sound)
                    && fresh
                {
                    self.audio.play.add(f64::from(latency) + ahead);
                }
            }
            Some(Packet::Ping { stamp }) => self.send(&Packet::Pong { stamp }),
            Some(Packet::Hello { caps }) => {
                // The host tells what it can do in its own hello.
                self.host_caps = caps;
                lock(&self.inbox).remote.offered = caps & wire::CAP_REMOTE != 0;
                self.repair.set_recoverable(self.recovers());
                lock(&self.inbox).quality.supported = Some(caps & wire::CAP_QUALITY != 0);
            }
            Some(Packet::Remote { style, seq }) => lock(&self.inbox).remote.hear(style, seq),
            Some(Packet::StreamState {
                pref,
                seq,
                stream,
                quality,
                flags,
            }) => self.hear_state(State::from_wire(pref, seq, stream, quality, flags)),
            Some(Packet::Pong { stamp }) => {
                let ping = self.stamp(now).wrapping_sub(stamp);
                self.ping_ms = Some(ping);
                lock(&self.inbox).ping_ms = Some(ping);
            }
            _ => {}
        }
    }

    /// The host is heard again after `quiet` of nothing: what was in flight
    /// before is gone, so pictures start over from a key picture asked for
    /// right now. The host may be a new one that numbers its sound from the
    /// start again, so the sound is followed afresh too (its queue restarts by
    /// itself after such a pause).
    fn start_over(&mut self, quiet: Duration, now: Instant) {
        tracing::info!(
            quiet_ms = quiet.as_millis(),
            "the host is heard again: starting over from a key picture"
        );
        // The counts go on: the report is made of what they grew by.
        let counts = std::mem::take(&mut self.repair).counts;
        self.repair.counts = counts;
        self.repair.set_recoverable(self.recovers());
        // A host started again may read its clock differently.
        self.delays = Delays::default();
        self.sound = Gaps::default();
        if let Some(opus) = &mut self.opus {
            opus.restart();
        }
        self.broken = false;
        // Deltas refer to pictures that never arrived: wait for the new key.
        self.chain = None;
        self.recovering = None;
        self.mark = None;
        self.last_key_request = None;
        self.starting_over = Some(now);
        self.request_key(now);
    }

    /// Plays `sound` (interleaved stereo at `rate` Hz): straight into the
    /// sound queue, so it does not wait for the window's next frame; or, with
    /// no sound device to take it, to the window to drop.
    /// Returns how long until the sound is heard (milliseconds) when the
    /// device took it.
    fn deliver(&mut self, rate: u32, sound: &[i16]) -> Option<f64> {
        let peak = sound.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        self.audio.peak = self.audio.peak.max(peak);
        let live = if sound.is_empty() {
            None
        } else {
            crate::audio::push_live(f64::from(rate), sound)
        };
        let mut inbox = lock(&self.inbox);
        inbox.rate = rate;
        if sound.is_empty() || live.is_some() {
            return live;
        }
        inbox.sound.extend_from_slice(sound);
        // Never let sound pile up while the window is not reading.
        let excess = inbox.sound.len().saturating_sub(48_000);
        inbox.sound.drain(..excess - excess % 2);
        None
    }

    /// Decodes every frame that is complete and next in line; the newest
    /// picture goes to the window.
    fn decode_ready(&mut self, now: Instant) {
        let mut shown = None;
        while let Some(frame) = self.repair.pop(now) {
            let codec = match frame.coding {
                Coding::H264 => Some(Codec::H264),
                Coding::Hevc { .. } => Some(Codec::Hevc),
                Coding::Exact => None,
            };
            // A delta needs the pictures before it, in its own codec; a
            // recovery picture goes on from a long-term reference the decoder
            // holds.
            let other = self.chain.is_some() && self.chain != codec;
            let follows = self.chain.is_some() && !self.broken;
            // An HEVC decoder does not always see that pictures are missing
            // (their numbers may have four bits only): it is never asked to
            // decode one that does not follow the last.
            let blind = codec == Some(Codec::Hevc)
                && if frame.recovery {
                    self.chain.is_none()
                } else {
                    frame.frame != self.decoded.wrapping_add(1)
                };
            if !frame.key && (other || blind || !(frame.recovery || follows)) {
                self.request_key(now);
                continue;
            }
            let mut target = Frame {
                pixels: std::mem::take(&mut lock(&self.inbox).spare),
                ..Frame::default()
            };
            let mut surface = None;
            let comparing = self.decoder.comparing();
            let begun = Instant::now();
            let decoded = if let Some(codec) = codec {
                self.decoder
                    .decode(codec, &frame.bitstream, &mut target, &mut surface)
            } else {
                self.chain = None;
                let picture = frame.picture;
                if !exact::decode(&frame.bitstream, picture.width, picture.height, &mut target) {
                    self.broken = true;
                    self.request_key(now);
                    continue;
                }
                Ok(true)
            };
            let took = begun.elapsed();
            self.figures.decode.add(took);
            self.totals.decode_us += u64::try_from(took.as_micros()).unwrap_or(0);
            self.totals.decodes += 1;
            if codec == Some(Codec::Hevc) {
                self.watch_hevc(frame.key, decoded.is_ok(), took, begun + took);
            }
            if codec.is_some()
                && !comparing
                && self.pace.decoded(took, self.queued_ms < LATE_MS, begun + took)
            {
                self.pace_changed(begun + took);
            }
            if let Ok(shown) = decoded {
                self.decoded = frame.frame;
                // (An HEVC picture that cannot be shown is a reference still.)
                if shown || codec == Some(Codec::Hevc) {
                    self.note_marking(frame.frame, frame.coding, now);
                }
            }
            match decoded {
                Ok(true) => {
                    self.broken = false;
                    self.chain = codec;
                    if codec == Some(Codec::H264) && self.introduced && self.caps & wire::CAP_HEVC == 0 {
                        self.decoder.drop_hevc();
                    }
                    if frame.key || frame.recovery {
                        // Back on track: nothing more to ask for.
                        self.recovering = None;
                        if frame.recovery {
                            self.figures.recovered += 1;
                        }
                    }
                    self.live.size = Some((frame.picture.width, frame.picture.height));
                    self.live.shown += 1;
                    self.note_picture(now, frame.key);
                    shown = Some(Picture {
                        frame: target,
                        surface,
                        aspect_milli: frame.picture.aspect_milli,
                        stamp: frame.stamp,
                    });
                }
                // A decoder may hold its first picture back. It has the key
                // all the same, so the pictures after it are good.
                Ok(false) if frame.key => {
                    self.broken = false;
                    self.chain = codec;
                }
                // A recovery picture only helps a decoder that had a key.
                Ok(false) if frame.recovery && self.chain.is_some() => self.broken = false,
                Ok(false) => {}
                Err(error) => {
                    tracing::debug!(%error, frame = frame.frame, "picture lost");
                    // Everything after it would be wrong too.
                    self.broken = true;
                    self.request_key(now);
                }
            }
        }
        if let Some(picture) = shown {
            self.show(picture, now);
        }
    }

    /// Hands a picture to the window.
    fn show(&mut self, picture: Picture, now: Instant) {
        if let Some(since) = self.starting_over.take() {
            tracing::info!(
                picture_ms = since.elapsed().as_millis(),
                "share viewer: picture back"
            );
        }
        self.figures.shown += 1;
        self.totals.shown += 1;
        if self.totals.shown == 1 {
            tracing::info!("share viewer: first picture");
        }
        if let Some(last) = self.figures.last_shown {
            self.figures
                .gaps
                .add(now.duration_since(last).as_secs_f64() * 1000.0);
        }
        self.figures.last_shown = Some(now);
        let mut inbox = lock(&self.inbox);
        if inbox.picture.replace(picture).is_some() {
            inbox.skipped += 1;
        }
        inbox.last_picture = Some(now);
        if let Some(wake) = &inbox.waker {
            wake();
        }
    }

    /// Tells the host and the window what this viewer can do now.
    fn announce(&mut self) {
        lock(&self.inbox).caps = Some(self.caps);
        self.send(&Packet::Hello { caps: self.caps });
    }

    /// HEVC comes to a viewer that does not take it: tells the host (again).
    fn refuse_hevc(&mut self, now: Instant) {
        if self.refused.is_none_or(|t| now.duration_since(t) >= HELLO_AGAIN) {
            self.refused = Some(now);
            self.announce();
        }
    }

    /// An HEVC picture was decoded in `took`, or was not: judges the decoder.
    fn watch_hevc(&mut self, key: bool, decoded: bool, took: Duration, now: Instant) {
        let given_up = self.repair.counts.given_up;
        let watch = &mut self.hevc;
        if !decoded {
            // A picture whose references may be missing proves nothing.
            if !key && given_up != watch.given_up {
                return;
            }
            let again = watch
                .failed
                .replace(now)
                .is_some_and(|t| now.duration_since(t) < HEVC_ERRORS_WITHIN);
            if again {
                self.withdraw_hevc("it fails", now);
            }
            return;
        }
        if key {
            watch.given_up = given_up;
        }
        watch.pictures += 1;
        watch.spent += took;
        if watch.pictures >= HEVC_PICTURES {
            let average = watch.spent / watch.pictures;
            (watch.pictures, watch.spent) = (0, Duration::ZERO);
            if average > HEVC_SLOW {
                self.withdraw_hevc("it is too slow", now);
            }
        }
    }

    /// Goes back to H.264 for the rest of the session. The decoder stays until
    /// the first H.264 picture, so the picture does not stop meanwhile.
    fn withdraw_hevc(&mut self, why: &str, now: Instant) {
        if self.caps & wire::CAP_HEVC == 0 {
            return;
        }
        tracing::warn!(why, "the HEVC decoder does not do: asking for H.264");
        self.caps &= !wire::CAP_HEVC;
        self.pace.look_again();
        self.refuse_hevc(now);
        self.request_key(now);
    }

    /// This PC turned out too slow for the stream, or quick enough again.
    fn pace_changed(&mut self, now: Instant) {
        if self.pace.slow() && self.chain == Some(Codec::Hevc) && self.caps & wire::CAP_HEVC != 0 {
            // It may well keep up in H.264.
            self.withdraw_hevc("this PC does not keep up", now);
            self.pace.pardon();
            return;
        }
        tracing::info!(slow = self.pace.slow(), "whether this PC keeps up changed");
        self.pace_told = (self.pace_told.0.wrapping_add(1), MARK_COPIES, Some(now));
    }

    /// Tells the host whether this PC keeps up: a few times when it changed,
    /// and now and then while it does not.
    fn tell_pace(&mut self, now: Instant) {
        let (seq, copies, Some(at)) = self.pace_told else {
            return;
        };
        if now < at {
            return;
        }
        let slow = self.pace.slow();
        self.send(&Packet::PcSlow { slow, seq });
        let copies = copies.saturating_sub(1);
        let next = if copies > 0 {
            Some(now + MARK_GAP)
        } else {
            slow.then_some(now + SLOW_EVERY)
        };
        self.pace_told = (seq, copies, next);
    }

    fn housekeeping(&mut self, now: Instant) {
        if !self.introduced && self.decoder.settled() {
            self.introduced = true;
            if self.decoder.takes_hevc() {
                self.caps |= wire::CAP_HEVC;
            }
            self.announce();
        }
        let ping = Duration::from_millis(u64::from(self.ping_ms.unwrap_or(DEFAULT_PING_MS)));
        // Ask again after about a round trip; give up on a frame after a
        // few round trips (a key frame then costs about one more).
        let retry = (ping.mul_f64(1.2) + Duration::from_millis(5)).max(Duration::from_millis(15));
        // A repair that needs no key frame costs little, so it is tried sooner:
        // a second round of requests rarely makes it before a recovery would.
        let patience = if self.recovers() {
            (ping.mul_f64(1.8) + Duration::from_millis(20))
                .clamp(Duration::from_millis(100), Duration::from_millis(300))
        } else {
            (ping.mul_f64(2.5) + Duration::from_millis(30))
                .clamp(Duration::from_millis(100), Duration::from_millis(350))
        };
        let requests = self.repair.requests(now, retry, patience);
        for (frame, missing) in requests.nacks {
            self.figures.nacks += 1;
            self.totals.nacks += 1;
            self.send(&Packet::Nack { frame, missing });
        }
        if let Some(newest) = requests.recover {
            self.ask_to_recover(newest, now);
        }
        // The pieces a picture to start from still needs were just asked for:
        // another one is asked for only if they do not come.
        let copies_due = self.repair.copies_due(now, retry);
        if !copies_due {
            self.keep_recovering(now);
        }
        if requests.key
            || (((self.repair.needs_key() && !copies_due) || self.broken) && self.key_request_due(now))
        {
            self.request_key(now);
        }
        lock(&self.inbox).waiting =
            self.broken || self.repair.needs_key() || self.repair.waiting_for_recovery();
        self.repeat_mark(now);
        self.tell_pace(now);
        self.prefer(now);
        self.ask_remote(now);
        self.measure(now);
        self.settle_change(now);
        if self.last_ping.is_none_or(|t| now.duration_since(t) >= PING_EVERY) {
            self.last_ping = Some(now);
            let stamp = self.stamp(now);
            self.send(&Packet::Ping { stamp });
        }
        if now.duration_since(self.last_report) >= REPORT_EVERY {
            self.last_report = now;
            self.report();
        }
        self.publish(now);
        self.log_figures(now);
    }

    /// The host says what this viewer gets: keeps it, and tells the player
    /// what changed beyond their own doing.
    fn hear_state(&mut self, state: State) {
        let mut inbox = lock(&self.inbox);
        let before = inbox.quality.state;
        inbox.quality.state = Some(state);
        inbox.quality.acked = state.pref == inbox.want.0 && state.seq == inbox.want.1;
        if inbox.quality.acked
            && let Some(change) = self.change.as_mut().filter(|c| c.acked.is_none())
        {
            change.acked = Some(change.asked.elapsed());
        }
        let Some(before) = before else { return };
        if before.quality != state.quality {
            tracing::info!(quality = ?state.quality, "the host changed the picture quality");
            inbox.notes.push(tf(
                Key::ToastHostChangedQuality,
                &[("quality", state.quality.label())],
            ));
        }
        if state.limited && !before.limited && inbox.quality.acked {
            inbox.notes.push(t(Key::ToastNoLightStream).to_owned());
        }
        // Moved by the host's own judgement (the choice is the automatic one
        // and did not change).
        if before.stream != state.stream && before.pref == state.pref && state.pref == Preference::Auto {
            inbox.notes.push(
                t(match (state.stream, state.why) {
                    (Which::Main, _) => Key::ToastQualityRestored,
                    (Which::Low, Some(Why::SlowPc)) => Key::ToastLighterForPc,
                    (Which::Low, Some(Why::NoHevc)) => Key::ToastNoHevc,
                    (Which::Low, _) => Key::ToastQualityLowered,
                })
                .to_owned(),
            );
        }
    }

    /// A picture was decoded: times the change of quality being followed.
    fn note_picture(&mut self, now: Instant, key: bool) {
        let before = self.live.last_picture.replace(now);
        let Some(change) = &mut self.change else { return };
        if let Some(last) = change.last_picture.or(before) {
            change.max_gap = change.max_gap.max(now.duration_since(last));
        }
        change.last_picture = Some(now);
        if key && change.key.is_none() {
            change.key = Some(now.duration_since(change.asked));
        }
    }

    /// Logs a change of quality once its effects have been seen.
    fn settle_change(&mut self, now: Instant) {
        if self
            .change
            .as_ref()
            .is_none_or(|c| now.duration_since(c.asked) < CHANGE_WINDOW)
        {
            return;
        }
        let Some(change) = self.change.take() else { return };
        let ms = |d: Option<Duration>| d.map(|d| d.as_secs_f64() * 1000.0);
        tracing::info!(
            pref = ?change.pref,
            acked_ms = ?ms(change.acked),
            first_key_ms = ?ms(change.key),
            longest_gap_ms = ms(Some(change.max_gap)),
            "quality change settled"
        );
    }

    /// Tells the host how this viewer holds its Wii remote until it says it
    /// holds it so.
    fn ask_remote(&mut self, now: Instant) {
        let (style, seq, pending) = {
            let inbox = lock(&self.inbox);
            let remote = &inbox.remote;
            (remote.style, remote.seq, remote.pending)
        };
        if !pending
            || self.host_caps & wire::CAP_REMOTE == 0
            || self
                .remote_sent
                .is_some_and(|t| now.duration_since(t) < REMOTE_EVERY)
        {
            return;
        }
        self.remote_sent = Some(now);
        self.send(&Packet::Remote { style, seq });
    }

    /// Tells the host the choice of quality until it says it holds it.
    fn prefer(&mut self, now: Instant) {
        let (pref, seq, acked, supported) = {
            let inbox = lock(&self.inbox);
            (
                inbox.want.0,
                inbox.want.1,
                inbox.quality.acked,
                inbox.quality.supported,
            )
        };
        if seq != self.change_seq {
            self.change_seq = seq;
            tracing::info!(?pref, "quality change asked");
            self.change = Some(Change {
                asked: now,
                pref,
                acked: None,
                key: None,
                max_gap: Duration::ZERO,
                last_picture: self.live.last_picture,
            });
        }
        // Nothing to say to a host that cannot hear it, or that holds it
        // already; before the host is heard, only a choice worth sending.
        if acked || supported == Some(false) || (pref == Preference::Auto && supported.is_none()) {
            return;
        }
        // Again after about a round trip: the choice should not wait on a lost packet.
        let ping = Duration::from_millis(u64::from(self.ping_ms.unwrap_or(DEFAULT_PING_MS)));
        let retry = (ping.mul_f64(1.3) + Duration::from_millis(20)).clamp(PREFER_EVERY.0, PREFER_EVERY.1);
        if self.prefer_sent.is_some_and(|t| now.duration_since(t) < retry) {
            return;
        }
        self.prefer_sent = Some(now);
        self.send(&Packet::Prefer {
            pref: pref.byte(),
            seq,
        });
    }

    /// Once a second: pictures shown a second and the video the host sends.
    fn measure(&mut self, now: Instant) {
        let live = &mut self.live;
        let elapsed = now.duration_since(live.since);
        if elapsed < MEASURE_EVERY {
            return;
        }
        let seconds = elapsed.as_secs_f64();
        let fps = f64::from(live.shown) / seconds;
        #[allow(clippy::cast_precision_loss)] // a few megabits
        let mbps = live.video_bytes as f64 * 8.0 / 1e6 / seconds;
        // Smoothed a little: one second is a handful of key pictures.
        live.fps = if live.fps == 0.0 {
            fps
        } else {
            live.fps * 0.5 + fps * 0.5
        };
        live.mbps = if live.mbps == 0.0 {
            mbps
        } else {
            live.mbps * 0.5 + mbps * 0.5
        };
        live.since = now;
        live.shown = 0;
        live.video_bytes = 0;
        let mut inbox = lock(&self.inbox);
        inbox.quality.size = live.size;
        inbox.quality.fps = live.fps;
        inbox.quality.mbps = live.mbps;
        let stream = inbox.quality.state.map(|s| s.stream);
        tracing::info!(
            pref = ?inbox.want.0,
            ?stream,
            size = ?live.size,
            fps = format!("{:.1}", live.fps),
            mbps = format!("{:.2}", live.mbps),
            "share viewer quality"
        );
    }

    /// Whether this viewer and the host can repair a loss without a key frame.
    fn recovers(&self) -> bool {
        self.caps & wire::CAP_RECOVER != 0 && self.host_caps & wire::CAP_RECOVER != 0
    }

    /// The picture `frame` was decoded: when it marked a long-term reference
    /// the host is told, so that it can refer to it once every viewer holds it.
    fn note_marking(&mut self, frame: u32, coding: Coding, now: Instant) {
        if !self.recovers() {
            return;
        }
        let marked = match coding {
            Coding::H264 => {
                let marking = self.decoder.marking();
                marking.marked.map(|num| (marking.idr, num))
            }
            // The host knows it by the picture's number alone.
            Coding::Hevc { marked } => marked.then_some((0, 0)),
            // It never went through a decoder.
            Coding::Exact => None,
        };
        if let Some((idr, num)) = marked {
            let packet = Packet::LtrMark { frame, idr, num };
            self.send(&packet);
            self.mark = Some((packet, MARK_COPIES - 1, now + MARK_GAP));
        }
    }

    /// Sends the newest mark again, a few times: the host needs every viewer's.
    fn repeat_mark(&mut self, now: Instant) {
        let Some((packet, left, at)) = self.mark.take() else {
            return;
        };
        if now < at {
            self.mark = Some((packet, left, at));
            return;
        }
        self.send(&packet);
        if left > 1 {
            self.mark = Some((packet, left - 1, now + MARK_GAP));
        }
    }

    /// Pictures stayed missing: asks the host for one that refers to a
    /// long-term reference (the newest picture heard of is `newest`).
    fn ask_to_recover(&mut self, newest: u32, now: Instant) {
        self.recovering = Some((now, 1));
        self.figures.recover_requests += 1;
        self.send(&Packet::Recover { newest });
    }

    /// While a recovery is awaited: asks again after a while, and in the end
    /// for a key frame, which always works.
    fn keep_recovering(&mut self, now: Instant) {
        let Some((asked, tries)) = self.recovering else {
            return;
        };
        if !self.repair.waiting_for_recovery() {
            self.recovering = None;
            return;
        }
        let ping = Duration::from_millis(u64::from(self.ping_ms.unwrap_or(DEFAULT_PING_MS)));
        // A round trip, the host's next picture and some jitter: after that
        // the recovery is not coming (it or the request got lost) and waiting
        // longer only adds to the freeze: the key frame, which always works.
        let wait = (ping + Duration::from_millis(30)).max(Duration::from_millis(70));
        if now.duration_since(asked) < wait {
            return;
        }
        if tries >= RECOVER_TRIES {
            tracing::debug!("no recovery came: asking for a key frame");
            self.recovering = None;
            self.repair.give_up_to_key();
            self.request_key(now);
            return;
        }
        let newest = self.repair.newest_frame().unwrap_or(0);
        self.figures.recover_requests += 1;
        self.send(&Packet::Recover { newest });
        self.recovering = Some((now, tries + 1));
    }

    fn key_request_due(&self, now: Instant) -> bool {
        self.last_key_request
            .is_none_or(|t| now.duration_since(t) >= KEY_REQUEST_EVERY)
    }

    fn request_key(&mut self, now: Instant) {
        if !self.key_request_due(now) {
            return;
        }
        self.last_key_request = Some(now);
        self.figures.key_requests += 1;
        self.totals.key_requests += 1;
        self.send(&Packet::KeyRequest);
    }

    /// Tells the host how the pictures arrived since the last report.
    fn report(&mut self) {
        let counts = self.repair.counts;
        let received = counts.received.wrapping_sub(self.reported.received);
        let missed = counts.missed.wrapping_sub(self.reported.missed);
        self.reported = counts;
        let total = received + missed;
        let loss_permille = if total == 0 {
            0
        } else {
            u16::try_from(u64::from(missed) * 1000 / u64::from(total)).unwrap_or(1000)
        };
        let queued_ms = self.delays.queued();
        self.queued_ms = queued_ms;
        self.send(&Packet::Report {
            loss_permille,
            queued_ms,
        });
    }

    /// Hands the counters to the window, a few times a second.
    fn publish(&mut self, now: Instant) {
        if now.duration_since(self.published) < stats::PUBLISH_EVERY {
            return;
        }
        self.published = now;
        let counts = self.repair.counts;
        self.totals.decoder = Some(self.decoder.name().to_owned());
        self.totals.missed = u64::from(counts.missed);
        self.totals.rebuilt = u64::from(counts.rebuilt);
        self.totals.repaired = u64::from(counts.resent);
        self.totals.lost = u64::from(counts.given_up);
        let mut inbox = lock(&self.inbox);
        inbox.totals = self.totals.clone();
        inbox.quickest_ms = self.delays.quickest();
    }

    fn log_figures(&mut self, now: Instant) {
        let figures = &self.figures;
        if !stats::due(figures.since, now) {
            return;
        }
        let counts = self.repair.counts;
        let before = figures.counts;
        tracing::info!(
            shown = figures.shown,
            missed = counts.missed - before.missed,
            rebuilt = counts.rebuilt - before.rebuilt,
            repaired = counts.resent - before.resent,
            lost = counts.given_up - before.given_up,
            nacks = figures.nacks,
            key_requests = figures.key_requests,
            recover_requests = figures.recover_requests,
            recovered = figures.recovered,
            kbps = stats::kbps(figures.bytes, figures.since, now),
            decode_ms = figures.decode.show(),
            decoder = self.decoder.name(),
            gap_ms = figures.gaps.show(),
            ping_ms = ?self.ping_ms,
            "share viewer figures"
        );
        if crate::debug::tells() {
            let live = &self.live;
            let text = format!(
                "play={} size={:?} fps={:.1} mbps={:.2} shown={} missed={} rebuilt={} repaired={} lost={} \
                 key_requests={} decode_ms={} decoder=\"{}\" gap_ms={} queued_ms={}{}",
                env!("CARGO_PKG_VERSION"),
                live.size,
                live.fps,
                live.mbps,
                figures.shown,
                counts.missed - before.missed,
                counts.rebuilt - before.rebuilt,
                counts.resent - before.resent,
                counts.given_up - before.given_up,
                figures.key_requests,
                figures.decode.show(),
                self.decoder.name(),
                figures.gaps.show(),
                self.queued_ms,
                crate::debug::facts(),
            );
            self.send(&Packet::Note { text: &text });
        }
        let audio = std::mem::take(&mut self.audio);
        if audio.packets > 0 {
            tracing::info!(
                codec = if audio.opus_heard && audio.adpcm_heard {
                    "mixed"
                } else if audio.opus_heard {
                    "opus"
                } else {
                    "adpcm"
                },
                packets = audio.packets,
                kbps = stats::kbps(audio.bytes, figures.since, now),
                lost = audio.lost,
                recovered = audio.recovered,
                concealed = audio.concealed,
                latency_ms = audio.latency.show(),
                play_ms = audio.play.show(),
                peak = audio.peak,
                "share audio"
            );
        }
        self.figures = Figures::new(now, counts, figures.last_shown);
    }

    /// Milliseconds since watching started (ping stamps).
    fn stamp(&self, now: Instant) -> u32 {
        u32::try_from(now.duration_since(self.epoch).as_millis()).unwrap_or(u32::MAX)
    }

    fn send(&self, packet: &Packet<'_>) {
        let _ = self.socket.send_to(&packet.encode(), self.host);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_host_has_the_last_word_on_a_remote() {
        let mut remote = Remote::default();
        // The host changes it for the viewer: taken.
        remote.hear(2, 5);
        assert_eq!((remote.style, remote.seq, remote.pending), (2, 5, false));
        // The viewer asks for another; answers about older choices are ignored.
        remote = Remote {
            style: 3,
            seq: 6,
            pending: true,
            ..remote
        };
        remote.hear(2, 5);
        assert_eq!((remote.style, remote.pending), (3, true));
        remote.hear(3, 6);
        assert!(!remote.pending);
    }

    use super::*;
    use crate::share::encoder::{Request, Role};
    use crate::share::fake_hevc::{self, Encoder, Knobs};

    /// A viewer named "Me" in seat 3, and the host's end of its seat.
    fn third_seat() -> Result<(std::net::TcpStream, ShareViewer)> {
        third_seat_at(SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 9)))
    }

    /// The same, watching the host at `host`.
    fn third_seat_at(host: SocketAddr) -> Result<(std::net::TcpStream, ShareViewer)> {
        use std::net::{Ipv4Addr, TcpListener, TcpStream};

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let seat = TcpStream::connect(listener.local_addr()?)?;
        let (host_seat, _) = listener.accept()?;
        let who = Rejoiner {
            room: host,
            game: String::new(),
            core: String::new(),
            name: "Me".to_owned(),
            udp_port: 0,
            token: 0,
            way: overlan_lobby::JoinWay::Play,
            watched: None,
        };
        let guest = ShareViewer::start(host, 0, seat, who)?.with_players("Host", "Me", 3);
        Ok((host_seat, guest))
    }

    /// The port may still hold the remote as the last player there did, so
    /// the default is a choice to tell as well.
    #[test]
    fn a_new_viewer_tells_the_host_how_it_holds_the_remote_even_by_default() -> Result<()> {
        let host = UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        host.set_read_timeout(Some(Duration::from_millis(20)))?;
        let (_seat, mut guest) = third_seat_at(host.local_addr()?)?;
        guest.set_remote(0);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut buffer = [0u8; 2048];
        loop {
            assert!(Instant::now() < deadline, "the host never heard the style");
            guest.step(Pad::default());
            let Ok((len, from)) = host.recv_from(&mut buffer) else {
                continue;
            };
            match Packet::decode(&buffer[..len]) {
                Some(Packet::Hello { .. }) => {
                    let offer = Packet::Hello {
                        caps: wire::CAP_REMOTE,
                    };
                    host.send_to(&offer.encode(), from)?;
                }
                Some(Packet::Remote { style, .. }) => {
                    assert_eq!(style, 0);
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    #[test]
    fn the_numbers_follow_the_controllers_the_host_hands_out() -> Result<()> {
        let (mut host_seat, mut guest) = third_seat()?;
        let member = |player, name: &str| Member {
            player,
            name: name.to_owned(),
            screen: false,
        };
        let roster = Notice::Roster {
            players: vec![member(1, "Host"), member(2, "Ana"), member(3, "Me")],
            max_players: 4,
        };
        // This viewer gets the second controller, the other friend watches.
        let seats = Notice::Seats {
            frame: 0,
            ports: vec![0, NO_PORT, 1],
        };
        overlan_lobby::send_notice(&mut host_seat, &roster)?;
        overlan_lobby::send_notice(&mut host_seat, &seats)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while guest.port() != Some(1) {
            guest.step(Pad::default());
            assert!(
                Instant::now() < deadline,
                "the controllers never reached the viewer"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let numbers: Vec<_> = guest.players().iter().map(|p| p.number).collect();
        assert_eq!(numbers, [1, 0, 2]);
        let numbers: Vec<_> = guest.speeds().iter().map(|s| s.number).collect();
        assert_eq!(numbers, [1, 0, 2]);
        Ok(())
    }

    #[test]
    fn the_roster_from_the_host_lists_every_player_in_the_room() -> Result<()> {
        use std::io;

        let (mut host_seat, mut guest) = third_seat()?;

        // Until the host sends a roster, only the host and this viewer are known.
        let fallback: Vec<_> = guest
            .players()
            .into_iter()
            .map(|p| (p.number, p.name, p.me))
            .collect();
        assert_eq!(
            fallback,
            [(1, "Host".to_owned(), false), (3, "Me".to_owned(), true)]
        );

        let host_member = Member {
            player: 1,
            name: "Host".to_owned(),
            screen: false,
        };
        let ana = Member {
            player: 2,
            name: "Ana".to_owned(),
            screen: false,
        };
        let me = Member {
            player: 3,
            name: "Me".to_owned(),
            screen: false,
        };
        let roster = Notice::Roster {
            players: vec![host_member.clone(), ana, me.clone()],
            max_players: 4,
        };
        overlan_lobby::send_notice(&mut host_seat, &roster).map_err(io::Error::other)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            guest.step(Pad::default());
            if guest.players().len() == 3 {
                break;
            }
            assert!(Instant::now() < deadline, "the roster never reached the viewer");
            std::thread::sleep(Duration::from_millis(5));
        }
        let players = guest.players();
        let listed: Vec<_> = players
            .iter()
            .map(|p| (p.number, p.name.as_str(), p.me))
            .collect();
        assert_eq!(listed, [(1, "Host", false), (2, "Ana", false), (3, "Me", true)]);
        assert!(matches!(players[0].signal, Signal::Good { .. }));
        assert!(matches!(players[1].signal, Signal::Good { ping_ms: None }));
        assert!(matches!(players[2].signal, Signal::Me));
        let speeds: Vec<_> = guest
            .speeds()
            .into_iter()
            .map(|s| (s.number, s.name, s.me))
            .collect();
        assert_eq!(
            speeds,
            [
                (1, "Host".to_owned(), false),
                (2, "Ana".to_owned(), false),
                (3, "Me".to_owned(), true),
            ]
        );

        // Someone leaving updates the viewer's list too.
        let after_leave = Notice::Roster {
            players: vec![host_member, me],
            max_players: 4,
        };
        overlan_lobby::send_notice(&mut host_seat, &after_leave).map_err(io::Error::other)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            guest.step(Pad::default());
            if guest.players().len() == 2 {
                break;
            }
            assert!(Instant::now() < deadline, "the updated roster never arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
        let listed: Vec<_> = guest
            .players()
            .into_iter()
            .map(|p| (p.number, p.name, p.me))
            .collect();
        assert_eq!(
            listed,
            [(1, "Host".to_owned(), false), (3, "Me".to_owned(), true)]
        );
        Ok(())
    }

    #[test]
    fn lost_sound_is_made_up_for_and_late_sound_dropped() {
        let mut gaps = Gaps::default();
        let mut out = Vec::new();
        gaps.receive(1, &[100, 100], &mut out);
        gaps.receive(3, &[7, 7], &mut out);
        assert_eq!(out, vec![100, 100, 50, 50, 7, 7]);
        gaps.receive(2, &[9, 9], &mut out);
        assert_eq!(out.len(), 6, "late: dropped");
        // A long gap is not filled.
        gaps.receive(30, &[1, 1], &mut out);
        assert_eq!(out.len(), 8);
    }

    #[test]
    fn a_growing_queue_shows_in_the_delays() {
        let now = Instant::now();
        let mut delays = Delays::default();
        let wall = wire::wall_ms();
        // Pictures made 10 ms ago, then 60 ms ago: 50 ms more on the way.
        delays.add(wall.wrapping_sub(10), now);
        assert!(delays.queued() < 5);
        delays.add(wall.wrapping_sub(60), now);
        delays.add(wall.wrapping_sub(60), now);
        let queued = delays.queued();
        assert!((45..=60).contains(&queued), "{queued}");
    }

    /// The receiving side alone, and its host's socket.
    fn receiver() -> Result<(Receiver, UdpSocket)> {
        let host = UdpSocket::bind(("127.0.0.1", 0))?;
        host.set_read_timeout(Some(Duration::from_millis(500)))?;
        let socket = Udp::new(UdpSocket::bind(("127.0.0.1", 0))?);
        let receiver = Receiver::new(
            socket,
            host.local_addr()?,
            ViewerDecoder::new()?,
            Some(opus::Receiver::new()?),
            Arc::default(),
            0,
        );
        Ok((receiver, host))
    }

    /// The next packet the host gets that `pick` takes.
    fn heard<T>(host: &UdpSocket, pick: impl Fn(Packet<'_>) -> Option<T>) -> Option<T> {
        let mut bytes = [0; 2048];
        while let Ok(n) = host.recv(&mut bytes) {
            if let Some(found) = Packet::decode(&bytes[..n]).and_then(&pick) {
                return Some(found);
            }
        }
        None
    }

    #[test]
    fn the_rest_of_a_key_picture_is_asked_for_before_another_one() -> Result<()> {
        let (mut receiver, host) = receiver()?;
        let picture = wire::Picture {
            width: 64,
            height: 64,
            aspect_milli: 1000,
        };
        let key = wire::fragments(1, wire::Kind::key(true), picture, 0, &[1; 4000], 1);
        let next = wire::fragments(2, wire::Kind::key(false), picture, 0, &[1; 100], 0);
        for datagram in key.iter().skip(2).chain(&next) {
            receiver.handle(datagram);
        }
        let now = Instant::now() + Duration::from_millis(10);
        receiver.last_key_request = now.checked_sub(Duration::from_secs(1));
        receiver.housekeeping(now);
        let asked = heard(&host, |packet| match packet {
            Packet::Nack { frame, missing } => Some((frame, missing)),
            Packet::KeyRequest => Some((0, Vec::new())),
            _ => None,
        });
        assert_eq!(asked, Some((1, vec![0, 1])));
        // No copy within a round trip: another key picture after all.
        receiver.housekeeping(now + Duration::from_millis(200));
        assert!(heard(&host, |p| (p == Packet::KeyRequest).then_some(())).is_some());
        Ok(())
    }

    #[test]
    fn an_outage_is_not_reported_as_loss() -> Result<()> {
        let (mut receiver, host) = receiver()?;
        receiver.repair.counts = Counts {
            received: 100_000,
            missed: 500,
            ..Counts::default()
        };
        receiver.reported = receiver.repair.counts;
        receiver.start_over(Duration::from_secs(3), Instant::now());
        receiver.repair.counts.received += 50;
        receiver.report();
        let loss = heard(&host, |packet| match packet {
            Packet::Report { loss_permille, .. } => Some(loss_permille),
            _ => None,
        });
        assert_eq!(loss, Some(0));
        Ok(())
    }

    /// The host has not been heard for `quiet`.
    fn silence(receiver: &Receiver, quiet: Duration) {
        let mut inbox = lock(&receiver.inbox);
        inbox.last_packet = inbox.last_packet.and_then(|at| at.checked_sub(quiet));
    }

    #[test]
    fn a_host_that_starts_over_is_heard_at_once() -> Result<()> {
        // Its sound is numbered from the start again.
        let datagrams = opus::Sender::new()?.push(opus::RATE, &[1000; opus::FRAME * 2]);
        let frames: Vec<&[u8]> = datagrams[0].frames.iter().map(Vec::as_slice).collect();
        let opus = |seq| {
            Packet::AudioOpus {
                seq,
                stamp: 0,
                frames: frames.clone(),
            }
            .encode()
        };
        let block = adpcm::Encoder::default().encode(&[1000; 200]);
        let old = |seq| {
            Packet::Audio {
                seq,
                rate: 48_000,
                data: &block,
            }
            .encode()
        };
        let packets: [&dyn Fn(u32) -> Vec<u8>; 2] = [&opus, &old];
        for packet in packets {
            let (mut receiver, _host) = receiver()?;
            receiver.handle(&packet(240_000));
            let before = lock(&receiver.inbox).sound.len();
            assert!(before > 0);
            silence(&receiver, Duration::from_secs(3));
            receiver.handle(&packet(1));
            assert_eq!(lock(&receiver.inbox).sound.len(), before * 2);
        }
        Ok(())
    }

    #[test]
    fn sound_at_an_impossible_rate_is_dropped() -> Result<()> {
        let (mut receiver, _host) = receiver()?;
        let block = adpcm::Encoder::default().encode(&[1000; 200]);
        let mut hear = |seq, rate| {
            let data = &block;
            receiver.handle(&Packet::Audio { seq, rate, data }.encode());
            let inbox = lock(&receiver.inbox);
            (inbox.rate, inbox.sound.len())
        };
        assert_eq!(hear(1, 32_040), (32_040, 200));
        for rate in [0, 1, 7_999, 192_001, u32::MAX] {
            assert_eq!(hear(2, rate), (32_040, 200), "{rate} Hz");
        }
        Ok(())
    }

    #[test]
    fn a_slow_decoder_skips_what_piled_up() -> Result<()> {
        let (mut receiver, _host) = receiver()?;
        let pixels = Frame {
            width: 16,
            height: 16,
            pixels: vec![0x0012_3456; 256],
        };
        let bitstream = exact::encode_within(&pixels, 4000, Duration::MAX).context("not encoded")?;
        let picture = wire::Picture {
            width: 16,
            height: 16,
            aspect_milli: 1000,
        };
        let now = Instant::now();
        let pile_up = |receiver: &mut Receiver, numbers: std::ops::Range<u32>, now| {
            for number in numbers {
                for datagram in wire::fragments(number, wire::Kind::EXACT, picture, number, &bitstream, 0) {
                    if let Some(Packet::Video { fragment, data }) = Packet::decode(&datagram) {
                        receiver.repair.push(&fragment, data, now);
                    }
                }
            }
            receiver.catch_up(now);
            receiver.decode_ready(now);
            (
                receiver.totals.decodes,
                lock(&receiver.inbox).picture.as_ref().map(|p| p.stamp),
            )
        };
        // A burst after a hiccup or a late repair is played: a decoder that
        // keeps up is through it at once.
        assert_eq!(pile_up(&mut receiver, 1..41, now), (40, Some(40)));
        let later = now + Duration::from_millis(400);
        assert_eq!(pile_up(&mut receiver, 41..46, later), (45, Some(45)));
        // Still behind a second later: only the newest.
        let slow = now + Duration::from_secs(5);
        assert_eq!(pile_up(&mut receiver, 46..76, slow).0, 75);
        let still = slow + Duration::from_millis(1100);
        assert_eq!(pile_up(&mut receiver, 76..136, still), (76, Some(135)));
        Ok(())
    }

    /// A receiver that decodes the pretended HEVC, and the host's socket.
    fn hevc_receiver(knobs: Knobs) -> Result<(Receiver, UdpSocket)> {
        fake_hevc::pretend(knobs);
        let (mut receiver, host) = receiver()?;
        receiver.decoder.start();
        receiver.caps |= wire::CAP_HEVC;
        Ok((receiver, host))
    }

    const PRETENDED: Knobs = Knobs {
        hevc: Some(true),
        fails_after: None,
        full_at: None,
        slowness: Duration::ZERO,
    };

    /// Pictures 1 to `last` as a host sends them, a key one where `keys` says.
    fn stream(codec: Codec, last: u32, keys: &[u32]) -> Result<Vec<Vec<Vec<u8>>>> {
        fake_hevc::pretend(PRETENDED);
        let mut encoder = None;
        let mut sent = Vec::new();
        for number in 1..=last + 20 {
            let frame = Frame {
                width: 64,
                height: 64,
                pixels: (0..4096)
                    .map(|p| ((p + number * 5) * 0x0002_0304) & 0x00ff_ffff)
                    .collect(),
            };
            encoder = Encoder::for_stream(encoder, &frame, 1.0, Role::Main, codec == Codec::Hevc)?;
            // (The encoder warms up first.)
            let Some(number) = number.checked_sub(20).filter(|n| *n > 0) else {
                encoder
                    .as_mut()
                    .context("no encoder")?
                    .encode_with(&frame, Request::Next, 0)?;
                continue;
            };
            let request = if keys.contains(&number) {
                Request::Key
            } else {
                Request::Next
            };
            let made = encoder
                .as_mut()
                .context("no encoder")?
                .encode_with(&frame, request, number)?;
            assert_eq!((made.codec, made.key), (codec, keys.contains(&number)));
            let kind = wire::Kind {
                key: made.key,
                coding: match codec {
                    Codec::H264 => Coding::H264,
                    Codec::Hevc => Coding::Hevc { marked: made.marked },
                },
                ..wire::Kind::default()
            };
            let picture = wire::Picture {
                width: 64,
                height: 64,
                aspect_milli: 1000,
            };
            sent.push(wire::fragments(number, kind, picture, number, &made.bitstream, 0));
        }
        Ok(sent)
    }

    /// Takes the pictures in and decodes; how many were decoded so far, and
    /// the last one shown.
    fn feed(receiver: &mut Receiver, pictures: &[Vec<Vec<u8>>], now: Instant) -> (u64, Option<u32>) {
        for datagram in pictures.iter().flatten() {
            receiver.handle(datagram);
        }
        receiver.decode_ready(now);
        let shown = lock(&receiver.inbox).picture.as_ref().map(|p| p.stamp);
        (receiver.totals.decodes, shown)
    }

    /// Whatever made the pictures not follow each other, the HEVC decoder,
    /// which may not notice, gets nothing until a key picture.
    #[test]
    fn hevc_pictures_that_do_not_follow_never_reach_the_decoder() -> Result<()> {
        let hevc = stream(Codec::Hevc, 60, &[1, 50])?;
        let plain = stream(Codec::H264, 8, &[1, 6])?;
        let now = Instant::now();

        // The host fell silent for seconds.
        let (mut receiver, _host) = hevc_receiver(PRETENDED)?;
        assert_eq!(feed(&mut receiver, &hevc[..5], now), (5, Some(5)));
        silence(&receiver, Duration::from_secs(3));
        assert_eq!(feed(&mut receiver, &hevc[25..30], now), (5, Some(5)));
        assert_eq!(feed(&mut receiver, &hevc[49..52], now), (8, Some(52)));

        // The decoder was behind and skipped.
        let (mut receiver, _host) = hevc_receiver(PRETENDED)?;
        feed(&mut receiver, &hevc[..5], now);
        for datagram in hevc[5..25].iter().flatten() {
            receiver.handle(datagram);
        }
        receiver.catch_up(now);
        receiver.catch_up(now + BEHIND_FOR);
        assert_eq!(feed(&mut receiver, &hevc[25..30], now), (5, Some(5)));
        assert_eq!(feed(&mut receiver, &hevc[49..52], now), (8, Some(52)));

        // Pictures of the other stream came between, and the key was lost.
        let (mut receiver, _host) = hevc_receiver(PRETENDED)?;
        feed(&mut receiver, &hevc[..5], now);
        assert_eq!(feed(&mut receiver, &plain[5..7], now), (7, Some(7)));
        assert_eq!(feed(&mut receiver, &hevc[7..10], now), (7, Some(7)));
        assert_eq!(feed(&mut receiver, &hevc[49..52], now), (10, Some(52)));

        // An exact RGB picture came between.
        let (mut receiver, _host) = hevc_receiver(PRETENDED)?;
        lock(&receiver.inbox).challenge = Some(1);
        feed(&mut receiver, &hevc[..5], now);
        let pixels = Frame {
            width: 16,
            height: 16,
            pixels: vec![0x0012_3456; 256],
        };
        let bitstream = exact::encode_within(&pixels, 4000, Duration::MAX).context("not encoded")?;
        let picture = wire::Picture {
            width: 16,
            height: 16,
            aspect_milli: 1000,
        };
        let rgb = [wire::fragments(6, wire::Kind::EXACT, picture, 6, &bitstream, 0)];
        assert_eq!(feed(&mut receiver, &rgb, now), (6, Some(6)));
        assert_eq!(feed(&mut receiver, &hevc[6..10], now), (6, Some(6)));
        assert_eq!(feed(&mut receiver, &hevc[49..52], now), (9, Some(52)));

        // And should anything else ever let one through.
        let (mut receiver, _host) = hevc_receiver(PRETENDED)?;
        feed(&mut receiver, &hevc[..5], now);
        receiver.decoded = 3;
        assert_eq!(feed(&mut receiver, &hevc[5..10], now), (5, Some(5)));
        Ok(())
    }

    #[test]
    fn a_window_that_holds_every_texture_is_no_fault_of_the_decoder() -> Result<()> {
        let hevc = stream(Codec::Hevc, 40, &[1])?;
        let (mut receiver, _host) = hevc_receiver(Knobs {
            full_at: Some(6),
            ..PRETENDED
        })?;
        let now = Instant::now();
        assert_eq!(feed(&mut receiver, &hevc[..10], now), (10, Some(5)));
        assert_eq!(feed(&mut receiver, &hevc[10..40], now), (40, Some(40)));
        assert!(receiver.caps & wire::CAP_HEVC != 0);
        assert_eq!(receiver.totals.key_requests, 0);
        Ok(())
    }

    /// The card's decoder behind a real receiver, with AMD's and NVIDIA's own
    /// streams: AMD's numbers its pictures in four bits.
    #[cfg(windows)]
    #[test]
    fn the_card_decodes_what_comes_and_nothing_after_a_long_gap() -> Result<()> {
        use crate::share::decoder::hevc::samples::CARDS;
        fake_hevc::pretend(Knobs {
            hevc: None,
            ..PRETENDED
        });
        for sample in CARDS {
            let (mut receiver, _host) = receiver()?;
            receiver.decoder.start();
            let deadline = Instant::now() + Duration::from_secs(20);
            while !receiver.decoder.settled() {
                assert!(Instant::now() < deadline, "the decoder never started");
                std::thread::sleep(Duration::from_millis(5));
            }
            if !receiver.decoder.takes_hevc() {
                eprintln!("no HEVC decoder here: skipped");
                return Ok(());
            }
            receiver.caps |= wire::CAP_HEVC;
            let picture = wire::Picture {
                width: 322,
                height: 182,
                aspect_milli: 1769,
            };
            let mut number = 0;
            let mut sent: Vec<_> = Vec::new();
            for bitstream in sample.pictures() {
                number += 1;
                let kind = wire::Kind {
                    key: number == 1,
                    coding: Coding::Hevc { marked: false },
                    ..wire::Kind::default()
                };
                sent.push(wire::fragments(number, kind, picture, number, &bitstream, 0));
            }
            let now = Instant::now();
            assert_eq!(feed(&mut receiver, &sent, now), (24, Some(24)));
            assert_eq!(receiver.decoder.name(), "HEVC, GPU (D3D11VA)");
            // Sixteen pictures lost: the next looks like the sixth.
            receiver.start_over(Duration::from_secs(3), now);
            assert_eq!(feed(&mut receiver, &sent[..5], now), (29, Some(5)));
            receiver.start_over(Duration::from_secs(3), now);
            assert_eq!(feed(&mut receiver, &sent[21..], now), (29, Some(5)));
        }
        Ok(())
    }

    #[test]
    fn a_still_picture_on_a_good_link_is_not_unstable() -> Result<()> {
        let host = UdpSocket::bind(("127.0.0.1", 0))?;
        let (_seat, mut guest) = third_seat_at(host.local_addr()?)?;
        let me = guest.socket.local_addr()?.port();
        let send = |bytes: &[u8]| host.send_to(bytes, ("127.0.0.1", me));
        let client = lock(&guest.inbox).client;
        send(&Packet::Challenge { client, seat: 5 }.encode())?;
        let picture = wire::Picture {
            width: 16,
            height: 16,
            aspect_milli: 1000,
        };
        let pixels = Frame {
            width: 16,
            height: 16,
            pixels: vec![0x0012_3456; 256],
        };
        let bitstream = exact::encode_within(&pixels, 4000, Duration::MAX).context("not encoded")?;
        for datagram in wire::fragments(1, wire::Kind::EXACT, picture, 0, &bitstream, 0) {
            send(&datagram)?;
        }
        let mut hold = |length| -> Result<Status> {
            let until = Instant::now() + length;
            while Instant::now() < until {
                send(&Packet::Hello { caps: 0 }.encode())?;
                guest.step(Pad::default());
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(guest.status())
        };
        let status = hold(QUIET_UNSTABLE + Duration::from_millis(300))?;
        assert!(matches!(status, Status::Watching { .. }), "{status:?}");
        // Pictures come again but cannot be shown: that is a shaky link.
        for datagram in wire::fragments(100, wire::Kind::key(false), picture, 0, &[1; 100], 0) {
            send(&datagram)?;
        }
        // Within a deadline, not after a fixed wait: a busy PC (the whole
        // workspace testing at once) runs the steps late.
        let until = Instant::now() + Duration::from_secs(3);
        let mut status = hold(Duration::from_millis(100))?;
        while !matches!(status, Status::Unstable) && Instant::now() < until {
            status = hold(Duration::from_millis(100))?;
        }
        assert!(matches!(status, Status::Unstable), "{status:?}");
        Ok(())
    }

    #[test]
    fn a_press_between_two_frames_leaves_at_once() -> Result<()> {
        let host = UdpSocket::bind(("127.0.0.1", 0))?;
        host.set_read_timeout(Some(Duration::from_millis(200)))?;
        let (_seat, mut guest) = third_seat_at(host.local_addr()?)?;
        let held = |buttons, x| Pad {
            buttons,
            sticks: [x, 0, 0, 0],
        };
        let next = || {
            heard(&host, |packet| match packet {
                Packet::Input { pad, .. } => Some(pad),
                _ => None,
            })
        };
        guest.step(held(0, 0));
        assert_eq!(next(), Some(held(0, 0)));
        guest.press(held(1, 0));
        assert_eq!(next(), Some(held(1, 0)));
        // Nothing new, or only a stick that trembles: the next frame's turn.
        guest.press(held(1, 0));
        guest.press(held(1, 3));
        assert_eq!(next(), None);
        guest.press(held(0, 3));
        assert_eq!(next(), Some(held(0, 3)));
        Ok(())
    }
}
