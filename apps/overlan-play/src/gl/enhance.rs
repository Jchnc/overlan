//! Makes a shared game's picture look better on a window bigger than it, on
//! any graphics card with OpenGL 4.3: what a low bitrate leaves in it (blocks,
//! bands in dark gradients, ringing) is cleaned first, then its luma is
//! doubled by a small neural network (`ArtCNN`), and the result is scaled to
//! the exact size.
//!
//! The cleaning comes first because the network, like any sharpener, takes
//! the edges of blocks for edges of the picture.
//!
//! It has to pay for itself: the card's time is measured, the network only
//! comes in on a card that is quick at the rest, and when a picture takes too
//! long the work is cut down step by step, to nothing if need be
//! ([`Governor`]). The picture is then shown as if this module did not exist.
//!
//! Like the filters, it puts back the state it changes ([`State`]).

use std::collections::VecDeque;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use glow::HasContext;

use super::shader;
use crate::filter::Filter;

const COMMON: &str = include_str!("enhance/common.glsl");
const FINE: &str = include_str!("enhance/fine.glsl");
const CELLS: &str = include_str!("enhance/cells.glsl");
const SPREAD: &str = include_str!("enhance/spread.glsl");
const FLAT: &str = include_str!("enhance/flat.glsl");
const SHOW: &str = include_str!("enhance/show.glsl");
/// The network, in mpv's format (MIT, see the notice inside).
const MODEL: &str = include_str!("enhance/ArtCNN_C4F16_DN.glsl");

const VERTEX: &str = r"#version 430
void main() {
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
";

/// Distances, in cells, the flat areas are evened over.
const SPREADS: [i32; 3] = [1, 2, 4];

/// The network doubles the picture: below this enlargement most of its work
/// would be thrown away.
const MODEL_FROM: f32 = 1.2;

/// Pictures, without and with the network, that are looked at for OpenGL
/// errors: a card that takes the shaders and then fails to run them would
/// show nothing, and asking has a cost the later pictures need not pay.
const CHECKED: u32 = 3;

/// Texture units the passes read from.
const UNITS: u32 = 2;

/// The passes' textures, and the network's result (luma alone).
const FORMAT: u32 = glow::RGBA16F;
const RESULT_FORMAT: u32 = glow::R16F;

/// What a draw needs to know about the picture and where it goes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Job {
    pub(super) texture: glow::Texture,
    /// The picture's size: it is the top-left part of its texture.
    pub(super) src: (i32, i32),
    /// Where the picture goes in the window (bottom-left origin).
    pub(super) rect: (i32, i32, i32, i32),
    /// The picture's first row is its top.
    pub(super) top_first: bool,
}

/// The presenter's side: whether pictures are enhanced, and the enhancer,
/// made when the first picture asks for it.
#[derive(Debug)]
pub(super) struct Enhance {
    /// The window shows a friend's game: its pictures come from a video.
    viewer: bool,
    on: bool,
    enhancer: Enhancing,
}

#[derive(Debug)]
enum Enhancing {
    NotYet,
    Ready(Box<Enhancer>),
    /// This graphics card cannot, or not quickly enough.
    No,
}

impl Default for Enhance {
    fn default() -> Self {
        Self {
            viewer: false,
            on: true,
            enhancer: Enhancing::NotYet,
        }
    }
}

impl Enhance {
    pub(super) fn set_viewer(&mut self) {
        self.viewer = true;
    }

    /// Whether pictures are, or could be, enhanced.
    pub(super) fn available(&self) -> bool {
        self.viewer && !matches!(self.enhancer, Enhancing::No)
    }

    /// Turns it on or off; off, it holds nothing of the graphics card's.
    pub(super) fn set(&mut self, gl: &glow::Context, on: bool) {
        if self.on && !on {
            self.stop(gl, Enhancing::NotYet);
        }
        self.on = on;
    }

    /// Whether a picture of `src` pixels shown at `rect` would be enhanced:
    /// one that `filter` leaves smooth, on a rectangle bigger than it.
    fn wants(&self, filter: Filter, src: (i32, i32), rect: (i32, i32, i32, i32)) -> bool {
        self.viewer
            && self.on
            && !matches!(self.enhancer, Enhancing::No)
            && matches!(filter, Filter::Original | Filter::Smooth)
            && crate::video::smooth(src.0, src.1)
            && rect.2 > src.0
            && rect.3 > src.1
    }

    /// Draws the picture enhanced into the framebuffer bound for drawing;
    /// `false` when it was not, and has to be shown as usual.
    pub(super) fn show(&mut self, gl: &glow::Context, filter: Filter, job: &Job) -> bool {
        if !self.wants(filter, job.src, job.rect) {
            return false;
        }
        if matches!(self.enhancer, Enhancing::NotYet) {
            self.enhancer = match Enhancer::new(gl) {
                Ok(enhancer) => Enhancing::Ready(Box::new(enhancer)),
                Err(error) => {
                    tracing::info!("shared pictures are not enhanced: {error:#}");
                    Enhancing::No
                }
            };
        }
        let Enhancing::Ready(enhancer) = &mut self.enhancer else {
            return false;
        };
        let drawn = enhancer.draw(gl, job);
        if let Err(error) = &drawn {
            tracing::info!("shared pictures are no longer enhanced: {error:#}");
            crate::debug::fact("enhanced", "failed");
        }
        if drawn.is_err() || !enhancer.works() {
            self.stop(gl, Enhancing::No);
        }
        drawn.is_ok()
    }

