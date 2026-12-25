//! A real viewer and a real host over loopback UDP, seated by a real room:
//! the seat handshake, exact RGB pictures, a reseat at the same address and
//! a viewer that comes back by itself.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use overlan_lobby::{CAP_REJOIN, Joiner, Mode, NO_GAME, Room, Table};

use super::preference::Preference;
use super::quality::Quality;
use super::wire::{self, Packet};
use super::{ShareHost, ShareViewer};
use crate::libretro::host::{self, Frame};
use crate::pad::Pad;
use crate::session::{PlayerView, Rejoiner, Signal, Status};

fn pad(buttons: u16, x: i8) -> Pad {
    Pad {
        buttons,
        sticks: [x, 0, 0, 0],
    }
}

fn free_port() -> Result<u16> {
    Ok(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port())
}

fn room(seats: u8) -> Result<Room> {
    Ok(Room::open(
        0,
        Table {
            title: "test".into(),
            console: None,
            game: NO_GAME.into(),
            size: 0,
            core: "-".into(),
            mode: Mode::Share,
            udp_port: 0,
            delay: 0,
            options: BTreeMap::new(),
            seats,
            host_name: "P1".into(),
            screens: false,
            content: None,
        },
    )?)
}

/// The viewer listening on UDP `port`, as it takes its seat in `room` again.
fn again(room: SocketAddr, port: u16) -> Rejoiner {
    Rejoiner {
        room,
        game: NO_GAME.into(),
        core: "-".into(),
        name: "P2".into(),
        udp_port: port,
        token: 7,
        way: overlan_lobby::JoinWay::Play,
        watched: None,
    }
}

/// Takes a seat in `room` for a viewer listening on UDP `port`.
fn sit(room: SocketAddr, port: u16) -> Result<TcpStream> {
    sit_as(room, port, "P2", 7)
}

fn sit_as(room: SocketAddr, port: u16, name: &str, token: u64) -> Result<TcpStream> {
    let joiner = Joiner {
        game: NO_GAME,
        core: "-",
        udp_port: port,
        name,
        caps: CAP_REJOIN,
        token,
        way: overlan_lobby::JoinWay::Play,
    };
    Ok(overlan_lobby::join(room, joiner, Duration::ZERO)?.1)
}

/// A seat connection for the viewer itself (the host's notices), and the
/// listener that keeps it open.
fn notices() -> Result<(TcpListener, TcpStream)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let seat = TcpStream::connect(listener.local_addr()?)?;
    Ok((listener, seat))
}

