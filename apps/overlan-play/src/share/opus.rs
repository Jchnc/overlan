//! Opus for the shared screen's sound: 48 kHz stereo in 5 ms frames, in
//! libopus's restricted low-delay mode (CELT only, 2.5 ms of look-ahead), at
//! a rate that is transparent for game sound.
//!
//! Losses are made up for in two ways. Every datagram carries the frame
//! before the newest one too, so a single lost datagram costs nothing and
//! the viewer's decoder never notices; longer bursts are concealed by Opus's
//! own loss concealment, which continues the sound instead of cutting it.
//! (Opus's in-band FEC is a SILK feature: the restricted low-delay mode
//! has none, and the extra latency of the other modes is what this avoids.)

use std::collections::VecDeque;

use anyhow::{Context, Result};
use opus::{Application, Bitrate, Channels, Decoder, Encoder};

use crate::audio::Resampler;

/// The stream's rate: Opus's own, so no sound is resampled twice by a codec.
pub(crate) const RATE: u32 = 48_000;
/// Samples per channel in an Opus frame of the usual length (5 ms).
pub(crate) const FRAME: usize = 240;
/// Longest Opus frame there is (120 ms), per channel.
const MAX_SAMPLES: usize = 5760;
/// Frames before the newest that each datagram repeats.
pub(crate) const REDUNDANT: usize = 1;
/// Bits a second: transparent for console sound, small beside the picture.
const BITRATE: i32 = 112_000;
/// The same over a connection that carries very little: still good, and each
/// datagram has it twice.
const TIGHT_BITRATE: i32 = 64_000;
/// Longest Opus frame this stream makes, in bytes (a safe bound).
const MAX_FRAME_BYTES: usize = 1275;
/// Frames the viewer conceals at most (60 ms); a longer silence is a stall
/// and the sound simply goes on from the new frame.
const MAX_CONCEAL: u32 = 12;

/// One datagram's worth of encoded sound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Datagram {
    /// Number of the newest frame.
    pub(crate) seq: u32,
    /// The newest frame and the ones repeated before it (oldest first).
    pub(crate) frames: Vec<Vec<u8>>,
}

/// The host's side: turns the core's sound into datagrams.
pub(crate) struct Sender {
    encoder: Encoder,
    /// At [`TIGHT_BITRATE`].
    tight: bool,
    /// Samples per channel in a frame.
    frame: usize,
    resampler: Option<(u32, Resampler)>,
    /// Sound at 48 kHz that is not encoded yet (interleaved stereo).
    pcm: Vec<f32>,
    seq: u32,
    recent: VecDeque<Vec<u8>>,
    resampled: Vec<f32>,
}

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sender")
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}

impl Sender {
    pub(crate) fn new() -> Result<Self> {
        Self::with_frame(FRAME)
    }

    /// A sender with frames of `frame` samples per channel (120, 240, 480 or
    /// 960: 2.5, 5, 10 or 20 ms).
    pub(crate) fn with_frame(frame: usize) -> Result<Self> {
        let mut encoder = Encoder::new(RATE, Channels::Stereo, Application::LowDelay)
            .context("cannot start the Opus encoder")?;
        encoder.set_bitrate(Bitrate::Bits(BITRATE))?;
        // These two only help the modes with SILK; harmless in this one and
        // right should the mode ever change.
        encoder.set_inband_fec(true)?;
        encoder.set_packet_loss_perc(5)?;
        Ok(Self {
            encoder,
            tight: false,
            frame,
            resampler: None,
            pcm: Vec::new(),
            seq: 0,
            recent: VecDeque::new(),
            resampled: Vec::new(),
        })
    }

    /// Whether the connection has little room for the sound.
    pub(crate) fn set_tight(&mut self, tight: bool) {
        if self.tight != tight {
            self.tight = tight;
            let rate = if tight { TIGHT_BITRATE } else { BITRATE };
            if let Err(error) = self.encoder.set_bitrate(Bitrate::Bits(rate)) {
                tracing::debug!(%error, "the sound keeps its bitrate");
            }
        }
    }

