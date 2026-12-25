//! Decoded pictures for the renderer to put together on the GPU ([`remote::GfxOp::Video`]):
//! VA-API's stay in the GPU's memory and go over as dma-bufs, so that nothing is copied to
//! memory and back; any other goes over as NV12 in memory. Off unless asked for ([`enable`]).

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use remote::{Dmabuf, DmabufPlane, Nv12, VideoSource};

use super::{error, sys, Backend, H264Decoder, P};

/// Most pictures of one decoder the renderer may hold on the GPU, waiting to be drawn or
/// being drawn: they come out of a pool the decoder also needs. Past it they go by memory.
pub(crate) const MOST_HELD: usize = 8;
/// A decoder's first pictures go by memory, where the session can see that they are the
/// one-colour placeholder a server sends before the desktop (two pictures to a frame).
const FIRST_IN_MEMORY: u32 = 4;

const R8: u32 = u32::from_le_bytes(*b"R8  ");
const GR88: u32 = u32::from_le_bytes(*b"GR88");

static ENABLED: AtomicBool = AtomicBool::new(false);
/// The GPU's pictures couldn't be handed over: they go by memory from then on.
static REFUSED: AtomicBool = AtomicBool::new(false);
/// The latest picture stayed on the GPU.
static STAYED: AtomicBool = AtomicBool::new(false);
static SAID: AtomicBool = AtomicBool::new(false);

/// Have pictures put together on the GPU, or not. For decoders made afterwards.
pub fn enable(on: bool) {
    ENABLED.store(on, Ordering::Release);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

/// The latest picture went to the renderer without a copy, for the statistics.
pub fn stayed() -> bool {
    STAYED.load(Ordering::Relaxed)
}

fn refuse(why: &str) {
    if !REFUSED.swap(true, Ordering::AcqRel) {
        eprintln!("H.264: pictures can't stay on the GPU ({why}); copying them through memory");
    }
}

/// How many of a decoder's pictures are held on the GPU.
#[derive(Clone, Default)]
pub(crate) struct Held(Arc<AtomicUsize>);

/// A decoded picture (see [`VideoSource`]).
pub struct VideoFrame {
    size: (u32, u32),
    place: Place,
}

enum Place {
    Memory(Nv12),
    Gpu(GpuFrame),
}

/// A VA-API surface, and it mapped as dma-bufs.
struct GpuFrame {
    surface: *mut sys::AVFrame,
    drm: *mut sys::AVFrame,
    dmabuf: Dmabuf,
    held: Held,
}

// SAFETY: the frames are only read, and only copied from under libavutil's reference
// counts and libva's own locks.
unsafe impl Send for GpuFrame {}
unsafe impl Sync for GpuFrame {}

impl Drop for GpuFrame {
    fn drop(&mut self) {
        // SAFETY: ours, and freed once. The mapping goes before its surface.
        unsafe {
            sys::av_frame_free(&mut self.drm);
            sys::av_frame_free(&mut self.surface);
        }
        self.held.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl std::fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let place = if matches!(self.place, Place::Gpu(_)) { "on the GPU" } else { "in memory" };
        write!(f, "VideoFrame({}x{} {place})", self.size.0, self.size.1)
    }
}

impl VideoSource for VideoFrame {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn bytes(&self) -> usize {
        self.size.0 as usize * self.size.1 as usize * 3 / 2
    }

    fn dmabuf(&self) -> Option<Dmabuf> {
        match &self.place {
            Place::Memory(_) => None,
            Place::Gpu(g) => Some(g.dmabuf),
        }
    }

    fn nv12(&self) -> Result<Cow<'_, Nv12>, String> {
        match &self.place {
            Place::Memory(p) => Ok(Cow::Borrowed(p)),
            // SAFETY: a copy into a frame of our own.
            Place::Gpu(g) => unsafe {
                let mut to = sys::av_frame_alloc();
                if to.is_null() {
                    return Err("out of memory".into());
                }
                let made = match sys::av_hwframe_transfer_data(to, g.surface, 0) {
                    rc if rc < 0 => Err(format!("av_hwframe_transfer_data: {}", error(rc))),
                    _ => nv12(&*to, self.size),
                };
                sys::av_frame_free(&mut to);
                made.map(Cow::Owned)
            },
        }
    }

    fn refused(&self, why: &str) {
        refuse(why);
    }
}

