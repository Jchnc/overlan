//! Links from one folder to another, which programs follow without noticing.
//!
//! - Lichii keeps everything the player has (saves, settings, installed files)
//!   in a folder `user` beside its program when there is one. Its program
//!   lives in a folder that every update and every removal deletes, so nothing
//!   real may be in there: `user` leads to a folder under Overlan's data
//!   ([`ensure`]).
//! - A game kept as a folder is added to the library without copying its
//!   hundreds of thousands of files ([`make`]).
//!
//! Deleting a link leaves what it leads to alone. On Windows it is a junction,
//! which needs no rights.

use std::fs;
use std::io;
use std::path::Path;

/// Makes `link` lead to `target` (an existing folder), and leaves it when it
/// already does.
pub(super) fn ensure(link: &Path, target: &Path) -> io::Result<()> {
    match fs::symlink_metadata(link) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
        Ok(_) if fs::read_link(link).is_ok() => {
            if leads_to(link, target) {
                return Ok(());
            }
            // One that leads elsewhere (the data folder moved): only the link
            // goes.
            fs::remove_dir(link).or_else(|_| fs::remove_file(link))?;
        }
        // A real folder: Lichii was started by hand before Overlan linked it.
        // What it saved is the player's, so it is never deleted: it becomes
        // the data folder when that is still empty.
        Ok(_) => {
            fs::remove_dir(link).or_else(|_| {
                fs::remove_dir(target).map_err(|error| {
                    io::Error::new(error.kind(), format!("{} has files of its own", link.display()))
                })?;
                fs::rename(link, target)
            })?;
        }
    }
    make(link, target)
}

/// Whether both are the same folder.
pub(crate) fn leads_to(link: &Path, target: &Path) -> bool {
    match (link.canonicalize(), target.canonicalize()) {
        (Ok(link), Ok(target)) => link == target,
        _ => false,
    }
}

/// Makes `link`, which is not there yet, lead to the folder `target`.
#[cfg(not(windows))]
pub(crate) fn make(link: &Path, target: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(std::path::absolute(target)?, link)
}

/// Makes `link`, which is not there yet, lead to the folder `target`.
#[cfg(windows)]
#[allow(unsafe_code)] // The system has no safe call for junctions.
pub(crate) fn make(link: &Path, target: &Path) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle as _;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            device: *mut c_void,
            code: u32,
            input: *const c_void,
            input_len: u32,
            output: *mut c_void,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;

    let target: Vec<u16> = std::path::absolute(target)?.as_os_str().encode_wide().collect();
    let long: Vec<u16> = r"\\?\".encode_utf16().collect();
    let point = junction_to(target.strip_prefix(&long[..]).unwrap_or(&target))?;
    fs::create_dir(link)?;
    let made = (|| {
        let folder = fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(link)?;
        let mut returned = 0u32;
        // SAFETY: an open folder of ours; the input is a whole buffer of the
        // length given, only read during the call; nothing is written back
        // but the count, into a number of ours.
        let done = unsafe {
            DeviceIoControl(
                folder.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                point.as_ptr().cast(),
                u32::try_from(point.len()).map_err(io::Error::other)?,
                std::ptr::null_mut(),
                0,
                &raw mut returned,
                std::ptr::null_mut(),
            )
        };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if made.is_err() {
        let _ = fs::remove_dir(link);
    }
    made
}

/// What makes a folder a junction to `target` (a `REPARSE_DATA_BUFFER`): its
/// tag, the lengths, and the path twice, for the system and for people.
#[cfg(windows)]
fn junction_to(target: &[u16]) -> io::Result<Vec<u8>> {
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    let mut system: Vec<u16> = r"\??\".encode_utf16().collect();
    system.extend(target);
    let bytes = |units: usize| {
        u16::try_from(units * 2).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path too long"))
    };
    // Each path ends in a zero that its length leaves out.
    let paths = bytes(system.len() + 1 + target.len() + 1)?;
    let mut out = Vec::new();
    out.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    for number in [
        paths
            .checked_add(8)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a path too long"))?,
        0,
        0,
        bytes(system.len())?,
        bytes(system.len() + 1)?,
        bytes(target.len())?,
    ] {
        out.extend(number.to_le_bytes());
    }
    for unit in system.iter().chain(&[0]).chain(target).chain(&[0]) {
        out.extend(unit.to_le_bytes());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("overlan link {name} \u{f1}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("{error}"));
        dir
    }

    #[test]
    fn deleting_the_programs_folder_leaves_the_players_files() -> io::Result<()> {
        let dir = temp("delete");
        let (program, data) = (dir.join("program"), dir.join("data"));
        fs::create_dir_all(&program)?;
        fs::create_dir_all(&data)?;
        let link = program.join("user");
        ensure(&link, &data)?;
        fs::write(link.join("save"), b"mine")?;
        assert_eq!(fs::read(data.join("save"))?, b"mine", "written through the link");
        ensure(&link, &data)?;
        // As an update and a removal do.
        fs::remove_dir_all(&program)?;
        assert_eq!(fs::read(data.join("save"))?, b"mine");
        fs::remove_dir_all(dir)
    }

    #[test]
    fn a_link_to_an_old_place_is_made_again() -> io::Result<()> {
        let dir = temp("moved");
        let (old, new, link) = (dir.join("old"), dir.join("new"), dir.join("user"));
        fs::create_dir_all(&old)?;
        fs::create_dir_all(&new)?;
        fs::write(old.join("kept"), b"x")?;
        ensure(&link, &old)?;
        ensure(&link, &new)?;
        assert!(leads_to(&link, &new));
        assert!(old.join("kept").exists());
        // The old place may be gone altogether.
        fs::remove_dir(&new)?;
        ensure(&link, &old)?;
        assert!(link.join("kept").exists());
        fs::remove_dir_all(dir)
    }

    #[test]
    fn a_real_folder_with_files_is_never_deleted() -> io::Result<()> {
        let dir = temp("real");
        let (data, link) = (dir.join("data"), dir.join("user"));
        fs::create_dir_all(&data)?;
        fs::create_dir_all(&link)?;
        fs::write(link.join("save"), b"mine")?;
        ensure(&link, &data)?;
        assert_eq!(fs::read(data.join("save"))?, b"mine", "it is the data folder now");
        assert!(leads_to(&link, &data));
        // With files on both sides neither is touched.
        fs::remove_dir(&link).or_else(|_| fs::remove_file(&link))?;
        fs::create_dir_all(&link)?;
        fs::write(link.join("save"), b"other")?;
        assert!(ensure(&link, &data).is_err());
        assert_eq!(fs::read(link.join("save"))?, b"other");
        assert_eq!(fs::read(data.join("save"))?, b"mine");
        fs::remove_dir_all(dir)
    }
}