/// Steps the viewer and polls the host until the host plays `want`.
fn until_played(guest: &mut ShareViewer, host: &mut ShareHost, send: Pad, want: &[(u8, Pad)], what: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        guest.step(send);
        host.poll();
        if host.pads() == want {
            return;
        }
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Polls the host until it lets the viewer go.
fn until_gone(host: &mut ShareHost) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !host.pads().is_empty() {
        host.poll();
        assert!(Instant::now() < deadline, "the viewer never left");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn real_viewer_negotiates_then_displays_native_rgb_over_udp() -> Result<()> {
    let room = room(1)?;
    let room_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, room.port()));
    let (host_port, viewer_port) = (free_port()?, free_port()?);
    let _seat = sit(room_addr, viewer_port)?;
    let mut host = ShareHost::start(room, host_port, Quality::Auto, "P1")?;
    host.set_probe_limit(Duration::MAX);
    let host_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, host_port));
    let (_notices, notice_seat) = notices()?;
    let mut guest = ShareViewer::start(host_addr, viewer_port, notice_seat, again(room_addr, viewer_port))?
        .with_players("P1", "P2", 2);
    let (tx, ready) = mpsc::channel();
    guest.set_waker(Box::new(move || {
        let _ = tx.send(());
    }));
    guest.step(pad(1, 22));
    // Release while the seat is negotiating. Preserve the initial tap
    // on the first verified update, but use the newest analog value.
    until_played(
        &mut guest,
        &mut host,
        pad(0, 40),
        &[(2, pad(1, 40))],
        "first tap lost during seat negotiation",
    );
    let pixels = [vec![0x00ff_00ff; 16], vec![0x0011_cc33; 15]].concat().repeat(17);
    let frame = Frame {
        width: 31,
        height: 17,
        pixels: pixels.clone(),
    };
    host.send_media(Some((&frame, 1.33)), 48000.0, &[])?;
    ready.recv_timeout(Duration::from_secs(2))?;
    assert!(guest.collect());
    host::with(|h| {
        assert_eq!(h.frame.pixels, pixels);
        let geo = h.geometry.as_ref().unwrap_or_else(|| panic!("missing geometry"));
        assert_eq!(
            (geo.base_width, geo.base_height, geo.max_width, geo.max_height),
            (31, 17, 31, 17)
        );
        assert!((geo.aspect_ratio - 1.33).abs() < 0.001);
    });
    guest.step(Pad::default());
    assert!(matches!(guest.status(), Status::Watching { .. }));
    assert_eq!(guest.players().len(), 2);
    guest.report_speed(Some(60.0));
    assert_eq!(guest.speeds().len(), 2);
    let av = ShareViewer::initial_av();
    assert!(av.timing.fps > 0.0 && av.geometry.base_width > 0);
    drop(guest);
    until_gone(&mut host);
    Ok(())
}

#[test]
fn real_viewer_recovers_controls_after_same_address_reseat() -> Result<()> {
    let room = room(1)?;
    let room_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, room.port()));
    let (host_port, viewer_port) = (free_port()?, free_port()?);
    let seat = sit(room_addr, viewer_port)?;
    let mut host = ShareHost::start(room, host_port, Quality::Auto, "P1")?;
    host.set_probe_limit(Duration::MAX);
    let host_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, host_port));
    let (_notices, notice_seat) = notices()?;
    let mut guest = ShareViewer::start(host_addr, viewer_port, notice_seat, again(room_addr, viewer_port))?
        .with_players("P1", "P2", 2);
    until_played(
        &mut guest,
        &mut host,
        pad(1, 22),
        &[(2, pad(1, 22))],
        "initial seat never bound",
    );
    // The same UDP address sits down again after the viewer accepted the
    // previous challenge; the new seat invalidates it.
    drop(seat);
    until_gone(&mut host);
    let _seat = sit(room_addr, viewer_port)?;
    until_played(
        &mut guest,
        &mut host,
        pad(2, 33),
        &[(2, pad(2, 33))],
        "controls did not recover after reseat",
    );
    drop(guest);
    until_gone(&mut host);
    Ok(())
}

#[test]
fn a_viewer_whose_seat_drops_comes_back_and_plays_again() -> Result<()> {
    let room = room(1)?;
    let room_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, room.port()));
    let (host_port, viewer_port) = (free_port()?, free_port()?);
    let seat = sit(room_addr, viewer_port)?;
    let cable = seat.try_clone()?;
    let mut host = ShareHost::start(room, host_port, Quality::Auto, "P1")?;
    let host_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, host_port));
    let mut guest = ShareViewer::start(host_addr, viewer_port, seat, again(room_addr, viewer_port))?
        .with_players("P1", "P2", 2);
    until_played(
        &mut guest,
        &mut host,
        pad(1, 22),
        &[(2, pad(1, 22))],
        "initial seat never bound",
    );
    cable.shutdown(Shutdown::Both)?;
    until_gone(&mut host);
    until_played(
        &mut guest,
        &mut host,
        pad(2, 33),
        &[(2, pad(2, 33))],
        "the viewer did not come back with its controls",
    );
    let numbers: Vec<_> = guest.players().iter().map(|p| (p.number, p.me)).collect();
    assert_eq!(numbers, [(1, false), (2, true)]);
    Ok(())
}

