//! Offline loopback checks. The host, UDP codec, ADPCM, seat input, streams
//! and counters are the real modules. Stand-ins below replace the lobby, UI,
//! core, Opus and H.264.

// Only the host's side of the shared modules is compiled here: what the
// viewer, the menus and the stats panel use is never called.
#![allow(dead_code)]

use std::cell::Cell;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use encoder::{Request, VideoEncoder as HostEncoder};
use host::ShareHost;
use libretro::host::Frame;
use pad::Pad;
use wire::{Binding, Packet};

#[path = "../src/share/adpcm.rs"]
mod adpcm;
#[path = "../src/share/exact.rs"]
mod exact;
#[path = "../src/share/host.rs"]
mod host;
#[path = "../src/share/input.rs"]
mod input;
#[path = "../src/share/ltr.rs"]
mod ltr;
#[path = "../src/share/preference.rs"]
mod preference;
#[path = "../src/share/profile.rs"]
mod profile;
#[path = "../src/share/relay.rs"]
mod relay;
#[path = "../src/share/scale.rs"]
mod scale;
#[path = "../src/session/speed.rs"]
mod speed;
#[path = "../src/share/stats.rs"]
mod stats;
#[path = "../src/share/stream.rs"]
mod stream;
#[path = "../src/share/wire.rs"]
mod wire;
#[path = "../src/share/wire_v0_14_1.rs"]
mod wire_v0_14_1;

fn pad(buttons: u16, x: i8) -> Pad {
    Pad {
        buttons,
        sticks: [x, 0, 0, 0],
    }
}

struct Desk {
    host: ShareHost,
    guests: [UdpSocket; 2],
    joins: mpsc::Sender<Guest>,
    events: Vec<mpsc::Sender<Heard>>,
}

impl Desk {
    fn new() -> Result<Self> {
        let (joins, rx) = mpsc::channel();
        let host = ShareHost::start(Room(rx, Cell::new(None)), 0, quality::Quality::Auto, "P1")?;
        let socket = || -> Result<UdpSocket> {
            let s = UdpSocket::bind(("127.0.0.1", 0))?;
            s.connect(("127.0.0.1", PORT.get()))?;
            s.set_read_timeout(Some(Duration::from_secs(3)))?;
            Ok(s)
        };
        let mut desk = Self {
            host,
            guests: [socket()?, socket()?],
            joins,
            events: Vec::new(),
        };
        desk.join(0, 2)?;
        desk.join(1, 3)?;
        assert_eq!(desk.host.poll(), 3);
        Ok(desk)
    }

    fn join(&mut self, index: usize, player: u8) -> Result<()> {
        let (tx, stream) = mpsc::channel();
        self.events.push(tx);
        self.joins
            .send(Guest {
                udp: self.guests[index].local_addr()?,
                player,
                name: format!("P{player}"),
                stream: Ok(stream),
                caps: 0,
            })
            .map_err(|_| anyhow::anyhow!("test lobby closed"))
    }

    fn input(&self, index: usize, seq: u32, value: Pad) -> Result<()> {
        self.send_input(index, seq, value, Binding::Legacy)
    }

    fn send_input(&self, index: usize, seq: u32, value: Pad, binding: Binding) -> Result<()> {
        let packet = Packet::Input {
            binding,
            seq,
            pad: value,
            stamp: wire::wall_ms(),
        };
        self.guests[index].send(&packet.encode())?;
        Ok(())
    }

    fn offer(&mut self, index: usize, nonce: u64) -> Result<u64> {
        self.send_input(index, 1, Pad::default(), Binding::Offer(nonce))?;
        self.host.poll();
        let mut buf = [0; 1500];
        loop {
            let n = self.guests[index].recv(&mut buf)?;
            if let Some(Packet::Challenge { client, seat }) = Packet::decode(&buf[..n])
                && client == nonce
            {
                return Ok(seat);
            }
        }
    }
}

#[test]
fn late_bye_cannot_remove_a_new_seat_before_binding() -> Result<()> {
    let mut d = Desk::new()?;
    d.join(0, 2)?;
    d.guests[0].send(&Packet::Bye.encode())?;
    d.host.poll();
    assert_eq!(d.host.pads(), [(3, Pad::default()), (2, Pad::default())]);
    let seat = d.offer(0, 456)?;
    d.guests[0].send(&Packet::Bye.encode())?;
    d.send_input(0, 2, pad(1, 0), Binding::Bound { client: 456, seat })?;
    d.host.poll();
    assert_eq!(d.host.pads(), [(3, Pad::default()), (2, pad(1, 0))]);
    Ok(())
}

