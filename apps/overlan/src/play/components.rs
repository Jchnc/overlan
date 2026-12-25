//! Installed emulators ("components"), one per console.
//!
//! They live in the user's own data folder (no administrator rights
//! needed), under `<data>/components`:
//!
//! - a libretro core is the downloaded file itself, and counts as installed
//!   when it has the pinned size (its hash was checked when it was
//!   downloaded);
//! - an emulator that is a program of its own (the Switch's, the Switch
//!   2's) is unpacked from its archive into a folder named after the archive,
//!   and counts as installed when the folder holds the mark written after
//!   unpacking, with the pinned hash in it. Nothing of the user's lives in
//!   that folder: Lichii finds its data there through a link that goes with
//!   the folder while what it leads to stays (see [`super::switch::lichii`]);
//! - a core that needs files of its own in the system folder (Dolphin's
//!   `Sys`) has them unpacked into `<data>/system`, with a mark written
//!   last, and counts as installed only with both.
//!
//! Everything is written under a temporary name first, so a half-finished
//! download or unpacking never looks installed.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::catalog::{Console, Packaging, Pinned};

/// The file in an unpacked folder that says it is complete.
const COMPLETE: &str = ".overlan-complete";

/// Why installing a component failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallError {
    /// No connection, or the download failed on the way.
    Network,
    /// The file arrived different from the pinned one, or the archive
    /// could not be unpacked.
    Damaged,
    /// It could not be written to disk.
    Disk,
}

/// The folder of the components.
pub(crate) fn dir(data: &Path) -> PathBuf {
    data.join("components")
}

/// Where a console's core file is, or its emulator's folder.
pub(crate) fn core_path(data: &Path, console: Console) -> PathBuf {
    let pin = console.core().file();
    match console.core().packaging {
        Packaging::Core => dir(data).join(pin.file),
        Packaging::Program { .. } => dir(data).join(folder_name(pin.file)),
    }
}

/// The emulator program of a console that uses one, once installed; an
/// earlier build still serves while the current one downloads.
pub(crate) fn program(data: &Path, console: Console) -> Option<PathBuf> {
    let program = console.core().program()?;
    if is_installed(data, console) {
        return Some(core_path(data, console).join(program));
    }
    replaced(data, console)
        .into_iter()
        .find(|folder| folder.join(COMPLETE).is_file())
        .map(|folder| folder.join(program))
}

/// Folders of earlier builds of a console's emulator (see
/// `Packaging::Program::replaces`).
fn replaced(data: &Path, console: Console) -> Vec<PathBuf> {
    match console.core().packaging {
        Packaging::Program { replaces, .. } => replaces.iter().map(|folder| dir(data).join(folder)).collect(),
        Packaging::Core => Vec::new(),
    }
}

/// Removes what is left of earlier builds once the current one is in
/// place (an earlier build that was running while it got replaced).
pub(crate) fn tidy(data: &Path, console: Console) {
    if !is_installed(data, console) {
        return;
    }
    for old in replaced(data, console) {
        if old.exists() {
            let _ = fs::remove_dir_all(old);
        }
    }
}

/// Whether an earlier build of the console's emulator is installed: it is
/// updated on its own, without asking.
pub(crate) fn is_outdated(data: &Path, console: Console) -> bool {
    !is_installed(data, console)
        && replaced(data, console)
            .iter()
            .any(|folder| folder.join(COMPLETE).is_file())
}

/// The folder an archive is unpacked into: its name without the extension.
fn folder_name(file: &str) -> &str {
    file.strip_suffix(".tar.gz")
        .or_else(|| file.strip_suffix(".zip"))
        .unwrap_or(file)
}

/// Whether the console's emulator is installed.
pub(crate) fn is_installed(data: &Path, console: Console) -> bool {
    let pin = console.core().file();
    let path = core_path(data, console);
    let emulator = match console.core().packaging {
        Packaging::Core => fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == pin.size),
        Packaging::Program { .. } => {
            fs::read_to_string(path.join(COMPLETE)).is_ok_and(|mark| mark.trim() == pin.sha256)
        }
    };
    emulator
        && console
            .core()
            .system
            .is_none_or(|system| has_system(data, system))
}

