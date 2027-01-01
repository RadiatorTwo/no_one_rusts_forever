//! d3d.ren's hottest functions in Rust (recomp_kit GUIDE 8a, point 4): the same operations in
//! the same order as the game's own, on floats.
//!
//! The renderer runs under the x87 control word for 24 bits to nearest, where every result of
//! the FPU is rounded to a float's 24 bits: that is `f32` arithmetic. (Only the FPU's wider
//! exponent is not: a result below a float's smallest normal number or above its largest. A
//! model's places, lights and colours are nowhere near.) Under another control word the
//! game's own function runs.
//!
//! `--check-hooks` runs both and compares what they write (the log counts what differs).

use recomp::rt::{Cpu, EAX, ECX, EDX, ESP, Hook, Memory, call_original};
use recomp::ver::Us;
use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use win32::platform::{arg, guest_call, mem};

pub fn hooks() -> Vec<(Us, Hook)> {
    let mut all: Vec<(Us, Hook)> = vec![
        (TRANSFORM_VERTICES, transform_vertices),
        (DRAW_TRIANGLES, draw_triangles),
        (DRAW_TRIANGLES_BEHIND, draw_triangles_behind),
    ];
    if check() {
        all.push((DRAW_BUFFER, draw_buffer));
    }
    all
}

/// Is the FPU set to 24 bits to nearest (precision control 00, rounding control 00)?
fn floats_only(c: &Cpu) -> bool {
    c.fcw & 0xf00 == 0
}

fn check() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| recomp::config::env_on("CHECK_HOOKS"))
}

/// A float in guest memory.
fn f(a: u32) -> f32 {
    f32::from_bits(mem().rd32(a))
}

fn set_f(a: u32, v: f32) {
    mem().wr32(a, v.to_bits());
}

/// `N` floats in guest memory, read as one.
fn floats<const N: usize>(a: u32) -> [f32; N] {
    let b = mem().slice(a, 4 * N);
    std::array::from_fn(|k| f32::from_le_bytes([b[4 * k], b[4 * k + 1], b[4 * k + 2], b[4 * k + 3]]))
}

/// Four floats into guest memory, written as one.
fn set_four(a: u32, v: [f32; 4]) {
    let b: [[u8; 4]; 4] = v.map(f32::to_le_bytes);
    mem().slice(a, 16).copy_from_slice(b.as_flattened());
}

/// Three floats in guest memory: a place or a normal.
fn three(a: u32) -> [f32; 3] {
    floats(a)
}

/// `--check-hooks`: the game's own function runs after all, because the hook does not know
/// this case. The first few are logged: a hook that never runs brings nothing.
fn not_ours(what: &str, why: std::fmt::Arguments) {
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    if check() && LOGGED.fetch_add(1, Relaxed) < 10 {
        eprintln!("check: {what} left to the game: {why}");
    }
}

/// fistp to a dword under rounding to nearest, its low byte: beyond an int's range (and for
/// a NaN) the FPU stores 0x80000000.
fn fist_byte(v: f32) -> u8 {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_mm_cvtss_si32, _mm_set_ss};
        // SAFETY: SSE belongs to x86-64. It rounds to even as the FPU does (nobody changes
        // that for our code), and what is no int becomes 0x80000000, whose low byte is 0
        unsafe { _mm_cvtss_si32(_mm_set_ss(v)) as u8 }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let r = v.round_ties_even();
        if (-2_147_483_648.0..2_147_483_648.0).contains(&r) { r as i32 as u8 } else { 0 }
    }
}

/// d3d.ren 0x10008fd4: a model piece's vertices from the model's space to the screen, each
/// with its colour from the lights. thiscall, the drawing's state in ecx; five arguments: the
/// piece (+4 its vertices, +8 how many), the piece of the next level of detail (only when
/// `MORPH` is set: each vertex names its counterpart there, and lies between the two by
/// `MORPH_PART`), where the vertices go, a function called for each (texture coordinates),
/// the bones' matrices.
const TRANSFORM_VERTICES: Us = Us(0x5010_8fd4);
/// The functions called for each vertex that are done here (else the game's own runs):
/// texture coordinates from the normal (an environment map), nothing at all, and the same
/// brightness of a light's direction in both coordinates.
const UV_FROM_NORMAL: Us = Us(0x5010_3ae0);
const UV_NONE: Us = Us(0x5010_3ad0);
const UV_FROM_LIGHT: Us = Us(0x5010_3b50);

