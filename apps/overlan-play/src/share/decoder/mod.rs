//! The viewer's video decoder. HEVC pictures go to the graphics card
//! ([`d3d11_hevc`]), which is the only one that decodes them; H.264 ones to
//! the card's H.264 decoder when it is faster than the CPU, `OpenH264`
//! otherwise. The host sends what the viewer announced, so a viewer whose
//! HEVC decoder does not do says so and goes on in H.264.
//!
//! On Windows the card's decoder is Media Foundation's H.264 decoder in
//! low-latency mode ([`hardware`]), whose pictures stay in textures of the
//! card and are shown without a trip through memory ([`interop`]). It is
//! chosen by a trial: the first pictures are decoded by both and the card's
//! decoder must keep up one picture out for each picture in, give the same
//! picture size and colours, and be quicker. `OVERLAN_PLAY_DECODER` says
//! `cpu`, `hardware` or `auto` (the default) to force one. Whatever goes
//! wrong with the card's decoder, the CPU one takes over at once and the
//! stream goes on after the next key picture.

#[cfg(windows)]
use std::sync::mpsc;
use std::sync::mpsc::{Receiver, TryRecvError};
#[cfg(windows)]
use std::time::{Duration, Instant};

use anyhow::Result;

use super::encoder::Codec;
use super::video::{Marking, VideoDecoder};
use crate::libretro::host::Frame;

#[cfg(windows)]
pub(crate) mod d3d11_hevc;
#[cfg(windows)]
pub(crate) mod enhance;
#[cfg(windows)]
mod gpu;
#[cfg(windows)]
mod hardware;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))] // read by the card's decoder
pub(super) mod hevc;
#[cfg(windows)]
pub(crate) mod interop;
#[cfg(any(windows, test))]
pub(crate) mod stream;
#[cfg(windows)]
mod surface;
#[cfg(windows)]
mod watch;

#[cfg(all(windows, test))]
pub(crate) use self::gpu::Greys;
#[cfg(windows)]
pub(crate) use self::surface::Surface;
#[cfg(windows)]
pub(crate) use self::surface::{interop_works, set_interop};

/// There are no pictures in the card's memory off Windows.
#[cfg(not(windows))]
#[derive(Debug, Clone)]
pub(crate) enum Surface {}

/// Nothing shows the card's pictures off Windows.
#[cfg(not(windows))]
pub(crate) fn set_interop(_works: bool) {}

/// Pictures decoded by both decoders before the choice is made (the first
/// ones are warm-up, not measured).
#[cfg(windows)]
const WARM_UP: u32 = 4;
#[cfg(windows)]
const TRIAL_PICTURES: u32 = 36;
/// The two decoders' pictures may differ this much (mean difference of a
/// colour channel, of 255): the card scales the colour planes its own way.
#[cfg(windows)]
const MOST_DIFFERENCE: f64 = 6.0;
/// A card that enlarges its pictures may take this long to decode one.
#[cfg(windows)]
const WORTH_ENLARGING: Duration = Duration::from_millis(4);
/// A decoder that gives no picture for more pictures in a row than this is
/// holding them back (or stuck).
#[cfg(windows)]
const MOST_DRY: u32 = 4;

/// Which decoder the user asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    Auto,
    Cpu,
    Hardware,
    /// A test knob: the CPU's pictures are shown and the card's decoder checks
    /// itself against them all the time (see [`Compared`]).
    Compare,
}

impl Choice {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "cpu" | "software" => Some(Self::Cpu),
            "hardware" | "gpu" => Some(Self::Hardware),
            "compare" => Some(Self::Compare),
            _ => None,
        }
    }

    /// From `OVERLAN_PLAY_DECODER`.
    pub(crate) fn from_env() -> Self {
        std::env::var("OVERLAN_PLAY_DECODER")
            .ok()
            .and_then(|text| Self::parse(&text))
            .unwrap_or(Self::Auto)
    }
}