    fn stop(&mut self, gl: &glow::Context, then: Enhancing) {
        if let Enhancing::Ready(enhancer) = &mut self.enhancer {
            enhancer.close(gl);
        }
        self.enhancer = then;
    }
}

/// How much is done to a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    /// Cleaned, doubled by the network, scaled.
    Full,
    /// Cleaned and scaled along its edges.
    Clean,
    /// Cleaned, and scaled as it would have been.
    Plain,
    Off,
}

/// The passes' programs and textures.
struct Enhancer {
    clean: CleanPrograms,
    model: Model,
    vertex_array: glow::VertexArray,
    targets: Option<Targets>,
    timer: Timer,
    governor: Governor,
    /// Pictures looked at for OpenGL errors, without and with the network.
    checked: [u32; 2],
}

struct CleanPrograms {
    fine: glow::Program,
    fine_src: Option<glow::UniformLocation>,
    cells: glow::Program,
    spread: glow::Program,
    spread_step: Option<glow::UniformLocation>,
    flat: glow::Program,
    show: glow::Program,
    show_origin: Option<glow::UniformLocation>,
    show_out: Option<glow::UniformLocation>,
    show_flip: Option<glow::UniformLocation>,
    show_way: Option<glow::UniformLocation>,
}

/// The network's programs. Building them takes a driver long enough to be
/// seen, so it is done one at a time, behind the pictures, where the driver
/// can (`GL_KHR_parallel_shader_compile` and its ARB twin), and one per picture where it cannot.
struct Model {
    passes: Vec<ModelPass>,
    waiting: VecDeque<Section>,
    /// The first of `waiting`, being built, and whether in half precision.
    building: Option<(Building, bool)>,
    /// The driver tells when a program is ready.
    tells: bool,
}

/// One pass of the network, from the texts of its file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Section {
    /// The textures it reads: their names, and their indices in
    /// [`Targets::features`] (`None` is the cleaned picture).
    names: Vec<String>,
    reads: Vec<Option<usize>>,
    /// The texture it writes; `None` is the result.
    writes: Option<usize>,
    /// Pixels a work group writes, and invocations in it.
    block: (u32, u32),
    group: (u32, u32),
    /// The written texture is twice the picture's size.
    double: bool,
    code: String,
}

struct ModelPass {
    program: glow::Program,
    /// Indices in [`Targets::features`]; `None` is the cleaned picture.
    reads: Vec<Option<usize>>,
    /// `None` is the result.
    writes: Option<usize>,
    block: (u32, u32),
    double: bool,
}

struct Targets {
    src: (i32, i32),
    fine: glow::Texture,
    clean: glow::Texture,
    cells: [glow::Texture; 2],
    /// The network's own textures, made when it is first used.
    features: Vec<glow::Texture>,
    double: Option<glow::Texture>,
}

impl std::fmt::Debug for Enhancer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Enhancer")
            .field("level", &self.governor.level)
            .finish_non_exhaustive()
    }
}

impl Enhancer {
    /// Builds the passes in the current context; fails when the graphics card
    /// has no OpenGL 4.3 or does not take them.
    fn new(gl: &glow::Context) -> Result<Self> {
        let version = gl.version();
        if version.is_embedded || (version.major, version.minor) < (4, 3) {
            bail!(
                "OpenGL {}.{} has no compute shaders",
                version.major,
                version.minor
            );
        }
        let mut made = Vec::new();
        let built = CleanPrograms::new(gl, &mut made).and_then(|clean| {
            let waiting = sections(&text("model", MODEL))?;
            // SAFETY: the context is current; the names are created here.
            let vertex_array = unsafe { gl.create_vertex_array() }.map_err(|e| anyhow!("{e}"))?;
            Ok(Self {
                clean,
                model: Model {
                    passes: Vec::new(),
                    waiting,
                    building: None,
                    tells: ["GL_KHR_parallel_shader_compile", "GL_ARB_parallel_shader_compile"]
                        .iter()
                        .any(|name| gl.supported_extensions().contains(*name)),
                },
                vertex_array,
                targets: None,
                timer: Timer::default(),
                governor: Governor::default(),
                checked: [0; 2],
            })
        });
        if built.is_err() {
            for program in made {
                // SAFETY: made above and used by nothing.
                unsafe { gl.delete_program(program) };
            }
        }
        built
    }

    /// Whether anything is still done to pictures (see [`Governor`]).
    fn works(&self) -> bool {
        self.governor.level != Level::Off
    }

    /// Draws the picture enhanced into the framebuffer bound for drawing.
    /// After an error nothing was drawn and the enhancer is of no more use.
    fn draw(&mut self, gl: &glow::Context, job: &Job) -> Result<()> {
        let state = State::capture(gl);
        let drawn = self.draw_passes(gl, job);
        state.restore(gl);
        drawn
    }

