//! Starts Overlan Play for a game.
//!
//! Overlan Play is a separate program installed next to the app
//! (`overlan-play.exe` / `overlan-play`). Its log goes to
//! `<data>/logs/overlan-play.log`, replaced on every start.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use overlan_lobby::Content;

use super::catalog::{Console, Together};
use super::components;
use super::library::Game;
use crate::i18n::Lang;

/// What Overlan Play calls its built-in linked GBAs (instead of a core file).
const BUILTIN_GBA_LINK: &str = "builtin:gba-link";

/// Whether this game, started `way`, plays on the linked GBAs built into
/// Overlan Play (no download needed).
pub(crate) fn uses_builtin(game: &Game, way: Way) -> bool {
    game.console == Console::Gba
        && game.together == Together::Rollback
        && matches!(way, Way::Host | Way::Join(_))
}

/// How the game is started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Way {
    Alone,
    /// Open a game room where every player runs the game (rollback).
    Host,
    /// Open a game room where friends watch this screen and play.
    Share,
    /// Join the room of the member at this address.
    Join(IpAddr),
}

/// Why Overlan Play stopped, from its exit code (see `overlan-play`'s
/// `main.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stopped {
    /// Closed normally.
    Done,
    Full,
    DifferentGame,
    DifferentCore,
    Version,
    Started,
    Unreachable,
    Failed,
}

impl Stopped {
    pub(crate) fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(0) => Self::Done,
            Some(10) => Self::Full,
            Some(11) => Self::DifferentGame,
            Some(12) => Self::DifferentCore,
            Some(13) => Self::Version,
            Some(14) => Self::Started,
            Some(15) => Self::Unreachable,
            _ => Self::Failed,
        }
    }
}

/// Who is playing and where Overlan Play keeps its settings.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Player<'a> {
    /// The user's name in the network, shown to the other players.
    pub(crate) name: &'a str,
    /// The app's language: the player shows its overlay in it.
    pub(crate) lang: Lang,
    /// The member lets Overlan Play queue diagnostic reports for the
    /// network's owner.
    pub(crate) diagnostics: bool,
    /// Debug mode: the player says more in its log and keeps pictures.
    pub(crate) debug: bool,
    /// This PC's address in the Overlan network, when it is connected: the
    /// host of a PSP game runs the ad hoc server there.
    pub(crate) address: Option<IpAddr>,
}

/// The environment variable that tells Overlan Play which language to use.
/// A variable, not an option, so that an older player (which rejects options
/// it does not know) just ignores it and an older app (which sets nothing)
/// leaves a newer player to the system's language.
const LANGUAGE_VARIABLE: &str = "OVERLAN_LANG";

/// Turns the player's debug mode on: the folder for its pictures.
const DEBUG_VARIABLE: &str = "OVERLAN_PLAY_DEBUG";

/// Overlan Play's own settings file (volume, shared picture quality).
pub(crate) fn settings_file(data: &Path) -> PathBuf {
    data.join("play-settings.json")
}

/// The Overlan Play program: `OVERLAN_PLAY` (development override) or the
/// file next to this app.
pub(crate) fn player() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("OVERLAN_PLAY").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let name = if cfg!(windows) {
        "overlan-play.exe"
    } else {
        "overlan-play"
    };
    let path = std::env::current_exe().ok()?.parent()?.join(name);
    path.is_file().then_some(path)
}