/// In the state: whether the vertices lie between two levels of detail
const MORPH: u32 = 0x450;
const MORPH_PART: u32 = 0x454;
/// how many lights, and the first one (0x2c bytes each, counted from the state's start: the
/// fields below are a light's)
const LIGHTS: u32 = 0x2fc;
const LIGHT_SIZE: u32 = 0x2c;
/// a light's place, its direction to the model, its reach squared, one over it, its colour
const LIGHT_PLACE: u32 = 0x3c;
const LIGHT_WAY: u32 = 0x48;
const LIGHT_REACH: u32 = 0x54;
const LIGHT_FALL: u32 = 0x58;
const LIGHT_COLOUR: u32 = 0x5c;
/// the environment map's two axes, scale and offset
const ENV_U: u32 = 0x3d0;
const ENV_V: u32 = 0x3e0;
const ENV_OFFSET: u32 = 0x45c;
const ENV_SCALE: u32 = 0x464;
/// `UV_FROM_LIGHT`'s scale
const LIGHT_UV_SCALE: u32 = 0x470;
/// what the colour is scaled by and what is added, the lit colour, the sun's direction and
/// strength, the colour in shadow, the colour's alpha
const COLOUR_ADD: u32 = 0x650;
const COLOUR_SCALE: u32 = 0x65c;
const LIT: u32 = 0x668;
const SUN_WAY: u32 = 0x674;
const SUN_STRENGTH: u32 = 0x680;
const SHADOW: u32 = 0x684;
const ALPHA: u32 = 0x6a8;

/// A vertex of a piece (0x20 bytes): its weights (0x14 bytes each: a place of four floats
/// and the bone), how many, its place and its normal. A vertex on the screen (0x20 bytes):
/// x, y, z, one over w, the colour, two texture coordinates.
const VERTEX: u32 = 0x20;
const WEIGHT: u32 = 0x14;

fn transform_vertices(c: &mut Cpu) {
    let m = mem();
    let state = c.r[ECX];
    let callback = arg(c, 3);
    let known = [UV_FROM_NORMAL, UV_NONE, UV_FROM_LIGHT].iter().any(|u| u.at() == callback);
    if !floats_only(c) || !known {
        not_ours(
            "transform_vertices",
            format_args!("control word {:#x}, function {callback:#x}", c.fcw),
        );
        return call_original(c, TRANSFORM_VERTICES.at());
    }
    let (piece, out) = (arg(c, 0), arg(c, 2));
    transform(c);
    if check() {
        let n = (m.rd32(piece + 8) * VERTEX) as usize;
        let ours = m.slice(out, n).to_vec();
        let esp = c.r[ESP];
        call_original(c, TRANSFORM_VERTICES.at());
        debug_assert_eq!(c.r[ESP], esp + 4 + 0x14);
        compared("transform_vertices", &ours, m.slice(out, n), state);
        return;
    }
    c.r[EAX] = 0;
    c.r[ESP] += 4 + 0x14;
}

/// `--check-hooks`: count a comparison, and log what differs (the first ones, then a count
/// every so often).
fn compared(what: &str, ours: &[u8], theirs: &[u8], at: u32) {
    static DONE: AtomicU32 = AtomicU32::new(0);
    static DIFFERENT: AtomicU32 = AtomicU32::new(0);
    let done = DONE.fetch_add(1, Relaxed) + 1;
    if ours != theirs {
        let n = DIFFERENT.fetch_add(1, Relaxed) + 1;
        if n <= 20 {
            let k = ours.iter().zip(theirs).position(|(a, b)| a != b).unwrap_or(0);
            let (a, b) = (&ours[k & !3..], &theirs[k & !3..]);
            eprintln!(
                "check: {what} differs at byte {k:#x} of {:#x} and {:#x} (state {at:#x}): ours \
                 {:02x?}, the game's {:02x?}",
                ours.len(),
                theirs.len(),
                &a[..a.len().min(4)],
                &b[..b.len().min(4)]
            );
        }
    }
    if done % 20000 == 0 {
        eprintln!("check: {done} compared, {} different", DIFFERENT.load(Relaxed));
    }
}

