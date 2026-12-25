//! OpenGL for cores that draw with the GPU (N64, GameCube, PS2).
//!
//! The window gets an OpenGL context of the kind the core asked for. The
//! core draws into an offscreen framebuffer this module owns; each frame it
//! is copied to the window with the right aspect ratio, and read back into
//! memory when the screen is shared.
//!
//! The core and this module share the context, and cores keep track of
//! the state they set (Dolphin remembers which framebuffer it left bound
//! and does not bind it again). So whatever this module changes to show a
//! frame is put back exactly as the core left it ([`Saved`]).

#![allow(unsafe_code)]

mod enhance;
mod shader;

use std::ffi::CStr;
use std::num::NonZeroU32;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use glow::HasContext;
use glutin::config::{Config, ConfigTemplateBuilder, GlConfig};
use glutin::context::{ContextApi, ContextAttributesBuilder, GlProfile, PossiblyCurrentContext, Version};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::prelude::{GlSurface, NotCurrentGlContext};
use glutin::surface::{Surface, SwapInterval, WindowSurface};
use glutin_winit::{DisplayBuilder, GlWindow};
use raw_window_handle::HasWindowHandle;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowAttributes};

use self::enhance::Enhance;
use self::shader::{Job, Program};
use crate::debug::Shots;
use crate::filter::Filter;
use crate::libretro::host::{self, Frame};
use crate::libretro::{HwRenderCallback, hw_kind};
use crate::overlay::Layer;
use crate::share::decoder::Surface as GpuPicture;
#[cfg(windows)]
use crate::share::decoder::enhance as rtx;
#[cfg(windows)]
use crate::share::decoder::interop::Interop;
#[cfg(windows)]
use crate::share::decoder::set_interop;

/// Overlan's window background (`#111317`).
const BACKGROUND: (f32, f32, f32) = (0.067, 0.075, 0.09);

/// How the card's decoder pictures reach OpenGL.
#[cfg(windows)]
enum Link {
    /// Not tried yet: the first picture tells.
    Unknown,
    /// Shared with the decoder's device, and the framebuffer they are read from.
    Open(Interop, glow::Framebuffer),
    Failed,
}

/// The window, its OpenGL context and the core's framebuffer.
pub(crate) struct GlPresenter {
    gl: glow::Context,
    context: PossiblyCurrentContext,
    surface: Surface<WindowSurface>,
    framebuffer: glow::Framebuffer,
    /// The framebuffer's colour texture (software pictures are uploaded
    /// here too: some OpenGL cores hand over plain pixels now and then).
    texture: glow::Texture,
    /// The framebuffer's size.
    size: (i32, i32),
    /// The core draws with OpenGL's usual bottom-left origin.
    bottom_left: bool,
    readback: Vec<u8>,
    /// The number (`Host::serial`) of the last picture read back.
    read_back: Option<u64>,
    /// The overlay's own framebuffer, its size and the layer version in it.
    overlay: Option<(glow::Framebuffer, glow::Texture, (i32, i32), u64)>,
    /// The picture's texture grows with the pictures (a viewer's, or a core
    /// that draws in software).
    grows: bool,
    /// The window shows a friend's game: what debug mode notes and keeps of it.
    friends_game: bool,
    noted: Option<([(i32, i32); 2], Filter)>,
    shots: Shots,
    /// How the picture is scaled to the window.
    filter: Filter,
    /// The filters' shader, when the graphics card took it.
    shader: Option<Program>,
    /// Cleans and redraws a friend's game on a window bigger than it.
    enhance: Enhance,
    /// Shows the card's decoder pictures without a copy (see `decoder::interop`).
    #[cfg(windows)]
    link: Link,
    #[cfg(windows)]
    display: glutin::display::Display,
}