    fn draw_passes(&mut self, gl: &glow::Context, job: &Job) -> Result<()> {
        for ms in self.timer.finished(gl) {
            if let Some(ms) = self.governor.add(ms) {
                let level = self.governor.level;
                tracing::info!(?level, ms, "how much a shared picture is enhanced");
                crate::debug::fact("enhanced", format!("{level:?}, {ms:.1} ms"));
                // The network's textures are large: they go with it.
                if let Some(targets) = self.targets.take() {
                    targets.delete(gl);
                }
            }
        }
        // A card that cannot be timed cannot be held to the budget.
        ensure!(!self.governor.deaf(), "the graphics card gives no times");
        let enlarged = ratio(job.rect.2, job.src.0).min(ratio(job.rect.3, job.src.1));
        let wants_model = self.governor.level == Level::Full && enlarged >= MODEL_FROM;
        if wants_model && let Err(error) = self.model.build(gl) {
            tracing::info!("pictures are cleaned but not redrawn: {error:#}");
            self.governor.set(Level::Clean);
        }
        let with_model = wants_model && self.model.ready() && self.governor.level == Level::Full;
        let slot = usize::from(with_model);
        let looking = self.checked[slot] < CHECKED;
        if looking {
            // What the core left is not ours to judge.
            errors(gl);
        }
        let targets = self.targets(gl, job.src, with_model)?;
        let wants_time = self.governor.wants_time(with_model || !wants_model);
        let timed = wants_time && self.timer.begin(gl);
        if wants_time && !timed {
            self.governor.missed();
        }
        // SAFETY: the context is current; every name is this module's own or
        // the picture's texture, and the state is put back by the caller.
        unsafe {
            for unit in 0..UNITS {
                gl.bind_sampler(unit, None);
            }
            self.clean_up(gl, job, &targets);
            if with_model {
                self.model.run(gl, &targets);
            }
            self.show(gl, job, &targets, with_model);
        }
        if timed {
            self.timer.end(gl);
        }
        self.targets = Some(targets);
        if looking {
            self.checked[slot] += 1;
            let error = errors(gl);
            ensure!(error == glow::NO_ERROR, "OpenGL reported error {error:#x}");
        }
        Ok(())
    }

    /// The textures for a picture of `src` pixels.
    fn targets(&mut self, gl: &glow::Context, src: (i32, i32), with_model: bool) -> Result<Targets> {
        let mut targets = match self.targets.take() {
            Some(targets) if targets.src == src => targets,
            old => {
                if let Some(old) = old {
                    old.delete(gl);
                }
                Targets::new(gl, src)?
            }
        };
        if with_model && targets.double.is_none() {
            let made = targets.add_model(gl, &self.model.features());
            if let Err(error) = made {
                targets.delete(gl);
                return Err(error);
            }
        }
        Ok(targets)
    }

    /// Takes blocks, bands and ringing out of the picture, into `clean`.
    unsafe fn clean_up(&self, gl: &glow::Context, job: &Job, targets: &Targets) {
        let programs = &self.clean;
        let (width, height) = job.src;
        let cells = cells_of(job.src);
        // SAFETY: as for the caller.
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(job.texture));
            for parameter in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, glow::LINEAR.cast_signed());
            }
            gl.use_program(Some(programs.fine));
            gl.uniform_2_i32(programs.fine_src.as_ref(), width, height);
            run(gl, &[job.texture], (targets.fine, FORMAT), job.src, (16, 16));

            gl.use_program(Some(programs.cells));
            let [mut from, mut to] = targets.cells;
            run(gl, &[targets.fine], (from, FORMAT), cells, (8, 8));

            gl.use_program(Some(programs.spread));
            for step in SPREADS {
                gl.uniform_1_i32(programs.spread_step.as_ref(), step);
                run(gl, &[from], (to, FORMAT), cells, (8, 8));
                std::mem::swap(&mut from, &mut to);
            }

            gl.use_program(Some(programs.flat));
            run(
                gl,
                &[targets.fine, from],
                (targets.clean, FORMAT),
                job.src,
                (8, 8),
            );
        }
    }

    unsafe fn show(&self, gl: &glow::Context, job: &Job, targets: &Targets, with_model: bool) {
        let programs = &self.clean;
        let (left, bottom, width, height) = job.rect;
        #[allow(clippy::cast_precision_loss)] // window sizes are far below 2^24
        let float = |v: i32| v as f32;
        // SAFETY: as for the caller.
        unsafe {
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::BLEND);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::STENCIL_TEST);
            gl.disable(glow::SCISSOR_TEST);
            gl.color_mask(true, true, true, true);
            gl.use_program(Some(programs.show));
            gl.bind_vertex_array(Some(self.vertex_array));
            bind(gl, 0, targets.clean);
            bind(
                gl,
                1,
                targets.double.filter(|_| with_model).unwrap_or(targets.clean),
            );
            gl.uniform_2_f32(programs.show_origin.as_ref(), float(left), float(bottom));
            gl.uniform_2_f32(programs.show_out.as_ref(), float(width), float(height));
            gl.uniform_1_f32(programs.show_flip.as_ref(), if job.top_first { 1.0 } else { 0.0 });
            let way = match self.governor.level {
                _ if with_model => 2,
                Level::Full | Level::Clean => 1,
                Level::Plain | Level::Off => 0,
            };
            gl.uniform_1_i32(programs.show_way.as_ref(), way);
            gl.viewport(left, bottom, width, height);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }
    }

    /// Frees everything (the context must be current).
    fn close(&mut self, gl: &glow::Context) {
        if let Some(targets) = self.targets.take() {
            targets.delete(gl);
        }
        self.timer.close(gl);
        let clean = &self.clean;
        let building = self.model.building.take().map(|(building, _)| building.program);
        let own = [clean.fine, clean.cells, clean.spread, clean.flat, clean.show];
        // SAFETY: the context is current; the names are this module's own.
        unsafe {
            for program in own
                .into_iter()
                .chain(self.model.passes.drain(..).map(|p| p.program))
                .chain(building)
            {
                gl.delete_program(program);
            }
            gl.delete_vertex_array(self.vertex_array);
        }
        self.governor.set(Level::Off);
    }
}