#[test]
fn reused_port_rejects_delayed_controls_and_departures() -> Result<()> {
    let mut d = Desk::new()?;
    let old = d.offer(0, 123)?;
    d.send_input(
        0,
        2,
        pad(1, 1),
        Binding::Bound {
            client: 123,
            seat: old,
        },
    )?;
    d.host.poll();
    assert_eq!(d.host.pads()[0].1, pad(1, 1));
    d.join(0, 2)?;
    d.send_input(
        0,
        30,
        pad(2, 2),
        Binding::Bound {
            client: 123,
            seat: old,
        },
    )?;
    d.host.poll();
    assert_eq!(d.host.pads()[1].1, Pad::default());
    let new = d.offer(0, 456)?;
    assert_ne!(old, new);
    d.input(0, 200, pad(8, 8))?;
    d.send_input(
        0,
        2,
        pad(4, 4),
        Binding::Bound {
            client: 456,
            seat: new,
        },
    )?;
    d.input(0, 201, pad(8, 8))?;
    d.send_input(
        0,
        30,
        pad(2, 2),
        Binding::Bound {
            client: 456,
            seat: old,
        },
    )?;
    d.guests[0].send(&Packet::Leave { seat: old }.encode())?;
    d.guests[0].send(&Packet::Bye.encode())?;
    d.host.poll();
    assert_eq!(d.host.pads()[1].1, pad(4, 4));
    d.guests[0].send(&Packet::Leave { seat: new }.encode())?;
    d.host.poll();
    assert_eq!(d.host.pads(), [(3, Pad::default())]);
    Ok(())
}

#[test]
fn reconnecting_guest_at_same_address_gets_a_fresh_challenge_as_new_player() -> Result<()> {
    let mut d = Desk::new()?;
    let old = d.offer(0, 111)?;
    d.send_input(
        0,
        2,
        pad(1, 1),
        Binding::Bound {
            client: 111,
            seat: old,
        },
    )?;
    d.host.poll();
    assert_eq!(d.host.pads()[0].1, pad(1, 1));
    // The same PC reconnects under a new player number while the old seat
    // still holds its UDP address.
    d.join(0, 4)?;
    d.host.poll();
    let new = d.offer(0, 222)?;
    assert_ne!(old, new);
    d.send_input(
        0,
        4,
        pad(2, 2),
        Binding::Bound {
            client: 222,
            seat: new,
        },
    )?;
    d.host.poll();
    assert_eq!(d.host.pads(), [(3, Pad::default()), (4, pad(2, 2))]);
    // The old seat left through the usual path, which frees its number.
    assert!(matches!(d.host.take_news().last(),
        Some(session::News::Left(name)) if name == "P2"));
    Ok(())
}

#[test]
fn tap_survives_drain_without_delaying_analog_or_leaking_across_ports() -> Result<()> {
    let mut d = Desk::new()?;
    d.input(0, u32::MAX, pad(1, 10))?;
    d.input(1, 5, pad(2, -30))?;
    d.input(0, 0, pad(0, 42))?;
    d.input(1, 4, pad(7, 0))?;
    d.input(0, 0, pad(8, 0))?;
    d.input(0, u32::MAX, pad(4, 0))?;
    let local = pad(16, -1);
    let mut core = libretro::Core::default();
    d.host.step(&mut core, local);
    assert_eq!((core.ports, core.runs), (3, 1));
    libretro::host::with(|h| assert_eq!(&h.inputs[..3], &[local, pad(1, 42), pad(2, -30)]));
    assert_eq!(d.host.pads(), [(2, pad(0, 42)), (3, pad(2, -30))]);
    d.input(1, 6, pad(2, -30))?;
    d.input(1, 7, pad(0, 0))?;
    d.host.poll();
    assert_eq!(d.host.pads()[1], (3, Pad::default()));
    Ok(())
}

#[test]
fn external_pulse_is_per_button_without_delaying_analog_or_disconnect() -> Result<()> {
    let mut d = Desk::new()?;
    let now = Instant::now();
    let at = |ms| now + Duration::from_millis(ms);
    d.input(0, 1, pad(1, 11))?;
    d.host.poll();
    assert_eq!(d.host.sample_pads(Some(now))[0].1, pad(1, 11));
    d.input(0, 2, pad(2, 45))?;
    d.input(0, 3, pad(0, 46))?;
    d.input(0, 1, pad(8, 9))?;
    d.host.poll();
    assert_eq!(d.host.sample_pads(Some(at(8)))[0].1, pad(3, 46));
    assert_eq!(d.host.sample_pads(Some(at(16)))[0].1, pad(3, 46));
    assert_eq!(d.host.sample_pads(Some(at(18)))[0].1, pad(2, 46));
    d.guests[0].send(&Packet::Bye.encode())?;
    d.host.poll();
    assert_eq!(d.host.sample_pads(Some(at(19))), [(3, Pad::default())]);
    d.join(0, 2)?;
    d.host.poll();
    assert_eq!(d.host.sample_pads(Some(at(20)))[1].1, Pad::default());
    Ok(())
}

#[test]
fn external_release_stamp_waits_until_the_published_button_clears() {
    let mut seat = input::SeatInput::default();
    let now = Instant::now();
    seat.receive(0, pad(1, 0), 8);
    seat.receive(1, pad(0, 0), 11);
    assert_eq!(seat.external(now), (pad(1, 0), Some(8)));
    assert_eq!(seat.external(now + Duration::from_millis(8)), (pad(1, 0), None));
    assert_eq!(
        seat.external(now + Duration::from_millis(18)),
        (pad(0, 0), Some(11))
    );
    assert_eq!(seat.external(now + Duration::from_millis(19)), (pad(0, 0), None));
}

