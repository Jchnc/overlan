//! Command line. Overlan starts the player with these arguments; they are
//! also handy for testing by hand.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use clap::{ArgGroup, CommandFactory, Parser, ValueEnum};
use overlan_lobby::{Content, Mode, ROOM_PORT};

use crate::i18n::Lang;
use crate::session::DEFAULT_DELAY;

/// Default local UDP port for rollback.
pub(crate) const UDP_PORT: u16 = 7310;

/// Overlan Play: plays a game alone or with friends (rollback netplay or an
/// emulated link cable).
#[derive(Debug, Clone, Parser)]
#[command(version, group(ArgGroup::new("together").args(["host", "join", "synctest"])))]
#[allow(clippy::struct_excessive_bools)] // one flag per command line switch
pub(crate) struct Args {
    /// The emulator core (libretro .dll / .so). Not needed to watch a
    /// shared screen.
    #[arg(long, required_unless_present_any = ["join", "external", "list_pads"])]
    pub(crate) core: Option<PathBuf>,

    /// The game file. Not needed to watch a shared screen.
    #[arg(long, required_unless_present_any = ["join", "list_pads"])]
    pub(crate) game: Option<PathBuf>,

    /// BIOS and other system files the core may need.
    #[arg(long)]
    pub(crate) system_dir: Option<PathBuf>,

    /// Where cartridge saves live (default: next to the game).
    #[arg(long)]
    pub(crate) save_dir: Option<PathBuf>,

    /// A specific save file to use instead of `<save dir>/<game>.srm`.
    #[arg(long)]
    pub(crate) save: Option<PathBuf>,

    /// A core option, as `key=value` (repeatable).
    #[arg(long = "option", value_parser = parse_option)]
    pub(crate) options: Vec<(String, String)>,

    /// The game's name shown to people (default: the file name).
    #[arg(long, allow_hyphen_values = true, value_parser = parse_text)]
    pub(crate) title: Option<String>,

    /// The console's short id (such as `snes`), announced in the game room.
    #[arg(long)]
    pub(crate) console: Option<String>,

    /// Open a game room and wait for a friend to join.
    #[arg(long)]
    pub(crate) host: bool,

    /// How to play together when hosting. Default: the link cable when the
    /// core has one (GBA), otherwise rollback. `lan`: every player runs their
    /// own game and the game's own network play goes over Overlan (PSP).
    #[arg(long, value_enum, requires = "host")]
    pub(crate) mode: Option<ModeArg>,

    /// Join the game room of the friend at this Overlan address (`IP` or
    /// `IP:port`).
    #[arg(long, value_parser = parse_room)]
    pub(crate) join: Option<SocketAddr>,

    /// Join by watching the host's screen, with no copy of the game: a
    /// helper the host starts plays this seat and shows its screen.
    #[arg(long, requires = "join", conflicts_with_all = ["core", "game"])]
    pub(crate) screen: bool,

