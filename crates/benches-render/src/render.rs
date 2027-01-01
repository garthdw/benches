use std::collections::HashMap;
use std::mem::size_of;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::{Duration, Instant};

use benches_core::grid::{CursorStyle, Underline};
use benches_core::images::ImageLayer;
use bytemuck::{Pod, Zeroable, cast_slice};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use rune::Waker;
use rune::color::srgb_decode;
use rune::compose::{CacheTrim, Compositor, DeviceKey, Frame};
use rune::render::EffectSite;
use rune::wgpu;

use benches_core::LogErr;
use benches_core::config::FontConfig;
use benches_core::grid::{Cell, Grid, Metrics, Scrollbar};
use benches_core::images::{Image, Placement};
use benches_core::session::Session;
use benches_font::constraint::{Constraint, is_graphics_element, is_symbol};
use benches_font::glyph::{Glyph, REGISTRATION_BLOCK};
use benches_font::sprite::{self, TiledUnderline};
use benches_font::{CellSignature, FnvMap, Font, FontStyle, GlyphKind, Ink, ShapedRun};

/// Also the width of the scrollbar's strip, which takes the right padding.
pub const PADDING_POINTS: f32 = 6.0;
const SCROLLBAR_POINTS: f32 = 3.0;
const WIDE_SCROLLBAR_POINTS: f32 = 5.0;
/// Where the coverage atlas texture starts; it doubles when full, up to `MAX_ATLAS_SIZE`.
const ATLAS_SIZE: u32 = 1024;
/// A flood of randomly styled text fills 4096 pixels square within a second, and each reset
/// then leaves thousands of glyphs to rasterize again. At one byte a pixel, 8192 is 64 MiB.
const MAX_ATLAS_SIZE: u32 = 8192;
/// The colour atlas holds only emoji and bitmap glyphs, which most sessions never draw. A
/// quarter of a megabyte costs little, and growing it is one texture copy.
const COLOR_ATLAS_SIZE: u32 = 256;
/// At four bytes a pixel, 4096 square is already 64 MiB.
const MAX_COLOR_ATLAS_SIZE: u32 = 4096;
/// A Mac window's target, whose pipelines are built before its first frame.
const WINDOW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
const MODE_SOLID: u32 = 0;
const MODE_COVERAGE: u32 = 1;
const MODE_COLOR: u32 = 2;
/// A colour glyph whose sRGB texels must be decoded for a linear target.
const MODE_COLOR_LINEAR: u32 = 3;
/// An image texel, which `fs_image` premultiplies; the linear variant decodes it first.
const MODE_IMAGE: u32 = 4;
const MODE_IMAGE_LINEAR: u32 = 5;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Quad {
    rect: [f32; 4],
    uv: [f32; 4],
    /// Straight alpha; only solids use it.
    color: [f32; 4],
    mode: u32,
}

fn color(rgb: [u8; 3], alpha: f32, srgb_blend: bool) -> [f32; 4] {
    let [red, green, blue] = rgb.map(|channel| {
        let encoded = f32::from(channel) / 255.0;
        if srgb_blend {
            encoded
        } else {
            srgb_decode(encoded)
        }
    });
    [red, green, blue, alpha]
}

/// Cell `index` of a run shaped together, or the ink spilled into it. Cells with the same
/// `CellSignature` draw the same bitmap wherever the run sits, so equality and hashing use the
/// exact signature alone.
#[derive(Clone)]
struct ShapedCell {
    run: Rc<str>,
    index: i32,
    ink: Ink,
    signature: CellSignature,
}

impl PartialEq for ShapedCell {
    fn eq(&self, other: &Self) -> bool {
        self.signature == other.signature
    }
}

impl Eq for ShapedCell {}

impl std::hash::Hash for ShapedCell {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.signature.hash(state);
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum GlyphText {
    Character(char),
    Cluster(Arc<str>),
    Shaped(ShapedCell),
    Underline(TiledUnderline),
    Registered(RegisteredGlyph),
}

/// A glyph that a program registered, told apart by its allocation, which a weak reference keeps
/// from being reused while it frees the glyph itself.
#[derive(Clone)]
struct RegisteredGlyph {
    glyph: Weak<Glyph>,
    /// For a glyph that mixes the text's colour with its own; others are tinted as text is.
    foreground: Option<[u8; 3]>,
}

impl PartialEq for RegisteredGlyph {
    fn eq(&self, other: &Self) -> bool {
        self.glyph.ptr_eq(&other.glyph) && self.foreground == other.foreground
    }
}

impl Eq for RegisteredGlyph {}

impl std::hash::Hash for RegisteredGlyph {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.glyph.as_ptr().hash(state);
        self.foreground.hash(state);
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct GlyphKey {
    text: GlyphText,
    style: FontStyle,
    cells: u32,
}

#[derive(Clone, Copy)]
struct AtlasGlyph {
    position: [u32; 2],
    kind: GlyphKind,
}

/// Two, as more slowed a CJK flood on a 6+2 core machine without shortening frames.
const WORKERS: usize = 2;
/// How long a frame waits for glyphs it asked for before drawing without them, so ordinary
/// screens never show missing text while a screen of new glyphs can't stall every surface.
const GLYPH_WAIT: Duration = Duration::from_millis(4);
/// Builds a queued glyph stays worth rasterising for. Under a flood of new glyphs the queue
/// outgrows what is on screen, and rasterising the backlog would refill a fresh atlas with
/// glyphs no frame asks for any more.
const STALE_AFTER: u64 = 4;

/// What a worker rasterises; `GlyphText` without its `Rc`, which can't leave the UI thread.
enum JobText {
    Character(char),
    Cluster(String),
    Shaped { run: String, index: i32, ink: Ink },
    Underline(TiledUnderline),
    Registered(RegisteredGlyph),
}

impl From<&GlyphText> for JobText {
    fn from(text: &GlyphText) -> Self {
        match text {
            GlyphText::Character(character) => Self::Character(*character),
            GlyphText::Cluster(cluster) => Self::Cluster(cluster.to_string()),
            GlyphText::Shaped(cell) => Self::Shaped {
                run: cell.run.to_string(),
                index: cell.index,
                ink: cell.ink,
            },
            GlyphText::Underline(underline) => Self::Underline(*underline),
            GlyphText::Registered(registered) => Self::Registered(registered.clone()),
        }
    }
}

struct Job {
    id: u64,
    /// The newest build to have asked for it.
    wanted: Arc<AtomicU64>,
    text: JobText,
    style: FontStyle,
    cells: u32,
}

struct Rasterized {
    id: u64,
    /// Dropped unrasterised as no recent build still wanted it.
    skipped: bool,
    kind: Option<GlyphKind>,
    bitmap: Vec<u8>,
}

fn rasterize(
    font: &Font,
    text: &JobText,
    style: FontStyle,
    cells: u32,
    out: &mut Vec<u8>,
) -> Option<GlyphKind> {
    let mut utf8 = [0; 4];
    match text {
        JobText::Character(character) => {
            font.rasterize(character.encode_utf8(&mut utf8), style, cells, out)
        }
        JobText::Cluster(cluster) => font.rasterize(cluster, style, cells, out),
        JobText::Shaped { run, index, ink } => font.rasterize_shaped(run, style, *index, *ink, out),
        JobText::Underline(underline) => {
            font.rasterize_underline(*underline, out);
            Some(GlyphKind::Coverage)
        }
        JobText::Registered(RegisteredGlyph { glyph, foreground }) => font.rasterize_registered(
            &*glyph.upgrade()?,
            foreground.unwrap_or_default(),
            cells,
            out,
        ),
    }
}

fn load_font(config: &FontConfig, size: f64, scale: f32) -> anyhow::Result<Font> {
    let mut font = Font::with_symbols(
        &config.family,
        size,
        scale,
        config.symbols_family.as_deref(),
        &config.fallback_families,
        &config.features,
    )?;
    font.break_runs_at_cursor = config.shaping_breaks_at_cursor;
    if let Some(modifier) = config.adjust_icon_height {
        font.adjust_icon_height(modifier);
    }
    Ok(font)
}

/// Rasterises glyphs off the UI thread, each worker with its own `Font`, as the backend's faces
/// and the font's caches stay on one thread. Dropping it stops the workers.
struct Rasterizer {
    jobs: Sender<Job>,
    done: Receiver<Rasterized>,
    /// Set once a result is waiting, so a burst of glyphs wakes the window once.
    woken: Arc<AtomicBool>,
    /// The newest build to have asked for glyphs.
    latest_frame: Arc<AtomicU64>,
}

impl Rasterizer {
    fn new(config: &FontConfig, size: f64, scale: f32, wake: Waker) -> Self {
        let (jobs, queued) = unbounded::<Job>();
        let (finished, done) = unbounded();
        let woken = Arc::new(AtomicBool::new(false));
        let latest_frame = Arc::new(AtomicU64::new(0));
        for _ in 0..WORKERS {
            let (queued, finished, config, wake, woken, latest_frame) = (
                queued.clone(),
                finished.clone(),
                config.clone(),
                wake.clone(),
                woken.clone(),
                latest_frame.clone(),
            );
            thread::spawn(move || {
                // Leaves the cores to the PTY readers and actors, which a flood keeps busy; a
                // glyph that lands a frame later costs less than slower output.
                benches_platform::lower_thread_priority()
                    .log_err("lower the glyph rasteriser's priority");
                let Some(font) = load_font(&config, size, scale).log_err("load font to rasterise")
                else {
                    return;
                };
                for job in queued {
                    let mut bitmap = Vec::new();
                    let skipped = job.wanted.load(Ordering::Acquire) + STALE_AFTER
                        < latest_frame.load(Ordering::Acquire);
                    let kind = if skipped {
                        None
                    } else {
                        rasterize(&font, &job.text, job.style, job.cells, &mut bitmap)
                    };
                    if finished
                        .send(Rasterized {
                            id: job.id,
                            skipped,
                            kind,
                            bitmap,
                        })
                        .is_err()
                    {
                        break;
                    }
                    if !woken.swap(true, Ordering::AcqRel) {
                        wake();
                    }
                }
            });
        }
        Self {
            jobs,
            done,
            woken,
            latest_frame,
        }
    }
}

#[derive(Clone, Copy)]
enum Wait {
    /// Only for glyphs already finished.
    Ready,
    Until(Instant),
    /// For every requested glyph, as a headless render has a single frame to draw.
    All,
}

impl Wait {
    fn expired(self) -> bool {
        matches!(self, Self::Until(deadline) if Instant::now() >= deadline)
    }
}

enum AtlasSlot {
    /// Out with the rasterizer, with the newest build that asked for it.
    Pending(Arc<AtomicU64>),
    Ready(Option<AtlasGlyph>),
}

struct AtlasTexture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

/// A coverage glyph is premultiplied white, so its alpha plane is all the shader needs.
fn alpha_plane(bitmap: &[u8]) -> Vec<u8> {
    let (texels, _) = bitmap.as_chunks::<4>();
    texels.iter().map(|texel| texel[3]).collect()
}

impl AtlasTexture {
    fn new(device: &wgpu::Device, size: u32, format: wgpu::TextureFormat) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("terminal atlas"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Self {
            view: texture.create_view(&Default::default()),
            texture,
        }
    }

