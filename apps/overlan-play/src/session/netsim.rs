//! A network test hook: delays (and optionally jitters or drops) the
//! game's outgoing UDP packets, so two copies of the player on one PC see
//! an internet-like connection. Off unless `OVERLAN_PLAY_TEST_NET` is set,
//! as
//! `delay_ms[,jitter_ms[,loss_percent[,outage_from_s,outage_for_s[,upload_kbps]]]]`
//! (one way, this PC's sends).
//!
//! The outage cuts every packet this PC sends or receives from second
//! `outage_from_s` for `outage_for_s` seconds, as a dropped Wi-Fi would
//! (seconds count from the first time the hook is used; the seats' TCP
//! connections are not touched).
//!
//! With `upload_kbps` the packets of the shared screen leave one after the
//! other at that rate, as over a slow upload: they queue for up to
//! [`QUEUE`], and what comes then is lost. The jitter then holds the link up
//! now and then, as Wi-Fi does, instead of changing the order of the packets.
//!
//! It covers the rollback game's socket ([`Socket`]), the shared
//! screen's ([`Udp`]) and what the PSP core sends on its own (see
//! `libretro::sockets`).
//!
//! Held packets leave from a thread of their own at the time they are
//! due, like a real link would deliver them, not at the game's next poll.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use ggrs::{Message, NonBlockingSocket, UdpNonBlockingSocket};

/// The game's socket, with the test conditions applied when asked for.
pub(crate) struct Socket {
    inner: Arc<Mutex<UdpNonBlockingSocket>>,
    /// The test conditions, when on.
    test: Option<Impairment<(Message, SocketAddr)>>,
}

/// A packet held back: when it leaves, and what (with where to).
type Held<P> = (Instant, P);

/// A shared-screen packet and where it goes.
type Datagram = (Vec<u8>, SocketAddr);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Conditions {
    delay: Duration,
    jitter: Duration,
    loss: f64,
    outage: Option<Outage>,
    /// What the link carries, in thousands of bits a second.
    upload: Option<f64>,
}

/// The longest a router makes a packet wait for a full link.
const QUEUE: Duration = Duration::from_millis(200);
/// How many of the packets of such a link stall it for the jitter.
const STALLS: f64 = 0.003;
/// What the network adds to a packet: the headers of the packet, and of the
/// encrypted one Overlan carries it in.
const HEADERS: usize = 90;

/// A stretch of time with no network, counted from [`origin`].
#[derive(Debug, Clone, Copy, PartialEq)]
struct Outage {
    from: Duration,
    length: Duration,
}

impl Outage {
    fn on(self) -> bool {
        let now = origin().elapsed();
        now >= self.from && now < self.from + self.length
    }
}

/// When the hook was first used: the outage's seconds count from here.
fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// The conditions `OVERLAN_PLAY_TEST_NET` asks for, if it is set.
pub(crate) fn from_env() -> Option<Conditions> {
    static CONDITIONS: OnceLock<Option<Conditions>> = OnceLock::new();
    *CONDITIONS.get_or_init(|| {
        let conditions = std::env::var("OVERLAN_PLAY_TEST_NET")
            .ok()
            .and_then(|text| parse(&text))?;
        origin();
        Some(conditions)
    })
}

/// Whether the test network is cut right now. The sockets above lose their
/// packets then; this is for what opens connections of its own (a seat
/// taken again), which would otherwise get through.
pub(crate) fn outage() -> bool {
    from_env()
        .and_then(|conditions| conditions.outage)
        .is_some_and(Outage::on)
}

/// What the test conditions do to one socket's packets: drop them, hold
/// them back, or cut the link altogether. `P` is what the socket sends,
/// with where to.
#[derive(Debug)]
pub(crate) struct Impairment<P> {
    conditions: Conditions,
    /// The way to the sending thread.
    held: Sender<Held<P>>,
    seed: AtomicU64,
    /// When the link has sent all it was given.
    free: Mutex<Instant>,
}