/// The mark of a system archive unpacked into `<data>/system`.
fn system_mark(data: &Path, system: Pinned) -> PathBuf {
    data.join("system")
        .join(format!(".overlan-{}.complete", system.file))
}

fn has_system(data: &Path, system: Pinned) -> bool {
    fs::read_to_string(system_mark(data, system)).is_ok_and(|mark| mark.trim() == system.sha256)
}

/// A core's installs and removals run one at a time, so a reinstall started while a
/// removal is still deleting files waits for it instead of racing it. Consoles
/// that share a core (the GameCube and the Wii) share the lock.
static CHANGING: [Mutex<()>; Console::ALL.len()] = [const { Mutex::new(()) }; Console::ALL.len()];

fn changing(console: Console) -> MutexGuard<'static, ()> {
    let file = console.core().file().file;
    let index = Console::ALL
        .iter()
        .position(|c| c.core().file().file == file)
        .unwrap_or_default();
    CHANGING[index].lock().unwrap_or_else(PoisonError::into_inner)
}

/// Downloads and installs the console's emulator and the system files it
/// needs (blocking: run it off the UI thread).
pub(crate) fn install(data: &Path, console: Console) -> Result<(), InstallError> {
    let _one_at_a_time = changing(console);
    if let Some(system) = console.core().system
        && !has_system(data, system)
    {
        install_system(data, system)?;
    }
    install_emulator(data, console)
}

/// Downloads a system archive and unpacks it into `<data>/system`; the
/// mark is written last.
fn install_system(data: &Path, system: Pinned) -> Result<(), InstallError> {
    let folder = data.join("system");
    fs::create_dir_all(&folder).map_err(|_| InstallError::Disk)?;
    let partial = dir(data).join(format!("{}.part", system.file));
    fs::create_dir_all(dir(data)).map_err(|_| InstallError::Disk)?;
    let result = (|| {
        download(system, &partial)?;
        unzip(&partial, &folder)?;
        fs::write(system_mark(data, system), system.sha256).map_err(|_| InstallError::Disk)
    })();
    let _ = fs::remove_file(&partial);
    result
}

/// Downloads a pinned file to `to`, checking its size and hash.
fn download(pin: Pinned, to: &Path) -> Result<(), InstallError> {
    let digest = pin.digest().ok_or(InstallError::Damaged)?;
    let mut file = File::create(to).map_err(|_| InstallError::Disk)?;
    overlan_update::Client::default()
        .download_pinned(&pin.url(), pin.size, &digest, &mut file)
        .map_err(|error| {
            tracing::warn!(%error, file = pin.file, "component download failed");
            match error {
                overlan_update::Error::Mismatch => InstallError::Damaged,
                overlan_update::Error::Io(_) => InstallError::Disk,
                _ => InstallError::Network,
            }
        })?;
    file.sync_all().map_err(|_| InstallError::Disk)
}

fn install_emulator(data: &Path, console: Console) -> Result<(), InstallError> {
    let pin = console.core().file();
    let target = core_path(data, console);
    fs::create_dir_all(dir(data)).map_err(|_| InstallError::Disk)?;
    let partial = dir(data).join(format!("{}.part", pin.file));
    let result = (|| {
        download(pin, &partial)?;
        match console.core().packaging {
            Packaging::Core => fs::rename(&partial, &target).map_err(|_| InstallError::Disk),
            Packaging::Program { .. } => unpack(&partial, &target, pin),
        }
    })();
    let _ = fs::remove_file(&partial);
    if result.is_ok() {
        tracing::info!(core = pin.file, "component installed");
        for old in replaced(data, console) {
            if old.exists()
                && let Err(error) = fs::remove_dir_all(&old)
            {
                tracing::warn!(%error, folder = %old.display(), "cannot remove an earlier build");
            }
        }
    }
    result
}

