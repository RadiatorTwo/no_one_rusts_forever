//! The player's own movement (cshell.dll's CMoveMgr, run once a picture by the client) and the
//! ground under what moves (lithtech.exe). Both depended on the frame rate: PLAN.md, "Walking at
//! edges".

use std::cell::Cell;
use std::io::Write;
use std::sync::{Mutex, OnceLock};

use recomp::rt::{call_original, Cpu, Hook, EAX, ECX, ESP};
use recomp::ver::Us;
use win32::platform::{arg, mem};

use crate::wide::{PLAYER_CAMERA, SHELL};

/// cshell.dll 0x1005b0a0: one frame of the player's movement. thiscall, the CMoveMgr in ecx, no
/// arguments.
const UPDATE_PLAYER: Us = Us(0x5105_b0a0);
/// lithtech.exe 0x404cf0, CPhysicsLT::UpdateMovement: velocity and acceleration of an object for
/// a time, and the way that makes. thiscall, stdcall argument: {object, time, way (out)}
const UPDATE_MOVEMENT: Us = Us(0x40_4cf0);
/// lithtech.exe 0x41a100: the ground under a moving box; lifts the box out of it. cdecl.
const FIND_GROUND: Us = Us(0x41_a100);
/// lithtech.exe 0x415160: does a polygon reach into the box (BOX)? cdecl, the polygon.
const POLYGON_IN_BOX: Us = Us(0x41_5160);
/// The box of a move, from start to end: six planes of 16 bytes, each its distance in the first
/// four: least x, -greatest x, least y, -greatest y, least z, -greatest z
const BOX: Us = Us(0x4a_f254);
/// The four corners of its underside, that FIND_GROUND holds against a polygon's plane
const CORNERS: Us = Us(0x4a_f310);
/// In a polygon: its surface, how many corners it has (u16), the first corner's place (a pointer;
/// the next one POLYGON_CORNER_SIZE further). In the surface: its plane {normal, distance}
const POLYGON_SURFACE: u32 = 0x28;
const POLYGON_CORNER_COUNT: u32 = 0x50;
const POLYGON_CORNERS: u32 = 0x54;
const POLYGON_CORNER_SIZE: u32 = 0x18;
const SURFACE_PLANE: u32 = 0x34;

/// In the CMoveMgr: the object that moves; whether it stands on something; whether it jumped
const OBJECT: u32 = 0x4;
const ON_GROUND: u32 = 0x78;
const JUMPED: u32 = 0x94;
/// In an object of the engine: its place and velocity, what it stands on
const PLACE: u32 = 0x16c;
const VELOCITY: u32 = 0xc4;
const STANDS_ON: u32 = 0xe8;
/// In the client shell: the length of this frame in seconds
const FRAME_TIME: u32 = 0x2_d96c;
/// ... and the camera's rotation (a quaternion)
const CAMERA_ROTATION: u32 = 0x2_d8b0;

pub const HOOKS: [(Us, Hook); 4] = [
    (UPDATE_PLAYER, update_player),
    (UPDATE_MOVEMENT, update_movement),
    (FIND_GROUND, find_ground),
    (POLYGON_IN_BOX, polygon_in_box),
];

type Vec3 = [f32; 3];

fn float(a: u32) -> f32 {
    f32::from_bits(mem().rd32(a))
}

fn vec3(a: u32) -> Vec3 {
    [float(a), float(a + 4), float(a + 8)]
}

fn set_vec3(a: u32, v: Vec3) {
    for (k, v) in v.iter().enumerate() {
        mem().wr32(a + 4 * k as u32, v.to_bits());
    }
}

/// The longest step of the player's movement, in seconds
const LONGEST_STEP: f32 = 0.004;

/// Into how many steps a frame's movement is cut.
fn steps(frame: f32) -> u32 {
    // (a frame of exactly n steps stays n steps)
    ((frame / LONGEST_STEP - 0.01).ceil() as u32).clamp(1, 64)
}

/// The player moves in steps of 4 ms at most. The game limits the speed first and then adds a
/// whole frame's acceleration, so the player was 15 % faster at 30 pictures a second than at
/// 600, and hit edges with longer steps.
fn update_player(c: &mut Cpu) {
    let (mover, back) = (c.r[ECX], c.r[ESP]);
    let time_at = mem().rd32(SHELL.at()) + FRAME_TIME;
    let frame = float(time_at);
    let n = steps(frame);
    if n == 1 {
        call_original(c, UPDATE_PLAYER.at());
    } else {
        let returns_to = mem().rd32(back);
        mem().wr32(time_at, (frame / n as f32).to_bits());
        for _ in 0..n {
            c.r[ESP] = back;
            mem().wr32(back, returns_to);
            c.r[ECX] = mover;
            call_original(c, UPDATE_PLAYER.at());
            if c.stop != 0 {
                break;
            }
        }
        mem().wr32(time_at, frame.to_bits());
    }
    MOVER.set(mover);
}

/// The game (0x1005abd0) moves the player only by ways longer than this, and forgets shorter ones
const SHORTEST_WAY: f32 = 0.1;

