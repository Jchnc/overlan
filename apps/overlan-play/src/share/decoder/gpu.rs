//! What every decoder of the graphics card needs besides decoding: the
//! device, the conversion of its NV12 pictures to BGRA textures (BT.601,
//! limited range, like the CPU decoder), and reading those back.

#![allow(unsafe_code)] // Direct3D

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Query, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
use windows::core::{GUID, Interface};

use super::enhance::{self, Target};
use super::surface::{Image, Pool, Surface, interop_works};
use super::watch::{self, Watch};
use crate::libretro::host::Frame;

/// How long the graphics card may take over a picture before it counts as hung.
const GPU_WAIT: Duration = Duration::from_millis(500);

/// `D3D11_VIDEO_PROCESSOR_COLOR_SPACE` bits: BT.601 (matrix 0), nominal
/// range 16-235 (1 at bit 4) for the decoder's pictures; full range RGB
/// (0) out.
const YUV_LIMITED_BT601: u32 = 1 << 4;
const RGB_FULL: u32 = 0;

/// NVIDIA's PCI vendor number.
const NVIDIA: u32 = 0x10de;
/// The driver's own stream settings, and the one that turns RTX Video Super
/// Resolution on (as in Chromium's `swap_chain_presenter.cc`).
static NVIDIA_STREAM: GUID = GUID::from_u128(0xd43ce1b3_1f4b_48ac_baee_c3c25375e6f7);
#[repr(C)]
struct NvidiaStream {
    version: u32,
    method: u32,
    enable: u32,
}
static SUPER_RESOLUTION: NvidiaStream = NvidiaStream {
    version: 1,
    method: 2,
    enable: 1,
};

/// A graphics card, and what turns its decoded pictures into textures the
/// window shows.
pub(super) struct Gpu {
    pub(super) device: ID3D11Device,
    pub(super) context: ID3D11DeviceContext,
    pub(super) video_context: ID3D11VideoContext,
    pub(super) video_device: ID3D11VideoDevice,
    pub(super) name: String,
    /// The pictures go to the window, which may want them enlarged.
    enhance: bool,
    watch: Watch,
    /// Draws into the shared texture itself, as drivers may not notice: only
    /// to test that the window finds out.
    #[cfg(test)]
    no_detour: bool,
    /// The card enlarges pictures with RTX Video Super Resolution (until it
    /// refuses).
    rtx: bool,
    target: Target,
    converter: Option<Converter>,
    pool: Option<Arc<Pool>>,
    staging: Option<(ID3D11Texture2D, (u32, u32))>,
    query: Option<ID3D11Query>,
}

/// The part of a decoded texture that is the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Crop {
    pub(super) left: u32,
    pub(super) top: u32,
    pub(super) width: u32,
    pub(super) height: u32,
}

/// The video processor that turns NV12 into BGRA for one crop and one size.
struct Converter {
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    crop: Crop,
    size: (u32, u32),
    /// Where the card draws first. An OpenGL driver may never see what the
    /// video processor writes into a shared texture (it goes on showing what
    /// was there when the texture was registered: two old pictures in turn),
    /// but it does see a copy. Measured on NVIDIA's; an AMD card's player
    /// reports the same, and a copy costs next to nothing on any card.
    detour: Image,
}

impl Gpu {
    /// The default graphics card, or `adapter`.
    pub(super) fn new(adapter: Option<&IDXGIAdapter>) -> Result<Self> {
        let (device, context) = create_device(adapter)?;
        let (name, vendor) = adapter_name(&device);
        let video_device: ID3D11VideoDevice = device
            .cast()
            .context("this graphics card has no video decoding")?;
        let video_context: ID3D11VideoContext = context
            .cast()
            .context("this graphics card has no video decoding")?;
        Ok(Self {
            device,
            context,
            video_context,
            video_device,
            enhance: false,
            watch: Watch::default(),
            #[cfg(test)]
            no_detour: false,
            rtx: vendor == NVIDIA && name.contains("RTX"),
            target: Target::default(),
            name,
            converter: None,
            pool: None,
            staging: None,
            query: None,
        })
    }

    /// Whether the card has RTX Video Super Resolution.
    pub(super) fn rtx(&self) -> bool {
        self.rtx
    }