#[test]
fn legacy_press_between_offer_and_bound_is_never_played() -> Result<()> {
    let mut d = Desk::new()?;
    d.join(0, 2)?;
    d.host.poll();
    let seat = d.offer(0, 77)?;
    // A delayed legacy press from the previous occupant arrives while the
    // upgraded viewer is negotiating.
    d.input(0, 5, pad(1, 3))?;
    d.host.poll();
    assert_eq!(d.host.pads()[1], (2, Pad::default()));
    d.send_input(0, 6, pad(2, 4), Binding::Bound { client: 77, seat })?;
    d.host.poll();
    assert_eq!(d.host.pads()[1], (2, pad(2, 4)));
    Ok(())
}

#[test]
fn offer_discards_an_already_latched_legacy_press() -> Result<()> {
    let mut d = Desk::new()?;
    d.join(0, 2)?;
    d.host.poll();
    d.input(0, 1, pad(8, 0))?;
    d.host.poll();
    assert_eq!(d.host.pads()[1], (2, pad(8, 0)));
    let seat = d.offer(0, 88)?;
    d.host.poll();
    assert_eq!(d.host.pads()[1], (2, Pad::default()));
    d.send_input(0, 2, Pad::default(), Binding::Bound { client: 88, seat })?;
    d.host.poll();
    assert_eq!(d.host.pads()[1], (2, Pad::default()));
    Ok(())
}

#[test]
fn stale_bound_gets_current_challenge_and_confirmation() -> Result<()> {
    let mut d = Desk::new()?;
    let old = d.offer(0, 10)?;
    d.join(0, 2)?;
    d.host.poll();
    // The viewer still echoes the previous seat's challenge.
    d.send_input(
        0,
        2,
        pad(1, 1),
        Binding::Bound {
            client: 10,
            seat: old,
        },
    )?;
    d.host.poll();
    assert_eq!(d.host.pads()[1], (2, Pad::default()));
    let new = {
        let mut buf = [0; 1500];
        loop {
            let n = d.guests[0].recv(&mut buf)?;
            if let Some(Packet::Challenge { client, seat }) = Packet::decode(&buf[..n])
                && client == 10
            {
                break seat;
            }
        }
    };
    assert_ne!(old, new);
    d.send_input(
        0,
        3,
        pad(2, 2),
        Binding::Bound {
            client: 10,
            seat: new,
        },
    )?;
    d.host.poll();
    assert_eq!(d.host.pads()[1], (2, pad(2, 2)));
    {
        let mut buf = [0; 1500];
        loop {
            let n = d.guests[0].recv(&mut buf)?;
            if let Some(Packet::Confirmed { client, seat }) = Packet::decode(&buf[..n])
                && client == 10
            {
                assert_eq!(seat, new);
                break;
            }
        }
    }
    // A delayed packet from the old seat cannot disturb the confirmed one.
    d.send_input(
        0,
        4,
        pad(4, 4),
        Binding::Bound {
            client: 10,
            seat: old,
        },
    )?;
    d.host.poll();
    assert_eq!(d.host.pads()[1], (2, pad(2, 2)));
    Ok(())
}

#[test]
fn releases_seen_together_report_the_earliest() {
    let now = Instant::now();
    let mut seat = input::SeatInput::default();
    seat.receive(0, pad(3, 0), 8);
    assert_eq!(seat.external(now), (pad(3, 0), Some(8)));
    // The second button is let go first, both between two samples.
    seat.receive(1, pad(1, 0), 20);
    seat.receive(2, pad(0, 0), 30);
    assert_eq!(
        seat.external(now + Duration::from_millis(18)),
        (pad(0, 0), Some(20))
    );
}

#[test]
fn first_unplayed_press_and_release_keep_their_stamps() {
    let mut seat = input::SeatInput::default();
    seat.receive(0, pad(1, 0), 8);
    seat.receive(1, pad(1, 0), 9);
    seat.receive(2, pad(2, 40), 10);
    seat.receive(3, pad(0, 50), 11);
    seat.receive(3 + (1 << 31), pad(4, 0), 12);
    assert_eq!(seat.sample(), (pad(3, 50), Some(8)));
    assert_eq!(seat.sample(), (pad(0, 50), Some(11)));
    assert_eq!(seat.sample(), (pad(0, 50), None));
}

#[test]
fn bye_discards_pending_input_even_with_a_late_datagram() -> Result<()> {
    use session::{News, Signal, Status};
    let mut d = Desk::new()?;
    assert!(matches!(d.host.status(), Status::Sharing { viewers: 2 }));
    d.input(0, 25, pad(4, 0))?;
    d.guests[0].send(&Packet::Bye.encode())?;
    d.input(0, 26, pad(8, 0))?;
    d.host.poll();
    assert_eq!(d.host.pads(), [(3, Pad::default())]);
    let players = d.host.players();
    let player = &players[1];
    assert_eq!((player.number, player.name.as_str(), player.me), (3, "P3", false));
    assert!(matches!(player.signal, Signal::Good { ping_ms: None }));
    assert!(matches!(d.host.take_news().as_slice(),
        [News::Joined(first), News::Joined(_), News::Left(last)] if first == last));
    d.join(0, 2)?;
    d.host.poll();
    assert_eq!(d.host.pads()[1], (2, Pad::default()));
    d.input(0, 1, pad(16, 0))?;
    d.host.poll();
    assert_eq!(d.host.pads()[1], (2, pad(16, 0)));
    d.host.report_speed(Some(60.0), 60.0);
    assert_eq!(d.host.speeds().len(), 3);
    d.events[1]
        .send(Heard::Notice(Notice::Roster {
            players: Vec::new(),
            max_players: 0,
        }))
        .map_err(io::Error::other)?;
    d.events[1].send(Heard::Rates(vec![])).map_err(io::Error::other)?;
    d.events[1].send(Heard::Gone).map_err(io::Error::other)?;
    d.host.poll();
    assert_eq!(d.host.pads(), [(2, pad(16, 0))]);
    Ok(())
}

