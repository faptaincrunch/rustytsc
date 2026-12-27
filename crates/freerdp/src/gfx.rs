//! Our own graphics pipeline (MS-RDPEGFX) for GPU presentation: instead of FreeRDP's GDI
//! drawing every surface on the CPU, each PDU becomes a [`GfxOp`] that the client runs
//! on the GPU (surfaces and cache slots as textures, the desktop composited from them).
//!
//! GDI still sets the channel up (codec contexts, the lock) and tears it down; we then
//! replace its callbacks ([`install`]). The callbacks run on the dynamic-channel thread.
//! They validate everything the server sends (surface ids and sizes, rectangles, cache
//! slots), decode bitmaps with FreeRDP's codecs into a per-surface staging buffer laid
//! out like GDI's surface (so the codecs work exactly as they do for GDI), and copy each
//! updated rectangle out into an [`GfxOp::Upload`]. Ops are batched from StartFrame to
//! EndFrame and handed to [`Handler::gfx_frame`](crate::Handler::gfx_frame) as one
//! [`GfxFrame`]; ops outside a frame go out at once.
//!
//! Surfaces and cache entries are kept in rdpgfx's own tables (Set/GetSurfaceData,
//! Set/GetCacheSlotData), as GDI does: rdpgfx checks cache slots against the negotiated
//! limit and frees what is left when the channel closes.

use std::ffi::c_void;
use std::sync::Mutex;

use crate::session::{guard, state, PIXEL_FORMAT_BGRA32 as BGRA32};
use crate::sys;
use crate::Rect;

pub use remote::{GfxFrame, GfxOp, MAX_BATCH_BYTES, MAX_BATCH_COVER};
use remote::{Held, Part, VideoPart};

/// Largest side of the desktop and of a surface (as `layout::MAX_DESKTOP_DIM`, and
/// FreeRDP's own limit; the protocol allows a surface 65535). A desktop may be many
/// monitors wide, and is one surface where the server draws it as one: for RemoteApp, and
/// for one monitor spanning ours. Their pixels are held to [`MAX_PIXELS`]. (Whether the
/// GPU can hold them is the front end's to say.)
const MAX_DESKTOP_SIDE: u32 = 32766;
/// Largest total of surface pixels (staging buffers are 4 bytes per pixel, and the GPU
/// keeps a texture per surface): enough for a few 8K desktops.
const MAX_PIXELS: u64 = 3 * 8192 * 8192;
/// Largest total of cached pixels (each slot is a GPU texture): 256 MB.
const MAX_CACHE_PIXELS: u64 = 64 * 1024 * 1024;
/// Most pixels one fill, copy, cache blit or H.264 update may cover, in surfaces of its
/// size: rdpgfx takes up to 65535 rectangles or points a PDU, each up to the whole
/// surface, which would keep the channel's thread (and the GPU) busy for many minutes.
/// Real updates cover a surface at most once or twice.
const MAX_COVER: u64 = 16;
/// Largest total of pixels in surfaces with an H.264 decoder: one 8K desktop, or eight
/// 4K monitors. Each decoder keeps up to 23 pictures of its surface's size (16 references,
/// the one being decoded and those handed out to be drawn, 1.5 bytes a pixel) plus the
/// GPU's 4:4:4 planes (3 bytes a pixel), so this bounds what a server's streams can make us
/// hold to about 2.5 GB, where the
/// surface budget alone would allow several times that.
const MAX_H264_PIXELS: u64 = 8192 * 8192;
/// Most H.264 decoders at once, however small their surfaces: each is a codec context
/// with buffers of its own, and a session of the GPU's decoder. Servers stream a desktop
/// as one surface a monitor (at most 16), or one a RemoteApp window.
const MAX_DECODERS: usize = 64;

/// Win32 error codes rdpgfx expects.
const OK: u32 = 0;
const ERROR_NOT_FOUND: u32 = 1168;
const ERROR_INVALID_DATA: u32 = 13;
const ERROR_INTERNAL_ERROR: u32 = 1359;
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;

/// Batching state for the channel (dynamic-channel thread only, behind a mutex for safety).
#[derive(Default)]
pub(crate) struct Pipeline {
    in_frame: bool,
    /// The channel is closing: its ops are gathered until it has ([`Pipeline::close`]).
    closing: bool,
    frame_id: u32,
    ops: Vec<GfxOp>,
    /// Bytes in `ops` (for [`MAX_BATCH_BYTES`]).
    bytes: usize,
    /// Pixels `ops` draw (for [`MAX_BATCH_COVER`]).
    cover: u64,
    /// Pixels all mapped surfaces show, scaled as the server asked (for [`MAX_PIXELS`]):
    /// what changes in a small surface is drawn at that size.
    shown: u64,
    /// Pixels in all live surfaces (for [`MAX_PIXELS`]).
    pixels: u64,
    /// Pixels in all cache slots (for [`MAX_CACHE_PIXELS`]).
    cache_pixels: u64,
    /// Pixels in all surfaces with an H.264 decoder (for [`MAX_H264_PIXELS`]).
    h264_pixels: u64,
    /// Those surfaces (for [`MAX_DECODERS`]).
    decoders: usize,
    /// A decoder was refused for [`MAX_H264_PIXELS`] or [`MAX_DECODERS`] (said once).
    h264_refused: bool,
    /// A frame just ended: hand its ops on with this id, even if there are none.
    ended: Option<u32>,
    /// When the frame being batched began to arrive.
    started: Option<std::time::Instant>,
    /// The size of the graphics channel's planar decoder (see [`crate::planar`]).
    planar: crate::planar::Fit,
    /// A copy's source, for a copy to several points of its own surface (kept up to
    /// [`SCRATCH_KEPT`] bytes between copies).
    scratch: Vec<u8>,
    /// Our capabilities as the channel sent them (a whole PDU), to restart the pipeline
    /// with ([`restart`]).
    caps: Vec<u8>,
    /// The capability version the server confirmed.
    version: u32,
    restarting: Restarting,
    recovery: Recovery,
}

/// How far a [`restart`] has come. Only the graphics reset that follows the server's
/// answer starts from nothing: one before it (a resize), or after a request that never got
/// one, leaves the server the surfaces and cache slots it goes on using.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Restarting {
    #[default]
    No,
    Asked,
    Confirmed,
}

impl Restarting {
    /// The server confirmed our capabilities.
    fn confirmed(&mut self) {
        if *self == Self::Asked {
            *self = Self::Confirmed;
        }
    }

    /// A graphics reset: whether it starts from nothing.
    fn reset(&mut self) -> bool {
        let anew = *self == Self::Confirmed;
        if anew {
            *self = Self::No;
        }
        anew
    }
}

/// What to do about an H.264 decoder that lost its reference pictures
/// (`media::H264Decoder::lost`): nothing it is sent shows until a keyframe, and a server
/// sends one only when a stream starts.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    /// Have the server start the graphics pipeline anew ([`restart`]).
    Restart,
    /// Have it draw the desktop afresh. Windows does, but without a keyframe (seen live on
    /// 2026-12-26: 50 s of updates after it, none that a new decoder could take).
    Refresh,
    /// Connect again: every stream starts anew.
    Reconnect,
}

/// The steps taken so far for a lost decoder: the next one when the last brought no
/// keyframe within [`Recovery::PAUSE`], as updates it can't decode keep coming.
#[derive(Default)]
struct Recovery {
    last: Option<(Step, std::time::Instant)>,
}

impl Recovery {
    const PAUSE: std::time::Duration = std::time::Duration::from_secs(3);
    /// After the last step, when to begin again.
    const AGAIN: std::time::Duration = std::time::Duration::from_secs(60);

    /// The step to take at `now`, if any. `restarts`: the server takes a [`restart`].
    fn next(&mut self, now: std::time::Instant, restarts: bool) -> Option<Step> {
        let first = if restarts { Step::Restart } else { Step::Refresh };
        let step = match self.last {
            None => first,
            Some((last, at)) => {
                let waited = now.saturating_duration_since(at);
                match last {
                    Step::Restart if waited >= Self::PAUSE => Step::Refresh,
                    Step::Refresh if waited >= Self::PAUSE => Step::Reconnect,
                    Step::Reconnect if waited >= Self::AGAIN => first,
                    _ => return None,
                }
            }
        };
        self.last = Some((step, now));
        Some(step)
    }
}

/// Most bytes [`Pipeline::scratch`] keeps after a copy.
const SCRATCH_KEPT: usize = 16 << 20;

impl Pipeline {
    /// The ops to hand on now, if any. A frame that ended goes out (to be acknowledged
    /// once shown), and updates outside a frame go out at once (as GDI's inter-frame
    /// update), but those of the channel's close together. A batch past MAX_BATCH_BYTES or
    /// MAX_BATCH_COVER goes out mid-frame (unacknowledged; the frame's end will be).
    fn batch(&mut self) -> Option<GfxFrame> {
        let full = self.bytes > MAX_BATCH_BYTES || self.cover > MAX_BATCH_COVER;
        let held = self.in_frame || self.closing;
        if !((!held && (!self.ops.is_empty() || self.ended.is_some())) || full) {
            return None;
        }
        let ops = std::mem::take(&mut self.ops);
        (self.bytes, self.cover) = (0, 0);
        let (frame_id, started) = if held { (None, None) } else { (self.ended.take(), self.started.take()) };
        Some(GfxFrame { ops, frame_id, started, whole: false })
    }

    /// Count the ops from `before` on, just added.
    fn count(&mut self, before: usize) {
        let new = self.ops.get(before..).unwrap_or_default();
        self.bytes += new.iter().map(GfxOp::bytes).sum::<usize>();
        self.cover += new.iter().map(GfxOp::cover).sum::<u64>();
    }

    /// Surface `s` is to show at `target` pixels. False if all surfaces together would
    /// then show more than [`MAX_PIXELS`].
    fn show(&mut self, s: &mut Surface, target: (u32, u32)) -> bool {
        let px = u64::from(target.0) * u64::from(target.1);
        let shown = self.shown - s.shown + px;
        if shown > MAX_PIXELS {
            return false;
        }
        (self.shown, s.shown) = (shown, px);
        true
    }

    /// The channel is closing: a frame it started will never end. Its ops go out as
    /// updates outside a frame, and so do the deletes and evictions of the close, which
    /// would otherwise be held for an EndFrame and dropped when the channel disconnects:
    /// the compositor would keep those surfaces and cache slots, uncounted. rdpgfx makes
    /// those one by one, thousands with a full cache: they are gathered until
    /// [`Pipeline::closed`], to go out as one.
    fn close(&mut self) {
        self.in_frame = false;
        self.started = None;
        self.closing = true;
    }

    /// The channel has closed: what it gathered may go out.
    fn closed(&mut self) {
        self.closing = false;
    }

    /// Surface `s` is going: give back what it counted against the budgets.
    fn release(&mut self, s: &Surface) {
        let px = u64::from(s.width) * u64::from(s.height);
        self.pixels -= px;
        self.shown -= s.shown;
        if s.h264.is_some() {
            self.h264_pixels -= px;
            self.decoders -= 1;
        }
    }

    /// Drop every surface and cache slot.
    ///
    /// # Safety
    /// `gfx` must be the live rdpgfx client context, on the channel's thread.
    unsafe fn forget_all(&mut self, gfx: *mut sys::RdpgfxClientContext) {
        for id in surface_ids(gfx) {
            if let Some(s) = surface(gfx, id) {
                self.release(s);
                drop_surface(gfx, id);
                self.ops.push(GfxOp::Delete { id });
            }
        }
        for slot in 1..=cache_slots(gfx) {
            if free_cache_slot(gfx, self, slot) {
                self.ops.push(GfxOp::Evict { slot });
            }
        }
    }

    /// Give surface `s` an H.264 decoder if it has none, within [`MAX_H264_PIXELS`] and
    /// [`MAX_DECODERS`]. False if it has none after all.
    fn decoder(&mut self, s: &mut Surface) -> bool {
        if s.h264.is_some() {
            return true;
        }
        let px = u64::from(s.width) * u64::from(s.height);
        if self.h264_pixels + px > MAX_H264_PIXELS || self.decoders >= MAX_DECODERS {
            if !std::mem::replace(&mut self.h264_refused, true) {
                eprintln!("H.264: surface {} ({}×{}) gets no decoder: the surfaces decoding H.264 would be more than {MAX_DECODERS}, or hold more than {MAX_H264_PIXELS} pixels", s.id, s.width, s.height);
            }
            return false;
        }
        match media::H264Decoder::keeping(s.width, s.height) {
            Ok(d) => {
                s.h264 = Some(d);
                self.h264_pixels += px;
                self.decoders += 1;
                true
            }
            Err(e) => {
                eprintln!("H.264: {e}");
                false
            }
        }
    }
}

/// What acknowledging frames needs, behind its own lock: the pipeline's is held while
/// bitmaps decode, and the session thread (which also carries input) mustn't wait for
/// that just to send an acknowledgement.
#[derive(Default)]
pub(crate) struct Acks {
    /// The rdpgfx context, while the channel is up.
    channel: Channel,
    /// Frames acknowledged so far on this channel (`totalFramesDecoded`).
    acked: u32,
}

/// The rdpgfx context pointer; only used under the [`Acks`] lock.
struct Channel(*mut sys::RdpgfxClientContext);

// Only dereferenced under the Acks mutex, while the channel is connected.
unsafe impl Send for Channel {}

impl Default for Channel {
    fn default() -> Self {
        Self(std::ptr::null_mut())
    }
}

