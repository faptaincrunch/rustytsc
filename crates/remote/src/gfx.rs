//! The remote picture as steps for the GPU: surfaces and cache slots are textures, and
//! the desktop is composited from them. A protocol module turns what its server sends
//! into [`GfxOp`]s (RDP: each graphics pipeline PDU, MS-RDPEGFX) and hands them on a
//! [`GfxFrame`] at a time. The module checks everything the server sent first: the ops
//! it hands on name surfaces that exist and rectangles that lie inside them.

use crate::Rect;

/// Most bytes batched before they go out, even mid-frame (as [`GfxOp::bytes`] counts
/// them: pixels, fill rectangles and copy points, plus the ops themselves). A frame's ops
/// are held until the frame ends, and a server that never ends it (or packs a frame with
/// updates that decompress to far more than they cost on the wire) would otherwise grow
/// the batch without bound. Splitting a frame only shows it in two parts.
pub const MAX_BATCH_BYTES: usize = 64 << 20;

/// Most pixels a batch draws before it goes out, even mid-frame (as [`GfxOp::cover`]
/// counts them), and as many as may wait to be drawn before the module's thread waits
/// too. A fill or a copy costs a server a few bytes however much it covers, so
/// [`MAX_BATCH_BYTES`] says nothing of the drawing it asks for. This is 64 screens of 4K,
/// which no real frame draws, and well under a second's work for a GPU.
pub const MAX_BATCH_COVER: u64 = 1 << 29;

/// The least a step or one of its rectangles counts as drawing, in pixels: a small one
/// costs its setting up, not its pixels.
const LEAST_COVER: u64 = 4096;

/// What clearing every surface counts as ([`GfxOp::Reset`]): the most pixels a module
/// has in surfaces (three desktops of 8192×8192).
const RESET_COVER: u64 = 3 * 8192 * 8192;

/// How [`GfxOp::UploadPlanes`] holds a picture: its brightness for every pixel, and its
/// two colour values for every pixel or for every second one, as JPEG and video keep
/// them. The GPU fills in the colours between and converts; so does [`Planes::to_bgra`],
/// by the same arithmetic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Planes {
    /// Pixels to one colour sample across: 1 or 2.
    pub across: u8,
    /// And down: 1 or 2. (4:4:4 is 1 and 1, 4:2:2 is 2 and 1, 4:2:0 is 2 and 2.)
    pub down: u8,
    pub colours: Colours,
}

/// What the three values of a pixel mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colours {
    /// JPEG's (JFIF): ITU-R BT.601's weights, every value from 0 to 255, a colour
    /// sample in the middle of the pixels it is for.
    Jpeg,
    /// Video's (H.264): BT.709's weights (`hd`) or BT.601's; brightness from 16 to 235
    /// and colour from 16 to 240, unless `full`; a colour sample for two pixels across
    /// stands on the left one, not between them.
    Video { hd: bool, full: bool },
    /// A screen's, as RDP's H.264 carries it (MS-RDPEGFX, and FreeRDP's sums): BT.709's
    /// weights, every value from 0 to 255, and a colour sample the mean of the four
    /// pixels it is for, so in their middle as JPEG's is.
    Screen,
}

/// How near a colour sample's brightness must be to a pixel's own for the sample to
/// count in full, where the colours are made with the brightness as a guide
/// ([`Planes::to_bgra_guided`]): at this distance (10 of 255) it counts half.
pub const GUIDE: f32 = 10.0 / 255.0;

impl Planes {
    /// Both steps are 1 or 2.
    pub fn valid(&self) -> bool {
        matches!((self.across, self.down), (1 | 2, 1 | 2))
    }

    /// The size of each colour plane for a picture of `width`×`height`.
    pub fn chroma(&self, width: usize, height: usize) -> (usize, usize) {
        (width.div_ceil(usize::from(self.across.max(1))), height.div_ceil(usize::from(self.down.max(1))))
    }

    /// Bytes of the three planes of a picture of `width`×`height`.
    pub fn bytes(&self, width: usize, height: usize) -> usize {
        let (cw, ch) = self.chroma(width, height);
        width * height + 2 * cw * ch
    }

    /// The conversion: red, green and blue (0 to 1) are `matrix` × (the three values,
    /// each over 255, less `offset`). The matrix by columns, as GLSL's `mat3` takes it.
    pub fn conversion(&self) -> ([f32; 9], [f32; 3]) {
        // The weights of red and blue in brightness (green's is the rest), and whether
        // the values use their whole range.
        let (kr, kb, full) = match self.colours {
            Colours::Jpeg => (0.299_f32, 0.114_f32, true),
            Colours::Video { hd: false, full } => (0.299, 0.114, full),
            Colours::Video { hd: true, full } => (0.2126, 0.0722, full),
            Colours::Screen => (0.2126, 0.0722, true),
        };
        let kg = 1.0 - kr - kb;
        // Video's narrower ranges, stretched to the whole: 219 steps of brightness from
        // 16, 224 of colour around 128.
        let (luma, chroma, black) = if full { (1.0, 1.0, 0.0) } else { (255.0 / 219.0, 255.0 / 224.0, 16.0 / 255.0) };
        let (to_red, to_blue) = ((2.0 - 2.0 * kr) * chroma, (2.0 - 2.0 * kb) * chroma);
        let matrix = [luma, luma, luma, 0.0, -kb * to_blue / kg, to_blue, to_red, -kr * to_red / kg, 0.0];
        (matrix, [black, 128.0 / 255.0, 128.0 / 255.0])
    }

