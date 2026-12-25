//! Which stream each viewer follows.
//!
//! One viewer on a poor connection used to pull the quality down for all of
//! them: the host has a single encoder, and its automatic bitrate follows
//! the reports of whoever loses pictures. Now each viewer's reports are
//! judged on their own ([`Health`]); a viewer that struggles while another
//! does not moves to a second, lighter stream ([`decide`]), if the PC can
//! encode two ([`affordable`]), and comes back once it has been calm for a
//! while.
//!
//! Two more reasons put a viewer there, for as long as they hold
//! ([`standing`]): its PC cannot keep up with the main stream, or it cannot
//! decode HEVC while others can.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::stream::Which;

/// Smoothed loss (per thousand) that means a connection that cannot take the
/// stream.
const STRUGGLING_LOSS: f64 = 80.0;
/// Pictures queuing up this much (ms) in this many reports in a row.
const QUEUED_MS: u16 = 40;
const QUEUED_REPORTS: u32 = 2;
/// Queueing (ms) that is more than the network shuffling pictures about.
const SIGN_OF_QUEUE_MS: u16 = 30;
/// Loss (per thousand) and queueing that together mean a full connection.
const FULL_LOSS: u16 = 20;
const FULL_QUEUE_MS: u16 = 20;
/// Queueing (ms) in two reports in a row that is not a calm connection (once
/// is jitter).
const UNSETTLED_QUEUE_MS: u16 = 15;
/// Pictures given up on within [`TROUBLE_WINDOW`] that mean the same.
const TROUBLES: usize = 4;
const TROUBLE_WINDOW: Duration = Duration::from_secs(10);
/// A struggling viewer was seen so lately.
const STRUGGLE_MEMORY: Duration = Duration::from_secs(4);
/// How long a viewer must have been calm to return to the main stream.
pub(crate) const CALM_BEFORE_RETURN: Duration = Duration::from_secs(20);
/// The shortest time on the lighter stream, doubled for each time the viewer
/// came back and struggled again.
pub(crate) const MIN_HOLD: Duration = Duration::from_secs(30);
/// The longest.
pub(crate) const MAX_HOLD: Duration = Duration::from_secs(240);
/// A second encoder may use this much of a frame's time, with the first.
pub(crate) const BUDGET: f64 = 0.55;
/// As much when the game is another program: nothing else has to happen in
/// that time but fetching the picture.
pub(crate) const BUDGET_APART: f64 = 0.85;

/// How a viewer's connection is doing, from its own reports.
#[derive(Debug)]
pub(crate) struct Health {
    /// Loss per thousand, smoothed.
    loss_average: f64,
    queued_reports: u32,
    /// The last report showed [`UNSETTLED_QUEUE_MS`].
    late: bool,
    /// The last time a report showed a full connection.
    last_full: Option<Instant>,
    /// The last time a report showed pictures queuing up on the way (a link
    /// filling up, not loss alone).
    last_queued: Option<Instant>,
    /// The last time the connection was not calm (some loss, some queue).
    last_unsettled: Instant,
    /// When pictures were given up on lately.
    troubles: VecDeque<Instant>,
}

