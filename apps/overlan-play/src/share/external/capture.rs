//! Capturing one window with Windows.Graphics.Capture: only that window,
//! never the screen, and without the mouse pointer.
//!
//! The window's compositor delivers a picture each time the window shows a
//! new one (at the game's own rate). Each picture is cut down to the game's
//! area on the GPU, halved there while half of it is still as large as the
//! shared picture may be, and only then copied to memory for the encoder
//! ([`super::super::scale`] does the rest: a 1440p game goes out in 1080p).

#![allow(unsafe_code)] // Windows APIs

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_RESOURCE_MISC_GENERATE_MIPS, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11ShaderResourceView,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{IInspectable, Interface};

use super::window::Target;
use crate::libretro::host::Frame;

/// The largest picture shared: bigger ones are made to fit (the encoder's
/// cost grows with the pixels). With a hardware encoder at work a 1080p game
/// stays at its native size.
const MAX_SIZE: (u32, u32) = (1280, 720);
const MAX_SIZE_HARDWARE: (u32, u32) = (1920, 1080);

/// The size cap for the next picture, see [`crate::share::encoder::large_pictures`].
pub(super) fn max_size() -> (u32, u32) {
    if crate::share::encoder::large_pictures() {
        MAX_SIZE_HARDWARE
    } else {
        MAX_SIZE
    }
}
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const BUFFERS: i32 = 2;

/// A picture of the game.
#[derive(Debug)]
pub(crate) struct Captured {
    pub(crate) frame: Frame,
    /// When the compositor handed it over.
    pub(crate) arrived: Instant,
    /// How long cutting it out and copying it to memory took.
    pub(crate) copy: Duration,
    /// Since the program presented it (only pictures the program hands over).
    pub(crate) age: Option<Duration>,
    /// How long the program itself took from presenting to having it ready.
    pub(crate) fork: Option<Duration>,
    /// When the program presented it (clock ticks, see `frames`).
    pub(crate) present: Option<i64>,
    /// When the compositor composed the window's picture, in 100 ns since
    /// boot (a window capture only; for comparing it with the program's own).
    pub(crate) composed: Option<i64>,
}

/// The newest picture, waiting to be taken.
#[derive(Debug, Default)]
struct Latest {
    slot: Mutex<Option<Captured>>,
    ready: Condvar,
    closed: AtomicBool,
    /// Pictures replaced before they were taken.
    dropped: std::sync::atomic::AtomicU32,
}

/// Capturing one window.
pub(crate) struct Capture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    latest: Arc<Latest>,
    target: Target,
}

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Capture")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

/// The GPU side, used by one picture at a time.
struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    d3d: IDirect3DDevice,
    target: Target,
    /// The size the frame pool was made for.
    pool_size: SizeInt32,
    scaler: Option<Scaler>,
    staging: Option<(ID3D11Texture2D, (u32, u32))>,
}

// SAFETY: the D3D11 device is free-threaded and the immediate context is
// only used behind the `Mutex` that owns this.
unsafe impl Send for Gpu {}

/// A texture with mipmaps to halve pictures in.
struct Scaler {
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    size: (u32, u32),
    levels: u32,
}