    /// The pictures are for the window from now on, not for comparing: the
    /// card may enlarge them.
    pub(super) fn enhance(&mut self) {
        self.enhance = true;
        if self.rtx {
            enhance::set_available(true);
        }
    }

    /// Converts a decoded NV12 picture, in `slice` of `source`, into a BGRA
    /// texture of the pool; `None` when the window holds them all.
    pub(super) fn convert(
        &mut self,
        source: &ID3D11Texture2D,
        slice: u32,
        crop: Crop,
    ) -> Result<Option<Surface>> {
        let Crop { width, height, .. } = crop;
        if width == 0 || height == 0 {
            bail!("the decoder gave a picture of no size");
        }
        // Only a window that shows textures directly gets large ones: reading
        // those back would take longer than enlarging them.
        let larger = if self.enhance && self.rtx && interop_works() == Some(true) {
            self.target.size((width, height), Instant::now())
        } else {
            None
        };
        self.convert_to(source, slice, crop, larger)
    }

    /// As [`Self::convert`], enlarged to `larger` by the card's own AI.
    fn convert_to(
        &mut self,
        source: &ID3D11Texture2D,
        slice: u32,
        crop: Crop,
        larger: Option<(u32, u32)>,
    ) -> Result<Option<Surface>> {
        let Crop { width, height, .. } = crop;
        let size = larger.unwrap_or((width, height));
        // SAFETY: plain COM calls on the decoder's texture and ours.
        unsafe {
            if (self.converter.as_ref()).is_none_or(|c| c.crop != crop || c.size != size) {
                let converter = match self.make_converter(crop, size, larger.is_some()) {
                    Err(error) if larger.is_some() => {
                        tracing::info!("pictures are not enlarged by the card: {error:#}");
                        self.rtx = false;
                        enhance::set_available(false);
                        return self.convert_to(source, slice, crop, None);
                    }
                    other => other?,
                };
                if larger.is_some() {
                    tracing::info!(
                        from = ?(width, height),
                        to = ?size,
                        "pictures are enlarged with RTX Video Super Resolution"
                    );
                }
                self.converter = Some(converter);
                self.pool = Some(Pool::new(self.device.clone(), size, (width, height)));
            }
            let (Some(converter), Some(pool)) = (&self.converter, &self.pool) else {
                bail!("no converter");
            };
            let Some(surface) =
                pool.take(|| make_image(&self.device, &self.video_device, &converter.enumerator, size))?
            else {
                tracing::debug!("no free texture: a picture is not shown");
                return Ok(None);
            };

            let mut view = None;
            self.video_device.CreateVideoProcessorInputView(
                source,
                &converter.enumerator,
                &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV {
                            MipSlice: 0,
                            ArraySlice: slice,
                        },
                    },
                },
                Some(&raw mut view),
            )?;
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(view),
                ..Default::default()
            };
            let blt = |to: &Image| {
                (self.video_context).VideoProcessorBlt(
                    &converter.processor,
                    &to.view,
                    0,
                    std::slice::from_ref(&stream),
                )
            };
            let done = blt(&converter.detour);
            #[cfg(test)]
            let direct = self.no_detour;
            #[cfg(not(test))]
            let direct = false;
            if direct {
                let _ = blt(surface.image_of());
            } else {
                self.context
                    .CopyResource(surface.texture(), &converter.detour.texture);
            }
            drop(ManuallyDrop::into_inner(stream.pInputSurface));
            done.context("cannot convert the picture")?;
            if self.watch.due()
                && let Ok(strip) = watch::strip(&self.device, &self.context, &converter.detour.texture, size)
            {
                surface.set_strip(strip);
            }
            // Hand the commands to the card now: the window waits for them.
            self.context.Flush();
            Ok(Some(surface))
        }
    }

    /// The converter of `crop` to pictures of `size`; `enhance` for the
    /// card's own way of enlarging.
    fn make_converter(&self, crop: Crop, size: (u32, u32), enhance: bool) -> Result<Converter> {
        let Crop {
            left,
            top,
            width,
            height,
        } = crop;
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: left + width,
            InputHeight: top + height,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: size.0,
            OutputHeight: size.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let picture = RECT {
            left: i32::try_from(left)?,
            top: i32::try_from(top)?,
            right: i32::try_from(left + width)?,
            bottom: i32::try_from(top + height)?,
        };
        let rect = RECT {
            left: 0,
            top: 0,
            right: i32::try_from(size.0)?,
            bottom: i32::try_from(size.1)?,
        };
        // SAFETY: plain COM calls.
        unsafe {
            let enumerator = self
                .video_device
                .CreateVideoProcessorEnumerator(&raw const content)?;
            let processor = self.video_device.CreateVideoProcessor(&enumerator, 0)?;
            let ctx = &self.video_context;
            ctx.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            ctx.VideoProcessorSetStreamColorSpace(
                &processor,
                0,
                &windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: YUV_LIMITED_BT601,
                },
            );
            ctx.VideoProcessorSetOutputColorSpace(
                &processor,
                &windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: RGB_FULL,
                },
            );
            ctx.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&raw const picture));
            ctx.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&raw const rect));
            ctx.VideoProcessorSetOutputTargetRect(&processor, true, Some(&raw const rect));
            ctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            if enhance {
                let answer = ctx.VideoProcessorSetStreamExtension(
                    &processor,
                    0,
                    &raw const NVIDIA_STREAM,
                    u32::try_from(size_of::<NvidiaStream>())?,
                    (&raw const SUPER_RESOLUTION).cast(),
                );
                windows::core::HRESULT(answer)
                    .ok()
                    .context("no RTX Video Super Resolution")?;
            }
            let detour = make_image(&self.device, &self.video_device, &enumerator, size)?;
            Ok(Converter {
                enumerator,
                processor,
                crop,
                size,
                detour,
            })
        }
    }

    /// Waits until the graphics card finished what it was given.
    pub(super) fn wait(&mut self) {
        // SAFETY: plain COM calls.
        unsafe {
            if self.query.is_none() {
                let mut query = None;
                let desc = D3D11_QUERY_DESC {
                    Query: D3D11_QUERY_EVENT,
                    MiscFlags: 0,
                };
                if self
                    .device
                    .CreateQuery(&raw const desc, Some(&raw mut query))
                    .is_ok()
                {
                    self.query = query;
                }
            }
            let Some(query) = &self.query else { return };
            self.context.End(query);
            self.context.Flush();
            let start = Instant::now();
            while start.elapsed() < GPU_WAIT {
                let mut done = 0u32;
                let got = self.context.GetData(query, Some((&raw mut done).cast()), 4, 0);
                if got.is_ok() && done != 0 {
                    return;
                }
                std::hint::spin_loop();
            }
        }
    }

    /// Copies a converted picture into memory (`0x00RRGGBB`).
    pub(super) fn read(&mut self, surface: &Surface, frame: &mut Frame) -> Result<()> {
        let (width, height) = surface.size();
        if self
            .staging
            .as_ref()
            .is_none_or(|(_, size)| *size != (width, height))
        {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut texture = None;
            // SAFETY: plain COM call.
            unsafe {
                self.device
                    .CreateTexture2D(&raw const desc, None, Some(&raw mut texture))
            }
            .context("no staging texture")?;
            self.staging = Some((texture.context("no staging texture")?, (width, height)));
        }
        let Some((staging, _)) = &self.staging else {
            bail!("no staging texture");
        };
        let (w, h) = (width as usize, height as usize);
        // SAFETY: plain COM calls; the mapped memory holds `height` rows of
        // `RowPitch` bytes while it is mapped.
        unsafe {
            self.context.CopyResource(staging, surface.texture());
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))
                .context("cannot read the picture back")?;
            frame.width = width;
            frame.height = height;
            frame.pixels.clear();
            frame.pixels.reserve(w * h);
            let base = mapped.pData.cast::<u8>();
            for row in 0..h {
                let line = std::slice::from_raw_parts(base.add(row * mapped.RowPitch as usize), w * 4);
                frame.pixels.extend(
                    line.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|&pixel| u32::from_le_bytes(pixel) & 0x00ff_ffff),
                );
            }
            self.context.Unmap(staging, 0);
        }
        Ok(())
    }
}

