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

#[cfg(test)]
mod tests {
    use super::*;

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