/// The arguments for `game` played `way`.
pub(crate) fn arguments(data: &Path, game: &Game, way: Way, player: Player<'_>) -> Vec<OsString> {
    let core: OsString = if uses_builtin(game, way) {
        BUILTIN_GBA_LINK.into()
    } else {
        components::core_path(data, game.console).into()
    };
    let mut args: Vec<OsString> = vec![
        "--core".into(),
        core,
        "--game".into(),
        game.path.clone().into(),
        "--title".into(),
        game.title.clone().into(),
        "--console".into(),
        game.console.id().into(),
        "--system-dir".into(),
        data.join("system").into(),
        "--settings".into(),
        settings_file(data).into(),
        "--players".into(),
        game.max_players().max(2).to_string().into(),
    ];
    if !player.name.is_empty() {
        args.extend(["--name".into(), player.name.into()]);
    }
    for (key, value) in game.console.core().options {
        args.extend(["--option".into(), format!("{key}={value}").into()]);
    }
    // Dolphin keeps a whole folder (memory cards, its settings, the Wii's
    // storage, caches) in the saves folder, which is otherwise the game's own
    // folder; melonDS DS would put a "melonDS DS" folder there and PPSSPP its
    // memory stick.
    if matches!(
        game.console,
        Console::GameCube | Console::Wii | Console::Ds | Console::Psp
    ) {
        args.extend([
            "--save-dir".into(),
            data.join("saves").join(game.console.id()).into(),
        ]);
    }
    // Saves made by other emulators sit next to the game as `<name>.sav`.
    let sav = game.path.with_extension("sav");
    if sav.is_file() {
        args.extend(["--save".into(), sav.into()]);
    }
    // A PSP game's ad hoc server listens at this address, and a host's helpers
    // (friends who play by watching its screen) join through it: the host tells
    // every guest where each player is as it sees them.
    if let Some(address) = player.address
        && (game.console == Console::Psp || way == Way::Host)
    {
        args.extend(["--address".into(), address.to_string().into()]);
    }
    match way {
        Way::Alone => {}
        Way::Host => args.extend([
            "--host".into(),
            "--mode".into(),
            host_mode(game.console).into(),
            "--delay".into(),
            game.console.input_delay().to_string().into(),
        ]),
        Way::Share => args.extend(["--host".into(), "--mode".into(), "share".into()]),
        Way::Join(ip) => args.extend(["--join".into(), ip.to_string().into()]),
    }
    args
}

/// How a hosted room plays: rollback, the core's own link (the DS's
/// wireless; each console runs on its own PC) or the game's own network play
/// (the PSP's ad hoc mode).
fn host_mode(console: Console) -> &'static str {
    match console {
        Console::Ds => "link",
        Console::Psp => "lan",
        _ => "rollback",
    }
}

/// Starts the player.
pub(crate) fn start(
    program: &Path,
    data: &Path,
    game: &Game,
    way: Way,
    player: Player<'_>,
) -> io::Result<Child> {
    fs::create_dir_all(data.join("system"))?;
    tracing::info!(game = %game.title, ?way, "starting Overlan Play");
    spawn(program, data, arguments(data, game, way, player), player)
}

/// The arguments to watch the screen shared from `address`. With `helper`
/// the room is one where every player runs the game, and the host's PC
/// starts a helper that plays this seat (`--screen`).
pub(crate) fn watch_arguments(
    data: &Path,
    address: IpAddr,
    title: &str,
    helper: bool,
    player: Player<'_>,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "--join".into(),
        address.to_string().into(),
        "--title".into(),
        title.into(),
        "--settings".into(),
        settings_file(data).into(),
    ];
    if helper {
        args.push("--screen".into());
    }
    if !player.name.is_empty() {
        args.extend(["--name".into(), player.name.into()]);
    }
    args
}

/// Starts the player to watch the screen shared from `address` (no game
/// or emulator needed); see [`watch_arguments`].
pub(crate) fn watch(
    program: &Path,
    data: &Path,
    address: IpAddr,
    title: &str,
    helper: bool,
    player: Player<'_>,
) -> io::Result<Child> {
    tracing::info!(%address, helper, "watching a shared screen");
    spawn(
        program,
        data,
        watch_arguments(data, address, title, helper, player),
        player,
    )
}

/// An emulator of its own whose window is shared.
#[derive(Debug, Clone)]
pub(crate) struct Program<'a> {
    pub(crate) path: &'a Path,
    /// What starts the game in it.
    pub(crate) arguments: Vec<OsString>,
    /// The UDP port it reads the friends' controllers from (Lichii); without
    /// it, the program is told where to find them as it starts (Ryubing).
    pub(crate) pads: Option<u16>,
}