#[test]
fn a_viewer_back_in_another_seat_frees_its_old_one() -> Result<()> {
    let room = room(2)?;
    let room_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, room.port()));
    let (host_port, viewer_port) = (free_port()?, free_port()?);
    let mut host = ShareHost::start(room, host_port, Quality::Auto, "P1")?;
    let _old = sit(room_addr, viewer_port)?;
    // The app started over: same address, new token, old seat still open.
    let _new = sit_as(room_addr, viewer_port, "P2", 8)?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while host.seat_rows().len() != 1 || host.pads() != [(3, Pad::default())] {
        host.poll();
        assert!(Instant::now() < deadline, "the old seat stayed");
        std::thread::sleep(Duration::from_millis(1));
    }
    // A friend finds the old seat free.
    let _friend = sit_as(room_addr, free_port()?, "P3", 9)?;
    Ok(())
}

#[test]
fn a_screen_played_elsewhere_takes_its_buttons_from_its_one_viewer() -> Result<()> {
    let room = room(1)?;
    let room_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, room.port()));
    let (host_port, viewer_port) = (free_port()?, free_port()?);
    let seat = sit(room_addr, viewer_port)?;
    let cable = seat.try_clone()?;
    let mut host = ShareHost::start(room, host_port, Quality::Auto, "P1")?;
    let host_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, host_port));
    // The viewer sat down but has said nothing: neutral buttons. The host
    // hears about the seat from the room on its own thread, so wait for it.
    assert_eq!(host.viewer_pad(), Pad::default());
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        host.poll();
        if host.viewer_count() == 1 {
            break;
        }
        assert!(Instant::now() < deadline, "the seated viewer was never counted");
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut guest = ShareViewer::start(host_addr, viewer_port, seat, again(room_addr, viewer_port))?
        .with_players("P1", "P2", 2);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        guest.step(pad(1, 22));
        if host.viewer_pad() == pad(1, 22) {
            break;
        }
        assert!(Instant::now() < deadline, "the viewer's buttons never arrived");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(host.viewer_count(), 1);
    // The viewer is told who plays the game shown, with its own controller.
    host.show_game(&[view(1, "Host", false), view(2, "Bo", false), view(3, "P2", true)]);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        guest.step(pad(1, 22));
        host.viewer_pad();
        let numbers: Vec<_> = guest
            .players()
            .iter()
            .map(|p| (p.number, p.name.clone(), p.me))
            .collect();
        if numbers
            == [
                (1, "P1".to_owned(), false),
                (3, "P2".to_owned(), true),
                (2, "Bo".to_owned(), false),
            ]
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the game's players never arrived: {numbers:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // It lets go of the buttons when the viewer is gone.
    cable.shutdown(Shutdown::Both)?;
    drop(guest);
    let deadline = Instant::now() + Duration::from_secs(3);
    while host.viewer_count() != 0 {
        host.viewer_pad();
        assert!(Instant::now() < deadline, "the viewer never left");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(host.viewer_pad(), Pad::default());
    Ok(())
}