/// A BGRA texture the converter draws into.
fn make_image(
    device: &ID3D11Device,
    video: &ID3D11VideoDevice,
    enumerator: &ID3D11VideoProcessorEnumerator,
    (width, height): (u32, u32),
) -> Result<Image> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: plain COM calls.
    unsafe {
        device.CreateTexture2D(&raw const desc, None, Some(&raw mut texture))?;
        let texture = texture.context("no texture")?;
        let mut view = None;
        video.CreateVideoProcessorOutputView(
            &texture,
            enumerator,
            &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            },
            Some(&raw mut view),
        )?;
        Ok(Image {
            texture,
            view: view.context("no output view")?,
        })
    }
}

fn create_device(adapter: Option<&IDXGIAdapter>) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let levels = [D3D_FEATURE_LEVEL_11_0];
    let mut device = None;
    let mut context = None;
    // SAFETY: plain COM calls; the out parameters are filled on success.
    unsafe {
        D3D11CreateDevice(
            adapter,
            if adapter.is_some() {
                D3D_DRIVER_TYPE_UNKNOWN
            } else {
                D3D_DRIVER_TYPE_HARDWARE
            },
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&raw mut device),
            None,
            Some(&raw mut context),
        )
        .context("no Direct3D 11 graphics card")?;
        let device: ID3D11Device = device.context("no Direct3D 11 device")?;
        let context = context.context("no Direct3D 11 context")?;
        // The decoder works on its own threads, and so does the window.
        let multithread: ID3D11Multithread = device.cast().context("the device cannot be shared")?;
        let _ = multithread.SetMultithreadProtected(true);
        Ok((device, context))
    }
}

