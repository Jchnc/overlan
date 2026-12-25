//! Screen-share packets on UDP.
//!
//! Every packet starts with `b"OS"`, a version byte and a kind byte. Video
//! frames (H.264, HEVC or negotiated RGB) are cut into fragments that fit one datagram,
//! followed by a few parity fragments: parity fragment `g` is the XOR of the
//! data fragments `i` with `i % parity == g`, so any one loss in each group
//! (and a burst of up to `parity` losses in a row) is repaired on arrival.
//! What parity cannot repair the viewer asks for again ([`Packet::Nack`]);
//! only when that fails too does it need a new key frame.

use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::pad::Pad;

/// Largest payload of one datagram: stays under the Overlan tunnel's MTU.
pub(crate) const MAX_PAYLOAD: usize = 1100;

const MAGIC: [u8; 2] = *b"OS";
/// 3: parity fragments, time stamps, repair requests and viewer reports.
const VERSION: u8 = 3;

const KIND_VIDEO: u8 = 1;
const KIND_AUDIO: u8 = 2;
const KIND_INPUT: u8 = 3;
const KIND_KEY_REQUEST: u8 = 4;
const KIND_HELLO: u8 = 5;
const KIND_BYE: u8 = 6;
const KIND_PING: u8 = 7;
const KIND_PONG: u8 = 8;
const KIND_NACK: u8 = 9;
const KIND_REPORT: u8 = 10;
/// Opus sound. Unknown to v0.14.x, which ignores packets of a kind it does
/// not know, so it is sent only to viewers that announced they can play it.
const KIND_AUDIO_OPUS: u8 = 11;
/// A viewer decoded the frame that marked a long-term reference. Unknown to
/// v0.14.x, which ignores it (and is never sent it: see [`CAP_RECOVER`]).
const KIND_LTR_MARK: u8 = 12;
/// A viewer lost pictures and asks for one that refers to a long-term
/// reference instead of a whole key frame.
const KIND_RECOVER: u8 = 13;
/// A viewer's choice of picture quality ([`Packet::Prefer`]). Unknown to
/// v0.14.x and v0.15.0, which ignore it (and are never sent it: see
/// [`CAP_QUALITY`]).
const KIND_PREFER: u8 = 14;
/// What the host gives a viewer ([`Packet::StreamState`]): the answer to
/// [`Packet::Prefer`], repeated about every second and whenever it changes.
const KIND_STREAM_STATE: u8 = 15;
/// How a viewer holds its Wii remote ([`Packet::Remote`]), and the host's
/// answer. Unknown to older versions, which ignore it (and are never sent
/// it: see [`CAP_REMOTE`]).
const KIND_REMOTE: u8 = 16;

// Nightly-only kinds live from 0x80 up, so the kinds upstream adds in order
// (16, 17...) never collide with them. Every released version ignores them.
const KIND_CHALLENGE: u8 = 0x80;
const KIND_BOUND: u8 = 0x81;
const KIND_LEAVE: u8 = 0x82;
// Old readers ignore unknown kinds instead of feeding RGB data to H.264.
const KIND_EXACT: u8 = 0x83;
// Old readers ignore unknown kinds too: the host only confirms a seat the
// viewer already echoes.
const KIND_CONFIRMED: u8 = 0x84;
/// A video fragment whose bitstream is HEVC: only for viewers that announced
/// [`CAP_HEVC`]; every other reader ignores the kind.
const KIND_HEVC: u8 = 0x85;
/// Whether a viewer's PC keeps up with the stream ([`Packet::PcSlow`]). Older
/// hosts ignore it.
const KIND_PC_SLOW: u8 = 0x86;
/// How the pictures do at a viewer, in words ([`Packet::Note`]). Older hosts
/// ignore it.
const KIND_NOTE: u8 = 0x87;
/// The longest note, in bytes.
pub(crate) const MAX_NOTE: usize = 1000;

/// Offers append a nonce to the v3 input old hosts already understand.
/// Only echoing a fresh host challenge confirms both the seat and RGB support.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Binding {
    Legacy,
    Offer(u64),
    /// The client nonce and the seat challenge it was offered.
    Bound {
        client: u64,
        seat: u64,
    },
}

/// What a viewer can do beyond what v0.14.x could, announced in the byte after
/// [`Packet::Hello`]'s kind (v0.14.x ignores bytes after a `Hello`, and sends
/// none, which reads as no capabilities here). The packet version stays 3.
pub(crate) const CAP_OPUS: u8 = 1;
/// The sender can repair losses without a key frame: a viewer announcing it
/// reports long-term reference marks and asks for [`Packet::Recover`]; a host
/// announcing it (in its own `Hello`) answers with recovery pictures.
pub(crate) const CAP_RECOVER: u8 = 2;
/// A viewer announcing it follows a lower-rate stream (see [`Fragment::half`]).
pub(crate) const CAP_PROFILES: u8 = 4;
/// The sender knows [`Packet::Prefer`] and [`Packet::StreamState`]: a viewer
/// announcing it can choose its picture quality, a host announcing it honours
/// the choice and says what each viewer gets.
pub(crate) const CAP_QUALITY: u8 = 16;
/// A host announcing it plays Wii remotes and lets each viewer choose how its
/// own is held ([`Packet::Remote`]).
pub(crate) const CAP_REMOTE: u8 = 32;
/// A viewer announcing it decodes HEVC on its graphics card right now. It may
/// take that back at any time with a `Hello` without it.
pub(crate) const CAP_HEVC: u8 = 64;

/// [`Packet::StreamState`] flag: the choice cannot be honoured at the moment
/// (the lighter stream was asked for and the PC cannot encode it).
pub(crate) const STATE_LIMITED: u8 = 1;
/// [`Packet::StreamState`] flags: why the host put the viewer on the lighter
/// stream, when it is not the connection. Older viewers ignore them.
pub(crate) const STATE_SLOW_PC: u8 = 2;
pub(crate) const STATE_NO_HEVC: u8 = 4;

/// Most Opus frames one datagram carries (the newest and the copies of the
/// ones before it).
pub(crate) const MAX_OPUS_FRAMES: usize = 4;