fn picture(id: u32) -> Frame {
    Frame {
        width: 2,
        height: 2,
        pixels: vec![id; 4],
        ..Frame::default()
    }
}

fn send(host: &mut ShareHost, frame: Frame) -> Result<()> {
    libretro::host::with(|h| h.frame = frame);
    host.send(&libretro::Core::default(), &[0, 0])
}

fn video(socket: &UdpSocket) -> Result<(wire::Fragment, u8)> {
    let mut buf = [0; 1500];
    loop {
        let n = socket.recv(&mut buf)?;
        if let Some(Packet::Video { fragment, data }) = Packet::decode(&buf[..n])
            && fragment.index == 0
        {
            return Ok((fragment, data[0]));
        }
    }
}

#[test]
fn all_guests_must_confirm_exact_and_fallback_requires_a_key() -> Result<()> {
    let mut d = Desk::new()?;
    d.host.set_probe_limit(Duration::MAX);
    let a = d.offer(0, 111)?;
    d.send_input(0, 2, Pad::default(), Binding::Bound { client: 111, seat: a })?;
    d.host.poll();
    send(&mut d.host, picture(1))?;
    for guest in &d.guests {
        let (first, id) = video(guest)?;
        assert!(!first.exact() && first.key && id == 1);
    }
    let b = d.offer(1, 222)?;
    d.send_input(1, 2, Pad::default(), Binding::Bound { client: 222, seat: b })?;
    d.host.poll();
    let odd = Frame {
        width: 7,
        height: 3,
        pixels: vec![0xff00; 21],
        ..Frame::default()
    };
    d.host.send_media(Some((&odd, 1.6)), 48000.0, &[])?;
    for guest in &d.guests {
        let (rgb, _) = video(guest)?;
        assert!(rgb.exact() && rgb.key);
        assert_eq!(
            (
                rgb.frame,
                rgb.picture.width,
                rgb.picture.height,
                rgb.picture.aspect_milli
            ),
            (2, 7, 3, 1600)
        );
    }
    // The previous H.264 encoder still exists, but its references are stale.
    let busy = Frame {
        width: 8,
        height: 8,
        pixels: (1..=64).collect(),
        ..Frame::default()
    };
    send(&mut d.host, busy)?;
    for guest in &d.guests {
        let (fallback, _) = video(guest)?;
        assert!(!fallback.exact() && fallback.key);
    }
    send(&mut d.host, picture(4))?;
    for guest in &d.guests {
        let (cooldown, _) = video(guest)?;
        assert!(!cooldown.exact() && !cooldown.key);
    }
    Ok(())
}

#[test]
fn replacing_an_upgraded_viewer_disables_exact_including_cached_resends() -> Result<()> {
    let mut d = Desk::new()?;
    d.host.set_probe_limit(Duration::MAX);
    for i in 0..2 {
        let seat = d.offer(i, 555)?;
        d.send_input(i, 2, Pad::default(), Binding::Bound { client: 555, seat })?;
    }
    d.host.poll();
    send(&mut d.host, picture(1))?;
    for guest in &d.guests {
        assert!(video(guest)?.0.exact());
    }
    let nack = Packet::Nack {
        frame: 1,
        missing: vec![0],
    }
    .encode();
    d.guests[0].send(&nack)?;
    d.host.poll();
    let (copy, _) = video(&d.guests[0])?;
    assert!(copy.exact() && copy.resent);
    d.join(0, 2)?;
    d.guests[0].send(&nack)?;
    d.host.poll();
    send(&mut d.host, picture(5))?;
    for guest in &d.guests {
        let (first, id) = video(guest)?;
        assert!(!first.exact() && first.key && id == 5);
    }
    Ok(())
}

#[test]
fn cached_resends_never_cross_a_seat_generation() -> Result<()> {
    let mut d = Desk::new()?;
    send(&mut d.host, picture(1))?;
    let (first, data) = video(&d.guests[0])?;
    assert_eq!((first.frame, data), (1, 1));
    let frame_id = first.frame;
    let nack = Packet::Nack {
        frame: frame_id,
        missing: vec![0],
    }
    .encode();
    d.guests[0].send(&nack)?;
    d.host.poll();
    let (copy, resent_data) = video(&d.guests[0])?;
    assert!(copy.resent);
    assert_eq!((copy.frame, resent_data), (frame_id, data));
    d.join(0, 2)?;
    d.host.poll();
    d.guests[0].send(&nack)?;
    d.host.poll();
    d.guests[0].set_read_timeout(Some(Duration::from_millis(150)))?;
    let mut buf = [0; 1500];
    assert!(d.guests[0].recv(&mut buf).is_err());
    send(&mut d.host, picture(2))?;
    d.guests[0].set_read_timeout(Some(Duration::from_secs(3)))?;
    let (next, next_data) = video(&d.guests[0])?;
    assert!(next.key);
    assert_eq!((next.frame, next_data), (2, 2));
    assert_ne!(next.frame, frame_id);
    Ok(())
}