/// The arguments to share the window of `program` running `game`.
pub(crate) fn share_program_arguments(
    data: &Path,
    game: &Game,
    content: Option<&Content>,
    program: Program<'_>,
    player: Player<'_>,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "--host".into(),
        "--mode".into(),
        "share".into(),
        "--game".into(),
        game.path.clone().into(),
        "--title".into(),
        game.title.clone().into(),
        "--settings".into(),
        settings_file(data).into(),
        "--players".into(),
        game.share_players().max(2).to_string().into(),
    ];
    // Friends in a room of the Switch are told they can also play in their
    // own Ryubing, which would never find a game that runs in Lichii.
    if game.runs_on() == game.console {
        args.extend(["--console".into(), game.console.id().into()]);
    }
    if !player.name.is_empty() {
        args.extend(["--name".into(), player.name.into()]);
    }
    if let Some(json) = content.and_then(|content| serde_json::to_string(content).ok()) {
        args.extend(["--content".into(), json.into()]);
    }
    if let Some(port) = program.pads {
        args.extend(["--external-pads".into(), port.to_string().into()]);
    }
    args.extend(["--external".into(), program.path.into(), "--".into()]);
    args.extend(program.arguments);
    args
}

/// Starts the player sharing `program`'s window (see
/// [`share_program_arguments`]); the player starts the program.
pub(crate) fn share_program(
    player: &Path,
    data: &Path,
    game: &Game,
    content: Option<&Content>,
    program: Program<'_>,
    me: Player<'_>,
) -> io::Result<Child> {
    tracing::info!(game = %game.title, program = %program.path.display(), "sharing a program's screen");
    // This player has no window of its own to close: it is asked over its
    // input instead (see `close`).
    let args = share_program_arguments(data, game, content, program, me);
    logged(command(player, data, args, me), data)?
        .stdin(Stdio::piped())
        .spawn()
}

fn spawn(program: &Path, data: &Path, args: Vec<OsString>, me: Player<'_>) -> io::Result<Child> {
    logged(command(program, data, args, me), data)?.spawn()
}

/// `command` with its log in the data folder, started afresh.
fn logged(mut command: Command, data: &Path) -> io::Result<Command> {
    let logs = data.join("logs");
    fs::create_dir_all(&logs)?;
    // The logs of the two games before stay, for the debug file.
    for (from, to) in [(1, 2), (0, 1)] {
        let name = |n: u8| match n {
            0 => logs.join("overlan-play.log"),
            n => logs.join(format!("overlan-play.{n}.log")),
        };
        // (Nothing to keep, or another player still writes to it.)
        let _ = fs::rename(name(from), name(to));
    }
    command.stderr(File::create(logs.join("overlan-play.log"))?);
    Ok(command)
}