    /// Replaces the texture with a larger one holding the same texels. Bind groups made from
    /// the old view keep drawing the old texture until they are rebuilt.
    fn grow(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, size: u32) {
        let old_size = self.texture.width();
        if size <= old_size {
            return;
        }
        let grown = Self::new(device, size, self.texture.format());
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_texture(
            self.texture.as_image_copy(),
            grown.texture.as_image_copy(),
            wgpu::Extent3d {
                width: old_size,
                height: old_size,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        *self = grown;
    }
}

struct AtlasTextures {
    coverage: AtlasTexture,
    color: AtlasTexture,
}

impl AtlasTextures {
    fn new(device: &wgpu::Device) -> Self {
        Self {
            coverage: AtlasTexture::new(device, ATLAS_SIZE, wgpu::TextureFormat::R8Unorm),
            color: AtlasTexture::new(device, COLOR_ATLAS_SIZE, wgpu::TextureFormat::Rgba8Unorm),
        }
    }

    fn of(&self, kind: GlyphKind) -> &AtlasTexture {
        match kind {
            GlyphKind::Coverage => &self.coverage,
            GlyphKind::Color => &self.color,
        }
    }

    /// The sides of the coverage and colour textures.
    fn sizes(&self) -> [u32; 2] {
        [self.coverage.texture.width(), self.color.texture.width()]
    }
}

/// The glyph positions of one atlas texture.
#[derive(Clone, Copy)]
struct Plane {
    next: [u32; 2],
    /// The texture's side in pixels once the glyphs placed so far are uploaded.
    size: u32,
    max_size: u32,
}

impl Plane {
    fn new(size: u32, max_size: u32) -> Self {
        Self {
            next: [1, 1],
            size,
            max_size,
        }
    }

    fn try_reserve(&mut self, width: u32, height: u32) -> Option<[u32; 2]> {
        let mut position = self.next;
        if position[0] + width + 1 > self.size {
            position = [1, position[1] + height + 1];
        }
        (position[1] + height < self.size).then(|| {
            self.next = [position[0] + width + 1, position[1]];
            position
        })
    }
}

/// Job ids, unique across atlases: a rasterizer outlives the atlas a device change replaces, so
/// a late result must not match another atlas's request.
static NEXT_JOB: AtomicU64 = AtomicU64::new(0);

struct Atlas {
    slots: FnvMap<GlyphKey, AtlasSlot>,
    /// Glyphs out with the rasterizer, by job id.
    requested: HashMap<u64, GlyphKey>,
    /// Counts builds, to tell the rasterizer which requests are stale.
    frame: u64,
    coverage: Plane,
    color: Plane,
    /// Bumped when glyph positions or either texture's size change, so cached quads rebuild.
    epoch: u64,
    /// Whether a lookup since this was last cleared found a glyph not rasterised yet.
    missing: bool,
    /// Ready plain ASCII glyphs by codepoint, so the commonest cells skip hashing their key.
    ascii: [Option<AtlasGlyph>; 128],
}

impl Atlas {
    fn new(epoch: u64) -> Self {
        Self {
            slots: FnvMap::default(),
            requested: HashMap::new(),
            frame: 0,
            coverage: Plane::new(ATLAS_SIZE, MAX_ATLAS_SIZE),
            color: Plane::new(COLOR_ATLAS_SIZE, MAX_COLOR_ATLAS_SIZE),
            epoch,
            missing: false,
            ascii: [None; 128],
        }
    }

    /// The same sizes with nothing placed, for a new font.
    fn restarted(&self) -> Self {
        Self {
            coverage: Plane {
                next: [1, 1],
                ..self.coverage
            },
            color: Plane {
                next: [1, 1],
                ..self.color
            },
            ..Self::new(self.epoch + 1)
        }
    }

    fn plane(&mut self, kind: GlyphKind) -> &mut Plane {
        match kind {
            GlyphKind::Coverage => &mut self.coverage,
            GlyphKind::Color => &mut self.color,
        }
    }

    /// The sides of the coverage and colour atlases, as `AtlasTextures::sizes` orders them.
    fn sizes(&self) -> [u32; 2] {
        [self.coverage.size, self.color.size]
    }

    /// Empties one texture; glyphs still out with the rasterizer land in the new one.
    fn reset(&mut self, kind: GlyphKind) {
        self.slots.retain(|_, slot| match slot {
            AtlasSlot::Ready(Some(glyph)) => glyph.kind != kind,
            _ => true,
        });
        self.plane(kind).next = [1, 1];
        for cached in &mut self.ascii {
            if cached.is_some_and(|glyph| glyph.kind == kind) {
                *cached = None;
            }
        }
        self.epoch += 1;
    }

    /// Where a `width` by `height` glyph goes in the `kind` atlas, doubling its size when the
    /// rows run out and resetting it only once it can't grow.
    fn reserve(&mut self, kind: GlyphKind, width: u32, height: u32) -> [u32; 2] {
        loop {
            let plane = self.plane(kind);
            if let Some(position) = plane.try_reserve(width, height) {
                return position;
            }
            if plane.size < plane.max_size {
                plane.size = (plane.size * 2).min(plane.max_size);
                self.epoch += 1;
            } else {
                self.reset(kind);
            }
        }
    }

    /// The glyph if it's ready; otherwise asks `jobs` for it, once, and notes it missing.
    fn glyph(&mut self, jobs: &Sender<Job>, key: GlyphKey) -> Option<AtlasGlyph> {
        let ascii = match key.text {
            GlyphText::Character(character)
                if character.is_ascii() && key.style == FontStyle::default() && key.cells == 1 =>
            {
                self.ascii.get_mut(character as usize)
            }
            _ => None,
        };
        if let Some(Some(glyph)) = ascii {
            return Some(*glyph);
        }
        match self.slots.get(&key) {
            Some(AtlasSlot::Ready(slot)) => {
                if let Some(cached) = ascii {
                    *cached = *slot;
                }
                return *slot;
            }
            Some(AtlasSlot::Pending(wanted)) => wanted.store(self.frame, Ordering::Release),
            None => {
                let wanted = Arc::new(AtomicU64::new(self.frame));
                let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
                let job = Job {
                    id,
                    wanted: wanted.clone(),
                    text: JobText::from(&key.text),
                    style: key.style,
                    cells: key.cells,
                };
                if jobs.send(job).log_err("queue glyph").is_some() {
                    self.slots.insert(key.clone(), AtlasSlot::Pending(wanted));
                    self.requested.insert(id, key);
                }
            }
        }
        self.missing = true;
        None
    }

    /// Uploads every finished glyph, waiting as `wait` says for the rest. Returns whether any landed.
    fn receive(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &mut AtlasTextures,
        font: &Font,
        rasterizer: &Rasterizer,
        wait: Wait,
    ) -> bool {
        rasterizer.woken.store(false, Ordering::Release);
        let mut landed = false;
        loop {
            let result = match wait {
                _ if self.requested.is_empty() => break,
                Wait::Ready => rasterizer.done.try_recv().ok(),
                Wait::Until(deadline) => rasterizer.done.recv_deadline(deadline).ok(),
                Wait::All => rasterizer.done.recv().ok(),
            };
            let Some(result) = result else {
                break;
            };
            landed |= self.place(device, queue, textures, font, result);
        }
        landed
    }

    /// Forgets a request the rasterizer dropped, so a build that still wants it asks again.
    fn skip(&mut self, id: u64) {
        if let Some(key) = self.requested.remove(&id) {
            self.slots.remove(&key);
        }
    }

    fn place(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &mut AtlasTextures,
        font: &Font,
        result: Rasterized,
    ) -> bool {
        if result.skipped {
            self.skip(result.id);
            return false;
        }
        let Some(key) = self.requested.remove(&result.id) else {
            return false;
        };
        let (width, height) = (font.cell_width * key.cells, font.cell_height);
        let slot = result.kind.map(|kind| AtlasGlyph {
            position: self.reserve(kind, width, height),
            kind,
        });
        textures.coverage.grow(device, queue, self.coverage.size);
        textures.color.grow(device, queue, self.color.size);
        if let Some(AtlasGlyph {
            position: [x, y],
            kind,
        }) = slot
        {
            let alpha;
            let (texels, bytes_per_row) = match kind {
                GlyphKind::Coverage => {
                    alpha = alpha_plane(&result.bitmap);
                    (&alpha, width)
                }
                GlyphKind::Color => (&result.bitmap, width * 4),
            };
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &textures.of(kind).texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                texels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
        }
        self.slots.insert(key, AtlasSlot::Ready(slot));
        true
    }
}

fn font_style(cell: &Cell) -> FontStyle {
    FontStyle {
        bold: cell.bold,
        italic: cell.italic,
    }
}

fn shaped_key(
    run: &ShapedRun,
    cell: &Cell,
    index: i32,
    ink: Ink,
    signature: &CellSignature,
) -> GlyphKey {
    GlyphKey {
        text: GlyphText::Shaped(ShapedCell {
            run: run.text.clone(),
            index,
            ink,
            signature: signature.clone(),
        }),
        style: font_style(cell),
        cells: 1,
    }
}

fn glyph_key(grid: &Grid, index: usize, cell: &Cell) -> Option<GlyphKey> {
    let text = match grid.cluster(cell) {
        Some(cluster) => GlyphText::Cluster(cluster.clone()),
        None if cell.spacer || cell.character == ' ' => return None,
        None => GlyphText::Character(cell.character),
    };
    Some(GlyphKey {
        text,
        style: font_style(cell),
        cells: if cell.wide || spills_into_next(grid, index, cell) {
            2
        } else {
            1
        },
    })
}

/// A registered glyph's key, for a cell whose text is drawn in `foreground`.
fn registered_key(grid: &Grid, index: usize, cell: &Cell, foreground: [u8; 3]) -> Option<GlyphKey> {
    if cell.cluster.is_some() || !REGISTRATION_BLOCK.contains(&cell.character) {
        return None;
    }
    let glyph = grid.glyphs.get(&cell.character)?;
    Some(GlyphKey {
        text: GlyphText::Registered(RegisteredGlyph {
            glyph: Arc::downgrade(glyph),
            foreground: glyph.mixes_foreground().then_some(foreground),
        }),
        style: FontStyle::default(),
        cells: if glyph.width > 1 && blank_follows(grid, index) {
            2
        } else {
            1
        },
    })
}

/// Whether the cell after `index` is in the same row and has nothing in it.
fn blank_follows(grid: &Grid, index: usize) -> bool {
    !(index + 1).is_multiple_of(usize::from(grid.cols).max(1))
        && grid
            .cells
            .get(index + 1)
            .is_some_and(|next| matches!(next.character, ' ' | '\u{2002}'))
}

/// Ghostty's `constraintWidth`: a symbol may use the next cell when that is blank, unless the row
/// ends there or a symbol other than a graphics element precedes, so that a run of icons stays
/// aligned. A rule capped at one cell keeps its one-cell key, as Ghostty clamps the width there, and
/// so do sprites, which always fill one cell.
fn spills_into_next(grid: &Grid, index: usize, cell: &Cell) -> bool {
    let cols = usize::from(grid.cols).max(1);
    cell.cluster.is_none()
        && is_symbol(cell.character)
        && !sprite::draws(cell.character)
        && Constraint::of(cell.character)
            .is_some_and(|constraint| constraint.max_constraint_width > 1)
        && blank_follows(grid, index)
        && (index.is_multiple_of(cols) || {
            let previous = grid.cells[index - 1].character;
            !is_symbol(previous) || is_graphics_element(previous)
        })
}

/// A padlock filling most of the cell: a body with a shackle whose posts run into it.
fn lock_edges(left: f32, top: f32, width: f32, height: f32, thickness: f32) -> [[f32; 4]; 4] {
    let stroke = (width * 0.14).max(thickness);
    let body_width = width * 0.8;
    let body_left = left + (width - body_width) / 2.0;
    let body_top = top + height * 0.45;
    let shackle_width = body_width * 0.66;
    let shackle_left = left + (width - shackle_width) / 2.0;
    let shackle_top = top + height * 0.05;
    let post = body_top - shackle_top;
    [
        [
            body_left,
            body_top,
            body_width,
            top + height * 0.95 - body_top,
        ],
        [shackle_left, shackle_top, shackle_width, stroke],
        [shackle_left, shackle_top, stroke, post],
        [
            shackle_left + shackle_width - stroke,
            shackle_top,
            stroke,
            post,
        ],
    ]
}

/// Neighbouring cells shaped together: the same style, on one row, identical but for the background (selection included), and
/// not the cursor, which splits a ligature as Ghostty does.
struct Run {
    start: usize,
    end: usize,
    shaped: Rc<ShapedRun>,
}

fn joins_run(cell: &Cell, font: &Font) -> bool {
    cell.cluster.is_none() && !cell.wide && !cell.spacer && font.joins_run(cell.character)
}

/// The end of the row `start` is on, without its trailing blanks: runs never reach past it.
fn text_end(grid: &Grid, start: usize) -> usize {
    let cols = usize::from(grid.cols).max(1);
    let row_end = ((start / cols + 1) * cols).min(grid.cells.len());
    let blanks = grid.cells[start..row_end]
        .iter()
        .rev()
        .take_while(|cell| cell.character == ' ' && cell.cluster.is_none())
        .count();
    row_end - blanks
}

fn find_run(
    grid: &Grid,
    start: usize,
    mut limit: usize,
    cursor: Option<usize>,
    font: &Font,
    text: &mut String,
) -> Run {
    let first = &grid.cells[start];
    if let Some(cursor) = cursor.filter(|&cursor| cursor > start && cursor < limit) {
        limit = cursor;
    }
    let mut end = grid.cells[start..limit]
        .windows(2)
        .position(|pair| {
            !joins_run(&pair[1], font)
                || !pair[0].shapes_with(&pair[1])
                // Ghostty never ligates these, whatever the font says.
                || matches!(
                    (pair[0].character, pair[1].character),
                    ('f', 'l' | 'i') | ('s', 't')
                )
        })
        .map_or(limit, |offset| start + 1 + offset);
    // Trailing blanks add nothing to shape, and would give every line its own cache entry.
    while end - start > 1 && grid.cells[end - 1].character == ' ' {
        end -= 1;
    }
    text.clear();
    text.extend(grid.cells[start..end].iter().map(|cell| cell.character));
    Run {
        start,
        end,
        shaped: font.shaped_cells(text, font_style(first)),
    }
}

/// The quad for `placement`, clipped to `area`, the cells' rectangle, so an image that starts
/// beyond the viewport doesn't spill into the padding.
fn image_quad(
    placement: &Placement,
    origin: (f32, f32),
    metrics: Metrics,
    area: [f32; 4],
    srgb_blend: bool,
) -> Option<Quad> {
    let [width, height] = placement.size.map(|pixels| pixels as f32);
    let left = origin.0
        + placement.col as f32 * f32::from(metrics.cell_width)
        + placement.offset[0] as f32;
    let top = origin.1
        + placement.row as f32 * f32::from(metrics.cell_height)
        + placement.offset[1] as f32;
    let (x0, y0) = (left.max(area[0]), top.max(area[1]));
    let (x1, y1) = (
        (left + width).min(area[0] + area[2]),
        (top + height).min(area[1] + area[3]),
    );
    if width <= 0.0 || height <= 0.0 || x1 <= x0 || y1 <= y0 {
        return None;
    }
    let [source_x, source_y, source_width, source_height] =
        placement.source.map(|pixels| pixels as f32);
    let (image_width, image_height) = (placement.image.width as f32, placement.image.height as f32);
    Some(Quad {
        rect: [x0, y0, x1 - x0, y1 - y0],
        uv: [
            (source_x + (x0 - left) / width * source_width) / image_width,
            (source_y + (y0 - top) / height * source_height) / image_height,
            (x1 - x0) / width * source_width / image_width,
            (y1 - y0) / height * source_height / image_height,
        ],
        color: [0.0; 4],
        mode: if srgb_blend {
            MODE_IMAGE
        } else {
            MODE_IMAGE_LINEAR
        },
    })
}

fn solid(rect: [f32; 4], fill: [u8; 3], alpha: f32, srgb_blend: bool) -> Quad {
    Quad {
        rect,
        uv: [0.0; 4],
        color: color(fill, alpha, srgb_blend),
        mode: MODE_SOLID,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_quads(
    grid: &Grid,
    rect: [f32; 4],
    metrics: Metrics,
    font: &Font,
    srgb_blend: bool,
    background_alpha: f32,
    atlas_sizes: [u32; 2],
    quads: &mut Vec<Quad>,
    mut glyph: impl FnMut(GlyphKey) -> (Option<AtlasGlyph>, u64),
) -> usize {
    quads.clear();
    // Only the default background lets the window show through; programs' colours stay opaque.
    quads.push(solid(rect, grid.bg, background_alpha, srgb_blend));
    let solid = |rect, fill| solid(rect, fill, 1.0, srgb_blend);
    let (width, height) = (
        f32::from(metrics.cell_width),
        f32::from(metrics.cell_height),
    );
    let origin = metrics.origin(rect);
    let cols = usize::from(grid.cols);
    let cell_rect =
        |index: usize| metrics.cell_rect(origin, (index % cols) as u16, (index / cols) as u16);

    for (index, cell) in grid.cells.iter().enumerate() {
        if let Some(cell_bg) = cell.bg {
            quads.push(solid(cell_rect(index), cell_bg));
        }
    }
    let cursor = grid
        .cursor
        .map(|(x, y)| usize::from(y) * cols + usize::from(x));
    let thickness = font.line_thickness as f32;
    if let Some(index) = cursor {
        let [left, top, ..] = cell_rect(index);
        let wide = grid.cells.get(index).is_some_and(|cell| cell.wide);
        let cursor_width = if wide { 2.0 * width } else { width };
        let edges: &[[f32; 4]] = match grid.cursor_style {
            _ if grid.password_input => &lock_edges(left, top, cursor_width, height, thickness),
            CursorStyle::Bar => &[[left, top, thickness, height]],
            CursorStyle::Underline => &[[
                left,
                top + font.underline_top as f32,
                cursor_width,
                thickness,
            ]],
            CursorStyle::BlockHollow => &[
                [left, top, cursor_width, thickness],
                [left, top + height - thickness, cursor_width, thickness],
                [left, top, thickness, height],
                [left + cursor_width - thickness, top, thickness, height],
            ],
            _ => &[[left, top, cursor_width, height]],
        };
        for edge in edges {
            quads.push(solid(*edge, grid.cursor_color));
        }
    }
    let run_cursor = cursor.filter(|_| font.break_runs_at_cursor);
    let inverted =
        cursor.filter(|_| grid.cursor_style == CursorStyle::Block && !grid.password_input);
    let glyphs_start = quads.len();
    let underline_top = font.underline_top as f32;
    let textured = |found: AtlasGlyph, left: f32, top: f32, cells: f32, fg: [u8; 3]| {
        let [x, y] = found.position;
        let atlas_size = atlas_sizes[match found.kind {
            GlyphKind::Coverage => 0,
            GlyphKind::Color => 1,
        }];
        Quad {
            rect: [left, top, width * cells, height],
            uv: [
                x as f32 / atlas_size as f32,
                y as f32 / atlas_size as f32,
                width * cells / atlas_size as f32,
                height / atlas_size as f32,
            ],
            color: color(fg, 1.0, srgb_blend),
            mode: match (found.kind, srgb_blend) {
                (GlyphKind::Coverage, _) => MODE_COVERAGE,
                (GlyphKind::Color, true) => MODE_COLOR,
                (GlyphKind::Color, false) => MODE_COLOR_LINEAR,
            },
        }
    };
    // A reset wipes slots already handed out, so redo the glyphs once against the emptied atlas.
    for _ in 0..2 {
        quads.truncate(glyphs_start);
        let mut first_epoch = None;
        let mut reset = false;
        let mut run: Option<Run> = None;
        let mut run_text = String::new();
        let mut row_text_end = (usize::MAX, 0);
        let mut lookup = |key| {
            let (slot, epoch) = glyph(key);
            reset |= *first_epoch.get_or_insert(epoch) != epoch;
            slot
        };
        for (index, cell) in grid.cells.iter().enumerate() {
            let [left, top, ..] = cell_rect(index);
            let fg = if inverted == Some(index) {
                cell.bg.unwrap_or(grid.bg)
            } else {
                cell.fg
            };
            let underline_fill = cell.underline_color.unwrap_or(fg);
            let line = |y: f32, fill| solid([left, top + y, width, thickness], fill);
            let tiled = match cell.underline {
                Underline::Single => {
                    quads.push(line(underline_top, underline_fill));
                    None
                }
                Underline::Double => {
                    quads.push(line(underline_top, underline_fill));
                    quads.push(line(underline_top + 2.0 * thickness, underline_fill));
                    None
                }
                Underline::Curly => Some(TiledUnderline::Curly),
                Underline::Dotted => Some(TiledUnderline::Dotted),
                Underline::Dashed => Some(TiledUnderline::Dashed),
                _ => None,
            };
            if let Some(kind) = tiled {
                let key = GlyphKey {
                    text: GlyphText::Underline(kind),
                    style: FontStyle::default(),
                    cells: 1,
                };
                if let Some(found) = lookup(key) {
                    quads.push(textured(found, left, top, 1.0, underline_fill));
                }
            }
            if cell.strikethrough {
                quads.push(line(font.strike_top as f32, fg));
            }
            if cell.overline {
                quads.push(line(0.0, fg));
            }
            if run.as_ref().is_none_or(|run| index >= run.end)
                && Some(index) != run_cursor
                && cell.character != ' '
                && joins_run(cell, font)
            {
                let cols = usize::from(grid.cols).max(1);
                if row_text_end.0 != index / cols {
                    row_text_end = (index / cols, text_end(grid, index));
                }
                let found = run.insert(find_run(
                    grid,
                    index,
                    row_text_end.1,
                    run_cursor,
                    font,
                    &mut run_text,
                ));
                for spill in &found.shaped.spills {
                    let Some(target) = index
                        .checked_add_signed(spill.cell as isize)
                        .filter(|target| target / cols == index / cols)
                    else {
                        continue;
                    };
                    let key = shaped_key(
                        &found.shaped,
                        cell,
                        spill.cell,
                        Ink::Spilled,
                        &spill.signature,
                    );
                    if let Some(glyph) = lookup(key) {
                        let [left, top, ..] = cell_rect(target);
                        quads.push(textured(glyph, left, top, 1.0, cell.fg));
                    }
                }
            }
            let shaped = run
                .as_ref()
                .filter(|run| (run.start..run.end).contains(&index))
                .and_then(|run| {
                    let offset = index - run.start;
                    let signature = run.shaped.signature(offset)?;
                    Some(shaped_key(
                        &run.shaped,
                        cell,
                        offset as i32,
                        Ink::All,
                        signature,
                    ))
                });
            let Some(key) = shaped
                .or_else(|| registered_key(grid, index, cell, fg))
                .or_else(|| glyph_key(grid, index, cell))
            else {
                continue;
            };
            let cells = key.cells as f32;
            if let Some(found) = lookup(key) {
                quads.push(textured(found, left, top, cells, fg));
            }
        }
        if !reset {
            break;
        }
    }
    glyphs_start
}

/// Image textures by `(id, generation)`, uploaded once and shared by every slot, so a keystroke's
/// rebuild doesn't upload again. A texture no frame used is dropped.
struct ImageTextures {
    sampler: wgpu::Sampler,
    cache: HashMap<(u32, u64), (wgpu::BindGroup, u64)>,
    frame: u64,
}

impl ImageTextures {
    fn new(device: &wgpu::Device) -> Self {
        Self {
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            cache: HashMap::new(),
            frame: 0,
        }
    }

    /// `None` for an image too large for the device, which is then not drawn.
    fn bind_group(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &wgpu::BindGroupLayout,
        image: &Image,
    ) -> Option<wgpu::BindGroup> {
        let key = (image.id, image.generation);
        if let Some((bind_group, used)) = self.cache.get_mut(&key) {
            *used = self.frame;
            return Some(bind_group.clone());
        }
        if image.width.max(image.height) > device.limits().max_texture_dimension_2d {
            eprintln!(
                "benches: image {}x{} is too large to draw",
                image.width, image.height
            );
            return None;
        }
        let size = wgpu::Extent3d {
            width: image.width,
            height: image.height,
            depth_or_array_layers: 1,
        };
        // Not an sRGB format: filtering and blending stay in the encoded space, as the glyph atlas does.
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("terminal image"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            texture.as_image_copy(),
            &image.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(image.width * 4),
                rows_per_image: Some(image.height),
            },
            size,
        );
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &texture.create_view(&Default::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        self.cache.insert(key, (bind_group.clone(), self.frame));
        Some(bind_group)
    }

    /// Keeps a texture a slot still draws from an earlier build.
    fn touch(&mut self, key: (u32, u64)) {
        if let Some((_, used)) = self.cache.get_mut(&key) {
            *used = self.frame;
        }
    }

    /// Ends a frame, dropping the textures it didn't use.
    fn sweep(&mut self) {
        let frame = self.frame;
        self.cache.retain(|_, (_, used)| *used == frame);
        self.frame += 1;
    }
}

struct ImageDraw {
    layer: ImageLayer,
    key: (u32, u64),
    bind_group: wgpu::BindGroup,
}

/// The thumb, centred in the right padding beside the rows the grid fills, as the pointer finds it there.
fn scrollbar_thumb(grid: &Grid, rect: [f32; 4], metrics: Metrics) -> Option<[f32; 4]> {
    let scrollbar = grid.scrollbar.filter(|scrollbar| scrollbar.opacity > 0.0)?;
    let rows = grid.cells.len() / usize::from(grid.cols).max(1);
    let (track, min) = Scrollbar::track(rows, f32::from(metrics.cell_height), metrics.scale);
    let (top, height) = scrollbar.thumb(track, min);
    let points = if scrollbar.wide {
        WIDE_SCROLLBAR_POINTS
    } else {
        SCROLLBAR_POINTS
    };
    let width = (points * metrics.scale).round();
    let left = (rect[0] + rect[2] - (metrics.padding + width) / 2.0).round();
    Some([left, metrics.origin(rect).1 + top, width, height])
}

/// White or black, whichever contrasts with the background, and its alpha. Blending it keeps the
/// thumb visible where the terminal draws no background of its own.
fn thumb_fill(bg: [u8; 3], opacity: f32) -> ([u8; 3], f32) {
    let dark = bg.iter().map(|&channel| u16::from(channel)).sum::<u16>() < 3 * 128;
    ([if dark { 255 } else { 0 }; 3], 0.4 * opacity)
}

struct Slot {
    /// The sides of the coverage and colour textures `bind_group` was made from.
    bound_sizes: [u32; 2],
    quads: wgpu::Buffer,
    scratch: Vec<Quad>,
    uniforms: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// Session id, generation, rect, atlas epoch and blend mode; generations restart per session.
    built: Option<(u64, u64, [f32; 4], u64, bool, f32)>,
    /// Where each part of `scratch` ends: the cell backgrounds and cursor, the text and its
    /// decorations, and the scrollbar. The background fill is the first quad, and the images the rest.
    bounds: [u32; 3],
    /// In drawing order; draw `i` is the quad at `bounds[2] + i`.
    images: Vec<ImageDraw>,
}

/// The compiled part of drawing a terminal, which unlike the glyph atlas can cross threads.
struct Pipelines {
    module: wgpu::ShaderModule,
    slot_layout: wgpu::BindGroupLayout,
    image_layout: wgpu::BindGroupLayout,
    /// By target format: the cells' pipeline, then the images'.
    built: Vec<(
        wgpu::TextureFormat,
        wgpu::RenderPipeline,
        wgpu::RenderPipeline,
    )>,
}

impl Pipelines {
    fn new(device: &wgpu::Device) -> Self {
        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let texture = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let sampler = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
        let uniforms = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let slot_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                entry(0, both, uniforms),
                entry(1, both, texture),
                entry(2, both, sampler),
                entry(3, both, texture),
            ],
        });
        let image_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("terminal images"),
            entries: &[
                entry(0, wgpu::ShaderStages::FRAGMENT, texture),
                entry(1, wgpu::ShaderStages::FRAGMENT, sampler),
            ],
        });
        Self {
            module: device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("terminal cells"),
                source: wgpu::ShaderSource::Wgsl(include_str!("cell.wgsl").into()),
            }),
            slot_layout,
            image_layout,
            built: Vec::new(),
        }
    }

    fn ensure(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.built.iter().any(|(built, ..)| *built == format) {
            return;
        }
        let build = |groups: &[Option<&wgpu::BindGroupLayout>], fragment: &str| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: groups,
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("terminal cells"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &self.module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: size_of::<Quad>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Uint32],
                    })],
                },
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.module,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let cells = build(&[Some(&self.slot_layout)], "fs");
        let images = build(
            &[Some(&self.slot_layout), Some(&self.image_layout)],
            "fs_image",
        );
        self.built.push((format, cells, images));
    }
}