    /// Plays the seat the room kept for a friend who watches the host's
    /// screen, with the token the room gave the host. Only the host's own
    /// Overlan Play starts it, with `--serve-room`, `--share-port` and
    /// `--hidden`.
    #[arg(
        long,
        hide = true,
        requires_all = ["join", "serve_room", "share_port", "hidden", "core", "game"],
        conflicts_with = "screen"
    )]
    pub(crate) proxy_token: Option<u64>,

    /// TCP port of the room where the helper shows its screen to the friend
    /// it plays for.
    #[arg(long, hide = true, requires = "proxy_token")]
    pub(crate) serve_room: Option<u16>,

    /// UDP port the helper streams its screen from.
    #[arg(long, hide = true, requires = "proxy_token")]
    pub(crate) share_port: Option<u16>,

    /// Runs without a window, sound or controls of its own (the host's
    /// helper).
    #[arg(long, hide = true, requires = "proxy_token")]
    pub(crate) hidden: bool,

    /// TCP port of the game room when hosting.
    #[arg(long, default_value_t = ROOM_PORT)]
    pub(crate) room_port: u16,

    /// Local UDP port for rollback.
    #[arg(long, default_value_t = UDP_PORT)]
    pub(crate) udp_port: u16,

    /// Frames of input delay in rollback netplay (the host's value is used).
    #[arg(long, default_value_t = DEFAULT_DELAY)]
    pub(crate) delay: usize,

    /// Players a hosted game takes at most, the host included (the
    /// self-check plays this many).
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(2..=8))]
    pub(crate) players: u8,

    /// This PC's address in the Overlan network. A PSP game's ad hoc
    /// sockets are kept to it (and the host's ad hoc server listens on it),
    /// so nothing of the game's network play leaves the Overlan network.
    #[arg(long)]
    pub(crate) address: Option<IpAddr>,

    /// This player's name, shown to the others.
    #[arg(long, default_value = "", allow_hyphen_values = true, value_parser = parse_text)]
    pub(crate) name: String,

    /// Where the player's settings (volume, shared picture quality) are
    /// kept.
    #[arg(long)]
    pub(crate) settings: Option<PathBuf>,

    /// Check that the core replays frames identically (needed for rollback
    /// netplay), with random buttons, instead of playing.
    #[arg(long)]
    pub(crate) synctest: bool,

    /// Share the window of this program instead of running a core (an
    /// emulator of its own, such as Ryubing). Its arguments follow `--`.
    #[arg(long, requires = "host", conflicts_with = "core")]
    pub(crate) external: Option<PathBuf>,

    /// The external program reads the friends' controllers from this UDP port
    /// of this PC (the DSU protocol), instead of taking Overlan's options:
    /// Lichii.
    #[arg(long, requires = "external", value_parser = clap::value_parser!(u16).range(1..))]
    pub(crate) external_pads: Option<u16>,

    /// The external program's arguments (after `--`).
    #[arg(last = true, requires = "external")]
    pub(crate) external_arguments: Vec<std::ffi::OsString>,

    /// What the shared game has on top of itself (its update and add-ons,
    /// as JSON), told to friends who ask the room: those with a copy of
    /// their own compare it with theirs.
    #[arg(long, hide = true, requires = "external", value_parser = parse_content)]
    pub(crate) content: Option<Content>,

    /// Lists the connected controllers, one `pad <SDL mapping>` per line, for
    /// an emulator that is told which one to use.
    #[arg(long, hide = true)]
    pub(crate) list_pads: bool,

    /// Runs the linked DS consoles without a window, driven by this script
    /// (a test of the DS link; see `pairtest.rs`).
    #[arg(long, hide = true)]
    pub(crate) pair_test: Option<PathBuf>,

    /// Measures input lag in frames without a window, with and without
    /// run-ahead, driven by this script (see `lagtest.rs`).
    #[arg(long, hide = true)]
    pub(crate) lag_test: Option<PathBuf>,

    /// The language of the overlay, menus and notices. Without it: the
    /// `OVERLAN_LANG` variable (Overlan sets it to the app's language),
    /// then the system's language, then English.
    #[arg(long, value_enum)]
    pub(crate) lang: Option<Lang>,
}

/// `--mode` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ModeArg {
    Rollback,
    Link,
    Share,
    Lan,
}

impl From<ModeArg> for Mode {
    fn from(mode: ModeArg) -> Self {
        match mode {
            ModeArg::Rollback => Self::Rollback,
            ModeArg::Link => Self::Link,
            ModeArg::Share => Self::Share,
            ModeArg::Lan => Self::Lan,
        }
    }
}

impl Args {
    /// Arguments with only the core and the game set: playing alone.
    pub(crate) fn bare(core: PathBuf, game: PathBuf) -> Self {
        Self {
            core: Some(core),
            game: Some(game),
            system_dir: None,
            save_dir: None,
            save: None,
            options: Vec::new(),
            title: None,
            console: None,
            host: false,
            mode: None,
            join: None,
            screen: false,
            proxy_token: None,
            serve_room: None,
            share_port: None,
            hidden: false,
            room_port: ROOM_PORT,
            udp_port: UDP_PORT,
            delay: DEFAULT_DELAY,
            players: 2,
            name: String::new(),
            address: None,
            settings: None,
            synctest: false,
            external: None,
            external_pads: None,
            external_arguments: Vec::new(),
            content: None,
            list_pads: false,
            pair_test: None,
            lag_test: None,
            lang: None,
        }
    }