/// What to move now and what to keep for the next frame, of a frame's way and what was kept.
fn carry(way: Vec3, kept: Vec3) -> (Vec3, Vec3) {
    if way == [0.0; 3] {
        return (way, way); // it stands: nothing is owed
    }
    let sum = [way[0] + kept[0], way[1] + kept[1], way[2] + kept[2]];
    let square: f32 = sum.iter().map(|v| v * v).sum();
    if square > SHORTEST_WAY * SHORTEST_WAY {
        (sum, [0.0; 3])
    } else {
        ([0.0; 3], sum)
    }
}

/// Short ways add up until the game moves them: at 500 pictures a second everything slower than
/// 50 units a second stood still, though the velocity grew.
fn update_movement(c: &mut Cpu) {
    thread_local!(static KEPT: Cell<(u32, Vec3)> = const { Cell::new((0, [0.0; 3])) });
    let info = arg(c, 0);
    call_original(c, UPDATE_MOVEMENT.at());
    if info == 0 || c.r[EAX] != 0 {
        return;
    }
    let object = mem().rd32(info);
    let (whose, kept) = KEPT.get();
    let kept = if whose == object { kept } else { [0.0; 3] };
    let (now, later) = carry(vec3(info + 8), kept);
    KEPT.set((object, later));
    set_vec3(info + 8, now);
}

/// A box: its least and its greatest corner
#[derive(Clone, Copy, Debug)]
struct Bounds {
    least: Vec3,
    most: Vec3,
}

/// The part of the polygon inside the box.
fn clipped(polygon: &[Vec3], b: &Bounds) -> Vec<Vec3> {
    let mut rest = polygon.to_vec();
    for axis in 0..3 {
        for (sign, limit) in [(1.0, b.least[axis]), (-1.0, -b.most[axis])] {
            let inside = |p: &Vec3| sign * p[axis] - limit;
            let mut next = Vec::with_capacity(rest.len() + 1);
            for (k, q) in rest.iter().enumerate() {
                let p = &rest[(k + rest.len() - 1) % rest.len()];
                let (from, to) = (inside(p), inside(q));
                if (from < 0.0) != (to < 0.0) {
                    let t = from / (from - to);
                    next.push(std::array::from_fn(|i| p[i] + (q[i] - p[i]) * t));
                }
                if to >= 0.0 {
                    next.push(*q);
                }
            }
            rest = next;
        }
    }
    rest
}

/// How much too deep the box's underside lies below the polygon's plane, compared with what of
/// the polygon really is in the box (0: the plane is right).
fn overhang(normal: Vec3, distance: f32, polygon: &[Vec3], b: &Bounds) -> f32 {
    let height = |x: f32, z: f32| (distance - normal[0] * x - normal[2] * z) / normal[1];
    let plane = [b.least[0], b.most[0]]
        .iter()
        .flat_map(|&x| [height(x, b.least[2]), height(x, b.most[2])])
        .fold(f32::MIN, f32::max);
    let top = clipped(polygon, b).iter().map(|p| p[1]).fold(f32::MIN, f32::max);
    // (Nothing inside, or the polygon goes on above the box: its plane has to do.)
    if top == f32::MIN || top > b.most[1] - 0.01 {
        return 0.0;
    }
    (plane - top).max(0.0)
}

thread_local! {
    /// FIND_GROUND runs
    static FINDING_GROUND: Cell<bool> = const { Cell::new(false) };
    /// The height of CORNERS before and after `polygon_in_box` raised them
    static RAISED: Cell<Option<(u32, u32)>> = const { Cell::new(None) };
}

/// The corners are back at the box's underside, if the game has not set them anew since.
fn lower_corners() {
    let Some((before, raised)) = RAISED.take() else { return };
    for k in 0..4 {
        let y = CORNERS.at() + 12 * k + 4;
        if mem().rd32(y) == raised {
            mem().wr32(y, before);
        }
    }
}

fn find_ground(c: &mut Cpu) {
    let outer = FINDING_GROUND.replace(true);
    call_original(c, FIND_GROUND.at());
    lower_corners();
    FINDING_GROUND.set(outer);
}

/// The game lifts a box out of the ground by its deepest corner under the polygon's plane, also
/// where that corner is beyond the polygon's edge. At the upper edge of a slope the player was
/// lifted up to 20 units too high, fell, was lifted again and so on, faster and faster, and hung
/// there. So the corners are raised by what the plane goes on above the polygon.
fn polygon_in_box(c: &mut Cpu) {
    let polygon = arg(c, 0);
    lower_corners();
    call_original(c, POLYGON_IN_BOX.at());
    if !FINDING_GROUND.get() || c.r[EAX] == 0 {
        return;
    }
    let m = mem();
    let plane = m.rd32(m.rd32(polygon + POLYGON_SURFACE) + SURFACE_PLANE);
    let limit = |k: u32| float(BOX.at() + 16 * k);
    let bounds = Bounds {
        least: [limit(0), limit(2), limit(4)],
        most: [-limit(1), -limit(3), -limit(5)],
    };
    let corners: Vec<Vec3> = (0..m.rd16(polygon + POLYGON_CORNER_COUNT) as u32)
        .map(|k| vec3(m.rd32(polygon + POLYGON_CORNERS + POLYGON_CORNER_SIZE * k)))
        .collect();
    let by = overhang(vec3(plane), float(plane + 12), &corners, &bounds);
    if by > 0.01 {
        let (before, raised) = (bounds.least[1], bounds.least[1] + by);
        for k in 0..4 {
            m.wr32(CORNERS.at() + 12 * k + 4, raised.to_bits());
        }
        RAISED.set(Some((before.to_bits(), raised.to_bits())));
    }
}