impl H264Decoder {
    /// [`decode`](Self::decode), with the picture for the renderer to put together: left on
    /// the GPU where it can be, for a surface `width` pixels wide.
    pub fn decode_video(&mut self, data: &[u8], width: u32) -> Result<Option<Arc<VideoFrame>>, String> {
        self.leave = self.backend == Backend::Vaapi
            && !REFUSED.load(Ordering::Acquire)
            && self.made >= FIRST_IN_MEMORY
            && self.held.0.load(Ordering::Acquire) < MOST_HELD;
        let got = self.take(data);
        let left = std::mem::take(&mut self.leave);
        if !got? {
            return Ok(None);
        }
        self.made = self.made.saturating_add(1);
        // SAFETY: `frame` holds the picture just decoded, and `sw` its copy or nothing.
        unsafe {
            if left && self.backend == Backend::Vaapi && !self.in_software {
                match GpuFrame::new(self.frame, &self.held) {
                    Ok((g, size)) => {
                        STAYED.store(true, Ordering::Relaxed);
                        if !SAID.swap(true, Ordering::Relaxed) {
                            eprintln!("H.264: pictures stay on the GPU, {}x{}, modifier {:#x}", size.0, size.1, g.dmabuf.planes[0].modifier);
                        }
                        return Ok(Some(Arc::new(VideoFrame { size, place: Place::Gpu(g) })));
                    }
                    Err(e) => {
                        refuse(&e);
                        self.copy_back()?;
                    }
                }
            }
            STAYED.store(false, Ordering::Relaxed);
            let f = if (*self.sw).data[0].is_null() { &*self.frame } else { &*self.sw };
            if f.width <= 0 || f.height <= 0 || f.linesize[0] < f.width {
                return Err("bad picture layout".into());
            }
            // As far to the right as version 2 of the colours reads, where the rows go that
            // far.
            let wide = (width.div_ceil(32) * 32).max(f.width as u32).min(f.linesize[0] as u32) & !1;
            let size = (wide, f.height as u32 & !1);
            Ok(Some(Arc::new(VideoFrame { size, place: Place::Memory(nv12(f, size)?) })))
        }
    }
}

/// `size` of a picture in memory, as NV12 with packed rows. Rows shorter than that (a
/// stride that is) end in black.
unsafe fn nv12(f: &sys::AVFrame, size: (u32, u32)) -> Result<Nv12, String> {
    let (w, h) = (size.0 as usize, size.1 as usize);
    if f.data[0].is_null() || f.data[1].is_null() || f.height < size.1 as i32 || f.linesize[0] <= 0 || f.linesize[1] <= 0 {
        return Err("bad picture layout".into());
    }
    let row = |i: usize, y: usize| std::slice::from_raw_parts(f.data[i].add(y * f.linesize[i] as usize), f.linesize[i] as usize);
    let mut luma = Vec::with_capacity(w * h);
    for y in 0..h {
        let r = row(0, y);
        luma.extend_from_slice(&r[..w.min(r.len())]);
        luma.resize(w * (y + 1), 0);
    }
    let mut chroma = Vec::with_capacity(w * h / 2);
    if f.format == P::AV_PIX_FMT_NV12.0 {
        for y in 0..h / 2 {
            let r = row(1, y);
            chroma.extend_from_slice(&r[..w.min(r.len())]);
            chroma.resize(w * (y + 1), 128);
        }
    } else if f.format == P::AV_PIX_FMT_YUV420P.0 || f.format == P::AV_PIX_FMT_YUVJ420P.0 {
        if f.data[2].is_null() || f.linesize[2] <= 0 {
            return Err("bad picture layout".into());
        }
        for y in 0..h / 2 {
            chroma.extend(row(1, y).iter().zip(row(2, y)).take(w / 2).flat_map(|(&u, &v)| [u, v]));
            chroma.resize(w * (y + 1), 128);
        }
    } else {
        return Err(format!("unexpected pixel format {}", f.format));
    }
    Ok(Nv12 { luma, chroma })
}

impl GpuFrame {
    /// Keep the VA-API picture `frame`, decoded to its end, and map it. Also its size: the
    /// surface's, which may be a little more than the picture shows.
    unsafe fn new(frame: *const sys::AVFrame, held: &Held) -> Result<(Self, (u32, u32)), String> {
        let surface = sys::av_frame_clone(frame);
        let drm = sys::av_frame_alloc();
        held.0.fetch_add(1, Ordering::AcqRel);
        let none = DmabufPlane { fourcc: 0, modifier: 0, fd: -1, offset: 0, pitch: 0 };
        // From here on dropping it frees what there is.
        let mut g = Self { surface, drm, dmabuf: Dmabuf { planes: [none; 2] }, held: held.clone() };
        if surface.is_null() || drm.is_null() {
            return Err("out of memory".into());
        }
        if (*surface).hw_frames_ctx.is_null() {
            return Err("no surface pool".into());
        }
        let pool = &*((*(*surface).hw_frames_ctx).data as *const sys::AVHWFramesContext);
        if pool.sw_format != P::AV_PIX_FMT_NV12 {
            return Err(format!("surfaces of format {}", pool.sw_format.0));
        }
        wait(pool, surface)?;
        (*drm).format = P::AV_PIX_FMT_DRM_PRIME.0;
        let rc = sys::av_hwframe_map(drm, surface, sys::AV_HWFRAME_MAP_READ as i32);
        if rc < 0 {
            return Err(format!("av_hwframe_map: {}", error(rc)));
        }
        let d = ((*drm).data[0] as *const sys::AVDRMFrameDescriptor).as_ref().ok_or("no dma-buf")?;
        g.dmabuf = planes(d)?;
        let size = (u32::try_from(pool.width).unwrap_or(0) & !1, u32::try_from(pool.height).unwrap_or(0) & !1);
        if (size.0 as i32) < (*frame).width & !1 || (size.1 as i32) < (*frame).height & !1 || size.0 == 0 || size.1 == 0 {
            return Err("a surface smaller than its picture".into());
        }
        Ok((g, size))
    }
}