fn transform(c: &Cpu) {
    let m = mem();
    let state = c.r[ECX];
    let (piece, out, callback, bones) = (arg(c, 0), arg(c, 2), arg(c, 3), arg(c, 4));
    // a vertex's place: the sum of its weights' places, each through its bone's matrix
    let weighted = |vertex: u32| {
        let mut o = [0f32; 4];
        let mut w = m.rd32(vertex);
        for _ in 0..m.rd16(vertex + 4) {
            let b: [f32; 16] = floats(bones.wrapping_add(m.rd32(w + 0x10).wrapping_mul(0x40)));
            let weight: [f32; 4] = floats(w);
            // the matrix's columns, each times its part of the place
            let [x, y, z, one]: [[f32; 4]; 4] = std::array::from_fn(|c| {
                std::array::from_fn(|row| b[4 * row + c] * weight[c])
            });
            // added up row by row in the game's order, which is another one for each
            let second = [one[0], x[1], one[2], one[3]];
            let third = [y[0], one[1], x[2], x[3]];
            let last = [x[0], y[1], y[2], y[3]];
            o = std::array::from_fn(|k| o[k] + (((z[k] + second[k]) + third[k]) + last[k]));
            w += WEIGHT;
        }
        o
    };
    let next_detail = (m.rd32(state + MORPH) != 0)
        .then(|| (m.rd32(arg(c, 1) + 4), f(state + MORPH_PART)));
    let (mut src, mut out) = (m.rd32(piece + 4), out);
    for _ in 0..m.rd32(piece + 8) {
        let mut o = weighted(src);
        if let Some((vertices, part)) = next_detail {
            let there = weighted(vertices.wrapping_add(u32::from(m.rd16(src + 6)) * VERTEX));
            o = std::array::from_fn(|k| (there[k] - o[k]) * part + o[k]);
        }
        let r = 1.0 / o[3];
        set_four(out, [o[0] * r, o[1] * r, o[2] * r, r]);

        // the colour: between shadow and light by the sun's direction, then the lights
        let (p, n) = (three(src + 8), three(src + 0x14));
        let sun = |k: u32| f(state + SUN_WAY + 4 * k);
        let d = ((n[2] * sun(2) + n[1] * sun(1)) + n[0] * sun(0)) * f(state + SUN_STRENGTH);
        let shadow = |k: u32| f(state + SHADOW + 4 * k);
        let lit = |k: u32| f(state + LIT + 4 * k);
        // (a NaN counts as lit, as the FPU's comparison has it)
        let mut col = if 0.0 >= d {
            [shadow(0), shadow(1), shadow(2)]
        } else {
            [
                (lit(0) - shadow(0)) * d + shadow(0),
                (lit(1) - shadow(1)) * d + shadow(1),
                d * (lit(2) - shadow(2)) + shadow(2),
            ]
        };
        for k in 0..m.rd32(state + LIGHTS) {
            let l = state + k * LIGHT_SIZE;
            let way = |k: u32| f(l + LIGHT_WAY + 4 * k);
            let facing = (way(2) * n[2] + way(1) * n[1]) + way(0) * n[0];
            if 0.0 >= facing {
                continue;
            }
            let from = |k: usize| p[k] - f(l + LIGHT_PLACE + 4 * k as u32);
            let (dz, dy, dx) = (from(2), from(1), from(0));
            let far = (dz * dz + dy * dy) + dx * dx;
            if f(l + LIGHT_REACH) > far {
                let part = (1.0 - f(l + LIGHT_FALL) * far) * facing;
                col[0] = f(l + LIGHT_COLOUR) * part + col[0];
                col[1] = f(l + LIGHT_COLOUR + 4) * part + col[1];
                col[2] = part * f(l + LIGHT_COLOUR + 8) + col[2];
            }
        }
        let scaled = |k: usize| {
            col[k] * f(state + COLOUR_SCALE + 4 * k as u32) + f(state + COLOUR_ADD + 4 * k as u32)
        };
        let (blue, red, green) = (scaled(2), scaled(0), scaled(1));
        // (the first is cut off when it is a NaN too, the others are not)
        let red = if 255.0 >= red { red } else { 255.0 };
        let green = if green > 255.0 { 255.0 } else { green };
        let blue = if blue > 255.0 { 255.0 } else { blue };
        m.wr8(out + 0x12, fist_byte(red));
        m.wr8(out + 0x11, fist_byte(green));
        m.wr8(out + 0x10, fist_byte(blue));
        m.wr8(out + 0x13, m.rd8(state + ALPHA));

        if callback == UV_FROM_NORMAL.at() {
            let (u, v) = (|k: u32| f(state + ENV_U + 4 * k), |k: u32| f(state + ENV_V + 4 * k));
            let s = ((n[2] * u(2) + u(1) * n[1]) + n[0] * u(0)) * f(state + ENV_SCALE)
                + f(state + ENV_OFFSET);
            let t = ((v(1) * n[1] + n[2] * v(2)) + v(0) * n[0]) * f(state + ENV_SCALE + 4)
                + f(state + ENV_OFFSET + 4);
            set_f(out + 0x18, s);
            set_f(out + 0x1c, t);
        } else if callback == UV_FROM_LIGHT.at() {
            let bright = (n[2] * sun(2) + n[1] * sun(1)) + n[0] * sun(0);
            let s = if 0.0 >= bright { 0.0 } else { bright * f(state + LIGHT_UV_SCALE) };
            set_f(out + 0x18, s);
            set_f(out + 0x1c, s);
        }
        src += VERTEX;
        out += VERTEX;
    }
}

