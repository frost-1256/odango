//! Glyph atlases: a shelf packer plus the GL texture behind it.
//!
//! Two atlases exist: an 8-bit coverage mask for normal text and an RGBA one
//! for color glyphs (emoji). Both start small and double in size when full,
//! up to [`MAX_SIZE`] (`docs/DESIGN.md` §4.8: GPU memory grows only as needed).

use glow::HasContext;

pub const MAX_SIZE: u32 = 4096;
const PAD: u32 = 1;

/// Simple shelf packer.
pub struct Packer {
    size: u32,
    x: u32,
    y: u32,
    shelf_height: u32,
}

impl Packer {
    pub fn new(size: u32) -> Self {
        Self {
            size,
            x: PAD,
            y: PAD,
            shelf_height: 0,
        }
    }

    /// Reserve a `w`×`h` region. `None` when full.
    pub fn allocate(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w + 2 * PAD > self.size || h + 2 * PAD > self.size {
            return None;
        }
        if self.x + w + PAD > self.size {
            self.x = PAD;
            self.y += self.shelf_height + PAD;
            self.shelf_height = 0;
        }
        if self.y + h + PAD > self.size {
            return None;
        }
        let pos = (self.x, self.y);
        self.x += w + PAD;
        self.shelf_height = self.shelf_height.max(h);
        Some(pos)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// One byte of coverage per pixel.
    Mask,
    /// RGBA8.
    Color,
}

pub struct GlyphAtlas {
    pub texture: glow::Texture,
    kind: Kind,
    size: u32,
    packer: Packer,
}

impl GlyphAtlas {
    /// # Safety
    /// GL context must be current.
    pub unsafe fn new(gl: &glow::Context, kind: Kind, size: u32) -> Result<Self, String> {
        unsafe {
            let texture = gl.create_texture()?;
            let mut atlas = Self {
                texture,
                kind,
                size,
                packer: Packer::new(size),
            };
            atlas.allocate_storage(gl);
            Ok(atlas)
        }
    }

    unsafe fn allocate_storage(&mut self, gl: &glow::Context) {
        let (internal, format) = match self.kind {
            Kind::Mask => (glow::R8, glow::RED),
            Kind::Color => (glow::RGBA8, glow::RGBA),
        };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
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
                internal as i32,
                self.size as i32,
                self.size as i32,
                0,
                format,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
        }
    }

    /// Upload a glyph. Returns its UV rect, or `None` when the atlas is full.
    pub fn upload(&mut self, gl: &glow::Context, w: u32, h: u32, data: &[u8]) -> Option<[f32; 4]> {
        let (x, y) = self.packer.allocate(w, h)?;
        let format = match self.kind {
            Kind::Mask => glow::RED,
            Kind::Color => glow::RGBA,
        };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                x as i32,
                y as i32,
                w as i32,
                h as i32,
                format,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(data)),
            );
        }
        let s = self.size as f32;
        Some([
            x as f32 / s,
            y as f32 / s,
            (x + w) as f32 / s,
            (y + h) as f32 / s,
        ])
    }

    /// Make room after an overflow: double the size (up to the maximum) and
    /// start empty. Every glyph previously uploaded becomes invalid.
    pub fn grow_and_clear(&mut self, gl: &glow::Context) {
        self.size = (self.size * 2).min(MAX_SIZE);
        self.packer = Packer::new(self.size);
        unsafe { self.allocate_storage(gl) };
    }

    /// Start empty at the same size.
    pub fn clear(&mut self) {
        self.packer = Packer::new(self.size);
    }

    pub fn delete(&self, gl: &glow::Context) {
        unsafe { gl.delete_texture(self.texture) };
    }
}
