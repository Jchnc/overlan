//! Showing the decoder's textures in the window's OpenGL context without
//! reading them into memory: `WGL_NV_DX_interop2`, which NVIDIA, AMD and
//! Intel drivers all offer. A texture of the decoder's Direct3D 11 device is
//! registered once as an OpenGL texture; each picture is locked for OpenGL
//! while it is drawn and given back after.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::sync::Weak;

use anyhow::{Result, anyhow, bail};
use glow::HasContext;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::core::Interface;

use super::surface::{Image, Surface};
use super::watch::{self, STRIP};

/// `WGL_ACCESS_READ_ONLY_NV`: OpenGL only reads the textures.
const ACCESS_READ_ONLY: u32 = 0;

type OpenDevice = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
type CloseDevice = unsafe extern "system" fn(*mut c_void) -> i32;
type Register = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32) -> *mut c_void;
type Unregister = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
type Lock = unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> i32;

struct Entry {
    image: Weak<Image>,
    key: usize,
    /// Keeps the texture alive while OpenGL knows it.
    _texture: ID3D11Texture2D,
    gl: glow::Texture,
    handle: *mut c_void,
}

/// The OpenGL side of the shared Direct3D device.
pub(crate) struct Interop {
    device: *mut c_void,
    close: CloseDevice,
    register: Register,
    unregister: Unregister,
    lock: Lock,
    unlock: Lock,
    entries: Vec<Entry>,
    locked: Option<*mut c_void>,
    /// Old pictures seen.
    old: u32,
}

impl std::fmt::Debug for Interop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Interop")
            .field("textures", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl Interop {
    /// Connects the current OpenGL context to `surface`'s device.
    pub(crate) fn open(loader: &dyn Fn(&CStr) -> *const c_void, surface: &Surface) -> Result<Self> {
        let find = |name: &CStr| -> Result<*const c_void> {
            let address = loader(name);
            if address.is_null() {
                bail!("the driver has no {}", name.to_string_lossy());
            }
            Ok(address)
        };
        // SAFETY: the driver's own functions, with the signatures of the
        // extension's specification.
        unsafe {
            let open: OpenDevice = std::mem::transmute(find(c"wglDXOpenDeviceNV")?);
            let close: CloseDevice = std::mem::transmute(find(c"wglDXCloseDeviceNV")?);
            let register: Register = std::mem::transmute(find(c"wglDXRegisterObjectNV")?);
            let unregister: Unregister = std::mem::transmute(find(c"wglDXUnregisterObjectNV")?);
            let lock: Lock = std::mem::transmute(find(c"wglDXLockObjectsNV")?);
            let unlock: Lock = std::mem::transmute(find(c"wglDXUnlockObjectsNV")?);
            let device = open(surface.device().as_raw());
            if device.is_null() {
                bail!("OpenGL cannot use the decoder's graphics card");
            }
            Ok(Self {
                device,
                close,
                register,
                unregister,
                lock,
                unlock,
                entries: Vec::new(),
                locked: None,
                old: 0,
            })
        }
    }

    /// Makes `surface` readable by OpenGL until [`Self::release`]; the
    /// OpenGL texture to read.
    pub(crate) fn bind(&mut self, gl: &glow::Context, surface: &Surface) -> Result<glow::Texture> {
        self.release();
        self.forget_dead(gl);
        let key = surface.key();
        let at = if let Some(at) = self.entries.iter().position(|e| e.key == key) {
            at
        } else {
            let texture = surface.texture().clone();
            // SAFETY: the context is current; the texture is a new name.
            let gl_texture = unsafe { gl.create_texture() }.map_err(|e| anyhow!("{e}"))?;
            // SAFETY: the Direct3D texture is alive (kept below) and the
            // OpenGL name is a fresh one.
            let handle = unsafe {
                (self.register)(
                    self.device,
                    texture.as_raw(),
                    gl_texture.0.get(),
                    glow::TEXTURE_2D,
                    ACCESS_READ_ONLY,
                )
            };
            if handle.is_null() {
                // SAFETY: the name was made above.
                unsafe { gl.delete_texture(gl_texture) };
                bail!("OpenGL cannot use the decoder's texture");
            }
            self.entries.push(Entry {
                image: surface.downgrade(),
                key,
                _texture: texture,
                gl: gl_texture,
                handle,
            });
            self.entries.len() - 1
        };
        let handle = self.entries[at].handle;
        let mut objects = [handle];
        // SAFETY: one registered object.
        let ok = unsafe { (self.lock)(self.device, 1, objects.as_mut_ptr()) };
        if ok == 0 {
            return Err(anyhow!("OpenGL cannot lock the decoder's texture"));
        }
        self.locked = Some(handle);
        Ok(self.entries[at].gl)
    }

    /// Whether this driver goes on showing old pictures: OpenGL sees another
    /// one than `surface`, which is bound and attached to the framebuffer to
    /// read from, and not for the first time.
    pub(crate) fn shows_old(&mut self, gl: &glow::Context, surface: &Surface) -> bool {
        let Some(expected) = surface.strip() else {
            return false;
        };
        let (width, height) = surface.size();
        let at = |n: u32| i32::try_from(n).unwrap_or(0);
        let mut seen = vec![0u8; expected.len()];
        // SAFETY: the context is current and `seen` holds the strip.
        unsafe {
            gl.read_pixels(
                at(width.saturating_sub(STRIP) / 2),
                at(height / 2),
                at(STRIP),
                1,
                glow::BGRA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut seen)),
            );
        }
        if !watch::same(expected, &seen) {
            self.old += 1;
        }
        self.old >= watch::ENOUGH
    }

    /// Gives the texture back to Direct3D.
    pub(crate) fn release(&mut self) {
        if let Some(handle) = self.locked.take() {
            let mut objects = [handle];
            // SAFETY: the object was locked by `bind`.
            unsafe { (self.unlock)(self.device, 1, objects.as_mut_ptr()) };
        }
    }

    /// Lets go of textures whose pool is gone.
    fn forget_dead(&mut self, gl: &glow::Context) {
        let (device, unregister) = (self.device, self.unregister);
        self.entries.retain(|entry| {
            let alive = entry.image.strong_count() > 0;
            if !alive {
                // SAFETY: registered earlier, not locked.
                unsafe {
                    unregister(device, entry.handle);
                    gl.delete_texture(entry.gl);
                }
            }
            alive
        });
    }

    /// Lets go of everything (the context must be current).
    pub(crate) fn close(&mut self, gl: &glow::Context) {
        self.release();
        for entry in self.entries.drain(..) {
            // SAFETY: registered earlier, not locked.
            unsafe {
                (self.unregister)(self.device, entry.handle);
                gl.delete_texture(entry.gl);
            }
        }
        if !self.device.is_null() {
            // SAFETY: opened in `open`, closed once.
            unsafe { (self.close)(self.device) };
            self.device = std::ptr::null_mut();
        }
    }
}
