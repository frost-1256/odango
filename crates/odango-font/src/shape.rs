//! Shaping with the font's OpenType rules: ligatures and contextual
//! alternates in runs of text (`=>`, `!=` in coding fonts), and grapheme
//! clusters that should become one glyph (`👩‍💻`, flags, base + marks).
//!
//! Terminal text stays on the cell grid: a run is shaped only to learn which
//! glyph each cell shows. Results are cached by text.

use std::collections::HashMap;
use std::sync::Arc;

use swash::shape::ShapeContext;
use swash::text::{Codepoint, Script};
use swash::{GlyphId, Tag, tag_from_bytes};

use crate::{FaceId, FontSet};

/// Shaped results kept before the caches are emptied.
const CACHE_LIMIT: usize = 8192;

/// A glyph of a shaped cluster, offset from the cell's pen position in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedGlyph {
    pub face: FaceId,
    pub glyph: GlyphId,
    pub x: f32,
    pub y: f32,
}

#[derive(Default)]
pub(crate) struct Shaping {
    ctx: Option<ShapeContext>,
    /// OpenType feature settings from the config (`calt`, `-liga`, `cv01=2`).
    features: Vec<(Tag, u16)>,
    /// Features beyond the default ligature ones are set, so any run may
    /// change (else runs without punctuation are not shaped).
    custom_features: bool,
    /// Does the primary face have any substitution feature at all?
    substitutes: Option<bool>,
    runs: HashMap<String, Option<Arc<[Option<GlyphId>]>>>,
    clusters: HashMap<String, Option<Arc<[PlacedGlyph]>>>,
}

impl Shaping {
    /// Glyph choices don't depend on size, but cluster offsets do.
    pub(crate) fn size_changed(&mut self) {
        self.clusters.clear();
    }
}

/// Parse feature settings: `calt` (on), `-liga` (off), `cv01=2` (value).
pub fn parse_features(specs: &[String]) -> Result<Vec<(Tag, u16)>, String> {
    specs
        .iter()
        .map(|spec| {
            let spec = spec.trim();
            let (name, value) = match spec.split_once('=') {
                Some((n, v)) => (
                    n.trim(),
                    v.trim()
                        .parse::<u16>()
                        .map_err(|_| format!("bad value in `{spec}`"))?,
                ),
                None => match spec.strip_prefix('-') {
                    Some(n) => (n, 0),
                    None => (spec.strip_prefix('+').unwrap_or(spec), 1),
                },
            };
            let bytes: [u8; 4] = name
                .as_bytes()
                .try_into()
                .map_err(|_| format!("feature `{name}` is not four letters"))?;
            Ok((tag_from_bytes(&bytes), value))
        })
        .collect()
}

/// Parse variation axis settings: `wght=450`, `slnt=-10`.
pub fn parse_variations(specs: &[String]) -> Result<Vec<(Tag, f32)>, String> {
    specs
        .iter()
        .map(|spec| {
            let (name, value) = spec
                .trim()
                .split_once('=')
                .ok_or_else(|| format!("`{spec}` is not axis=value"))?;
            let value: f32 = value
                .trim()
                .parse()
                .map_err(|_| format!("bad value in `{spec}`"))?;
            let bytes: [u8; 4] = name
                .trim()
                .as_bytes()
                .try_into()
                .map_err(|_| format!("axis `{}` is not four letters", name.trim()))?;
            Ok((tag_from_bytes(&bytes), value))
        })
        .collect()
}

/// Characters around which coding-font ligatures and alternates happen.
fn may_ligate(text: &str) -> bool {
    text.bytes().any(|b| {
        matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'/'
                | b':'
                | b';'
                | b'<'
                | b'='
                | b'>'
                | b'?'
                | b'@'
                | b'\\'
                | b'^'
                | b'|'
                | b'~'
                | b'_'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'('
                | b')'
                | b'"'
                | b'\''
                | b'`'
                | b','
        )
    })
}

