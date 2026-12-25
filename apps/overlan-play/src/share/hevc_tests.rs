//! A real host and real viewers agree on HEVC over loopback UDP. HEVC itself
//! is pretended (see `fake_hevc`), so that every PC runs these.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use overlan_lobby::{CAP_REJOIN, Joiner, Mode, NO_GAME, Room, Table};

use super::encoder::{Request, Role, VideoEncoder};
use super::fake_hevc::{self, Knobs};
use super::quality::Quality;
use super::repair::Repair;
use super::stream::Which;
use super::video::VideoDecoder;
use super::wire::{self, Coding, Fragment, Packet};
use super::{ShareHost, ShareViewer, Why, wire_v0_14_1 as old};
use crate::libretro::host::{self, Frame};
use crate::pad::Pad;
use crate::session::Rejoiner;

const HEVC: Knobs = Knobs {
    hevc: Some(true),
    fails_after: None,
    full_at: None,
    slowness: Duration::ZERO,
};
const H264: Knobs = Knobs {
    hevc: Some(false),
    ..HEVC
};
/// A picture's time.
const TICK: Duration = Duration::from_micros(16_667);
/// Small, so that two encoders fit a picture's time in a debug build too.
const SMALL: (u32, u32) = (160, 90);

/// Smooth shapes that move, in more colours than an exact picture may have.
#[allow(clippy::many_single_char_names)] // coordinates and colours
fn scene((width, height): (u32, u32), i: u32) -> Frame {
    let pixels = (0..width * height)
        .map(|p| {
            let (x, y) = (p % width + i * 2, p / width + i);
            let (r, g, b) = ((x / 2) % 256, (y + x / 3) % 256, (x / 4 + y / 2) % 256);
            (r.abs_diff(128) * 2).min(255) << 16
                | (g.abs_diff(128) * 2).min(255) << 8
                | (b.abs_diff(128) * 2).min(255)
        })
        .collect();
    Frame {
        width,
        height,
        pixels,
    }
}

/// The average difference of a colour channel.
fn difference(a: &Frame, b: &Frame) -> f64 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let total: u64 = a
        .pixels
        .iter()
        .zip(&b.pixels)
        .flat_map(|(a, b)| [0, 8, 16].map(|s| u64::from((a >> s & 255).abs_diff(b >> s & 255))))
        .sum();
    #[allow(clippy::cast_precision_loss)] // a small picture
    let mean = total as f64 / (a.pixels.len() * 3) as f64;
    mean
}

fn free_port() -> Result<u16> {
    Ok(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port())
}

