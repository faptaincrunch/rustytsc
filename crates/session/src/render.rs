//! GPU presentation. One EGL context ([`Gpu`]) holds the whole desktop in one GLES
//! texture; damaged regions are uploaded with `glTexSubImage2D`. Each window has a
//! [`Target`] (its EGL surface), and drawing makes the context current on it and draws
//! the part of the desktop that window shows, at the window's size in device pixels.
//! Scaling (smart sizing, a desktop of a fixed size, or until the server follows a
//! resize) happens here. Enlarging, each pixel drawn is the mean of the desktop's pixels
//! under it, by area ([`SHARP`]): the desktop's pixels keep their edges, exact copies at
//! two and three times the size, where plain bilinear filtering would blur every one.
//! Shrinking is trilinear from mipmaps, so text stays smooth. At 1:1 it is an exact copy.
//!
//! One context for every window means one upload per change however many monitors show
//! it, and textures shared between windows for free.
//!
//! libEGL is loaded at run time, so a system without it falls back to shm.

use std::ffi::c_void;
use std::rc::Rc;

use remote::Rect;
use glow::HasContext;
use khronos_egl as egl;
use wayland_client::{protocol::wl_surface::WlSurface, Connection, Proxy};
use wayland_egl::WlEglSurface;

use crate::desktop::Desktop;

mod compositor;
mod video;

type Egl = egl::DynamicInstance<egl::EGL1_4>;

/// EGL_KHR_surfaceless_context: no surface needed to make the context current.
const NO_SURFACE: Option<egl::Surface> = None;

