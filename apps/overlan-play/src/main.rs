//! Overlan Play: the game player of Overlan.
//!
//! A small libretro frontend: it loads an emulator core, runs a game in a
//! window and plays it alone, with rollback netplay (both PCs run the game,
//! only buttons travel) or over an emulated link cable (each PC runs its own
//! game and the cable's data travels). Overlan starts it as a separate
//! program; see `docs/PLAY.md`.
//!
//! This program loads GPL emulator cores into its own process and is
//! therefore licensed under the GPL (version 3 or later), unlike the rest of
//! Overlan.

// Test builds (`--features console`) keep the console for the guided start.
#![cfg_attr(
    all(not(debug_assertions), not(feature = "console")),
    windows_subsystem = "windows"
)]

mod adhoc;
mod app;
mod audio;
mod bot;
mod cli;
mod clock;
mod debug;
mod diag;
mod filter;
mod gamepad;
mod gba;
mod gl;
mod guide;
mod i18n;
mod input;
mod keymap;
mod lagtest;
mod libretro;
mod nerd;
mod net_priority;
mod overlay;
mod pad;
mod pairtest;
mod pointer;
mod quit;
mod remap;
mod route;
mod runahead;
mod save;
mod session;
mod settings;
mod share;
mod video;
mod wiimote;

use std::path::Path;

use anyhow::{Context, Result, bail};
use clap::Parser;
use tracing_subscriber::EnvFilter;
use winit::event_loop::EventLoop;

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::process::ExitCode;
use std::time::Duration;

use overlan_lobby::{
    CAP_REJOIN, JoinWay, Joiner, Listener, Mode, NO_GAME, Refusal, Room, ScreenSeat, Seat, Table,
};

use crate::cli::Args;
use crate::libretro::{Core, SystemAvInfo, host, netpacket, pair};
use crate::save::SaveFile;
use crate::session::{Helper, Helpers, Lan, Link, Lobby, Rejoiner, Rollback, Session, SyncTest};
use crate::settings::Settings;
use crate::share::{ShareHost, ShareViewer};

/// How long a joining player keeps trying to reach the room.
const JOIN_PATIENCE: Duration = Duration::from_secs(30);
/// How long a friend who plays by watching the host's screen waits for it to
/// open: the host starts a helper, which loads the game first.
const SCREEN_PATIENCE: Duration = Duration::from_secs(60);

/// Why the player stopped, for Overlan to tell the user: the process exit
/// code. Overlan maps these numbers (see `apps/overlan/src/play/launch.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// Something else went wrong (see the log).
    Failed = 1,
    Full = 10,
    DifferentGame = 11,
    DifferentCore = 12,
    Version = 13,
    Started = 14,
    /// The friend's room could not be reached.
    Unreachable = 15,
}

impl Stop {
    fn of(error: &anyhow::Error) -> Self {
        match error.downcast_ref::<overlan_lobby::Error>() {
            Some(overlan_lobby::Error::Refused(refusal)) => match refusal {
                Refusal::Full => Self::Full,
                Refusal::DifferentGame => Self::DifferentGame,
                Refusal::DifferentCore => Self::DifferentCore,
                Refusal::Version => Self::Version,
                Refusal::Started => Self::Started,
            },
            Some(overlan_lobby::Error::Io(_)) => Self::Unreachable,
            Some(overlan_lobby::Error::Protocol) => Self::Version,
            None => Self::Failed,
        }
    }
}

fn main() -> ExitCode {
    let dropped = guide::dropped_game();
    logging(dropped.is_some());
    diag::init();
    if let Some(game) = dropped {
        let result = guide::ask(&game).and_then(|args| run(&args));
        if let Err(error) = &result {
            tracing::error!("{error:#}");
        }
        guide::finish(&result);
        return if result.is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let args = Args::parse();
    if args.list_pads {
        let settings = Settings::load(args.settings.as_deref());
        return match gamepad::list::print(&settings.pad_mappings) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                tracing::error!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    i18n::init(args.lang);
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error:#}");
            ExitCode::from(Stop::of(&error) as u8)
        }
    }
}

