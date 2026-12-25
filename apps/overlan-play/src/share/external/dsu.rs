//! The viewers' controls as a DSU server: the protocol emulators read
//! motion controllers with over UDP (also called cemuhook). Lichii takes
//! whole controllers from it, so a friend becomes one of its players with
//! nothing changed in it.
//!
//! The program asks every three seconds for the state of the four pads a
//! server has; this one then sends a pad whenever it changes, and now and
//! again when it does not (the program unplugs one it has not heard of for
//! five seconds). Pads 0 to 2 are players 2 to 4.
//!
//! | bytes  | header of every packet, all numbers little-endian        |
//! |--------|----------------------------------------------------------|
//! | 0..4   | `DSUC` from the program, `DSUS` from the server          |
//! | 4..6   | protocol version, 1001                                   |
//! | 6..8   | length of what follows byte 16                           |
//! | 8..12  | CRC-32 of the packet with these four bytes at zero       |
//! | 12..16 | an id of the sender's                                    |
//! | 16..20 | what the packet is (see [`Kind`])                        |
//!
//! It listens on the loopback interface only, and answers only the program
//! this process started: nobody else on this PC gets to read what the friends
//! press, or to pass for them (the port says who holds it, see [`owner`]).

use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use crate::libretro::button;
use crate::pad::Pad;

const FROM_PROGRAM: &[u8; 4] = b"DSUC";
const FROM_SERVER: &[u8; 4] = b"DSUS";
const VERSION: u16 = 1001;
const HEADER: usize = 20;
/// The part of the header its length field leaves out.
const UNCOUNTED: usize = 16;
/// Where the checksum is.
const CRC: std::ops::Range<usize> = 8..12;
/// The longest request is 28 bytes.
const MAX_REQUEST: usize = 64;
/// The pads one server has.
const PADS: u8 = 4;
/// What says which pad a packet is about.
const PAD_INFO: usize = 12;
/// A pad's whole state.
const PAD_STATE: usize = 80;
/// A program that has not asked for this long is gone.
const ASKED_WITHIN: Duration = Duration::from_secs(10);
/// A pad that stands still is sent this often.
const REPEAT: Duration = Duration::from_millis(500);
/// Requests looked at in one go, so that a flood never holds the game up.
const MAX_AT_ONCE: usize = 32;

/// What a packet is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Kind {
    Version = 0x10_0000,
    /// Which pads there are.
    Pads = 0x10_0001,
    /// A pad's state (asked for: from now on).
    State = 0x10_0002,
}

/// The libretro joypad buttons and their DSU bits, by position: A is on the
/// right (circle), B at the bottom (cross).
const BUTTONS: [(u16, u16); 16] = [
    (button::SELECT, 0x0001),
    (button::L3, 0x0002),
    (button::R3, 0x0004),
    (button::START, 0x0008),
    (button::UP, 0x0010),
    (button::RIGHT, 0x0020),
    (button::DOWN, 0x0040),
    (button::LEFT, 0x0080),
    (button::L2, 0x0100),
    (button::R2, 0x0200),
    (button::L, 0x0400),
    (button::R, 0x0800),
    (button::X, 0x1000),
    (button::A, 0x2000),
    (button::B, 0x4000),
    (button::Y, 0x8000),
];

fn buttons(pad: Pad) -> u16 {
    BUTTONS
        .iter()
        .filter(|(retro, _)| pad.buttons & (1 << retro) != 0)
        .fold(0, |held, (_, dsu)| held | dsu)
}

/// What the program asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Request {
    Version,
    /// Which of these pads there are.
    Pads(Vec<u8>),
    State,
}