#[test]
fn empty_encode_retries_key_on_a_still_external_picture() -> Result<()> {
    let mut d = Desk::new()?;
    let still = picture(0);
    d.host.send_media(Some((&still, 1.5)), 48000.0, &[])?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !d.host.wants_key() {
        assert!(Instant::now() < deadline, "key request lost");
        std::thread::yield_now();
    }
    d.host.send_media(Some((&still, 1.5)), 48000.0, &[])?;
    for socket in &d.guests {
        let (fragment, id) = video(socket)?;
        assert_eq!((fragment.frame, fragment.key, id), (1, true, 0));
        assert_eq!((fragment.picture.aspect_milli, fragment.parity), (1500, 1));
    }
    Ok(())
}

#[test]
fn a_viewer_back_from_a_drop_never_shares_a_controller() -> Result<()> {
    let mut d = Desk::new()?;
    d.events[0].send(Heard::Gone).map_err(io::Error::other)?;
    d.host.poll();
    // The host gives the absent friend's controller to the one still here.
    d.host.move_seat(0, true);
    let ports = |d: &Desk| -> Vec<Option<u8>> { d.host.seat_rows().iter().map(|row| row.port).collect() };
    assert_eq!(ports(&d), [Some(1)]);
    d.join(0, 2)?;
    d.host.poll();
    assert_eq!(ports(&d), [Some(2), Some(1)]);
    Ok(())
}

#[test]
fn a_program_faster_than_the_screen_is_thinned_out() -> Result<()> {
    let mut d = Desk::new()?;
    let start = Instant::now();
    for i in 0..=130 {
        d.host.saw_picture(start + Duration::from_micros(8_333) * i);
    }
    for _ in 0..120 {
        d.host.send_media(Some((&picture(1), 1.0)), 48000.0, &[])?;
    }
    let sent = d.host.insight().hosting.map_or(0, |h| h.pictures);
    assert!((55..=65).contains(&sent), "{sent} of 120 pictures sent");
    Ok(())
}

#[test]
fn one_viewer_cannot_ask_for_the_same_picture_without_end() -> Result<()> {
    let mut d = Desk::new()?;
    send(&mut d.host, picture(1))?;
    let nack = Packet::Nack {
        frame: 1,
        missing: Vec::new(),
    }
    .encode();
    for _ in 0..100 {
        d.guests[0].send(&nack)?;
    }
    d.host.poll();
    let resent = d.host.insight().hosting.map_or(0, |h| h.resent);
    // The picture is two datagrams; a real viewer asks up to four times.
    assert_eq!(resent, 8);
    // The other viewer's repairs are its own.
    d.guests[1].send(&nack)?;
    d.host.poll();
    assert_eq!(d.host.insight().hosting.map_or(0, |h| h.resent), 10);
    Ok(())
}

#[test]
fn the_advanced_panel_counts_pictures_and_sound() -> Result<()> {
    let mut d = Desk::new()?;
    d.host.send_media(Some((&picture(1), 1.0)), 48000.0, &[0; 480])?;
    let counted = d.host.insight().hosting.map_or(0, |h| h.bytes);
    let mut received = 0;
    let mut buf = [0; 1500];
    for guest in &d.guests {
        guest.set_read_timeout(Some(Duration::from_millis(150)))?;
        while let Ok(n) = guest.recv(&mut buf) {
            received += n as u64;
        }
    }
    assert!(
        counted >= received,
        "{counted} bytes counted, {received} received"
    );
    Ok(())
}

/// A picture of a full-size Switch share that takes `delay` to encode.
fn hd(delay: Duration) -> Frame {
    Frame {
        width: 1280,
        height: 720,
        pixels: vec![1; 1280 * 720],
        delay,
    }
}