impl CleanPrograms {
    fn new(gl: &glow::Context, made: &mut Vec<glow::Program>) -> Result<Self> {
        let mut build = |name: &str, code: &str, kind: u32| -> Result<glow::Program> {
            let source = |half| format!("{}{}\n{}", header(half), text("common", COMMON), text(name, code));
            let shaders = |half| {
                let vertex = (glow::VERTEX_SHADER, VERTEX.to_owned());
                let own = (kind, source(half));
                if kind == glow::COMPUTE_SHADER {
                    vec![own]
                } else {
                    vec![vertex, own]
                }
            };
            let program = link(gl, &shaders(true))
                .or_else(|_| link(gl, &shaders(false)))
                .with_context(|| format!("the pass {name:?}"))?;
            made.push(program);
            Ok(program)
        };
        let fine = build("fine", FINE, glow::COMPUTE_SHADER)?;
        let cells = build("cells", CELLS, glow::COMPUTE_SHADER)?;
        let spread = build("spread", SPREAD, glow::COMPUTE_SHADER)?;
        let flat = build("flat", FLAT, glow::COMPUTE_SHADER)?;
        let show = build("show", SHOW, glow::FRAGMENT_SHADER)?;
        // SAFETY: the context is current; the programs were linked above.
        let at = |program, name: &str| unsafe { gl.get_uniform_location(program, name) };
        Ok(Self {
            fine_src: at(fine, "u_src"),
            spread_step: at(spread, "u_step"),
            show_origin: at(show, "u_origin"),
            show_out: at(show, "u_out"),
            show_flip: at(show, "u_flip"),
            show_way: at(show, "u_way"),
            fine,
            cells,
            spread,
            flat,
            show,
        })
    }
}

/// A pass's source; tests can try others from a folder without a build.
#[cfg(not(test))]
fn text(_name: &str, code: &str) -> String {
    code.to_owned()
}

#[cfg(test)]
fn text(name: &str, code: &str) -> String {
    std::env::var_os("OVERLAN_PLAY_TEST_SHADERS")
        .and_then(|dir| std::fs::read_to_string(std::path::Path::new(&dir).join(format!("{name}.glsl"))).ok())
        .unwrap_or_else(|| code.to_owned())
}

impl Model {
    /// Whether each of the textures between the passes ([`Targets::features`])
    /// has twice the picture's size: every pass but the last writes the next.
    fn features(&self) -> Vec<bool> {
        self.passes
            .iter()
            .filter(|pass| pass.writes.is_some())
            .map(|pass| pass.double)
            .collect()
    }

    fn ready(&self) -> bool {
        self.waiting.is_empty()
    }

    /// Goes on building the passes still waiting, if any.
    fn build(&mut self, gl: &glow::Context) -> Result<()> {
        let Some(section) = self.waiting.front() else {
            return Ok(());
        };
        let (building, half) = match self.building.take() {
            Some(building) => building,
            None => (start(gl, &[(glow::COMPUTE_SHADER, section.source(true))])?, true),
        };
        // SAFETY: the context is current and the program this module's own.
        if self.tells
            && !unsafe { gl.get_program_parameter_i32(building.program, glow::COMPLETION_STATUS) != 0 }
        {
            self.building = Some((building, half));
            return Ok(());
        }
        let program = match building.finish(gl) {
            Ok(program) => program,
            Err(_) if half => {
                let again = start(gl, &[(glow::COMPUTE_SHADER, section.source(false))])?;
                self.building = Some((again, false));
                return Ok(());
            }
            Err(error) => return Err(error.context("the network")),
        };
        let Some(section) = self.waiting.pop_front() else {
            return Ok(());
        };
        self.passes.push(ModelPass {
            program,
            reads: section.reads,
            writes: section.writes,
            block: section.block,
            double: section.double,
        });
        Ok(())
    }

    /// Runs the network on the cleaned picture, into `double`.
    unsafe fn run(&self, gl: &glow::Context, targets: &Targets) {
        let Some(result) = targets.double else { return };
        let (width, height) = targets.src;
        for pass in &self.passes {
            let from: Vec<_> = pass
                .reads
                .iter()
                .map(|read| read.and_then(|index| targets.features.get(index).copied()))
                .map(|texture| texture.unwrap_or(targets.clean))
                .collect();
            let to = pass
                .writes
                .and_then(|index| targets.features.get(index).copied())
                .map_or((result, RESULT_FORMAT), |texture| (texture, FORMAT));
            let size = if pass.double {
                (width * 2, height * 2)
            } else {
                (width, height)
            };
            // SAFETY: as for the caller.
            unsafe {
                gl.use_program(Some(pass.program));
                run(gl, &from, to, size, pass.block);
            }
        }
    }
}

impl Section {
    /// The whole shader: what mpv would put around the pass's code.
    fn source(&self, half: bool) -> String {
        use std::fmt::Write as _;
        let mut s = header(half);
        let (x, y) = self.group;
        let _ = write!(
            s,
            "layout(local_size_x = {x}, local_size_y = {y}) in;\n\
             layout(binding = 0) writeonly uniform image2D out_image;\n\
             vec4 read(sampler2D from, ivec2 p) {{\n\
                 // The network was trained with black around the picture.\n\
                 bool inside = all(greaterThanEqual(p, ivec2(0))) && all(lessThan(p, textureSize(from, 0)));\n\
                 return inside ? texelFetch(from, p, 0) : vec4(0.0);\n\
             }}\n\
             #define texelFetch(from, p, level) read(from, p)\n"
        );
        for (unit, name) in self.names.iter().enumerate() {
            let _ = write!(
                s,
                "layout(binding = {unit}) uniform sampler2D {name}_raw;\n\
                 #define {name}_mul 1.0\n\
                 #define {name}_size vec2(textureSize({name}_raw, 0))\n\
                 #define {name}_pt (1.0 / {name}_size)\n\
                 #define {name}_pos ((vec2(gl_GlobalInvocationID.xy) + 0.5) / vec2(imageSize(out_image)))\n\
                 #define {name}_tex(p) texture({name}_raw, p)\n"
            );
        }
        for line in self.code.lines() {
            if line.starts_with("#extension") {
                continue;
            }
            s.push_str(if line.starts_with("#ifdef") {
                "#ifdef HALF_FLOATS"
            } else {
                line
            });
            s.push('\n');
        }
        s.push_str("void main() { hook(); }\n");
        s
    }
}