fn local(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

/// Takes a seat in `room` for a viewer that receives on UDP `port`.
fn sit(room: SocketAddr, port: u16, token: u64) -> Result<TcpStream> {
    let joiner = Joiner {
        game: NO_GAME,
        core: "-",
        udp_port: port,
        name: "P",
        caps: CAP_REJOIN,
        token,
        way: overlan_lobby::JoinWay::Play,
    };
    Ok(overlan_lobby::join(room, joiner, Duration::ZERO)?.1)
}

/// A viewer and when each of its pictures came.
struct Guest {
    viewer: ShareViewer,
    player: u8,
    joined: Instant,
    shown: Arc<Mutex<Vec<Instant>>>,
}

impl Guest {
    /// Watches the host at `host`, receiving on `port`.
    fn watch(host: SocketAddr, port: u16, player: u8, seat: TcpStream, knobs: Knobs) -> Result<Self> {
        let who = Rejoiner {
            room: host,
            game: NO_GAME.into(),
            core: "-".into(),
            name: "P".into(),
            udp_port: port,
            token: u64::from(player),
            way: overlan_lobby::JoinWay::Play,
            watched: None,
        };
        fake_hevc::pretend(knobs);
        let viewer = ShareViewer::start(host, port, seat, who)?.with_players("Host", "P", player);
        // The host on this thread makes "HEVC" whatever the viewer knows.
        fake_hevc::pretend(HEVC);
        let shown = Arc::new(Mutex::new(Vec::new()));
        let times = Arc::clone(&shown);
        viewer.set_waker(Box::new(move || {
            times
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Instant::now());
        }));
        Ok(Self {
            viewer,
            player,
            joined: Instant::now(),
            shown,
        })
    }

    fn times(&self) -> Vec<Instant> {
        self.shown.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The longest wait for a picture from `since` to now.
    fn longest_gap(&self, since: Instant) -> Duration {
        let mut last = since;
        let mut longest = Duration::ZERO;
        for time in self.times().into_iter().filter(|t| *t >= since) {
            longest = longest.max(time.duration_since(last));
            last = time;
        }
        longest.max(last.elapsed())
    }

    fn decoder(&self) -> String {
        let watching = self.viewer.insight().watching;
        watching.and_then(|w| w.decoder).unwrap_or_default()
    }
}

/// A host and its viewers, all driven from the test's thread.
struct Party {
    host: ShareHost,
    room: SocketAddr,
    address: SocketAddr,
    size: (u32, u32),
    guests: Vec<Guest>,
    /// Pictures made, and the last one.
    made: u32,
    last: Frame,
    next: Instant,
}

impl Party {
    fn new(size: (u32, u32)) -> Result<Self> {
        let table = Table {
            title: "test".into(),
            console: None,
            game: NO_GAME.into(),
            size: 0,
            core: "-".into(),
            mode: Mode::Share,
            udp_port: 0,
            delay: 0,
            options: BTreeMap::new(),
            seats: 4,
            host_name: "Host".into(),
            screens: false,
            content: None,
        };
        fake_hevc::pretend(HEVC);
        let room = Room::open(0, table)?;
        let room_port = room.port();
        let port = free_port()?;
        Ok(Self {
            host: ShareHost::start(room, port, Quality::Auto, "Host")?,
            room: local(room_port),
            address: local(port),
            size,
            guests: Vec::new(),
            made: 0,
            last: Frame::default(),
            next: Instant::now(),
        })
    }

    fn join(&mut self, knobs: Knobs) -> Result<()> {
        let port = free_port()?;
        self.join_through(knobs, port, port, self.address)
    }

    /// A viewer on `port` that the host reaches at `seen` and that reaches
    /// the host at `host`.
    fn join_through(&mut self, knobs: Knobs, port: u16, seen: u16, host: SocketAddr) -> Result<()> {
        let player = u8::try_from(self.guests.len() + 2)?;
        let seat = sit(self.room, seen, u64::from(player))?;
        self.guests.push(Guest::watch(host, port, player, seat, knobs)?);
        Ok(())
    }

    /// One picture's time.
    fn tick(&mut self) -> Result<()> {
        self.host.poll();
        self.last = scene(self.size, self.made);
        self.made += 1;
        self.host.send_media(Some((&self.last, 0.0)), 48_000.0, &[])?;
        for guest in &mut self.guests {
            guest.viewer.step(Pad::default());
        }
        self.next = (self.next + TICK).max(Instant::now());
        std::thread::sleep(self.next.saturating_duration_since(Instant::now()));
        Ok(())
    }

    fn run(&mut self, length: Duration, mut check: impl FnMut(&Self)) -> Result<()> {
        let until = Instant::now() + length;
        while Instant::now() < until {
            self.tick()?;
            check(self);
        }
        Ok(())
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(self) {
            anyhow::ensure!(Instant::now() < deadline, "never: {what} ({})", self.state());
            self.tick()?;
        }
        Ok(())
    }

    fn encoder(&self) -> String {
        let hosting = self.host.insight().hosting;
        hosting.and_then(|h| h.encoder).unwrap_or_default()
    }

    fn hevc(&self) -> bool {
        self.encoder().starts_with("HEVC")
    }

    /// The stream of the viewer in seat `player`, and why.
    fn place(&self, player: u8) -> Option<(Which, Option<Why>)> {
        let views = self.host.viewer_qualities();
        views
            .iter()
            .find(|v| v.player == player)
            .map(|v| (v.stream, v.why))
    }

    fn state(&self) -> String {
        let guests: Vec<String> = self
            .guests
            .iter()
            .map(|g| {
                format!(
                    "{:?} {} shown {}",
                    self.place(g.player),
                    g.decoder(),
                    g.times().len()
                )
            })
            .collect();
        let costs = self
            .host
            .insight()
            .hosting
            .map(|h| h.encode_us / h.encodes.max(1));
        format!("{} at {costs:?} us; {}", self.encoder(), guests.join("; "))
    }

    /// Two viewers that get HEVC.
    fn of_two(size: (u32, u32), second: Knobs) -> Result<Self> {
        let mut party = Self::new(size)?;
        party.join(HEVC)?;
        party.join(second)?;
        party.until("both get HEVC", |p| {
            p.hevc() && p.guests.iter().all(|g| g.decoder().starts_with("HEVC"))
        })?;
        Ok(party)
    }
}

const MAIN: Option<(Which, Option<Why>)> = Some((Which::Main, None));

#[test]
fn a_viewer_without_hevc_joins_and_leaves_and_the_others_keep_it() -> Result<()> {
    let mut party = Party::of_two(SMALL, HEVC)?;
    // What encoding costs is known by then: the first pictures cost more.
    party.run(Duration::from_secs(2), |_| {})?;
    let joined = Instant::now();
    party.join(H264)?;
    party.run(Duration::from_secs(3), |p| assert!(p.hevc(), "{}", p.state()))?;
    assert_eq!(party.place(4), Some((Which::Low, Some(Why::NoHevc))));
    let third = &party.guests[2];
    let first = third.times().first().copied().context("no picture")?;
    let (wait, gap) = (
        first.duration_since(third.joined),
        third.longest_gap(first).as_millis(),
    );
    assert!(wait < Duration::from_secs(1), "{wait:?}");
    assert!(gap < 300, "{gap} ms without a picture");
    assert!(third.decoder().starts_with("H.264"), "{}", third.decoder());
    // It knows why.
    let state = third.viewer.quality().state.context("nothing said")?;
    assert_eq!((state.stream, state.why), (Which::Low, Some(Why::NoHevc)));
    for guest in &party.guests[..2] {
        let gap = guest.longest_gap(joined).as_millis();
        eprintln!("a viewer joins: {gap} ms at most between two pictures");
        assert!(gap < 200, "{gap} ms without a picture");
    }
    // It leaves.
    let left = Instant::now();
    party.guests.pop();
    party.run(Duration::from_secs(1), |p| assert!(p.hevc(), "{}", p.state()))?;
    assert_eq!((party.place(2), party.place(3)), (MAIN, MAIN));
    for guest in &party.guests {
        let gap = guest.longest_gap(left).as_millis();
        eprintln!("it leaves: {gap} ms at most between two pictures");
        assert!(gap < 200, "{gap} ms without a picture");
    }
    Ok(())
}

#[test]
fn viewers_without_hevc_alone_get_the_main_stream_as_ever() -> Result<()> {
    let mut party = Party::new(SMALL)?;
    party.join(H264)?;
    party.until("a picture", |p| !p.guests[0].times().is_empty())?;
    party.run(Duration::from_secs(2), |p| {
        assert_eq!(p.place(2), MAIN);
        assert!(!p.hevc());
    })?;
    assert!(party.guests[0].times().len() > 60, "{}", party.state());
    Ok(())
}

/// The order they come in does not matter: the one without HEVC was first.
#[test]
fn a_viewer_without_hevc_makes_room_for_the_others() -> Result<()> {
    let mut party = Party::new(SMALL)?;
    party.join(H264)?;
    party.until("a picture", |p| !p.guests[0].times().is_empty())?;
    party.join(HEVC)?;
    party.until("HEVC for the second", |p| {
        p.hevc() && p.place(2) == Some((Which::Low, Some(Why::NoHevc)))
    })?;
    // The one with HEVC leaves: back to the main stream, in H.264.
    party.guests.pop();
    party.until("the main stream again", |p| p.place(2) == MAIN && !p.hevc())?;
    Ok(())
}

#[test]
fn a_decoder_that_fails_goes_back_to_h264_without_a_stop() -> Result<()> {
    // With another viewer that keeps HEVC, and alone.
    for together in [true, false] {
        let failing = Knobs {
            fails_after: Some(120),
            ..HEVC
        };
        let mut party = if together {
            Party::of_two(SMALL, failing)?
        } else {
            let mut party = Party::new(SMALL)?;
            party.join(failing)?;
            party.until("HEVC", Party::hevc)?;
            party
        };
        let since = Instant::now();
        let last = party.guests.len() - 1;
        party.until("H.264", |p| p.guests[last].decoder().starts_with("H.264"))?;
        party.run(Duration::from_secs(2), |_| {})?;
        assert!(party.guests[last].decoder().starts_with("H.264"), "for good");
        assert_eq!(party.hevc(), together, "{}", party.state());
        let gap = party.guests[last].longest_gap(since).as_millis();
        eprintln!("a decoder fails (together: {together}): {gap} ms at most between two pictures");
        assert!(gap <= 300, "{gap} ms without a picture");
    }
    Ok(())
}

#[test]
fn a_viewer_whose_hevc_is_too_slow_gets_h264_first_and_then_the_lighter_stream() -> Result<()> {
    let weak = Knobs {
        // 14 ms for each of these pictures.
        slowness: Duration::from_millis(972),
        ..HEVC
    };
    let mut party = Party::of_two(SMALL, weak)?;
    let since = Instant::now();
    party.until("no more HEVC for it", |p| {
        p.place(3) == Some((Which::Low, Some(Why::NoHevc)))
    })?;
    party.until("a slow PC", |p| {
        p.place(3) == Some((Which::Low, Some(Why::SlowPc)))
    })?;
    assert!(party.hevc(), "the other one keeps HEVC");
    assert_eq!(party.place(2), MAIN);
    let gap = party.guests[1].longest_gap(since).as_millis();
    assert!(gap <= 300, "{gap} ms without a picture");
    Ok(())
}

/// The real thing in small: a PC that decodes 720p in time and nothing bigger.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "a minute, and 720p in time needs an optimised build"
)]
fn a_weak_pc_ends_on_720p_and_stays_there() -> Result<()> {
    let weak = Knobs {
        // 15 ms at 900p, 9.7 at 720p.
        slowness: Duration::from_micros(10_500),
        ..H264
    };
    let mut party = Party::new((1600, 900))?;
    party.join(weak)?;
    party.until("the lighter stream", |p| {
        p.place(2) == Some((Which::Low, Some(Why::SlowPc)))
    })?;
    let since = Instant::now();
    party.run(Duration::from_secs(62), |p| {
        assert_eq!(p.place(2), Some((Which::Low, Some(Why::SlowPc))), "{}", p.state());
    })?;
    let size = party.guests[0].viewer.quality().size;
    assert_eq!(size, Some((1280, 720)));
    let shown = party.guests[0].times().iter().filter(|t| **t >= since).count();
    eprintln!("{shown} pictures in 62 s; {}", party.state());
    // (Not every PC that tests encodes 60 of them a second.)
    assert!(shown > 62 * 30, "{shown} pictures in 62 s");
    Ok(())
}