    /// How far right of the middle of its pixels a colour sample stands, in samples:
    /// a quarter where video halves the colours across, else nothing.
    pub fn shift(&self) -> f32 {
        if matches!(self.colours, Colours::Video { .. }) && self.across == 2 {
            0.25
        } else {
            0.0
        }
    }

    /// The picture as BGRA, as the GPU makes it (to a rounding): a colour between two
    /// samples is their mean by distance, and at the picture's edge the last sample's.
    /// `None`: the planes aren't those of a `width`×`height` picture.
    pub fn to_bgra(&self, width: usize, height: usize, yuv: &[u8]) -> Option<Vec<u8>> {
        self.pixels(width, height, yuv, None)
    }

    /// Video with a colour sample to two pixels each way (4:2:0), not a still picture's
    /// planes: what the brightness can guide ([`Planes::to_bgra_guided`]).
    pub fn video_halved(&self) -> bool {
        (self.across, self.down) == (2, 2) && !matches!(self.colours, Colours::Jpeg)
    }

    /// [`Planes::to_bgra`] with the brightness as a guide: each of the four samples
    /// around a pixel counts by its distance as there, times 1 / (1 + (d / [`GUIDE`])²),
    /// where d is how far the brightness at the sample's own place (among the pixels it
    /// stands for, read between them as the colours are) is from the pixel's. Across an
    /// edge of brightness a pixel so takes its colour from its own side; where the
    /// brightness is even, the colours are [`Planes::to_bgra`]'s.
    pub fn to_bgra_guided(&self, width: usize, height: usize, yuv: &[u8]) -> Option<Vec<u8>> {
        self.pixels(width, height, yuv, Some(GUIDE))
    }

    fn pixels(&self, width: usize, height: usize, yuv: &[u8], guide: Option<f32>) -> Option<Vec<u8>> {
        if !self.valid() || width == 0 || height == 0 || yuv.len() != self.bytes(width, height) {
            return None;
        }
        let (cw, ch) = self.chroma(width, height);
        let (y, rest) = yuv.split_at(width * height);
        let (u, v) = rest.split_at(cw * ch);
        let (m, offset) = self.conversion();
        // Where a pixel's middle lies among the samples of a plane: the two it is
        // between, and how far from the first.
        let place = |at: usize, step: u8, count: usize, shift: f32| {
            let p = ((at as f32 + 0.5) / f32::from(step) - 0.5 + shift).clamp(0.0, (count - 1) as f32);
            let first = p.floor() as usize;
            (first, (first + 1).min(count - 1), p - first as f32)
        };
        let columns: Vec<_> = (0..width).map(|x| place(x, self.across, cw, self.shift())).collect();
        // A value between four of a plane's: `near` the second column, `under` the
        // second row.
        let between = |plane: &[u8], stride: usize, (top, bottom, under): (usize, usize, f32), (left, right, near): (usize, usize, f32)| {
            let at = |r: usize, c: usize| f32::from(plane[r * stride + c]);
            let (a, b) = (at(top, left) + (at(top, right) - at(top, left)) * near, at(bottom, left) + (at(bottom, right) - at(bottom, left)) * near);
            (a + (b - a) * under) / 255.0
        };
        // For the guide: the brightness where each colour sample stands, which is
        // `place` the other way round.
        let low: Vec<f32> = match guide {
            Some(_) => {
                let stands = |sample: usize, step: u8, count: usize, shift: f32| {
                    let p = ((sample as f32 + 0.5 - shift) * f32::from(step) - 0.5).clamp(0.0, (count - 1) as f32);
                    let first = p.floor() as usize;
                    (first, (first + 1).min(count - 1), p - first as f32)
                };
                let across: Vec<_> = (0..cw).map(|i| stands(i, self.across, width, self.shift())).collect();
                (0..ch).flat_map(|j| across.iter().map(move |&c| (j, c))).map(|(j, c)| between(y, width, stands(j, self.down, height, 0.0), c)).collect()
            }
            None => Vec::new(),
        };
        let mut bgra = Vec::with_capacity(width * height * 4);
        for row in 0..height {
            let rows = place(row, self.down, ch, 0.0);
            let (top, bottom, down) = rows;
            for (x, &(left, right, across)) in columns.iter().enumerate() {
                let own = f32::from(y[row * width + x]) / 255.0;
                let (cu, cv) = match guide {
                    None => (between(u, cw, rows, (left, right, across)), between(v, cw, rows, (left, right, across))),
                    Some(guide) => {
                        let (mut sum, mut su, mut sv) = (0.0_f32, 0.0_f32, 0.0_f32);
                        for (r, c, near) in [(top, left, (1.0 - across) * (1.0 - down)), (top, right, across * (1.0 - down)), (bottom, left, (1.0 - across) * down), (bottom, right, across * down)] {
                            let d = (own - low[r * cw + c]) / guide;
                            let w = near / (1.0 + d * d);
                            sum += w;
                            su += w * f32::from(u[r * cw + c]);
                            sv += w * f32::from(v[r * cw + c]);
                        }
                        (su / sum / 255.0, sv / sum / 255.0)
                    }
                };
                let yuv = [own - offset[0], cu - offset[1], cv - offset[2]];
                let colour = |c: usize| ((m[c] * yuv[0] + m[3 + c] * yuv[1] + m[6 + c] * yuv[2]).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                bgra.extend_from_slice(&[colour(2), colour(1), colour(0), 0xff]);
            }
        }
        Some(bgra)
    }
}

/// The planes of a `width`×`height` picture that holds a colour for every pixel, but
/// one value to each two by two (`yuv`: three planes of `width`×`height`, as
/// [`GfxOp::UploadYuv`] has them for H.264 with halved colours, which FreeRDP writes to
/// all four pixels), as [`Planes`] with a sample to two pixels each way: each square's
/// first value. `None`: `yuv` isn't three such planes.
pub fn halved(width: usize, height: usize, yuv: &[u8]) -> Option<Vec<u8>> {
    let plane = width * height;
    if plane == 0 || yuv.len() != plane * 3 {
        return None;
    }
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let mut out = Vec::with_capacity(plane + 2 * cw * ch);
    out.extend_from_slice(&yuv[..plane]);
    for colour in [&yuv[plane..2 * plane], &yuv[2 * plane..]] {
        for row in 0..ch {
            out.extend(colour[2 * row * width..][..width].iter().step_by(2));
        }
    }
    Some(out)
}

/// A decoded video picture, 4:2:0: in memory, or still where the GPU decoded it. It holds
/// what it needs for as long as it lives, on whatever thread.
pub trait VideoSource: Send + Sync + std::fmt::Debug {
    /// The size of its brightness plane, both even. (Its colour pairs are half that.)
    fn size(&self) -> (u32, u32);
    /// The memory it holds, wherever that is.
    fn bytes(&self) -> usize;
    /// Its planes where the GPU decoded them, for the renderer to read in place.
    fn dmabuf(&self) -> Option<Dmabuf>;
    /// Its planes in memory, copied back from the GPU if they are there.
    fn nv12(&self) -> Result<std::borrow::Cow<'_, Nv12>, String>;
    /// The renderer couldn't use [`VideoSource::dmabuf`]: later pictures are to come in
    /// memory.
    fn refused(&self, why: &str);
}

/// A picture's planes in memory, rows packed: the brightness, and the colours in pairs,
/// each plane as wide in bytes as the picture is in pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct Nv12 {
    pub luma: Vec<u8>,
    pub chroma: Vec<u8>,
}

