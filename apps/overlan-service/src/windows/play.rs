//! Whether a game is open on this PC (`overlan-play.exe`, alone or online,
//! or Ryubing or Lichii with a Switch game): an update must never close it.

#![allow(unsafe_code)]

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

/// The programs a game runs in: the game player, and the Switch and Switch 2
/// emulators the app starts on their own for a game played with one's own
/// copy.
const GAME_EXES: [&str; 3] = ["overlan-play.exe", "Ryujinx.exe", "lichii.exe"];

/// Whether a game runs. When the programs cannot be listed, a game counts
/// as open: better a late update than a closed game.
pub(crate) fn game_open() -> bool {
    running(&GAME_EXES)
}

/// Whether a program named one of `exes` runs (true when the list cannot be
/// read).
fn running(exes: &[&str]) -> bool {
    // SAFETY: plain call; the handle is closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return true;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0),
        // SAFETY: a plain C structure for which all zeroes is valid.
        ..unsafe { std::mem::zeroed() }
    };
    let mut found = false;
    // SAFETY: `snapshot` is a live snapshot handle and `entry` is writable
    // with `dwSize` set, as both calls require.
    let mut more = unsafe { Process32FirstW(snapshot, &raw mut entry) } != 0;
    while more && !found {
        let length = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..length]);
        found = exes.iter().any(|exe| name.eq_ignore_ascii_case(exe));
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot, &raw mut entry) } != 0;
    }
    // SAFETY: the snapshot handle is owned here and closed once.
    unsafe {
        CloseHandle(snapshot);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_program_is_found_by_name() {
        let me = std::env::current_exe().unwrap_or_default();
        let name = me
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        assert!(running(&[&name]));
        assert!(running(&["no-such-program-overlan.exe", &name.to_uppercase()]));
        assert!(!running(&["no-such-program-overlan.exe"]));
    }
}