/// A viewer of which only the packets exist.
struct Peer {
    socket: UdpSocket,
    _seat: TcpStream,
}

impl Peer {
    fn join(party: &Party, token: u64) -> Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        super::roomy(&socket);
        socket.connect(party.address)?;
        socket.set_nonblocking(true)?;
        let seat = sit(party.room, socket.local_addr()?.port(), token)?;
        Ok(Self { socket, _seat: seat })
    }

    fn say(&self, packet: &Packet<'_>) -> Result<()> {
        self.socket.send(&packet.encode())?;
        Ok(())
    }

    /// The datagrams that came.
    fn hear(&self) -> Vec<Vec<u8>> {
        let mut bytes = [0; 2048];
        std::iter::from_fn(|| self.socket.recv(&mut bytes).ok().map(|n| bytes[..n].to_vec())).collect()
    }
}

#[test]
fn a_viewer_that_says_its_pc_is_slow_moves_and_comes_back_when_it_is_not() -> Result<()> {
    let mut party = Party::new(SMALL)?;
    let peers = [Peer::join(&party, 7)?, Peer::join(&party, 8)?];
    let caps = wire::CAP_PROFILES | wire::CAP_HEVC;
    for peer in &peers {
        peer.say(&Packet::Hello { caps })?;
    }
    party.until("two viewers", |p| p.host.viewer_count() == 2)?;
    let news = |slow, seq| peers[0].say(&Packet::PcSlow { slow, seq });
    let slow = Some((Which::Low, Some(Why::SlowPc)));
    // Its first word may find the lighter stream not affordable yet.
    party.until("the lighter stream", |p| {
        let _ = news(true, 9);
        let _ = peers.each_ref().map(|peer| peer.say(&Packet::Hello { caps }));
        p.place(2) == slow
    })?;
    let moved = Instant::now();
    news(false, 10)?;
    party.until("the main stream", |p| p.place(2) == MAIN)?;
    // Not at once: a PC that keeps changing its mind cannot churn the streams.
    assert!(
        moved.elapsed() > Duration::from_millis(2500),
        "{:?}",
        moved.elapsed()
    );
    // A copy of the older news that comes late changes nothing.
    news(true, 9)?;
    party.run(Duration::from_millis(700), |p| assert_eq!(p.place(2), MAIN))?;
    // The word that it is over may be lost: it stops saying it is slow.
    news(true, 11)?;
    party.until("the lighter stream again", |p| p.place(2) == slow)?;
    let since = Instant::now();
    party.until("the main stream again", |p| {
        let _ = peers.each_ref().map(|peer| peer.say(&Packet::Hello { caps }));
        p.place(2) == MAIN
    })?;
    assert!(since.elapsed() > Duration::from_secs(4), "{:?}", since.elapsed());
    Ok(())
}