impl std::fmt::Debug for GlPresenter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlPresenter")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl GlPresenter {
    /// Opens the window with an OpenGL context for `request`, and a
    /// framebuffer of `max` pixels for the core.
    pub(crate) fn open(
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
        request: &HwRenderCallback,
        max: (u32, u32),
    ) -> Result<(Arc<Window>, Self)> {
        let template = ConfigTemplateBuilder::new()
            .with_depth_size(if request.depth { 24 } else { 0 })
            .with_stencil_size(if request.stencil { 8 } else { 0 });
        let (window, config) = DisplayBuilder::new()
            .with_window_attributes(Some(attributes))
            .build(event_loop, template, pick_config)
            .map_err(|e| anyhow!("cannot set up OpenGL: {e}"))?;
        let window = Arc::new(window.context("no window")?);
        let raw = window.window_handle().context("no window handle")?.as_raw();
        let display = config.display();

        let attempts: Vec<_> = if request.context_type == hw_kind::OPENGL_CORE {
            core_versions(request.version_major, request.version_minor)
                .into_iter()
                .map(|(major, minor)| {
                    ContextAttributesBuilder::new()
                        .with_profile(GlProfile::Core)
                        .with_context_api(ContextApi::OpenGl(Some(Version::new(major, minor))))
                })
                .collect()
        } else {
            vec![
                ContextAttributesBuilder::new()
                    .with_profile(GlProfile::Compatibility)
                    .with_context_api(ContextApi::OpenGl(None)),
            ]
        };
        // SAFETY: the window handle belongs to `window`, which outlives the
        // context (both are kept in the app; the presenter drops first).
        let context = attempts
            .into_iter()
            .find_map(|api| unsafe { display.create_context(&config, &api.build(Some(raw))) }.ok())
            .context("this graphics card does not offer the OpenGL version the emulator needs")?;
        let surface_attributes = window
            .build_surface_attributes(glutin::surface::SurfaceAttributesBuilder::default())
            .context("cannot describe the window surface")?;
        // SAFETY: as above.
        let surface = unsafe { display.create_window_surface(&config, &surface_attributes) }
            .context("cannot create the window surface")?;
        let context = context
            .make_current(&surface)
            .context("cannot use the OpenGL context")?;
        // Frames are paced by the emulator clock, not the display.
        let _ = surface.set_swap_interval(&context, SwapInterval::DontWait);

        let loader = display.clone();
        // SAFETY: the context is current on this thread.
        let gl =
            unsafe { glow::Context::from_loader_function_cstr(|name| loader.get_proc_address(name).cast()) };
        // SAFETY: the context is current on this thread; two string queries.
        unsafe {
            crate::diag::note_renderer(
                &gl.get_parameter_string(glow::RENDERER),
                &gl.get_parameter_string(glow::VENDOR),
            );
        }
        // Without a graphics driver Windows offers OpenGL 1.1 for any request:
        // what follows would call functions that are not there.
        if gl.version().major < 3 {
            bail!(
                "this PC only offers OpenGL {}.{}",
                gl.version().major,
                gl.version().minor
            );
        }
        let lookup = display.clone();
        host::set_gl_loader(Box::new(move |name: &CStr| lookup.get_proc_address(name).cast()));

        let size = (
            i32::try_from(max.0.max(1)).unwrap_or(1024),
            i32::try_from(max.1.max(1)).unwrap_or(1024),
        );
        let (framebuffer, texture) = create_framebuffer(&gl, size, request.depth, request.stencil)?;
        let shader = match Program::new(&gl) {
            Ok(program) => Some(program),
            Err(error) => {
                tracing::info!("no picture filters: {error:#}");
                None
            }
        };
        host::with(|h| h.hw_framebuffer = framebuffer.0.get());
        Ok((
            window,
            Self {
                gl,
                context,
                surface,
                framebuffer,
                texture,
                size,
                bottom_left: request.bottom_left_origin,
                readback: Vec::new(),
                read_back: None,
                overlay: None,
                grows: false,
                friends_game: false,
                noted: None,
                shots: Shots::default(),
                filter: Filter::Original,
                shader,
                enhance: Enhance::default(),
                #[cfg(windows)]
                link: Link::Unknown,
                #[cfg(windows)]
                display,
            },
        ))
    }

    /// Opens the window of a viewer, who has no core, or of a core that draws
    /// in software: plain OpenGL, with a framebuffer of `max` pixels (it
    /// grows if a picture is bigger).
    pub(crate) fn open_plain(
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
        max: (u32, u32),
    ) -> Result<(Arc<Window>, Self)> {
        let request = HwRenderCallback {
            context_type: hw_kind::OPENGL,
            context_reset: None,
            get_current_framebuffer: None,
            get_proc_address: None,
            depth: false,
            stencil: false,
            bottom_left_origin: false,
            version_major: 0,
            version_minor: 0,
            cache_context: false,
            context_destroy: None,
            debug_context: false,
        };
        let (window, mut presenter) = Self::open(event_loop, attributes, &request, max)?;
        presenter.grows = true;
        Ok((window, presenter))
    }

    /// The window changed size.
    pub(crate) fn resize(&self, width: u32, height: u32) {
        if let (Some(w), Some(h)) = (NonZeroU32::new(width), NonZeroU32::new(height)) {
            self.surface.resize(&self.context, w, h);
        }
    }

    /// Whether picture filters can be used (the graphics card took the
    /// filters' shader).
    pub(crate) fn filters(&self) -> bool {
        self.shader.is_some()
    }

    /// Chooses how the picture is scaled from the next one on.
    pub(crate) fn set_filter(&mut self, filter: Filter) {
        self.filter = filter;
    }

    /// Says that this window shows a friend's game.
    pub(crate) fn set_viewer(&mut self) {
        self.friends_game = true;
        self.enhance.set_viewer();
    }

    /// Whether a friend's game can be enhanced here, by the decoder's card or
    /// by this window: the menu only offers it then.
    pub(crate) fn enhances(&self) -> bool {
        #[cfg(windows)]
        if rtx::available() {
            return true;
        }
        self.enhance.available()
    }

    /// Whether a friend's game is enhanced when shown bigger (it is, unless
    /// turned off or the graphics card cannot).
    pub(crate) fn set_enhance(&mut self, on: bool) {
        #[cfg(windows)]
        rtx::set_on(on);
        self.enhance.set(&self.gl, on);
    }

    /// Shows the core's last picture at `aspect`: the framebuffer, or the
    /// plain pixels in `frame` when the core handed over a software picture.
    /// `serial` is the picture's number (`Host::serial`).
    #[allow(clippy::too_many_lines)] // one picture, from the lock to the swap
    pub(crate) fn present(
        &mut self,
        window: &Window,
        frame: &Frame,
        serial: u64,
        surface: Option<&GpuPicture>,
        aspect: f32,
        layer: &Layer,
    ) -> Result<()> {
        let software = plain_picture(frame, serial, self.read_back);
        let size = window.inner_size();
        let (out_w, out_h) = (
            i32::try_from(size.width).unwrap_or(0),
            i32::try_from(size.height).unwrap_or(0),
        );
        if out_w == 0 || out_h == 0 {
            return Ok(());
        }
        // A picture in the card's memory is locked for OpenGL; one that
        // cannot be shown is skipped (the decoder then reads pictures back).
        #[cfg(windows)]
        let card = match surface {
            Some(surface) => match self.lock_surface(surface) {
                Some(shown) => Some(shown),
                None => return Ok(()),
            },
            None => None,
        };
        #[cfg(not(windows))]
        let card = {
            let _ = surface;
            None::<(glow::Framebuffer, glow::Texture, (i32, i32))>
        };
        if software && self.grows {
            // Before the state is noted: this may delete the texture bound now.
            self.grow(frame.width, frame.height);
        }
        let saved = Saved::capture(&self.gl);
        if software {
            self.upload(frame);
        }
        let (src_w, src_h) = card.map_or_else(|| self.picture_size(frame), |(_, _, size)| size);
        let read_from = card.map_or(self.framebuffer, |(framebuffer, _, _)| framebuffer);
        let gl = &self.gl;
        // SAFETY: the context is current; names are this module's own.
        unsafe {
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            gl.viewport(0, 0, out_w, out_h);
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(BACKGROUND.0, BACKGROUND.1, BACKGROUND.2, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            if src_w > 0 && src_h > 0 {
                let (x, y, w, h) = fit(out_w, out_h, aspect);
                #[cfg(windows)]
                rtx::set_window(match (u32::try_from(w), u32::try_from(h)) {
                    (Ok(w), Ok(h)) if matches!(self.filter, Filter::Original | Filter::Smooth) => {
                        Some((w, h))
                    }
                    _ => None,
                });
                // Window coordinates grow upwards: a top-left picture is flipped.
                let upright = self.bottom_left && !software && card.is_none();
                let program = self.shader.as_ref().filter(|_| self.filter != Filter::Original);
                let picture = enhance::Job {
                    texture: card.map_or(self.texture, |(_, texture, _)| texture),
                    src: (src_w, src_h),
                    rect: (x, y, w, h),
                    top_first: !upright,
                };
                // The card's decoder has a way of its own (it starts a moment
                // after the window rests): the picture is left to it.
                #[cfg(windows)]
                let theirs = card.is_some() && rtx::available();
                #[cfg(not(windows))]
                let theirs = false;
                if !theirs && self.enhance.show(gl, self.filter, &picture) {
                    // Shown.
                } else if let Some(program) = program {
                    let job = Job {
                        filter: self.filter,
                        texture: card.map_or(self.texture, |(_, texture, _)| texture),
                        src: (src_w, src_h),
                        tex: if card.is_some() { (src_w, src_h) } else { self.size },
                        rect: (x, y, w, h),
                        top_first: !upright,
                        cell: window_cell(window),
                    };
                    let state = shader::Saved::capture(gl);
                    state.free_unit(gl);
                    program.draw(gl, &job);
                    state.restore(gl);
                } else {
                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(read_from));
                    let (dst_y0, dst_y1) = if upright { (y, y + h) } else { (y + h, y) };
                    gl.blit_framebuffer(
                        0,
                        0,
                        src_w,
                        src_h,
                        x,
                        dst_y0,
                        x + w,
                        dst_y1,
                        glow::COLOR_BUFFER_BIT,
                        if self.filter == Filter::Original && !crate::video::smooth(src_w, src_h) {
                            glow::NEAREST
                        } else {
                            glow::LINEAR
                        },
                    );
                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
                }
            }
        }
        if self.friends_game {
            self.watch_window((src_w, src_h), (out_w, out_h));
        }
        self.draw_overlay(layer, out_w, out_h);
        window.pre_present_notify();
        let shown = self
            .surface
            .swap_buffers(&self.context)
            .context("cannot show the picture");
        saved.restore(&self.gl);
        #[cfg(windows)]
        if card.is_some()
            && let Link::Open(interop, _) = &mut self.link
        {
            interop.release();
        }
        shown
    }

    /// What debug mode wants of a friend's game in this window: its sizes
    /// and, now and then, the picture just drawn.
    fn watch_window(&mut self, from: (i32, i32), to: (i32, i32)) {
        let now = ([from, to], self.filter);
        if self.noted != Some(now) {
            self.noted = Some(now);
            crate::debug::fact(
                "window",
                format!("{}x{} in {}x{}, {:?}", from.0, from.1, to.0, to.1, self.filter),
            );
        }
        let gl = &self.gl;
        self.shots.keep("window", || window_picture(gl, to));
    }

    /// Locks `surface` for OpenGL and attaches it to a framebuffer to read
    /// from (and the texture itself, for sampling), with its size; `None` when this graphics card cannot (then the
    /// decoder reads its pictures back instead).
    #[cfg(windows)]
    fn lock_surface(
        &mut self,
        surface: &GpuPicture,
    ) -> Option<(glow::Framebuffer, glow::Texture, (i32, i32))> {
        if matches!(self.link, Link::Unknown) {
            let display = self.display.clone();
            let loader = move |name: &CStr| display.get_proc_address(name).cast();
            self.link = match Interop::open(&loader, surface).and_then(|interop| {
                // SAFETY: the context is current.
                let framebuffer = unsafe { self.gl.create_framebuffer() }.map_err(|e| anyhow!("{e}"))?;
                Ok((interop, framebuffer))
            }) {
                Ok((interop, framebuffer)) => {
                    tracing::info!("pictures of the video decoder are shown without a copy");
                    set_interop(true);
                    Link::Open(interop, framebuffer)
                }
                Err(error) => {
                    tracing::info!("pictures of the video decoder are copied: {error:#}");
                    set_interop(false);
                    Link::Failed
                }
            };
        }
        let Link::Open(interop, framebuffer) = &mut self.link else {
            return None;
        };
        let framebuffer = *framebuffer;
        let texture = match interop.bind(&self.gl, surface) {
            Ok(texture) => texture,
            Err(error) => {
                tracing::warn!("pictures of the video decoder are copied from now on: {error:#}");
                set_interop(false);
                interop.close(&self.gl);
                self.link = Link::Failed;
                return None;
            }
        };
        let (width, height) = surface.size();
        let mut old = false;
        // SAFETY: the context is current; the names are this module's own
        // and the texture is locked for OpenGL.
        unsafe {
            self.gl
                .bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
            self.gl.framebuffer_texture_2d(
                glow::READ_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            old |= interop.shows_old(&self.gl, surface);
        }
        if old {
            tracing::warn!("this graphics driver shows old pictures: they are copied from now on");
            crate::debug::fact("old_pictures", "seen, copied since");
            set_interop(false);
            interop.release();
            // Left as it is until the window closes: a driver in this state
            // crashes when its textures are taken back (NVIDIA's does).
            std::mem::forget(std::mem::replace(&mut self.link, Link::Failed));
            return None;
        }
        Some((
            framebuffer,
            texture,
            (
                i32::try_from(width).unwrap_or(0),
                i32::try_from(height).unwrap_or(0),
            ),
        ))
    }

    /// Copies the overlay's panels over the window (uploading the overlay
    /// first when it changed).
    fn draw_overlay(&mut self, layer: &Layer, out_w: i32, out_h: i32) {
        let size = (
            i32::try_from(layer.width).unwrap_or(0),
            i32::try_from(layer.height).unwrap_or(0),
        );
        if layer.rects.is_empty() || size != (out_w, out_h) {
            return;
        }
        if self.overlay.is_some_and(|(_, _, s, _)| s != size) {
            self.drop_overlay();
        }
        if self.overlay.is_none() {
            match create_framebuffer(&self.gl, size, false, false) {
                Ok((framebuffer, texture)) => self.overlay = Some((framebuffer, texture, size, u64::MAX)),
                Err(error) => {
                    tracing::warn!(%error, "no overlay");
                    return;
                }
            }
        }
        let Some((framebuffer, texture, _, version)) = &mut self.overlay else {
            return;
        };
        let gl = &self.gl;
        // SAFETY: the context is current; the names are this module's own and
        // the pixels hold exactly the texture's size.
        unsafe {
            if *version != layer.version {
                let bytes: Vec<u8> = layer.pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
                let previous = gl.get_parameter_i32(glow::TEXTURE_BINDING_2D);
                gl.bind_texture(glow::TEXTURE_2D, Some(*texture));
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    size.0,
                    size.1,
                    glow::BGRA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&bytes)),
                );
                let previous = u32::try_from(previous)
                    .ok()
                    .and_then(std::num::NonZeroU32::new)
                    .map(glow::NativeTexture);
                gl.bind_texture(glow::TEXTURE_2D, previous);
                *version = layer.version;
            }
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(*framebuffer));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            for rect in &layer.rects {
                // The texture's first row is the top; the window's the bottom.
                gl.blit_framebuffer(
                    rect.x,
                    rect.y,
                    rect.x + rect.w,
                    rect.y + rect.h,
                    rect.x,
                    out_h - rect.y,
                    rect.x + rect.w,
                    out_h - rect.y - rect.h,
                    glow::COLOR_BUFFER_BIT,
                    glow::NEAREST,
                );
            }
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
        }
    }

    fn drop_overlay(&mut self) {
        if let Some((framebuffer, texture, _, _)) = self.overlay.take() {
            // SAFETY: the context is current; the names are this module's own.
            unsafe {
                self.gl.delete_framebuffer(framebuffer);
                self.gl.delete_texture(texture);
            }
        }
    }

    /// Binds the core's framebuffer, with a viewport of its size, before the
    /// core first draws: some cores read the drawing size from that state
    /// instead of asking.
    pub(crate) fn hand_over(&self) {
        // SAFETY: the context is current; the framebuffer is this module's own.
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
            self.gl.viewport(0, 0, self.size.0, self.size.1);
        }
    }

    /// Puts a software picture (top row first) into the texture.
    fn upload(&self, frame: &Frame) {
        let (w, h) = self.picture_size(frame);
        let row = frame.width as usize;
        let (wu, hu) = (usize::try_from(w).unwrap_or(0), usize::try_from(h).unwrap_or(0));
        if wu == 0 || hu == 0 || frame.pixels.len() < row * hu {
            return;
        }
        // SAFETY: the pixels are `0x00RRGGBB` words, which in memory are
        // the bytes of BGRA pixels; the slice holds at least `h` rows of
        // `row` pixels, and the row length tells OpenGL where each starts.
        unsafe {
            let bytes =
                std::slice::from_raw_parts(frame.pixels.as_ptr().cast::<u8>(), frame.pixels.len() * 4);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            self.gl
                .pixel_store_i32(glow::UNPACK_ROW_LENGTH, i32::try_from(row).unwrap_or(0));
            self.gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                w,
                h,
                glow::BGRA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(bytes)),
            );
            self.gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
        }
    }

    /// A viewer's picture may be bigger than the first guess: a texture
    /// that fits it replaces the old one.
    fn grow(&mut self, width: u32, height: u32) {
        let wanted = (
            i32::try_from(width).unwrap_or(0).max(self.size.0),
            i32::try_from(height).unwrap_or(0).max(self.size.1),
        );
        if wanted == self.size {
            return;
        }
        match create_framebuffer(&self.gl, wanted, false, false) {
            Ok((framebuffer, texture)) => {
                // SAFETY: the context is current; the old names are this module's own.
                unsafe {
                    self.gl.delete_framebuffer(self.framebuffer);
                    self.gl.delete_texture(self.texture);
                }
                self.framebuffer = framebuffer;
                self.texture = texture;
                self.size = wanted;
            }
            Err(error) => tracing::warn!(%error, "no room for a bigger picture"),
        }
    }

    /// Copies the core's last picture into `frame.pixels` (`0x00RRGGBB`,
    /// top row first), for sharing the screen. A software picture is
    /// already there. `serial` is the picture's number (`Host::serial`).
    pub(crate) fn read_back(&mut self, frame: &mut Frame, serial: u64) {
        if !frame.pixels.is_empty() {
            return;
        }
        let (w, h) = self.picture_size(frame);
        if w == 0 || h == 0 {
            return;
        }
        let (wu, hu) = (usize::try_from(w).unwrap_or(0), usize::try_from(h).unwrap_or(0));
        self.readback.resize(wu * hu * 4, 0);
        let gl = &self.gl;
        let saved = Saved::capture(gl);
        // SAFETY: the buffer holds exactly `w * h` RGBA pixels.
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.framebuffer));
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.read_pixels(
                0,
                0,
                w,
                h,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut self.readback)),
            );
        }
        saved.restore(gl);
        self.read_back = Some(serial);
        frame.pixels.clear();
        frame.pixels.reserve(wu * hu);
        let rows = self.readback.chunks_exact(wu * 4);
        let mut push = |row: &[u8]| {
            frame.pixels.extend(
                row.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&[r, g, b, _]| (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)),
            );
        };
        // Memory rows start at the bottom for OpenGL-style pictures.
        if self.bottom_left {
            rows.rev().for_each(&mut push);
        } else {
            rows.for_each(&mut push);
        }
    }

    fn picture_size(&self, frame: &Frame) -> (i32, i32) {
        (
            i32::try_from(frame.width).unwrap_or(0).min(self.size.0),
            i32::try_from(frame.height).unwrap_or(0).min(self.size.1),
        )
    }
}

