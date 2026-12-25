//! The sharing side: runs the game, streams it to every viewer and plays
//! their buttons as players 2, 3, 4…
//!
//! The stream itself ([`ShareHost::send_media`]) only needs a picture and
//! its sound, so any source of pictures can use it; [`ShareHost::step`] and
//! [`ShareHost::send`] connect it to the emulator.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use overlan_lobby::{CAP_REJOIN, FrameRate, HOLD_SEAT, Heard, Listener, Member, NO_PORT, Notice, Room};

use super::HostEncoder;
use super::adpcm;
use super::encoder::{Codec, Encoded, Request, Role};
use super::exact;
use super::input::SeatInput;
use super::ltr::{self, Action};
use super::opus;
use super::preference::{self, Preference, State};
use super::profile::{self, Candidate, Health, Means, Move, Needs, Why};
use super::quality::{self, Quality, Rate};
use super::relay::Played;
use super::scale;
use super::stats::{self, Spread, Timing};
use super::stream::{Kept, Stream, Which};
use super::wire::{self, Binding, Coding, Kind as PictureKind, Packet, Picture};
use crate::debug::Shots;
use crate::libretro::host::Frame;
use crate::libretro::{Core, host};
use crate::nerd::{Hosting, Insight, Kind, Peer};
use crate::pad::Pad;
use crate::session::netsim::Udp;
use crate::session::speed::{self, Rates, SpeedView};
use crate::session::{News, PlayerView, SeatRow, Signal, Status};

/// A viewer silent for this long has left (their seat in the room usually
/// says so much sooner).
const VIEWER_TIMEOUT: Duration = Duration::from_secs(10);
/// A viewer silent for this long has connection trouble.
const VIEWER_UNSTABLE: Duration = Duration::from_secs(2);
/// Key frame requests closer than this are served once.
const KEY_REQUEST_GAP: Duration = Duration::from_millis(300);
/// Notes of a viewer closer than this are not written down.
const NOTE_GAP: Duration = Duration::from_secs(2);
/// Viewers hear from the host at least this often, even while the game
/// shows nothing new (a loading screen), so they know it is still there.
const ALIVE_EVERY: Duration = Duration::from_secs(1);
/// How often the host measures each viewer's ping.
const PING_EVERY: Duration = Duration::from_secs(1);
/// A viewer asks for a missing picture at most this many times: what it may be
/// sent again in a second is never less than that.
const RESEND_TRIES: usize = 4;
/// A viewer's report older than this no longer counts.
const REPORT_FRESH: Duration = Duration::from_secs(3);
/// The lighter stream's bitrate scale at most, while a viewer is on it for its
/// connection (or to save data)...
const LOW_SCALE: f64 = 0.5;
/// ...and while all of them have connections that take more.
const LOW_SCALE_GOOD_LINKS: f64 = 1.0;
/// A viewer that just sat down may take this long to say whether it decodes
/// HEVC: a main stream already in HEVC does not change before. Well over the
/// second after which a viewer still testing its decoder says hello without
/// HEVC, so a slow test does not cost everyone two codec changes.
const HELLO_GRACE: Duration = Duration::from_secs(3);
/// A viewer the host put on the lighter stream for its PC (slow, or no HEVC)
/// stays there at least this long: a PC that keeps changing its mind costs
/// the streams a key picture every few seconds at most, not at every balance.
const RETURN_AFTER: Duration = Duration::from_secs(3);
/// Pictures sent in H.264 while HEVC was asked for (about five seconds) that
/// mean this PC does not make it.
const HEVC_TRY: u32 = 300;
/// The main stream had exact RGB pictures so lately that it may again soon.
const EXACT_LATELY: Duration = Duration::from_secs(10);
/// A viewer whose PC is slow says so every second: silence for this long
/// means it stopped being slow and the news was lost.
const SLOW_FRESH: Duration = Duration::from_secs(5);
/// A frame of the game, in milliseconds (the budget of both encoders).
const FRAME_MS: f64 = 1000.0 / 60.0;
/// Screens show at most this many pictures a second; a game running faster
/// (GameCube at 119.88) gets one picture out of every few sent.
const SCREEN_HZ: f64 = 60.0;
/// A game this much over the screen rate still counts as the screen rate.
const SCREEN_SLACK: f64 = 0.25;
/// How often viewers are reassigned to streams.
const BALANCE_EVERY: Duration = Duration::from_millis(500);
/// After the PC proved unable to encode two streams, the lighter one is not
/// tried again for this long.
const LOW_BAN: Duration = Duration::from_secs(60);
/// Two streams may cost more than the PC has time for this long: one picture
/// held up by something else is not a PC that cannot.
const LOW_OVER: Duration = Duration::from_secs(1);
/// Data fragments per parity fragment in the key picture a viewer that just
/// moved to a stream starts on (at most).
const MOVE_PARITY_GROUP: usize = 3;
/// A lighter stream nobody follows is dropped after this long.
const LOW_IDLE: Duration = Duration::from_secs(5);
/// Key requests this soon after a viewer's first key frame went out may
/// have crossed it on the way: not counted as loss.
const KEY_SETTLE: Duration = Duration::from_secs(1);
/// After exact RGB gives way to H.264, pictures stay on H.264 this many
/// times (half a second at 60 Hz): a noisy scene must not cause repeated
/// key picture bursts. Each further miss in a row doubles the wait, up to
/// [`EXACT_COOLDOWN_MAX`]: a probe costs the game's thread time, and a 3D
/// scene that never fits should not pay for it twice a second.
const EXACT_COOLDOWN: u32 = 30;
const EXACT_COOLDOWN_MAX: u32 = 240;

#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)] // independent facts
struct Viewer {
    /// Where their UDP packets come from (the room tells; they may first
    /// show up from elsewhere, see [`ShareHost::receive`]).
    addr: SocketAddr,
    /// Their seat in the room (their number for the stream and the speeds).
    player: u8,
    /// The controller port their buttons go to (`None`: just watching).
    port: Option<u8>,
    /// They can be told of controller changes ([`overlan_lobby::CAP_REJOIN`]).
    rejoin: bool,
    name: String,
    /// Their accepted controls between emulator samples.
    input: SeatInput,
    /// This seat's challenge: an upgraded viewer echoes it with its
    /// controls, so nothing from a previous occupant of the same address
    /// counts (and it names the seat generation of cached pictures).
    challenge: u64,
    /// How the controls heard from this seat are bound (none heard yet).
    binding: Option<Binding>,
    /// The viewer said goodbye for this seat.
    left: bool,
    seen: Instant,
    ping_ms: Option<u32>,
    /// Their last report: fragments lost per thousand, and when.
    loss: Option<(u16, Instant)>,
    /// Datagrams sent to them again, and since when (counted by the second).
    resent: (usize, Instant),
    /// When the first key frame since they sat down went out: before it
    /// they cannot show anything, and asking for it is no sign of loss.
    keyed: Option<Instant>,
    /// Their seat in the room: closes when they quit.
    seat: Option<Listener>,
    /// They announced they can play Opus sound; until then (and always for a
    /// v0.14.x viewer, which cannot) they get ADPCM.
    opus: bool,
    /// What they announced they can do beyond v0.14.x (see [`wire::CAP_RECOVER`]).
    caps: u8,
    /// When they sat down, until they announced it.
    unheard: Option<Instant>,
    /// Their PC does not keep up: when they last said so, and the number of
    /// the last such news.
    slow: Option<Instant>,
    slow_seq: Option<u8>,
    /// When it last told how its pictures do.
    noted: Option<Instant>,
    /// They are on the lighter stream because of their connection, and why
    /// the host has them there.
    link: bool,
    why: Option<Why>,
    /// The stream they follow, since when, and how well it goes for them.
    stream: Which,
    since: Instant,
    health: Health,
    /// Times they went back to the main stream and struggled again, and when
    /// they last went back.
    strikes: u32,
    returned: Option<Instant>,
    /// Their choice of picture quality and its number (see [`Preference`]),
    /// and what they were last told they get.
    pref: Preference,
    pref_seq: u8,
    told: Option<State>,
    /// How they hold their Wii remote (a style byte, see [`wire::Packet::Remote`])
    /// and the number of that choice; `None` until they or the host say.
    remote: Option<u8>,
    remote_seq: u8,
}

impl Viewer {
    /// Whether they decode HEVC (`None`: they may still say so).
    fn hevc(&self, now: Instant) -> Option<bool> {
        match self.unheard {
            Some(since) if now.duration_since(since) < HELLO_GRACE => None,
            _ => Some(self.caps & wire::CAP_HEVC != 0),
        }
    }

    /// Whether their PC is too slow for the main stream.
    fn slow(&self, now: Instant) -> bool {
        // (Not heard at all: nothing changed.)
        self.slow
            .is_some_and(|said| self.seen.saturating_duration_since(said) < SLOW_FRESH)
            || (self.slow.is_some() && now.duration_since(self.seen) >= VIEWER_UNSTABLE)
    }
}

/// What a viewer asked for and gets, for the host's menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewerQuality {
    pub(crate) player: u8,
    pub(crate) name: String,
    pub(crate) pref: Preference,
    pub(crate) stream: Which,
    /// Why the host put it on the lighter one, if it did.
    pub(crate) why: Option<Why>,
    /// The viewer can choose (v0.15.0 and older ones cannot).
    pub(crate) supported: bool,
}

