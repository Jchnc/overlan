//! The Switch system software ("firmware") the emulator runs games on, from
//! the `.zip` of NCAs the user dumped from their console.
//!
//! Installing copies every `<id>.nca` (or `<id>.nca/00`) of the zip to
//! `bis/system/Contents/registered/<id>.nca/00`, as Ryubing's own installer
//! does (`ContentManager.InstallFromZip`), through a temporary folder so a
//! half-finished copy never replaces a working one. Before that, every NCA
//! header is read with the user's keys: the newest generation they need
//! must be one the keys have, or the emulator could not start.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::keys::Keys;
use super::nca::{self, HEADER_LEN};

/// A real system update has a couple of hundred NCAs.
const MIN_NCAS: usize = 20;
const MAX_ENTRIES: usize = 4096;
/// What Overlan notes about the installed firmware.
const INFO: &str = "overlan-firmware.json";

/// The installed firmware.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Firmware {
    /// The version, as read from the file's name ("23.0.1"), if it says.
    pub(crate) version: Option<String>,
    /// The newest key generation its files need.
    pub(crate) generation: u8,
    /// The file it came from and its size, to skip copying it again.
    source: String,
    size: u64,
}

/// Why a firmware could not be installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirmwareError {
    /// The file is not a Switch system update.
    NotFirmware,
    /// The keys cannot open it: they are older than it.
    KeysTooOld {
        /// The newest generation the firmware needs.
        needed: u8,
        /// The newest the keys have.
        have: u8,
    },
    /// The keys' header key does not open it (keys of another console
    /// family, or a damaged file).
    WrongKeys,
    Disk,
}

fn contents(root: &Path) -> PathBuf {
    root.join("bis").join("system").join("Contents")
}

/// The firmware in place, if any.
pub(crate) fn installed(root: &Path) -> Option<Firmware> {
    let registered = contents(root).join("registered");
    let has_files = fs::read_dir(&registered).is_ok_and(|mut entries| entries.next().is_some());
    if !has_files {
        return None;
    }
    let text = fs::read_to_string(root.join(INFO)).ok()?;
    serde_json::from_str(&text).ok()
}

/// The installed firmware's files, for an emulator that keeps them its own
/// way.
pub(crate) struct Files {
    /// The name (`<id>.nca`) and the file of each.
    pub(crate) files: Vec<(OsString, PathBuf)>,
    /// Which firmware they are: it changes when another is installed.
    pub(crate) stamp: Vec<u8>,
}

/// The files of the firmware in place, if any.
pub(crate) fn files(root: &Path) -> Option<Files> {
    let stamp = fs::read(root.join(INFO)).ok()?;
    let files: Vec<_> = fs::read_dir(contents(root).join("registered"))
        .ok()?
        .flatten()
        .map(|entry| (entry.file_name(), entry.path().join("00")))
        .filter(|(_, file)| file.is_file())
        .collect();
    (!files.is_empty()).then_some(Files { files, stamp })
}

/// The NCA files of a firmware zip: (entry index, NCA name).
fn ncas(zip: &mut zip::ZipArchive<File>) -> Vec<(usize, String)> {
    (0..zip.len().min(MAX_ENTRIES))
        .filter_map(|index| {
            let entry = zip.by_index(index).ok()?;
            if !entry.is_file() {
                return None;
            }
            nca_name(entry.name()).map(|name| (index, name))
        })
        .collect()
}

/// The name an entry is installed under, as Ryubing does it: `<id>.nca`
/// (a meta NCA drops its `.cnmt`); `<id>.nca/00` is a split one.
#[allow(clippy::case_sensitive_file_extension_comparisons)] // lowercased first
fn nca_name(entry: &str) -> Option<String> {
    let entry = entry.to_ascii_lowercase();
    if !(entry.ends_with(".nca") || entry.ends_with(".nca/00")) {
        return None;
    }
    let cleaned = entry.replace(".cnmt", "");
    let mut parts = cleaned.rsplit('/');
    let mut name = parts.next()?;
    if name == "00" {
        name = parts.next()?;
    }
    // A name of its own in the folder it is joined to: no drive, share or
    // folder on Windows either.
    (name.contains(".nca") && !name.contains("..") && !name.contains(['\\', ':'])).then(|| name.to_owned())
}

/// Whether `path` looks like a firmware zip (cheap: reads its directory).
pub(crate) fn is_firmware(path: &Path) -> bool {
    File::open(path)
        .ok()
        .and_then(|file| zip::ZipArchive::new(file).ok())
        .is_some_and(|mut zip| ncas(&mut zip).len() >= MIN_NCAS)
}

/// The version a file's name gives ("Firmware 23.0.1.zip" → "23.0.1").
fn version_in(name: &str) -> Option<String> {
    name.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map(|token| token.trim_matches('.'))
        .find(|token| {
            let parts: Vec<&str> = token.split('.').collect();
            (2..=3).contains(&parts.len()) && parts.iter().all(|p| !p.is_empty() && p.len() <= 2)
        })
        .map(str::to_owned)
}