/// What we keep per surface, in rdpgfx's surface table.
struct Surface {
    id: u16,
    /// Rounded up to 16, as GDI does (codecs may write up to that).
    width: u32,
    height: u32,
    /// The size the server created, which is what gets mapped to the desktop.
    mapped: (u32, u32),
    /// Pixels it shows on the desktop or in its window, once mapped (0 before).
    shown: u64,
    /// BGRA, GDI's layout: `stride` = width·4 rounded to 16, plus 16 for SIMD over-reads.
    staging: Vec<u8>,
    stride: u32,
    /// H.264 decoder, made on first use. (What it decodes is combined on the GPU, which
    /// keeps the surface's YUV 4:4:4 planes: [`GfxOp::Video`].)
    h264: Option<media::H264Decoder>,
    progressive: bool,
    /// ARGB: the alpha channel counts.
    alpha: bool,
}

/// A cache slot's contents size, in rdpgfx's cache table.
struct CacheEntry {
    width: u32,
    height: u32,
}

/// Replace GDI's graphics callbacks with ours (after GDI's pipeline is initialised, on
/// the rdpgfx channel's ChannelConnected). `gfx->custom` stays GDI's, which leads back to
/// the session context.
///
/// # Safety
/// `gfx` must be the live rdpgfx client context GDI was just attached to.
pub(crate) unsafe fn install(gfx: *mut sys::RdpgfxClientContext) {
    let g = &mut *gfx;
    g.OnOpen = Some(on_open);
    if let Some(send) = g.CapsAdvertise.filter(|&f| f as usize != caps_advertise as AdvertiseFn as usize) {
        *ADVERTISE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(send);
        g.CapsAdvertise = Some(caps_advertise);
    }
    g.CapsConfirm = Some(caps_confirm);
    g.ResetGraphics = Some(reset_graphics);
    g.StartFrame = Some(start_frame);
    g.EndFrame = Some(end_frame);
    g.SurfaceCommand = Some(surface_command);
    g.CreateSurface = Some(create_surface);
    g.DeleteSurface = Some(delete_surface);
    g.SolidFill = Some(solid_fill);
    g.SurfaceToSurface = Some(surface_to_surface);
    g.SurfaceToCache = Some(surface_to_cache);
    g.CacheToSurface = Some(cache_to_surface);
    g.EvictCacheEntry = Some(evict_cache_entry);
    g.CacheImportReply = Some(cache_import_reply);
    g.MapSurfaceToOutput = Some(map_surface_to_output);
    g.MapSurfaceToScaledOutput = Some(map_surface_to_scaled_output);
    g.MapSurfaceToWindow = Some(map_surface_to_window);
    g.MapSurfaceToScaledWindow = Some(map_surface_to_scaled_window);
    // GDI's output path is no longer used.
    g.UpdateSurfaces = None;
    g.UpdateSurfaceArea = None;
    // GDI's persistent cache import and export would take our CacheEntry for its own
    // gdiGfxCacheEntry, and the other way round. rdpgfx skips the import without one, and
    // the export (on close, with a persist file set) fails with only a log line.
    g.ImportCacheEntry = None;
    g.ExportCacheEntry = None;
    // FreeRDP's H.264 decoder, opened by GDI, is never used: each surface decodes with
    // its own (media::H264Decoder). It goes, and with it a reset's reopening it.
    if !g.codecs.is_null() && !(*g.codecs).h264.is_null() {
        sys::h264_context_free((*g.codecs).h264);
        (*g.codecs).h264 = std::ptr::null_mut();
    }
    // GDI sized the planar decoder to the desktop; ours grows with the pictures.
    if let (Some(ctx), false) = (context(gfx), g.codecs.is_null()) {
        state(ctx).gfx.lock().unwrap_or_else(std::sync::PoisonError::into_inner).planar.shrink((*g.codecs).planar);
        crate::planar::trim();
    }
}

/// Of the codecs `flags` names, the ones a graphics reset sizes anew: those our surface
/// commands take from `gfx->codecs`, but planar, which keeps the size of its pictures
/// (see crate::planar). H.264 is decoded by each surface's own decoder, so FreeRDP's
/// isn't reopened at every reset; NSCodec and interleaved aren't graphics pipeline codecs.
fn reset_flags(flags: u32) -> u32 {
    use sys::FreeRDP_CodecFlags as F;
    flags & !(F::FREERDP_CODEC_PLANAR | F::FREERDP_CODEC_AVC420 | F::FREERDP_CODEC_AVC444 | F::FREERDP_CODEC_NSCODEC | F::FREERDP_CODEC_INTERLEAVED)
}

/// The session context behind an rdpgfx context (GDI's, which we keep as `custom`).
unsafe fn context(gfx: *mut sys::RdpgfxClientContext) -> Option<*mut sys::rdpContext> {
    let gdi = (*gfx).custom as *mut sys::rdpGdi;
    if gdi.is_null() || (*gdi).context.is_null() {
        None
    } else {
        Some((*gdi).context)
    }
}

/// Run `f` with the pipeline state; errors (and panics) become `ERROR_INTERNAL_ERROR`.
unsafe fn with_pipeline(gfx: *mut sys::RdpgfxClientContext, f: impl FnOnce(&mut Pipeline) -> u32) -> u32 {
    guard(ERROR_INTERNAL_ERROR, || {
        let Some(ctx) = context(gfx) else { return ERROR_INTERNAL_ERROR };
        let mut p = state(ctx).gfx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = p.ops.len();
        let rc = f(&mut p);
        p.count(before);
        let batch = p.batch();
        drop(p);
        if let Some(frame) = batch {
            state(ctx).handler().gfx_frame(frame);
        }
        rc
    })
}

/// Our surface `id`, from rdpgfx's table.
unsafe fn surface<'a>(gfx: *mut sys::RdpgfxClientContext, id: u16) -> Option<&'a mut Surface> {
    let get = (*gfx).GetSurfaceData?;
    (get(gfx, id) as *mut Surface).as_mut()
}

/// The ids of all surfaces in rdpgfx's table.
unsafe fn surface_ids(gfx: *mut sys::RdpgfxClientContext) -> Vec<u16> {
    let Some(ids) = (*gfx).GetSurfaceIds else { return Vec::new() };
    let mut list: *mut u16 = std::ptr::null_mut();
    let mut count = 0u16;
    if ids(gfx, &mut list, &mut count) != OK || list.is_null() {
        return Vec::new();
    }
    let all = std::slice::from_raw_parts(list, count as usize).to_vec();
    libc_free(list as *mut c_void);
    all
}

/// Surface `id`'s size (rounded up to 16).
unsafe fn size(gfx: *mut sys::RdpgfxClientContext, id: u16) -> Option<(u32, u32)> {
    surface(gfx, id).map(|s| (s.width, s.height))
}

/// A rectangle (left, top, right, bottom; right/bottom exclusive) inside a `w`×`h`
/// surface, as a [`Rect`]. `None` if it isn't (GDI's `is_rect_valid`).
fn checked(left: u32, top: u32, right: u32, bottom: u32, w: u32, h: u32) -> Option<Rect> {
    if left > right || right > w || top > bottom || bottom > h {
        return None;
    }
    Some(Rect { x: left as i32, y: top as i32, width: (right - left) as i32, height: (bottom - top) as i32 })
}

impl Surface {
    /// The staging buffer, allocated on first use (white, as GDI's surfaces start).
    fn staging(&mut self) -> &mut Vec<u8> {
        if self.staging.is_empty() {
            self.staging = vec![0xFF; self.stride as usize * self.height as usize];
        }
        &mut self.staging
    }

    /// Copy `r` (inside the surface) out of the staging buffer as an upload.
    fn upload(&mut self, r: Rect) -> Option<GfxOp> {
        if r.width <= 0 || r.height <= 0 {
            return None;
        }
        Some(GfxOp::Upload { id: self.id, rect: r, bgra: self.read_staging(r) })
    }

    /// The staging buffer's pixels of `r` (inside the surface), row after row.
    fn read_staging(&mut self, r: Rect) -> Vec<u8> {
        let mut bgra = Vec::new();
        self.read_staging_into(r, &mut bgra);
        bgra
    }

    /// [`Surface::read_staging`] into `bgra` (emptied first), to reuse its memory.
    fn read_staging_into(&mut self, r: Rect, bgra: &mut Vec<u8>) {
        let stride = self.stride as usize;
        let row = r.width.max(0) as usize * 4;
        let s = self.staging();
        bgra.clear();
        bgra.reserve(row * r.height.max(0) as usize);
        for y in r.y as usize..(r.y + r.height.max(0)) as usize {
            let at = y * stride + r.x as usize * 4;
            bgra.extend_from_slice(&s[at..at + row]);
        }
    }

    /// Copy `r` to `(x, y)` within the staging buffer (both inside the surface), rows
    /// moved in place in the order that reads each source row before it is overwritten:
    /// a scroll needs no copy of the rectangle on the side.
    fn move_staging(&mut self, r: Rect, x: i32, y: i32) {
        let stride = self.stride as usize;
        let (row, rows) = (r.width.max(0) as usize * 4, r.height.max(0) as usize);
        if row == 0 {
            return;
        }
        let s = self.staging();
        let mut step = |i: usize| {
            let from = (r.y as usize + i) * stride + r.x as usize * 4;
            s.copy_within(from..from + row, (y as usize + i) * stride + x as usize * 4);
        };
        if y > r.y {
            (0..rows).rev().for_each(&mut step);
        } else {
            (0..rows).for_each(&mut step);
        }
    }

    /// Copy `r` of this surface's staging buffer to `(x, y)` of `dst`'s (another
    /// surface; both inside their surface), row by row.
    fn copy_staging_to(&mut self, r: Rect, dst: &mut Surface, x: i32, y: i32) {
        let (stride, to_stride) = (self.stride as usize, dst.stride as usize);
        let row = r.width.max(0) as usize * 4;
        if row == 0 {
            return;
        }
        let (s, d) = (self.staging(), dst.staging());
        for i in 0..r.height.max(0) as usize {
            let from = (r.y as usize + i) * stride + r.x as usize * 4;
            let to = (y as usize + i) * to_stride + x as usize * 4;
            d[to..to + row].copy_from_slice(&s[from..from + row]);
        }
    }

    // Fills and copies run on the GPU, and in the staging buffer too: a codec that
    // writes only part of its rectangle (ClearCodec without its residual layer) uploads
    // the rest from there, which must be what the surface shows. Not mirrored: cache
    // blits, H.264 and alpha updates (the GPU's alone; ClearCodec rarely shares a surface
    // with them).

    /// `rects` (inside the surface) filled with `bgra` in the staging buffer.
    fn fill_staging(&mut self, rects: &[Rect], bgra: [u8; 4]) {
        let stride = self.stride as usize;
        let s = self.staging();
        for r in rects {
            for y in r.y as usize..(r.y + r.height.max(0)) as usize {
                let at = y * stride + r.x as usize * 4;
                for px in s[at..at + r.width.max(0) as usize * 4].as_chunks_mut::<4>().0 {
                    px.copy_from_slice(&bgra);
                }
            }
        }
    }

    /// `rows` (from [`Surface::read_staging`], `width` pixels a row) written to the
    /// staging buffer at `(x, y)`, inside the surface.
    fn write_staging(&mut self, x: i32, y: i32, width: i32, rows: &[u8]) {
        let stride = self.stride as usize;
        let row = width.max(0) as usize * 4;
        if row == 0 {
            return;
        }
        let s = self.staging();
        for (i, src) in rows.chunks_exact(row).enumerate() {
            let at = (y as usize + i) * stride + x as usize * 4;
            s[at..at + row].copy_from_slice(src);
        }
    }
}


// ---------------------------------------------------------------------------------------
// Frames and the desktop

/// A desktop of this size is one we take.
fn desktop_fits(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= MAX_DESKTOP_SIDE && h <= MAX_DESKTOP_SIDE && u64::from(w) * u64::from(h) <= MAX_PIXELS
}

unsafe extern "C" fn reset_graphics(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_RESET_GRAPHICS_PDU) -> u32 {
    let (w, h) = ((*pdu).width, (*pdu).height);
    if !desktop_fits(w, h) {
        if w > 0 && h > 0 {
            guard((), || refuse(gfx, "desktop", w, h));
        }
        return ERROR_INVALID_DATA;
    }
    let rc = with_pipeline(gfx, |p| {
        let Some(ctx) = context(gfx) else { return ERROR_INTERNAL_ERROR };
        let settings = (*ctx).settings;
        use sys::FreeRDP_Settings_Keys_UInt32 as U;
        if sys::freerdp_settings_set_uint32(settings, U::FreeRDP_DesktopWidth, w) == 0
            || sys::freerdp_settings_set_uint32(settings, U::FreeRDP_DesktopHeight, h) == 0
        {
            return ERROR_INTERNAL_ERROR;
        }
        // The server restarted the pipeline because we asked: it knows none of the old
        // surfaces and cache slots any more, and won't delete them.
        if p.restarting.reset() {
            p.forget_all(gfx);
        }
        p.recovery = Recovery::default();
        // Staging buffers start over white, like the GPU surfaces.
        for id in surface_ids(gfx) {
            if let Some(s) = surface(gfx, id) {
                s.staging.fill(0xFF);
            }
        }
        if !(*gfx).codecs.is_null() {
            let flags = reset_flags(sys::freerdp_settings_get_codecs_flags(settings));
            if sys::freerdp_client_codecs_reset((*gfx).codecs, flags, w, h) == 0 {
                return ERROR_INTERNAL_ERROR;
            }
        }
        p.ops.push(GfxOp::Reset { width: w, height: h });
        // The surfaces were deleted and the codecs made anew: give back what they held.
        crate::planar::trim();
        OK
    });
    // Not inside: the update lock comes before the pipeline's, as in a paint.
    if rc == OK {
        release_gdi_picture(gfx);
    }
    rc
}