/// A shared game.
#[derive(Debug)]
pub(crate) struct ShareHost {
    room: Room,
    socket: Udp,
    viewers: Vec<Viewer>,
    /// The game plays Wii remotes and each viewer may choose how theirs is held.
    remotes: bool,
    /// The main stream and the lighter one (see [`Which`]).
    streams: [Stream; 2],
    /// Whether the lighter stream is in use, and since when it has had no
    /// viewer; it is not started again before `low_banned`.
    low_empty: Option<Instant>,
    low_banned: Option<Instant>,
    /// The part of a picture's time both streams may take.
    budget: f64,
    /// Since when both streams together cost too much.
    low_over: Option<Instant>,
    /// Times it was tried and the PC could not keep up.
    low_bans: u32,
    /// The last time viewers were reassigned to streams.
    last_balance: Option<Instant>,
    /// Pixels of the last picture in the lighter stream (to guess what
    /// encoding costs).
    low_pixels: u32,
    /// The last picture scaled down for it.
    scaled: Frame,
    /// Pictures debug mode keeps.
    shots: Shots,
    /// Pictures sent in H.264 since HEVC was asked for (see [`HEVC_TRY`]).
    hevc_tries: u32,
    /// When the last exact RGB picture went out.
    last_exact: Option<Instant>,
    frame: u32,
    /// Frames run, to send every other one at low quality.
    shown: u32,
    /// The speed of the game the pictures come from (pictures a second; 0:
    /// not known), to send no more than a screen can show.
    source_fps: f64,
    /// Pictures a shared program showed, and since when (see
    /// [`ShareHost::saw_picture`]).
    source_seen: Option<(u32, Instant)>,
    audio: adpcm::Encoder,
    audio_seq: u32,
    /// Opus sound, for the viewers that can play it (none: it was not
    /// started, or could not be).
    opus: Option<opus::Sender>,
    last_alive: Option<Instant>,
    last_ping: Option<Instant>,
    epoch: Instant,
    /// Controller ports the game is set up for.
    ports: usize,
    name: String,
    /// The controller port of each viewer that left a moment ago, for when
    /// they come back to the seat held for them (by seat number).
    kept: Vec<Left>,
    news: Vec<News>,
    figures: Figures,
    /// The same counts since the start (the advanced panel).
    totals: Hosting,
    /// How fast the host's game runs.
    own_rate: Option<FrameRate>,
    /// How many pictures a second each viewer shows (by player number).
    rates: Rates,
    /// Wall-time budget an exact RGB probe may spend before H.264 takes over.
    probe_limit: Duration,
    /// Pictures to stay on H.264 before trying exact RGB again.
    exact_cooldown: u32,
    /// Exact RGB probes that failed in a row.
    exact_misses: u32,
    /// An exact RGB picture went out: the next H.264 one is a key picture.
    exact_idr: bool,
    /// Whether viewers need to hear who is in the room again.
    roster_dirty: bool,
    /// The players of a game played elsewhere that this screen only shows
    /// (see [`ShareHost::show_game`]): what viewers are told instead of the
    /// room's own seats.
    game: Option<Played>,
    /// Pictures sent since `stream_since`, and the pictures a second the
    /// stream had over the last [`speed::REPORT_EVERY`]: what a viewer can
    /// show at most.
    stream: (u32, Instant, Option<f64>),
}

/// A viewer that left, and the controller port it had.
#[derive(Debug)]
struct Left {
    player: u8,
    port: Option<u8>,
    name: String,
    at: Instant,
}

/// Takes the controller port kept for seat `player` out of `kept`, if its
/// player is the one who comes back; `otherwise` when nothing is kept for them.
fn kept_port(
    kept: &mut Vec<Left>,
    player: u8,
    name: &str,
    now: Instant,
    otherwise: Option<u8>,
) -> Option<u8> {
    // The room gives the seat to anybody once it no longer holds it, and to a
    // friend who finds no other when its player left on purpose.
    kept.retain(|left| now.duration_since(left.at) < HOLD_SEAT);
    match kept.iter().position(|left| left.player == player) {
        Some(at) => {
            let left = kept.swap_remove(at);
            if left.name == name { left.port } else { otherwise }
        }
        None => otherwise,
    }
}

/// What the host logs every [`stats::EVERY`].
#[derive(Debug)]
struct Figures {
    since: Instant,
    pictures: u32,
    keys: u32,
    /// Pictures sent as exact RGB, and exact probes that fell back to H.264.
    exact: u32,
    fallbacks: u32,
    key_requests: u32,
    recover_requests: u32,
    recoveries: u32,
    /// Viewers moved between the main and the lower stream.
    moves: u32,
    /// Largest picture of any kind, of a key picture, of a recovery (bytes).
    biggest: usize,
    biggest_key: usize,
    biggest_recovery: usize,
    nacks: u32,
    /// Fragments sent again.
    resent: u32,
    /// Bytes sent to all viewers (pictures, sound and the rest).
    bytes: u64,
    /// Of which sound.
    audio_bytes: u64,
    encode: Timing,
    /// Viewer controls: from being read there to being played here (only
    /// meaningful when both clocks agree, as in tests on one PC).
    input: Spread,
    parity_group: usize,
}

impl Figures {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            pictures: 0,
            keys: 0,
            exact: 0,
            fallbacks: 0,
            key_requests: 0,
            recover_requests: 0,
            recoveries: 0,
            moves: 0,
            biggest: 0,
            biggest_key: 0,
            biggest_recovery: 0,
            nacks: 0,
            resent: 0,
            bytes: 0,
            audio_bytes: 0,
            encode: Timing::default(),
            input: Spread::default(),
            parity_group: 0,
        }
    }
}