/// A picture's two planes in the GPU's memory (Linux dma-buf). The descriptors belong to
/// the [`VideoSource`] and are open for as long as it lives.
#[derive(Debug, Clone, Copy)]
pub struct Dmabuf {
    pub planes: [DmabufPlane; 2],
}

#[derive(Debug, Clone, Copy)]
pub struct DmabufPlane {
    /// The DRM format of its pixels: R8 for the brightness, GR88 for the colours.
    pub fourcc: u32,
    pub modifier: u64,
    pub fd: i32,
    pub offset: u32,
    pub pitch: u32,
}

/// A shared [`VideoSource`]; equal only to itself.
#[derive(Debug, Clone)]
pub struct VideoPicture(pub std::sync::Arc<dyn VideoSource>);

impl PartialEq for VideoPicture {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

/// What a video picture holds of the surface's (MS-RDPEGFX 3.3.8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPart {
    /// The brightness, and a colour for each two by two pixels.
    Luma,
    /// The colours AVC444 left out of that one, in version 1's order or version 2's.
    ChromaV1,
    ChromaV2,
}

/// One picture put into `rects` of a surface's YUV 4:4:4 planes, which the GPU keeps.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoStep {
    pub part: VideoPart,
    pub picture: VideoPicture,
    /// The width [`VideoPart::ChromaV2`]'s halves and quarters are of.
    pub total: u32,
    pub rects: Vec<Rect>,
}

impl VideoStep {
    /// The step's brightness is one value all over. False for a picture that isn't in
    /// memory: that isn't known without copying it.
    pub fn uniform(&self) -> bool {
        if self.picture.0.dmabuf().is_some() {
            return false;
        }
        let (Ok(p), width) = (self.picture.0.nv12(), self.picture.0.size().0 as usize) else { return false };
        let mut first = None;
        !self.rects.is_empty()
            && self.rects.iter().all(|r| {
                (r.y..r.y + r.height).step_by(7).all(|y| {
                    let at = y as usize * width + r.x as usize;
                    p.luma.get(at..at + r.width as usize).is_some_and(|row| row.iter().step_by(61).all(|&v| v.abs_diff(*first.get_or_insert(v)) <= 3))
                })
            })
    }
}