/// What decodes HEVC.
enum Hevc {
    #[cfg(windows)]
    Card(Box<d3d11_hevc::HevcDecoder>),
    #[cfg(test)]
    Fake(super::fake_hevc::Decoder),
}

impl Hevc {
    /// The graphics card's decoder, if it has one.
    #[cfg(windows)]
    fn card() -> Option<Self> {
        use d3d11_hevc::HevcDecoder;
        if !HevcDecoder::supported() {
            tracing::info!("the graphics card does not decode HEVC");
            return None;
        }
        match HevcDecoder::new() {
            Ok(decoder) => {
                tracing::info!(card = decoder.name(), "HEVC decoder ready");
                Some(Self::Card(Box::new(decoder)))
            }
            Err(error) => {
                tracing::info!("no HEVC decoder: {error:#}");
                None
            }
        }
    }

    /// [`Self::card`], on a thread of its own: a graphics driver may take its
    /// time, and H.264 pictures are shown meanwhile.
    #[cfg(windows)]
    fn card_later() -> Option<Receiver<Option<Self>>> {
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("hevc setup".to_owned())
            .spawn(move || {
                // (Nobody waits for it any more: it is dropped here.)
                let _ = sender.send(Self::card());
            })
            .inspect_err(|error| tracing::warn!(%error, "no thread for the HEVC decoder"))
            .ok()
            .map(|_| receiver)
    }

    #[cfg(not(windows))]
    fn card_later() -> Option<Receiver<Option<Self>>> {
        None
    }

    /// Decodes one picture, as [`ViewerDecoder::decode`] does. `false`: it was
    /// decoded but cannot be shown.
    #[cfg_attr(not(all(windows, test)), allow(unused_variables))]
    fn decode(&mut self, bitstream: &[u8], frame: &mut Frame, surface: &mut Option<Surface>) -> Result<bool> {
        match self {
            #[cfg(windows)]
            Self::Card(decoder) => {
                let picture = match decoder.decode(bitstream) {
                    Err(error) if error.is::<d3d11_hevc::NoFreeTexture>() => return Ok(false),
                    other => other?,
                };
                if interop_works() == Some(false) {
                    return decoder.read(&picture, frame).map(|()| true);
                }
                show(picture, frame, surface);
                Ok(true)
            }
            #[cfg(test)]
            Self::Fake(decoder) => decoder.decode(bitstream, frame),
            #[cfg(not(any(windows, test)))]
            _ => anyhow::bail!("no HEVC decoder"),
        }
    }
}

/// Hands a picture the card holds to the window: `frame` has only its size.
#[cfg(windows)]
fn show(picture: Surface, frame: &mut Frame, surface: &mut Option<Surface>) {
    let (width, height) = picture.picture();
    frame.width = width;
    frame.height = height;
    frame.pixels.clear();
    *surface = Some(picture);
}

enum Stage {
    Cpu,
    /// Both decode; the CPU's pictures are shown.
    #[cfg(windows)]
    Trial(Trial),
    #[cfg(windows)]
    Hardware,
    #[cfg(windows)]
    Compare(Box<Compared>),
}

#[cfg(windows)]
#[derive(Default)]
struct Trial {
    pictures: u32,
    cpu: Vec<Duration>,
    hardware: Vec<Duration>,
    compared: bool,
}

/// What the comparison mode (`Choice::Compare`) counted in the last few seconds.
#[cfg(windows)]
#[derive(Debug)]
struct Compared {
    since: Instant,
    frames: u32,
    pictures: u32,
    checked: u32,
    total: f64,
    worst: f64,
    /// The card's pictures minus the CPU's, summed per channel (r, g, b).
    bias: [i64; 3],
    over: u32,
    missing: u32,
    errors: u32,
    marking_mismatches: u32,
}

#[cfg(windows)]
impl Default for Compared {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            frames: 0,
            pictures: 0,
            checked: 0,
            total: 0.0,
            worst: 0.0,
            bias: [0; 3],
            over: 0,
            missing: 0,
            errors: 0,
            marking_mismatches: 0,
        }
    }
}