/// Give back the memory of GDI's picture of the desktop, which only classic updates draw
/// on: a server using the pipeline sends none. The buffer stays, and holds memory again
/// where something does draw. Under the update lock: this is the channels' thread, and a
/// resize on the session's frees the buffer.
unsafe fn release_gdi_picture(gfx: *mut sys::RdpgfxClientContext) {
    #[cfg(target_os = "linux")]
    {
        // Whole steps of 64 KB, which any page size divides.
        const STEP: usize = 1 << 16;
        let Some(ctx) = context(gfx) else { return };
        let update = (*ctx).update;
        sys::rdp_update_lock(update);
        let gdi = &*((*gfx).custom as *const sys::rdpGdi);
        if !gdi.primary_buffer.is_null() {
            let start = gdi.primary_buffer as usize;
            let end = start + gdi.stride as usize * gdi.height.max(0) as usize;
            let (from, to) = (start.next_multiple_of(STEP), end / STEP * STEP);
            if from < to {
                // Private memory of this process, all inside the buffer: it reads as zeros after.
                libc::madvise(from as *mut c_void, to - from, libc::MADV_DONTNEED);
            }
        }
        sys::rdp_update_unlock(update);
    }
}

unsafe extern "C" fn start_frame(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_START_FRAME_PDU) -> u32 {
    with_pipeline(gfx, |p| {
        p.in_frame = true;
        p.frame_id = (*pdu).frameId;
        p.started = Some(std::time::Instant::now());
        OK
    })
}

unsafe extern "C" fn end_frame(gfx: *mut sys::RdpgfxClientContext, _pdu: *const sys::RDPGFX_END_FRAME_PDU) -> u32 {
    // Leaving the frame makes `with_pipeline` hand the batch on, with its id.
    with_pipeline(gfx, |p| {
        p.in_frame = false;
        p.ended = Some(p.frame_id);
        OK
    })
}

/// The channel opened: advertise our capabilities as usual, but leave frame
/// acknowledgements to us ([`ack`]): a frame is acknowledged once it is on screen, so
/// the server sends no faster than we show.
unsafe extern "C" fn on_open(gfx: *mut sys::RdpgfxClientContext, caps: *mut sys::BOOL, acks: *mut sys::BOOL) -> u32 {
    if !caps.is_null() {
        *caps = 1;
    }
    if !acks.is_null() {
        *acks = 0;
    }
    eprintln!("graphics: GPU pipeline, frames acknowledged once shown");
    guard(ERROR_INTERNAL_ERROR, || {
        let Some(ctx) = context(gfx) else { return ERROR_INTERNAL_ERROR };
        let mut a = state(ctx).gfx_acks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        a.channel = Channel(gfx);
        a.acked = 0;
        drop(a);
        wrap_channel(gfx);
        OK
    })
}

/// Sends a CapsAdvertise.
type AdvertiseFn = unsafe extern "C" fn(*mut sys::RdpgfxClientContext, *const sys::RDPGFX_CAPS_ADVERTISE_PDU) -> u32;

/// rdpgfx's own, which [`caps_advertise`] stands in front of (the same for every channel).
static ADVERTISE: Mutex<Option<AdvertiseFn>> = Mutex::new(None);

/// Our capabilities go out: keep them for a [`restart`].
unsafe extern "C" fn caps_advertise(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_CAPS_ADVERTISE_PDU) -> u32 {
    if !pdu.is_null() && !(*pdu).capsSets.is_null() {
        let bytes = caps_pdu(std::slice::from_raw_parts((*pdu).capsSets, (*pdu).capsSetCount as usize));
        with_pipeline(gfx, |p| {
            p.caps = bytes;
            OK
        });
    }
    let send = *ADVERTISE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    send.map_or(ERROR_INTERNAL_ERROR, |f| f(gfx, pdu))
}

/// RDPGFX_CAPS_ADVERTISE_PDU (MS-RDPEGFX 2.2.2.18), as rdpgfx writes it.
fn caps_pdu(sets: &[sys::RDPGFX_CAPSET]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&0x0012u16.to_le_bytes()); // RDPGFX_CMDID_CAPSADVERTISE
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&[0; 4]); // the length, below
    b.extend_from_slice(&(sets.len() as u16).to_le_bytes());
    for s in sets {
        let len = s.length.clamp(4, 64);
        b.extend_from_slice(&s.version.to_le_bytes());
        b.extend_from_slice(&len.to_le_bytes());
        b.extend_from_slice(&s.flags.to_le_bytes());
        b.resize(b.len() + len as usize - 4, 0);
    }
    let len = (b.len() as u32).to_le_bytes();
    b[4..8].copy_from_slice(&len);
    b
}

/// The server confirmed our capabilities, at the start or after a [`restart`]: frames are
/// counted from here.
unsafe extern "C" fn caps_confirm(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_CAPS_CONFIRM_PDU) -> u32 {
    with_pipeline(gfx, |p| {
        let Some(ctx) = context(gfx) else { return ERROR_INTERNAL_ERROR };
        p.version = pdu.as_ref().and_then(|c| c.capsSet.as_ref()).map_or(0, |s| s.version);
        p.restarting.confirmed();
        state(ctx).gfx_acks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).acked = 0;
        OK
    })
}

/// Have the server start the graphics pipeline anew (new surfaces, new streams) by sending
/// it our capabilities `caps` again. Servers that confirmed version 10.3 or later take
/// that; Microsoft's client does it when its graphics fail. Written to the channel here:
/// rdpgfx's own send would drop everything until the server confirms them, and one that
/// doesn't answer would leave the picture still for good. Channel thread only.
unsafe fn restart(gfx: *mut sys::RdpgfxClientContext, caps: &[u8]) -> bool {
    let plugin = (*gfx).handle as *mut sys::GENERIC_DYNVC_PLUGIN;
    if caps.is_empty() || plugin.is_null() || (*plugin).listener_callback.is_null() {
        return false;
    }
    let callback = (*(*plugin).listener_callback).channel_callback;
    if callback.is_null() || (*callback).channel.is_null() {
        return false;
    }
    let channel = (*callback).channel;
    (*channel).Write.is_some_and(|write| write(channel, caps.len() as u32, caps.as_ptr(), std::ptr::null_mut()) == OK)
}

/// Take `step` for a lost decoder (outside the pipeline's lock).
unsafe fn recover(gfx: *mut sys::RdpgfxClientContext, step: Step) {
    let Some(ctx) = context(gfx) else { return };
    match step {
        Step::Restart => {
            eprintln!("graphics: asking the server to start the graphics anew");
            let pipeline = || state(ctx).gfx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let caps = pipeline().caps.clone();
            // (The answer comes on this thread, so not before this has noted the request.)
            if restart(gfx, &caps) {
                pipeline().restarting = Restarting::Asked;
            } else {
                eprintln!("graphics: asking failed");
            }
        }
        Step::Refresh => state(ctx).request_refresh(),
        Step::Reconnect => state(ctx).request_reconnect(),
    }
}

/// A channel callback's OnClose.
type CloseFn = unsafe extern "C" fn(*mut sys::IWTSVirtualChannelCallback) -> u32;

/// The OnClose [`on_close`] stands in front of (FreeRDP's generic one, which ends in
/// rdpgfx's; the same for every channel).
static CLOSE: Mutex<Option<CloseFn>> = Mutex::new(None);

/// A channel callback's OnDataReceived.
type DataFn = unsafe extern "C" fn(*mut sys::IWTSVirtualChannelCallback, *mut sys::wStream) -> u32;

/// The OnDataReceived [`on_data`] stands in front of (rdpgfx's; the same for every
/// channel).
static DATA: Mutex<Option<DataFn>> = Mutex::new(None);

/// Without the GPU, FreeRDP's GDI draws what the channel brings and acknowledges it: only
/// watch the channel, once it opens, for a message that can't be followed ([`on_data`]).
///
/// # Safety
/// As for [`install`].
pub(crate) unsafe fn watch(gfx: *mut sys::RdpgfxClientContext) {
    (*gfx).OnOpen = Some(on_open_watched);
}

/// The channel opened, on the way without the GPU: capabilities and acknowledgements stay
/// FreeRDP's.
unsafe extern "C" fn on_open_watched(gfx: *mut sys::RdpgfxClientContext, _caps: *mut sys::BOOL, _acks: *mut sys::BOOL) -> u32 {
    guard(ERROR_INTERNAL_ERROR, || {
        if let Some(iface) = open_channel(gfx) {
            wrap_data(iface);
        }
        OK
    })
}

/// The callbacks of the open channel, if there is one.
unsafe fn open_channel<'a>(gfx: *mut sys::RdpgfxClientContext) -> Option<&'a mut sys::IWTSVirtualChannelCallback> {
    let plugin = ((*gfx).handle as *mut sys::GENERIC_DYNVC_PLUGIN).as_ref()?;
    let callback = plugin.listener_callback.as_ref()?.channel_callback.as_mut()?;
    Some(&mut callback.iface)
}

/// Put [`on_close`] in front of the open channel's OnClose. rdpgfx frees the channel
/// callback there, which [`ack`] writes through, and only reports the channel
/// disconnected afterwards (on the channel thread, while acks come from the session's).
/// And [`on_data`] in front of its OnDataReceived.
unsafe fn wrap_channel(gfx: *mut sys::RdpgfxClientContext) {
    let Some(iface) = open_channel(gfx) else { return };
    if let Some(close) = iface.OnClose.filter(|&f| f as usize != on_close as CloseFn as usize) {
        *CLOSE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(close);
        iface.OnClose = Some(on_close);
    }
    wrap_data(iface);
}

/// Put [`on_data`] in front of the channel's OnDataReceived.
unsafe fn wrap_data(iface: &mut sys::IWTSVirtualChannelCallback) {
    if let Some(data) = iface.OnDataReceived.filter(|&f| f as usize != on_data as DataFn as usize) {
        *DATA.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(data);
        iface.OnDataReceived = Some(on_data);
    }
}

/// The rdpgfx context a channel callback belongs to, if it has one (never null).
unsafe fn gfx_of(callback: *mut sys::IWTSVirtualChannelCallback) -> Option<*mut sys::RdpgfxClientContext> {
    let plugin = (*(callback as *mut sys::GENERIC_CHANNEL_CALLBACK)).plugin.as_ref()?;
    let gfx: *mut sys::RdpgfxClientContext = plugin.pInterface.cast();
    (!gfx.is_null()).then_some(gfx)
}

/// Graphics arrived. On an error, ours or rdpgfx's own, FreeRDP closes the channel and
/// goes on without: nothing would show from then on, so the session is told. (A close the
/// server asks for, or the session's end, doesn't come through here; nor does a connection
/// that is going count, see [`connection_gone`].)
unsafe extern "C" fn on_data(callback: *mut sys::IWTSVirtualChannelCallback, data: *mut sys::wStream) -> u32 {
    let receive = *DATA.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let rc = receive.map_or(OK, |f| f(callback, data));
    if rc != OK && !connection_gone(rc) {
        guard((), || {
            eprintln!("graphics: the server's message can't be followed (error {rc})");
            if let Some(ctx) = gfx_of(callback).and_then(|gfx| context(gfx)) {
                state(ctx).graphics_failed();
            }
        });
    }
    rc
}

/// Whether an error says that what the channel runs on is gone, as an answer to the server
/// (GDI acknowledges a frame as part of following it) may find: that is the connection's
/// end, not the graphics'. FreeRDP itself takes `NOT_CONNECTED` as sent, and takes the
/// channels' thread down while they still count as connected, so none of these is
/// expected. Neither rdpgfx nor what draws gives one for a message.
fn connection_gone(rc: u32) -> bool {
    matches!(rc, sys::CHANNEL_RC_NOT_CONNECTED | sys::CHANNEL_RC_BAD_CHANNEL_HANDLE | sys::CHANNEL_RC_BAD_INIT_HANDLE | sys::CHANNEL_RC_NOT_OPEN)
}

/// The channel is closing: forget it for [`ack`] (an ack in flight finishes first, and
/// none starts after), leave any frame it started ([`Pipeline::close`]), then close it
/// as before and hand on what that deleted.
unsafe extern "C" fn on_close(callback: *mut sys::IWTSVirtualChannelCallback) -> u32 {
    let gfx = guard(None, || {
        let gfx = gfx_of(callback)?;
        if let Some(ctx) = context(gfx) {
            let mut a = state(ctx).gfx_acks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if a.channel.0 == gfx {
                a.channel = Channel::default();
            }
        }
        Some(gfx)
    });
    let with = |f: fn(&mut Pipeline)| {
        if let Some(gfx) = gfx {
            with_pipeline(gfx, |p| {
                f(p);
                OK
            });
        }
    };
    with(Pipeline::close);
    let close = *CLOSE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let rc = close.map_or(OK, |f| f(callback));
    // (`callback` is freed now; the context behind `gfx` lives as long as the plugin.)
    with(Pipeline::closed);
    rc
}

/// Acknowledge frame `frame_id` (session thread). Nothing if the channel is gone.
pub(crate) fn ack(acks: &Mutex<Acks>, frame_id: u32) {
    let mut a = acks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let gfx = a.channel.0;
    if gfx.is_null() {
        return;
    }
    a.acked = a.acked.wrapping_add(1);
    // QUEUE_DEPTH_UNAVAILABLE: we don't report a queue (frames are paced instead).
    let pdu = sys::RDPGFX_FRAME_ACKNOWLEDGE_PDU { queueDepth: 0, frameId: frame_id, totalFramesDecoded: a.acked };
    unsafe {
        if let Some(f) = (*gfx).FrameAcknowledge {
            let _ = f(gfx, &pdu);
        }
    }
}