impl Health {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            loss_average: 0.0,
            queued_reports: 0,
            late: false,
            last_full: None,
            last_queued: None,
            last_unsettled: now,
            troubles: VecDeque::new(),
        }
    }

    /// A report: fragments lost per thousand and how much the pictures queue
    /// up on the way.
    pub(crate) fn report(&mut self, loss_permille: u16, queued_ms: u16, now: Instant) {
        self.loss_average += (f64::from(loss_permille) - self.loss_average) * 0.25;
        self.queued_reports = if queued_ms >= QUEUED_MS {
            self.queued_reports + 1
        } else {
            0
        };
        if loss_permille >= FULL_LOSS && queued_ms >= FULL_QUEUE_MS {
            self.last_full = Some(now);
        }
        if queued_ms >= SIGN_OF_QUEUE_MS {
            self.last_queued = Some(now);
        }
        let late = queued_ms >= UNSETTLED_QUEUE_MS;
        let stays_late = late && self.late;
        self.late = late;
        if self.loss_average >= f64::from(FULL_LOSS) || stays_late {
            self.last_unsettled = now;
        }
    }

    /// The viewer gave up on a picture (and asked for a key or recovery one).
    pub(crate) fn trouble(&mut self, now: Instant) {
        self.troubles.push_back(now);
        self.last_unsettled = now;
        self.forget(now);
    }

    fn forget(&mut self, now: Instant) {
        while self
            .troubles
            .front()
            .is_some_and(|&t| now.duration_since(t) > TROUBLE_WINDOW)
        {
            self.troubles.pop_front();
        }
    }

    /// Whether this connection cannot take the stream it gets.
    pub(crate) fn struggling(&mut self, now: Instant) -> bool {
        self.forget(now);
        // Loss alone is not a reason: random loss does not get better on a
        // lighter stream (it loses as many pictures, and halves the quality
        // for nothing), parity and repairs are for it. A link that cannot take
        // the stream shows it as pictures queuing up, with or without loss.
        let queuing = self
            .last_queued
            .is_some_and(|t| now.duration_since(t) < STRUGGLE_MEMORY);
        self.queued_reports >= QUEUED_REPORTS
            || (queuing && (self.loss_average >= STRUGGLING_LOSS || self.troubles.len() >= TROUBLES))
            || self
                .last_full
                .is_some_and(|t| now.duration_since(t) < STRUGGLE_MEMORY)
    }

    /// How long the connection has been calm.
    pub(crate) fn calm_for(&self, now: Instant) -> Duration {
        now.duration_since(self.last_unsettled)
    }

    /// Forgets the past, as after changing stream: what was measured was
    /// about the other one.
    pub(crate) fn restart(&mut self, now: Instant) {
        *self = Self::new(now);
    }
}

/// What [`decide`] needs to know about a viewer.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Candidate {
    pub(crate) player: u8,
    pub(crate) stream: Which,
    /// The viewer can follow the lighter stream.
    pub(crate) can_split: bool,
    /// The viewer stays where it is, whatever its connection does: it chose
    /// the lighter stream, or has another reason to be there.
    pub(crate) pinned: bool,
    pub(crate) struggling: bool,
    pub(crate) calm_for: Duration,
    /// How long it has been on its stream, and how long it must stay on the
    /// lighter one.
    pub(crate) on_stream_for: Duration,
    pub(crate) hold: Duration,
}

/// Why a viewer is on the lighter stream (its own choice apart).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    /// Its connection cannot take the main stream.
    Link,
    /// Its PC cannot keep up with the main stream.
    SlowPc,
    /// It does not decode HEVC, and the main stream is HEVC for the others.
    NoHevc,
}

/// What [`standing`] needs to know about a viewer.
#[derive(Debug, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)] // independent facts
pub(crate) struct Needs {
    pub(crate) stream: Which,
    /// The viewer can follow the lighter stream.
    pub(crate) can_split: bool,
    /// It chose the main stream, or the lighter one, itself.
    pub(crate) wants_main: bool,
    pub(crate) wants_low: bool,
    /// It is on the lighter stream because of its connection.
    pub(crate) link: bool,
    /// It said that its PC cannot keep up.
    pub(crate) slow: bool,
    /// Whether it decodes HEVC (`None`: it has not said yet).
    pub(crate) hevc: Option<bool>,
}

/// What the host can do about the viewers' needs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Means {
    /// A lighter stream may run.
    pub(crate) low: bool,
    /// The host can make HEVC, as far as it knows.
    pub(crate) hevc: bool,
    /// The main stream was exact RGB lately, better than anything the lighter
    /// one has: nobody is moved there just for HEVC.
    pub(crate) exact: bool,
}

