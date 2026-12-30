//! High resolution and widescreen. The game always runs at 480 rows, so its menus, texts and
//! displays keep the size they were made for, and as many columns as the window's shape gives
//! (854 at 16:9). Direct3D draws that at the window's resolution. The 3D view keeps its height
//! and shows more to the left and right.
//!
//! The engine asks for its size at each start of the renderer (`start_renderer`). A window of
//! another shape later: the renderer starts anew, as after a choice in the game's own display
//! menu (`follow_window`).

use recomp::rt::{Cpu, EAX, ECX, ESP, Hook, call_original};
use recomp::ver::Us;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use win32::platform::{alloc, arg, d3d, display, free, guest_call, mem, window};

pub const HOOKS: [(Us, Hook); 7] = [
    (START_RENDERER, start_renderer),
    (CLIENT_UPDATE, client_update),
    (CHOOSE_MODE, choose_mode),
    (RENDER_VIEW, render_view),
    (DRAW_MODEL, draw_model),
    (DRAW_PARTICLES, draw_particles),
    (UPDATE_OVERLAYS, update_overlays),
];

const ROWS: u32 = 480;
/// The menus' own width: never fewer columns
const COLUMNS: u32 = 640;

/// The game's size for a window: `ROWS` rows, the columns by the window's shape. A window
/// narrower than 4:3, or no widescreen: 640x480, with bars.
fn size_for((w, h): (u32, u32), wide: bool) -> (u32, u32) {
    let shape = w as f64 / h.max(1) as f64;
    let columns = (ROWS as f64 * shape / 2.0).round() as u32 * 2;
    // four times as wide as high is the most the kit draws
    (
        if wide {
            columns.clamp(COLUMNS, 4 * ROWS)
        } else {
            COLUMNS
        },
        ROWS,
    )
}

/// The size the game should have now. None while the window is not there or minimized.
fn wanted() -> Option<(u32, u32)> {
    let window = window::open_size()?;
    // fullscreen, a chosen resolution has its own shape
    let shown = Some(window)
        .filter(|_| !display::fullscreen())
        .or_else(display::chosen)
        .unwrap_or(window);
    Some(size_for(shown, d3d::WIDESCREEN.get()))
}

/// For `Game::display_modes`: the one mode the game's own menu shows.
pub fn modes() -> Vec<(u32, u32)> {
    vec![wanted().unwrap_or((COLUMNS, ROWS))]
}

/// lithtech.exe: loads and starts the renderer. cdecl, the client and the mode (RMode).
const START_RENDERER: Us = Us(0x45_f940);
/// In a mode: its width and height
const MODE_WIDTH: u32 = 0x204;
const MODE_HEIGHT: u32 = 0x208;
/// A mode's size in bytes
const MODE_SIZE: u32 = 0x214;

/// Whatever asks for the renderer (the start, the config file, the game's menu): it gets the
/// window's shape.
fn start_renderer(c: &mut Cpu) {
    let mode = arg(c, 1);
    if let Some((w, h)) = wanted() {
        mem().wr32(mode + MODE_WIDTH, w);
        mem().wr32(mode + MODE_HEIGHT, h);
    }
    call_original(c, START_RENDERER.at());
}

/// lithtech.exe: the screen's size as the renderer was started
const SCREEN_WIDTH: Us = Us(0x4b_0e0c);
const SCREEN_HEIGHT: Us = Us(0x4b_0e10);

fn screen() -> (u32, u32) {
    (
        mem().rd32(SCREEN_WIDTH.at()),
        mem().rd32(SCREEN_HEIGHT.at()),
    )
}

/// How much wider than 4:3 the game's screen is (1: not).
fn wider() -> f32 {
    let (w, h) = screen();
    (w as f32 / h.max(1) as f32 / (4.0 / 3.0)).max(1.0)
}

/// cshell.dll 0x10072f80 (the DLL runs at 0x51000000, see `Game::dlls`): the client shell's
/// frame. thiscall, no arguments.
const CLIENT_UPDATE: Us = Us(0x5107_2f80);