/// Reads a request; `None` for anything that is not exactly one.
fn request(packet: &[u8]) -> Option<Request> {
    if packet.get(..4)? != FROM_PROGRAM || packet.len() < HEADER {
        return None;
    }
    let u16_at = |at: usize| Some(u16::from_le_bytes(packet.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(packet.get(at..at + 4)?.try_into().ok()?));
    if u16_at(4)? != VERSION || usize::from(u16_at(6)?) != packet.len() - UNCOUNTED {
        return None;
    }
    if u32_at(CRC.start)? != checksum(packet) {
        return None;
    }
    let body = &packet[HEADER..];
    let kind = u32_at(16)?;
    if kind == Kind::Version as u32 {
        Some(Request::Version)
    } else if kind == Kind::Pads as u32 {
        let count = u32::from_le_bytes(body.get(..4)?.try_into().ok()?);
        let count = usize::try_from(count).ok().filter(|&n| n <= usize::from(PADS))?;
        Some(Request::Pads(body.get(4..4 + count)?.to_vec()))
    } else if kind == Kind::State as u32 {
        // It may name one pad; every one is sent, and it takes what it wants.
        (body.len() == 8).then_some(Request::State)
    } else {
        None
    }
}

/// The CRC-32 of a packet, its own four bytes taken as zero.
fn checksum(packet: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(&packet[..CRC.start]);
    crc.update(&[0; 4]);
    crc.update(&packet[CRC.end..]);
    crc.sum()
}

/// A packet from this server.
fn answer(id: u32, kind: Kind, body: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(HEADER + body.len());
    packet.extend_from_slice(FROM_SERVER);
    packet.extend_from_slice(&VERSION.to_le_bytes());
    let counted = u16::try_from(HEADER - UNCOUNTED + body.len()).unwrap_or(u16::MAX);
    packet.extend_from_slice(&counted.to_le_bytes());
    packet.extend_from_slice(&[0; 4]);
    packet.extend_from_slice(&id.to_le_bytes());
    packet.extend_from_slice(&(kind as u32).to_le_bytes());
    packet.extend_from_slice(body);
    let crc = checksum(&packet).to_le_bytes();
    packet[CRC].copy_from_slice(&crc);
    packet
}

/// Which pad it is and that it is there: a whole controller, by cable, with
/// a full battery and an address of its own.
fn pad_info(index: u8, connected: bool) -> [u8; PAD_INFO] {
    let mut info = [0u8; PAD_INFO];
    info[0] = index;
    if connected {
        info[1] = 2;
        info[2] = 2;
        info[3] = 1;
        info[4..10].copy_from_slice(&[0x02, 0x4F, 0x4C, 0x50, 0x00, index + 1]);
        info[10] = 5;
    }
    info
}

/// A pad's whole state. The program drops one whose `count` it has seen.
fn pad_state(index: u8, pad: Pad, count: u32) -> [u8; PAD_STATE] {
    let mut state = [0u8; PAD_STATE];
    state[..PAD_INFO - 1].copy_from_slice(&pad_info(index, true)[..PAD_INFO - 1]);
    state[11] = 1;
    state[12..16].copy_from_slice(&count.to_le_bytes());
    let held = buttons(pad);
    state[16..18].copy_from_slice(&held.to_le_bytes());
    // The middle is 127. Libretro's Y grows downwards, this one upwards.
    let [lx, ly, rx, ry] = pad.sticks.map(|v| v.max(-127));
    let axis = |v: i8| u8::try_from(127 + i16::from(v)).unwrap_or(127);
    state[20..24].copy_from_slice(&[axis(lx), axis(-ly), axis(rx), axis(-ry)]);
    // The same buttons again as how far they are pressed, in the order the
    // packet has them.
    let bits: [u16; 12] = [
        0x0080, 0x0040, 0x0020, 0x0010, 0x8000, 0x4000, 0x2000, 0x1000, 0x0800, 0x0400, 0x0200, 0x0100,
    ];
    for (byte, bit) in state[24..36].iter_mut().zip(bits) {
        *byte = if held & bit != 0 { u8::MAX } else { 0 };
    }
    // No touch and no motion: the rest stays zero.
    state
}

/// What a pad was last sent as.
#[derive(Debug, Clone, Copy, Default)]
struct Sent {
    pad: Pad,
    at: Option<Instant>,
    count: u32,
}

/// The program's side of the viewers' controls.
#[derive(Debug)]
pub(crate) struct PadServer {
    socket: UdpSocket,
    id: u32,
    /// The program this process started, once it did.
    program: Option<u32>,
    /// Where it asks from, and when it last did.
    client: Option<(SocketAddr, Instant)>,
    /// An address that is not the program's, so that it is looked up once.
    stranger: Option<SocketAddr>,
    sent: [Sent; PADS as usize],
    /// Pads in use.
    pads: u8,
}

impl PadServer {
    /// Listens on `port` of the loopback interface for a game of `players`,
    /// the host included.
    pub(crate) fn open(port: u16, players: u8) -> io::Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, port))?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            id: rand::random(),
            program: None,
            client: None,
            stranger: None,
            sent: [Sent::default(); PADS as usize],
            pads: players.saturating_sub(1).min(PADS),
        })
    }

    /// Answers only the process `pid` from now on (nobody before).
    pub(crate) fn serve(&mut self, pid: u32) {
        self.program = Some(pid);
    }

    /// Whether the program is asking for the controls.
    pub(crate) fn connected(&self) -> bool {
        self.client
            .is_some_and(|(_, asked)| asked.elapsed() < ASKED_WITHIN)
    }

    /// Answers the program and tells it about the friends' controls (`held`:
    /// the player numbers, from 2, and what they press). A controller nobody
    /// holds stays connected and still, so the game has it from the start.
    pub(crate) fn update(&mut self, held: &[(u8, Pad)]) {
        self.listen();
        if !self.connected() {
            return;
        }
        let Some((client, _)) = self.client else { return };
        for index in 0..self.pads {
            let pad = held
                .iter()
                .find(|(player, _)| *player == index + 2)
                .map_or_else(Pad::default, |(_, pad)| *pad);
            let sent = &mut self.sent[usize::from(index)];
            if sent.pad == pad && sent.at.is_some_and(|at| at.elapsed() < REPEAT) {
                continue;
            }
            sent.count = sent.count.wrapping_add(1);
            sent.pad = pad;
            sent.at = Some(Instant::now());
            let packet = answer(self.id, Kind::State, &pad_state(index, pad, sent.count));
            // One that does not go out is followed by the next: nothing to
            // repair.
            if let Err(error) = self.socket.send_to(&packet, client) {
                tracing::debug!(%error, "a friend's controls did not go out");
            }
        }
    }

    fn listen(&mut self) {
        let mut buffer = [0u8; MAX_REQUEST];
        for _ in 0..MAX_AT_ONCE {
            let (length, from) = match self.socket.recv_from(&mut buffer) {
                Ok(got) => got,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return,
                // Windows reports here that an earlier packet found nobody,
                // or that this one was too long.
                Err(_) => continue,
            };
            let Some(request) = buffer.get(..length).and_then(request) else {
                continue;
            };
            if !self.is_program(from) {
                continue;
            }
            self.hear(&request, from);
        }
    }

    fn hear(&mut self, request: &Request, from: SocketAddr) {
        let send = |kind, body: &[u8]| {
            let _ = self.socket.send_to(&answer(self.id, kind, body), from);
        };
        match request {
            Request::Version => send(Kind::Version, &VERSION.to_le_bytes()),
            Request::Pads(asked) => {
                for &index in asked.iter().filter(|&&index| index < PADS) {
                    send(Kind::Pads, &pad_info(index, index < self.pads));
                }
            }
            Request::State => {
                if self.client.is_none_or(|(client, _)| client != from) {
                    tracing::info!("the shared program takes the friends' controls");
                    // It has heard nothing yet.
                    for sent in &mut self.sent {
                        sent.at = None;
                    }
                }
                self.client = Some((from, Instant::now()));
            }
        }
    }

    /// Whether `from` is a port of the program's.
    fn is_program(&mut self, from: SocketAddr) -> bool {
        if self.client.is_some_and(|(client, _)| client == from) {
            return true;
        }
        if self.stranger == Some(from) {
            return false;
        }
        let known = self.program.is_some() && owner(from) == self.program;
        if !known && self.program.is_some() {
            tracing::warn!("a program that is not the shared one asked for the friends' controls");
            self.stranger = Some(from);
        }
        known
    }
}