impl<P: Send + 'static> Impairment<P> {
    /// Starts the sending thread, which calls `send` for each packet when
    /// it is due.
    pub(crate) fn start(conditions: Conditions, mut send: impl FnMut(P) + Send + 'static) -> Option<Self> {
        tracing::warn!(?conditions, "test network conditions on");
        let (held, due) = mpsc::channel();
        std::thread::Builder::new()
            .name("test-net".into())
            .spawn(move || deliver(&due, &mut send))
            .map_err(|error| tracing::warn!(%error, "no test network thread"))
            .ok()?;
        Some(Self {
            conditions,
            held,
            seed: AtomicU64::new(0x9E37_79B9_7F4A_7C15),
            free: Mutex::new(Instant::now()),
        })
    }

    fn random(&self) -> f64 {
        let mut seed = self.seed.load(Ordering::Relaxed);
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        self.seed.store(seed, Ordering::Relaxed);
        #[allow(clippy::cast_precision_loss)] // a fraction is enough
        let fraction = (seed >> 11) as f64 / (1u64 << 53) as f64;
        fraction
    }

    /// Whether the link is cut right now.
    fn cut(&self) -> bool {
        self.conditions.outage.is_some_and(Outage::on)
    }

    /// Sends `packet` the way the conditions say: not at all, or later.
    pub(crate) fn send(&self, packet: P) {
        if self.cut() || self.random() < self.conditions.loss {
            return;
        }
        self.send_at(packet, Instant::now());
    }

    /// As [`Self::send`], for a packet of `bytes` that takes its turn on the
    /// link.
    fn queue(&self, packet: P, bytes: usize) {
        let Some(kbps) = self.conditions.upload else {
            return self.send(packet);
        };
        if self.cut() || self.random() < self.conditions.loss {
            return;
        }
        let now = Instant::now();
        #[allow(clippy::cast_precision_loss)] // a packet
        let takes = Duration::from_secs_f64((bytes + HEADERS) as f64 * 8.0 / (kbps * 1000.0));
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        let start = (*free).max(now);
        if start - now > QUEUE {
            return;
        }
        // Now and then a radio takes several tries for a packet, and what
        // comes behind it waits: jitter that keeps the order.
        let stall = if self.random() < STALLS {
            self.conditions.jitter
        } else {
            Duration::ZERO
        };
        *free = start + takes + stall;
        let due = *free + self.conditions.delay;
        drop(free);
        let _ = self.held.send((due, packet));
    }

    fn send_at(&self, packet: P, from: Instant) {
        let due = from + self.conditions.delay + self.conditions.jitter.mul_f64(self.random());
        // The thread only stops when this is dropped.
        let _ = self.held.send((due, packet));
    }
}

impl Socket {
    pub(crate) fn new(inner: UdpNonBlockingSocket) -> Self {
        Self::with(inner, from_env())
    }

    /// The socket with these test conditions (none: a plain socket).
    fn with(inner: UdpNonBlockingSocket, conditions: Option<Conditions>) -> Self {
        let inner = Arc::new(Mutex::new(inner));
        let socket = Arc::clone(&inner);
        let test = conditions.and_then(|conditions| {
            Impairment::start(conditions, move |(message, address): (Message, SocketAddr)| {
                socket
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .send_to(&message, &address);
            })
        });
        Self { inner, test }
    }
}

/// The shared screen's socket, with the test conditions applied when asked
/// for. Reads and writes like the [`UdpSocket`] it wraps (the rest of that
/// socket's methods go straight through).
#[derive(Debug)]
pub(crate) struct Udp {
    socket: UdpSocket,
    test: Option<Arc<Impairment<Datagram>>>,
}

impl Udp {
    pub(crate) fn new(socket: UdpSocket) -> Self {
        Self::with(socket, from_env())
    }

    /// The socket with these test conditions (none: a plain socket).
    fn with(socket: UdpSocket, conditions: Option<Conditions>) -> Self {
        let test = conditions.and_then(|conditions| {
            let sending = socket.try_clone().ok()?;
            Impairment::start(conditions, move |(packet, to): Datagram| {
                let _ = sending.send_to(&packet, to);
            })
        });
        Self {
            socket,
            test: test.map(Arc::new),
        }
    }

    /// Another handle on the same socket and conditions.
    pub(crate) fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            socket: self.socket.try_clone()?,
            test: self.test.clone(),
        })
    }

    pub(crate) fn send_to(&self, packet: &[u8], to: SocketAddr) -> io::Result<usize> {
        match &self.test {
            None => self.socket.send_to(packet, to),
            Some(test) => {
                test.queue((packet.to_vec(), to), packet.len());
                Ok(packet.len())
            }
        }
    }

    pub(crate) fn recv_from(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        loop {
            let received = self.socket.recv_from(buffer)?;
            // What arrives while the link is cut is lost.
            if !self.test.as_ref().is_some_and(|test| test.cut()) {
                return Ok(received);
            }
        }
    }
}

impl Deref for Udp {
    type Target = UdpSocket;

    fn deref(&self) -> &UdpSocket {
        &self.socket
    }
}