/// d3d.ren 0x10007620 and 0x10006840: a model piece's triangles into the vertex buffer and to
/// Direct3D. thiscall, the drawing's state in ecx; two arguments: the piece (+0x14 its
/// triangles, +0x18 how many) and its vertices as `transform_vertices` left them (in the
/// camera's space). A triangle outside the view is left out, one across its edge is cut (the
/// game's own function does that), one seen from behind is left out; the others' corners go
/// through the projection.
///
/// The second one is for models drawn behind the rest (the model's flag 0x40): depth and one
/// over w as if 7 units farther away, x and y where they are.
const DRAW_TRIANGLES: Us = Us(0x5010_7620);
const DRAW_TRIANGLES_BEHIND: Us = Us(0x5010_6840);
const BEHIND: f32 = 7.0;

/// The vertex buffer's `draw` (thiscall; the device, the kind of primitive, how many
/// vertices): unlocks it and draws what was written since the lock.
const DRAW_BUFFER: Us = Us(0x5017_dc60);
/// The vertex buffer goes on to the next of its Direct3D buffers.
const NEXT_BUFFER: Us = Us(0x5017_de00);
/// The vertex buffer's functions by their place in its table: draw, lock (where the next
/// vertex goes) and a vertex's size
const VB_DRAW: u32 = 4;
const VB_LOCK: u32 = 0x14;
const VB_SIZE: u32 = 0x18;
/// In the vertex buffer: how many vertices are written and how many it holds
const VB_USED: u32 = 0x1c;
const VB_HOLDS: u32 = 0x20;
/// where the locked part begins, and whether it is locked
const VB_LOCKED: u32 = 0x34;
const VB_AT: u32 = 0x38;

/// In the state: the function called for each corner (texture coordinates), a drawn
/// vertex's size, the function that copies one, the one that cuts a polygon at the view's
/// edges, the vertex buffer, and what goes into each vertex after its colour (the fog)
const CORNER_FUNCTION: u32 = 0x434;
const DRAWN_SIZE: u32 = 0x438;
const COPY_FUNCTION: u32 = 0x43c;
const CUT_FUNCTION: u32 = 0x440;
const BUFFER: u32 = 0x448;
const FOG: u32 = 0x480;
/// The two functions that copy a drawn vertex, of 0x20 and of 0x28 bytes
const COPY_20: Us = Us(0x5010_3bb0);
const COPY_28: Us = Us(0x5010_3bf0);

/// Which of the view's edges are looked at (bits: 1 near, 2 far, 4 and 0x10 left and right,
/// 8 and 0x20 top and bottom)
const EDGES: Us = Us(0x5018_b874);
const NEAR: Us = Us(0x5018_b908);
const FAR: Us = Us(0x5018_b910);
/// The projection: 16 floats, row by row
const PROJECTION: Us = Us(0x5018_ba1c);
/// Not 0: triangles are seen from the other side (a mirrored view)
const MIRRORED: Us = Us(0x5018_bd4c);
/// The triangles drawn, counted for the game's own display
const TRIANGLES_DRAWN: Us = Us(0x5018_be50);
const DEVICE: Us = Us(0x5018_d988);
/// What is added to a triangle's texture coordinates, and what the second pair is scaled by
const UV_ADD: Us = Us(0x5018_ac90);
const UV_SCALE: Us = Us(0x5018_ac74);

/// What a corner's function does with the texture coordinates. `d` is the drawn vertex, `v`
/// the one from `transform_vertices`, `t` the triangle's pair for this corner.
#[derive(Clone, Copy)]
enum Corner {
    /// d3d.ren 0x10003a10: the triangle's, moved
    Own,
    /// 0x10003a40: and a second pair, the first scaled
    OwnAndScaled,
    /// 0x10003a80: the vertex's (`UV_FROM_NORMAL` and `UV_FROM_LIGHT` put them there)
    Kept,
    /// 0x10003aa0: the triangle's, and the vertex's as the second pair
    OwnAndKept,
}

impl Corner {
    fn of(function: u32) -> Option<Corner> {
        const ALL: [(Us, Corner); 4] = [
            (Us(0x5010_3a10), Corner::Own),
            (Us(0x5010_3a40), Corner::OwnAndScaled),
            (Us(0x5010_3a80), Corner::Kept),
            (Us(0x5010_3aa0), Corner::OwnAndKept),
        ];
        ALL.iter().find(|(at, _)| at.at() == function).map(|&(_, c)| c)
    }