#[test]
fn a_720p_share_tries_the_lighter_stream_and_drops_it_when_too_slow() -> Result<()> {
    use stream::Which;
    let mut d = Desk::new()?;
    for guest in &d.guests {
        let caps = wire::CAP_PROFILES;
        guest.send(&Packet::Hello { caps }.encode())?;
    }
    // One link fills up, the other is fine.
    let report = |queued_ms| Packet::Report {
        loss_permille: 0,
        queued_ms,
    };
    for _ in 0..2 {
        d.guests[0].send(&report(60).encode())?;
        d.guests[1].send(&report(0).encode())?;
    }
    d.host.poll();
    let streams = |d: &Desk| -> Vec<Which> { d.host.viewer_qualities().iter().map(|v| v.stream).collect() };
    let quick = hd(Duration::ZERO);
    d.host.send_media(Some((&quick, 0.0)), 48000.0, &[])?;
    assert_eq!(streams(&d), [Which::Low, Which::Main]);
    // Quick enough: it stays past the first look at what it costs.
    let until = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < until {
        d.host.send_media(Some((&quick, 0.0)), 48000.0, &[])?;
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(streams(&d), [Which::Low, Which::Main]);
    // Too slow for two: measured, and undone.
    let slow = hd(Duration::from_millis(12));
    let deadline = Instant::now() + Duration::from_secs(10);
    while streams(&d) != [Which::Main, Which::Main] {
        assert!(Instant::now() < deadline, "the lighter stream was kept");
        d.host.send_media(Some((&slow, 0.0)), 48000.0, &[])?;
    }
    Ok(())
}

// A controlled scheduling comparison, not a display or WAN measurement.
// Both runs use the same real UDP receive, input latch and sampling code.
// The baseline calls the slow codec double directly, without any video I/O.
// The hosted run sends every picture through the host (which encodes it in
// the game loop) and waits for both video deliveries *after* sampling.
#[test]
fn loopback_send_to_sample() -> Result<()> {
    for hosted in [false, true] {
        let mut d = Desk::new()?;
        let mut samples = Vec::new();
        let (mut lost, mut crossed) = (0, 0);
        let mut inline = encoder::VideoEncoder::default();
        for tick in 0..100 {
            let mut frame = picture(1);
            frame.delay = Duration::from_millis(4);
            let starts = [0, 1].map(|index| -> Result<Instant> {
                let start = Instant::now();
                d.input(index, 2 * tick, pad(1 << index, 0))?;
                d.input(index, 2 * tick + 1, Pad::default())?;
                Ok(start)
            });
            if hosted {
                send(&mut d.host, frame)?;
            } else {
                let request = if tick == 0 { Request::Key } else { Request::Next };
                inline.encode_with(&frame, request, tick + 1)?;
            }
            d.host.poll();
            let pads = d.host.pads();
            let end = Instant::now();
            for (index, start) in starts.into_iter().enumerate() {
                let (player, value) = pads[index];
                let expected = 1 << index;
                if value.buttons & expected == 0 {
                    lost += 1;
                } else {
                    samples.push(end.duration_since(start?).as_micros());
                }
                if player != speed::wire_number(index + 2) || value.buttons & !expected != 0 {
                    crossed += 1;
                }
            }
            if hosted {
                for socket in &d.guests {
                    assert_eq!(video(socket)?.0.frame, tick + 1);
                }
            }
            assert_eq!(d.host.pads(), [(2, Pad::default()), (3, Pad::default())]);
        }
        samples.sort_unstable();
        let p = |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1];
        let mode = if hosted { "hosted" } else { "inline" };
        assert_eq!(samples.len() + lost, 200);
        assert_ne!(samples.len(), 0);
        eprintln!(
            "{mode}: n={} p50/p95/p99={}/{}/{} us lost={lost} cross={crossed}",
            samples.len(),
            p(50),
            p(95),
            p(99)
        );
        assert_eq!((lost, crossed), (0, 0));
    }
    Ok(())
}

// Dependency doubles for compiling the host directly with rustc.
extern crate self as overlan_lobby;

thread_local! { static PORT: Cell<u16> = const { Cell::new(0) }; }
fn roomy(socket: &UdpSocket) {
    PORT.set(socket.local_addr().map_or(0, |addr| addr.port()));
}

/// The host may split viewers into streams.
fn keys_only() -> bool {
    false
}

mod pad {
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    pub(crate) struct Pad {
        pub buttons: u16,
        pub sticks: [i8; 4],
    }
}

#[derive(Debug)]
struct Guest {
    udp: SocketAddr,
    player: u8,
    name: String,
    stream: Result<mpsc::Receiver<Heard>>,
    caps: u32,
}
const CAP_REJOIN: u32 = 1;
const HOLD_SEAT: Duration = Duration::from_secs(300);
const NO_PORT: u8 = u8::MAX;
#[derive(Debug)]
struct Room(mpsc::Receiver<Guest>, Cell<Option<u8>>);
impl Room {
    fn guest(&self) -> Option<Guest> {
        self.0.try_recv().ok()
    }
    fn release(&self, player: u8) {
        self.1.set(Some(player));
    }
    fn release_held(&self, player: u8) {
        self.release(player);
    }

    fn release_left(&self, player: u8) {
        self.release(player);
    }
}