/// Size of the video fragment header after the common header.
pub(crate) const VIDEO_HEADER: usize = 4 + 2 + 2 + 1 + 1 + 2 + 2 + 2 + 4 + 4;
/// Bitstream bytes in one fragment.
pub(crate) const CHUNK: usize = MAX_PAYLOAD - VIDEO_HEADER;
/// Most fragments a [`Packet::Nack`] lists.
pub(crate) const MAX_NACK: usize = 256;

/// Video fragment flags.
const FLAG_KEY: u8 = 1;
const FLAG_RESENT: u8 = 2;
/// The picture refers to a long-term reference, not to the picture before it:
/// a viewer that lost pictures goes on from here without a key frame.
const FLAG_RECOVERY: u8 = 4;
/// A lower-rate stream: only every other picture number is sent in it.
const FLAG_HALF: u8 = 8;
/// The picture is marked as a long-term reference ([`KIND_HEVC`] only: an
/// H.264 picture says so itself).
const FLAG_MARKED: u8 = 16;

/// What a video frame looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Picture {
    pub(crate) width: u16,
    pub(crate) height: u16,
    /// Display aspect ratio × 1000.
    pub(crate) aspect_milli: u16,
}

/// How a picture is coded on the wire (its packet kind says so).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Coding {
    #[default]
    H264,
    /// `marked`: the picture is marked as a long-term reference.
    Hevc { marked: bool },
    /// Raw RGB (see [`KIND_EXACT`]); always a key picture.
    Exact,
}

/// What kind of picture a frame carries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Kind {
    /// A key picture: nothing before it is needed.
    pub(crate) key: bool,
    /// Refers to a long-term reference, not to the picture before it.
    pub(crate) recovery: bool,
    /// In a lower-rate stream, where picture numbers step by two.
    pub(crate) half: bool,
    pub(crate) coding: Coding,
}

impl Kind {
    /// A key picture or an ordinary one.
    #[cfg(test)]
    pub(crate) const fn key(key: bool) -> Self {
        Self {
            key,
            recovery: false,
            half: false,
            coding: Coding::H264,
        }
    }

    /// A negotiated exact RGB picture.
    pub(crate) const EXACT: Self = Self {
        key: true,
        recovery: false,
        half: false,
        coding: Coding::Exact,
    };
}

/// One video fragment's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // the flags of the header
pub(crate) struct Fragment {
    pub(crate) frame: u32,
    /// Below `count`: data; from `count` on: parity.
    pub(crate) index: u16,
    /// Data fragments of the frame.
    pub(crate) count: u16,
    /// Parity fragments of the frame.
    pub(crate) parity: u8,
    pub(crate) key: bool,
    /// Refers to a long-term reference (see [`FLAG_RECOVERY`]).
    pub(crate) recovery: bool,
    /// Belongs to a lower-rate stream, where picture numbers step by two.
    pub(crate) half: bool,
    pub(crate) coding: Coding,
    /// A copy sent again on request.
    pub(crate) resent: bool,
    pub(crate) picture: Picture,
    /// When the host made the picture ([`wall_ms`]).
    pub(crate) stamp: u32,
    /// Bitstream bytes of the whole frame.
    pub(crate) size: u32,
}

impl Fragment {
    /// Raw RGB of a negotiated exact picture.
    pub(crate) fn exact(&self) -> bool {
        self.coding == Coding::Exact
    }
}

/// A decoded packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Packet<'a> {
    Video {
        fragment: Fragment,
        data: &'a [u8],
    },
    Audio {
        seq: u32,
        rate: u32,
        data: &'a [u8],
    },
    /// Opus sound at 48 kHz stereo: `frames` are consecutive Opus frames
    /// (oldest first, the last one is `seq`), so a lost datagram is made up
    /// for by the next one.
    AudioOpus {
        seq: u32,
        /// When the host had made the newest frame's sound ([`wall_ms`]).
        stamp: u32,
        frames: Vec<&'a [u8]>,
    },
    /// The viewer's controls (sent every frame; the newest `seq` wins).
    Input {
        binding: Binding,
        seq: u32,
        pad: Pad,
        /// When the viewer read them ([`wall_ms`]).
        stamp: u32,
    },
    Challenge {
        client: u64,
        seat: u64,
    },
    /// The host accepted this client's bound controls for this seat.
    Confirmed {
        client: u64,
        seat: u64,
    },
    Leave {
        seat: u64,
    },
    /// The viewer lost a frame for good and needs a fresh key frame.
    KeyRequest,
    /// The viewer decoded `frame`, which marked a long-term reference (the
    /// decoder's own numbers: the key frame period and the marked picture's
    /// `frame_num`).
    LtrMark {
        frame: u32,
        idr: u32,
        num: i32,
    },
    /// The viewer lost pictures (the newest it heard of is `newest`) and
    /// asks for a picture that refers to a long-term reference; a key frame
    /// does as well.
    Recover {
        newest: u32,
    },
    /// The viewer is still there, and what it can do ([`CAP_OPUS`]...).
    Hello {
        caps: u8,
    },
    /// The viewer leaves.
    Bye,
    /// Asks for a [`Packet::Pong`] with the same stamp (both ways): the
    /// round trip is the ping.
    Ping {
        stamp: u32,
    },
    Pong {
        stamp: u32,
    },
    /// Send these fragments of `frame` again (empty: the whole frame).
    Nack {
        frame: u32,
        missing: Vec<u16>,
    },
    /// The viewer's choice of picture quality (`pref`, see
    /// `share::preference::Preference`), numbered by `seq` so the host's
    /// answer says which choice it is about.
    Prefer {
        pref: u8,
        seq: u8,
    },
    /// What a viewer gets, from the host: the choice it holds for them
    /// (`pref`, numbered `seq`), the stream they follow (0 main, 1 lighter),
    /// the host's own quality setting and the `STATE_*` flags.
    StreamState {
        pref: u8,
        seq: u8,
        stream: u8,
        quality: u8,
        flags: u8,
    },
    /// How a viewer's Wii remote is held (`style`, see `wiimote::Style`),
    /// numbered by `seq`: a viewer asks with it, and the host says what it
    /// holds for that viewer, with the number of the choice it answers. A
    /// host that changes it for its viewer counts on from the last number.
    Remote {
        style: u8,
        seq: u8,
    },
    /// Whether the viewer's PC (not its connection) is too slow for the
    /// stream it gets. Each change has its own `seq` and is told a few times;
    /// while `slow` it is told again every second.
    PcSlow {
        slow: bool,
        seq: u8,
    },
    /// How the pictures are arriving at a viewer (every half second).
    Report {
        /// Fragments that did not arrive, per thousand.
        loss_permille: u16,
        /// How much longer than their quickest pictures take to arrive now,
        /// in milliseconds: a queue building up somewhere on the way.
        queued_ms: u16,
    },
    /// Figures of a viewer for the host's log (`name=value` pairs, every few
    /// seconds): only ever written down.
    Note {
        text: &'a str,
    },
}

