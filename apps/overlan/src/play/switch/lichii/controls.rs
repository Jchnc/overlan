//! Who holds which controller in Lichii.
//!
//! Lichii binds each button of each player to one device. Player 1 takes the
//! first controller connected to this PC, or the keyboard when there is none.
//! In a shared game players 2 and up are controllers read over UDP (the "DSU"
//! protocol) from Overlan Play, which holds what the friends press.
//!
//! The connected controllers come from Overlan Play (`--list-pads`): it reads
//! them with the same library Lichii does, set up the same way, so both know
//! each one by the same id.

use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::ini::Ini;

const SECTION: &str = "Controls";
/// The players Lichii has settings for (the last two are special ones).
const PLAYERS: u8 = 8;
/// What starts each line of `--list-pads` and what ends the list.
const PAD_LINE: &str = "pad ";
const LIST_END: &str = "pads-end";
/// How long listing the controllers may take.
const PATIENCE: Duration = Duration::from_secs(5);

/// The buttons of a player in the settings, the button of a controller
/// (as SDL names it) and of a DSU one. Both consoles' layouts put A on the
/// right and B at the bottom, so they carry over by position.
const BUTTONS: [(&str, &str, u32); 22] = [
    ("button_a", "b", 0x2000),
    ("button_b", "a", 0x4000),
    ("button_x", "y", 0x1000),
    ("button_y", "x", 0x8000),
    ("button_lstick", "leftstick", 0x0002),
    ("button_rstick", "rightstick", 0x0004),
    ("button_l", "leftshoulder", 0x0400),
    ("button_r", "rightshoulder", 0x0800),
    ("button_zl", "lefttrigger", 0x0100),
    ("button_zr", "righttrigger", 0x0200),
    ("button_plus", "start", 0x0008),
    ("button_minus", "back", 0x0001),
    ("button_dleft", "dpleft", 0x0080),
    ("button_dup", "dpup", 0x0010),
    ("button_dright", "dpright", 0x0020),
    ("button_ddown", "dpdown", 0x0040),
    ("button_slleft", "leftshoulder", 0x0400),
    ("button_srleft", "rightshoulder", 0x0800),
    ("button_home", "guide", 0x4_0000),
    ("button_screenshot", "misc1", 0x8_0000),
    ("button_slright", "leftshoulder", 0x0400),
    ("button_srright", "rightshoulder", 0x0800),
];
/// The sticks: the setting, SDL's axes and the DSU ones.
const STICKS: [(&str, [&str; 2], [u32; 2]); 2] = [
    ("lstick", ["leftx", "lefty"], [0, 1]),
    ("rstick", ["rightx", "righty"], [2, 3]),
];
const MOTIONS: [&str; 2] = ["motionleft", "motionright"];

/// A connected controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pad {
    /// Its id as Lichii writes it.
    guid: String,
    /// What each of SDL's buttons and axes is on it (`a` is `b0`).
    parts: Vec<(String, String)>,
}

impl Pad {
    /// Reads SDL's description of a controller:
    /// `<32 hex digits>,<name>,a:b0,dpup:h0.1,leftx:a0,…`.
    fn parse(mapping: &str) -> Option<Self> {
        let mut fields = mapping.split(',');
        let guid = fields.next()?.trim();
        if guid.len() != 32 || !guid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        // Lichii leaves out the checksum of the name (digits 4 to 7).
        let guid = format!("{}0000{}", &guid[..4], &guid[8..]).to_ascii_lowercase();
        let parts = fields
            .skip(1)
            .filter_map(|field| field.trim().split_once(':'))
            .map(|(name, part)| (name.to_owned(), part.to_owned()))
            .collect();
        Some(Self { guid, parts })
    }

    fn part(&self, name: &str) -> Option<&str> {
        self.parts
            .iter()
            .find(|(found, _)| found == name)
            .map(|(_, part)| part.as_str())
    }

    /// The binding of a button (or a trigger) of it.
    fn button(&self, name: &str) -> Option<String> {
        let part = self.part(name)?;
        let head = format!("engine:sdl,port:0,guid:{}", self.guid);
        if let Some(axis) = axis(part) {
            let invert = if part.starts_with('-') { '-' } else { '+' };
            return Some(format!("{head},axis:{axis},threshold:0.5,invert:{invert}"));
        }
        if let Some(button) = part.strip_prefix('b') {
            let button: u8 = button.parse().ok()?;
            return Some(format!("{head},button:{button}"));
        }
        let (hat, direction) = part.strip_prefix('h')?.split_once('.')?;
        let hat: u8 = hat.parse().ok()?;
        let direction = match direction {
            "1" => "up",
            "2" => "right",
            "4" => "down",
            "8" => "left",
            _ => return None,
        };
        Some(format!("{head},hat:{hat},direction:{direction}"))
    }