/// One step for the GPU, in the order the server sent them. Rectangles are in surface
/// coordinates and already checked against the surface.
#[derive(Debug, Clone, PartialEq)]
pub enum GfxOp {
    /// The desktop is now `width`×`height`; every surface is filled white (as RDP's GDI
    /// does).
    Reset { width: u32, height: u32 },
    /// A new surface (white), `width`×`height` (RDP: rounded up to 16, as GDI does).
    /// `alpha`: its pixels have an alpha channel (ARGB; RemoteApp's layered windows).
    Create { id: u16, width: u32, height: u32, alpha: bool },
    Delete { id: u16 },
    /// Show the surface's top-left `width`×`height` at (`x`, `y`) on the desktop, scaled
    /// to `target` (the same size unless the server asked for scaling).
    Map { id: u16, x: i32, y: i32, width: u32, height: u32, target: (u32, u32) },
    /// RemoteApp: the surface's top-left `width`×`height` is the picture of remote
    /// window `window` (RDP's `RailEvent`s name it), scaled to `target`. `surface`: the
    /// surface's whole size, which the picture the window had is copied into.
    MapWindow { id: u16, window: u64, width: u32, height: u32, target: (u32, u32), surface: (u32, u32) },
    /// New pixels: `bgra` holds `rect.width`×`rect.height` BGRA pixels, rows packed.
    Upload { id: u16, rect: Rect, bgra: Vec<u8> },
    /// New pixels as YUV 4:4:4: `yuv` holds the Y, U and V planes of `rect`, one after
    /// the other, rows packed; the GPU converts them (FreeRDP's YUV to RGB formula).
    /// `filter`: undo AVC444's chroma averaging as FreeRDP does (not for AVC420).
    UploadYuv { id: u16, rect: Rect, yuv: Vec<u8>, filter: bool },
    /// New pixels as a picture's own planes: `yuv` holds the brightness of every pixel
    /// of `rect`, then the two colour planes at the size `planes` gives them
    /// ([`Planes::chroma`]), rows packed. The GPU fills in and converts. (Not
    /// [`GfxOp::UploadYuv`]'s arithmetic, which is FreeRDP's to the bit.)
    UploadPlanes { id: u16, rect: Rect, yuv: Vec<u8>, planes: Planes },
    /// Decoded H.264 put together on the GPU: each step writes to the surface's YUV 4:4:4
    /// planes, then `rects` of them are shown, converted as [`GfxOp::UploadYuv`]'s are
    /// (`filter` too).
    Video { id: u16, steps: Vec<VideoStep>, rects: Vec<Rect>, filter: bool },
    /// Fill `rects` with one colour (B, G, R, A; A is 255 on surfaces without alpha).
    Fill { id: u16, rects: Vec<Rect>, bgra: [u8; 4] },
    /// New alpha only: `alpha` holds `rect.width`×`rect.height` values, rows packed;
    /// colours stay.
    UploadAlpha { id: u16, rect: Rect, alpha: Vec<u8> },
    /// Copy `rect` of surface `src` to each point of surface `dst` (may be the same).
    Copy { src: u16, dst: u16, rect: Rect, to: Vec<(i32, i32)> },
    /// Keep `rect` of surface `id` in cache slot `slot`.
    ToCache { id: u16, rect: Rect, slot: u16 },
    /// Draw cache slot `slot` (`width`×`height`) at each point of surface `id`.
    FromCache { slot: u16, id: u16, width: u32, height: u32, to: Vec<(i32, i32)> },
    Evict { slot: u16 },
}

impl GfxOp {
    /// Bytes this op holds: the op itself plus its pixels, rectangles or points (what a
    /// queue of ops costs in memory). Every op counts, so a server that streams fills or
    /// copies without ever ending the frame is bounded as one that streams bitmaps is.
    pub fn bytes(&self) -> usize {
        use std::mem::size_of;
        let held = match self {
            Self::Upload { bgra, .. } => bgra.len(),
            Self::UploadAlpha { alpha, .. } => alpha.len(),
            Self::UploadYuv { yuv, .. } | Self::UploadPlanes { yuv, .. } => yuv.len(),
            Self::Video { steps, rects, .. } => {
                rects.len() * size_of::<Rect>() + steps.iter().map(|s| size_of::<VideoStep>() + s.rects.len() * size_of::<Rect>() + s.picture.0.bytes()).sum::<usize>()
            }
            Self::Fill { rects, .. } => rects.len() * size_of::<Rect>(),
            Self::Copy { to, .. } | Self::FromCache { to, .. } => to.len() * size_of::<(i32, i32)>(),
            Self::Reset { .. }
            | Self::Create { .. }
            | Self::Delete { .. }
            | Self::Map { .. }
            | Self::MapWindow { .. }
            | Self::ToCache { .. }
            | Self::Evict { .. } => 0,
        };
        size_of::<Self>() + held
    }

    /// About how many pixels this op has drawn, however little it holds: what a queue of
    /// ops costs in time (see [`MAX_BATCH_COVER`]). Each rectangle and point counts, and
    /// none as nothing.
    pub fn cover(&self) -> u64 {
        let area = |width: u32, height: u32| (u64::from(width) * u64::from(height)).max(LEAST_COVER);
        let of = |r: &Rect| area(r.width.max(0) as u32, r.height.max(0) as u32);
        match self {
            Self::Reset { .. } => RESET_COVER,
            Self::Create { width, height, .. } => area(*width, *height),
            Self::Map { target, .. } => area(target.0, target.1),
            // Cleared, and the window's picture copied in.
            Self::MapWindow { surface, .. } => 2 * area(surface.0, surface.1),
            Self::Upload { rect, .. } | Self::UploadYuv { rect, .. } | Self::UploadPlanes { rect, .. } | Self::UploadAlpha { rect, .. } | Self::ToCache { rect, .. } => of(rect),
            Self::Fill { rects, .. } => rects.iter().map(of).sum::<u64>().max(LEAST_COVER),
            Self::Video { steps, rects, .. } => steps.iter().flat_map(|s| &s.rects).chain(rects).map(of).sum::<u64>().max(LEAST_COVER),
            // Within one surface: once more, by way of another texture.
            Self::Copy { src, dst, rect, to } => of(rect) * (to.len() as u64 + u64::from(src == dst)).max(1),
            Self::FromCache { width, height, to, .. } => area(*width, *height) * (to.len() as u64).max(1),
            Self::Delete { .. } | Self::Evict { .. } => LEAST_COVER,
        }
    }
}

/// The ops of one server frame (or of updates outside any frame, or a part of a frame
/// past [`MAX_BATCH_BYTES`] or [`MAX_BATCH_COVER`]).
#[derive(Debug, Default)]
pub struct GfxFrame {
    pub ops: Vec<GfxOp>,
    /// The server frame these ops end; acknowledge it to the module once it is on screen
    /// (RDP: `SessionHandle::ack_gfx_frame`). `None` for updates outside a frame.
    pub frame_id: Option<u32>,
    /// When the server's frame began to arrive (before any decoding), to time it to the
    /// screen. `None` outside a frame.
    pub started: Option<std::time::Instant>,
    /// With these ops the server's frame has drawn the whole desktop anew: nothing of an
    /// earlier picture is left, whatever the new one looks like. Said by a module that
    /// knows; one that doesn't leaves it to the session to judge from the ops.
    pub whole: bool,
}

