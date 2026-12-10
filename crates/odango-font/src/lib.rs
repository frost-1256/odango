//! Font discovery, fallback, rasterization and caching.
//!
//! Startup strategy (`docs/DESIGN.md` §4.4):
//! - Font files are memory-mapped, so only the tables and glyphs actually used
//!   are paged in.
//! - fontconfig results are cached on disk ([`cache`]); a warm start runs no
//!   `fc-match` at all. The cache is invalidated when the fontconfig setup changes.
//! - Fallback fonts are resolved lazily, only when a character is missing.
//!   Previously used fallbacks are tried before asking fontconfig again.
//! - [`FontSet::load`] does not depend on the pixel size, so it can run on a
//!   background thread while the window and GL context are created.

mod cache;
mod mmap;
mod shape;

pub use shape::{PlacedGlyph, parse_features};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::Format;
use swash::{FontRef, GlyphId};

use cache::MatchCache;
use mmap::Mmap;

/// Index of a face inside a [`FontSet`].
pub type FaceId = u16;

struct Face {
    path: PathBuf,
    index: u32,
    data: Mmap,
    offset: u32,
}

impl Face {
    /// Whether the font has color glyph tables.
    fn is_color(&self) -> bool {
        let font = self.font();
        [*b"COLR", *b"CBDT", *b"sbix"]
            .iter()
            .any(|t| font.table(u32::from_be_bytes(*t)).is_some())
    }

    fn load(path: &Path, index: u32) -> Option<Self> {
        let data = Mmap::open(path).ok()?;
        // fontconfig gives variable font instances as `instance << 16 | face`;
        // the face's default instance is used.
        let offset = swash::FontDataRef::new(&data)?
            .get((index & 0xffff) as usize)?
            .offset;
        Some(Self {
            path: path.to_owned(),
            index,
            data,
            offset,
        })
    }

    #[inline]
    fn font(&self) -> FontRef<'_> {
        FontRef::from_offset(&self.data, self.offset).expect("validated at load")
    }
}

/// Size of one terminal cell in pixels.
#[derive(Clone, Copy, Debug)]
pub struct CellMetrics {
    pub width: u32,
    pub height: u32,
    /// Distance from the top of the cell to the baseline.
    pub baseline: u32,
    pub underline_position: u32,
    pub stroke_thickness: u32,
}

/// A rasterized glyph.
pub struct RasterGlyph {
    pub width: u32,
    pub height: u32,
    /// Offset from the pen position to the left edge.
    pub left: i32,
    /// Offset from the baseline to the top edge (positive = up).
    pub top: i32,
    /// Pixels: one coverage byte each for mask glyphs, RGBA8 for color glyphs.
    pub data: Vec<u8>,
    /// Color glyph (emoji): drawn as-is instead of tinted with the foreground color.
    pub is_color: bool,
}

pub struct FontSet {
    faces: Vec<Face>,
    size_px: f32,
    metrics: CellMetrics,
    /// char -> face that has it (None = no font has it).
    lookup_cache: HashMap<char, Option<(FaceId, GlyphId)>>,
    /// Like `lookup_cache`, preferring color fonts (emoji presentation).
    emoji_cache: HashMap<char, Option<(FaceId, GlyphId)>>,
    scale: ScaleContext,
    family: String,
    cache: MatchCache,
    /// Fallback fonts from earlier runs that have not been loaded yet.
    known_fallbacks: Vec<(PathBuf, u32)>,
    shaping: shape::Shaping,
}

impl FontSet {
    /// Resolve and map the primary font for `family` (a fontconfig pattern such
    /// as `monospace`). Call [`FontSet::set_size`] before use.
    pub fn load(family: &str) -> Result<Self, String> {
        let mut cache = MatchCache::open();
        let (path, index) = match cache.primary(family) {
            Some(hit) => hit,
            None => {
                let hit =
                    fc_match(family, None).ok_or_else(|| format!("no font matches {family:?}"))?;
                cache.set_primary(family, &hit);
                hit
            }
        };
        let face = Face::load(&path, index)
            .ok_or_else(|| format!("failed to load font {}", path.display()))?;
        let known_fallbacks = cache.fallbacks().to_vec();
        let mut set = Self {
            faces: vec![face],
            size_px: 0.0,
            metrics: CellMetrics {
                width: 1,
                height: 1,
                baseline: 1,
                underline_position: 1,
                stroke_thickness: 1,
            },
            lookup_cache: HashMap::new(),
            emoji_cache: HashMap::new(),
            scale: ScaleContext::new(),
            family: family.to_owned(),
            cache,
            known_fallbacks,
            shaping: shape::Shaping::default(),
        };
        set.set_size(16.0);
        Ok(set)
    }

    /// A set whose primary font is the file at `path` (face `index`).
    pub fn from_file(path: &Path, index: u32, size_px: f32) -> Result<Self, String> {
        let face = Face::load(path, index)
            .ok_or_else(|| format!("failed to load font {}", path.display()))?;
        let mut set = Self::load("monospace")?;
        set.faces[0] = face;
        set.lookup_cache.clear();
        set.emoji_cache.clear();
        set.set_size(size_px);
        Ok(set)
    }

    /// Load and set the size in one step.
    pub fn new(family: &str, size_px: f32) -> Result<Self, String> {
        let mut set = Self::load(family)?;
        set.set_size(size_px);
        Ok(set)
    }

    /// Change the pixel size. Rasterized glyphs held by the caller become stale.
    pub fn set_size(&mut self, size_px: f32) {
        self.size_px = size_px;
        self.shaping.size_changed();
        self.metrics = cell_metrics(&self.faces[0].font(), size_px);
    }

    pub fn metrics(&self) -> CellMetrics {
        self.metrics
    }