/// The config with the fewest samples (no multisampling: the core's
/// framebuffer is copied, not drawn into the window).
fn pick_config(configs: Box<dyn Iterator<Item = Config> + '_>) -> Config {
    configs
        .reduce(|best, next| {
            if next.num_samples() < best.num_samples() {
                next
            } else {
                best
            }
        })
        .unwrap_or_else(unreachable_config)
}

/// The OpenGL state this module changes to show or read a frame, as the
/// core left it.
struct Saved {
    read_framebuffer: i32,
    draw_framebuffer: i32,
    viewport: [i32; 4],
    scissor_test: bool,
    clear_color: [f32; 4],
    texture: i32,
    unpack_alignment: i32,
    unpack_row_length: i32,
    pack_alignment: i32,
}

impl Saved {
    fn capture(gl: &glow::Context) -> Self {
        let mut viewport = [0; 4];
        let mut clear_color = [0.0; 4];
        // SAFETY: the context is current; the slices fit what is read.
        unsafe {
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            gl.get_parameter_f32_slice(glow::COLOR_CLEAR_VALUE, &mut clear_color);
            Self {
                read_framebuffer: gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING),
                draw_framebuffer: gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING),
                viewport,
                scissor_test: gl.is_enabled(glow::SCISSOR_TEST),
                clear_color,
                texture: gl.get_parameter_i32(glow::TEXTURE_BINDING_2D),
                unpack_alignment: gl.get_parameter_i32(glow::UNPACK_ALIGNMENT),
                unpack_row_length: gl.get_parameter_i32(glow::UNPACK_ROW_LENGTH),
                pack_alignment: gl.get_parameter_i32(glow::PACK_ALIGNMENT),
            }
        }
    }

    fn restore(&self, gl: &glow::Context) {
        let name = |raw: i32| u32::try_from(raw).ok().and_then(NonZeroU32::new);
        let [left, bottom, width, height] = self.viewport;
        let [red, green, blue, alpha] = self.clear_color;
        // SAFETY: the context is current; the names were bound before.
        unsafe {
            gl.bind_framebuffer(
                glow::READ_FRAMEBUFFER,
                name(self.read_framebuffer).map(glow::NativeFramebuffer),
            );
            gl.bind_framebuffer(
                glow::DRAW_FRAMEBUFFER,
                name(self.draw_framebuffer).map(glow::NativeFramebuffer),
            );
            gl.viewport(left, bottom, width, height);
            if self.scissor_test {
                gl.enable(glow::SCISSOR_TEST);
            } else {
                gl.disable(glow::SCISSOR_TEST);
            }
            gl.clear_color(red, green, blue, alpha);
            gl.bind_texture(glow::TEXTURE_2D, name(self.texture).map(glow::NativeTexture));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, self.unpack_alignment);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, self.unpack_row_length);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, self.pack_alignment);
        }
    }
}

