//! Decoded H.264 put together on the GPU ([`remote::GfxOp::Video`]): each surface's YUV
//! 4:4:4 planes are textures, and shaders write a picture's 4:2:0 planes into them as
//! FreeRDP's YUV420CombineToYUV444 does (MS-RDPEGFX 3.3.8.3), to the byte. A picture the
//! GPU decoded is read where it is, as an EGLImage of its dma-bufs; one the driver won't
//! take that way is copied through memory instead.

use std::collections::HashMap;
use std::ffi::c_void;

use glow::HasContext;
use remote::{DmabufPlane, Rect, VideoPart, VideoPicture, VideoStep};

use super::{clear_errors, clip_rect, compositor, gl_error, texture_fits};

type CreateImage = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> *mut c_void;
type DestroyImage = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type ImageTarget = unsafe extern "system" fn(u32, *mut c_void);

/// The driver's functions to make a texture of a dma-buf.
pub(super) struct Import {
    display: *mut c_void,
    create: CreateImage,
    destroy: DestroyImage,
    target: ImageTarget,
    modifiers: bool,
}

impl Import {
    /// If the driver can: `exts` are the display's extensions, `gl` its current context.
    pub(super) fn new(egl: &super::Egl, display: khronos_egl::Display, exts: &str, gl: &glow::Context) -> Option<Self> {
        let has = |name: &str| exts.split(' ').any(|e| e == name);
        if !has("EGL_EXT_image_dma_buf_import") || !has("EGL_KHR_image_base") || !gl.supported_extensions().contains("GL_OES_EGL_image") {
            return None;
        }
        // SAFETY: the extensions' entry points, with the signatures they define.
        unsafe {
            Some(Self {
                display: display.as_ptr(),
                create: std::mem::transmute::<extern "system" fn(), CreateImage>(egl.get_proc_address("eglCreateImageKHR")?),
                destroy: std::mem::transmute::<extern "system" fn(), DestroyImage>(egl.get_proc_address("eglDestroyImageKHR")?),
                target: std::mem::transmute::<extern "system" fn(), ImageTarget>(egl.get_proc_address("glEGLImageTargetTexture2DOES")?),
                modifiers: has("EGL_EXT_image_dma_buf_import_modifiers"),
            })
        }
    }

    /// `p`, of `size` pixels, as a texture.
    unsafe fn texture(&self, gl: &glow::Context, p: &DmabufPlane, size: (u32, u32)) -> Result<glow::Texture, String> {
        const NO_MODIFIER: u64 = 0x00ff_ffff_ffff_ffff;
        // EGL_WIDTH, EGL_HEIGHT, EGL_LINUX_DRM_FOURCC_EXT, EGL_DMA_BUF_PLANE0_FD_EXT, its
        // offset and pitch.
        let mut attrs = vec![0x3057, size.0 as i32, 0x3056, size.1 as i32, 0x3271, p.fourcc as i32, 0x3272, p.fd, 0x3273, p.offset as i32, 0x3274, p.pitch as i32];
        if p.modifier != NO_MODIFIER {
            if self.modifiers {
                // EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT and _HI_EXT.
                attrs.extend([0x3443, p.modifier as u32 as i32, 0x3444, (p.modifier >> 32) as u32 as i32]);
            } else if p.modifier != 0 {
                return Err("tiled, and EGL takes no modifiers".into());
            }
        }
        attrs.push(0x3038);
        // EGL_LINUX_DMA_BUF_EXT, of no context.
        let image = (self.create)(self.display, std::ptr::null_mut(), 0x3270, std::ptr::null_mut(), attrs.as_ptr());
        if image.is_null() {
            return Err(format!("eglCreateImage of a {}x{} plane, modifier {:#x}", size.0, size.1, p.modifier));
        }
        let made = gl.create_texture().and_then(|t| {
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            clear_errors(gl);
            (self.target)(glow::TEXTURE_2D, image);
            let failed = gl_error(gl);
            unfiltered(gl);
            match failed {
                None => Ok(t),
                Some(e) => {
                    gl.delete_texture(t);
                    Err(format!("glEGLImageTargetTexture2D: {e}"))
                }
            }
        });
        // The texture keeps what it needs of it.
        (self.destroy)(self.display, image);
        made
    }
}

