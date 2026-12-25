//! Debug mode: what somebody else needs to see to find out why a shared game
//! looks bad here.
//!
//! Overlan sets [`ENV`] to a folder when the member turns debug mode on
//! (Settings, Support), and packs that folder with the logs when asked. Then:
//!
//! - every half minute the host keeps the picture it sends, and a viewer what
//!   its window shows: four pictures in a row (small), which give away old
//!   pictures shown in turn, and the middle of the first one pixel by pixel;
//! - the log says more (`main::logging`).
//!
//! Only the newest few are kept. Apart from that a viewer tells the host once
//! in a while how its pictures do ([`facts`], `share::wire::Packet::Note`), so
//! one log tells both ends; that goes with the diagnostics a member allows.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::libretro::host::Frame;
use crate::share::scale;

/// The folder for the pictures; debug mode is on when it is set.
const ENV: &str = "OVERLAN_PLAY_DEBUG";
/// Time between two sets of pictures, and before the first (the picture has
/// settled by then).
const EVERY: Duration = Duration::from_secs(30);
const FIRST: Duration = Duration::from_secs(8);
/// Pictures in a row of a window.
const IN_A_ROW: u32 = 4;
/// Sets kept of each kind.
const SETS: u32 = 3;
/// The part kept pixel by pixel, and the size of the small ones.
const PART: (u32, u32) = (1280, 720);
const SMALL: (u32, u32) = (640, 360);

fn folder() -> Option<&'static Path> {
    static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOLDER
        .get_or_init(|| {
            let folder = std::env::var_os(ENV)
                .filter(|f| !f.is_empty())
                .map(PathBuf::from)?;
            std::fs::create_dir_all(&folder).ok()?;
            Some(folder)
        })
        .as_deref()
}

/// Whether debug mode is on.
pub(crate) fn on() -> bool {
    folder().is_some()
}

/// Whether the host of a shared game may be told how it does here.
pub(crate) fn tells() -> bool {
    static TELLS: OnceLock<bool> = OnceLock::new();
    *TELLS.get_or_init(|| on() || overlan_diag::outbox_from_env().is_some())
}

/// What is known about the window and its graphics card.
static FACTS: Mutex<BTreeMap<&'static str, String>> = Mutex::new(BTreeMap::new());

/// Notes a fact for [`facts`]; the last one of a name counts.
pub(crate) fn fact(name: &'static str, value: impl Into<String>) {
    let mut facts = FACTS.lock().unwrap_or_else(PoisonError::into_inner);
    facts.insert(name, value.into());
}

/// The facts as `name=value` pairs.
pub(crate) fn facts() -> String {
    let facts = FACTS.lock().unwrap_or_else(PoisonError::into_inner);
    facts.iter().fold(String::new(), |mut all, (name, value)| {
        let _ = write!(all, " {name}=\"{value}\"");
        all
    })
}

/// When the pictures of one kind are due.
#[derive(Debug, Default)]
pub(crate) struct Shots {
    since: Option<Instant>,
    /// Pictures of the running set still to come.
    left: u32,
    set: u32,
}

impl Shots {
    /// Whether the picture shown now is one to keep: its place in the set.
    pub(crate) fn due(&mut self, now: Instant, in_a_row: u32) -> Option<u32> {
        if self.left == 0 {
            let since = *self
                .since
                .get_or_insert_with(|| (now + FIRST).checked_sub(EVERY).unwrap_or(now));
            if now.duration_since(since) < EVERY {
                return None;
            }
            self.since = Some(now);
            self.set = self.set % SETS + 1;
            self.left = in_a_row;
        }
        self.left -= 1;
        Some(in_a_row - self.left)
    }

    /// Keeps `picture` when one is due; `make` is only called then.
    pub(crate) fn keep(&mut self, kind: &'static str, make: impl FnOnce() -> Frame) {
        if !on() {
            return;
        }
        let in_a_row = if kind == "window" { IN_A_ROW } else { 1 };
        if let Some(number) = self.due(Instant::now(), in_a_row) {
            write_later(Shot {
                name: format!("{kind}-{}-{number}", self.set),
                part: number == 1,
                frame: make(),
            });
        }
    }
}

struct Shot {
    name: String,
    /// The middle is kept pixel by pixel too.
    part: bool,
    frame: Frame,
}