    pub(crate) fn option_map(&self) -> BTreeMap<String, String> {
        self.options.iter().cloned().collect()
    }

    /// The command line of the helper that plays a seat of this host's game
    /// for a friend who watches its screen (see `session::Helpers`): the game as the
    /// host runs it, minus everything that only makes sense for the host
    /// (its room, ports, name, delay, players, settings), and the way into
    /// the room as that seat's helper.
    pub(crate) fn helper_arguments(&self, helper: &HelperLaunch<'_>) -> Vec<OsString> {
        let mut out: Vec<OsString> = Vec::new();
        let mut flag = |name: &str, value: OsString| {
            out.push(name.into());
            out.push(value);
        };
        if let Some(core) = &self.core {
            flag("--core", core.into());
        }
        if let Some(game) = &self.game {
            flag("--game", game.into());
        }
        if let Some(dir) = &self.system_dir {
            flag("--system-dir", dir.into());
        }
        if let Some(title) = &self.title {
            flag("--title", title.into());
        }
        if let Some(console) = &self.console {
            flag("--console", console.into());
        }
        if let Some(lang) = self.lang.and_then(|lang| lang.to_possible_value()) {
            flag("--lang", lang.get_name().into());
        }
        flag("--join", helper.room.to_string().into());
        flag("--proxy-token", helper.token.to_string().into());
        flag("--serve-room", helper.serve_room.to_string().into());
        flag("--share-port", helper.share_port.to_string().into());
        flag("--udp-port", helper.udp_port.to_string().into());
        flag("--name", helper.name.into());
        out.push("--hidden".into());
        out
    }
}

/// What a helper needs to know that the host's command line does not say.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HelperLaunch<'a> {
    /// The host's room, at the address the host's friends know it by: the
    /// helper's address is the one the other players are told to send to.
    pub(crate) room: SocketAddr,
    /// What the room handed out for the helper to take the seat with.
    pub(crate) token: u64,
    /// Where the helper shows its screen to the friend.
    pub(crate) serve_room: u16,
    pub(crate) share_port: u16,
    /// The helper's own UDP port for the game.
    pub(crate) udp_port: u16,
    /// The friend's name.
    pub(crate) name: &'a str,
}

/// A title or a name: anything, dashes too, but one of this program's own
/// options, which means the value itself was left out.
fn parse_text(raw: &str) -> Result<String, String> {
    let mut command = Args::command();
    command.build();
    let option = raw.strip_prefix("--");
    if option.is_some() && command.get_arguments().any(|arg| arg.get_long() == option) {
        return Err("a value is missing".to_owned());
    }
    Ok(raw.to_owned())
}

fn parse_option(raw: &str) -> Result<(String, String), String> {
    let (key, value) = raw
        .split_once('=')
        .ok_or_else(|| format!("expected key=value, got {raw:?}"))?;
    if key.trim().is_empty() {
        return Err("the option name is empty".to_owned());
    }
    Ok((key.trim().to_owned(), value.trim().to_owned()))
}

/// `--content`: the JSON the app writes.
fn parse_content(raw: &str) -> Result<Content, String> {
    serde_json::from_str(raw).map_err(|error| format!("not the game's content: {error}"))
}