struct Gpu {
    key: DeviceKey,
    pipelines: Pipelines,
    textures: AtlasTextures,
    sampler: wgpu::Sampler,
    atlas: Atlas,
    images: ImageTextures,
    slots: HashMap<u32, Slot>,
}

impl Gpu {
    fn new(device: &wgpu::Device, key: DeviceKey, pipelines: Pipelines) -> Self {
        Self {
            key,
            pipelines,
            textures: AtlasTextures::new(device),
            sampler: device.create_sampler(&Default::default()),
            atlas: {
                let mut atlas = Atlas::new(0);
                let limit = device.limits().max_texture_dimension_2d;
                atlas.coverage.max_size = atlas.coverage.max_size.min(limit);
                atlas.color.max_size = atlas.color.max_size.min(limit);
                atlas
            },
            images: ImageTextures::new(device),
            slots: HashMap::new(),
        }
    }
}

fn atlas_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    textures: &AtlasTextures,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&textures.color.view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&textures.coverage.view),
            },
        ],
    })
}

fn new_slot(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    textures: &AtlasTextures,
    sampler: &wgpu::Sampler,
) -> Slot {
    let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bind_group = atlas_bind_group(device, layout, &uniforms, textures, sampler);
    Slot {
        bound_sizes: textures.sizes(),
        quads: quad_buffer(device, 4096 * size_of::<Quad>() as u64),
        scratch: Vec::new(),
        uniforms,
        bind_group,
        built: None,
        bounds: [0; 3],
        images: Vec::new(),
    }
}