#[allow(clippy::panic)] // glutin never offers an empty list
fn unreachable_config() -> Config {
    panic!("the system offered no OpenGL configuration")
}

fn create_framebuffer(
    gl: &glow::Context,
    size: (i32, i32),
    depth: bool,
    stencil: bool,
) -> Result<(glow::Framebuffer, glow::Texture)> {
    // SAFETY: the context is current; every name is created here.
    unsafe {
        let framebuffer = gl.create_framebuffer().map_err(|e| anyhow!("{e}"))?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        let texture = gl.create_texture().map_err(|e| anyhow!("{e}"))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            i32::try_from(glow::RGBA8).unwrap_or_default(),
            size.0,
            size.1,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        let linear = i32::try_from(glow::LINEAR).unwrap_or_default();
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, linear);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, linear);
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        if depth || stencil {
            let buffer = gl.create_renderbuffer().map_err(|e| anyhow!("{e}"))?;
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(buffer));
            let (format, attachment) = if stencil {
                (glow::DEPTH24_STENCIL8, glow::DEPTH_STENCIL_ATTACHMENT)
            } else {
                (glow::DEPTH_COMPONENT24, glow::DEPTH_ATTACHMENT)
            };
            gl.renderbuffer_storage(glow::RENDERBUFFER, format, size.0, size.1);
            gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, attachment, glow::RENDERBUFFER, Some(buffer));
        }
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        if status != glow::FRAMEBUFFER_COMPLETE {
            return Err(anyhow!("the graphics card refused the framebuffer ({status:#x})"));
        }
        Ok((framebuffer, texture))
    }
}