impl GfxFrame {
    /// Bytes the frame's ops hold (see [`GfxOp::bytes`]).
    pub fn bytes(&self) -> usize {
        self.ops.iter().map(GfxOp::bytes).sum()
    }

    /// Pixels the frame's ops draw (see [`GfxOp::cover`]).
    pub fn cover(&self) -> u64 {
        self.ops.iter().map(GfxOp::cover).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_op_counts_toward_the_batch_limit() {
        use std::mem::size_of;
        let op = size_of::<GfxOp>();
        let r = Rect { x: 0, y: 0, width: 4, height: 4 };
        // Ops that hold nothing besides themselves.
        for o in [
            GfxOp::Reset { width: 800, height: 600 },
            GfxOp::Create { id: 1, width: 64, height: 64, alpha: false },
            GfxOp::Delete { id: 1 },
            GfxOp::Map { id: 1, x: 0, y: 0, width: 64, height: 64, target: (64, 64) },
            GfxOp::MapWindow { id: 1, window: 7, width: 64, height: 64, target: (64, 64), surface: (64, 64) },
            GfxOp::ToCache { id: 1, rect: r, slot: 2 },
            GfxOp::Evict { slot: 2 },
        ] {
            assert_eq!(o.bytes(), op, "{o:?}");
        }
        // Pixels, as before.
        assert_eq!(GfxOp::Upload { id: 1, rect: r, bgra: vec![0; 64] }.bytes(), op + 64);
        assert_eq!(GfxOp::UploadAlpha { id: 1, rect: r, alpha: vec![0; 16] }.bytes(), op + 16);
        assert_eq!(GfxOp::UploadYuv { id: 1, rect: r, yuv: vec![0; 48], filter: false }.bytes(), op + 48);
        let planes = Planes { across: 2, down: 2, colours: Colours::Jpeg };
        assert_eq!(GfxOp::UploadPlanes { id: 1, rect: r, yuv: vec![0; 24], planes }.bytes(), op + 24);
        // Fill rectangles and copy points: a server can send 65535 of them per PDU.
        assert_eq!(size_of::<Rect>(), 16);
        assert_eq!(GfxOp::Fill { id: 1, rects: vec![r; 3], bgra: [0; 4] }.bytes(), op + 3 * 16);
        assert_eq!(GfxOp::Copy { src: 1, dst: 1, rect: r, to: vec![(0, 0); 5] }.bytes(), op + 5 * 8);
        assert_eq!(GfxOp::FromCache { slot: 2, id: 1, width: 4, height: 4, to: vec![(0, 0); 7] }.bytes(), op + 7 * 8);
        // A frame (and so the session's queue) counts them too.
        let frame = GfxFrame {
            ops: vec![GfxOp::Fill { id: 1, rects: vec![r; 65535], bgra: [0; 4] }, GfxOp::Delete { id: 1 }],
            frame_id: None,
            started: None,
            whole: false,
        };
        assert_eq!(frame.bytes(), 2 * op + 65535 * 16);
    }

    /// What holds next to nothing but draws a lot counts for what it draws.
    #[test]
    fn every_op_counts_for_the_pixels_it_draws() {
        let r = Rect { x: 0, y: 0, width: 1000, height: 500 };
        let px = 500_000;
        let copy = |src, points: usize| GfxOp::Copy { src, dst: 1, rect: r, to: vec![(0, 0); points] };
        for (op, cover) in [
            (GfxOp::Reset { width: 1, height: 1 }, RESET_COVER),
            (GfxOp::Create { id: 1, width: 1000, height: 500, alpha: false }, px),
            (GfxOp::Map { id: 1, x: 0, y: 0, width: 10, height: 10, target: (1000, 500) }, px),
            (GfxOp::MapWindow { id: 1, window: 7, width: 10, height: 10, target: (10, 10), surface: (1000, 500) }, 2 * px),
            (GfxOp::ToCache { id: 1, rect: r, slot: 2 }, px),
            (GfxOp::UploadAlpha { id: 1, rect: r, alpha: vec![] }, px),
            (GfxOp::Fill { id: 1, rects: vec![r; 3], bgra: [0; 4] }, 3 * px),
            (copy(2, 5), 5 * px),
            (copy(1, 1), 2 * px),
            (GfxOp::FromCache { slot: 2, id: 1, width: 1000, height: 500, to: vec![(0, 0); 7] }, 7 * px),
            // Nothing is free.
            (GfxOp::Fill { id: 1, rects: vec![], bgra: [0; 4] }, LEAST_COVER),
            (GfxOp::FromCache { slot: 2, id: 1, width: 1, height: 1, to: vec![(0, 0); 9] }, 9 * LEAST_COVER),
            (copy(2, 0), px),
            (GfxOp::Evict { slot: 2 }, LEAST_COVER),
        ] {
            assert_eq!(op.cover(), cover, "{op:?}");
        }
        // The largest one PDU can ask for doesn't overflow.
        let all = Rect { x: 0, y: 0, width: 8192, height: 8192 };
        assert_eq!(GfxOp::Fill { id: 1, rects: vec![all; 65535], bgra: [0; 4] }.cover(), 65535 << 26);
        let frame = GfxFrame { ops: vec![copy(2, 1), GfxOp::Delete { id: 1 }], ..GfxFrame::default() };
        assert_eq!(frame.cover(), px + LEAST_COVER);
    }

    #[test]
    fn planes_have_the_sizes_of_their_kind() {
        let kind = |across, down| Planes { across, down, colours: Colours::Jpeg };
        assert_eq!(kind(1, 1).chroma(5, 3), (5, 3));
        assert_eq!(kind(2, 1).chroma(5, 3), (3, 3));
        assert_eq!(kind(2, 2).chroma(5, 3), (3, 2));
        assert_eq!(kind(2, 2).bytes(5, 3), 15 + 12);
        assert!(kind(1, 2).valid() && !kind(0, 1).valid() && !kind(4, 1).valid());
        // Not this picture's planes: nothing is made of them.
        assert_eq!(kind(2, 2).to_bgra(5, 3, &[0; 26]), None);
        assert_eq!(kind(3, 1).to_bgra(3, 1, &[0; 5]), None);
        assert_eq!(kind(1, 1).to_bgra(0, 4, &[]), None);
    }

    #[test]
    fn planes_become_the_colours_jpeg_means() {
        let whole = Planes { across: 1, down: 1, colours: Colours::Jpeg };
        let one = |y: u8, u: u8, v: u8| whole.to_bgra(1, 1, &[y, u, v]).unwrap();
        // Grey is grey at every brightness, to the bit.
        for y in 0..=255 {
            assert_eq!(one(y, 128, 128), [y, y, y, 255]);
        }
        // What JFIF makes of pure red, green and blue, back again (as B, G, R): within
        // one, the values having been rounded on the way there.
        for (yuv, bgr) in [([76, 85, 255], [0, 0, 255]), ([150, 44, 21], [0, 255, 0]), ([29, 255, 107], [255, 0, 0])] {
            let ours = one(yuv[0], yuv[1], yuv[2]);
            assert!((0..3).all(|c| ours[c].abs_diff(bgr[c]) <= 1) && ours[3] == 255, "{yuv:?}: {ours:?}");
        }
        // JFIF's formulas, every value: never more than a rounding away.
        for y in (0..=255).step_by(5) {
            for u in (0..=255).step_by(15) {
                for v in (0..=255).step_by(15) {
                    let (yf, d, e) = (f64::from(y), f64::from(u) - 128.0, f64::from(v) - 128.0);
                    let exact = [yf + 1.772 * d, yf - 0.344_136 * d - 0.714_136 * e, yf + 1.402 * e].map(|c| c.clamp(0.0, 255.0));
                    let ours = one(y as u8, u as u8, v as u8);
                    for c in 0..3 {
                        assert!((f64::from(ours[c]) - exact[c]).abs() <= 0.51, "{y},{u},{v}: {ours:?}, exactly {exact:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn planes_become_the_colours_video_means() {
        let kind = |hd, full| Planes { across: 1, down: 1, colours: Colours::Video { hd, full } };
        let one = |k: Planes, yuv: [u8; 3]| k.to_bgra(1, 1, &yuv).unwrap();
        let near = |ours: Vec<u8>, bgr: [u8; 3]| (0..3).all(|c| ours[c].abs_diff(bgr[c]) <= 2) && ours[3] == 255;
        for hd in [false, true] {
            // Video's black and white are 16 and 235; below and above are no darker
            // and no brighter. With the whole range, 0 and 255.
            assert_eq!(one(kind(hd, false), [16, 128, 128]), [0, 0, 0, 255]);
            assert_eq!(one(kind(hd, false), [235, 128, 128]), [255, 255, 255, 255]);
            assert_eq!(one(kind(hd, false), [0, 128, 128]), [0, 0, 0, 255]);
            assert_eq!(one(kind(hd, false), [126, 128, 128]), [128, 128, 128, 255]);
            assert_eq!(one(kind(hd, true), [126, 128, 128]), [126, 126, 126, 255]);
        }
        // Pure red, green and blue as each standard writes them (the published
        // figures), back again.
        for (hd, yuv, bgr) in [
            (false, [81, 90, 240], [0, 0, 255]),
            (false, [145, 54, 34], [0, 255, 0]),
            (false, [41, 240, 110], [255, 0, 0]),
            (true, [63, 102, 240], [0, 0, 255]),
            (true, [173, 42, 26], [0, 255, 0]),
            (true, [32, 240, 118], [255, 0, 0]),
        ] {
            assert!(near(one(kind(hd, false), yuv), bgr), "hd {hd} {yuv:?}: {:?}", one(kind(hd, false), yuv));
        }
        // The two standards differ: the same values are not the same colour.
        assert_ne!(one(kind(false, false), [81, 90, 240]), one(kind(true, false), [81, 90, 240]));
        // With the whole range and BT.601's weights, video's colours are JPEG's.
        assert_eq!(kind(false, true).conversion(), Planes { across: 1, down: 1, colours: Colours::Jpeg }.conversion());
    }

    #[test]
    fn a_colour_between_two_samples_is_their_mean_by_distance() {
        // 4:2:0, four pixels by two: grey everywhere, one colour sample per two by two.
        // The first is blue-ish (U high), the second neutral.
        let kind = Planes { across: 2, down: 2, colours: Colours::Jpeg };
        let yuv = [[128; 8].as_slice(), &[228, 128], &[128, 128]].concat();
        let bgra = kind.to_bgra(4, 2, &yuv).unwrap();
        let blue: Vec<u8> = bgra.chunks_exact(4).map(|p| p[0]).collect();
        // U as the pixels see it: 228 (the edge), 203 and 153 (three parts to one, and
        // one to three), 128 (the edge); both rows alike. Blue is 128 + 1.772 (U - 128).
        let expect = |u: f32| (128.0 + 1.772 * (u - 128.0)).clamp(0.0, 255.0).round() as u8;
        assert_eq!(blue[..4], [expect(228.0), expect(203.0), expect(153.0), expect(128.0)]);
        assert_eq!(blue[..4], blue[4..]);
        // Video's samples stand on the left pixel of their two: the first pixel has the
        // first sample's colour whole, the second is halfway to the next. Down, they
        // stand between their two rows, as JPEG's do.
        let video = Planes { across: 2, down: 2, colours: Colours::Video { hd: false, full: true } };
        assert_eq!((video.shift(), kind.shift(), Planes { across: 1, ..video }.shift()), (0.25, 0.0, 0.0));
        let blue: Vec<u8> = video.to_bgra(4, 2, &yuv).unwrap().chunks_exact(4).map(|p| p[0]).collect();
        assert_eq!(blue[..4], [expect(228.0), expect(178.0), expect(128.0), expect(128.0)]);
        assert_eq!(blue[..4], blue[4..]);
        // An odd width: the last column has a sample of its own.
        let yuv = [[128; 3].as_slice(), &[128, 228], &[128, 128]].concat();
        let odd = Planes { across: 2, down: 1, colours: Colours::Jpeg }.to_bgra(3, 1, &yuv).unwrap();
        assert_eq!(odd[8], expect(228.0));
    }

    const SCREEN: Planes = Planes { across: 2, down: 2, colours: Colours::Screen };
    const VIDEO: Planes = Planes { across: 2, down: 2, colours: Colours::Video { hd: true, full: true } };

    #[test]
    fn a_screens_colours_are_bt709s_over_the_whole_range_from_the_middle() {
        assert_eq!(SCREEN.conversion(), VIDEO.conversion());
        assert_eq!((SCREEN.shift(), VIDEO.shift()), (0.0, 0.25));
        // What the brightness can guide: video with halved colours, not a still
        // picture's planes and not colours that are all there.
        assert!(SCREEN.video_halved() && VIDEO.video_halved());
        assert!(!Planes { colours: Colours::Jpeg, ..SCREEN }.video_halved());
        assert!(!Planes { across: 1, ..VIDEO }.video_halved() && !Planes { down: 1, ..VIDEO }.video_halved());
    }

    #[test]
    fn guided_by_an_even_brightness_the_colours_are_the_plain_ones() {
        // One brightness everywhere, colours that differ from sample to sample: every
        // sample counts alike, so nothing changes (to a rounding of the sums).
        let (w, h) = (16, 8);
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        let yuv: Vec<u8> = std::iter::repeat_n(120, w * h).chain((0..w * h / 2).map(|_| next())).collect();
        for kind in [SCREEN, VIDEO] {
            let (plain, guided) = (kind.to_bgra(w, h, &yuv).unwrap(), kind.to_bgra_guided(w, h, &yuv).unwrap());
            assert!(plain.iter().zip(&guided).all(|(a, b)| a.abs_diff(*b) <= 1), "{kind:?}");
        }
        // Not this picture's planes: nothing, as without the guide.
        assert_eq!(SCREEN.to_bgra_guided(16, 8, &yuv[1..]), None);
    }

    #[test]
    fn guided_a_pixel_takes_its_colour_from_its_own_side_of_an_edge() {
        // Eight pixels by two: dark with a blue cast on the left, bright with a red one
        // on the right, the edge between two colour samples. Plainly, the pixel on each
        // side of the edge gets a quarter of the other side's colour; guided, almost none.
        let yuv = [[40, 40, 40, 40, 220, 220, 220, 220].repeat(2).as_slice(), &[200, 200, 100, 100], &[100, 100, 200, 200]].concat();
        let (plain, guided) = (SCREEN.to_bgra(8, 2, &yuv).unwrap(), SCREEN.to_bgra_guided(8, 2, &yuv).unwrap());
        let pixel = |p: &[u8], x: usize| [p[x * 4], p[x * 4 + 1], p[x * 4 + 2]];
        // Away from the edge both are the side's own colour.
        assert_eq!((pixel(&plain, 0), pixel(&plain, 7)), (pixel(&guided, 0), pixel(&guided, 7)));
        for (edge, side) in [(3, 0), (4, 7)] {
            let off = |p: &[u8]| (0..3).map(|c| pixel(p, edge)[c].abs_diff(pixel(p, side)[c])).max().unwrap();
            assert!(off(&plain) > 20, "plainly the colours run over the edge: {:?} beside {:?}", pixel(&plain, edge), pixel(&plain, side));
            assert!(off(&guided) <= 1, "guided they don't: {:?} beside {:?}", pixel(&guided, edge), pixel(&guided, side));
        }
        // Video's samples stand on the left pixel of their two: the brightness there
        // is that pixel's, not the mean of the two. With an edge inside a sample's two
        // pixels (dark, then bright), the sample is the dark pixel's.
        let yuv = [[40, 40, 40, 220, 220, 220, 220, 220].repeat(2).as_slice(), &[200, 200, 100, 100], &[128; 4]].concat();
        let guided = VIDEO.to_bgra_guided(8, 2, &yuv).unwrap();
        assert_eq!(pixel(&guided, 2), pixel(&guided, 0), "the dark pixel of the pair has the dark side's colour");
        assert!(pixel(&guided, 3)[0].abs_diff(pixel(&guided, 7)[0]) <= 2, "the bright one the bright side's: {:?} beside {:?}", pixel(&guided, 3), pixel(&guided, 7));
    }

    /// The filter as tests/compare/chroma.c measured it ("guided 10"), written out
    /// again from its text: the colour values at pixel (`x`, `y`). `left`: video's
    /// siting, which chroma.c hasn't.
    fn measured(w: usize, h: usize, yuv: &[u8], x: usize, y: usize, left: bool) -> (f64, f64) {
        let (cw, ch) = (w / 2, h / 2);
        let (luma, u, v) = (&yuv[..w * h], &yuv[w * h..w * h + cw * ch], &yuv[w * h + cw * ch..]);
        let low = |i: usize, j: usize| {
            let at = |dx: usize, dy: usize| f64::from(luma[(2 * j + dy) * w + 2 * i + dx]);
            if left { (at(0, 0) + at(0, 1)) / 2.0 } else { (at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1)) / 4.0 }
        };
        let (cx, cy) = ((x as f64 + 0.5) / 2.0 - 0.5 + if left { 0.25 } else { 0.0 }, (y as f64 + 0.5) / 2.0 - 0.5);
        let (i0, j0) = (cx.floor(), cy.floor());
        let (fx, fy, mine) = (cx - i0, cy - j0, f64::from(luma[y * w + x]));
        let (mut sum, mut su, mut sv) = (0.0, 0.0, 0.0);
        for dj in 0..2 {
            for di in 0..2 {
                let (i, j) = ((i0 as i64 + di).clamp(0, cw as i64 - 1) as usize, (j0 as i64 + dj).clamp(0, ch as i64 - 1) as usize);
                let d = (mine - low(i, j)) / 10.0;
                let weight = (1.0 - (di as f64 - fx).abs()) * (1.0 - (dj as f64 - fy).abs()) / (1.0 + d * d);
                sum += weight;
                su += weight * f64::from(u[j * cw + i]);
                sv += weight * f64::from(v[j * cw + i]);
            }
        }
        (su / sum, sv / sum)
    }

    #[test]
    fn the_guided_colours_are_the_measured_filters() {
        // Planes of noise and of blocks with sharp edges, every pixel held against the
        // filter that was measured.
        let (w, h) = (64, 48);
        let mut seed = 0x2468_ace1u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        let mut yuv = Vec::with_capacity(w * h * 3 / 2);
        for at in 0..w * h {
            let (x, y) = (at % w, at / w);
            yuv.push(if y < h / 2 { next() } else if (x / 5 + y / 3) % 2 == 0 { 30 + (next() & 7) } else { 200 + (next() & 15) });
        }
        yuv.extend((0..w * h / 2).map(|_| next()));
        for (kind, left) in [(SCREEN, false), (VIDEO, true)] {
            let ours = kind.to_bgra_guided(w, h, &yuv).unwrap();
            let (m, offset) = kind.conversion();
            let mut worst = 0;
            for y in 0..h {
                for x in 0..w {
                    let (u, v) = measured(w, h, &yuv, x, y, left);
                    let values = [f64::from(yuv[y * w + x]) / 255.0 - f64::from(offset[0]), u / 255.0 - f64::from(offset[1]), v / 255.0 - f64::from(offset[2])];
                    for c in 0..3 {
                        let exact = (0..3).map(|k| f64::from(m[3 * k + c]) * values[k]).sum::<f64>().clamp(0.0, 1.0) * 255.0;
                        worst = worst.max((f64::from(ours[(y * w + x) * 4 + 2 - c]) - exact).abs().ceil() as u32);
                    }
                }
            }
            assert!(worst <= 1, "{kind:?}: {worst} of 255 from the measured filter");
        }
    }

    /// What the processor pays where no GPU makes the colours:
    /// `cargo test --release -p remote guided_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn guided_speed() {
        let (w, h) = (1280, 720);
        // Brightness and colours that change from pixel to pixel, as a picture's do.
        let yuv: Vec<u8> = (0..VIDEO.bytes(w, h)).map(|i| (i * 31 % 251) as u8).collect();
        let doubled: Vec<u8> = (0..w * h * 3).map(|i| (i * 31 % 251) as u8).collect();
        let time = |f: &mut dyn FnMut()| {
            let t = std::time::Instant::now();
            for _ in 0..50 {
                f();
            }
            t.elapsed().as_secs_f64() * 1e3 / 50.0
        };
        let plain = time(&mut || { std::hint::black_box(VIDEO.to_bgra(w, h, std::hint::black_box(&yuv))); });
        let guided = time(&mut || { std::hint::black_box(VIDEO.to_bgra_guided(w, h, std::hint::black_box(&yuv))); });
        let again = time(&mut || { std::hint::black_box(halved(w, h, std::hint::black_box(&doubled))); });
        println!("a 1280x720 picture's colours on the processor: {plain:.2} ms between their samples, {guided:.2} ms guided; doubled colours halved again: {again:.2} ms");
    }

    #[test]
    fn doubled_colours_are_halved_to_each_squares_first() {
        // Five by three: the colour planes hold a value for every pixel, the same in
        // each two by two (the last column and row have squares of their own).
        let y: Vec<u8> = (0..15).collect();
        let doubled = |a: u8| [a, a, a + 1, a + 1, a + 2, a, a, a + 1, a + 1, a + 2, a + 3, a + 3, a + 4, a + 4, a + 5];
        let yuv = [y.as_slice(), &doubled(100), &doubled(200)].concat();
        let planes = halved(5, 3, &yuv).unwrap();
        assert_eq!(planes.len(), SCREEN.bytes(5, 3));
        assert_eq!(planes[..15], y[..]);
        assert_eq!(planes[15..], [100, 101, 102, 103, 104, 105, 200, 201, 202, 203, 204, 205]);
        assert_eq!((halved(5, 3, &yuv[1..]), halved(0, 3, &[])), (None, None));
    }
}