/// Whether a viewer that announced `caps` gets Opus: it must say it can play it
/// (a v0.14.x viewer says nothing) and this host must have an Opus encoder.
/// Send one picture out of this many for a game running at `fps` (0: not
/// known): screens show 60 a second, so a game at 120 sends every other one
/// and the encoder, the link and the viewers do half the work for the same
/// picture on screen.
fn thin_by(fps: f64) -> u32 {
    if !fps.is_finite() || fps <= SCREEN_HZ {
        return 1;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a small positive ratio
    let every = (fps / SCREEN_HZ - SCREEN_SLACK).ceil().max(1.0) as u32;
    every.min(4)
}

/// How many pictures stay on H.264 after `misses` earlier failed probes in a
/// row (and this one).
fn exact_cooldown(misses: u32) -> u32 {
    (EXACT_COOLDOWN << misses.min(3)).min(EXACT_COOLDOWN_MAX)
}

/// What a picture of `frame` looks like on the wire: its size (`mask`ed) and
/// its display aspect ratio (`aspect`, 0 when its pixels are square).
fn picture_of(frame: &Frame, aspect: f32, mask: u32) -> Picture {
    let aspect = if aspect > 0.0 {
        aspect
    } else {
        #[allow(clippy::cast_precision_loss)] // picture sizes are small
        let ratio = frame.width as f32 / frame.height.max(1) as f32;
        ratio
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a small positive ratio
    let picture = Picture {
        width: u16::try_from(frame.width & mask).unwrap_or(u16::MAX),
        height: u16::try_from(frame.height & mask).unwrap_or(u16::MAX),
        aspect_milli: (aspect * 1000.0).round() as u16,
    };
    picture
}

fn plays_opus(caps: u8, host_has_opus: bool) -> bool {
    caps & wire::CAP_OPUS != 0 && host_has_opus
}

/// The Opus sender, unless it cannot start or the test knob `OVERLAN_PLAY_SHARE_ADPCM`
/// asks for the old sound only.
fn new_opus() -> Option<opus::Sender> {
    if std::env::var_os("OVERLAN_PLAY_SHARE_ADPCM").is_some() {
        return None;
    }
    // Test knob: the frame length in milliseconds.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a few hundred samples
    let frame = std::env::var("OVERLAN_PLAY_OPUS_MS")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .map_or(opus::FRAME, |ms| (ms * 48.0).max(0.0) as usize);
    let made = if frame == opus::FRAME {
        opus::Sender::new()
    } else {
        opus::Sender::with_frame(frame)
    };
    match made {
        Ok(sender) => Some(sender),
        Err(error) => {
            tracing::warn!(%error, "no Opus sound, using the old one");
            None
        }
    }
}

impl ShareHost {
    /// Shares the game through `room`, sending from UDP `port`.
    pub(crate) fn start(room: Room, port: u16, quality: Quality, name: &str) -> Result<Self> {
        let socket =
            UdpSocket::bind(("0.0.0.0", port)).with_context(|| format!("cannot use UDP port {port}"))?;
        super::roomy(&socket);
        socket.set_nonblocking(true)?;
        let socket = Udp::new(socket);
        tracing::info!(port, ?quality, "sharing the screen");
        Ok(Self {
            room,
            socket,
            viewers: Vec::new(),
            streams: [Stream::new(quality), Stream::new(Quality::Auto)],
            low_empty: None,
            low_banned: None,
            budget: profile::BUDGET,
            low_over: None,
            low_bans: 0,
            last_balance: None,
            remotes: false,
            low_pixels: 0,
            scaled: Frame::default(),
            shots: Shots::default(),
            hevc_tries: 0,
            last_exact: None,
            frame: 0,
            shown: 0,
            source_fps: 0.0,
            source_seen: None,
            audio: adpcm::Encoder::default(),
            audio_seq: 0,
            opus: new_opus(),
            last_alive: None,
            last_ping: None,
            epoch: Instant::now(),
            ports: 0,
            kept: Vec::new(),
            name: name.to_owned(),
            news: Vec::new(),
            figures: Figures::new(Instant::now()),
            totals: Hosting::default(),
            own_rate: None,
            rates: Rates::default(),
            probe_limit: exact::PROBE_LIMIT,
            exact_cooldown: 0,
            exact_misses: 0,
            exact_idr: false,
            roster_dirty: false,
            game: None,
            stream: (0, Instant::now(), None),
        })
    }

    /// Changes the picture quality.
    pub(crate) fn set_quality(&mut self, quality: Quality) {
        if quality != self.streams[0].rate.quality() {
            tracing::info!(?quality, "shared picture quality changed");
            self.streams[0].rate = Rate::new(quality);
            // Viewers see it at once, and a lighter stream that the new
            // quality makes pointless (or possible) is settled now.
            self.last_balance = None;
            self.tell_all(true);
        }
    }

    /// Bounds the exact RGB probe (tests replace the wall-clock deadline
    /// with a deterministic budget).
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn set_probe_limit(&mut self, limit: Duration) {
        self.probe_limit = limit;
    }

    /// The game plays Wii remotes: tells viewers they may choose how theirs
    /// is held.
    pub(crate) fn offer_remotes(&mut self) {
        self.remotes = true;
    }

    /// The Wii remote style (a byte) each viewer holds on its controller port,
    /// for the viewers that chose one.
    pub(crate) fn viewer_remotes(&self) -> Vec<(u8, u8)> {
        self.viewers
            .iter()
            .filter_map(|v| Some((v.port?, v.remote?)))
            .collect()
    }

    /// The host holds the remote of the viewer on `port` another way: the
    /// viewer is told, and its menu follows.
    pub(crate) fn set_viewer_remote(&mut self, port: u8, style: u8) {
        let Some(viewer) = self.viewers.iter_mut().find(|v| v.port == Some(port)) else {
            return;
        };
        if viewer.remote == Some(style) {
            return;
        }
        viewer.remote = Some(style);
        viewer.remote_seq = viewer.remote_seq.wrapping_add(1);
        let answer = Packet::Remote {
            style,
            seq: viewer.remote_seq,
        };
        let _ = self.socket.send_to(&answer.encode(), viewer.addr);
    }

    /// What each viewer gets, for the host's menu (by player number).
    pub(crate) fn viewer_qualities(&self) -> Vec<ViewerQuality> {
        let mut views: Vec<ViewerQuality> = self
            .viewers
            .iter()
            .map(|v| ViewerQuality {
                player: v.player,
                name: v.name.clone(),
                pref: v.pref,
                stream: v.stream,
                why: v.why,
                supported: v.caps & wire::CAP_QUALITY != 0,
            })
            .collect();
        views.sort_by_key(|v| v.player);
        views
    }

    /// What `viewer` gets, as the host holds it.
    fn state_of(&self, viewer: &Viewer) -> State {
        State {
            pref: viewer.pref,
            seq: viewer.pref_seq,
            stream: viewer.stream,
            quality: self.streams[0].rate.quality(),
            // The lighter stream was asked for and the viewer is on the main
            // one for want of it (nothing is lacking when the host's own
            // quality is already the light one).
            limited: viewer.pref == Preference::Saver
                && viewer.stream != Which::Low
                && self.streams[0].rate.quality() != Quality::Low,
            why: viewer.why,
        }
    }

    /// Tells viewer `index` what it gets when that changed (or `force`d), if
    /// it can read it.
    fn tell(&mut self, index: usize, force: bool) {
        let state = self.state_of(&self.viewers[index]);
        let viewer = &mut self.viewers[index];
        if viewer.caps & wire::CAP_QUALITY == 0 || (!force && viewer.told == Some(state)) {
            return;
        }
        viewer.told = Some(state);
        let _ = self.socket.send_to(&state.packet().encode(), viewer.addr);
    }

    fn tell_all(&mut self, force: bool) {
        for index in 0..self.viewers.len() {
            self.tell(index, force);
            if force {
                self.remind_remote(index);
            }
        }
    }

    /// Says again how viewer `index`'s Wii remote is held (a viewer that
    /// joined, or missed an answer, learns it here).
    fn remind_remote(&self, index: usize) {
        let viewer = &self.viewers[index];
        if let Some(style) = viewer.remote
            && viewer.caps & wire::CAP_REMOTE != 0
        {
            let packet = Packet::Remote {
                style,
                seq: viewer.remote_seq,
            };
            let _ = self.socket.send_to(&packet.encode(), viewer.addr);
        }
    }

    /// Puts viewer `index` on the stream its choice calls for, now (a lighter
    /// stream starts from a key picture on the next frame).
    fn apply_preference(&mut self, index: usize, now: Instant) {
        let viewer = &self.viewers[index];
        let (player, pref, stream) = (viewer.player, viewer.pref, viewer.stream);
        let can_follow = viewer.caps & wire::CAP_PROFILES != 0;
        let allowed = can_follow && self.low_allowed(now);
        let to = match preference::wanted_stream(pref, allowed) {
            Some((to, _)) => to,
            // The automatic choice: the lighter stream was the viewer's own
            // wish, so it leaves it now; the balance moves it again if its
            // link needs that.
            None => Which::Main,
        };
        // Choosing is not struggling: the automatic hold starts afresh.
        self.viewers[index].strikes = 0;
        if to != stream {
            self.move_viewer(player, to, None, now);
        }
        // Other reasons for either stream count again with the next picture.
        self.last_balance = None;
        self.tell(index, true);
    }

    /// Runs one frame of the game with the host's and every viewer's
    /// controls.
    pub(crate) fn step(&mut self, core: &mut Core, local: Pad) {
        let ports = self.poll();
        if ports != self.ports {
            self.ports = ports;
            core.prepare_players(ports);
        }
        let pads = self.pads();
        host::with(|h| {
            h.inputs = [Pad::default(); host::MAX_PORTS];
            h.inputs[0] = local;
            for (player, pad) in pads {
                if let Some(slot) = h.inputs.get_mut(usize::from(player.saturating_sub(1))) {
                    *slot = pad;
                }
            }
        });
        core.run();
    }

    /// The buttons of the screen's one viewer, for a game played elsewhere
    /// (see `session::Helper`; the game does not run here, so [`step`](Self::step)
    /// is not used): follows the room and the viewer's packets first. Neutral
    /// while no viewer is there or it is out of reach.
    pub(crate) fn viewer_pad(&mut self) -> Pad {
        self.poll();
        let played = wire::wall_ms();
        let now = Instant::now();
        let Some(viewer) = self.viewers.iter_mut().find(|v| v.port.is_some()) else {
            return Pad::default();
        };
        let (pad, stamp) = viewer.input.sample();
        if let Some(stamp) = stamp {
            self.figures.input.add(f64::from(played.wrapping_sub(stamp)));
        }
        if now.duration_since(viewer.seen) >= VIEWER_UNSTABLE {
            Pad::default()
        } else {
            pad
        }
    }

    /// How many viewers are here.
    pub(crate) fn viewer_count(&self) -> usize {
        self.viewers.len()
    }

    /// Tells viewers who plays the game this screen shows, when it is played
    /// elsewhere: `view` is its players as the one playing it sees them.
    pub(crate) fn show_game(&mut self, view: &[PlayerView]) {
        let played = Played::of(view);
        if played == self.game {
            return;
        }
        self.game = played;
        self.roster_dirty = true;
        self.tell_ports();
    }

    /// Follows the room and the viewers' packets; returns the controller
    /// ports needed (enough for the highest seat taken).
    pub(crate) fn poll(&mut self) -> usize {
        let now = Instant::now();
        self.seat_newcomers(now);
        self.receive(now);
        self.drop_leavers(now);
        if self.roster_dirty {
            self.send_roster();
            self.roster_dirty = false;
        }
        self.relay_speeds(now);
        self.viewers
            .iter()
            .filter_map(|v| v.port.map(|port| usize::from(port) + 1))
            .max()
            .unwrap_or(1)
            .max(2)
    }

    /// The game is another program (a Switch emulator): encoding holds nothing
    /// up, so two streams may take more time.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn game_runs_apart(&mut self) {
        self.budget = profile::BUDGET_APART;
    }

    /// Whether a viewer waits for a key frame (a picture source that only
    /// sends changes should then send its last picture again).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn wants_key(&self) -> bool {
        Which::BOTH
            .into_iter()
            .any(|which| self.streams[which.index()].key && self.followed(which))
    }

    /// Whether any viewer follows stream `which`.
    fn followed(&self, which: Which) -> bool {
        self.viewers.iter().any(|v| v.stream == which)
    }

    /// The shared program showed a new picture: how many come a second tells how
    /// many of them to send (see [`thin_by`]). A core says its speed itself.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn saw_picture(&mut self, now: Instant) {
        let (seen, since) = self.source_seen.get_or_insert((0, now));
        let elapsed = now.duration_since(*since);
        if elapsed >= Duration::from_secs(1) {
            self.source_fps = f64::from(*seen) / elapsed.as_secs_f64();
            self.source_seen = Some((1, now));
        } else {
            *seen += 1;
        }
    }

    /// Every viewer's controls by player number, about to be played.
    pub(crate) fn pads(&mut self) -> Vec<(u8, Pad)> {
        self.sample_pads(None)
    }

    /// An external bridge can overwrite controls between emulator reads.
    /// Supply the publication instant there to hold brief digital pulses.
    pub(crate) fn sample_pads(&mut self, external: Option<Instant>) -> Vec<(u8, Pad)> {
        let played = wire::wall_ms();
        let now = Instant::now();
        let mut pads = Vec::with_capacity(self.viewers.len());
        for viewer in &mut self.viewers {
            let (pad, stamp) = match external {
                Some(at) => viewer.input.external(at),
                None => viewer.input.sample(),
            };
            if let Some(stamp) = stamp {
                self.figures.input.add(f64::from(played.wrapping_sub(stamp)));
            }
            // A viewer out of reach is not holding its last buttons down.
            let silent = now.duration_since(viewer.seen) >= VIEWER_UNSTABLE;
            if let Some(port) = viewer.port {
                pads.push((port + 1, if silent { Pad::default() } else { pad }));
            }
        }
        pads
    }

    fn seat_newcomers(&mut self, now: Instant) {
        while let Some(guest) = self.room.guest() {
            let name = if guest.name.is_empty() {
                crate::i18n::tn(crate::i18n::Key::DefaultPlayerName, guest.player)
            } else {
                guest.name.clone()
            };
            tracing::info!(viewer = %guest.udp, player = guest.player, %name, "a viewer joined");
            let seat = Listener::new(guest.stream)
                .map_err(|error| tracing::warn!(%error, "cannot keep the viewer's seat"))
                .ok();
            // A viewer whose connection dropped and came back before the host
            // noticed (the room hands it its own seat again) keeps its controller.
            let carried = self
                .viewers
                .iter()
                .find(|v| v.player == guest.player)
                .map(|v| v.port);
            self.viewers.retain(|v| v.player != guest.player);
            // A viewer's port is fixed, so one that reconnects before its old
            // seat closed has the same address: the old seat must not catch
            // its packets. `drop_leavers` then frees the old player number.
            for stale in self.viewers.iter_mut().filter(|v| v.addr == guest.udp) {
                stale.left = true;
            }
            self.news.push(News::Joined(name.clone()));
            let usual = carried.unwrap_or(Some(guest.player - 1));
            let mut port = kept_port(&mut self.kept, guest.player, &name, now, usual);
            // The host may have given that controller to somebody else since.
            let taken = |port: u8| self.viewers.iter().any(|v| !v.left && v.port == Some(port));
            if port.is_some_and(taken) {
                port = (1..u8::MAX).find(|&free| !taken(free));
            }
            let rejoin = guest.caps & CAP_REJOIN != 0;
            self.viewers.push(Viewer {
                addr: guest.udp,
                player: guest.player,
                port,
                rejoin,
                name,
                input: SeatInput::default(),
                challenge: rand::random(),
                binding: None,
                left: false,
                seen: now,
                ping_ms: None,
                loss: None,
                resent: (0, now),
                keyed: None,
                seat,
                opus: false,
                caps: 0,
                unheard: Some(now),
                slow: None,
                slow_seq: None,
                noted: None,
                link: false,
                why: None,
                stream: Which::Main,
                since: now,
                health: Health::new(now),
                strikes: 0,
                returned: None,
                pref: Preference::Auto,
                pref_seq: 0,
                told: None,
                remote: None,
                remote_seq: 0,
            });
            // A newcomer starts on the main stream, from a key picture.
            self.streams[0].key = true;
            self.roster_dirty = true;
            // Everyone learns the newcomer's controller, so nobody keeps the
            // one the seat's previous player had.
            self.tell_ports();
        }
    }

    fn drop_leavers(&mut self, now: Instant) {
        let mut left = Vec::new();
        let rates = &mut self.rates;
        let mut held_back = false;
        self.viewers.retain_mut(|v| {
            let mut quit = v.left;
            if let Some(seat) = &v.seat {
                while let Some(heard) = seat.next() {
                    match heard {
                        Heard::Gone => {
                            quit = true;
                            break;
                        }
                        // Only the viewer's own counts: it speaks for nobody else.
                        Heard::Rates(heard) => {
                            let own: Vec<FrameRate> =
                                heard.into_iter().filter(|r| r.player == v.player).collect();
                            rates.hear(&own, 1, now);
                        }
                        Heard::Notice(_) => {}
                    }
                }
            }
            let silent = now.duration_since(v.seen) >= VIEWER_TIMEOUT;
            if quit || silent {
                tracing::info!(viewer = %v.addr, quit, "a viewer left");
                held_back |= v.stream == Which::Main && v.health.struggling(now);
                left.push((v.player, v.port, v.name.clone(), v.addr, v.left));
                return false;
            }
            true
        });
        if held_back && self.followed(Which::Main) {
            self.streams[0].rate.start_over(now);
        }
        for (player, port, name, addr, on_purpose) in left {
            self.kept.retain(|left| left.player != player);
            if self.viewers.iter().any(|v| v.addr == addr) {
                // They are back in another seat: nobody to keep this one for.
                self.room.release(player);
            } else {
                if on_purpose {
                    self.room.release_left(player);
                } else {
                    self.room.release_held(player);
                }
                self.kept.push(Left {
                    player,
                    port,
                    name: name.clone(),
                    at: now,
                });
            }
            self.rates.forget(player);
            self.news.push(News::Left(name));
            self.roster_dirty = true;
        }
    }

    /// Tells upgraded viewers who is playing, so their player list shows
    /// every friend and not just the host and themselves.
    fn send_roster(&mut self) {
        let players = self.game.as_ref().map_or_else(
            || {
                let mut players = vec![Member {
                    player: 1,
                    name: self.name.clone(),
                    screen: false,
                }];
                let mut members: Vec<Member> = self
                    .viewers
                    .iter()
                    .map(|v| Member {
                        player: v.player,
                        name: v.name.clone(),
                        screen: false,
                    })
                    .collect();
                members.sort_by_key(|member| member.player);
                players.extend(members);
                players
            },
            |game| game.members.clone(),
        );
        let notice = Notice::Roster {
            players,
            // Viewers only read the names; the room's size is not told here.
            max_players: 0,
        };
        for viewer in &mut self.viewers {
            if !matches!(viewer.binding, Some(Binding::Bound { .. })) {
                continue;
            }
            let Some(seat) = &mut viewer.seat else {
                continue;
            };
            if let Err(error) = seat.send(&notice) {
                tracing::debug!(%error, player = viewer.player, "cannot tell a viewer who is in the room");
            }
        }
    }

    /// Once a second, tells every viewer how fast everyone goes: the host's
    /// game, and the pictures a second each viewer shows next to what the
    /// stream sends (their normal rate).
    fn relay_speeds(&mut self, now: Instant) {
        let (sent, since, _) = self.stream;
        let elapsed = now.duration_since(since);
        if elapsed < speed::REPORT_EVERY {
            return;
        }
        let stream = f64::from(sent) / elapsed.as_secs_f64();
        self.stream = (0, now, Some(stream));
        let mut rates: Vec<FrameRate> = self.own_rate.into_iter().collect();
        rates.extend(self.viewers.iter().filter_map(|v| {
            let rate = self.rates.get(v.player, now)?;
            Some(FrameRate::new(v.player, rate.fps(), stream))
        }));
        for viewer in &self.viewers {
            if let Some(seat) = &viewer.seat {
                // Each viewer also learns what the stream sends, for its own
                // line, before it has told its own speed.
                let mut theirs = rates.clone();
                if !theirs.iter().any(|r| r.player == viewer.player) {
                    theirs.push(FrameRate::new(viewer.player, 0.0, stream));
                }
                seat.report(theirs);
            }
        }
    }

    /// How fast the host's game runs, told to the viewers with the next
    /// [`ShareHost::poll`].
    pub(crate) fn report_speed(&mut self, fps: Option<f64>, nominal: f64) {
        self.own_rate = fps.map(|fps| FrameRate::new(1, fps, nominal));
    }

    /// The host's speed and each viewer's.
    pub(crate) fn speeds(&self) -> Vec<SpeedView> {
        let now = Instant::now();
        let stream = self.stream.2;
        let mut viewers: Vec<&Viewer> = self.viewers.iter().collect();
        viewers.sort_by_key(|v| v.player);
        let mut speeds = vec![SpeedView::own(1, &self.name, self.own_rate)];
        speeds.extend(viewers.into_iter().map(|v| {
            let rate = self.rates.get(v.player, now);
            SpeedView::new(
                usize::from(v.player),
                &v.name,
                false,
                rate.map(|r| r.fps()),
                stream,
            )
        }));
        speeds
    }

    /// Streams the frame that just ran, and its `sound`, to every viewer.
    pub(crate) fn send(&mut self, core: &Core, sound: &[i16]) -> Result<()> {
        let aspect = core.av.geometry.aspect_ratio;
        let sample_rate = core.av.timing.sample_rate;
        self.source_fps = core.av.timing.fps;
        host::with(|h| self.send_media(Some((&h.frame, aspect)), sample_rate, sound))
    }

    /// Streams a new `picture` (with its display aspect ratio, 0 when its
    /// pixels are square), if there is one, and `sound` to every viewer.
    pub(crate) fn send_media(
        &mut self,
        picture: Option<(&Frame, f32)>,
        sample_rate: f64,
        sound: &[i16],
    ) -> Result<()> {
        if self.viewers.is_empty() {
            return Ok(());
        }
        // The sound first: it is small, and encoding the picture takes
        // longer than the sound should wait.
        self.send_sound(sample_rate, sound);
        if let Some((frame, aspect)) = picture {
            self.shown = self.shown.wrapping_add(1);
            let every = self.send_every() * thin_by(self.source_fps);
            if self.shown.is_multiple_of(every) || self.wants_key() {
                self.send_picture(frame, aspect)?;
            }
        }
        let now = Instant::now();
        if self
            .last_alive
            .is_none_or(|t| now.duration_since(t) >= ALIVE_EVERY)
        {
            self.last_alive = Some(now);
            let caps = self.caps();
            self.broadcast(&Packet::Hello { caps }.encode());
            self.tell_all(true);
        }
        if self.last_ping.is_none_or(|t| now.duration_since(t) >= PING_EVERY) {
            self.last_ping = Some(now);
            let stamp = self.stamp(now);
            self.broadcast(&Packet::Ping { stamp }.encode());
        }
        self.log_figures(now);
        Ok(())
    }

    fn log_figures(&mut self, now: Instant) {
        let figures = &self.figures;
        if !stats::due(figures.since, now) {
            return;
        }
        let pings: Vec<Option<u32>> = self.viewers.iter().map(|v| v.ping_ms).collect();
        let losses: Vec<Option<u16>> = self.viewers.iter().map(|v| v.loss.map(|l| l.0)).collect();
        tracing::info!(
            pictures = figures.pictures,
            keys = figures.keys,
            exact_rgb = figures.exact,
            rgb_fallbacks = figures.fallbacks,
            key_requests = figures.key_requests,
            recover_requests = figures.recover_requests,
            recoveries = figures.recoveries,
            moves = figures.moves,
            biggest_kb = figures.biggest / 1024,
            biggest_key_kb = figures.biggest_key / 1024,
            biggest_recovery_kb = figures.biggest_recovery / 1024,
            low_viewers = self.viewers.iter().filter(|v| v.stream == Which::Low).count(),
            nacks = figures.nacks,
            resent = figures.resent,
            kbps = stats::kbps(figures.bytes, figures.since, now),
            audio_kbps = stats::kbps(figures.audio_bytes, figures.since, now),
            opus_viewers = self.viewers.iter().filter(|v| v.opus).count(),
            encode_ms = figures.encode.show(),
            encoder = self.streams[0].encoder.as_ref().map_or("-", HostEncoder::label),
            codec = ?self.streams[0].codec,
            low_encode_ms = format!("{:.1}", self.streams[1].encode_ms()),
            input_ms = figures.input.show(),
            parity_group = figures.parity_group,
            scale = format!("{:.2}", self.streams[0].rate.current()),
            low_scale = format!("{:.2}", self.streams[1].rate.current()),
            ?pings,
            ?losses,
            "share host figures"
        );
        self.figures = Figures::new(now);
    }

    /// Milliseconds since sharing started (ping stamps).
    fn stamp(&self, now: Instant) -> u32 {
        u32::try_from(now.duration_since(self.epoch).as_millis()).unwrap_or(u32::MAX)
    }

    #[allow(clippy::too_many_lines)] // one arm per kind of packet
    fn receive(&mut self, now: Instant) {
        let mut buffer = [0u8; 2048];
        loop {
            let (len, from) = match self.socket.recv_from(&mut buffer) {
                Ok(received) => received,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return,
                // A viewer's port was closed (Windows reports it here).
                Err(_) => continue,
            };
            let stamp_now = self.stamp(now);
            let Some(packet) = Packet::decode(&buffer[..len]) else {
                continue;
            };
            let Some(index) = self.viewers.iter().position(|v| v.addr == from && !v.left) else {
                continue; // only seated players are heard
            };
            // The seat's own packets: controls are bound to this seat, and
            // only a goodbye for it counts.
            match packet {
                Packet::Input {
                    binding: Binding::Offer(client),
                    ..
                } => {
                    self.receive_offer(index, from, client, now);
                    continue;
                }
                Packet::Input {
                    binding: Binding::Bound { client, seat },
                    seq,
                    pad,
                    stamp,
                } => {
                    self.receive_bound(index, from, client, seat, seq, pad, stamp, now);
                    continue;
                }
                Packet::Input {
                    binding: Binding::Legacy,
                    seq,
                    pad,
                    stamp,
                } => {
                    self.receive_legacy(index, seq, pad, stamp, now);
                    continue;
                }
                Packet::Leave { seat } => {
                    let viewer = &mut self.viewers[index];
                    if seat == viewer.challenge {
                        viewer.seen = now;
                        viewer.left = true;
                    }
                    continue;
                }
                // A previous occupant's untagged goodbye may still be in
                // flight. Until we see legacy input, rely on the room seat.
                Packet::Bye => {
                    let viewer = &mut self.viewers[index];
                    if viewer.binding == Some(Binding::Legacy) {
                        viewer.seen = now;
                        viewer.left = true;
                    }
                    continue;
                }
                _ => {}
            }
            self.viewers[index].seen = now;
            let packet = Some(packet);
            let viewer_counts = matches!(
                packet,
                Some(Packet::KeyRequest | Packet::Recover { .. } | Packet::Report { .. })
            ) && self.speaks_for_stream(index, now);
            let mut apply = None;
            let viewer = &mut self.viewers[index];
            match packet {
                Some(Packet::KeyRequest) => {
                    self.figures.key_requests += 1;
                    self.totals.key_requests += 1;
                    let which = viewer.stream;
                    let stream = &mut self.streams[which.index()];
                    if stream
                        .last_key
                        .is_none_or(|t| now.duration_since(t) > KEY_REQUEST_GAP)
                    {
                        stream.key = true;
                        // A picture lost for good (not the first one a new
                        // viewer waits for): the network may be struggling.
                        if viewer
                            .keyed
                            .is_some_and(|sent| now.duration_since(sent) > KEY_SETTLE)
                        {
                            viewer.health.trouble(now);
                            if viewer_counts {
                                stream.rate.loss(now);
                            }
                        }
                    }
                }
                Some(Packet::Recover { newest }) => {
                    self.figures.recover_requests += 1;
                    let which = viewer.stream;
                    let stream = &mut self.streams[which.index()];
                    // A recovery already on its way (sent after what the
                    // viewer has heard of) is what it is waiting for.
                    let served = stream
                        .last_recovery
                        .is_some_and(|sent| newest < sent && self.frame.wrapping_sub(sent) < 30);
                    if !served {
                        stream.recover = true;
                        if viewer
                            .keyed
                            .is_some_and(|sent| now.duration_since(sent) > KEY_SETTLE)
                        {
                            viewer.health.trouble(now);
                            if viewer_counts {
                                stream.rate.loss(now);
                            }
                        }
                    }
                }
                Some(Packet::LtrMark { frame, idr, num }) => {
                    let player = viewer.player;
                    self.streams[viewer.stream.index()]
                        .gate
                        .hear(player, ltr::Mark { frame, idr, num }, now);
                }
                Some(Packet::Nack { frame, missing }) => {
                    self.figures.nacks += 1;
                    self.totals.nacks += 1;
                    // On a full connection copies only add to the queue;
                    // the viewer skips to a key frame instead.
                    if !self.streams[viewer.stream.index()].rate.congested(now) {
                        self.resend(index, frame, &missing, now);
                    }
                }
                Some(Packet::Report {
                    loss_permille,
                    queued_ms,
                }) => {
                    viewer.loss = Some((loss_permille, now));
                    viewer.health.report(loss_permille, queued_ms, now);
                    // A viewer judged on its own does not drag the stream it
                    // shares down while others do fine; it moves instead.
                    if viewer_counts {
                        self.streams[viewer.stream.index()]
                            .rate
                            .report(loss_permille, queued_ms, now);
                    }
                }
                Some(Packet::Note { text }) => {
                    // From another PC: one line, and not too often.
                    if viewer.noted.is_none_or(|t| now.duration_since(t) >= NOTE_GAP) {
                        viewer.noted = Some(now);
                        let text: String = text.chars().filter(|c| !c.is_control()).collect();
                        tracing::info!(viewer = viewer.name, "at the viewer: {text}");
                    }
                }
                Some(Packet::Ping { stamp }) => {
                    let _ = self.socket.send_to(&Packet::Pong { stamp }.encode(), from);
                }
                Some(Packet::Hello { caps }) => {
                    viewer.opus = plays_opus(caps, self.opus.is_some());
                    viewer.caps = caps;
                    viewer.unheard = None;
                }
                Some(Packet::PcSlow { slow, seq }) => {
                    // Old news may come late: numbers go up (and wrap).
                    let old = viewer
                        .slow_seq
                        .is_some_and(|last| last.wrapping_sub(seq).wrapping_sub(1) < 127);
                    if !old {
                        viewer.slow = slow.then_some(now);
                        if viewer.slow_seq.replace(seq) != Some(seq) {
                            tracing::info!(
                                player = viewer.player,
                                slow,
                                "a viewer's PC says how it keeps up"
                            );
                            self.last_balance = None;
                        }
                    }
                }
                Some(Packet::Prefer { pref, seq }) => {
                    let pref = Preference::from_byte(pref);
                    // Whoever asks can read the answer.
                    viewer.caps |= wire::CAP_QUALITY;
                    apply = Some((index, viewer.pref != pref));
                    viewer.pref = pref;
                    viewer.pref_seq = seq;
                }
                Some(Packet::Remote { style, seq }) if self.remotes => {
                    viewer.caps |= wire::CAP_REMOTE;
                    // A number already heard is a repeat, not a new choice.
                    if viewer.remote.is_none() || viewer.remote_seq != seq {
                        viewer.remote = Some(style);
                        viewer.remote_seq = seq;
                        tracing::info!(
                            player = viewer.player,
                            style,
                            "a viewer chose how to hold its Wii remote"
                        );
                    }
                    let answer = Packet::Remote {
                        style: viewer.remote.unwrap_or(style),
                        seq: viewer.remote_seq,
                    };
                    let _ = self.socket.send_to(&answer.encode(), viewer.addr);
                }
                Some(Packet::Pong { stamp }) => {
                    viewer.ping_ms = Some(stamp_now.wrapping_sub(stamp));
                }
                _ => {}
            }
            match apply {
                Some((index, true)) => {
                    tracing::info!(player = self.viewers[index].player, pref = ?self.viewers[index].pref, "a viewer chose its picture quality");
                    self.apply_preference(index, now);
                }
                Some((index, false)) => self.tell(index, true),
                None => {}
            }
        }
    }

    /// A viewer asks for a seat challenge.
    fn receive_offer(&mut self, index: usize, from: SocketAddr, client: u64, now: Instant) {
        let viewer = &mut self.viewers[index];
        viewer.seen = now;
        let reply = match viewer.binding {
            Some(Binding::Bound {
                client: bound_client,
                seat,
            }) if bound_client == client && seat == viewer.challenge => {
                // The confirmation may have been lost: repeat it.
                Packet::Confirmed { client, seat }
            }
            Some(Binding::Bound { .. }) => return, // a previous occupant's offer
            Some(Binding::Offer(existing)) => {
                if existing != client {
                    // A new client's offer replaces a stale one still in
                    // flight from the previous seat.
                    viewer.input = SeatInput::default();
                    viewer.binding = Some(Binding::Offer(client));
                }
                Packet::Challenge {
                    client,
                    seat: viewer.challenge,
                }
            }
            Some(Binding::Legacy) | None => {
                // Upgraded negotiation starts: discard any legacy snapshot
                // still pending for this seat.
                viewer.input = SeatInput::default();
                viewer.binding = Some(Binding::Offer(client));
                Packet::Challenge {
                    client,
                    seat: viewer.challenge,
                }
            }
        };
        let _ = self.socket.send_to(&reply.encode(), from);
    }

    /// A viewer echoes its seat challenge with its bound controls.
    #[allow(clippy::too_many_arguments)]
    fn receive_bound(
        &mut self,
        index: usize,
        from: SocketAddr,
        client: u64,
        seat: u64,
        seq: u32,
        pad: Pad,
        stamp: u32,
        now: Instant,
    ) {
        let viewer = &mut self.viewers[index];
        viewer.seen = now;
        let mut reply = None;
        let mut accept = false;
        let mut newly_bound = false;
        match viewer.binding {
            Some(Binding::Bound {
                client: bound_client,
                seat: bound_seat,
            }) if bound_client == client && bound_seat == seat && seat == viewer.challenge => {
                accept = true;
            }
            Some(Binding::Bound { .. }) => {
                // A stale or replaced seat still holds an old challenge.
                // Redirect its owner without touching the confirmed seat.
                reply = Some(Packet::Challenge {
                    client,
                    seat: viewer.challenge,
                });
            }
            Some(Binding::Offer(offered)) if offered == client => {
                if seat == viewer.challenge {
                    viewer.input = SeatInput::default();
                    viewer.binding = Some(Binding::Bound { client, seat });
                    reply = Some(Packet::Confirmed { client, seat });
                    accept = true;
                    newly_bound = true;
                } else {
                    // The viewer answered a challenge from the previous
                    // seat: hand out the current one.
                    reply = Some(Packet::Challenge {
                        client,
                        seat: viewer.challenge,
                    });
                }
            }
            Some(Binding::Offer(_)) => {
                // The bound packet names the live client even if a stale
                // offer was the last one heard.
                viewer.input = SeatInput::default();
                viewer.binding = Some(Binding::Offer(client));
                reply = Some(Packet::Challenge {
                    client,
                    seat: viewer.challenge,
                });
            }
            Some(Binding::Legacy) | None => {
                // First bound packet after a seat replacement: establish
                // this client's negotiation and make it echo the new
                // challenge before controls count.
                viewer.input = SeatInput::default();
                viewer.binding = Some(Binding::Offer(client));
                reply = Some(Packet::Challenge {
                    client,
                    seat: viewer.challenge,
                });
            }
        }
        if accept {
            viewer.input.receive(seq, pad, stamp);
        }
        if newly_bound {
            self.roster_dirty = true;
        }
        if let Some(reply) = reply {
            let _ = self.socket.send_to(&reply.encode(), from);
        }
    }

    /// Untagged controls from a legacy viewer.
    fn receive_legacy(&mut self, index: usize, seq: u32, pad: Pad, stamp: u32, now: Instant) {
        let viewer = &mut self.viewers[index];
        // Once an upgraded guest has offered, a delayed legacy press from
        // the previous occupant must not be played.
        if matches!(viewer.binding, Some(Binding::Offer(_) | Binding::Bound { .. })) {
            return;
        }
        viewer.seen = now;
        viewer.binding = Some(Binding::Legacy);
        viewer.input.receive(seq, pad, stamp);
    }

    /// Sends fragments of a recent frame again to viewer `index` (`missing`
    /// empty: all of it), up to what its stream sent it lately every second:
    /// a request is a few bytes, and must not cost the host more than that.
    /// Only to the seat it went out to, and raw RGB only to a viewer that
    /// confirmed its seat (`bound`).
    fn resend(&mut self, index: usize, frame: u32, missing: &[u16], now: Instant) {
        let viewer = &mut self.viewers[index];
        let bound = matches!(viewer.binding, Some(Binding::Bound { .. }));
        let seat = viewer.challenge;
        let history = &self.streams[viewer.stream.index()].sent;
        let Some(Kept { datagrams, .. }) = history
            .iter()
            .find(|kept| kept.frame == frame && (!kept.exact || bound) && kept.seats.contains(&seat))
        else {
            return; // too old: the viewer will ask for a key frame
        };
        let indices: Vec<usize> = if missing.is_empty() {
            (0..datagrams.len()).collect()
        } else {
            missing.iter().map(|&i| usize::from(i)).collect()
        };
        let lately: usize = history
            .iter()
            .filter(|kept| kept.seats.contains(&seat))
            .map(|kept| kept.datagrams.len())
            .sum();
        if now.duration_since(viewer.resent.1) >= Duration::from_secs(1) {
            viewer.resent = (0, now);
        }
        if viewer.resent.0 + indices.len() > lately.max(datagrams.len() * RESEND_TRIES) {
            return;
        }
        viewer.resent.0 += indices.len();
        let to = viewer.addr;
        let mut resent = 0;
        let mut bytes = 0;
        for index in indices {
            if let Some(datagram) = datagrams.get(index) {
                let mut copy = datagram.clone();
                wire::mark_resent(&mut copy);
                let _ = self.socket.send_to(&copy, to);
                resent += 1;
                bytes += copy.len() as u64;
            }
        }
        self.figures.resent += resent;
        self.totals.resent += u64::from(resent);
        self.figures.bytes += bytes;
        self.totals.bytes += bytes;
    }

    /// The worst loss the viewers of stream `which` reported lately, per
    /// thousand.
    fn worst_loss(&self, which: Which, now: Instant) -> u16 {
        self.viewers
            .iter()
            .filter(|v| v.stream == which)
            .filter_map(|v| v.loss)
            .filter(|(_, at)| now.duration_since(*at) < REPORT_FRESH)
            .map(|(loss, _)| loss)
            .max()
            .unwrap_or(0)
    }

    /// What the host announces it can do (see [`wire::CAP_RECOVER`]).
    fn caps(&self) -> u8 {
        // (The lighter stream may be the only one that ever ran.)
        let encoder = self.streams.iter().find_map(|s| s.encoder.as_ref());
        let recovers = !super::keys_only() && encoder.is_some_and(HostEncoder::recovers);
        (if recovers { wire::CAP_RECOVER } else { 0 })
            | wire::CAP_QUALITY
            | if self.remotes { wire::CAP_REMOTE } else { 0 }
    }

    /// Whether a viewer's reports speak for the stream it follows. One that
    /// struggles while another viewer of the same stream does not is moved to
    /// the lighter one instead, if it can be; if it cannot, the stream follows
    /// it, and the clean reports of the others must not hide its own.
    fn speaks_for_stream(&mut self, index: usize, now: Instant) -> bool {
        if super::keys_only() {
            return true;
        }
        let allowed = self.low_allowed(now);
        let movable = |v: &Viewer| allowed && v.stream == Which::Main && v.caps & wire::CAP_PROFILES != 0;
        let which = self.viewers[index].stream;
        let struggling = self.viewers[index].health.struggling(now);
        let stays = !movable(&self.viewers[index]);
        let mut others = self
            .viewers
            .iter_mut()
            .enumerate()
            .filter(|(i, v)| *i != index && v.stream == which)
            .map(|(_, v)| (v.health.struggling(now), !movable(v)));
        if struggling {
            stays || others.all(|(struggling, _)| struggling)
        } else {
            !others.any(|(struggling, stays)| struggling && stays)
        }
    }

    fn send_picture(&mut self, frame: &Frame, aspect: f32) -> Result<()> {
        let now = Instant::now();
        let (width, height) = scale::fitted(frame.width, frame.height, scale::LIGHT);
        self.low_pixels = width * height;
        self.streams[0].rate.set_picture(frame.width, frame.height);
        self.settle(now);
        let number = self.frame.wrapping_add(1);
        // A main stream nobody follows costs nothing.
        let main = self.followed(Which::Main);
        if main && !self.send_stream(Which::Main, frame, aspect, number, now)? {
            return Ok(());
        }
        // The lighter stream gets every picture too (a viewer on a poor link
        // keeps its rate; what drops is the bit rate), from the same source.
        let low = self.followed(Which::Low) && self.send_stream(Which::Low, frame, aspect, number, now)?;
        if main || low {
            self.frame = number;
            self.figures.pictures += 1;
            self.totals.pictures += 1;
            self.stream.0 += 1;
        }
        Ok(())
    }

    /// Encodes `frame` as picture `number` of stream `which`, as its viewers
    /// need it; `None` when there is no encoder for it.
    fn encode(&mut self, which: Which, frame: &Frame, number: u32, now: Instant) -> Result<Option<Encoded>> {
        let index = which.index();
        let low = which == Which::Low;
        let hevc = !low && !super::keys_only() && self.main_takes_hevc(now);
        let scale = self.streams[index].rate.scale(now);
        let scale = if low {
            // Lighter than the main stream, whatever that is.
            let spares = |v: &Viewer| v.link || v.pref == Preference::Saver;
            let tight = self.viewers.iter().any(|v| v.stream == which && spares(v));
            scale.min(if tight { LOW_SCALE } else { LOW_SCALE_GOOD_LINKS })
        } else {
            scale
        };
        let begun = Instant::now();
        let most = self.most(which);
        let (frame, scale) = if most.is_some_and(|most| scale::fit(frame, most, &mut self.scaled)) {
            let (whole, sent) = (frame, &self.scaled);
            let base = |frame: &Frame| f64::from(super::video::bitrate(frame.width, frame.height));
            // The connection carries as much whatever the size.
            let same_bits = if low { 1.0 } else { base(whole) / base(sent) };
            (sent, scale * same_bits)
        } else {
            (frame, scale)
        };
        if !low {
            self.shots.keep("sent", || frame.clone());
        }
        // Alone, the lighter stream has the main one's encoders.
        let role = if low && self.followed(Which::Main) {
            Role::Second
        } else {
            Role::Main
        };
        let stream = &mut self.streams[index];
        stream.encoder = HostEncoder::for_stream(stream.encoder.take(), frame, scale, role, hevc)?;
        let Some(encoder) = &mut stream.encoder else {
            return Ok(None);
        };
        // After an exact RGB picture the viewers' decoder must start over.
        let request = if stream.key || (!low && self.exact_idr) {
            Request::Key
        } else if stream.recover {
            Request::Recover
        } else {
            Request::Next
        };
        let output = encoder.encode_with(frame, request, number)?;
        let settling = encoder.settling();
        // (Scaling included: it is part of what the lighter stream costs.)
        let took = begun.elapsed();
        stream.encode.add(took);
        stream.note_encode_time(took);
        if !low || !self.followed(Which::Main) {
            self.figures.encode.add(took);
            self.totals.encode_us += u64::try_from(took.as_micros()).unwrap_or(0);
            self.totals.encodes += 1;
        }
        if hevc && !output.bitstream.is_empty() {
            self.hevc_tries = match output.codec {
                Codec::Hevc => 0,
                // (An HEVC encoder still being set up is no failure yet.)
                Codec::H264 if settling => self.hevc_tries,
                Codec::H264 => self.hevc_tries.saturating_add(1),
            };
        }
        Ok(Some(output))
    }

    /// What the pictures of stream `which` have to fit; `None` when they keep
    /// their size.
    fn most(&self, which: Which) -> Option<(u32, u32)> {
        let most = self.streams[which.index()].rate.most();
        most.or_else(|| (which == Which::Low).then_some(scale::LIGHT))
    }

    /// One picture out of how many goes out, for the connections (the streams
    /// share the pictures' numbers, so the one that needs more decides).
    fn send_every(&self) -> u32 {
        (Which::BOTH.into_iter())
            .filter(|&which| self.followed(which))
            .map(|which| self.streams[which.index()].rate.send_every())
            .min()
            .unwrap_or(1)
            .max(self.streams[0].rate.quality().send_every())
    }

    /// Whether every viewer of the main stream decodes HEVC.
    fn main_takes_hevc(&self, now: Instant) -> bool {
        let main = self.viewers.iter().filter(|v| v.stream == Which::Main);
        profile::takes_hevc(main.map(|v| v.hevc(now)))
    }

    /// Encodes `frame` as picture `number` of stream `which` and sends it to
    /// the viewers that follow it; `false` when nothing came out.
    fn send_stream(
        &mut self,
        which: Which,
        frame: &Frame,
        aspect: f32,
        number: u32,
        now: Instant,
    ) -> Result<bool> {
        let index = which.index();
        let low = which == Which::Low;
        if !low && self.send_exact(frame, aspect, number, now) {
            return Ok(true);
        }
        let Some(output) = self.encode(which, frame, number, now)? else {
            return Ok(false);
        };
        if output.bitstream.is_empty() {
            return Ok(false);
        }
        let most = self.most(which);
        let stream = &mut self.streams[index];
        stream.recover = false;
        stream.codec = output.codec;
        // Both codecs crop to even dimensions for their chroma planes.
        let mut picture = picture_of(frame, aspect, !1);
        if let Some(most) = most {
            // Its own size, in the shape of the original.
            let (width, height) = scale::fitted(frame.width, frame.height, most);
            picture.width = u16::try_from(width).unwrap_or(u16::MAX);
            picture.height = u16::try_from(height).unwrap_or(u16::MAX);
        }
        let size = output.bitstream.len();
        stream.rate.sent(size, now);
        self.figures.biggest = self.figures.biggest.max(size);
        if output.key {
            stream.key = false;
            if !low {
                self.exact_idr = false;
            }
            stream.last_key = Some(now);
            stream.gate.reset(number);
            for viewer in self.viewers.iter_mut().filter(|v| v.stream == which) {
                viewer.keyed.get_or_insert(now);
            }
            self.figures.keys += 1;
            self.totals.keys += 1;
            self.figures.biggest_key = self.figures.biggest_key.max(size);
        }
        if output.recovery {
            stream.last_recovery = Some(number);
            self.figures.recoveries += 1;
            self.figures.biggest_recovery = self.figures.biggest_recovery.max(size);
        }
        // Key frames are big and everything after them needs them, and a
        // recovery is what a viewer that lost pictures waits for: more
        // parity for them.
        // On a full connection more parity only adds to what is dropped.
        let congested = self.streams[index].rate.congested(now);
        let loss = if congested { 0 } else { self.worst_loss(which, now) };
        let group = quality::parity_group(loss);
        let group = if output.key || output.recovery {
            group.div_ceil(2)
        } else {
            group
        };
        let group = if output.key && std::mem::take(&mut self.streams[index].sure_key) {
            group.min(MOVE_PARITY_GROUP)
        } else {
            group
        };
        if !low {
            self.figures.parity_group = group;
        }
        let parity = wire::parity_for(output.bitstream.len().div_ceil(wire::CHUNK).max(1), group);
        let kind = PictureKind {
            key: output.key,
            recovery: output.recovery,
            half: false,
            coding: match output.codec {
                Codec::H264 => Coding::H264,
                Codec::Hevc => Coding::Hevc {
                    marked: output.marked,
                },
            },
        };
        let datagrams = wire::fragments(number, kind, picture, wire::wall_ms(), &output.bitstream, parity);
        for datagram in &datagrams {
            self.broadcast_stream(which, datagram);
        }
        let seats = self.seats_of(which);
        self.streams[index].keep(Kept {
            frame: number,
            exact: false,
            seats,
            datagrams,
        });
        Ok(true)
    }

    /// The seat generations of the viewers that follow stream `which`.
    fn seats_of(&self, which: Which) -> Vec<u64> {
        self.viewers
            .iter()
            .filter(|v| v.stream == which)
            .map(|v| v.challenge)
            .collect()
    }

    /// Sends `frame` as exact RGB picture `number` of the main stream when
    /// every viewer of it confirmed its seat (so reads raw RGB) and the
    /// picture fits the budget; `false` when H.264 should carry it.
    fn send_exact(&mut self, frame: &Frame, aspect: f32, number: u32, now: Instant) -> bool {
        let mut main = self.viewers.iter().filter(|v| v.stream == Which::Main).peekable();
        let bound = main.peek().is_some() && main.all(|v| matches!(v.binding, Some(Binding::Bound { .. })));
        if !bound {
            return false;
        }
        if self.exact_cooldown > 0 {
            self.exact_cooldown -= 1;
            return false;
        }
        let bps = super::video::bits_per_second((frame.width, frame.height), self.streams[0].rate.scale(now));
        let begun = Instant::now();
        let Some(bytes) = exact::encode_within(frame, exact::budget(bps), self.probe_limit) else {
            self.figures.fallbacks += 1;
            self.exact_cooldown = exact_cooldown(self.exact_misses);
            self.exact_misses = self.exact_misses.saturating_add(1);
            return false;
        };
        self.exact_misses = 0;
        self.figures.encode.add(begun.elapsed());
        // Independent of every picture before it: it serves a key or a
        // recovery request too.
        let stream = &mut self.streams[0];
        stream.key = false;
        stream.recover = false;
        stream.last_key = Some(now);
        self.exact_idr = true;
        self.last_exact = Some(now);
        for viewer in self.viewers.iter_mut().filter(|v| v.stream == Which::Main) {
            viewer.keyed.get_or_insert(now);
        }
        self.figures.exact += 1;
        self.figures.biggest = self.figures.biggest.max(bytes.len());
        let loss = if self.streams[0].rate.congested(now) {
            0
        } else {
            self.worst_loss(Which::Main, now)
        };
        let group = quality::parity_group(loss).div_ceil(2);
        self.figures.parity_group = group;
        let parity = wire::parity_for(bytes.len().div_ceil(wire::CHUNK).max(1), group);
        // No even-size crop: every pixel goes as it is.
        let picture = picture_of(frame, aspect, u32::MAX);
        let datagrams = wire::fragments(
            number,
            PictureKind::EXACT,
            picture,
            wire::wall_ms(),
            &bytes,
            parity,
        );
        for datagram in &datagrams {
            self.broadcast_stream(Which::Main, datagram);
        }
        let seats = self.seats_of(Which::Main);
        self.streams[0].keep(Kept {
            frame: number,
            exact: true,
            seats,
            datagrams,
        });
        true
    }

    /// Before a picture: tells each encoder what viewers confirmed, and moves
    /// viewers between streams.
    fn settle(&mut self, now: Instant) {
        for which in Which::BOTH {
            let players: Vec<u8> = self
                .viewers
                .iter()
                .filter(|v| v.stream == which && v.caps & wire::CAP_RECOVER != 0)
                .map(|v| v.player)
                .collect();
            let stream = &mut self.streams[which.index()];
            for action in stream.gate.actions(&players, now) {
                let Some(encoder) = &mut stream.encoder else {
                    continue;
                };
                match action {
                    Action::Confirm(mark) => encoder.ltr_confirmed(mark.frame, mark.idr, mark.num),
                    Action::Fail(mark) => encoder.ltr_failed(mark.frame, mark.idr, mark.num),
                }
            }
        }
        self.balance(now);
    }

    /// Whether a lighter stream may run: the PC has time to encode it, and
    /// the host did not choose a quality that makes it pointless.
    fn low_allowed(&self, now: Instant) -> bool {
        if super::keys_only()
            || self.streams[0].rate.quality() == Quality::Low
            || self.low_banned.is_some_and(|until| now < until)
        {
            return false;
        }
        self.low_fits()
            || self
                .low_over
                .is_some_and(|since| now.duration_since(since) < LOW_OVER)
    }

    /// Whether the PC has time for the lighter stream next to the main one: by
    /// what it takes once that is known, else whether it is worth a try.
    fn low_fits(&self) -> bool {
        // The main stream only runs while somebody follows it: not when the
        // one viewer there is moves away. The lighter one then takes its place
        // and its choice of encoders, with smaller pictures.
        if self.viewers.len() == 1 || !self.followed(Which::Main) {
            return true;
        }
        // It starts on the CPU and moves to the graphics card, if there is one
        // that does, within moments: judged then.
        if (self.streams[1].encoder.as_ref()).is_some_and(HostEncoder::settling) {
            return true;
        }
        let main = self.streams[0].encode_ms();
        if let Some(low) = self.streams[1].measured_ms() {
            return profile::affordable(main, low, FRAME_MS, self.budget);
        }
        let guess = profile::guess_encode_ms(self.low_pixels);
        profile::worth_trying(main, guess, FRAME_MS, self.budget)
    }

    /// Puts viewers on the lighter stream for the reasons that last (see
    /// [`profile::standing`]) and back when they are over. Returns each
    /// viewer's reason.
    fn settle_standing(&mut self, allowed: bool, now: Instant) -> Vec<Option<Why>> {
        let needs: Vec<Needs> = self
            .viewers
            .iter()
            .map(|v| Needs {
                stream: v.stream,
                can_split: v.caps & wire::CAP_PROFILES != 0,
                wants_main: v.pref == Preference::Max,
                wants_low: v.pref == Preference::Saver,
                link: v.link,
                slow: v.slow(now),
                hevc: v.hevc(now),
            })
            .collect();
        let means = Means {
            low: allowed,
            hevc: self.hevc_tries < HEVC_TRY,
            exact: self
                .last_exact
                .is_some_and(|t| now.duration_since(t) < EXACT_LATELY),
        };
        let standing = profile::standing(&needs, means);
        for (index, &why) in standing.iter().enumerate() {
            let viewer = &self.viewers[index];
            let (player, stream) = (viewer.player, viewer.stream);
            let free = viewer.pref == Preference::Auto && !viewer.link;
            match (stream, why) {
                (Which::Main, Some(_)) => self.move_viewer(player, Which::Low, why, now),
                (Which::Low, None) if free && now.duration_since(viewer.since) >= RETURN_AFTER => {
                    self.move_viewer(player, Which::Main, None, now);
                }
                _ => {}
            }
        }
        standing
    }

    /// Notes which viewers of the lighter stream need it for their connection
    /// (it then has fewer bits), and says why each one is there.
    fn settle_reasons(&mut self, standing: &[Option<Why>], now: Instant) {
        for (viewer, standing) in self.viewers.iter_mut().zip(standing) {
            if viewer.stream == Which::Main || viewer.pref != Preference::Auto {
                viewer.link = false;
                viewer.why = None;
                continue;
            }
            if viewer.health.struggling(now) {
                viewer.link = true;
            } else if standing.is_some() && viewer.health.calm_for(now) >= profile::CALM_BEFORE_RETURN {
                viewer.link = false;
            }
            viewer.why = if viewer.link { Some(Why::Link) } else { *standing };
        }
    }

    /// Reassigns viewers to streams (a few times a second at most).
    fn balance(&mut self, now: Instant) {
        // One of its viewers stopped taking the HEVC it gets: at once.
        if self.streams[0].codec == Codec::Hevc && self.followed(Which::Main) && !self.main_takes_hevc(now) {
            self.last_balance = None;
        }
        if self
            .last_balance
            .is_some_and(|t| now.duration_since(t) < BALANCE_EVERY)
        {
            return;
        }
        self.last_balance = Some(now);
        // A lighter stream the PC cannot keep up with is dropped.
        let low_in_use = self.viewers.iter().any(|v| v.stream == Which::Low);
        if low_in_use && self.streams[1].encoder.is_some() && !self.low_fits() {
            self.low_over.get_or_insert(now);
        } else {
            self.low_over = None;
        }
        if self
            .low_over
            .is_some_and(|since| now.duration_since(since) >= LOW_OVER)
        {
            tracing::warn!(
                main_ms = self.streams[0].encode_ms(),
                low_ms = self.streams[1].encode_ms(),
                "the PC cannot encode two streams: everyone follows the main one"
            );
            // Each try that fails makes the next one wait twice as long.
            self.low_banned = Some(now + LOW_BAN * (1 << self.low_bans.min(3)));
            self.low_bans += 1;
            self.low_over = None;
            let players: Vec<u8> = self
                .viewers
                .iter()
                .filter(|v| v.stream == Which::Low)
                .map(|v| v.player)
                .collect();
            for player in players {
                self.move_viewer(player, Which::Main, None, now);
            }
        }
        let allowed = self.low_allowed(now);
        // Viewers that chose a stream stay on it (the lighter one when the PC
        // can encode it, else the main one, which they are told).
        let wanted: Vec<(u8, Which)> = self
            .viewers
            .iter()
            // (The best picture is no use to a connection that cannot take it.)
            .filter(|v| !v.link)
            .filter_map(|v| {
                let (to, _) = preference::wanted_stream(v.pref, allowed && v.caps & wire::CAP_PROFILES != 0)?;
                (to != v.stream).then_some((v.player, to))
            })
            .collect();
        for (player, to) in wanted {
            self.move_viewer(player, to, None, now);
        }
        let standing = self.settle_standing(allowed, now);
        let candidates: Vec<Candidate> = self
            .viewers
            .iter_mut()
            .zip(&standing)
            .map(|(v, standing)| Candidate {
                player: v.player,
                stream: v.stream,
                can_split: v.caps & wire::CAP_PROFILES != 0,
                pinned: v.pref == Preference::Saver || standing.is_some(),
                struggling: v.health.struggling(now),
                calm_for: v.health.calm_for(now),
                on_stream_for: now.duration_since(v.since),
                hold: profile::hold_for(v.strikes),
            })
            .collect();
        match profile::decide(&candidates, allowed) {
            Some(Move::ToLow(player)) => self.move_viewer(player, Which::Low, Some(Why::Link), now),
            Some(Move::ToMain(player)) => self.move_viewer(player, Which::Main, None, now),
            None => {}
        }
        self.settle_reasons(&standing, now);
        self.tell_all(false);
        // A lighter stream nobody follows is not worth an encoder.
        if self.viewers.iter().any(|v| v.stream == Which::Low) {
            self.low_empty = None;
        } else if self.streams[1].encoder.is_some() {
            let since = *self.low_empty.get_or_insert(now);
            if now.duration_since(since) >= LOW_IDLE {
                tracing::info!("the lighter stream is no longer needed");
                self.streams[1] = Stream::new(Quality::Auto);
                self.low_empty = None;
            }
        }
    }

    /// Moves a viewer to stream `to`, for the reason `why` (its own choice, or
    /// back: none); the stream starts from a key picture.
    fn move_viewer(&mut self, player: u8, to: Which, why: Option<Why>, now: Instant) {
        let Some(viewer) = self.viewers.iter_mut().find(|v| v.player == player) else {
            return;
        };
        if viewer.stream == to {
            return;
        }
        match to {
            // Not its connection: nothing to hold against it.
            Which::Low if why != Some(Why::Link) => {}
            Which::Low => {
                // Struggling again soon after coming back: stay longer.
                viewer.strikes = if viewer
                    .returned
                    .is_some_and(|back| now.duration_since(back) < Duration::from_secs(120))
                {
                    viewer.strikes + 1
                } else {
                    0
                };
            }
            Which::Main => viewer.returned = Some(now),
        }
        tracing::info!(
            player,
            name = %viewer.name,
            ?to,
            ?why,
            strikes = viewer.strikes,
            "a viewer follows another stream"
        );
        viewer.stream = to;
        viewer.why = why;
        viewer.link = why == Some(Why::Link);
        viewer.since = now;
        viewer.keyed = None;
        viewer.health.restart(now);
        let stream = &mut self.streams[to.index()];
        stream.key = true;
        stream.sure_key = true;
        stream.recover = false;
        self.figures.moves += 1;
        if to == Which::Low && why == Some(Why::Link) && self.followed(Which::Main) {
            self.streams[0].rate.start_over(now);
        }
    }

    /// Sends `samples` (interleaved stereo). The caller hands them over: the
    /// frame loop has already taken them out of the host to play them here,
    /// so reading the host's buffer at this point would always find it empty.
    fn send_sound(&mut self, sample_rate: f64, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // sample rates fit
        let rate = sample_rate.round() as u32;
        if self.viewers.iter().any(|v| !v.opus) {
            // Viewers that did not announce Opus (v0.14.x ones) get ADPCM,
            // one block per datagram.
            for chunk in samples.chunks((wire::MAX_PAYLOAD - 16) * 2) {
                let block = self.audio.encode(chunk);
                self.audio_seq = self.audio_seq.wrapping_add(1);
                let packet = Packet::Audio {
                    seq: self.audio_seq,
                    rate,
                    data: &block,
                }
                .encode();
                self.broadcast_to(&packet, false);
            }
        }
        if self.viewers.iter().any(|v| v.opus) {
            let Some(sender) = &mut self.opus else {
                return;
            };
            let tight = (Which::BOTH.into_iter()).any(|which| {
                self.streams[which.index()].rate.smaller() && self.viewers.iter().any(|v| v.stream == which)
            });
            sender.set_tight(tight);
            let now = wire::wall_ms();
            for datagram in sender.push(rate, samples) {
                let packet = Packet::AudioOpus {
                    seq: datagram.seq,
                    stamp: now,
                    frames: datagram.frames.iter().map(Vec::as_slice).collect(),
                }
                .encode();
                self.broadcast_to(&packet, true);
            }
        }
    }

    /// Sends `datagram` to the viewers that play Opus (`opus`) or those that
    /// do not, counting it as sound.
    fn broadcast_to(&mut self, datagram: &[u8], opus: bool) {
        let mut sent = 0u64;
        for viewer in self.viewers.iter().filter(|v| v.opus == opus) {
            let _ = self.socket.send_to(datagram, viewer.addr);
            sent += datagram.len() as u64;
        }
        self.figures.bytes += sent;
        self.totals.bytes += sent;
        self.figures.audio_bytes += sent;
    }

    /// Sends `datagram` to the viewers that follow stream `which`.
    fn broadcast_stream(&mut self, which: Which, datagram: &[u8]) {
        let mut count = 0;
        for viewer in self.viewers.iter().filter(|v| v.stream == which) {
            let _ = self.socket.send_to(datagram, viewer.addr);
            count += 1;
        }
        self.figures.bytes += (datagram.len() * count) as u64;
        self.totals.bytes += (datagram.len() * count) as u64;
    }

    fn broadcast(&mut self, datagram: &[u8]) {
        self.figures.bytes += (datagram.len() * self.viewers.len()) as u64;
        self.totals.bytes += (datagram.len() * self.viewers.len()) as u64;
        for viewer in &self.viewers {
            let _ = self.socket.send_to(datagram, viewer.addr);
        }
    }

    pub(crate) fn status(&self) -> Status {
        if self.viewers.is_empty() {
            Status::Waiting
        } else {
            Status::Sharing {
                viewers: self.viewers.len(),
            }
        }
    }

    /// Tells every viewer that can understand it where each of them plays.
    fn tell_ports(&mut self) {
        let ports = match &self.game {
            Some(game) => game.ports.clone(),
            None => self.seat_ports(),
        };
        let notice = Notice::Seats { frame: 0, ports };
        for viewer in self.viewers.iter_mut().filter(|v| v.rejoin) {
            if let Some(seat) = &mut viewer.seat {
                let _ = seat.send(&notice);
            }
        }
    }

    /// The controller of each seat of the room, by seat.
    fn seat_ports(&self) -> Vec<u8> {
        let top = self
            .viewers
            .iter()
            .map(|v| usize::from(v.player))
            .max()
            .unwrap_or(1);
        let mut ports = vec![NO_PORT; top];
        ports[0] = 0;
        for viewer in &self.viewers {
            ports[usize::from(viewer.player) - 1] = viewer.port.unwrap_or(NO_PORT);
        }
        ports
    }

    /// Each viewer and the controller they play on, for the host's menu
    /// (the host always plays on the first).
    pub(crate) fn seat_rows(&self) -> Vec<SeatRow> {
        self.seated()
            .into_iter()
            .map(|index| SeatRow {
                name: self.viewers[index].name.clone(),
                me: false,
                port: self.viewers[index].port,
            })
            .collect()
    }

    /// Viewers in the order of their seats.
    fn seated(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.viewers.len()).collect();
        order.sort_by_key(|&i| self.viewers[i].player);
        order
    }

    /// Moves the `row`th viewer of [`seat_rows`](Self::seat_rows) to the next
    /// (or previous) controller after the host's, watching being the one
    /// after the last. A viewer already there takes the one left.
    pub(crate) fn move_seat(&mut self, row: usize, forward: bool) {
        let Some(&index) = self.seated().get(row) else {
            return;
        };
        let capacity = (self.viewers.len() + 1).clamp(2, host::MAX_PORTS);
        let ring: Vec<Option<u8>> = std::iter::once(None)
            .chain((1..capacity).filter_map(|p| u8::try_from(p).ok()).map(Some))
            .collect();
        let at = ring
            .iter()
            .position(|p| *p == self.viewers[index].port)
            .unwrap_or(0);
        let next = if forward {
            (at + 1) % ring.len()
        } else {
            (at + ring.len() - 1) % ring.len()
        };
        let target = ring[next];
        let left = self.viewers[index].port;
        if let Some(target) = target
            && let Some(other) = self.viewers.iter().position(|v| v.port == Some(target))
        {
            self.viewers[other].port = left;
            self.announce_port(other);
        }
        self.viewers[index].port = target;
        self.announce_port(index);
        self.tell_ports();
    }

    /// Tells the host's own screen that viewer `index` plays elsewhere now.
    fn announce_port(&mut self, index: usize) {
        let viewer = &self.viewers[index];
        self.news.push(News::Seat {
            name: viewer.name.clone(),
            me: false,
            port: viewer.port,
        });
    }

    /// The host and every viewer.
    pub(crate) fn players(&self) -> Vec<PlayerView> {
        let now = Instant::now();
        let mut players = vec![PlayerView {
            number: 1,
            name: self.name.clone(),
            me: true,
            signal: Signal::Me,
        }];
        let mut viewers: Vec<&Viewer> = self.viewers.iter().collect();
        viewers.sort_by_key(|v| v.player);
        players.extend(viewers.into_iter().map(|v| PlayerView {
            number: v.port.map_or(0, |port| usize::from(port) + 1),
            name: v.name.clone(),
            me: false,
            signal: if now.duration_since(v.seen) >= VIEWER_UNSTABLE {
                Signal::Unstable
            } else {
                Signal::Good { ping_ms: v.ping_ms }
            },
        }));
        players
    }

    pub(crate) fn take_news(&mut self) -> Vec<News> {
        std::mem::take(&mut self.news)
    }

    /// What the advanced panel shows about the shared screen.
    pub(crate) fn insight(&self) -> Insight {
        let mut hosting = self.totals.clone();
        let stream = &self.streams[usize::from(!self.followed(Which::Main) && self.followed(Which::Low))];
        hosting.encoder = stream.encoder.as_ref().map(|encoder| {
            let codec = match stream.codec {
                Codec::H264 => "H.264",
                Codec::Hevc => "HEVC",
            };
            format!("{codec}, {}", encoder.label())
        });
        hosting.scale = stream.rate.current();
        let mut viewers: Vec<&Viewer> = self.viewers.iter().collect();
        viewers.sort_by_key(|v| v.player);
        Insight {
            kind: Kind::ShareHost,
            peers: viewers
                .into_iter()
                .map(|v| Peer {
                    number: usize::from(v.player),
                    name: v.name.clone(),
                    ping_ms: v.ping_ms,
                    loss_permille: v.loss.map(|l| l.0),
                    addr: Some(v.addr.ip()),
                    ..Peer::default()
                })
                .collect(),
            hosting: Some(hosting),
            ..Insight::default()
        }
    }
}