/// A shader's first lines. Half precision is up to twice as fast; a driver
/// that says it has it and then refuses the shader gets the full one.
fn header(half: bool) -> String {
    const HALF: &str = "GL_EXT_shader_explicit_arithmetic_types_float16";
    const HALF_AMD: &str = "GL_AMD_gpu_shader_half_float";
    let mut s = String::from("#version 430\n");
    if half {
        for name in [HALF, HALF_AMD] {
            s.push_str("#extension ");
            s.push_str(name);
            s.push_str(" : enable\n");
        }
        s.push_str("#if defined(");
        s.push_str(HALF);
        s.push_str(") || defined(");
        s.push_str(HALF_AMD);
        s.push_str(")\n#define HALF_FLOATS\n#endif\n");
    }
    s
}

/// Reads the passes out of an mpv shader file.
fn sections(file: &str) -> Result<VecDeque<Section>> {
    let mut written: Vec<String> = Vec::new();
    let mut list = VecDeque::new();
    // What comes before the first pass is the licence.
    for part in file.split("//!DESC ").skip(1) {
        let mut section = Section {
            names: Vec::new(),
            reads: Vec::new(),
            writes: None,
            block: (0, 0),
            group: (0, 0),
            double: false,
            code: String::new(),
        };
        for line in part.lines().skip(1) {
            let Some(order) = line.strip_prefix("//!") else {
                section.code.push_str(line);
                section.code.push('\n');
                continue;
            };
            let mut words = order.split_whitespace();
            match (words.next(), words.next()) {
                (Some("BIND"), Some(name)) => {
                    section.names.push(name.to_owned());
                    section.reads.push(written.iter().position(|n| n == name));
                }
                (Some("SAVE"), Some(name)) => {
                    section.writes = Some(written.len());
                    written.push(name.to_owned());
                }
                (Some("WIDTH"), _) => section.double = order.contains(" 2.0 "),
                (Some("COMPUTE"), Some(first)) => {
                    let numbers: Vec<u32> = std::iter::once(first)
                        .chain(words)
                        .filter_map(|word| word.parse().ok())
                        .collect();
                    let [bw, bh, gw, gh] = numbers[..] else {
                        bail!("the network's file has a pass without a size");
                    };
                    section.block = (bw, bh);
                    section.group = (gw, gh);
                }
                _ => {}
            }
        }
        if section.names.is_empty() {
            bail!("the network's file has a pass that reads nothing");
        }
        list.push_back(section);
    }
    if list.is_empty() {
        bail!("the network's file has no passes");
    }
    Ok(list)
}

impl Targets {
    fn new(gl: &glow::Context, src: (i32, i32)) -> Result<Self> {
        let mut made = Vec::new();
        let cells = cells_of(src);
        for size in [src, src, cells, cells] {
            match texture(gl, size, FORMAT) {
                Ok(name) => made.push(name),
                Err(error) => {
                    delete_textures(gl, &made);
                    return Err(error);
                }
            }
        }
        let [fine, clean, first, second] = made[..] else {
            bail!("no textures");
        };
        Ok(Self {
            src,
            fine,
            clean,
            cells: [first, second],
            features: Vec::new(),
            double: None,
        })
    }

    fn add_model(&mut self, gl: &glow::Context, doubles: &[bool]) -> Result<()> {
        let twice = (self.src.0 * 2, self.src.1 * 2);
        for double in doubles {
            let size = if *double { twice } else { self.src };
            self.features.push(texture(gl, size, FORMAT)?);
        }
        self.double = Some(texture(gl, twice, RESULT_FORMAT)?);
        Ok(())
    }

    fn delete(self, gl: &glow::Context) {
        delete_textures(gl, &[self.fine, self.clean]);
        delete_textures(gl, &self.cells);
        delete_textures(gl, &self.features);
        if let Some(double) = self.double {
            delete_textures(gl, &[double]);
        }
    }
}

fn delete_textures(gl: &glow::Context, names: &[glow::Texture]) {
    for name in names {
        // SAFETY: the context is current; the names are this module's own.
        unsafe { gl.delete_texture(*name) };
    }
}

/// Times pictures on the graphics card without waiting for it.
#[derive(Default)]
struct Timer {
    running: VecDeque<glow::Query>,
    spare: Vec<glow::Query>,
}

impl Timer {
    /// Pictures the card may be behind.
    const MOST: usize = 4;

    /// Starts timing, when a query is free.
    fn begin(&mut self, gl: &glow::Context) -> bool {
        if self.running.len() >= Self::MOST {
            return false;
        }
        // SAFETY: the context is current; the query is this module's own and
        // not in use.
        unsafe {
            let Some(query) = self.spare.pop().or_else(|| gl.create_query().ok()) else {
                return false;
            };
            gl.begin_query(glow::TIME_ELAPSED, query);
            self.running.push_back(query);
        }
        true
    }

    fn end(&self, gl: &glow::Context) {
        let _ = self;
        // SAFETY: the context is current; a query was begun.
        unsafe { gl.end_query(glow::TIME_ELAPSED) };
    }