/// The card's name and its maker's PCI number.
fn adapter_name(device: &ID3D11Device) -> (String, u32) {
    // SAFETY: plain COM calls.
    unsafe {
        let name = device
            .cast::<IDXGIDevice>()
            .and_then(|dxgi| dxgi.GetAdapter())
            .and_then(|adapter| adapter.GetDesc())
            .map(|desc| {
                let end = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                (String::from_utf16_lossy(&desc.Description[..end]), desc.VendorId)
            });
        name.unwrap_or_else(|_| ("unknown graphics card".to_owned(), 0))
    }
}

/// Plain grey pictures through the real converter, for the window's tests.
#[cfg(test)]
pub(crate) struct Greys {
    gpu: Gpu,
    source: ID3D11Texture2D,
}

#[cfg(test)]
impl Greys {
    pub(crate) const SIZE: (u32, u32) = (1280, 720);

    pub(crate) fn new() -> Result<Self> {
        let gpu = Gpu::new(None)?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: Self::SIZE.0,
            Height: Self::SIZE.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: windows::Win32::Graphics::Direct3D11::D3D11_BIND_DECODER.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut source = None;
        // SAFETY: plain COM call.
        unsafe {
            gpu.device
                .CreateTexture2D(&raw const desc, None, Some(&raw mut source))?;
        }
        Ok(Self {
            gpu,
            source: source.context("no texture")?,
        })
    }

    pub(crate) fn rtx(&self) -> bool {
        self.gpu.rtx
    }

    /// As a driver that does not see the video processor's work gets them.
    pub(crate) fn without_detour(mut self) -> Self {
        self.gpu.no_detour = true;
        self
    }

    pub(crate) fn name(&self) -> &str {
        &self.gpu.name
    }

    /// A picture of `luma` (16 to 235), enlarged to `larger` by the card.
    pub(crate) fn picture(&mut self, luma: u8, larger: Option<(u32, u32)>) -> Result<Surface> {
        let (width, height) = Self::SIZE;
        let pixels = (width * height) as usize;
        let mut nv12 = vec![luma; pixels];
        nv12.resize(pixels * 3 / 2, 128);
        // SAFETY: the memory holds a whole NV12 picture with rows of `width`.
        unsafe {
            self.gpu
                .context
                .UpdateSubresource(&self.source, 0, None, nv12.as_ptr().cast(), width, 0);
        }
        let crop = Crop {
            left: 0,
            top: 0,
            width,
            height,
        };
        self.gpu
            .convert_to(&self.source, 0, crop, larger)?
            .context("no free texture")
    }
}