/// Ending the game tells the viewers it is over, so they do not wait for it
/// to come back the way they would after a dropped connection.
impl Drop for ShareHost {
    fn drop(&mut self) {
        for viewer in &mut self.viewers {
            if let Some(seat) = &mut viewer.seat {
                let _ = seat.send(&Notice::End);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_exact_probes_back_off_to_four_seconds() {
        let waits: Vec<u32> = (0..6).map(exact_cooldown).collect();
        assert_eq!(waits, [30, 60, 120, 240, 240, 240]);
    }

    #[test]
    fn a_kept_controller_is_only_for_the_player_the_seat_is_held_for() {
        let left = Instant::now();
        let kept_for = |player, port, name: &str| Left {
            player,
            port,
            name: name.to_owned(),
            at: left,
        };
        let watching = || vec![kept_for(2, None, "Ana"), kept_for(3, Some(1), "Bo")];
        let mut kept = watching();
        let back = left + Duration::from_secs(60);
        assert_eq!(kept_port(&mut kept, 2, "Ana", back, Some(1)), None);
        assert_eq!(
            kept_port(&mut kept, 2, "Ana", back, Some(1)),
            Some(1),
            "used once"
        );
        // The room gives the seat to anyone now: its next player starts afresh.
        let mut kept = watching();
        assert_eq!(kept_port(&mut kept, 2, "Ana", left + HOLD_SEAT, Some(1)), Some(1));
        // So does the friend who took the seat of a player who left on purpose.
        let mut kept = watching();
        assert_eq!(kept_port(&mut kept, 2, "Cy", back, Some(1)), Some(1));
        assert_eq!(kept.len(), 1, "forgotten");
    }

    #[test]
    fn a_fast_game_sends_only_what_a_screen_shows() {
        assert_eq!(thin_by(0.0), 1);
        assert_eq!(thin_by(50.0), 1);
        assert_eq!(thin_by(59.94), 1);
        assert_eq!(thin_by(75.0), 1);
        assert_eq!(thin_by(119.88), 2);
        assert_eq!(thin_by(144.0), 3);
        assert_eq!(thin_by(f64::NAN), 1);
    }

    #[test]
    fn only_viewers_that_announce_opus_get_it() {
        // A v0.14.x viewer's hello carries nothing: it keeps getting ADPCM.
        assert!(!plays_opus(0, true));
        assert!(plays_opus(wire::CAP_OPUS, true));
        // Capabilities this version does not know are ignored.
        assert!(plays_opus(wire::CAP_OPUS | 0x80, true));
        assert!(!plays_opus(0x80, true));
        // A host that could not start its encoder falls back for everyone.
        assert!(!plays_opus(wire::CAP_OPUS, false));
    }

    #[test]
    fn a_viewer_without_opus_support_is_asked_for_nothing_new() {
        // What a v0.14.x viewer sends is what a new host reads as "no Opus".
        let hello = Packet::Hello { caps: 0 }.encode();
        assert_eq!(Packet::decode(&hello), Some(Packet::Hello { caps: 0 }));
        let old_style = &hello[..4]; // the Hello kind with no body at all
        assert_eq!(Packet::decode(old_style), Some(Packet::Hello { caps: 0 }));
    }
}