impl FontSet {
    /// Set OpenType features for shaping (see [`parse_features`]).
    pub fn set_features(&mut self, features: Vec<(Tag, u16)>) {
        let defaults = [
            tag_from_bytes(b"liga"),
            tag_from_bytes(b"calt"),
            tag_from_bytes(b"clig"),
        ];
        self.shaping.custom_features = !features.iter().all(|(t, _)| defaults.contains(t));
        self.shaping.features = features;
        self.shaping.runs.clear();
        self.shaping.clusters.clear();
        self.shaping.substitutes = None;
    }

    /// Whether runs of text may change when shaped (the font has ligature
    /// features, or the config asks for features).
    pub fn has_ligatures(&mut self) -> bool {
        self.substitutes()
    }

    fn substitutes(&mut self) -> bool {
        if let Some(s) = self.shaping.substitutes {
            return s;
        }
        let interesting = [b"liga", b"calt", b"clig", b"dlig", b"rlig"].map(tag_from_bytes);
        let has = self.faces[0]
            .font()
            .features()
            .any(|f| interesting.contains(&f.tag()));
        let user = self.shaping.features.iter().any(|&(_, v)| v != 0);
        let s = has || user;
        self.shaping.substitutes = Some(s);
        s
    }

    /// The glyph each character of `text` shows in the primary face after
    /// shaping: `Some(glyph)`, or `None` for a character covered by the
    /// ligature before it. `None` overall when shaping changes nothing (use
    /// [`FontSet::lookup`]). `text` should hold only single-cell characters
    /// that the primary face has.
    pub fn shape_run(&mut self, text: &str) -> Option<Arc<[Option<GlyphId>]>> {
        if !self.substitutes() || (!self.shaping.custom_features && !may_ligate(text)) {
            return None;
        }
        if let Some(hit) = self.shaping.runs.get(text) {
            return hit.clone();
        }
        let result = self.shape_run_uncached(text);
        if self.shaping.runs.len() >= CACHE_LIMIT {
            self.shaping.runs.clear();
        }
        self.shaping.runs.insert(text.to_owned(), result.clone());
        result
    }

    fn shape_run_uncached(&mut self, text: &str) -> Option<Arc<[Option<GlyphId>]>> {
        let font = self.faces[0].font();
        let charmap = font.charmap();
        // Byte offset -> character index.
        let starts: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
        let plain: Vec<GlyphId> = text.chars().map(|c| charmap.map(c)).collect();
        let mut out: Vec<Option<GlyphId>> = plain.iter().map(|&g| Some(g)).collect();
        let ctx = self.shaping.ctx.get_or_insert_with(ShapeContext::new);
        let mut shaper = ctx
            .builder(font)
            .script(Script::Latin)
            .size(self.size_px)
            .features(self.shaping.features.iter().copied())
            .build();
        shaper.add_str(text);
        let mut ok = true;
        shaper.shape_with(|cluster| {
            let Ok(i) = starts.binary_search(&(cluster.source.start as usize)) else {
                ok = false;
                return;
            };
            let end = starts.partition_point(|&s| s < cluster.source.end as usize);
            match cluster.glyphs {
                [] => {}
                [g] => {
                    out[i] = Some(g.id);
                    // A ligature: the rest of its characters draw nothing.
                    for slot in &mut out[i + 1..end.max(i + 1)] {
                        *slot = None;
                    }
                }
                // Several glyphs for one cell: not something a grid can show.
                _ => ok = false,
            }
        });
        let changed = out.iter().zip(&plain).any(|(o, p)| *o != Some(*p));
        (ok && changed).then(|| out.into())
    }

    /// Shape a grapheme cluster (several code points in one cell) with the
    /// face that has its first character: the glyphs to draw, offset from
    /// the pen position. `None` if the face can't show all of it.
    pub fn shape_cluster(&mut self, text: &str) -> Option<Arc<[PlacedGlyph]>> {
        if let Some(hit) = self.shaping.clusters.get(text) {
            return hit.clone();
        }
        let result = self.shape_cluster_uncached(text);
        if self.shaping.clusters.len() >= CACHE_LIMIT {
            self.shaping.clusters.clear();
        }
        self.shaping
            .clusters
            .insert(text.to_owned(), result.clone());
        result
    }