/// Checks the firmware in `source` against `keys` and installs it (blocking).
/// Unless `older` allows it, one made for an older generation than the one in
/// place leaves that one there (and returns it).
pub(crate) fn install(
    root: &Path,
    source: &Path,
    keys: &Keys,
    older: bool,
) -> Result<Firmware, FirmwareError> {
    let header_key = keys.header_key().ok_or(FirmwareError::WrongKeys)?;
    let have = keys.newest().unwrap_or(0);
    let size = fs::metadata(source)
        .map_err(|_| FirmwareError::NotFirmware)?
        .len();
    let name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let file = File::open(source).map_err(|_| FirmwareError::NotFirmware)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| FirmwareError::NotFirmware)?;
    let files = ncas(&mut zip);
    if files.len() < MIN_NCAS {
        return Err(FirmwareError::NotFirmware);
    }

    let mut needed = 0u8;
    for (index, _) in &files {
        let mut entry = zip.by_index(*index).map_err(|_| FirmwareError::NotFirmware)?;
        let mut raw = [0u8; HEADER_LEN];
        if entry.read_exact(&mut raw).is_err() {
            continue;
        }
        match nca::header(&header_key, &raw) {
            Ok(header) => needed = needed.max(header.generation),
            Err(_) => return Err(FirmwareError::WrongKeys),
        }
    }
    if needed > have {
        return Err(FirmwareError::KeysTooOld { needed, have });
    }

    let firmware = Firmware {
        version: version_in(&name),
        generation: needed,
        source: name,
        size,
    };
    if let Some(current) = installed(root)
        && (current == firmware || (!older && current.generation > firmware.generation))
    {
        return Ok(current);
    }
    let contents = contents(root);
    let staging = contents.join("temp");
    let registered = contents.join("registered");
    let _ = fs::remove_dir_all(&staging);
    let copied = (|| -> io::Result<()> {
        for (index, name) in &files {
            let mut entry = zip.by_index(*index).map_err(io::Error::other)?;
            let folder = staging.join(name);
            fs::create_dir_all(&folder)?;
            let mut out = File::create(folder.join("00"))?;
            io::copy(&mut entry, &mut out)?;
        }
        if registered.exists() {
            fs::remove_dir_all(&registered)?;
        }
        fs::rename(&staging, &registered)?;
        let info = serde_json::to_string_pretty(&firmware).map_err(io::Error::other)?;
        fs::write(root.join(INFO), info)
    })();
    if let Err(error) = copied {
        tracing::warn!(%error, "cannot install the Switch firmware");
        let _ = fs::remove_dir_all(&staging);
        return Err(FirmwareError::Disk);
    }
    tracing::info!(version = ?firmware.version, generation = needed, "Switch firmware installed");
    Ok(firmware)
}

#[cfg(test)]
pub(super) mod tests_support {
    use std::io::Write as _;

    use super::*;

    /// A firmware zip of NCAs of `generation`, sealed with the test header
    /// key.
    pub(in crate::play::switch) fn firmware_zip(path: &Path, generation: u8) -> io::Result<()> {
        let mut writer = zip::ZipWriter::new(File::create(path)?);
        let options = zip::write::SimpleFileOptions::default();
        for n in 0..MIN_NCAS {
            writer.start_file(format!("{n:032x}.nca"), options)?;
            writer.write_all(&nca::tests::sealed(generation, 0x0100_0000_0000_0809))?;
            writer.write_all(b"rest of the file")?;
        }
        writer.finish()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::firmware_zip;
    use super::*;
    use crate::play::switch::keys::tests::SAMPLE;

    #[test]
    fn entries_are_named_as_the_emulator_expects() {
        assert_eq!(nca_name("0a1b.nca").as_deref(), Some("0a1b.nca"));
        assert_eq!(nca_name("fw/0a1b.cnmt.nca").as_deref(), Some("0a1b.nca"));
        assert_eq!(nca_name("0a1b.nca/00").as_deref(), Some("0a1b.nca"));
        assert_eq!(nca_name("readme.txt"), None);
        // Never a name that leaves the folder, on Windows too.
        assert_eq!(nca_name("c:\\x.nca"), None);
        assert_eq!(nca_name("\\\\server\\share\\y.nca"), None);
        assert_eq!(nca_name("fw/c:y.nca"), None);
        assert_eq!(nca_name("../..nca"), None);
    }

    #[test]
    fn versions_come_from_the_file_name() {
        assert_eq!(
            version_in("Firmware Switch 23.0.1.zip").as_deref(),
            Some("23.0.1")
        );
        assert_eq!(version_in("Firmware.19.0.1.zip").as_deref(), Some("19.0.1"));
        assert_eq!(version_in("firmware.zip"), None);
    }

    #[test]
    fn a_firmware_installs_only_with_keys_new_enough() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("overlan-firmware-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        let hex = overlan_lobby::to_hex(&nca::tests::KEY);
        let keys = Keys::parse(&SAMPLE.replace(
            "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
            &hex,
        ));
        let root = dir.join("switch");

        let newer = dir.join("Firmware 23.0.1.zip");
        firmware_zip(&newer, 0x16)?;
        assert!(is_firmware(&newer));
        assert_eq!(
            install(&root, &newer, &keys, true),
            Err(FirmwareError::KeysTooOld {
                needed: 0x16,
                have: 0x13
            })
        );
        assert!(installed(&root).is_none());

        let fitting = dir.join("Firmware 19.0.1.zip");
        firmware_zip(&fitting, 0x12)?;
        let firmware = install(&root, &fitting, &keys, true);
        assert_eq!(
            firmware.as_ref().ok().and_then(|f| f.version.as_deref()),
            Some("19.0.1")
        );
        assert_eq!(installed(&root).map(|f| f.generation), Some(0x12));
        let copied = contents(&root)
            .join("registered")
            .join(format!("{:032x}.nca", 3))
            .join("00");
        assert!(copied.is_file());

        let other = Keys::parse(SAMPLE);
        assert_eq!(
            install(&root, &fitting, &other, true),
            Err(FirmwareError::WrongKeys)
        );
        fs::remove_dir_all(&dir)
    }
}