/// Core-profile versions to ask for, newest first. A newer core profile runs
/// everything an older one does, and some drivers give exactly the version
/// asked for, so asking for the core's minimum would hide features it can
/// use when present (PS2 needs 4.3 for its best renderer).
fn core_versions(major: u32, minor: u32) -> Vec<(u8, u8)> {
    let wanted = if major < 3 { (3, 2) } else { (major, minor) };
    let mut versions: Vec<(u8, u8)> = [(4, 6), (4, 5), (4, 3)]
        .into_iter()
        .filter(|&(a, b)| (u32::from(a), u32::from(b)) > wanted)
        .collect();
    versions.push((
        u8::try_from(wanted.0).unwrap_or(3),
        u8::try_from(wanted.1).unwrap_or(2),
    ));
    versions
}

/// Whether `frame` holds a picture the core drew in memory, to be uploaded:
/// one that [`GlPresenter::read_back`] copied from the card (picture number
/// `read_back`) is in the framebuffer already.
fn plain_picture(frame: &Frame, serial: u64, read_back: Option<u64>) -> bool {
    !frame.pixels.is_empty() && read_back != Some(serial)
}

/// The largest centered rectangle with `aspect` inside the window.
fn fit(out_w: i32, out_h: i32, aspect: f32) -> (i32, i32, i32, i32) {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        f64::from(aspect)
    } else {
        4.0 / 3.0
    };
    #[allow(clippy::cast_possible_truncation)] // window sizes are small
    let by_height = (f64::from(out_h) * aspect).round() as i32;
    let (w, h) = if by_height <= out_w {
        (by_height.max(1), out_h)
    } else {
        #[allow(clippy::cast_possible_truncation)]
        let h = (f64::from(out_w) / aspect).round() as i32;
        (out_w, h.clamp(1, out_h))
    };
    ((out_w - w) / 2, (out_h - h) / 2, w, h)
}

