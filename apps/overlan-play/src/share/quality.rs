//! How good the shared picture is: a choice of the host, and a bitrate that
//! backs off when the connection is full and climbs back while it is not. In
//! automatic mode lost pictures lower it too; the other choices say where it
//! starts and the most it may be. A connection that is full loses pictures at
//! any quality, so none of them insists: over a slow upload a friend would
//! see nothing at all.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::scale;
use super::video::bitrate;
use crate::i18n::{Key, t};

/// The host's choice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Quality {
    /// Adapts to the network.
    #[default]
    Auto,
    High,
    Medium,
    /// Fewer bits and 30 pictures a second, for weak connections.
    Low,
}

impl Quality {
    /// The scale of the base bitrate it starts at, and the highest it uses.
    const fn range(self) -> (f64, f64) {
        match self {
            Self::Auto => (1.0, MAX_SCALE),
            Self::High => (MAX_SCALE, MAX_SCALE),
            Self::Medium => (1.0, 1.0),
            Self::Low => (0.5, 0.5),
        }
    }

    pub(crate) const ALL: [Self; 4] = [Self::Auto, Self::High, Self::Medium, Self::Low];

    /// Send one picture out of this many, whatever the connection.
    pub(crate) const fn send_every(self) -> u32 {
        if matches!(self, Self::Low) { 2 } else { 1 }
    }

    /// Name for the menu, in the language in use.
    pub(crate) fn label(self) -> &'static str {
        t(match self {
            Self::Auto => Key::QualityAuto,
            Self::High => Key::QualityHigh,
            Self::Medium => Key::QualityMedium,
            Self::Low => Key::QualityLow,
        })
    }
}

// The scales below are of a 720p picture's base bitrate; a bigger picture's
// is higher, so its scales count for less (see [`Rate::set_picture`]).

/// The lowest scale of the base bitrate lost pictures alone lead to: a
/// connection that just loses some of what it carries loses as much of less.
const LEAST: f64 = 0.4;
/// The lowest for a connection that is full.
const LEAST_FULL: f64 = 0.2;
/// Below the first of these the pictures are made smaller, and from the
/// second on they have their own size again: few bits look better on a
/// smaller picture.
const SMALLER: (f64, f64) = (0.4, 0.5);
/// The same for a picture bigger than 720p, which is then sent at that size.
const LIGHTER: (f64, f64) = (1.05, 1.3);
/// The same for sending every other picture.
const FEWER: (f64, f64) = (0.28, 0.4);
/// Pictures bigger than 720p begin whole with at least this scale (what the
/// automatic quality begins with, less what rounding takes).
const START: f64 = 0.99;
/// Pictures of another size are not judged for this long (and [`LOSS_GAP`]).
const SIZE_SETTLES: Duration = Duration::from_secs(1);
/// Loss (per thousand) in one report that means far too much is sent.
const FLOODED: u16 = 250;
/// How long what a full connection carried is remembered: the way back up to
/// it is quick, and beyond it slow, as each try costs some pictures.
const REMEMBER: Duration = Duration::from_mins(3);

/// What got through earlier is held against a loss for this long: a link that
/// loses pictures while far less is sent than it carried just loses some,
/// whatever is sent.
const PROOF: Duration = Duration::from_secs(40);
/// How much less that is, and how many reports have to show it.
const FAR_LESS: f64 = 0.7;
const BARE_REPORTS: u32 = 3;
/// A screen that hardly changes sends less than this much of what it may.
/// Then one lost packet is a big share of the few there are, and what is sent
/// does not fill the connection.
const QUIET: f64 = 0.5;
/// Loss alone does not keep a picture below this scale, and it climbs in
/// bigger steps up to it.
const FEW_BITS: f64 = 0.7;
/// How often what is sent is added up.
const SENT_EVERY: Duration = Duration::from_millis(700);
/// How long such a link is left alone, doubled each time it shows again.
const LOSSY: Duration = Duration::from_mins(1);
/// Reports in a row with a queue that make even such a link, or one that
/// carries a quiet screen, a full one.
const LOSSY_QUEUED: u32 = 4;