/// The process that holds the UDP port `address` on this PC.
#[cfg(windows)]
#[allow(unsafe_code)] // Only the system knows.
fn owner(address: SocketAddr) -> Option<u32> {
    use windows::Win32::NetworkManagement::IpHelper::{GetExtendedUdpTable, UDP_TABLE_OWNER_PID};
    use windows::Win32::Networking::WinSock::AF_INET;

    if !address.ip().is_loopback() {
        return None;
    }
    // A count, then rows of address, port (in the network's order, in the
    // first two bytes) and process, all 32-bit numbers.
    let mut table: Vec<u32> = vec![0; 4096];
    // The table grows while it is being asked for: a few tries.
    for _ in 0..4 {
        let mut bytes = u32::try_from(table.len() * 4).ok()?;
        // SAFETY: the buffer is ours, writable and `bytes` long; the call
        // writes at most that, and the size it needs into `bytes`.
        let result = unsafe {
            GetExtendedUdpTable(
                Some(table.as_mut_ptr().cast()),
                &raw mut bytes,
                false,
                u32::from(AF_INET.0),
                UDP_TABLE_OWNER_PID,
                0,
            )
        };
        if result == 0 {
            let count = usize::try_from(*table.first()?).ok()?;
            return table
                .get(1..)?
                .as_chunks::<3>()
                .0
                .iter()
                .take(count)
                .find(|row| {
                    let [low, high, _, _] = row[1].to_le_bytes();
                    u16::from_be_bytes([low, high]) == address.port()
                })
                .map(|row| row[2]);
        }
        table.resize(usize::try_from(bytes).ok()? / 4 + 1024, 0);
    }
    None
}