const VERTEX: &str = "#version 300 es
uniform vec4 src; // x, y, width, height of the shown region, in texture coordinates
out vec2 uv;
void main() {
    vec2 p = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    uv = src.xy + p * src.zw;
    gl_Position = vec4(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
}";

/// Where an enlarged picture is read, for the fragment shaders that draw the desktop:
/// `texels` is the texture's size, or nothing where the picture isn't enlarged, and
/// `per` how many texels one pixel drawn spans each way (under 1).
///
/// A pixel that lies within one texel reads that texel's middle, which the sampler
/// gives as it is. A pixel across the edge between two reads between their middles, as
/// far towards the second as it reaches into it: the sampler's linear blend is then the
/// mean of the two by the area each has under the pixel. Both ways at once, that is the
/// mean of up to four. [`sharp_at`] is the same sum, for the tests.
macro_rules! sharp {
    () => {
        "uniform vec2 texels;
uniform vec2 per;
vec2 sharp(vec2 uv) {
    if (texels.x == 0.0) { return uv; }
    vec2 p = uv * texels;
    vec2 edge = floor(p + 0.5);
    return (edge + clamp((p - edge) / per, -0.5, 0.5)) / texels;
}
"
    };
}
#[cfg(doc)]
const SHARP: &str = sharp!();

// The texture holds BGRA bytes uploaded as RGBA, so swap red and blue here.
// Every fragment shader samples at highp: a driver may run mediump as 16-bit floats,
// whose step past 0.5 (1/2048) is coarser than a texel of a picture wider than 2048.
const FRAGMENT: &str = concat!(
    "#version 300 es
precision highp float;
in vec2 uv;
uniform sampler2D tex;
",
    sharp!(),
    "out vec4 color;
void main() {
    color = vec4(texture(tex, sharp(uv)).bgr, 1.0);
}"
);

/// Where the uniforms of [`SHARP`] are in a program: `texels`, `per`.
type SharpLocs = [Option<glow::UniformLocation>; 2];

/// How a `src` part of a picture drawn `place` large is read: the texels one pixel
/// spans each way, where the picture is enlarged at least one way and shrunk neither
/// way. (Shrunk, it is read from mipmaps, which a place between two texels' middles
/// would have nothing to do with.)
fn sharp(src: (u32, u32), place: (i32, i32)) -> Option<(f32, f32)> {
    let per = |texels: u32, pixels: i32| texels as f32 / pixels.max(1) as f32;
    let (x, y) = (per(src.0, place.0), per(src.1, place.1));
    (x <= 1.0 && y <= 1.0 && (x < 1.0 || y < 1.0)).then_some((x, y))
}

/// [`SHARP`] one way: where the pixel whose middle is at `p`, in texels, is read, when
/// a pixel spans `per` texels.
#[cfg(test)]
fn sharp_at(p: f32, per: f32) -> f32 {
    let edge = (p + 0.5).floor();
    edge + ((p - edge) / per).clamp(-0.5, 0.5)
}

/// Set a program's uniforms of [`SHARP`] for a draw of `src` (texels, of a texture of
/// `size`) to `place` (pixels).
unsafe fn set_sharp(gl: &glow::Context, locs: &SharpLocs, size: (u32, u32), src: (u32, u32), place: (i32, i32)) {
    match sharp(src, place) {
        Some((x, y)) => {
            gl.uniform_2_f32(locs[0].as_ref(), size.0 as f32, size.1 as f32);
            gl.uniform_2_f32(locs[1].as_ref(), x, y);
        }
        None => gl.uniform_2_f32(locs[0].as_ref(), 0.0, 0.0),
    }
}

// As FRAGMENT, keeping the texture's (straight) alpha, premultiplied as Wayland wants:
// RemoteApp windows with an alpha channel.
const FRAGMENT_ALPHA: &str = "#version 300 es
precision highp float;
in vec2 uv;
uniform sampler2D tex;
out vec4 color;
void main() {
    vec4 c = texture(tex, uv);
    color = vec4(c.bgr * c.a, c.a);
}";

// As FRAGMENT, with pure black near the window's edges made transparent: RemoteApp
// popups such as Windows 11's menus, whose rounded corners and shadow come without
// alpha (opaque surfaces, a plain rectangle as their shape), so as black. In place of
// the shadow, a thin grey border (`border` pixels) goes round the menu itself, following
// its rounded corners: the black pixels that touch it. `win` is the window's size in
// texture pixels (from the texture's corner); `band` how far in from its edges black
// counts.
const FRAGMENT_KEY: &str = "#version 300 es
precision highp float;
in vec2 uv;
uniform sampler2D tex;
uniform vec2 tex_size;
uniform vec2 win;
uniform float band;
uniform float border;
out vec4 color;
bool black(vec4 c) { return max(c.r, max(c.g, c.b)) < 0.04; }
void main() {
    vec4 c = texture(tex, uv);
    vec2 p = uv * tex_size;
    float edge = min(min(p.x, p.y), min(win.x - p.x, win.y - p.y));
    if (edge < band && black(c)) {
        bool touches = false;
        for (float d = 1.0; d <= 4.0; d += 1.0) {
            if (d > border || touches) { break; }
            for (int k = 0; k < 8; k++) {
                float a = float(k) * 0.785398;
                vec2 q = p + vec2(cos(a), sin(a)) * d;
                // Past the window's right and bottom edges the surface holds leftovers,
                // which samples between pixels (the diagonals) blend in: half a pixel in.
                if (q.x > win.x - 0.5 || q.y > win.y - 0.5 || q.x < 0.5 || q.y < 0.5) { continue; }
                if (!black(texture(tex, q / tex_size))) { touches = true; break; }
            }
        }
        // Premultiplied: a dark grey at 80 %, seen on light and dark backgrounds alike.
        color = touches ? vec4(vec3(0.3 * 0.8), 0.8) : vec4(0.0);
    } else {
        color = vec4(c.bgr, 1.0);
    }
}";

/// How far in from a keyed window's edges black turns transparent, in pixels (Windows
/// 11 menu shadows reach 24 px below and a few px to the sides), at 100 % remote scaling;
/// it grows with the scale (48 px below at 200 %).
const KEY_BAND: f32 = 32.0;

/// Width of the border drawn round a keyed window (a menu) in place of its shadow, in
/// logical pixels.
const MENU_BORDER: f32 = 1.0;

// Premultiplied BGRA (Cairo's ARGB32 bytes), blended over what is drawn.
const FRAGMENT_BLEND: &str = "#version 300 es
precision highp float;
in vec2 uv;
uniform sampler2D tex;
out vec4 color;
void main() {
    color = texture(tex, uv).bgra;
}";

/// Keep Mesa's driver probing quiet. While choosing a driver Mesa logs every attempt
/// that doesn't apply ("failed to get driver name for fd -1" when the compositor gives
/// no DRM device, a zink error without Vulkan), which reads like a failure but isn't:
/// a real failure is reported by [`Gpu::new`] and we fall back to shm.
///
/// * `EGL_LOG_LEVEL=fatal` hides libEGL's probing warnings.
/// * On WSL (`/dev/dxg` present), `GALLIUM_DRIVER=d3d12` goes straight to the
///   GPU-backed driver instead of trying zink first.
///
/// Variables the user already set are left alone, so `EGL_LOG_LEVEL=debug` still works.
/// Must run before any other thread starts (it changes the environment).
pub fn quiet_driver_probing() {
    if std::env::var_os("EGL_LOG_LEVEL").is_none() {
        std::env::set_var("EGL_LOG_LEVEL", "fatal");
    }
    if std::env::var_os("GALLIUM_DRIVER").is_none() && promptproto::has_dxg() {
        std::env::set_var("GALLIUM_DRIVER", "d3d12");
    }
}

/// The EGL display and the one GLES context, with the desktop texture.
pub struct Gpu {
    egl: Rc<Egl>,
    display: egl::Display,
    config: egl::Config,
    context: egl::Context,
    gl: glow::Context,
    program: glow::Program,
    src_loc: Option<glow::UniformLocation>,
    sharp_locs: SharpLocs,
    vao: glow::VertexArray,
    texture: glow::Texture,
    /// To read decoded video where it is, if the driver can.
    import: Option<video::Import>,
    /// Desktop (texture) size.
    size: (u32, u32),
    /// The largest texture the GPU takes (GL_MAX_TEXTURE_SIZE), each way.
    max_texture: u32,
    /// Uploads since mipmaps were last built.
    mips_stale: bool,
    /// Our graphics pipeline, once the server uses it (then the desktop texture is
    /// composited from GFX surfaces, not uploaded from the CPU desktop).
    compositor: Option<compositor::Compositor>,
    /// The server drew outside that pipeline, and it was said (once).
    classic_said: bool,
    /// Make video's halved colours full size with the brightness as a guide
    /// ([`Gpu::set_guided`]).
    guided: bool,
    /// Draws a texture blended over the frame (the label).
    blend: glow::Program,
    /// As `program`, keeping the texture's alpha (premultiplied).
    with_alpha: glow::Program,
    alpha_src: Option<glow::UniformLocation>,
    /// As `program`, black near the edges transparent: src, tex_size, win, band.
    keyed: glow::Program,
    key_locs: [Option<glow::UniformLocation>; 5],
    blend_src: Option<glow::UniformLocation>,
    /// RemoteApp title-bar label: its text, texture and size.
    label: Option<(String, glow::Texture, (u32, u32))>,
    /// The scale the label was drawn at.
    label_scale: f64,
    /// Counts the labels made, so that a frame drawn under another one counts whole.
    label_made: u64,
    /// Offscreen drawing for a hosting app (`--host-fd`), made on first use.
    host: Option<HostDraw>,
    /// eglSwapBuffersWithDamage (KHR or EXT), when the driver has it: the compositor
    /// is told which part of a window changed, not all of it.
    swap_damage: Option<SwapWithDamage>,
}

/// eglSwapBuffersWithDamageKHR/EXT: display, surface, rectangles (x, y, width, height
/// from the bottom left), how many.
type SwapWithDamage = unsafe extern "system" fn(*mut c_void, *mut c_void, *const egl::Int, egl::Int) -> egl::Boolean;

/// What a window's last frame was drawn from and how: a frame drawn the same way can
/// tell the compositor only what changed in the picture.
#[derive(Clone, Copy, PartialEq)]
struct DrawKey {
    window: Option<u64>,
    /// The texture drawn from (a RemoteApp window shows another surface from time to time).
    texture: glow::Texture,
    /// The label drawn over it, if any (see `Gpu::label_made`).
    label: Option<u64>,
    src: Rect,
    out: (u32, u32),
    place: (i32, i32, i32, i32),
    outline: Option<[f32; 3]>,
    scale: f64,
    alpha: bool,
}

/// What [`Gpu::start_read`] draws with: a program keeping the texture's byte order, and
/// a framebuffer at the tab's size.
struct HostDraw {
    program: glow::Program,
    src_loc: Option<glow::UniformLocation>,
    sharp_locs: SharpLocs,
    fbo: glow::Framebuffer,
    texture: glow::Texture,
    size: (u32, u32),
    /// Where read pixels go, one buffer for each read that can be in flight, and each
    /// one's size in bytes.
    pbos: Vec<(glow::Buffer, usize)>,
    /// The reads in flight, oldest first.
    reads: std::collections::VecDeque<Read>,
}

/// How many read-backs can be in flight: while one finishes, the next frame is already
/// on its way, so frames that come close together (video) don't merge.
const READS: usize = 2;

/// A read-back in flight: done when `fence` is; into pixel buffer `slot`, each
/// rectangle at its offset.
struct Read {
    fence: glow::Fence,
    slot: usize,
    parts: Vec<(Rect, usize)>,
    len: usize,
}

// As FRAGMENT without the swap: the texture's BGRA bytes come back from glReadPixels in
// the same order, which is XRGB8888 in memory (what a hosting app is sent).
const FRAGMENT_RAW: &str = concat!(
    "#version 300 es
precision highp float;
in vec2 uv;
uniform sampler2D tex;
",
    sharp!(),
    "out vec4 color;
void main() {
    color = vec4(texture(tex, sharp(uv)).rgb, 1.0);
}"
);

/// One window's EGL surface. Dropped before its Wayland surface.
pub struct Target {
    egl: Rc<Egl>,
    display: egl::Display,
    surface: egl::Surface,
    // Dropped after the EGL surface that uses it (see Drop).
    window: Option<WlEglSurface>,
    /// EGL surface size: the window in device pixels.
    out: (u32, u32),
    /// Swap interval set (on the first draw, with the surface current).
    interval_set: bool,
    /// A frame drawn over the picture's edges in this colour, if any (RemoteApp
    /// windows, to tell them from local ones).
    outline: Option<[f32; 3]>,
    /// Show the [`Gpu`]'s label over the title bar.
    labelled: bool,
    /// Draw black near the edges transparent (see `FRAGMENT_KEY`), for an opaque
    /// picture.
    keyed: bool,
    /// Remote pixels per logical pixel (see [`Target::set_scale`]).
    scale: f64,
    /// The opaque region last given its surface (see [`Target::set_opaque`]).
    opaque: Option<(u32, u32)>,
    /// What changed in the picture since the last frame (see [`Target::set_damage`]).
    damage: Option<Vec<Rect>>,
    /// How the last frame was drawn, if it can be the base for the next one's damage.
    last: Option<DrawKey>,
}

impl Gpu {
    /// Set up EGL on the Wayland connection and a GLES 3 context, current without a
    /// surface. Errors say which step failed; the caller falls back to shm.
    pub fn new(conn: &Connection) -> Result<Self, String> {
        let egl = Rc::new(unsafe { Egl::load_required() }.map_err(|e| format!("libEGL: {e}"))?);
        let native = conn.backend().display_ptr() as *mut c_void;
        let display = unsafe { egl.get_display(native) }.ok_or("no EGL display")?;
        egl.initialize(display).map_err(|e| format!("eglInitialize: {e}"))?;
        let exts = egl.query_string(Some(display), egl::EXTENSIONS).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if !exts.split(' ').any(|e| e == "EGL_KHR_surfaceless_context") {
            return Err("no EGL_KHR_surfaceless_context".into());
        }
        let attrs = [
            egl::SURFACE_TYPE,
            egl::WINDOW_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_ES3_BIT,
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            // For RemoteApp windows with transparent parts; everything else is drawn
            // opaque (alpha 1).
            egl::ALPHA_SIZE,
            8,
            egl::NONE,
        ];
        let config = egl
            .choose_first_config(display, &attrs)
            .map_err(|e| format!("eglChooseConfig: {e}"))?
            .ok_or("no GLES 3 EGL config")?;
        egl.bind_api(egl::OPENGL_ES_API).map_err(|e| format!("eglBindAPI: {e}"))?;
        let context = egl
            .create_context(display, config, None, &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE])
            .map_err(|e| format!("eglCreateContext: {e}"))?;
        // A later step that fails leaves no context behind, current or not (the GL
        // objects made go with it).
        let mut gpu = Self::with_context(egl.clone(), display, config, context).inspect_err(|_| {
            let _ = egl.make_current(display, NO_SURFACE, NO_SURFACE, None);
            let _ = egl.destroy_context(display, context);
        })?;
        gpu.import = video::Import::new(&egl, display, &exts, &gpu.gl);
        gpu.swap_damage = ["KHR", "EXT"].into_iter().find_map(|v| {
            exts.split(' ').any(|e| e == format!("EGL_{v}_swap_buffers_with_damage")).then(|| egl.get_proc_address(&format!("eglSwapBuffersWithDamage{v}"))).flatten()
                // SAFETY: the extension's entry point, with the signature it defines.
                .map(|f| unsafe { std::mem::transmute::<extern "system" fn(), SwapWithDamage>(f) })
        });
        Ok(gpu)
    }

    /// A GPU (or Mesa's software one) without a window: for tests.
    #[cfg(any(test, feature = "video-test"))]
    pub fn offscreen() -> Result<Self, String> {
        type PlatformDisplay = unsafe extern "system" fn(u32, *mut c_void, *const i32) -> *mut c_void;
        let egl = Rc::new(unsafe { Egl::load_required() }.map_err(|e| format!("libEGL: {e}"))?);
        let of = |e: egl::Error| e.to_string();
        // SAFETY: the extension's entry point, with the signature it defines.
        let display = unsafe {
            let f = egl.get_proc_address("eglGetPlatformDisplayEXT").ok_or("no eglGetPlatformDisplayEXT")?;
            // EGL_PLATFORM_SURFACELESS_MESA
            egl::Display::from_ptr(std::mem::transmute::<extern "system" fn(), PlatformDisplay>(f)(0x31DD, std::ptr::null_mut(), std::ptr::null()))
        };
        egl.initialize(display).map_err(of)?;
        let exts = egl.query_string(Some(display), egl::EXTENSIONS).map(|s| s.to_string_lossy().into_owned()).map_err(of)?;
        let config = egl.choose_first_config(display, &[egl::SURFACE_TYPE, egl::PBUFFER_BIT, egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT, egl::NONE]).map_err(of)?.ok_or("no GLES 3 EGL config")?;
        egl.bind_api(egl::OPENGL_ES_API).map_err(of)?;
        let context = egl.create_context(display, config, None, &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE]).map_err(of)?;
        let mut gpu = Self::with_context(egl.clone(), display, config, context)?;
        gpu.import = video::Import::new(&egl, display, &exts, &gpu.gl);
        Ok(gpu)
    }

    /// Surface `id`'s pixels, `size` of them, as its texture holds them.
    #[cfg(any(test, feature = "video-test"))]
    pub fn surface_pixels(&mut self, id: u16, size: (u32, u32)) -> Vec<u8> {
        let mut out = vec![0; size.0 as usize * size.1 as usize * 4];
        unsafe {
            let c = self.compositor.as_ref().expect("a frame was drawn");
            c.bind_read(&self.gl, c.texture_of(id));
            self.gl.read_pixels(0, 0, size.0 as i32, size.1 as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut out)));
        }
        out
    }

    /// Whether the driver can share decoded pictures with the renderer.
    #[cfg(feature = "video-test")]
    pub fn can_import(&self) -> bool {
        self.import.is_some()
    }

    /// Wait until the GPU has drawn all it was asked to.
    #[cfg(feature = "video-test")]
    pub fn finish(&self) {
        unsafe { self.gl.finish() };
    }

    /// [`Gpu::new`] once its context exists: make it current, then set up GL.
    fn with_context(egl: Rc<Egl>, display: egl::Display, config: egl::Config, context: egl::Context) -> Result<Self, String> {
        egl.make_current(display, NO_SURFACE, NO_SURFACE, Some(context))
            .map_err(|e| format!("eglMakeCurrent (no surface): {e}"))?;
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                egl.get_proc_address(name).map_or(std::ptr::null(), |p| p as *const c_void)
            })
        };
        let (program, vao, texture) = unsafe { setup_gl(&gl)? };
        let src_loc = unsafe { gl.get_uniform_location(program, "src") };
        let sharp_locs = unsafe { ["texels", "per"].map(|n| gl.get_uniform_location(program, n)) };
        let blend = unsafe { self::program(&gl, VERTEX, FRAGMENT_BLEND)? };
        let blend_src = unsafe {
            gl.use_program(Some(blend));
            if let Some(loc) = gl.get_uniform_location(blend, "tex") {
                gl.uniform_1_i32(Some(&loc), 0);
            }
            gl.get_uniform_location(blend, "src")
        };
        let with_alpha = unsafe { self::program(&gl, VERTEX, FRAGMENT_ALPHA)? };
        let alpha_src = unsafe {
            gl.use_program(Some(with_alpha));
            if let Some(loc) = gl.get_uniform_location(with_alpha, "tex") {
                gl.uniform_1_i32(Some(&loc), 0);
            }
            gl.get_uniform_location(with_alpha, "src")
        };
        let max_texture = unsafe { gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) }.max(0) as u32;
        let keyed = unsafe { self::program(&gl, VERTEX, FRAGMENT_KEY)? };
        let key_locs = unsafe {
            gl.use_program(Some(keyed));
            if let Some(loc) = gl.get_uniform_location(keyed, "tex") {
                gl.uniform_1_i32(Some(&loc), 0);
            }
            ["src", "tex_size", "win", "band", "border"].map(|n| gl.get_uniform_location(keyed, n))
        };
        Ok(Self {
            egl,
            display,
            config,
            context,
            gl,
            program,
            src_loc,
            sharp_locs,
            vao,
            texture,
            import: None,
            size: (0, 0),
            max_texture,
            mips_stale: true,
            compositor: None,
            classic_said: false,
            guided: false,
            blend,
            blend_src,
            with_alpha,
            alpha_src,
            keyed,
            key_locs,
            label: None,
            label_scale: 1.0,
            label_made: 0,
            host: None,
            swap_damage: None,
        })
    }

    /// H.264 pictures that carry a colour for two pixels each way: make the colours
    /// full size with the brightness as a guide (`on`), so that a pixel takes its
    /// colour from its own side of an edge, or plainly. For the pictures still to come.
    pub fn set_guided(&mut self, on: bool) {
        self.guided = on;
        if let Some(c) = self.compositor.as_mut() {
            c.set_guided(on);
        }
    }

    /// The GL driver's name, e.g. "D3D12 (NVIDIA ...)" on WSLg or "llvmpipe" for software.
    pub fn renderer_name(&self) -> String {
        unsafe { self.gl.get_parameter_string(glow::RENDERER) }
    }

    /// Make the context current without a window (for uploads and offscreen drawing).
    pub fn make_current(&self) -> Result<(), String> {
        self.egl
            .make_current(self.display, NO_SURFACE, NO_SURFACE, Some(self.context))
            .map_err(|e| format!("eglMakeCurrent: {e}"))
    }

    /// True once the graphics pipeline draws the desktop on the GPU.
    pub fn pipeline_active(&self) -> bool {
        self.compositor.is_some()
    }

    /// An EGL surface for `surface`, `width`×`height` device pixels.
    pub fn target(&self, surface: &WlSurface, width: u32, height: u32) -> Result<Target, String> {
        let window = WlEglSurface::new(surface.id(), width.max(1) as i32, height.max(1) as i32)
            .map_err(|e| format!("wl_egl_window: {e}"))?;
        let esurface = unsafe { self.egl.create_window_surface(self.display, self.config, window.ptr() as egl::NativeWindowType, None) }
            .map_err(|e| format!("eglCreateWindowSurface: {e}"))?;
        Ok(Target {
            egl: self.egl.clone(),
            display: self.display,
            surface: esurface,
            window: Some(window),
            out: (width.max(1), height.max(1)),
            interval_set: false,
            outline: None,
            labelled: false,
            keyed: false,
            scale: 1.0,
            opaque: None,
            damage: None,
            last: None,
        })
    }

    /// Swap `target`'s buffers, telling the compositor that `damage` changed (GL's
    /// rectangles, from the bottom left) when the driver can, else all of it.
    fn swap(&self, target: &Target, damage: Option<&[egl::Int]>) -> Result<(), String> {
        if let (Some(swap), Some(rects)) = (self.swap_damage, damage.filter(|d| !d.is_empty())) {
            // SAFETY: the display and surface are live; `rects` holds len / 4 rectangles.
            let ok = unsafe { swap(self.display.as_ptr(), target.surface.as_ptr(), rects.as_ptr(), (rects.len() / 4) as egl::Int) };
            if ok == egl::TRUE {
                return Ok(());
            }
            return Err(format!("eglSwapBuffersWithDamage: {}", self.egl.get_error().map_or_else(|| "failed".into(), |e| e.to_string())));
        }
        self.egl.swap_buffers(self.display, target.surface).map_err(|e| format!("eglSwapBuffers: {e}"))
    }

    /// Copy `damage` from the desktop into the texture (all of it after a size change).
    /// Does nothing once the graphics pipeline draws the desktop.
    pub fn upload(&mut self, desk: &Desktop, damage: &[Rect]) -> Result<(), String> {
        if self.compositor.is_some() {
            // The desktop comes from the graphics pipeline. A server that goes back to
            // drawing without it isn't shown: say so, for it looks frozen.
            if desk.has_pixels() && !damage.is_empty() && !std::mem::replace(&mut self.classic_said, true) {
                eprintln!("the server draws outside the graphics pipeline it began; that isn't shown");
            }
            return Ok(());
        }
        let (w, h) = (desk.width, desk.height);
        if !desk.has_pixels() {
            return Ok(());
        }
        if damage.is_empty() && self.size == (w, h) {
            return Ok(());
        }
        if self.size != (w, h) {
            texture_fits(w, h, self.max_texture, "the desktop")?;
        }
        self.make_current()?;
        let at = |x: i32, y: i32| (y as usize * w as usize + x as usize) * 4;
        let gl = &self.gl;
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, w as i32);
            if self.size != (w, h) {
                clear_errors(gl);
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    w as i32,
                    h as i32,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&desk.pixels)),
                );
                // A texture the GPU couldn't make shows black: fall back (shm) instead.
                if let Some(e) = gl_error(gl) {
                    gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
                    return Err(format!("the {w}x{h} desktop texture: {e}"));
                }
                self.size = (w, h);
            } else {
                for r in damage {
                    let r = clip_rect(*r, w, h);
                    if r.width == 0 || r.height == 0 {
                        continue;
                    }
                    gl.tex_sub_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        r.x,
                        r.y,
                        r.width,
                        r.height,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(Some(&desk.pixels[at(r.x, r.y)..])),
                    );
                }
            }
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
        }
        self.mips_stale = true;
        Ok(())
    }

    /// Draw the `src` part of the desktop into `target`, scaled to `out` (the window in
    /// device pixels; the surface is resized to it first), and swap. The caller
    /// requests the frame callback first, since the swap commits the surface.
    pub fn draw(&mut self, target: &mut Target, src: Rect, out: (u32, u32)) -> Result<(), String> {
        self.draw_from(target, None, src, out, None)
    }

    /// As [`draw`](Self::draw), but at one texel per pixel from `src`'s top left corner,
    /// the rest black: for an `out` one pixel wider than `src` (an odd width, the desktop's
    /// even), which scaling would blur (issue #28).
    pub fn draw_unscaled(&mut self, target: &mut Target, src: Rect, out: (u32, u32)) -> Result<(), String> {
        self.draw_from(target, None, src, out, Some((false, false)))
    }

    /// As [`draw`](Self::draw), from the surface that shows RemoteApp window `window`
    /// (`src` in surface pixels). Call only once [`has_window`](Self::has_window).
    pub fn draw_window(&mut self, target: &mut Target, window: u64, src: Rect, out: (u32, u32)) -> Result<(), String> {
        self.draw_from(target, Some(window), src, out, None)
    }

    /// Draw RemoteApp window `window`, of remote size `size`, unscaled into an `out` that
    /// isn't that size (while the compositor resizes it), against the corners `anchor`
    /// names (right, bottom); the rest is filled with a plain colour. (Its surface may be
    /// larger than the window: only the window's part is drawn.)
    pub fn draw_window_unscaled(&mut self, target: &mut Target, window: u64, size: (u32, u32), out: (u32, u32), anchor: (bool, bool)) -> Result<(), String> {
        let Some((_, (dw, dh), _)) = self.window_texture(window) else { return Ok(()) };
        let src = Rect { x: 0, y: 0, width: size.0.min(dw) as i32, height: size.1.min(dh) as i32 };
        self.draw_from(target, Some(window), src, out, Some(anchor))
    }

    /// Fill `target` with black at `out` (a RemoteApp window with no picture yet, so its
    /// Wayland window can map).
    /// Make `target` current, with swap interval 0 from its first use: pacing comes from
    /// our own frame callbacks, and a swap at the default interval would have Mesa wait
    /// for a frame callback before the next one (a window minimized before it was ever
    /// shown gets none, and the session's thread would hang there).
    fn make_target_current(&mut self, target: &mut Target) -> Result<(), String> {
        self.egl
            .make_current(self.display, Some(target.surface), Some(target.surface), Some(self.context))
            .map_err(|e| format!("eglMakeCurrent: {e}"))?;
        if !target.interval_set {
            let _ = self.egl.swap_interval(self.display, 0);
            target.interval_set = true;
        }
        Ok(())
    }

    pub fn draw_blank(&mut self, target: &mut Target, out: (u32, u32)) -> Result<(), String> {
        let out = (out.0.max(1), out.1.max(1));
        target.resize(out);
        self.make_target_current(target)?;
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.viewport(0, 0, out.0 as i32, out.1 as i32);
            self.gl.clear_color(0.0, 0.0, 0.0, 1.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        unsafe { self.decorate(target) };
        // No picture to base the next frame's damage on.
        target.damage = None;
        target.last = None;
        self.swap(target, None)
    }

    /// The text labelled targets show over their title bar (drawn once, here; the
    /// same for every window). Does nothing if the text is unchanged.
    pub fn set_label(&mut self, text: &str, scale: f64) {
        if self.label.as_ref().is_some_and(|(t, ..)| t == text) && self.label_scale == scale {
            return;
        }
        let Some(img) = crate::ui::label(text, scale) else { return };
        self.label_scale = scale;
        self.label_made += 1;
        let _ = self.egl.make_current(self.display, None, None, Some(self.context));
        let gl = &self.gl;
        unsafe {
            if let Some((_, old, _)) = self.label.take() {
                gl.delete_texture(old);
            }
            let Ok(tex) = gl.create_texture() else { return };
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            for (p, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
                (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
            }
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                img.width as i32,
                img.height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&img.pixels[..])),
            );
            self.label = Some((text.to_string(), tex, (img.width, img.height)));
        }
    }

    /// Paint `target`'s outline and label, if it has them, over the frame just drawn
    /// (current, default framebuffer).
    unsafe fn decorate(&self, target: &Target) {
        let gl = &self.gl;
        let (w, h) = (target.out.0 as i32, target.out.1 as i32);
        // Windows draws the frame at the remote scale.
        let px = |v: i32| (f64::from(v) * target.scale).round() as i32;
        if let (true, Some((_, tex, (lw, lh)))) = (target.labelled, &self.label) {
            let (lw, lh) = (*lw as i32, *lh as i32);
            // Right-aligned against the caption buttons, centred on their height, in
            // the title bar's empty stretch; left out when the window is too narrow
            // to have one.
            let x = w - px(CAPTION_BUTTONS) - px(LABEL_GAP) - lw;
            let top = (px(CAPTION_HEIGHT) - lh).max(0) / 2;
            if x >= px(LABEL_ROOM) && h >= px(CAPTION_HEIGHT) {
                gl.viewport(x, h - top - lh, lw, lh);
                gl.use_program(Some(self.blend));
                gl.uniform_4_f32(self.blend_src.as_ref(), 0.0, 0.0, 1.0, 1.0);
                gl.bind_texture(glow::TEXTURE_2D, Some(*tex));
                gl.enable(glow::BLEND);
                gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
                gl.bind_vertex_array(Some(self.vao));
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                gl.disable(glow::BLEND);
            }
        }
        paint_outline(gl, target);
    }

    /// Whether a surface is mapped to RemoteApp window `window` (it has a picture).
    pub fn has_window(&self, window: u64) -> bool {
        self.window_texture(window).is_some()
    }

    /// Whether RemoteApp window `window`'s picture has alpha (else it draws opaque).
    pub fn window_alpha(&self, window: u64) -> bool {
        self.window_texture(window).is_some_and(|(.., alpha)| alpha)
    }

    fn draw_from(&mut self, target: &mut Target, window: Option<u64>, src: Rect, out: (u32, u32), unscaled: Option<(bool, bool)>) -> Result<(), String> {
        let (texture, (dw, dh), alpha) = match window {
            Some(w) => match self.window_texture(w) {
                Some(t) => t,
                None => return Ok(()),
            },
            None => (self.texture, self.size, false),
        };
        if dw == 0 || dh == 0 {
            return Ok(());
        }
        let src = clip_rect(src, dw, dh);
        let out = (out.0.max(1), out.1.max(1));
        target.resize(out);
        self.make_target_current(target)?;
        // Unscaled: the part of the picture that fits, at one texel per pixel.
        let (src, place) = match unscaled {
            Some(anchor) => unscaled_part(src, out, anchor),
            None => (src, (0, 0, out.0 as i32, out.1 as i32)),
        };
        let (w, h) = (src.width.max(1) as u32, src.height.max(1) as u32);
        let gl = &self.gl;
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            // Shrinking samples from mipmaps (trilinear), or fine detail such as text
            // aliases; they are rebuilt when the desktop changed since. (Not for a
            // RemoteApp window's surface, which shows at its own size.)
            let shrink = out.0 < w || out.1 < h;
            let mips = shrink && window.is_none();
            if mips && self.mips_stale {
                gl.generate_mipmap(glow::TEXTURE_2D);
                self.mips_stale = false;
            }
            let min = if mips { glow::LINEAR_MIPMAP_LINEAR } else { glow::LINEAR };
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, min as i32);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if unscaled.is_some() {
                gl.viewport(0, 0, out.0 as i32, out.1 as i32);
                gl.clear_color(0.0, 0.0, 0.0, if alpha || target.keyed { 0.0 } else { 1.0 });
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            gl.viewport(place.0, place.1, place.2, place.3);
            let keyed = target.keyed && !alpha && window.is_some();
            let (program, src_loc) = if alpha {
                (self.with_alpha, &self.alpha_src)
            } else if keyed {
                (self.keyed, &self.key_locs[0])
            } else {
                (self.program, &self.src_loc)
            };
            gl.use_program(Some(program));
            if program == self.program {
                set_sharp(gl, &self.sharp_locs, (dw, dh), (w, h), (place.2, place.3));
            }
            if keyed {
                gl.uniform_2_f32(self.key_locs[1].as_ref(), dw as f32, dh as f32);
                gl.uniform_2_f32(self.key_locs[2].as_ref(), (src.x + src.width) as f32, (src.y + src.height) as f32);
                gl.uniform_1_f32(self.key_locs[3].as_ref(), KEY_BAND * target.scale as f32);
                gl.uniform_1_f32(self.key_locs[4].as_ref(), MENU_BORDER * target.scale.round().max(1.0) as f32);
            }
            gl.uniform_4_f32(
                src_loc.as_ref(),
                src.x as f32 / dw as f32,
                src.y as f32 / dh as f32,
                w as f32 / dw as f32,
                h as f32 / dh as f32,
            );
            gl.bind_vertex_array(Some(self.vao));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
        unsafe { self.decorate(target) };
        // The whole frame is drawn either way; drawn as the last one was, only the
        // picture's damage differs from it, which is all the compositor needs to take
        // again. Another label (its text or scale changed) counts whole, as does a keyed
        // edge (it reaches into neighbouring pixels).
        let label = target.labelled.then_some(self.label_made);
        let key = DrawKey { window, texture, label, src, out, place, outline: target.outline, scale: target.scale, alpha };
        let base = target.last.replace(key) == Some(key) && !target.keyed;
        let damage = target.damage.take().filter(|_| base && self.swap_damage.is_some()).map(|d| swap_rects(&d, src, place, out));
        self.swap(target, damage.as_deref())
    }
}