fn client_update(c: &mut Cpu) {
    follow_window(c);
    call_original(c, CLIENT_UPDATE.at());
    crate::motion::log();
}

/// How long a new shape of the window has to last (it is dragged) before the renderer starts
/// anew.
const SETTLED: Duration = Duration::from_millis(300);

/// Pictures shown by another thread (the loading screen's) so far.
static OTHER_PICTURES: AtomicU32 = AtomicU32::new(0);

/// A picture is shown (`Game::before_flip`).
pub fn picture() {
    if !window::on_main() {
        OTHER_PICTURES.fetch_add(1, Ordering::Relaxed);
    }
}

/// A shape that is waited for: the size it gives, since when, and `OTHER_PICTURES` then.
struct Change {
    size: (u32, u32),
    since: Instant,
    others: u32,
    /// the renderer did not start with it: not tried again
    failed: bool,
}

fn follow_window(c: &mut Cpu) {
    static CHANGE: Mutex<Option<Change>> = Mutex::new(None);
    let mut change = CHANGE.lock().unwrap();
    let Some(size) = wanted().filter(|&s| s != screen()) else {
        *change = None;
        return;
    };
    let others = OTHER_PICTURES.load(Ordering::Relaxed);
    let ch = match &mut *change {
        // while the loading screen draws, its thread uses the renderer
        Some(ch) if ch.size == size && (ch.others == others || ch.failed) => ch,
        _ => {
            *change = Some(Change {
                size,
                since: Instant::now(),
                others,
                failed: false,
            });
            return;
        }
    };
    if !ch.failed && ch.since.elapsed() >= SETTLED && ready() {
        ch.failed = !set_size(c, size);
    }
}

/// cshell.dll: the client's interface (a table of functions), the shell and the interface
/// manager
const CLIENT: Us = Us(0x5111_a9bc);
pub(crate) const SHELL: Us = Us(0x5111_a9a0);
const INTERFACE: Us = Us(0x5111_96b4);
/// In the client's interface: GetRenderMode, SetRenderMode, SetObjectScale (cdecl)
const GET_RENDER_MODE: u32 = 0x74;
const SET_RENDER_MODE: u32 = 0x78;
const SET_OBJECT_SCALE: u32 = 0x26c;
/// In the shell: the player's camera and the menus'
pub(crate) const PLAYER_CAMERA: u32 = 0x3_0a14;
const INTERFACE_CAMERA: u32 = 0x3_0a18;
/// In the interface manager: the renderer is being changed, and the film that plays (0: none)
const SWITCHING_MODE: u32 = 0x1_ee84;
const FILM: u32 = 0x1_f934;
/// The menu page that is open, or was last
const PAGE: u32 = 0x124;
/// In a menu page: it is open; in its functions: opened (1) or left (0), thiscall
const PAGE_OPEN: u32 = 0x28;
const PAGE_FOCUS: u32 = 0x28;
/// cshell.dll: the menus, their camera and the texts take over the screen's size; the mouse
/// cursor is loaded anew. thiscall, the interface manager in ecx.
const SCREEN_CHANGED: Us = Us(0x5103_3b20);
const LOAD_CURSOR: Us = Us(0x5102_f1f0);
/// In a camera: its rectangle (left, top, right, bottom), fields of view (across and down,
/// radians) and whether it takes the whole screen
const CAMERA_RECT: u32 = 0x188;
const CAMERA_FOV: u32 = 0x198;
const CAMERA_FULL: u32 = 0x1a0;

/// The renderer can start anew: the shell is up and no film plays.
fn ready() -> bool {
    let interface = mem().rd32(INTERFACE.at());
    window::on_main()
        && mem().rd32(CLIENT.at()) != 0
        && mem().rd32(SHELL.at()) != 0
        && interface != 0
        && mem().rd32(interface + FILM) == 0
}

