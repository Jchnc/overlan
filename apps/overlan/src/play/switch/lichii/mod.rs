//! Preparing and starting Lichii, the Switch 2 emulator (it also runs
//! Switch games, for those the user picks it for).
//!
//! Everything Lichii keeps is in one folder under Overlan's data
//! ([`folder`]), reached through a link beside its program ([`link`]), so an
//! update or a removal of the emulator never touches saves or settings.
//! Before every start Overlan:
//!
//! - gives it the keys and system software of the user's that Overlan already
//!   has for the Switch (the system software without a second copy);
//! - sets what it owns in `config/qt-config.ini` ([`ini`]) and leaves the
//!   rest as the user left it: no questions at start or on closing, no update
//!   check, Discord status or online services, Overlan's language and volume,
//!   and who holds which controller ([`controls`]);
//! - puts the user's name on its profile;
//! - lines up the game's update and the DLCs left on ([`offer_content`]).
//!
//! Of its two programs Overlan uses `lichii.exe`: `eden-cli.exe` does not
//! read updates and DLCs from files of their own, nor the tuning for Switch 2
//! games its project ships in `nx2_switches.txt`.

mod controls;
mod ini;

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use self::ini::Ini;
use super::ryubing::write_atomic;
use super::{firmware, link};

pub(crate) use self::controls::{Friends, connected};

/// Lichii's data folder.
pub(crate) fn folder(data: &Path) -> PathBuf {
    data.join("lichii")
}

fn config_file(folder: &Path) -> PathBuf {
    folder.join("config").join("qt-config.ini")
}

/// The Switch's limit for a profile name.
const MAX_NAME_CHARS: usize = 10;

/// What Overlan sets before a start.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Prepare<'a> {
    /// The player's name, for the emulator's profile.
    pub(crate) name: &'a str,
    /// Spanish rather than English.
    pub(crate) spanish: bool,
    /// Volume, 0 to 100 (0 when muted).
    pub(crate) volume: u8,
    /// The controllers connected to this PC.
    pub(crate) pads: &'a [controls::Pad],
    /// The friends' controllers, in a shared game.
    pub(crate) friends: Option<Friends>,
    /// The files of the game's update and of the DLCs left on.
    pub(crate) content: &'a [PathBuf],
}