fn quad_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("terminal quads"),
        size,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// What the compositor reads from the app.
pub trait TerminalSource: 'static {
    /// The configured font and the size to draw it at, which zoom changes.
    fn font(&self) -> (&FontConfig, f64);
    /// Resizes every session sharing the area of effect `mark`, `size` pixels wide and high.
    fn resize(&self, mark: u32, size: (f32, f32), metrics: Metrics);
    /// Says where in the area of effect `mark` the pointer is, in points.
    fn place_pointer(&self, mark: u32, x: f32, y: f32);
    /// The session to draw in the area of effect `mark`.
    fn drawn_session(&self, mark: u32) -> Option<&Session>;
    /// Wakes the window this compositor draws, for glyphs that finish after their frame.
    fn waker(&self) -> Waker;
    /// The alpha of the default background in the area of effect `mark`.
    fn background_alpha(&self, mark: u32) -> f32;
}

struct LoadedFont {
    scale: f32,
    size: f64,
    config: FontConfig,
    font: Font,
    rasterizer: Rasterizer,
}

#[derive(Default)]
pub struct TerminalCompositor {
    gpu: Option<Gpu>,
    font: Option<LoadedFont>,
    prewarming: Option<Receiver<Prewarming>>,
}

/// Pipelines being built on another thread, for frames drawn on the device with this key.
type Prewarming = (DeviceKey, Receiver<Pipelines>);

impl TerminalCompositor {
    /// For the app's first window: starts what its first frame needs on other threads, while the
    /// app launches. Compiling a shader macOS hasn't cached takes 150 ms or more.
    pub fn prewarmed(config: &FontConfig) -> Self {
        if rune::is_headless() {
            return Self::default();
        }
        let config = config.clone();
        thread::spawn(move || {
            // Fonts can't cross threads, but the system caches what loading one reads. The
            // compositor's own load reports any error.
            drop(load_font(&config, config.size, 1.0));
        });
        let (started, prewarming) = bounded(1);
        rune::prewarm_gpu_with(move |gpu| {
            let (finished, pipelines) = bounded(1);
            if started.send((gpu.key(), pipelines)).is_err() {
                return;
            }
            let built = gpu.with(|device, _| {
                let mut pipelines = Pipelines::new(device);
                pipelines.ensure(device, WINDOW_FORMAT);
                pipelines
            });
            if let Some(built) = built {
                // Fails only once the compositor no longer wants them.
                finished.send(built).ok();
            }
        });
        Self {
            prewarming: Some(prewarming),
            ..Self::default()
        }
    }

    /// Waits for the prewarmed pipelines only once they are being built for device `key`: Rune may
    /// drop the device it prewarmed, and then never says so.
    fn take_prewarmed(&mut self, key: DeviceKey) -> Option<Pipelines> {
        let (prewarmed_key, pipelines) = self.prewarming.take()?.try_recv().ok()?;
        if prewarmed_key != key {
            return None;
        }
        pipelines.recv().ok()
    }

    /// Uploads the glyphs finished since the last frame, before any slot compares its epoch.
    fn receive_glyphs(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        if let (Some(gpu), Some(loaded)) = (&mut self.gpu, &self.font) {
            gpu.atlas.receive(
                device,
                queue,
                &mut gpu.textures,
                &loaded.font,
                &loaded.rasterizer,
                Wait::Ready,
            );
        }
    }

    /// Sizes the sessions of a slot's area and builds its quads if what it shows changed, which
    /// it returns.
    fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: &impl TerminalSource,
        site: &EffectSite<'_>,
    ) -> bool {
        let Some(gpu) = self.gpu.as_mut() else {
            return true;
        };
        let (config, size) = source.font();
        if self.font.as_ref().is_none_or(|loaded| {
            (loaded.scale, loaded.size, &loaded.config) != (site.scale, size, config)
        }) {
            match load_font(config, size, site.scale) {
                Ok(font) => {
                    // Glyphs still out with the old rasterizer never come back, so none stay pending.
                    gpu.atlas = gpu.atlas.restarted();
                    self.font = Some(LoadedFont {
                        scale: site.scale,
                        size,
                        config: config.clone(),
                        font,
                        rasterizer: Rasterizer::new(config, size, site.scale, source.waker()),
                    });
                }
                Err(error) => {
                    eprintln!("benches: load font: {error:#}");
                    return true;
                }
            }
        }
        let Some(LoadedFont {
            font, rasterizer, ..
        }) = &self.font
        else {
            return true;
        };
        gpu.pipelines.ensure(device, site.format);
        let slot = gpu.slots.entry(site.mark).or_insert_with(|| {
            new_slot(
                device,
                &gpu.pipelines.slot_layout,
                &gpu.textures,
                &gpu.sampler,
            )
        });

        let rect = site.instance.rect;
        let metrics = Metrics {
            cell_width: font.cell_width as u16,
            cell_height: font.cell_height as u16,
            padding: PADDING_POINTS * site.scale,
            scale: site.scale,
        };
        source.resize(site.mark, (rect[2], rect[3]), metrics);
        let session = source.drawn_session(site.mark);

        let grid = session.map_or_else(Default::default, Session::grid);
        let background_alpha = source.background_alpha(site.mark);
        let mut built = (
            session.map_or(0, Session::id),
            grid.generation,
            rect,
            gpu.atlas.epoch,
            site.srgb_blend,
            background_alpha,
        );
        let changed = slot.built != Some(built);
        if changed {
            let wait = if rune::is_headless() {
                Wait::All
            } else {
                Wait::Until(Instant::now() + GLYPH_WAIT)
            };
            let (atlas, textures) = (&mut gpu.atlas, &mut gpu.textures);
            atlas.frame += 1;
            rasterizer
                .latest_frame
                .store(atlas.frame, Ordering::Release);
            let glyphs_start = loop {
                atlas.missing = false;
                let glyphs_start = build_quads(
                    &grid,
                    rect,
                    metrics,
                    font,
                    site.srgb_blend,
                    background_alpha,
                    atlas.sizes(),
                    &mut slot.scratch,
                    |key| (atlas.glyph(&rasterizer.jobs, key), atlas.epoch),
                );
                // Glyphs keep landing while the workers run, so past the deadline the frame draws what it has.
                if !atlas.missing
                    || wait.expired()
                    || !atlas.receive(device, queue, textures, font, rasterizer, wait)
                {
                    break glyphs_start;
                }
            };
            let text_end = slot.scratch.len() as u32;
            if let Some(scrollbar) = grid.scrollbar
                && let Some(thumb) = scrollbar_thumb(&grid, rect, metrics)
            {
                let (fill, alpha) = thumb_fill(grid.bg, scrollbar.opacity);
                slot.scratch
                    .push(solid(thumb, fill, alpha, site.srgb_blend));
            }
            slot.bounds = [glyphs_start as u32, text_end, slot.scratch.len() as u32];
            let origin = metrics.origin(rect);
            let rows = grid.cells.len() / usize::from(grid.cols).max(1);
            let area = [
                origin.0,
                origin.1,
                f32::from(grid.cols) * f32::from(metrics.cell_width),
                rows as f32 * f32::from(metrics.cell_height),
            ];
            slot.images.clear();
            for placement in grid.images.iter() {
                if let Some(quad) = image_quad(placement, origin, metrics, area, site.srgb_blend)
                    && let Some(bind_group) = gpu.images.bind_group(
                        device,
                        queue,
                        &gpu.pipelines.image_layout,
                        &placement.image,
                    )
                {
                    slot.scratch.push(quad);
                    slot.images.push(ImageDraw {
                        layer: placement.layer,
                        key: (placement.image.id, placement.image.generation),
                        bind_group,
                    });
                }
            }
            let bytes: &[u8] = cast_slice(&slot.scratch);
            if bytes.len() as u64 > slot.quads.size() {
                slot.quads = quad_buffer(device, (bytes.len() as u64).next_power_of_two());
            }
            queue.write_buffer(&slot.quads, 0, bytes);
            // A reset in this build garbled slots built earlier this frame; their stale epoch
            // rebuilds them, but only if a frame comes.
            if built.3 != atlas.epoch {
                (source.waker())();
            }
            // Left unbuilt while glyphs are missing, so the frame their arrival wakes redraws it.
            built.3 = atlas.epoch;
            slot.built = (!atlas.missing).then_some(built);
        }

        if slot.bound_sizes != gpu.textures.sizes() {
            slot.bound_sizes = gpu.textures.sizes();
            slot.bind_group = atlas_bind_group(
                device,
                &gpu.pipelines.slot_layout,
                &slot.uniforms,
                &gpu.textures,
                &gpu.sampler,
            );
        }
        let frame = [
            site.origin[0],
            site.origin[1],
            site.size[0] as f32,
            site.size[1] as f32,
        ];
        queue.write_buffer(&slot.uniforms, 0, cast_slice(&frame));
        for draw in &slot.images {
            gpu.images.touch(draw.key);
        }
        changed
    }

    fn draw(&self, pass: &mut wgpu::RenderPass<'_>, site: &EffectSite<'_>) {
        let Some(gpu) = &self.gpu else {
            return;
        };
        let Some(slot) = gpu.slots.get(&site.mark) else {
            return;
        };
        let Some((_, cells, images)) = gpu
            .pipelines
            .built
            .iter()
            .find(|(built, ..)| *built == site.format)
        else {
            return;
        };
        pass.set_vertex_buffer(0, slot.quads.slice(..));
        let draw_cells = |pass: &mut wgpu::RenderPass<'_>, range: Range<u32>| {
            if !range.is_empty() {
                pass.set_pipeline(cells);
                pass.set_bind_group(0, &slot.bind_group, &[]);
                pass.draw(0..4, range);
            }
        };
        let draw_images = |pass: &mut wgpu::RenderPass<'_>, layer: ImageLayer| {
            pass.set_pipeline(images);
            pass.set_bind_group(0, &slot.bind_group, &[]);
            for (offset, draw) in slot.images.iter().enumerate() {
                if draw.layer == layer {
                    pass.set_bind_group(1, &draw.bind_group, &[]);
                    let instance = slot.bounds[2] + offset as u32;
                    pass.draw(0..4, instance..instance + 1);
                }
            }
        };
        // Images below the backgrounds still lie over the fill, which is the first quad.
        let [glyphs_start, text_end, chrome_end] = slot.bounds;
        draw_cells(pass, 0..1.min(glyphs_start));
        draw_images(pass, ImageLayer::BelowBackground);
        draw_cells(pass, 1.min(glyphs_start)..glyphs_start);
        draw_images(pass, ImageLayer::BelowText);
        draw_cells(pass, glyphs_start..text_end);
        draw_images(pass, ImageLayer::AboveText);
        draw_cells(pass, text_end..chrome_end);
    }
}

impl<S: TerminalSource> Compositor<S> for TerminalCompositor {
    fn partial_frames(&self) -> bool {
        true
    }

    /// Keeps the atlases through idle rest, as the next keystroke would raster every glyph again,
    /// and drops all of it for a hidden window or under memory pressure.
    fn trim_caches(&mut self, trim: CacheTrim) -> bool {
        match trim {
            CacheTrim::Rest { all: true } | CacheTrim::MemoryWarning { .. } => {
                self.gpu.take().is_some()
            }
            _ => false,
        }
    }

    fn release_gpu(&mut self) {
        self.gpu = None;
        self.prewarming = None;
    }