/// The viewer's decoder.
pub(crate) struct ViewerDecoder {
    cpu: VideoDecoder,
    // Only the card decoders (Windows) are chosen between.
    #[cfg_attr(not(windows), allow(dead_code))]
    choice: Choice,
    stage: Stage,
    #[cfg(windows)]
    parser: stream::Parser,
    #[cfg(windows)]
    marking: Marking,
    #[cfg(windows)]
    hardware: Option<hardware::Hardware>,
    hevc: Option<Hevc>,
    /// The HEVC decoder on its way, or the news that there is none.
    starting: Option<Receiver<Option<Hevc>>>,
    /// How the last picture was coded.
    codec: Codec,
    #[cfg(test)]
    knobs: super::fake_hevc::Knobs,
}

impl std::fmt::Debug for ViewerDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewerDecoder")
            .field("name", &self.name())
            .finish_non_exhaustive()
    }
}

impl ViewerDecoder {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            cpu: VideoDecoder::new()?,
            choice: Choice::from_env(),
            stage: Stage::Cpu,
            #[cfg(windows)]
            parser: stream::Parser::default(),
            #[cfg(windows)]
            marking: Marking::default(),
            #[cfg(windows)]
            hardware: None,
            hevc: None,
            starting: None,
            codec: Codec::H264,
            #[cfg(test)]
            knobs: super::fake_hevc::knobs(),
        })
    }

    /// Whether it decodes HEVC.
    pub(crate) fn takes_hevc(&self) -> bool {
        self.hevc.is_some()
    }

    /// Whether it is known if this PC decodes HEVC: takes the decoder over once
    /// it is up.
    pub(crate) fn settled(&mut self) -> bool {
        let Some(starting) = &self.starting else {
            return true;
        };
        match starting.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(hevc) => self.hevc = hevc,
            Err(TryRecvError::Disconnected) => {}
        }
        self.starting = None;
        true
    }

    /// HEVC is not decoded any more.
    pub(crate) fn drop_hevc(&mut self) {
        self.hevc = None;
    }

    /// Whether two decoders are being compared: the time a picture takes says
    /// nothing about either.
    pub(crate) fn comparing(&self) -> bool {
        self.codec == Codec::H264
            && match self.stage {
                Stage::Cpu => false,
                #[cfg(windows)]
                Stage::Hardware => false,
                #[cfg(windows)]
                Stage::Trial(_) | Stage::Compare(_) => true,
            }
    }

    /// Starts the card's decoders, on the thread that decodes with them.
    pub(crate) fn start(&mut self) {
        // Pretending, a test has nothing to do with this PC's card.
        #[cfg(test)]
        if let Some(pretend) = self.knobs.hevc {
            let decoder = pretend.then(|| super::fake_hevc::Decoder::new(self.knobs).ok());
            self.hevc = decoder.flatten().map(Hevc::Fake);
            return;
        }
        // The comparison and the CPU alone are about H.264.
        if matches!(self.choice, Choice::Auto | Choice::Hardware) && !super::keys_only() {
            self.starting = Hevc::card_later();
        }
        #[cfg(windows)]
        if self.choice != Choice::Cpu {
            match hardware::Hardware::new() {
                Ok(mut hardware) => {
                    tracing::info!(card = hardware.name(), "hardware video decoder ready");
                    if self.choice == Choice::Hardware {
                        hardware.enhance();
                    }
                    self.hardware = Some(hardware);
                    self.stage = match self.choice {
                        Choice::Hardware => Stage::Hardware,
                        Choice::Compare => Stage::Compare(Box::default()),
                        _ => Stage::Trial(Trial::default()),
                    };
                }
                Err(error) => tracing::info!("no hardware video decoder: {error:#}"),
            }
        }
    }

    /// What decodes the pictures now, for the advanced panel.
    pub(crate) fn name(&self) -> &'static str {
        if self.codec == Codec::Hevc {
            return "HEVC, GPU (D3D11VA)";
        }
        match self.stage {
            #[cfg(windows)]
            Stage::Hardware => "H.264, GPU (D3D11VA)",
            #[cfg(windows)]
            Stage::Trial(_) | Stage::Compare(_) => "H.264, CPU (OpenH264)",
            Stage::Cpu => "H.264, CPU (OpenH264)",
        }
    }

    /// What the last H.264 picture said about long-term references.
    pub(crate) fn marking(&mut self) -> Marking {
        match self.stage {
            #[cfg(windows)]
            Stage::Hardware => self.marking,
            #[cfg(windows)]
            Stage::Trial(_) | Stage::Compare(_) => self.cpu.marking(),
            Stage::Cpu => self.cpu.marking(),
        }
    }

    /// Decodes one frame's bitstream, coded as `codec`. The picture is in
    /// `frame.pixels` (`0x00RRGGBB`) or, when the card's decoder made it, in
    /// `surface` with only the size in `frame`; `false` when there is no
    /// picture.
    pub(crate) fn decode(
        &mut self,
        codec: Codec,
        bitstream: &[u8],
        frame: &mut Frame,
        surface: &mut Option<Surface>,
    ) -> Result<bool> {
        *surface = None;
        self.codec = codec;
        #[cfg(test)]
        let begun = std::time::Instant::now();
        let decoded = match (codec, &mut self.hevc) {
            (Codec::H264, _) => self.decode_h264(bitstream, frame, surface),
            (Codec::Hevc, Some(hevc)) => hevc.decode(bitstream, frame, surface),
            (Codec::Hevc, None) => Err(anyhow::anyhow!("no HEVC decoder")),
        };
        #[cfg(test)]
        {
            let megapixels = f64::from(frame.width * frame.height) / 1e6;
            let least = self.knobs.slowness.mul_f64(megapixels);
            std::thread::sleep(least.saturating_sub(begun.elapsed()));
        }
        decoded
    }

    #[cfg_attr(not(windows), allow(unused_variables))]
    fn decode_h264(
        &mut self,
        bitstream: &[u8],
        frame: &mut Frame,
        surface: &mut Option<Surface>,
    ) -> Result<bool> {
        // Every picture, those of the trial and those the card holds back
        // too: the parameter sets that later ones are read with come with the
        // key picture alone.
        #[cfg(windows)]
        if matches!(self.stage, Stage::Trial(_) | Stage::Hardware) {
            self.marking = self.parser.marking(bitstream).unwrap_or(Marking {
                idr: self.marking.idr,
                ..Marking::default()
            });
        }
        match self.stage {
            Stage::Cpu => self.cpu.decode(bitstream, frame),
            #[cfg(windows)]
            Stage::Trial(_) => self.trial(bitstream, frame),
            #[cfg(windows)]
            Stage::Compare(_) => self.compare_both(bitstream, frame),
            #[cfg(windows)]
            Stage::Hardware => self.accelerated(bitstream, frame, surface),
        }
    }

    #[cfg(windows)]
    fn fall_back(&mut self, why: &str) {
        tracing::warn!(why, "back to the CPU video decoder");
        self.hardware = None;
        self.stage = Stage::Cpu;
    }

    /// The card's decoder alone.
    #[cfg(windows)]
    fn accelerated(
        &mut self,
        bitstream: &[u8],
        frame: &mut Frame,
        surface: &mut Option<Surface>,
    ) -> Result<bool> {
        let Some(hardware) = &mut self.hardware else {
            self.stage = Stage::Cpu;
            return self.cpu.decode(bitstream, frame);
        };
        let outcome = hardware.decode(bitstream).and_then(|picture| {
            if hardware.dry > MOST_DRY {
                anyhow::bail!("the decoder gave no picture for {} in a row", hardware.dry);
            }
            match picture {
                None => Ok(false),
                Some(picture) if interop_works() != Some(false) => {
                    show(picture, frame, surface);
                    Ok(true)
                }
                Some(picture) => hardware.read(&picture, frame).map(|()| true),
            }
        });
        match outcome {
            Ok(shown) => Ok(shown),
            Err(error) => {
                self.fall_back(&format!("{error:#}"));
                Err(error)
            }
        }
    }

    /// Both decoders: the CPU's picture is shown, and the card's decoder
    /// is timed and checked against it.
    #[cfg(windows)]
    fn trial(&mut self, bitstream: &[u8], frame: &mut Frame) -> Result<bool> {
        let begun = Instant::now();
        let shown = self.cpu.decode(bitstream, frame);
        let cpu_took = begun.elapsed();
        let Some(hardware) = &mut self.hardware else {
            self.stage = Stage::Cpu;
            return shown;
        };
        let begun = Instant::now();
        let picture = hardware.decode(bitstream).inspect(|_| hardware.wait());
        let hardware_took = begun.elapsed();
        let verdict = match (&shown, picture) {
            (_, Err(error)) => Err(format!("{error:#}")),
            (Ok(true), Ok(None)) => Err("it made no picture where the CPU did".to_owned()),
            (Ok(true), Ok(Some(picture))) => {
                let Stage::Trial(trial) = &mut self.stage else {
                    return shown;
                };
                trial.pictures += 1;
                if trial.pictures > WARM_UP {
                    trial.cpu.push(cpu_took);
                    trial.hardware.push(hardware_took);
                }
                if trial.compared {
                    Ok(())
                } else {
                    trial.compared = true;
                    compare(hardware, &picture, frame)
                }
            }
            _ => Ok(()),
        };
        if let Err(why) = verdict {
            tracing::info!(why, "the hardware video decoder is not used");
            self.hardware = None;
            self.stage = Stage::Cpu;
        } else if let Stage::Trial(trial) = &self.stage
            && trial.cpu.len() >= (TRIAL_PICTURES - WARM_UP) as usize
        {
            self.choose();
        }
        shown
    }

    /// Test knob (`OVERLAN_PLAY_DECODER=compare`): the CPU's pictures are
    /// shown while the card's decoder decodes the same stream; its pictures
    /// are compared with the CPU's, and the long-term reference marks read
    /// from the stream with `OpenH264`'s, for the whole run.
    #[allow(clippy::cast_precision_loss)] // small counts
    #[cfg(windows)]
    fn compare_both(&mut self, bitstream: &[u8], frame: &mut Frame) -> Result<bool> {
        let shown = self.cpu.decode(bitstream, frame);
        let (Some(hardware), Stage::Compare(stats)) = (&mut self.hardware, &mut self.stage) else {
            return shown;
        };
        let picture = hardware.decode(bitstream);
        let marking = self.parser.marking(bitstream);
        stats.frames += 1;
        match (&shown, picture) {
            (_, Err(error)) => {
                stats.errors += 1;
                tracing::info!("the hardware decoder failed: {error:#}");
            }
            (Ok(true), Ok(None)) => stats.missing += 1,
            (Ok(true), Ok(Some(picture))) => {
                stats.pictures += 1;
                let expected = self.cpu.marking();
                if marking != Some(expected) {
                    stats.marking_mismatches += 1;
                    tracing::info!(?marking, ?expected, "marks read from the stream differ");
                }
                if stats.pictures % 3 == 0 {
                    let mut read = Frame::default();
                    if hardware.read(&picture, &mut read).is_ok()
                        && (read.width, read.height) == (frame.width, frame.height)
                    {
                        let difference = mean_difference(&read.pixels, &frame.pixels);
                        stats.checked += 1;
                        for (sum, shift) in stats.bias.iter_mut().zip([16, 8, 0]) {
                            *sum += signed_difference(&read.pixels, &frame.pixels, shift);
                        }
                        stats.total += difference;
                        stats.worst = stats.worst.max(difference);
                        if difference > MOST_DIFFERENCE {
                            stats.over += 1;
                        }
                    } else {
                        stats.errors += 1;
                    }
                }
            }
            _ => {}
        }
        if stats.since.elapsed() >= Duration::from_secs(5) {
            #[allow(clippy::cast_precision_loss)] // small counts
            let mean = stats.total / f64::from(stats.checked.max(1));
            tracing::info!(
                frames = stats.frames,
                checked = stats.checked,
                mean_difference = mean,
                worst_difference = stats.worst,
                bias_rgb = ?stats.bias.map(|b| b as f64 / f64::from(stats.checked.max(1)) / 1000.0),
                over_threshold = stats.over,
                missing = stats.missing,
                errors = stats.errors,
                marking_mismatches = stats.marking_mismatches,
                "hardware decoder compared with the CPU"
            );
            **stats = Compared::default();
        }
        shown
    }

    #[cfg(windows)]
    fn choose(&mut self) {
        let Stage::Trial(trial) = &mut self.stage else {
            return;
        };
        let median = |times: &mut Vec<Duration>| {
            times.sort_unstable();
            times[times.len() / 2]
        };
        let (cpu, hardware) = (median(&mut trial.cpu), median(&mut trial.hardware));
        // Only worth it for a player who wants the pictures enlarged.
        let enlarges = enhance::wanted() && self.hardware.as_ref().is_some_and(hardware::Hardware::enlarges);
        let faster = better(cpu, hardware, enlarges);
        tracing::info!(
            cpu_ms = cpu.as_secs_f64() * 1000.0,
            hardware_ms = hardware.as_secs_f64() * 1000.0,
            chosen = if faster { "hardware" } else { "cpu" },
            "video decoders compared"
        );
        if faster {
            if let Some(hardware) = &mut self.hardware {
                hardware.enhance();
            }
            self.stage = Stage::Hardware;
        } else {
            self.hardware = None;
            self.stage = Stage::Cpu;
        }
    }
}