    /// The times, in milliseconds, that came in since the last call.
    fn finished(&mut self, gl: &glow::Context) -> Vec<f32> {
        let mut times = Vec::new();
        while let Some(query) = self.running.front().copied() {
            // SAFETY: the context is current; the query has ended.
            unsafe {
                if gl.get_query_parameter_u32(query, glow::QUERY_RESULT_AVAILABLE) == 0 {
                    break;
                }
                let ns = gl.get_query_parameter_u32(query, glow::QUERY_RESULT);
                #[allow(clippy::cast_possible_truncation)] // a time to read
                times.push((f64::from(ns) / 1e6) as f32);
            }
            self.running.pop_front();
            self.spare.push(query);
        }
        times
    }

    fn close(&mut self, gl: &glow::Context) {
        for query in self.running.drain(..).chain(self.spare.drain(..)) {
            // SAFETY: the context is current; the names are this module's own.
            unsafe { gl.delete_query(query) };
        }
    }
}

/// Decides how much the graphics card can do. It starts without the network,
/// brings it in once on a card quick enough, and from then on only goes down:
/// going back up would show the difference again and again.
#[derive(Debug)]
struct Governor {
    level: Level,
    /// Results still to ignore: the first pictures wait for the driver and
    /// for a card that was asleep.
    skip: u32,
    times: Vec<f32>,
    /// The first measurement of this level is done.
    settled: bool,
    /// Whether the network was given its chance.
    tried: bool,
    /// Pictures shown at this level since the last one timed.
    untimed: u32,
    /// Times in a row a picture was meant to be timed and no reading came.
    deaf: u32,
}

impl Default for Governor {
    fn default() -> Self {
        Self {
            level: Level::Clean,
            skip: Self::SKIP,
            times: Vec::new(),
            settled: false,
            tried: false,
            untimed: 0,
            deaf: 0,
        }
    }
}

impl Governor {
    /// The card's milliseconds a picture may take. They are added to the
    /// picture's way to the window (it is shown when the card is done with it),
    /// and a weak card, shared with the video decoder, must not get later
    /// pictures for a nicer one.
    const BUDGET: f32 = 2.5;
    /// The network takes some eight to twelve times what the rest does
    /// (measured on two very different cards); with less than this for the
    /// rest it is worth a try.
    const QUICK: f32 = 0.7;
    /// This much over the budget, a few pictures are enough to know.
    const FAR_OVER: f32 = 3.0;
    const FEW: usize = 5;
    const SKIP: u32 = 8;
    /// A card that gives no reading this many times in a row cannot be held to
    /// the budget: nothing is done to its pictures.
    const DEAF: u32 = 30;
    /// Results a decision is made from.
    const MANY: usize = 30;
    /// Once settled, one picture in this many is timed.
    const EVERY: u32 = 30;

    /// Whether to time the next picture; one that is not `typical` for the
    /// level tells nothing.
    fn wants_time(&mut self, typical: bool) -> bool {
        self.untimed += 1;
        if !typical || (self.settled && self.untimed < Self::EVERY) {
            return false;
        }
        self.untimed = 0;
        true
    }

    /// A picture that was meant to be timed was not (no query was free).
    fn missed(&mut self) {
        self.deaf += 1;
    }

    /// The card gave no readings, so there is nothing to hold it to.
    fn deaf(&self) -> bool {
        self.deaf >= Self::DEAF
    }

    /// Takes a picture's time; the milliseconds that made it change level.
    fn add(&mut self, ms: f32) -> Option<f32> {
        // Nothing takes no time: a driver that says so has no timer.
        if ms.is_nan() || ms <= 0.0 {
            self.missed();
            return None;
        }
        self.deaf = 0;
        if self.skip > 0 {
            self.skip -= 1;
            return None;
        }
        self.times.push(ms);
        let mut sorted = self.times.clone();
        sorted.sort_by(f32::total_cmp);
        let middle = sorted[sorted.len() / 2];
        let far_over = sorted.len() >= Self::FEW && middle > Self::BUDGET * Self::FAR_OVER;
        if sorted.len() < Self::MANY && !far_over {
            return None;
        }
        self.times.clear();
        self.settled = true;
        // A card with little to do runs slowly: its better times say more.
        let quick = sorted[sorted.len() / 4] <= Self::QUICK;
        let level = if self.level == Level::Clean && quick && !self.tried && middle <= Self::BUDGET {
            Level::Full
        } else if middle > Self::BUDGET {
            match self.level {
                Level::Full => Level::Clean,
                Level::Clean => Level::Plain,
                Level::Plain | Level::Off => Level::Off,
            }
        } else {
            self.tried = true;
            return None;
        };
        self.set(level);
        Some(middle)
    }

    fn set(&mut self, level: Level) {
        *self = Self {
            level,
            tried: true,
            ..Self::default()
        };
    }
}

/// The OpenGL state a draw changes, as it was.
struct State {
    draw: shader::Saved,
    active: i32,
    units: Vec<(i32, i32)>,
    image: Image,
    viewport: [i32; 4],
    scissor_test: bool,
}

/// What image unit 0 holds.
struct Image {
    name: i32,
    level: i32,
    layered: bool,
    layer: i32,
    access: i32,
    format: i32,
}