    fn stick(&self, names: [&str; 2]) -> Option<String> {
        let [x, y] = names.map(|name| self.part(name).and_then(axis));
        Some(format!(
            "engine:sdl,port:0,guid:{},axis_x:{},axis_y:{},offset_x:0.000000,offset_y:0.000000,invert_x:+,invert_y:+",
            self.guid, x?, y?
        ))
    }
}

/// The number of an axis (`a2`, or a half or turned one: `+a2`, `a2~`).
fn axis(part: &str) -> Option<u8> {
    part.trim_start_matches(['+', '-'])
        .trim_end_matches('~')
        .strip_prefix('a')?
        .parse()
        .ok()
}

/// The controllers connected now, as Overlan Play (`player`, with its
/// `settings` file, which has the buttons the user changed) lists them.
pub(crate) fn connected(player: &Path, settings: &Path) -> io::Result<Vec<Pad>> {
    let mut command = Command::new(player);
    command
        .arg("--list-pads")
        .arg("--settings")
        .arg(settings)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn()?;
    let output = child.stdout.take().ok_or_else(|| io::Error::other("no output"))?;
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let pads = read_list(&lines);
    let _ = child.kill();
    let _ = child.wait();
    pads
}

fn read_list(lines: &mpsc::Receiver<String>) -> io::Result<Vec<Pad>> {
    let deadline = Instant::now() + PATIENCE;
    let mut pads = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = lines
            .recv_timeout(left)
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the controller list did not end"))?;
        if line.trim() == LIST_END {
            return Ok(pads);
        }
        pads.extend(line.strip_prefix(PAD_LINE).and_then(Pad::parse));
    }
}

fn key(player: u8, name: &str) -> String {
    format!("player_{player}_{name}")
}

/// Every binding of a player in the settings.
fn bindings() -> impl Iterator<Item = &'static str> {
    BUTTONS
        .iter()
        .map(|(name, _, _)| *name)
        .chain(STICKS.iter().map(|(name, _, _)| *name))
        .chain(MOTIONS)
}

fn bind(ini: &mut Ini, player: u8, name: &str, binding: Option<&str>) {
    let key = key(player, name);
    match binding {
        Some(binding) => ini.set(SECTION, &key, binding),
        None => ini.unset(SECTION, &key),
    }
}

/// Gives player 1 a controller: the first of `pads`, or the keyboard. What
/// the user set up in Lichii for a controller that is connected stays.
pub(super) fn first_player(ini: &mut Ini, pads: &[Pad]) {
    ini.set(SECTION, &key(0, "connected"), "true");
    let current = ini
        .get(SECTION, &key(0, "button_a"))
        .unwrap_or_default()
        .to_owned();
    if pads.iter().any(|pad| current.contains(&pad.guid)) {
        return;
    }
    if let Some(pad) = pads.first() {
        for (name, sdl, _) in BUTTONS {
            bind(ini, 0, name, pad.button(sdl).as_deref());
        }
        for (name, axes, _) in STICKS {
            bind(ini, 0, name, pad.stick(axes).as_deref());
        }
        let motion = format!("engine:sdl,motion:0,port:0,guid:{}", pad.guid);
        for name in MOTIONS {
            bind(ini, 0, name, Some(&motion));
        }
    } else if !current.is_empty() && !current.contains("engine:keyboard") {
        // Its controller is not here: without bindings, the keyboard is back.
        for name in bindings() {
            bind(ini, 0, name, None);
        }
    }
}

/// The friends' controllers, held by Overlan Play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Friends {
    /// The UDP port on this PC it answers on.
    pub(crate) port: u16,
    /// The players of the game, the host included.
    pub(crate) players: u8,
}

/// 127.0.0.1, as Lichii writes the id of a DSU server.
const HERE: &str = "0000000000000000000000007f000001";
const DSU: &str = "cemuhookudp";