/// The channel closed: forget it ([`on_close`] already has, before rdpgfx freed it, and
/// handed on the ops of the frame it left and the deletes of the close, so none are
/// left to drop here).
pub(crate) fn disconnected(pipeline: &Mutex<Pipeline>, acks: &Mutex<Acks>) {
    acks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).channel = Channel::default();
    let mut p = pipeline.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    p.close();
    p.closed();
    p.ops.clear();
    (p.bytes, p.cover) = (0, 0);
    p.ended = None;
    p.restarting = Restarting::No;
    p.recovery = Recovery::default();
}

// ---------------------------------------------------------------------------------------
// Surfaces

/// A surface of this size is one we take, if there is room for its pixels.
fn surface_fits(w: u32, h: u32) -> bool {
    (1..=MAX_DESKTOP_SIDE).contains(&w) && (1..=MAX_DESKTOP_SIDE).contains(&h)
}

/// A surface or desktop (`what`) we can't take: rdpgfx closes the graphics channel on it,
/// and nothing would show from then on, so the session ends and says why.
unsafe fn refuse(gfx: *mut sys::RdpgfxClientContext, what: &str, width: u32, height: u32) {
    eprintln!("graphics: the server's {width}x{height} {what} is more than this client takes");
    if let Some(ctx) = context(gfx) {
        state(ctx).refuse_picture(width, height);
    }
}

unsafe extern "C" fn create_surface(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_CREATE_SURFACE_PDU) -> u32 {
    let pdu = &*pdu;
    with_pipeline(gfx, |p| {
        let align = |v: u32| v.div_ceil(16) * 16;
        let (w, h) = (align(u32::from(pdu.width)), align(u32::from(pdu.height)));
        if !surface_fits(pdu.width.into(), pdu.height.into()) {
            refuse(gfx, "surface", pdu.width.into(), pdu.height.into());
            return ERROR_INVALID_DATA;
        }
        // A surface with this id already exists: drop it first.
        if let Some(old) = surface(gfx, pdu.surfaceId) {
            p.release(old);
            drop_surface(gfx, pdu.surfaceId);
            p.ops.push(GfxOp::Delete { id: pdu.surfaceId });
        }
        let px = u64::from(w) * u64::from(h);
        if p.pixels + px > MAX_PIXELS {
            refuse(gfx, "surface", pdu.width.into(), pdu.height.into());
            return ERROR_NOT_ENOUGH_MEMORY;
        }
        let stride = (w * 4).div_ceil(16) * 16 + 16;
        let alpha = pdu.pixelFormat == GFX_PIXEL_FORMAT_ARGB_8888;
        let s = Box::new(Surface { id: pdu.surfaceId, width: w, height: h, mapped: (pdu.width.into(), pdu.height.into()), shown: 0, staging: Vec::new(), stride, h264: None, progressive: false, alpha });
        let Some(set) = (*gfx).SetSurfaceData else { return ERROR_INTERNAL_ERROR };
        let raw = Box::into_raw(s);
        let rc = set(gfx, pdu.surfaceId, raw as *mut c_void);
        if rc != OK {
            drop(Box::from_raw(raw));
            return rc;
        }
        p.pixels += px;
        p.ops.push(GfxOp::Create { id: pdu.surfaceId, width: w, height: h, alpha });
        OK
    })
}

/// Take surface `id` out of rdpgfx's table and free it (and its progressive context).
unsafe fn drop_surface(gfx: *mut sys::RdpgfxClientContext, id: u16) {
    let (Some(get), Some(set)) = ((*gfx).GetSurfaceData, (*gfx).SetSurfaceData) else { return };
    let raw = get(gfx, id) as *mut Surface;
    let _ = set(gfx, id, std::ptr::null_mut());
    if raw.is_null() {
        return;
    }
    let s = Box::from_raw(raw);
    let codecs = (*gfx).codecs;
    if s.progressive && !codecs.is_null() && !(*codecs).progressive.is_null() {
        sys::progressive_delete_surface_context((*codecs).progressive, id);
    }
}

unsafe extern "C" fn delete_surface(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_DELETE_SURFACE_PDU) -> u32 {
    let id = (*pdu).surfaceId;
    with_pipeline(gfx, |p| {
        if let Some(s) = surface(gfx, id) {
            p.release(s);
            drop_surface(gfx, id);
            p.ops.push(GfxOp::Delete { id });
        }
        OK
    })
}

unsafe extern "C" fn map_surface_to_output(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_MAP_SURFACE_TO_OUTPUT_PDU) -> u32 {
    let pdu = &*pdu;
    map(gfx, pdu.surfaceId, pdu.outputOriginX, pdu.outputOriginY, None)
}

unsafe extern "C" fn map_surface_to_scaled_output(
    gfx: *mut sys::RdpgfxClientContext,
    pdu: *const sys::RDPGFX_MAP_SURFACE_TO_SCALED_OUTPUT_PDU,
) -> u32 {
    let pdu = &*pdu;
    map(gfx, pdu.surfaceId, pdu.outputOriginX, pdu.outputOriginY, Some((pdu.targetWidth, pdu.targetHeight)))
}

/// Map surface `id` to the desktop at (`x`, `y`), optionally scaled to `target`.
unsafe fn map(gfx: *mut sys::RdpgfxClientContext, id: u16, x: u32, y: u32, target: Option<(u32, u32)>) -> u32 {
    with_pipeline(gfx, |p| {
        let Some(s) = surface(gfx, id) else { return ERROR_NOT_FOUND };
        if x > MAX_DESKTOP_SIDE || y > MAX_DESKTOP_SIDE {
            return ERROR_INVALID_DATA;
        }
        // The mapped size is what the server created (before rounding up to 16).
        let (w, h) = s.mapped;
        let target = target.unwrap_or((w, h));
        if target.0 == 0 || target.1 == 0 || target.0 > MAX_DESKTOP_SIDE || target.1 > MAX_DESKTOP_SIDE {
            return ERROR_INVALID_DATA;
        }
        if !p.show(s, target) {
            return ERROR_NOT_ENOUGH_MEMORY;
        }
        p.ops.push(GfxOp::Map { id, x: x as i32, y: y as i32, width: w, height: h, target });
        OK
    })
}

unsafe extern "C" fn map_surface_to_window(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_MAP_SURFACE_TO_WINDOW_PDU) -> u32 {
    let pdu = &*pdu;
    map_window(gfx, pdu.surfaceId, pdu.windowId, (pdu.mappedWidth, pdu.mappedHeight), None)
}

unsafe extern "C" fn map_surface_to_scaled_window(
    gfx: *mut sys::RdpgfxClientContext,
    pdu: *const sys::RDPGFX_MAP_SURFACE_TO_SCALED_WINDOW_PDU,
) -> u32 {
    let pdu = &*pdu;
    map_window(gfx, pdu.surfaceId, pdu.windowId, (pdu.mappedWidth, pdu.mappedHeight), Some((pdu.targetWidth, pdu.targetHeight)))
}

/// Map surface `id` to RemoteApp window `window`: its top-left `mapped` part, optionally
/// scaled to `target`.
unsafe fn map_window(gfx: *mut sys::RdpgfxClientContext, id: u16, window: u64, mapped: (u32, u32), target: Option<(u32, u32)>) -> u32 {
    with_pipeline(gfx, |p| {
        let Some(s) = surface(gfx, id) else { return ERROR_NOT_FOUND };
        // The mapped part can't be larger than the surface the server created.
        let (w, h) = (mapped.0.min(s.mapped.0), mapped.1.min(s.mapped.1));
        let target = target.unwrap_or((w, h));
        if w == 0 || h == 0 || target.0 == 0 || target.1 == 0 || target.0 > MAX_DESKTOP_SIDE || target.1 > MAX_DESKTOP_SIDE {
            return ERROR_INVALID_DATA;
        }
        if !p.show(s, target) {
            return ERROR_NOT_ENOUGH_MEMORY;
        }
        p.ops.push(GfxOp::MapWindow { id, window, width: w, height: h, target, surface: (s.width, s.height) });
        OK
    })
}

// ---------------------------------------------------------------------------------------
// Fills, copies and the cache

unsafe extern "C" fn solid_fill(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_SOLID_FILL_PDU) -> u32 {
    let pdu = &*pdu;
    with_pipeline(gfx, |p| {
        let Some(s) = surface(gfx, pdu.surfaceId) else { return ERROR_NOT_FOUND };
        let rects = slice(pdu.fillRects, pdu.fillRectCount);
        let mut out = Vec::with_capacity(rects.len());
        let mut cover = Cover::new(s.width, s.height);
        for r in rects {
            // Clipped to the surface, as GDI's `intersect_rect` does.
            let right = u32::from(r.right).min(s.width);
            let bottom = u32::from(r.bottom).min(s.height);
            let Some(c) = checked(u32::from(r.left), u32::from(r.top), right, bottom, s.width, s.height) else {
                return ERROR_INVALID_DATA;
            };
            if !cover.add(c.width as u32, c.height as u32, 1) {
                return ERROR_INVALID_DATA;
            }
            if c.width > 0 && c.height > 0 {
                out.push(c);
            }
        }
        let c = pdu.fillPixel;
        let a = if s.alpha { c.XA } else { 0xFF };
        s.fill_staging(&out, [c.B, c.G, c.R, a]);
        p.ops.push(GfxOp::Fill { id: pdu.surfaceId, rects: out, bgra: [c.B, c.G, c.R, a] });
        OK
    })
}

unsafe extern "C" fn surface_to_surface(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_SURFACE_TO_SURFACE_PDU) -> u32 {
    let pdu = &*pdu;
    with_pipeline(gfx, |p| {
        // Sizes only: source and destination may be the same surface.
        let Some((sw, sh)) = size(gfx, pdu.surfaceIdSrc) else { return ERROR_NOT_FOUND };
        let Some((dw, dh)) = size(gfx, pdu.surfaceIdDest) else { return ERROR_NOT_FOUND };
        let r = pdu.rectSrc;
        let Some(rect) = checked(r.left.into(), r.top.into(), r.right.into(), r.bottom.into(), sw, sh) else {
            return ERROR_INVALID_DATA;
        };
        let points = slice(pdu.destPts, pdu.destPtsCount);
        if !Cover::new(dw, dh).add(rect.width as u32, rect.height as u32, points.len() as u64) {
            return ERROR_INVALID_DATA;
        }
        let mut to = Vec::new();
        for pt in points {
            let (x, y) = (u32::from(pt.x), u32::from(pt.y));
            if checked(x, y, x + rect.width as u32, y + rect.height as u32, dw, dh).is_none() {
                return ERROR_INVALID_DATA;
            }
            to.push((x as i32, y as i32));
        }
        // Every point gets the source's pixels as they were before this PDU.
        if pdu.surfaceIdSrc == pdu.surfaceIdDest {
            let Some(s) = surface(gfx, pdu.surfaceIdSrc) else { return ERROR_NOT_FOUND };
            if let [(x, y)] = to[..] {
                // A scroll: rows moved in place.
                s.move_staging(rect, x, y);
            } else {
                // A copy may overwrite the source the next one reads: copied out first.
                s.read_staging_into(rect, &mut p.scratch);
                for &(x, y) in &to {
                    s.write_staging(x, y, rect.width, &p.scratch);
                }
                if p.scratch.capacity() > SCRATCH_KEPT {
                    p.scratch = Vec::new();
                }
            }
        } else {
            // Two surfaces: two boxes in rdpgfx's table, so both can be borrowed.
            let (Some(src), Some(dst)) = (surface(gfx, pdu.surfaceIdSrc), surface(gfx, pdu.surfaceIdDest)) else {
                return ERROR_NOT_FOUND;
            };
            for &(x, y) in &to {
                src.copy_staging_to(rect, dst, x, y);
            }
        }
        p.ops.push(GfxOp::Copy { src: pdu.surfaceIdSrc, dst: pdu.surfaceIdDest, rect, to });
        OK
    })
}

unsafe extern "C" fn surface_to_cache(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_SURFACE_TO_CACHE_PDU) -> u32 {
    let pdu = &*pdu;
    with_pipeline(gfx, |p| {
        let Some(s) = surface(gfx, pdu.surfaceId) else { return ERROR_NOT_FOUND };
        let r = pdu.rectSrc;
        let Some(rect) = checked(r.left.into(), r.top.into(), r.right.into(), r.bottom.into(), s.width, s.height) else {
            return ERROR_INVALID_DATA;
        };
        if rect.width == 0 || rect.height == 0 {
            return ERROR_INVALID_DATA;
        }
        store(gfx, p, pdu.surfaceId, rect, pdu.cacheSlot)
    })
}

/// Store `rect` of surface `id` in cache slot `slot` (rdpgfx checks the number), in place
/// of whatever it held. That one's texture is used again if it fits, so it isn't evicted
/// first; it is if the new picture is refused: otherwise it would stay on the GPU
/// uncounted, past MAX_CACHE_PIXELS.
unsafe fn store(gfx: *mut sys::RdpgfxClientContext, p: &mut Pipeline, id: u16, rect: Rect, slot: u16) -> u32 {
    let replaces = free_cache_slot(gfx, p, slot);
    let px = rect.width as u64 * rect.height as u64;
    let rc = match (*gfx).SetCacheSlotData {
        _ if p.cache_pixels + px > MAX_CACHE_PIXELS => ERROR_NOT_ENOUGH_MEMORY,
        None => ERROR_INTERNAL_ERROR,
        Some(set) => {
            let raw = Box::into_raw(Box::new(CacheEntry { width: rect.width as u32, height: rect.height as u32 }));
            let rc = set(gfx, slot, raw as *mut c_void);
            if rc != OK {
                drop(Box::from_raw(raw));
            }
            rc
        }
    };
    if rc == OK {
        p.cache_pixels += px;
        p.ops.push(GfxOp::ToCache { id, rect, slot });
    } else if replaces {
        p.ops.push(GfxOp::Evict { slot });
    }
    rc
}