impl Target {
    /// The surface at `out` from its next frame on. Before the surface is made current:
    /// a context that switches to a surface may take the surface's next buffer there and
    /// then, at the size it has (Mesa, where it presents through shared memory: software
    /// rendering, WSLg), and a new size given after that waits for the frame after. The
    /// frame drawn meanwhile showed a corner of the picture, stretched, for as long as
    /// nothing else changed: seen with two windows, when the other drew in between.
    fn resize(&mut self, out: (u32, u32)) {
        if out != self.out {
            if let Some(win) = &self.window {
                win.resize(out.0 as i32, out.1 as i32, 0, 0);
            }
            self.out = out;
        }
    }

    /// Draw a frame of [`OUTLINE_WIDTH`] pixels in `colour` over the edges of every
    /// picture from now on (`None`: none).
    pub fn set_outline(&mut self, colour: Option<[f32; 3]>) {
        self.outline = colour;
    }

    /// Remote pixels per logical pixel: the outline and label grow with it.
    pub fn set_scale(&mut self, scale: f64) {
        self.scale = scale;
    }

    /// The picture's pixels that changed (`damage`, in the picture drawn from: the
    /// desktop, or a RemoteApp window's surface) since this target's last frame, for
    /// the next one: the compositor then takes only that part again. Added up until a
    /// frame is swapped; without it the whole surface counts as changed.
    pub fn set_damage(&mut self, damage: &[Rect]) {
        let list = self.damage.get_or_insert_with(Vec::new);
        for r in damage {
            crate::desktop::add_damage(list, *r);
        }
    }