    fn write(self, m: &Memory, d: u32, v: u32, t: u32) {
        let own = || {
            let (s, t) = (f(t) + f(UV_ADD.at()), f(t + 4) + f(UV_ADD.at() + 4));
            set_f(d + 0x18, s);
            set_f(d + 0x1c, t);
            (s, t)
        };
        match self {
            Corner::Own => {
                own();
            }
            Corner::OwnAndScaled => {
                let (s, t) = own();
                set_f(d + 0x20, s * f(UV_SCALE.at()));
                set_f(d + 0x24, t * f(UV_SCALE.at()));
            }
            Corner::Kept => {
                m.wr32(d + 0x18, m.rd32(v + 0x18));
                m.wr32(d + 0x1c, m.rd32(v + 0x1c));
            }
            Corner::OwnAndKept => {
                own();
                m.wr32(d + 0x20, m.rd32(v + 0x18));
                m.wr32(d + 0x24, m.rd32(v + 0x1c));
            }
        }
    }
}

/// Where a triangle lies in the view.
#[derive(Debug, PartialEq)]
enum Seen {
    Whole,
    Not,
    /// across an edge: to be cut at these edges (the one found and those not yet looked at)
    Cut(u32),
}

/// A triangle (its corners in the camera's space) against the view's edges. The comparisons
/// are the game's, also in what they say about a NaN.
fn seen(edges: u32, near: f32, far: f32, v: &[[f32; 3]; 3]) -> Seen {
    let [a, b, c] = v;
    let tests: [(u32, u32, [bool; 3]); 6] = [
        (1, 0x3f, [a[2] >= near, b[2] >= near, c[2] >= near]),
        (4, 0x3e, [!(-a[2] >= a[0]), !(-b[2] >= b[0]), !(-c[2] >= c[0])]),
        (8, 0x3a, [!(a[1] >= a[2]), !(b[1] >= b[2]), c[2] > c[1]]),
        (0x10, 0x32, [!(a[0] >= a[2]), !(b[0] >= b[2]), c[2] > c[0]]),
        (0x20, 0x22, [!(-a[2] >= a[1]), !(-b[2] >= b[1]), !(-c[2] >= c[1])]),
        (2, 2, [!(a[2] > far), !(b[2] > far), !(c[2] > far)]),
    ];
    for (edge, left, inside) in tests {
        if edges & edge != 0 {
            match inside.iter().filter(|&&i| i).count() {
                0 => return Seen::Not,
                3 => {}
                _ => return Seen::Cut(edges & left),
            }
        }
    }
    Seen::Whole
}

/// Is the triangle seen from its front? Its corners on the screen (x and y over z), the
/// area they enclose by its sign.
fn from_front(v: &[[f32; 3]; 3], mirrored: bool) -> bool {
    let [a, b, c] = v;
    let (ra, rb, rc) = (1.0 / a[2], 1.0 / b[2], 1.0 / c[2]);
    let (ax, ay) = (a[0] * ra, ra * a[1]);
    let area = (c[0] * rc - ax) * (b[1] * rb - ay) - (rc * c[1] - ay) * (rb * b[0] - ax);
    (if mirrored { -area } else { area }) > 0.0
}

/// A place through the projection: x, y and z over w, and one over w. The sums in the
/// game's order.
fn project(p: &[f32; 16], [x, y, z]: [f32; 3]) -> [f32; 4] {
    let rw = 1.0 / (((z * p[14] + y * p[13]) + x * p[12]) + p[15]);
    let sx = ((z * p[2] + y * p[1]) + x * p[0]) + p[3];
    let sy = ((p[5] * y + p[6] * z) + x * p[4]) + p[7];
    let sz = ((p[10] * z + x * p[8]) + y * p[9]) + p[11];
    [sx * rw, sy * rw, sz * rw, rw]
}

/// The same for a model drawn behind the rest: depth and one over w as if `BEHIND` farther
/// away. The game adds up in another order for the corners of a cut triangle (`cut`).
fn project_behind(p: &[f32; 16], [x, y, z]: [f32; 3], cut: bool) -> [f32; 4] {
    let back = z + BEHIND;
    let (wy, wx, wz) = (y * p[13], x * p[12], p[14] * back);
    let w = if cut { ((wz + wy) + wx) + p[15] } else { (wz + (wy + wx)) + p[15] };
    let rw = 1.0 / w;
    let (zx, zy, zz) = (x * p[8], y * p[9], back * p[10]);
    let sz = if cut { ((zx + zz) + zy) + p[11] } else { ((zx + zy) + zz) + p[11] };
    let xs = p[2] * z + p[1] * y;
    let sx = if cut { p[0] * x + (xs + p[3]) } else { (xs + p[0] * x) + p[3] };
    let sy = ((p[5] * y + p[6] * z) + x * p[4]) + p[7];
    let rw_here = 1.0 / (((wy + z * p[14]) + wx) + p[15]);
    [sx * rw_here, sy * rw_here, sz * rw, rw]
}

