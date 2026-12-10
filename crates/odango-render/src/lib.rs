//! GPU renderer (OpenGL 3.3 / OpenGL ES 3.0 via `glow`).
//!
//! Everything (backgrounds, cursor, decorations, glyphs) is one instanced quad
//! type drawn with a single draw call per frame.

mod atlas;
mod program;

use std::collections::HashMap;

use glow::HasContext;
use odango_config::{Config, Rgb};
use odango_font::{CellMetrics, FaceId, FontSet};
use odango_term::{Color, Flags, Term};

use atlas::{GlyphAtlas, Kind};

/// Initial atlas sizes; they double when full (`atlas::MAX_SIZE`).
const MASK_ATLAS_START: u32 = 512;
const COLOR_ATLAS_START: u32 = 256;

/// Instance kinds, matched in the fragment shader.
const KIND_RECT: f32 = 0.0;
const KIND_MASK: f32 = 1.0;
const KIND_COLOR: f32 = 2.0;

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
    /// Fast path for ASCII: [bold][char] -> glyph.
    ascii: Box<[[Option<Option<GlyphEntry>>; 128]; 2]>,
    backgrounds: Vec<Instance>,
    foregrounds: Vec<Instance>,
    viewport: (u32, u32),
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
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);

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
                ascii: Box::new([[None; 128]; 2]),
                backgrounds: Vec::new(),
                foregrounds: Vec::new(),
                viewport: (1, 1),
            })
        }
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
        self.ascii.iter_mut().for_each(|t| t.fill(None));
    }

    /// Build the frame from the terminal state. Call while holding the terminal lock,
    /// then release it and call [`Renderer::render`].
    pub fn prepare(
        &mut self,
        term: &Term,
        fonts: &mut FontSet,
        config: &Config,
        padding: f32,
        focused: bool,
    ) {
        // If an atlas fills up mid-frame, grow it and start the frame over.
        for _ in 0..4 {
            if self.build(term, fonts, config, padding, focused) {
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
    fn build(
        &mut self,
        term: &Term,
        fonts: &mut FontSet,
        config: &Config,
        padding: f32,
        focused: bool,
    ) -> bool {
        self.backgrounds.clear();
        self.foregrounds.clear();

        let palette = &config.palette;
        let m = fonts.metrics();
        let (cw, ch) = (m.width as f32, m.height as f32);
        let default_bg = palette.background;

        let cursor = term.cursor();
        let show_cursor = term.modes().cursor_visible && term.display_offset() == 0;

        for y in 0..term.rows() {
            let row = term.visible_row(y);
            let py = padding + y as f32 * ch;
            for (x, cell) in row.cells.iter().enumerate() {
                if cell.flags.contains(Flags::WIDE_SPACER) {
                    continue;
                }
                let px = padding + x as f32 * cw;
                let span = if cell.flags.contains(Flags::WIDE) {
                    2.0
                } else {
                    1.0
                };

                let (mut fg, mut bg) = resolve_colors(cell.fg, cell.bg, cell.flags, config);
                let is_cursor = show_cursor && cursor.y == y && cursor.x == x;
                if is_cursor && focused {
                    fg = palette.cursor_text;
                    bg = palette.cursor;
                }

                if bg != default_bg {
                    self.backgrounds.push(rect(px, py, cw * span, ch, bg));
                }
                if is_cursor && !focused {
                    let t = m.stroke_thickness as f32;
                    let c = palette.cursor;
                    let w = cw * span;
                    self.backgrounds.push(rect(px, py, w, t, c));
                    self.backgrounds.push(rect(px, py + ch - t, w, t, c));
                    self.backgrounds.push(rect(px, py, t, ch, c));
                    self.backgrounds.push(rect(px + w - t, py, t, ch, c));
                }

                if cell.flags.contains(Flags::UNDERLINE) {
                    let t = m.stroke_thickness as f32;
                    self.foregrounds.push(rect(
                        px,
                        py + m.underline_position as f32,
                        cw * span,
                        t,
                        fg,
                    ));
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

                if cell.ch == ' ' || cell.flags.contains(Flags::HIDDEN) {
                    continue;
                }
                let bold = cell.flags.contains(Flags::BOLD);
                let Some(glyph) = (match self.glyph(fonts, cell.ch, bold) {
                    Ok(g) => g,
                    Err(()) => return false,
                }) else {
                    continue;
                };
                self.foregrounds
                    .push(place_glyph(&glyph, px, py, cw * span, &m, fg));
            }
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
        let entry = match fonts.lookup(c) {
            None => None,
            Some((face, gid)) => {
                let key = (face, gid, bold);
                match self.glyphs.get(&key) {
                    Some(&e) => e,
                    None => {
                        let e = self.upload(fonts, face, gid, bold)?;
                        self.glyphs.insert(key, e);
                        e
                    }
                }
            }
        };
        if c.is_ascii() {
            self.ascii[bold as usize][c as usize] = Some(entry);
        }
        Ok(entry)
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
    pub fn render(&mut self, background: Rgb) -> Result<(), String> {
        self.finish_link()?;
        let gl = &self.gl;
        let count = self.backgrounds.len() + self.foregrounds.len();
        unsafe {
            let [r, g, b, _] = to_rgba(background);
            gl.clear_color(r, g, b, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            if count == 0 {
                return Ok(());
            }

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
            gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, count as i32);
        }
        Ok(())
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

fn resolve_colors(fg: Color, bg: Color, flags: Flags, config: &Config) -> (Rgb, Rgb) {
    let p = &config.palette;
    let bold = flags.contains(Flags::BOLD);
    let mut fg = match fg {
        Color::Default => p.foreground,
        // Bold text uses the bright variant of the 8 basic colors.
        Color::Indexed(i) if bold && i < 8 => p.ansi[i as usize + 8],
        Color::Indexed(i) => p.indexed(i),
        Color::Rgb(r, g, b) => Rgb(r, g, b),
    };
    let mut bg = match bg {
        Color::Default => p.background,
        Color::Indexed(i) => p.indexed(i),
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

const VERTEX_SHADER: &str = r#"
layout(location = 0) in vec4 a_rect;
layout(location = 1) in vec4 a_uv;
layout(location = 2) in vec4 a_color;
layout(location = 3) in float a_kind;

uniform vec2 u_viewport;

out vec2 v_uv;
out vec4 v_color;
flat out int v_kind;

void main() {
    vec2 corner = vec2(float(gl_VertexID & 1), float((gl_VertexID >> 1) & 1));
    vec2 px = a_rect.xy + corner * a_rect.zw;
    v_uv = mix(a_uv.xy, a_uv.zw, corner);
    v_color = a_color;
    v_kind = int(a_kind);
    vec2 ndc = px / u_viewport * 2.0 - 1.0;
    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
}
"#;

const FRAGMENT_SHADER: &str = r#"
in vec2 v_uv;
in vec4 v_color;
flat in int v_kind;

uniform sampler2D u_mask;
uniform sampler2D u_color;

out vec4 o_color;

void main() {
    if (v_kind == 0) {
        o_color = v_color;
    } else if (v_kind == 1) {
        o_color = vec4(v_color.rgb, v_color.a * texture(u_mask, v_uv).r);
    } else {
        o_color = texture(u_color, v_uv);
    }
}
"#;