/// The reason each viewer belongs on the lighter stream for as long as it
/// holds, whatever its connection does (`None`: no such reason).
///
/// Viewers without HEVC only move when that makes the main stream HEVC: not
/// for a viewer that has to stay there without it.
pub(crate) fn standing(viewers: &[Needs], means: Means) -> Vec<Option<Why>> {
    let movable = |v: &Needs| means.low && v.can_split && !v.wants_main;
    let slow = |v: &Needs| v.slow && movable(v);
    let on_main = |v: &&Needs| !slow(v) && !v.wants_low && !v.link;
    let hevc = means.hevc
        && viewers.iter().filter(on_main).any(|v| v.hevc == Some(true))
        && viewers
            .iter()
            .filter(on_main)
            .all(|v| v.hevc != Some(false) || movable(v));
    viewers
        .iter()
        .map(|v| {
            if v.wants_low {
                None
            } else if slow(v) {
                Some(Why::SlowPc)
            } else if hevc && v.hevc == Some(false) && movable(v) && (!means.exact || v.stream == Which::Low)
            {
                Some(Why::NoHevc)
            } else {
                None
            }
        })
        .collect()
}

/// Whether a stream may be HEVC: `viewers` are those that follow it (see
/// [`Needs::hevc`]). One that has not said what it can do yet, which it does
/// with its first packets, does not count either way.
pub(crate) fn takes_hevc(viewers: impl IntoIterator<Item = Option<bool>>) -> bool {
    let mut some = false;
    for hevc in viewers {
        match hevc {
            Some(true) => some = true,
            Some(false) => return false,
            None => {}
        }
    }
    some
}

/// A viewer changing stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Move {
    ToLow(u8),
    ToMain(u8),
}

/// The change of stream to make now, if any (one at a time). `allowed` says
/// whether a second encoder is permitted at all.
pub(crate) fn decide(viewers: &[Candidate], allowed: bool) -> Option<Move> {
    // Back first: a viewer that has been calm for long enough.
    if let Some(back) = viewers.iter().find(|v| {
        v.stream == Which::Low && !v.pinned && v.on_stream_for >= v.hold && v.calm_for >= CALM_BEFORE_RETURN
    }) {
        // Not while it would put a struggling viewer back with healthy ones
        // only to move again: it is calm, so go.
        return Some(Move::ToMain(back.player));
    }
    if !allowed {
        return None;
    }
    // A struggling viewer on the main stream moves to the lighter one only
    // if somebody else on the main stream is fine (else the main stream has
    // to follow everyone down anyway).
    let healthy = viewers
        .iter()
        .filter(|v| v.stream == Which::Main && !v.struggling)
        .count();
    if healthy == 0 {
        return None;
    }
    viewers
        .iter()
        .find(|v| v.stream == Which::Main && v.struggling && v.can_split && !v.pinned)
        .map(|v| Move::ToLow(v.player))
}

/// How long a viewer that came back and struggled again stays on the lighter
/// stream: doubles with each time.
pub(crate) fn hold_for(strikes: u32) -> Duration {
    MIN_HOLD
        .saturating_mul(1u32.checked_shl(strikes.min(8)).unwrap_or(256))
        .min(MAX_HOLD)
}

/// Whether encoding a second stream fits: `main_ms` is the time the main
/// encoder takes for a picture, `low_ms` the lighter one's (when it runs, else
/// a guess), and a frame lasts `frame_ms`. The lighter stream encodes every
/// picture too.
pub(crate) fn affordable(main_ms: f64, low_ms: f64, frame_ms: f64, budget: f64) -> bool {
    main_ms + low_ms <= frame_ms * budget
}

/// Whether the lighter stream may be tried before it was ever measured:
/// `guess_ms` is only a guess, so it only rules out
/// a main encoder that leaves no room, or two that do not even fit in a frame.
/// A try that turns out too slow is undone.
pub(crate) fn worth_trying(main_ms: f64, guess_ms: f64, frame_ms: f64, budget: f64) -> bool {
    affordable(main_ms, 0.0, frame_ms, budget) && main_ms + guess_ms <= frame_ms
}