impl Packet<'_> {
    #[allow(clippy::too_many_lines)] // one arm per kind of packet
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAX_PAYLOAD + 32);
        out.extend_from_slice(&MAGIC);
        out.push(VERSION);
        match self {
            Self::Video { fragment, data } => {
                let f = fragment;
                out.push(match f.coding {
                    Coding::H264 => KIND_VIDEO,
                    Coding::Hevc { .. } => KIND_HEVC,
                    Coding::Exact => KIND_EXACT,
                });
                let marked = f.coding == Coding::Hevc { marked: true };
                out.extend_from_slice(&f.frame.to_le_bytes());
                out.extend_from_slice(&f.index.to_le_bytes());
                out.extend_from_slice(&f.count.to_le_bytes());
                out.push(f.parity);
                out.push(
                    if f.key { FLAG_KEY } else { 0 }
                        | if f.resent { FLAG_RESENT } else { 0 }
                        | if f.recovery { FLAG_RECOVERY } else { 0 }
                        | if f.half { FLAG_HALF } else { 0 }
                        | if marked { FLAG_MARKED } else { 0 },
                );
                out.extend_from_slice(&f.picture.width.to_le_bytes());
                out.extend_from_slice(&f.picture.height.to_le_bytes());
                out.extend_from_slice(&f.picture.aspect_milli.to_le_bytes());
                out.extend_from_slice(&f.stamp.to_le_bytes());
                out.extend_from_slice(&f.size.to_le_bytes());
                out.extend_from_slice(data);
            }
            Self::Audio { seq, rate, data } => {
                out.push(KIND_AUDIO);
                out.extend_from_slice(&seq.to_le_bytes());
                out.extend_from_slice(&rate.to_le_bytes());
                out.extend_from_slice(data);
            }
            Self::Input {
                binding,
                seq,
                pad,
                stamp,
            } => {
                out.push(if matches!(binding, Binding::Bound { .. }) {
                    KIND_BOUND
                } else {
                    KIND_INPUT
                });
                out.extend_from_slice(&seq.to_le_bytes());
                out.extend_from_slice(&pad.buttons.to_le_bytes());
                out.extend(pad.sticks.map(|v| v.to_le_bytes()[0]));
                out.extend_from_slice(&stamp.to_le_bytes());
                match binding {
                    Binding::Offer(id) => out.extend_from_slice(&id.to_le_bytes()),
                    Binding::Bound { client, seat } => {
                        out.extend_from_slice(&client.to_le_bytes());
                        out.extend_from_slice(&seat.to_le_bytes());
                    }
                    Binding::Legacy => {}
                }
            }
            Self::Challenge { client, seat } => {
                out.push(KIND_CHALLENGE);
                out.extend_from_slice(&client.to_le_bytes());
                out.extend_from_slice(&seat.to_le_bytes());
            }
            Self::Confirmed { client, seat } => {
                out.push(KIND_CONFIRMED);
                out.extend_from_slice(&client.to_le_bytes());
                out.extend_from_slice(&seat.to_le_bytes());
            }
            Self::Leave { seat } => {
                out.push(KIND_LEAVE);
                out.extend_from_slice(&seat.to_le_bytes());
            }
            Self::KeyRequest => out.push(KIND_KEY_REQUEST),
            Self::LtrMark { frame, idr, num } => {
                out.push(KIND_LTR_MARK);
                out.extend_from_slice(&frame.to_le_bytes());
                out.extend_from_slice(&idr.to_le_bytes());
                out.extend_from_slice(&num.to_le_bytes());
            }
            Self::Recover { newest } => {
                out.push(KIND_RECOVER);
                out.extend_from_slice(&newest.to_le_bytes());
            }
            Self::Prefer { pref, seq } => {
                out.push(KIND_PREFER);
                out.extend_from_slice(&[*pref, *seq]);
            }
            Self::PcSlow { slow, seq } => {
                out.push(KIND_PC_SLOW);
                out.extend_from_slice(&[u8::from(*slow), *seq]);
            }
            Self::Remote { style, seq } => {
                out.push(KIND_REMOTE);
                out.extend_from_slice(&[*style, *seq]);
            }
            Self::StreamState {
                pref,
                seq,
                stream,
                quality,
                flags,
            } => {
                out.push(KIND_STREAM_STATE);
                out.extend_from_slice(&[*pref, *seq, *stream, *quality, *flags]);
            }
            Self::Hello { caps } => {
                out.push(KIND_HELLO);
                out.push(*caps);
            }
            Self::AudioOpus { seq, stamp, frames } => {
                out.push(KIND_AUDIO_OPUS);
                out.extend_from_slice(&seq.to_le_bytes());
                out.extend_from_slice(&stamp.to_le_bytes());
                let frames = &frames[..frames.len().min(MAX_OPUS_FRAMES)];
                #[allow(clippy::cast_possible_truncation)] // at most MAX_OPUS_FRAMES
                out.push(frames.len() as u8);
                for frame in frames {
                    let len = u16::try_from(frame.len()).unwrap_or(u16::MAX);
                    out.extend_from_slice(&len.to_le_bytes());
                    out.extend_from_slice(&frame[..usize::from(len)]);
                }
            }
            Self::Bye => out.push(KIND_BYE),
            Self::Ping { stamp } => {
                out.push(KIND_PING);
                out.extend_from_slice(&stamp.to_le_bytes());
            }
            Self::Pong { stamp } => {
                out.push(KIND_PONG);
                out.extend_from_slice(&stamp.to_le_bytes());
            }
            Self::Nack { frame, missing } => {
                out.push(KIND_NACK);
                out.extend_from_slice(&frame.to_le_bytes());
                let missing = &missing[..missing.len().min(MAX_NACK)];
                #[allow(clippy::cast_possible_truncation)] // at most MAX_NACK
                out.extend_from_slice(&(missing.len() as u16).to_le_bytes());
                for index in missing {
                    out.extend_from_slice(&index.to_le_bytes());
                }
            }
            Self::Report {
                loss_permille,
                queued_ms,
            } => {
                out.push(KIND_REPORT);
                out.extend_from_slice(&loss_permille.to_le_bytes());
                out.extend_from_slice(&queued_ms.to_le_bytes());
            }
            Self::Note { text } => {
                out.push(KIND_NOTE);
                out.extend_from_slice(&text.as_bytes()[..text.floor_char_boundary(MAX_NOTE)]);
            }
        }
        out
    }

    /// Parses a datagram; anything malformed is `None`.
    #[allow(clippy::too_many_lines)] // one arm per kind of packet
    pub(crate) fn decode(bytes: &[u8]) -> Option<Packet<'_>> {
        let (header, body) = bytes.split_at_checked(4)?;
        if header[..2] != MAGIC || header[2] != VERSION {
            return None;
        }
        let u16_at = |at: usize| Some(u16::from_le_bytes(body.get(at..at + 2)?.try_into().ok()?));
        let u32_at = |at: usize| Some(u32::from_le_bytes(body.get(at..at + 4)?.try_into().ok()?));
        let u64_at = |at: usize| Some(u64::from_le_bytes(body.get(at..at + 8)?.try_into().ok()?));
        Some(match header[3] {
            KIND_VIDEO | KIND_EXACT | KIND_HEVC => decode_video(body, header[3])?,
            KIND_AUDIO => Packet::Audio {
                seq: u32_at(0)?,
                rate: u32_at(4)?,
                data: body.get(8..)?,
            },
            KIND_CHALLENGE if body.len() == 16 => Packet::Challenge {
                client: u64_at(0)?,
                seat: u64_at(8)?,
            },
            KIND_CONFIRMED if body.len() == 16 => Packet::Confirmed {
                client: u64_at(0)?,
                seat: u64_at(8)?,
            },
            KIND_LEAVE if body.len() == 8 => Packet::Leave { seat: u64_at(0)? },
            KIND_INPUT | KIND_BOUND => Packet::Input {
                binding: match (header[3], body.len()) {
                    (KIND_INPUT, 14) => Binding::Legacy,
                    (KIND_INPUT, 22) => Binding::Offer(u64_at(14)?),
                    (KIND_BOUND, 30) => Binding::Bound {
                        client: u64_at(14)?,
                        seat: u64_at(22)?,
                    },
                    _ => return None,
                },
                seq: u32_at(0)?,
                pad: Pad {
                    buttons: u16_at(4)?,
                    sticks: [
                        i8::from_le_bytes([*body.get(6)?]),
                        i8::from_le_bytes([*body.get(7)?]),
                        i8::from_le_bytes([*body.get(8)?]),
                        i8::from_le_bytes([*body.get(9)?]),
                    ],
                },
                stamp: u32_at(10)?,
            },
            KIND_KEY_REQUEST => Packet::KeyRequest,
            KIND_LTR_MARK => Packet::LtrMark {
                frame: u32_at(0)?,
                idr: u32_at(4)?,
                num: i32::from_le_bytes(body.get(8..12)?.try_into().ok()?),
            },
            KIND_RECOVER => Packet::Recover { newest: u32_at(0)? },
            KIND_PREFER => Packet::Prefer {
                pref: *body.first()?,
                seq: *body.get(1)?,
            },
            KIND_REMOTE => Packet::Remote {
                style: *body.first()?,
                seq: *body.get(1)?,
            },
            KIND_PC_SLOW => Packet::PcSlow {
                slow: match *body.first()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                },
                seq: *body.get(1)?,
            },
            KIND_STREAM_STATE => Packet::StreamState {
                pref: *body.first()?,
                seq: *body.get(1)?,
                stream: *body.get(2)?,
                quality: *body.get(3)?,
                flags: *body.get(4)?,
            },
            KIND_HELLO => Packet::Hello {
                caps: body.first().copied().unwrap_or(0),
            },
            KIND_AUDIO_OPUS => {
                let count = usize::from(*body.get(8)?);
                if count == 0 || count > MAX_OPUS_FRAMES {
                    return None;
                }
                let mut frames = Vec::with_capacity(count);
                let mut at = 9;
                for _ in 0..count {
                    let len = usize::from(u16_at(at)?);
                    frames.push(body.get(at + 2..at + 2 + len)?);
                    at += 2 + len;
                }
                Packet::AudioOpus {
                    seq: u32_at(0)?,
                    stamp: u32_at(4)?,
                    frames,
                }
            }
            KIND_BYE => Packet::Bye,
            KIND_PING => Packet::Ping { stamp: u32_at(0)? },
            KIND_PONG => Packet::Pong { stamp: u32_at(0)? },
            KIND_NACK => {
                let count = usize::from(u16_at(4)?);
                if count > MAX_NACK {
                    return None;
                }
                let missing = (0..count)
                    .map(|i| u16_at(6 + i * 2))
                    .collect::<Option<Vec<u16>>>()?;
                Packet::Nack {
                    frame: u32_at(0)?,
                    missing,
                }
            }
            KIND_REPORT => Packet::Report {
                loss_permille: u16_at(0)?,
                queued_ms: u16_at(2)?,
            },
            KIND_NOTE if body.len() <= MAX_NOTE => Packet::Note {
                text: std::str::from_utf8(body).ok()?,
            },
            _ => return None,
        })
    }
}

