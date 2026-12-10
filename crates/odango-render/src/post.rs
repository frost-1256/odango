//! Custom post-processing shaders (`custom_shader` in the config).
//!
//! The frame is drawn into a texture, then a full-window pass runs the user's
//! shader over it. The shader is written like a Shadertoy image shader:
//!
//! ```glsl
//! void mainImage(out vec4 fragColor, in vec2 fragCoord) {
//!     vec2 uv = fragCoord / iResolution.xy;
//!     fragColor = texture(iChannel0, uv);
//! }
//! ```
//!
//! with `iChannel0` (the terminal, premultiplied alpha), `iResolution`,
//! `iTime`, `iTimeDelta`, `iFrame`, `iMouse` (always 0), `iDate` and
//! `iChannelResolution`.

use std::time::Instant;

use glow::HasContext;

const VERTEX: &str = r#"
void main() {
    // One triangle covering the window.
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const PRELUDE: &str = r#"
uniform vec3 iResolution;
uniform float iTime;
uniform float iTimeDelta;
uniform int iFrame;
uniform vec4 iMouse;
uniform vec4 iDate;
uniform sampler2D iChannel0;
uniform vec3 iChannelResolution[4];
out vec4 odango_post_color;
"#;

const MAIN: &str = r#"
void main() {
    vec4 color = vec4(0.0);
    mainImage(color, gl_FragCoord.xy);
    odango_post_color = color;
}
"#;

pub(crate) struct Post {
    program: glow::Program,
    fbo: glow::Framebuffer,
    texture: glow::Texture,
    size: (u32, u32),
    started: Instant,
    last: Instant,
    frame: i32,
}

impl Post {
    /// Compile `source`; the error is the compiler's log.
    ///
    /// # Safety
    /// `gl` must be current on this thread.
    pub(crate) unsafe fn new(
        gl: &glow::Context,
        header: &str,
        source: &str,
    ) -> Result<Self, String> {
        unsafe {
            let program = gl.create_program()?;
            let fragment = format!("{header}{PRELUDE}\n#line 1\n{source}\n{MAIN}");
            let mut shaders = Vec::new();
            let mut log = String::new();
            for (kind, src) in [
                (glow::VERTEX_SHADER, format!("{header}{VERTEX}")),
                (glow::FRAGMENT_SHADER, fragment),
            ] {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, &src);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    log.push_str(&gl.get_shader_info_log(shader));
                }
                gl.attach_shader(program, shader);
                shaders.push(shader);
            }
            if log.is_empty() {
                gl.link_program(program);
                if !gl.get_program_link_status(program) {
                    log = gl.get_program_info_log(program);
                }
            }
            for s in shaders {
                gl.detach_shader(program, s);
                gl.delete_shader(s);
            }
            if !log.is_empty() {
                gl.delete_program(program);
                return Err(log.trim().to_owned());
            }
            let fbo = gl.create_framebuffer()?;
            let texture = gl.create_texture()?;
            let now = Instant::now();
            Ok(Self {
                program,
                fbo,
                texture,
                size: (0, 0),
                started: now,
                last: now,
                frame: 0,
            })
        }
    }

    /// Draw the frame into the texture from here on (until [`Post::finish`]).
    ///
    /// # Safety
    /// `gl` must be current on this thread.
    pub(crate) unsafe fn begin(&mut self, gl: &glow::Context, size: (u32, u32)) {
        unsafe {
            if self.size != size {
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
                    glow::RGBA8 as i32,
                    size.0 as i32,
                    size.1 as i32,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(None),
                );
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(self.texture),
                    0,
                );
                self.size = size;
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
        }
    }

    /// Run the shader over the texture into the window. Leaves texture unit
    /// 0 bound to `restore`.
    ///
    /// # Safety
    /// `gl` must be current on this thread.
    pub(crate) unsafe fn finish(&mut self, gl: &glow::Context, restore: glow::Texture) {
        let now = Instant::now();
        let time = now.duration_since(self.started).as_secs_f32();
        let delta = now.duration_since(self.last).as_secs_f32();
        self.last = now;
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.program));
            let loc = |name: &str| gl.get_uniform_location(self.program, name);
            gl.uniform_3_f32(loc("iResolution").as_ref(), w, h, 1.0);
            gl.uniform_1_f32(loc("iTime").as_ref(), time);
            gl.uniform_1_f32(loc("iTimeDelta").as_ref(), delta);
            gl.uniform_1_i32(loc("iFrame").as_ref(), self.frame);
            gl.uniform_4_f32(loc("iMouse").as_ref(), 0.0, 0.0, 0.0, 0.0);
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| (d.as_secs() % 86400) as f32);
            gl.uniform_4_f32(loc("iDate").as_ref(), 0.0, 0.0, 0.0, secs);
            gl.uniform_1_i32(loc("iChannel0").as_ref(), 0);
            gl.uniform_3_f32_slice(
                loc("iChannelResolution").as_ref(),
                &[w, h, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            );
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_texture(glow::TEXTURE_2D, Some(restore));
            gl.enable(glow::BLEND);
        }
        self.frame = self.frame.wrapping_add(1);
    }

    /// # Safety
    /// `gl` must be current on this thread.
    pub(crate) unsafe fn delete(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.program);
            gl.delete_framebuffer(self.fbo);
            gl.delete_texture(self.texture);
        }
    }
}
