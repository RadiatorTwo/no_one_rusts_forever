//! S3 texture compression as DirectDraw knows it (FourCC DXT1 to DXT5): blocks of 4x4 texels,
//! 8 bytes each in DXT1, 16 in the others. DXT2 and DXT4 are DXT3 and DXT5 with the colour
//! already multiplied by alpha; they are decoded as they are stored.

pub const DXT1: u32 = u32::from_le_bytes(*b"DXT1");
pub const DXT2: u32 = u32::from_le_bytes(*b"DXT2");
pub const DXT3: u32 = u32::from_le_bytes(*b"DXT3");
pub const DXT4: u32 = u32::from_le_bytes(*b"DXT4");
pub const DXT5: u32 = u32::from_le_bytes(*b"DXT5");

pub const ALL: [u32; 5] = [DXT1, DXT2, DXT3, DXT4, DXT5];

/// The bytes of a block, or None for another FourCC.
pub fn block_bytes(fourcc: u32) -> Option<u32> {
    match fourcc {
        DXT1 => Some(8),
        DXT2 | DXT3 | DXT4 | DXT5 => Some(16),
        _ => None,
    }
}

/// The bytes of a row of blocks.
pub fn row_bytes(w: u32, fourcc: u32) -> u32 {
    w.div_ceil(4).max(1) * block_bytes(fourcc).unwrap_or(0)
}

/// The bytes of a picture (dwLinearSize): whole blocks, one at least.
pub fn size(w: u32, h: u32, fourcc: u32) -> u32 {
    row_bytes(w, fourcc) * h.div_ceil(4).max(1)
}

/// DXT1 has one-bit alpha only when a three-colour block uses selector 3.
pub fn has_alpha(data: &[u8], w: u32, h: u32, code: u32) -> bool {
    if code != DXT1 {
        return matches!(code, DXT2 | DXT3 | DXT4 | DXT5);
    }
    let stride = w.div_ceil(4);
    data.chunks_exact(8).enumerate().any(|(i, b)| {
        if u16::from_le_bytes([b[0], b[1]]) > u16::from_le_bytes([b[2], b[3]]) {
            return false;
        }
        let cols = (w - i as u32 % stride * 4).min(4);
        let rows = (h - i as u32 / stride * 4).min(4);
        b[4..4 + rows as usize].iter().any(|row| {
            (0..cols).any(|x| (row >> (2 * x)) & 3 == 3)
        })
    })
}

/// 565 as red, green, blue of 8 bits.
fn rgb(c: u16) -> [u32; 3] {
    let (r, g, b) = (c as u32 >> 11, c as u32 >> 5 & 63, c as u32 & 31);
    [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
}

/// The texels of a colour block (red in the low byte, alpha in the high one). `one_bit`: DXT1,
/// where the order of the two colours chooses four colours or three and a transparent one.
fn colours(b: &[u8], one_bit: bool) -> [u32; 16] {
    let (c0, c1) = (u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]]));
    let (p, q) = (rgb(c0), rgb(c1));
    let pack = |f: &dyn Fn(usize) -> u32| f(0) | f(1) << 8 | f(2) << 16 | 0xff00_0000;
    let mut pal = [pack(&|k| p[k]), pack(&|k| q[k]), 0, 0];
    if c0 > c1 || !one_bit {
        pal[2] = pack(&|k| (2 * p[k] + q[k]) / 3);
        pal[3] = pack(&|k| (p[k] + 2 * q[k]) / 3);
    } else {
        pal[2] = pack(&|k| (p[k] + q[k]) / 2);
    }
    let bits = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    std::array::from_fn(|k| pal[(bits >> (2 * k) & 3) as usize])
}

/// The alpha of a DXT5 block's texels.
fn alphas(b: &[u8]) -> [u32; 16] {
    let (a0, a1) = (b[0] as u32, b[1] as u32);
    let mut pal = [a0, a1, 0, 0, 0, 0, 0, 255];
    if a0 > a1 {
        for k in 1..7 {
            pal[1 + k as usize] = ((7 - k) * a0 + k * a1) / 7;
        }
    } else {
        for k in 1..5 {
            pal[1 + k as usize] = ((5 - k) * a0 + k * a1) / 5;
        }
    }
    let bits = (0..6).fold(0u64, |v, k| v | (b[2 + k] as u64) << (8 * k));
    std::array::from_fn(|k| pal[(bits >> (3 * k) & 7) as usize])
}