/// Unpacks the downloaded archive into `target`, through a temporary
/// folder, and marks it complete.
fn unpack(archive: &Path, target: &Path, pin: Pinned) -> Result<(), InstallError> {
    let mut staging = target.as_os_str().to_owned();
    staging.push(".unpacking");
    let staging = PathBuf::from(staging);
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|_| InstallError::Disk)?;
    let result = (|| {
        extract(archive, &staging)?;
        fs::write(staging.join(COMPLETE), pin.sha256).map_err(|_| InstallError::Disk)?;
        if target.exists() {
            fs::remove_dir_all(target).map_err(|_| InstallError::Disk)?;
        }
        fs::rename(&staging, target).map_err(|_| InstallError::Disk)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

/// Unpacks a program's archive: a `.zip` on Windows.
#[cfg(windows)]
fn extract(archive: &Path, into: &Path) -> Result<(), InstallError> {
    unzip(archive, into)
}

/// Unpacks a `.zip` (names that would leave the folder are skipped).
fn unzip(archive: &Path, into: &Path) -> Result<(), InstallError> {
    let file = File::open(archive).map_err(|_| InstallError::Disk)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| InstallError::Damaged)?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(|_| InstallError::Damaged)?;
        let Some(name) = entry.enclosed_name() else {
            continue;
        };
        let path = into.join(name);
        if entry.is_dir() {
            fs::create_dir_all(&path).map_err(|_| InstallError::Disk)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|_| InstallError::Disk)?;
        }
        let mut out = File::create(&path).map_err(|_| InstallError::Disk)?;
        io::copy(&mut entry, &mut out).map_err(|_| InstallError::Damaged)?;
    }
    Ok(())
}

/// Unpacks a `.tar.gz`, keeping the files' permissions (the program must
/// stay executable); `unpack_in` refuses names that would leave the folder.
#[cfg(not(windows))]
fn extract(archive: &Path, into: &Path) -> Result<(), InstallError> {
    let file = File::open(archive).map_err(|_| InstallError::Disk)?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    for entry in tar.entries().map_err(|_| InstallError::Damaged)? {
        let mut entry = entry.map_err(|_| InstallError::Damaged)?;
        entry.unpack_in(into).map_err(|_| InstallError::Damaged)?;
    }
    Ok(())
}