    /// Takes `samples` (interleaved stereo at `rate` Hz) and returns the
    /// datagrams of every frame that is complete now.
    pub(crate) fn push(&mut self, rate: u32, samples: &[i16]) -> Vec<Datagram> {
        if rate == RATE {
            self.pcm.extend(samples.iter().map(|&s| f32::from(s) / 32768.0));
        } else {
            if self.resampler.as_ref().is_none_or(|(have, _)| *have != rate) {
                self.resampler = Some((rate, Resampler::new(f64::from(rate), f64::from(RATE))));
            }
            if let Some((_, resampler)) = &mut self.resampler {
                self.resampled.clear();
                resampler.process(samples, 1.0, (1.0, 1.0), &mut self.resampled);
                self.pcm.extend_from_slice(&self.resampled);
            }
        }
        let mut out = Vec::new();
        let mut used = 0;
        let mut bytes = [0u8; MAX_FRAME_BYTES];
        let step = self.frame * 2;
        while self.pcm.len() - used >= step {
            let frame = &self.pcm[used..used + step];
            used += step;
            let Ok(len) = self.encoder.encode_float(frame, &mut bytes) else {
                continue; // cannot happen with a valid frame; skip it
            };
            self.seq = self.seq.wrapping_add(1);
            let mut frames: Vec<Vec<u8>> = self.recent.iter().cloned().collect();
            frames.push(bytes[..len].to_vec());
            self.recent.push_back(bytes[..len].to_vec());
            while self.recent.len() > REDUNDANT {
                self.recent.pop_front();
            }
            out.push(Datagram {
                seq: self.seq,
                frames,
            });
        }
        self.pcm.drain(..used);
        out
    }
}

/// What a received datagram did, for the log.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Outcome {
    /// Frames that never arrived and were not repeated either.
    pub(crate) lost: u32,
    /// Frames that were lost but came again in the next datagram.
    pub(crate) recovered: u32,
    /// Lost frames Opus made up.
    pub(crate) concealed: u32,
}

/// The viewer's side: turns datagrams back into sound.
pub(crate) struct Receiver {
    decoder: Decoder,
    /// Number of the next frame to play.
    next: Option<u32>,
    /// Samples per channel in the last frame (a lost one is as long).
    frame: usize,
    pcm: Vec<i16>,
}

impl std::fmt::Debug for Receiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Receiver")
            .field("next", &self.next)
            .finish_non_exhaustive()
    }
}

impl Receiver {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            decoder: Decoder::new(RATE, Channels::Stereo).context("cannot start the Opus decoder")?,
            next: None,
            frame: FRAME,
            pcm: vec![0; MAX_SAMPLES * 2],
        })
    }

    /// Goes on from whatever datagram comes next, whatever its number.
    pub(crate) fn restart(&mut self) {
        self.next = None;
        // The old state would only colour the new sound.
        let _ = self.decoder.reset_state();
    }

    /// Decodes a datagram: appends the sound (interleaved stereo at
    /// [`RATE`]) to `out`, including that of frames missing before it.
    pub(crate) fn receive(&mut self, seq: u32, frames: &[&[u8]], out: &mut Vec<i16>) -> Outcome {
        let mut outcome = Outcome::default();
        let count = u32::try_from(frames.len()).unwrap_or(u32::MAX);
        let oldest = seq.wrapping_sub(count.saturating_sub(1));
        let next = match self.next {
            Some(next) => {
                #[allow(clippy::cast_possible_wrap)] // a small difference, either sign
                if (seq.wrapping_sub(next) as i32) < 0 {
                    return outcome; // a copy, or too late: its place was filled
                }
                next
            }
            None => oldest,
        };
        let missing = oldest.wrapping_sub(next);
        #[allow(clippy::cast_possible_wrap)] // a small difference, either sign
        let gap = (missing as i32).max(0).cast_unsigned();
        // Frames before the datagram's oldest that nobody repeated: conceal
        // them (or, for a stall, just go on).
        if gap > 0 {
            if gap <= MAX_CONCEAL {
                for _ in 0..gap {
                    if self.decode(&[], out) {
                        outcome.concealed += 1;
                    }
                }
            }
            outcome.lost += gap;
            if gap > MAX_CONCEAL {
                // After a stall the old state would only colour the new sound.
                let _ = self.decoder.reset_state();
            }
        }
        // What the datagram repeats from before `next` was received already.
        #[allow(clippy::cast_possible_wrap)] // a small difference, either sign
        let skip = if (next.wrapping_sub(oldest) as i32) > 0 {
            next.wrapping_sub(oldest) as usize
        } else {
            0
        };
        for frame in frames.iter().skip(skip) {
            self.decode(frame, out);
        }
        // Repeated frames this datagram brought that had not been played: the
        // datagram that first carried them was lost.
        if self.next.is_some() {
            outcome.recovered += u32::try_from((frames.len() - 1).saturating_sub(skip)).unwrap_or(0);
        }
        self.next = Some(seq.wrapping_add(1));
        outcome
    }

    /// Decodes one frame (empty: conceals one); false when it failed.
    fn decode(&mut self, frame: &[u8], out: &mut Vec<i16>) -> bool {
        let samples = if frame.is_empty() {
            self.frame
        } else {
            self.decoder
                .get_nb_samples(frame)
                .unwrap_or(self.frame)
                .min(MAX_SAMPLES)
        };
        match self.decoder.decode(frame, &mut self.pcm[..samples * 2], false) {
            Ok(samples) => {
                if !frame.is_empty() {
                    self.frame = samples;
                }
                out.extend_from_slice(&self.pcm[..samples * 2]);
                true
            }
            Err(error) => {
                tracing::debug!(%error, "an Opus frame could not be decoded");
                false
            }
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::expect_used,
    clippy::items_after_statements
)] // test signals and set-up
mod tests {
    use super::*;