/// Whether the card's decoder is the one to use, from the time each takes for
/// a picture: the quicker one, but a card that also `enlarges` its pictures
/// (see `enhance`) is worth a little more time.
#[cfg(windows)]
fn better(cpu: Duration, hardware: Duration, enlarges: bool) -> bool {
    hardware < cpu || (enlarges && hardware < WORTH_ENLARGING)
}

/// Reads the card's picture back and compares it with the CPU's.
#[cfg(windows)]
fn compare(hardware: &mut hardware::Hardware, picture: &Surface, cpu: &Frame) -> Result<(), String> {
    let mut read = Frame::default();
    hardware
        .read(picture, &mut read)
        .map_err(|error| format!("{error:#}"))?;
    if (read.width, read.height) != (cpu.width, cpu.height) {
        return Err(format!(
            "it made {}x{} where the CPU made {}x{}",
            read.width, read.height, cpu.width, cpu.height
        ));
    }
    let difference = mean_difference(&read.pixels, &cpu.pixels);
    tracing::info!(difference, "hardware and CPU pictures compared");
    if difference > MOST_DIFFERENCE {
        return Err(format!("its colours differ from the CPU's by {difference:.1}"));
    }
    Ok(())
}

#[cfg(windows)]
/// How much brighter the channel at `shift` is in `a` than in `b`, summed over
/// one pixel in 7 and divided by 1000 pixels sampled.
fn signed_difference(a: &[u32], b: &[u32], shift: u32) -> i64 {
    let mut total = 0i64;
    let mut count = 0i64;
    for (&a, &b) in a.iter().zip(b).step_by(7) {
        total += i64::from((a >> shift) & 255) - i64::from((b >> shift) & 255);
        count += 1;
    }
    total * 1000 / count.max(1)
}