/// The automatic scale after one viewer reported (loss, queue) `bad` for a
/// while and another nothing. Both can do `caps`, and the first chose `pref`.
fn scale_with_one_full_link(bad: (u16, u16), caps: u8, pref: Preference) -> Result<f64> {
    let room = room(2)?;
    let room_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, room.port()));
    let host_port = free_port()?;
    let mut host = ShareHost::start(room, host_port, Quality::Auto, "P1")?;
    let mut guests = Vec::new();
    for token in [7, 8] {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        socket.connect((Ipv4Addr::LOCALHOST, host_port))?;
        let seat = sit_as(room_addr, socket.local_addr()?.port(), "P", token)?;
        guests.push((socket, seat));
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while host.viewer_count() < 2 {
        host.poll();
        assert!(Instant::now() < deadline, "the viewers never sat down");
        std::thread::sleep(Duration::from_millis(1));
    }
    let frame = Frame {
        // Quick to encode twice: a slow PC has no lighter stream.
        width: 320,
        height: 240,
        pixels: vec![0; 320 * 240],
    };
    host.send_media(Some((&frame, 0.0)), 48000.0, &[])?;
    for (socket, _) in &guests {
        socket.send(&Packet::Hello { caps }.encode())?;
    }
    let pref = pref.byte();
    guests[0].0.send(&Packet::Prefer { pref, seq: 1 }.encode())?;
    for _ in 0..6 {
        for ((socket, _), (loss_permille, queued_ms)) in guests.iter().zip([bad, (0, 0)]) {
            let report = Packet::Report {
                loss_permille,
                queued_ms,
            };
            socket.send(&report.encode())?;
        }
        host.poll();
        host.send_media(Some((&frame, 0.0)), 48000.0, &[])?;
        std::thread::sleep(Duration::from_millis(450));
    }
    Ok(host.insight().hosting.map_or(0.0, |hosting| hosting.scale))
}

#[test]
fn the_stream_follows_a_full_link_that_has_no_lighter_one_to_go_to() -> Result<()> {
    // The first report always counts; the ones after it must too.
    let dropping = scale_with_one_full_link((150, 60), 0, Preference::Auto)?;
    assert!(dropping < 0.6, "loss and a queue: {dropping}");
    // Only a queue: the other viewer's clean reports must not hide it.
    let queuing = scale_with_one_full_link((0, 60), 0, Preference::Auto)?;
    assert!(queuing < 1.0, "a queue alone: {queuing}");
    Ok(())
}

/// Seen in a real session: a friend with poor Wi-Fi chose Maximum, and
/// everybody got 540p for minutes.
#[test]
fn a_viewer_that_chose_the_best_picture_does_not_take_it_from_the_others() -> Result<()> {
    for pref in [Preference::Auto, Preference::Max] {
        let scale = scale_with_one_full_link((60, 60), wire::CAP_PROFILES, pref)?;
        assert!(scale >= 1.0, "{pref:?}: {scale}");
    }
    Ok(())
}

fn view(number: usize, name: &str, me: bool) -> PlayerView {
    PlayerView {
        number,
        name: name.to_owned(),
        me,
        signal: if me {
            Signal::Me
        } else {
            Signal::Good { ping_ms: None }
        },
    }
}

/// A room with one seat, its viewer gone by `leave`: whether another friend
/// gets the seat.
fn seat_is_free_after(leave: impl FnOnce(ShareViewer, TcpStream)) -> Result<bool> {
    let room = room(1)?;
    let room_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, room.port()));
    let (host_port, viewer_port) = (free_port()?, free_port()?);
    let seat = sit(room_addr, viewer_port)?;
    let mut host = ShareHost::start(room, host_port, Quality::Auto, "P1")?;
    let host_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, host_port));
    let (_notices, notice_seat) = notices()?;
    let mut guest = ShareViewer::start(host_addr, viewer_port, notice_seat, again(room_addr, viewer_port))?;
    until_played(
        &mut guest,
        &mut host,
        pad(1, 0),
        &[(2, pad(1, 0))],
        "the viewer never played",
    );
    leave(guest, seat);
    until_gone(&mut host);
    Ok(sit_as(room_addr, free_port()?, "Cy", 9).is_ok())
}

#[test]
fn only_a_viewer_who_says_goodbye_gives_up_the_seat() -> Result<()> {
    // Closing the window says goodbye; the seat's connection goes later.
    assert!(seat_is_free_after(|guest, seat| {
        drop(guest);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(5));
            drop(seat);
        });
    })?);
    // A connection that drops is not a goodbye.
    assert!(!seat_is_free_after(|guest, seat| {
        drop(seat);
        std::mem::forget(guest);
    })?);
    Ok(())
}