thread_local!(static MOVER: Cell<u32> = const { Cell::new(0) });

/// `--player-log=file`: a line for each picture with the player's frame time, place, velocity and
/// ground, and the camera's place and rotation, to compare the movement at different frame rates.
pub fn log() {
    static FILE: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let Some(file) = FILE.get_or_init(|| {
        let path = recomp::config::env("PLAYER_LOG")?;
        let file = std::fs::File::create(&path).map_err(|e| eprintln!("{path}: {e}")).ok()?;
        Some(Mutex::new(std::io::BufWriter::new(file)))
    }) else {
        return;
    };
    let m = mem();
    let (mover, shell) = (MOVER.get(), m.rd32(SHELL.at()));
    if mover == 0 || shell == 0 {
        return;
    }
    let (object, camera) = (m.rd32(mover + OBJECT), m.rd32(shell + PLAYER_CAMERA));
    if object == 0 || camera == 0 {
        return;
    }
    let [cx, cy, cz] = vec3(camera + PLACE);
    let turned: [f32; 4] = std::array::from_fn(|k| float(shell + CAMERA_ROTATION + 4 * k as u32));
    let ([x, y, z], [u, v, w]) = (vec3(object + PLACE), vec3(object + VELOCITY));
    let _ = writeln!(
        file.lock().unwrap(),
        "{:.4}\t{x:.4}\t{y:.4}\t{z:.4}\t{u:.3}\t{v:.3}\t{w:.3}\t{}\t{}\t{:x}\t{cx:.4}\t{cy:.4}\t{cz:.4}\t{turned:?}",
        float(shell + FRAME_TIME),
        m.rd32(mover + ON_GROUND),
        m.rd32(mover + JUMPED),
        m.rd32(object + STANDS_ON),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYER: Bounds = Bounds { least: [-10.0, 0.0, -10.0], most: [10.0, 50.0, 10.0] };

    /// A slope that rises with x (45 degrees), through the height `y` at x = 0, from x = -100 to
    /// `edge`.
    fn slope(y: f32, edge: f32) -> (Vec3, f32, Vec<Vec3>) {
        let n = 0.5f32.sqrt();
        let at = |x: f32, z: f32| [x, x + y, z];
        (
            [-n, n, 0.0],
            y * n,
            vec![at(-100.0, -100.0), at(-100.0, 100.0), at(edge, 100.0), at(edge, -100.0)],
        )
    }

    /// In the middle of a slope the box is lifted by its corner, as the game does.
    #[test]
    fn a_slope_under_the_whole_box_lifts_it_by_the_corner() {
        let (n, d, polygon) = slope(-5.0, 100.0);
        assert!(overhang(n, d, &polygon, &PLAYER) < 1e-4);
    }

    /// At the upper edge only up to the edge: the plane goes on, the ground does not.
    #[test]
    fn at_an_edge_the_box_is_lifted_only_up_to_the_edge() {
        let (n, d, polygon) = slope(1.0, 2.0);
        // the plane is at 11 under the box's corner, the edge at 3
        assert!((overhang(n, d, &polygon, &PLAYER) - 8.0).abs() < 1e-4);
    }

    #[test]
    fn flat_ground_and_ground_above_the_box_stay_as_they_are() {
        let flat = [[-5.0, 2.0, -5.0], [-5.0, 2.0, 5.0], [5.0, 2.0, 5.0], [5.0, 2.0, -5.0]];
        assert_eq!(overhang([0.0, 1.0, 0.0], 2.0, &flat, &PLAYER), 0.0);
        let (n, d, polygon) = slope(45.0, 6.0);
        assert_eq!(overhang(n, d, &polygon, &PLAYER), 0.0);
    }

    /// 1 ms at 30 units a second is 0.03: nothing is lost, and nothing is owed after a stop.
    #[test]
    fn short_ways_add_up() {
        let (mut kept, mut gone) = ([0.0; 3], 0.0);
        for _ in 0..1000 {
            let (now, later) = carry([0.03, 0.0, 0.0], kept);
            assert!(now[0] == 0.0 || now[0] > SHORTEST_WAY);
            (gone, kept) = (gone + now[0], later);
        }
        assert!((gone + kept[0] - 30.0).abs() < 1e-2, "{gone}");
        assert_eq!(carry([0.0; 3], kept), ([0.0; 3], [0.0; 3]));
    }

    #[test]
    fn a_frame_is_cut_into_steps_of_4_ms() {
        assert_eq!([0.0, 0.001, 0.004, 0.005, 0.008, 0.0333].map(steps), [1, 1, 1, 2, 2, 9]);
    }
}