/// Start the renderer anew, as the game's display menu does it (cshell.dll 0x1000e6d0).
/// `start_renderer` puts the new size in. Whether the screen has it now.
fn set_size(c: &mut Cpu, size: (u32, u32)) -> bool {
    let m = mem();
    let (client, interface) = (m.rd32(CLIENT.at()), m.rd32(INTERFACE.at()));
    let registers = c.r;
    let mode = alloc(MODE_SIZE);
    guest_call(c, m.rd32(client + GET_RENDER_MODE), &[mode]);
    m.wr32(interface + SWITCHING_MODE, 1);
    let error = guest_call(c, m.rd32(client + SET_RENDER_MODE), &[mode]);
    m.wr32(interface + SWITCHING_MODE, 0);
    free(mode);
    let now = screen();
    for call in [SCREEN_CHANGED, LOAD_CURSOR] {
        c.r[ECX] = interface;
        guest_call(c, call.at(), &[]);
    }
    // a page places its lines as it opens
    let page = m.rd32(interface + PAGE);
    if page != 0 && m.rd32(page + PAGE_OPEN) != 0 {
        for open in [0, 1] {
            c.r[ECX] = page;
            guest_call(c, m.rd32(m.rd32(page) + PAGE_FOCUS), &[open]);
        }
    }
    // the game sets this one only as a level begins
    let camera = m.rd32(m.rd32(SHELL.at()) + PLAYER_CAMERA);
    if camera != 0 {
        for (k, v) in [0, 0, now.0, now.1].into_iter().enumerate() {
            m.wr32(camera + CAMERA_RECT + 4 * k as u32, v);
        }
    }
    c.r = registers;
    eprintln!("screen: {}x{} for the window (error {error})", now.0, now.1);
    error == 0 && now == size
}

/// cshell.dll 0x1000e6d0: the mode chosen in the game's display menu. thiscall, two arguments:
/// the renderer's and the resolution's place in the lists. Answers 0 when it is the present one.
const CHOOSE_MODE: Us = Us(0x5100_e6d0);

/// The window decides about the size: leaving the display menu changes nothing.
fn choose_mode(c: &mut Cpu) {
    c.r[EAX] = 0;
    // the return address and the two arguments
    c.r[ESP] += 12;
}

/// lithtech.exe: draws the world, or a menu's objects, through a camera. cdecl, five arguments:
/// client, camera, mode, objects and how many.
const RENDER_VIEW: Us = Us(0x41_1510);

/// A field of view (radians) `k` times as wide at the same distance.
fn widened(fov: f32, k: f32) -> f32 {
    2.0 * ((fov / 2.0).tan() * k).atan()
}

/// The view keeps its height and shows more to the sides. The game's fields of view (its
/// settings, the zoom, the cutscenes' cameras) are all meant for 4:3. The menus' figures and
/// backgrounds lie farther out the more columns there are (cshell.dll sizes them by the
/// screen's width): their view keeps its width.
fn render_view(c: &mut Cpu) {
    let m = mem();
    let camera = arg(c, 1);
    let k = if m.rd32(camera + CAMERA_FULL) != 0 {
        wider()
    } else {
        let side = |k: u32| m.rd32(camera + CAMERA_RECT + 4 * k) as f32;
        ((side(2) - side(0)) / (side(3) - side(1)).max(1.0) / (4.0 / 3.0)).max(1.0)
    };
    let shell = m.rd32(SHELL.at());
    let menu = shell != 0 && camera == m.rd32(shell + INTERFACE_CAMERA);
    // 0: across, 4: down
    let (side, k) = if menu { (4, 1.0 / k) } else { (0, k) };
    let fov = camera + CAMERA_FOV + side;
    let old = m.rd32(fov);
    m.wr32(fov, widened(f32::from_bits(old), k).to_bits());
    *VIEW.lock().unwrap() = Some(View {
        side,
        fov: f32::from_bits(old),
        k,
    });
    call_original(c, RENDER_VIEW.at());
    *VIEW.lock().unwrap() = None;
    m.wr32(fov, old);
    scope_sides(camera);
}