#[derive(Debug)]
/// Heard events, the rates last reported and the notices sent.
struct Listener(
    mpsc::Receiver<Heard>,
    std::cell::RefCell<Vec<FrameRate>>,
    Vec<String>,
);
impl Listener {
    fn new(stream: Result<mpsc::Receiver<Heard>>) -> Result<Self> {
        Ok(Self(stream?, std::cell::RefCell::default(), Vec::new()))
    }
    fn next(&self) -> Option<Heard> {
        self.0.try_recv().ok()
    }
    fn report(&self, rates: Vec<FrameRate>) {
        self.1.replace(rates);
    }
    #[allow(clippy::unnecessary_wraps)] // the lobby's signature
    fn send(&mut self, notice: &Notice) -> io::Result<()> {
        self.2.push(format!("{notice:?}"));
        Ok(())
    }
}
#[derive(Debug)]
enum Notice {
    Roster { players: Vec<Member>, max_players: u8 },
    Seats { frame: i32, ports: Vec<u8> },
    End,
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct Member {
    player: u8,
    name: String,
    #[allow(dead_code)]
    screen: bool,
}
#[derive(Debug)]
enum Heard {
    Gone,
    Rates(Vec<FrameRate>),
    Notice(Notice),
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct FrameRate {
    player: u8,
    fps: f64,
    nominal: f64,
}
impl FrameRate {
    fn new(player: u8, fps: f64, nominal: f64) -> Self {
        Self { player, fps, nominal }
    }
    fn fps(&self) -> f64 {
        self.fps
    }
    fn nominal(&self) -> Option<f64> {
        (self.nominal > 0.0).then_some(self.nominal)
    }
}

mod i18n {
    #[derive(Debug, Clone, Copy)]
    pub(crate) enum Key {
        DefaultPlayerName,
        QualityAuto,
        PrefMax,
        PrefSaver,
    }
    pub(crate) fn t(key: Key) -> &'static str {
        match key {
            Key::DefaultPlayerName => "Player",
            Key::QualityAuto => "Automatic",
            Key::PrefMax => "Best",
            Key::PrefSaver => "Data saver",
        }
    }
    pub(crate) fn tn(key: Key, n: impl std::fmt::Display) -> String {
        format!("{} {n}", t(key))
    }
}

mod nerd {
    use std::net::IpAddr;
    #[derive(Debug, Clone, Copy, Default)]
    pub(crate) enum Kind {
        #[default]
        Solo,
        ShareHost,
    }
    #[derive(Debug, Clone, Default)]
    pub(crate) struct Hosting {
        pub pictures: u64,
        pub keys: u64,
        pub key_requests: u64,
        pub nacks: u64,
        pub resent: u64,
        pub bytes: u64,
        pub encode_us: u64,
        pub encodes: u64,
        pub encoder: Option<String>,
        pub scale: f64,
    }
    #[derive(Debug, Default)]
    pub(crate) struct Peer {
        pub number: usize,
        pub name: String,
        pub addr: Option<IpAddr>,
        pub ping_ms: Option<u32>,
        pub loss_permille: Option<u16>,
        pub send_queue: Option<usize>,
    }
    #[derive(Debug, Default)]
    pub(crate) struct Insight {
        pub kind: Kind,
        pub peers: Vec<Peer>,
        pub hosting: Option<Hosting>,
        pub watching: Option<()>,
    }
}

mod session {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum Status {
        Waiting,
        Sharing { viewers: usize },
    }
    #[derive(Debug)]
    pub(crate) enum News {
        Joined(String),
        Left(String),
        Seat {
            name: String,
            me: bool,
            port: Option<u8>,
        },
    }
    pub(crate) struct SeatRow {
        pub name: String,
        pub me: bool,
        pub port: Option<u8>,
    }
    pub(crate) mod netsim {
        use std::io;
        use std::net::{SocketAddr, UdpSocket};
        #[derive(Debug)]
        pub(crate) struct Udp(UdpSocket);
        impl Udp {
            pub(crate) fn new(socket: UdpSocket) -> Self {
                Self(socket)
            }
            pub(crate) fn send_to(&self, packet: &[u8], to: SocketAddr) -> io::Result<usize> {
                self.0.send_to(packet, to)
            }
            pub(crate) fn recv_from(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
                self.0.recv_from(buffer)
            }
        }
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Signal {
        Me,
        Good { ping_ms: Option<u32> },
        Unstable,
    }
    pub(crate) struct PlayerView {
        pub number: usize,
        pub name: String,
        pub me: bool,
        pub signal: Signal,
    }
    pub(crate) use crate::speed;
}

mod libretro {
    #[derive(Default)]
    pub(crate) struct Core {
        pub av: Av,
        pub ports: usize,
        pub runs: usize,
    }
    impl Core {
        pub(crate) fn prepare_players(&mut self, ports: usize) {
            self.ports = ports;
        }
        pub(crate) fn run(&mut self) {
            self.runs += 1;
        }
    }
    #[derive(Default)]
    pub(crate) struct Av {
        pub geometry: Geometry,
        pub timing: Timing,
    }
    #[derive(Default)]
    pub(crate) struct Geometry {
        pub aspect_ratio: f32,
    }
    #[derive(Default)]
    pub(crate) struct Timing {
        pub fps: f64,
        pub sample_rate: f64,
    }
    pub(crate) mod host {
        use crate::Pad;
        use std::cell::RefCell;
        pub(crate) const MAX_PORTS: usize = 5;
        #[derive(Clone, Debug, Default)]
        pub(crate) struct Frame {
            pub width: u32,
            pub height: u32,
            pub pixels: Vec<u32>,
            /// How long the codec double takes for this picture.
            pub delay: std::time::Duration,
        }
        #[derive(Default)]
        pub(crate) struct Host {
            pub inputs: [Pad; MAX_PORTS],
            pub frame: Frame,
        }
        thread_local! { static HOST: RefCell<Host> = RefCell::default(); }
        pub(crate) fn with<R>(f: impl FnOnce(&mut Host) -> R) -> R {
            HOST.with_borrow_mut(f)
        }
    }
}

mod debug {
    /// Debug mode is off here.
    #[derive(Debug, Default)]
    pub(crate) struct Shots(());
    impl Shots {
        #[allow(clippy::unused_self)] // as the real one
        pub(crate) fn keep(&mut self, _: &'static str, _: impl FnOnce() -> crate::libretro::host::Frame) {}
    }
}

mod quality {
    use std::time::Instant;
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub(crate) enum Quality {
        #[default]
        Auto,
        High,
        Medium,
        Low,
    }
    impl Quality {
        #[allow(dead_code)] // the preference tests go through every quality
        pub(crate) const ALL: [Self; 4] = [Self::Auto, Self::High, Self::Medium, Self::Low];
    }
    impl Quality {
        #[allow(clippy::unused_self)] // as the real one
        pub(crate) fn send_every(self) -> u32 {
            1
        }
    }
    #[derive(Debug)]
    pub(crate) struct Rate {
        quality: Quality,
        last_loss: Option<Instant>,
        last_report: Option<(u16, u16, Instant)>,
        scale: f64,
        every: u32,
    }
    impl Rate {
        pub(crate) fn new(quality: Quality) -> Self {
            Self {
                quality,
                last_loss: None,
                last_report: None,
                scale: 1.0,
                every: 1,
            }
        }
        pub(crate) fn quality(&self) -> Quality {
            self.quality
        }
        pub(crate) fn loss(&mut self, now: Instant) {
            self.last_loss = Some(now);
        }
        pub(crate) fn report(&mut self, loss: u16, queued: u16, now: Instant) {
            self.last_report = Some((loss, queued, now));
        }
        pub(crate) fn congested(&self, _: Instant) -> bool {
            self.last_report.is_some() || self.last_loss.is_some()
        }
        pub(crate) fn current(&self) -> f64 {
            self.scale
        }
        pub(crate) fn scale(&mut self, _: Instant) -> f64 {
            self.current()
        }
        pub(crate) fn send_every(&self) -> u32 {
            self.every
        }
        #[allow(clippy::unused_self)] // as the real one
        pub(crate) fn smaller(&self) -> bool {
            false
        }
        #[allow(clippy::unused_self)] // as the real one
        pub(crate) fn most(&self) -> Option<(u32, u32)> {
            None
        }
        #[allow(clippy::unused_self)] // as the real one
        pub(crate) fn set_picture(&mut self, _: u32, _: u32) {}
        #[allow(clippy::unused_self)] // as the real one
        pub(crate) fn sent(&mut self, _: usize, _: Instant) {}
        #[allow(clippy::unused_self)] // as the real one
        pub(crate) fn start_over(&mut self, _: Instant) {}
    }
    pub(crate) fn parity_group(_: u16) -> usize {
        10
    }
}

mod video {
    pub(crate) fn bitrate(_: u32, _: u32) -> u32 {
        1_200_000
    }
    pub(crate) fn bits_per_second(_: (u32, u32), _: f64) -> u32 {
        1_200_000
    }
}

mod opus {
    pub(crate) const FRAME: usize = 240;
    /// No viewer here announces Opus: the host keeps ADPCM.
    #[derive(Debug)]
    pub(crate) struct Sender;
    pub(crate) struct Datagram {
        pub seq: u32,
        pub frames: Vec<Vec<u8>>,
    }
    #[allow(clippy::unused_self)] // the real sender's signatures
    impl Sender {
        pub(crate) fn new() -> anyhow::Result<Self> {
            anyhow::bail!("no Opus in these checks")
        }
        pub(crate) fn with_frame(_: usize) -> anyhow::Result<Self> {
            Self::new()
        }
        pub(crate) fn set_tight(&mut self, _: bool) {}
        pub(crate) fn push(&mut self, _: u32, _: &[i16]) -> Vec<Datagram> {
            Vec::new()
        }
    }
}

mod encoder {
    use crate::libretro::host::Frame;
    use anyhow::Result;