/// The highest scale of the base bitrate any quality uses (the encoder is
/// set up for it, so the bitrate can always go back up in place).
pub(crate) const MAX_SCALE: f64 = 1.8;
/// Losses closer than this count once.
const LOSS_GAP: Duration = Duration::from_secs(2);
/// No loss for this long: try a higher bitrate.
const CALM: Duration = Duration::from_secs(10);

/// Loss (per thousand) a viewer reports when the connection is full rather
/// than merely lossy: back off.
const CONGESTED_LOSS: f64 = 80.0;
/// Pictures arriving this much later than the quickest ones: a queue is
/// building up on the way.
const CONGESTED_QUEUE_MS: u16 = 40;
/// After a sign of a full connection, extra parity and copies stay off this
/// long: they would only add to what the connection cannot carry.
const CONGESTION_HOLD: Duration = Duration::from_secs(3);
/// Loss (per thousand) and queueing that together mean a full connection
/// dropping what does not fit.
const FULL_LOSS: u16 = 20;
const FULL_QUEUE_MS: u16 = 20;
/// Queueing that holds the bitrate where it is, when a second report shows it
/// this soon after the first (a viewer reports every half second; one late
/// report by itself is jitter).
const LATE_QUEUE_MS: u16 = 15;
const LATE_AGAIN: Duration = Duration::from_millis(750);

/// About how many data fragments share one parity fragment, for the loss a
/// viewer reports (per thousand): more loss, more parity.
pub(crate) fn parity_group(loss_permille: u16) -> usize {
    match loss_permille {
        0..=2 => 10,
        3..=10 => 6,
        11..=30 => 4,
        31..=80 => 3,
        _ => 2,
    }
}

/// The bitrate scale in effect.
#[derive(Debug)]
pub(crate) struct Rate {
    quality: Quality,
    /// The current scale.
    auto: f64,
    /// The scale the connection carried when it was last full, and when.
    full: Option<(f64, Instant)>,
    /// Bytes sent since when, and the bits a second before that.
    sent: (usize, Instant),
    sending: f64,
    /// The most bits a second that got through lately, at which scale, and
    /// when.
    proof: Option<(f64, f64, Instant)>,
    /// Reports of loss without a queue while far less than that is sent.
    bare: u32,
    /// Until when the link counts as one that loses some of whatever is sent,
    /// and how many times it did.
    lossy_until: Option<Instant>,
    lossy_times: u32,
    /// How much higher the base bitrate of the pictures is than that of 720p.
    top: f64,
    /// See [`LIGHTER`], [`SMALLER`] and [`FEWER`].
    lighter: bool,
    smaller: bool,
    fewer: bool,
    last_loss: Option<Instant>,
    last_change: Instant,
    /// Loss the viewers report, smoothed (per thousand).
    loss_average: f64,
    /// Reports in a row that saw pictures queue up.
    queued_reports: u32,
    /// When a report last showed [`LATE_QUEUE_MS`].
    last_late: Option<Instant>,
    /// Until when the connection counts as full.
    congested_until: Option<Instant>,
}

impl Rate {
    pub(crate) fn new(quality: Quality) -> Self {
        Self {
            quality,
            auto: quality.range().0,
            full: None,
            sent: (0, Instant::now()),
            sending: 0.0,
            proof: None,
            bare: 0,
            lossy_until: None,
            lossy_times: 0,
            top: 1.0,
            lighter: false,
            smaller: false,
            fewer: false,
            last_loss: None,
            last_change: Instant::now(),
            loss_average: 0.0,
            queued_reports: 0,
            last_late: None,
            congested_until: None,
        }
    }

    pub(crate) fn quality(&self) -> Quality {
        self.quality
    }

    /// The size the pictures come in. Bigger ones may take more bits, but
    /// begin with as many as smaller ones: a slow connection would choke.
    pub(crate) fn set_picture(&mut self, width: u32, height: u32) {
        let base = |(width, height)| f64::from(bitrate(width, height));
        let top = (base((width, height)) / base(scale::LIGHT)).max(1.0);
        if (top - self.top).abs() > f64::EPSILON {
            let same_bits = self.top / top;
            self.auto = (self.auto * same_bits).min(self.quality.range().1);
            self.full = self.full.map(|(carried, when)| (carried * same_bits, when));
            self.proof = self
                .proof
                .map(|(bits, scale, when)| (bits, scale * same_bits, when));
            self.top = top;
            self.settle_size();
            // Whole to begin with: smaller is for a connection that asks for
            // it, or for the quality with fewer bits.
            self.lighter = top > 1.0 && self.auto * top < START;
        }
    }

