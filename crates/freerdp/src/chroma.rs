//! The second half of an AVC444v2 picture's colours (MS-RDPEGFX 3.3.8.3.3), written into
//! the YUV 4:4:4 planes beside the first. FreeRDP's SSE4.1 version stores through a byte
//! mask, past the CPU's caches, which makes it the slowest step of such a picture; this one
//! reads, blends and stores. The result is the same to the byte.

use std::arch::x86_64::*;

/// One rectangle to fill in. Positions and strides are in bytes, which are samples here.
pub(crate) struct Chroma<'a> {
    /// The decoded auxiliary picture's Y, U and V planes, and their strides.
    pub src: [&'a [u8]; 3],
    pub src_step: [usize; 3],
    /// Its width as FreeRDP aligns it: the V halves start at half and a quarter of it.
    pub total: usize,
    pub dst_step: usize,
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
}

impl Chroma<'_> {
    /// Fill in the rectangle in the 4:4:4 planes `u` and `v`. False, with nothing or only a
    /// part written, if a plane is too small for it or the rectangle starts at an odd row
    /// (the caller leaves that one to FreeRDP).
    pub fn combine(&self, u: &mut [u8], v: &mut [u8]) -> bool {
        if !self.top.is_multiple_of(2) {
            return false;
        }
        (0..self.height).all(|y| self.row(y, u, v).is_some()) && (self.height.is_multiple_of(2) || self.past(u, v).is_some())
    }

    /// The even columns of an odd row come from the U and V planes: (U's, V's) halves.
    fn even(&self, y: usize) -> Option<[(&[u8], &[u8]); 2]> {
        let n = self.width.div_ceil(4);
        let plane = |i: usize, half: usize| {
            let at = self.src_step[i] * ((y + self.top) / 2) + self.left / 4 + half;
            self.src[i].get(at..at + n)
        };
        let half = self.total / 4;
        Some([(plane(1, 0)?, plane(2, 0)?), (plane(1, half)?, plane(2, half)?)])
    }

    fn row(&self, y: usize, u: &mut [u8], v: &mut [u8]) -> Option<()> {
        let n = self.width.div_ceil(2);
        let from = self.src_step[0] * (y + self.top) + self.left / 2;
        let at = self.dst_step * (y + self.top) + self.left;
        let odd = [self.src[0].get(from..from + n)?, self.src[0].get(from + self.total / 2..from + self.total / 2 + n)?];
        let even = if y % 2 == 1 { Some(self.even(y)?) } else { None };
        for (i, plane) in [u, v].into_iter().enumerate() {
            odd_columns(plane.get_mut(at..at + 2 * n)?, odd[i]);
            if let Some(e) = &even {
                even_columns(plane.get_mut(at..at + 4 * e[i].0.len())?, e[i].0, e[i].1);
            }
        }
        Some(())
    }

    /// An odd height's last row of even columns, one past the rectangle, as FreeRDP has it.
    fn past(&self, u: &mut [u8], v: &mut [u8]) -> Option<()> {
        let e = self.even(self.height)?;
        let at = self.dst_step * (self.height + self.top) + self.left;
        for (i, plane) in [u, v].into_iter().enumerate() {
            even_columns(plane.get_mut(at..at + 4 * e[i].0.len())?, e[i].0, e[i].1);
        }
        Some(())
    }
}

/// `dst`'s odd bytes become `src`; its even ones stay.
fn odd_columns(dst: &mut [u8], src: &[u8]) {
    let mut d = dst.chunks_exact_mut(32);
    let mut s = src.chunks_exact(16);
    for (d, s) in d.by_ref().zip(s.by_ref()) {
        // SAFETY: SSE2 is part of x86-64; `d` is 32 bytes and `s` 16, unaligned loads.
        unsafe {
            let keep = _mm_set1_epi16(0x00FF);
            let new = _mm_loadu_si128(s.as_ptr().cast());
            let zero = _mm_setzero_si128();
            let (lo, hi) = (d.as_mut_ptr().cast::<__m128i>(), d.as_mut_ptr().add(16).cast::<__m128i>());
            _mm_storeu_si128(lo, _mm_or_si128(_mm_and_si128(_mm_loadu_si128(lo), keep), _mm_unpacklo_epi8(zero, new)));
            _mm_storeu_si128(hi, _mm_or_si128(_mm_and_si128(_mm_loadu_si128(hi), keep), _mm_unpackhi_epi8(zero, new)));
        }
    }
    for (d, &s) in d.into_remainder().chunks_exact_mut(2).zip(s.remainder()) {
        d[1] = s;
    }
}