/// Window pixels per cell of the CRT mask: one per physical pixel of a
/// 1x screen, growing with a sharper one.
#[allow(clippy::cast_possible_truncation)] // a scale factor is a small number
fn window_cell(window: &Window) -> f32 {
    window.scale_factor().round().max(1.0) as f32
}

/// The picture just drawn in the window, which is `size` big.
fn window_picture(gl: &glow::Context, size: (i32, i32)) -> Frame {
    let (width, height) = (size.0.cast_unsigned(), size.1.cast_unsigned());
    let mut bytes = vec![0u8; width as usize * height as usize * 4];
    // SAFETY: the buffer holds exactly the window's RGBA pixels.
    unsafe {
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
        gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
        gl.read_pixels(
            0,
            0,
            size.0,
            size.1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut bytes)),
        );
    }
    let mut frame = Frame::default();
    (frame.width, frame.height) = (width, height);
    // (Rows start at the bottom.)
    let rows = bytes.chunks_exact(width as usize * 4).rev();
    frame.pixels = rows
        .flat_map(|row| row.as_chunks::<4>().0)
        .map(|&[r, g, b, _]| u32::from_be_bytes([0, r, g, b]))
        .collect();
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_is_centred_with_its_aspect() {
        assert_eq!(fit(1920, 1080, 4.0 / 3.0), (240, 0, 1440, 1080));
        assert_eq!(fit(640, 960, 4.0 / 3.0), (0, 240, 640, 480));
    }

    #[test]
    fn a_picture_read_back_for_sharing_is_not_uploaded_again() {
        let empty = Frame::default();
        let filled = Frame {
            width: 1,
            height: 1,
            pixels: vec![0],
        };
        assert!(!plain_picture(&empty, 7, None), "drawn by the card");
        assert!(plain_picture(&filled, 7, None), "drawn in memory");
        assert!(!plain_picture(&filled, 7, Some(7)), "read back from the card");
        assert!(plain_picture(&filled, 8, Some(7)), "a later one, drawn in memory");
    }

    /// Shows pictures of the card's decoder in an invisible window and reads
    /// each back through OpenGL: every one must be the newest.
    #[cfg(windows)]
    struct Shown {
        outcome: Result<Vec<String>>,
        /// See [`noticed`].
        fooled: Result<Option<(u32, u32)>>,
    }

    #[cfg(windows)]
    impl winit::application::ApplicationHandler for Shown {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            self.outcome = stale_pictures(event_loop);
            self.fooled = noticed(event_loop);
            event_loop.exit();
        }

        fn window_event(
            &mut self,
            _: &ActiveEventLoop,
            _: winit::window::WindowId,
            _: winit::event::WindowEvent,
        ) {
        }
    }

    #[cfg(windows)]
    fn hidden() -> WindowAttributes {
        WindowAttributes::default().with_visible(false)
    }

    #[cfg(windows)]
    impl GlPresenter {
        /// Whether OpenGL sees the grey picture of `luma` that is locked now.
        fn shows(&self, luma: u8, (width, height): (i32, i32)) -> bool {
            let mut pixel = [0u8; 4];
            // SAFETY: the picture is attached to the bound framebuffer.
            unsafe {
                self.gl.read_pixels(
                    width / 2,
                    height / 2,
                    1,
                    1,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut pixel)),
                );
            }
            let wanted = (f64::from(luma) - 16.0) * 255.0 / 219.0;
            (f64::from(pixel[0]) - wanted).abs() <= 6.0
        }
    }

    #[cfg(windows)]
    fn stale_pictures(event_loop: &ActiveEventLoop) -> Result<Vec<String>> {
        use crate::share::decoder::Greys;

        let (_window, mut presenter) = GlPresenter::open_plain(event_loop, hidden(), (64, 64))?;
        // What debug mode keeps is the window, the right way up: green above red.
        // SAFETY: the context is current.
        unsafe {
            presenter.gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            presenter.gl.clear_color(1.0, 0.0, 0.0, 1.0);
            presenter.gl.clear(glow::COLOR_BUFFER_BIT);
            presenter.gl.enable(glow::SCISSOR_TEST);
            presenter.gl.scissor(0, 8, 64, 64);
            presenter.gl.clear_color(0.0, 1.0, 0.0, 1.0);
            presenter.gl.clear(glow::COLOR_BUFFER_BIT);
            presenter.gl.disable(glow::SCISSOR_TEST);
        }
        let kept = window_picture(&presenter.gl, (32, 16));
        assert_eq!((kept.width, kept.height, kept.pixels.len()), (32, 16, 512));
        assert_eq!((kept.pixels[0], kept.pixels[511]), (0x0000_ff00, 0x00ff_0000));
        let mut card = Greys::new()?;
        // Which drivers this run is about: a PC may have two.
        // SAFETY: the context is current.
        let renderer = unsafe { presenter.gl.get_parameter_string(glow::RENDERER) };
        eprintln!("decoder on {}, window on {renderer}", card.name());
        let mut stale = Vec::new();
        // Sizes change as the window does; NVIDIA's driver also crashed there.
        let sizes = [
            None,
            Some((2560, 1440)),
            Some((1920, 1080)),
            None,
            Some((3840, 2160)),
        ];
        for larger in sizes.map(|size| size.filter(|_| card.rtx())) {
            // The window holds one picture while the next is made, as in a game.
            let mut held = None;
            for n in 0..20u32 {
                let luma = u8::try_from(20 + (n * 37) % 200)?;
                let surface = card.picture(luma, larger)?;
                let (_, _, (width, height)) = presenter
                    .lock_surface(&surface)
                    .context("the card's picture cannot be shown")?;
                let right = presenter.shows(luma, (width, height));
                if let Link::Open(interop, _) = &mut presenter.link {
                    interop.release();
                }
                if !right {
                    stale.push(format!("{larger:?} {n}"));
                }
                held = Some(surface);
            }
            drop(held);
        }
        Ok(stale)
    }

    #[test]
    #[cfg(windows)]
    fn the_window_never_shows_an_old_picture_of_the_card() -> Result<()> {
        use winit::platform::windows::EventLoopBuilderExtWindows;

        let event_loop = winit::event_loop::EventLoop::builder()
            .with_any_thread(true)
            .build()?;
        let mut shown = Shown {
            outcome: Err(anyhow!("no window")),
            fooled: Err(anyhow!("no window")),
        };
        event_loop.run_app(&mut shown)?;
        match shown.outcome {
            Ok(stale) => assert!(stale.is_empty(), "{} old: {stale:?}", stale.len()),
            // A PC without a graphics card (a build server) has nothing to check.
            Err(error) => eprintln!("not checked: {error:#}"),
        }
        // And a driver that does is found out: the pictures are made in the
        // way that at least NVIDIA's misses.
        match shown.fooled {
            Ok(Some((at, old))) => {
                assert!(old > 0, "nothing was wrong");
                assert!(at < 60, "a second at most, not {at} pictures");
            }
            Ok(None) => eprintln!("this driver misses nothing"),
            Err(error) if error.to_string().contains("nobody noticed") => return Err(error),
            Err(error) => eprintln!("not checked: {error:#}"),
        }
        Ok(())
    }

    /// The picture at which the window gave the textures up, and how many old
    /// ones it had shown; `None` when this PC's driver misses none.
    #[cfg(windows)]
    fn noticed(event_loop: &ActiveEventLoop) -> Result<Option<(u32, u32)>> {
        use crate::share::decoder::Greys;

        let (_window, mut presenter) = GlPresenter::open_plain(event_loop, hidden(), (64, 64))?;
        let mut card = Greys::new()?.without_detour();
        let (mut held, mut old) = (None, 0);
        for n in 0..300u32 {
            let luma = u8::try_from(20 + (n * 37) % 200)?;
            let surface = card.picture(luma, None)?;
            let Some((_, _, size)) = presenter.lock_surface(&surface) else {
                anyhow::ensure!(n > 0, "the card's picture cannot be shown");
                return Ok(Some((n, old)));
            };
            if !presenter.shows(luma, size) {
                old += 1;
            }
            if let Link::Open(interop, _) = &mut presenter.link {
                interop.release();
            }
            held = Some(surface);
        }
        drop(held);
        anyhow::ensure!(old == 0, "{old} old pictures of 300 and nobody noticed");
        Ok(None)
    }

    #[test]
    fn the_newest_core_profile_is_tried_first() {
        assert_eq!(core_versions(3, 3), [(4, 6), (4, 5), (4, 3), (3, 3)]);
        assert_eq!(core_versions(4, 5), [(4, 6), (4, 5)]);
        assert_eq!(core_versions(0, 0), [(4, 6), (4, 5), (4, 3), (3, 2)]);
    }
}