/// Hands a picture to the thread that writes them; one too many is dropped.
fn write_later(shot: Shot) {
    static WRITER: OnceLock<Option<SyncSender<Shot>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let folder = folder()?;
        let (send, shots) = sync_channel::<Shot>(IN_A_ROW as usize);
        std::thread::Builder::new()
            .name("overlan-debug".to_owned())
            .spawn(move || {
                for shot in shots {
                    if let Err(error) = write(folder, &shot) {
                        tracing::warn!("cannot keep a picture: {error:#}");
                    }
                }
            })
            .ok()?;
        Some(send)
    });
    if let Some(writer) = writer {
        let _ = writer.try_send(shot);
    }
}

fn write(folder: &Path, shot: &Shot) -> Result<()> {
    let frame = &shot.frame;
    tracing::info!(
        name = shot.name,
        width = frame.width,
        height = frame.height,
        "debug: kept a picture"
    );
    if shot.part {
        save(
            &folder.join(format!("{}-part.png", shot.name)),
            &middle(frame, PART),
        )?;
    }
    let mut small = Frame::default();
    let whole = if scale::fit(frame, SMALL, &mut small) {
        &small
    } else {
        frame
    };
    save(&folder.join(format!("{}.png", shot.name)), whole)
}

/// The middle of a picture, `most` at the most.
fn middle(frame: &Frame, most: (u32, u32)) -> Frame {
    let (width, height) = (frame.width.min(most.0), frame.height.min(most.1));
    let (left, top) = ((frame.width - width) / 2, (frame.height - height) / 2);
    let rows = frame.pixels.chunks_exact(frame.width.max(1) as usize);
    #[allow(clippy::needless_update)] // elsewhere it has more fields
    Frame {
        width,
        height,
        pixels: rows
            .skip(top as usize)
            .take(height as usize)
            .flat_map(|row| &row[left as usize..][..width as usize])
            .copied()
            .collect(),
        ..Frame::default()
    }
}

fn save(path: &Path, frame: &Frame) -> Result<()> {
    let file = std::fs::File::create(path).context("cannot create the file")?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let pixels: Vec<u8> = frame
        .pixels
        .iter()
        .flat_map(|pixel| {
            let [_, r, g, b] = pixel.to_be_bytes();
            [r, g, b]
        })
        .collect();
    encoder.write_header()?.write_image_data(&pixels)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_in_a_row_every_half_minute_and_only_the_newest_sets() {
        let start = Instant::now();
        let mut shots = Shots::default();
        let mut kept = Vec::new();
        // Two and a half minutes at 60 pictures a second.
        for picture in 0..9000u32 {
            let now = start + Duration::from_millis(u64::from(picture) * 1000 / 60);
            if let Some(number) = shots.due(now, IN_A_ROW) {
                kept.push((shots.set, number, picture));
            }
        }
        assert_eq!(kept.len(), 5 * IN_A_ROW as usize, "{kept:?}");
        assert!((479..=481).contains(&kept[0].2), "{kept:?}");
        for row in kept.chunks(IN_A_ROW as usize) {
            assert!(row.iter().zip(1..).all(|(shot, number)| shot.1 == number));
            assert_eq!(row[3].2 - row[0].2, 3, "one after the other");
        }
        let sets: Vec<u32> = kept.iter().step_by(4).map(|shot| shot.0).collect();
        assert_eq!(sets, [1, 2, 3, 1, 2]);
    }

    #[test]
    fn a_picture_is_kept_whole_in_small_and_its_middle_as_it_is() -> Result<()> {
        let folder = std::env::temp_dir().join(format!("overlan-debug-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        let mut frame = Frame::default();
        (frame.width, frame.height) = (1920, 1080);
        frame.pixels = (0..1920 * 1080).map(|i| i % 1920).collect();
        let part = middle(&frame, PART);
        assert_eq!(
            (part.width, part.height, part.pixels.len()),
            (1280, 720, 1280 * 720)
        );
        assert_eq!((part.pixels[0], part.pixels[1279]), (320, 1599));
        write(
            &folder,
            &Shot {
                name: "window-1-1".to_owned(),
                part: true,
                frame,
            },
        )?;
        for (name, size) in [("window-1-1.png", SMALL), ("window-1-1-part.png", PART)] {
            let file = std::io::BufReader::new(std::fs::File::open(folder.join(name))?);
            let reader = png::Decoder::new(file).read_info()?;
            assert_eq!((reader.info().width, reader.info().height), size);
        }
        std::fs::remove_dir_all(folder)?;
        Ok(())
    }
}