/// The picture's texels row by row, the top one first: red in the low byte, alpha in the high
/// one. Bytes that are missing leave their blocks transparent black.
pub fn decode(data: &[u8], w: u32, h: u32, fourcc: u32) -> Vec<u32> {
    let mut out = vec![0; (w * h) as usize];
    let Some(bytes) = block_bytes(fourcc) else {
        return out;
    };
    let across = w.div_ceil(4).max(1);
    for (n, b) in data.chunks_exact(bytes as usize).enumerate() {
        let (bx, by) = (n as u32 % across * 4, n as u32 / across * 4);
        if by >= h {
            break;
        }
        let texels = match fourcc {
            DXT1 => colours(b, true),
            DXT2 | DXT3 => {
                let bits = u64::from_le_bytes(b[..8].try_into().unwrap());
                let c = colours(&b[8..], false);
                std::array::from_fn(|k| {
                    c[k] & 0xff_ffff | (bits >> (4 * k) & 15) as u32 * 17 << 24
                })
            }
            _ => {
                let (a, c) = (alphas(b), colours(&b[8..], false));
                std::array::from_fn(|k| c[k] & 0xff_ffff | a[k] << 24)
            }
        };
        for (k, &t) in texels.iter().enumerate() {
            let (x, y) = (bx + k as u32 % 4, by + k as u32 / 4);
            if x < w && y < h {
                out[(y * w + x) as usize] = t;
            }
        }
    }
    out
}

fn luma([r, g, b]: [i32; 3]) -> i32 {
    (77 * r + 150 * g + 29 * b + 128) >> 8
}