impl State {
    fn capture(gl: &glow::Context) -> Self {
        let mut viewport = [0; 4];
        // SAFETY: the context is current and has OpenGL 4.3.
        unsafe {
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            let active = gl.get_parameter_i32(glow::ACTIVE_TEXTURE);
            let draw = shader::Saved::capture(gl);
            let units = (0..UNITS)
                .map(|unit| {
                    gl.active_texture(glow::TEXTURE0 + unit);
                    (
                        gl.get_parameter_i32(glow::TEXTURE_BINDING_2D),
                        gl.get_parameter_i32(glow::SAMPLER_BINDING),
                    )
                })
                .collect();
            gl.active_texture(active.cast_unsigned());
            let image = |parameter| gl.get_parameter_indexed_i32(parameter, 0);
            Self {
                draw,
                active,
                units,
                image: Image {
                    name: image(glow::IMAGE_BINDING_NAME),
                    level: image(glow::IMAGE_BINDING_LEVEL),
                    layered: image(glow::IMAGE_BINDING_LAYERED) != 0,
                    layer: image(glow::IMAGE_BINDING_LAYER),
                    access: image(glow::IMAGE_BINDING_ACCESS),
                    format: image(glow::IMAGE_BINDING_FORMAT),
                },
                viewport,
                scissor_test: gl.is_enabled(glow::SCISSOR_TEST),
            }
        }
    }

    fn restore(&self, gl: &glow::Context) {
        let name = |raw: i32| u32::try_from(raw).ok().and_then(std::num::NonZeroU32::new);
        let [left, bottom, width, height] = self.viewport;
        let image = &self.image;
        // SAFETY: the context is current; the names were bound before.
        unsafe {
            for ((texture, sampler), unit) in self.units.iter().zip(0u32..) {
                gl.active_texture(glow::TEXTURE0 + unit);
                gl.bind_texture(glow::TEXTURE_2D, name(*texture).map(glow::NativeTexture));
                gl.bind_sampler(unit, name(*sampler).map(glow::NativeSampler));
            }
            gl.active_texture(self.active.cast_unsigned());
            gl.bind_image_texture(
                0,
                name(image.name).map(glow::NativeTexture),
                image.level,
                image.layered,
                image.layer,
                image.access.cast_unsigned(),
                image.format.cast_unsigned(),
            );
            gl.viewport(left, bottom, width, height);
            if self.scissor_test {
                gl.enable(glow::SCISSOR_TEST);
            } else {
                gl.disable(glow::SCISSOR_TEST);
            }
        }
        self.draw.restore(gl);
    }
}

/// Compiles and links a program.
fn link(gl: &glow::Context, shaders: &[(u32, String)]) -> Result<glow::Program> {
    start(gl, shaders)?.finish(gl)
}

/// A program the driver was asked for.
struct Building {
    program: glow::Program,
    shaders: Vec<glow::Shader>,
}

/// Asks the driver for a program, without waiting for it.
fn start(gl: &glow::Context, sources: &[(u32, String)]) -> Result<Building> {
    // SAFETY: the context is current; every name is created here and the
    // sources are plain text. A shader deleted while attached lives as long
    // as its program.
    unsafe {
        let program = gl.create_program().map_err(|e| anyhow!("{e}"))?;
        let mut shaders = Vec::new();
        for (kind, source) in sources {
            match gl.create_shader(*kind) {
                Ok(shader) => {
                    gl.shader_source(shader, source);
                    gl.compile_shader(shader);
                    gl.attach_shader(program, shader);
                    gl.delete_shader(shader);
                    shaders.push(shader);
                }
                Err(error) => {
                    gl.delete_program(program);
                    bail!("{error}");
                }
            }
        }
        gl.link_program(program);
        Ok(Building { program, shaders })
    }
}

impl Building {
    /// Waits for the program; a refused one is deleted.
    fn finish(self, gl: &glow::Context) -> Result<glow::Program> {
        let program = self.program;
        // SAFETY: the context is current and the names were made by `start`.
        unsafe {
            if gl.get_program_link_status(program) {
                return Ok(program);
            }
            let mut log = gl.get_program_info_log(program);
            for shader in self.shaders {
                log.push_str(&gl.get_shader_info_log(shader));
            }
            gl.delete_program(program);
            bail!("the graphics card refuses the shader: {log}");
        }
    }
}

/// A texture of `size` pixels, one level.
fn texture(gl: &glow::Context, size: (i32, i32), format: u32) -> Result<glow::Texture> {
    // SAFETY: the context is current; the name is created here.
    unsafe {
        let most = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE);
        if size.0 < 1 || size.1 < 1 || size.0 > most || size.1 > most {
            bail!("no texture of {}x{}", size.0, size.1);
        }
        let texture = gl.create_texture().map_err(|e| anyhow!("{e}"))?;
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_storage_2d(glow::TEXTURE_2D, 1, format, size.0, size.1);
        for parameter in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, glow::LINEAR.cast_signed());
        }
        for parameter in [glow::TEXTURE_WRAP_S, glow::TEXTURE_WRAP_T] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, glow::CLAMP_TO_EDGE.cast_signed());
        }
        Ok(texture)
    }
}

unsafe fn bind(gl: &glow::Context, unit: u32, texture: glow::Texture) {
    // SAFETY: the context is current and the name alive, says the caller.
    unsafe {
        gl.active_texture(glow::TEXTURE0 + unit);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
    }
}

/// Runs the compute program in use over `size` pixels of `to`, each work
/// group writing `block` of them.
unsafe fn run(
    gl: &glow::Context,
    from: &[glow::Texture],
    (to, format): (glow::Texture, u32),
    size: (i32, i32),
    block: (u32, u32),
) {
    let groups = |pixels: i32, block: u32| u32::try_from(pixels).unwrap_or(0).div_ceil(block.max(1));
    // SAFETY: the context is current and the names alive, says the caller;
    // writes past the texture's edge do nothing.
    unsafe {
        for (texture, unit) in from.iter().zip(0..UNITS) {
            bind(gl, unit, *texture);
        }
        gl.bind_image_texture(0, Some(to), 0, false, 0, glow::WRITE_ONLY, format);
        gl.dispatch_compute(groups(size.0, block.0), groups(size.1, block.1), 1);
        gl.memory_barrier(glow::TEXTURE_FETCH_BARRIER_BIT | glow::SHADER_IMAGE_ACCESS_BARRIER_BIT);
    }
}

