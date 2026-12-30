//! The HUD's icons (weapons, ammunition, gear, mods) in twice as many pixels. The game has each
//! of them twice: 24x24 for the HUD (`..._SM.PCX`) and 48x48 for the weapon choice and the
//! menus. In a window of more than 480 rows the small one is enlarged, so the renderer gets the
//! large one for it (`finer`), found by its pixels: the renderer knows no file names.

use std::sync::OnceLock;

/// Side of a small icon; the large one has twice as many.
const SIDE: usize = 24;
const FOLDER: &str = "INTERFACE/PHOTOS/";

struct Icon {
    small: Vec<u32>,
    large: Vec<u32>,
}

/// The pixels of a .PCX (8 bits with a palette, or 24 bits) as RGBA words, and its width.
fn pcx(d: &[u8]) -> Option<(Vec<u32>, usize)> {
    let word = |at: usize| Some(u16::from_le_bytes([*d.get(at)?, *d.get(at + 1)?]) as usize);
    let w = (word(8)? + 1).checked_sub(word(4)?)?;
    let h = (word(10)? + 1).checked_sub(word(6)?)?;
    let (bits, planes, line) = (*d.get(3)?, *d.get(65)? as usize, word(66)?);
    if d[0] != 10 || d[2] != 1 || bits != 8 || !matches!(planes, 1 | 3) || line < w {
        return None;
    }
    // runs: 0xc0 + length, value; other bytes stand for themselves
    let mut at = 128;
    let mut rows = Vec::with_capacity(h * line * planes);
    while rows.len() < h * line * planes {
        let b = *d.get(at)?;
        at += 1;
        if b >= 0xc0 {
            rows.extend(std::iter::repeat_n(*d.get(at)?, (b & 0x3f) as usize));
            at += 1;
        } else {
            rows.push(b);
        }
    }
    let palette = d.len().checked_sub(768).map(|p| &d[p..])?;
    let px = (0..w * h).map(|k| {
        let (row, x) = (k / w * line * planes, k % w);
        let [r, g, b] = if planes == 3 {
            [0, 1, 2].map(|p| rows[row + p * line + x])
        } else {
            let c = rows[row + x] as usize * 3;
            [palette[c], palette[c + 1], palette[c + 2]]
        };
        u32::from_le_bytes([r, g, b, 0xff])
    });
    Some((px.collect(), w))
}

/// Every icon that is there in both sizes, from the player's CDs.
fn load() -> Vec<Icon> {
    let mut icons = Vec::new();
    for (disc, path) in crate::REZ {
        let Ok((file, _)) = crate::on_disc(disc, path) else { continue };
        let Ok(mut rez) = win32::rez::Rez::open(file) else { continue };
        let small: Vec<_> = rez
            .files()
            .iter()
            .filter(|f| f.path.starts_with(FOLDER) && f.path.ends_with("_SM.PCX"))
            .cloned()
            .collect();
        for s in small {
            let Some(l) = rez.find(&s.path.replace("_SM.PCX", ".PCX")).cloned() else { continue };
            let mut read = |f, side: usize| {
                let (px, w) = pcx(&rez.read(f).ok()?)?;
                (w == side && px.len() == side * side).then_some(px)
            };
            if let (Some(small), Some(large)) = (read(&s, SIDE), read(&l, 2 * SIDE)) {
                icons.push(Icon { small, large });
            }
        }
    }
    icons
}

/// How far a texture's colour is from an icon's, if it can be that one: the game cuts the colours
/// to 16 bits and those to 15, which takes up to 17 of 255 away.
fn distance(icon: u32, texture: u32) -> Option<u32> {
    let (a, b) = (icon.to_le_bytes(), texture.to_le_bytes());
    let d = [0, 1, 2].map(|k| a[k].abs_diff(b[k]) as u32);
    d.iter().all(|&d| d <= 20).then(|| d.iter().sum())
}

fn finer_of(icons: &[Icon], px: &[u32], w: usize, h: usize) -> Option<Vec<u32>> {
    if w < SIDE || h < SIDE || w > 64 || h > 64 {
        return None;
    }
    let far = |i: &Icon| -> Option<u32> {
        (0..SIDE * SIDE).map(|k| distance(i.small[k], px[k / SIDE * w + k % SIDE])).sum()
    };
    let (_, icon) = icons.iter().filter_map(|i| Some((far(i)?, i))).min_by_key(|m| m.0)?;
    // the texture is larger than the icon: the rest as it was
    let out = (0..4 * w * h).map(|k| {
        let (x, y) = (k % (2 * w), k / (2 * w));
        let own = px[y / 2 * w + x / 2];
        if x < 2 * SIDE && y < 2 * SIDE {
            icon.large[y * 2 * SIDE + x] & 0xff_ffff | own & 0xff00_0000
        } else {
            own
        }
    });
    Some(out.collect())
}

/// A texture that holds a small icon at its top left, with the large one in it: twice as wide
/// and high.
pub fn finer(px: &[u32], w: u32, h: u32) -> Option<Vec<u32>> {
    static ICONS: OnceLock<Vec<Icon>> = OnceLock::new();
    finer_of(ICONS.get_or_init(load), px, w as usize, h as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcx_with_runs_and_palette() {
        let mut d = vec![0u8; 128];
        (d[0], d[1], d[2], d[3], d[65], d[66]) = (10, 5, 1, 8, 1, 4);
        // 3 x 2, lines of 4 bytes
        (d[8], d[10]) = (2, 1);
        d.extend([0xc3, 1, 0, 2, 0xc1, 0xff, 1, 0]);
        let mut palette = vec![0u8; 768];
        palette[3..6].copy_from_slice(&[1, 2, 3]);
        palette[6..9].copy_from_slice(&[4, 5, 6]);
        palette[765..].copy_from_slice(&[7, 8, 9]);
        d.extend(palette);
        let (a, b, c) = (0xff03_0201, 0xff06_0504, 0xff09_0807);
        assert_eq!(pcx(&d), Some((vec![a, a, a, b, c, a], 3)));
        assert_eq!(pcx(&d[..130]), None);
    }

    #[test]
    fn a_small_icon_gets_the_large_ones_pixels() {
        let shade = |k: usize| 0xff00_0000 | (k as u32 % 251) * 0x01_0101;
        let icons = [Icon {
            small: (0..SIDE * SIDE).map(shade).collect(),
            large: vec![0xff12_3456; 4 * SIDE * SIDE],
        }];
        let (w, h) = (32, 32);
        // (5 bits a colour)
        let mut px: Vec<u32> = (0..w * h)
            .map(|k| if k % w < SIDE && k / w < SIDE { shade(k / w * SIDE + k % w) & 0xfff8_f8f8 } else { 7 })
            .collect();
        let big = finer_of(&icons, &px, w, h).unwrap();
        assert_eq!(big.len(), 4 * w * h);
        assert_eq!((big[0], big[47], big[48], big[48 * 64]), (0xff12_3456, 0xff12_3456, 7, 7));
        // of two that could be it, the nearer one
        let near = Icon { small: icons[0].small.iter().map(|c| c ^ 0x10).collect(), large: vec![1; 4 * SIDE * SIDE] };
        let two = [near, Icon { small: icons[0].small.clone(), large: icons[0].large.clone() }];
        assert_eq!(finer_of(&two, &px, w, h).unwrap()[0], 0xff12_3456);
        px[40] ^= 0x80;
        assert!(finer_of(&icons, &px, w, h).is_none(), "another picture");
        assert!(finer_of(&icons, &px[..256], 16, 16).is_none());
    }
}