/// Sets Lichii (`program`) up for the next start (blocking).
pub(crate) fn prepare(program: &Path, data: &Path, settings: Prepare<'_>) -> io::Result<()> {
    let folder = folder(data);
    fs::create_dir_all(&folder)?;
    let beside = program
        .parent()
        .ok_or_else(|| io::Error::other("no program folder"))?
        .join("user");
    link::ensure(&beside, &folder)?;
    let root = super::root(data);
    hand_over_keys(&root, &folder)?;
    hand_over_firmware(&root, &folder)?;
    let content = offer_content(&folder, settings.content)?;
    let path = config_file(&folder);
    let mut ini = match fs::read(&path) {
        Ok(bytes) => Ini::parse(&String::from_utf8_lossy(&bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fresh(),
        Err(error) => return Err(error),
    };
    configure(&mut ini, settings, &content);
    fs::create_dir_all(folder.join("config"))?;
    write_atomic(&path, ini.text().as_bytes())?;
    let user = ini
        .get("System", "current_user")
        .and_then(|index| index.parse().ok())
        .unwrap_or(0);
    name_profile(&folder, user, settings.name)
}

/// The arguments that start `game`, over the whole screen when that is how
/// the user last closed Lichii.
pub(crate) fn arguments(data: &Path, game: &Path) -> Vec<OsString> {
    let full = fs::read(config_file(&folder(data))).is_ok_and(|bytes| {
        Ini::parse(&String::from_utf8_lossy(&bytes)).get("UI", "fullscreen") == Some("true")
    });
    let mut arguments: Vec<OsString> = Vec::new();
    if full {
        arguments.push("-f".into());
    }
    arguments.push(game.into());
    arguments
}

/// Starts `game` (the emulator keeps its own log, see [`log_file`]).
pub(crate) fn start(program: &Path, data: &Path, game: &Path) -> io::Result<Child> {
    let mut command = Command::new(program);
    if let Some(folder) = program.parent().filter(|f| !f.as_os_str().is_empty()) {
        command.current_dir(folder);
    }
    command
        .args(arguments(data, game))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// Lichii's log of its last run.
pub(crate) fn log_file(data: &Path) -> PathBuf {
    folder(data).join("log").join("eden_log.txt")
}

/// The settings Lichii gives itself when it has none yet (`Config::SetUpIni`),
/// which it does not when it finds the file made here, and the console docked:
/// its other mode has the screen of a handheld.
fn fresh() -> Ini {
    let mut ini = Ini::default();
    for (section, key, value) in [
        ("Renderer", "scaling_filter", "15"),
        ("Renderer", "gpu_accuracy", "0"),
        ("Renderer", "nvdec_emulation", "2"),
        ("Renderer", "async_presentation", "true"),
        ("System", "device_name", "Lichii"),
        ("System", "use_docked_mode", "1"),
    ] {
        ini.set(section, key, value);
    }
    ini
}

/// Sets what Overlan owns in the configuration.
fn configure(ini: &mut Ini, settings: Prepare<'_>, content: &[PathBuf]) {
    // Its language numbers: American English and Latin American Spanish.
    let (system, interface) = if settings.spanish {
        ("14", "es")
    } else {
        ("1", "en")
    };
    for (section, key, value) in [
        // Nothing asks or tells anything between the user and the game.
        ("UI", "firstStart", "false"),
        ("UI", "check_for_updates", "false"),
        ("UI", "enable_discord_presence", "false"),
        ("UI", "show_fullscreen_hint", "false"),
        // "Never ask": closing its window closes the game, which saves.
        ("UI", "confirmStop", "2"),
        // No online services, of its own or of others.
        ("Services", "nextendo_enabled", "false"),
        ("Services", "nextendo_sync_profile", "false"),
        ("Services", "airplane_mode", "true"),
        ("System", "language_index", system),
        ("UI", "Paths\\language", interface),
        ("Audio", "volume", &settings.volume.min(100).to_string()),
    ] {
        ini.set(section, key, value);
    }
    // Where its folders are, written out by its last run: they moved with the
    // program if that was an earlier build.
    for key in [
        "nand_directory",
        "sdmc_directory",
        "load_directory",
        "dump_directory",
        "tas_directory",
        "save_directory",
    ] {
        ini.unset("Data%20Storage", key);
    }
    let content: Vec<String> = content
        .iter()
        .map(|folder| folder.to_string_lossy().replace('\\', "/"))
        .collect();
    ini.list("UI", "Paths\\external_content_dirs", "path", &content);
    controls::first_player(ini, settings.pads);
    controls::friends(ini, settings.friends);
}

/// Copies the user's keys to where Lichii looks for them.
fn hand_over_keys(root: &Path, folder: &Path) -> io::Result<()> {
    let keys = folder.join("keys");
    fs::create_dir_all(&keys)?;
    for name in ["prod.keys", "title.keys"] {
        match fs::copy(root.join("system").join(name), keys.join(name)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// What the system software in Lichii's folder was made from.
const FIRMWARE_MARK: &str = "overlan-firmware.json";

/// Gives Lichii the system software Overlan installed for the Switch. The two
/// emulators keep the same files under other names, so it gets links to them
/// (or copies, where the disk has none). One the user installed in Lichii
/// stays until Overlan has another.
fn hand_over_firmware(root: &Path, folder: &Path) -> io::Result<()> {
    let Some(source) = firmware::files(root) else {
        return Ok(());
    };
    let mark = folder.join(FIRMWARE_MARK);
    let contents = folder.join("nand").join("system").join("Contents");
    let registered = contents.join("registered");
    if registered.is_dir() && fs::read(&mark).is_ok_and(|seen| seen == source.stamp) {
        return Ok(());
    }
    let staging = contents.join("overlan-new");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;
    for (name, file) in &source.files {
        let to = staging.join(name);
        fs::hard_link(file, &to).or_else(|_| fs::copy(file, &to).map(|_| ()))?;
    }
    if registered.exists() {
        fs::remove_dir_all(&registered)?;
    }
    fs::rename(&staging, &registered)?;
    write_atomic(&mark, &source.stamp)
}

/// The folder of links to a game's update and DLCs beside their files.
const CONTENT_FOLDER: &str = ".overlan-lichii";
/// The list of those folders, to take them away again.
const CONTENT_LIST: &str = "overlan-content.txt";

/// Lines up `files` (updates and DLCs) for Lichii and returns the folders to
/// name in its settings.
///
/// Lichii takes whole folders, with everything in them: the user's games
/// folder would bring every update there is and the DLCs that are switched
/// off. So the files wanted get a link each in a folder of their own, on
/// their disk (links do not cross disks), hidden beside them. Where a disk
/// has no links, their own folders are named instead.
fn offer_content(folder: &Path, files: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    clear_content(folder);
    let mut folders: Vec<PathBuf> = Vec::new();
    for file in files {
        let (Some(parent), Some(name)) = (file.parent(), file.file_name()) else {
            continue;
        };
        let links = parent.join(CONTENT_FOLDER);
        let known = folders.contains(&links);
        if !known {
            folders.push(links.clone());
            // Noted first: whatever happens next, it is taken away again.
            let list: Vec<String> = folders.iter().map(|f| f.to_string_lossy().into_owned()).collect();
            write_atomic(&folder.join(CONTENT_LIST), list.join("\n").as_bytes())?;
        }
        let linked = fs::create_dir_all(&links).and_then(|()| fs::hard_link(file, links.join(name)));
        if let Err(error) = linked {
            tracing::info!(%error, "no links on this disk: Lichii reads the update's own folder");
            if !folders.iter().any(|f| f == parent) {
                folders.push(parent.to_path_buf());
            }
        }
    }
    folders.retain(|f| f.is_dir());
    Ok(folders)
}

/// Takes the links of the last game away. While they are there, a file the
/// user deletes would still take its space.
pub(crate) fn clear_content(folder: &Path) {
    let list = folder.join(CONTENT_LIST);
    let Ok(text) = fs::read_to_string(&list) else {
        return;
    };
    for links in text.lines().map(Path::new) {
        if links.file_name().is_some_and(|name| name == CONTENT_FOLDER)
            && let Err(error) = fs::remove_dir_all(links)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "cannot take the links to a game's update away");
            return;
        }
    }
    let _ = fs::remove_file(list);
}

/// The size of the profiles file and of its parts.
const PROFILES_LEN: usize = 0x650;
const PROFILE_LEN: usize = 0xC8;
const PROFILES_AT: usize = 0x10;
const PROFILES: usize = 8;
const PROFILE_NAME: std::ops::Range<usize> = 0x28..0x48;

/// Puts the player's name on profile `index` (games show it), making the
/// first one when there is none.
fn name_profile(folder: &Path, index: usize, name: &str) -> io::Result<()> {
    let name: String = name.trim().chars().take(MAX_NAME_CHARS).collect();
    let name = name.trim_end();
    if name.is_empty() {
        return Ok(());
    }
    let avatars = folder
        .join("nand")
        .join("system")
        .join("save")
        .join("8000000000000010")
        .join("su")
        .join("avators");
    let path = avatars.join("profiles.dat");
    let mut profiles = match fs::read(&path) {
        Ok(bytes) if bytes.len() == PROFILES_LEN => bytes,
        // Not a file this knows: Lichii's own business.
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => vec![0u8; PROFILES_LEN],
        Err(error) => return Err(error),
    };
    let at = |index: usize| PROFILES_AT + index * PROFILE_LEN;
    let exists = |profiles: &[u8], index: usize| profiles[at(index)..at(index) + 16].iter().any(|&b| b != 0);
    let index = if index < PROFILES && exists(&profiles, index) {
        index
    } else {
        0
    };
    if !exists(&profiles, index) {
        let id: [u8; 16] = new_id();
        profiles[at(index)..at(index) + 16].copy_from_slice(&id);
        profiles[at(index) + 16..at(index) + 32].copy_from_slice(&id);
    }
    let field = &mut profiles[at(index) + PROFILE_NAME.start..at(index) + PROFILE_NAME.end];
    let mut wanted = [0u8; PROFILE_NAME.end - PROFILE_NAME.start];
    // Ten characters are 40 bytes at most, one zero has to follow: cut
    // between characters.
    let mut end = name.len().min(wanted.len() - 1);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    wanted[..end].copy_from_slice(&name.as_bytes()[..end]);
    if *field == wanted {
        return Ok(());
    }
    field.copy_from_slice(&wanted);
    fs::create_dir_all(&avatars)?;
    write_atomic(&path, &profiles)
}

/// An id for a new profile: it only has to differ from the user's others.
fn new_id() -> [u8; 16] {
    use std::hash::{BuildHasher as _, Hasher as _};
    let mut id = [0u8; 16];
    for half in id.as_chunks_mut::<8>().0 {
        // Each state is seeded at random by the standard library.
        let random = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        *half = random.max(1).to_le_bytes();
    }
    id
}

/// A free UDP port on this PC for the friends' controllers. Lichii has to be
/// told before Overlan Play opens it.
pub(crate) fn free_port() -> io::Result<u16> {
    let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    Ok(socket.local_addr()?.port())
}

/// Microsoft's C++ libraries that Lichii needs and brings only as an
/// installer.
#[cfg(windows)]
const RUNTIME: [&str; 4] = [
    "msvcp140.dll",
    "msvcp140_atomic_wait.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
];

/// The installer of those libraries, when this PC lacks any of them: without
/// them Windows does not start Lichii.
pub(crate) fn missing_runtime(program: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let system = PathBuf::from(std::env::var_os("SystemRoot")?).join("System32");
        if RUNTIME.iter().any(|library| !system.join(library).is_file()) {
            return Some(program.with_file_name("vc_redist.x64.exe")).filter(|setup| setup.is_file());
        }
    }
    let _ = program;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: Prepare<'static> = Prepare {
        name: "Ana Lucia Torres",
        spanish: true,
        volume: 80,
        pads: &[],
        friends: None,
        content: &[],
    };

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("overlan-lichii-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("{error}"));
        dir
    }

    /// A data folder with a made-up emulator in it.
    fn installed(name: &str) -> io::Result<(PathBuf, PathBuf)> {
        let data = temp(name);
        let program = data.join("components").join("lichii-build").join("lichii.exe");
        fs::create_dir_all(program.parent().unwrap_or(&data))?;
        fs::write(&program, b"")?;
        Ok((data, program))
    }

    #[test]
    fn it_starts_quietly_in_overlans_language_and_volume() {
        let mut ini = fresh();
        configure(&mut ini, ME, &[PathBuf::from(r"D:\Games\.overlan-lichii")]);
        for (section, key, value) in [
            ("UI", "firstStart", "false"),
            ("UI", "check_for_updates", "false"),
            ("UI", "enable_discord_presence", "false"),
            ("UI", "confirmStop", "2"),
            ("Services", "nextendo_enabled", "false"),
            ("System", "language_index", "14"),
            ("Audio", "volume", "80"),
            ("System", "use_docked_mode", "1"),
        ] {
            assert_eq!(ini.get(section, key), Some(value), "{key}");
            assert_eq!(ini.get(section, &format!("{key}\\default")), Some("false"));
        }
        assert_eq!(
            ini.get("UI", "Paths\\external_content_dirs\\1\\path"),
            Some("D:/Games/.overlan-lichii")
        );
    }

    #[test]
    fn the_users_own_settings_stay() {
        let own = "[Renderer]\nresolution_setup\\default=false\nresolution_setup=6\n[System]\n\
                   use_docked_mode\\default=false\nuse_docked_mode=0\n[Data%20Storage]\n\
                   nand_directory\\default=true\nnand_directory=C:/old/build/user/nand\n";
        let mut ini = Ini::parse(own);
        configure(&mut ini, ME, &[]);
        assert_eq!(ini.get("Renderer", "resolution_setup"), Some("6"));
        assert_eq!(ini.get("System", "use_docked_mode"), Some("0"));
        assert_eq!(
            ini.get("Data%20Storage", "nand_directory"),
            None,
            "an earlier build's"
        );
    }

    #[test]
    fn the_players_files_outlive_the_emulators_folder() -> io::Result<()> {
        let (data, program) = installed("outlive")?;
        prepare(&program, &data, ME)?;
        let beside = program.with_file_name("user");
        assert!(beside.join("config").join("qt-config.ini").is_file());
        fs::create_dir_all(beside.join("nand"))?;
        fs::write(beside.join("nand").join("save"), b"mine")?;
        fs::remove_dir_all(program.parent().unwrap_or(&data))?;
        assert_eq!(fs::read(folder(&data).join("nand").join("save"))?, b"mine");
        // The next build finds it all.
        let next = data.join("components").join("lichii-next").join("lichii.exe");
        fs::create_dir_all(next.parent().unwrap_or(&data))?;
        fs::write(&next, b"")?;
        prepare(&next, &data, ME)?;
        assert_eq!(
            fs::read(next.with_file_name("user").join("nand").join("save"))?,
            b"mine"
        );
        fs::remove_dir_all(data)
    }

    #[test]
    fn it_gets_the_switchs_keys_and_system_software() -> io::Result<()> {
        let (data, program) = installed("files")?;
        let root = super::super::root(&data);
        fs::create_dir_all(root.join("system"))?;
        fs::write(root.join("system").join("prod.keys"), b"made_up = 00\n")?;
        let system = root
            .join("bis")
            .join("system")
            .join("Contents")
            .join("registered");
        let nca = "0123456789abcdef0123456789abcdef.nca";
        fs::create_dir_all(system.join(nca))?;
        fs::write(system.join(nca).join("00"), b"one")?;
        fs::write(root.join(FIRMWARE_MARK), b"first")?;
        prepare(&program, &data, ME)?;
        let mine = folder(&data);
        assert_eq!(fs::read(mine.join("keys").join("prod.keys"))?, b"made_up = 00\n");
        let theirs = mine
            .join("nand")
            .join("system")
            .join("Contents")
            .join("registered");
        assert_eq!(fs::read(theirs.join(nca))?, b"one");
        // Untouched while Overlan's is the same, replaced when it changes.
        fs::write(theirs.join("kept"), b"")?;
        prepare(&program, &data, ME)?;
        assert!(theirs.join("kept").exists());
        fs::write(root.join(FIRMWARE_MARK), b"second")?;
        prepare(&program, &data, ME)?;
        assert!(!theirs.join("kept").exists() && theirs.join(nca).exists());
        assert_eq!(
            fs::read(system.join(nca).join("00"))?,
            b"one",
            "the Switch's own stays"
        );
        fs::remove_dir_all(data)
    }

    #[test]
    fn only_the_files_wanted_are_offered_and_then_taken_away() -> io::Result<()> {
        let dir = temp("content");
        let games = dir.join("games");
        fs::create_dir_all(&games)?;
        for name in ["update.nsp", "dlc on.nsp", "dlc off.nsp"] {
            fs::write(games.join(name), name)?;
        }
        let folders = offer_content(&dir, &[games.join("update.nsp"), games.join("dlc on.nsp")])?;
        assert_eq!(folders, [games.join(CONTENT_FOLDER)]);
        let mut names: Vec<_> = fs::read_dir(&folders[0])?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["dlc on.nsp", "update.nsp"]);
        clear_content(&dir);
        assert!(!folders[0].exists());
        assert_eq!(
            fs::read(games.join("update.nsp"))?,
            b"update.nsp",
            "only the link goes"
        );
        // A list that was tampered with takes nothing else away.
        fs::write(dir.join(CONTENT_LIST), games.to_string_lossy().as_bytes())?;
        clear_content(&dir);
        assert!(games.join("update.nsp").exists());
        fs::remove_dir_all(dir)
    }

    #[test]
    fn the_profile_takes_the_players_name() -> io::Result<()> {
        let dir = temp("profile");
        name_profile(&dir, 0, "Ana Lucia Torres")?;
        let path = dir.join("nand/system/save/8000000000000010/su/avators/profiles.dat");
        let first = fs::read(&path)?;
        assert_eq!(first.len(), PROFILES_LEN);
        assert_eq!(&first[0x38..0x42], b"Ana Lucia\0");
        assert_ne!(first[0x10..0x20], [0u8; 16]);
        assert_eq!(first[0x10..0x20], first[0x20..0x30]);
        name_profile(
            &dir,
            0,
            "\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}\u{1f600}",
        )?;
        let second = fs::read(&path)?;
        assert_eq!(
            second[0x10..0x30],
            first[0x10..0x30],
            "the same profile, so its saves"
        );
        assert!(
            std::str::from_utf8(&second[0x38..0x58]).is_ok(),
            "cut between characters"
        );
        assert_eq!(second[0x57], 0);
        // One that Lichii made another way is left alone.
        fs::write(&path, b"short")?;
        name_profile(&dir, 0, "Ana")?;
        assert_eq!(fs::read(&path)?, b"short");
        fs::remove_dir_all(dir)
    }

    #[test]
    fn the_whole_screen_is_used_when_it_was_last_time() -> io::Result<()> {
        let data = temp("full");
        let game = Path::new("Kart.nsp");
        assert_eq!(arguments(&data, game), ["Kart.nsp"]);
        fs::create_dir_all(folder(&data).join("config"))?;
        fs::write(
            config_file(&folder(&data)),
            "[UI]\nfullscreen\\default=false\nfullscreen=true\n",
        )?;
        assert_eq!(arguments(&data, game), ["-f", "Kart.nsp"]);
        fs::remove_dir_all(data)
    }

    /// Prepares the real Lichii installed in `OVERLAN_TEST_DATA` for a shared
    /// game with friends' controllers on `OVERLAN_TEST_PORT` (alone without
    /// it), with the controllers `OVERLAN_PLAY` lists.
    #[test]
    #[ignore = "needs Lichii installed"]
    #[allow(clippy::print_stdout)] // a report for the person running it
    fn real_prepare() -> io::Result<()> {
        let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let Some(data) = var("OVERLAN_TEST_DATA") else {
            panic!("set OVERLAN_TEST_DATA");
        };
        let program = crate::play::components::program(&data, crate::play::catalog::Console::Switch2)
            .ok_or_else(|| io::Error::other("not installed"))?;
        println!("runtime installer needed: {:?}", missing_runtime(&program));
        let pads = var("OVERLAN_PLAY").map_or_else(
            || Ok(Vec::new()),
            |player| connected(&player, &data.join("none.json")),
        )?;
        println!("controllers: {pads:?}");
        let port = std::env::var("OVERLAN_TEST_PORT")
            .ok()
            .and_then(|port| port.parse().ok());
        prepare(
            &program,
            &data,
            Prepare {
                pads: &pads,
                friends: port.map(|port| Friends { port, players: 4 }),
                volume: 0,
                ..ME
            },
        )?;
        println!("{}", program.display());
        Ok(())
    }
}