/// The bound texture is read pixel by pixel.
unsafe fn unfiltered(gl: &glow::Context) {
    for (p, v) in [
        (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
        (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
        (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
        (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
    ] {
        gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
    }
}

/// One picture's planes into a rectangle from `origin` on. `part`: 0 its brightness; 1 the
/// colours that come with it, each for two by two pixels; 2 and 3 the other colours, as
/// AVC444 (version 1) and AVC444v2 lay them out in a picture of their own. Positions in
/// the rectangle (`d`) and halved corners as in FreeRDP, so that an odd corner comes out
/// the same too. A pixel the picture has no colour for keeps its own; in version 1 that may
/// be so for U and not for V, so those are drawn one at a time (4 is V's 2).
const COMBINE: &str = "#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D luma;
uniform highp sampler2D chroma;
uniform ivec2 origin;
uniform ivec2 size;
uniform int part;
uniform int total;
layout(location = 0) out vec4 first;
layout(location = 1) out vec4 second;
float y(ivec2 p) {
    return texelFetch(luma, min(p, textureSize(luma, 0) - 1), 0).r;
}
vec2 uv(ivec2 p) {
    return texelFetch(chroma, min(p, textureSize(chroma, 0) - 1), 0).rg;
}
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    ivec2 d = p - origin;
    vec2 c = vec2(0.0);
    if (part == 0) {
        c = vec2(y(p), 0.0);
    } else if (part == 1) {
        c = uv(origin / 2 + d / 2);
    } else if (part == 2 || part == 4) {
        if ((d.x & 1) == 1 && (d.y & 1) == 0) {
            c = uv(origin / 2 + d / 2);
        } else if ((p.y & 1) == 1) {
            int k = p.y / 2;
            int row = k / 8 * 16 + k % 8 + (part == 4 ? 8 : 0);
            if (row >= origin.y + size.y) {
                discard;
            }
            c = vec2(y(ivec2(p.x, row)));
        } else {
            discard;
        }
    } else {
        if ((d.x & 1) == 1) {
            if (d.x >= (size.x + 1) / 2 * 2 || d.y >= size.y) {
                discard;
            }
            int x = origin.x / 2 + d.x / 2;
            c = vec2(y(ivec2(x, p.y)), y(ivec2(x + total / 2, p.y)));
        } else if ((d.y & 1) == 1) {
            ivec2 at = ivec2(origin.x / 4 + d.x / 4, origin.y / 2 + d.y / 2);
            vec2 a = uv(at);
            vec2 b = uv(at + ivec2(total / 4, 0));
            c = (d.x & 2) == 0 ? vec2(a.x, b.x) : vec2(a.y, b.y);
        } else {
            discard;
        }
    }
    first = vec4(c.x, 0.0, 0.0, 1.0);
    second = vec4(c.y, 0.0, 0.0, 1.0);
}";

/// A surface's Y, U and V planes, and framebuffers to draw into the first and into the
/// other two.
struct Kept {
    planes: [glow::Texture; 3],
    into: [glow::Framebuffer; 2],
    size: (u32, u32),
}

impl Kept {
    unsafe fn new(gl: &glow::Context, size: (u32, u32)) -> Result<Self, String> {
        let kept = Self { planes: [gl.create_texture()?, gl.create_texture()?, gl.create_texture()?], into: [gl.create_framebuffer()?, gl.create_framebuffer()?], size };
        for t in kept.planes {
            compositor::scratch_plane(gl, t, size)?;
            unfiltered(gl);
        }
        gl.disable(glow::SCISSOR_TEST);
        for (fb, planes) in [(kept.into[0], &kept.planes[..1]), (kept.into[1], &kept.planes[1..])] {
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(fb));
            for (i, t) in planes.iter().enumerate() {
                gl.framebuffer_texture_2d(glow::DRAW_FRAMEBUFFER, glow::COLOR_ATTACHMENT0 + i as u32, glow::TEXTURE_2D, Some(*t), 0);
            }
            gl.draw_buffers(&[glow::COLOR_ATTACHMENT0, glow::COLOR_ATTACHMENT1][..planes.len()]);
            if gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                return Err("the GPU can't draw into video planes".into());
            }
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
        Ok(kept)
    }

    unsafe fn delete(self, gl: &glow::Context) {
        self.planes.into_iter().for_each(|t| gl.delete_texture(t));
        self.into.into_iter().for_each(|f| gl.delete_framebuffer(f));
    }
}

/// The combine's program, every surface's planes, and the pictures the GPU may still read.
pub(super) struct VideoPass {
    program: glow::Program,
    origin: Option<glow::UniformLocation>,
    size: Option<glow::UniformLocation>,
    part: Option<glow::UniformLocation>,
    total: Option<glow::UniformLocation>,
    kept: HashMap<u16, Kept>,
    /// Drawn from in place: not the decoder's to write to again until the fence is past.
    reading: Vec<(glow::Fence, VideoPicture)>,
}

impl VideoPass {
    pub(super) unsafe fn new(gl: &glow::Context) -> Result<Self, String> {
        let program = super::program(gl, compositor::YUV_VERTEX, COMBINE)?;
        gl.use_program(Some(program));
        let at = |name: &str| gl.get_uniform_location(program, name);
        gl.uniform_1_i32(at("luma").as_ref(), 0);
        gl.uniform_1_i32(at("chroma").as_ref(), 1);
        Ok(Self { program, origin: at("origin"), size: at("size"), part: at("part"), total: at("total"), kept: HashMap::new(), reading: Vec::new() })
    }

    /// Surface `id` is gone, or another now.
    pub(super) unsafe fn forget(&mut self, gl: &glow::Context, id: u16) {
        if let Some(k) = self.kept.remove(&id) {
            k.delete(gl);
        }
    }

    pub(super) unsafe fn destroy(mut self, gl: &glow::Context) {
        gl.finish();
        for (fence, _) in self.reading.drain(..) {
            gl.delete_sync(fence);
        }
        for (_, k) in self.kept.drain() {
            k.delete(gl);
        }
        gl.delete_program(self.program);
    }

    /// Give back the pictures the GPU is done with.
    pub(super) unsafe fn release(&mut self, gl: &glow::Context) {
        self.reading.retain(|(fence, _)| {
            let waiting = gl.client_wait_sync(*fence, glow::SYNC_FLUSH_COMMANDS_BIT, 0) == glow::TIMEOUT_EXPIRED;
            if !waiting {
                gl.delete_sync(*fence);
            }
            waiting
        });
    }

    /// Put `steps` into the planes of surface `id`, `size` large, and return them.
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn combine(&mut self, gl: &glow::Context, vao: glow::VertexArray, import: Option<&Import>, id: u16, size: (u32, u32), max: u32, steps: &[VideoStep]) -> Result<[glow::Texture; 3], String> {
        if self.kept.get(&id).is_some_and(|k| k.size != size) {
            self.forget(gl, id);
        }
        if let std::collections::hash_map::Entry::Vacant(v) = self.kept.entry(id) {
            texture_fits(size.0, size.1, max, "a video picture")?;
            v.insert(Kept::new(gl, size)?);
        }
        let up = |v: i32, to: u32| (v.max(0) as u32).next_multiple_of(to) as i32;
        for step in steps {
            texture_fits(step.picture.0.size().0, step.picture.0.size().1, max, "a video picture")?;
            let (planes, in_place) = planes(gl, import, &step.picture)?;
            let kept = &self.kept[&id];
            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(vao));
            for (i, t) in planes.iter().enumerate() {
                gl.active_texture(glow::TEXTURE0 + i as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(*t));
            }
            gl.uniform_1_i32(self.total.as_ref(), step.total as i32);
            let parts: &[(usize, i32)] = match step.part {
                VideoPart::Luma => &[(0, 0), (1, 1)],
                VideoPart::ChromaV1 => &[(1, 2), (1, 4)],
                VideoPart::ChromaV2 => &[(1, 3)],
            };
            for &(into, part) in parts {
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(kept.into[into]));
                gl.uniform_1_i32(self.part.as_ref(), part);
                match part {
                    2 => gl.draw_buffers(&[glow::COLOR_ATTACHMENT0, glow::NONE]),
                    4 => gl.draw_buffers(&[glow::NONE, glow::COLOR_ATTACHMENT1]),
                    _ => {}
                }
                for r in &step.rects {
                    // FreeRDP writes whole squares of two (of four across, in version 2).
                    let (w, h) = match part {
                        1 => (up(r.width, 2), up(r.height, 2)),
                        3 => (up(r.width, 4), up(r.height, 2)),
                        _ => (r.width, r.height),
                    };
                    let drawn = clip_rect(Rect { width: w, height: h, ..*r }, size.0, size.1);
                    if drawn.width <= 0 || drawn.height <= 0 {
                        continue;
                    }
                    gl.viewport(drawn.x, drawn.y, drawn.width, drawn.height);
                    gl.uniform_2_i32(self.origin.as_ref(), r.x, r.y);
                    gl.uniform_2_i32(self.size.as_ref(), r.width, r.height);
                    gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                }
                if part == 4 {
                    gl.draw_buffers(&[glow::COLOR_ATTACHMENT0, glow::COLOR_ATTACHMENT1]);
                }
            }
            gl.active_texture(glow::TEXTURE0);
            // (The driver keeps them until it has drawn.)
            planes.into_iter().for_each(|t| gl.delete_texture(t));
            if in_place {
                match gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0) {
                    Ok(fence) => self.reading.push((fence, step.picture.clone())),
                    Err(_) => gl.finish(),
                }
            }
        }
        Ok(self.kept[&id].planes)
    }
}

