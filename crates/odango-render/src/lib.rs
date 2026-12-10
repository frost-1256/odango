//! GPU renderer (OpenGL 3.3 / OpenGL ES 3.0 via `glow`).
//!
//! Everything (backgrounds, cursor, decorations, glyphs) is one instanced quad
//! type drawn with a single draw call per frame, plus one draw per image
//! (Kitty graphics / Sixel), each with its own texture.

mod atlas;
mod post;
mod program;
mod sprites;

use std::collections::HashMap;

use glow::HasContext;
use odango_config::{Config, Rgb};
use odango_font::{CellMetrics, FaceId, FontSet};
use odango_term::{
    COLOR_BG, COLOR_COUNT, COLOR_CURSOR, COLOR_FG, Color, CursorShape, Flags, Point, Term,
    UnderlineStyle,
};

use atlas::{GlyphAtlas, Kind};

/// Initial atlas sizes; they double when full (`atlas::MAX_SIZE`).
const MASK_ATLAS_START: u32 = 512;
const COLOR_ATLAS_START: u32 = 256;

/// Instance kinds, matched in the fragment shader.
const KIND_RECT: f32 = 0.0;
const KIND_MASK: f32 = 1.0;
const KIND_COLOR: f32 = 2.0;
/// Decorations drawn by the fragment shader; `uv` carries their parameters
/// (thickness, period, height) instead of atlas coordinates.
const KIND_CURLY: f32 = 3.0;
const KIND_DOTTED: f32 = 4.0;
const KIND_DASHED: f32 = 5.0;

/// Per-instance data: rect (x, y, w, h), uv (u0, v0, u1, v1), rgba, kind.
#[repr(C)]
#[derive(Clone, Copy)]
struct Instance {
    rect: [f32; 4],
    uv: [f32; 4],
    color: [f32; 4],
    kind: f32,
}

const INSTANCE_FLOATS: usize = 13;
const _: () = assert!(size_of::<Instance>() == INSTANCE_FLOATS * 4);

#[derive(Clone, Copy)]
struct GlyphEntry {
    uv: [f32; 4],
    width: f32,
    height: f32,
    left: f32,
    top: f32,
    is_color: bool,
}

type GlyphKey = (FaceId, u16, bool);

/// An image quad (`KIND_COLOR`) and the texture it samples.
struct ImageDraw {
    serial: u64,
    inst: Instance,
}

pub struct Renderer {
    gl: glow::Context,
    program: Option<glow::Program>,
    /// The program being linked, until [`Renderer::finish_link`].
    pending_link: Option<program::Link>,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    vbo_capacity: usize,
    mask: GlyphAtlas,
    color: GlyphAtlas,
    /// Which atlas overflowed during the last `build`.
    overflow: Option<Kind>,
    u_viewport: Option<glow::UniformLocation>,
    glyphs: HashMap<GlyphKey, Option<GlyphEntry>>,
    /// Characters drawn by `sprites` instead of the font.
    sprites: HashMap<char, Option<GlyphEntry>>,
    /// Fast path for ASCII: [bold][char] -> glyph.
    ascii: Box<[[Option<Option<GlyphEntry>>; 128]; 2]>,
    backgrounds: Vec<Instance>,
    foregrounds: Vec<Instance>,
    viewport: (u32, u32),
    /// Background of the last prepared frame (the application may change it).
    clear_color: Rgb,
    /// Opacity of the default background (`background_opacity`).
    bg_alpha: f32,
    /// Images below and above the text, in drawing order.
    images_below: Vec<ImageDraw>,
    images_above: Vec<ImageDraw>,
    /// Foreground instances that belong to panes (images above the text go
    /// after these, under overlays and labels).
    pane_fg_end: usize,
    /// Image textures by `Image::serial`, and whether this frame uses them.
    textures: HashMap<u64, (glow::Texture, bool)>,
    /// `#version` line for this GL flavor (custom shaders are compiled later).
    glsl_header: &'static str,
    /// The custom post-processing shader.
    post: Option<post::Post>,
}

/// One pane to draw: its terminal and where its cells go.
pub struct PaneView<'a> {
    pub term: &'a Term,
    /// Top-left corner of the first cell, in window pixels.
    pub x: f32,
    pub y: f32,
    /// The pane's area (cells plus any leftover pixels), filled with the
    /// pane's background when it differs from the window's.
    pub width: f32,
    pub height: f32,
    /// The pane has keyboard focus (solid cursor) and the window too.
    pub focused: bool,
    /// Cursor visibility (blinking fades it): 0 = hidden, 1 = solid.
    pub cursor_alpha: f32,
    /// Where the cursor is drawn while it glides to its cell, in pixels from
    /// the first cell; `None` = on its cell.
    pub cursor_px: Option<(f32, f32)>,
    /// Content shifted down by this many pixels (smooth scrolling); the rows
    /// it uncovers come from the scrollback / screen.
    pub scroll_px: f32,
    /// Nothing of the pane is drawn outside this rect (x, y, w, h), e.g.
    /// while the layout animates.
    pub clip: Option<[f32; 4]>,
    /// Fade the pane towards the background by this much (unfocused panes).
    pub dim: f32,
    /// IME composition text, drawn at the cursor.
    pub preedit: Option<&'a str>,
    /// The link under the pointer, underlined.
    pub hover: Hover,
    /// Search matches to highlight, in content coordinates.
    pub highlights: &'a [Highlight],
}

/// A highlighted run of cells (a search match), first to last cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Highlight {
    pub start: Point,
    pub end: Point,
    /// The selected match (drawn stronger).
    pub current: bool,
}

/// A link under the pointer: every cell of an OSC 8 link (`link`, from
/// `Term::link_id`; 0 = none) and/or a span of cells (a URL found in the
/// text), from its first to its last cell, in content coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hover {
    pub link: u32,
    pub span: Option<(Point, Point)>,
}

impl Hover {
    /// Columns of content line `line` inside `span`.
    fn span_cols(&self, line: isize, cols: usize) -> std::ops::Range<usize> {
        match self.span {
            Some((a, b)) if (a.line..=b.line).contains(&line) => {
                let from = if line == a.line { a.col } else { 0 };
                let to = if line == b.line { b.col + 1 } else { cols };
                from..to
            }
            _ => 0..0,
        }
    }
}