    /// The viewer that held the bitrate down is not on this stream any more:
    /// the others do not wait for it to climb back.
    pub(crate) fn start_over(&mut self, now: Instant) {
        let start = Self::new(self.quality).auto / self.top;
        *self = Self {
            top: self.top,
            auto: self.auto.max(start),
            last_change: now,
            ..Self::new(self.quality)
        };
        self.settle_size();
        self.lighter = self.top > 1.0 && self.auto * self.top < START;
        tracing::info!(scale = self.auto, "the picture's bits start over");
    }

    /// Whether the screen hardly changes: see [`QUIET`].
    fn quiet(&self) -> bool {
        let may = self.auto * self.top * f64::from(bitrate(scale::LIGHT.0, scale::LIGHT.1));
        self.sending > 0.0 && self.sending < may * QUIET
    }

    /// Whether the link counts as one that just loses some.
    fn lossy(&self, now: Instant) -> bool {
        self.lossy_until.is_some_and(|until| now < until)
    }

    /// A viewer lost a picture.
    pub(crate) fn loss(&mut self, now: Instant) {
        if self.quality == Quality::Auto && !self.lossy(now) && !self.quiet() {
            self.back_off(0.75, LEAST, now);
        }
    }

    /// Sends `step` of what was sent, but no less than `least`.
    fn back_off(&mut self, step: f64, least: f64, now: Instant) -> bool {
        let least = least / self.top;
        if self.last_loss.is_some_and(|t| now < t + LOSS_GAP) {
            return false;
        }
        self.last_loss = Some(now);
        self.last_change = now;
        self.auto = self.auto.min((self.auto * step).max(least));
        if self.settle_size() {
            // Another size starts with key pictures, which fill the
            // connection for a moment: not to be judged by.
            self.last_loss = Some(now + SIZE_SETTLES);
        }
        true
    }

    /// Follows the scale with the size and the number of the pictures.
    /// Whether the size changed.
    fn settle_size(&mut self) -> bool {
        let was = self.most();
        let bits = self.auto * self.top;
        let follow = |was: bool, (below, from): (f64, f64)| bits < if was { from } else { below };
        self.lighter = self.top > 1.0 && follow(self.lighter, LIGHTER);
        (self.smaller, self.fewer) = (follow(self.smaller, SMALLER), follow(self.fewer, FEWER));
        self.most() != was
    }

    /// Whether the connection carries very little.
    pub(crate) fn smaller(&self) -> bool {
        self.smaller
    }

    /// What the pictures have to fit for the connection; `None` when they
    /// keep their size.
    pub(crate) fn most(&self) -> Option<(u32, u32)> {
        if self.smaller {
            Some(scale::SMALL)
        } else {
            self.lighter.then_some(scale::LIGHT)
        }
    }