/// (Sharing a program's window is for Windows only: this is for the tests.)
#[cfg(not(windows))]
fn owner(address: SocketAddr) -> Option<u32> {
    address.ip().is_loopback().then(std::process::id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request as Lichii's `Request::Create` makes it.
    fn ask(kind: u32, body: &[u8]) -> Vec<u8> {
        let mut packet = b"DSUC".to_vec();
        packet.extend(1001u16.to_le_bytes());
        packet.extend(u16::try_from(body.len() + 4).unwrap_or(0).to_le_bytes());
        packet.extend([0; 4]);
        packet.extend(0x1234_5678u32.to_le_bytes());
        packet.extend(kind.to_le_bytes());
        packet.extend(body);
        let crc = checksum(&packet).to_le_bytes();
        packet[8..12].copy_from_slice(&crc);
        packet
    }

    fn ask_pads() -> Vec<u8> {
        ask(0x10_0001, &[4, 0, 0, 0, 0, 1, 2, 3])
    }

    fn ask_state() -> Vec<u8> {
        ask(0x10_0002, &[0; 8])
    }

    #[test]
    fn the_checksum_is_the_usual_crc_32() {
        // The check value of CRC-32 (what `boost::crc_32_type` gives), which
        // this function reaches with the four bytes at zero.
        let mut crc = flate2::Crc::new();
        crc.update(b"123456789");
        assert_eq!(crc.sum(), 0xCBF4_3926);
        let mut packet = ask_state();
        packet[8..12].fill(0);
        let mut whole = flate2::Crc::new();
        whole.update(&packet);
        assert_eq!(whole.sum(), checksum(&ask_state()));
    }

    #[test]
    fn only_whole_and_sound_requests_are_read() {
        assert_eq!(request(&ask_pads()), Some(Request::Pads(vec![0, 1, 2, 3])));
        assert_eq!(request(&ask_state()), Some(Request::State));
        assert_eq!(request(&ask(0x10_0000, &[])), Some(Request::Version));
        for packet in [ask_pads(), ask_state(), ask(0x10_0000, &[])] {
            for cut in 0..packet.len() {
                assert_eq!(request(&packet[..cut]), None, "cut at {cut}");
            }
            for at in 0..packet.len() {
                let mut bent = packet.clone();
                bent[at] ^= 0x10;
                assert_eq!(request(&bent), None, "byte {at} changed");
            }
            let mut longer = packet.clone();
            longer.push(0);
            assert_eq!(request(&longer), None);
        }
        // Sound, but asking for what there is not.
        assert_eq!(request(&ask(0x10_0001, &[255, 255, 255, 255, 0, 1, 2, 3])), None);
        assert_eq!(request(&ask(0x10_0001, &[4, 0, 0, 0, 0])), None);
        assert_eq!(request(&ask(0x10_0001, &[])), None);
        assert_eq!(request(&ask(0x10_0002, &[0; 3])), None);
        assert_eq!(request(&ask(0x10_0009, &[0; 8])), None);
    }

    /// Checks a packet the way Lichii's `Response::Validate` does and gives
    /// its kind and body.
    fn validated(packet: &[u8]) -> (u32, &[u8]) {
        let u16_at = |at: usize| u16::from_le_bytes([packet[at], packet[at + 1]]);
        let u32_at = |at: usize| u32::from_le_bytes(packet[at..at + 4].try_into().unwrap_or_default());
        assert_eq!(u32_at(0), 0x5355_5344, "SERVER_MAGIC");
        assert_eq!(u16_at(4), 1001, "PROTOCOL_VERSION");
        let kind = u32_at(16);
        let size = match kind {
            0x10_0000 => 2,
            0x10_0001 => 12,
            0x10_0002 => 80,
            other => panic!("unknown type {other:#x}"),
        };
        assert_eq!(usize::from(u16_at(6)), size + 4, "payload_length");
        assert_eq!(packet.len(), size + 20);
        let mut zeroed = packet.to_vec();
        zeroed[8..12].fill(0);
        let mut crc = flate2::Crc::new();
        crc.update(&zeroed);
        assert_eq!(u32_at(8), crc.sum(), "crc");
        (kind, &packet[20..])
    }

    #[test]
    fn a_pads_state_is_laid_out_as_lichii_reads_it() {
        let pad = Pad {
            buttons: (1 << button::A) | (1 << button::L2) | (1 << button::UP),
            sticks: [127, -127, 0, 64],
        };
        let packet = answer(7, Kind::State, &pad_state(2, pad, 0x0102_0304));
        assert_eq!(packet.len(), 100, "MAX_PACKET_SIZE");
        let (_, body) = validated(&packet);
        assert_eq!(body[0], 2, "id");
        assert_eq!(body[1], 2, "State::Connected");
        assert_eq!(body[10], 5, "Battery::Full");
        assert_eq!(body[12..16], [4, 3, 2, 1], "packet_counter");
        // PadButton::Circle, L2 and Up.
        assert_eq!(u16::from_le_bytes([body[16], body[17]]), 0x2000 | 0x0100 | 0x0010);
        assert_eq!(body[18..20], [0, 0], "home, touch_hard_press");
        // (value - 127) / 127: right, up, middle, half way down.
        assert_eq!(body[20..24], [254, 254, 127, 63]);
        let pressed: Vec<usize> = (24..36).filter(|&at| body[at] == 255).collect();
        assert_eq!(pressed, [27, 30, 35], "d-pad up, circle, L2");
        assert!(body[36..].iter().all(|&byte| byte == 0), "no touch, no motion");
        // The far end of a stick has no value past it.
        let far = Pad {
            buttons: 0,
            sticks: [-128, -128, -128, -128],
        };
        assert_eq!(pad_state(0, far, 1)[20..24], [0, 254, 0, 254]);
    }

    fn receive(program: &UdpSocket) -> Option<Vec<u8>> {
        let mut buffer = [0u8; 200];
        let length = program.recv(&mut buffer).ok()?;
        Some(buffer[..length].to_vec())
    }

    fn pair(players: u8) -> io::Result<(PadServer, UdpSocket)> {
        let server = PadServer::open(0, players)?;
        let program = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        program.connect(server.socket.local_addr()?)?;
        program.set_read_timeout(Some(Duration::from_secs(5)))?;
        Ok((server, program))
    }

    /// Lets the server hear what was sent to it.
    fn settle(server: &mut PadServer, held: &[(u8, Pad)]) {
        std::thread::sleep(Duration::from_millis(30));
        server.update(held);
    }

    #[test]
    fn the_program_hears_every_friend_and_then_only_changes() -> io::Result<()> {
        let (mut server, program) = pair(4)?;
        server.serve(std::process::id());
        program.send(&ask_pads())?;
        settle(&mut server, &[]);
        for index in 0..4u8 {
            let packet = receive(&program).unwrap_or_default();
            let (kind, body) = validated(&packet);
            assert_eq!((kind, body[0]), (0x10_0001, index));
            assert_eq!(body[1] == 2, index < 3, "three friends");
        }
        assert!(!server.connected(), "it has not asked for their state");
        program.send(&ask_state())?;
        let pad = Pad {
            buttons: 1 << button::A,
            sticks: [0; 4],
        };
        settle(&mut server, &[(3, pad)]);
        assert!(server.connected());
        let mut counts = Vec::new();
        for index in 0..3u8 {
            let packet = receive(&program).unwrap_or_default();
            let (kind, body) = validated(&packet);
            assert_eq!((kind, body[0]), (0x10_0002, index));
            // Player 3 is pad 1.
            assert_eq!(body[17] != 0, index == 1);
            counts.push(u32::from_le_bytes(body[12..16].try_into().unwrap_or_default()));
        }
        program.set_read_timeout(Some(Duration::from_millis(60)))?;
        server.update(&[(3, pad)]);
        assert_eq!(receive(&program), None, "nothing changed");
        server.update(&[]);
        let packet = receive(&program).unwrap_or_default();
        let (_, body) = validated(&packet);
        assert_eq!((body[0], body[17]), (1, 0), "let go");
        let count = u32::from_le_bytes(body[12..16].try_into().unwrap_or_default());
        assert_ne!(count, counts[1], "or it would be dropped as stale");
        // Standing still is told too, before the program gives a pad up.
        std::thread::sleep(REPEAT);
        server.update(&[]);
        assert!(receive(&program).is_some());
        Ok(())
    }

    #[test]
    fn nobody_but_the_program_is_answered() -> io::Result<()> {
        let (mut server, program) = pair(4)?;
        program.set_read_timeout(Some(Duration::from_millis(60)))?;
        // Before the program was started, and when another process holds the
        // port that asks.
        program.send(&ask_state())?;
        settle(&mut server, &[]);
        assert_eq!(receive(&program), None);
        if cfg!(windows) {
            server.serve(std::process::id() ^ 4);
            program.send(&ask_state())?;
            program.send(&ask_pads())?;
            settle(&mut server, &[]);
            assert_eq!(receive(&program), None);
            assert!(!server.connected());
        }
        Ok(())
    }

    #[test]
    fn odd_packets_change_nothing() -> io::Result<()> {
        let (mut server, program) = pair(2)?;
        server.serve(std::process::id());
        program.send(&[])?;
        program.send(&[0xFF; 60])?;
        program.send(&[b'D'; 1200])?;
        let mut bent = ask_state();
        bent[9] ^= 1;
        program.send(&bent)?;
        settle(&mut server, &[]);
        assert!(!server.connected());
        // It still hears a good one after them.
        program.send(&ask_state())?;
        settle(&mut server, &[]);
        assert!(server.connected());
        assert!(receive(&program).is_some());
        Ok(())
    }
}