fn decode_video(body: &[u8], kind: u8) -> Option<Packet<'_>> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(body.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(body.get(at..at + 4)?.try_into().ok()?));
    let index = u16_at(4)?;
    let count = u16_at(6)?;
    let parity = *body.get(8)?;
    if count == 0 || usize::from(index) >= usize::from(count) + usize::from(parity) {
        return None;
    }
    let flags = *body.get(9)?;
    let size = u32_at(20)?;
    let data = body.get(VIDEO_HEADER..)?;
    let coding = match kind {
        KIND_EXACT => Coding::Exact,
        KIND_HEVC => Coding::Hevc {
            marked: flags & FLAG_MARKED != 0,
        },
        _ => Coding::H264,
    };
    if coding == Coding::Exact
        && (flags & !FLAG_RESENT != FLAG_KEY || size as usize > super::exact::MAX_BYTES)
    {
        return None;
    }
    if coding != Coding::H264 {
        let count = usize::from(count);
        let size = size as usize;
        let index = usize::from(index);
        if size.div_ceil(CHUNK) != count || usize::from(parity) > count {
            return None;
        }
        // Each XOR group is as long as its first member.
        let first = if index < count { index } else { index - count };
        if data.len() != data_len(first, count, size) {
            return None;
        }
    }
    Some(Packet::Video {
        fragment: Fragment {
            coding,
            frame: u32_at(0)?,
            index,
            count,
            parity,
            key: flags & FLAG_KEY != 0,
            resent: flags & FLAG_RESENT != 0,
            recovery: flags & FLAG_RECOVERY != 0,
            half: flags & FLAG_HALF != 0,
            picture: Picture {
                width: u16_at(10)?,
                height: u16_at(12)?,
                aspect_milli: u16_at(14)?,
            },
            stamp: u32_at(16)?,
            size,
        },
        data,
    })
}