/// A line of UI text (tab titles), laid out on the cell grid from `x`, `y`.
pub struct Label {
    pub x: f32,
    pub y: f32,
    pub text: String,
    pub color: Rgb,
    pub bold: bool,
    /// Text past this x is cut off with "…".
    pub max_x: f32,
}

/// Everything in one frame.
#[derive(Default)]
pub struct Scene<'a> {
    pub panes: Vec<PaneView<'a>>,
    /// Window decorations (tab bar, borders) as (x, y, w, h, color), drawn
    /// under the text.
    pub rects: Vec<([f32; 4], Rgb)>,
    /// Opaque boxes drawn over the panes (dialogs), under the labels.
    pub overlays: Vec<([f32; 4], Rgb)>,
    pub labels: Vec<Label>,
}

impl Renderer {
    /// `cache_dir` holds compiled shader program binaries, which make the next
    /// start skip GLSL compilation (`None` disables the cache).
    ///
    /// # Safety
    /// `gl` must be current on this thread for the lifetime of the renderer.
    pub unsafe fn new(
        gl: glow::Context,
        gles: bool,
        cache_dir: Option<&std::path::Path>,
    ) -> Result<Self, String> {
        unsafe {
            let header = if gles {
                "#version 300 es\nprecision highp float;\n"
            } else {
                "#version 330 core\n"
            };
            // On a program-cache miss the link is only waited for at the first
            // draw ([`Renderer::finish_link`]), overlapping window surface
            // creation and glyph rasterization.
            let link = program::create(
                &gl,
                &format!("{header}{VERTEX_SHADER}"),
                &format!("{header}{FRAGMENT_SHADER}"),
                cache_dir,
            )?;

            let vao = gl.create_vertex_array()?;
            let vbo = gl.create_buffer()?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let stride = (INSTANCE_FLOATS * 4) as i32;
            for (index, (size, offset)) in
                [(4, 0), (4, 16), (4, 32), (1, 48)].into_iter().enumerate()
            {
                let index = index as u32;
                gl.enable_vertex_attrib_array(index);
                gl.vertex_attrib_pointer_f32(index, size, glow::FLOAT, false, stride, offset);
                gl.vertex_attrib_divisor(index, 1);
            }

            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let mask = GlyphAtlas::new(&gl, Kind::Mask, MASK_ATLAS_START)?;
            let color = GlyphAtlas::new(&gl, Kind::Color, COLOR_ATLAS_START)?;

            gl.enable(glow::BLEND);
            // The shader outputs premultiplied alpha.
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);

            Ok(Self {
                gl,
                program: None,
                pending_link: Some(link),
                vao,
                vbo,
                vbo_capacity: 0,
                mask,
                color,
                overflow: None,
                u_viewport: None,
                glyphs: HashMap::new(),
                sprites: HashMap::new(),
                ascii: Box::new([[None; 128]; 2]),
                backgrounds: Vec::new(),
                foregrounds: Vec::new(),
                viewport: (1, 1),
                clear_color: Rgb(0, 0, 0),
                bg_alpha: 1.0,
                images_below: Vec::new(),
                images_above: Vec::new(),
                pane_fg_end: 0,
                textures: HashMap::new(),
                glsl_header: header,
                post: None,
            })
        }
    }

    /// Use `source` (Shadertoy-style `mainImage`, see `post.rs`) to post-process
    /// every frame; `None` turns it off. On a compile error the previous
    /// shader stays and the error is the compiler's log.
    pub fn set_post_shader(&mut self, source: Option<&str>) -> Result<(), String> {
        let new = match source {
            Some(src) => Some(unsafe { post::Post::new(&self.gl, self.glsl_header, src)? }),
            None => None,
        };
        if let Some(old) = std::mem::replace(&mut self.post, new) {
            unsafe { old.delete(&self.gl) };
        }
        Ok(())
    }

    /// Whether a custom shader post-processes the frames.
    pub fn has_post_shader(&self) -> bool {
        self.post.is_some()
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.viewport = (width.max(1), height.max(1));
        unsafe { self.gl.viewport(0, 0, width as i32, height as i32) };
    }

    /// Forget all cached glyphs (e.g. after the font changed).
    pub fn clear_glyph_cache(&mut self) {
        self.mask.clear();
        self.color.clear();
        self.glyphs.clear();
        self.sprites.clear();
        self.ascii.iter_mut().for_each(|t| t.fill(None));
    }

    /// Build the frame. Call while holding the terminal locks, then release
    /// them and call [`Renderer::render`].
    pub fn prepare(&mut self, scene: &Scene, fonts: &mut FontSet, config: &Config) {
        // If an atlas fills up mid-frame, grow it and start the frame over.
        for _ in 0..4 {
            if self.build(scene, fonts, config) {
                return;
            }
            match self.overflow.take() {
                Some(Kind::Mask) => self.mask.grow_and_clear(&self.gl),
                Some(Kind::Color) => self.color.grow_and_clear(&self.gl),
                None => {}
            }
            self.clear_glyph_cache();
        }
    }

    /// Returns false when the atlas overflowed.
    fn build(&mut self, scene: &Scene, fonts: &mut FontSet, config: &Config) -> bool {
        self.backgrounds.clear();
        self.foregrounds.clear();
        self.images_below.clear();
        self.images_above.clear();
        for used in self.textures.values_mut() {
            used.1 = false;
        }
        self.bg_alpha = config.background_opacity;
        // A lone pane colors the whole window (padding included) with its
        // background, which the application may have changed (OSC 11).
        self.clear_color = match scene.panes.as_slice() {
            [only] => ColorTable::new(only.term, config).table[COLOR_BG],
            _ => config.palette.background,
        };
        for &(r, color) in &scene.rects {
            let a = self.bg_alpha;
            self.backgrounds
                .push(rect_a(r[0], r[1], r[2], r[3], color, a));
        }
        for pane in &scene.panes {
            if !self.build_pane(pane, fonts, config) {
                return false;
            }
        }
        self.pane_fg_end = self.foregrounds.len();
        for &(r, color) in &scene.overlays {
            self.foregrounds.push(rect(r[0], r[1], r[2], r[3], color));
        }
        for label in &scene.labels {
            if !self.push_label(fonts, label) {
                return false;
            }
        }
        true
    }

    /// Returns false when the atlas overflowed.
    fn build_pane(&mut self, pane: &PaneView, fonts: &mut FontSet, config: &Config) -> bool {
        let term = pane.term;
        let colors = ColorTable::new(term, config);
        let palette = &config.palette;
        let m = fonts.metrics();
        let (cw, ch) = (m.width as f32, m.height as f32);
        let (ox, oy) = (pane.x, pane.y);
        let (bg_start, fg_start) = (self.backgrounds.len(), self.foregrounds.len());
        let default_bg = colors.table[COLOR_BG];
        if default_bg != self.clear_color || pane.clip.is_some() {
            let a = self.bg_alpha;
            self.backgrounds
                .push(rect_a(ox, oy, pane.width, pane.height, default_bg, a));
        }
        let cursor_color = colors.table[COLOR_CURSOR];
        let selection = term.selection_spans();

        let cursor = term.cursor();
        let modes = term.modes();
        let blink = modes.cursor_blink || config.cursor_blink;
        let cursor_alpha = if blink && pane.focused {
            pane.cursor_alpha
        } else {
            1.0
        };
        let show_cursor = modes.cursor_visible && term.display_offset() == 0 && cursor_alpha > 0.0;
        // A solid cursor on its cell is drawn with the cells (a block inverts
        // the cell); a moving or fading one separately, over the backgrounds.
        let cursor_in_cell = show_cursor && pane.cursor_px.is_none() && cursor_alpha >= 1.0;
        let block_cursor =
            cursor_in_cell && pane.focused && modes.cursor_shape == CursorShape::Block;

        let top = -(term.display_offset() as isize);
        let bottom = top + term.rows() as isize - 1;
        let highlights: Vec<&Highlight> = pane
            .highlights
            .iter()
            .filter(|h| h.end.line >= top && h.start.line <= bottom)
            .collect();
        let match_bg = mix_rgb(palette.background, palette.ansi[3], 0.35);
        let mut row_highlights: Vec<(std::ops::Range<usize>, bool)> = Vec::new();
        let ligatures = fonts.has_ligatures();
        let mut run_glyphs: Vec<Option<Option<u16>>> = Vec::new();
        let mut run_text = String::new();
        // Smooth scrolling uncovers rows above or below the screen.
        let rows = term.rows() as isize;
        let extra_above = (pane.scroll_px / ch).ceil().max(0.0) as isize;
        let extra_below = (-pane.scroll_px / ch).ceil().max(0.0) as isize;
        for yi in -extra_above..rows + extra_below {
            let line = top + yi;
            let in_view = (0..rows).contains(&yi);
            let row = if in_view {
                term.visible_row(yi as usize)
            } else {
                match term.line_row(line) {
                    Some(row) => row,
                    None => continue,
                }
            };
            // Selection, cursor: only rows on screen.
            let y = if in_view { yi as usize } else { usize::MAX };
            let py = oy + yi as f32 * ch + pane.scroll_px;
            let selected = if in_view { selection.row(y) } else { None };
            if ligatures {
                shape_row(fonts, row, &mut run_glyphs, &mut run_text);
            }
            row_highlights.clear();
            for h in &highlights {
                if (h.start.line..=h.end.line).contains(&line) {
                    let from = if line == h.start.line { h.start.col } else { 0 };
                    let to = if line == h.end.line {
                        h.end.col + 1
                    } else {
                        row.cells.len()
                    };
                    row_highlights.push((from..to, h.current));
                }
            }
            let hover_cols = pane.hover.span_cols(line, row.cells.len());
            // Second half of a flag drawn across two single-width cells.
            let mut flag_half = false;
            for (x, cell) in row.cells.iter().enumerate() {
                let after_flag = std::mem::take(&mut flag_half);
                if cell.flags.contains(Flags::WIDE_SPACER) {
                    continue;
                }
                let px = ox + x as f32 * cw;
                let span = if cell.flags.contains(Flags::WIDE) {
                    2.0
                } else {
                    1.0
                };

                let (mut fg, mut bg) = colors.resolve(cell.fg, cell.bg, cell.flags);
                if let Some((_, current)) = row_highlights.iter().find(|(r, _)| r.contains(&x)) {
                    if *current {
                        bg = palette.ansi[3];
                        fg = palette.background;
                    } else {
                        bg = match_bg;
                    }
                }
                if selected.as_ref().is_some_and(|r| r.contains(&x)) {
                    bg = palette.selection_background;
                    if let Some(sfg) = palette.selection_foreground {
                        fg = sfg;
                    }
                }
                let is_cursor = cursor.y == y && cursor.x == x;
                if block_cursor && is_cursor {
                    fg = palette.cursor_text;
                    bg = cursor_color;
                }

                if bg != default_bg {
                    self.backgrounds.push(rect(px, py, cw * span, ch, bg));
                }
                if cursor_in_cell && is_cursor && !block_cursor {
                    self.push_cursor(
                        px,
                        py,
                        cw * span,
                        &m,
                        modes.cursor_shape,
                        pane.focused,
                        cursor_color,
                        1.0,
                    );
                }

                if cell.flags.contains(Flags::UNDERLINE) {
                    let color = match term.underline_color(cell) {
                        Some(c) if !(block_cursor && is_cursor) => colors.color(c),
                        _ => fg,
                    };
                    self.push_underline(cell.flags.underline_style(), px, py, cw * span, &m, color);
                } else if hover_cols.contains(&x)
                    || (pane.hover.link != 0 && term.link_id(cell) == pane.hover.link)
                {
                    self.push_underline(UnderlineStyle::Single, px, py, cw * span, &m, fg);
                }
                if cell.flags.contains(Flags::STRIKE) {
                    let t = m.stroke_thickness as f32;
                    self.foregrounds.push(rect(
                        px,
                        py + (m.baseline as f32 * 0.65).round(),
                        cw * span,
                        t,
                        fg,
                    ));
                }

                if cell.flags.contains(Flags::HIDDEN) {
                    continue;
                }
                let bold = cell.flags.contains(Flags::BOLD);
                if let Some(Some(over)) = run_glyphs.get(x).filter(|_| ligatures) {
                    // Shaped (ligature / contextual alternate); `None` = part
                    // of the ligature drawn in an earlier cell.
                    if let Some(gid) = *over {
                        match self.face_glyph(fonts, 0, gid, bold) {
                            Ok(Some(g)) => {
                                self.foregrounds
                                    .push(place_glyph(&g, px, py, cw * span, &m, fg))
                            }
                            Ok(None) => {}
                            Err(()) => return false,
                        }
                    }
                    continue;
                }
                match term.cluster(cell) {
                    None if cell.ch == ' ' => {}
                    // Outside mode 2027 each regional indicator is its own
                    // cell; a pair still shows as one flag over both.
                    None if is_regional_indicator(cell.ch) && after_flag => {}
                    None if is_regional_indicator(cell.ch)
                        && let Some(next) = row.cells.get(x + 1)
                        && is_regional_indicator(next.ch)
                        && term.cluster(next).is_none()
                        && let Some(glyphs) =
                            fonts.shape_cluster(&String::from_iter([cell.ch, next.ch])) =>
                    {
                        flag_half = true;
                        for g in glyphs.iter() {
                            match self.face_glyph(fonts, g.face, g.glyph, bold) {
                                Ok(Some(e)) => self.foregrounds.push(place_glyph(
                                    &e,
                                    px + g.x,
                                    py - g.y,
                                    cw * 2.0,
                                    &m,
                                    fg,
                                )),
                                Ok(None) => {}
                                Err(()) => return false,
                            }
                        }
                    }
                    None => {
                        if !self.push_glyph(fonts, cell.ch, bold, px, py, cw * span, &m, fg) {
                            return false;
                        }
                    }
                    Some(cluster) if let Some(glyphs) = fonts.shape_cluster(cluster) => {
                        for g in glyphs.iter() {
                            match self.face_glyph(fonts, g.face, g.glyph, bold) {
                                Ok(Some(e)) => self.foregrounds.push(place_glyph(
                                    &e,
                                    px + g.x,
                                    py - g.y,
                                    cw * span,
                                    &m,
                                    fg,
                                )),
                                Ok(None) => {}
                                Err(()) => return false,
                            }
                        }
                    }
                    Some(cluster) => {
                        // Base character, then each combining mark over it.
                        let mut chars = cluster.chars();
                        let base = chars.next().unwrap_or(' ');
                        if !self.push_glyph(fonts, base, bold, px, py, cw * span, &m, fg) {
                            return false;
                        }
                        for mark in chars {
                            if !self.push_mark(fonts, mark, bold, px, py, cw * span, &m, fg) {
                                return false;
                            }
                        }
                    }
                }
            }
        }

        if show_cursor && !cursor_in_cell {
            let wide = cursor.y < term.rows()
                && term
                    .visible_row(cursor.y)
                    .cells
                    .get(cursor.x)
                    .is_some_and(|c| c.flags.contains(Flags::WIDE));
            let (cx, cy) = pane
                .cursor_px
                .unwrap_or((cursor.x as f32 * cw, cursor.y as f32 * ch));
            self.push_cursor(
                ox + cx,
                oy + cy + pane.scroll_px,
                if wide { cw * 2.0 } else { cw },
                &m,
                modes.cursor_shape,
                pane.focused,
                cursor_color,
                cursor_alpha,
            );
        }

        if let Some(text) = pane.preedit.filter(|t| !t.is_empty()) {
            if !self.push_preedit(fonts, text, pane, &m, &colors) {
                return false;
            }
        }
        if pane.dim > 0.0 {
            self.foregrounds.push(rect_a(
                ox,
                oy,
                pane.width,
                pane.height,
                default_bg,
                pane.dim,
            ));
        }
        // Clip to the pane's clip rect, and to its cells while scrolling.
        let cells = [ox, oy, term.cols() as f32 * cw, term.rows() as f32 * ch];
        let clip = match (pane.clip, pane.scroll_px != 0.0) {
            (Some(c), true) => Some(intersect(c, cells)),
            (Some(c), false) => Some(c),
            (None, true) => Some(cells),
            (None, false) => None,
        };
        if let Some(clip) = clip {
            for inst in self.backgrounds[bg_start..]
                .iter_mut()
                .chain(&mut self.foregrounds[fg_start..])
            {
                clip_instance(inst, clip);
            }
        }
        // Images, cut to the cells (they may reach past the last row).
        let image_clip = match pane.clip {
            Some(c) => intersect(c, cells),
            None => cells,
        };
        for view in term.images() {
            let line = view.line - top;
            let [rx, ry, rw, rh] = view.rect;
            let mut inst = Instance {
                rect: [
                    ox + (view.col as f32 + rx) * cw,
                    oy + (line as f32 + ry) * ch + pane.scroll_px,
                    rw * cw,
                    rh * ch,
                ],
                uv: view.uv,
                // Above the text, dimming fades the image itself (the dim
                // overlay is drawn under it).
                color: [1.0, 1.0, 1.0, if view.z < 0 { 1.0 } else { 1.0 - pane.dim }],
                kind: KIND_COLOR,
            };
            clip_instance(&mut inst, image_clip);
            if inst.rect[2] <= 0.0 || inst.rect[3] <= 0.0 {
                continue;
            }
            if !self.image_texture(view.image) {
                continue;
            }
            let draw = ImageDraw {
                serial: view.image.serial,
                inst,
            };
            if view.z < 0 {
                self.images_below.push(draw);
            } else {
                self.images_above.push(draw);
            }
        }
        true
    }

    /// Make sure `image` has a texture; false if it cannot get one.
    fn image_texture(&mut self, image: &odango_term::Image) -> bool {
        if let Some(t) = self.textures.get_mut(&image.serial) {
            t.1 = true;
            return true;
        }
        let gl = &self.gl;
        unsafe {
            let Ok(texture) = gl.create_texture() else {
                return false;
            };
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (param, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, param, value as i32);
            }
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                image.width as i32,
                image.height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&image.rgba)),
            );
            // Back to the color atlas, which unit 1 normally holds.
            gl.bind_texture(glow::TEXTURE_2D, Some(self.color.texture));
            gl.active_texture(glow::TEXTURE0);
            self.textures.insert(image.serial, (texture, true));
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn push_cursor(
        &mut self,
        px: f32,
        py: f32,
        w: f32,
        m: &CellMetrics,
        shape: CursorShape,
        focused: bool,
        c: Rgb,
        a: f32,
    ) {
        let ch = m.height as f32;
        // Thick enough to see at any DPI.
        let t = (m.stroke_thickness as f32 * 2.0).max(2.0);
        if !focused {
            let t = m.stroke_thickness as f32;
            self.backgrounds.push(rect_a(px, py, w, t, c, a));
            self.backgrounds.push(rect_a(px, py + ch - t, w, t, c, a));
            self.backgrounds.push(rect_a(px, py, t, ch, c, a));
            self.backgrounds.push(rect_a(px + w - t, py, t, ch, c, a));
            return;
        }
        match shape {
            CursorShape::Bar => self.foregrounds.push(rect_a(px, py, t, ch, c, a)),
            CursorShape::Underline => self.foregrounds.push(rect_a(px, py + ch - t, w, t, c, a)),
            CursorShape::Block => self.backgrounds.push(rect_a(px, py, w, ch, c, a)),
        }
    }

    /// Queue the glyph for `c` with its pen at (`px`, `py`). False when the
    /// atlas overflowed.
    #[allow(clippy::too_many_arguments)]
    fn push_glyph(
        &mut self,
        fonts: &mut FontSet,
        c: char,
        bold: bool,
        px: f32,
        py: f32,
        cell_w: f32,
        m: &CellMetrics,
        fg: Rgb,
    ) -> bool {
        match self.glyph(fonts, c, bold) {
            Ok(Some(glyph)) => {
                self.foregrounds
                    .push(place_glyph(&glyph, px, py, cell_w, m, fg));
                true
            }
            Ok(None) => true,
            Err(()) => false,
        }
    }

    /// Underline of `style` under the cell(s) at `px .. px + w`.
    fn push_underline(
        &mut self,
        style: UnderlineStyle,
        px: f32,
        py: f32,
        w: f32,
        m: &CellMetrics,
        color: Rgb,
    ) {
        let t = m.stroke_thickness.max(1) as f32;
        let (ch, cw) = (m.height as f32, m.width as f32);
        let upos = (m.underline_position as f32).min(ch - t);
        let deco = |kind, y: f32, h: f32, period: f32| Instance {
            rect: [px, py + y, w, h],
            uv: [t, period, h, 0.0],
            color: to_rgba(color),
            kind,
        };
        let instance = match style {
            UnderlineStyle::None => return,
            UnderlineStyle::Single => rect(px, py + upos, w, t, color),
            UnderlineStyle::Double => {
                let top = upos.min(ch - 3.0 * t).max(0.0);
                self.foregrounds.push(rect(px, py + top, w, t, color));
                rect(px, py + top + 2.0 * t, w, t, color)
            }
            UnderlineStyle::Curly => {
                // One wave per cell, centered on the underline position.
                let h = (4.0 * t).min(ch);
                let top = (upos + t / 2.0 - h / 2.0).clamp(0.0, ch - h);
                deco(KIND_CURLY, top, h, cw)
            }
            UnderlineStyle::Dotted => deco(KIND_DOTTED, upos, t, (2.0 * t).max(4.0)),
            UnderlineStyle::Dashed => deco(KIND_DASHED, upos, t, cw),
        };
        self.foregrounds.push(instance);
    }

    /// A combining mark over the base glyph in `px .. px + cell_w`. Fonts
    /// draw marks two ways: zero-advance glyphs hanging left of the pen
    /// (negative bearing, meant to follow the base glyph), or monospace
    /// "spacing" glyphs drawn inside their own cell. Both land on the base.
    #[allow(clippy::too_many_arguments)]
    fn push_mark(
        &mut self,
        fonts: &mut FontSet,
        c: char,
        bold: bool,
        px: f32,
        py: f32,
        cell_w: f32,
        m: &CellMetrics,
        fg: Rgb,
    ) -> bool {
        match self.glyph(fonts, c, bold) {
            // Emoji sequences (skin tones, ZWJ) need shaping to compose;
            // until then the base emoji stands alone.
            Ok(Some(glyph)) if glyph.is_color => true,
            Ok(Some(glyph)) => {
                let pen = if glyph.left < 0.0 { px + cell_w } else { px };
                self.foregrounds
                    .push(place_glyph(&glyph, pen, py, 0.0, m, fg));
                true
            }
            Ok(None) => true,
            Err(()) => false,
        }
    }

    /// IME composition text over the cells starting at the cursor (wrapping
    /// to the next row at the right edge), underlined.
    fn push_preedit(
        &mut self,
        fonts: &mut FontSet,
        text: &str,
        pane: &PaneView,
        m: &CellMetrics,
        colors: &ColorTable,
    ) -> bool {
        let term = pane.term;
        use unicode_width::UnicodeWidthChar;
        let (cw, ch) = (m.width as f32, m.height as f32);
        let cols = term.cols();
        let cursor = term.cursor();
        let (mut x, mut y) = (cursor.x, cursor.y);
        let fg = colors.table[COLOR_FG];
        let bg = colors.table[COLOR_BG];
        let t = m.stroke_thickness as f32;
        for c in text.chars() {
            let w = c.width().unwrap_or(0);
            if w == 0 {
                continue;
            }
            if x + w > cols {
                x = 0;
                y += 1;
            }
            if y >= term.rows() {
                break;
            }
            let px = pane.x + x as f32 * cw;
            let py = pane.y + y as f32 * ch;
            let wpx = cw * w as f32;
            // Opaque background so the text underneath does not show through.
            self.foregrounds.push(rect(px, py, wpx, ch, bg));
            if !self.push_glyph(fonts, c, false, px, py, wpx, m, fg) {
                return false;
            }
            self.foregrounds
                .push(rect(px, py + m.underline_position as f32, wpx, t, fg));
            x += w;
        }
        true
    }

    /// UI text on the cell grid; cut with "…" at `max_x`. False when the
    /// atlas overflowed.
    fn push_label(&mut self, fonts: &mut FontSet, label: &Label) -> bool {
        use unicode_width::UnicodeWidthChar;
        let m = fonts.metrics();
        let cw = m.width as f32;
        let mut x = label.x;
        let mut chars = label.text.chars().peekable();
        while let Some(c) = chars.next() {
            let w = c.width().unwrap_or(0) as f32 * cw;
            if w == 0.0 {
                continue;
            }
            // Leave room for the ellipsis unless this is the last character.
            let room = if chars.peek().is_some() { cw } else { 0.0 };
            if x + w + room > label.max_x {
                if x + cw <= label.max_x
                    && !self.push_glyph(fonts, '…', label.bold, x, label.y, cw, &m, label.color)
                {
                    return false;
                }
                break;
            }
            if !self.push_glyph(fonts, c, label.bold, x, label.y, w, &m, label.color) {
                return false;
            }
            x += w;
        }
        true
    }

    /// Look up (rasterizing and uploading if needed) the glyph for `c`.
    /// `Err` means the atlas is full.
    fn glyph(
        &mut self,
        fonts: &mut FontSet,
        c: char,
        bold: bool,
    ) -> Result<Option<GlyphEntry>, ()> {
        if c.is_ascii()
            && let Some(hit) = self.ascii[bold as usize][c as usize]
        {
            return Ok(hit);
        }
        if !c.is_ascii()
            && let Some(entry) = self.sprite(fonts, c)
        {
            return entry;
        }
        let entry = match fonts.lookup(c) {
            None => None,
            Some((face, gid)) => self.face_glyph(fonts, face, gid, bold)?,
        };
        if c.is_ascii() {
            self.ascii[bold as usize][c as usize] = Some(entry);
        }
        Ok(entry)
    }

    /// A glyph by id (from shaping), cached like character glyphs.
    fn face_glyph(
        &mut self,
        fonts: &mut FontSet,
        face: FaceId,
        gid: u16,
        bold: bool,
    ) -> Result<Option<GlyphEntry>, ()> {
        let key = (face, gid, bold);
        if let Some(&e) = self.glyphs.get(&key) {
            return Ok(e);
        }
        let e = self.upload(fonts, face, gid, bold)?;
        self.glyphs.insert(key, e);
        Ok(e)
    }

    /// `Some` if `c` is drawn by [`sprites`] (cached like font glyphs).
    fn sprite(&mut self, fonts: &FontSet, c: char) -> Option<Result<Option<GlyphEntry>, ()>> {
        if let Some(&e) = self.sprites.get(&c) {
            return Some(Ok(e));
        }
        let m = fonts.metrics();
        let data = sprites::draw(c, m.width, m.height, m.stroke_thickness)?;
        let Some(uv) = self.mask.upload(&self.gl, m.width, m.height, &data) else {
            self.overflow = Some(Kind::Mask);
            return Some(Err(()));
        };
        // Covers the whole cell: top-left at the cell's top-left.
        let e = Some(GlyphEntry {
            uv,
            width: m.width as f32,
            height: m.height as f32,
            left: 0.0,
            top: m.baseline as f32,
            is_color: false,
        });
        self.sprites.insert(c, e);
        Some(Ok(e))
    }

    fn upload(
        &mut self,
        fonts: &mut FontSet,
        face: FaceId,
        gid: u16,
        bold: bool,
    ) -> Result<Option<GlyphEntry>, ()> {
        let Some(g) = fonts.rasterize(face, gid, bold) else {
            return Ok(None);
        };
        if g.width == 0 || g.height == 0 {
            return Ok(None);
        }
        let (atlas, kind) = if g.is_color {
            (&mut self.color, Kind::Color)
        } else {
            (&mut self.mask, Kind::Mask)
        };
        let Some(uv) = atlas.upload(&self.gl, g.width, g.height, &g.data) else {
            self.overflow = Some(kind);
            return Err(());
        };
        Ok(Some(GlyphEntry {
            uv,
            width: g.width as f32,
            height: g.height as f32,
            left: g.left as f32,
            top: g.top as f32,
            is_color: g.is_color,
        }))
    }

    /// Wait for the shader link started in [`Renderer::new`] and look up its
    /// uniforms. Called by the first [`Renderer::render`]; idempotent.
    pub fn finish_link(&mut self) -> Result<(), String> {
        if self.program.is_some() {
            return Ok(());
        }
        let Some(link) = self.pending_link.take() else {
            return Err("shader program unavailable".into());
        };
        let gl = &self.gl;
        unsafe {
            let program = link.finish(gl)?;
            self.u_viewport = gl.get_uniform_location(program, "u_viewport");
            gl.use_program(Some(program));
            gl.uniform_1_i32(gl.get_uniform_location(program, "u_mask").as_ref(), 0);
            gl.uniform_1_i32(gl.get_uniform_location(program, "u_color").as_ref(), 1);
            self.program = Some(program);
        }
        Ok(())
    }

    /// Draw the prepared frame.
    pub fn render(&mut self) -> Result<(), String> {
        self.finish_link()?;
        if let Some(post) = &mut self.post {
            unsafe { post.begin(&self.gl, self.viewport) };
        }
        let result = self.draw_frame();
        if let Some(post) = &mut self.post {
            unsafe {
                // (Core profiles need a vertex array bound for any draw.)
                self.gl.bind_vertex_array(Some(self.vao));
                post.finish(&self.gl, self.mask.texture);
            }
        }
        result
    }

    fn draw_frame(&mut self) -> Result<(), String> {
        let gl = &self.gl;
        let count = self.backgrounds.len() + self.foregrounds.len();
        unsafe {
            // Premultiplied alpha (the window may be translucent).
            let [r, g, b, _] = to_rgba(self.clear_color);
            let a = self.bg_alpha;
            gl.clear_color(r * a, g * a, b * a, a);
            gl.clear(glow::COLOR_BUFFER_BIT);
            if count == 0 {
                return Ok(());
            }

            // Textures of images no longer shown.
            self.textures.retain(|_, (texture, used)| {
                if !*used {
                    gl.delete_texture(*texture);
                }
                *used
            });
            let count = count + self.images_below.len() + self.images_above.len();

            gl.use_program(self.program);
            gl.uniform_2_f32(
                self.u_viewport.as_ref(),
                self.viewport.0 as f32,
                self.viewport.1 as f32,
            );
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.mask.texture));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.color.texture));
            gl.active_texture(glow::TEXTURE0);

            let bytes = count * size_of::<Instance>();
            if bytes > self.vbo_capacity {
                self.vbo_capacity = bytes.next_power_of_two();
                gl.buffer_data_size(
                    glow::ARRAY_BUFFER,
                    self.vbo_capacity as i32,
                    glow::STREAM_DRAW,
                );
            }
            gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, as_bytes(&self.backgrounds));
            gl.buffer_sub_data_u8_slice(
                glow::ARRAY_BUFFER,
                (self.backgrounds.len() * size_of::<Instance>()) as i32,
                as_bytes(&self.foregrounds),
            );
            if self.images_below.is_empty() && self.images_above.is_empty() {
                gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, count as i32);
                return Ok(());
            }
            // With images: backgrounds, images below the text, the panes'
            // foregrounds, images above the text, then overlays and labels.
            let (nb, nf) = (self.backgrounds.len(), self.foregrounds.len());
            let images: Vec<Instance> = self
                .images_below
                .iter()
                .chain(&self.images_above)
                .map(|d| d.inst)
                .collect();
            gl.buffer_sub_data_u8_slice(
                glow::ARRAY_BUFFER,
                ((nb + nf) * size_of::<Instance>()) as i32,
                as_bytes(&images),
            );
            self.draw_range(0, nb);
            let first_image = nb + nf;
            self.draw_images(first_image, true);
            self.draw_range(nb, self.pane_fg_end);
            self.draw_images(first_image + self.images_below.len(), false);
            self.draw_range(nb + self.pane_fg_end, nf - self.pane_fg_end);
            self.point_attributes(0);
        }
        Ok(())
    }

    /// Point the instance attributes at instance `first` of the buffer.
    unsafe fn point_attributes(&self, first: usize) {
        let stride = (INSTANCE_FLOATS * 4) as i32;
        let base = (first * size_of::<Instance>()) as i32;
        for (index, (size, offset)) in [(4, 0), (4, 16), (4, 32), (1, 48)].into_iter().enumerate() {
            unsafe {
                self.gl.vertex_attrib_pointer_f32(
                    index as u32,
                    size,
                    glow::FLOAT,
                    false,
                    stride,
                    base + offset,
                );
            }
        }
    }

    unsafe fn draw_range(&self, first: usize, count: usize) {
        if count == 0 {
            return;
        }
        unsafe {
            self.point_attributes(first);
            self.gl
                .draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, count as i32);
        }
    }

    /// One draw per image, its texture on unit 1 (where the color atlas is).
    unsafe fn draw_images(&self, first: usize, below: bool) {
        let draws = if below {
            &self.images_below
        } else {
            &self.images_above
        };
        if draws.is_empty() {
            return;
        }
        let gl = &self.gl;
        unsafe {
            gl.active_texture(glow::TEXTURE1);
            for (i, d) in draws.iter().enumerate() {
                let Some((texture, _)) = self.textures.get(&d.serial) else {
                    continue;
                };
                gl.bind_texture(glow::TEXTURE_2D, Some(*texture));
                self.draw_range(first + i, 1);
            }
            gl.bind_texture(glow::TEXTURE_2D, Some(self.color.texture));
            gl.active_texture(glow::TEXTURE0);
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            if let Some(program) = self.program {
                self.gl.delete_program(program);
            }
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_buffer(self.vbo);
            self.mask.delete(&self.gl);
            self.color.delete(&self.gl);
            for (texture, _) in self.textures.values() {
                self.gl.delete_texture(*texture);
            }
            if let Some(post) = &self.post {
                post.delete(&self.gl);
            }
        }
    }
}