/// `dst`'s bytes 0, 4, 8... become `a` and 2, 6, 10... `b`; its odd ones stay.
fn even_columns(dst: &mut [u8], a: &[u8], b: &[u8]) {
    let mut d = dst.chunks_exact_mut(32);
    let (mut a, mut b) = (a.chunks_exact(8), b.chunks_exact(8));
    for (d, (a, b)) in d.by_ref().zip(a.by_ref().zip(b.by_ref())) {
        // SAFETY: SSE2 is part of x86-64; `d` is 32 bytes, `a` and `b` 8, unaligned loads.
        unsafe {
            let keep = _mm_set1_epi16(0xFF00u16 as i16);
            let new = _mm_unpacklo_epi8(_mm_loadl_epi64(a.as_ptr().cast()), _mm_loadl_epi64(b.as_ptr().cast()));
            let zero = _mm_setzero_si128();
            let (lo, hi) = (d.as_mut_ptr().cast::<__m128i>(), d.as_mut_ptr().add(16).cast::<__m128i>());
            _mm_storeu_si128(lo, _mm_or_si128(_mm_and_si128(_mm_loadu_si128(lo), keep), _mm_unpacklo_epi8(new, zero)));
            _mm_storeu_si128(hi, _mm_or_si128(_mm_and_si128(_mm_loadu_si128(hi), keep), _mm_unpackhi_epi8(new, zero)));
        }
    }
    for (d, (&a, &b)) in d.into_remainder().chunks_exact_mut(4).zip(a.remainder().iter().zip(b.remainder())) {
        d[0] = a;
        d[2] = b;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys;

    /// Against FreeRDP's own combine, over every kind of edge.
    #[test]
    fn the_same_bytes_as_freerdps() {
        let combine = unsafe { (*sys::primitives_get()).YUV420CombineToYUV444.unwrap() };
        let mut seed = 1u32;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 24) as u8
                })
                .collect()
        };
        let (w, h) = (416usize, 80usize);
        let (cs, step) = (w / 2 + 16, w + 32);
        let src = [noise(w * h + 16), noise(cs * h / 2 + 16), noise(cs * h / 2 + 16)];
        let planes = noise(step * (h + 16) * 3);
        for left in [0, 1, 2, 3, 4, 6, 16, 18, 64] {
            for top in [0, 1, 2, 5, 16] {
                for width in [1, 2, 3, 4, 5, 15, 16, 31, 32, 33, 63, 64, 66, 127, 130, 255, 256, 300, 352] {
                    for height in [1, 2, 3, 15, 16, 33, 60] {
                        let (mut theirs, mut ours) = (planes.clone(), planes.clone());
                        let size = step * (h + 16);
                        let base = theirs.as_mut_ptr();
                        let mut dst = unsafe { [base, base.add(size), base.add(2 * size)] };
                        let mut from = [src[0].as_ptr(), src[1].as_ptr(), src[2].as_ptr()];
                        let roi = sys::RECTANGLE_16 { left: left as u16, top: top as u16, right: (left + width) as u16, bottom: (top + height) as u16 };
                        let rc = unsafe {
                            combine(sys::avc444_frame_type::AVC444_CHROMAv2, from.as_mut_ptr(), [w as u32, cs as u32, cs as u32].as_ptr(), w as u32, h as u32, dst.as_mut_ptr(), [step as u32; 3].as_ptr(), &roi)
                        };
                        assert_eq!(rc, 0);
                        let (_, uv) = ours.split_at_mut(size);
                        let (u, v) = uv.split_at_mut(size);
                        let c = Chroma { src: [&src[0], &src[1], &src[2]], src_step: [w, cs, cs], total: w, dst_step: step, left, top, width, height };
                        assert_eq!(c.combine(u, v), top % 2 == 0);
                        assert!(top % 2 != 0 || ours == theirs, "{width}x{height} at {left},{top}");
                    }
                }
            }
        }
    }

    #[test]
    fn planes_too_small_are_refused() {
        let small = [0u8; 64];
        let c = Chroma { src: [&small; 3], src_step: [64, 40, 40], total: 64, dst_step: 96, left: 0, top: 0, width: 64, height: 16 };
        assert!(!c.combine(&mut [0; 4096], &mut [0; 4096]));
    }

    /// `cargo test --release -p freerdp --lib chroma -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn how_long_a_full_picture_takes() {
        let combine = unsafe { (*sys::primitives_get()).YUV420CombineToYUV444.unwrap() };
        for (w, h) in [(1920usize, 1088usize), (2560, 1440), (3840, 2160)] {
            let (cs, step) = (w / 2 + 16, w + 32);
            let src = [vec![1u8; w * h + 16], vec![2u8; cs * h / 2 + 16], vec![3u8; cs * h / 2 + 16]];
            let size = step * (h + 16);
            let mut dst = vec![0u8; size * 3];
            let mut upload = vec![0u8; w * h * 3];
            let mut time = |ours: bool| {
                let mut t: Vec<_> = (0..60)
                    .map(|_| {
                        let at = std::time::Instant::now();
                        if ours {
                            let (_, uv) = dst.split_at_mut(size);
                            let (u, v) = uv.split_at_mut(size);
                            assert!(Chroma { src: [&src[0], &src[1], &src[2]], src_step: [w, cs, cs], total: w, dst_step: step, left: 0, top: 0, width: w, height: h }.combine(u, v));
                        } else {
                            let base = dst.as_mut_ptr();
                            let mut to = unsafe { [base, base.add(size), base.add(2 * size)] };
                            let mut from = [src[0].as_ptr(), src[1].as_ptr(), src[2].as_ptr()];
                            let roi = sys::RECTANGLE_16 { left: 0, top: 0, right: w as u16, bottom: h as u16 };
                            unsafe { combine(sys::avc444_frame_type::AVC444_CHROMAv2, from.as_mut_ptr(), [w as u32, cs as u32, cs as u32].as_ptr(), w as u32, h as u32, to.as_mut_ptr(), [step as u32; 3].as_ptr(), &roi) };
                        }
                        let combined = at.elapsed();
                        for (o, d) in upload.chunks_exact_mut(w).zip((0..3).flat_map(|p| (0..h).map(move |y| p * size + y * step))) {
                            o.copy_from_slice(&dst[d..d + w]);
                        }
                        (combined, at.elapsed())
                    })
                    .collect();
                t.sort();
                t[30]
            };
            println!("{w}x{h}: FreeRDP {:?}, ours {:?} (combine, and with the copy after it)", time(false), time(true));
        }
    }
}