fn draw_triangles(c: &mut Cpu) {
    draw_triangles_of(c, DRAW_TRIANGLES, false);
}

fn draw_triangles_behind(c: &mut Cpu) {
    draw_triangles_of(c, DRAW_TRIANGLES_BEHIND, true);
}

fn draw_triangles_of(c: &mut Cpu, own: Us, behind: bool) {
    let m = mem();
    let state = c.r[ECX];
    let corner = Corner::of(m.rd32(state + CORNER_FUNCTION));
    let (size, copy) = (m.rd32(state + DRAWN_SIZE), m.rd32(state + COPY_FUNCTION));
    let sized = (size == 0x20 && copy == COPY_20.at()) || (size == 0x28 && copy == COPY_28.at());
    let Some(corner) = corner.filter(|_| sized && floats_only(c)) else {
        not_ours(
            "draw_triangles",
            format_args!(
                "control word {:#x}, corner function {:#x}, size {size:#x}, copy {copy:#x}",
                c.fcw,
                m.rd32(state + CORNER_FUNCTION)
            ),
        );
        return call_original(c, own.at());
    };
    if check() {
        DRAWN.set(Some(Vec::new()));
        triangles(c, behind, corner);
        let ours = DRAWN.take().unwrap_or_default();
        c.r[ECX] = state;
        DRAWN.set(Some(Vec::new()));
        call_original(c, own.at());
        let theirs = DRAWN.take().unwrap_or_default();
        let what = if behind { "draw_triangles_behind" } else { "draw_triangles" };
        if only_leftovers(&ours, &theirs, size as usize, m.rd32(state + FOG)) {
            let n = LEFTOVERS.fetch_add(1, Relaxed) + 1;
            if n % 2000 == 1 {
                eprintln!("check: {what}: {n} times only the leftover bytes of cut corners differ");
            }
            compared(what, &ours, &ours, state);
        } else {
            compared(what, &ours, &theirs, state);
        }
        return;
    }
    triangles(c, behind, corner);
    c.r[EAX] = 1;
    c.r[ESP] += 4 + 8;
}

static LEFTOVERS: AtomicU32 = AtomicU32::new(0);

/// `--check-hooks`: do the drawn vertices differ, and only in the three bytes that the game
/// leaves as they were for the new corners of a cut triangle, where ours have the fog's?
fn only_leftovers(ours: &[u8], theirs: &[u8], size: usize, fog: u32) -> bool {
    let differing = || ours.iter().zip(theirs).enumerate().filter(|(_, (a, b))| a != b);
    ours.len() == theirs.len()
        && ours != theirs
        && differing().all(|(i, (&a, _))| {
            let at = i % size;
            (0x14..0x17).contains(&at) && a == fog.to_le_bytes()[at - 0x14]
        })
}