/// The view being drawn: which of its fields of view is widened (as an offset: 0 across, 4
/// down), what the game had there and by how much.
#[derive(Clone, Copy)]
struct View {
    side: u32,
    fov: f32,
    k: f32,
}

static VIEW: Mutex<Option<View>> = Mutex::new(None);

/// d3d.ren 0x10017c44 (the DLL runs at 0x50100000, see `Game::dlls`): draws a model. thiscall,
/// one argument: the model's object.
const DRAW_MODEL: Us = Us(0x5011_7c44);
/// In a model's object: its model. In that: whether it has a field of view of its own, and
/// what it adds to the camera's (across, down; radians)
const OBJECT_MODEL: u32 = 0x1bc;
const MODEL_OWN_FOV: u32 = 0x140;
const MODEL_ADDS: u32 = 0x144;

/// What a model has to add to the widened field of view to keep its shape. The renderer sizes
/// such a model by the tangent of half the sum (not by one over it, as the rest of the view):
/// a wider sum makes it wider. In a view `k` times as wide it takes a `k`th of the width.
fn added(view: View, adds: f32) -> f32 {
    widened(view.fov + adds, 1.0 / view.k) - widened(view.fov, view.k)
}

/// The weapon in the hand has a field of view of its own: the camera's and some degrees more.
/// Added to the widened one as they are, the weapon would be stretched.
fn draw_model(c: &mut Cpu) {
    let m = mem();
    let view = *VIEW.lock().unwrap();
    let model = m.rd32(arg(c, 0) + OBJECT_MODEL);
    let Some(view) = view.filter(|v| v.k != 1.0 && m.rd32(model + MODEL_OWN_FOV) != 0) else {
        return call_original(c, DRAW_MODEL.at());
    };
    let adds = model + MODEL_ADDS + view.side;
    let old = m.rd32(adds);
    m.wr32(adds, added(view, f32::from_bits(old)).to_bits());
    call_original(c, DRAW_MODEL.at());
    m.wr32(adds, old);
}

/// d3d.ren 0x1000e090: draws a particle system. One argument: its object.
const DRAW_PARTICLES: Us = Us(0x5010_e090);
/// d3d.ren 0x1008b914: one over the tangent of half the field of view across. The particles'
/// size on the screen is the only one taken from it.
const PARTICLE_SCALE: Us = Us(0x5018_b914);

/// cshell.dll divides the size of every particle by the screen's width (0x1004a640,
/// 0x100b5170): smoke, sparks and muzzle flashes would shrink with every column more than 640.
fn draw_particles(c: &mut Cpu) {
    let m = mem();
    // the menus' view keeps its width
    let wide = VIEW.lock().unwrap().is_some_and(|v| v.side == 0);
    let old = m.rd32(PARTICLE_SCALE.at());
    if wide {
        let columns = m.rd32(SCREEN_WIDTH.at()) as f32;
        let scale = f32::from_bits(old) * columns / COLUMNS as f32;
        m.wr32(PARTICLE_SCALE.at(), scale.to_bits());
    }
    call_original(c, DRAW_PARTICLES.at());
    m.wr32(PARTICLE_SCALE.at(), old);
}

/// cshell.dll 0x100340e0: places the masks before the player's camera. thiscall, the interface
/// manager in ecx.
const UPDATE_OVERLAYS: Us = Us(0x5103_40e0);
/// In the interface manager: the mask that is up (-1: none), and the masks' objects by number
const OVERLAY: u32 = 0x1_ee3c;
const OVERLAYS: u32 = 0x1_eee0;
/// Their numbers: the rifle scope is a round hole in a black square; the diving mask, the
/// space helmet's visor and the static noise reach the picture's sides.
const SCOPE: u32 = 1;
const DIVING: u32 = 2;
const VISOR: u32 = 3;
const NOISE: u32 = 4;
/// lithtech.exe, in an object: its scale (x, y, z)
const OBJECT_SCALE: u32 = 0xac;