    /// The whole picture changed since this target's last frame (a RemoteApp window
    /// mapped another surface, or the graphics pipeline was reset): the next frame
    /// counts whole, whatever damage is added before it.
    pub fn damage_all(&mut self) {
        self.last = None;
    }

    /// Show the [`Gpu`]'s label (see [`Gpu::set_label`]) over the title bar of every
    /// picture from now on.
    pub fn set_labelled(&mut self, on: bool) {
        self.labelled = on;
    }

    /// Draw pure black near the edges of an opaque picture transparent from now on:
    /// the corners and shadow of Windows 11's menus, which arrive without alpha.
    pub fn set_keyed(&mut self, on: bool) {
        self.keyed = on;
    }

    /// The EGL surface size the last frame was drawn at.
    pub fn output_size(&self) -> (u32, u32) {
        self.out
    }

    /// The size (logical pixels) its surface was last said to be opaque over, if any.
    pub fn opaque(&self) -> Option<(u32, u32)> {
        self.opaque
    }

    /// Note the opaque region given its surface (see [`opaque`](Self::opaque)).
    pub fn set_opaque(&mut self, size: Option<(u32, u32)>) {
        self.opaque = size;
    }
}

impl Gpu {
    /// For a hosting app: draw the `src` part of the desktop scaled to `out` (device
    /// pixels) offscreen, and start reading back `rects` (in `out`'s pixels, top-left
    /// origin) into a pixel buffer, without waiting for the GPU. Only those rectangles
    /// are read, as only they changed. [`finish_read`](Self::finish_read) copies them
    /// out once the GPU is done. True if a read is now in flight, which the caller
    /// pairs with it; false if none started: [`READS`] are in flight already, or there
    /// is no desktop texture yet (before the first upload or graphics reset).
    /// The picture goes into `place` (in `out`, from the top left); black around it.
    pub fn start_read(&mut self, src: Rect, out: (u32, u32), place: Rect, rects: &[Rect]) -> Result<bool, String> {
        let (dw, dh) = self.size;
        let out = (out.0.max(1), out.1.max(1));
        if !self.can_start_read() || dw == 0 || dh == 0 {
            return Ok(false);
        }
        self.make_current()?;
        let gl = &self.gl;
        unsafe {
            if self.host.is_none() {
                let program = self::program(gl, VERTEX, FRAGMENT_RAW)?;
                gl.use_program(Some(program));
                if let Some(loc) = gl.get_uniform_location(program, "tex") {
                    gl.uniform_1_i32(Some(&loc), 0);
                }
                let src_loc = gl.get_uniform_location(program, "src");
                let sharp_locs = ["texels", "per"].map(|n| gl.get_uniform_location(program, n));
                let fbo = gl.create_framebuffer()?;
                let texture = gl.create_texture()?;
                let mut pbos = Vec::new();
                for _ in 0..READS {
                    pbos.push((gl.create_buffer()?, 0));
                }
                self.host = Some(HostDraw { program, src_loc, sharp_locs, fbo, texture, size: (0, 0), pbos, reads: Default::default() });
            }
            let h = self.host.as_mut().expect("just made");
            if h.size != out {
                // Checked like every other texture: one larger than the GPU takes, or
                // one it has no memory for, is an error (the session falls back to
                // the CPU copy), not a tab that stays black. Its size counts only once
                // it is really made, so a failed one is made again rather than used.
                h.size = (0, 0);
                texture_fits(out.0, out.1, self.max_texture, "the tab's picture")?;
                gl.bind_texture(glow::TEXTURE_2D, Some(h.texture));
                clear_errors(gl);
                gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, out.0 as i32, out.1 as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
                if let Some(e) = gl_error(gl) {
                    return Err(format!("the tab's picture, {}x{}: {e}", out.0, out.1));
                }
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(h.fbo));
                gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(h.texture), 0);
                if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                    return Err("offscreen framebuffer incomplete".into());
                }
                h.size = out;
            }
            let src = clip_rect(src, dw, dh);
            let (w, hgt) = (src.width.max(1) as u32, src.height.max(1) as u32);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            let shrink = out.0 < w || out.1 < hgt;
            if shrink && self.mips_stale {
                gl.generate_mipmap(glow::TEXTURE_2D);
                self.mips_stale = false;
            }
            let min = if shrink { glow::LINEAR_MIPMAP_LINEAR } else { glow::LINEAR };
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, min as i32);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(h.fbo));
            let full = Rect { x: 0, y: 0, width: out.0 as i32, height: out.1 as i32 };
            // Only what is read back is drawn.
            let (parts, len) = read_parts(rects, out);
            gl.enable(glow::SCISSOR_TEST);
            if let Some(r) = bounds(parts.iter().map(|(r, _)| *r)) {
                gl.scissor(r.x, out.1 as i32 - r.y - r.height, r.width, r.height);
            }
            if place != full {
                gl.viewport(0, 0, out.0 as i32, out.1 as i32);
                gl.clear_color(0.0, 0.0, 0.0, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            // GL's rows go bottom-up.
            gl.viewport(place.x, out.1 as i32 - place.y - place.height, place.width, place.height);
            gl.use_program(Some(h.program));
            set_sharp(gl, &h.sharp_locs, (dw, dh), (w, hgt), (place.width, place.height));
            gl.uniform_4_f32(h.src_loc.as_ref(), src.x as f32 / dw as f32, src.y as f32 / dh as f32, w as f32 / dw as f32, hgt as f32 / dh as f32);
            gl.bind_vertex_array(Some(self.vao));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.disable(glow::SCISSOR_TEST);
            // Each rectangle into the pixel buffer, one after another. GL's rows go
            // bottom-up: read each at its mirrored place (its rows are turned round
            // when copied out).
            let slot = (0..READS).find(|s| !h.reads.iter().any(|r| r.slot == *s)).expect("fewer than READS in flight");
            let pbo = &mut h.pbos[slot];
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(pbo.0));
            if len > pbo.1 {
                // Its size counts only once it is really allocated: a failed one is
                // tried again next time rather than read past.
                clear_errors(gl);
                gl.buffer_data_size(glow::PIXEL_PACK_BUFFER, len as i32, glow::STREAM_READ);
                if let Some(e) = gl_error(gl) {
                    pbo.1 = 0;
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                    gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                    return Err(format!("a {len}-byte pixel buffer: {e}"));
                }
                pbo.1 = len;
            }
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            for (r, at) in &parts {
                let gy = out.1 as i32 - r.y - r.height;
                gl.read_pixels(r.x, gy, r.width, r.height, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::BufferOffset(*at as u32));
            }
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            let fence = gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0)?;
            gl.flush();
            h.reads.push_back(Read { fence, slot, parts, len });
        }
        Ok(true)
    }

    /// Free the offscreen drawing for the tab (its framebuffer, texture, program and
    /// pixel buffers, as large as the tab), dropping the reads in flight: the session
    /// left the tab. Made again on the next read, if it comes back.
    pub fn drop_host(&mut self) {
        let Some(h) = self.host.take() else { return };
        if self.make_current().is_err() {
            return;
        }
        let gl = &self.gl;
        unsafe {
            for r in h.reads {
                gl.delete_sync(r.fence);
            }
            for (b, _) in h.pbos {
                gl.delete_buffer(b);
            }
            gl.delete_framebuffer(h.fbo);
            gl.delete_texture(h.texture);
            gl.delete_program(h.program);
        }
    }

    /// A read started by [`start_read`](Self::start_read) is in flight.
    pub fn reading(&self) -> bool {
        self.reads() > 0
    }

    /// How many reads are in flight.
    pub fn reads(&self) -> usize {
        self.host.as_ref().map_or(0, |h| h.reads.len())
    }

    /// Another read can start: fewer than [`READS`] are in flight.
    pub fn can_start_read(&self) -> bool {
        self.host.as_ref().is_none_or(|h| h.reads.len() < READS)
    }

    /// Copy the oldest read's rectangles into `dst` (XRGB8888, `stride` bytes a row, the
    /// read's size), once the GPU is done: false if it isn't yet (with `wait`, waits for
    /// it). Without `dst`, the read is dropped; on an error it is gone too.
    pub fn finish_read(&mut self, dst: Option<&mut [u8]>, stride: usize, wait: bool) -> Result<bool, String> {
        let Some(h) = self.host.as_mut() else { return Ok(true) };
        let Some(read) = h.reads.front() else { return Ok(true) };
        let egl = &self.egl;
        if let Err(e) = egl.make_current(self.display, NO_SURFACE, NO_SURFACE, Some(self.context)) {
            // An error finishes the read, as it does the caller's Reading for it: both
            // stay in step. Its fence goes with the context (it can't be deleted
            // without it).
            h.reads.pop_front();
            return Err(format!("eglMakeCurrent: {e}"));
        }
        let gl = &self.gl;
        unsafe {
            let timeout = if wait { 1_000_000_000 } else { 0 };
            let state = gl.client_wait_sync(read.fence, glow::SYNC_FLUSH_COMMANDS_BIT, timeout);
            if state == glow::TIMEOUT_EXPIRED && !wait {
                return Ok(false);
            }
            let read = h.reads.pop_front().expect("checked");
            gl.delete_sync(read.fence);
            if state == glow::WAIT_FAILED {
                return Err("waiting for the GPU failed".into());
            }
            let (Some(dst), true) = (dst, read.len > 0) else { return Ok(true) };
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(h.pbos[read.slot].0));
            let mapped = gl.map_buffer_range(glow::PIXEL_PACK_BUFFER, 0, read.len as i32, glow::MAP_READ_BIT);
            if mapped.is_null() {
                gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                return Err("couldn't map the read pixels".into());
            }
            let all = std::slice::from_raw_parts(mapped, read.len);
            for (r, at) in &read.parts {
                let row = r.width as usize * 4;
                for i in 0..r.height as usize {
                    let from = &all[at + (r.height as usize - 1 - i) * row..][..row];
                    let to = (r.y as usize + i) * stride + r.x as usize * 4;
                    if let Some(d) = dst.get_mut(to..to + row) {
                        d.copy_from_slice(from);
                    }
                }
            }
            gl.unmap_buffer(glow::PIXEL_PACK_BUFFER);
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
        }
        Ok(true)
    }
}