    fn render(&mut self, frame: &mut Frame<'_, S>) {
        let key = frame.device_key();
        if self.gpu.as_ref().is_none_or(|gpu| gpu.key != key) {
            let pipelines = self
                .take_prewarmed(key)
                .unwrap_or_else(|| Pipelines::new(frame.device));
            self.gpu = Some(Gpu::new(frame.device, key, pipelines));
        }
        frame.prepare_ui();
        let (device, queue, clear) = (frame.device, frame.queue, frame.rt.clear_color());
        let pointer = frame.rt.pointer();
        let source = &frame.rt.state;
        self.receive_glyphs(device, queue);
        let mut changed = false;
        for site in &frame.ui.effect_sites() {
            if let Some((x, y)) = pointer {
                let [left, top, width, height] = site.instance.rect.map(|edge| edge / site.scale);
                let (x, y) = (x - left, y - top);
                if (0.0..width).contains(&x) && (0.0..height).contains(&y) {
                    source.place_pointer(site.mark, x, y);
                }
            }
            changed |= self.prepare(device, queue, source, site);
        }
        if !changed {
            frame.effects_unchanged();
        }
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.images.sweep();
        }
        frame
            .ui
            .draw_with(frame.encoder, frame.target, clear, &mut |pass, site| {
                self.draw(pass, site)
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use benches_core::glyph_protocol::{Glyphs, receive};
    use std::collections::HashSet;

    /// Draws one fixture session in every slot.
    struct Source {
        session: Session,
        font: FontConfig,
    }

    impl Source {
        fn new(bytes: &[u8]) -> Self {
            Self {
                session: Session::fixture(Grid::from_vt(bytes, 60, 12).unwrap()),
                font: benches_core::config::Config::default().font,
            }
        }
    }

    impl TerminalSource for Source {
        fn font(&self) -> (&FontConfig, f64) {
            (&self.font, self.font.size)
        }

        fn resize(&self, _: u32, _: (f32, f32), _: Metrics) {}

        fn place_pointer(&self, _: u32, _: f32, _: f32) {}

        fn drawn_session(&self, _: u32) -> Option<&Session> {
            Some(&self.session)
        }

        fn waker(&self) -> Waker {
            Arc::new(|| {})
        }

        fn background_alpha(&self, _: u32) -> f32 {
            1.0
        }
    }

    /// Headless runs never draw partial frames, so this checks what they rely on.
    #[test]
    fn a_slot_is_unchanged_until_its_session_or_size_is() {
        let format = wgpu::TextureFormat::Bgra8Unorm;
        // `App::compositor` registers it in the app; a bare headless device has none.
        wgpu::register_wgsl_compiler();
        let gpu = rune::render::Gpu::headless();
        let (device, queue) = (&gpu.device, &gpu.queue);
        let key = rune::render::Renderer::new(device, format).device_key();
        let mut compositor = TerminalCompositor {
            gpu: Some(Gpu::new(device, key, Pipelines::new(device))),
            ..Default::default()
        };
        let mut prepare = |source: &Source, width: f32| {
            let instance = rune::render::Instance {
                rect: [0.0, 0.0, width, 400.0],
                ..Zeroable::zeroed()
            };
            let site = EffectSite {
                index: 0,
                instance: &instance,
                mark: 1,
                data: [0.0; 4],
                scale: 2.0,
                opacity: 1.0,
                slant: 0.0,
                format,
                origin: [0.0; 2],
                size: [800, 400],
                scissor: [0, 0, 800, 400],
                in_layer: false,
                srgb_blend: true,
                backdrop: None,
                fade_stops: [0.0; 2],
            };
            compositor.receive_glyphs(device, queue);
            compositor.prepare(device, queue, source, &site)
        };
        let source = Source::new(b"one");
        assert!(prepare(&source, 800.0));
        // A slot drawn without all its glyphs stays changed until they land.
        let deadline = Instant::now() + Duration::from_secs(10);
        while prepare(&source, 800.0) {
            assert!(Instant::now() < deadline, "the slot never settled");
        }
        assert!(!prepare(&source, 800.0));
        assert!(prepare(&source, 700.0), "another size");
        let other = Source::new(b"one one");
        assert!(prepare(&other, 700.0), "another session");
    }

    #[test]
    fn hidden_windows_and_memory_warnings_drop_the_gpu_caches() {
        wgpu::register_wgsl_compiler();
        let gpu = rune::render::Gpu::headless();
        let key =
            rune::render::Renderer::new(&gpu.device, wgpu::TextureFormat::Bgra8Unorm).device_key();
        let mut compositor = TerminalCompositor::default();
        let mut trim = |trim| {
            let made = Gpu::new(&gpu.device, key, Pipelines::new(&gpu.device));
            assert!(compositor.gpu.replace(made).is_none());
            let dropped =
                <TerminalCompositor as Compositor<Source>>::trim_caches(&mut compositor, trim);
            assert_eq!(dropped, compositor.gpu.take().is_none(), "{trim:?}");
            dropped
        };
        assert!(!trim(CacheTrim::Active));
        assert!(!trim(CacheTrim::Rest { all: false }));
        assert!(trim(CacheTrim::Rest { all: true }));
        assert!(trim(CacheTrim::MemoryWarning { all: false }));
        assert!(trim(CacheTrim::MemoryWarning { all: true }));
    }

    /// Rune can free a device only once nothing made on it is left, as when a window is minimised.
    #[test]
    fn releasing_the_gpu_drops_what_was_made_on_it() {
        wgpu::register_wgsl_compiler();
        let gpu = rune::render::Gpu::headless();
        let key =
            rune::render::Renderer::new(&gpu.device, wgpu::TextureFormat::Bgra8Unorm).device_key();
        let mut compositor = TerminalCompositor {
            gpu: Some(Gpu::new(&gpu.device, key, Pipelines::new(&gpu.device))),
            prewarming: Some(bounded(1).1),
            ..Default::default()
        };
        <TerminalCompositor as Compositor<Source>>::release_gpu(&mut compositor);
        assert!(compositor.gpu.is_none());
        assert!(compositor.prewarming.is_none());
    }

    #[test]
    fn a_first_frame_takes_the_pipelines_prewarmed_for_its_device() {
        wgpu::register_wgsl_compiler();
        let gpu = rune::render::Gpu::headless();
        let new_key = || rune::render::Renderer::new(&gpu.device, WINDOW_FORMAT).device_key();
        let key = new_key();
        let (started, prewarming) = bounded(1);
        let (finished, pipelines) = bounded(1);
        assert!(started.send((key, pipelines)).is_ok());
        let device = gpu.device.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            finished.send(Pipelines::new(&device)).ok();
        });
        let mut compositor = TerminalCompositor {
            prewarming: Some(prewarming),
            ..Default::default()
        };
        assert!(compositor.take_prewarmed(key).is_some());
        assert!(compositor.take_prewarmed(key).is_none(), "taken once");
    }

    /// Both senders stay alive, so waiting on either would hang the test.
    #[test]
    fn a_first_frame_never_waits_for_a_prewarm_that_is_not_its_own() {
        let gpu = rune::render::Gpu::headless();
        let new_key = || rune::render::Renderer::new(&gpu.device, WINDOW_FORMAT).device_key();
        let (prewarmed_key, frame_key) = (new_key(), new_key());
        assert!(prewarmed_key != frame_key);
        let (started, prewarming) = bounded(1);
        let (_finished, pipelines) = bounded(1);
        let mut compositor = TerminalCompositor {
            prewarming: Some(prewarming.clone()),
            ..Default::default()
        };
        assert!(
            compositor.take_prewarmed(frame_key).is_none(),
            "not started"
        );
        assert!(started.send((prewarmed_key, pipelines)).is_ok());
        compositor.prewarming = Some(prewarming);
        assert!(
            compositor.take_prewarmed(frame_key).is_none(),
            "another device"
        );
    }

    #[test]
    fn an_unseen_glyph_is_queued_once_and_reported_missing() {
        let (jobs, queued) = crossbeam_channel::unbounded();
        let mut atlas = Atlas::new(0);
        let key = GlyphKey {
            text: GlyphText::Character('世'),
            style: FontStyle::default(),
            cells: 2,
        };
        assert!(atlas.glyph(&jobs, key.clone()).is_none());
        assert!(atlas.glyph(&jobs, key).is_none());
        assert!(atlas.missing);
        assert_eq!(queued.len(), 1);
    }

    #[test]
    fn an_atlas_for_a_new_device_never_reuses_the_old_ones_job_ids() {
        let (jobs, queued) = crossbeam_channel::unbounded();
        let key = |character| GlyphKey {
            text: GlyphText::Character(character),
            style: FontStyle::default(),
            cells: 1,
        };
        let mut old = Atlas::new(0);
        old.glyph(&jobs, key('a'));
        let mut new = Atlas::new(0);
        new.glyph(&jobs, key('b'));
        let ids: Vec<u64> = queued.try_iter().map(|job| job.id).collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
    }

    #[test]
    fn a_reset_forgets_ready_ascii_glyphs() {
        let (jobs, queued) = crossbeam_channel::unbounded();
        let mut atlas = Atlas::new(0);
        let key = GlyphKey {
            text: GlyphText::Character('a'),
            style: FontStyle::default(),
            cells: 1,
        };
        atlas
            .slots
            .insert(key.clone(), AtlasSlot::Ready(Some(fake_glyph([16, 0]))));
        assert!(atlas.glyph(&jobs, key.clone()).is_some());
        atlas.reset(GlyphKind::Coverage);
        assert!(atlas.glyph(&jobs, key).is_none());
        assert_eq!(queued.len(), 1);
    }

    #[test]
    fn a_typical_shell_session_fits_a_small_starting_atlas() {
        let mut atlas = Atlas::new(0);
        // Regular and bold ASCII, plus a prompt's icons, at 23x45 pixel cells.
        for _ in 0..(95 * 2 + 20) {
            atlas.reserve(GlyphKind::Coverage, 23, 45);
        }
        assert_eq!(atlas.epoch, 0);
        assert!(u64::from(ATLAS_SIZE).pow(2) <= 1 << 20);
    }

    #[test]
    fn a_full_atlas_grows_before_it_resets() {
        let mut atlas = Atlas::new(0);
        let first = atlas.reserve(GlyphKind::Coverage, 23, 45);
        let start_epoch = atlas.epoch;
        let rows = ATLAS_SIZE / 46;
        let per_row = ATLAS_SIZE / 24;
        let last = (0..=rows * per_row)
            .map(|_| atlas.reserve(GlyphKind::Coverage, 23, 45))
            .last();
        assert_eq!(atlas.coverage.size, ATLAS_SIZE * 2);
        assert!(atlas.epoch > start_epoch);
        assert_eq!(first, [1, 1]);
        assert!(last.is_some_and(|[_, y]| y > 1));
    }

    #[test]
    fn growing_keeps_ready_glyphs_and_fills_the_widened_rows() {
        let mut atlas = Atlas::new(0);
        let key = GlyphKey {
            text: GlyphText::Character('a'),
            style: FontStyle::default(),
            cells: 1,
        };
        atlas
            .slots
            .insert(key.clone(), AtlasSlot::Ready(Some(fake_glyph([1, 1]))));
        atlas.coverage.next = [ATLAS_SIZE - 10, ATLAS_SIZE - 50];
        assert_eq!(
            atlas.reserve(GlyphKind::Coverage, 23, 45),
            [ATLAS_SIZE - 10, ATLAS_SIZE - 50]
        );
        assert_eq!(atlas.coverage.size, ATLAS_SIZE * 2);
        assert!(matches!(
            atlas.slots.get(&key),
            Some(AtlasSlot::Ready(Some(_)))
        ));
    }

    #[test]
    fn an_atlas_at_its_maximum_resets() {
        let mut atlas = Atlas::new(0);
        atlas.coverage.max_size = ATLAS_SIZE;
        atlas.coverage.next = [1, ATLAS_SIZE - 10];
        let epoch = atlas.epoch;
        assert_eq!(atlas.reserve(GlyphKind::Coverage, 23, 45), [1, 1]);
        assert_eq!(atlas.coverage.size, ATLAS_SIZE);
        assert_eq!(atlas.epoch, epoch + 1);
    }

    #[test]
    fn coverage_and_colour_glyphs_have_separate_position_spaces() {
        let mut atlas = Atlas::new(0);
        assert_eq!(atlas.reserve(GlyphKind::Coverage, 23, 45), [1, 1]);
        assert_eq!(atlas.reserve(GlyphKind::Color, 46, 45), [1, 1]);
        assert_eq!(atlas.reserve(GlyphKind::Coverage, 23, 45), [25, 1]);
        assert_eq!(atlas.sizes(), [ATLAS_SIZE, COLOR_ATLAS_SIZE]);
    }

    #[test]
    fn growing_one_atlas_bumps_the_epoch_and_leaves_the_other_alone() {
        let mut atlas = Atlas::new(0);
        atlas.reserve(GlyphKind::Coverage, 23, 45);
        let epoch = atlas.epoch;
        let coverage_next = atlas.coverage.next;
        let colour_slots = (COLOR_ATLAS_SIZE / 46) * (COLOR_ATLAS_SIZE / 47);
        for _ in 0..=colour_slots {
            atlas.reserve(GlyphKind::Color, 46, 45);
        }
        assert_eq!(atlas.color.size, COLOR_ATLAS_SIZE * 2);
        assert!(atlas.epoch > epoch);
        assert_eq!(atlas.coverage.size, ATLAS_SIZE);
        assert_eq!(atlas.coverage.next, coverage_next);
    }