/// Milliseconds of the wall clock (wrapping): stamps that both ends can
/// compare. Between two PCs the clocks differ by a constant, so only changes
/// in the difference mean something; on one PC (tests) it is the delay.
/// The clock is read once and counted on from there: the system setting it
/// right in the middle of a game would read as a queue on the way.
pub(crate) fn wall_ms() -> u32 {
    static START: OnceLock<(Duration, Instant)> = OnceLock::new();
    let (wall, at) = START.get_or_init(|| {
        let wall = SystemTime::now().duration_since(UNIX_EPOCH);
        (wall.unwrap_or_default(), Instant::now())
    });
    #[allow(clippy::cast_possible_truncation)] // wraps on purpose
    let ms = (*wall + at.elapsed()).as_millis() as u32;
    ms
}

/// XORs `data` into `parity` (which grows to fit).
fn xor_into(parity: &mut Vec<u8>, data: &[u8]) {
    if parity.len() < data.len() {
        parity.resize(data.len(), 0);
    }
    for (p, d) in parity.iter_mut().zip(data) {
        *p ^= d;
    }
}

/// Parity fragments for `count` data fragments when about `group` data
/// fragments share one parity fragment (0: none).
pub(crate) fn parity_for(count: usize, group: usize) -> u8 {
    if group == 0 || count == 0 {
        return 0;
    }
    u8::try_from(count.div_ceil(group)).unwrap_or(u8::MAX)
}

/// Cuts one encoded frame into datagrams: the data fragments, then
/// `parity` parity fragments (see the module docs).
pub(crate) fn fragments(
    frame: u32,
    kind: Kind,
    picture: Picture,
    stamp: u32,
    bitstream: &[u8],
    parity: u8,
) -> Vec<Vec<u8>> {
    let pieces: Vec<&[u8]> = if bitstream.is_empty() {
        vec![&[]]
    } else {
        bitstream.chunks(CHUNK).collect()
    };
    let count = u16::try_from(pieces.len()).unwrap_or(u16::MAX);
    let pieces = &pieces[..usize::from(count)];
    let parity = parity.min(u8::try_from(count).unwrap_or(u8::MAX));
    let size = u32::try_from(bitstream.len()).unwrap_or(u32::MAX);
    let fragment = |index: usize| Fragment {
        frame,
        index: u16::try_from(index).unwrap_or(u16::MAX),
        count,
        parity,
        key: kind.key,
        recovery: kind.recovery,
        half: kind.half,
        coding: kind.coding,
        resent: false,
        picture,
        stamp,
        size,
    };
    let mut parities = vec![Vec::new(); usize::from(parity)];
    if parity > 0 {
        for (index, data) in pieces.iter().enumerate() {
            xor_into(&mut parities[index % usize::from(parity)], data);
        }
    }
    let mut datagrams: Vec<Vec<u8>> = pieces
        .iter()
        .enumerate()
        .map(|(index, data)| {
            Packet::Video {
                fragment: fragment(index),
                data,
            }
            .encode()
        })
        .collect();
    datagrams.extend(parities.iter().enumerate().map(|(g, data)| {
        Packet::Video {
            fragment: fragment(usize::from(count) + g),
            data,
        }
        .encode()
    }));
    datagrams
}

/// Marks an encoded video datagram as sent again.
pub(crate) fn mark_resent(datagram: &mut [u8]) {
    if datagram.len() > 4 + 9 && matches!(datagram[3], KIND_VIDEO | KIND_EXACT | KIND_HEVC) {
        datagram[4 + 9] |= FLAG_RESENT;
    }
}

/// The length of data fragment `index` of a frame of `size` bytes in
/// `count` fragments.
pub(crate) fn data_len(index: usize, count: usize, size: usize) -> usize {
    if index + 1 < count {
        CHUNK
    } else {
        size.saturating_sub(CHUNK * (count.saturating_sub(1)))
    }
}