#[cfg(windows)]
/// The average difference of a colour channel between two pictures
/// (looking at one pixel in 7).
fn mean_difference(a: &[u32], b: &[u32]) -> f64 {
    let (mut total, mut count) = (0u64, 0u64);
    for (&a, &b) in a.iter().zip(b).step_by(7) {
        for shift in [0, 8, 16] {
            total += u64::from(((a >> shift) & 255).abs_diff((b >> shift) & 255));
            count += 1;
        }
    }
    #[allow(clippy::cast_precision_loss)] // a count of pixels
    let mean = total as f64 / count.max(1) as f64;
    mean
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_card_that_enlarges_is_worth_a_little_more_time() {
        let ms = Duration::from_millis;
        assert!(better(ms(3), ms(1), false));
        assert!(!better(ms(1), ms(2), false));
        assert!(better(ms(1), ms(2), true));
        assert!(!better(ms(1), ms(9), true), "too slow for any of it");
    }

    #[test]
    fn choices_parse() {
        assert_eq!(Choice::parse(""), Some(Choice::Auto));
        assert_eq!(Choice::parse(" CPU "), Some(Choice::Cpu));
        assert_eq!(Choice::parse("hardware"), Some(Choice::Hardware));
        assert_eq!(Choice::parse("quantum"), None);
    }

    #[cfg(windows)]
    #[test]
    fn equal_pictures_do_not_differ() {
        let a = vec![0x0010_2030; 100];
        assert!(mean_difference(&a, &a) < f64::EPSILON);
        let b = vec![0x0010_2036; 100];
        assert!((mean_difference(&a, &b) - 2.0).abs() < 1e-9);
    }
}