/// `picture`'s brightness and colours as textures, and whether they are the decoder's own
/// memory.
unsafe fn planes(gl: &glow::Context, import: Option<&Import>, picture: &VideoPicture) -> Result<([glow::Texture; 2], bool), String> {
    let (w, h) = picture.0.size();
    if let Some(d) = picture.0.dmabuf() {
        let imported = import.ok_or_else(|| "no dma-buf import".to_owned()).and_then(|i| {
            let luma = i.texture(gl, &d.planes[0], (w, h))?;
            match i.texture(gl, &d.planes[1], (w / 2, h / 2)) {
                Ok(chroma) => Ok([luma, chroma]),
                Err(e) => {
                    gl.delete_texture(luma);
                    Err(e)
                }
            }
        });
        match imported {
            Ok(t) => return Ok((t, true)),
            Err(e) => picture.0.refused(&e),
        }
    }
    let p = picture.0.nv12()?;
    let plane = w as usize * h as usize;
    if p.luma.len() != plane || p.chroma.len() != plane / 2 {
        return Err("a video picture of another size than it says".into());
    }
    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
    gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
    let upload = |inside: u32, format: u32, (w, h): (u32, u32), bytes: &[u8]| -> Result<glow::Texture, String> {
        let t = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(t));
        clear_errors(gl);
        gl.tex_image_2d(glow::TEXTURE_2D, 0, inside as i32, w as i32, h as i32, 0, format, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(bytes)));
        unfiltered(gl);
        gl_error(gl).map_or(Ok(t), |e| Err(format!("a {w}x{h} video plane: {e}")))
    };
    let made = upload(glow::R8, glow::RED, (w, h), &p.luma).and_then(|luma| Ok([luma, upload(glow::RG8, glow::RG, (w / 2, h / 2), &p.chroma)?]));
    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
    Ok((made?, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{egl, Gpu};
    use freerdp::sys;
    use remote::{Dmabuf, GfxFrame, GfxOp, Nv12, VideoSource};
    use std::borrow::Cow;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    /// A GPU (or Mesa's software one) without a window; `None` where there is no EGL.
    fn gpu() -> Option<Gpu> {
        let egl = std::rc::Rc::new(unsafe { crate::render::Egl::load_required() }.ok()?);
        type PlatformDisplay = unsafe extern "system" fn(u32, *mut c_void, *const i32) -> *mut c_void;
        let display = unsafe {
            let f = std::mem::transmute::<extern "system" fn(), PlatformDisplay>(egl.get_proc_address("eglGetPlatformDisplayEXT")?);
            // EGL_PLATFORM_SURFACELESS_MESA
            egl::Display::from_ptr(f(0x31DD, std::ptr::null_mut(), std::ptr::null()))
        };
        egl.initialize(display).ok()?;
        let config = egl.choose_first_config(display, &[egl::SURFACE_TYPE, egl::PBUFFER_BIT, egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT, egl::NONE]).ok()??;
        egl.bind_api(egl::OPENGL_ES_API).ok()?;
        let context = egl.create_context(display, config, None, &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE]).ok()?;
        Some(Gpu::with_context(egl, display, config, context).expect("GL"))
    }

    #[derive(Debug)]
    struct Fake {
        size: (u32, u32),
        planes: Nv12,
        /// Says it is on a GPU that nobody can read it from.
        elsewhere: bool,
        refused: AtomicU32,
    }

    impl VideoSource for Fake {
        fn size(&self) -> (u32, u32) {
            self.size
        }
        fn bytes(&self) -> usize {
            self.planes.luma.len() + self.planes.chroma.len()
        }
        fn dmabuf(&self) -> Option<Dmabuf> {
            let plane = |fourcc: &[u8; 4]| DmabufPlane { fourcc: u32::from_le_bytes(*fourcc), modifier: 0, fd: -1, offset: 0, pitch: self.size.0 };
            self.elsewhere.then(|| Dmabuf { planes: [plane(b"R8  "), plane(b"GR88")] })
        }
        fn nv12(&self) -> Result<Cow<'_, Nv12>, String> {
            Ok(Cow::Borrowed(&self.planes))
        }
        fn refused(&self, _: &str) {
            self.refused.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn pixels(g: &mut Gpu, id: u16, (w, h): (u32, u32)) -> Vec<u8> {
        let mut out = vec![0; w as usize * h as usize * 4];
        unsafe {
            let c = g.compositor.as_ref().unwrap();
            c.bind_read(&g.gl, c.texture_of(id));
            g.gl.read_pixels(0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut out)));
        }
        out
    }

    /// Pictures of every kind in rectangles of every kind, one over the other, against
    /// FreeRDP's combine on the CPU and [`GfxOp::UploadYuv`].
    #[test]
    fn the_same_pixels_as_freerdps_combine() {
        use sys::avc444_frame_type as T;
        let Some(mut g) = gpu() else {
            eprintln!("no EGL here: not tested");
            return;
        };
        let combine = unsafe { (*sys::primitives_get()).YUV420CombineToYUV444.unwrap() };
        let mut seed = 7u32;
        let mut next = move |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % below
        };
        // The second is as wide as no 32: its picture ends at its 32nd all the same.
        for (w, h) in [(256u32, 96u32), (208, 112)] {
            let wide = w.next_multiple_of(32);
            let (step, rows) = (w as usize + 32, h as usize + 16);
            let mut yuv = vec![0u8; step * rows * 3];
            let made = GfxFrame { ops: [1, 2].map(|id| GfxOp::Create { id, width: w, height: h, alpha: false }).into(), ..Default::default() };
            g.run_gfx(&made).unwrap();
            for round in 0..150 {
                let (part, ty) = [(VideoPart::Luma, T::AVC444_LUMA), (VideoPart::ChromaV2, T::AVC444_CHROMAv2), (VideoPart::ChromaV1, T::AVC444_CHROMAv1)][round % 3];
                // Smooth here and noisy there, so that the filter does and doesn't act.
                let noise = if round % 2 == 0 { 256 } else { 24 };
                let planes = Nv12 { luma: (0..wide * h).map(|_| next(noise) as u8).collect(), chroma: (0..wide * h / 2).map(|_| next(noise) as u8).collect() };
                // Corners as Windows sends them (even), and any for the picture's own part.
                let grid = if round % 5 == 0 && part == VideoPart::Luma { 1 } else { 2 };
                let (x, y) = (next(w / grid) * grid, next(h / grid) * grid);
                let mut r = Rect { x: x as i32, y: y as i32, width: (1 + next(w - x)) as i32, height: (1 + next(h - y)) as i32 };
                if round < 6 {
                    r = Rect { x: 0, y: 0, width: w as i32, height: h as i32 };
                } else if grid == 2 {
                    (r.width, r.height) = ((r.width + 1) & !1, (r.height + 1) & !1);
                }
                let split = |k: usize| -> Vec<u8> { planes.chroma.iter().skip(k).step_by(2).copied().chain([0; 64]).collect() };
                let (u, v) = (split(0), split(1));
                unsafe {
                    let base = yuv.as_mut_ptr();
                    let mut src = [planes.luma.as_ptr(), u.as_ptr(), v.as_ptr()];
                    let mut dst = [base, base.add(step * rows), base.add(2 * step * rows)];
                    let roi = sys::RECTANGLE_16 { left: r.x as u16, top: r.y as u16, right: (r.x + r.width) as u16, bottom: (r.y + r.height) as u16 };
                    assert_eq!(combine(ty, src.as_mut_ptr(), [wide, wide / 2, wide / 2].as_ptr(), wide, h.next_multiple_of(16), dst.as_mut_ptr(), [step as u32; 3].as_ptr(), &roi), 0);
                }
                let filter = round % 4 < 2;
                let shown: Vec<u8> = (0..3).flat_map(|p| (r.y..r.y + r.height).map(move |y| p * step * rows + y as usize * step + r.x as usize)).flat_map(|at| yuv[at..at + r.width as usize].to_vec()).collect();
                let elsewhere = round % 7 == 0;
                let fake = Arc::new(Fake { size: (wide, h), planes, elsewhere, refused: AtomicU32::new(0) });
                let step = VideoStep { part, picture: VideoPicture(fake.clone()), total: wide, rects: vec![r] };
                let ops = vec![GfxOp::Video { id: 1, steps: vec![step], rects: vec![r], filter }, GfxOp::UploadYuv { id: 2, rect: r, yuv: shown, filter }];
                g.run_gfx(&GfxFrame { ops, ..Default::default() }).unwrap();
                assert_eq!(fake.refused.load(Ordering::Relaxed), u32::from(elsewhere));
                let (ours, theirs) = (pixels(&mut g, 1, (w, h)), pixels(&mut g, 2, (w, h)));
                if let Some(i) = (0..ours.len()).find(|&i| ours[i] != theirs[i]) {
                    let at = (i / 4 % w as usize, i / 4 / w as usize);
                    panic!("round {round}: {part:?} in {r:?} of {w}x{h} differs at {at:?}: {:?}, not {:?}", &ours[i / 4 * 4..][..4], &theirs[i / 4 * 4..][..4]);
                }
            }
            unsafe { assert_eq!(g.gl.get_error(), glow::NO_ERROR) };
        }
    }
}