impl Capture {
    /// Starts capturing `target`'s main window.
    pub(crate) fn start(target: Target) -> Result<Self> {
        let (device, context) = d3d_device()?;
        let dxgi: IDXGIDevice = device.cast()?;
        // SAFETY: a valid DXGI device.
        let d3d: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }?.cast()?;
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        // SAFETY: a live top-level window.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(target.main.hwnd()) }
            .context("cannot capture the program's window")?;
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, FORMAT, BUFFERS, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        // The pointer stays out of the picture; so does the yellow frame
        // Windows may draw around a captured window, where it allows that.
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);

        let latest = Arc::new(Latest::default());
        let gpu = Mutex::new(Gpu {
            device,
            context,
            d3d,
            target,
            pool_size: size,
            scaler: None,
            staging: None,
        });
        let arrived = latest.clone();
        pool.FrameArrived(
            &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |pool, _| {
                let Some(pool) = pool.as_ref() else {
                    return Ok(());
                };
                let frame = pool.TryGetNextFrame()?;
                let mut gpu = gpu.lock().unwrap_or_else(PoisonError::into_inner);
                let start = Instant::now();
                let picture = gpu.read(&frame);
                let copy = start.elapsed();
                let composed = frame.SystemRelativeTime().ok().map(|t| t.Duration);
                let size = frame.ContentSize()?;
                if size != gpu.pool_size && size.Width > 0 && size.Height > 0 {
                    gpu.pool_size = size;
                    pool.Recreate(&gpu.d3d, FORMAT, BUFFERS, size)?;
                }
                drop(gpu);
                match picture {
                    Ok(Some(frame)) => arrived.put(Captured {
                        frame,
                        arrived: start,
                        copy,
                        age: None,
                        fork: None,
                        present: None,
                        composed,
                    }),
                    Ok(None) => {}
                    Err(error) => tracing::debug!(%error, "cannot read a captured picture"),
                }
                Ok(())
            }),
        )?;
        let closed = latest.clone();
        item.Closed(&TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(
            move |_, _| {
                closed.closed.store(true, Ordering::Relaxed);
                closed.ready.notify_all();
                Ok(())
            },
        ))?;
        session.StartCapture()?;
        tracing::info!(
            width = size.Width,
            height = size.Height,
            "capturing the program's window"
        );
        Ok(Self {
            session,
            pool,
            latest,
            target,
        })
    }

    /// The window being captured.
    pub(crate) fn target(&self) -> Target {
        self.target
    }

    /// Waits up to `wait` for a new picture.
    pub(crate) fn next(&self, wait: Duration) -> Option<Captured> {
        let slot = self.latest.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut slot, _) = self
            .latest
            .ready
            .wait_timeout_while(slot, wait, |slot| {
                slot.is_none() && !self.latest.closed.load(Ordering::Relaxed)
            })
            .unwrap_or_else(PoisonError::into_inner);
        slot.take()
    }

    /// Whether the window went away.
    pub(crate) fn closed(&self) -> bool {
        self.latest.closed.load(Ordering::Relaxed)
    }

    /// Pictures that came faster than they were taken, since the last call.
    pub(crate) fn take_dropped(&self) -> u32 {
        self.latest.dropped.swap(0, Ordering::Relaxed)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

impl Latest {
    fn put(&self, captured: Captured) {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.replace(captured).is_some() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        drop(slot);
        self.ready.notify_one();
    }
}

fn d3d_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;
    // SAFETY: out-pointers to our own options.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut device),
            None,
            Some(&raw mut context),
        )
    }
    .context("cannot use the graphics card for capturing")?;
    Ok((
        device.context("no Direct3D device")?,
        context.context("no Direct3D context")?,
    ))
}

/// How many times `size` can be halved and still fill `max` one way.
fn halvings(size: (u32, u32), max: (u32, u32)) -> u32 {
    let mut steps = 0;
    let (mut width, mut height) = (size.0 / 2, size.1 / 2);
    while (width >= max.0 || height >= max.1) && steps < 4 {
        width /= 2;
        height /= 2;
        steps += 1;
    }
    steps
}

/// The size of mipmap `level` of a `size` texture.
fn level_size(size: (u32, u32), level: u32) -> (u32, u32) {
    ((size.0 >> level).max(1), (size.1 >> level).max(1))
}

impl Gpu {
    /// Cuts the game's area out of `frame` and copies it to memory.
    fn read(&mut self, frame: &Direct3D11CaptureFrame) -> Result<Option<Frame>> {
        let content = frame.ContentSize()?;
        let (Ok(width), Ok(height)) = (u32::try_from(content.Width), u32::try_from(content.Height)) else {
            return Ok(None);
        };
        let Some(area) = self.target.area((width, height)) else {
            return Ok(None);
        };
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        // SAFETY: the surface is a D3D11 texture.
        let source: ID3D11Texture2D = unsafe { access.GetInterface() }?;
        let size = (area.width, area.height);
        let steps = halvings(size, max_size());
        let out = level_size(size, steps);
        let staging = self.staging(out)?;
        let region = D3D11_BOX {
            left: area.x,
            top: area.y,
            front: 0,
            right: area.x + area.width,
            bottom: area.y + area.height,
            back: 1,
        };
        // SAFETY: both textures exist, the box lies inside the source.
        unsafe {
            if steps == 0 {
                self.context
                    .CopySubresourceRegion(&staging, 0, 0, 0, 0, &source, 0, Some(&raw const region));
            } else {
                let (texture, view) = self.scaler(size, steps)?;
                self.context
                    .CopySubresourceRegion(&texture, 0, 0, 0, 0, &source, 0, Some(&raw const region));
                self.context.GenerateMips(&view);
                self.context
                    .CopySubresourceRegion(&staging, 0, 0, 0, 0, &texture, steps, None);
            }
        }
        self.copy_out(&staging, out).map(Some)
    }