#[cfg(all(test, windows))]
mod hardware_tests {
    use anyhow::Context;

    use super::*;
    use crate::share::encoder::{Request, Role, VideoEncoder};

    fn scene(width: u32, height: u32, i: u32) -> Frame {
        let pixels = (0..width * height)
            .map(|p| {
                let (x, y) = ((p % width + i * 3) % width, p / width);
                (if (x / 8 + y / 8) % 2 == 0 {
                    0x00c0_8040
                } else {
                    0x0020_5090
                }) ^ ((x * 255 / width) << 8)
                    ^ (((y + i) * 255 / height) << 16)
            })
            .collect();
        Frame {
            width,
            height,
            pixels,
        }
    }

    /// The card's decoder, if this PC has a usable one.
    fn hardware() -> Option<hardware::Hardware> {
        hardware::Hardware::new()
            .inspect_err(|error| eprintln!("no hardware video decoder here: {error:#}"))
            .ok()
    }

    fn stream(size: (u32, u32), pictures: u32) -> Result<Vec<Vec<u8>>> {
        let first = scene(size.0, size.1, 0);
        let mut encoder =
            VideoEncoder::for_stream(None, &first, 1.0, Role::Cpu, false)?.context("an encoder")?;
        (0..pictures)
            .map(|i| {
                let request = if i == 0 { Request::Key } else { Request::Next };
                Ok(encoder
                    .encode_with(&scene(size.0, size.1, i), request, i)?
                    .bitstream)
            })
            .collect()
    }