    fn sine(seconds: f64, rate: u32, hz: f64) -> Vec<i16> {
        let n = (f64::from(rate) * seconds) as usize;
        (0..n)
            .flat_map(|i| {
                let t = i as f64 / f64::from(rate);
                let left = (t * hz * std::f64::consts::TAU).sin() * 12_000.0;
                let right = (t * hz * 1.5 * std::f64::consts::TAU).sin() * 9_000.0;
                [left as i16, right as i16]
            })
            .collect()
    }

    /// Everything a sender makes for `samples`, pushed in game-frame sized blocks.
    fn encode(samples: &[i16], rate: u32) -> Vec<Datagram> {
        let mut sender = Sender::new().expect("encoder");
        let block = (rate as usize / 60) * 2;
        samples
            .chunks(block)
            .flat_map(|chunk| sender.push(rate, chunk))
            .collect()
    }

    fn play(datagrams: &[Datagram], lose: impl Fn(usize) -> bool) -> (Vec<i16>, Outcome) {
        let mut receiver = Receiver::new().expect("decoder");
        let (mut out, mut total) = (Vec::new(), Outcome::default());
        for (i, datagram) in datagrams.iter().enumerate() {
            if lose(i) {
                continue;
            }
            let frames: Vec<&[u8]> = datagram.frames.iter().map(Vec::as_slice).collect();
            let outcome = receiver.receive(datagram.seq, &frames, &mut out);
            total.lost += outcome.lost;
            total.recovered += outcome.recovered;
            total.concealed += outcome.concealed;
        }
        (out, total)
    }

    #[test]
    fn frames_are_five_milliseconds_and_the_rate_is_small() {
        let datagrams = encode(&sine(2.0, 48_000, 440.0), 48_000);
        assert_eq!(datagrams.len(), 400);
        let bytes: usize = datagrams
            .iter()
            .map(|d| d.frames.last().map_or(0, Vec::len))
            .sum();
        let kbps = bytes * 8 / 2 / 1000;
        assert!((60..=130).contains(&kbps), "{kbps} kbps");
        // The second frame of a datagram is the newest, the first is the
        // previous datagram's.
        assert_eq!(datagrams[5].frames.len(), 1 + REDUNDANT);
        assert_eq!(
            datagrams[5].frames[0],
            *datagrams[4].frames.last().expect("frame")
        );
    }

    #[test]
    fn a_clean_stream_plays_whole_and_close_to_the_original() {
        let input = sine(1.0, 48_000, 440.0);
        let (out, outcome) = play(&encode(&input, 48_000), |_| false);
        assert_eq!(outcome, Outcome::default());
        assert_eq!(out.len(), input.len() / (FRAME * 2) * (FRAME * 2));
        // Opus delays by its look-ahead (and the codec shapes the sound): the
        // signal's level must match; there must be no holes.
        let rms = |s: &[i16]| (s.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / s.len() as f64).sqrt();
        let (a, b) = (rms(&input[9_600..]), rms(&out[9_600..]));
        assert!((a - b).abs() / a < 0.08, "levels {a} vs {b}");
    }