/// Removes the console's emulator.
pub(crate) fn remove(data: &Path, console: Console) -> io::Result<()> {
    let _one_at_a_time = changing(console);
    let path = core_path(data, console);
    let result = match console.core().packaging {
        Packaging::Core => fs::remove_file(path),
        Packaging::Program { .. } => fs::remove_dir_all(path),
    };
    for old in replaced(data, console) {
        let _ = fs::remove_dir_all(old);
    }
    match result {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("overlan-components-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn only_a_file_of_the_pinned_size_counts_as_installed() -> io::Result<()> {
        let data = temp("installed");
        fs::create_dir_all(dir(&data))?;
        assert!(!is_installed(&data, Console::Gba));
        fs::write(core_path(&data, Console::Gba), b"half")?;
        assert!(!is_installed(&data, Console::Gba));
        let size = usize::try_from(Console::Gba.core().file().size).unwrap_or_default();
        fs::write(core_path(&data, Console::Gba), vec![0u8; size])?;
        assert!(is_installed(&data, Console::Gba));
        remove(&data, Console::Gba)?;
        assert!(!is_installed(&data, Console::Gba));
        remove(&data, Console::Gba)?; // removing twice is fine
        fs::remove_dir_all(&data)
    }

    #[test]
    fn a_program_counts_as_installed_once_marked_complete() -> io::Result<()> {
        let data = temp("program");
        let folder = core_path(&data, Console::Switch);
        assert!(!folder.to_string_lossy().ends_with(".zip"));
        fs::create_dir_all(&folder)?;
        assert!(!is_installed(&data, Console::Switch));
        assert_eq!(program(&data, Console::Switch), None);
        fs::write(folder.join(COMPLETE), "another hash")?;
        assert!(!is_installed(&data, Console::Switch));
        fs::write(folder.join(COMPLETE), Console::Switch.core().file().sha256)?;
        assert!(is_installed(&data, Console::Switch));
        assert!(program(&data, Console::Switch).is_some_and(|p| p.starts_with(&folder)));
        remove(&data, Console::Switch)?;
        assert!(!is_installed(&data, Console::Switch));
        fs::remove_dir_all(&data)
    }

    /// Downloads the Switch 2's emulator for real, into the folder in
    /// `OVERLAN_TEST_DATA`.
    #[cfg(windows)]
    #[test]
    #[ignore = "downloads 100 MB"]
    fn real_install() {
        let Some(data) = std::env::var_os("OVERLAN_TEST_DATA").map(PathBuf::from) else {
            panic!("set OVERLAN_TEST_DATA");
        };
        assert_eq!(install(&data, Console::Switch2), Ok(()));
        assert!(is_installed(&data, Console::Switch2));
        assert!(program(&data, Console::Switch2).is_some_and(|program| program.is_file()));
    }

    #[test]
    fn an_earlier_build_serves_until_the_new_one_is_in_place() -> io::Result<()> {
        let data = temp("outdated");
        let Some(old) = replaced(&data, Console::Switch).into_iter().next() else {
            return Ok(());
        };
        assert!(!is_outdated(&data, Console::Switch));
        fs::create_dir_all(&old)?;
        fs::write(old.join(COMPLETE), "the earlier build's hash")?;
        assert!(is_outdated(&data, Console::Switch));
        assert!(program(&data, Console::Switch).is_some_and(|p| p.starts_with(&old)));
        // Nothing is tidied away before the new build is in place.
        tidy(&data, Console::Switch);
        assert!(old.exists());
        let folder = core_path(&data, Console::Switch);
        assert_ne!(folder, old);
        fs::create_dir_all(&folder)?;
        fs::write(folder.join(COMPLETE), Console::Switch.core().file().sha256)?;
        assert!(!is_outdated(&data, Console::Switch));
        assert!(program(&data, Console::Switch).is_some_and(|p| p.starts_with(&folder)));
        tidy(&data, Console::Switch);
        assert!(!old.exists());
        fs::remove_dir_all(&data)
    }

    #[test]
    fn a_core_with_system_files_needs_both() -> io::Result<()> {
        let data = temp("system");
        fs::create_dir_all(dir(&data))?;
        let core = Console::GameCube.core();
        let size = usize::try_from(core.file().size).unwrap_or_default();
        fs::write(core_path(&data, Console::GameCube), vec![0u8; size])?;
        assert!(!is_installed(&data, Console::GameCube), "no Sys folder yet");
        let system = core.system.unwrap_or_else(|| unreachable!());
        fs::create_dir_all(data.join("system"))?;
        fs::write(system_mark(&data, system), system.sha256)?;
        assert!(is_installed(&data, Console::GameCube));
        fs::remove_dir_all(&data)
    }

    #[test]
    fn archives_unpack_into_a_folder_named_after_them() {
        assert_eq!(folder_name("ryujinx-1.4.0-win_x64.zip"), "ryujinx-1.4.0-win_x64");
        assert_eq!(
            folder_name("ryujinx-1.4.0-linux_x64.tar.gz"),
            "ryujinx-1.4.0-linux_x64"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_zip_unpacks_and_is_marked_complete() -> io::Result<()> {
        use std::io::Write as _;
        let root = temp("unpack");
        fs::create_dir_all(&root)?;
        let archive = root.join("emu.zip");
        let mut writer = zip::ZipWriter::new(File::create(&archive)?);
        let options = zip::write::SimpleFileOptions::default();
        writer.add_directory("publish/", options)?;
        writer.start_file("publish/Emu.exe", options)?;
        writer.write_all(b"program")?;
        writer.start_file("../escape.txt", options)?;
        writer.write_all(b"no")?;
        writer.finish()?;
        let pin = Pinned {
            file: "emu.zip",
            source: None,
            size: 1,
            sha256: "abc",
        };
        let target = root.join("emu");
        assert_eq!(unpack(&archive, &target, pin), Ok(()));
        assert_eq!(fs::read(target.join("publish").join("Emu.exe"))?, b"program");
        assert_eq!(fs::read_to_string(target.join(COMPLETE))?, "abc");
        assert!(!root.join("escape.txt").exists());
        fs::remove_dir_all(&root)
    }
}