    /// One picture comes out for each picture that goes in, at once, and
    /// looks like the CPU's.
    #[test]
    fn the_card_decodes_what_the_cpu_does_without_delay() -> Result<()> {
        let Some(mut card) = hardware() else {
            return Ok(());
        };
        let mut cpu = VideoDecoder::new()?;
        let (mut a, mut b) = (Frame::default(), Frame::default());
        for (i, bitstream) in stream((640, 480), 40)?.iter().enumerate() {
            let picture = card
                .decode(bitstream)?
                .with_context(|| format!("no picture for {i}"))?;
            assert!(cpu.decode(bitstream, &mut b)?);
            card.read(&picture, &mut a)?;
            assert_eq!((a.width, a.height), (640, 480));
            assert_eq!((a.width, a.height), (b.width, b.height));
            // Hard colour edges are scaled differently by the two (the card smooths
            // the colour planes, OpenH264 repeats their pixels), so the pictures
            // are compared as a whole: no channel may be brighter or darker.
            for shift in [0, 8, 16] {
                let bias = signed_difference(&a.pixels, &b.pixels, shift) / 1000;
                assert!(bias.abs() <= 2, "picture {i}: channel at {shift} is {bias} off");
            }
            let difference = mean_difference(&a.pixels, &b.pixels);
            assert!(difference < 30.0, "picture {i}: {difference}");
        }
        assert_eq!(card.inputs, card.outputs);
        Ok(())
    }

