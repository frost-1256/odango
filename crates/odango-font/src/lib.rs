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

pub use shape::{PlacedGlyph, parse_features, parse_variations};
pub use swash::Tag;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Angle, Format, Transform};
use swash::{FontRef, GlyphId, Setting};

use cache::MatchCache;
use mmap::Mmap;

/// Index of a face inside a [`FontSet`].
pub type FaceId = u16;

/// Bold and / or italic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
}

impl Style {
    pub const REGULAR: Self = Self {
        bold: false,
        italic: false,
    };

    pub const fn new(bold: bool, italic: bool) -> Self {
        Self { bold, italic }
    }

    /// 0 regular, 1 bold, 2 italic, 3 bold italic.
    pub const fn index(self) -> usize {
        self.bold as usize | (self.italic as usize) << 1
    }

    fn minus(self, other: Self) -> Self {
        Self::new(self.bold && !other.bold, self.italic && !other.italic)
    }
}

/// Slant of synthetic italics.
const SYNTHETIC_SLANT_DEGREES: f32 = 12.0;

/// A face loaded for a style, once looked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Styled {
    Unresolved,
    /// The family has no such face: the regular one is synthesized.
    Missing,
    Face(FaceId),
}

struct Face {
    path: PathBuf,
    index: u32,
    data: Mmap,
    offset: u32,
    /// What the face itself is (synthesis adds the rest of a style).
    traits: Style,
    /// Variation axis values: the named instance's, then the user's.
    variations: Vec<Setting<f32>>,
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
        let font = swash::FontDataRef::new(&data)?.get((index & 0xffff) as usize)?;
        let offset = font.offset;
        // A named instance of a variable font (`Bold` of a `wght` axis).
        let mut variations = Vec::new();
        if let Some(instance) = (index >> 16)
            .checked_sub(1)
            .and_then(|i| font.instances().nth(i as usize))
        {
            for (axis, value) in font.variations().zip(instance.values()) {
                variations.push(Setting {
                    tag: axis.tag(),
                    value,
                });
            }
        }
        let attrs = font.attributes();
        let wght = variations
            .iter()
            .find(|s| s.tag == swash::tag_from_bytes(b"wght"))
            .map_or(attrs.weight().0 as f32, |s| s.value);
        let slanted = variations.iter().any(|s| {
            (s.tag == swash::tag_from_bytes(b"ital") && s.value > 0.5)
                || (s.tag == swash::tag_from_bytes(b"slnt") && s.value.abs() > 1.0)
        });
        let traits = Style::new(
            wght >= 600.0,
            slanted || attrs.style() != swash::Style::Normal,
        );
        Some(Self {
            path: path.to_owned(),
            index,
            data,
            offset,
            traits,
            variations,
        })
    }

    /// Override axis values (`font_variations`).
    fn set_user_variations(&mut self, user: &[Setting<f32>]) {
        for u in user {
            match self.variations.iter_mut().find(|s| s.tag == u.tag) {
                Some(s) => s.value = u.value,
                None => self.variations.push(*u),
            }
        }
    }

    #[inline]
    fn font(&self) -> FontRef<'_> {
        FontRef::from_offset(&self.data, self.offset).expect("validated at load")
    }
}

/// Size of one terminal cell in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// The fontconfig pattern for `family` (`Name Bold` → `Name:style=Bold`),
    /// worked out when first needed.
    pattern: Option<String>,
    cache: MatchCache,
    /// Fallback fonts from earlier runs that have not been loaded yet.
    known_fallbacks: Vec<(PathBuf, u32)>,
    shaping: shape::Shaping,
    /// Cell size multipliers (`line_height`, `cell_width`).
    adjust: (f32, f32),
    /// Pixel offsets (`adjust_*`), see [`Adjust`].
    offsets: Adjust,
    /// Faces for bold, italic and bold italic (index = `Style::index`).
    styled: [Styled; 4],
    /// `font_family_bold` / `_italic` / `_bold_italic` (else the primary
    /// family with the style asked of fontconfig).
    style_families: [Option<String>; 4],
    /// Synthesize the styles a family lacks (`font_synthetic_style`).
    synthetic: bool,
    /// `font_variations`, for the primary family's faces.
    user_variations: Vec<Setting<f32>>,
    /// Faces of the primary family (variations apply to them).
    family_faces: Vec<FaceId>,
    /// `font_codepoint_map`: characters drawn with a given family.
    codepoint_map: Vec<CodepointRule>,
    styled_cache: HashMap<(char, u8), Option<(FaceId, GlyphId)>>,
    /// Glyphs move right by this much to stay centered in widened cells.
    shift_x: i32,
}