/// The two planes `d` describes, whether as two layers of one or one layer of two.
fn planes(d: &sys::AVDRMFrameDescriptor) -> Result<Dmabuf, String> {
    const NV12: u32 = u32::from_le_bytes(*b"NV12");
    let layers = d.layers.get(..usize::try_from(d.nb_layers).unwrap_or(0)).unwrap_or_default();
    let (y, uv) = match layers {
        [y, uv] if (y.nb_planes, uv.nb_planes, y.format, uv.format) == (1, 1, R8, GR88) => (y.planes[0], uv.planes[0]),
        [one] if (one.nb_planes, one.format) == (2, NV12) => (one.planes[0], one.planes[1]),
        _ => return Err(format!("planes of another kind: {:x?}", layers.iter().map(|l| (l.format, l.nb_planes)).collect::<Vec<_>>())),
    };
    let plane = |p: sys::AVDRMPlaneDescriptor, fourcc: u32| {
        let object = usize::try_from(p.object_index).ok().filter(|&i| i < d.nb_objects.max(0) as usize).and_then(|i| d.objects.get(i)).ok_or("a plane of no object")?;
        let small = |v: isize| u32::try_from(v).map_err(|_| "a plane out of range");
        Ok::<_, &str>(DmabufPlane { fourcc, modifier: object.format_modifier, fd: object.fd, offset: small(p.offset)?, pitch: small(p.pitch)? })
    };
    Ok(Dmabuf { planes: [plane(y, R8)?, plane(uv, GR88)?] })
}

/// Wait until the GPU has decoded `surface`: mapping it doesn't. libva is there already,
/// as libavutil's, so its function is looked up rather than linked.
unsafe fn wait(pool: &sys::AVHWFramesContext, surface: *const sys::AVFrame) -> Result<(), String> {
    type Sync = unsafe extern "C" fn(*mut std::ffi::c_void, u32) -> i32;
    let f = libc::dlsym(libc::RTLD_DEFAULT, c"vaSyncSurface".as_ptr());
    if f.is_null() {
        return Err("no vaSyncSurface".into());
    }
    let device = pool.device_ctx.as_ref().ok_or("no device")?;
    // An AVVAAPIDeviceContext, whose first member is the VADisplay.
    let display = *(device.hwctx as *const *mut std::ffi::c_void).as_ref().ok_or("no display")?;
    match std::mem::transmute::<*mut std::ffi::c_void, Sync>(f)(display, (*surface).data[3] as usize as u32) {
        0 => Ok(()),
        rc => Err(format!("vaSyncSurface: {rc}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(formats: &[(u32, usize)]) -> sys::AVDRMFrameDescriptor {
        // SAFETY: plain data, all zero.
        let mut d: sys::AVDRMFrameDescriptor = unsafe { std::mem::zeroed() };
        d.nb_objects = 1;
        d.objects[0].fd = 5;
        d.objects[0].format_modifier = 7;
        d.nb_layers = formats.len() as i32;
        let mut n = 0;
        for (l, &(format, count)) in d.layers.iter_mut().zip(formats) {
            (l.format, l.nb_planes) = (format, count as i32);
            for p in &mut l.planes[..count] {
                (p.offset, p.pitch) = (n * 4096, 64);
                n += 1;
            }
        }
        d
    }

    #[test]
    fn both_ways_to_describe_the_planes_are_read_and_no_other() {
        for formats in [&[(R8, 1), (GR88, 1)][..], &[(u32::from_le_bytes(*b"NV12"), 2)]] {
            let [y, uv] = planes(&descriptor(formats)).unwrap().planes;
            assert_eq!((y.fourcc, y.fd, y.modifier, y.offset, y.pitch), (R8, 5, 7, 0, 64));
            assert_eq!((uv.fourcc, uv.fd, uv.modifier, uv.offset, uv.pitch), (GR88, 5, 7, 4096, 64));
        }
        assert!(planes(&descriptor(&[(R8, 1)])).is_err());
        assert!(planes(&descriptor(&[])).is_err());
        let mut d = descriptor(&[(R8, 1), (GR88, 1)]);
        d.layers[1].planes[0].object_index = 1;
        assert!(planes(&d).is_err());
    }
}