    /// A stream that changes its picture size goes on at the new size.
    #[test]
    fn the_card_follows_a_change_of_picture_size() -> Result<()> {
        let Some(mut card) = hardware() else {
            return Ok(());
        };
        let mut shown = Frame::default();
        for bitstream in stream((640, 480), 10)? {
            card.decode(&bitstream)?;
        }
        let mut sizes = Vec::new();
        for bitstream in stream((320, 240), 10)? {
            if let Some(picture) = card.decode(&bitstream)? {
                card.read(&picture, &mut shown)?;
                sizes.push((shown.width, shown.height));
            }
        }
        assert!(sizes.len() >= 8, "{} pictures", sizes.len());
        assert_eq!(sizes.last(), Some(&(320, 240)));
        Ok(())
    }

    /// The marks are read on after the trial, with no new key picture.
    #[test]
    fn marks_are_read_after_the_card_takes_over() -> Result<()> {
        let mut decoder = ViewerDecoder::new()?;
        decoder.choice = Choice::Auto;
        decoder.start();
        if decoder.hardware.is_none() {
            return Ok(());
        }
        let mut cpu = VideoDecoder::new()?;
        let (mut frame, mut surface, mut read) = (Frame::default(), None, 0);
        for (i, bitstream) in stream((640, 480), 30)?.iter().enumerate() {
            if i == 10 && decoder.hardware.is_some() {
                decoder.stage = Stage::Hardware; // whichever is quicker here
            }
            cpu.decode(bitstream, &mut frame)?;
            let expected = cpu.marking();
            if decoder.decode(Codec::H264, bitstream, &mut frame, &mut surface)? {
                assert_eq!(decoder.marking(), expected, "picture {i}");
                read += 1;
            }
        }
        assert!(read >= 25, "{read} pictures");
        Ok(())
    }

    /// Garbage and cut pictures never crash anything; the stream goes on
    /// with the next key picture, on the card or (if it gave up) the CPU.
    #[test]
    fn corrupt_input_is_survived() -> Result<()> {
        if hardware().is_none() {
            return Ok(());
        }
        let mut decoder = ViewerDecoder::new()?;
        decoder.choice = Choice::Hardware;
        decoder.start();
        let pictures = stream((640, 480), 30)?;
        let (mut frame, mut surface) = (Frame::default(), None);
        for bitstream in &pictures[..10] {
            assert!(decoder.decode(Codec::H264, bitstream, &mut frame, &mut surface)?);
        }
        let mut noise = vec![0, 0, 0, 1, 0x41];
        noise.extend(
            (0..3000u32).map(|i| u8::try_from((i.wrapping_mul(2_654_435_761) >> 13) & 255).unwrap_or(0)),
        );
        let mut cut = pictures[11].clone();
        cut.truncate(cut.len() / 3);
        for bad in [&noise[..], &cut[..], &[0, 0, 1][..], &[][..]] {
            // Whatever it says, it says without crashing.
            let _ = decoder.decode(Codec::H264, bad, &mut frame, &mut surface);
        }
        // A key picture puts everything right again.
        let mut again = stream((640, 480), 5)?;
        let mut shown = 0;
        for bitstream in again.drain(..) {
            if decoder
                .decode(Codec::H264, &bitstream, &mut frame, &mut surface)
                .unwrap_or(false)
            {
                shown += 1;
            }
        }
        assert!(shown >= 4, "{shown} pictures after the damage");
        Ok(())
    }
}