    pub fn size_px(&self) -> f32 {
        self.size_px
    }

    /// Path of the primary font file.
    pub fn primary_path(&self) -> &Path {
        &self.faces[0].path
    }

    /// Find a face that has `c`, loading a fallback font if needed.
    pub fn lookup(&mut self, c: char) -> Option<(FaceId, GlyphId)> {
        if let Some(&hit) = self.lookup_cache.get(&c) {
            return hit;
        }
        let hit = self.lookup_uncached(c);
        self.lookup_cache.insert(c, hit);
        hit
    }

    fn lookup_uncached(&mut self, c: char) -> Option<(FaceId, GlyphId)> {
        for (i, face) in self.faces.iter().enumerate() {
            let gid = face.font().charmap().map(c);
            if gid != 0 {
                return Some((i as FaceId, gid));
            }
        }
        // Fallbacks used in earlier runs, without asking fontconfig.
        while !self.known_fallbacks.is_empty() {
            let (path, index) = self.known_fallbacks.remove(0);
            if let Some(hit) = self.add_face(&path, index, c, false) {
                return Some(hit);
            }
        }
        // Ask fontconfig for a font that covers this character.
        let (path, index) = fc_match(&self.family, Some(c))?;
        self.add_face(&path, index, c, true)
    }

    /// Like [`FontSet::lookup`], but prefers a color font, for characters
    /// followed by VS16 (emoji presentation).
    pub fn lookup_emoji(&mut self, c: char) -> Option<(FaceId, GlyphId)> {
        if let Some(&hit) = self.emoji_cache.get(&c) {
            return hit;
        }
        let in_color_face = self.faces.iter().enumerate().find_map(|(i, face)| {
            let gid = face.font().charmap().map(c);
            (gid != 0 && face.is_color()).then_some((i as FaceId, gid))
        });
        let hit = in_color_face
            .or_else(|| {
                let (path, index) = fc_match("emoji", Some(c))?;
                let hit = self.add_face(&path, index, c, true)?;
                self.faces[hit.0 as usize].is_color().then_some(hit)
            })
            .or_else(|| self.lookup(c));
        self.emoji_cache.insert(c, hit);
        hit
    }

    /// Load a face (if new) and return it when it has `c`.
    fn add_face(
        &mut self,
        path: &Path,
        index: u32,
        c: char,
        remember: bool,
    ) -> Option<(FaceId, GlyphId)> {
        if let Some(i) = self
            .faces
            .iter()
            .position(|f| f.path == path && f.index == index)
        {
            let gid = self.faces[i].font().charmap().map(c);
            return (gid != 0).then_some((i as FaceId, gid));
        }
        let face = Face::load(path, index)?;
        let gid = face.font().charmap().map(c);
        self.faces.push(face);
        if remember {
            self.cache.add_fallback(&(path.to_owned(), index));
        }
        (gid != 0).then_some(((self.faces.len() - 1) as FaceId, gid))
    }

    /// Rasterize a glyph. `bold` applies synthetic emboldening.
    pub fn rasterize(&mut self, face: FaceId, glyph: GlyphId, bold: bool) -> Option<RasterGlyph> {
        let face = &self.faces[face as usize];
        let mut scaler = self
            .scale
            .builder(face.font())
            .size(self.size_px)
            .hint(true)
            .build();
        let image = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ])
        .format(Format::Alpha)
        .embolden(if bold { self.size_px / 32.0 } else { 0.0 })
        .render(&mut scaler, glyph)?;

        let p = image.placement;
        let is_color = match image.content {
            Content::Mask => false,
            Content::Color => true,
            Content::SubpixelMask => return None,
        };
        let mut data = image.data;
        // Color glyphs are stored with premultiplied alpha. Color outlines
        // are composited that way already; bitmaps (PNG) are not.
        if is_color && matches!(image.source, Source::ColorBitmap(_)) {
            premultiply(&mut data);
        }
        Some(RasterGlyph {
            width: p.width,
            height: p.height,
            left: p.left,
            top: p.top,
            data,
            is_color,
        })
    }
}

fn premultiply(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as u16;
        if a != 255 {
            for c in &mut px[..3] {
                *c = ((*c as u16 * a + 127) / 255) as u8;
            }
        }
    }
}

fn cell_metrics(font: &FontRef<'_>, size_px: f32) -> CellMetrics {
    let m = font.metrics(&[]).scale(size_px);
    let gm = font.glyph_metrics(&[]).scale(size_px);
    let zero = font.charmap().map('0');
    let advance = if zero != 0 {
        gm.advance_width(zero)
    } else {
        size_px * 0.6
    };
    let ascent = m.ascent.round();
    let height = (m.ascent + m.descent + m.leading).round().max(1.0);
    let thickness = m.stroke_size.round().max(1.0);
    let underline = (ascent - m.underline_offset)
        .round()
        .min(height - thickness);
    CellMetrics {
        width: advance.round().max(1.0) as u32,
        height: height as u32,
        baseline: ascent as u32,
        underline_position: underline as u32,
        stroke_thickness: thickness as u32,
    }
}

/// Resolve a font with fontconfig: `(file, face index)`.
fn fc_match(family: &str, c: Option<char>) -> Option<(PathBuf, u32)> {
    let pattern = match c {
        Some(c) => format!("{family}:charset={:x}", c as u32),
        None => family.to_owned(),
    };
    let out = Command::new("fc-match")
        .args(["-f", "%{file}\n%{index}", &pattern])
        .output()
        .ok()?;
    let out = String::from_utf8(out.stdout).ok()?;
    let mut lines = out.lines();
    let path = PathBuf::from(lines.next()?);
    let index = lines.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    Some((path, index))
}