unsafe extern "C" fn cache_to_surface(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_CACHE_TO_SURFACE_PDU) -> u32 {
    let pdu = &*pdu;
    with_pipeline(gfx, |p| {
        let Some(s) = surface(gfx, pdu.surfaceId) else { return ERROR_NOT_FOUND };
        let (sw, sh) = (s.width, s.height);
        let Some(get) = (*gfx).GetCacheSlotData else { return ERROR_INTERNAL_ERROR };
        let Some(e) = (get(gfx, pdu.cacheSlot) as *const CacheEntry).as_ref() else { return ERROR_NOT_FOUND };
        let points = slice(pdu.destPts, pdu.destPtsCount);
        if !Cover::new(sw, sh).add(e.width, e.height, points.len() as u64) {
            return ERROR_INVALID_DATA;
        }
        let mut to = Vec::new();
        for pt in points {
            let (x, y) = (u32::from(pt.x), u32::from(pt.y));
            if checked(x, y, x + e.width, y + e.height, sw, sh).is_none() {
                return ERROR_INVALID_DATA;
            }
            to.push((x as i32, y as i32));
        }
        p.ops.push(GfxOp::FromCache { slot: pdu.cacheSlot, id: pdu.surfaceId, width: e.width, height: e.height, to });
        OK
    })
}

/// How many cache slots rdpgfx has (as it counts them: it logs an error for one past them).
unsafe fn cache_slots(gfx: *mut sys::RdpgfxClientContext) -> u16 {
    use sys::FreeRDP_Settings_Keys_Bool as B;
    let Some(ctx) = context(gfx) else { return 0 };
    let s = crate::settings::SettingsRef::from_raw((*ctx).settings);
    if s.get_bool(B::FreeRDP_GfxSmallCache) { 4096 } else { 25600 }
}

/// Free cache slot `slot`'s entry, if any (rdpgfx keeps the pointer).
unsafe fn free_cache_slot(gfx: *mut sys::RdpgfxClientContext, p: &mut Pipeline, slot: u16) -> bool {
    let (Some(get), Some(set)) = ((*gfx).GetCacheSlotData, (*gfx).SetCacheSlotData) else { return false };
    let raw = get(gfx, slot) as *mut CacheEntry;
    if raw.is_null() {
        return false;
    }
    let _ = set(gfx, slot, std::ptr::null_mut());
    let e = Box::from_raw(raw);
    p.cache_pixels = p.cache_pixels.saturating_sub(u64::from(e.width) * u64::from(e.height));
    true
}

unsafe extern "C" fn evict_cache_entry(gfx: *mut sys::RdpgfxClientContext, pdu: *const sys::RDPGFX_EVICT_CACHE_ENTRY_PDU) -> u32 {
    let slot = (*pdu).cacheSlot;
    with_pipeline(gfx, |p| {
        if free_cache_slot(gfx, p, slot) {
            p.ops.push(GfxOp::Evict { slot });
        }
        OK
    })
}

/// Persistent bitmap caching isn't offered, so the server sends no import reply worth
/// acting on.
unsafe extern "C" fn cache_import_reply(_gfx: *mut sys::RdpgfxClientContext, _pdu: *const sys::RDPGFX_CACHE_IMPORT_REPLY_PDU) -> u32 {
    OK
}

// ---------------------------------------------------------------------------------------
// Bitmaps

unsafe extern "C" fn surface_command(gfx: *mut sys::RdpgfxClientContext, cmd: *const sys::RDPGFX_SURFACE_COMMAND) -> u32 {
    if cmd.is_null() {
        return ERROR_INVALID_DATA;
    }
    let cmd = &*cmd;
    let mut step = None;
    let rc = with_pipeline(gfx, |p| {
        let Ok(id) = u16::try_from(cmd.surfaceId) else { return ERROR_NOT_FOUND };
        let Some(s) = surface(gfx, id) else { return ERROR_NOT_FOUND };
        let codecs = (*gfx).codecs;
        if codecs.is_null() {
            return ERROR_INTERNAL_ERROR;
        }
        let Some(rect) = checked(cmd.left, cmd.top, cmd.right, cmd.bottom, s.width, s.height) else {
            return ERROR_INVALID_DATA;
        };
        let data = (cmd.data, cmd.length);
        use sys::RDPGFX_CODECID as C;
        let updated: Result<Vec<Rect>, u32> = match cmd.codecId {
            C::RDPGFX_CODECID_UNCOMPRESSED => uncompressed(s, cmd, rect),
            C::RDPGFX_CODECID_PLANAR => {
                // Decoded at (0, 0) of a destination starting at the picture: FreeRDP's
                // scratch is addressed by the destination position, so the decoder
                // needs only the picture's size (`rect` is inside the surface).
                let stride = s.stride;
                let at = rect.y as usize * stride as usize + rect.x as usize * 4;
                let ok = p.planar.fit((*codecs).planar, cmd.width, cmd.height)
                    && sys::freerdp_bitmap_decompress_planar(
                        (*codecs).planar,
                        data.0,
                        data.1,
                        cmd.width,
                        cmd.height,
                        s.staging().as_mut_ptr().add(at),
                        BGRA32,
                        stride,
                        0,
                        0,
                        cmd.width,
                        cmd.height,
                        0,
                    ) != 0;
                if ok { Ok(vec![rect]) } else { Err(ERROR_INTERNAL_ERROR) }
            }
            C::RDPGFX_CODECID_CLEARCODEC => {
                let (w, h, stride) = (s.width, s.height, s.stride);
                let Some(ctx) = context(gfx) else { return ERROR_INTERNAL_ERROR };
                let rc = sys::clear_decompress(
                    (*codecs).clear,
                    data.0,
                    data.1,
                    cmd.width,
                    cmd.height,
                    s.staging().as_mut_ptr(),
                    BGRA32,
                    stride,
                    cmd.left,
                    cmd.top,
                    w,
                    h,
                    &(*(*ctx).gdi).palette,
                );
                if rc < 0 { Err(ERROR_INTERNAL_ERROR) } else { Ok(vec![rect]) }
            }
            C::RDPGFX_CODECID_CAVIDEO => remotefx(s, (*codecs).rfx, cmd),
            C::RDPGFX_CODECID_CAPROGRESSIVE => progressive(s, (*codecs).progressive, cmd, p.frame_id),
            C::RDPGFX_CODECID_AVC420 | C::RDPGFX_CODECID_AVC444 | C::RDPGFX_CODECID_AVC444v2 => {
                // YUV goes to the GPU as is; a failed update is skipped (see below).
                // FreeRDP converts AVC444 with its reverse chroma filter, AVC420 without.
                let filter = cmd.codecId != C::RDPGFX_CODECID_AVC420;
                if !p.decoder(s) {
                    return OK;
                }
                let (parts, updated) = avc(s, cmd);
                // A decoder that fell back to software without its reference pictures
                // shows nothing right until a keyframe: get one (see `Step`).
                if s.h264.as_ref().is_some_and(|d| d.lost()) {
                    let restarts = !p.caps.is_empty() && p.version >= sys::RDPGFX_CAPVERSION::RDPGFX_CAPVERSION_103;
                    step = p.recovery.next(std::time::Instant::now(), restarts);
                }
                if !parts.is_empty() {
                    let rects = disjoint(updated, s.width, s.height);
                    p.ops.push(GfxOp::Video { id, parts, rects, filter });
                }
                return OK;
            }
            // Alpha for an ARGB surface (RemoteApp's layered windows; the desktop is
            // opaque). Only the alpha changes, on the GPU: the staging buffer may not
            // hold the current colours.
            C::RDPGFX_CODECID_ALPHA => {
                if !s.alpha {
                    return OK;
                }
                // (A command without data has a null pointer, which no slice may have.)
                let bytes = if data.0.is_null() { &[][..] } else { std::slice::from_raw_parts(data.0, data.1 as usize) };
                match decode_alpha(bytes, rect.width as usize, rect.height as usize) {
                    Some(alpha) => {
                        p.ops.push(GfxOp::UploadAlpha { id, rect, alpha });
                        return OK;
                    }
                    None => Err(ERROR_INVALID_DATA),
                }
            }
            _ => Ok(Vec::new()),
        };
        match updated {
            Ok(rects) => {
                for r in coalesce(rects, s.width, s.height) {
                    if let Some(op) = s.upload(r) {
                        p.ops.push(op);
                    }
                }
                OK
            }
            // A bitmap that fails to decode is skipped, as GDI does for H.264; the
            // session goes on.
            Err(_) => OK,
        }
    });
    if let Some(step) = step {
        recover(gfx, step);
    }
    rc
}

/// Raw pixels in the command's format, converted into the staging buffer.
unsafe fn uncompressed(s: &mut Surface, cmd: &sys::RDPGFX_SURFACE_COMMAND, rect: Rect) -> Result<Vec<Rect>, u32> {
    let bpp = bytes_per_pixel(cmd.format);
    let need = u64::from(bpp) * u64::from(cmd.width) * u64::from(cmd.height);
    if bpp == 0 || u64::from(cmd.length) < need || cmd.width != rect.width as u32 || cmd.height != rect.height as u32 {
        return Err(ERROR_INVALID_DATA);
    }
    let stride = s.stride;
    let ok = sys::freerdp_image_copy_no_overlap(
        s.staging().as_mut_ptr(),
        BGRA32,
        stride,
        cmd.left,
        cmd.top,
        cmd.width,
        cmd.height,
        cmd.data,
        cmd.format,
        0,
        0,
        0,
        std::ptr::null(),
        0,
    );
    if ok == 0 { Err(ERROR_INTERNAL_ERROR) } else { Ok(vec![rect]) }
}

/// RemoteFX (CAVIDEO): tiles land in the staging buffer; the updated region comes back.
unsafe fn remotefx(s: &mut Surface, rfx: *mut sys::RFX_CONTEXT, cmd: &sys::RDPGFX_SURFACE_COMMAND) -> Result<Vec<Rect>, u32> {
    if rfx.is_null() {
        return Err(ERROR_INTERNAL_ERROR);
    }
    let (stride, h) = (s.stride, s.height);
    sys::rfx_context_set_pixel_format(rfx, BGRA32);
    let mut region: sys::REGION16 = std::mem::zeroed();
    sys::region16_init(&mut region);
    let ok = sys::rfx_process_message(rfx, cmd.data, cmd.length, cmd.left, cmd.top, s.staging().as_mut_ptr(), BGRA32, stride, h, &mut region);
    let rects = region_rects(&region, s.width, s.height);
    sys::region16_uninit(&mut region);
    if ok == 0 { Err(ERROR_INTERNAL_ERROR) } else { Ok(rects) }
}

/// Progressive RemoteFX: a per-surface tile context; tiles land in the staging buffer.
unsafe fn progressive(s: &mut Surface, prog: *mut sys::PROGRESSIVE_CONTEXT, cmd: &sys::RDPGFX_SURFACE_COMMAND, frame_id: u32) -> Result<Vec<Rect>, u32> {
    if prog.is_null() {
        return Err(ERROR_INTERNAL_ERROR);
    }
    if sys::progressive_create_surface_context(prog, s.id, s.width, s.height) < 0 {
        return Err(ERROR_INTERNAL_ERROR);
    }
    s.progressive = true;
    let stride = s.stride;
    let mut region: sys::REGION16 = std::mem::zeroed();
    sys::region16_init(&mut region);
    let rc = sys::progressive_decompress(
        prog,
        cmd.data,
        cmd.length,
        s.staging().as_mut_ptr(),
        BGRA32,
        stride,
        cmd.left,
        cmd.top,
        &mut region,
        s.id,
        frame_id,
    );
    let rects = region_rects(&region, s.width, s.height);
    sys::region16_uninit(&mut region);
    if rc < 0 { Err(ERROR_INTERNAL_ERROR) } else { Ok(rects) }
}

/// H.264 (AVC420, AVC444, AVC444v2): our own decoder's pictures, each with what it holds
/// and its stream's region rectangles, for the GPU to combine (as FreeRDP's
/// `avc444_decompress` does) and convert. And the rectangles to show: all of theirs, or
/// none after a stream that failed (what came before it still counts for the next update).
unsafe fn avc(s: &mut Surface, cmd: &sys::RDPGFX_SURFACE_COMMAND) -> (Vec<VideoPart>, Vec<Rect>) {
    let mut parts = Vec::with_capacity(2);
    match avc_parts(s, cmd, &mut parts) {
        Some(()) => {
            let shown = parts.iter().flat_map(|p| p.rects.iter().copied()).collect();
            (parts, shown)
        }
        None => (parts, Vec::new()),
    }
}