/// Width of a Windows 11 window's three caption buttons (minimize, maximize, close),
/// at 100 % remote scaling, in pixels (these grow with [`Target::set_scale`]).
const CAPTION_BUTTONS: i32 = 3 * 46;
/// Height of those buttons: the standard title bar's.
const CAPTION_HEIGHT: i32 = 32;
/// Space between the label and the caption buttons.
const LABEL_GAP: i32 = 12;
/// Title-bar width the label leaves free on its left (for the icon and title).
const LABEL_ROOM: i32 = 160;

/// Width of a [`Target`]'s outline, in logical pixels.
const OUTLINE_WIDTH: i32 = 2;

/// Paint `target`'s outline, if it has one, over the frame just drawn (current, default
/// framebuffer): four scissored clears along the edges.
unsafe fn paint_outline(gl: &glow::Context, target: &Target) {
    let Some([r, g, b]) = target.outline else { return };
    let (w, h) = (target.out.0 as i32, target.out.1 as i32);
    let t = ((f64::from(OUTLINE_WIDTH) * target.scale).round() as i32).max(1).min(w).min(h);
    gl.viewport(0, 0, w, h);
    gl.enable(glow::SCISSOR_TEST);
    gl.clear_color(r, g, b, 1.0);
    for (x, y, sw, sh) in [(0, 0, w, t), (0, h - t, w, t), (0, 0, t, h), (w - t, 0, t, h)] {
        gl.scissor(x, y, sw, sh);
        gl.clear(glow::COLOR_BUFFER_BIT);
    }
    gl.disable(glow::SCISSOR_TEST);
}