/// Logs go to the console, or to `registro.txt` next to the program in the
/// guided start (the console is busy with the questions there).
fn logging(to_file: bool) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(if debug::on() {
            "overlan_play=debug,core=info"
        } else {
            "overlan_play=info,core=info"
        })
    });
    let file = to_file
        .then(|| guide::program_dir().ok())
        .flatten()
        .and_then(|dir| std::fs::File::create(dir.join("registro.txt")).ok());
    match file {
        Some(file) => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .init(),
        // Standard error: Overlan sends it to `overlan-play.log`.
        None => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            // Plain text when the log goes to a file.
            .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
            .init(),
    }
}

/// This player's name as given (empty when none: the others then call
/// them by their player number).
fn player_name(args: &Args) -> String {
    overlan_lobby::clean_name(&args.name)
}

/// The host's name: the one given, or "Jugador 1".
fn host_name(args: &Args) -> String {
    let name = player_name(args);
    if name.is_empty() {
        crate::i18n::tn(crate::i18n::Key::DefaultPlayerName, 1)
    } else {
        name
    }
}

/// The video encoders' crash notes go beside the settings.
fn encoder_notes_beside(args: &Args) {
    if let Some(folder) = args.settings.as_deref().and_then(std::path::Path::parent) {
        share::encoder::set_data_dir(folder);
    }
}

#[allow(clippy::too_many_lines)]
fn run(args: &Args) -> Result<()> {
    let settings = Settings::load(args.settings.as_deref());
    encoder_notes_beside(args);
    // Joining happens before the core starts: the host's options apply, and
    // a shared screen needs no core at all.
    let joined = match args.join {
        Some(room) => Some((room, take_seat(args, room)?)),
        None => None,
    };
    let title = args.title.clone().unwrap_or_else(|| {
        args.game
            .as_deref()
            .and_then(Path::file_stem)
            .map_or_else(|| "Overlan Play".to_owned(), |s| s.to_string_lossy().into_owned())
    });
    if let Some(program) = &args.external {
        let game = args.game.as_deref().context("--game names the shared game")?;
        let name = host_name(args);
        let shared = share::external::Shared {
            program,
            args: &args.external_arguments,
            pads_port: args.external_pads,
            game,
            title: &title,
            console: args.console.as_deref(),
            players: args.players,
            host_name: &name,
            room_port: args.room_port,
            udp_port: args.udp_port,
            content: args.content.as_ref(),
        };
        return share::external::run(&shared, &settings);
    }
    let window = app::Window {
        title: title.clone(),
        settings,
        settings_path: args.settings.clone(),
        console: args.console.clone(),
        hidden: args.hidden,
    };
    let joined = match joined {
        Some((room, (seat, stream, again))) if seat.mode == Mode::Share => {
            return watch_shared(args, room, &seat, stream, again, window);
        }
        other => other,
    };

    let (Some(core_path), Some(game)) = (args.core.as_deref(), args.game.as_deref()) else {
        bail!("--core and --game are needed to play");
    };
    let game_dir = game.parent().map(Path::to_path_buf).unwrap_or_default();
    let system_dir = args.system_dir.clone().unwrap_or_else(|| game_dir.clone());
    let save_dir = args.save_dir.clone().unwrap_or_else(|| game_dir.clone());

    let mut options = args.option_map();
    if let Some((_, (seat, _, _))) = &joined {
        if pair::supported(core_path) {
            // Every PC runs every player's DS: exactly the host's options.
            options.clone_from(&seat.options);
        } else {
            options.extend(seat.options.clone());
        }
    }
    let network = ad_hoc_network(
        args,
        joined.as_ref().map(|(room, (seat, ..))| (*room, seat)),
        &mut options,
    );
    if let Some(script) = &args.pair_test {
        return pairtest::run(core_path, game, &system_dir, &save_dir, options, script);
    }
    host::reset(&system_dir, &save_dir, &player_name(args), options);
    let mut core = Core::load(
        core_path,
        game,
        args.console.as_deref(),
        args.address.and_then(v4).filter(|_| network.is_some()),
    )?;
    if let Some(script) = &args.lag_test {
        let label = game
            .file_stem()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        return lagtest::run(&mut core, script, &label);
    }
    let open_save = || match &args.save {
        Some(path) => SaveFile::open(path.clone()),
        None => SaveFile::open_default(&save_dir, game),
    };
    // Linked consoles start with every player's own save: this one travels.
    let mut save = (core.links_consoles() && !args.hidden).then(open_save);
    let own_save = save.as_ref().and_then(|save| save.data().map(<[u8]>::to_vec));

    let session = if args.synctest {
        let players = usize::from(args.players);
        core.prepare_players(players);
        Session::SyncTest(Box::new(SyncTest::start(players)?))
    } else if let Some((room, (seat, stream, who))) = joined {
        let play = guest_session(args, room, &seat, stream, who, own_save.as_deref())?;
        match (args.serve_room, args.share_port) {
            (Some(room), Some(udp)) => {
                helper_session(play, &seat, &title, args, (room, udp), &window.settings)?
            }
            _ => play,
        }
    } else if args.host {
        // A game that every PC runs from one console can go on from a saved
        // state when someone comes back; linked consoles cannot (see
        // `Rollback::with_rejoin`).
        let rejoin = !core.links_consoles();
        host_session(args, core_path, game, title, &window.settings, own_save, rejoin)?
    } else {
        Session::Solo
    };

    // A helper plays for a friend: whatever it saves is nobody's.
    if save.is_none() && !args.hidden && session.keeps_saves() {
        save = Some(open_save());
    }
    let av = core.av;
    play(session, Some(core), av, window, save)
}