    /// A viewer's report: fragments lost per thousand and how much the
    /// pictures queue up on the way (see [`super::wire::Packet::Report`]).
    /// Heavy loss or a growing queue means the connection carries less than
    /// is sent: back off before pictures start to go missing.
    pub(crate) fn report(&mut self, loss_permille: u16, queued_ms: u16, now: Instant) {
        // One report covers half a second: a few pictures. Random loss is
        // for parity and repairs to deal with; only lasting heavy loss or a
        // queue that stays means the connection is full.
        self.loss_average += (f64::from(loss_permille) - self.loss_average) * 0.25;
        self.queued_reports = if queued_ms >= CONGESTED_QUEUE_MS {
            self.queued_reports + 1
        } else {
            0
        };
        // A full connection queues and then drops; random loss does not
        // queue. Only the first calls for sending less.
        let lossy = self.lossy(now) || self.quiet();
        let dropping = !lossy && loss_permille >= FULL_LOSS && queued_ms >= FULL_QUEUE_MS;
        if dropping || queued_ms >= CONGESTED_QUEUE_MS {
            self.congested_until = Some(now + CONGESTION_HOLD);
        }
        // By time and not in a row: the reports of several viewers mix here.
        let late = queued_ms >= if lossy { CONGESTED_QUEUE_MS } else { LATE_QUEUE_MS };
        let stays_late = late
            && self
                .last_late
                .is_some_and(|t| now.duration_since(t) <= LATE_AGAIN);
        if late {
            self.last_late = Some(now);
        }
        let queued = self.queued_reports >= if lossy { LOSSY_QUEUED } else { 2 };
        let full = dropping || queued || (loss_permille >= FLOODED && !self.quiet());
        // What got through is what the connection carries: a little less
        // than that empties its queue.
        let through = 1.0 - f64::from(loss_permille.min(1000)) / 1000.0;
        let carried = self.auto * through;
        if self.just_loses(loss_permille, queued_ms, now) {
            return;
        }
        if full || (!lossy && self.loss_average >= CONGESTED_LOSS) {
            let (step, least) = if full {
                ((through * 0.85).clamp(0.4, 0.75), LEAST_FULL)
            } else {
                (0.75, LEAST)
            };
            if self.back_off(step, least, now) {
                tracing::info!(
                    loss_permille,
                    queued_ms,
                    scale = self.auto,
                    "the picture gets fewer bits"
                );
                if full {
                    self.full = Some((carried.max(LEAST_FULL / self.top), now));
                }
            }
        } else if (!lossy
            && self.loss_average >= f64::from(FULL_LOSS)
            // (Few bits are not what loses them: only a queue keeps it there.)
            && self.auto * self.top >= FEW_BITS)
            || stays_late
        {
            // Not calm: no climbing for now.
            self.last_change = now;
        }
    }

    /// `bytes` of pictures went out to each viewer.
    pub(crate) fn sent(&mut self, bytes: usize, now: Instant) {
        self.sent.0 += bytes;
        let took = now.duration_since(self.sent.1);
        if took >= SENT_EVERY {
            #[allow(clippy::cast_precision_loss)] // a few megabytes
            let bits = self.sent.0 as f64 * 8.0;
            self.sending = bits / took.as_secs_f64();
            self.sent = (0, now);
        }
    }

    /// Whether the link loses some of whatever is sent, seen by a loss that
    /// stays although far less is sent than got through before. Then the
    /// picture gets those bits back: fewer only make it worse.
    fn just_loses(&mut self, loss_permille: u16, queued_ms: u16, now: Instant) -> bool {
        let queued = queued_ms >= CONGESTED_QUEUE_MS;
        let through = 1.0 - f64::from(loss_permille.min(1000)) / 1000.0;
        let arrives = self.sending * through;
        if self
            .proof
            .is_some_and(|(_, _, when)| now.duration_since(when) > PROOF)
        {
            self.proof = None;
        }
        // (With a queue it is more than the link carries for long.)
        if !queued && self.proof.is_none_or(|(most, ..)| arrives >= most) {
            self.proof = Some((arrives, self.auto, now));
        }
        let Some((most, scale, _)) = self.proof else {
            return false;
        };
        if queued {
            self.bare = 0;
        } else if loss_permille < FULL_LOSS {
            self.bare = self.bare.saturating_sub(1);
        } else if self.sending < most * FAR_LESS {
            self.bare += 1;
        }
        if self.bare < BARE_REPORTS || self.lossy(now) {
            return false;
        }
        self.lossy_until = Some(now + LOSSY * (1 << self.lossy_times.min(3)));
        self.lossy_times += 1;
        self.bare = 0;
        self.congested_until = None;
        self.full = None;
        self.auto = self.auto.max(scale);
        (self.last_change, self.last_loss) = (now, Some(now));
        self.settle_size();
        tracing::info!(
            loss_permille,
            queued_ms,
            scale = self.auto,
            "a link that loses some whatever is sent: the picture gets its bits back"
        );
        true
    }

    /// Whether the connection looks full: then lost pieces are not sent
    /// again and parity stays at its minimum.
    pub(crate) fn congested(&self, now: Instant) -> bool {
        self.congested_until.is_some_and(|until| now < until)
    }

    /// The automatic scale now (for the log).
    pub(crate) fn current(&self) -> f64 {
        self.auto
    }