    fn copy_out(&self, staging: &ID3D11Texture2D, (width, height): (u32, u32)) -> Result<Frame> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: a CPU-readable texture, unmapped below.
        unsafe {
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))
        }?;
        let (w, h) = (width as usize, height as usize);
        let pitch = mapped.RowPitch as usize;
        let mut pixels = Vec::with_capacity(w * h);
        for row in 0..h {
            // SAFETY: each row of a mapped texture holds `width` BGRA pixels
            // (0xAARRGGBB as little-endian u32), rows are 4-byte aligned.
            #[allow(clippy::cast_ptr_alignment)]
            let line = unsafe {
                std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(row * pitch).cast::<u32>(), w)
            };
            pixels.extend(line.iter().map(|p| p & 0x00FF_FFFF));
        }
        // SAFETY: mapped above.
        unsafe { self.context.Unmap(staging, 0) };
        Ok(Frame {
            width,
            height,
            pixels,
        })
    }

    fn staging(&mut self, size: (u32, u32)) -> Result<ID3D11Texture2D> {
        if let Some((texture, made)) = &self.staging
            && *made == size
        {
            return Ok(texture.clone());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let texture = self.texture(&desc)?;
        self.staging = Some((texture.clone(), size));
        Ok(texture)
    }

    fn scaler(
        &mut self,
        size: (u32, u32),
        steps: u32,
    ) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
        let levels = steps + 1;
        if self
            .scaler
            .as_ref()
            .is_none_or(|s| s.size != size || s.levels != levels)
        {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: size.0,
                Height: size.1,
                MipLevels: levels,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
            };
            let texture = self.texture(&desc)?;
            let mut view = None;
            // SAFETY: a texture made for shader views.
            unsafe {
                self.device
                    .CreateShaderResourceView(&texture, None, Some(&raw mut view))
            }?;
            self.scaler = Some(Scaler {
                texture,
                view: view.context("no shader view")?,
                size,
                levels,
            });
        }
        let scaler = self.scaler.as_ref().context("no scaler")?;
        Ok((scaler.texture.clone(), scaler.view.clone()))
    }

    fn texture(&self, desc: &D3D11_TEXTURE2D_DESC) -> Result<ID3D11Texture2D> {
        let mut texture = None;
        // SAFETY: a valid description, our own out-pointer.
        unsafe { self.device.CreateTexture2D(desc, None, Some(&raw mut texture)) }?;
        texture.context("no texture")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::share::scale;

    #[test]
    fn big_pictures_are_halved_no_further_than_they_may_be() {
        let cpu = MAX_SIZE;
        assert_eq!(halvings((1280, 720), cpu), 0);
        // (Not 960x540: scaled to 1280x720 afterwards.)
        assert_eq!(halvings((1920, 1080), cpu), 0);
        assert_eq!(halvings((2560, 1440), cpu), 1);
        assert_eq!(level_size((2560, 1440), 1), (1280, 720));
        assert_eq!(halvings((3840, 2160), cpu), 1);
        assert_eq!(halvings((5120, 2880), cpu), 2);
        assert_eq!(halvings((1281, 400), cpu), 0);
    }

    #[test]
    fn a_hardware_encoder_keeps_1080p_whole() {
        let hardware = MAX_SIZE_HARDWARE;
        assert_eq!(halvings((1920, 1080), hardware), 0);
        assert_eq!(level_size((1920, 1080), 0), (1920, 1080));
        assert_eq!(halvings((1280, 720), hardware), 0);
        // A game on a 1440p screen: 1080p, not half of it.
        assert_eq!(halvings((2560, 1440), hardware), 0);
        assert_eq!(scale::fitted(2560, 1440, hardware), (1920, 1080));
        assert_eq!(halvings((3840, 2160), hardware), 1);
        assert_eq!(level_size((3840, 2160), 1), (1920, 1080));
        assert_eq!(halvings((1281, 400), hardware), 0);
        assert_eq!(halvings((1921, 400), hardware), 0);
    }
}