    #[test]
    fn a_single_lost_datagram_is_made_up_exactly() {
        let datagrams = encode(&sine(1.0, 48_000, 440.0), 48_000);
        let (clean, _) = play(&datagrams, |_| false);
        // Lose every seventh datagram: never two in a row.
        let last = datagrams.len() - 1;
        let (lossy, outcome) = play(&datagrams, |i| i % 7 == 3 && i != last);
        assert_eq!(lossy.len(), clean.len());
        let first = lossy.iter().zip(&clean).position(|(a, b)| a != b);
        assert_eq!(first, None, "the repeated frame stands in bit for bit");
        assert_eq!(outcome.lost, 0);
        assert_eq!(outcome.concealed, 0);
        assert!(outcome.recovered > 20);
    }

    #[test]
    fn bursts_are_concealed_without_holes_or_runaway_length() {
        let datagrams = encode(&sine(1.0, 48_000, 440.0), 48_000);
        let (clean, _) = play(&datagrams, |_| false);
        // Three in a row, now and then.
        let (lossy, outcome) = play(&datagrams, |i| matches!(i % 40, 10..=12));
        assert_eq!(lossy.len(), clean.len(), "the sound keeps its length");
        assert!(outcome.concealed > 0);
        assert_eq!(outcome.lost, outcome.concealed, "all of it concealed");
        // Concealed sound is not silence.
        let quiet = lossy
            .chunks(FRAME * 2)
            .filter(|c| c.iter().all(|&s| s.abs() < 50))
            .count();
        let quiet_clean = clean
            .chunks(FRAME * 2)
            .filter(|c| c.iter().all(|&s| s.abs() < 50))
            .count();
        assert!(quiet <= quiet_clean + 2, "{quiet} vs {quiet_clean}");
    }

    #[test]
    fn a_long_stall_is_not_filled_and_late_copies_are_dropped() {
        let datagrams = encode(&sine(1.0, 48_000, 440.0), 48_000);
        let (clean, _) = play(&datagrams, |_| false);
        let (lossy, outcome) = play(&datagrams, |i| (50..150).contains(&i));
        assert!(lossy.len() < clean.len(), "no 500 ms of invented sound");
        assert!(outcome.lost >= 99);
        // A datagram that arrives twice or late plays once.
        let mut receiver = Receiver::new().expect("decoder");
        let mut out = Vec::new();
        fn frames(d: &Datagram) -> Vec<&[u8]> {
            d.frames.iter().map(Vec::as_slice).collect()
        }
        receiver.receive(datagrams[10].seq, &frames(&datagrams[10]), &mut out);
        let once = out.len();
        receiver.receive(datagrams[10].seq, &frames(&datagrams[10]), &mut out);
        receiver.receive(datagrams[9].seq, &frames(&datagrams[9]), &mut out);
        assert_eq!(out.len(), once);
    }

    #[test]
    fn the_cores_rate_is_resampled_without_drifting() {
        for rate in [32_040u32, 44_100, 31_944] {
            let input = sine(3.0, rate, 300.0);
            let datagrams = encode(&input, rate);
            let (out, _) = play(&datagrams, |_| false);
            let seconds = out.len() as f64 / 2.0 / f64::from(RATE);
            assert!((seconds - 3.0).abs() < 0.03, "{rate}: {seconds} s");
        }
    }

    #[test]
    fn the_stream_survives_a_wrapping_sequence_number() {
        let mut receiver = Receiver::new().expect("decoder");
        let mut sender = Sender::new().expect("encoder");
        sender.seq = u32::MAX - 5;
        let mut out = Vec::new();
        for chunk in sine(0.2, 48_000, 440.0).chunks(1600) {
            for d in sender.push(48_000, chunk) {
                let frames: Vec<&[u8]> = d.frames.iter().map(Vec::as_slice).collect();
                let outcome = receiver.receive(d.seq, &frames, &mut out);
                assert_eq!(outcome, Outcome::default());
            }
        }
        assert!(out.len() > 14_000);
    }
}