    fn shape_cluster_uncached(&mut self, text: &str) -> Option<Arc<[PlacedGlyph]>> {
        let first = text.chars().next()?;
        let (face, _) = if text.contains('\u{FE0F}') {
            self.lookup_emoji(first)?
        } else {
            self.lookup(first)?
        };
        let script = text
            .chars()
            .map(|c| c.script())
            .find(|s| !matches!(s, Script::Common | Script::Inherited | Script::Unknown))
            .unwrap_or(Script::Latin);
        let font = self.faces[face as usize].font();
        let ctx = self.shaping.ctx.get_or_insert_with(ShapeContext::new);
        let mut shaper = ctx
            .builder(font)
            .script(script)
            .size(self.size_px)
            .features(self.shaping.features.iter().copied())
            .build();
        shaper.add_str(text);
        let mut glyphs = Vec::new();
        let mut pen = 0.0;
        let mut missing = false;
        shaper.shape_with(|cluster| {
            for g in cluster.glyphs {
                missing |= g.id == 0;
                glyphs.push(PlacedGlyph {
                    face,
                    glyph: g.id,
                    x: pen + g.x,
                    y: g.y,
                });
                pen += g.advance;
            }
        });
        (!missing && !glyphs.is_empty()).then(|| glyphs.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_specs() {
        let f = parse_features(&["calt".into(), "-liga".into(), "cv01=2".into()]).unwrap();
        assert_eq!(
            f,
            [
                (tag_from_bytes(b"calt"), 1),
                (tag_from_bytes(b"liga"), 0),
                (tag_from_bytes(b"cv01"), 2)
            ]
        );
        assert!(parse_features(&["ligature".into()]).is_err());
        assert!(parse_features(&["ss01=x".into()]).is_err());
    }

    /// `ODANGO_TEST_LIGATURE_FONT=/path/to/FiraCode-Regular.ttf`
    #[test]
    fn coding_ligatures() {
        let Some(path) = std::env::var_os("ODANGO_TEST_LIGATURE_FONT") else {
            return;
        };
        let mut fonts = FontSet::from_file(std::path::Path::new(&path), 0, 16.0).unwrap();
        let plain = fonts.lookup('=').unwrap().1;
        let shaped = fonts.shape_run("a => b != c").expect("ligatures");
        assert_eq!(shaped.len(), 11);
        // `=>` and `!=` show other glyphs than the plain characters.
        assert_ne!(shaped[2], Some(plain));
        assert!(shaped[0].is_some());
        // No punctuation: not shaped at all.
        assert!(fonts.shape_run("plain words").is_none());
        // Turned off.
        fonts.set_features(parse_features(&["-calt".into(), "-liga".into()]).unwrap());
        assert!(fonts.shape_run("a => b != c").is_none());
    }

    #[test]
    fn emoji_zwj_sequence_is_one_glyph() {
        let Ok(mut fonts) = FontSet::new("monospace", 16.0) else {
            return;
        };
        if fonts.lookup('\u{1F469}').is_none() {
            return; // no emoji font on this system
        }
        let shaped = fonts.shape_cluster("\u{1F469}\u{200D}\u{1F4BB}").unwrap();
        assert_eq!(shaped.len(), 1, "{shaped:?}");
        let flag = fonts.shape_cluster("\u{1F1EF}\u{1F1F5}").unwrap();
        assert_eq!(flag.len(), 1, "{flag:?}");
        // VS16 asks for the color glyph even when a text font has the character.
        let heart = fonts.shape_cluster("\u{2764}\u{FE0F}").unwrap();
        assert!(fonts.faces[heart[0].face as usize].is_color(), "{heart:?}");
    }

    #[test]
    fn punctuation_filter() {
        assert!(may_ligate("a => b"));
        assert!(!may_ligate("hello world 123"));
    }
}