    /// What the next picture must be.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Request {
        Next,
        Key,
        Recover,
    }
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub(crate) enum Codec {
        #[default]
        H264,
        Hevc,
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Role {
        Main,
        Second,
    }
    pub(crate) struct Encoded {
        pub bitstream: Vec<u8>,
        pub codec: Codec,
        pub marked: bool,
        pub key: bool,
        pub recovery: bool,
    }
    /// One byte per picture: its first pixel. A first picture whose first
    /// pixel is 0 comes out empty, as a hardware encoder still warming up.
    #[derive(Debug)]
    pub(crate) struct VideoEncoder {
        first: bool,
    }
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)] // the real encoder's signatures
    impl VideoEncoder {
        pub(crate) fn for_stream(
            current: Option<Self>,
            frame: &Frame,
            _: f64,
            _: Role,
            _: bool,
        ) -> Result<Option<Self>> {
            anyhow::ensure!(!frame.pixels.is_empty(), "missing test pixels");
            Ok(Some(current.unwrap_or(Self { first: true })))
        }
        pub(crate) fn label(&self) -> &'static str {
            "test"
        }
        pub(crate) fn settling(&self) -> bool {
            false
        }
        pub(crate) fn recovers(&self) -> bool {
            false
        }
        pub(crate) fn ltr_confirmed(&mut self, _: u32, _: u32, _: i32) {}
        pub(crate) fn ltr_failed(&mut self, _: u32, _: u32, _: i32) {}
        pub(crate) fn encode_with(&mut self, frame: &Frame, request: Request, _: u32) -> Result<Encoded> {
            if !frame.delay.is_zero() {
                std::thread::sleep(frame.delay);
            }
            if std::mem::take(&mut self.first) && frame.pixels[0] == 0 {
                return Ok(Encoded {
                    bitstream: Vec::new(),
                    codec: Codec::H264,
                    marked: false,
                    key: false,
                    recovery: false,
                });
            }
            Ok(Encoded {
                bitstream: vec![u8::try_from(frame.pixels[0])?],
                codec: Codec::H264,
                marked: false,
                key: request == Request::Key,
                recovery: request == Request::Recover,
            })
        }
    }
    impl Default for VideoEncoder {
        fn default() -> Self {
            Self { first: true }
        }
    }
}