/// Reduce DXT1 colour bands in one decoded level. Keep the centre's 8-bit
/// luma and average only similar RGB-minus-luma values in a 5x5 footprint.
/// 24 is the empirical limit for the 565 endpoint noise in NOLF's metal walls.
pub fn smooth_chroma(px: &mut [u32], w: usize, h: usize, repeat: [bool; 2]) {
    const LIMIT: u8 = 24;
    if w == 0 || h == 0 {
        return;
    }
    // Pad by two so the inner loop needs no addressing arithmetic. Missing
    // neighbours at non-repeating edges and transparent texels never contribute.
    const HOLE: [i16; 3] = [1024; 3];
    let coord = |i: usize, n: usize, wrap: bool| {
        if wrap {
            Some((i + 2 * n - 2) % n)
        } else {
            (2..n + 2).contains(&i).then(|| i - 2)
        }
    };
    let stride = w + 4;
    let mut chroma = vec![HOLE; stride * (h + 4)];
    for (j, row) in chroma.chunks_exact_mut(stride).enumerate() {
        let Some(y) = coord(j, h, repeat[1]) else { continue };
        for (i, c) in row.iter_mut().enumerate() {
            let Some(x) = coord(i, w, repeat[0]) else { continue };
            let [r, g, b, a] = px[y * w + x].to_le_bytes();
            // Near a channel limit, rejecting out-of-gamut results on just
            // one side biases the average colour (e.g. saturated wood grain).
            // Leave a full chroma step of headroom on both sides.
            if a != 0 && r.min(g).min(b) >= LIMIT && r.max(g).max(b) <= 255 - LIMIT {
                let rgb = [r, g, b].map(i32::from);
                *c = rgb.map(|v| (v - luma(rgb)) as i16);
            }
        }
    }
    for (y, row) in px.chunks_exact_mut(w).enumerate() {
        for (x, p) in row.iter_mut().enumerate() {
            let [r, g, b, a] = p.to_le_bytes();
            let start = y * stride + x;
            let [cr, cg, cb] = chroma[start + 2 * stride + 2];
            if [cr, cg, cb] == HOLE {
                continue;
            }
            let mut sum = [0i32; 3];
            let mut count = 0;
            for dy in 0..5 {
                let i = start + dy * stride;
                for &[u, v, t] in &chroma[i..i + 5] {
                    if (cr - u).abs().max((cg - v).abs()).max((cb - t).abs()) <= i16::from(LIMIT) {
                        sum[0] += i32::from(u);
                        sum[1] += i32::from(v);
                        sum[2] += i32::from(t);
                        count += 1;
                    }
                }
            }
            // Centre always counts. Round the signed mean symmetrically and
            // remove any luma introduced by rounding. Avoid clipping at gamut edges.
            let lum = luma([r, g, b].map(i32::from));
            let mean = sum.map(|s| (s + s.signum() * (count / 2)) / count);
            let rgb = mean.map(|c| lum + c - luma(mean));
            if rgb.iter().all(|v| (0..=255).contains(v)) {
                *p = u32::from_le_bytes([rgb[0] as u8, rgb[1] as u8, rgb[2] as u8, a]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_grey_ramp_keeps_luma_and_average_colour() {
        // A grey step per block, encoded with nearest 565 endpoints.
        let mut blocks = Vec::new();
        for grey in 0u16..=255 {
            let r = (grey * 31 + 127) / 255;
            let g = (grey * 63 + 127) / 255;
            blocks.extend((r << 11 | g << 5 | r).to_le_bytes());
            blocks.extend([0; 6]);
        }
        let raw = decode(&blocks, 1024, 4, DXT1);
        let mut filtered = raw.clone();
        smooth_chroma(&mut filtered, 1024, 4, [false, true]);
        let rgb = |p: u32| [p & 255, p >> 8 & 255, p >> 16 & 255].map(|v| v as i32);
        let noise = |px: &[u32]| {
            px.iter()
                .map(|&p| {
                    let [r, g, b] = rgb(p);
                    (r - g).pow(2) + (b - g).pow(2)
                })
                .sum::<i32>()
        };
        assert!(noise(&filtered) * 5 < noise(&raw) * 4);
        let mut drift = [0; 3];
        for (&a, &b) in raw.iter().zip(&filtered) {
            assert_eq!(luma(rgb(a)), luma(rgb(b)));
            for k in 0..3 {
                drift[k] += rgb(b)[k] - rgb(a)[k];
            }
        }
        assert!(drift.iter().all(|d| d.abs() * 10 < raw.len() as i32));
    }

    #[test]
    fn smooth_preserves_colour_edges_detail_and_dxt1_holes() {
        // One blue texel wide against red, then blue with transparent holes.
        let stripes = [0, 0xf8, 0x1f, 0, 4, 4, 4, 4];
        let holes = [0x1f, 0, 0, 0xf8, 3, 12, 48, 192];
        let raw = decode(&[stripes, holes].concat(), 8, 4, DXT1);
        let mut filtered = raw.clone();
        smooth_chroma(&mut filtered, 8, 4, [true; 2]);
        assert_eq!(filtered, raw);
        let mut near_grey = [0, 0xff80_8088, 0, 0xff80_8080];
        smooth_chroma(&mut near_grey, 4, 1, [true; 2]);
        assert_eq!(near_grey.map(|p| p >> 24), [0, 255, 0, 255]);
        assert_ne!(near_grey[1], 0xff80_8088);
    }

    #[test]
    fn smooth_rejects_neighbours_beyond_chroma_limit() {
        // Adding 28 blue raises luma by 3. This leaves 25 blue chroma.
        let edge = [0xff80_8080, 0xff9c_8080];
        let mut px = edge;
        smooth_chroma(&mut px, 2, 1, [true; 2]);
        assert_eq!(px, edge);
        px[1] = 0xff9b_8080;
        smooth_chroma(&mut px, 2, 1, [true; 2]);
        assert_ne!(px[0], edge[0]);
    }

    #[test]
    fn smooth_leaves_saturated_colours_alone() {
        let raw = [0xff00_2068, 0xff08_2068, 0xffff_88aa, 0xfff7_88aa];
        let mut px = raw;
        smooth_chroma(&mut px, 4, 1, [true; 2]);
        assert_eq!(px, raw);
    }

    #[test]
    fn smooth_wraps_only_repeating_axes() {
        let row = [0xff80_8080, 0xff80_8080, 0xff80_8080, 0xff80_8080, 0xff80_808c];
        for (w, h, repeat) in [(5, 1, [true, false]), (1, 5, [false, true])] {
            let mut px = row;
            smooth_chroma(&mut px, w, h, repeat.map(|v| !v));
            assert_eq!(px[0], row[0]);
            px = row;
            smooth_chroma(&mut px, w, h, repeat);
            assert_ne!(px[0], row[0]);
        }
    }

    #[test]
    fn dxt1_alpha_requires_a_visible_transparent_selector() {
        let mut b = [0; 8];
        b[4] = 0xc0;
        assert!(!has_alpha(&b, 2, 1, DXT1)); // padding
        assert!(has_alpha(&b, 4, 4, DXT1));
        b[0] = 1;
        assert!(!has_alpha(&b, 4, 4, DXT1)); // four-colour block
        assert!(has_alpha(&[0; 16], 4, 4, DXT3));
        assert!(has_alpha(&[0; 16], 4, 4, DXT5));
    }

    #[test]
    fn sizes_are_whole_blocks() {
        assert_eq!(size(128, 128, DXT1), 128 * 128 / 2);
        assert_eq!(size(128, 64, DXT3), 128 * 64);
        assert_eq!(size(2, 1, DXT1), 8);
        assert_eq!(size(1, 1, DXT5), 16);
        assert_eq!(block_bytes(u32::from_le_bytes(*b"YUY2")), None);
    }

    #[test]
    fn dxt1_four_colours_and_three_with_a_hole() {
        // red over blue: 0xf800 > 0x001f, the four colours in the first row
        let four = [0x00, 0xf8, 0x1f, 0x00, 0b11_10_01_00, 0, 0, 0];
        let px = decode(&four, 4, 4, DXT1);
        assert_eq!(px[..4], [0xff00_00ff, 0xffff_0000, 0xff55_00aa, 0xffaa_0055]);
        assert_eq!(px[4], 0xff00_00ff);
        // the other way round: the middle, then transparent
        let three = [0x1f, 0x00, 0x00, 0xf8, 0b11_10_01_00, 0, 0, 0];
        let px = decode(&three, 4, 4, DXT1);
        assert_eq!(px[..4], [0xffff_0000, 0xff00_00ff, 0xff7f_007f, 0]);
    }

    #[test]
    fn alpha_of_dxt3_and_dxt5() {
        let white = [0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0];
        let mut b = [0x10, 0x32, 0, 0, 0, 0, 0, 0xf0].to_vec();
        b.extend(white);
        let px = decode(&b, 4, 4, DXT3);
        assert_eq!(px[..4], [0x00ff_ffff, 0x11ff_ffff, 0x22ff_ffff, 0x33ff_ffff]);
        assert_eq!(px[15] >> 24, 0xff);
        // 255 and 0, indices 0, 1, 2, 7 in the first row (3 bits each)
        let i: u64 = 1 << 3 | 2 << 6 | 7 << 9;
        let mut b = vec![255, 0];
        b.extend(&i.to_le_bytes()[..6]);
        b.extend(white);
        let px = decode(&b, 4, 4, DXT5);
        let a: Vec<u32> = px[..4].iter().map(|p| p >> 24).collect();
        assert_eq!(a, [255, 0, 218, 36]);
    }

    /// Smaller than a block, and a second column of blocks cut at the picture's edge.
    #[test]
    fn sizes_that_are_no_multiple_of_four() {
        let red = [0x00, 0xf8, 0, 0, 0, 0, 0, 0];
        let blue = [0x1f, 0x00, 0, 0, 0, 0, 0, 0];
        assert_eq!(decode(&red, 2, 1, DXT1), [0xff00_00ff; 2]);
        let px = decode(&[red, blue].concat(), 6, 2, DXT1);
        assert_eq!(px.len(), 12);
        assert_eq!((px[3], px[4], px[11]), (0xff00_00ff, 0xffff_0000, 0xffff_0000));
    }
}
