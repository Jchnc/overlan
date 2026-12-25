//! Pictures that stay on the graphics card.
//!
//! The hardware decoder converts each picture to a BGRA texture of the
//! viewer's own device ([`Pool`]) and hands it to the window as a
//! [`Surface`]. The window shows it without it ever being read into
//! memory (see `interop`), and the texture goes back to the pool when the
//! window is done with it.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D, ID3D11VideoProcessorOutputView};

/// The most textures one pool makes: one being made, one waiting for the
/// window, one being shown and some slack.
const MOST_IMAGES: usize = 8;

/// Whether the window can show a [`Surface`] directly.
static INTEROP: AtomicU8 = AtomicU8::new(UNKNOWN);
const UNKNOWN: u8 = 0;
const WORKS: u8 = 1;
const FAILED: u8 = 2;

/// What the window learned about showing textures of the graphics card.
pub(crate) fn interop_works() -> Option<bool> {
    match INTEROP.load(Ordering::Relaxed) {
        WORKS => Some(true),
        FAILED => Some(false),
        _ => None,
    }
}

/// The window can show surfaces (or cannot, `false`).
pub(crate) fn set_interop(works: bool) {
    INTEROP.store(if works { WORKS } else { FAILED }, Ordering::Relaxed);
}

/// A texture and the way the converter draws into it.
pub(crate) struct Image {
    pub(super) texture: ID3D11Texture2D,
    pub(super) view: ID3D11VideoProcessorOutputView,
}

/// The textures of one picture size.
pub(super) struct Pool {
    pub(super) device: ID3D11Device,
    /// The textures' size.
    pub(super) size: (u32, u32),
    /// The size of the stream's pictures in them: smaller when the card
    /// enlarged them (see `enhance`).
    picture: (u32, u32),
    free: Mutex<Vec<Arc<Image>>>,
    made: Mutex<usize>,
}

impl Pool {
    pub(super) fn new(device: ID3D11Device, size: (u32, u32), picture: (u32, u32)) -> Arc<Self> {
        Arc::new(Self {
            device,
            size,
            picture,
            free: Mutex::new(Vec::new()),
            made: Mutex::new(0),
        })
    }

    /// A free texture, if there is one; `create` makes another while the
    /// pool is small.
    pub(super) fn take(
        self: &Arc<Self>,
        create: impl FnOnce() -> anyhow::Result<Image>,
    ) -> anyhow::Result<Option<Surface>> {
        let free = self.free.lock().unwrap_or_else(PoisonError::into_inner).pop();
        let image = if let Some(image) = free {
            image
        } else {
            let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
            if *made >= MOST_IMAGES {
                return Ok(None);
            }
            let image = Arc::new(create()?);
            *made += 1;
            image
        };
        Ok(Some(Surface(Arc::new(Lease {
            image: Some(image),
            pool: self.clone(),
            strip: OnceLock::new(),
        }))))
    }
}

struct Lease {
    image: Option<Arc<Image>>,
    pool: Arc<Pool>,
    /// Some of its pixels, when the window is to compare what it sees.
    strip: OnceLock<Vec<u8>>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(image) = self.image.take() {
            self.pool
                .free
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(image);
        }
    }
}

/// A decoded picture in a texture of the graphics card.
#[derive(Clone)]
pub(crate) struct Surface(Arc<Lease>);

// SAFETY: the textures belong to a device made with multithread protection,
// whose objects may be used from any thread.
unsafe impl Send for Surface {}
// SAFETY: as above.
unsafe impl Sync for Surface {}

impl std::fmt::Debug for Surface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Surface").field("size", &self.size()).finish()
    }
}

impl Surface {
    fn image(&self) -> &Arc<Image> {
        // Present until the last copy is dropped.
        self.0.image.as_ref().unwrap_or_else(|| unreachable_image())
    }

    /// The texture's width and height.
    pub(crate) fn size(&self) -> (u32, u32) {
        self.0.pool.size
    }

    /// The width and height the picture came with.
    pub(crate) fn picture(&self) -> (u32, u32) {
        self.0.pool.picture
    }

    pub(super) fn image_of(&self) -> &Arc<Image> {
        self.image()
    }

    pub(crate) fn texture(&self) -> &ID3D11Texture2D {
        &self.image().texture
    }

    pub(crate) fn device(&self) -> &ID3D11Device {
        &self.0.pool.device
    }

    /// What the window should see in the strip it compares (see `watch`).
    pub(super) fn strip(&self) -> Option<&[u8]> {
        self.0.strip.get().map(Vec::as_slice)
    }

    pub(super) fn set_strip(&self, strip: Vec<u8>) {
        let _ = self.0.strip.set(strip);
    }

    /// Tells textures apart (the same one comes back after it is freed).
    pub(crate) fn key(&self) -> usize {
        Arc::as_ptr(self.image()) as usize
    }

    /// A weak hold on the texture, to know when its pool let go of it.
    pub(crate) fn downgrade(&self) -> std::sync::Weak<Image> {
        Arc::downgrade(self.image())
    }
}

#[allow(clippy::panic)] // a lease holds its texture until it is dropped
fn unreachable_image() -> &'static Arc<Image> {
    panic!("a surface without its texture")
}