/// Takes the OpenGL errors out of the context; the last one. A lost context
/// answers with one for ever, hence the limit.
fn errors(gl: &glow::Context) -> u32 {
    let mut last = glow::NO_ERROR;
    for _ in 0..16 {
        // SAFETY: the context is current.
        let error = unsafe { gl.get_error() };
        if error == glow::NO_ERROR {
            break;
        }
        last = error;
    }
    last
}

fn cells_of(src: (i32, i32)) -> (i32, i32) {
    let cells = |pixels: i32| (pixels.max(1) + 3) / 4;
    (cells(src.0), cells(src.1))
}

fn ratio(to: i32, from: i32) -> f32 {
    #[allow(clippy::cast_precision_loss)] // picture sizes are far below 2^24
    let ratio = to as f32 / from.max(1) as f32;
    ratio
}

#[cfg(all(test, windows))]
mod tests;

#[cfg(test)]
mod rules {
    use super::*;

    /// Feeds times until the level changes, or `most` were taken.
    fn feed(governor: &mut Governor, ms: f32, most: usize) -> usize {
        let level = governor.level;
        (0..most)
            .position(|_| {
                governor.add(ms);
                governor.level != level
            })
            .map_or(most, |index| index + 1)
    }

    #[test]
    fn a_quick_card_gets_the_network_and_a_slow_one_less_and_less() {
        let mut quick = Governor::default();
        feed(&mut quick, 0.3, 1000);
        assert_eq!(quick.level, Level::Full);
        assert_eq!(feed(&mut quick, 2.0, 1000), 1000, "it stays");

        let mut slow = Governor::default();
        assert_eq!(feed(&mut slow, 2.0, 1000), 1000, "within the budget");
        assert_eq!(slow.level, Level::Clean);
        feed(&mut slow, 6.0, 1000);
        assert_eq!(slow.level, Level::Plain);
        feed(&mut slow, 6.0, 1000);
        assert_eq!(slow.level, Level::Off);
    }

    #[test]
    fn the_network_is_tried_once() {
        let mut governor = Governor::default();
        feed(&mut governor, 0.6, 1000);
        assert_eq!(governor.level, Level::Full);
        assert!(feed(&mut governor, 40.0, 1000) < 20, "far over is seen at once");
        assert_eq!(governor.level, Level::Clean);
        assert_eq!(feed(&mut governor, 0.6, 1000), 1000, "never back up");
    }

    #[test]
    fn single_slow_pictures_change_nothing() {
        let mut governor = Governor::default();
        for index in 0..1000 {
            governor.add(if index % 4 == 0 { 30.0 } else { 1.5 });
        }
        assert_eq!(governor.level, Level::Clean);
    }

    #[test]
    fn a_card_that_cannot_be_timed_is_given_up() {
        let mut governor = Governor::default();
        for _ in 0..Governor::DEAF - 1 {
            governor.missed();
        }
        assert!(!governor.deaf());
        governor.add(1.0);
        assert!(!governor.deaf(), "a reading is heard");
        for _ in 0..Governor::DEAF {
            governor.add(0.0);
        }
        assert!(governor.deaf(), "readings of nothing are none");
        governor.set(Level::Plain);
        assert!(!governor.deaf(), "a new level starts again");
    }

    #[test]
    fn the_network_needs_a_card_within_the_budget_too() {
        let mut governor = Governor::default();
        for _ in 0..Governor::SKIP {
            governor.add(1.0);
        }
        // Two quick pictures among slow ones: the rest takes too long.
        for ms in [0.5, 0.5, 30.0, 30.0, 30.0] {
            governor.add(ms);
        }
        assert_eq!(governor.level, Level::Plain, "a step down, not up to the network");
    }

    #[test]
    fn the_networks_file_is_read_whole() -> Result<()> {
        let passes = sections(MODEL)?;
        assert_eq!(passes.len(), 8);
        assert_eq!(passes[0].reads, [None], "the picture");
        assert_eq!(passes[6].reads, [Some(0), Some(5)]);
        assert_eq!(passes[7].writes, None, "the result");
        assert!(MODEL.starts_with("// MIT License"));
        Ok(())
    }

    #[test]
    fn only_smooth_enlarged_pictures_are_enhanced() {
        let mut enhance = Enhance::default();
        let hd = (1280, 720);
        let screen = (0, 0, 1920, 1080);
        assert!(!enhance.wants(Filter::Smooth, hd, screen), "one's own game");
        enhance.set_viewer();
        assert!(enhance.wants(Filter::Original, hd, screen));
        assert!(enhance.wants(Filter::Smooth, hd, screen));
        assert!(!enhance.wants(Filter::Crt, hd, screen));
        assert!(!enhance.wants(Filter::Lcd, hd, screen));
        assert!(
            !enhance.wants(Filter::Smooth, (320, 240), screen),
            "a console's pixels"
        );
        assert!(
            !enhance.wants(Filter::Smooth, hd, (0, 0, 1280, 720)),
            "not enlarged"
        );
        enhance.on = false;
        assert!(!enhance.wants(Filter::Smooth, hd, screen));
    }
}