/// The player's command line and environment.
fn command(player: &Path, data: &Path, args: Vec<OsString>, me: Player<'_>) -> Command {
    let mut command = Command::new(player);
    command.args(args).env(LANGUAGE_VARIABLE, me.lang.code());
    if me.debug {
        command.env(DEBUG_VARIABLE, crate::debug::folder(data));
    }
    if me.diagnostics {
        // Variables, like the language: an older player ignores them.
        command
            .env(
                overlan_diag::ENV_DIR,
                overlan_diag::Outbox::in_data_dir(data).dir(),
            )
            .env(overlan_diag::ENV_LOG, data.join("logs").join("overlan-play.log"));
    }
    command
        // A folder of the user's, never Overlan's own under Program Files:
        // cores that write next to the working directory would fail there.
        .current_dir(data)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::play::players::Players;

    fn game() -> Game {
        Game {
            path: PathBuf::from("games").join("Mario.sfc"),
            title: "Mario".into(),
            console: Console::Snes,
            size: 1,
            together: Together::Rollback,
            archive: None,
            players: crate::play::players::Players::default(),
            extras: None,
            lichii: false,
        }
    }

    fn text(args: &[OsString]) -> Vec<String> {
        args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    const ME: Player<'static> = Player {
        name: "Jean",
        lang: Lang::En,
        diagnostics: false,
        debug: false,
        address: None,
    };

    #[test]
    fn the_player_is_told_the_apps_language_in_its_environment() {
        for lang in Lang::ALL {
            let command = command(
                Path::new("overlan-play"),
                Path::new("data"),
                Vec::new(),
                Player { lang, ..ME },
            );
            let value = command
                .get_envs()
                .find(|(name, _)| *name == "OVERLAN_LANG")
                .and_then(|(_, value)| value)
                .map(|value| value.to_string_lossy().into_owned());
            assert_eq!(value.as_deref(), Some(lang.code()));
        }
        // Never as an option: an older player rejects options it does not know.
        let args = text(&arguments(Path::new("data"), &game(), Way::Alone, ME));
        assert!(!args.iter().any(|a| a == "--lang"));
    }

    #[test]
    fn the_player_queues_reports_only_when_the_member_allows_it() {
        let var = |command: &Command, name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| value)
                .map(|value| value.to_string_lossy().into_owned())
        };
        let off = command(Path::new("overlan-play"), Path::new("data"), Vec::new(), ME);
        assert_eq!(var(&off, "OVERLAN_DIAG_DIR"), None);
        assert_eq!(var(&off, DEBUG_VARIABLE), None);
        let on = command(
            Path::new("overlan-play"),
            Path::new("data"),
            Vec::new(),
            Player {
                diagnostics: true,
                debug: true,
                ..ME
            },
        );
        assert!(var(&on, DEBUG_VARIABLE).is_some_and(|dir| dir.ends_with("debug")));
        assert!(var(&on, "OVERLAN_DIAG_DIR").is_some_and(|dir| dir.ends_with("outbox")));
        assert!(var(&on, "OVERLAN_DIAG_LOG").is_some_and(|log| log.ends_with("overlan-play.log")));
    }

    #[test]
    fn hosting_and_joining_add_their_flag() {
        let data = Path::new("data");
        let alone = text(&arguments(data, &game(), Way::Alone, ME));
        assert!(alone.contains(&"--console".to_owned()) && alone.contains(&"snes".to_owned()));
        assert!(!alone.iter().any(|a| a == "--host" || a == "--join"));
        let players = alone
            .iter()
            .position(|a| a == "--players")
            .map(|i| alone[i + 1].clone());
        assert_eq!(
            players.as_deref(),
            Some("5"),
            "a SNES takes five with the Multitap"
        );
        assert!(alone.windows(2).any(|w| w == ["--name", "Jean"]));
        let host = text(&arguments(data, &game(), Way::Host, ME));
        assert_eq!(
            &host[host.len() - 5..],
            ["--host", "--mode", "rollback", "--delay", "2"]
        );
        let ip: IpAddr = [10, 88, 0, 5].into();
        let join = text(&arguments(data, &game(), Way::Join(ip), ME));
        assert_eq!(&join[join.len() - 2..], ["--join", "10.88.0.5"]);
        let share = text(&arguments(data, &game(), Way::Share, ME));
        assert_eq!(&share[share.len() - 3..], ["--host", "--mode", "share"]);
    }

    #[test]
    fn watching_needs_no_game_and_asks_for_a_helper_only_in_rooms_that_play_on_each_pc() {
        let data = Path::new("data");
        let ip: IpAddr = [10, 88, 0, 5].into();
        let shared = text(&watch_arguments(data, ip, "Kart", false, ME));
        assert!(shared.windows(2).any(|w| w == ["--join", "10.88.0.5"]));
        assert!(shared.windows(2).any(|w| w == ["--title", "Kart"]));
        assert!(shared.windows(2).any(|w| w == ["--name", "Jean"]));
        assert!(!shared.iter().any(|a| a == "--screen"));
        let helper = text(&watch_arguments(data, ip, "Kart", true, ME));
        assert!(helper.iter().any(|a| a == "--screen"));
        for forbidden in ["--game", "--core", "--host"] {
            assert!(!helper.iter().any(|a| a == forbidden), "{forbidden}");
        }
    }

    #[test]
    fn gamecube_runs_with_ubershaders_and_its_own_saves() {
        let data = Path::new("data");
        let cube = Game {
            console: Console::GameCube,
            ..game()
        };
        let args = text(&arguments(data, &cube, Way::Share, ME));
        assert!(
            args.windows(2)
                .any(|w| w == ["--option", "dolphin_shader_compilation_mode=1"])
        );
        let saves = args
            .iter()
            .position(|a| a == "--save-dir")
            .map(|i| args[i + 1].clone());
        assert_eq!(
            saves,
            Some(
                Path::new("data")
                    .join("saves")
                    .join("gc")
                    .to_string_lossy()
                    .into_owned()
            )
        );
        let snes = text(&arguments(data, &game(), Way::Alone, ME));
        assert!(!snes.iter().any(|a| a == "--option" || a == "--save-dir"));
    }

    #[test]
    fn a_psp_game_hosts_its_ad_hoc_room_at_this_pcs_address() {
        let data = Path::new("data");
        let psp = Game {
            console: Console::Psp,
            ..game()
        };
        let me = Player {
            address: Some([10, 88, 0, 5].into()),
            ..ME
        };
        let host = text(&arguments(data, &psp, Way::Host, me));
        assert!(host.windows(2).any(|w| w == ["--mode", "lan"]));
        assert!(host.windows(2).any(|w| w == ["--address", "10.88.0.5"]));
        assert!(host.windows(2).any(|w| w == ["--console", "psp"]));
        assert!(host.iter().any(|a| a == "--save-dir"));
        assert!(
            host.windows(2)
                .any(|w| w == ["--option", "ppsspp_enable_upnp=disabled"])
        );
        let alone = text(&arguments(data, &psp, Way::Alone, me));
        assert!(!alone.iter().any(|a| a == "--host"));
    }

    #[test]
    fn a_rollback_host_says_its_address_so_its_helpers_join_through_it() {
        let me = Player {
            address: Some([10, 88, 0, 5].into()),
            ..ME
        };
        let host = text(&arguments(Path::new("data"), &game(), Way::Host, me));
        assert!(host.windows(2).any(|w| w == ["--address", "10.88.0.5"]));
        let guest = text(&arguments(
            Path::new("data"),
            &game(),
            Way::Join([10, 88, 0, 2].into()),
            me,
        ));
        assert!(!guest.iter().any(|a| a == "--address"));
    }

    #[test]
    fn a_wii_game_shares_the_screen_with_its_own_saves() {
        let wii = Game {
            console: Console::Wii,
            ..game()
        };
        let args = text(&arguments(Path::new("data"), &wii, Way::Share, ME));
        assert!(args.windows(2).any(|w| w == ["--mode", "share"]));
        assert!(args.windows(2).any(|w| w == ["--console", "wii"]));
        assert!(args.iter().any(|a| a == "--save-dir"));
        assert!(!args.iter().any(|a| a == "--address"));
    }

    #[test]
    fn ds_hosts_a_wireless_link_with_its_own_saves() {
        let data = Path::new("data");
        let ds = Game {
            console: Console::Ds,
            ..game()
        };
        let host = text(&arguments(data, &ds, Way::Host, ME));
        assert!(host.windows(2).any(|w| w == ["--mode", "link"]));
        assert!(
            host.windows(2)
                .any(|w| w == ["--option", "melonds_mac_address_mode=from-username"])
        );
        assert!(host.iter().any(|a| a == "--save-dir"));
        let players = host
            .iter()
            .position(|a| a == "--players")
            .map(|i| host[i + 1].clone());
        assert_eq!(players.as_deref(), Some("4"));
    }

    #[test]
    fn a_switch_game_is_shared_from_ryubings_window() {
        let data = Path::new("data");
        let kart = Game {
            path: PathBuf::from("games").join("Kart.nsp"),
            title: "Kart".into(),
            console: Console::Switch,
            together: Together::Lan,
            ..game()
        };
        let program = Path::new("ryujinx").join("Ryujinx.exe");
        let content = Content {
            version: 0x30000,
            version_name: Some("3.0.3".into()),
            addons: Vec::new(),
        };
        let args = text(&share_program_arguments(
            data,
            &kart,
            Some(&content),
            Program {
                path: &program,
                arguments: vec![
                    "--root-data-dir".into(),
                    "switch".into(),
                    kart.path.clone().into(),
                ],
                pads: None,
            },
            ME,
        ));
        assert_eq!(&args[..3], ["--host", "--mode", "share"]);
        assert!(args.windows(2).any(|w| w == ["--players", "4"]));
        assert!(args.windows(2).any(|w| w == ["--console", "switch"]));
        assert!(!args.iter().any(|a| a == "--core"));
        // Told to the room, before the program's own arguments.
        let told = args.iter().position(|a| a == "--content");
        assert!(told < args.iter().position(|a| a == "--external"), "{args:?}");
        assert!(
            told.is_some_and(|at| args[at + 1].contains("\"version_name\":\"3.0.3\"")),
            "{args:?}"
        );
        let program = program.to_string_lossy().into_owned();
        let tail = ["--external", program.as_str(), "--", "--root-data-dir", "switch"];
        assert_eq!(&args[args.len() - 6..args.len() - 1], tail);
        assert!(args[args.len() - 1].ends_with("Kart.nsp"));
    }

    #[cfg(windows)]
    #[test]
    fn a_switch_2_game_is_shared_from_lichii_with_a_port_for_the_controllers() {
        let game = Game {
            path: PathBuf::from("Kart.nup"),
            console: Console::Switch2,
            together: Console::Switch2.together(),
            ..game()
        };
        let args = text(&share_program_arguments(
            Path::new("data"),
            &game,
            None,
            Program {
                path: Path::new("lichii.exe"),
                arguments: vec!["Kart.nup".into()],
                pads: Some(40_123),
            },
            ME,
        ));
        assert!(args.windows(2).any(|w| w == ["--external-pads", "40123"]));
        assert!(args.windows(2).any(|w| w == ["--players", "4"]));
        assert_eq!(
            args[args.len() - 4..],
            ["--external", "lichii.exe", "--", "Kart.nup"]
        );
        assert!(args.windows(2).any(|w| w == ["--console", "nsw2"]));
        // A Switch game in Lichii does not offer friends their own Ryubing.
        let picked = Game {
            console: Console::Switch,
            lichii: true,
            ..game
        };
        let program = Program {
            path: Path::new("lichii.exe"),
            arguments: Vec::new(),
            pads: Some(40_123),
        };
        let args = text(&share_program_arguments(
            Path::new("data"),
            &picked,
            None,
            program,
            ME,
        ));
        assert!(!args.iter().any(|a| a == "--console"));
        assert!(args.windows(2).any(|w| w == ["--players", "4"]));
    }

    #[test]
    fn a_room_takes_the_games_players_not_the_consoles() {
        let data = Path::new("data");
        let players = |game: &Game, way| {
            let args = text(&arguments(data, game, way, ME));
            args.iter()
                .position(|a| a == "--players")
                .map(|i| args[i + 1].clone())
        };
        let contra = Game {
            title: "Contra".into(),
            players: Players::of(Console::Nes, "Contra (USA)", None),
            console: Console::Nes,
            ..game()
        };
        assert_eq!(players(&contra, Way::Host).as_deref(), Some("2"));
        assert_eq!(players(&contra, Way::Share).as_deref(), Some("2"));
        // A game for one still opens a room with a seat for a friend to watch.
        let one = Game {
            players: Players::of(Console::Nes, "Duck Hunt (World)", None),
            ..contra.clone()
        };
        assert_eq!(one.max_players(), 1);
        assert_eq!(players(&one, Way::Share).as_deref(), Some("2"));
        // What the user set wins.
        let mut chosen = contra;
        chosen.players.choose(Some(4), Console::Nes);
        assert_eq!(players(&chosen, Way::Host).as_deref(), Some("4"));
    }

    #[test]
    fn exit_codes_say_why_the_player_stopped() {
        assert_eq!(Stopped::from_code(Some(0)), Stopped::Done);
        assert_eq!(Stopped::from_code(Some(14)), Stopped::Started);
        assert_eq!(Stopped::from_code(Some(1)), Stopped::Failed);
        assert_eq!(Stopped::from_code(None), Stopped::Failed);
    }

    #[test]
    fn gba_games_play_together_on_the_builtin_link() {
        let data = Path::new("data");
        let kirby = Game {
            console: Console::Gba,
            ..game()
        };
        let core = |game: &Game, way| text(&arguments(data, game, way, ME))[1].clone();
        assert_eq!(core(&kirby, Way::Host), BUILTIN_GBA_LINK);
        assert_eq!(core(&kirby, Way::Join([10, 88, 0, 5].into())), BUILTIN_GBA_LINK);
        assert_ne!(core(&kirby, Way::Alone), BUILTIN_GBA_LINK);
    }
}