impl FontSet {
    /// Resolve and map the primary font for `family` (a fontconfig pattern such
    /// as `monospace`). Call [`FontSet::set_size`] before use.
    pub fn load(family: &str) -> Result<Self, String> {
        let mut cache = MatchCache::open();
        let (path, index) = match cache.primary(family) {
            Some(hit) => hit,
            None => {
                let pattern = resolve_family(family).map_or(family.to_owned(), |r| r.pattern);
                let hit = fc_match(&pattern, None)
                    .ok_or_else(|| format!("no font matches {family:?}"))?;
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
            pattern: None,
            cache,
            known_fallbacks,
            shaping: shape::Shaping::default(),
            adjust: (1.0, 1.0),
            offsets: Adjust::default(),
            styled: [
                Styled::Face(0),
                Styled::Unresolved,
                Styled::Unresolved,
                Styled::Unresolved,
            ],
            style_families: Default::default(),
            synthetic: true,
            user_variations: Vec::new(),
            family_faces: vec![0],
            codepoint_map: Vec::new(),
            styled_cache: HashMap::new(),
            shift_x: 0,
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
        self.update_metrics();
    }

    /// Scale the cell: `line_height` times the font's height, `cell_width`
    /// times its advance. Glyphs stay centered. Rasterized glyphs held by
    /// the caller become stale.
    pub fn set_cell_adjust(&mut self, line_height: f32, cell_width: f32) {
        self.adjust = (line_height.clamp(0.5, 3.0), cell_width.clamp(0.5, 3.0));
        self.update_metrics();
    }

    /// Pixel adjustments of the baseline, underline and strokes.
    pub fn set_offsets(&mut self, offsets: Adjust) {
        self.offsets = offsets;
        self.update_metrics();
    }

    fn update_metrics(&mut self) {
        let base = cell_metrics(&self.faces[0].font(), self.size_px);
        let (m, shift_x) = adjust_metrics(base, self.adjust);
        self.metrics = offset_metrics(m, self.offsets);
        self.shift_x = shift_x;
    }

    /// Families for bold, italic and bold italic text (`None`: the primary
    /// family's own faces), whether to synthesize missing styles, and axis
    /// values for variable fonts (`wght=450`). Glyphs held by the caller
    /// become stale.
    pub fn set_styles(
        &mut self,
        bold: Option<&str>,
        italic: Option<&str>,
        bold_italic: Option<&str>,
        synthetic: bool,
        variations: &[(Tag, f32)],
    ) {
        let families = [
            None,
            bold.map(str::to_owned),
            italic.map(str::to_owned),
            bold_italic.map(str::to_owned),
        ];
        if families != self.style_families {
            self.style_families = families;
            self.styled[1..].fill(Styled::Unresolved);
        }
        self.synthetic = synthetic;
        let user: Vec<Setting<f32>> = variations
            .iter()
            .map(|&(tag, value)| Setting { tag, value })
            .collect();
        if user != self.user_variations {
            self.user_variations = user;
            for &i in &self.family_faces {
                self.faces[i as usize].set_user_variations(&self.user_variations);
            }
        }
        self.styled_cache.clear();
    }

    /// `font_codepoint_map`: (ranges, family) rules, first match wins.
    pub fn set_codepoint_map(&mut self, rules: Vec<(Vec<std::ops::RangeInclusive<u32>>, String)>) {
        self.codepoint_map = rules
            .into_iter()
            .map(|(ranges, family)| CodepointRule {
                ranges,
                family,
                face: None,
            })
            .collect();
        self.lookup_cache.clear();
        self.emoji_cache.clear();
        self.styled_cache.clear();
    }

    /// Whether text in `style` is drawn with the primary face (plus
    /// synthesis), so glyph ids shaped with it apply.
    pub fn uses_primary(&mut self, style: Style) -> bool {
        self.styled_face(style).is_none()
    }

    /// The face for `style`, loading it the first time.
    fn styled_face(&mut self, style: Style) -> Option<FaceId> {
        let i = style.index();
        if i == 0 {
            return None;
        }
        if self.styled[i] == Styled::Unresolved {
            self.styled[i] = self.resolve_style(style);
        }
        match self.styled[i] {
            Styled::Face(f) => Some(f),
            _ => None,
        }
    }

    fn resolve_style(&mut self, style: Style) -> Styled {
        let pattern = match &self.style_families[style.index()] {
            Some(family) => resolve_family(family).map_or(family.clone(), |r| r.pattern),
            None => {
                let family = &self.family;
                let base = self.pattern.get_or_insert_with(|| {
                    resolve_family(family).map_or(family.clone(), |r| r.pattern)
                });
                let mut p = base.clone();
                if style.bold {
                    p.push_str(":weight=bold");
                }
                if style.italic {
                    p.push_str(":slant=italic");
                }
                p
            }
        };
        let hit = match self.cache.primary(&pattern) {
            Some(hit) => hit,
            None => {
                let Some(hit) = fc_match(&pattern, None) else {
                    return Styled::Missing;
                };
                self.cache.set_primary(&pattern, &hit);
                hit
            }
        };
        let existing = self
            .faces
            .iter()
            .position(|f| f.path == hit.0 && f.index == hit.1);
        let id = match existing {
            Some(i) => i as FaceId,
            None => {
                let Some(mut face) = Face::load(&hit.0, hit.1) else {
                    return Styled::Missing;
                };
                face.set_user_variations(&self.user_variations);
                self.faces.push(face);
                (self.faces.len() - 1) as FaceId
            }
        };
        if !self.family_faces.contains(&id) {
            self.family_faces.push(id);
        }
        // fontconfig answers with the closest face; it only counts when it
        // has something of the style (an explicit family always counts).
        let traits = self.faces[id as usize].traits;
        let explicit = self.style_families[style.index()].is_some();
        if id != 0 && (explicit || (style.bold && traits.bold) || (style.italic && traits.italic)) {
            Styled::Face(id)
        } else {
            Styled::Missing
        }
    }

    /// Like [`FontSet::lookup`], for text in `style`: its own face when the
    /// family has one with the character.
    pub fn lookup_styled(&mut self, c: char, style: Style) -> Option<(FaceId, GlyphId)> {
        if style == Style::REGULAR {
            return self.lookup(c);
        }
        let key = (c, style.index() as u8);
        if let Some(&hit) = self.styled_cache.get(&key) {
            return hit;
        }
        let mapped = self.mapped(c);
        let hit = mapped
            .or_else(|| {
                // Bold italic falls back to italic, then bold faces.
                let tries: &[Style] = match (style.bold, style.italic) {
                    (true, true) => &[
                        Style::new(true, true),
                        Style::new(false, true),
                        Style::new(true, false),
                    ],
                    _ => std::slice::from_ref(&style),
                };
                tries.iter().find_map(|&s| {
                    let f = self.styled_face(s)?;
                    let gid = self.faces[f as usize].font().charmap().map(c);
                    (gid != 0).then_some((f, gid))
                })
            })
            .or_else(|| self.lookup(c));
        self.styled_cache.insert(key, hit);
        hit
    }

    /// The `font_codepoint_map` face for `c`, if a rule covers it.
    fn mapped(&mut self, c: char) -> Option<(FaceId, GlyphId)> {
        let cp = c as u32;
        let i = self
            .codepoint_map
            .iter()
            .position(|r| r.ranges.iter().any(|range| range.contains(&cp)))?;
        if self.codepoint_map[i].face.is_none() {
            let family = self.codepoint_map[i].family.clone();
            let pattern = resolve_family(&family).map_or(family, |r| r.pattern);
            let hit = self.cache.primary(&pattern).or_else(|| {
                let hit = fc_match(&pattern, None)?;
                self.cache.set_primary(&pattern, &hit);
                Some(hit)
            });
            let face = hit.and_then(|(path, index)| {
                if let Some(i) = self
                    .faces
                    .iter()
                    .position(|f| f.path == path && f.index == index)
                {
                    return Some(i as FaceId);
                }
                self.faces.push(Face::load(&path, index)?);
                Some((self.faces.len() - 1) as FaceId)
            });
            self.codepoint_map[i].face = Some(face);
        }
        let face = self.codepoint_map[i].face.flatten()?;
        let gid = self.faces[face as usize].font().charmap().map(c);
        (gid != 0).then_some((face, gid))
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
        if let Some(hit) = self.mapped(c) {
            return Some(hit);
        }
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
        let family = &self.family;
        let pattern = self
            .pattern
            .get_or_insert_with(|| resolve_family(family).map_or(family.clone(), |r| r.pattern));
        let (path, index) = fc_match(pattern, Some(c))?;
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

    /// Rasterize a glyph for text in `style`: what the face lacks of it is
    /// synthesized (emboldened, slanted) unless that is turned off.
    pub fn rasterize(&mut self, face: FaceId, glyph: GlyphId, style: Style) -> Option<RasterGlyph> {
        let face = &self.faces[face as usize];
        let synth = if self.synthetic {
            style.minus(face.traits)
        } else {
            Style::REGULAR
        };
        let mut scaler = self
            .scale
            .builder(face.font())
            .size(self.size_px)
            .hint(true)
            .variations(face.variations.iter().copied())
            .build();
        let slant = synth
            .italic
            .then(|| Transform::skew(Angle::from_degrees(SYNTHETIC_SLANT_DEGREES), Angle::ZERO));
        let image = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ])
        .format(Format::Alpha)
        .embolden(if synth.bold { self.size_px / 32.0 } else { 0.0 })
        .transform(slant)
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
            left: p.left + self.shift_x,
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

/// A `font_codepoint_map` rule.
struct CodepointRule {
    ranges: Vec<std::ops::RangeInclusive<u32>>,
    family: String,
    /// Loaded on first use (`Some(None)`: the family could not be loaded).
    face: Option<Option<FaceId>>,
}

/// Pixel adjustments of the cell metrics (`adjust_*` settings).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Adjust {
    /// Moves the text down (positive) or up.
    pub baseline: f32,
    /// Moves underlines down (positive) or up.
    pub underline_position: f32,
    /// Added to the thickness of underlines, strikethrough and box lines.
    pub stroke_thickness: f32,
}

fn offset_metrics(m: CellMetrics, a: Adjust) -> CellMetrics {
    if a == Adjust::default() {
        return m;
    }
    let h = m.height as i32;
    let thickness =
        (m.stroke_thickness as i32 + a.stroke_thickness.round() as i32).clamp(1, h.max(1));
    let baseline = (m.baseline as i32 + a.baseline.round() as i32).clamp(1, h);
    let underline = (m.underline_position as i32
        + a.baseline.round() as i32
        + a.underline_position.round() as i32)
        .clamp(0, h - thickness);
    CellMetrics {
        baseline: baseline as u32,
        underline_position: underline as u32,
        stroke_thickness: thickness as u32,
        ..m
    }
}

/// `m` scaled by (line height, cell width), and how far glyphs move right.
/// The extra height is split above and below the text.
fn adjust_metrics(m: CellMetrics, (lh, cw): (f32, f32)) -> (CellMetrics, i32) {
    if lh == 1.0 && cw == 1.0 {
        return (m, 0);
    }
    let height = (m.height as f32 * lh).round().max(1.0) as u32;
    let width = (m.width as f32 * cw).round().max(1.0) as u32;
    // Positive when taller; a shorter cell cuts into the line gap evenly.
    let dy = (height as i32 - m.height as i32) / 2;
    let move_down = |v: u32| (v as i32 + dy).clamp(0, height as i32 - 1) as u32;
    let thickness = m.stroke_thickness.min(height);
    (
        CellMetrics {
            width,
            height,
            baseline: move_down(m.baseline),
            underline_position: move_down(m.underline_position).min(height - thickness),
            stroke_thickness: thickness,
        },
        (width as i32 - m.width as i32) / 2,
    )
}

/// What a `font_family` setting resolves to.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    /// The fontconfig pattern to use.
    pub pattern: String,
    /// The family and style fontconfig picked.
    pub family: String,
    pub style: String,
    /// Whether the family exists (else fontconfig fell back to another).
    pub found: bool,
    /// Fixed width (fontconfig's `spacing` mono, dual or charcell).
    pub monospace: bool,
}

/// Resolve a `font_family` setting. Besides fontconfig patterns
/// (`monospace`, `Iosevka:weight=bold`), accepts `Family Style` as font
/// pickers show it (`HackGen Console NF Bold`), which fontconfig alone
/// would not find and silently replace with some other font.
pub fn resolve_family(family: &str) -> Option<Resolved> {
    let query = |pattern: &str| -> Option<(String, String, bool)> {
        let out = Command::new("fc-match")
            .args(["-f", "%{family}\n%{style}\n%{spacing}", pattern])
            .output()
            .ok()?;
        let out = String::from_utf8(out.stdout).ok()?;
        let mut lines = out.lines();
        let family = lines.next()?.to_owned();
        let style = lines.next().unwrap_or_default().to_owned();
        // 90 dual (CJK fonts), 100 mono, 110 charcell.
        let mono = matches!(lines.next(), Some("90" | "100" | "110"));
        Some((family, style, mono))
    };
    let has = |list: &str, name: &str| list.split(',').any(|n| n.trim().eq_ignore_ascii_case(name));
    let first = |list: &str| list.split(',').next().unwrap_or_default().trim().to_owned();
    let resolved =
        |pattern: &str, (family, style, monospace): (String, String, bool), found| Resolved {
            pattern: pattern.to_owned(),
            family: first(&family),
            style: first(&style),
            found,
            monospace,
        };
    let hit = query(family)?;
    let generic = ["monospace", "mono", "sans", "sans-serif", "serif"]
        .iter()
        .any(|g| g.eq_ignore_ascii_case(family.trim()));
    if family.contains(':') || generic || has(&hit.0, family.trim()) {
        return Some(resolved(family, hit, true));
    }
    // Move trailing words into the style: `A B Bold Italic` → `A B:style=Bold Italic`.
    let words: Vec<&str> = family.split_whitespace().collect();
    for k in 1..words.len().min(4) {
        let (base, style) = words.split_at(words.len() - k);
        let (base, style) = (base.join(" "), style.join(" "));
        let pattern = format!("{base}:style={style}");
        if let Some(h) = query(&pattern)
            && has(&h.0, &base)
        {
            return Some(resolved(&pattern, h, true));
        }
    }
    Some(resolved(family, hit, false))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_and_offsets() {
        assert_eq!(Style::REGULAR.index(), 0);
        assert_eq!(Style::new(true, true).index(), 3);
        assert_eq!(
            Style::new(true, true).minus(Style::new(true, false)),
            Style::new(false, true)
        );
        let m = CellMetrics {
            width: 10,
            height: 20,
            baseline: 15,
            underline_position: 17,
            stroke_thickness: 1,
        };
        let t = offset_metrics(
            m,
            Adjust {
                baseline: 1.0,
                underline_position: 1.0,
                stroke_thickness: 1.0,
            },
        );
        assert_eq!(
            (t.baseline, t.underline_position, t.stroke_thickness),
            (16, 18, 2)
        );
        // Never past the cell.
        let t = offset_metrics(
            m,
            Adjust {
                underline_position: 50.0,
                ..Adjust::default()
            },
        );
        assert!(t.underline_position + t.stroke_thickness <= t.height);
        assert_eq!(
            parse_variations(&["wght=450".into()]).unwrap(),
            [(swash::tag_from_bytes(b"wght"), 450.0)]
        );
        assert!(parse_variations(&["wght".into()]).is_err());
    }

    #[test]
    fn cell_adjust_keeps_text_centered() {
        let m = CellMetrics {
            width: 10,
            height: 20,
            baseline: 15,
            underline_position: 17,
            stroke_thickness: 1,
        };
        assert_eq!(adjust_metrics(m, (1.0, 1.0)), (m, 0));
        let (t, shift) = adjust_metrics(m, (1.2, 1.2));
        assert_eq!(
            (t.width, t.height, t.baseline, t.underline_position),
            (12, 24, 17, 19)
        );
        assert_eq!(shift, 1);
        let (t, _) = adjust_metrics(m, (0.5, 1.0));
        assert_eq!((t.height, t.baseline), (10, 9));
        assert!(t.underline_position + t.stroke_thickness <= t.height);
    }

    /// `Family Style` becomes a style pattern instead of another font.
    /// Uses whatever fixed-width font with a Bold style is installed.
    #[test]
    fn family_with_style() {
        let Ok(out) = Command::new("fc-list")
            .args([":spacing=mono:style=Bold", "family"])
            .output()
        else {
            return;
        };
        let list = String::from_utf8_lossy(&out.stdout).into_owned();
        let Some(family) = list
            .lines()
            .filter_map(|l| l.split(',').next())
            .map(str::trim)
            .find(|f| !f.is_empty())
        else {
            return;
        };
        let r = resolve_family(&format!("{family} Bold")).unwrap();
        assert_eq!(r.pattern, format!("{family}:style=Bold"));
        assert!(r.found);
        assert_eq!(r.family, family);
        let r = resolve_family(family).unwrap();
        assert_eq!(r.pattern, family);
        assert!(r.found && r.monospace);
        let r = resolve_family("No Such Font 4711").unwrap();
        assert!(!r.found);
    }
}