/// Watches (and plays in) the friend's shared screen: no core runs here.
fn watch_shared(
    args: &Args,
    room: SocketAddr,
    seat: &Seat,
    stream: TcpStream,
    mut again: Rejoiner,
    mut window: app::Window,
) -> Result<()> {
    // The app does not say which console and game this is; the room does. (A
    // room that does not answer costs only what depends on it.)
    match overlan_lobby::query(again.room) {
        Ok(offer) => {
            window.console = window.console.or(offer.console);
            again.watched = Some(offer.game);
        }
        Err(error) => tracing::warn!(%error, "the room does not say its game"),
    }
    let host = SocketAddr::new(room.ip(), seat.udp_port);
    let viewer = ShareViewer::start(host, args.udp_port, stream, again)?.with_players(
        &seat.host_name,
        &player_name(args),
        seat.player,
    );
    play(
        Session::View(Box::new(viewer)),
        None,
        ShareViewer::initial_av(),
        window,
        None,
    )
}

/// Opens the window and runs until it closes.
fn play(
    session: Session,
    core: Option<Core>,
    av: SystemAvInfo,
    window: app::Window,
    save: Option<SaveFile>,
) -> Result<()> {
    // Steady frames: 1 ms timer ticks, no power throttling, MMCSS (see `clock`).
    let _timing = clock::init();
    let event_loop = EventLoop::new().context("cannot open a window")?;
    if let Session::View(viewer) = &session {
        // Pictures are shown as soon as they are decoded.
        let proxy = event_loop.create_proxy();
        viewer.set_waker(Box::new(move || {
            let _ = proxy.send_event(());
        }));
    }
    quit::listen();
    let mut app = app::App::new(session, core, av, window, save);
    let ended = event_loop
        .run_app(&mut app)
        .context("the window closed unexpectedly");
    // Writes the save, however the window ended.
    let error = app.into_error();
    ended?;
    match error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Takes a seat in the friend's room. Without a game the seat can only be
/// one at a shared screen.
fn take_seat(args: &Args, room: SocketAddr) -> Result<(Seat, TcpStream, Rejoiner)> {
    let game = match &args.game {
        Some(game) => overlan_lobby::fingerprint(game).context("cannot read the game")?,
        None => overlan_lobby::NO_GAME.to_owned(),
    };
    let cores = match &args.core {
        Some(core) => join_identities(core)?,
        None => vec![overlan_lobby::NO_GAME.to_owned()],
    };
    // A helper takes the seat the room kept for it with the token the room
    // gave the host.
    let token = args.proxy_token.unwrap_or_else(overlan_lobby::new_token);
    let way = match (args.proxy_token, args.screen) {
        (Some(proxy), _) => JoinWay::Proxy(proxy),
        (None, true) => JoinWay::Screen,
        (None, false) => JoinWay::Play,
    };
    tracing::info!(%room, ?way, "joining the game room");
    let mut joined = None;
    for (attempt, core) in cores.iter().enumerate() {
        let who = Joiner {
            game: &game,
            core,
            udp_port: args.udp_port,
            name: &player_name(args),
            caps: CAP_REJOIN,
            token,
            way,
        };
        match overlan_lobby::join(room, who, JOIN_PATIENCE) {
            // The room may link fewer DS consoles (see `pair::identity_suffix`).
            Err(overlan_lobby::Error::Refused(Refusal::DifferentCore)) if attempt + 1 < cores.len() => {
                tracing::info!("the room needs another way of linking the consoles: trying that");
            }
            other => {
                joined = Some((other?, core.clone()));
                break;
            }
        }
    }
    let ((seat, stream), core) = joined.context("no way of joining the room")?;
    tracing::info!(mode = ?seat.mode, player = seat.player, late = seat.late, "seat taken");
    if let Some(screen) = seat.screen {
        // The host's helper plays this seat: the game is watched on its screen.
        drop(stream);
        return watch_helper(args, room, screen, token);
    }
    if seat.mode != Mode::Share && args.game.is_none() {
        bail!("this game is played on every PC: a copy of it is needed");
    }
    // What it takes to find the way back into the room after a drop.
    let again = Rejoiner {
        room,
        game,
        core,
        name: player_name(args),
        udp_port: args.udp_port,
        token,
        way,
        watched: None,
    };
    Ok((seat, stream, again))
}

/// Joins the shared screen of the host's helper, which plays the seat the
/// room kept for this friend (`screen` says where it opens): it takes a
/// moment to start and load the game.
fn watch_helper(
    args: &Args,
    room: SocketAddr,
    screen: ScreenSeat,
    token: u64,
) -> Result<(Seat, TcpStream, Rejoiner)> {
    let helper = SocketAddr::new(room.ip(), screen.room_port);
    tracing::info!(%helper, "waiting for the host's screen to open");
    let who = Joiner {
        game: NO_GAME,
        core: NO_GAME,
        udp_port: args.udp_port,
        name: &player_name(args),
        caps: CAP_REJOIN,
        token,
        way: JoinWay::Play,
    };
    let (seat, stream) =
        overlan_lobby::join(helper, who, SCREEN_PATIENCE).context("the host's screen did not open")?;
    let again = Rejoiner {
        room: helper,
        game: NO_GAME.to_owned(),
        core: NO_GAME.to_owned(),
        name: player_name(args),
        udp_port: args.udp_port,
        token,
        way: JoinWay::Play,
        watched: None,
    };
    Ok((seat, stream, again))
}

fn guest_session(
    args: &Args,
    room: SocketAddr,
    seat: &Seat,
    stream: TcpStream,
    who: Rejoiner,
    own_save: Option<&[u8]>,
) -> Result<Session> {
    Ok(match seat.mode {
        Mode::Rollback => {
            let socket = Rollback::bind(args.udp_port)?;
            let host = SocketAddr::new(room.ip(), seat.udp_port);
            let listener = Listener::new(stream).context("cannot keep the seat")?;
            Session::Lobby(Box::new(
                Lobby::guest(listener, host, seat.player, socket, seat.delay, own_save)
                    .with_lockstep(args.core.as_deref().is_some_and(pair::supported))
                    .with_rejoin(Some(who), seat.late),
            ))
        }
        Mode::Link if args.core.as_deref().is_some_and(gba::is_builtin) => {
            bail!(overlan_lobby::Error::Refused(Refusal::Version))
        }
        Mode::Link => Session::Link(Link::join(stream, &player_name(args), &seat.host_name)?),
        Mode::Lan => Session::Lan(Lan::guest(stream, seat.player)?),
        Mode::Share => bail!("a shared screen is watched without a core"),
    })
}

/// What tells two emulators apart in a game room of `players` players: the
/// core file's fingerprint, or the built-in link's name and version.
fn core_identity(core: &Path, players: usize) -> Result<String> {
    if gba::is_builtin(core) {
        return Ok(gba::IDENTITY.to_owned());
    }
    let fingerprint = overlan_lobby::fingerprint(core).context("cannot read the core")?;
    Ok(if pair::supported(core) {
        // Older players link their DS over the network instead (or only
        // two consoles): they cannot join (and are told their emulator
        // differs).
        format!("{fingerprint}{}", pair::identity_suffix(players))
    } else {
        fingerprint
    })
}

/// What a joiner offers a room, most capable first: a DS first takes a seat
/// in a room of up to four players, then in one of two (see
/// [`pair::identity_suffix`]).
fn join_identities(core: &Path) -> Result<Vec<String>> {
    if !pair::supported(core) {
        return Ok(vec![core_identity(core, 2)?]);
    }
    let fingerprint = overlan_lobby::fingerprint(core).context("cannot read the core")?;
    Ok(pair::JOIN_SUFFIXES
        .iter()
        .map(|suffix| format!("{fingerprint}{suffix}"))
        .collect())
}

/// How the room names `game` when it is played in `mode`: by its fingerprint,
/// to match the friends' copies, or by its file name and size for a shared
/// screen, which nobody needs a copy to watch (hashing a disc image would keep
/// the room closed for as long as it takes to read).
fn room_game(game: &Path, mode: Mode, size: u64) -> std::io::Result<String> {
    if mode == Mode::Share {
        let name = game
            .file_name()
            .map_or_else(String::new, |f| f.to_string_lossy().into_owned());
        return Ok(format!("{name}:{size}"));
    }
    overlan_lobby::fingerprint(game)
}

fn host_session(
    args: &Args,
    core: &Path,
    game: &Path,
    title: String,
    settings: &Settings,
    own_save: Option<Vec<u8>>,
    rejoin: bool,
) -> Result<Session> {
    let mode = args.mode.map_or_else(
        || {
            if netpacket::supported() {
                Mode::Link
            } else {
                Mode::Rollback
            }
        },
        Mode::from,
    );
    // A DS linked in this process plays like rollback (every PC runs every
    // console, only buttons travel), in lockstep.
    let paired = pair::supported(core) && mode != Mode::Share;
    let mode = if paired { Mode::Rollback } else { mode };
    let seats = match mode {
        Mode::Link => 1,
        Mode::Rollback | Mode::Share | Mode::Lan => args.players.saturating_sub(1).max(1),
    };
    let size = std::fs::metadata(game).context("cannot read the game")?.len();
    let table = Table {
        title,
        console: args.console.clone(),
        game: room_game(game, mode, size).context("cannot read the game")?,
        size,
        core: core_identity(core, usize::from(args.players))?,
        mode,
        udp_port: args.udp_port,
        delay: args.delay,
        options: args.option_map(),
        seats,
        host_name: host_name(args),
        // Friends with no copy of the game may play by watching this screen.
        screens: mode == Mode::Rollback,
        content: None,
    };
    let open = |table| {
        Room::open(args.room_port, table)
            .with_context(|| format!("cannot open the game room on port {}", args.room_port))
    };
    let name = host_name(args);
    Ok(match mode {
        Mode::Rollback => {
            // Take the UDP port first: the room promises it to the guests.
            let socket = Rollback::bind(args.udp_port)?;
            let room = open(table)?;
            let helpers = Helpers::new(args, room.port());
            let lobby = Lobby::host(room, socket, args.delay, &name, own_save)
                .with_lockstep(paired)
                .with_helpers(helpers);
            Session::Lobby(Box::new(if rejoin && !paired {
                lobby.with_rejoin(None, false)
            } else {
                lobby
            }))
        }
        Mode::Link => Session::Link(Link::host(open(table)?, &name)?),
        Mode::Lan => Session::Lan(Lan::host(open(table)?, &name)),
        Mode::Share => Session::Share(Box::new(ShareHost::start(
            open(table)?,
            args.udp_port,
            settings.quality,
            &name,
        )?)),
    })
}

/// Makes `play` (a guest's session in the host's room) a host's helper: it
/// shows its screen to the friend it plays for, in a room of its own.
fn helper_session(
    play: Session,
    seat: &Seat,
    title: &str,
    args: &Args,
    (room_port, share_port): (u16, u16),
    settings: &Settings,
) -> Result<Session> {
    let table = Table {
        title: title.to_owned(),
        console: args.console.clone(),
        game: NO_GAME.to_owned(),
        size: 0,
        core: NO_GAME.to_owned(),
        mode: Mode::Share,
        udp_port: share_port,
        delay: 0,
        options: std::collections::BTreeMap::new(),
        seats: 1,
        host_name: seat.host_name.clone(),
        screens: false,
        content: None,
    };
    let room = Room::open(room_port, table)
        .with_context(|| format!("cannot open the room of the screen on port {room_port}"))?;
    let share = ShareHost::start(room, share_port, settings.quality, &seat.host_name)?;
    Ok(Session::Helper(Box::new(Helper::new(play, share))))
}

/// The address of the host's ad hoc server, when this game plays ad hoc:
/// the friend's room for a guest, this PC's own address for the host (the
/// PC itself, when it has none, so a test works without Overlan).
fn ad_hoc_address(args: &Args, joined: Option<(SocketAddr, &Seat)>) -> Option<Ipv4Addr> {
    match joined {
        Some((room, seat)) if seat.mode == Mode::Lan => v4(room.ip()),
        None if args.host && args.mode.map(Mode::from) == Some(Mode::Lan) => {
            Some(args.address.and_then(v4).unwrap_or(Ipv4Addr::LOCALHOST))
        }
        _ => None,
    }
}

/// Sets the core up to play ad hoc through the host's server when this game
/// does: the options every player's core gets, and the address its sockets
/// are kept to (see [`ad_hoc_address`]).
fn ad_hoc_network(
    args: &Args,
    joined: Option<(SocketAddr, &Seat)>,
    options: &mut std::collections::BTreeMap<String, String>,
) -> Option<Ipv4Addr> {
    let server = ad_hoc_address(args, joined)?;
    let player = joined.map_or(1, |(_, seat)| seat.player);
    options.extend(adhoc::options(server, player, joined.is_none()));
    Some(server)
}

/// `ip` as an IPv4 address (the ad hoc network has no IPv6).
fn v4(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_screen_names_its_game_without_reading_it() {
        // Nothing to read at this path: only the fingerprint needs the file.
        let game = Path::new("no such folder").join("Big Disc.iso");
        let named = room_game(&game, Mode::Share, 4_000_000_000);
        assert!(
            matches!(named.as_deref(), Ok("Big Disc.iso:4000000000")),
            "{named:?}"
        );
        assert!(room_game(&game, Mode::Rollback, 4_000_000_000).is_err());
    }
}