    #[test]
    fn resetting_one_atlas_keeps_the_other_kinds_glyphs() {
        let mut atlas = Atlas::new(0);
        let key = |character| GlyphKey {
            text: GlyphText::Character(character),
            style: FontStyle::default(),
            cells: 1,
        };
        let colour = AtlasGlyph {
            position: [1, 1],
            kind: GlyphKind::Color,
        };
        atlas
            .slots
            .insert(key('a'), AtlasSlot::Ready(Some(fake_glyph([1, 1]))));
        atlas.slots.insert(key('b'), AtlasSlot::Ready(Some(colour)));
        atlas.color.max_size = COLOR_ATLAS_SIZE;
        atlas.color.next = [1, COLOR_ATLAS_SIZE - 10];
        atlas.reserve(GlyphKind::Color, 46, 45);
        assert!(!atlas.slots.contains_key(&key('b')));
        assert!(atlas.slots.contains_key(&key('a')));
    }

    #[test]
    fn coverage_uploads_only_the_alpha_plane() {
        let bitmap = [255, 255, 255, 255, 0, 0, 0, 0, 128, 128, 128, 128];
        assert_eq!(alpha_plane(&bitmap), [255, 0, 128]);
    }

    #[test]
    fn a_cluster_finds_its_ready_glyph_in_a_later_grid() {
        let (jobs, queued) = crossbeam_channel::unbounded();
        let mut atlas = Atlas::new(0);
        let first = Grid::from_vt("e\u{301}".as_bytes(), 10, 1).unwrap();
        let key = glyph_key(&first, 0, &first.cells[0]).unwrap();
        assert!(atlas.glyph(&jobs, key).is_none());
        for slot in atlas.slots.values_mut() {
            *slot = AtlasSlot::Ready(Some(fake_glyph([16, 0])));
        }
        let second = Grid::from_vt("e\u{301}".as_bytes(), 10, 1).unwrap();
        let key = glyph_key(&second, 0, &second.cells[0]).unwrap();
        assert!(atlas.glyph(&jobs, key).is_some());
        assert_eq!(queued.len(), 1);
    }

    #[test]
    fn a_worker_rasterises_as_the_ui_thread_would() {
        let config = benches_core::config::Config::default().font;
        let rasterizer = Rasterizer::new(&config, 18.0, 2.0, Arc::new(|| {}));
        let font = load_font(&config, 18.0, 2.0).unwrap();
        for (id, text, cells) in [
            (1, JobText::Character('a'), 1),
            (2, JobText::Character('世'), 2),
        ] {
            let mut expected = Vec::new();
            let expected_kind = rasterize(&font, &text, FontStyle::default(), cells, &mut expected);
            rasterizer
                .jobs
                .send(Job {
                    id,
                    wanted: Arc::default(),
                    text,
                    style: FontStyle::default(),
                    cells,
                })
                .unwrap();
            let done = rasterizer.done.recv().unwrap();
            assert_eq!((done.id, done.kind), (id, expected_kind));
            assert!(done.bitmap == expected);
        }
    }

    #[test]
    fn a_worker_skips_a_job_no_recent_build_wants() {
        let config = benches_core::config::Config::default().font;
        let rasterizer = Rasterizer::new(&config, 18.0, 2.0, Arc::new(|| {}));
        rasterizer
            .latest_frame
            .store(STALE_AFTER + 1, Ordering::Release);
        for (id, frame) in [(1, 0), (2, 1)] {
            rasterizer
                .jobs
                .send(Job {
                    id,
                    wanted: Arc::new(AtomicU64::new(frame)),
                    text: JobText::Character('世'),
                    style: FontStyle::default(),
                    cells: 2,
                })
                .unwrap();
        }
        let mut done = [
            rasterizer.done.recv().unwrap(),
            rasterizer.done.recv().unwrap(),
        ];
        done.sort_by_key(|result| result.id);
        assert!(done[0].skipped && !done[1].skipped);
        assert!(done[0].bitmap.is_empty());
    }

    #[test]
    fn a_pending_glyph_a_recent_build_asked_for_again_is_not_skipped() {
        let config = benches_core::config::Config::default().font;
        let rasterizer = Rasterizer::new(&config, 18.0, 2.0, Arc::new(|| {}));
        let mut atlas = Atlas::new(0);
        let key = GlyphKey {
            text: GlyphText::Character('世'),
            style: FontStyle::default(),
            cells: 2,
        };
        let (jobs, queued) = crossbeam_channel::unbounded();
        assert!(atlas.glyph(&jobs, key.clone()).is_none());
        atlas.frame = STALE_AFTER + 1;
        assert!(atlas.glyph(&jobs, key).is_none());
        rasterizer
            .latest_frame
            .store(atlas.frame, Ordering::Release);
        rasterizer.jobs.send(queued.recv().unwrap()).unwrap();
        assert!(!rasterizer.done.recv().unwrap().skipped);
    }

    #[test]
    fn a_skipped_glyph_is_requested_again() {
        let (jobs, queued) = crossbeam_channel::unbounded();
        let mut atlas = Atlas::new(0);
        let key = GlyphKey {
            text: GlyphText::Character('世'),
            style: FontStyle::default(),
            cells: 2,
        };
        assert!(atlas.glyph(&jobs, key.clone()).is_none());
        atlas.skip(queued.recv().unwrap().id);
        assert!(atlas.requested.is_empty());
        assert!(atlas.glyph(&jobs, key).is_none());
        assert_eq!(queued.len(), 1);
    }

    fn fake_glyph(position: [u32; 2]) -> AtlasGlyph {
        AtlasGlyph {
            position,
            kind: GlyphKind::Coverage,
        }
    }

    fn metrics(font: &Font, padding: f32, scale: f32) -> Metrics {
        Metrics {
            cell_width: font.cell_width as u16,
            cell_height: font.cell_height as u16,
            padding,
            scale,
        }
    }

    fn quads_with(
        grid: &Grid,
        font: &Font,
        scale: f32,
        glyph: impl FnMut(GlyphKey) -> (Option<AtlasGlyph>, u64),
    ) -> Vec<Quad> {
        let mut quads = Vec::new();
        build_quads(
            grid,
            [0.0, 0.0, 800.0, 600.0],
            metrics(font, 0.0, scale),
            font,
            true,
            1.0,
            [ATLAS_SIZE; 2],
            &mut quads,
            glyph,
        );
        quads
    }

    fn quads_for(grid: &Grid, scale: f32) -> (Vec<Quad>, Font) {
        let font = Font::new(benches_font::DEFAULT_FONT_FAMILY, 18.0, scale).unwrap();
        let quads = quads_with(grid, &font, scale, |_| (Some(fake_glyph([0, 0])), 0));
        (quads, font)
    }

    #[test]
    fn only_the_default_background_takes_the_background_alpha() {
        let grid = Grid::from_vt(b"\x1b[41mred\x1b[0m plain \x1b[7minverse", 30, 2).unwrap();
        let font = Font::new(benches_font::DEFAULT_FONT_FAMILY, 18.0, 2.0).unwrap();
        let mut quads = Vec::new();
        build_quads(
            &grid,
            [0.0, 0.0, 800.0, 600.0],
            metrics(&font, 0.0, 2.0),
            &font,
            true,
            0.5,
            [ATLAS_SIZE; 2],
            &mut quads,
            |_| (Some(fake_glyph([0, 0])), 0),
        );
        let mut solids = quads.iter().filter(|quad| quad.mode == MODE_SOLID);
        assert_eq!(solids.next().map(|quad| quad.color[3]), Some(0.5));
        let alphas: Vec<f32> = solids.map(|quad| quad.color[3]).collect();
        assert!(alphas.len() >= 2, "{alphas:?}");
        assert!(alphas.iter().all(|&alpha| alpha == 1.0), "{alphas:?}");
    }

    /// `cargo test --release -- --ignored rebuild_cost --nocapture`
    #[test]
    #[ignore]
    fn rebuild_cost() {
        let (cols, rows) = (250u16, 70u16);
        let mut bytes = Vec::new();
        for row in 0..rows {
            bytes.extend_from_slice(format!("\x1b[{};1H", row + 1).as_bytes());
            let line = format!(
                "\x1b[3{}m-rw-r--r-- \x1b[1;3{}m{:>4}\x1b[0m garth staff \x1b[4{};30m{:>8}\x1b[0m Nov 12 \x1b[4mfile_{row}.rs\x1b[0m != -> => src/render.rs fn build_quads(grid: &Grid) {{ let x = a >= b; }} // 0123456789 \x1b[7mrev\x1b[0m",
                row % 7 + 1,
                row % 6 + 1,
                row,
                row % 6 + 1,
                u32::from(row) * 977,
            );
            bytes.extend_from_slice(line.as_bytes());
            bytes.extend_from_slice(line.as_bytes());
        }
        let grid = Grid::from_vt(&bytes, cols, rows).unwrap();
        let font = Font::new(benches_font::DEFAULT_FONT_FAMILY, 18.0, 2.0).unwrap();
        let metrics = metrics(&font, 0.0, 2.0);
        let mut atlas = HashMap::new();
        let mut quads = Vec::new();
        let mut run = |quads: &mut Vec<Quad>| {
            build_quads(
                &grid,
                [0.0, 0.0, 4000.0, 2000.0],
                metrics,
                &font,
                true,
                1.0,
                [ATLAS_SIZE; 2],
                quads,
                |key| {
                    let next = atlas.len() as u32;
                    let glyph = *atlas
                        .entry(key)
                        .or_insert_with(|| fake_glyph([next % 64, next / 64]));
                    (Some(glyph), 0)
                },
            );
        };
        run(&mut quads);
        let iterations = 200;
        let start = std::time::Instant::now();
        for _ in 0..iterations {
            run(&mut quads);
        }
        let per = start.elapsed() / iterations;
        println!("{cols}x{rows} full rebuild: {per:?}, {} quads", quads.len());
    }

