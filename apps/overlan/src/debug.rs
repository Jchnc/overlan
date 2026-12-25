//! The debug file: everything on this PC that tells why a game looked or ran
//! badly, in one `.zip` to hand to whoever helps.
//!
//! It is made only when the member asks for it and goes nowhere by itself.
//! Texts go through `overlan_diag::scrub` (no login, no folders, no names of
//! game files). It holds the logs of the last games, the last game's summary,
//! the settings of Overlan Play, what is installed, the end of the Switch
//! emulators' logs and, with debug mode on, the pictures Overlan Play kept
//! (see `debug.rs` there).

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use overlan_diag::{log, scrub};
use zip::write::SimpleFileOptions;

/// How much of the end of a log goes in.
const LOG_BYTES: u64 = 1024 * 1024;
/// The most pictures, a guard for a folder with other things in it.
const MAX_PICTURES: usize = 40;

/// Where Overlan Play keeps its pictures in debug mode.
pub(crate) fn folder(data: &Path) -> PathBuf {
    data.join("debug")
}

/// Writes the debug file into `to`; gives its path.
pub(crate) fn save(data: &Path, report: &str, to: &Path, now: u64) -> io::Result<PathBuf> {
    let path = to.join(format!("Overlan-debug-{now}.zip"));
    let mut zip = zip::ZipWriter::new(File::create(&path)?);
    let options = SimpleFileOptions::default();
    let mut add = |name: &str, bytes: &[u8]| -> io::Result<()> {
        zip.start_file(name, options).map_err(io::Error::other)?;
        zip.write_all(bytes)
    };
    add("report.txt", scrub::text(report).as_bytes())?;
    add("installed.txt", installed(data).as_bytes())?;
    for (name, file) in [
        ("play-settings.json", crate::play::launch::settings_file(data)),
        (
            "last-session.json",
            data.join("reports").join("last-session.json"),
        ),
    ] {
        if let Ok(text) = fs::read_to_string(file) {
            add(name, scrub::text(&text).as_bytes())?;
        }
    }
    for file in with_extension(&data.join("logs"), "log") {
        if let Some(text) = log::tail(&file, LOG_BYTES) {
            add(&format!("logs/{}", name_of(&file)), scrub::text(&text).as_bytes())?;
        }
    }
    for (name, file) in emulator_logs(data) {
        if let Some(text) = log::tail(&file, LOG_BYTES) {
            add(&format!("logs/{name}.log"), scrub::text(&text).as_bytes())?;
        }
    }
    let pictures = with_extension(&folder(data), "png");
    for file in pictures.iter().take(MAX_PICTURES) {
        add(&format!("pictures/{}", name_of(file)), &fs::read(file)?)?;
    }
    zip.finish().map_err(io::Error::other)?;
    Ok(path)
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The files in `folder` with this extension, the newest first.
fn with_extension(folder: &Path, extension: &str) -> Vec<PathBuf> {
    let mut files: Vec<(SystemTime, PathBuf)> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(extension))
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    files.into_iter().map(|(_, path)| path).collect()
}

/// The newest log of each emulator that keeps its own, by its folder's name.
fn emulator_logs(data: &Path) -> Vec<(String, PathBuf)> {
    let lichii = crate::play::switch::lichii::log_file(data);
    let lichii = lichii.is_file().then(|| ("lichii".to_owned(), lichii));
    fs::read_dir(data.join("components"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|component| {
            let folder = component.path().join("publish").join("Logs");
            let newest = with_extension(&folder, "log").into_iter().next()?;
            Some((name_of(&component.path()), newest))
        })
        .chain(lichii)
        .collect()
}

/// The programs next to this one and the cores and emulators, with their
/// sizes: which build somebody really runs.
fn installed(data: &Path) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "app {}", env!("CARGO_PKG_VERSION"));
    let own = std::env::current_exe().ok();
    for (what, folder) in [
        (
            "programs",
            own.as_deref().and_then(Path::parent).map(Path::to_path_buf),
        ),
        ("components", Some(data.join("components"))),
    ] {
        let _ = writeln!(out, "\n{what}:");
        let mut lines: Vec<String> = folder
            .and_then(|folder| fs::read_dir(folder).ok())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let meta = entry.metadata().ok()?;
                let size = if meta.is_dir() {
                    String::from("folder")
                } else {
                    format!("{} bytes", meta.len())
                };
                Some(format!("- {}, {size}", entry.file_name().to_string_lossy()))
            })
            .collect();
        lines.sort();
        for line in lines {
            let _ = writeln!(out, "{line}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;

    #[test]
    fn everything_goes_into_one_file_and_no_game_file_is_named() -> io::Result<()> {
        let data = std::env::temp_dir().join(format!("overlan-debug-file-{}", std::process::id()));
        let logs = data
            .join("components")
            .join("ryujinx-1")
            .join("publish")
            .join("Logs");
        for dir in [
            &logs,
            &data.join("logs"),
            &data.join("debug"),
            &data.join("reports"),
        ] {
            fs::create_dir_all(dir)?;
        }
        fs::write(
            data.join("logs").join("overlan-play.log"),
            "opened D:\\Games\\Secret Game.nsp now",
        )?;
        fs::write(data.join("logs").join("overlan-play.1.log"), "the game before")?;
        fs::write(logs.join("old.log"), "emulator")?;
        let lichii = crate::play::switch::lichii::log_file(&data);
        fs::create_dir_all(lichii.parent().unwrap_or(&data))?;
        fs::write(lichii, "the other emulator")?;
        fs::write(data.join("play-settings.json"), "{\"quality\":\"high\"}")?;
        fs::write(data.join("debug").join("window-1-1.png"), b"picture")?;
        fs::write(data.join("debug").join("other.txt"), b"not ours")?;

        let path = save(&data, "Overlan diagnostics", &data, 7)?;
        assert_eq!(name_of(&path), "Overlan-debug-7.zip");
        let mut zip = zip::ZipArchive::new(File::open(&path)?).map_err(io::Error::other)?;
        let mut names: Vec<String> = zip.file_names().map(str::to_owned).collect();
        names.sort();
        assert_eq!(
            names,
            [
                "installed.txt",
                "logs/lichii.log",
                "logs/overlan-play.1.log",
                "logs/overlan-play.log",
                "logs/ryujinx-1.log",
                "pictures/window-1-1.png",
                "play-settings.json",
                "report.txt",
            ]
        );
        let mut text = String::new();
        zip.by_name("logs/overlan-play.log")
            .map_err(io::Error::other)?
            .read_to_string(&mut text)?;
        assert!(text.contains("<game file>") && !text.contains("Secret"), "{text}");
        drop(zip);
        fs::remove_dir_all(data)
    }
}