/// [`avc`]'s pictures, one a stream. `None` if one is malformed or doesn't decode: it is
/// skipped, as GDI skips an undecodable update.
unsafe fn avc_parts(s: &mut Surface, cmd: &sys::RDPGFX_SURFACE_COMMAND, parts: &mut Vec<VideoPart>) -> Option<()> {
    use sys::RDPGFX_CODECID as C;
    let (w, h) = (s.width, s.height);
    // (The stream, what it holds), as FreeRDP orders them.
    let mut streams = Vec::with_capacity(2);
    if cmd.codecId == C::RDPGFX_CODECID_AVC420 {
        streams.push(((cmd.extra as *const sys::RDPGFX_AVC420_BITMAP_STREAM).as_ref()?, Part::Luma));
    } else {
        let bs = (cmd.extra as *const sys::RDPGFX_AVC444_BITMAP_STREAM).as_ref()?;
        // FreeRDP's alignment for the combine: width to 32.
        let chroma = if cmd.codecId == C::RDPGFX_CODECID_AVC444 { Part::ChromaV1 } else { Part::ChromaV2 { wide: w.div_ceil(32).saturating_mul(32) } };
        let (a, b) = (&bs.bitstream[0], &bs.bitstream[1]);
        match bs.LC {
            0 => streams.extend([(a, Part::Luma), (b, chroma)]),
            1 => streams.push((a, Part::Luma)),
            2 => streams.push((a, chroma)),
            _ => return None,
        }
    }
    let mut cover = Cover::new(w, h);
    for (stream, part) in streams {
        if stream.data.is_null() || stream.length == 0 {
            continue;
        }
        let mut rects = rects16(stream.meta.regionRects, stream.meta.numRegionRects, w, h);
        // Each rectangle is combined in turn: their count comes from the server.
        if !rects.iter().all(|r| cover.add(r.width as u32, r.height as u32, 1)) {
            return None;
        }
        // Made by the caller, within the decoders' budget. After an error it goes on with
        // the next unit: libavcodec conceals what it lost. A hardware decoder that failed
        // was replaced by a software one, given the stream since its keyframe when it was
        // kept and replays quickly enough; otherwise the caller asks the server for a
        // fresh picture (see `surface_command`).
        let Some(picture) = s.h264.as_mut()?.decode_kept(std::slice::from_raw_parts(stream.data, stream.length as usize)).ok()? else { continue };
        // Only what the decoded picture covers (a server may send a smaller one).
        let (pw, ph) = picture.size();
        rects.retain(|r| (r.x + r.width) as u32 <= pw && (r.y + r.height) as u32 <= ph);
        if !rects.is_empty() {
            let bytes = picture.bytes();
            parts.push(VideoPart { held: Held { picture: std::sync::Arc::new(picture), bytes }, part, rects });
        }
    }
    Some(())
}

// ---------------------------------------------------------------------------------------
// Helpers

/// Bytes per pixel of a FreeRDP pixel format (FreeRDPGetBytesPerPixel, an inline).
fn bytes_per_pixel(format: u32) -> u32 {
    ((format >> 24) & 0x3F).div_ceil(8)
}

/// A C array as a slice (empty for null or zero).
/// GFX's pixel format with alpha (rdpgfx.h).
const GFX_PIXEL_FORMAT_ARGB_8888: u8 = 0x21;

/// The Alpha codec (MS-RDPEGFX 2.2.4.3): the `w`×`h` alpha values `data` holds, raw or
/// run-length coded (value, count; a count of 255 is followed by a 16-bit one, and
/// 65535 by a 32-bit one), rows packed. `None` if malformed.
fn decode_alpha(data: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
    let total = w.checked_mul(h)?;
    let u16_at = |i: usize| data.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    if u16_at(0)? != 0x414C {
        return None;
    }
    let compressed = u16_at(2)?;
    let mut at = 4;
    if compressed == 0 {
        return data.get(at..at + total).map(<[u8]>::to_vec);
    }
    let mut out = Vec::with_capacity(total);
    while out.len() < total {
        let a = *data.get(at)?;
        let mut count = u32::from(*data.get(at + 1)?);
        at += 2;
        if count >= 0xFF {
            count = u32::from(u16_at(at)?);
            at += 2;
            if count >= 0xFFFF {
                let b = data.get(at..at + 4)?;
                count = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                at += 4;
            }
        }
        let n = (count as usize).min(total - out.len());
        out.resize(out.len() + n, a);
    }
    Some(out)
}

unsafe fn slice<'a, T>(ptr: *const T, len: u16) -> &'a [T] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(ptr, len as usize)
    }
}

/// `RECTANGLE_16`s as rects clipped to a `w`×`h` surface (empty ones dropped).
unsafe fn rects16(ptr: *const sys::RECTANGLE_16, n: u32, w: u32, h: u32) -> Vec<Rect> {
    if ptr.is_null() || n == 0 {
        return Vec::new();
    }
    std::slice::from_raw_parts(ptr, n as usize).iter().filter_map(|r| clip16(r, w, h)).collect()
}

/// A region's rectangles, clipped to a `w`×`h` surface.
unsafe fn region_rects(region: &sys::REGION16, w: u32, h: u32) -> Vec<Rect> {
    let mut n = 0u32;
    let p = sys::region16_rects(region, &mut n);
    rects16(p, n, w, h)
}

/// Updated rectangles to upload: as they are, unless together they cover more than the
/// surface (overlapping region rectangles would copy the same pixels again and again),
/// then their bounding box, so one command never uploads more than the surface holds.
fn coalesce(rects: Vec<Rect>, w: u32, h: u32) -> Vec<Rect> {
    let area: u64 = rects.iter().map(|r| r.width as u64 * r.height as u64).sum();
    if area <= u64::from(w) * u64::from(h) || rects.is_empty() {
        return rects;
    }
    let (x0, y0) = rects.iter().fold((i32::MAX, i32::MAX), |(x, y), r| (x.min(r.x), y.min(r.y)));
    let (x1, y1) = rects.iter().fold((0, 0), |(x, y), r| (x.max(r.x + r.width), y.max(r.y + r.height)));
    vec![Rect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }]
}

/// The pixels an update covers, rectangle by rectangle, against [`MAX_COVER`] surfaces of
/// its size (a sum, in time linear in the rectangles).
struct Cover {
    left: u64,
}

impl Cover {
    fn new(w: u32, h: u32) -> Self {
        Self { left: MAX_COVER * u64::from(w) * u64::from(h) }
    }

    /// `times` rectangles of `w`×`h` more; false once past the limit.
    fn add(&mut self, w: u32, h: u32, times: u64) -> bool {
        match (u64::from(w) * u64::from(h)).checked_mul(times).and_then(|px| self.left.checked_sub(px)) {
            Some(left) => {
                self.left = left;
                true
            }
            None => false,
        }
    }
}

/// Most rectangles [`disjoint`] unions into a region (each union costs up to the region's
/// bands, so a hostile count would cost its square).
const MAX_UNION_RECTS: usize = 256;

/// Updated rectangles (inside a `w`×`h` surface) as disjoint ones covering the same
/// pixels, as GDI's invalid region keeps them: AVC444's two streams usually name the same
/// rectangles, which would be uploaded twice, and their doubled area would make
/// [`coalesce`] upload the bounding box, pixels the frame didn't update included. Exact
/// duplicates go first (in O(n log n)), so the two streams' lists reach the union at any
/// count it takes. Past [`MAX_UNION_RECTS`] different ones, [`coalesce`] as before.
fn disjoint(mut rects: Vec<Rect>, w: u32, h: u32) -> Vec<Rect> {
    rects.sort_unstable_by_key(|r| (r.y, r.x, r.width, r.height));
    rects.dedup();
    if rects.len() <= 1 || rects.len() > MAX_UNION_RECTS {
        return coalesce(rects, w, h);
    }
    unsafe {
        let mut region: sys::REGION16 = std::mem::zeroed();
        sys::region16_init(&mut region);
        let at: *mut sys::REGION16 = &mut region;
        let mut ok = true;
        for r in &rects {
            let r16 = sys::RECTANGLE_16 { left: r.x as u16, top: r.y as u16, right: (r.x + r.width) as u16, bottom: (r.y + r.height) as u16 };
            ok &= sys::region16_union_rect(at, at, &r16) != 0;
        }
        let out = if ok { region_rects(&region, w, h) } else { coalesce(rects, w, h) };
        sys::region16_uninit(&mut region);
        out
    }
}

/// `r` clipped to a `w`×`h` surface; `None` if nothing is left.
fn clip16(r: &sys::RECTANGLE_16, w: u32, h: u32) -> Option<Rect> {
    let (l, t) = (u32::from(r.left).min(w), u32::from(r.top).min(h));
    let (rt, b) = (u32::from(r.right).min(w), u32::from(r.bottom).min(h));
    (rt > l && b > t).then(|| Rect { x: l as i32, y: t as i32, width: (rt - l) as i32, height: (b - t) as i32 })
}

extern "C" {
    #[link_name = "free"]
    fn libc_free(p: *mut c_void);
}

/// The pipeline state a session keeps (see [`crate::session::State`]).
pub(crate) fn new_pipeline() -> Mutex<Pipeline> {
    Mutex::new(Pipeline::default())
}