/// The sending thread: sends each held packet when it is due, until the
/// sender is gone.
fn deliver<P>(held: &mpsc::Receiver<Held<P>>, send: &mut impl FnMut(P)) {
    // In the order they are due: jitter can put a packet behind a later one,
    // and nothing else does.
    let mut waiting: Vec<Held<P>> = Vec::new();
    loop {
        let now = Instant::now();
        let due = waiting.partition_point(|(due, _)| *due <= now);
        for (_, packet) in waiting.drain(..due) {
            send(packet);
        }
        let next = waiting.first().map(|(due, _)| *due);
        let packet = match next {
            Some(due) => held.recv_timeout(due.saturating_duration_since(now)),
            None => held.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match packet {
            Ok(packet) => {
                let at = waiting.partition_point(|(due, _)| *due <= packet.0);
                waiting.insert(at, packet);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn parse(text: &str) -> Option<Conditions> {
    let mut numbers = text.split(',').map(|n| n.trim().parse::<f64>().ok());
    let delay = numbers.next()??;
    let jitter = numbers.next().flatten().unwrap_or(0.0);
    let loss = numbers.next().flatten().unwrap_or(0.0);
    let seconds = |v: f64| Duration::from_secs_f64(v.max(0.0));
    let outage = match (numbers.next().flatten(), numbers.next().flatten()) {
        (Some(from), Some(length)) => Some(Outage {
            from: seconds(from),
            length: seconds(length),
        }),
        _ => None,
    };
    let ms = |v: f64| seconds(v / 1000.0);
    Some(Conditions {
        delay: ms(delay),
        jitter: ms(jitter),
        loss: (loss / 100.0).clamp(0.0, 1.0),
        outage,
        upload: numbers.next().flatten().filter(|&kbps| kbps > 0.0),
    })
}

impl NonBlockingSocket<SocketAddr> for Socket {
    fn send_to(&mut self, msg: &Message, addr: &SocketAddr) {
        match &self.test {
            None => self
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send_to(msg, addr),
            Some(test) => test.send((msg.clone(), *addr)),
        }
    }

    fn receive_all_messages(&mut self) -> Vec<(SocketAddr, Message)> {
        let received = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .receive_all_messages();
        match &self.test {
            // What arrives while the link is cut is lost.
            Some(test) if test.cut() => Vec::new(),
            _ => received,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_are_read() {
        assert_eq!(
            parse("40"),
            Some(Conditions {
                delay: Duration::from_millis(40),
                jitter: Duration::ZERO,
                loss: 0.0,
                outage: None,
                upload: None,
            })
        );
        assert_eq!(
            parse("25, 10, 5"),
            Some(Conditions {
                delay: Duration::from_millis(25),
                jitter: Duration::from_millis(10),
                loss: 0.05,
                outage: None,
                upload: None,
            })
        );
        assert_eq!(parse("fast"), None);
    }

    /// Loopback sockets, the first one with the test conditions.
    #[allow(clippy::unwrap_used)] // a test
    fn pair(conditions: Option<Conditions>) -> (Udp, UdpSocket, SocketAddr) {
        let near = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        let far = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        far.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        near.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let far_address = far.local_addr().unwrap();
        (Udp::with(near, conditions), far, far_address)
    }

    #[test]
    #[allow(clippy::unwrap_used)] // a test
    fn a_plain_socket_passes_packets_through_and_a_cut_one_loses_them_both_ways() {
        let calm = Conditions {
            delay: Duration::ZERO,
            jitter: Duration::ZERO,
            loss: 0.0,
            outage: None,
            upload: None,
        };
        let cut = Conditions {
            outage: Some(Outage {
                from: Duration::ZERO,
                length: Duration::from_secs(3600),
            }),
            upload: None,
            ..calm
        };
        let mut buffer = [0u8; 16];
        for (conditions, arrives) in [(None, true), (Some(calm), true), (Some(cut), false)] {
            let (near, far, far_address) = pair(conditions);
            near.send_to(b"out", far_address).unwrap();
            assert_eq!(
                far.recv_from(&mut buffer).is_ok(),
                arrives,
                "{conditions:?} sending"
            );
            far.send_to(b"in", near.local_addr().unwrap()).unwrap();
            assert_eq!(
                near.recv_from(&mut buffer).is_ok(),
                arrives,
                "{conditions:?} receiving"
            );
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)] // a test
    fn an_outage_is_read_and_counts_from_the_first_use() {
        let conditions = parse("30,5,1,12.5,8").unwrap();
        assert_eq!(
            conditions.outage,
            Some(Outage {
                from: Duration::from_millis(12_500),
                length: Duration::from_secs(8),
            })
        );
        // Only one of the two numbers: no outage.
        assert_eq!(parse("30,5,1,12").unwrap().outage, None);
        let now = Outage {
            from: Duration::ZERO,
            length: Duration::from_secs(3600),
        };
        let later = Outage {
            from: Duration::from_secs(3600),
            length: Duration::from_secs(1),
        };
        assert!(now.on());
        assert!(!later.on());
    }

    struct Bare;
    impl ggrs::Config for Bare {
        type Input = u32;
        type InputPredictor = ggrs::PredictRepeatLast;
        type State = ();
        type Address = SocketAddr;
    }

    fn number<T: std::str::FromStr>(name: &str, default: T) -> T {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    /// Two lockstep sessions over a slow link, ticking at 60 Hz with no
    /// game, the way `Rollback` runs lockstep: how many frames a second they
    /// reach. A measurement, not a check; run by hand (`PACE_RTT`,
    /// `PACE_DELAY`).
    #[test]
    #[ignore = "takes seconds; prints figures"]
    #[allow(clippy::unwrap_used, clippy::print_stdout)] // a measurement run by hand
    fn lockstep_pace_over_a_slow_link() {
        let rtt: u64 = number("PACE_RTT", 150);
        let delay: usize = number("PACE_DELAY", 7);
        let ports = [7890u16, 7891];
        let epoch = Instant::now();
        let run = move |me: usize| {
            let mut ages = (0u64, 0u64);
            let other: SocketAddr = format!("127.0.0.1:{}", ports[1 - me]).parse().unwrap();
            let socket = UdpNonBlockingSocket::bind_to_port(ports[me]).unwrap();
            let conditions = Conditions {
                delay: Duration::from_millis(rtt / 2),
                jitter: Duration::ZERO,
                loss: 0.0,
                outage: None,
                upload: None,
            };
            let mut builder = ggrs::SessionBuilder::<Bare>::new()
                .with_num_players(2)
                .unwrap()
                .with_input_delay(delay);
            for handle in 0..2 {
                let kind = if handle == me {
                    ggrs::PlayerType::Local
                } else {
                    ggrs::PlayerType::Remote(other)
                };
                builder = builder.add_player(kind, handle).unwrap();
            }
            let mut session = builder
                .start_p2p_session(Socket::with(socket, Some(conditions)))
                .unwrap();
            let tick = Duration::from_micros(16_667);
            let mut next = Instant::now();
            let (mut ticks, mut frames, mut stalls, mut owed, mut skipped, mut wait) =
                (0u32, 0u32, 0u32, 0u32, 0u32, 0u32);
            let mut started = None;
            while ticks < 900 {
                next += tick;
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
                session.poll_remote_clients();
                for event in session.events() {
                    if let ggrs::GgrsEvent::WaitRecommendation { skip_frames } = event {
                        wait = skip_frames;
                    }
                }
                if session.current_state() != ggrs::SessionState::Running {
                    continue;
                }
                started.get_or_insert_with(Instant::now);
                ticks += 1;
                if wait > 0 {
                    wait -= 1;
                    skipped += 1;
                    continue;
                }
                let mut advance = |session: &mut ggrs::P2PSession<Bare>| {
                    let now = u32::try_from(epoch.elapsed().as_millis()).unwrap();
                    if session.current_frame() > 0 && session.confirmed_frame() < session.current_frame() {
                        return false;
                    }
                    session.add_local_input(me, now).unwrap();
                    let requests = session.advance_frame().unwrap();
                    let mut advanced = false;
                    for request in requests {
                        assert!(!matches!(request, ggrs::GgrsRequest::LoadGameState { .. }));
                        if let ggrs::GgrsRequest::SaveGameState { cell, frame } = &request {
                            cell.save(*frame, None, None);
                        }
                        if let ggrs::GgrsRequest::AdvanceFrame { inputs } = &request {
                            ages.0 += u64::from(now - inputs[1 - me].0);
                            ages.1 += 1;
                            advanced = true;
                        }
                    }
                    advanced
                };
                if advance(&mut session) {
                    frames += 1;
                    if owed > 0 && advance(&mut session) {
                        owed -= 1;
                        frames += 1;
                    }
                } else {
                    stalls += 1;
                    owed = (owed + 1).min(8);
                }
            }
            let seconds = started.unwrap().elapsed().as_secs_f64();
            println!(
                "side {me}: rtt={rtt} delay={delay} fps={:.1} stalls={stalls} skipped={skipped} ping={:?} remote input age={}ms",
                f64::from(frames) / seconds,
                session.network_stats(1 - me).map(|s| s.ping).ok(),
                ages.0 / ages.1.max(1)
            );
        };
        let other = std::thread::spawn(move || run(1));
        run(0);
        other.join().unwrap();
    }
}