thread_local! {
    /// `--check-hooks`: the vertices given to Direct3D while a function runs, ours and then
    /// the game's own (how they are split into draws depends on the room in the buffer).
    static DRAWN: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

/// `--check-hooks` only: keeps what is drawn (`DRAWN`).
fn draw_buffer(c: &mut Cpu) {
    let m = mem();
    let (buffer, n) = (c.r[ECX], arg(c, 2));
    if DRAWN.with_borrow(|d| d.is_some()) && m.rd32(buffer + VB_LOCKED) != 0 {
        let size = guest_call(c, m.rd32(m.rd32(buffer) + VB_SIZE), &[]);
        c.r[ECX] = buffer;
        let bytes = m.slice(m.rd32(buffer + VB_AT), (n * size) as usize);
        DRAWN.with_borrow_mut(|d| d.as_mut().expect("checked").extend_from_slice(bytes));
    }
    call_original(c, DRAW_BUFFER.at());
}

/// The vertex buffer of a drawing's state, as `triangles` uses it.
struct Buffer {
    at: u32,
    /// where the next vertex goes
    next: u32,
    /// beyond this the buffer is drawn and begun anew
    last: u32,
}

impl Buffer {
    fn call(&self, c: &mut Cpu, function: u32, args: &[u32]) -> u32 {
        let m = mem();
        c.r[ECX] = self.at;
        guest_call(c, m.rd32(m.rd32(self.at) + function), args)
    }

    /// Lock it: where the vertices go, and how far.
    fn lock(&mut self, c: &mut Cpu) {
        let m = mem();
        self.next = self.call(c, VB_LOCK, &[]);
        let at = self.call(c, VB_LOCK, &[]);
        let room = m.rd32(self.at + VB_HOLDS).wrapping_sub(m.rd32(self.at + VB_USED)).wrapping_sub(1);
        self.last = room.wrapping_mul(self.call(c, VB_SIZE, &[])).wrapping_add(at);
    }

    /// Draw `vertices` of it and count the triangles.
    fn draw(&self, c: &mut Cpu, vertices: u32) {
        let m = mem();
        let device = m.rd32(DEVICE.at());
        m.wr32(TRIANGLES_DRAWN.at(), m.rd32(TRIANGLES_DRAWN.at()).wrapping_add(vertices / 3));
        self.call(c, VB_DRAW, &[device, 4, vertices]);
    }

    /// Draw what was written since the lock.
    fn draw_written(&self, c: &mut Cpu) {
        let at = self.call(c, VB_LOCK, &[]);
        let size = self.call(c, VB_SIZE, &[]);
        self.draw(c, self.next.wrapping_sub(at) / size.max(1));
    }
}

fn triangles(c: &mut Cpu, behind: bool, corner: Corner) {
    let m = mem();
    let state = c.r[ECX];
    let (piece, vertices) = (arg(c, 0), arg(c, 1));
    // the game's own frame: its room for a triangle to be cut, and the stack below it for
    // what is called
    let (esp, frame) = (c.r[ESP], c.r[ESP] - 4);
    c.r[ESP] = frame - 0x588;
    let (polygon_at, count_at, room) = (frame - 0x48, frame - 0x54c, frame - 0x548);

    let size = m.rd32(state + DRAWN_SIZE);
    let fog = m.rd32(state + FOG);
    let (edges, near, far) = (m.rd32(EDGES.at()), f(NEAR.at()), f(FAR.at()));
    let mirrored = m.rd32(MIRRORED.at()) != 0;
    let p: [f32; 16] = std::array::from_fn(|k| f(PROJECTION.at() + 4 * k as u32));
    let projected = |place: [f32; 3], cut: bool| {
        if behind { project_behind(&p, place, cut) } else { project(&p, place) }
    };

    let mut buffer = Buffer { at: m.rd32(state + BUFFER), next: 0, last: 0 };
    buffer.lock(c);
    let count = m.rd32(piece + 0x18);
    let mut triangle = m.rd32(piece + 0x14);
    for left in (1..=count).rev() {
        let v: [u32; 3] = std::array::from_fn(|k| {
            vertices.wrapping_add(u32::from(m.rd16(triangle + 2 * k as u32)) * VERTEX)
        });
        let places = v.map(three);
        let uv = |k: usize| triangle + 8 + 8 * k as u32;
        match seen(edges, near, far, &places) {
            Seen::Not => {}
            Seen::Whole => {
                if from_front(&places, mirrored) {
                    for k in 0..3 {
                        let d = buffer.next;
                        set_four(d, projected(places[k], false));
                        m.wr32(d + 0x10, m.rd32(v[k] + 0x10));
                        m.wr32(d + 0x14, fog);
                        corner.write(m, d, v[k], uv(k));
                        buffer.next += size;
                    }
                    if buffer.next > buffer.last && left as i32 > 1 {
                        let all =
                            m.rd32(buffer.at + VB_HOLDS).wrapping_sub(m.rd32(buffer.at + VB_USED));
                        buffer.draw(c, all);
                        buffer.lock(c);
                    }
                }
            }
            Seen::Cut(at_edges) => {
                m.wr32(count_at, 3);
                m.wr32(polygon_at, room);
                for k in 0..3 {
                    let d = room + k as u32 * size;
                    (0..3).for_each(|i| m.wr32(d + 4 * i, m.rd32(v[k] + 4 * i)));
                    m.wr32(d + 0x10, m.rd32(v[k] + 0x10));
                    m.wr32(d + 0x14, fog);
                    corner.write(m, d, v[k], uv(k));
                }
                c.r[ECX] = at_edges;
                c.r[EDX] = polygon_at;
                let whole = guest_call(c, m.rd32(state + CUT_FUNCTION), &[count_at]) != 0;
                let polygon = m.rd32(polygon_at);
                let corners = || [0, 1, 2].map(|k| three(polygon.wrapping_add(k * size)));
                if whole && from_front(&corners(), mirrored) {
                    let n = m.rd32(count_at);
                    let end = polygon.wrapping_add(size.wrapping_mul(n));
                    let mut d = polygon;
                    while d < end {
                        set_four(d, projected(three(d), true));
                        // the game's function leaves these three bytes of a new corner as
                        // they were in memory: the specular colour, of whatever was there
                        (0..3).for_each(|i| m.wr8(d + 0x14 + i, (fog >> (8 * i)) as u8));
                        d += size;
                    }
                    // room for its triangles? Else what is there is drawn first
                    let needed = n.wrapping_mul(3).wrapping_sub(6).wrapping_mul(size);
                    if needed.wrapping_add(buffer.next) > buffer.last {
                        buffer.draw_written(c);
                        c.r[ECX] = buffer.at;
                        guest_call(c, NEXT_BUFFER.at(), &[]);
                        buffer.lock(c);
                    }
                    m.wr32(count_at, n.wrapping_sub(1));
                    // a fan around its first corner
                    let mut k = 1;
                    while (k as i32) < n.wrapping_sub(1) as i32 {
                        for from in [polygon, polygon + size * k, polygon + size * (k + 1)] {
                            (0..size).step_by(4).for_each(|i| m.wr32(buffer.next + i, m.rd32(from + i)));
                            buffer.next += size;
                        }
                        k += 1;
                    }
                }
            }
        }
        triangle += 0x20;
    }
    buffer.draw_written(c);
    c.r[ESP] = esp;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fistp_rounds_to_even_and_stores_zero_bytes_beyond_an_int() {
        assert_eq!(fist_byte(0.5), 0);
        assert_eq!(fist_byte(1.5), 2);
        assert_eq!(fist_byte(254.5), 254);
        assert_eq!(fist_byte(255.0), 255);
        assert_eq!(fist_byte(-1.0), 0xff);
        assert_eq!(fist_byte(256.0), 0);
        assert_eq!(fist_byte(3e9), 0);
        assert_eq!(fist_byte(f32::NAN), 0);
    }

    #[test]
    fn a_triangle_against_the_views_edges() {
        let inside = [[0.0, 0.0, 10.0], [1.0, 0.0, 10.0], [0.0, 1.0, 10.0]];
        assert_eq!(seen(0x3f, 1.0, 100.0, &inside), Seen::Whole);
        let behind_camera = inside.map(|[x, y, _]| [x, y, 0.5]);
        assert_eq!(seen(0x3f, 1.0, 100.0, &behind_camera), Seen::Not);
        let mut across_near = inside;
        across_near[1][2] = 0.5;
        assert_eq!(seen(0x3f, 1.0, 100.0, &across_near), Seen::Cut(0x3f));
        // the near edge not looked at: the left one finds it, and only the later ones are left
        let mut across_left = inside;
        across_left[0][0] = -20.0;
        assert_eq!(seen(0x3e, 1.0, 100.0, &across_left), Seen::Cut(0x3e));
        let too_far = inside.map(|[x, y, _]| [x, y, 200.0]);
        assert_eq!(seen(0x3f, 1.0, 100.0, &too_far), Seen::Not);
        assert_eq!(seen(0, 1.0, 100.0, &too_far), Seen::Whole);
        let mut across_far = inside;
        across_far[2][2] = 200.0;
        assert_eq!(seen(0x3f, 1.0, 100.0, &across_far), Seen::Cut(2));
    }

    #[test]
    fn leftover_bytes_of_cut_corners_are_told_apart() {
        let fog = 0xe000_0000;
        let ours = [0u8; 0x40];
        let mut theirs = ours;
        assert!(!only_leftovers(&ours, &theirs, 0x20, fog));
        theirs[0x35] = 7;
        assert!(only_leftovers(&ours, &theirs, 0x20, fog));
        assert!(!only_leftovers(&theirs, &ours, 0x20, fog));
        theirs[0x37] = 7;
        assert!(!only_leftovers(&ours, &theirs, 0x20, fog));
        assert!(!only_leftovers(&ours, &ours[..0x20], 0x20, fog));
    }

    #[test]
    fn a_triangle_from_behind_is_not_drawn() {
        let t = [[0.0, 0.0, 10.0], [0.0, 1.0, 10.0], [1.0, 0.0, 10.0]];
        let turned = [t[0], t[2], t[1]];
        assert_ne!(from_front(&t, false), from_front(&turned, false));
        assert_eq!(from_front(&t, true), from_front(&turned, false));
        // on edge: neither way
        let flat = [t[0], t[1], t[1]];
        assert!(!from_front(&flat, false) && !from_front(&flat, true));
    }

    #[test]
    fn behind_moves_only_the_depth() {
        // a projection with w = z
        let mut p = [0.0; 16];
        (p[0], p[5], p[10], p[11], p[14]) = (2.0, 3.0, 1.0, -1.0, 1.0);
        let place = [1.0, 2.0, 8.0];
        let here = project(&p, place);
        assert_eq!(here, [0.25, 0.75, 0.875, 0.125]);
        for cut in [false, true] {
            let back = project_behind(&p, place, cut);
            assert_eq!(back[..2], here[..2]);
            assert_eq!(back[2..], project(&p, [1.0, 2.0, 15.0])[2..]);
        }
    }
}