/// The game sizes the masks for a 4:3 view: those that reach its sides are widened with it.
fn update_overlays(c: &mut Cpu) {
    /// The width given last, to tell it from one the game set
    static GIVEN: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
    let interface = c.r[ECX];
    call_original(c, UPDATE_OVERLAYS.at());
    let (m, k) = (mem(), wider());
    if k == 1.0 {
        return;
    }
    for (mask, given) in [DIVING, VISOR, NOISE].into_iter().zip(&GIVEN) {
        let object = m.rd32(interface + OVERLAYS + 4 * mask);
        if object == 0 || m.rd32(object + OBJECT_SCALE) == given.load(Ordering::Relaxed) {
            continue;
        }
        let width = (f32::from_bits(m.rd32(object + OBJECT_SCALE)) * k).to_bits();
        given.store(width, Ordering::Relaxed);
        let scale = alloc(12);
        m.wr32(scale, width);
        m.wr32(scale + 4, m.rd32(object + OBJECT_SCALE + 4));
        m.wr32(scale + 8, m.rd32(object + OBJECT_SCALE + 8));
        let registers = c.r;
        guest_call(
            c,
            m.rd32(m.rd32(CLIENT.at()) + SET_OBJECT_SCALE),
            &[object, scale],
        );
        c.r = registers;
        free(scale);
    }
}

/// Beside the scope's mask, which is as wide as a 4:3 view, it is black as well.
fn scope_sides(camera: u32) {
    let m = mem();
    let (shell, interface) = (m.rd32(SHELL.at()), m.rd32(INTERFACE.at()));
    if shell == 0 || interface == 0 || camera != m.rd32(shell + PLAYER_CAMERA) {
        return;
    }
    if m.rd32(interface + OVERLAY) != SCOPE || m.rd32(interface + OVERLAYS + 4 * SCOPE) == 0 {
        return;
    }
    let (w, h) = screen();
    let (w, h) = (w as i32, h as i32);
    let side = (w - h * 4 / 3) / 2;
    if side > 0 {
        d3d::fill_drawn([0, 0, side, h], 0);
        d3d::fill_drawn([w - side, 0, w, h], 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_games_size_follows_the_window() {
        for (window, size) in [
            ((1280, 960), (640, 480)),
            ((1920, 1080), (854, 480)),
            ((2560, 1440), (854, 480)),
            ((1920, 1200), (768, 480)),
            ((3440, 1440), (1146, 480)),
            // narrower than the menus, and absurdly wide
            ((1280, 1024), (640, 480)),
            ((600, 1000), (640, 480)),
            ((9000, 100), (1920, 480)),
        ] {
            assert_eq!(size_for(window, true), size, "{window:?}");
            assert_eq!(size_for(window, false), (640, 480));
        }
    }

    #[test]
    fn the_view_keeps_its_height() {
        let degrees = |fov: f32, k| widened(fov.to_radians(), k).to_degrees();
        assert!((degrees(90.0, 1.0) - 90.0).abs() < 0.001);
        // 16:9 and 21:9
        assert!((degrees(90.0, 854.0 / 640.0) - 106.3).abs() < 0.05);
        assert!((degrees(90.0, 1146.0 / 640.0) - 121.6).abs() < 0.1);
        // the weapon in the hand adds 20 degrees: at 4:3 it is tan(55) times half the screen
        // wide, and as many of the game's pixels at 16:9
        let view = View {
            side: 0,
            fov: 90_f32.to_radians(),
            k: 854.0 / 640.0,
        };
        let sum = widened(view.fov, view.k) + added(view, 20_f32.to_radians());
        let pixels = (sum / 2.0).tan() * 427.0;
        assert!((pixels - 55_f32.to_radians().tan() * 320.0).abs() < 0.01);
        // zoomed in: nearly as many times as wide
        assert!((degrees(20.0, 854.0 / 640.0) - 26.5).abs() < 0.05);
    }
}