/// The lighter stream's pictures are 720p at most, and say so.
#[test]
fn a_slow_pc_gets_720p_of_a_bigger_picture() -> Result<()> {
    let mut party = Party::new((1600, 900))?;
    let peer = Peer::join(&party, 7)?;
    // The host sends pictures from the seat on, and hears nobody before it: a
    // real viewer says these again every second, this one until they arrived.
    let deadline = Instant::now() + Duration::from_secs(20);
    let asked = 720;
    loop {
        peer.say(&Packet::PcSlow { slow: true, seq: 1 })?;
        peer.say(&Packet::Hello {
            caps: wire::CAP_PROFILES,
        })?;
        peer.say(&Packet::Ping { stamp: asked })?;
        party.host.poll();
        // An answer to the last of them: the others were heard.
        let answers =
            |bytes: &Vec<u8>| matches!(Packet::decode(bytes), Some(Packet::Pong { stamp }) if stamp == asked);
        if peer.hear().iter().any(answers) {
            break;
        }
        anyhow::ensure!(Instant::now() < deadline, "the host never heard the viewer");
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut repair = Repair::default();
    let mut shown = Frame::default();
    party.until("a picture", |_| {
        for datagram in peer.hear() {
            if let Some(Packet::Video { fragment, data }) = Packet::decode(&datagram) {
                assert_eq!(
                    (fragment.picture.width, fragment.picture.height),
                    (1280, 720),
                    "nothing else was ever sent"
                );
                assert_eq!(fragment.picture.aspect_milli, 1778);
                repair.push(&fragment, data, Instant::now());
            }
        }
        repair.pop(Instant::now()).is_some_and(|picture| {
            VideoDecoder::new()
                .and_then(|mut decoder| decoder.decode(&picture.bitstream, &mut shown))
                .unwrap_or(false)
        })
    })?;
    assert_eq!((shown.width, shown.height), (1280, 720));
    Ok(())
}

/// What the network does to the packets on their way to one viewer.
struct Wire {
    port: u16,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Wire {
    /// Between the host at `host` and the viewer at `viewer`; `drop` says
    /// which video pieces are lost.
    fn new(
        host: SocketAddr,
        viewer: SocketAddr,
        mut drop: impl FnMut(&Fragment) -> bool + Send + 'static,
    ) -> Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        super::roomy(&socket);
        socket.set_read_timeout(Some(Duration::from_millis(20)))?;
        let port = socket.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let worker = std::thread::spawn(move || {
            let mut bytes = [0; 2048];
            while !stopped.load(Ordering::Relaxed) {
                let Ok((n, from)) = socket.recv_from(&mut bytes) else {
                    continue;
                };
                let to = if from == host { viewer } else { host };
                let lost = match Packet::decode(&bytes[..n]) {
                    Some(Packet::Video { fragment, .. }) => drop(&fragment),
                    _ => false,
                };
                if !lost {
                    let _ = socket.send_to(&bytes[..n], to);
                }
            }
        });
        Ok(Self {
            port,
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// One viewer with HEVC behind a network that loses what `drop` says.
fn behind(drop: impl FnMut(&Fragment) -> bool + Send + 'static) -> Result<(Party, Wire)> {
    let mut party = Party::new(SMALL)?;
    let port = free_port()?;
    let wire = Wire::new(party.address, local(port), drop)?;
    party.join_through(HEVC, port, wire.port, local(wire.port))?;
    party.until("HEVC", |p| p.guests[0].decoder().starts_with("HEVC"))?;
    Ok((party, wire))
}

/// How far the picture on screen is from the one the host just sent.
fn shown_against_sent(party: &mut Party) -> Result<f64> {
    // The last picture stands still until it is on screen.
    let still = party.last.clone();
    let before = party.guests[0].times().len();
    party.host.send_media(Some((&still, 0.0)), 48_000.0, &[])?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while party.guests[0].times().len() == before {
        anyhow::ensure!(Instant::now() < deadline, "no picture");
        std::thread::sleep(Duration::from_millis(1));
    }
    party.guests[0].viewer.collect();
    Ok(host::with(|h| difference(&h.frame, &still)))
}

#[test]
fn three_lost_hevc_pictures_are_repaired_without_a_key_picture() -> Result<()> {
    // The pictures lost, and what went by since: keys and recoveries.
    let losing: Arc<Mutex<Option<u32>>> = Arc::default();
    let seen: Arc<Mutex<(u32, u32)>> = Arc::default();
    let (lost, counted) = (Arc::clone(&losing), Arc::clone(&seen));
    let (mut party, _wire) = behind(move |fragment| {
        let first = *lost.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(first) = first.filter(|first| fragment.frame >= *first) else {
            return false;
        };
        if fragment.frame < first + 3 {
            return true; // and every copy
        }
        if fragment.index == 0 && !fragment.resent {
            assert!(matches!(fragment.coding, Coding::Hevc { .. }));
            let mut counted = counted.lock().unwrap_or_else(PoisonError::into_inner);
            counted.0 += u32::from(fragment.key);
            counted.1 += u32::from(fragment.recovery);
        }
        false
    })?;
    // Time for a reference both ends hold.
    party.run(Duration::from_secs(2), |_| {})?;
    let clean = shown_against_sent(&mut party)?;
    *losing.lock().unwrap_or_else(PoisonError::into_inner) = Some(party.made + 3);
    let since = Instant::now();
    party.run(Duration::from_secs(1), |_| {})?;
    let (keys, recoveries) = *seen.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(keys, 0, "a key picture");
    assert!(recoveries >= 1, "no recovery picture");
    assert!(party.guests[0].longest_gap(since) < Duration::from_millis(400));
    let after = shown_against_sent(&mut party)?;
    eprintln!("difference {clean:.2} before the loss, {after:.2} after");
    assert!(after < clean + 1.0, "{after} against {clean} before the loss");
    assert!(party.guests[0].decoder().starts_with("HEVC"), "loss is no reason");
    Ok(())
}

#[test]
fn hevc_survives_twenty_seconds_of_loss() -> Result<()> {
    let lossy = Arc::new(AtomicBool::new(false));
    let on = Arc::clone(&lossy);
    let mut dice = 12_345u32;
    let (mut party, _wire) = behind(move |_| {
        dice = dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        on.load(Ordering::Relaxed) && (dice >> 16) % 100 < 5
    })?;
    party.run(Duration::from_secs(1), |_| {})?;
    let clean = shown_against_sent(&mut party)?;
    lossy.store(true, Ordering::Relaxed);
    party.run(Duration::from_secs(20), |_| {})?;
    lossy.store(false, Ordering::Relaxed);
    party.run(Duration::from_secs(1), |_| {})?;
    let after = shown_against_sent(&mut party)?;
    eprintln!("difference {clean:.2} before, {after:.2} after 20 s of loss");
    assert!(after < clean + 1.5, "{after} against {clean} before");
    assert!(party.guests[0].decoder().starts_with("HEVC"), "loss is no reason");
    Ok(())
}

#[test]
fn a_v0_14_1_viewer_gets_h264_it_reads_and_nothing_it_misreads() -> Result<()> {
    let mut party = Party::new(SMALL)?;
    party.join(HEVC)?;
    party.until("HEVC", |p| p.guests[0].decoder().starts_with("HEVC"))?;
    let peer = Peer::join(&party, 9)?;
    let mut repair = Repair::default();
    let mut decoder = VideoDecoder::new()?;
    let mut shown = Frame::default();
    let mut pictures = 0;
    party.run(Duration::from_secs(3), |_| {
        let _ = peer.socket.send(&old::Packet::Hello.encode());
        for datagram in peer.hear() {
            match old::Packet::decode(&datagram) {
                // It takes every video packet it reads for H.264.
                Some(old::Packet::Video { .. }) => {
                    let Some(Packet::Video { fragment, data }) = Packet::decode(&datagram) else {
                        panic!("not video");
                    };
                    assert_eq!(fragment.coding, Coding::H264);
                    repair.push(&fragment, data, Instant::now());
                }
                Some(
                    old::Packet::Audio { .. }
                    | old::Packet::Hello
                    | old::Packet::Ping { .. }
                    | old::Packet::Pong { .. },
                )
                | None => {}
                Some(other) => panic!("a viewer never gets {other:?}"),
            }
        }
        while let Some(picture) = repair.pop(Instant::now()) {
            assert!(
                decoder
                    .decode(&picture.bitstream, &mut shown)
                    .is_ok_and(|shown| shown)
            );
            pictures += 1;
        }
    })?;
    assert!(pictures > 60, "{pictures} pictures");
    assert_eq!(party.place(3), MAIN, "it cannot follow another stream");
    assert!(!party.hevc(), "nobody gets HEVC next to it");
    assert!(party.guests[0].decoder().starts_with("H.264"));
    Ok(())
}

#[test]
fn a_v0_14_1_host_is_watched_as_ever() -> Result<()> {
    let host = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    host.set_nonblocking(true)?;
    let port = free_port()?;
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let seat = TcpStream::connect(listener.local_addr()?)?;
    let mut guest = Guest::watch(host.local_addr()?, port, 2, seat, HEVC)?;
    let mut encoder = None;
    let mut hello = false;
    let mut bytes = [0; 2048];
    for number in 1..=60 {
        let frame = scene(SMALL, number);
        encoder = VideoEncoder::for_stream(encoder, &frame, 1.0, Role::Cpu, false)?;
        let request = if number % 20 == 1 {
            Request::Key
        } else {
            Request::Next
        };
        let made = encoder
            .as_mut()
            .context("no encoder")?
            .encode_with(&frame, request, number)?;
        let picture = old::Picture {
            width: 160,
            height: 90,
            aspect_milli: 1778,
        };
        for datagram in old::fragments(number, made.key, picture, old::wall_ms(), &made.bitstream, 1) {
            host.send_to(&datagram, local(port))?;
        }
        guest.viewer.step(Pad::default());
        while let Ok((n, _)) = host.recv_from(&mut bytes) {
            hello |= matches!(old::Packet::decode(&bytes[..n]), Some(old::Packet::Hello));
        }
        std::thread::sleep(TICK);
    }
    assert!(hello, "the host never heard a hello");
    assert!(guest.times().len() > 30, "{} pictures", guest.times().len());
    assert!(guest.decoder().starts_with("H.264"), "{}", guest.decoder());
    Ok(())
}

/// Nothing pretended: this PC's graphics card encodes and decodes.
/// `OVERLAN_PLAY_ENCODER=amf` or `nvenc` picks the one that encodes. Alone in
/// its process: it has the viewers read their pictures back into memory.
#[cfg(windows)]
#[test]
#[ignore = "needs a graphics card with HEVC, and an optimised build"]
fn real_cards_play_hevc_through_losses_and_a_viewer_without_it() -> Result<()> {
    const REAL: Knobs = Knobs { hevc: None, ..HEVC };
    super::decoder::set_interop(false);
    let lossy = Arc::new(AtomicBool::new(false));
    let on = Arc::clone(&lossy);
    let mut dice = 12_345u32;
    let mut party = Party::new((1280, 720))?;
    party.host.game_runs_apart(); // as for a Switch game
    let port = free_port()?;
    let wire = Wire::new(party.address, local(port), move |_| {
        dice = dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        on.load(Ordering::Relaxed) && (dice >> 16) % 100 < 5
    })?;
    party.join_through(REAL, port, wire.port, local(wire.port))?;
    party.join(REAL)?;
    fake_hevc::pretend(REAL);
    let hevc = |p: &Party| {
        p.encoder().contains("HEVC") && p.guests[..2].iter().all(|g| g.decoder().starts_with("HEVC"))
    };
    party.until("HEVC on the cards", |p| hevc(p))?;
    party.run(Duration::from_secs(3), |_| {})?;
    let clean = shown_against_sent(&mut party)?;
    eprintln!("{}; difference {clean:.2}", party.state());
    assert!(clean < 6.0, "the pictures differ by {clean}");

    lossy.store(true, Ordering::Relaxed);
    let since = Instant::now();
    party.run(Duration::from_secs(10), |_| {})?;
    lossy.store(false, Ordering::Relaxed);
    let gap = party.guests[0].longest_gap(since).as_millis();
    party.run(Duration::from_secs(2), |_| {})?;
    let after = shown_against_sent(&mut party)?;
    eprintln!("5 % loss for 10 s: {gap} ms at most without a picture, difference {after:.2} afterwards");
    assert!(after < clean + 1.5, "{after} against {clean} before the loss");
    assert!(hevc(&party), "{}", party.state());

    let joined = Instant::now();
    party.join(H264)?;
    fake_hevc::pretend(REAL);
    party.run(Duration::from_secs(4), |_| {})?;
    eprintln!("a viewer without HEVC joins: {}", party.state());
    assert!(hevc(&party), "{}", party.state());
    assert_eq!(party.place(4), Some((Which::Low, Some(Why::NoHevc))));
    assert!(party.guests[2].times().len() > 60, "{}", party.state());
    let gap = party.guests[0].longest_gap(joined).as_millis();
    eprintln!("{gap} ms at most between two pictures of the others");
    assert!(gap < 300, "{gap} ms without a picture");
    Ok(())
}