    /// `cargo test --release -- --ignored atlas_waste --nocapture`
    #[test]
    #[ignore]
    fn atlas_waste() {
        let font = Font::new(benches_font::DEFAULT_FONT_FAMILY, 18.0, 2.0).unwrap();
        let range = |from: u32, to: u32| {
            (from..to)
                .filter_map(char::from_u32)
                .map(String::from)
                .collect::<Vec<_>>()
        };
        let icons = "\u{e0a0}\u{f015}\u{f07b}\u{f121}\u{e725}\u{f09b}\u{f408}\u{e62b}\u{f489}\u{f0e7}\u{e606}\u{e7a8}\u{f023}\u{f00c}\u{f06a}"
            .chars()
            .map(String::from)
            .collect();
        let emoji = [
            "\u{1f600}",
            "\u{1f680}",
            "\u{2705}",
            "\u{1f389}",
            "\u{1f525}",
            "\u{1f44d}",
            "\u{1f4a1}",
            "\u{26a0}\u{fe0f}",
        ]
        .map(String::from)
        .to_vec();
        let sets: [(&str, Vec<String>, u32); 7] = [
            ("ascii", range(0x20, 0x7f), 1),
            ("cjk", range(0x4e00, 0x4e00 + 300), 2),
            ("box+block", range(0x2500, 0x25a0), 1),
            ("powerline", range(0xe0b0, 0xe0c0), 1),
            ("nerd", icons, 1),
            ("emoji", emoji, 2),
            ("arrows", range(0x2190, 0x21a0), 1),
        ];
        let (cell_width, cell_height) = (font.cell_width as usize, font.cell_height as usize);
        println!("cell {cell_width}x{cell_height}");
        // Pixels per kind: [whole cell, bounding box], each with the 1 px gap.
        let mut total = [[0usize; 2]; 2];
        let mut counts = [0usize; 2];
        println!("set          n coverage colour  bbox/cell");
        for (name, texts, cells) in &sets {
            let mut out = Vec::new();
            let (mut n, mut colour, mut bbox_sum, mut cell_sum) = (0, 0, 0, 0);
            for text in texts {
                let Some(kind) = font.rasterize(text, FontStyle::default(), *cells, &mut out)
                else {
                    continue;
                };
                let width = cell_width * *cells as usize;
                let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, cell_height, 0, 0);
                for (index, pixel) in out.as_chunks::<4>().0.iter().enumerate() {
                    if pixel[3] != 0 {
                        let (x, y) = (index % width, index / width);
                        min_x = min_x.min(x);
                        max_x = max_x.max(x);
                        min_y = min_y.min(y);
                        max_y = max_y.max(y);
                    }
                }
                let bbox = if max_x >= min_x {
                    (max_x - min_x + 2) * (max_y - min_y + 2)
                } else {
                    0
                };
                let cell = (width + 1) * (cell_height + 1);
                let slot = usize::from(kind == GlyphKind::Color);
                n += 1;
                colour += slot;
                bbox_sum += bbox;
                cell_sum += cell;
                total[slot][0] += cell;
                total[slot][1] += bbox;
                counts[slot] += 1;
            }
            println!(
                "{name:<10} {n:>4} {:>8} {colour:>6}  {:.0}% ({} / {} px)",
                n - colour,
                100.0 * bbox_sum as f64 / cell_sum as f64,
                bbox_sum / n.max(1),
                cell_sum / n.max(1)
            );
        }
        let [coverage, colour] = total;
        let glyphs = counts[0] + counts[1];
        println!(
            "glyphs {glyphs}: {} coverage, {} colour",
            counts[0], counts[1]
        );
        let options = [
            ("(i)   whole-cell RGBA", 4 * (coverage[0] + colour[0])),
            ("(ii)  whole-cell R8+RGBA", coverage[0] + 4 * colour[0]),
            ("(iii) bbox RGBA", 4 * (coverage[1] + colour[1])),
            ("(iv)  bbox R8+RGBA", coverage[1] + 4 * colour[1]),
        ];
        for (name, bytes) in options {
            let per_glyph = bytes as f64 / glyphs as f64;
            println!(
                "{name:<26} {bytes:>9} B {per_glyph:>7.0} B/glyph  cap@2048 {:>6.0}  cap@4096 {:>6.0}  (at the RGBA atlas's memory)",
                4.0 * 2048.0 * 2048.0 / per_glyph,
                4.0 * 4096.0 * 4096.0 / per_glyph,
            );
        }
    }

    /// The run cells `build_quads` asks the atlas for, as `(run, index)`.
    fn shaped_keys(bytes: &[u8], features: &[&str]) -> Vec<(String, i32)> {
        shaped_keys_in(bytes, 8, features)
    }

    fn shaped_keys_in(bytes: &[u8], cols: u16, features: &[&str]) -> Vec<(String, i32)> {
        shaped_keys_with(bytes, cols, features, true)
    }

    fn shaped_keys_with(
        bytes: &[u8],
        cols: u16,
        features: &[&str],
        break_at_cursor: bool,
    ) -> Vec<(String, i32)> {
        let features: Vec<String> = features
            .iter()
            .map(|feature| (*feature).to_owned())
            .collect();
        let mut font = Font::with_symbols(
            benches_font::DEFAULT_FONT_FAMILY,
            18.0,
            2.0,
            None,
            &[],
            &features,
        )
        .unwrap();
        font.break_runs_at_cursor = break_at_cursor;
        let grid = Grid::from_vt(bytes, cols, 2).unwrap();
        let mut keys = Vec::new();
        quads_with(&grid, &font, 2.0, |key| {
            if let GlyphText::Shaped(cell) = key.text
                && cell.ink == Ink::All
            {
                keys.push((cell.run.to_string(), cell.index));
            }
            (Some(fake_glyph([0, 0])), 0)
        });
        keys
    }

    #[test]
    fn a_ligature_asks_for_its_cells_shaped_with_their_neighbours() {
        let keys = shaped_keys(b"a != b\x1b[2;1H", &[]);
        assert_eq!(keys, [("a != b".to_owned(), 2), ("a != b".to_owned(), 3)]);
        assert!(shaped_keys(b"a != b\x1b[2;1H", &["-liga"]).is_empty());
    }

    /// Where the row's spilled ink is drawn, by column, and in which colour.
    fn spills(bytes: &[u8], cols: u16) -> Vec<(usize, [f32; 4])> {
        let font = Font::new(benches_font::DEFAULT_FONT_FAMILY, 18.0, 2.0).unwrap();
        let grid = Grid::from_vt(bytes, cols, 2).unwrap();
        let quads = quads_with(&grid, &font, 2.0, |key| {
            let spilled = matches!(key.text, GlyphText::Shaped(cell) if cell.ink == Ink::Spilled);
            (spilled.then(|| fake_glyph([0, 0])), 0)
        });
        quads
            .iter()
            .filter(|quad| quad.mode == MODE_COVERAGE)
            .map(|quad| {
                let column = quad.rect[0] / font.cell_width as f32;
                (column.round() as usize, quad.color)
            })
            .collect()
    }

    #[test]
    fn a_letter_reaching_out_of_its_cell_is_drawn_over_the_next_in_its_own_colour() {
        let columns = |bytes: &[u8]| -> Vec<usize> {
            spills(bytes, 12)
                .into_iter()
                .map(|(column, _)| column)
                .collect()
        };
        assert_eq!(columns(b"both modes\x1b[2;1H"), [4]);
        assert_eq!(columns(b"\x1b[3mof\x1b[0m\x1b[2;1H"), [2]);
        assert_eq!(columns(b"\x1b[3mf\x1b[0mx\x1b[2;1H"), [1]);
        let red = spills(b"\x1b[3;38;2;255;0;0mf\x1b[0mx\x1b[2;1H", 12);
        assert_eq!(red, [(1, color([255, 0, 0], 1.0, true))]);
    }

    #[test]
    fn ink_past_either_end_of_a_row_is_not_drawn_on_another_row() {
        assert!(spills(b"\x1b[3mof\x1b[0m\x1b[2;1H", 2).is_empty());
        assert!(spills(b"\r\n\x1b[3mA\x1b[0m\x1b[1;1H", 4).is_empty());
    }

    #[test]
    fn the_cursor_breaks_a_ligature() {
        assert!(shaped_keys(b"a != b\x1b[1;3H", &[]).is_empty());
        assert!(shaped_keys(b"a != b\x1b[1;4H", &[]).is_empty());
    }

    #[test]
    fn a_ligature_inside_a_long_token_still_shapes() {
        // The cells at 15 and 16 once fell either side of a fixed chunk boundary.
        let token = b"abcdeghjklmnoqr!=uvwxyz";
        let keys = shaped_keys_in(token, 40, &[]);
        let run = String::from_utf8_lossy(token).into_owned();
        assert!(keys.contains(&(run.clone(), 15)) && keys.contains(&(run, 16)));
    }

    #[test]
    fn non_ascii_cells_join_a_run_and_are_indexed_by_cell() {
        let keys = shaped_keys("→é!=".as_bytes(), &[]);
        for index in [2, 3] {
            assert!(keys.contains(&("→é!=".to_owned(), index)), "{keys:?}");
        }
    }

    #[test]
    fn a_style_change_breaks_a_ligature_but_a_background_change_does_not() {
        assert!(shaped_keys(b"\x1b[31m!\x1b[32m=\x1b[0m\x1b[2;1H", &[]).is_empty());
        assert!(shaped_keys(b"\x1b[4m!\x1b[4:3m=\x1b[0m\x1b[2;1H", &[]).is_empty());
        assert!(shaped_keys(b"\x1b[9m!\x1b[0m=\x1b[2;1H", &[]).is_empty());
        assert_eq!(
            shaped_keys(b"\x1b[41m!\x1b[42m=\x1b[0m\x1b[2;1H", &[]).len(),
            2
        );
    }

    #[test]
    fn fl_fi_and_st_are_never_shaped_together() {
        let font = Font::new(benches_font::DEFAULT_FONT_FAMILY, 18.0, 2.0).unwrap();
        let grid = Grid::from_vt(b"flfist", 8, 1).unwrap();
        let mut text = String::new();
        let ends: Vec<usize> = (0..6)
            .step_by(2)
            .map(|start| find_run(&grid, start, text_end(&grid, start), None, &font, &mut text).end)
            .collect();
        assert_eq!(ends, [1, 3, 5]);
    }

    #[test]
    fn a_constrained_glyph_spills_only_into_a_blank_cell_after_a_non_icon() {
        let widths = |text: &str| -> Vec<u32> {
            let grid = Grid::from_vt(text.as_bytes(), 4, 1).unwrap();
            (0..4)
                .filter_map(|index| {
                    glyph_key(&grid, index, &grid.cells[index]).map(|key| key.cells)
                })
                .collect()
        };
        assert_eq!(widths("a\u{E0C6} "), [1, 2]);
        assert_eq!(widths("a\u{E0C6}b"), [1, 1, 1]);
        assert_eq!(widths("\u{F432}\u{E0C6} "), [1, 1]);
        assert_eq!(widths("abc\u{E0C6}"), [1, 1, 1, 1]);
        assert_eq!(widths("\u{E0B0} "), [1]);
        assert_eq!(widths("\u{F5D0} "), [1]);
        assert_eq!(widths("\u{F60D} "), [1]);
        assert_eq!(widths("\u{F418} "), [2]);
        assert_eq!(widths("\u{F418}b"), [1, 1]);
        assert_eq!(widths("\u{F418}\u{F07B} "), [1, 1]);
        assert_eq!(widths("\u{4E16} "), [2]);
    }

    #[test]
    fn a_symbol_spills_as_ghostty_does() {
        let widths = |text: &str| -> Vec<u32> {
            let grid = Grid::from_vt(text.as_bytes(), 4, 1).unwrap();
            (0..4)
                .filter_map(|index| {
                    glyph_key(&grid, index, &grid.cells[index]).map(|key| key.cells)
                })
                .collect()
        };
        assert_eq!(widths("\u{2192} "), [2]);
        assert_eq!(widths("a\u{2605} "), [1, 2]);
        assert_eq!(widths("\u{2713}b"), [1, 1]);
        assert_eq!(widths("\u{2192}\u{2192} "), [1, 1]);
        assert_eq!(widths("\u{2192}\u{F418} "), [1, 1]);
        assert_eq!(widths("\u{F418}\u{2192} "), [1, 1]);
        assert_eq!(widths("abc\u{2605}"), [1, 1, 1, 1]);
        assert_eq!(widths("\u{2500}\u{2192} "), [1, 2]);
        assert_eq!(widths("\u{E0B0}\u{2192} "), [1, 2]);
        assert_eq!(widths("\u{2500} "), [1]);
        assert_eq!(widths("\u{23FB} "), [1]);
        assert_eq!(widths("\u{1F600} "), [2]);
    }

    #[test]
    fn a_registered_glyph_replaces_the_fonts_in_the_cells_it_asked_for() {
        let mut glyphs = Glyphs::default();
        let view = "fmt=vg;vb=0,0,9,9";
        for registration in [
            format!("100000;{view};fill=nonzero,fg:M0 0H9V9z"),
            format!("100001;{view};width=2;fill=nonzero,#ff0000:M0 0H9V9z|fill=nonzero,fg:M0 0H9"),
        ] {
            receive(&mut glyphs, &format!("r;cp={registration}"));
        }
        let keys = |text: &str| -> Vec<(u32, Option<[u8; 3]>)> {
            let grid = Grid {
                glyphs: glyphs.clone(),
                ..Grid::from_vt(text.as_bytes(), 4, 1).unwrap()
            };
            (0..4)
                .filter_map(|index| {
                    let key = registered_key(&grid, index, &grid.cells[index], [1, 2, 3])?;
                    let GlyphText::Registered(registered) = key.text else {
                        return None;
                    };
                    Some((key.cells, registered.foreground))
                })
                .collect()
        };
        let foreground = Some([1, 2, 3]);
        // One cell, unlike a font's icon, as the program asked for no more.
        assert_eq!(keys("\u{100000} "), [(1, None)]);
        assert_eq!(keys("\u{100001} "), [(2, foreground)]);
        assert_eq!(keys("\u{100001}b"), [(1, foreground)]);
        assert_eq!(keys("abc\u{100001}"), [(1, foreground)]);
        assert_eq!(keys("\u{100002}"), []);
    }

    fn run_end(bytes: &[u8], start: usize) -> usize {
        let font = Font::new(benches_font::DEFAULT_FONT_FAMILY, 18.0, 2.0).unwrap();
        let grid = Grid::from_vt(bytes, 10, 1).unwrap();
        find_run(
            &grid,
            start,
            text_end(&grid, start),
            None,
            &font,
            &mut String::new(),
        )
        .end
    }

    #[test]
    fn a_run_spans_spaces_but_drops_the_trailing_ones() {
        assert_eq!(run_end(b"ab cd  ef", 0), 9);
        assert_eq!(run_end(b"ab cd   ", 0), 5);
        assert_eq!(run_end(b"ab", 0), 2);
    }

    #[test]
    fn a_run_starts_at_its_first_character_so_indentation_doesnt_matter() {
        let keys = shaped_keys(b"  a != b\x1b[2;1H", &[]);
        assert_eq!(keys, [("a != b".to_owned(), 2), ("a != b".to_owned(), 3)]);
    }

    #[test]
    fn a_selection_edge_breaks_a_ligature() {
        let font = Font::new(benches_font::DEFAULT_FONT_FAMILY, 18.0, 2.0).unwrap();
        let mut grid = Grid::from_vt(b"a != b\x1b[2;1H", 8, 2).unwrap();
        let mut cells = grid.cells.to_vec();
        cells[2].selected = true;
        grid.cells = cells.into();
        let mut keys = 0;
        quads_with(&grid, &font, 2.0, |key| {
            keys += usize::from(matches!(key.text, GlyphText::Shaped(_)));
            (Some(fake_glyph([0, 0])), 0)
        });
        assert_eq!(keys, 0);
    }

    #[test]
    fn without_shaping_break_the_cursor_leaves_a_ligature_whole() {
        let keys = shaped_keys_with(b"a != b\x1b[1;3H", 8, &[], false);
        assert_eq!(keys, [("a != b".to_owned(), 2), ("a != b".to_owned(), 3)]);
    }

    #[test]
    fn a_run_stops_at_the_end_of_a_row() {
        assert!(shaped_keys(b"      !=", &[]).is_empty());
    }

    #[test]
    fn a_wide_glyph_spans_two_cells_and_its_spacer_draws_nothing() {
        let grid = Grid::from_vt("世".as_bytes(), 4, 1).unwrap();
        let (quads, font) = quads_for(&grid, 1.0);
        let glyphs: Vec<&Quad> = quads
            .iter()
            .filter(|quad| quad.mode == MODE_COVERAGE)
            .collect();
        assert_eq!(glyphs.len(), 1);
        assert_eq!(glyphs[0].rect[2], font.cell_width as f32 * 2.0);
    }

    fn built_quads(bytes: &[u8]) -> (Vec<Quad>, Font) {
        quads_for(&Grid::from_vt(bytes, 4, 1).unwrap(), 2.0)
    }

    fn solid_lines(quads: &[Quad], font: &Font) -> usize {
        quads
            .iter()
            .filter(|quad| quad.mode == MODE_SOLID && quad.rect[3] == font.line_thickness as f32)
            .count()
    }

    #[test]
    fn straight_decorations_are_solid_lines() {
        let (single, font) = built_quads(b"\x1b[4mx");
        assert_eq!(solid_lines(&single, &font), 1);
        let (double, font) = built_quads(b"\x1b[4:2mx");
        assert_eq!(solid_lines(&double, &font), 2);
        let (strike_and_over, font) = built_quads(b"\x1b[9;53mx");
        assert_eq!(solid_lines(&strike_and_over, &font), 2);
    }

    #[test]
    fn a_curly_underline_is_a_sprite_below_its_glyph() {
        let (quads, _) = built_quads(b"\x1b[4:3mx");
        let glyphs = quads
            .iter()
            .filter(|quad| quad.mode == MODE_COVERAGE)
            .count();
        assert_eq!(glyphs, 2);
    }

    #[test]
    fn a_blank_cell_keeps_its_underline() {
        let (quads, font) = built_quads(b"\x1b[4m ");
        assert_eq!(solid_lines(&quads, &font), 1);
    }

    fn cursor_quads(grid: &Grid) -> (Vec<Quad>, Font) {
        let (quads, font) = quads_for(grid, 2.0);
        // The first quad fills the terminal; the rest before the glyph are the cursor.
        let cursor = quads
            .iter()
            .skip(1)
            .take_while(|quad| quad.mode == MODE_SOLID)
            .copied()
            .collect();
        (cursor, font)
    }

    #[test]
    fn each_cursor_style_has_its_own_shape() {
        let shape = |bytes| cursor_quads(&Grid::from_vt(bytes, 4, 1).unwrap());
        let (bar, font) = shape(b"\x1b[6 q");
        assert_eq!(bar.len(), 1);
        assert_eq!(bar[0].rect[2], font.line_thickness as f32);
        let (underline, font) = shape(b"\x1b[4 q");
        assert_eq!(underline[0].rect[3], font.line_thickness as f32);
        let (block, font) = shape(b"");
        assert_eq!(block[0].rect[3], font.cell_height as f32);
    }

    #[test]
    fn a_password_prompt_draws_a_lock_in_place_of_the_cursor() {
        let mut grid = Grid::from_vt(b"", 4, 1).unwrap();
        grid.password_input = true;
        let (lock, font) = cursor_quads(&grid);
        assert_eq!(lock.len(), 4);
        assert!(lock[0].rect[2] < font.cell_width as f32);
    }

    #[test]
    fn a_hollow_cursor_is_an_outline() {
        let mut grid = Grid::from_vt(b"", 4, 1).unwrap();
        grid.cursor_style = CursorStyle::BlockHollow;
        assert_eq!(cursor_quads(&grid).0.len(), 4);
    }

    #[test]
    fn a_block_cursor_covers_both_cells_of_a_wide_glyph() {
        let grid = Grid::from_vt("世\x1b[1;1H".as_bytes(), 4, 1).unwrap();
        let (block, font) = cursor_quads(&grid);
        assert_eq!(block[0].rect[2], 2.0 * font.cell_width as f32);
    }

    fn glyph_colour(bytes: &[u8]) -> [f32; 4] {
        let (quads, _) = built_quads(bytes);
        quads
            .iter()
            .find(|quad| quad.mode == MODE_COVERAGE)
            .unwrap()
            .color
    }

    #[test]
    fn only_a_block_cursor_recolours_the_glyph_under_it() {
        let plain = glyph_colour(b"x\x1b[1;3H");
        assert_ne!(glyph_colour(b"x\x1b[1;1H"), plain);
        assert_eq!(glyph_colour(b"x\x1b[6 q\x1b[1;1H"), plain);
    }

    #[test]
    fn the_thumb_sits_in_the_right_padding_at_the_bottom_of_the_rows() {
        let rect = [0.0, 0.0, 300.0, 200.0];
        let metrics = Metrics {
            cell_width: 10,
            cell_height: 20,
            padding: 12.0,
            scale: 2.0,
        };
        assert_eq!(
            scrollbar_thumb(&Grid::from_vt(b"hi", 20, 5).unwrap(), rect, metrics),
            None
        );
        let mut grid = Grid::from_vt("line\r\n".repeat(30).as_bytes(), 20, 5).unwrap();
        assert_eq!(scrollbar_thumb(&grid, rect, metrics), None, "hidden");
        let mut thumb = |opacity, wide| {
            if let Some(scrollbar) = &mut grid.scrollbar {
                (scrollbar.opacity, scrollbar.wide) = (opacity, wide);
            }
            scrollbar_thumb(&grid, rect, metrics).unwrap()
        };
        let [left, top, width, height] = thumb(0.5, false);
        assert!(left >= 300.0 - 12.0 && left + width <= 300.0);
        assert_eq!(top + height, 12.0 + 5.0 * 20.0);
        let [wide_left, _, wide_width, _] = thumb(1.0, true);
        assert!(wide_width > width && wide_left >= 300.0 - 12.0 && wide_left + wide_width <= 300.0);
    }

    #[test]
    fn the_thumb_contrasts_with_any_background() {
        assert_eq!(thumb_fill([0; 3], 1.0), ([255; 3], 0.4));
        assert_eq!(thumb_fill([255; 3], 1.0), ([0; 3], 0.4));
        assert_eq!(thumb_fill([0; 3], 0.5), ([255; 3], 0.2));
    }

    #[test]
    #[ignore = "benchmark: cargo test --release bench_ -- --ignored --nocapture"]
    fn bench_build_quads() {
        let mut bytes = Vec::new();
        for row in 0..60 {
            bytes.extend(
                format!(
                    "\x1b[3{}mline {row} the quick brown fox \x1b[1;4{}mjumps\x1b[0m over 世界 the lazy dog e\u{301} \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} a\u{308}o\u{308} \x1b[3mitalic {row}\x1b[0m\r\n",
                    row % 8,
                    row % 7
                )
                .as_bytes(),
            );
        }
        let grid = Grid::from_vt(&bytes, 200, 60).unwrap();
        let font = Font::new(benches_font::DEFAULT_FONT_FAMILY, 18.0, 2.0).unwrap();
        let (jobs, _queued) = crossbeam_channel::unbounded();
        let mut atlas = Atlas::new(0);
        let mut quads = Vec::new();
        let build = |atlas: &mut Atlas, quads: &mut Vec<Quad>| {
            build_quads(
                &grid,
                [0.0, 0.0, 2000.0, 1500.0],
                metrics(&font, 0.0, 2.0),
                &font,
                true,
                1.0,
                [ATLAS_SIZE; 2],
                quads,
                |key| (atlas.glyph(&jobs, key), atlas.epoch),
            );
        };
        build(&mut atlas, &mut quads);
        for (index, slot) in atlas.slots.values_mut().enumerate() {
            *slot = AtlasSlot::Ready(Some(fake_glyph([index as u32 * 16, 0])));
        }
        atlas.requested.clear();
        // The fastest batch, as other load on the machine only ever slows one down.
        let frames = 50u32;
        let fastest = (0..40)
            .map(|_| {
                let start = std::time::Instant::now();
                for _ in 0..frames {
                    build(&mut atlas, &mut quads);
                }
                start.elapsed() / frames
            })
            .min()
            .unwrap_or_default();
        println!(
            "build_quads 200x60: {} ns/frame, {} quads, {} clusters",
            fastest.as_nanos(),
            quads.len(),
            grid.clusters.len()
        );
    }

    /// A flood: every frame brings lines the run cache hasn't seen, so most runs are shaped anew.
    #[test]
    #[ignore = "benchmark: cargo test --release bench_ -- --ignored --nocapture"]
    fn bench_shaping_flood() {
        let (cols, rows) = (150u16, 60u16);
        let grids: Vec<Grid> = (0..100)
            .map(|frame| {
                let mut bytes = Vec::new();
                for row in 0..u32::from(rows) {
                    let line = frame * u32::from(rows) + row;
                    let text = if row % 2 == 0 {
                        format!(
                            "\x1b[1;3{}m{line}\x1b[0m \x1b[38;5;{}mstaff\x1b[0m \x1b[4;44mfile-{line}.rs\x1b[0m dim \x1b[7mrev\x1b[0m 世界 é -> !=",
                            line % 8,
                            line % 256
                        )
                    } else {
                        format!("{line} the quick brown fox jumps over the lazy dog 0123456789 abcdefghij")
                    };
                    bytes.extend(format!("\x1b[{};1H{text}", row + 1).as_bytes());
                }
                Grid::from_vt(&bytes, cols, rows).unwrap()
            })
            .collect();
        let font = Font::new(benches_font::DEFAULT_FONT_FAMILY, 8.0, 2.0).unwrap();
        let mut quads = Vec::new();
        let start = std::time::Instant::now();
        for grid in &grids {
            build_quads(
                grid,
                [0.0, 0.0, 2000.0, 1500.0],
                metrics(&font, 0.0, 2.0),
                &font,
                true,
                1.0,
                [ATLAS_SIZE; 2],
                &mut quads,
                |_| (Some(fake_glyph([0, 0])), 0),
            );
        }
        println!(
            "build_quads {cols}x{rows} flood: {} us/frame",
            start.elapsed().as_micros() / grids.len() as u128
        );
    }

    fn placement(col: i32, row: i32, size: [u32; 2]) -> Placement {
        Placement {
            image: Arc::new(Image {
                id: 1,
                generation: 1,
                width: 4,
                height: 4,
                rgba: vec![0; 64],
            }),
            layer: ImageLayer::AboveText,
            col,
            row,
            offset: [0, 0],
            size,
            source: [0, 0, 4, 4],
        }
    }

    #[test]
    fn an_image_past_the_top_of_the_viewport_is_clipped_with_its_texture_coordinates() {
        let metrics = Metrics {
            cell_width: 10,
            cell_height: 20,
            padding: 0.0,
            scale: 1.0,
        };
        let area = [5.0, 7.0, 100.0, 100.0];
        // Two cells tall, starting one row above the viewport, so half of it shows.
        let quad =
            image_quad(&placement(1, -1, [20, 40]), (5.0, 7.0), metrics, area, true).unwrap();
        assert_eq!(quad.rect, [15.0, 7.0, 20.0, 20.0]);
        assert_eq!(quad.uv, [0.0, 0.5, 1.0, 0.5]);
        assert_eq!(quad.mode, MODE_IMAGE);
        let linear = image_quad(&placement(0, 0, [20, 40]), (5.0, 7.0), metrics, area, false);
        assert_eq!(linear.unwrap().mode, MODE_IMAGE_LINEAR);
        assert!(image_quad(&placement(0, -2, [20, 40]), (5.0, 7.0), metrics, area, true).is_none());
    }

    #[test]
    fn a_cropped_image_samples_only_its_source_rectangle() {
        let metrics = Metrics {
            cell_width: 10,
            cell_height: 20,
            padding: 0.0,
            scale: 1.0,
        };
        let mut cropped = placement(0, 0, [10, 20]);
        cropped.source = [2, 0, 2, 4];
        let quad = image_quad(
            &cropped,
            (0.0, 0.0),
            metrics,
            [0.0, 0.0, 100.0, 100.0],
            true,
        )
        .unwrap();
        assert_eq!(quad.uv, [0.5, 0.0, 0.5, 1.0]);
    }

    #[test]
    fn a_reset_during_a_build_leaves_no_quad_on_a_wiped_slot() {
        let grid = Grid::message("abc");
        let font = Font::new(benches_font::DEFAULT_FONT_FAMILY, 18.0, 1.0).unwrap();
        let mut slots: HashMap<GlyphKey, [u32; 2]> = HashMap::new();
        let mut epoch = 0;
        let mut quads = Vec::new();
        build_quads(
            &grid,
            [0.0, 0.0, 800.0, 600.0],
            metrics(&font, 0.0, 1.0),
            &font,
            true,
            1.0,
            [ATLAS_SIZE; 2],
            &mut quads,
            |key| {
                if !slots.contains_key(&key) {
                    if slots.len() == 2 && epoch == 0 {
                        slots.clear();
                        epoch = 1;
                    }
                    let position = [slots.len() as u32 * 16, 0];
                    slots.insert(key.clone(), position);
                }
                (slots.get(&key).copied().map(fake_glyph), epoch)
            },
        );
        let glyph_positions: Vec<[u32; 2]> = quads
            .iter()
            .filter(|quad| quad.uv[2] != 0.0)
            .map(|quad| [quad.uv[0].to_bits(), quad.uv[1].to_bits()])
            .collect();
        assert_eq!(glyph_positions.len(), 3);
        assert_eq!(glyph_positions.iter().collect::<HashSet<_>>().len(), 3);
    }
}