/// Compile the shaders and create the vertex array and the (empty) desktop texture.
unsafe fn setup_gl(gl: &glow::Context) -> Result<(glow::Program, glow::VertexArray, glow::Texture), String> {
    let program = program(gl, VERTEX, FRAGMENT)?;
    gl.use_program(Some(program));
    if let Some(loc) = gl.get_uniform_location(program, "tex") {
        gl.uniform_1_i32(Some(&loc), 0);
    }
    let vao = gl.create_vertex_array()?;
    let texture = gl.create_texture()?;
    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
    for (p, v) in [
        (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
        (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
        (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
        (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
    ] {
        gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
    }
    Ok((program, vao, texture))
}

/// Compile and link a vertex and fragment shader pair.
pub unsafe fn program(gl: &glow::Context, vertex: &str, fragment: &str) -> Result<glow::Program, String> {
    let program = gl.create_program()?;
    for (kind, src) in [(glow::VERTEX_SHADER, vertex), (glow::FRAGMENT_SHADER, fragment)] {
        let s = gl.create_shader(kind)?;
        gl.shader_source(s, src);
        gl.compile_shader(s);
        if !gl.get_shader_compile_status(s) {
            return Err(format!("shader: {}", gl.get_shader_info_log(s)));
        }
        gl.attach_shader(program, s);
        gl.delete_shader(s);
    }
    gl.link_program(program);
    if !gl.get_program_link_status(program) {
        return Err(format!("link: {}", gl.get_program_info_log(program)));
    }
    Ok(program)
}

impl Drop for Gpu {
    /// Free GL objects, then the context. Every [`Target`] must be gone first.
    fn drop(&mut self) {
        let _ = self.make_current();
        unsafe {
            if let Some(mut c) = self.compositor.take() {
                c.destroy(&self.gl);
            }
            self.gl.delete_texture(self.texture);
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_program(self.program);
        }
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
    }
}

impl Drop for Target {
    /// Release the EGL surface, then the wl_egl_window (the Wayland surface itself
    /// belongs to the window and outlives this). The context stays.
    fn drop(&mut self) {
        // Not current on a destroyed surface: switch to no surface first.
        let current = self.egl.get_current_context();
        if let Some(ctx) = current {
            let _ = self.egl.make_current(self.display, None, None, Some(ctx));
        }
        let _ = self.egl.destroy_surface(self.display, self.surface);
        self.window.take();
    }
}

/// What a read-back reads of `rects` (in an `out`-sized picture): each one clipped, at
/// its offset in the pixel buffer one after another, and the bytes in all. If they add
/// up to more than the box around them (they overlap), the box alone: every pixel read
/// once, and the buffer never larger than the picture.
fn read_parts(rects: &[Rect], out: (u32, u32)) -> (Vec<(Rect, usize)>, usize) {
    let clipped: Vec<Rect> = rects.iter().map(|r| clip_rect(*r, out.0, out.1)).filter(|r| r.width > 0 && r.height > 0).collect();
    let area = |r: &Rect| r.width as usize * r.height as usize;
    let sum: usize = clipped.iter().map(area).sum();
    let list = match bounds(clipped.iter().copied()) {
        Some(b) if sum > area(&b) => vec![b],
        _ => clipped,
    };
    let mut at = 0;
    let parts = list
        .into_iter()
        .map(|r| {
            let p = (r, at);
            at += area(&r) * 4;
            p
        })
        .collect();
    (parts, at)
}

/// Err if a `w`×`h` texture (`what`) is larger than the GPU takes (`max` each way; 0:
/// unknown): it would stay incomplete and show black, with nothing said.
fn texture_fits(w: u32, h: u32, max: u32, what: &str) -> Result<(), String> {
    if max > 0 && (w > max || h > max) {
        return Err(format!("{what}, {w}x{h}, is larger than this GPU's textures ({max} pixels at most each way)"));
    }
    Ok(())
}

/// Forget GL errors left by earlier calls, so that [`gl_error`] names the next one's.
unsafe fn clear_errors(gl: &glow::Context) {
    // Bounded: a lost context may report errors for good.
    for _ in 0..16 {
        if gl.get_error() == glow::NO_ERROR {
            break;
        }
    }
}

/// The smallest rectangle around `rects`.
fn bounds(rects: impl Iterator<Item = Rect>) -> Option<Rect> {
    rects.reduce(|a, b| {
        let (x, y) = (a.x.min(b.x), a.y.min(b.y));
        Rect { x, y, width: (a.x + a.width).max(b.x + b.width) - x, height: (a.y + a.height).max(b.y + b.height) - y }
    })
}

/// The error the calls since [`clear_errors`] raised, if any, in words.
unsafe fn gl_error(gl: &glow::Context) -> Option<String> {
    match gl.get_error() {
        glow::NO_ERROR => None,
        glow::OUT_OF_MEMORY => Some("the GPU is out of memory".into()),
        glow::INVALID_VALUE => Some("larger than the GPU allows".into()),
        e => Some(format!("GL error 0x{e:x}")),
    }
}

/// The surface pixels a change of the picture's `damage` reaches, `src` of the picture
/// being drawn at `place` (GL's viewport) in an `out` surface: as rectangles for
/// eglSwapBuffersWithDamage (x, y from the bottom left, width, height). Each is grown
/// for the filtering: by the texels one output pixel's samples span (mipmaps when
/// shrinking take a texel of the next level, up to twice the shrink each way), then by
/// two pixels for the linear blend, and kept within `place`.
fn swap_rects(damage: &[Rect], src: Rect, place: (i32, i32, i32, i32), out: (u32, u32)) -> Vec<egl::Int> {
    let (px, py, pw, ph) = place;
    if src.width <= 0 || src.height <= 0 || pw <= 0 || ph <= 0 {
        return Vec::new();
    }
    let (kx, ky) = (f64::from(pw) / f64::from(src.width), f64::from(ph) / f64::from(src.height));
    let shrink = (1.0 / kx).max(1.0 / ky);
    let m = if shrink > 1.0 { 2.0 * shrink.ceil() + 1.0 } else { 1.0 };
    // `place` from the top left.
    let top = out.1 as i32 - py - ph;
    let mut rects = Vec::new();
    for r in damage {
        let (x0, y0) = (r.x.max(src.x), r.y.max(src.y));
        let (x1, y1) = ((r.x + r.width).min(src.x + src.width), (r.y + r.height).min(src.y + src.height));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let map = |v: i32, from: i32, k: f64, grow: f64, at: i32, len: i32, up: bool| {
            let t = (f64::from(v - from) + grow) * k;
            let p = if up { t.ceil() as i32 + 2 } else { t.floor() as i32 - 2 };
            (at + p).clamp(at, at + len)
        };
        let (ox0, ox1) = (map(x0, src.x, kx, -m, px, pw, false), map(x1, src.x, kx, m, px, pw, true));
        let (oy0, oy1) = (map(y0, src.y, ky, -m, top, ph, false), map(y1, src.y, ky, m, top, ph, true));
        if ox1 > ox0 && oy1 > oy0 {
            rects.extend([ox0, out.1 as i32 - oy1, ox1 - ox0, oy1 - oy0]);
        }
    }
    rects
}

/// For an unscaled draw: the part of `src` (already clipped to its texture) that fits in
/// `out` at one texel per pixel, kept against the corners `anchor` names (right, bottom),
/// and where it goes in `out` as GL's viewport (x, y from the bottom left, width,
/// height). The part keeps `src`'s origin: a view of another monitor than the top-left
/// one shows that monitor's pixels.
fn unscaled_part(src: Rect, out: (u32, u32), (right, bottom): (bool, bool)) -> (Rect, (i32, i32, i32, i32)) {
    let (pw, ph) = ((src.width.max(1) as u32).min(out.0), (src.height.max(1) as u32).min(out.1));
    let sx = src.x + if right { src.width - pw as i32 } else { 0 };
    let sy = src.y + if bottom { src.height - ph as i32 } else { 0 };
    // GL's origin is the bottom-left corner.
    let vx = if right { out.0 - pw } else { 0 };
    let vy = if bottom { 0 } else { out.1 - ph };
    (Rect { x: sx, y: sy, width: pw as i32, height: ph as i32 }, (vx as i32, vy as i32, pw as i32, ph as i32))
}

/// `r` clipped to a `w`×`h` desktop (empty rectangles stay empty, at the origin).
pub fn clip_rect(r: Rect, w: u32, h: u32) -> Rect {
    let (x0, y0) = (r.x.clamp(0, w as i32), r.y.clamp(0, h as i32));
    let (x1, y1) = ((r.x + r.width).clamp(x0, w as i32), (r.y + r.height).clamp(y0, h as i32));
    Rect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_enlarged_picture_is_read_as_the_mean_by_area_of_the_texels_under_each_pixel() {
        // Only where it is enlarged, and shrunk neither way.
        assert_eq!(sharp((800, 600), (800, 600)), None);
        assert_eq!(sharp((800, 600), (400, 300)), None);
        assert_eq!(sharp((800, 600), (1600, 300)), None);
        assert_eq!(sharp((800, 600), (1600, 1200)), Some((0.5, 0.5)));
        assert_eq!(sharp((800, 600), (1000, 600)), Some((0.8, 1.0)));
        // Twice and three times the size: every pixel reads the middle of its texel,
        // an exact copy (to what a float rounds, far less than a 256th of a texel,
        // the least that would change a byte).
        for times in [2, 3, 4] {
            for pixel in 0..24 {
                let at = sharp_at((pixel as f32 + 0.5) / times as f32, 1.0 / times as f32);
                assert!((at - ((pixel / times) as f32 + 0.5)).abs() < 1e-5, "{times} times, pixel {pixel}: {at}");
            }
        }
        // Between: a pixel within one texel reads its middle; one across an edge reads
        // as far past the first texel's middle as the share of it that lies in the
        // second, which the sampler's linear blend makes the mean by area.
        for scale in [1.25_f32, 1.5, 1.75, 2.5, 1.1, 1.01] {
            for pixel in 0..200 {
                let (from, to) = (pixel as f32 / scale, (pixel + 1) as f32 / scale);
                let at = sharp_at((from + to) / 2.0, 1.0 / scale);
                let edge = to.floor();
                let expected = if edge <= from + 1e-4 || to - edge < 1e-4 { from.floor() + 0.5 } else { edge - 0.5 + (to - edge) / (to - from) };
                assert!((at - expected).abs() < 2e-3, "scale {scale}, pixel {pixel}: read at {at}, not {expected}");
            }
        }
        // Not enlarged that way (a pixel spans a whole texel): read where it is.
        for p in [0.5_f32, 1.25, 7.9] {
            assert!((sharp_at(p, 1.0) - p).abs() < 1e-6);
        }
    }

    #[test]
    fn clip_keeps_regions_inside() {
        let r = |x, y, width, height| Rect { x, y, width, height };
        assert_eq!(clip_rect(r(0, 0, 100, 50), 80, 40), r(0, 0, 80, 40));
        assert_eq!(clip_rect(r(-10, 5, 30, 10), 80, 40), r(0, 5, 20, 10));
        assert_eq!(clip_rect(r(90, 50, 10, 10), 80, 40), r(80, 40, 0, 0));
    }

    #[test]
    fn swap_damage_covers_what_the_filtering_reaches() {
        let r = |x, y, width, height| Rect { x, y, width, height };
        // 1:1: the rectangle, a texel and two pixels around it, from the bottom left.
        assert_eq!(swap_rects(&[r(10, 20, 5, 5)], r(0, 0, 100, 100), (0, 0, 100, 100), (100, 100)), [7, 72, 11, 11]);
        // Shrunk by 2 (mipmaps): five texels around it, then two pixels.
        assert_eq!(swap_rects(&[r(100, 100, 2, 2)], r(0, 0, 200, 200), (0, 0, 100, 100), (100, 100)), [45, 44, 11, 11]);
        // The second monitor shown: another monitor's change reaches nothing; one at
        // its corner stays within the surface.
        let view = r(1920, 0, 1920, 1080);
        assert!(swap_rects(&[r(0, 0, 1920, 1080)], view, (0, 0, 1920, 1080), (1920, 1080)).is_empty());
        assert_eq!(swap_rects(&[r(1920, 0, 10, 10)], view, (0, 0, 1920, 1080), (1920, 1080)), [0, 1067, 13, 13]);
        // Unscaled in a surface a column wider: within the picture's place.
        assert_eq!(swap_rects(&[r(0, 0, 1366, 768)], r(0, 0, 1366, 768), (0, 0, 1366, 768), (1367, 768)), [0, 0, 1366, 768]);
    }

    #[test]
    fn textures_past_the_gpus_limit_are_refused() {
        assert!(texture_fits(4096, 2160, 4096, "the desktop").is_ok());
        let e = texture_fits(5120, 1440, 4096, "the desktop").unwrap_err();
        assert!(e.contains("5120x1440") && e.contains("4096"), "{e}");
        assert!(texture_fits(1920, 4097, 4096, "a surface").is_err());
        assert!(texture_fits(20000, 20000, 0, "unknown limit").is_ok());
    }

    #[test]
    fn read_backs_read_each_pixel_once() {
        let r = |x, y, width, height| Rect { x, y, width, height };
        // Apart: each read, one after another, clipped to the picture.
        let (parts, len) = read_parts(&[r(0, 0, 10, 10), r(20, 0, 10, 10), r(95, 95, 10, 10)], (100, 100));
        assert_eq!(parts, vec![(r(0, 0, 10, 10), 0), (r(20, 0, 10, 10), 400), (r(95, 95, 5, 5), 800)]);
        assert_eq!(len, 900);
        // The whole tab listed many times (a scaled tab, frames merged): read once.
        let (parts, len) = read_parts(&[r(0, 0, 2560, 1440); 64], (2560, 1440));
        assert_eq!(parts, vec![(r(0, 0, 2560, 1440), 0)]);
        assert_eq!(len, 2560 * 1440 * 4);
        // Overlapping more than the box holds: the box.
        let (parts, _) = read_parts(&[r(0, 0, 10, 10), r(5, 0, 10, 10), r(0, 5, 15, 5)], (100, 100));
        assert_eq!(parts, vec![(r(0, 0, 15, 10), 0)]);
        assert_eq!(read_parts(&[r(200, 0, 5, 5)], (100, 100)), (Vec::new(), 0));
    }

    #[test]
    fn an_unscaled_view_keeps_its_origin() {
        let r = |x, y, width, height| Rect { x, y, width, height };
        // The second monitor, 1366x768 at x = 2560, in a window one pixel wider: its
        // own columns, 1:1 from the top left, the last column black.
        assert_eq!(unscaled_part(r(2560, 0, 1366, 768), (1367, 768), (false, false)), (r(2560, 0, 1366, 768), (0, 0, 1366, 768)));
        // A monitor below the primary, in a window a row shorter: against the bottom
        // edge, its bottom rows; GL's viewport at the bottom.
        assert_eq!(unscaled_part(r(0, 1080, 1920, 1080), (1920, 1079), (false, true)), (r(0, 1081, 1920, 1079), (0, 0, 1920, 1079)));
        // A RemoteApp window, from its surface's corner, against the right edge.
        assert_eq!(unscaled_part(r(0, 0, 800, 600), (700, 650), (true, false)), (r(100, 0, 700, 600), (0, 50, 700, 600)));
    }
}
