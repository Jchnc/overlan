//! Screen sharing: the host runs the game and streams its picture and
//! sound; viewers send back their buttons, which go straight into the
//! game as players 2, 3 and 4. Viewers need no copy of the game and no
//! driver.

pub(crate) mod adpcm;
// The host always encodes with OpenH264 here; Windows may select hardware.
#[cfg(all(test, not(windows)))]
mod codec_tests;
pub(crate) mod decoder;
pub(crate) mod encoder;
mod exact;
pub(crate) mod external;
#[cfg(test)]
mod fake_hevc;
#[cfg(test)]
mod hevc_tests;
mod host;
#[cfg(test)]
mod hosted_tests;
mod input;
mod ltr;
pub(crate) mod opus;
pub(crate) mod preference;
mod profile;
pub(crate) mod quality;
mod relay;
mod repair;
pub(crate) mod scale;
mod slow;
mod stats;
pub(crate) mod stream;
pub(crate) mod video;
mod viewer;
pub(crate) mod wire;

/// The host's encoder; tests can pretend it makes HEVC.
#[cfg(not(test))]
use self::encoder::VideoEncoder as HostEncoder;
#[cfg(test)]
use self::fake_hevc::Encoder as HostEncoder;
pub(crate) use self::host::{ShareHost, ViewerQuality};
pub(crate) use self::profile::Why;
pub(crate) use self::viewer::{QualityView, ShareViewer, light_stream};

/// Socket buffers for the shared screen: a key frame is dozens of
/// datagrams sent at once, more than the system's default buffers hold
/// (64 KiB on Windows) when the reader is a few milliseconds late.
const SOCKET_BUFFER: usize = 1 << 20;

/// Gives `socket` room for bursts of datagrams both ways.
fn roomy(socket: &std::net::UdpSocket) {
    let socket = socket2::SockRef::from(socket);
    for (way, result) in [
        ("receive", socket.set_recv_buffer_size(SOCKET_BUFFER)),
        ("send", socket.set_send_buffer_size(SOCKET_BUFFER)),
    ] {
        if let Err(error) = result {
            tracing::debug!(%error, way, "cannot grow the socket buffer");
        }
    }
}

/// The last release that only knows ADPCM sound, to test against.
#[cfg(test)]
#[path = "wire_v0_14_1.rs"]
mod wire_v0_14_1;

/// Test knob `OVERLAN_PLAY_SHARE_KEYS_ONLY=1`: neither repair a loss from a
/// long-term reference nor split viewers into streams, as v0.14.x (a lost
/// picture costs a key frame), to compare against the same build.
pub(crate) fn keys_only() -> bool {
    static ONLY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ONLY.get_or_init(|| std::env::var_os("OVERLAN_PLAY_SHARE_KEYS_ONLY").is_some())
}
