//! Menu bitmaps → straight RGBA. The helper asks `GetDIBits` for 32 bits per pixel (BGRA rows);
//! what the alpha byte means depends on how the handler made its bitmap, so it is guessed here:
//!
//! - all alpha 0: an old 24-bit-style bitmap (or 32-bit without alpha): opaque;
//! - some colour channel above its alpha: straight alpha (not premultiplied);
//! - otherwise premultiplied (what `AlphaBlend` wants, and what the shell usually hands out):
//!   divided back out.
//!
//! The S4 run records which of the three each icon was, so the real piece knows what to expect.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Alpha {
    /// No alpha in the source: made opaque.
    None,
    Straight,
    Premultiplied,
}

/// Convert BGRA rows (as `GetDIBits` writes them for 32 bpp) to straight RGBA, top row first.
/// `stride` is the source's bytes per row (≥ w × 4); `bottom_up` when the rows come last-first
/// (a positive `biHeight`). None when the buffer is too short.
pub fn bgra_to_rgba(src: &[u8], w: u32, h: u32, stride: usize, bottom_up: bool) -> Option<(Vec<u8>, Alpha)> {
    let (w, h) = (w as usize, h as usize);
    if stride < w * 4 || (h > 0 && src.len() < stride * (h - 1) + w * 4) {
        return None;
    }
    let row = |y: usize| {
        let sy = if bottom_up { h - 1 - y } else { y };
        &src[sy * stride..sy * stride + w * 4]
    };
    let mut any_alpha = false;
    let mut straight = false;
    for y in 0..h {
        for p in row(y).chunks_exact(4) {
            let a = p[3];
            if a != 0 {
                any_alpha = true;
            }
            if p[0] > a || p[1] > a || p[2] > a {
                straight = true;
            }
        }
    }
    let kind = if !any_alpha {
        Alpha::None
    } else if straight {
        Alpha::Straight
    } else {
        Alpha::Premultiplied
    };
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for p in row(y).chunks_exact(4) {
            let (b, g, r, a) = (p[0], p[1], p[2], p[3]);
            match kind {
                Alpha::None => out.extend_from_slice(&[r, g, b, 255]),
                Alpha::Straight => out.extend_from_slice(&[r, g, b, a]),
                Alpha::Premultiplied => {
                    let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8 };
                    out.extend_from_slice(&[un(r), un(g), un(b), a]);
                }
            }
        }
    }
    Some((out, kind))
}

/// A minimal PNG (RGBA8, stored deflate blocks, no compression) so the owner can look at the
/// icons that were read. Large enough for menu icons; not meant for anything else.
pub fn png_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    assert_eq!(rgba.len(), (w * h * 4) as usize);
    let mut raw = Vec::with_capacity(rgba.len() + h as usize);
    for row in rgba.chunks_exact((w * 4).max(1) as usize) {
        raw.push(0); // filter: none
        raw.extend_from_slice(row);
    }
    // zlib: header, stored blocks of at most 65535 bytes, adler32
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65535).peekable();
    if blocks.peek().is_none() {
        z.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(b) = blocks.next() {
        let last = blocks.peek().is_none();
        z.push(last as u8);
        let n = b.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(b);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8 bits, RGBA, deflate, filter 0, no interlace
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", &[]);
    png
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

pub fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_alpha_becomes_opaque_and_channels_swap() {
        // 2×1: blue, red (BGRA, alpha 0)
        let src = [255, 0, 0, 0, 0, 0, 255, 0];
        let (px, a) = bgra_to_rgba(&src, 2, 1, 8, false).unwrap();
        assert_eq!(a, Alpha::None);
        assert_eq!(px, vec![0, 0, 255, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn premultiplied_is_divided_back_out() {
        // half-transparent white premultiplied = 128,128,128,128; and a transparent pixel
        let src = [128, 128, 128, 128, 0, 0, 0, 0];
        let (px, a) = bgra_to_rgba(&src, 2, 1, 8, false).unwrap();
        assert_eq!(a, Alpha::Premultiplied);
        assert_eq!(px, vec![255, 255, 255, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn a_channel_above_its_alpha_means_straight() {
        let src = [200, 10, 10, 100, 0, 0, 0, 255];
        let (px, a) = bgra_to_rgba(&src, 2, 1, 8, false).unwrap();
        assert_eq!(a, Alpha::Straight);
        assert_eq!(px, vec![10, 10, 200, 100, 0, 0, 0, 255]);
    }

    #[test]
    fn bottom_up_rows_and_padded_stride() {
        // 1×2 with 8-byte rows (4 bytes of padding each): bottom row first in memory
        let src = [1, 2, 3, 255, 9, 9, 9, 9, 4, 5, 6, 255, 9, 9, 9, 9];
        let (px, _) = bgra_to_rgba(&src, 1, 2, 8, true).unwrap();
        assert_eq!(px, vec![6, 5, 4, 255, 3, 2, 1, 255]);
        let (px, _) = bgra_to_rgba(&src, 1, 2, 8, false).unwrap();
        assert_eq!(px, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn short_buffers_are_refused() {
        assert!(bgra_to_rgba(&[0; 7], 2, 1, 8, false).is_none());
        assert!(bgra_to_rgba(&[0; 16], 2, 1, 4, false).is_none(), "stride below w*4");
        assert_eq!(bgra_to_rgba(&[], 0, 0, 0, false).unwrap().0, Vec::<u8>::new());
    }

    #[test]
    fn checksums_match_known_values() {
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn png_is_well_formed() {
        let png = png_rgba(2, 2, &[255; 16]);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
        assert_eq!(&png[png.len() - 4..], &[0xAE, 0x42, 0x60, 0x82]);
        // the stored block holds 2 rows of (filter byte + 8 bytes)
        let idat_len = u32::from_be_bytes(png[33..37].try_into().unwrap());
        assert_eq!(&png[37..41], b"IDAT");
        assert_eq!(idat_len as usize, 2 + 5 + 18 + 4);
    }
}