/// A guess of what encoding a picture of `pixels` takes the CPU (ms), until
/// the lighter encoder has run: `OpenH264` at low bitrates.
pub(crate) fn guess_encode_ms(pixels: u32) -> f64 {
    f64::from(pixels) * 0.000_011 + 0.4
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewer(player: u8, stream: Which, struggling: bool) -> Candidate {
        Candidate {
            player,
            stream,
            can_split: true,
            pinned: false,
            struggling,
            calm_for: Duration::ZERO,
            on_stream_for: Duration::from_secs(5),
            hold: MIN_HOLD,
        }
    }

    /// A viewer on the main stream that takes HEVC and is well.
    const FINE: Needs = Needs {
        stream: Which::Main,
        can_split: true,
        wants_main: false,
        wants_low: false,
        link: false,
        slow: false,
        hevc: Some(true),
    };
    const OLD: Needs = Needs {
        hevc: Some(false),
        ..FINE
    };
    const ALL: Means = Means {
        low: true,
        hevc: true,
        exact: false,
    };

    /// What is the case, the viewers, what the host can do and each reason.
    type Case<'a> = (&'a str, &'a [Needs], Means, &'a [Option<Why>]);

    #[test]
    #[allow(clippy::too_many_lines)] // one table
    fn who_belongs_on_the_lighter_stream_and_why() {
        let slow = Needs { slow: true, ..OLD };
        let stuck = Needs {
            can_split: false,
            ..OLD
        };
        let max = Needs {
            wants_main: true,
            ..OLD
        };
        let saver = Needs {
            wants_low: true,
            stream: Which::Low,
            ..OLD
        };
        let tight = Needs {
            link: true,
            stream: Which::Low,
            ..FINE
        };
        let unheard = Needs {
            can_split: false,
            hevc: None,
            ..FINE
        };
        let moved = Needs {
            stream: Which::Low,
            ..OLD
        };
        let no_low = Means { low: false, ..ALL };
        let no_hevc = Means { hevc: false, ..ALL };
        let exact = Means { exact: true, ..ALL };
        let (pc, codec) = (Some(Why::SlowPc), Some(Why::NoHevc));
        #[rustfmt::skip]
        let table: &[Case<'_>] = &[
            ("all take HEVC", &[FINE, FINE], ALL, &[None, None]),
            ("one does not", &[FINE, FINE, OLD], ALL, &[None, None, codec]),
            ("two do not", &[FINE, OLD, OLD], ALL, &[None, codec, codec]),
            ("nobody does", &[OLD, OLD], ALL, &[None, None]),
            ("alone without", &[OLD], ALL, &[None]),
            ("it stays there", &[FINE, moved], ALL, &[None, codec]),
            ("the last with HEVC left", &[moved], ALL, &[None]),
            ("a slow PC", &[FINE, slow], ALL, &[None, pc]),
            ("a slow PC alone", &[slow], ALL, &[pc]),
            (
                "slow, and no HEVC on the host",
                &[FINE, slow],
                no_hevc,
                &[None, pc],
            ),
            (
                "slow, but it chose the best",
                &[FINE, Needs { slow: true, ..max }],
                ALL,
                &[None, None],
            ),
            (
                "slow, but an old version",
                &[FINE, Needs { slow: true, ..stuck }],
                ALL,
                &[None, None],
            ),
            ("no HEVC on the host", &[FINE, OLD], no_hevc, &[None, None]),
            (
                "no lighter stream",
                &[FINE, OLD, slow],
                no_low,
                &[None, None, None],
            ),
            ("one that chose the best", &[FINE, max], ALL, &[None, None]),
            (
                "moving one would not do",
                &[FINE, max, OLD],
                ALL,
                &[None, None, None],
            ),
            (
                "nor with a version that stays",
                &[FINE, stuck, moved],
                ALL,
                &[None, None, None],
            ),
            ("a chosen lighter stream", &[FINE, saver], ALL, &[None, None]),
            (
                "a full link is not in the way",
                &[FINE, OLD, tight],
                ALL,
                &[None, codec, None],
            ),
            (
                "nor does it make HEVC worth it",
                &[OLD, tight],
                ALL,
                &[None, None],
            ),
            ("nobody known without it", &[FINE, unheard], ALL, &[None, None]),
            ("exact pictures are better", &[FINE, OLD], exact, &[None, None]),
            (
                "but nobody goes back for them",
                &[FINE, moved],
                exact,
                &[None, codec],
            ),
        ];
        for (what, viewers, means, want) in table {
            assert_eq!(standing(viewers, *means), *want, "{what}");
        }
    }

    #[test]
    fn a_stream_is_hevc_when_somebody_takes_it_and_nobody_does_not() {
        assert!(!takes_hevc([]));
        assert!(takes_hevc([Some(true), Some(true)]));
        assert!(!takes_hevc([Some(true), Some(false)]));
        assert!(takes_hevc([Some(true), None]));
        assert!(!takes_hevc([None]));
    }

    #[test]
    fn heavy_loss_or_a_queue_is_a_struggling_viewer_and_mild_loss_is_not() {
        let start = Instant::now();
        let mut mild = Health::new(start);
        for i in 0..40 {
            mild.report(30, 5, start + Duration::from_millis(500 * i));
        }
        assert!(!mild.struggling(start + Duration::from_secs(20)));
        // Heavy random loss with flat delay: repairs are for it, not a lighter
        // stream.
        let mut random = Health::new(start);
        for i in 0..20 {
            random.report(150, 0, start + Duration::from_millis(500 * i));
        }
        assert!(!random.struggling(start + Duration::from_secs(10)));
        // Heavy loss with the pictures queuing up: a link that is full.
        let mut heavy = Health::new(start);
        for i in 0..20 {
            heavy.report(150, 30, start + Duration::from_millis(500 * i));
        }
        assert!(heavy.struggling(start + Duration::from_secs(10)));
        let mut queued = Health::new(start);
        queued.report(0, 60, start);
        assert!(!queued.struggling(start));
        queued.report(0, 60, start + Duration::from_millis(500));
        assert!(queued.struggling(start + Duration::from_millis(500)));
        queued.report(0, 0, start + Duration::from_secs(1));
        assert!(!queued.struggling(start + Duration::from_secs(1)));
    }

    #[test]
    fn a_jittery_report_now_and_then_is_still_a_calm_connection() {
        let start = Instant::now();
        let mut health = Health::new(start);
        let at = |half: u64| start + Duration::from_millis(500 * half);
        for i in 0..120 {
            health.report(12, if i % 18 == 0 { 16 } else { 5 }, at(i));
        }
        assert!(health.calm_for(at(120)) >= CALM_BEFORE_RETURN);
        // A queue that stays is not.
        health.report(0, 16, at(120));
        health.report(0, 16, at(121));
        assert_eq!(health.calm_for(at(121)), Duration::ZERO);
    }

    #[test]
    fn a_720p_picture_is_tried_and_what_cannot_fit_is_not() {
        let frame = 1000.0 / 60.0;
        assert!(worth_trying(3.0, guess_encode_ms(1280 * 720), frame, BUDGET));
        // The main encoder alone takes the budget, or the guess is far out.
        assert!(!worth_trying(10.0, guess_encode_ms(256 * 240), frame, BUDGET));
        assert!(!worth_trying(3.0, guess_encode_ms(1920 * 1080), frame, BUDGET));
    }

    #[test]
    fn pictures_given_up_on_again_and_again_with_a_queue_are_a_struggling_viewer() {
        let start = Instant::now();
        let mut health = Health::new(start);
        health.report(0, 30, start);
        for i in 0..3 {
            health.trouble(start + Duration::from_secs(i));
        }
        assert!(!health.struggling(start + Duration::from_secs(3)));
        health.trouble(start + Duration::from_secs(3));
        assert!(health.struggling(start + Duration::from_secs(3)));
        // Forgotten after a while.
        assert!(!health.struggling(start + Duration::from_secs(30)));
        assert!(health.calm_for(start + Duration::from_secs(30)) >= Duration::from_secs(20));
    }

    #[test]
    fn a_struggling_viewer_moves_only_when_somebody_else_is_fine() {
        let both = [viewer(2, Which::Main, true), viewer(3, Which::Main, false)];
        assert_eq!(decide(&both, true), Some(Move::ToLow(2)));
        // Nobody to protect: the one stream follows both.
        let all = [viewer(2, Which::Main, true), viewer(3, Which::Main, true)];
        assert_eq!(decide(&all, true), None);
        let alone = [viewer(2, Which::Main, true)];
        assert_eq!(decide(&alone, true), None);
        // No room for a second encoder.
        assert_eq!(decide(&both, false), None);
        // A viewer that cannot follow the lighter stream stays (v0.14.x).
        let mut old = both;
        old[0].can_split = false;
        assert_eq!(decide(&old, true), None);
    }

    #[test]
    fn a_viewer_comes_back_after_its_hold_and_a_calm_spell() {
        let mut low = viewer(2, Which::Low, false);
        let other = viewer(3, Which::Main, false);
        assert_eq!(decide(&[low, other], true), None);
        low.on_stream_for = MIN_HOLD;
        assert_eq!(decide(&[low, other], true), None, "not calm yet");
        low.calm_for = CALM_BEFORE_RETURN;
        assert_eq!(decide(&[low, other], true), Some(Move::ToMain(2)));
        // Even without room for a second encoder: back is always allowed.
        assert_eq!(decide(&[low, other], false), Some(Move::ToMain(2)));
    }

    #[test]
    fn a_viewer_that_chose_its_stream_is_never_moved_by_the_balance() {
        let mut chosen = [viewer(2, Which::Main, true), viewer(3, Which::Main, false)];
        chosen[0].pinned = true;
        assert_eq!(decide(&chosen, true), None, "a chosen main stream stays");
        let mut saver = viewer(2, Which::Low, false);
        saver.pinned = true;
        saver.on_stream_for = MIN_HOLD;
        saver.calm_for = CALM_BEFORE_RETURN;
        let other = viewer(3, Which::Main, false);
        assert_eq!(
            decide(&[saver, other], true),
            None,
            "a chosen lighter stream stays"
        );
    }

    #[test]
    fn the_hold_doubles_and_is_capped() {
        assert_eq!(hold_for(0), MIN_HOLD);
        assert_eq!(hold_for(1), MIN_HOLD * 2);
        assert_eq!(hold_for(2), MIN_HOLD * 4);
        assert_eq!(hold_for(10), MAX_HOLD);
    }

    #[test]
    fn a_second_encoder_needs_room_in_the_frame() {
        // 60 pictures a second: 16.7 ms each; the budget is about 9 ms.
        assert!(affordable(3.0, 3.0, 16.7, BUDGET));
        assert!(!affordable(8.0, 4.0, 16.7, BUDGET));
        // There is more time when the game is another program, not all of it.
        assert!(affordable(8.0, 4.0, 16.7, BUDGET_APART));
        assert!(!affordable(10.0, 5.0, 16.7, BUDGET_APART));
        // A slow PC (30 pictures a second of game) has more time per frame.
        assert!(affordable(8.0, 4.0, 33.3, BUDGET));
        assert!(guess_encode_ms(640 * 480) < 5.0);
        assert!(guess_encode_ms(1280 * 720) > guess_encode_ms(640 * 480));
    }
}