/// A game's picture that is as hard to encode as a race seen from the driver's
/// seat: detail that moves, and some of it new each time.
fn busy_picture(at: u32) -> Frame {
    let (width, height) = (1280u32, 720u32);
    let mut pixels = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            let cell = |x: u32, y: u32, size: u32, salt: u32| {
                let mut n =
                    (x / size).wrapping_mul(0x9E37_79B1) ^ (y / size).wrapping_mul(0x85EB_CA77) ^ salt;
                n ^= n >> 15;
                n = n.wrapping_mul(0x2C1B_3C6D);
                (n ^ (n >> 12)) & 0xff
            };
            let far = cell(x + at * 3, y, 40, 1);
            let near = cell(x + at * 9, y + at * 2, 6, 2) / 4;
            let new = cell(x, y, 16, at) / 16;
            let grey = (far / 2 + near + new).min(255);
            pixels.push((grey << 16) | ((grey * 3 / 4) << 8) | ((255 - grey) / 2));
        }
    }
    Frame {
        width,
        height,
        pixels,
    }
}

/// Shares a busy game for `OVERLAN_TEST_SECS` over the connection
/// `OVERLAN_PLAY_TEST_NET` describes, at the quality `OVERLAN_TEST_QUALITY`,
/// and tells what the friend saw every five seconds. Only an optimized build
/// is quick enough for it.
#[test]
#[ignore = "measures for as long as it is told to"]
#[allow(clippy::print_stdout)] // a report for the person running it
fn a_friend_watches_over_a_poor_connection() -> Result<()> {
    let text = |name: &str| std::env::var(name).unwrap_or_default();
    if !text("RUST_LOG").is_empty() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_ansi(false)
            .try_init();
    }
    let secs: u64 = text("OVERLAN_TEST_SECS").parse().unwrap_or(30);
    let quality = match text("OVERLAN_TEST_QUALITY").as_str() {
        "high" => Quality::High,
        "medium" => Quality::Medium,
        "low" => Quality::Low,
        _ => Quality::Auto,
    };
    let room = room(1)?;
    let room_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, room.port()));
    let (host_port, viewer_port) = (free_port()?, free_port()?);
    let seat = sit(room_addr, viewer_port)?;
    let mut host = ShareHost::start(room, host_port, quality, "P1")?;
    let host_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, host_port));
    let mut guest = ShareViewer::start(host_addr, viewer_port, seat, again(room_addr, viewer_port))?
        .with_players("P1", "P2", 2);
    let pictures: Vec<Frame> = (0..120).map(busy_picture).collect();
    let tick = Duration::from_micros(16_667);
    let begun = Instant::now();
    let (mut shown, mut gap, mut last) = (0u32, Duration::ZERO, Instant::now());
    let (mut all, mut size) = (0u32, (0, 0));
    for n in 0u32.. {
        let due = begun + tick * n;
        loop {
            host.poll();
            guest.step(Pad::default());
            guest.collect();
            if host::with(|h| {
                size = (h.frame.width, h.frame.height);
                std::mem::take(&mut h.frame_ready)
            }) {
                shown += 1;
                gap = gap.max(last.elapsed());
                last = Instant::now();
            }
            if Instant::now() >= due {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let sound: Vec<i16> = (0..1600u32)
            .map(|i| i16::try_from((i + n * 1600) * 977 % 9000).unwrap_or(0))
            .collect();
        // There and back, so that nothing jumps.
        let at = n as usize % 238;
        host.send_media(Some((&pictures[at.min(238 - at)], 1.78)), 48000.0, &sound)?;
        if n % 300 == 299 {
            println!(
                "{:3} s: {:4.1} pictures/s, longest stop {:4} ms, {}x{}",
                begun.elapsed().as_secs(),
                f64::from(shown) / 5.0,
                gap.as_millis(),
                size.0,
                size.1
            );
            all += shown;
            (shown, gap) = (0, Duration::ZERO);
        }
        if begun.elapsed().as_secs() >= secs {
            break;
        }
    }
    println!("all: {all} pictures in {secs} s");
    Ok(())
}