    /// The scale of the base bitrate to use now.
    pub(crate) fn scale(&mut self, now: Instant) -> f64 {
        let most = self.quality.range().1;
        let known = self
            .full
            .is_some_and(|(_, when)| now.duration_since(when) < REMEMBER);
        let few = !known && self.auto * self.top < FEW_BITS;
        let up = (self.auto * if few { 1.4 } else { 1.15 }).min(most);
        let calm = match self.full {
            Some((carried, when)) if now.duration_since(when) < REMEMBER => {
                if up < carried * 0.9 {
                    CALM / 2
                } else {
                    CALM * 2
                }
            }
            _ => CALM,
        };
        if self.auto < most && now.duration_since(self.last_change) >= calm {
            self.last_change = now;
            self.auto = up;
            if self.settle_size() {
                self.last_loss = Some(now + SIZE_SETTLES);
            }
        }
        // Steps of 5%, so tiny changes do not restart the encoder.
        (self.auto * 20.0).round() / 20.0
    }

    /// Send one picture out of this many.
    pub(crate) fn send_every(&self) -> u32 {
        self.quality.send_every().max(if self.fewer { 2 } else { 1 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_backs_off_on_loss_and_recovers_when_calm() {
        let start = Instant::now();
        let mut rate = Rate::new(Quality::Auto);
        assert!((rate.scale(start) - 1.0).abs() < f64::EPSILON);
        rate.loss(start);
        rate.loss(start + Duration::from_millis(500)); // same burst
        assert!((rate.scale(start) - 0.75).abs() < 0.03);
        let later = start + CALM + Duration::from_secs(1);
        assert!(rate.scale(later) > 0.8);
        for step in 0..100 {
            rate.loss(start + LOSS_GAP * (step + 2));
        }
        assert!(rate.scale(start) >= LEAST - 0.03);
    }

    #[test]
    fn reports_of_a_full_connection_back_off_and_mere_loss_does_not() {
        let start = Instant::now();
        let mut rate = Rate::new(Quality::Auto);
        rate.report(10, 5, start);
        assert!((rate.scale(start) - 1.0).abs() < f64::EPSILON);
        rate.report(10, 60, start);
        assert!(
            (rate.scale(start) - 1.0).abs() < f64::EPSILON,
            "one report is not enough"
        );
        rate.report(10, 60, start);
        assert!(rate.scale(start) < 0.8);
        // Some loss keeps it from climbing back.
        let later = start + CALM + Duration::from_secs(1);
        rate.report(60, 0, later);
        rate.report(60, 0, later);
        assert!(rate.scale(later) < 0.8);
        assert!(parity_group(0) > parity_group(20));
        assert!(parity_group(20) > parity_group(200));
    }

    /// The scale after two minutes of `reports` (loss, queue; one for each
    /// viewer) every half second, on a rate that had dropped to its lowest.
    fn after_two_minutes<const N: usize>(reports: impl Fn(u64) -> [(u16, u16); N]) -> f64 {
        let start = Instant::now();
        let mut rate = Rate::new(Quality::Auto);
        rate.auto = LEAST;
        for half in 0..240 {
            let now = start + Duration::from_millis(500 * half);
            for (loss, queued) in reports(half) {
                rate.report(loss, queued, now);
            }
            rate.scale(now);
        }
        rate.current()
    }

    #[test]
    fn a_jittery_or_slightly_lossy_link_still_climbs_back() {
        let jittery = after_two_minutes(|half| [(0, if half % 18 == 0 { 16 } else { 5 })]);
        assert!(jittery > 0.8, "one late report in nine seconds: {jittery}");
        let lossy = after_two_minutes(|_| [(12, 5)]);
        assert!(lossy > 0.8, "steady 1.2% loss: {lossy}");
        // A queue that stays holds it, also when another viewer has none.
        let queue = after_two_minutes(|_| [(0, 20), (0, 0)]);
        assert!(queue < 0.5, "a lasting queue: {queue}");
    }

    #[test]
    fn a_chosen_quality_only_gives_way_to_a_full_connection() {
        let start = Instant::now();
        let mut rate = Rate::new(Quality::High);
        rate.loss(start);
        rate.report(60, 0, start);
        assert!(
            (rate.scale(start) - 1.8).abs() < f64::EPSILON,
            "lost pictures alone"
        );
        rate.report(60, 30, start);
        assert!(rate.scale(start) < 1.4);
        // It comes back by itself, and no higher than was chosen.
        for (quality, most) in [(Quality::High, 1.8), (Quality::Medium, 1.0), (Quality::Low, 0.5)] {
            let mut rate = Rate::new(quality);
            rate.report(300, 60, start);
            assert!(rate.scale(start) < most);
            for second in 0..600 {
                rate.scale(start + Duration::from_secs(second));
            }
            assert!((rate.current() - most).abs() < f64::EPSILON, "{quality:?}");
        }
        assert_eq!(Rate::new(Quality::Low).send_every(), 2);
    }

    #[test]
    fn a_very_slow_upload_gets_smaller_and_then_fewer_pictures() {
        let start = Instant::now();
        let mut rate = Rate::new(Quality::Auto);
        let mut seen = Vec::new();
        for step in 0..8 {
            rate.report(60, 60, start + LOSS_GAP * 2 * step);
            seen.push((rate.smaller(), rate.send_every()));
        }
        assert_eq!(seen[0], (false, 1));
        assert!(seen.contains(&(true, 1)), "smaller first: {seen:?}");
        assert_eq!(seen[7], (true, 2));
        assert!((rate.current() - LEAST_FULL).abs() < f64::EPSILON);
        // Both end again, not at the same scale they began.
        let mut now = start + LOSS_GAP * 16;
        while rate.current() < SMALLER.1 {
            now += Duration::from_secs(1);
            rate.scale(now);
        }
        assert_eq!((rate.smaller(), rate.send_every()), (false, 1));
    }

    /// Reports of a link that carries `carries` (a scale) and loses `loses`
    /// per thousand of everything; its queue jumps about, as over Wi-Fi.
    fn over_a_link(rate: &mut Rate, seconds: u64, carries: f64, loses: u16) -> Vec<f64> {
        let start = Instant::now();
        let mut scales = Vec::new();
        let jumping = [5, 24, 9, 45, 22].into_iter().cycle();
        for (half, jumps) in (0..seconds * 2).zip(jumping) {
            let now = start + Duration::from_millis(500 * half);
            let over = (1.0 - carries / rate.current()).max(0.0);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // under 1000
            let lost = (over * 1000.0) as u16 + loses;
            let queued = if over > 0.0 { 150 } else { jumps };
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 4.5 Mbit/s
            rate.sent((rate.current() * 281_250.0) as usize, now);
            rate.report(lost, queued, now);
            scales.push(rate.scale(now));
        }
        scales
    }

    #[test]
    #[allow(clippy::cast_precision_loss)] // a few hundred
    fn a_link_that_just_loses_some_does_not_take_the_picture_down() {
        for quality in [Quality::Auto, Quality::High] {
            let mut rate = Rate::new(quality);
            let scales = over_a_link(&mut rate, 300, 100.0, 50);
            let average = scales.iter().sum::<f64>() / scales.len() as f64;
            let start = quality.range().0;
            assert!(average > start * 0.75, "{quality:?}: {average}");
        }
        // One that carries little and loses some gets what it carries.
        let mut rate = Rate::new(Quality::High);
        let scales = over_a_link(&mut rate, 300, 0.5, 30);
        let settled = &scales[60..];
        let average = settled.iter().sum::<f64>() / settled.len() as f64;
        assert!((0.25..0.6).contains(&average), "{average}");
    }

    /// From the log of a real session: a menu for minutes, and now and then
    /// one packet of the few it takes is lost.
    #[test]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a few megabits
    fn a_packet_lost_from_a_quiet_screen_is_no_full_connection() {
        let start = Instant::now();
        let losses = [0, 66, 0, 133, 0, 0, 66, 71, 0, 133, 0, 333];
        let queues = [4, 22, 9, 31, 45, 6, 24];
        for (quality, quiet_from) in [(Quality::High, 20), (Quality::High, 0), (Quality::Auto, 20)] {
            let mut rate = Rate::new(quality);
            for half in 0..1200u64 {
                let now = start + Duration::from_millis(500 * half);
                let bits = if half < quiet_from {
                    rate.current() * 4.5e6
                } else {
                    5.0e5
                };
                rate.sent((bits / 16.0) as usize, now);
                let at = half as usize;
                let loss = if half < quiet_from {
                    0
                } else {
                    losses[at % losses.len()]
                };
                rate.report(loss, queues[at % queues.len()], now);
                let scale = rate.scale(now);
                assert!(scale >= quality.range().0 * 0.7, "{quality:?} at {half}: {scale}");
            }
        }
    }

    #[test]
    fn mere_loss_does_not_keep_a_low_picture_down() {
        let start = Instant::now();
        let mut rate = Rate::new(Quality::High);
        for step in 0..12 {
            rate.report(300, 90, start + LOSS_GAP * step);
        }
        assert_eq!(rate.most(), Some(scale::SMALL));
        let begun = start + REMEMBER + LOSS_GAP * 12;
        let losses = [50, 0, 66, 40].into_iter().cycle();
        for (half, loss) in (0..240).zip(losses) {
            let now = begun + Duration::from_millis(500 * half);
            rate.report(loss, 8, now);
            rate.scale(now);
        }
        assert!(rate.current() >= FEW_BITS, "{}", rate.current());
    }

    #[test]
    fn the_bits_start_over_when_the_slow_viewer_is_gone() {
        let start = Instant::now();
        let mut rate = Rate::new(Quality::High);
        rate.set_picture(1920, 1080);
        let begun = rate.current();
        for step in 0..12 {
            rate.report(300, 90, start + LOSS_GAP * step);
        }
        assert_eq!(rate.most(), Some(scale::SMALL));
        rate.start_over(start + LOSS_GAP * 12);
        assert!((rate.current() - begun).abs() < 1e-9);
        assert_eq!((rate.most(), rate.send_every()), (None, 1));
    }

    #[test]
    fn a_1080p_picture_begins_with_the_bits_of_720p_and_shrinks_in_steps() {
        let start = Instant::now();
        let bits = |rate: &Rate| rate.current() * f64::from(bitrate(1920, 1080));
        let mut rate = Rate::new(Quality::High);
        rate.set_picture(1920, 1080);
        assert!((bits(&rate) - 1.8 * f64::from(bitrate(1280, 720))).abs() < 1.0);
        assert_eq!(rate.most(), None, "sent as it is");
        // So are those of the automatic quality, but not of the lowest.
        for (quality, most) in [(Quality::Auto, None), (Quality::Low, Some(scale::LIGHT))] {
            let mut rate = Rate::new(quality);
            rate.set_picture(1920, 1080);
            assert_eq!(rate.most(), most, "{quality:?}");
        }
        // A calm connection gets the rest of its bits.
        let mut calm = Rate::new(Quality::High);
        calm.set_picture(1920, 1080);
        for second in 0..200 {
            calm.scale(start + Duration::from_secs(second));
        }
        assert!((calm.current() - MAX_SCALE).abs() < f64::EPSILON);
        // A full one: 720p, then 540p, then every other picture.
        let mut sizes = vec![rate.most()];
        for step in 0..12 {
            rate.report(60, 60, start + LOSS_GAP * 2 * step);
            if sizes.last() != Some(&rate.most()) {
                sizes.push(rate.most());
            }
        }
        assert_eq!(sizes, [None, Some(scale::LIGHT), Some(scale::SMALL)]);
        assert_eq!(rate.send_every(), 2);
        // No more than what the slowest connection gets of a 720p picture.
        assert!((bits(&rate) - LEAST_FULL * f64::from(bitrate(1280, 720))).abs() < 1.0);
        // Back to 720p pictures: the same bits, and never over the most.
        let before = bits(&rate);
        rate.set_picture(1280, 720);
        assert!((rate.current() * f64::from(bitrate(1280, 720)) - before).abs() < 1.0);
        calm.set_picture(1280, 720);
        assert!(calm.current() <= MAX_SCALE);
    }

    #[test]
    fn only_loss_with_a_queue_counts_as_a_full_connection() {
        let start = Instant::now();
        let mut rate = Rate::new(Quality::Auto);
        // Random loss, no queue: repairs stay on, the bitrate stays.
        rate.report(100, 0, start);
        assert!(!rate.congested(start));
        assert!((rate.scale(start) - 1.0).abs() < f64::EPSILON);
        // Loss while pictures queue up: the connection is full.
        let later = start + Duration::from_secs(1);
        rate.report(60, 30, later);
        assert!(rate.congested(later));
        assert!(rate.scale(later) < 0.8);
        assert!(!rate.congested(later + CONGESTION_HOLD + Duration::from_millis(1)));
    }
}