/// Rebuilds the one missing data fragment of parity group `group`, if
/// exactly one is missing and the parity fragment is there. `pieces` holds
/// the data fragments, then the parity fragments.
pub(crate) fn repair(
    pieces: &mut [Option<Vec<u8>>],
    count: usize,
    parity: usize,
    size: usize,
    group: usize,
) -> bool {
    if group >= parity {
        return false;
    }
    let Some(Some(parity_data)) = pieces.get(count + group) else {
        return false;
    };
    let members = (group..count).step_by(parity);
    let mut missing = None;
    for index in members.clone() {
        if pieces[index].is_none() {
            if missing.is_some() {
                return false;
            }
            missing = Some(index);
        }
    }
    let Some(missing) = missing else {
        return false;
    };
    let mut rebuilt = parity_data.clone();
    for index in members {
        if let Some(data) = &pieces[index] {
            xor_into(&mut rebuilt, data);
        }
    }
    rebuilt.truncate(data_len(missing, count, size));
    pieces[missing] = Some(rebuilt);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const PICTURE: Picture = Picture {
        width: 256,
        height: 224,
        aspect_milli: 1333,
    };

    #[test]
    fn packets_round_trip() {
        let packets = [
            Packet::Input {
                binding: Binding::Legacy,
                seq: 7,
                pad: Pad {
                    buttons: 0x0102,
                    sticks: [-127, 5, 0, 127],
                },
                stamp: 99,
            },
            Packet::KeyRequest,
            Packet::Hello { caps: 0 },
            Packet::Hello { caps: CAP_OPUS },
            Packet::Hello {
                caps: CAP_OPUS | CAP_RECOVER | CAP_PROFILES,
            },
            Packet::LtrMark {
                frame: 4_000_000_000,
                idr: 3,
                num: -2,
            },
            Packet::Recover { newest: 77 },
            Packet::Prefer { pref: 2, seq: 255 },
            Packet::Remote { style: 3, seq: 9 },
            Packet::PcSlow { slow: true, seq: 200 },
            Packet::PcSlow { slow: false, seq: 0 },
            Packet::StreamState {
                pref: 1,
                seq: 7,
                stream: 1,
                quality: 3,
                flags: STATE_LIMITED,
            },
            Packet::Hello {
                caps: CAP_OPUS | CAP_QUALITY | 0x80,
            },
            Packet::Bye,
            Packet::AudioOpus {
                seq: 9,
                stamp: 123,
                frames: vec![&[1, 2, 3], &[], &[4; 200]],
            },
            Packet::Ping { stamp: 77 },
            Packet::Pong { stamp: u32::MAX },
            Packet::Audio {
                seq: 3,
                rate: 32040,
                data: &[1, 2, 3],
            },
            Packet::Video {
                fragment: Fragment {
                    frame: 9,
                    index: 2,
                    count: 2,
                    parity: 1,
                    key: true,
                    recovery: false,
                    half: false,
                    coding: Coding::H264,
                    resent: true,
                    picture: PICTURE,
                    stamp: 1234,
                    size: 2000,
                },
                data: &[5, 6],
            },
            Packet::Nack {
                frame: 5,
                missing: vec![0, 3, 9],
            },
            Packet::Nack {
                frame: 6,
                missing: Vec::new(),
            },
            Packet::Report {
                loss_permille: 30,
                queued_ms: 12,
            },
            Packet::Note {
                text: "fps=60.0 card=\"Radeon\"",
            },
            Packet::Challenge { client: 11, seat: 22 },
            Packet::Confirmed { client: 33, seat: 44 },
            Packet::Leave { seat: 55 },
        ];
        for packet in packets {
            assert_eq!(Packet::decode(&packet.encode()), Some(packet.clone()));
        }
    }

    #[test]
    fn a_note_is_cut_between_characters_and_a_longer_one_refused() {
        let long = "\u{f1}".repeat(MAX_NOTE);
        let sent = Packet::Note { text: &long }.encode();
        let Some(Packet::Note { text }) = Packet::decode(&sent) else {
            panic!("a note");
        };
        assert_eq!(text.len(), MAX_NOTE);
        let mut longer = sent;
        longer.push(b'a');
        assert_eq!(Packet::decode(&longer), None);
        let broken = [&longer[..4], &[0xff, 0xfe]].concat();
        assert_eq!(Packet::decode(&broken), None);
    }

    #[test]
    fn offers_preserve_the_v3_input_prefix_and_bound_inputs_cannot_downgrade() {
        let packet = |binding| Packet::Input {
            binding,
            seq: 7,
            pad: Pad::default(),
            stamp: 9,
        };
        let old = packet(Binding::Legacy).encode();
        let offer = packet(Binding::Offer(1)).encode();
        assert_eq!(old.len(), 18);
        assert_eq!(&offer[..18], &old);
        assert_eq!(&old[..4], b"OS\x03\x03");
        let bound = packet(Binding::Bound { client: 1, seat: 2 }).encode();
        assert_eq!(Packet::decode(&bound[..18]), None);
        assert_eq!(
            Packet::decode(&bound),
            Some(packet(Binding::Bound { client: 1, seat: 2 }))
        );
        assert_eq!(Packet::decode(&offer), Some(packet(Binding::Offer(1))));
        let confirmed = Packet::Confirmed { client: 1, seat: 2 };
        assert_eq!(Packet::decode(&confirmed.encode()), Some(confirmed));
    }

    #[test]
    fn exact_fragments_require_consistent_sizes_and_key_flags() {
        let mut chunk = fragments(9, Kind::EXACT, PICTURE, 1, &[1, 2, 3], 1).remove(0);
        mark_resent(&mut chunk);
        assert!(
            matches!(Packet::decode(&chunk), Some(Packet::Video { fragment, .. }) if fragment.exact() && fragment.key && fragment.resent)
        );
        assert_eq!(Packet::decode(&chunk[..chunk.len() - 1]), None);
        for (index, byte) in [(10, 2), (12, 2), (13, 0), (27, 255)] {
            let mut bad = chunk.clone();
            bad[index] = byte;
            assert_eq!(Packet::decode(&bad), None);
        }
    }

    #[test]
    fn nightly_kinds_never_collide_and_are_invisible_to_v0_14_x() {
        use super::super::wire_v0_14_1 as old;
        let kinds = [
            KIND_VIDEO,
            KIND_AUDIO,
            KIND_INPUT,
            KIND_KEY_REQUEST,
            KIND_HELLO,
            KIND_BYE,
            KIND_PING,
            KIND_PONG,
            KIND_NACK,
            KIND_REPORT,
            KIND_AUDIO_OPUS,
            KIND_LTR_MARK,
            KIND_RECOVER,
            KIND_PREFER,
            KIND_STREAM_STATE,
            KIND_CHALLENGE,
            KIND_BOUND,
            KIND_LEAVE,
            KIND_EXACT,
            KIND_CONFIRMED,
            KIND_REMOTE,
            KIND_HEVC,
            KIND_PC_SLOW,
        ];
        let mut distinct = kinds.to_vec();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), kinds.len());
        let input = |binding| Packet::Input {
            binding,
            seq: 7,
            pad: Pad::default(),
            stamp: 9,
        };
        for packet in [
            Packet::Challenge { client: 1, seat: 2 },
            Packet::Confirmed { client: 1, seat: 2 },
            Packet::Leave { seat: 2 },
            input(Binding::Bound { client: 1, seat: 2 }),
        ] {
            assert!(old::Packet::decode(&packet.encode()).is_none());
        }
        let exact = fragments(9, Kind::EXACT, PICTURE, 1, &[1, 2, 3], 1);
        assert!(old::Packet::decode(&exact[0]).is_none());
        // An offer is plain input to an older host.
        assert!(matches!(
            old::Packet::decode(&input(Binding::Offer(1)).encode()),
            Some(old::Packet::Input { seq: 7, .. })
        ));
    }

    #[test]
    fn v0_14_x_peers_ignore_what_they_do_not_know_and_still_hear_adpcm() {
        use super::super::wire_v0_14_1 as old;
        // The packet version is the same: nothing is refused.
        assert_eq!(VERSION, 3);
        // A new viewer's Hello, with its capabilities, is a plain Hello to a
        // v0.14.x host (which only checks the kind), so the viewer still counts.
        let hello = Packet::Hello { caps: CAP_OPUS }.encode();
        assert!(matches!(old::Packet::decode(&hello), Some(old::Packet::Hello)));
        // A new host's Opus sound is ignored by a v0.14.x viewer.
        let opus = Packet::AudioOpus {
            seq: 4,
            stamp: 1,
            frames: vec![&[1, 2, 3], &[4, 5]],
        }
        .encode();
        assert!(old::Packet::decode(&opus).is_none());
        // ADPCM sound is the same bytes in both versions.
        let adpcm = Packet::Audio {
            seq: 8,
            rate: 32_040,
            data: &[9, 9, 9],
        }
        .encode();
        assert!(matches!(
            old::Packet::decode(&adpcm),
            Some(old::Packet::Audio {
                seq: 8,
                rate: 32_040,
                ..
            })
        ));
        assert_eq!(
            old::Packet::Audio {
                seq: 8,
                rate: 32_040,
                data: &[9, 9, 9],
            }
            .encode(),
            adpcm
        );
        // A v0.14.x viewer's Hello has no capabilities.
        assert_eq!(
            Packet::decode(&old::Packet::Hello.encode()),
            Some(Packet::Hello { caps: 0 })
        );
        // Every other packet is understood both ways, as before.
        for packet in [
            Packet::KeyRequest,
            Packet::Bye,
            Packet::Ping { stamp: 5 },
            Packet::Pong { stamp: 6 },
        ] {
            assert!(old::Packet::decode(&packet.encode()).is_some());
        }
    }

    #[test]
    fn quality_packets_are_invisible_to_older_peers_and_truncated_ones_are_refused() {
        use super::super::wire_v0_14_1 as old;
        let prefer = Packet::Prefer { pref: 1, seq: 3 }.encode();
        let remote = Packet::Remote { style: 2, seq: 3 }.encode();
        assert!(old::Packet::decode(&remote).is_none());
        assert!(Packet::decode(&remote[..remote.len() - 1]).is_none());
        let state = Packet::StreamState {
            pref: 1,
            seq: 3,
            stream: 0,
            quality: 0,
            flags: 0,
        }
        .encode();
        assert!(old::Packet::decode(&prefer).is_none());
        assert!(old::Packet::decode(&state).is_none());
        for packet in [&prefer, &state] {
            assert!(Packet::decode(&packet[..packet.len() - 1]).is_none());
        }
        // A capability this version does not know is ignored by both ends.
        let hello = Packet::Hello {
            caps: 0x80 | CAP_QUALITY,
        }
        .encode();
        assert!(matches!(old::Packet::decode(&hello), Some(old::Packet::Hello)));
    }

    #[test]
    fn recovery_packets_and_flags_are_invisible_to_v0_14_x() {
        use super::super::wire_v0_14_1 as old;
        // Kinds v0.14.x does not know are dropped, never taken for something else.
        for packet in [
            Packet::LtrMark {
                frame: 9,
                idr: 1,
                num: 30,
            },
            Packet::Recover { newest: 12 },
        ] {
            assert!(old::Packet::decode(&packet.encode()).is_none());
        }
        // The capability byte of a Hello is ignored by it too.
        let hello = Packet::Hello {
            caps: CAP_OPUS | CAP_RECOVER | CAP_PROFILES,
        }
        .encode();
        assert!(matches!(old::Packet::decode(&hello), Some(old::Packet::Hello)));
        // A recovery picture is a plain picture to it: same header, and its
        // key flag is what it looks at.
        let kind = Kind {
            key: false,
            recovery: true,
            half: true,
            coding: Coding::H264,
        };
        let datagrams = fragments(11, kind, PICTURE, 5, &[1, 2, 3, 4], 1);
        for datagram in &datagrams {
            let Some(old::Packet::Video { fragment, data }) = old::Packet::decode(datagram) else {
                panic!("v0.14.x does not read the picture");
            };
            assert!(!fragment.key);
            assert_eq!(fragment.frame, 11);
            assert!(fragment.size == 4 && (data.len() == 4 || data.len() == 4));
        }
        // And what a new peer reads of its own pictures.
        let Some(Packet::Video { fragment, .. }) = Packet::decode(&datagrams[0]) else {
            panic!("not video");
        };
        assert!(fragment.recovery && fragment.half && !fragment.key);
        // Marking a copy as sent again keeps the new flags.
        let mut copy = datagrams[0].clone();
        mark_resent(&mut copy);
        let Some(Packet::Video { fragment, .. }) = Packet::decode(&copy) else {
            panic!("not video");
        };
        assert!(fragment.resent && fragment.recovery && fragment.half);
    }

    #[test]
    fn hevc_pictures_say_so_and_v0_14_x_never_takes_them_for_its_own() {
        use super::super::wire_v0_14_1 as old;
        let bitstream: Vec<u8> = (0..2500u32).map(|i| (i % 251) as u8).collect();
        for marked in [false, true] {
            let kind = Kind {
                recovery: true,
                coding: Coding::Hevc { marked },
                ..Kind::default()
            };
            for mut datagram in fragments(9, kind, PICTURE, 1, &bitstream, 2) {
                assert!(old::Packet::decode(&datagram).is_none());
                mark_resent(&mut datagram);
                let Some(Packet::Video { fragment, .. }) = Packet::decode(&datagram) else {
                    panic!("not video");
                };
                assert_eq!(fragment.coding, Coding::Hevc { marked });
                assert!(fragment.resent && fragment.recovery && !fragment.key);
                for cut in 0..datagram.len() {
                    assert_eq!(Packet::decode(&datagram[..cut]), None, "cut at {cut}");
                }
            }
        }
        // The mark means nothing in H.264.
        let mut plain = fragments(9, Kind::key(true), PICTURE, 1, &[1, 2, 3], 0).remove(0);
        plain[4 + 9] |= FLAG_MARKED;
        let Some(Packet::Video { fragment, .. }) = Packet::decode(&plain) else {
            panic!("not video");
        };
        assert_eq!(fragment.coding, Coding::H264);
    }

    #[test]
    fn a_slow_pc_is_told_in_a_packet_older_hosts_ignore() {
        use super::super::wire_v0_14_1 as old;
        let mut slow = Packet::PcSlow { slow: true, seq: 7 }.encode();
        assert!(old::Packet::decode(&slow).is_none());
        for cut in 0..slow.len() {
            assert_eq!(Packet::decode(&slow[..cut]), None);
        }
        slow[4] = 2;
        assert_eq!(Packet::decode(&slow), None);
        // The new capability is a plain hello to them.
        let hello = Packet::Hello { caps: CAP_HEVC }.encode();
        assert!(matches!(old::Packet::decode(&hello), Some(old::Packet::Hello)));
    }

    #[test]
    fn malformed_opus_packets_are_ignored() {
        let good = Packet::AudioOpus {
            seq: 1,
            stamp: 2,
            frames: vec![&[7; 10], &[8; 12]],
        }
        .encode();
        assert!(Packet::decode(&good).is_some());
        for cut in 0..good.len() {
            if cut >= good.len() - 1 {
                continue;
            }
            assert_eq!(Packet::decode(&good[..cut]), None, "cut at {cut}");
        }
        let mut none = good.clone();
        none[12] = 0; // no frames
        assert_eq!(Packet::decode(&none), None);
        let mut many = good.clone();
        many[12] = 200;
        assert_eq!(Packet::decode(&many), None);
    }

    #[test]
    fn malformed_packets_are_ignored() {
        assert_eq!(Packet::decode(b""), None);
        assert_eq!(Packet::decode(b"XX\x03\x05"), None);
        assert_eq!(Packet::decode(b"OS\x02\x05"), None, "an older version");
        assert_eq!(Packet::decode(b"OS\x03\x03\x00"), None);
        let datagrams = fragments(1, Kind::key(false), PICTURE, 0, &[1, 2, 3], 1);
        let mut video = datagrams[0].clone();
        video[8] = 5; // index past the count and parity
        assert_eq!(Packet::decode(&video), None);
        let mut nack = Packet::Nack {
            frame: 1,
            missing: vec![1, 2],
        }
        .encode();
        nack.truncate(nack.len() - 1);
        assert_eq!(Packet::decode(&nack), None);
    }

    #[test]
    fn datagrams_fit_and_a_resent_copy_is_marked() {
        let bitstream: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let datagrams = fragments(4, Kind::key(true), PICTURE, 7, &bitstream, 2);
        assert_eq!(datagrams.len(), 5 + 2);
        assert!(datagrams.iter().all(|d| d.len() <= MAX_PAYLOAD + 4));
        let mut copy = datagrams[1].clone();
        mark_resent(&mut copy);
        let Some(Packet::Video { fragment, .. }) = Packet::decode(&copy) else {
            panic!("not video");
        };
        assert!(fragment.resent && fragment.key);
    }

    /// Splits datagrams into the pieces array a viewer keeps.
    fn pieces(datagrams: &[Vec<u8>]) -> (Vec<Option<Vec<u8>>>, Fragment) {
        let mut out = Vec::new();
        let mut first = None;
        for datagram in datagrams {
            let Some(Packet::Video { fragment, data }) = Packet::decode(datagram) else {
                panic!("not video");
            };
            first.get_or_insert(fragment);
            out.push(Some(data.to_vec()));
        }
        (out, first.unwrap_or_else(|| panic!("empty")))
    }

    #[test]
    fn parity_rebuilds_one_loss_per_group_and_bursts_up_to_the_parity() {
        let bitstream: Vec<u8> = (0..9000u32).map(|i| (i * 7 % 253) as u8).collect();
        let parity = parity_for(bitstream.len().div_ceil(CHUNK), 3);
        assert_eq!(parity, 3);
        let datagrams = fragments(1, Kind::key(false), PICTURE, 0, &bitstream, parity);
        let (mut all, f) = pieces(&datagrams);
        let (count, size) = (usize::from(f.count), f.size as usize);
        // A burst of three in a row: one per group.
        for piece in &mut all[3..6] {
            *piece = None;
        }
        for group in 0..3 {
            assert!(repair(&mut all, count, 3, size, group));
        }
        let rebuilt: Vec<u8> = all[..count].iter().flatten().flatten().copied().collect();
        assert_eq!(rebuilt, bitstream);
        // The short last fragment is rebuilt at its real length.
        let (mut all, _) = pieces(&datagrams);
        all[count - 1] = None;
        assert!(repair(&mut all, count, 3, size, (count - 1) % 3));
        let rebuilt: Vec<u8> = all[..count].iter().flatten().flatten().copied().collect();
        assert_eq!(rebuilt, bitstream);
        // Two losses in one group cannot be repaired.
        let (mut all, _) = pieces(&datagrams);
        all[0] = None;
        all[3] = None;
        assert!(!repair(&mut all, count, 3, size, 0));
    }
}