/// For a test that wraps a channel: [`DATA`] and [`CLOSE`] are the process's.
#[cfg(test)]
pub(crate) static WRAPPING: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn alpha_codec_raw_and_runs() {
        assert_eq!(decode_alpha(&[0x4C, 0x41, 0, 0, 1, 2, 3, 4], 2, 2), Some(vec![1, 2, 3, 4]));
        assert_eq!(decode_alpha(&[0x4C, 0x41, 0, 0, 1, 2, 3], 2, 2), None);
        assert_eq!(decode_alpha(&[0x4D, 0x41, 0, 0, 1, 2, 3, 4], 2, 2), None);
        // Runs go on across rows; a long run uses the 16-bit count.
        assert_eq!(decode_alpha(&[0x4C, 0x41, 1, 0, 0, 3, 9, 1], 2, 2), Some(vec![0, 0, 0, 9]));
        let long = decode_alpha(&[0x4C, 0x41, 1, 0, 7, 0xFF, 0x2C, 0x01], 20, 15).unwrap();
        assert_eq!((long.len(), long[299]), (300, 7));
        assert_eq!(decode_alpha(&[0x4C, 0x41, 1, 0, 7, 2], 2, 2), None);
    }

    #[test]
    fn rectangles_must_lie_inside() {
        assert_eq!(checked(0, 0, 16, 16, 16, 16), Some(Rect { x: 0, y: 0, width: 16, height: 16 }));
        assert_eq!(checked(4, 2, 4, 2, 16, 16), Some(Rect { x: 4, y: 2, width: 0, height: 0 }));
        assert_eq!(checked(0, 0, 17, 16, 16, 16), None);
        assert_eq!(checked(8, 0, 4, 16, 16, 16), None);
        assert_eq!(checked(0, 9, 16, 8, 16, 16), None);
    }

    #[test]
    fn clipping_drops_empty_rects() {
        let r = |left, top, right, bottom| sys::RECTANGLE_16 { left, top, right, bottom };
        assert_eq!(clip16(&r(0, 0, 32, 32), 16, 16), Some(Rect { x: 0, y: 0, width: 16, height: 16 }));
        assert_eq!(clip16(&r(20, 0, 30, 10), 16, 16), None);
        assert_eq!(clip16(&r(5, 5, 5, 9), 16, 16), None);
    }

    #[test]
    fn overlapping_updates_upload_at_most_the_surface() {
        let r = |x, y, width, height| Rect { x, y, width, height };
        let few = vec![r(0, 0, 4, 4), r(8, 8, 4, 4)];
        assert_eq!(coalesce(few.clone(), 16, 16), few);
        // A thousand copies of the whole surface become one rectangle.
        let many = vec![r(2, 3, 10, 10); 1000];
        assert_eq!(coalesce(many, 16, 16), vec![r(2, 3, 10, 10)]);
        assert_eq!(coalesce(vec![r(0, 0, 16, 16), r(4, 4, 8, 12)], 16, 16), vec![r(0, 0, 16, 16)]);
    }

    /// Fills, copies and blits may cover their surface MAX_COVER times per PDU, not the
    /// 65535 whole surfaces rdpgfx lets through.
    #[test]
    fn updates_cover_their_surface_a_bounded_number_of_times() {
        let mut c = Cover::new(64, 32);
        for _ in 0..MAX_COVER {
            assert!(c.add(64, 32, 1));
        }
        assert!(c.add(0, 32, 65535), "empty rectangles cost nothing");
        assert!(!c.add(1, 1, 1));
        assert!(Cover::new(64, 32).add(8, 8, 16 * 32));
        assert!(!Cover::new(64, 32).add(8, 8, 16 * 32 + 1));
        assert!(!Cover::new(8192, 8192).add(8192, 8192, 65535));
        assert!(!Cover::new(1, 1).add(u32::MAX, u32::MAX, u64::MAX), "no overflow");
    }

    /// AVC444's two streams naming the same rectangles upload each once, and rectangles
    /// that overlap become disjoint ones over the same pixels, never a bounding box.
    #[test]
    fn avc_updates_are_made_disjoint() {
        let r = |x, y, width, height| Rect { x, y, width, height };
        let pixels = |rects: &[Rect]| {
            let mut set = std::collections::BTreeMap::new();
            for q in rects {
                for y in q.y..q.y + q.height {
                    for x in q.x..q.x + q.width {
                        *set.entry((x, y)).or_insert(0) += 1;
                    }
                }
            }
            set
        };
        // Opposite quadrants, named by both streams: more than half the surface each time.
        let one = [r(0, 0, 9, 9), r(7, 7, 9, 9)];
        let both: Vec<Rect> = one.iter().chain(one.iter()).copied().collect();
        let out = disjoint(both, 16, 16);
        let covered = pixels(&out);
        assert!(covered.values().all(|&n| n == 1), "each pixel once: {out:?}");
        assert_eq!(covered.keys().collect::<Vec<_>>(), pixels(&one).keys().collect::<Vec<_>>(), "the same pixels, no bounding box");
        assert_eq!(disjoint(vec![r(2, 3, 4, 5)], 16, 16), vec![r(2, 3, 4, 5)]);
        // A hostile count of different rectangles: the bounding box, as before.
        let hostile: Vec<Rect> = (0..MAX_UNION_RECTS as i32 + 1).map(|i| r(i % 16, i / 16, 16, 16)).collect();
        assert_eq!(disjoint(hostile, 32, 33), vec![r(0, 0, 31, 32)]);
    }

    /// Two streams that each name more rectangles than the union takes, the same ones,
    /// together over more than the surface: each pixel is still uploaded once, and no
    /// bounding box takes in pixels the frame didn't update.
    #[test]
    fn many_avc_rects_named_by_both_streams_are_uploaded_once() {
        let r = |x, y, width, height| Rect { x, y, width, height };
        // 150 disjoint 4×4 cells of a 64×64 surface: 2400 pixels, more than half of it.
        let one: Vec<Rect> = (0..150).map(|i| r(i % 16 * 4, i / 16 * 4, 4, 4)).collect();
        let mut both = one.clone();
        both.extend(one.iter().rev());
        assert!(both.len() > MAX_UNION_RECTS);
        let out = disjoint(both, 64, 64);
        let area: i32 = out.iter().map(|q| q.width * q.height).sum();
        assert_eq!(area, 2400, "each cell once, no bounding box: {out:?}");
        for (i, a) in out.iter().enumerate() {
            for b in &out[i + 1..] {
                let apart = a.x + a.width <= b.x || b.x + b.width <= a.x || a.y + a.height <= b.y || b.y + b.height <= a.y;
                assert!(apart, "{a:?} overlaps {b:?}");
            }
        }
    }

    /// What a frame draws counts, however few bytes ask for it: it goes on in parts, the
    /// last one alone to be acknowledged.
    #[test]
    fn a_frame_that_draws_too_much_goes_on_in_parts() {
        let all = Rect { x: 0, y: 0, width: 8192, height: 8192 };
        let mut p = Pipeline { in_frame: true, frame_id: 9, ..Default::default() };
        let mut parts = Vec::new();
        for slot in 0..100 {
            let before = p.ops.len();
            p.ops.push(GfxOp::ToCache { id: 1, rect: all, slot });
            p.count(before);
            parts.extend(p.batch());
        }
        assert!(parts.iter().all(|f| f.frame_id.is_none() && f.cover() <= MAX_BATCH_COVER + (8192 * 8192)));
        (p.in_frame, p.ended) = (false, Some(9));
        let last = p.batch().expect("the frame's end");
        assert_eq!(last.frame_id, Some(9));
        assert_eq!(parts.iter().map(|f| f.ops.len()).sum::<usize>() + last.ops.len(), 100, "nothing lost");
        assert!(parts.len() > 5, "{} parts", parts.len());
    }

    /// Three 4K monitors side by side are wider than any one surface may be.
    #[test]
    fn a_desktop_may_be_many_monitors_wide() {
        assert!(desktop_fits(3 * 3840, 2160) && desktop_fits(8 * 3840, 2160) && desktop_fits(2160, 4 * 3840));
        assert!(desktop_fits(MAX_DESKTOP_SIDE, 200) && !desktop_fits(MAX_DESKTOP_SIDE + 1, 200));
        assert!(!desktop_fits(0, 1) && !desktop_fits(1, 0) && !desktop_fits(MAX_DESKTOP_SIDE, MAX_DESKTOP_SIDE));
    }

    /// Small surfaces scaled up count at the size they show.
    #[test]
    fn what_surfaces_show_is_bounded() {
        let mut p = Pipeline::default();
        let mut s: Vec<Surface> = (0..4).map(|id| surface16(id, 16, 16)).collect();
        p.pixels = 4 * 16 * 16;
        assert!(s.iter_mut().take(3).all(|s| p.show(s, (8192, 8192))));
        assert!(!p.show(&mut s[3], (16, 16)));
        // Mapped anew, a surface counts once; deleted, not at all.
        assert!(p.show(&mut s[0], (8192, 8192)) && p.show(&mut s[0], (16, 16)) && p.show(&mut s[3], (16, 16)));
        s.iter().for_each(|s| p.release(s));
        assert_eq!((p.shown, p.pixels), (0, 0));
    }

    /// Only a reset after the server's answer to a restart starts from nothing, and once.
    #[test]
    fn a_restart_counts_from_the_servers_answer() {
        let mut r = Restarting::default();
        r.confirmed();
        assert!(!r.reset(), "the first capabilities, and the first reset");
        r = Restarting::Asked;
        assert!(!r.reset() && !r.reset(), "a resize, not the answer");
        r.confirmed();
        assert!(r.reset());
        r.confirmed();
        assert!(!r.reset(), "the next one is a resize again");
    }

    /// A frame's ops are held until it ends; a channel closing mid-frame hands them on
    /// with the deletes of its close, together (they went out one by one before), instead
    /// of waiting for an EndFrame that never comes.
    /// Review 2026-12-26 #32: a resize's reset leaves the server its cache slots; the one
    /// that answers a restart doesn't.
    #[test]
    fn only_the_reset_after_a_restart_forgets_the_cache() {
        use crate::session::tests::{settings_for, with_context};
        use std::sync::atomic::{AtomicPtr, Ordering::SeqCst};
        // Slot 5.
        static SLOT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
        unsafe extern "C" fn get(_: *mut sys::RdpgfxClientContext, slot: u16) -> *mut c_void {
            if slot == 5 { SLOT.load(SeqCst) } else { std::ptr::null_mut() }
        }
        unsafe extern "C" fn set(_: *mut sys::RdpgfxClientContext, _: u16, data: *mut c_void) -> u32 {
            SLOT.store(data, SeqCst);
            OK
        }
        struct Frames(std::sync::mpsc::Sender<Vec<GfxOp>>);
        impl crate::Handler for Frames {
            fn gfx_frame(&mut self, frame: GfxFrame) {
                self.0.send(frame.ops).unwrap();
            }
        }
        let (tx, frames) = std::sync::mpsc::channel();
        with_context(settings_for("192.0.2.1", 3389), Frames(tx), |ctx| unsafe {
            let mut gdi = sys::rdpGdi { context: ctx, ..Default::default() };
            let mut gfx = sys::RdpgfxClientContext { custom: (&mut gdi as *mut sys::rdpGdi).cast(), GetCacheSlotData: Some(get), SetCacheSlotData: Some(set), ..Default::default() };
            set(&mut gfx, 5, Box::into_raw(Box::new(CacheEntry { width: 8, height: 8 })).cast());
            let mut reset = |width, height| {
                assert_eq!(reset_graphics(&mut gfx, &sys::RDPGFX_RESET_GRAPHICS_PDU { width, height, ..Default::default() }), OK);
                frames.try_recv().unwrap()
            };
            let now = |r| state(ctx).gfx.lock().unwrap().restarting = r;
            assert_eq!(reset(800, 600), [GfxOp::Reset { width: 800, height: 600 }]);
            // Asked for, and not confirmed yet: a resize that was on its way.
            now(Restarting::Asked);
            assert_eq!(reset(640, 480), [GfxOp::Reset { width: 640, height: 480 }]);
            now(Restarting::Confirmed);
            assert_eq!(reset(640, 480), [GfxOp::Evict { slot: 5 }, GfxOp::Reset { width: 640, height: 480 }]);
            assert!(SLOT.load(SeqCst).is_null());
        });
    }

    /// GDI's picture gives its memory back at a reset, whole steps inside it only, and not
    /// while the session's thread holds the update lock: a resize frees the buffer under it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_reset_gives_back_gdis_picture_under_the_update_lock() {
        use crate::session::tests::{settings_for, with_context};
        use std::{sync::mpsc::channel, time::Duration};
        struct Nothing;
        impl crate::Handler for Nothing {}
        const STEP: usize = 1 << 16;
        const LEN: usize = 8 * STEP;
        with_context(settings_for("192.0.2.1", 3389), Nothing, |ctx| unsafe {
            let map = libc::mmap(std::ptr::null_mut(), LEN, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
            assert_ne!(map, libc::MAP_FAILED);
            let bytes = || std::slice::from_raw_parts(map as *const u8, LEN);
            std::ptr::write_bytes(map as *mut u8, 1, LEN);
            // 4 KB into the map, and as much short of its end.
            let mut gdi = sys::rdpGdi { context: ctx, primary_buffer: (map as *mut u8).add(4096), stride: 4096, height: (LEN / 4096 - 2) as i32, ..Default::default() };
            let mut gfx = sys::RdpgfxClientContext { custom: (&mut gdi as *mut sys::rdpGdi).cast(), ..Default::default() };
            let gfx = &mut gfx as *mut sys::RdpgfxClientContext as usize;
            let (done, is_done) = channel();
            sys::rdp_update_lock((*ctx).update);
            let channels = std::thread::spawn(move || {
                done.send(reset_graphics(gfx as *mut _, &sys::RDPGFX_RESET_GRAPHICS_PDU { width: 800, height: 600, ..Default::default() })).unwrap();
            });
            assert!(is_done.recv_timeout(Duration::from_millis(300)).is_err(), "it waits for the lock");
            assert!(bytes().iter().all(|&b| b == 1), "nothing given back yet");
            sys::rdp_update_unlock((*ctx).update);
            assert_eq!(is_done.recv_timeout(Duration::from_secs(20)), Ok(OK));
            channels.join().unwrap();
            // The steps the buffer covers whole, by the addresses.
            let start = map as usize;
            let (from, to) = ((start + 4096).next_multiple_of(STEP) - start, (start + LEN - 4096) / STEP * STEP - start);
            assert!(to - from >= 6 * STEP);
            assert!(bytes()[from..to].iter().all(|&b| b == 0), "given back");
            assert!(bytes()[..from].iter().chain(&bytes()[to..]).all(|&b| b == 1), "the rest is left alone");
            libc::munmap(map, LEN);
        });
    }

    #[test]
    fn closing_mid_frame_hands_the_held_ops_on() {
        let mut p = Pipeline { in_frame: true, frame_id: 9, started: Some(std::time::Instant::now()), ..Default::default() };
        let add = |p: &mut Pipeline, op: GfxOp| {
            let before = p.ops.len();
            p.ops.push(op);
            p.count(before);
            p.batch()
        };
        assert!(add(&mut p, GfxOp::Fill { id: 1, rects: Vec::new(), bgra: [0; 4] }).is_none(), "held for the frame's end");
        p.close();
        assert!(p.batch().is_none(), "held for the rest of the close");
        // A full cache and the most surfaces there may be go out as one frame.
        for slot in 1..=25600 {
            assert!(add(&mut p, GfxOp::Evict { slot }).is_none());
        }
        assert!(add(&mut p, GfxOp::Delete { id: 1 }).is_none());
        p.closed();
        let frame = p.batch().expect("handed on");
        assert_eq!(frame.ops.len(), 25602);
        assert_eq!(frame.ops.last(), Some(&GfxOp::Delete { id: 1 }));
        assert!(frame.frame_id.is_none() && frame.started.is_none(), "not acknowledged: the frame never ended");
        assert!(p.batch().is_none() && p.bytes == 0 && p.cover == 0);
        // A batch too large still goes out in parts, none of them acknowledged.
        p.close();
        let mut parts = Vec::new();
        for id in 0..=u16::MAX {
            parts.extend(add(&mut p, GfxOp::Delete { id }));
            parts.extend(add(&mut p, GfxOp::Evict { slot: id }));
            parts.extend(add(&mut p, GfxOp::Delete { id }));
        }
        p.closed();
        parts.extend(p.batch());
        assert!(parts.len() > 1 && parts.iter().all(|f| f.frame_id.is_none() && f.cover() <= MAX_BATCH_COVER + 4096));
        assert_eq!(parts.iter().map(|f| f.ops.len()).sum::<usize>(), 3 * 65536);
        // The next channel's updates go out at once again.
        assert!(add(&mut p, GfxOp::Delete { id: 1 }).is_some());
    }

    /// The channel's data and its close go through ours once however often it opens, and
    /// on to those it had, whose answer counts.
    #[test]
    fn the_channel_is_wrapped_once() {
        let _alone = WRAPPING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        static CLOSED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        unsafe extern "C" fn generic(_: *mut sys::IWTSVirtualChannelCallback) -> u32 {
            CLOSED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            7
        }
        static RECEIVED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        unsafe extern "C" fn receive(_: *mut sys::IWTSVirtualChannelCallback, _: *mut sys::wStream) -> u32 {
            // The first message is followed, the second not.
            if RECEIVED.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { OK } else { ERROR_NOT_FOUND }
        }
        let mut gfx = sys::RdpgfxClientContext::default();
        let mut plugin = sys::GENERIC_DYNVC_PLUGIN::default();
        let mut listener = sys::GENERIC_LISTENER_CALLBACK::default();
        let mut callback = sys::GENERIC_CHANNEL_CALLBACK::default();
        callback.iface.OnClose = Some(generic);
        callback.iface.OnDataReceived = Some(receive);
        callback.plugin = &mut plugin.iface;
        listener.channel_callback = &mut callback;
        plugin.listener_callback = &mut listener;
        plugin.iface.pInterface = (&mut gfx as *mut sys::RdpgfxClientContext).cast();
        gfx.handle = (&mut plugin as *mut sys::GENERIC_DYNVC_PLUGIN).cast();
        unsafe {
            wrap_channel(&mut gfx);
            wrap_channel(&mut gfx);
            let data = callback.iface.OnDataReceived.unwrap();
            assert_eq!(data as usize, on_data as DataFn as usize);
            assert_eq!([(); 2].map(|()| data(&mut callback.iface, std::ptr::null_mut())), [OK, ERROR_NOT_FOUND]);
            let close = callback.iface.OnClose.unwrap();
            assert_eq!(close as usize, on_close as CloseFn as usize);
            assert_eq!(close(&mut callback.iface), 7);
        }
        assert_eq!((CLOSED.load(std::sync::atomic::Ordering::SeqCst), RECEIVED.load(std::sync::atomic::Ordering::SeqCst)), (1, 2));
    }

    /// A slot stored again isn't evicted first (its texture is used again); one whose new
    /// picture is refused is, and counts no more.
    #[test]
    fn a_cache_slot_is_evicted_only_if_its_new_picture_is_refused() {
        // Slot 1, and whether to refuse what is set there.
        static SLOT: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
        static REFUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        use std::sync::atomic::Ordering::SeqCst;
        unsafe extern "C" fn get(_: *mut sys::RdpgfxClientContext, _: u16) -> *mut c_void {
            SLOT.load(SeqCst)
        }
        unsafe extern "C" fn set(_: *mut sys::RdpgfxClientContext, _: u16, data: *mut c_void) -> u32 {
            if !data.is_null() && REFUSE.load(SeqCst) {
                return ERROR_NOT_FOUND;
            }
            SLOT.store(data, SeqCst);
            OK
        }
        let mut gfx = sys::RdpgfxClientContext { GetCacheSlotData: Some(get), SetCacheSlotData: Some(set), ..Default::default() };
        let mut p = Pipeline::default();
        let r = |width, height| Rect { x: 0, y: 0, width, height };
        let mut put = |p: &mut Pipeline, rect| (unsafe { store(&mut gfx, p, 7, rect, 1) }, std::mem::take(&mut p.ops), p.cache_pixels);
        let stored = |rect| vec![GfxOp::ToCache { id: 7, rect, slot: 1 }];
        assert_eq!(put(&mut p, r(64, 64)), (OK, stored(r(64, 64)), 64 * 64));
        assert_eq!(put(&mut p, r(64, 64)), (OK, stored(r(64, 64)), 64 * 64));
        assert_eq!(put(&mut p, r(32, 16)), (OK, stored(r(32, 16)), 32 * 16));
        // Past the budget: the old one goes, and there is nothing more to evict.
        assert_eq!(put(&mut p, r(32768, 32768)), (ERROR_NOT_ENOUGH_MEMORY, vec![GfxOp::Evict { slot: 1 }], 0));
        assert_eq!(put(&mut p, r(32768, 32768)), (ERROR_NOT_ENOUGH_MEMORY, vec![], 0));
        // Refused by rdpgfx.
        assert_eq!(put(&mut p, r(8, 8)).0, OK);
        REFUSE.store(true, SeqCst);
        assert_eq!(put(&mut p, r(8, 8)), (ERROR_NOT_FOUND, vec![GfxOp::Evict { slot: 1 }], 0));
        assert!(SLOT.load(SeqCst).is_null());
    }

    /// GDI's persistent cache callbacks don't stay behind ours: they would read our cache
    /// entries as GDI's.
    #[test]
    fn gdi_cache_import_and_export_are_removed() {
        unsafe extern "C" fn gdi_import(_: *mut sys::RdpgfxClientContext, _: u16, _: *const sys::PERSISTENT_CACHE_ENTRY) -> u32 {
            OK
        }
        unsafe extern "C" fn gdi_export(_: *mut sys::RdpgfxClientContext, _: u16, _: *mut sys::PERSISTENT_CACHE_ENTRY) -> u32 {
            OK
        }
        let mut gfx = sys::RdpgfxClientContext { ImportCacheEntry: Some(gdi_import),ExportCacheEntry: Some(gdi_export), ..Default::default() };
        unsafe { install(&mut gfx) };
        assert!(gfx.ImportCacheEntry.is_none() && gfx.ExportCacheEntry.is_none());
        assert!(gfx.SolidFill.is_some() && gfx.CacheToSurface.is_some());
    }

    /// A graphics reset sizes the codecs our surface commands use, and not FreeRDP's
    /// H.264 decoder (each surface has its own), which install frees.
    #[test]
    fn resets_leave_out_the_codecs_the_pipeline_doesnt_use() {
        use sys::FreeRDP_CodecFlags as F;
        let all = F::FREERDP_CODEC_ALL;
        let kept = reset_flags(all);
        for used in [F::FREERDP_CODEC_REMOTEFX, F::FREERDP_CODEC_CLEARCODEC, F::FREERDP_CODEC_PROGRESSIVE] {
            assert_eq!(kept & used, used);
        }
        for unused in [F::FREERDP_CODEC_PLANAR, F::FREERDP_CODEC_AVC420, F::FREERDP_CODEC_AVC444, F::FREERDP_CODEC_NSCODEC, F::FREERDP_CODEC_INTERLEAVED] {
            assert_eq!(kept & unused, 0);
        }
        // As GDI makes them for the pipeline, then installed and reset.
        unsafe {
            let codecs = sys::freerdp_client_codecs_new(0);
            assert!(!codecs.is_null());
            assert!(sys::freerdp_client_codecs_prepare(codecs, all, 640, 480) != 0);
            // The vendored FreeRDP (built with FFmpeg) made an H.264 decoder; a system one
            // built without H.264 has none.
            let mut gfx = sys::RdpgfxClientContext { codecs, ..Default::default() };
            install(&mut gfx);
            assert!((*codecs).h264.is_null());
            assert!(!(*codecs).rfx.is_null() && !(*codecs).clear.is_null() && !(*codecs).progressive.is_null());
            assert!(sys::freerdp_client_codecs_reset(codecs, kept, 1920, 1080) != 0);
            sys::freerdp_client_codecs_free(codecs);
        }
    }

    #[test]
    fn uploads_copy_the_rect_out_of_staging() {
        let mut s = Surface { id: 3, width: 16, height: 16, mapped: (16, 16), shown: 0, staging: Vec::new(), stride: 16 * 4 + 16, h264: None, progressive: false, alpha: false };
        let stride = s.stride as usize;
        let buf = s.staging();
        buf[stride * 2 + 4 * 4] = 7; // pixel (4, 2), blue
        let Some(GfxOp::Upload { id, rect, bgra }) = s.upload(Rect { x: 4, y: 2, width: 2, height: 1 }) else { panic!() };
        assert_eq!((id, rect.width, rect.height), (3, 2, 1));
        assert_eq!(&bgra, &[7, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert!(s.upload(Rect { x: 0, y: 0, width: 0, height: 4 }).is_none());
    }

    #[test]
    fn fills_and_copies_reach_the_staging_buffer_too() {
        let mut s = Surface { id: 1, width: 16, height: 16, mapped: (16, 16), shown: 0, staging: Vec::new(), stride: 16 * 4 + 16, h264: None, progressive: false, alpha: false };
        let px = |s: &mut Surface, x, y| s.read_staging(Rect { x, y, width: 1, height: 1 });
        let red = [0, 0, 0xFF, 0xFF];
        s.fill_staging(&[Rect { x: 2, y: 3, width: 4, height: 2 }], red);
        assert_eq!(px(&mut s, 2, 3), red);
        assert_eq!(px(&mut s, 5, 4), red);
        assert_eq!(px(&mut s, 6, 4), [0xFF; 4], "only the rectangle");
        assert_eq!(px(&mut s, 2, 5), [0xFF; 4]);
        // A copy within the surface, overlapping its source, as a scroll does.
        let rows = s.read_staging(Rect { x: 2, y: 3, width: 4, height: 2 });
        s.write_staging(4, 4, 4, &rows);
        assert_eq!(px(&mut s, 7, 5), red);
        assert_eq!(px(&mut s, 8, 5), [0xFF; 4]);
        assert_eq!(px(&mut s, 2, 3), red, "the source keeps its pixels");
    }

    fn surface16(id: u16, width: u32, height: u32) -> Surface {
        let stride = (width * 4).div_ceil(16) * 16 + 16;
        Surface { id, width, height, mapped: (width, height), shown: 0, staging: Vec::new(), stride, h264: None, progressive: false, alpha: false }
    }

    /// A lost decoder: the pipeline restarted where the server takes that, then the desktop
    /// drawn afresh, then a new connection, each after a pause and only while it stays lost.
    #[test]
    fn a_lost_decoder_is_brought_back_step_by_step() {
        let start = std::time::Instant::now();
        let at = |ms| start + std::time::Duration::from_millis(ms);
        let mut r = Recovery::default();
        assert_eq!(r.next(at(0), true), Some(Step::Restart));
        assert_eq!((r.next(at(30), true), r.next(at(2999), true)), (None, None), "asked once");
        assert_eq!(r.next(at(3000), true), Some(Step::Refresh));
        assert_eq!(r.next(at(3030), true), None);
        assert_eq!(r.next(at(6000), true), Some(Step::Reconnect));
        assert_eq!(r.next(at(60_000), true), None);
        assert_eq!(r.next(at(66_000), true), Some(Step::Restart), "over again");
        let mut old = Recovery::default();
        assert_eq!(old.next(at(0), false), Some(Step::Refresh), "a server before 10.3");
        assert_eq!(old.next(at(3000), false), Some(Step::Reconnect));
    }

    /// Our capabilities sent again are the PDU rdpgfx writes.
    #[test]
    fn capabilities_are_written_as_rdpgfx_does() {
        let set = |version, flags| sys::RDPGFX_CAPSET { version, length: 4, flags };
        let pdu = caps_pdu(&[set(0x000A_0701, 0x20), set(0x0008_0105, 0x10)]);
        let expected = [
            &[0x12, 0, 0, 0, 34, 0, 0, 0, 2, 0][..],
            &[1, 7, 0x0A, 0, 4, 0, 0, 0, 0x20, 0, 0, 0],
            &[5, 1, 8, 0, 4, 0, 0, 0, 0x10, 0, 0, 0],
        ]
        .concat();
        assert_eq!(pdu, expected);
    }

    /// H.264 decoders count against their own budget, given back with their surface.
    #[test]
    fn decoders_are_bounded_by_their_surfaces_pixels() {
        let mut p = Pipeline { pixels: 2 * 64 * 64, ..Default::default() };
        let (mut a, mut b) = (surface16(1, 64, 64), surface16(2, 64, 64));
        p.h264_pixels = MAX_H264_PIXELS - 64 * 64;
        assert!(p.decoder(&mut a), "fits");
        assert!(p.decoder(&mut a), "already has one");
        assert_eq!(p.h264_pixels, MAX_H264_PIXELS);
        assert!(!p.decoder(&mut b) && b.h264.is_none(), "past the budget");
        p.release(&a);
        assert_eq!((p.h264_pixels, p.pixels), (MAX_H264_PIXELS - 64 * 64, 64 * 64));
        assert!(p.decoder(&mut b));
        p.release(&b);
        let c = surface16(3, 32, 32);
        p.pixels += 32 * 32;
        p.release(&c);
        assert_eq!((p.h264_pixels, p.pixels), (MAX_H264_PIXELS - 64 * 64, 0), "a surface without a decoder gives back only its pixels");
    }

    /// A RemoteApp desktop over four monitors (9040x2160) is one surface.
    #[test]
    fn a_surface_may_be_as_wide_as_a_desktop() {
        assert!(surface_fits(9040, 2160) && surface_fits(1, 1) && surface_fits(32766, 600));
        assert!(!surface_fits(32767, 600) && !surface_fits(600, 65535) && !surface_fits(0, 600));
    }

    /// Nor may tiny surfaces have a decoder each without end.
    #[test]
    fn decoders_are_bounded_by_their_number() {
        let mut p = Pipeline { pixels: 2 * 64 * 64, decoders: MAX_DECODERS - 1, ..Default::default() };
        let (mut a, mut b) = (surface16(1, 64, 64), surface16(2, 64, 64));
        p.h264_pixels = 63 * 256;
        assert!(p.decoder(&mut a) && p.decoder(&mut a));
        assert_eq!(p.decoders, MAX_DECODERS);
        assert!(!p.decoder(&mut b) && b.h264.is_none(), "one too many");
        p.release(&a);
        assert!(p.decoder(&mut b), "one was given back");
    }

    /// Copies in place and between surfaces give what copying the source out first gives,
    /// for every direction a scroll can take.
    #[test]
    fn copies_without_a_temporary_match_copying_out_first() {
        let painted = |id| {
            let mut s = surface16(id, 32, 16);
            for (i, b) in s.staging().iter_mut().enumerate() {
                *b = (i * 31 + usize::from(id)) as u8;
            }
            s
        };
        let rect = Rect { x: 6, y: 4, width: 13, height: 7 };
        for (x, y) in [(6, 4), (6, 0), (6, 9), (0, 4), (19, 4), (2, 1), (10, 8), (0, 9), (19, 0)] {
            let (mut moved, mut reference) = (painted(1), painted(1));
            moved.move_staging(rect, x, y);
            let rows = reference.read_staging(rect);
            reference.write_staging(x, y, rect.width, &rows);
            assert!(moved.staging == reference.staging, "in place to ({x}, {y})");

            let (mut src, mut dst, mut expected) = (painted(2), painted(3), painted(3));
            src.copy_staging_to(rect, &mut dst, x, y);
            expected.write_staging(x, y, rect.width, &painted(2).read_staging(rect));
            assert!(dst.staging == expected.staging, "between surfaces to ({x}, {y})");
            assert!(src.staging == painted(2).staging, "the source is left alone");
        }
    }
}