/// A room address: `IP:port`, or a bare IP with the default room port.
fn parse_room(raw: &str) -> Result<SocketAddr, String> {
    raw.parse::<SocketAddr>()
        .or_else(|_| raw.parse::<IpAddr>().map(overlan_lobby::room_address))
        .map_err(|_| format!("not an IP address: {raw:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(
            ["overlan-play", "--core", "c.dll", "--game", "g.sfc"]
                .iter()
                .chain(args),
        )
    }

    #[test]
    fn a_shared_program_tells_the_games_content() {
        let args = Args::try_parse_from([
            "overlan-play",
            "--host",
            "--mode",
            "share",
            "--game",
            "Kart.nsp",
            "--content",
            r#"{"version":196608,"version_name":"3.0.3","addons":[{"id":1,"name":"Wave 1"}]}"#,
            "--external",
            "Ryujinx.exe",
            "--",
            "Kart.nsp",
        ]);
        let content = args.ok().and_then(|args| args.content);
        assert_eq!(content.as_ref().map(|c| c.version), Some(196_608));
        assert_eq!(content.map(|c| c.addons.len()), Some(1));
        // Only what reads as the content is taken.
        assert!(
            Args::try_parse_from([
                "overlan-play",
                "--host",
                "--game",
                "g",
                "--content",
                "nope",
                "--external",
                "p"
            ])
            .is_err()
        );
    }

    #[test]
    fn listing_the_controllers_needs_nothing_else() {
        assert!(Args::try_parse_from(["overlan-play", "--list-pads"]).is_ok_and(|args| args.list_pads));
        let shared = |port: &str| {
            Args::try_parse_from([
                "overlan-play",
                "--host",
                "--game",
                "g.nup",
                "--external-pads",
                port,
                "--external",
                "lichii.exe",
                "--",
                "-f",
                "g.nup",
            ])
        };
        let args = shared("40123").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(args.external_pads, Some(40_123));
        assert_eq!(args.external_arguments, ["-f", "g.nup"]);
        assert!(shared("0").is_err());
    }

    #[test]
    fn options_are_key_value_pairs() {
        assert_eq!(
            parse_option("gpsp_serial = mul_poke"),
            Ok(("gpsp_serial".into(), "mul_poke".into()))
        );
        assert!(parse_option("nothing").is_err());
        assert!(parse_option("=x").is_err());
    }

    #[test]
    fn a_room_is_an_ip_with_an_optional_port() {
        assert_eq!(
            parse_room("10.88.0.2"),
            Ok("10.88.0.2:7312".parse().unwrap_or_else(|e| panic!("{e}")))
        );
        assert_eq!(
            parse_room("10.88.0.2:9000"),
            Ok("10.88.0.2:9000".parse().unwrap_or_else(|e| panic!("{e}")))
        );
        assert!(parse_room("friend").is_err());
    }

    #[test]
    fn watching_needs_neither_core_nor_game() {
        assert!(Args::try_parse_from(["overlan-play", "--join", "10.88.0.2"]).is_ok());
        assert!(Args::try_parse_from(["overlan-play", "--host"]).is_err());
    }

    #[test]
    fn an_external_program_is_shared_without_a_core() {
        let args = Args::try_parse_from([
            "overlan-play",
            "--game",
            "Kart.nsp",
            "--host",
            "--mode",
            "share",
            "--external",
            "Ryujinx.exe",
            "--",
            "--root-data-dir",
            "switch",
            "Kart.nsp",
        ]);
        let args = args.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            args.external.as_deref(),
            Some(std::path::Path::new("Ryujinx.exe"))
        );
        assert_eq!(args.external_arguments, ["--root-data-dir", "switch", "Kart.nsp"]);
        assert!(args.core.is_none());
        // Only a host shares, and never a core and a program at once.
        assert!(Args::try_parse_from(["overlan-play", "--game", "g", "--external", "p"]).is_err());
        assert!(parse(&["--host", "--external", "p"]).is_err());
    }

    #[test]
    fn a_title_or_a_name_may_start_with_a_dash() {
        let args = parse(&["--title", "- - Mario Kart 8 Deluxe", "--name", "-Ana-", "--host"]);
        let args = args.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(args.title.as_deref(), Some("- - Mario Kart 8 Deluxe"));
        assert_eq!(args.name, "-Ana-");
        assert!(args.host);
    }

    #[test]
    fn a_title_or_a_name_does_not_take_the_next_option() {
        for bad in [
            &["--title", "--host"][..],
            &["--name", "--synctest"],
            &["--title", "--help"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    fn launch() -> HelperLaunch<'static> {
        HelperLaunch {
            room: "10.88.0.2:7312".parse().unwrap_or_else(|e| panic!("{e}")),
            token: 77,
            serve_room: 7500,
            share_port: 7502,
            udp_port: 7501,
            name: "-Akira",
        }
    }

    #[test]
    fn a_helper_runs_the_hosts_game_but_nothing_that_belongs_to_the_host() {
        let host = parse(&[
            "--host",
            "--mode",
            "rollback",
            "--room-port",
            "7400",
            "--udp-port",
            "7410",
            "--delay",
            "3",
            "--players",
            "4",
            "--name",
            "Jean",
            "--settings",
            "s.json",
            "--address",
            "10.88.0.2",
            "--system-dir",
            "sys",
            "--console",
            "snes",
            "--title",
            "- Game",
            "--option",
            "a=b",
            "--save-dir",
            "saves",
            "--save",
            "g.sav",
            "--lang",
            "es",
        ])
        .unwrap_or_else(|e| panic!("{e}"));
        let line = host.helper_arguments(&launch());
        let line: Vec<&str> = line.iter().filter_map(|a| a.to_str()).collect();
        for only_the_hosts in [
            "--host",
            "--mode",
            "--room-port",
            "--delay",
            "--players",
            "--settings",
            "--address",
            "--option",
            "--save-dir",
            "--save",
        ] {
            assert!(!line.contains(&only_the_hosts), "{only_the_hosts} in {line:?}");
        }
        let helper = Args::try_parse_from(std::iter::once("overlan-play").chain(line.iter().copied()))
            .unwrap_or_else(|e| panic!("{e}: {line:?}"));
        assert_eq!(helper.core.as_deref(), host.core.as_deref());
        assert_eq!(helper.game.as_deref(), host.game.as_deref());
        assert_eq!(helper.system_dir.as_deref(), Some(std::path::Path::new("sys")));
        assert_eq!(helper.title.as_deref(), Some("- Game"));
        assert_eq!(helper.console.as_deref(), Some("snes"));
        assert_eq!(helper.lang, Some(Lang::Es));
        // The host's name and UDP port stay the host's.
        assert_eq!(helper.name, "-Akira");
        assert_eq!(helper.udp_port, 7501);
        assert_eq!(helper.join, Some(launch().room));
        assert_eq!(
            (
                helper.proxy_token,
                helper.serve_room,
                helper.share_port,
                helper.hidden
            ),
            (Some(77), Some(7500), Some(7502), true)
        );
        assert!(!helper.host && helper.settings.is_none());
    }

    #[test]
    fn watching_a_screen_to_play_needs_a_room_and_no_game() {
        assert!(Args::try_parse_from(["overlan-play", "--join", "10.88.0.2", "--screen"]).is_ok());
        assert!(Args::try_parse_from(["overlan-play", "--screen"]).is_err());
        assert!(parse(&["--join", "10.88.0.2", "--screen"]).is_err());
    }

    #[test]
    fn a_helper_needs_everything_it_is_started_with() {
        let ok = [
            "--join",
            "10.88.0.2",
            "--proxy-token",
            "5",
            "--serve-room",
            "7500",
            "--share-port",
            "7502",
            "--hidden",
        ];
        assert!(parse(&ok).is_ok());
        for (missing, count) in [("--serve-room", 2), ("--share-port", 2), ("--hidden", 1)] {
            let mut args = ok.to_vec();
            let at = args
                .iter()
                .position(|a| *a == missing)
                .unwrap_or_else(|| panic!("{missing}"));
            args.drain(at..at + count);
            assert!(parse(&args).is_err(), "without {missing}");
        }
        assert!(parse(&["--proxy-token", "5"]).is_err());
        assert!(parse(&["--hidden"]).is_err(), "only a helper hides");
    }

    #[test]
    fn only_one_way_of_playing_at_a_time() {
        assert!(parse(&["--host", "--join", "10.88.0.2"]).is_err());
        assert!(parse(&["--host", "--synctest"]).is_err());
        assert!(parse(&["--mode", "link"]).is_err());
        assert!(parse(&["--host", "--mode", "link"]).is_ok());
        assert!(parse(&[]).is_ok());
    }
}