/// Plugs in the friends' controllers as players 2 and up, or takes those of
/// an earlier shared game out.
pub(super) fn friends(ini: &mut Ini, friends: Option<Friends>) {
    let players = friends.map_or(1, |friends| friends.players.min(PLAYERS));
    for player in 1..PLAYERS {
        if let Some(friends) = friends.filter(|_| player < players) {
            let head = format!(
                "engine:{DSU},guid:{HERE},port:{},pad:{}",
                friends.port,
                player - 1
            );
            ini.set(SECTION, &key(player, "connected"), "true");
            ini.set(SECTION, &key(player, "type"), "0");
            for (name, _, button) in BUTTONS {
                bind(ini, player, name, Some(&format!("{head},button:{button}")));
            }
            for (name, _, [x, y]) in STICKS {
                bind(ini, player, name, Some(&format!("{head},axis_x:{x},axis_y:{y}")));
            }
            for name in MOTIONS {
                bind(ini, player, name, Some(&format!("{head},motion:0")));
            }
        } else if ini
            .get(SECTION, &key(player, "button_a"))
            .is_some_and(|binding| binding.contains(DSU) && binding.contains(HERE))
        {
            ini.set(SECTION, &key(player, "connected"), "false");
            for name in bindings() {
                bind(ini, player, name, None);
            }
        }
    }
    if let Some(friends) = friends {
        ini.set(SECTION, "enable_udp_controller", "true");
        ini.set(
            SECTION,
            "udp_input_servers",
            &format!("127.0.0.1:{}", friends.port),
        );
    } else {
        ini.unset(SECTION, "enable_udp_controller");
        ini.unset(SECTION, "udp_input_servers");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As Lichii's log shows it for an Xbox controller.
    const XBOX: &str = "0300fa6732150000590a000000017801,*,a:b0,b:b1,back:b6,dpdown:h0.4,dpleft:h0.8,\
                        dpright:h0.2,dpup:h0.1,leftshoulder:b4,leftstick:b8,lefttrigger:a2,leftx:a0,lefty:a1,\
                        rightshoulder:b5,rightstick:b9,righttrigger:a5,rightx:a3,righty:a4,start:b7,x:b2,y:b3,";
    const ID: &str = "0300000032150000590a000000017801";

    fn xbox() -> Pad {
        Pad::parse(XBOX).unwrap_or_else(|| panic!("a controller"))
    }

    #[test]
    fn a_controller_is_bound_by_position_with_lichiis_id() {
        let mut ini = Ini::default();
        first_player(&mut ini, &[xbox()]);
        let bound = |name: &str| ini.get(SECTION, &key(0, name)).unwrap_or_default().to_owned();
        // A is on the right: button 1 of this one.
        assert_eq!(bound("button_a"), format!("engine:sdl,port:0,guid:{ID},button:1"));
        assert_eq!(bound("button_b"), format!("engine:sdl,port:0,guid:{ID},button:0"));
        assert!(bound("button_zr").ends_with("axis:5,threshold:0.5,invert:+"));
        assert!(bound("button_dup").ends_with("hat:0,direction:up"));
        assert!(bound("rstick").contains("axis_x:3,axis_y:4"));
        assert_eq!(bound("button_home"), "", "it has none: Lichii's own default");
        assert_eq!(bound("connected"), "true");
    }

    #[test]
    fn a_binding_of_the_users_stays_while_its_controller_is_connected() {
        let mut ini = Ini::default();
        let own = format!("engine:sdl,port:0,guid:{ID},button:9");
        ini.set(SECTION, &key(0, "button_a"), &own);
        first_player(&mut ini, &[xbox()]);
        assert_eq!(ini.get(SECTION, &key(0, "button_a")), Some(own.as_str()));
        // Unplugged: the keyboard is back.
        first_player(&mut ini, &[]);
        assert_eq!(ini.get(SECTION, &key(0, "button_a")), None);
        // Keys of the user's stay while there is no controller.
        ini.set(SECTION, &key(0, "button_a"), "engine:keyboard,code:70,toggle:0");
        first_player(&mut ini, &[]);
        assert!(ini.get(SECTION, &key(0, "button_a")).is_some());
    }

    #[test]
    fn friends_are_plugged_in_for_a_shared_game_and_out_after_it() {
        let mut ini = Ini::default();
        ini.set(SECTION, &key(5, "button_a"), "engine:keyboard,code:1");
        let before = ini.clone();
        friends(
            &mut ini,
            Some(Friends {
                port: 40_123,
                players: 4,
            }),
        );
        assert_eq!(ini.get(SECTION, "udp_input_servers"), Some("127.0.0.1:40123"));
        for (player, pad) in [(1, 0), (2, 1), (3, 2)] {
            assert_eq!(ini.get(SECTION, &key(player, "connected")), Some("true"));
            assert_eq!(
                ini.get(SECTION, &key(player, "button_a")),
                Some(format!("engine:{DSU},guid:{HERE},port:40123,pad:{pad},button:8192").as_str())
            );
        }
        assert_eq!(ini.get(SECTION, &key(4, "connected")), None, "four play");
        friends(&mut ini, None);
        assert_eq!(ini.get(SECTION, &key(2, "connected")), Some("false"));
        assert_eq!(ini.get(SECTION, &key(2, "button_a")), None);
        assert_eq!(ini.get(SECTION, "enable_udp_controller"), None);
        assert_eq!(
            ini.get(SECTION, &key(5, "button_a")),
            before.get(SECTION, &key(5, "button_a")),
            "not one of ours"
        );
    }

    #[test]
    fn the_list_of_controllers_ends_where_it_says() -> io::Result<()> {
        let (sender, lines) = mpsc::channel();
        for line in ["something else", &format!("pad {XBOX}"), "pad nonsense", LIST_END] {
            sender.send(line.to_owned()).map_err(io::Error::other)?;
        }
        assert_eq!(read_list(&lines)?, [xbox()]);
        drop(sender);
        assert!(read_list(&lines).is_err(), "cut short is not an empty list");
        Ok(())
    }
}