fn as_bytes(instances: &[Instance]) -> &[u8] {
    // Instance is repr(C) and made of f32 only.
    unsafe { std::slice::from_raw_parts(instances.as_ptr().cast(), size_of_val(instances)) }
}

#[inline]
fn to_rgba(c: Rgb) -> [f32; 4] {
    [
        c.0 as f32 / 255.0,
        c.1 as f32 / 255.0,
        c.2 as f32 / 255.0,
        1.0,
    ]
}

#[inline]
fn rect(x: f32, y: f32, w: f32, h: f32, color: Rgb) -> Instance {
    Instance {
        rect: [x, y, w, h],
        uv: [0.0; 4],
        color: to_rgba(color),
        kind: KIND_RECT,
    }
}

/// A rect with opacity `a`.
#[inline]
fn rect_a(x: f32, y: f32, w: f32, h: f32, color: Rgb, a: f32) -> Instance {
    let mut r = rect(x, y, w, h, color);
    r.color[3] = a;
    r
}

/// The overlap of two rects (x, y, w, h); empty ones have zero size.
fn intersect(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = (a[0] + a[2]).min(b[0] + b[2]);
    let y1 = (a[1] + a[3]).min(b[1] + b[3]);
    [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
}

/// Cut an instance down to `clip`. Textured quads keep their texture in
/// place; decorations drawn by the shader are dropped when cut vertically.
fn clip_instance(inst: &mut Instance, clip: [f32; 4]) {
    let r = inst.rect;
    let c = intersect(r, clip);
    if c == r {
        return;
    }
    if c[2] <= 0.0 || c[3] <= 0.0 {
        inst.rect[2] = 0.0;
        inst.rect[3] = 0.0;
        return;
    }
    let kind = inst.kind;
    if kind == KIND_MASK || kind == KIND_COLOR {
        let [u0, v0, u1, v1] = inst.uv;
        let fx = |x: f32| u0 + (u1 - u0) * (x - r[0]) / r[2];
        let fy = |y: f32| v0 + (v1 - v0) * (y - r[1]) / r[3];
        inst.uv = [fx(c[0]), fy(c[1]), fx(c[0] + c[2]), fy(c[1] + c[3])];
    } else if kind != KIND_RECT && (c[1] != r[1] || c[3] != r[3]) {
        inst.rect[2] = 0.0;
        inst.rect[3] = 0.0;
        return;
    }
    inst.rect = c;
}

fn place_glyph(
    g: &GlyphEntry,
    px: f32,
    py: f32,
    cell_w: f32,
    m: &CellMetrics,
    fg: Rgb,
) -> Instance {
    let ch = m.height as f32;
    let (x, y, w, h) = if g.is_color && (g.height > ch || g.width > cell_w) {
        // Color bitmaps (emoji) come in a fixed strike size: fit them into the cell.
        let scale = (ch / g.height).min(cell_w / g.width);
        let (w, h) = (g.width * scale, g.height * scale);
        (px + (cell_w - w) / 2.0, py + (ch - h) / 2.0, w, h)
    } else {
        (
            px + g.left,
            py + m.baseline as f32 - g.top,
            g.width,
            g.height,
        )
    };
    Instance {
        rect: [x, y, w, h],
        uv: g.uv,
        color: to_rgba(fg),
        kind: if g.is_color { KIND_COLOR } else { KIND_MASK },
    }
}

/// The 256-color palette plus default foreground, background and cursor for
/// one frame: the configured colors with the application's overrides
/// (OSC 4 / 10 / 11 / 12) applied.
struct ColorTable {
    table: [Rgb; COLOR_COUNT],
}

impl ColorTable {
    fn new(term: &Term, config: &Config) -> Self {
        let p = &config.palette;
        let mut table = [Rgb(0, 0, 0); COLOR_COUNT];
        for (i, slot) in table.iter_mut().enumerate().take(256) {
            *slot = p.indexed(i as u8);
        }
        table[COLOR_FG] = p.foreground;
        table[COLOR_BG] = p.background;
        table[COLOR_CURSOR] = p.cursor;
        for (i, slot) in table.iter_mut().enumerate() {
            if let Some([r, g, b]) = term.color_override(i) {
                *slot = Rgb(r, g, b);
            }
        }
        Self { table }
    }

    /// A color as a foreground, without the bold / dim adjustments.
    fn color(&self, c: Color) -> Rgb {
        match c {
            Color::Default => self.table[COLOR_FG],
            Color::Indexed(i) => self.table[i as usize],
            Color::Rgb(r, g, b) => Rgb(r, g, b),
        }
    }

    fn resolve(&self, fg: Color, bg: Color, flags: Flags) -> (Rgb, Rgb) {
        let t = &self.table;
        let bold = flags.contains(Flags::BOLD);
        let mut fg = match fg {
            Color::Default => t[COLOR_FG],
            // Bold text uses the bright variant of the 8 basic colors.
            Color::Indexed(i) if bold && i < 8 => t[i as usize + 8],
            Color::Indexed(i) => t[i as usize],
            Color::Rgb(r, g, b) => Rgb(r, g, b),
        };
        let mut bg = match bg {
            Color::Default => t[COLOR_BG],
            Color::Indexed(i) => t[i as usize],
            Color::Rgb(r, g, b) => Rgb(r, g, b),
        };
        if flags.contains(Flags::DIM) {
            fg = Rgb(
                ((fg.0 as u16 * 2 + bg.0 as u16) / 3) as u8,
                ((fg.1 as u16 * 2 + bg.1 as u16) / 3) as u8,
                ((fg.2 as u16 * 2 + bg.2 as u16) / 3) as u8,
            );
        }
        if flags.contains(Flags::REVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        (fg, bg)
    }
}

const VERTEX_SHADER: &str = r#"
layout(location = 0) in vec4 a_rect;
layout(location = 1) in vec4 a_uv;
layout(location = 2) in vec4 a_color;
layout(location = 3) in float a_kind;

uniform vec2 u_viewport;

out vec2 v_uv;
out vec4 v_color;
flat out int v_kind;
// Decorations: position inside the rect and in the window, and parameters.
out vec2 v_local;
out float v_x;
flat out vec4 v_param;

void main() {
    vec2 corner = vec2(float(gl_VertexID & 1), float((gl_VertexID >> 1) & 1));
    vec2 px = a_rect.xy + corner * a_rect.zw;
    v_uv = mix(a_uv.xy, a_uv.zw, corner);
    v_color = a_color;
    v_kind = int(a_kind);
    v_local = corner * a_rect.zw;
    v_x = px.x;
    v_param = a_uv;
    vec2 ndc = px / u_viewport * 2.0 - 1.0;
    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
}
"#;

const FRAGMENT_SHADER: &str = r#"
in vec2 v_uv;
in vec4 v_color;
flat in int v_kind;
in vec2 v_local;
in float v_x;
flat in vec4 v_param;

uniform sampler2D u_mask;
uniform sampler2D u_color;

out vec4 o_color;

void main() {
    // Output is premultiplied alpha; color glyphs are stored premultiplied.
    if (v_kind == 0) {
        o_color = vec4(v_color.rgb * v_color.a, v_color.a);
    } else if (v_kind == 1) {
        float a = v_color.a * texture(u_mask, v_uv).r;
        o_color = vec4(v_color.rgb * a, a);
    } else if (v_kind == 2) {
        o_color = texture(u_color, v_uv) * v_color.a;
    } else {
        // v_param: thickness, period, rect height.
        float t = v_param.x;
        float period = v_param.y;
        float a;
        if (v_kind == 3) {
            // Curly underline: antialiased sine, distance measured across the curve.
            float h = v_param.z;
            float amp = (h - t) * 0.5;
            float k = 6.28318531 / period;
            float yc = h * 0.5 - amp * sin(v_x * k);
            float slope = amp * k * cos(v_x * k);
            float d = abs(v_local.y - yc) / sqrt(1.0 + slope * slope);
            a = clamp(t * 0.5 + 0.5 - d, 0.0, 1.0);
        } else {
            // Dotted / dashed: on for the first half of each period.
            a = mod(v_x, period) < period * 0.5 ? 1.0 : 0.0;
        }
        o_color = vec4(v_color.rgb * v_color.a * a, v_color.a * a);
    }
}
"#;

/// `a` blended towards `b` by `t`.
fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgb(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

fn is_regional_indicator(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

/// Shape the runs of plain ASCII cells in `row` (ligatures): afterwards
/// `out[x]` is `Some(glyph choice)` for cells whose glyph shaping changed.
fn shape_row(
    fonts: &mut FontSet,
    row: &odango_term::Row,
    out: &mut Vec<Option<Option<u16>>>,
    text: &mut String,
) {
    out.clear();
    out.resize(row.cells.len(), None);
    let plain = |c: &odango_term::Cell| {
        c.ch.is_ascii_graphic() || c.ch == ' ' && !c.flags.contains(Flags::WIDE_SPACER)
    };
    let end = row.occupied().min(row.cells.len());
    let mut x = 0;
    while x < end {
        if !plain(&row.cells[x]) {
            x += 1;
            continue;
        }
        let start = x;
        text.clear();
        while x < end && plain(&row.cells[x]) {
            text.push(row.cells[x].ch);
            x += 1;
        }
        if x - start < 2 {
            continue;
        }
        if let Some(glyphs) = fonts.shape_run(text) {
            for (i, g) in glyphs.iter().enumerate() {
                out[start + i] = Some(*g);
            }
        }
    }
}
