//! Direct3D 6: IDirect3D3 from IDirectDraw4::QueryInterface, one hardware device (HAL),
//! IDirect3DDevice3 with its viewports (IDirect3DViewport3), materials (only their colour,
//! for a viewport's background) and textures (IDirect3DTexture2 from a texture surface),
//! vertex buffers. Lights and untransformed vertices are not drawn yet: only pre-transformed
//! vertices (XYZRHW), with two texture stages of the fixed-function pipeline, or three with
//! environment bump mapping (D3DTOP_BUMPENVMAP in stage 1).
//!
//! Drawing is OpenGL (`Render`): the render target (a DirectDraw surface in guest memory) is a
//! colour texture with a depth buffer in a framebuffer, at the size the window shows it
//! (`Render::phys`), the game's coordinates staying the target's. The two are kept in step
//! lazily: before drawing, pixels written by DirectDraw since (the surface's stamp changed) are
//! loaded into the colour texture; before DirectDraw touches the surface again (`flush`), what
//! was drawn is written back to its pixels. A flip of a picture drawn here shows the colour
//! texture (`show`). `--d3d-log 1` logs the device's calls.
//!
//! OpenGL is called on a thread of its own beside the game's (`draw_thread`, one for each thread
//! that draws; `--draw-thread=0`: on the game's). The game's thread fills a `Work` with what is
//! to be drawn (`Cmd`, the vertices already copied out of the game's memory) and goes on; it
//! knows what it must of the other side (`Seen`), and waits for it (`now`) where pixels move
//! between the game's memory and OpenGL: a texture not loaded yet, a target DirectDraw wrote, a
//! Lock of the picture. So the drawing thread never looks at memory the game may be writing. A
//! flip waits until the one before is done (`show`): at most one picture is on its way.
//!
//! Reading the picture back stalls until the GPU is done, so only a reader causes it: a fill of
//! the whole target drops the picture (`discard`), and what DirectDraw writes into a target
//! that is in step GL repeats (`repeat_fill`, `repeat_blit`) instead of loading all of it.
//! In a window larger than the target the pixels are coarser than the picture, so loading them
//! would blur it: after a Lock only the pixels the game changed go into it (`lock_picture`).
//! `--readback-log` counts what still moves, with the game's calls behind it; `--mem-log` what
//! takes memory.
//!
//! Widescreen (`WIDESCREEN`, the settings' row `options::widescreen`): while the game says it
//! draws a 3D view (`wide_view`, from a hook in the port) the framebuffer is wider than the
//! target and the view reaches beside the game's columns; the game's visibility can ask how
//! much wider (`wide`). Its 2D stays in the 4:3 middle.
//!
//! Anti-aliasing is multisampling, and what the alpha test cuts out (leaves, cables) is tested
//! at each sample (`Cut`, the settings' row `options::smooth_cutouts`). `--cut-coverage` takes
//! the way for a GL that cannot do that, to compare.
//!
//! A port that draws parts of its game itself (models on the GPU, effects of its own) does that
//! in its own copy of this file: the kit keeps to what Direct3D does.
//!
//! Methods that are not needed yet say "unsupported".

use super::draw_thread::Worker;
use super::{Import, alloc, arg, com_new, ddraw, dxt, free, guest_call, log, mem, new_cstr};
use glow::HasContext;
use recomp::rt::Cpu;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock, mpsc};

const OK: u32 = 0;
const E_NOINTERFACE: u32 = 0x8000_4002;
const DDERR_INVALIDPARAMS: u32 = 0x8007_0057;
const DDERR_GENERIC: u32 = 0x8000_4005;

/// IID_IDirect3D3
pub const IID_D3D3: u32 = 0xbb22_3240;
/// IID_IDirect3DTexture2, IID_IDirect3DTexture
pub const IID_TEXTURE2: u32 = 0x9328_1502;
pub const IID_TEXTURE: u32 = 0x2cdc_d9e0;

/// IID_IDirect3DHALDevice {84E63DE0-46AA-11CF-816F-0000C020156E}
const HAL_GUID: [u32; 4] = [0x84e6_3de0, 0x11cf_46aa, 0x0000_6f81, 0x6e15_20c0];

fn trace() -> bool {
    static T: OnceLock<bool> = OnceLock::new();
    *T.get_or_init(|| recomp::config::env_on("D3D_LOG"))
}

macro_rules! d3d_log {
    ($($t:tt)*) => { if trace() { log!($($t)*) } };
}

pub fn new_d3d3() -> u32 {
    com_new(D3D3, 0)
}

fn ok(_: &mut Cpu) -> u32 {
    OK
}
fn add_ref(_: &mut Cpu) -> u32 {
    1
}
fn release(_: &mut Cpu) -> u32 {
    0
}
fn unsupported(_: &mut Cpu) -> u32 {
    log!("warn: unsupported Direct3D method");
    DDERR_GENERIC
}

fn query_none(c: &mut Cpu) -> u32 {
    let id = mem().rd32(arg(c, 1));
    log!("warn: Direct3D QueryInterface({id:#010x}) not supported");
    mem().wr32(arg(c, 2), 0);
    E_NOINTERFACE
}

// ---- IDirect3D3 ---------------------------------------------------------------------------------

/// D3DPRIMCAPS (56 bytes): what a hardware card of 1999 offered for triangles (and lines).
fn prim_caps(p: u32) {
    let m = mem();
    let caps = [
        56,
        0x0000_00f2, // misc: mask Z, cull none/CW/CCW
        0x0003_01b1, // raster: dither, z-test, fog vertex/table, mipmap LOD bias, z-bias, anisotropy
        0xff,        // z compare: all
        0x1fff,      // source blend: all
        0x1fff,      // destination blend: all
        0xff,        // alpha compare: all
        0x0002_4aa8, // shade: Gouraud colour, specular, alpha, fog
        0x0000_0145, // texture: perspective, alpha, transparency, ...
        0x0000_3f3f, // texture filter: point, linear, mip
        0x0000_00ff, // texture blend (legacy)
        0x0000_001f, // texture address: wrap, mirror, clamp, border, independent UV
        0,
        0,
    ];
    for (k, v) in caps.into_iter().enumerate() {
        m.wr32(p + 4 * k as u32, v);
    }
}

/// D3DDEVICEDESC of DirectX 6 (252 bytes) of our one device.
fn device_desc(p: u32) {
    let size = match mem().rd32(p) {
        s @ 1..=252 => s,
        _ => 252,
    };
    let mut d = vec![0u8; 252];
    let mut put = |at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put(0, size);
    put(4, 0x7ff); // every field below is valid
    put(8, 2); // D3DCOLOR_RGB
    put(12, 0x0008_2e51); // devcaps: HW rasterization, TL vertices, DrawPrimitive, video memory
    put(16, 8);
    put(20, 1); // transform caps: clip
    put(24, 1); // clipping
    put(28, 16);
    put(32, 0x7); // lighting: point, spot, directional
    put(36, 1); // D3DLIGHTINGMODEL_RGB
    put(40, 8);
    put(156, 0x500); // render bit depths 16, 32
    put(160, 0x600); // z-buffer bit depths 16, 24
    put(164, 0);
    put(168, 65535);
    put(172, 1);
    put(176, 1);
    put(180, 2048);
    put(184, 2048);
    put(204, 2048);
    put(208, 2048);
    put(212, 16);
    for (k, v) in [-4096.0f32, -4096.0, 4096.0, 4096.0].into_iter().enumerate() {
        put(216 + 4 * k, v.to_bits());
    }
    put(240, 2); // FVF caps: 2 texture coordinate sets
    put(244, 0x00ff_ffff); // texture op caps
    d[248..250].copy_from_slice(&8u16.to_le_bytes()); // blend stages
    d[250..252].copy_from_slice(&2u16.to_le_bytes()); // simultaneous textures
    // the primitive caps go in place before the rest is copied over them
    let m = mem();
    let mut tri = [0u8; 56];
    {
        let at = alloc(56);
        prim_caps(at);
        tri.copy_from_slice(m.slice(at, 56));
        free(at);
    }
    d[44..100].copy_from_slice(&tri);
    d[100..156].copy_from_slice(&tri);
    m.slice(p, size as usize).copy_from_slice(&d[..size as usize]);
    if size < 252 {
        // a smaller descriptor (an older SDK): only what fits
        m.slice(p + size, (252 - size) as usize).fill(0);
    }
}

/// EnumDevices(callback, context): callback(GUID*, description, name, HAL desc, HEL desc,
/// context).
fn d3d_enum_devices(c: &mut Cpu) -> u32 {
    let (cb, ctx) = (arg(c, 1), arg(c, 2));
    static DESC: OnceLock<(u32, u32, u32, u32)> = OnceLock::new();
    let &(guid, desc, name, dd) = DESC.get_or_init(|| {
        let guid = alloc(16);
        for (k, v) in HAL_GUID.into_iter().enumerate() {
            mem().wr32(guid + 4 * k as u32, v);
        }
        let dd = alloc(252);
        mem().wr32(dd, 252);
        device_desc(dd);
        (
            guid,
            new_cstr("Direct3D HAL"),
            new_cstr("Direct3D HAL"),
            dd,
        )
    });
    guest_call(c, cb, &[guid, desc, name, dd, dd, ctx]);
    OK
}

/// EnumZBufferFormats(device GUID, callback, context): callback(DDPIXELFORMAT*, context);
/// 16 and 24 bits.
fn d3d_enum_zbuffer_formats(c: &mut Cpu) -> u32 {
    let (cb, ctx) = (arg(c, 2), arg(c, 3));
    let pf = alloc(32);
    let m = mem();
    for (bits, mask) in [(16u32, 0xffffu32), (24, 0xff_ffff)] {
        m.slice(pf, 32).fill(0);
        m.wr32(pf, 32);
        m.wr32(pf + 4, 0x400); // DDPF_ZBUFFER
        m.wr32(pf + 0xc, bits);
        m.wr32(pf + 0x14, mask);
        if guest_call(c, cb, &[pf, ctx]) == 0 {
            break;
        }
    }
    free(pf);
    OK
}

/// CreateDevice(device GUID, render target surface, out, outer)
fn d3d_create_device(c: &mut Cpu) -> u32 {
    let (target, out) = (arg(c, 2), arg(c, 3));
    d3d_log!("CreateDevice on surface {target:#x}");
    let dev = Device::new(target, ddraw::info(target).is_some_and(|i| i.has_zbuffer));
    *device() = dev;
    mem().wr32(out, com_new(DEVICE3, 0));
    OK
}

/// CreateViewport(out, outer)
fn d3d_create_viewport(c: &mut Cpu) -> u32 {
    let vp = com_new(VIEWPORT3, 0);
    lock(&VIEWPORTS).insert(
        vp,
        Viewport {
            rect: [0, 0, 640, 480],
            background: 0,
        },
    );
    mem().wr32(arg(c, 1), vp);
    OK
}

/// CreateMaterial(out, outer)
fn d3d_create_material(c: &mut Cpu) -> u32 {
    let mat = com_new(MATERIAL3, 0);
    lock(&MATERIALS).insert(mat, 0xff00_0000);
    mem().wr32(arg(c, 1), mat);
    OK
}

/// CreateLight(out, outer): lights are not used yet (pre-transformed vertices carry their
/// colour).
fn d3d_create_light(c: &mut Cpu) -> u32 {
    mem().wr32(arg(c, 1), com_new(LIGHT, 0));
    OK
}

/// CreateVertexBuffer(D3DVERTEXBUFFERDESC*, out, flags, outer): the vertices in guest memory.
fn d3d_create_vertex_buffer(c: &mut Cpu) -> u32 {
    let (desc, out) = (arg(c, 1), arg(c, 2));
    let m = mem();
    let (fvf, n) = (m.rd32(desc + 8), m.rd32(desc + 12));
    let stride = Layout::fvf(fvf, 0).stride;
    let vb = com_new(VERTEX_BUFFER, 0);
    lock(&BUFFERS).insert(
        vb,
        Buffer {
            fvf,
            n,
            data: alloc((stride * n).max(4)),
        },
    );
    d3d_log!("CreateVertexBuffer {vb:#x}: {n} vertices of FVF {fvf:#x}");
    m.wr32(out, vb);
    OK
}

fn d3d_find_device(_: &mut Cpu) -> u32 {
    log!("warn: IDirect3D3::FindDevice is not supported");
    DDERR_INVALIDPARAMS
}

static D3D3: &[Import] = &[
    ("IDirect3D3::QueryInterface", 3, query_none),
    ("IDirect3D3::AddRef", 1, add_ref),
    ("IDirect3D3::Release", 1, release),
    ("IDirect3D3::EnumDevices", 3, d3d_enum_devices),
    ("IDirect3D3::CreateLight", 3, d3d_create_light),
    ("IDirect3D3::CreateMaterial", 3, d3d_create_material),
    ("IDirect3D3::CreateViewport", 3, d3d_create_viewport),
    ("IDirect3D3::FindDevice", 3, d3d_find_device),
    ("IDirect3D3::CreateDevice", 5, d3d_create_device),
    ("IDirect3D3::CreateVertexBuffer", 5, d3d_create_vertex_buffer),
    ("IDirect3D3::EnumZBufferFormats", 4, d3d_enum_zbuffer_formats),
    ("IDirect3D3::EvictManagedTextures", 1, ok),
];

// ---- objects ------------------------------------------------------------------------------------

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Viewport {
    /// x, y, width, height
    rect: [u32; 4],
    /// the material whose colour Clear fills with
    background: u32,
}

struct Buffer {
    fvf: u32,
    n: u32,
    data: u32,
}

type Map<T> = LazyLock<Mutex<HashMap<u32, T>>>;

static VIEWPORTS: Map<Viewport> = LazyLock::new(Default::default);
/// materials: their diffuse colour as ARGB
static MATERIALS: Map<u32> = LazyLock::new(Default::default);
static BUFFERS: Map<Buffer> = LazyLock::new(Default::default);
/// IDirect3DTexture2 objects by their surface (one each), and the surface of each
static TEXTURES: LazyLock<Mutex<(HashMap<u32, u32>, HashMap<u32, u32>)>> =
    LazyLock::new(Default::default);

/// The IDirect3DTexture2 of a texture surface (IDirectDrawSurface4::QueryInterface).
pub fn texture_of(surface: u32) -> u32 {
    let mut t = lock(&TEXTURES);
    if let Some(&obj) = t.0.get(&surface) {
        return obj;
    }
    let obj = com_new(TEXTURE2, 0);
    t.0.insert(surface, obj);
    t.1.insert(obj, surface);
    obj
}

/// The surface of a texture object or handle (0: none).
fn surface_of(texture: u32) -> u32 {
    lock(&TEXTURES).1.get(&texture).copied().unwrap_or(0)
}

/// A surface was released: its texture object and GL texture go.
pub fn surface_gone(surface: u32) {
    {
        let mut t = lock(&TEXTURES);
        if let Some(obj) = t.0.remove(&surface) {
            t.1.remove(&obj);
        }
    }
    if SIDE.with_borrow_mut(|s| s.forget(surface)) {
        send(Cmd::Gone(surface));
    }
}

/// This thread draws no more (`window::close_here`): its drawing thread ends, or what its
/// `Render` made goes, while its context is still there. The contexts share textures, buffers
/// and programs, so these do not go with it: a game that draws its loading screen on a thread
/// of its own left a framebuffer (with anti-aliasing 100 MB) behind at every level.
pub fn thread_gone() {
    if BESIDE.get() {
        now(close_context);
        BESIDE.set(false);
        if let Some(w) = SIDE.take().worker {
            w.close();
        }
        return;
    }
    SIDE.take();
    if let Some(r) = RENDER.take() {
        with_gl(|gl| r.delete(gl));
    }
}

/// The drawing thread gives its context back, without what was made with it.
fn close_context() {
    #[cfg(all(test, windows))]
    if tests::gl::current().is_some() {
        return thread_gone();
    }
    // (calls `thread_gone`)
    super::window::close_here();
}

// ---- IDirect3DTexture2, IDirect3DMaterial3, IDirect3DLight ----------------------------------------

/// GetHandle(device, &handle): the texture object itself.
fn tex_get_handle(c: &mut Cpu) -> u32 {
    mem().wr32(arg(c, 2), arg(c, 0));
    OK
}

/// Load(source texture): its surface's pixels into ours.
fn tex_load(c: &mut Cpu) -> u32 {
    let (dst, src) = (surface_of(arg(c, 0)), surface_of(arg(c, 1)));
    if ddraw::load(dst, src) {
        OK
    } else {
        log!("warn: IDirect3DTexture2::Load {src:#x} -> {dst:#x}: not the same size");
        DDERR_INVALIDPARAMS
    }
}

fn tex_query_interface(c: &mut Cpu) -> u32 {
    let (this, id, out) = (arg(c, 0), mem().rd32(arg(c, 1)), arg(c, 2));
    match id {
        IID_TEXTURE2 | IID_TEXTURE => {
            mem().wr32(out, this);
            OK
        }
        // a surface interface: the surface itself
        0x6c14_db81 | 0x5780_5885 | 0xda04_4e00 | 0x0b2b_8630 => {
            mem().wr32(out, surface_of(this));
            OK
        }
        _ => query_none(c),
    }
}

static TEXTURE2: &[Import] = &[
    ("IDirect3DTexture2::QueryInterface", 3, tex_query_interface),
    ("IDirect3DTexture2::AddRef", 1, add_ref),
    ("IDirect3DTexture2::Release", 1, release),
    ("IDirect3DTexture2::GetHandle", 3, tex_get_handle),
    ("IDirect3DTexture2::PaletteChanged", 3, ok),
    ("IDirect3DTexture2::Load", 2, tex_load),
];

/// D3DMATERIAL's diffuse colour (4 floats at +4) as ARGB.
fn mat_set_material(c: &mut Cpu) -> u32 {
    let (this, p) = (arg(c, 0), arg(c, 1));
    let m = mem();
    let ch = |k: u32| (f32::from_bits(m.rd32(p + 4 + 4 * k)).clamp(0.0, 1.0) * 255.0).round() as u32;
    let argb = ch(3) << 24 | ch(0) << 16 | ch(1) << 8 | ch(2);
    lock(&MATERIALS).insert(this, argb);
    OK
}

fn mat_get_material(c: &mut Cpu) -> u32 {
    let (this, p) = (arg(c, 0), arg(c, 1));
    let argb = lock(&MATERIALS).get(&this).copied().unwrap_or(0);
    let m = mem();
    let size = m.rd32(p).clamp(8, 80);
    m.slice(p + 4, size as usize - 4).fill(0);
    for (k, s) in [16, 8, 0, 24].into_iter().enumerate() {
        m.wr32(p + 4 + 4 * k as u32, ((argb >> s & 0xff) as f32 / 255.0).to_bits());
    }
    OK
}

/// GetHandle(device, &handle): the material object itself.
fn mat_get_handle(c: &mut Cpu) -> u32 {
    mem().wr32(arg(c, 2), arg(c, 0));
    OK
}

static MATERIAL3: &[Import] = &[
    ("IDirect3DMaterial3::QueryInterface", 3, query_none),
    ("IDirect3DMaterial3::AddRef", 1, add_ref),
    ("IDirect3DMaterial3::Release", 1, release),
    ("IDirect3DMaterial3::SetMaterial", 2, mat_set_material),
    ("IDirect3DMaterial3::GetMaterial", 2, mat_get_material),
    ("IDirect3DMaterial3::GetHandle", 3, mat_get_handle),
];

static LIGHT: &[Import] = &[
    ("IDirect3DLight::QueryInterface", 3, query_none),
    ("IDirect3DLight::AddRef", 1, add_ref),
    ("IDirect3DLight::Release", 1, release),
    ("IDirect3DLight::Initialize", 2, ok),
    ("IDirect3DLight::SetLight", 2, ok),
    ("IDirect3DLight::GetLight", 2, unsupported),
];

// ---- IDirect3DViewport3 -------------------------------------------------------------------------

/// SetViewport(D3DVIEWPORT*) and SetViewport2(D3DVIEWPORT2*): x, y, width, height at +4.
fn vp_set_viewport(c: &mut Cpu) -> u32 {
    let (this, p) = (arg(c, 0), arg(c, 1));
    let m = mem();
    let rect = [4, 8, 12, 16].map(|o| m.rd32(p + o));
    d3d_log!("viewport {this:#x}: {rect:?}");
    let mut dev = device();
    if let Some(v) = lock(&VIEWPORTS).get_mut(&this) {
        v.rect = rect;
    }
    if dev.state.viewport_obj == this {
        dev.state.viewport = rect;
    }
    OK
}

/// GetViewport(D3DVIEWPORT*): scale and maximum as Direct3D derives them.
fn vp_get_viewport(c: &mut Cpu) -> u32 {
    let (this, p) = (arg(c, 0), arg(c, 1));
    let [x, y, w, h] = lock(&VIEWPORTS).get(&this).map_or([0; 4], |v| v.rect);
    let m = mem();
    let f = |v: f32| v.to_bits();
    for (k, v) in [
        x,
        y,
        w,
        h,
        f(w as f32 / 2.0),
        f(h as f32 / 2.0),
        f(1.0),
        f(1.0),
        f(0.0),
        f(1.0),
    ]
    .into_iter()
    .enumerate()
    {
        m.wr32(p + 4 + 4 * k as u32, v);
    }
    OK
}

/// GetViewport2(D3DVIEWPORT2*): the clip volume of a projection to -1...1.
fn vp_get_viewport2(c: &mut Cpu) -> u32 {
    let (this, p) = (arg(c, 0), arg(c, 1));
    let [x, y, w, h] = lock(&VIEWPORTS).get(&this).map_or([0; 4], |v| v.rect);
    let m = mem();
    let f = |v: f32| v.to_bits();
    for (k, v) in [x, y, w, h, f(-1.0), f(1.0), f(2.0), f(2.0), f(0.0), f(1.0)]
        .into_iter()
        .enumerate()
    {
        m.wr32(p + 4 + 4 * k as u32, v);
    }
    OK
}

fn vp_set_background(c: &mut Cpu) -> u32 {
    if let Some(v) = lock(&VIEWPORTS).get_mut(&arg(c, 0)) {
        v.background = arg(c, 1);
    }
    OK
}

fn vp_get_background(c: &mut Cpu) -> u32 {
    let b = lock(&VIEWPORTS).get(&arg(c, 0)).map_or(0, |v| v.background);
    mem().wr32(arg(c, 1), b);
    if arg(c, 2) != 0 {
        mem().wr32(arg(c, 2), (b != 0) as u32);
    }
    OK
}

/// The D3DRECTs (x1, y1, x2, y2) at `p`.
fn rects(n: u32, p: u32) -> Vec<[i32; 4]> {
    let m = mem();
    (0..n)
        .map(|k| p + 16 * k)
        .map(|r| [0, 4, 8, 12].map(|o| m.rd32(r + o) as i32))
        .collect()
}

/// Clear(count, rects, flags): the colour of the background material, depth 1.
fn vp_clear(c: &mut Cpu) -> u32 {
    let (this, n, p, flags) = (arg(c, 0), arg(c, 1), arg(c, 2), arg(c, 3));
    let bg = lock(&VIEWPORTS).get(&this).map_or(0, |v| v.background);
    let color = lock(&MATERIALS).get(&bg).copied().unwrap_or(0);
    clear(this, &rects(n, p), flags, color, 1.0);
    OK
}

/// Clear2(count, rects, flags, colour, z, stencil)
fn vp_clear2(c: &mut Cpu) -> u32 {
    let (this, n, p, flags, color) = (arg(c, 0), arg(c, 1), arg(c, 2), arg(c, 3), arg(c, 4));
    clear(this, &rects(n, p), flags, color, f32::from_bits(arg(c, 5)));
    OK
}

fn clear(vp: u32, rects: &[[i32; 4]], flags: u32, color: u32, z: f32) {
    let rect = lock(&VIEWPORTS).get(&vp).map_or([0, 0, 640, 480], |v| v.rect);
    d3d_log!("Clear {vp:#x} {rects:?} flags {flags:#x} colour {color:#010x} z {z}");
    VIEW.set(None);
    let target = device().state.target;
    clear_target(target, rect, rects.to_vec(), flags, color, z);
}

static VIEWPORT3: &[Import] = &[
    ("IDirect3DViewport3::QueryInterface", 3, query_none),
    ("IDirect3DViewport3::AddRef", 1, add_ref),
    ("IDirect3DViewport3::Release", 1, release),
    ("IDirect3DViewport3::Initialize", 2, ok),
    ("IDirect3DViewport3::GetViewport", 2, vp_get_viewport),
    ("IDirect3DViewport3::SetViewport", 2, vp_set_viewport),
    ("IDirect3DViewport3::TransformVertices", 5, unsupported),
    ("IDirect3DViewport3::LightElements", 3, unsupported),
    ("IDirect3DViewport3::SetBackground", 2, vp_set_background),
    ("IDirect3DViewport3::GetBackground", 3, vp_get_background),
    ("IDirect3DViewport3::SetBackgroundDepth", 2, ok),
    ("IDirect3DViewport3::GetBackgroundDepth", 3, unsupported),
    ("IDirect3DViewport3::Clear", 4, vp_clear),
    ("IDirect3DViewport3::AddLight", 2, ok),
    ("IDirect3DViewport3::DeleteLight", 2, ok),
    ("IDirect3DViewport3::NextLight", 4, unsupported),
    ("IDirect3DViewport3::GetViewport2", 2, vp_get_viewport2),
    ("IDirect3DViewport3::SetViewport2", 2, vp_set_viewport),
    ("IDirect3DViewport3::SetBackgroundDepth2", 2, ok),
    ("IDirect3DViewport3::GetBackgroundDepth2", 3, unsupported),
    ("IDirect3DViewport3::Clear2", 7, vp_clear2),
];

// ---- IDirect3DVertexBuffer ----------------------------------------------------------------------

/// Lock(flags, &data, &size)
fn vb_lock(c: &mut Cpu) -> u32 {
    let (this, data, size) = (arg(c, 0), arg(c, 2), arg(c, 3));
    let b = lock(&BUFFERS);
    let Some(b) = b.get(&this) else {
        return DDERR_INVALIDPARAMS;
    };
    mem().wr32(data, b.data);
    if size != 0 {
        mem().wr32(size, Layout::fvf(b.fvf, 0).stride * b.n);
    }
    OK
}

/// GetVertexBufferDesc(D3DVERTEXBUFFERDESC*)
fn vb_get_desc(c: &mut Cpu) -> u32 {
    let (this, p) = (arg(c, 0), arg(c, 1));
    let b = lock(&BUFFERS);
    let Some(b) = b.get(&this) else {
        return DDERR_INVALIDPARAMS;
    };
    let m = mem();
    m.wr32(p + 4, 0);
    m.wr32(p + 8, b.fvf);
    m.wr32(p + 12, b.n);
    OK
}

fn vb_release(c: &mut Cpu) -> u32 {
    if let Some(b) = lock(&BUFFERS).remove(&arg(c, 0)) {
        free(b.data);
    }
    0
}

static VERTEX_BUFFER: &[Import] = &[
    ("IDirect3DVertexBuffer::QueryInterface", 3, query_none),
    ("IDirect3DVertexBuffer::AddRef", 1, add_ref),
    ("IDirect3DVertexBuffer::Release", 1, vb_release),
    ("IDirect3DVertexBuffer::Lock", 4, vb_lock),
    ("IDirect3DVertexBuffer::Unlock", 1, ok),
    ("IDirect3DVertexBuffer::ProcessVertices", 8, unsupported),
    ("IDirect3DVertexBuffer::GetVertexBufferDesc", 2, vb_get_desc),
    ("IDirect3DVertexBuffer::Optimize", 3, ok),
    // IDirect3DVertexBuffer7 has the same methods and this one more
    ("IDirect3DVertexBuffer7::ProcessVerticesStrided", 8, unsupported),
];

// ---- IDirect3DDevice3 -----------------------------------------------------------------------------

fn dev_get_caps(c: &mut Cpu) -> u32 {
    for k in [1, 2] {
        if arg(c, k) != 0 {
            device_desc(arg(c, k));
        }
    }
    OK
}

/// EnumTextureFormats(callback, context): callback(DDPIXELFORMAT*, context); 16-bit 555, 565,
/// 1555, 4444, 32-bit 8888 and optionally DXT1/3/5.
fn dev_enum_texture_formats(c: &mut Cpu) -> u32 {
    let (cb, ctx) = (arg(c, 1), arg(c, 2));
    let pf = alloc(32);
    let formats = [
        (16, ddraw::RGB555),
        (16, ddraw::RGB565),
        (16, [0x41, 0x7c00, 0x03e0, 0x001f, 0x8000]),
        (16, [0x41, 0x0f00, 0x00f0, 0x000f, 0xf000]),
        (32, [0x41, 0xff_0000, 0xff00, 0xff, 0xff00_0000]),
    ];
    let codes = if crate::game::game().d3d_dxt_textures() {
        &[dxt::DXT1, dxt::DXT3, dxt::DXT5][..]
    } else {
        &[]
    };
    let compressed = codes.iter().map(|&code| (0, [ddraw::DDPF_FOURCC, code, 0, 0, 0]));
    for (bits, fmt) in formats.into_iter().chain(compressed) {
        ddraw::pixel_format(pf, bits, fmt);
        if guest_call(c, cb, &[pf, ctx]) == 0 {
            break;
        }
    }
    free(pf);
    OK
}

fn dev_get_direct3d(c: &mut Cpu) -> u32 {
    mem().wr32(arg(c, 1), new_d3d3());
    OK
}

fn dev_set_current_viewport(c: &mut Cpu) -> u32 {
    let vp = arg(c, 1);
    let mut dev = device();
    dev.state.viewport_obj = vp;
    if let Some(v) = lock(&VIEWPORTS).get(&vp) {
        dev.state.viewport = v.rect;
    }
    OK
}

fn dev_get_current_viewport(c: &mut Cpu) -> u32 {
    let vp = device().state.viewport_obj;
    mem().wr32(arg(c, 1), vp);
    OK
}

fn dev_next_viewport(c: &mut Cpu) -> u32 {
    let vp = device().state.viewport_obj;
    mem().wr32(arg(c, 2), vp);
    OK
}

fn dev_get_render_target(c: &mut Cpu) -> u32 {
    let t = device().state.target;
    mem().wr32(arg(c, 1), t);
    OK
}

fn dev_set_render_target(c: &mut Cpu) -> u32 {
    flush_all();
    device().state.target = arg(c, 1);
    OK
}

fn dev_validate_device(c: &mut Cpu) -> u32 {
    if arg(c, 1) != 0 {
        mem().wr32(arg(c, 1), 1);
    }
    OK
}

fn dev_end_scene(_: &mut Cpu) -> u32 {
    finish();
    VIEW.set(None);
    OK
}

fn dev_set_render_state(c: &mut Cpu) -> u32 {
    let (k, v) = (arg(c, 1) as usize, arg(c, 2));
    let mut dev = device();
    // (the legacy texture states are more than their own number)
    if dev.state.rs.get(k) != Some(&v) || State::sets_texture_stage(k) {
        dev.state.set(k, v);
    }
    OK
}

fn dev_get_render_state(c: &mut Cpu) -> u32 {
    let k = arg(c, 1) as usize;
    let v = device().state.rs.get(k).copied().unwrap_or(0);
    mem().wr32(arg(c, 2), v);
    OK
}

fn dev_get_light_state(c: &mut Cpu) -> u32 {
    mem().wr32(arg(c, 2), 0);
    OK
}

fn dev_set_texture_stage_state(c: &mut Cpu) -> u32 {
    let (stage, k, v) = (arg(c, 1) as usize, arg(c, 2) as usize, arg(c, 3));
    let mut dev = device();
    let Some(t) = dev.state.tss.get_mut(stage) else {
        return OK;
    };
    if t.get(k).is_some_and(|&s| s != v) {
        d3d_log!("stage {stage} state {k} = {v:#x}");
    }
    // ADDRESS sets both directions
    let keys = if k == TSS_ADDRESS {
        &[TSS_ADDRESS, TSS_ADDRESSU, TSS_ADDRESSV][..]
    } else {
        &[k][..]
    };
    for &k in keys {
        if let Some(s) = t.get_mut(k) {
            *s = v;
        }
    }
    OK
}

fn dev_get_texture_stage_state(c: &mut Cpu) -> u32 {
    let (stage, k) = (arg(c, 1) as usize, arg(c, 2) as usize);
    let v = device()
        .state
        .tss
        .get(stage)
        .and_then(|t| t.get(k))
        .copied()
        .unwrap_or(0);
    mem().wr32(arg(c, 3), v);
    OK
}

/// SetTexture(stage, IDirect3DTexture2)
fn dev_set_texture(c: &mut Cpu) -> u32 {
    let (stage, t) = (arg(c, 1) as usize, arg(c, 2));
    let s = surface_of(t);
    device().state.set_texture(stage, s);
    OK
}

fn dev_get_texture(c: &mut Cpu) -> u32 {
    let stage = arg(c, 1) as usize;
    let s = device().state.tex.get(stage).copied().unwrap_or(0);
    let t = if s != 0 { texture_of(s) } else { 0 };
    mem().wr32(arg(c, 2), t);
    OK
}

/// DrawPrimitive(type, FVF, vertices, count, flags)
fn dev_draw_primitive(c: &mut Cpu) -> u32 {
    let (kind, fvf, verts, n) = (arg(c, 1), arg(c, 2), arg(c, 3), arg(c, 4));
    with_seq(|seq| {
        seq.extend(0..n);
        draw(kind, &Layout::fvf(fvf, verts), n, seq)
    });
    OK
}

/// DrawIndexedPrimitive(type, FVF, vertices, vertex count, 16-bit indices, index count, flags)
fn dev_draw_indexed_primitive(c: &mut Cpu) -> u32 {
    let (kind, fvf, verts, n, idx, ni) = (
        arg(c, 1),
        arg(c, 2),
        arg(c, 3),
        arg(c, 4),
        arg(c, 5),
        arg(c, 6),
    );
    with_seq(|seq| {
        indices(seq, idx, ni, n);
        draw(kind, &Layout::fvf(fvf, verts), n, seq)
    });
    OK
}

/// `ni` 16-bit indices at `idx` below `n`, into `seq`.
fn indices(seq: &mut Vec<u32>, idx: u32, ni: u32, n: u32) {
    let m = mem();
    seq.extend(
        (0..ni)
            .map(|k| m.rd16(idx + 2 * k) as u32)
            .filter(|&i| i < n),
    );
}

/// `f` with an empty buffer for a draw's vertex order, kept from draw to draw.
fn with_seq(f: impl FnOnce(&mut Vec<u32>)) {
    thread_local! {
        static SEQ: std::cell::Cell<Vec<u32>> = const { std::cell::Cell::new(Vec::new()) };
    }
    let mut seq = SEQ.take();
    seq.clear();
    f(&mut seq);
    SEQ.set(seq);
}

/// DrawPrimitiveStrided(type, FVF, D3DDRAWPRIMITIVESTRIDEDDATA*, count, flags)
fn dev_draw_primitive_strided(c: &mut Cpu) -> u32 {
    let (kind, fvf, data, n) = (arg(c, 1), arg(c, 2), arg(c, 3), arg(c, 4));
    with_seq(|seq| {
        seq.extend(0..n);
        draw(kind, &Layout::strided(fvf, data), n, seq)
    });
    OK
}

/// DrawIndexedPrimitiveStrided(type, FVF, strided data, vertex count, indices, index count,
/// flags)
fn dev_draw_indexed_primitive_strided(c: &mut Cpu) -> u32 {
    let (kind, fvf, data, n, idx, ni) = (
        arg(c, 1),
        arg(c, 2),
        arg(c, 3),
        arg(c, 4),
        arg(c, 5),
        arg(c, 6),
    );
    with_seq(|seq| {
        indices(seq, idx, ni, n);
        draw(kind, &Layout::strided(fvf, data), n, seq)
    });
    OK
}

fn buffer(vb: u32) -> Option<(Layout, u32)> {
    lock(&BUFFERS)
        .get(&vb)
        .map(|b| (Layout::fvf(b.fvf, b.data), b.n))
}

/// DrawPrimitiveVB(type, vertex buffer, first, count, flags)
fn dev_draw_primitive_vb(c: &mut Cpu) -> u32 {
    let (kind, vb, first, n) = (arg(c, 1), arg(c, 2), arg(c, 3), arg(c, 4));
    let Some((layout, total)) = buffer(vb) else {
        return DDERR_INVALIDPARAMS;
    };
    with_seq(|seq| {
        seq.extend(first.min(total)..first.saturating_add(n).min(total));
        draw(kind, &layout, total, seq)
    });
    OK
}

/// DrawIndexedPrimitiveVB(type, vertex buffer, indices, index count, flags)
fn dev_draw_indexed_primitive_vb(c: &mut Cpu) -> u32 {
    let (kind, vb, idx, ni) = (arg(c, 1), arg(c, 2), arg(c, 3), arg(c, 4));
    let Some((layout, total)) = buffer(vb) else {
        return DDERR_INVALIDPARAMS;
    };
    with_seq(|seq| {
        indices(seq, idx, ni, total);
        draw(kind, &layout, total, seq)
    });
    OK
}

static DEVICE3: &[Import] = &[
    ("IDirect3DDevice3::QueryInterface", 3, query_none),
    ("IDirect3DDevice3::AddRef", 1, add_ref),
    ("IDirect3DDevice3::Release", 1, release),
    ("IDirect3DDevice3::GetCaps", 3, dev_get_caps),
    ("IDirect3DDevice3::GetStats", 2, unsupported),
    ("IDirect3DDevice3::AddViewport", 2, ok),
    ("IDirect3DDevice3::DeleteViewport", 2, ok),
    ("IDirect3DDevice3::NextViewport", 4, dev_next_viewport),
    (
        "IDirect3DDevice3::EnumTextureFormats",
        3,
        dev_enum_texture_formats,
    ),
    ("IDirect3DDevice3::BeginScene", 1, ok),
    ("IDirect3DDevice3::EndScene", 1, dev_end_scene),
    ("IDirect3DDevice3::GetDirect3D", 2, dev_get_direct3d),
    (
        "IDirect3DDevice3::SetCurrentViewport",
        2,
        dev_set_current_viewport,
    ),
    (
        "IDirect3DDevice3::GetCurrentViewport",
        2,
        dev_get_current_viewport,
    ),
    ("IDirect3DDevice3::SetRenderTarget", 3, dev_set_render_target),
    ("IDirect3DDevice3::GetRenderTarget", 2, dev_get_render_target),
    ("IDirect3DDevice3::Begin", 4, unsupported),
    ("IDirect3DDevice3::BeginIndexed", 6, unsupported),
    ("IDirect3DDevice3::Vertex", 2, unsupported),
    ("IDirect3DDevice3::Index", 2, unsupported),
    ("IDirect3DDevice3::End", 2, unsupported),
    ("IDirect3DDevice3::GetRenderState", 3, dev_get_render_state),
    ("IDirect3DDevice3::SetRenderState", 3, dev_set_render_state),
    ("IDirect3DDevice3::GetLightState", 3, dev_get_light_state),
    ("IDirect3DDevice3::SetLightState", 3, ok),
    ("IDirect3DDevice3::SetTransform", 3, ok),
    ("IDirect3DDevice3::GetTransform", 3, unsupported),
    ("IDirect3DDevice3::MultiplyTransform", 3, unsupported),
    ("IDirect3DDevice3::DrawPrimitive", 6, dev_draw_primitive),
    (
        "IDirect3DDevice3::DrawIndexedPrimitive",
        8,
        dev_draw_indexed_primitive,
    ),
    ("IDirect3DDevice3::SetClipStatus", 2, ok),
    ("IDirect3DDevice3::GetClipStatus", 2, unsupported),
    (
        "IDirect3DDevice3::DrawPrimitiveStrided",
        6,
        dev_draw_primitive_strided,
    ),
    (
        "IDirect3DDevice3::DrawIndexedPrimitiveStrided",
        8,
        dev_draw_indexed_primitive_strided,
    ),
    ("IDirect3DDevice3::DrawPrimitiveVB", 6, dev_draw_primitive_vb),
    (
        "IDirect3DDevice3::DrawIndexedPrimitiveVB",
        6,
        dev_draw_indexed_primitive_vb,
    ),
    ("IDirect3DDevice3::ComputeSphereVisibility", 6, unsupported),
    ("IDirect3DDevice3::GetTexture", 3, dev_get_texture),
    ("IDirect3DDevice3::SetTexture", 3, dev_set_texture),
    (
        "IDirect3DDevice3::GetTextureStageState",
        4,
        dev_get_texture_stage_state,
    ),
    (
        "IDirect3DDevice3::SetTextureStageState",
        4,
        dev_set_texture_stage_state,
    ),
    ("IDirect3DDevice3::ValidateDevice", 2, dev_validate_device),
];

// ---- Direct3D 7 ---------------------------------------------------------------------------------
//
// IDirect3D7 (from IDirectDraw7::QueryInterface) and IDirect3DDevice7: the same device without
// the objects around it. Viewport, material and lights are the device's own state, a texture
// is its surface (IDirectDrawSurface7), and the transforms are set here. Untransformed
// vertices are transformed on the CPU into the same pre-transformed vertices (`Fixed::place`).

/// IID_IDirect3D7 {F5049E77-4861-11D2-A407-00A0C90629A8}
pub const IID_D3D7: u32 = 0xf504_9e77;

pub fn new_d3d7() -> u32 {
    com_new(D3D7, 0)
}

const IDENTITY: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

/// a * b for Direct3D's row vectors (a is applied first)
fn mat_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut o = [0.0; 16];
    for r in 0..4 {
        for c in 0..4 {
            o[4 * r + c] = (0..4).map(|k| a[4 * r + k] * b[4 * k + c]).sum();
        }
    }
    o
}

fn read_matrix(p: u32) -> [f32; 16] {
    let m = mem();
    std::array::from_fn(|k| f32::from_bits(m.rd32(p + 4 * k as u32)))
}

/// The fixed-function vertex pipeline's state (Direct3D 7's device): the transforms by their
/// D3DTRANSFORMSTATETYPE, the viewport's depth range, the material and the lights.
struct Fixed {
    world: [f32; 16],
    view: [f32; 16],
    proj: [f32; 16],
    /// D3DTRANSFORMSTATE_TEXTURE0...7
    texture: [[f32; 16]; 8],
    /// the viewport's nearest and farthest depth
    z: (f32, f32),
    /// D3DMATERIAL7: diffuse, ambient, specular, emissive (RGBA each), power
    material: [f32; 17],
    /// D3DLIGHT7 by index (26 words) and whether each is enabled
    lights: HashMap<u32, ([u32; 26], bool)>,
}

impl Fixed {
    fn matrix(&mut self, kind: u32) -> Option<&mut [f32; 16]> {
        match kind {
            1 => Some(&mut self.world),
            2 => Some(&mut self.view),
            3 => Some(&mut self.proj),
            16..=23 => Some(&mut self.texture[kind as usize - 16]),
            _ => None,
        }
    }

    fn transform(&self) -> Transform {
        Transform {
            matrix: mat_mul(&mat_mul(&self.world, &self.view), &self.proj),
            z: self.z,
        }
    }
}

#[derive(Clone, Copy)]
struct Transform {
    matrix: [f32; 16],
    z: (f32, f32),
}

impl Transform {
    /// Untransformed positions (x, y, z in `pos`) to the screen: x, y in the viewport's
    /// pixels, z in its depth range, and 1 / w. A vertex behind the eye keeps its negative w:
    /// the vertex shader multiplies by w again, so OpenGL clips the same triangle.
    fn place(&self, viewport: [u32; 4], vs: &mut [Vertex]) {
        let m = &self.matrix;
        let [vx, vy, vw, vh] = viewport.map(|v| v as f32);
        let (z0, z1) = self.z;
        for v in vs {
            let [x, y, z, _] = v.pos;
            let clip: [f32; 4] =
                std::array::from_fn(|c| x * m[c] + y * m[4 + c] + z * m[8 + c] + m[12 + c]);
            let w = if clip[3] == 0.0 { 1e-6 } else { clip[3] };
            v.pos = [
                vx + (clip[0] / w + 1.0) * vw * 0.5,
                vy + (1.0 - clip[1] / w) * vh * 0.5,
                z0 + clip[2] / w * (z1 - z0),
                1.0 / w,
            ];
        }
    }
}

impl Default for Fixed {
    fn default() -> Self {
        Self {
            world: IDENTITY,
            view: IDENTITY,
            proj: IDENTITY,
            texture: [IDENTITY; 8],
            z: (0.0, 1.0),
            material: [0.0; 17],
            lights: HashMap::new(),
        }
    }
}

/// D3DDEVICEDESC7 (236 bytes) of our one device: the hardware rasterizer, transforming on
/// the CPU (no D3DDEVCAPS_HWTRANSFORMANDLIGHT).
fn device_desc7(p: u32) {
    let mut d = [0u8; 236];
    let mut put = |at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put(0, 0x0008_2e51); // devcaps: as Direct3D 6's
    put(116, 0x500); // render bit depths 16, 32
    put(120, 0x600); // z-buffer bit depths 16, 24
    put(124, 1);
    put(128, 1);
    put(132, 2048);
    put(136, 2048);
    put(140, 2048);
    put(144, 2048);
    put(148, 16);
    for (k, v) in [-4096.0f32, -4096.0, 4096.0, 4096.0].into_iter().enumerate() {
        put(152 + 4 * k, v.to_bits());
    }
    put(176, 2); // FVF caps: 2 texture coordinate sets
    put(180, 0x00ff_ffff); // texture op caps
    put(184, 8 | 2 << 16); // blend stages, simultaneous textures
    put(188, 8); // active lights
    put(192, 1e10f32.to_bits());
    for (k, v) in HAL_GUID.into_iter().enumerate() {
        put(196 + 4 * k, v);
    }
    put(216, 0x3b); // vertex processing: texgen, material source, vertex fog, lights, local viewer
    let m = mem();
    let at = alloc(56);
    prim_caps(at);
    let tri: Vec<u8> = m.slice(at, 56).to_vec();
    free(at);
    d[4..60].copy_from_slice(&tri);
    d[60..116].copy_from_slice(&tri);
    m.slice(p, 236).copy_from_slice(&d);
}

/// EnumDevices(callback, context): callback(description, name, D3DDEVICEDESC7*, context).
fn d3d7_enum_devices(c: &mut Cpu) -> u32 {
    let (cb, ctx) = (arg(c, 1), arg(c, 2));
    static DESC: OnceLock<(u32, u32, u32)> = OnceLock::new();
    let &(desc, name, dd) = DESC.get_or_init(|| {
        let dd = alloc(236);
        device_desc7(dd);
        (
            new_cstr("Microsoft Direct3D Hardware acceleration through Direct3D HAL"),
            new_cstr("Direct3D HAL"),
            dd,
        )
    });
    guest_call(c, cb, &[desc, name, dd, ctx]);
    OK
}

/// CreateDevice(device GUID, render target surface, out)
fn d3d7_create_device(c: &mut Cpu) -> u32 {
    let (target, out) = (arg(c, 2), arg(c, 3));
    d3d_log!("CreateDevice (Direct3D 7) on surface {target:#x}");
    let info = ddraw::info(target);
    let mut dev = Device::new(target, info.as_ref().is_some_and(|i| i.has_zbuffer));
    // Direct3D 7 transform and lighting defaults.
    dev.state.rs[136] = 1; // CLIPPING
    dev.state.rs[RS_LIGHTING] = 1;
    dev.state.rs[141] = 1; // COLORVERTEX
    dev.state.rs[142] = 1; // LOCALVIEWER
    dev.state.rs[145] = 1; // DIFFUSEMATERIALSOURCE = COLOR1
    dev.state.rs[146] = 2; // SPECULARMATERIALSOURCE = COLOR2
    if let Some(i) = info {
        dev.state.viewport = [0, 0, i.w, i.h];
    }
    *device() = dev;
    mem().wr32(out, com_new(DEVICE7, 0));
    OK
}

static D3D7: &[Import] = &[
    ("IDirect3D7::QueryInterface", 3, query_none),
    ("IDirect3D7::AddRef", 1, add_ref),
    ("IDirect3D7::Release", 1, release),
    ("IDirect3D7::EnumDevices", 3, d3d7_enum_devices),
    ("IDirect3D7::CreateDevice", 4, d3d7_create_device),
    ("IDirect3D7::CreateVertexBuffer", 4, d3d_create_vertex_buffer),
    ("IDirect3D7::EnumZBufferFormats", 4, d3d_enum_zbuffer_formats),
    ("IDirect3D7::EvictManagedTextures", 1, ok),
];

fn dev7_get_caps(c: &mut Cpu) -> u32 {
    device_desc7(arg(c, 1));
    OK
}

fn dev7_get_direct3d(c: &mut Cpu) -> u32 {
    mem().wr32(arg(c, 1), new_d3d7());
    OK
}

/// Clear(count, rects, flags, colour, z, stencil): the rectangles, or the viewport without any.
fn dev7_clear(c: &mut Cpu) -> u32 {
    let (n, p, flags, color) = (arg(c, 1), arg(c, 2), arg(c, 3), arg(c, 4));
    let z = f32::from_bits(arg(c, 5));
    let (target, viewport) = {
        let dev = device();
        (dev.state.target, dev.state.viewport)
    };
    let mut rects = if p != 0 { rects(n, p) } else { Vec::new() };
    if rects.is_empty() {
        let [x, y, w, h] = viewport.map(|v| v as i32);
        rects.push([x, y, x + w, y + h]);
    }
    d3d_log!("Clear {rects:?} flags {flags:#x} colour {color:#010x} z {z}");
    VIEW.set(None);
    clear_target(target, viewport, rects, flags, color, z);
    OK
}

/// SetTransform(type, D3DMATRIX*)
fn dev7_set_transform(c: &mut Cpu) -> u32 {
    let (kind, p) = (arg(c, 1), arg(c, 2));
    let m = read_matrix(p);
    match device().fixed.matrix(kind) {
        Some(to) => *to = m,
        None => d3d_log!("SetTransform({kind}): not used"),
    }
    OK
}

fn dev7_get_transform(c: &mut Cpu) -> u32 {
    let (kind, p) = (arg(c, 1), arg(c, 2));
    let m = device().fixed.matrix(kind).map_or(IDENTITY, |m| *m);
    for (k, v) in m.into_iter().enumerate() {
        mem().wr32(p + 4 * k as u32, v.to_bits());
    }
    OK
}

/// MultiplyTransform(type, D3DMATRIX*): the given matrix first, then the one set.
fn dev7_multiply_transform(c: &mut Cpu) -> u32 {
    let (kind, p) = (arg(c, 1), arg(c, 2));
    let m = read_matrix(p);
    if let Some(to) = device().fixed.matrix(kind) {
        *to = mat_mul(&m, to);
    }
    OK
}

/// SetViewport(D3DVIEWPORT7*): x, y, width, height, nearest and farthest depth.
fn dev7_set_viewport(c: &mut Cpu) -> u32 {
    let (p, m) = (arg(c, 1), mem());
    let rect = [0, 4, 8, 12].map(|o| m.rd32(p + o));
    let z = (f32::from_bits(m.rd32(p + 16)), f32::from_bits(m.rd32(p + 20)));
    d3d_log!("SetViewport {rect:?} depth {z:?}");
    let mut dev = device();
    dev.state.viewport = rect;
    dev.fixed.z = z;
    OK
}

fn dev7_get_viewport(c: &mut Cpu) -> u32 {
    let (p, m) = (arg(c, 1), mem());
    let (rect, z) = {
        let dev = device();
        (dev.state.viewport, dev.fixed.z)
    };
    for (k, v) in rect.into_iter().enumerate() {
        m.wr32(p + 4 * k as u32, v);
    }
    m.wr32(p + 16, z.0.to_bits());
    m.wr32(p + 20, z.1.to_bits());
    OK
}

/// SetMaterial(D3DMATERIAL7*)
fn dev7_set_material(c: &mut Cpu) -> u32 {
    let p = arg(c, 1);
    let mat = std::array::from_fn(|k| f32::from_bits(mem().rd32(p + 4 * k as u32)));
    device().fixed.material = mat;
    OK
}

fn dev7_get_material(c: &mut Cpu) -> u32 {
    let p = arg(c, 1);
    let mat = device().fixed.material;
    for (k, v) in mat.into_iter().enumerate() {
        mem().wr32(p + 4 * k as u32, v.to_bits());
    }
    OK
}

/// SetLight(index, D3DLIGHT7*)
fn dev7_set_light(c: &mut Cpu) -> u32 {
    let (k, p) = (arg(c, 1), arg(c, 2));
    let light = std::array::from_fn(|w| mem().rd32(p + 4 * w as u32));
    device().fixed.lights.entry(k).or_insert(([0; 26], false)).0 = light;
    OK
}

fn dev7_get_light(c: &mut Cpu) -> u32 {
    let (k, p) = (arg(c, 1), arg(c, 2));
    let Some(light) = device().fixed.lights.get(&k).map(|l| l.0) else {
        return DDERR_INVALIDPARAMS;
    };
    for (w, v) in light.into_iter().enumerate() {
        mem().wr32(p + 4 * w as u32, v);
    }
    OK
}

/// LightEnable(index, on)
fn dev7_light_enable(c: &mut Cpu) -> u32 {
    let (k, on) = (arg(c, 1), arg(c, 2) != 0);
    device().fixed.lights.entry(k).or_insert(([0; 26], false)).1 = on;
    OK
}

fn dev7_get_light_enable(c: &mut Cpu) -> u32 {
    let k = arg(c, 1);
    let on = device().fixed.lights.get(&k).is_some_and(|l| l.1);
    mem().wr32(arg(c, 2), on as u32);
    OK
}

/// SetTexture(stage, IDirectDrawSurface7)
fn dev7_set_texture(c: &mut Cpu) -> u32 {
    let (stage, s) = (arg(c, 1) as usize, arg(c, 2));
    device().state.set_texture(stage, s);
    OK
}

fn dev7_get_texture(c: &mut Cpu) -> u32 {
    let stage = arg(c, 1) as usize;
    let s = device().state.tex.get(stage).copied().unwrap_or(0);
    mem().wr32(arg(c, 2), s);
    OK
}

/// Load(destination texture, point, source texture, rect, flags): the whole texture with its
/// levels.
fn dev7_load(c: &mut Cpu) -> u32 {
    let (dst, src) = (arg(c, 1), arg(c, 3));
    if ddraw::load(dst, src) {
        OK
    } else {
        log!("warn: IDirect3DDevice7::Load({dst:#x}, {src:#x}): the textures do not match");
        DDERR_INVALIDPARAMS
    }
}

/// DrawIndexedPrimitiveVB(type, vertex buffer, first vertex, vertex count, indices, index
/// count, flags): the indices count from the first vertex.
fn dev7_draw_indexed_primitive_vb(c: &mut Cpu) -> u32 {
    let (kind, vb, first, idx, ni) = (arg(c, 1), arg(c, 2), arg(c, 3), arg(c, 5), arg(c, 6));
    let Some((layout, total)) = buffer(vb) else {
        return DDERR_INVALIDPARAMS;
    };
    with_seq(|seq| {
        let m = mem();
        seq.extend(
            (0..ni)
                .map(|k| first + m.rd16(idx + 2 * k) as u32)
                .filter(|&i| i < total),
        );
        draw(kind, &layout, total, seq)
    });
    OK
}

/// GetInfo(id, data, size): no driver statistics (S_FALSE).
fn dev7_get_info(_: &mut Cpu) -> u32 {
    1
}

static DEVICE7: &[Import] = &[
    ("IDirect3DDevice7::QueryInterface", 3, query_none),
    ("IDirect3DDevice7::AddRef", 1, add_ref),
    ("IDirect3DDevice7::Release", 1, release),
    ("IDirect3DDevice7::GetCaps", 2, dev7_get_caps),
    ("IDirect3DDevice7::EnumTextureFormats", 3, dev_enum_texture_formats),
    ("IDirect3DDevice7::BeginScene", 1, ok),
    ("IDirect3DDevice7::EndScene", 1, dev_end_scene),
    ("IDirect3DDevice7::GetDirect3D", 2, dev7_get_direct3d),
    ("IDirect3DDevice7::SetRenderTarget", 3, dev_set_render_target),
    ("IDirect3DDevice7::GetRenderTarget", 2, dev_get_render_target),
    ("IDirect3DDevice7::Clear", 7, dev7_clear),
    ("IDirect3DDevice7::SetTransform", 3, dev7_set_transform),
    ("IDirect3DDevice7::GetTransform", 3, dev7_get_transform),
    ("IDirect3DDevice7::SetViewport", 2, dev7_set_viewport),
    ("IDirect3DDevice7::MultiplyTransform", 3, dev7_multiply_transform),
    ("IDirect3DDevice7::GetViewport", 2, dev7_get_viewport),
    ("IDirect3DDevice7::SetMaterial", 2, dev7_set_material),
    ("IDirect3DDevice7::GetMaterial", 2, dev7_get_material),
    ("IDirect3DDevice7::SetLight", 3, dev7_set_light),
    ("IDirect3DDevice7::GetLight", 3, dev7_get_light),
    ("IDirect3DDevice7::SetRenderState", 3, dev_set_render_state),
    ("IDirect3DDevice7::GetRenderState", 3, dev_get_render_state),
    ("IDirect3DDevice7::BeginStateBlock", 1, unsupported),
    ("IDirect3DDevice7::EndStateBlock", 2, unsupported),
    ("IDirect3DDevice7::PreLoad", 2, ok),
    ("IDirect3DDevice7::DrawPrimitive", 6, dev_draw_primitive),
    ("IDirect3DDevice7::DrawIndexedPrimitive", 8, dev_draw_indexed_primitive),
    ("IDirect3DDevice7::SetClipStatus", 2, ok),
    ("IDirect3DDevice7::GetClipStatus", 2, unsupported),
    ("IDirect3DDevice7::DrawPrimitiveStrided", 6, dev_draw_primitive_strided),
    (
        "IDirect3DDevice7::DrawIndexedPrimitiveStrided",
        8,
        dev_draw_indexed_primitive_strided,
    ),
    ("IDirect3DDevice7::DrawPrimitiveVB", 6, dev_draw_primitive_vb),
    (
        "IDirect3DDevice7::DrawIndexedPrimitiveVB",
        8,
        dev7_draw_indexed_primitive_vb,
    ),
    ("IDirect3DDevice7::ComputeSphereVisibility", 6, unsupported),
    ("IDirect3DDevice7::GetTexture", 3, dev7_get_texture),
    ("IDirect3DDevice7::SetTexture", 3, dev7_set_texture),
    ("IDirect3DDevice7::GetTextureStageState", 4, dev_get_texture_stage_state),
    ("IDirect3DDevice7::SetTextureStageState", 4, dev_set_texture_stage_state),
    ("IDirect3DDevice7::ValidateDevice", 2, dev_validate_device),
    ("IDirect3DDevice7::ApplyStateBlock", 2, unsupported),
    ("IDirect3DDevice7::CaptureStateBlock", 2, unsupported),
    ("IDirect3DDevice7::DeleteStateBlock", 2, unsupported),
    ("IDirect3DDevice7::CreateStateBlock", 3, unsupported),
    ("IDirect3DDevice7::Load", 6, dev7_load),
    ("IDirect3DDevice7::LightEnable", 3, dev7_light_enable),
    ("IDirect3DDevice7::GetLightEnable", 3, dev7_get_light_enable),
    ("IDirect3DDevice7::SetClipPlane", 3, ok),
    ("IDirect3DDevice7::GetClipPlane", 3, unsupported),
    ("IDirect3DDevice7::GetInfo", 4, dev7_get_info),
];

// ---- device state -------------------------------------------------------------------------------

// render states (D3DRENDERSTATETYPE)
const RS_TEXTUREHANDLE: usize = 1;
const RS_TEXTUREADDRESS: usize = 3;
const RS_ZENABLE: usize = 7;
const RS_SHADEMODE: usize = 9;
const RS_ZWRITEENABLE: usize = 14;
const RS_ALPHATESTENABLE: usize = 15;
const RS_TEXTUREMAG: usize = 17;
const RS_TEXTUREMIN: usize = 18;
const RS_SRCBLEND: usize = 19;
const RS_DESTBLEND: usize = 20;
const RS_TEXTUREMAPBLEND: usize = 21;
const RS_CULLMODE: usize = 22;
const RS_ZFUNC: usize = 23;
const RS_ALPHAREF: usize = 24;
const RS_ALPHAFUNC: usize = 25;
const RS_ALPHABLENDENABLE: usize = 27;
const RS_FOGENABLE: usize = 28;
const RS_SPECULARENABLE: usize = 29;
const RS_FOGCOLOR: usize = 34;
const RS_FOGTABLEMODE: usize = 35;
const RS_FOGTABLESTART: usize = 36;
const RS_FOGTABLEEND: usize = 37;
const RS_FOGTABLEDENSITY: usize = 38;
const RS_COLORKEYENABLE: usize = 41;
const RS_TEXTUREADDRESSU: usize = 44;
const RS_TEXTUREADDRESSV: usize = 45;
const RS_TEXTUREFACTOR: usize = 60;
/// D3DRENDERSTATE_LIGHTING (Direct3D 7): untransformed vertices are lit
const RS_LIGHTING: usize = 137;
// texture stage states (D3DTEXTURESTAGESTATETYPE)
const TSS_COLOROP: usize = 1;
const TSS_COLORARG1: usize = 2;
const TSS_COLORARG2: usize = 3;
const TSS_ALPHAOP: usize = 4;
const TSS_ALPHAARG1: usize = 5;
const TSS_ALPHAARG2: usize = 6;
// environment bump mapping: the 2x2 matrix the offsets are turned by, the luminance's scale
// and offset (floats)
const TSS_BUMPENVMAT00: usize = 7;
const TSS_BUMPENVMAT01: usize = 8;
const TSS_BUMPENVMAT10: usize = 9;
const TSS_BUMPENVMAT11: usize = 10;
const TSS_TEXCOORDINDEX: usize = 11;
const TSS_ADDRESS: usize = 12;
const TSS_BUMPENVLSCALE: usize = 22;
const TSS_BUMPENVLOFFSET: usize = 23;
// D3DTOP: offsets for the next stage's texture coordinates, and with luminance
const TOP_BUMPENVMAP: u32 = 22;
const TOP_BUMPENVMAPLUMINANCE: u32 = 23;
const TSS_ADDRESSU: usize = 13;
const TSS_ADDRESSV: usize = 14;
const TSS_MAGFILTER: usize = 16;
const TSS_MINFILTER: usize = 17;
const TSS_MIPFILTER: usize = 18;
const TSS_MAXANISOTROPY: usize = 21;
/// Our own alpha operation for the legacy D3DTBLEND_MODULATE: the texture's alpha if it has
/// one, else the diffuse colour's.
const TOP_TEXTURE_ALPHA_OR_DIFFUSE: u32 = 100;

/// The port models one active device. Its state survives a change of drawing thread,
/// but CreateDevice replaces it all, including the transforms and lights.
struct Device {
    state: Told,
    fixed: Fixed,
}

impl Device {
    fn new(target: u32, has_zbuffer: bool) -> Self {
        Self {
            state: Told::new(State::new(target, has_zbuffer)),
            fixed: Fixed::default(),
        }
    }
}

// Never nest the device lock with DirectDraw, the window/GL or guest calls. Draws
// snapshot the target, pipeline inputs and transform together before entering GL
// (which can itself query DirectDraw). For legacy object lookups take the device
// lock first, then VIEWPORTS or TEXTURES, never the reverse.
fn device() -> MutexGuard<'static, Device> {
    static DEVICE: LazyLock<Mutex<Device>> = LazyLock::new(|| Mutex::new(Device::new(0, false)));
    lock(&DEVICE)
}

/// What the device was told: render states, texture stage states, textures, viewport.
#[derive(Clone, Copy)]
struct State {
    rs: [u32; 256],
    tss: [[u32; 32]; 8],
    /// the texture surface of each stage
    tex: [u32; 8],
    /// x, y, width, height
    viewport: [u32; 4],
    viewport_obj: u32,
    target: u32,
}

/// The device's state, shared with the draw that reads it (2 KB, and hundreds of thousands of
/// draws a second), and a number that every write to it changes: two draws with the same one
/// have the same state.
#[derive(Clone)]
struct Told {
    state: Arc<State>,
    version: u64,
}

impl Told {
    fn new(state: State) -> Told {
        Told { state: Arc::new(state), version: Told::next() }
    }

    fn next() -> u64 {
        static LAST: AtomicU64 = AtomicU64::new(0);
        LAST.fetch_add(1, Ordering::Relaxed) + 1
    }
}

impl Told {
    fn set_texture(&mut self, stage: usize, surface: u32) {
        if self.tex.get(stage).is_some_and(|&s| s != surface) {
            self.tex[stage] = surface;
        }
    }
}

impl std::ops::Deref for Told {
    type Target = State;

    fn deref(&self) -> &State {
        &self.state
    }
}

impl std::ops::DerefMut for Told {
    fn deref_mut(&mut self) -> &mut State {
        self.version = Told::next();
        Arc::make_mut(&mut self.state)
    }
}

impl State {
    /// The stages whose textures a draw may sample (`Render::pipe`).
    fn stages(&self) -> impl Iterator<Item = usize> {
        let op = |stage: usize| self.tss[stage][TSS_COLOROP];
        let bump = matches!(op(1), TOP_BUMPENVMAP | TOP_BUMPENVMAPLUMINANCE) && op(2) != 1;
        let second = op(0) != 1 && op(1) != 1;
        [Some(0), second.then_some(1), (second && bump).then_some(2)].into_iter().flatten()
    }

    /// The texture coordinate sets of the two stages drawn: the second is stage 2 after a bump
    /// mapping stage.
    fn sets(&self) -> [usize; 2] {
        let bump = matches!(self.tss[1][TSS_COLOROP], TOP_BUMPENVMAP | TOP_BUMPENVMAPLUMINANCE);
        [0, if bump { 2 } else { 1 }].map(|s| (self.tss[s][TSS_TEXCOORDINDEX] & 0xffff) as usize)
    }

    /// How a stage's texture goes on beside it, as GL has it (across, down).
    fn wrap(&self, stage: usize) -> [i32; 2] {
        [TSS_ADDRESSU, TSS_ADDRESSV].map(|k| match self.tss[stage][k] {
            2 => glow::MIRRORED_REPEAT,
            3 | 4 => glow::CLAMP_TO_EDGE,
            _ => glow::REPEAT,
        } as i32)
    }

    fn new(target: u32, has_zbuffer: bool) -> State {
        let mut rs = [0; 256];
        for (k, v) in [
            (4, 1),            // texture perspective
            (RS_ZENABLE, u32::from(has_zbuffer)),
            (8, 3),            // fill solid
            (RS_SHADEMODE, 2), // Gouraud
            (RS_ZWRITEENABLE, 1),
            (16, 1),           // LASTPIXEL
            (RS_SRCBLEND, 2),  // one
            (RS_DESTBLEND, 1), // zero
            (RS_CULLMODE, 3),  // counter-clockwise
            (RS_ZFUNC, 4),     // less or equal
            (RS_ALPHAFUNC, 8), // always
            (RS_FOGTABLEEND, 1.0f32.to_bits()),
            (RS_FOGTABLEDENSITY, 1.0f32.to_bits()),
            (53, 1),        // STENCILFAIL = KEEP
            (54, 1),        // STENCILZFAIL = KEEP
            (55, 1),        // STENCILPASS = KEEP
            (56, 8),        // STENCILFUNC = ALWAYS
            (58, u32::MAX), // STENCILMASK
            (59, u32::MAX), // STENCILWRITEMASK
            (RS_TEXTUREFACTOR, 0xffff_ffff),
        ] {
            rs[k] = v;
        }
        let mut tss = [[0; 32]; 8];
        for (k, t) in tss.iter_mut().enumerate() {
            // stage 0 modulates the texture with the diffuse colour; the others are off
            t[TSS_COLOROP] = if k == 0 { 4 } else { 1 };
            t[TSS_COLORARG1] = 2;
            t[TSS_COLORARG2] = 1;
            t[TSS_ALPHAOP] = if k == 0 { 2 } else { 1 };
            t[TSS_ALPHAARG1] = 2;
            t[TSS_ALPHAARG2] = 1;
            t[TSS_TEXCOORDINDEX] = k as u32;
            t[TSS_ADDRESS] = 1;
            t[TSS_ADDRESSU] = 1;
            t[TSS_ADDRESSV] = 1;
            t[TSS_MAGFILTER] = 1;
            t[TSS_MINFILTER] = 1;
            t[TSS_MIPFILTER] = 1;
            t[TSS_MAXANISOTROPY] = 1;
        }
        State {
            rs,
            tss,
            tex: [0; 8],
            viewport: [0, 0, 640, 480],
            viewport_obj: 0,
            target,
        }
    }

    /// Is render state `k` one of DirectX 5's that set stage 0's texture states (`set`)?
    fn sets_texture_stage(k: usize) -> bool {
        matches!(
            k,
            RS_TEXTUREHANDLE
                | RS_TEXTUREADDRESS
                | RS_TEXTUREADDRESSU
                | RS_TEXTUREADDRESSV
                | RS_TEXTUREMAG
                | RS_TEXTUREMIN
                | RS_TEXTUREMAPBLEND
        )
    }

    /// SetRenderState: the legacy texture states of DirectX 5 set stage 0's, as Direct3D 6
    /// does.
    fn set(&mut self, k: usize, v: u32) {
        let Some(s) = self.rs.get_mut(k) else {
            return;
        };
        if trace() && *s != v {
            log!("render state {k} = {v:#x}");
        }
        *s = v;
        let t = &mut self.tss[0];
        match k {
            RS_TEXTUREHANDLE => self.tex[0] = surface_of(v),
            RS_TEXTUREADDRESS => (t[TSS_ADDRESSU], t[TSS_ADDRESSV]) = (v, v),
            RS_TEXTUREADDRESSU => t[TSS_ADDRESSU] = v,
            RS_TEXTUREADDRESSV => t[TSS_ADDRESSV] = v,
            // D3DFILTER: nearest, linear, then the mipmapped ones
            RS_TEXTUREMAG => t[TSS_MAGFILTER] = if v == 1 { 1 } else { 2 },
            RS_TEXTUREMIN => {
                t[TSS_MINFILTER] = if matches!(v, 1 | 3 | 4) { 1 } else { 2 };
                t[TSS_MIPFILTER] = match v {
                    3 | 5 => 2,
                    4 | 6 => 3,
                    _ => 1,
                };
            }
            RS_TEXTUREMAPBLEND => {
                // (colour op, arg1, arg2, alpha op, arg1, arg2)
                let ops = match v {
                    // decal, decal mask, copy: the texture
                    1 | 5 | 7 => [2, 2, 1, 2, 2, 1],
                    // modulate, modulate mask
                    2 | 6 => [4, 2, 0, TOP_TEXTURE_ALPHA_OR_DIFFUSE, 2, 0],
                    // decal alpha: the texture over the diffuse colour by its alpha
                    3 => [13, 2, 0, 3, 2, 0],
                    // modulate alpha
                    4 => [4, 2, 0, 4, 2, 0],
                    // add
                    8 => [7, 2, 0, 3, 2, 0],
                    _ => return,
                };
                for (k, o) in [
                    TSS_COLOROP,
                    TSS_COLORARG1,
                    TSS_COLORARG2,
                    TSS_ALPHAOP,
                    TSS_ALPHAARG1,
                    TSS_ALPHAARG2,
                ]
                .into_iter()
                .zip(ops)
                {
                    t[k] = o;
                }
            }
            _ => {}
        }
    }
}

// ---- the drawing thread -------------------------------------------------------------------------

thread_local! {
    /// what OpenGL is called with, on the thread that does it
    static RENDER: RefCell<Option<Render>> = const { RefCell::new(None) };
    /// the game's thread: what it draws with
    static SIDE: RefCell<Side> = RefCell::new(Side::default());
    /// the game's thread: its `Side` has a worker
    static BESIDE: Cell<bool> = const { Cell::new(false) };
}

/// What the game's thread has the other one do.
enum Cmd {
    /// `n` draws with the same state (their vertices: the next of the work's)
    Draws { st: Told, mode: u32, smooth: bool, n: usize },
    Clear { viewport: [u32; 4], rects: Vec<[i32; 4]>, flags: u32, color: u32, z: f32 },
    /// `stamp`: the target's pixels were filled as well, and have this one now
    Fill { info: Box<ddraw::Info>, r: [i32; 4], color: u32, stamp: Option<u32> },
    /// what was drawn into the target is not needed any more
    Discard,
    Blit { src: u32, info: Box<ddraw::Info>, dr: [i32; 4], sr: [i32; 4], key: Option<(u32, u32)> },
    /// draw what waits
    Finish,
    /// a surface was released
    Gone(u32),
    Show { stamp: u32, _underway: Option<Underway> },
    /// something the game's thread waits for (`now`)
    Call(Box<dyn FnOnce() + Send>),
}

/// A work this long is handed over: the drawing thread starts while the game goes on.
const CMDS: usize = 128;
const WORDS: usize = 64 << 10;

/// Things to do in their order, with what their draws draw.
#[derive(Default)]
struct Work {
    cmds: Vec<Cmd>,
    prims: Vec<Prims>,
    /// the draws' vertices as the game has them, and their indices into those
    words: Vec<u32>,
    seq: Vec<u32>,
    /// (the drawing thread's) the vertices to draw, and where each draw's end
    verts: Vec<Vertex>,
    ends: Vec<usize>,
}

/// What one draw draws: primitives of `kind` (D3DPRIMITIVETYPE).
struct Prims {
    kind: u32,
    /// the format of its vertices. None: they are `Vertex`s
    fvf: Option<u32>,
    /// where its vertices begin in `Work::words`, where its indices end in `Work::seq`
    words: usize,
    seq: usize,
    /// for untransformed vertices
    transform: Option<Transform>,
}

impl Work {
    fn run(&mut self) {
        let Work { cmds, prims, words, seq, verts, ends } = self;
        let (mut rest, mut at) = (&prims[..], 0);
        for cmd in cmds.drain(..) {
            match cmd {
                Cmd::Draws { st, mode, smooth, n } => {
                    let mine;
                    (mine, rest) = rest.split_at(n);
                    verts.clear();
                    ends.clear();
                    for p in mine {
                        p.vertices(&st, words, &seq[at..p.seq], verts);
                        ends.push(verts.len());
                        at = p.seq;
                    }
                    render(|r, gl| {
                        r.smooth = smooth;
                        r.draws(gl, &st, mode, verts, ends);
                    });
                }
                Cmd::Clear { viewport, rects, flags, color, z } => {
                    render(|r, gl| r.clear(gl, viewport, &rects, flags, color, z));
                }
                Cmd::Fill { info, r, color, stamp } => {
                    render(|rd, gl| {
                        rd.fill(gl, &info, r, color);
                        rd.stamp = stamp.unwrap_or(rd.stamp);
                    });
                }
                Cmd::Discard => {
                    render(|r, gl| {
                        r.flush_batch(gl);
                        r.ahead = false;
                        r.part = None;
                        r.locked = None;
                    });
                }
                Cmd::Blit { src, info, dr, sr, key } => {
                    render(|r, gl| r.blit(gl, src, &info, dr, sr, key));
                }
                Cmd::Finish => {
                    render(|r, gl| r.flush_batch(gl));
                }
                Cmd::Gone(surface) => {
                    render(|r, gl| r.forget(gl, surface));
                }
                Cmd::Show { stamp, _underway } => show_drawn(stamp),
                Cmd::Call(f) => f(),
            }
        }
        prims.clear();
        words.clear();
        seq.clear();
    }

    /// Take a draw of `seq` (indices into `n` vertices laid out as `layout`, in the game's
    /// memory).
    fn take(&mut self, kind: u32, layout: &Layout, n: u32, seq: &[u32], transform: Option<Transform>, sets: [usize; 2]) {
        let words = self.words.len();
        let seq = seq.iter().map(|&i| i.min(n - 1));
        if layout.fvf.is_some() {
            // the vertices from the first used to the last, as they are
            let (lo, hi) = seq.clone().fold((u32::MAX, 0), |(lo, hi), i| (lo.min(i), hi.max(i)));
            if lo <= hi {
                let bytes = (hi - lo + 1) as usize * layout.stride as usize;
                let from = mem().slice(layout.pos.0 + lo * layout.stride, bytes);
                let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                self.words.extend(from.chunks_exact(4).map(word));
                self.seq.extend(seq.map(|i| i - lo));
            }
        } else {
            for (k, i) in seq.enumerate() {
                self.words.extend(layout.vertex(|a| mem().rd32(a), i, sets).words());
                self.seq.push(k as u32);
            }
        }
        self.prims.push(Prims { kind, fvf: layout.fvf, words, seq: self.seq.len(), transform });
    }
}

/// Where a blit's source comes from: the surface, its colour key, whether a finer picture may
/// stand for it (`Render::blits`).
type Source = (u32, Option<(u32, u32)>, bool);

/// The game's thread's side of the drawing.
#[derive(Default)]
struct Side {
    /// None: the thread draws itself
    worker: Option<Worker<Work>>,
    /// what was not handed over yet
    work: Work,
    /// what the draws at the work's end were made with, while another may join them
    open: Option<BatchOf>,
    /// there was something to draw since `finish`
    waiting: bool,
    /// None: nothing was drawn yet
    seen: Option<Seen>,
    /// the stamps of the pixels loaded, by surface: smoothed for each way of repeating
    /// (`load_textures`), and as they are
    textures: HashMap<u32, [u32; 5]>,
    sources: HashMap<Source, u32>,
}

impl Side {
    /// Whether a draw made with `of` joins the draws before (then `Work::take` it).
    fn join(&mut self, of: BatchOf) -> bool {
        if self.open != Some(of) || self.work.words.len() >= WORDS {
            return false;
        }
        let Some(Cmd::Draws { n, .. }) = self.work.cmds.last_mut() else {
            return false;
        };
        *n += 1;
        true
    }

    /// Something is drawn into the target.
    fn drawn(&mut self) {
        self.waiting = true;
        if let Some(s) = &mut self.seen {
            s.ahead = true;
        }
    }

    /// A surface is gone: whether anything of it may be loaded.
    fn forget(&mut self, surface: u32) -> bool {
        let sources = self.sources.len();
        self.sources.retain(|k, _| k.0 != surface);
        self.textures.remove(&surface).is_some() || self.sources.len() < sources
    }
}

/// What the game's thread knows of its `Render`: as that will be when all before is done.
#[derive(Clone, Copy)]
struct Seen {
    target: u32,
    size: (u32, u32),
    phys: (u32, u32),
    wide: f64,
    samples: u32,
    ms_max: u32,
    stamp: u32,
    ahead: bool,
    shown: bool,
    open: bool,
}

impl Seen {
    /// This thread's `Render`.
    fn here() -> Option<Seen> {
        RENDER.with_borrow(|r| {
            r.as_ref().map(|r| Seen {
                target: r.target,
                size: r.size,
                phys: r.phys,
                wide: r.wide,
                samples: r.samples,
                ms_max: r.ms_max,
                stamp: r.stamp,
                ahead: r.ahead,
                shown: r.shown,
                open: r.open(),
            })
        })
    }

    /// `Render::bind` would change nothing.
    fn in_step(&self, target: u32, info: &ddraw::Info, (_, phys, samples): (f64, (u32, u32), u32)) -> bool {
        let resize = (phys != self.phys || samples != self.samples) && (self.shown || !self.ahead);
        target == self.target && self.size == (info.w, info.h) && self.stamp == info.stamp && !resize
    }
}

/// Run `f` with this thread's `Render`. None: there is none yet.
fn render<R>(f: impl FnOnce(&mut Render, &glow::Context) -> R) -> Option<R> {
    with_gl(|gl| RENDER.with_borrow_mut(|r| r.as_mut().map(|r| f(r, gl)))).flatten()
}

/// Something to do after all before it.
fn send(cmd: Cmd) {
    let full = SIDE.with_borrow_mut(|s| {
        s.open = None;
        s.waiting &= !matches!(cmd, Cmd::Finish);
        s.work.cmds.push(cmd);
        s.work.cmds.len() >= CMDS || s.work.words.len() >= WORDS
    });
    if full {
        hand_over();
    }
}

/// The drawing thread gets what was sent (without one: it is done here).
fn hand_over() {
    let own = SIDE.with_borrow_mut(|s| {
        s.open = None;
        if s.work.cmds.is_empty() {
            return None;
        }
        let work = std::mem::take(&mut s.work);
        let Some(w) = &s.worker else { return Some(work) };
        s.work = w.hand(work).unwrap_or_default();
        None
    });
    if let Some(mut work) = own {
        work.run();
        SIDE.with_borrow_mut(|s| s.work = work);
    }
}

/// Do all that was sent, then `f` on the thread that draws, and wait for it. For what moves
/// pixels between the game's memory and OpenGL. `f` must not use this file's calls for the
/// game's thread (they ask `SIDE`).
fn now<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    hand_over();
    let (r, seen) = if BESIDE.get() {
        let mut out = None;
        let (to, call) = (&mut out, CALL.get());
        let job = move || {
            CALL.set(call);
            *to = Some((f(), Seen::here()));
            #[cfg(all(test, windows))]
            tests::gl::hand_moved();
        };
        let job: Box<dyn FnOnce() + Send + '_> = Box::new(job);
        // SAFETY: only the lifetime changes. The job is over, and gone, when `wait` returns;
        // when that panics the drawing thread has ended and calls no job any more.
        let job: Box<dyn FnOnce() + Send + 'static> = unsafe { std::mem::transmute(job) };
        SIDE.with_borrow_mut(|s| {
            s.work.cmds.push(Cmd::Call(job));
            let work = std::mem::take(&mut s.work);
            let w = s.worker.as_ref().expect("BESIDE: there is a worker");
            s.work = w.hand(work).unwrap_or_default();
            w.wait();
        });
        #[cfg(all(test, windows))]
        tests::gl::take_moved();
        out.expect("the job was done")
    } else {
        let r = f();
        (r, Seen::here())
    };
    SIDE.with_borrow_mut(|s| s.seen = seen);
    r
}

// ---- vertices -----------------------------------------------------------------------------------

/// Where a vertex's parts are: (address of vertex 0, stride) for the position, colours and two
/// texture coordinate sets.
struct Layout {
    pos: (u32, u32),
    diffuse: Option<(u32, u32)>,
    specular: Option<(u32, u32)>,
    tex: [Option<(u32, u32)>; 8],
    /// pre-transformed (XYZRHW)
    rhw: bool,
    stride: u32,
    /// its format (`Layout::fvf`). None: its parts are apart (`Layout::strided`)
    fvf: Option<u32>,
}

impl Layout {
    /// Vertices of format `fvf` one after the other at `base`: XYZ[RHW], [normal],
    /// [reserved], [diffuse], [specular], texture coordinates.
    fn fvf(fvf: u32, base: u32) -> Layout {
        let rhw = fvf & 0xe == 4;
        let mut off = if rhw { 16 } else { 12 };
        if fvf & 0x10 != 0 {
            off += 12;
        }
        if fvf & 0x20 != 0 {
            off += 4;
        }
        let mut field = |present: bool, size: u32| {
            let at = present.then_some(off);
            off += size * present as u32;
            at
        };
        let diffuse = field(fvf & 0x40 != 0, 4);
        let specular = field(fvf & 0x80 != 0, 4);
        let texs = ((fvf >> 8) & 0xf).min(8);
        let mut tex = [None; 8];
        for (k, t) in tex.iter_mut().enumerate().take(texs as usize) {
            // D3DFVF_TEXCOORDSIZE: 2 floats unless the format says otherwise
            let n = match (fvf >> (16 + 2 * k)) & 3 {
                1 => 3,
                2 => 4,
                3 => 1,
                _ => 2,
            };
            *t = field(true, 4 * n);
        }
        let stride = off;
        let at = |o: Option<u32>| o.map(|o| (base + o, stride));
        Layout {
            pos: (base, stride),
            diffuse: at(diffuse),
            specular: at(specular),
            tex: tex.map(at),
            rhw,
            stride,
            fvf: Some(fvf),
        }
    }

    /// D3DDRAWPRIMITIVESTRIDEDDATA at `p`: (pointer, stride) for the position, normal,
    /// diffuse, specular and eight texture coordinate sets.
    fn strided(fvf: u32, p: u32) -> Layout {
        let m = mem();
        let part = |k: u32| (m.rd32(p + 8 * k), m.rd32(p + 8 * k + 4));
        let texs = ((fvf >> 8) & 0xf).min(8);
        let mut tex = [None; 8];
        for (k, t) in tex.iter_mut().enumerate().take(texs as usize) {
            *t = Some(part(4 + k as u32));
        }
        Layout {
            pos: part(0),
            diffuse: (fvf & 0x40 != 0).then(|| part(2)),
            specular: (fvf & 0x80 != 0).then(|| part(3)),
            tex,
            rhw: fvf & 0xe == 4,
            stride: 0,
            fvf: None,
        }
    }

    /// Vertex `i`, read with `word`, with the texture coordinates `sets`.
    fn vertex(&self, word: impl Fn(u32) -> u32, i: u32, sets: [usize; 2]) -> Vertex {
        let f = |a: u32| f32::from_bits(word(a));
        let at = |(base, stride): (u32, u32)| base + i * stride;
        let p = at(self.pos);
        let uv = |set: usize| {
            self.tex
                .get(set)
                .copied()
                .flatten()
                .map_or([0.0; 2], |t| [f(at(t)), f(at(t) + 4)])
        };
        Vertex {
            pos: [f(p), f(p + 4), f(p + 8), f(p + 12)],
            uv: [uv(sets[0]), uv(sets[1])],
            diffuse: self.diffuse.map_or(0xffff_ffff, |d| word(at(d))),
            specular: self.specular.map_or(0xff00_0000, |s| word(at(s))),
        }
    }
}

/// A vertex as we draw it: x, y, z, rhw, two texture coordinate sets, diffuse and specular
/// (ARGB words).
#[repr(C)]
#[derive(Clone, Copy)]
struct Vertex {
    pos: [f32; 4],
    uv: [[f32; 2]; 2],
    diffuse: u32,
    specular: u32,
}

impl Vertex {
    /// As the words of a format of its own (`Prims::fvf` None).
    fn words(&self) -> [u32; 10] {
        let [[u0, v0], [u1, v1]] = self.uv;
        let [x, y, z, w] = self.pos;
        let f = [x, y, z, w, u0, v0, u1, v1].map(f32::to_bits);
        std::array::from_fn(|k| match k {
            8 => self.diffuse,
            9 => self.specular,
            _ => f[k],
        })
    }

    fn of_words(w: &[u32]) -> Vertex {
        let f = |k: usize| f32::from_bits(w[k]);
        Vertex {
            pos: [f(0), f(1), f(2), f(3)],
            uv: [[f(4), f(5)], [f(6), f(7)]],
            diffuse: w[8],
            specular: w[9],
        }
    }
}

/// Draw `seq` (indices into `n` vertices laid out as `layout`) as primitives of `kind`
/// (D3DPRIMITIVETYPE): they are copied out of the game's memory, the rest is the drawing
/// thread's (`Prims::vertices`).
fn draw(kind: u32, layout: &Layout, n: u32, seq: &[u32]) {
    let (mode, least) = match kind {
        1 => (glow::POINTS, 1),
        2 | 3 => (glow::LINES, 2),
        4..=6 => (glow::TRIANGLES, 3),
        _ => {
            log!("warn: Direct3D: primitive type {kind} is not supported");
            return;
        }
    };
    if seq.len() < least || n == 0 {
        return;
    }
    let (version, sets, transform, lit) = {
        let dev = device();
        let st = &dev.state;
        let lit = !layout.rhw && st.rs[RS_LIGHTING] != 0;
        (st.version, st.sets(), (!layout.rhw).then(|| dev.fixed.transform()), lit)
    };
    if lit {
        static SAID: OnceLock<()> = OnceLock::new();
        if SAID.set(()).is_ok() {
            log!("warn: Direct3D: lights are not computed yet (vertices keep their colour)");
        }
    }
    let of = BatchOf { version, mode, stamp: ddraw::last_stamp() };
    // (`VIEW`: no new scene since, which may have another size)
    let scene = VIEW.get().is_some();
    let joined = SIDE.with_borrow_mut(|s| {
        let joined = scene && s.join(of);
        if joined {
            s.work.take(kind, layout, n, seq, transform, sets);
        }
        joined
    });
    if joined {
        return;
    }
    let st = device().state.clone();
    if !bound(st.target) {
        return;
    }
    let smooth = smooth_dxt1();
    load_textures(&st, smooth);
    SIDE.with_borrow_mut(|s| {
        s.work.take(kind, layout, n, seq, transform, sets);
        s.drawn();
    });
    send(Cmd::Draws { st, mode, smooth, n: 1 });
    SIDE.with_borrow_mut(|s| s.open = (!s.work.cmds.is_empty()).then_some(of));
}

impl Prims {
    /// The vertices to draw, added to `vs`: lists of points, lines or triangles. Strips and fans
    /// become lists, so that flat shading takes the colour of each triangle's first vertex, as
    /// Direct3D does.
    fn vertices(&self, st: &State, words: &[u32], seq: &[u32], vs: &mut Vec<Vertex>) {
        let from = vs.len();
        let words = &words[self.words..];
        match self.fvf {
            Some(fvf) => {
                let (layout, sets) = (Layout::fvf(fvf, 0), st.sets());
                let word = |at: u32| words[at as usize / 4];
                self.list(seq, vs, |i| layout.vertex(word, i, sets));
            }
            None => self.list(seq, vs, |i| Vertex::of_words(&words[10 * i as usize..][..10])),
        }
        let vs = &mut vs[from..];
        if let Some(transform) = &self.transform {
            transform.place(st.viewport, vs);
        } else {
            static SHIFT: OnceLock<f32> = OnceLock::new();
            // (no game in the tests)
            let shift = *SHIFT.get_or_init(|| {
                if cfg!(test) { 0.0 } else { crate::game::game().d3d_pixel_shift() }
            });
            if shift != 0.0 {
                for v in vs.iter_mut() {
                    v.pos[0] -= shift;
                    v.pos[1] -= shift;
                }
            }
        }
        if trace() {
            self.log(st, vs);
        }
        // flat shading: each primitive takes its first vertex's colours
        if st.rs[RS_SHADEMODE] == 1 {
            let per = match self.kind {
                1 => 1,
                2 | 3 => 2,
                _ => 3,
            };
            for p in vs.chunks_mut(per) {
                let (d, s) = (p[0].diffuse, p[0].specular);
                for v in p {
                    v.diffuse = d;
                    v.specular = s;
                }
            }
        }
    }

    /// The vertices of the primitives one after the other, each made by `vertex`.
    fn list(&self, seq: &[u32], vs: &mut Vec<Vertex>, vertex: impl Fn(u32) -> Vertex) {
        let len = seq.len();
        match self.kind {
            1 => vs.extend(seq.iter().map(|&i| vertex(i))),
            2 => vs.extend(seq[..len - len % 2].iter().map(|&i| vertex(i))),
            3 => {
                for p in seq.windows(2) {
                    vs.extend([vertex(p[0]), vertex(p[1])]);
                }
            }
            4 => vs.extend(seq[..len - len % 3].iter().map(|&i| vertex(i))),
            5 => {
                for (k, p) in seq.windows(3).enumerate() {
                    let odd = k % 2;
                    vs.extend([vertex(p[0]), vertex(p[1 + odd]), vertex(p[2 - odd])]);
                }
            }
            _ => {
                for p in seq[1..].windows(2) {
                    vs.extend([vertex(seq[0]), vertex(p[0]), vertex(p[1])]);
                }
            }
        }
    }

    fn log(&self, st: &State, vs: &[Vertex]) {
        let st = (
            st.tex[0],
            st.tex[1],
            st.tss[0][TSS_COLOROP],
            st.tss[0][TSS_ALPHAOP],
            st.tss[1][TSS_COLOROP],
            st.rs[RS_ALPHABLENDENABLE],
            st.rs[RS_SRCBLEND],
            st.rs[RS_DESTBLEND],
        );
        log!("draw {}: {} vertices, textures/ops/blend {st:x?}", self.kind, vs.len());
        for v in vs.iter().take(3) {
            log!("  {:?} {:?} {:08x} {:08x}", v.pos, v.uv, v.diffuse, v.specular);
        }
    }
}

// ---- OpenGL -------------------------------------------------------------------------------------

/// Screen pixels to clip space, shared by both vertex shaders (so widescreen's `size.z` moves
/// both alike): `s` the screen x, y (Direct3D's, pixel centres at whole numbers) and z, `w` the
/// clip w (the vertex's depth for perspective-correct interpolation).
const PLACE: &str = r#"
uniform vec4 size;
vec4 place(vec3 s, float w) {
    // the top row at the top. A pixel whose centre is on an edge belongs to the triangle in
    // Direct3D when the edge is its left or top one; GL's rule differs (y is up there): the
    // corners go a little up and left, no centre on an edge.
    // size: the columns drawn (wider than the game's with widescreen), rows, and the columns
    // left of the game's 0
    vec2 p = (s.xy + vec2(size.z, 0.0) + 0.5 - 1.0 / 64.0) / size.xy * 2.0 - 1.0;
    return vec4(p.x, -p.y, s.z * 2.0 - 1.0, 1.0) * w;
}
"#;

/// Transformed and lit vertices (D3DTLVERTEX): w = 1 / rhw.
const VS: &str = r#"
layout(location = 0) in vec4 pos;
layout(location = 1) in vec2 t0;
layout(location = 2) in vec2 t1;
layout(location = 3) in vec4 dif;
layout(location = 4) in vec4 spe;
PER_SAMPLE out vec4 diffuse;
PER_SAMPLE out vec4 specular;
PER_SAMPLE out vec2 uv0;
PER_SAMPLE out vec2 uv1;
PER_SAMPLE out float eye;
// for `smoothed` in the fragment shader: `Enlarged::texels` out of the second coordinates
flat out ivec4 texels;
void main() {
    float w = pos.w != 0.0 ? 1.0 / pos.w : 1.0;
    gl_Position = place(pos.xyz, w);
    eye = w;
    // ARGB words: their bytes are B G R A
    diffuse = dif.bgra;
    specular = spe.bgra;
    uv0 = t0;
    uv1 = t1;
    ivec2 ends = ivec2(t1);
    texels = ivec4(ends & 2047, ends >> 11);
}
"#;

/// Two texture stages of the fixed-function pipeline: colour and alpha each from an operation
/// (D3DTOP) on two arguments (D3DTA), then specular, alpha test and fog: vertex fog (the
/// specular alpha) or table fog by the distance from the eye (w = 1 / rhw).
/// Environment bump mapping (stage 1 BUMPENVMAP, stage 2 the reflection): the second stage
/// here is Direct3D's stage 2, its texture coordinates moved by the bump map's offsets (`tex2`,
/// signed du, dv in red and green, luminance in blue) turned by `bump_mat` (00, 01, 10, 11);
/// with luminance (`bump` 2) its texture is scaled by luminance * `bump_l.x` + `bump_l.y`.
const FS: &str = r#"
uniform sampler2D tex0;
uniform sampler2D tex1;
uniform sampler2D tex2;
uniform int bump;
// the texture coordinate sets of the bump map and of the stage it moves
uniform ivec2 bump_uv;
uniform vec4 bump_mat;
uniform vec2 bump_l;
uniform ivec2 textured;
// colour-keyed textures: their transparent texels have alpha 0 and are not drawn
uniform ivec2 keyed;
uniform ivec3 color_op0;
uniform ivec3 alpha_op0;
uniform ivec3 color_op1;
uniform ivec3 alpha_op1;
uniform vec4 factor;
uniform int alpha_func;
uniform float alpha_ref;
// `Cut::Covered`: the alpha test by coverage (`coverage`)
uniform int covered;
// added to the mipmap level: `Cut::Sampled` reads the texture at every sample, so finer
uniform float finer;
// `Enlarged`: how tex0 is smoothed (0 not), and the first and last texel of the drawn rectangle
uniform int enlarged;
flat in ivec4 texels;
uniform int add_specular;
uniform int fog;
uniform vec3 fog_color;
uniform vec3 fog_table;
PER_SAMPLE in vec4 diffuse;
PER_SAMPLE in vec4 specular;
PER_SAMPLE in vec2 uv0;
PER_SAMPLE in vec2 uv1;
PER_SAMPLE in float eye;
out vec4 color;

vec4 arg(int a, vec4 t, vec4 cur) {
    int s = a & 15;
    vec4 v = s == 1 ? cur : s == 2 ? t : s == 3 ? factor : s == 4 ? specular : diffuse;
    if ((a & 0x20) != 0) v = v.aaaa;
    if ((a & 0x10) != 0) v = 1.0 - v;
    return v;
}

vec4 op(ivec3 o, vec4 t, vec4 cur) {
    vec4 a = arg(o.y, t, cur);
    vec4 b = arg(o.z, t, cur);
    switch (o.x) {
    case 1: return cur;
    case 2: return a;
    case 3: return b;
    case 4: return a * b;
    case 5: return 2.0 * a * b;
    case 6: return 4.0 * a * b;
    case 7: return a + b;
    case 8: return a + b - 0.5;
    case 9: return 2.0 * (a + b - 0.5);
    case 10: return a - b;
    case 11: return a + b - a * b;
    case 12: return mix(b, a, diffuse.a);
    case 13: return mix(b, a, t.a);
    case 14: return mix(b, a, factor.a);
    case 15: return a + b * (1.0 - t.a);
    case 16: return mix(b, a, cur.a);
    case 17: return a;
    case 18: return vec4(a.rgb + a.a * b.rgb, a.a);
    case 19: return vec4(a.rgb * b.rgb, a.a);
    case 20: return vec4((1.0 - a.a) * b.rgb + a.rgb, a.a);
    case 21: return vec4((1.0 - a.rgb) * b.rgb, a.a);
    case 24: return vec4(clamp(dot(a.rgb - 0.5, b.rgb - 0.5) * 4.0, 0.0, 1.0));
    // our own: the texture's alpha (or, without a texture alpha, the diffuse colour's): the
    // caller picks 2 or 3; never here
    default: return a;
    }
}

bool passes(float a) {
    float v = floor(a * 255.0 + 0.5);
    switch (alpha_func) {
    case 1: return false;
    case 2: return v < alpha_ref;
    case 3: return v == alpha_ref;
    case 4: return v <= alpha_ref;
    case 5: return v > alpha_ref;
    case 6: return v != alpha_ref;
    case 7: return v >= alpha_ref;
    default: return true;
    }
}

// How much of the pixel is on the inner side of the alpha test's edge (`>` or `>=`), by the
// distance of the pixel's alpha from the reference and its change from pixel to pixel.
float coverage(float a, float change) {
    float least = alpha_ref + (alpha_func == 5 ? 1.0 : 0.0);
    return clamp((a * 255.0 - least + 0.5) / max(change * 255.0, 1e-3) + 0.5, 0.0, 1.0);
}

// The weights of the four texels around a place `f` behind the second one (Catmull-Rom).
vec4 weights(float f) {
    float g = 1.0 - f;
    return 0.5 * vec4(-f * g * g, 2.0 + f * f * (3.0 * f - 5.0), 2.0 + g * g * (3.0 * g - 5.0), -g * f * f);
}

// tex0 at `uv` out of 4x4 texels, none from outside the drawn rectangle. Where alpha says what
// is drawn, each texel's colour counts by its alpha: a transparent one has any colour.
vec4 smoothed(vec2 uv) {
    vec2 p = uv * vec2(textureSize(tex0, 0)) - 0.5;
    ivec2 at = ivec2(floor(p));
    vec2 f = p - floor(p);
    vec4 wx = weights(f.x);
    vec4 wy = weights(f.y);
    vec4 sum = vec4(0.0);
    for (int y = 0; y < 4; y++) for (int x = 0; x < 4; x++) {
        vec4 t = texelFetch(tex0, clamp(at + ivec2(x, y) - 1, texels.xy, texels.zw), 0);
        if (enlarged > 1) t.rgb *= t.a;
        sum += wx[x] * wy[y] * t;
    }
    if (enlarged > 1 && sum.a > 0.0) sum.rgb /= sum.a;
    return clamp(sum, 0.0, 1.0);
}

void main() {
    vec4 cur = diffuse;
    vec4 t0 = textured.x == 0 ? vec4(1.0) : enlarged != 0 ? smoothed(uv0) : texture(tex0, uv0, finer);
    if (keyed.x != 0 && t0.a < (enlarged == 3 ? 1.0 / 255.0 : 0.5)) discard;
    if (color_op0.x != 1) {
        cur = clamp(vec4(op(color_op0, t0, cur).rgb, op(alpha_op0, t0, cur).a), 0.0, 1.0);
        if (color_op1.x != 1) {
            vec2 st = uv1;
            float lum = 1.0;
            if (bump != 0) {
                vec4 b = texture(tex2, bump_uv.x == 0 ? uv0 : uv1);
                vec2 d = b.rg * (255.0 / 128.0) - 1.0;
                st = (bump_uv.y == 0 ? uv0 : uv1)
                    + vec2(dot(d, bump_mat.xz), dot(d, bump_mat.yw));
                if (bump == 2) lum = clamp(b.b * bump_l.x + bump_l.y, 0.0, 1.0);
            }
            vec4 t1 = textured.y != 0 ? texture(tex1, st, finer) : vec4(1.0);
            t1.rgb *= lum;
            if (keyed.y != 0 && t1.a < 0.5) discard;
            vec4 a = alpha_op1.x == 1 ? cur : op(alpha_op1, t1, cur);
            cur = clamp(vec4(op(color_op1, t1, cur).rgb, a.a), 0.0, 1.0);
        }
    }
    vec4 c = cur;
    if (add_specular != 0) c.rgb = min(c.rgb + specular.rgb, 1.0);
    // (outside the branches: it looks at the pixels beside this one)
    float change = fwidth(c.a);
    if (covered != 0) {
        // GL turns the alpha into the samples drawn
        c.a = coverage(c.a, change);
        if (c.a == 0.0) discard;
    } else if (!passes(c.a)) discard;
    // fog: 1 vertex, 2 exponential, 3 exponential squared, 4 linear (start, end, density)
    float f = 1.0;
    if (fog == 1) f = specular.a;
    else if (fog == 2) f = exp(-fog_table.z * eye);
    else if (fog == 3) f = exp(-pow(fog_table.z * eye, 2.0));
    else if (fog == 4) f = (fog_table.y - eye) / (fog_table.y - fog_table.x);
    c.rgb = mix(fog_color, c.rgb, clamp(f, 0.0, 1.0));
    color = c;
}
"#;

/// A `UNIFORMS` uniform's place in a program's `loc` (its index found at compile time).
macro_rules! loc_of {
    ($loc:expr, $name:literal) => {
        $loc[const { index_of(&UNIFORMS, $name) }].as_ref()
    };
}

const UNIFORMS: [&str; 24] = [
    "size",
    "tex0",
    "tex1",
    "textured",
    "keyed",
    "color_op0",
    "alpha_op0",
    "color_op1",
    "alpha_op1",
    "factor",
    "alpha_func",
    "alpha_ref",
    "add_specular",
    "fog",
    "fog_color",
    "fog_table",
    "tex2",
    "bump",
    "bump_uv",
    "bump_mat",
    "bump_l",
    "covered",
    "finer",
    "enlarged",
];

/// Before `VS` and `FS`: the inputs at the pixel, or at each sample, which makes GL run the
/// fragment shader once a sample (needs `PER_SAMPLE_EXTENSION`, which every GL 4 driver has).
const PER_PIXEL: &str = "#define PER_SAMPLE\n";
const PER_SAMPLE: &str =
    "#extension GL_ARB_gpu_shader5 : require\n#define PER_SAMPLE sample\n";
const PER_SAMPLE_EXTENSION: &str = "GL_ARB_gpu_shader5";

/// `--smooth-cutouts=0` over it for one run.
pub static SMOOTH_CUTOUTS: super::setting::Setting =
    super::setting::Setting::new("SmoothCutouts", "SMOOTH_CUTOUTS", true);

/// How the alpha test cuts leaves, cables and fences out of their triangles. Multisampling
/// alone does nothing for them: the test is one answer for all samples of a pixel.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Cut {
    /// as Direct3D does it: whole pixels
    Hard,
    /// texture and test at each sample (`Render::sampled`)
    Sampled,
    /// where GL cannot do that: as many samples as the edge leaves of the pixel, guessed from
    /// the alpha there (`coverage` in `FS`)
    Covered,
}

/// `VS` and `FS` compiled, and the values of their uniforms.
struct Program {
    prog: glow::Program,
    loc: Vec<Option<glow::UniformLocation>>,
    sent: Option<Fs>,
}

impl Program {
    /// `kind`: `PER_PIXEL` or `PER_SAMPLE`.
    fn new(gl: &glow::Context, kind: &str) -> Program {
        let prog = super::gl::compile(gl, &format!("{kind}{PLACE}{VS}"), &format!("{kind}{FS}"));
        let loc = UNIFORMS
            .iter()
            .map(|n| unsafe { gl.get_uniform_location(prog, n) })
            .collect::<Vec<_>>();
        unsafe {
            gl.use_program(Some(prog));
            gl.uniform_1_i32(loc_of!(loc, "tex0"), 0);
            gl.uniform_1_i32(loc_of!(loc, "tex1"), 1);
            gl.uniform_1_i32(loc_of!(loc, "tex2"), 2);
        }
        Program { prog, loc, sent: None }
    }
}

/// The values of the fragment and vertex shaders' uniforms.
#[derive(Clone, Copy, PartialEq)]
struct Fs {
    size: [f32; 4],
    /// environment bump mapping: 0 none, 1 BUMPENVMAP, 2 with luminance (`FS`)
    bump: i32,
    bump_uv: [i32; 2],
    bump_mat: [f32; 4],
    bump_l: [f32; 2],
    textured: [i32; 2],
    keyed: [i32; 2],
    ops: [[i32; 3]; 4],
    factor: [f32; 4],
    alpha_func: i32,
    alpha_ref: f32,
    add_specular: i32,
    fog: i32,
    fog_color: [f32; 3],
    fog_table: [f32; 3],
    covered: i32,
    finer: f32,
    /// `Enlarged::kind`
    enlarged: i32,
}

/// 2D pictures and texts drawn texel by pixel (HUD, icons) in a framebuffer finer than the game's
/// picture: smoothed from the texels around (`smoothed` in `FS`) instead of big squares.
/// `kind`: 0 not, 1 the colours alone, 2 colours by their alpha and a hard edge, 3 colours by
/// their alpha, blended by it. `texels`: first and last column and row (x0, y0, x1, y1).
#[derive(Clone, Copy, PartialEq, Default, Debug)]
struct Enlarged {
    kind: i32,
    texels: [i32; 4],
}

impl Enlarged {
    /// Put the texels into the vertices, whose second coordinates nothing else uses: as a uniform
    /// each letter of a text would be a draw of its own.
    fn put(&self, vs: &mut [Vertex]) {
        let [x0, y0, x1, y1] = self.texels;
        for v in vs {
            v.uv[1] = [(x0 | x1 << 11) as f32, (y0 | y1 << 11) as f32];
        }
    }
}

/// The texels a textured rectangle shows, when `vs` is one (two triangles along the axes) that
/// shows each larger than a pixel of the framebuffer; `scale`: framebuffer pixels per pixel.
fn enlarged_texels(vs: &[Vertex], size: (u32, u32), scale: (f32, f32)) -> Option<[i32; 4]> {
    if vs.len() != 6 {
        return None;
    }
    let ends = |f: &dyn Fn(&Vertex) -> f32| {
        let (a, b) = vs.iter().map(f).fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(v), b.max(v)));
        let corners = vs.iter().all(|v| f(v) == a || f(v) == b);
        (corners && a < b).then_some((a, b))
    };
    let axis = |k: usize, size: u32, scale: f32| {
        let (a, b) = ends(&|v| v.pos[k])?;
        let (u, v) = ends(&|v| v.uv[0][k])?;
        // the texture runs along the axis, not across
        let start = vs.iter().find(|q| q.pos[k] == a)?.uv[0][k];
        if vs.iter().any(|q| (q.pos[k] == a) != (q.uv[0][k] == start)) {
            return None;
        }
        let (u, v) = (u * size as f32, v * size as f32);
        // (a texel not even half drawn is not meant)
        let texels = [(u + 0.5).floor() as i32, (v + 0.5).floor() as i32 - 1];
        // (11 bits: `Enlarged::put`)
        let inside = texels[0] >= 0 && texels[0] <= texels[1] && texels[1] < size.min(2048) as i32;
        (inside && (b - a) * scale > (v - u) * 1.01).then_some(texels)
    };
    let (x, y) = (axis(0, size.0, scale.0)?, axis(1, size.1, scale.1)?);
    Some([x[0], y[0], x[1], y[1]])
}

/// A texture stage's GL texture and how it is sampled: magnification and minification filter,
/// wrap s and t, anisotropy (1 none).
#[derive(Clone, Copy, PartialEq)]
struct Sampler {
    tex: glow::Texture,
    params: [i32; 5],
}

/// The state a draw depends on: drawn together when equal.
#[derive(Clone, Copy, PartialEq)]
struct Pipe {
    mode: u32,
    /// tex0, tex1 and the bump map tex2 (`FS`)
    samplers: [Option<Sampler>; 3],
    cut: Cut,
    fs: Fs,
    blend: Option<(u32, u32)>,
    depth: Option<u32>,
    depth_mask: bool,
    cull: Option<u32>,
    viewport: [u32; 4],
}

/// A texture surface as a GL texture, the stamp of the pixels it was made from, and whether
/// it has transparent texels from a colour key or alpha of its own.
struct Tex {
    tex: glow::Texture,
    stamp: u32,
    keyed: bool,
    alpha: bool,
    /// in twice the surface's columns and rows (`Game::finer_texture`)
    finer: bool,
    /// the surface's columns and rows
    size: (u32, u32),
}

/// One surface may be sampled with different address modes, even in one draw.
/// Only smoothed DXT1 needs different pixels for different repeat axes.
#[derive(Clone, Copy, PartialEq)]
enum Upload {
    Other,
    Dxt1(Option<[bool; 2]>),
}

/// A DXT1 texture's levels to smooth (`dxt::smooth_chroma`): whose they are (the surface, the
/// axes it repeats on, the stamp of its pixels) and each level's size and blocks.
struct SmoothJob {
    surface: u32,
    axes: [bool; 2],
    stamp: u32,
    levels: Vec<(u32, u32, Vec<u8>)>,
}

/// The same smoothed: each level as RGBA words.
struct Smoothed {
    surface: u32,
    axes: [bool; 2],
    stamp: u32,
    levels: Vec<(u32, u32, Vec<u32>)>,
}

/// Threads that smooth DXT1 textures while the game goes on. Smoothing takes about 50 ms a
/// megapixel, and the game loads a texture when it first draws it: ten textures first seen in
/// one picture held that picture up for 70 ms (NOLF, at a cut of a cutscene's camera). So a
/// texture is drawn from its blocks as they are at once, and its smoothed pixels replace them
/// a few pictures later (`Render::take_smoothed`).
struct Smoother {
    jobs: mpsc::Sender<SmoothJob>,
    done: mpsc::Receiver<Smoothed>,
}

impl Smoother {
    fn new() -> Smoother {
        let (jobs, todo) = mpsc::channel::<SmoothJob>();
        let (out, done) = mpsc::channel();
        let todo = Arc::new(Mutex::new(todo));
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4);
        for _ in 0..threads {
            let (todo, out) = (todo.clone(), out.clone());
            // (ends when the `Render` that sends the jobs is gone)
            let work = move || {
                loop {
                    let job = lock(&todo).recv();
                    let Ok(job) = job else { return };
                    if out.send(job.smoothed()).is_err() {
                        return;
                    }
                }
            };
            let _ = std::thread::Builder::new().name("smooth".into()).spawn(work);
        }
        Smoother { jobs, done }
    }
}

impl SmoothJob {
    fn smoothed(self) -> Smoothed {
        let level = |(w, h, blocks): &(u32, u32, Vec<u8>)| {
            let mut px = dxt::decode(blocks, *w, *h, dxt::DXT1);
            dxt::smooth_chroma(&mut px, *w as usize, *h as usize, self.axes);
            (*w, *h, px)
        };
        Smoothed {
            surface: self.surface,
            axes: self.axes,
            stamp: self.stamp,
            levels: self.levels.iter().map(level).collect(),
        }
    }
}

/// The GL side of the device: the render target's framebuffer, and the textures.
struct Render {
    target: u32,
    /// the target's size (the game's pixels) and the framebuffer's (`phys`)
    size: (u32, u32),
    phys: (u32, u32),
    /// the framebuffer's width over the target's at the same height (1: 4:3; widescreen: the
    /// game's columns in the middle, what the game draws beside them on the sides)
    wide: f64,
    /// a flip showed the picture: the framebuffer may change its size now
    shown: bool,
    fbo: glow::Framebuffer,
    /// the target's pixels at their size, between DirectDraw and the framebuffer
    low_fbo: glow::Framebuffer,
    low: glow::Texture,
    /// the picture at the framebuffer's size (drawn into, or with MSAA resolved into)
    color: glow::Texture,
    /// `color` as a framebuffer, to resolve into (with MSAA)
    resolve_fbo: glow::Framebuffer,
    depth: glow::Renderbuffer,
    /// with MSAA (the settings' "Anti-aliasing"): the multisampled colour drawn into
    ms_color: Option<glow::Renderbuffer>,
    /// samples per pixel of `fbo` (0: none, it draws into `color`), and the most GL has
    samples: u32,
    ms_max: u32,
    /// the most anisotropy GL has (1: none)
    aniso_max: f32,
    /// the stamp of the target's pixels that the colour texture holds
    stamp: u32,
    /// drawn into since the pixels were last written
    ahead: bool,
    program: Program,
    /// the same at each sample, for `Cut::Sampled`. None: GL cannot.
    sampled: Option<Program>,
    #[cfg(all(test, windows))]
    last_cut: Cut,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    textures: HashMap<u32, Vec<(Upload, Tex)>>,
    /// the setting `smooth_dxt1` as the draw was made
    smooth: bool,
    /// smooths DXT1 textures beside the game (made with the first one)
    smoother: Option<Smoother>,
    /// sources of DirectDraw blits drawn by GL (`blit`), by surface, colour key and whether
    /// a finer picture may stand for it (`blit_source`)
    blits: HashMap<(u32, Option<(u32, u32)>, bool), Tex>,
    /// the state GL is set up for (`apply`): set again only when it changes
    applied: Option<Pipe>,
    /// texture parameters set per GL texture
    params: HashMap<glow::Texture, [i32; 5]>,
    /// draws not sent to GL yet: consecutive ones with the same state are drawn as one
    batch: Option<(Pipe, Vec<Vertex>)>,
    /// the last batch's buffer, for the next (no allocation at each batch)
    spare: Vec<Vertex>,
    /// the pixels on their way between the target and GL (megabytes: kept, not allocated anew)
    moving: Vec<u32>,
    /// the rectangle locked by `lock_part`, and whether one was since the last flip
    part: Option<[i32; 4]>,
    parted: bool,
    /// the target's pixels as `lock_picture` gave them out, until the Unlock
    locked: Option<Vec<u8>>,
    /// while `ahead`: the target's pixels hold the picture as well (nothing was drawn since
    /// `lock_picture` read it)
    read: bool,
    /// the pixels the game changed in a Lock, on their way into the framebuffer
    changed: Option<glow::Texture>,
    /// draws `copy_exact`'s copies, made with the first: program, `dst`, `src`, `rows`
    copier: Option<Copier>,
}

/// What a draw's state comes from: the device's (`Told::version`), the kind of primitives, and
/// the pixels of all surfaces (`ddraw::last_stamp`: the textures' and the target's).
#[derive(Clone, Copy, PartialEq, Debug)]
struct BatchOf {
    version: u64,
    mode: u32,
    stamp: u32,
}

struct Copier {
    prog: glow::Program,
    /// without attributes: the corners come from gl_VertexID
    vao: glow::VertexArray,
    loc: [Option<glow::UniformLocation>; 3],
}

const COPY_VS: &str = r#"
void main() {
    gl_Position = vec4(vec2(gl_VertexID & 1, gl_VertexID >> 1) * 4.0 - 1.0, 0.0, 1.0);
}
"#;

/// The source pixel of each of the target's as `ddraw::copy` takes it, in whole numbers. dst,
/// src: x, y, width, height (y down); rows: the target's.
const COPY_FS: &str = r#"
uniform sampler2D tex;
uniform ivec4 dst;
uniform ivec4 src;
uniform int rows;
out vec4 color;
void main() {
    ivec2 p = ivec2(int(gl_FragCoord.x), rows - 1 - int(gl_FragCoord.y)) - dst.xy;
    ivec2 t = src.xy + p * src.zw / dst.zw;
    if (any(lessThan(t, ivec2(0))) || any(greaterThanEqual(t, textureSize(tex, 0)))) discard;
    vec4 c = texelFetch(tex, t, 0);
    if (c.a < 0.5) discard;
    color = vec4(c.rgb, 1.0);
}
"#;

thread_local! {
    /// The window's size and widescreen as a scene started: asked once a scene, not at every
    /// draw (the window's size is a system call, widescreen a lock and the clock). Taken
    /// anew at each Clear and EndScene.
    static VIEW: std::cell::Cell<Option<((u32, u32), bool)>> = const { std::cell::Cell::new(None) };
}

/// `window::with_gl`; the tests draw with a context of their own.
fn with_gl<R>(f: impl FnOnce(&glow::Context) -> R) -> Option<R> {
    #[cfg(all(test, windows))]
    if let Some(gl) = tests::gl::current() {
        return Some(f(&gl));
    }
    super::window::with_gl(f)
}

/// Whether there is OpenGL to draw with. The first time the drawing thread is made, its context
/// by the window's thread: call it before taking a lock that one may want.
fn gl_here() -> bool {
    if BESIDE.get() {
        return true;
    }
    #[cfg(all(test, windows))]
    if tests::gl::current().is_some() {
        if tests::gl::OWN_THREAD.get() {
            draw_beside(|| assert!(tests::gl::make()));
        }
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let asked = recomp::config::env("DRAW_THREAD").is_none_or(|v| v != "0");
        asked && super::window::present_thread()
    });
    if !on {
        return super::window::gl_here();
    }
    let Some(context) = super::window::take_context() else {
        return false;
    };
    draw_beside(move || super::window::use_context(context));
    true
}

/// This thread draws on a thread of its own from now on, which first gets its `context`.
fn draw_beside(context: impl FnOnce() + Send + 'static) {
    let mut context = Some(context);
    let worker = Worker::new("draw", move |w: &mut Work| {
        if let Some(f) = context.take() {
            f();
        }
        let start = super::picture_log::on().then(std::time::Instant::now);
        w.run();
        if let Some(t) = start {
            super::picture_log::drawing(t.elapsed());
        }
    });
    SIDE.with_borrow_mut(|s| s.worker = Some(worker));
    BESIDE.set(true);
}

/// Whether this thread's drawing has its thread already.
pub fn draws_beside() -> bool {
    BESIDE.get()
}

/// The settings' "Anti-aliasing", samples a pixel.
fn msaa() -> u32 {
    #[cfg(all(test, windows))]
    return tests::gl::MSAA.get();
    #[cfg(not(all(test, windows)))]
    super::glide::msaa_now()
}

/// The render target is ready to be drawn into: the framebuffer has its size and holds its
/// pixels. False without a window or a render target.
fn bound(target: u32) -> bool {
    let Some(info) = ddraw::info(target) else {
        return false;
    };
    if !gl_here() {
        return false;
    }
    let (win, wide) = VIEW.get().unwrap_or_else(|| {
        let v = (super::display::render_size(), wide_on());
        VIEW.set(Some(v));
        v
    });
    let msaa = msaa();
    let in_step = SIDE.with_borrow_mut(|s| {
        let seen = s.seen.as_mut();
        seen.is_some_and(|s| {
            let same = s.in_step(target, &info, Render::shape(&info, win, wide, msaa.min(s.ms_max)));
            s.shown &= !same;
            same
        })
    });
    if !in_step {
        now(|| {
            with_gl(|gl| {
                RENDER.with_borrow_mut(|r| {
                    r.get_or_insert_with(|| Render::new(gl)).bind(gl, target, &info, win, wide, msaa)
                })
            });
        });
    }
    true
}

fn clear_target(target: u32, viewport: [u32; 4], rects: Vec<[i32; 4]>, flags: u32, color: u32, z: f32) {
    if !bound(target) {
        return;
    }
    if flags & 1 != 0 {
        SIDE.with_borrow_mut(Side::drawn);
    }
    send(Cmd::Clear { viewport, rects, flags, color, z });
}

/// The textures a draw with `st` samples, loaded where their pixels are not in OpenGL yet.
fn load_textures(st: &Told, smooth: bool) {
    for stage in st.stages() {
        let surface = st.tex[stage];
        if surface == 0 {
            continue;
        }
        let Some(stamp) = ddraw::stamp(surface) else {
            continue;
        };
        let repeat = st.wrap(stage).map(|v| v == glow::REPEAT as i32);
        let kind = if smooth { repeat[0] as usize | (repeat[1] as usize) << 1 } else { 4 };
        if SIDE.with_borrow(|s| s.textures.get(&surface).is_some_and(|t| t[kind] == stamp)) {
            continue;
        }
        now(|| render(|r, gl| r.load(gl, surface, smooth.then_some(repeat))));
        SIDE.with_borrow_mut(|s| s.textures.entry(surface).or_default()[kind] = stamp);
    }
}

/// `Game::d3d_smooth_dxt1` (no game in the tests).
fn smooth_dxt1() -> bool {
    !cfg!(test) && crate::game::game().d3d_smooth_dxt1()
}

/// Widescreen (the settings menu): the 3D reaches beside the game's 640 columns while the game
/// says it draws a 3D view (`wide_view`); menus and screens of their own stay 4:3.
pub static WIDESCREEN: super::setting::Setting =
    super::setting::Setting::new("Widescreen", "WIDESCREEN", true);

static WIDE_UNTIL: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// The game draws a 3D view: widescreen (if it is on) for the next 250 ms.
pub fn wide_view() {
    *WIDE_UNTIL.lock().unwrap() = Some(std::time::Instant::now() + std::time::Duration::from_millis(250));
}

/// How much wider than 4:3 the picture is now (1: not wide), for the game's visibility.
pub fn wide() -> f64 {
    SIDE.with_borrow(|s| s.seen.map_or(1.0, |r| r.wide))
}

fn wide_on() -> bool {
    WIDESCREEN.get()
        && WIDE_UNTIL
            .lock()
            .unwrap()
            .is_some_and(|t| std::time::Instant::now() < t)
}

/// Write what was drawn into `surface` to its pixels (before DirectDraw reads or writes them).
pub fn flush(surface: u32) {
    if !ahead(surface) {
        return;
    }
    let Some(info) = ddraw::info(surface) else {
        return;
    };
    now(|| {
        render(|r, gl| {
            // a part locked and perhaps written already is newer than the picture
            r.put_part(gl, &info);
            r.put_changed(gl, &info);
            if !r.read {
                r.write_back(gl, &info, [0, 0, info.w as i32, info.h as i32]);
            }
            r.ahead = false;
            // the pixels changed: their new stamp is what the colour texture holds
            r.stamp = ddraw::mark_written(surface);
        });
    });
}

/// All of `surface` is about to be overwritten: what was drawn into it is not needed any more
/// (the depth buffer is).
pub fn discard(surface: u32) {
    if !ahead(surface) {
        return;
    }
    SIDE.with_borrow_mut(|s| {
        if let Some(s) = &mut s.seen {
            s.ahead = false;
            s.open = false;
        }
    });
    send(Cmd::Discard);
}

/// A DirectDraw fill of a part `r` (inside the surface) of a picture not written back, by GL.
/// False when the pixels have to be written back for it: only where they are the framebuffer's
/// and would not come back exactly.
pub fn fill(surface: u32, r: [i32; 4], color: u32) -> bool {
    if !ahead(surface) {
        return false;
    }
    let Some(info) = ddraw::info(surface) else {
        return false;
    };
    let can = SIDE.with_borrow(|s| s.seen.is_some_and(|s| exact(s.phys, s.size, &info) || s.phys != s.size));
    if can {
        send(Cmd::Fill { info: Box::new(info), r, color, stamp: None });
    }
    can
}

/// Fill `r` (the game's pixels, inside the target) of the picture being drawn with a pixel's
/// colour (0: black), over what was drawn so far. For a port's hooks: beside a view that does not
/// reach the sides, or instead of a function of the game that locks the picture to fill a part.
/// False when there is no drawn picture on the GPU, or its pixels have to be written for it.
pub fn fill_drawn(r: [i32; 4], color: u32) -> bool {
    let target = SIDE.with_borrow(|s| s.seen.map_or(0, |s| s.target));
    fill(target, r, color)
}

/// DirectDraw changed the pixels of `surface`, whose stamp was `before`: its description when the
/// framebuffer held those, so that it can be given the same change and need not load them again.
/// `whole`: nothing is left of what was there before.
fn in_step(surface: u32, before: u32, whole: bool) -> Option<(Seen, ddraw::Info)> {
    let seen = SIDE.with_borrow(|s| s.seen)?;
    if seen.target != surface || seen.ahead || !(whole || seen.stamp == before) {
        return None;
    }
    let info = ddraw::info(surface)?;
    (seen.size == (info.w, info.h)).then_some((seen, info))
}

/// DirectDraw filled `r` (inside the surface; `whole`: all of it).
pub fn repeat_fill(surface: u32, (before, after): (u32, u32), r: [i32; 4], whole: bool, color: u32) {
    let Some((seen, info)) = in_step(surface, before, whole) else {
        return;
    };
    if info.bpp != 8 && (whole || seen.phys == seen.size) {
        SIDE.with_borrow_mut(|s| s.seen = Some(Seen { stamp: after, ..seen }));
        send(Cmd::Fill { info: Box::new(info), r, color, stamp: Some(after) });
    }
}

/// DirectDraw copied `src`'s rectangle `sr` to `dr`, between surfaces of the same colour masks.
pub fn repeat_blit(
    surface: u32,
    (before, after): (u32, u32),
    src: u32,
    dr: [i32; 4],
    sr: [i32; 4],
    key: Option<(u32, u32)>,
) {
    let Some(from) = ddraw::info(src) else { return };
    let Some((seen, _)) = in_step(surface, before, false) else {
        return;
    };
    if seen.phys == seen.size && matches!(from.bpp, 16 | 32) {
        SIDE.with_borrow_mut(|s| s.sources.insert((src, key, false), from.stamp));
        now(|| {
            render(|r, gl| {
                r.copy_exact(gl, src, &from, dr, sr, key);
                r.stamp = after;
            })
        });
    }
}

/// Lock of the rectangle `r` of a picture not written back: only that part is written to the
/// pixels, the picture stays on the GPU (`unlock` puts the part back into it). Once a
/// picture and for a small part: many small reads would each wait for the GPU. False: write
/// all of it back.
pub fn lock_part(surface: u32, r: [i32; 4]) -> bool {
    if !ahead(surface) {
        return false;
    }
    let Some(info) = ddraw::info(surface) else {
        return false;
    };
    let (w, h) = (info.w as i32, info.h as i32);
    let ok = r[0] >= 0 && r[1] >= 0 && r[0] < r[2] && r[1] < r[3] && r[2] <= w && r[3] <= h;
    if !ok || (r[2] - r[0]) * (r[3] - r[1]) > w * h / 4 {
        return false;
    }
    now(|| {
        render(|rd, gl| {
            let can = !rd.parted && rd.exact(&info);
            if can {
                rd.write_back(gl, &info, r);
                rd.part = Some(r);
                rd.parted = true;
            }
            can
        })
    })
    .unwrap_or(false)
}

/// Lock of a picture not written back whose framebuffer is larger than the target: the pixels
/// get the picture, which stays on the GPU, and `unlock` puts what the game changed into it.
/// False: write it back and load it again (nothing is lost where the pixels are the same).
pub fn lock_picture(surface: u32) -> bool {
    if !ahead(surface) {
        return false;
    }
    let Some(info) = ddraw::info(surface).filter(|i| matches!(i.bpp, 16 | 32)) else {
        return false;
    };
    now(|| {
        render(|rd, gl| {
            if rd.one_to_one() {
                return false;
            }
            // a Lock within another
            rd.put_changed(gl, &info);
            if !rd.read {
                rd.write_back(gl, &info, [0, 0, info.w as i32, info.h as i32]);
                rd.read = true;
            }
            let bytes = (info.h * info.pitch) as usize;
            rd.locked = Some(mem().slice(info.pixels, bytes).to_vec());
            true
        })
    })
    .unwrap_or(false)
}

/// Unlock after `lock_part` or `lock_picture`: what was written goes into the picture. Nothing
/// without one.
pub fn unlock(surface: u32, stamp: u32) {
    let open = ahead(surface) && SIDE.with_borrow(|s| s.seen.is_some_and(|s| s.open));
    if !open {
        return;
    }
    let Some(info) = ddraw::info(surface) else {
        return;
    };
    now(|| {
        render(|r, gl| {
            r.put_part(gl, &info);
            r.put_changed(gl, &info);
            r.stamp = stamp;
        });
    });
}

fn flush_all() {
    if let Some(s) = SIDE.with_borrow(|s| s.seen) {
        flush(s.target);
    }
}

/// Draw what waits (before a flip shows the picture, and at the end of a scene).
pub fn finish() {
    if SIDE.with_borrow(|s| s.waiting) {
        send(Cmd::Finish);
        hand_over();
    }
}

/// Whether `surface` is the render target and has drawing not written to its pixels.
pub fn ahead(surface: u32) -> bool {
    surface != 0
        && SIDE.with_borrow(|s| s.seen.is_some_and(|s| s.ahead && s.target == surface))
}

static SCREEN_SET: AtomicBool = AtomicBool::new(false);

/// DirectDraw shows a picture of its own (menus, films): its size is the screen again.
pub fn shown_2d() {
    if SCREEN_SET.swap(false, Ordering::Relaxed) {
        // the last of Direct3D's pictures comes before it
        shown_wait();
        super::window::set_screen(None);
    }
}

/// A flip of the render target that was drawn into (`ahead`): show the colour texture in the
/// window. The target's pixels changed under it (the flip swaps them): it takes their new
/// stamp and keeps its colour (the pixels get the picture written when DirectDraw touches
/// them).
pub fn show(stamp: u32) {
    let size = SIDE.with_borrow_mut(|s| {
        s.seen.as_mut().map(|s| {
            s.stamp = stamp;
            s.shown = true;
            s.open = false;
            s.size
        })
    });
    let Some(size) = size else { return };
    let underway = BESIDE.get().then(Underway::new);
    // the mouse is told in the game's pixels, not the picture's
    SCREEN_SET.store(true, Ordering::Relaxed);
    super::window::set_screen(Some(size));
    send(Cmd::Show { stamp, _underway: underway });
    hand_over();
}

/// A picture on its way from `show` to the window, until dropped.
struct Underway;

/// How many pictures are on their way.
static UNDERWAY: Mutex<u32> = Mutex::new(0);
static ARRIVED: Condvar = Condvar::new();

impl Underway {
    /// Waits for the one before. Another thread's too: pictures are shown in the order of their
    /// flips.
    fn new() -> Underway {
        *none_underway() += 1;
        Underway
    }
}

impl Drop for Underway {
    fn drop(&mut self) {
        *lock(&UNDERWAY) -= 1;
        ARRIVED.notify_all();
    }
}

fn none_underway() -> MutexGuard<'static, u32> {
    let mut n = lock(&UNDERWAY);
    while *n > 0 {
        n = ARRIVED.wait(n).unwrap_or_else(|e| e.into_inner());
    }
    n
}

/// Wait until the pictures flipped so far are with the present thread (`window::present_wait`).
pub fn shown_wait() {
    drop(none_underway());
}

/// The drawing thread's part of `show`.
fn show_drawn(stamp: u32) {
    let shown = render(|r, gl| {
        r.resolve(gl);
        r.take_smoothed(gl);
        r.stamp = stamp;
        r.shown = true;
        r.parted = false;
        // the flip gave the target other pixels
        r.read = false;
        r.locked = None;
        (r.color, r.phys)
    });
    if let Some((tex, (w, h))) = shown {
        super::window::show_texture(tex, w, h, 1.0);
    }
}

/// A DirectDraw blit onto the render target while it holds drawing not written to its pixels
/// (text and HUD after the 3D): drawn by GL into the picture, instead of reading the picture
/// back, copying on the CPU and loading it again. False when the target is not ahead.
pub fn blit(dst: u32, src: u32, dr: [i32; 4], sr: [i32; 4], key: Option<(u32, u32)>) -> bool {
    if src == dst || !ahead(dst) {
        return false;
    }
    let Some(info) = ddraw::info(src).filter(|i| matches!(i.bpp, 16 | 32)) else {
        return false;
    };
    let loaded = SIDE.with_borrow_mut(|s| s.sources.insert((src, key, true), info.stamp));
    if loaded != Some(info.stamp) {
        now(|| render(|r, gl| r.blit_source(gl, src, &info, key, true)));
    }
    SIDE.with_borrow_mut(Side::drawn);
    send(Cmd::Blit { src, info: Box::new(info), dr, sr, key });
    true
}

// ---- --mem-log

/// `--mem-log`, at a flip: every 10 s what takes memory. The guest's heap (used, its end, blocks;
/// then blocks by size, the sizes that take most first), DirectDraw's surfaces (their pixels are
/// in the heap), the textures of all GL contexts (their first level as RGBA).
pub fn log_memory() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| recomp::config::env_on("MEM_LOG")) {
        return;
    }
    let mut last = lock(&LAST);
    if last.is_some_and(|t| t.elapsed().as_secs() < 10) {
        return;
    }
    *last = Some(std::time::Instant::now());
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let blocks = super::heap_blocks();
    let used = blocks.iter().map(|b| b.1 as u64).sum();
    let (lo, top) = super::heap_range();
    let mut sizes: HashMap<u32, u32> = HashMap::new();
    for (_, size) in &blocks {
        *sizes.entry(*size).or_default() += 1;
    }
    let mut sizes: Vec<_> = sizes.into_iter().collect();
    sizes.sort_by_key(|&(s, n)| std::cmp::Reverse(s as u64 * n as u64));
    let sizes: Vec<_> = sizes.iter().take(24).map(|(s, n)| format!("{s}x{n}")).collect();
    let (surfaces, pixels) = ddraw::memory();
    let (textures, texels) = now(|| with_gl(textures_of_all)).unwrap_or_default();
    let at = super::kernel32::start_time().elapsed().as_secs();
    log!(
        "memory: at {at} s: heap {:.1} MB of {:.1} in {} blocks; {surfaces} surfaces {:.1} MB; \
         {textures} GL textures {:.1} MB",
        mb(used),
        mb((top - lo) as u64),
        blocks.len(),
        mb(pixels),
        mb(texels * 4),
    );
    log!("memory:   sizes {}", sizes.join(" "));
}

/// How many textures there are, and the pixels of their first levels.
fn textures_of_all(gl: &glow::Context) -> (u32, u64) {
    let (mut n, mut pixels, mut missed) = (0, 0, 0);
    // SAFETY: plain GL queries; the binding is put back
    unsafe {
        let bound = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
        // (names are given out in order; those of deleted textures come again)
        for name in (1..).map_while(std::num::NonZeroU32::new) {
            let t = glow::NativeTexture(name);
            if !gl.is_texture(t) {
                missed += 1;
                if missed > 4096 {
                    break;
                }
                continue;
            }
            missed = 0;
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            let size = |p| gl.get_tex_level_parameter_i32(glow::TEXTURE_2D, 0, p) as u64;
            n += 1;
            pixels += size(glow::TEXTURE_WIDTH) * size(glow::TEXTURE_HEIGHT);
        }
        gl.bind_texture(glow::TEXTURE_2D, bound);
    }
    (n, pixels)
}

// ---- --readback-log

/// `--readback-log`: every 2 s how often and how much of the picture was read back from GL and
/// loaded into it, a flip, by the DirectDraw call that made it so and where the game made it (a
/// load: the last call before the drawing that needed it).
pub fn readback_log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| recomp::config::env_on("READBACK_LOG"))
}

/// A DirectDraw call: its name, its return address, its rectangle.
type Call = (&'static str, u32, Option<[i32; 4]>);

thread_local! {
    /// this thread's last DirectDraw call (only with `--readback-log`)
    pub static CALL: std::cell::Cell<Call> = const { std::cell::Cell::new(("-", 0, None)) };
}

/// Since when, flips, those shown from the GPU, and per kind and call how often and how many
/// bytes.
type Moves = (std::time::Instant, u32, u32, HashMap<(&'static str, Call), (u32, u64)>);
static MOVES: Mutex<Option<Moves>> = Mutex::new(None);

fn log_move(kind: &'static str, pixels: i32) {
    #[cfg(all(test, windows))]
    tests::gl::MOVED.with_borrow_mut(|m| m.push((kind, pixels)));
    if !readback_log() {
        return;
    }
    let mut g = lock(&MOVES);
    let m = g.get_or_insert_with(|| (std::time::Instant::now(), 0, 0, HashMap::new()));
    let e = m.3.entry((kind, CALL.get())).or_default();
    e.0 += 1;
    e.1 += pixels as u64 * 4;
}

pub fn log_flip(from_gpu: bool) {
    if !readback_log() {
        return;
    }
    let mut g = lock(&MOVES);
    let m = g.get_or_insert_with(|| (std::time::Instant::now(), 0, 0, HashMap::new()));
    m.1 += 1;
    m.2 += from_gpu as u32;
    if m.0.elapsed().as_secs() < 2 {
        return;
    }
    let (_, flips, gpu, moves) = g.take().unwrap();
    let at = super::kernel32::start_time().elapsed().as_millis();
    log!("readback: at {at} ms: {flips} flips, {gpu} from the GPU");
    let mut moves: Vec<_> = moves.into_iter().collect();
    moves.sort_by_key(|m| std::cmp::Reverse(m.1.1));
    for ((kind, (call, from, rect)), (n, bytes)) in moves {
        let per = |v: f64| v / flips as f64;
        log!(
            "readback:   {kind} {call} from {from:#x} rect {rect:?}: {:.2} and {:.2} MB a flip",
            per(n as f64),
            per(bytes as f64 / 1e6)
        );
    }
}

/// A channel of a pixel by its mask, as 0...255 (255 without a mask).
fn channel(v: u32, mask: u32) -> u32 {
    if mask == 0 {
        return 255;
    }
    let max = mask >> mask.trailing_zeros();
    ((v & mask) >> mask.trailing_zeros()) * 255 / max
}

/// A pixel `v` in a format of masks as RGBA bytes (red in the low one).
fn texel(v: u32, [flags, r, g, b, a]: [u32; 5]) -> u32 {
    let a = if flags & 1 != 0 { a } else { 0 };
    channel(v, r) | channel(v, g) << 8 | channel(v, b) << 16 | channel(v, a) << 24
}

/// 16-bit pixels of 5 or 6 bits a channel and RGBA bytes, with the very results of `channel`
/// and of `pack` but without a division, so that the compiler makes SIMD of whole rows.
#[derive(Clone, Copy)]
struct Rgb16 {
    /// for red, green, blue: the place, the largest value, and a factor and shift for * 255 / max
    channels: [(u32, u32, u32, u32); 3],
}

impl Rgb16 {
    /// None for other formats, also those with alpha.
    fn of(bpp: u32, [flags, r, g, b, a]: [u32; 5]) -> Option<Rgb16> {
        if bpp != 16 || (flags & 1 != 0 && a != 0) {
            return None;
        }
        let one = |mask: u32| {
            let shift = mask.trailing_zeros();
            match mask.checked_shr(shift)? {
                31 => Some((shift, 31, 1053, 7)),
                63 => Some((shift, 63, 4145, 10)),
                _ => None,
            }
        };
        Some(Rgb16 { channels: [one(r)?, one(g)?, one(b)?] })
    }

    fn expand(self, row: &[u8], out: &mut Vec<u32>) {
        let [r, g, b] = self.channels;
        let ch = |v: u32, (at, max, m, s): (u32, u32, u32, u32)| ((v >> at & max) * m) >> s;
        out.extend(row.chunks_exact(2).map(|p| {
            let v = u16::from_le_bytes([p[0], p[1]]) as u32;
            ch(v, r) | ch(v, g) << 8 | ch(v, b) << 16 | 0xff00_0000
        }));
    }

    fn pack(self, px: &[u32], row: &mut [u8]) {
        let [r, g, b] = self.channels;
        // (c * max + 127) / 255
        let ch = |c: u32, (at, max, ..): (u32, u32, u32, u32)| {
            let t = (c & 255) * max + 127;
            ((t + 1 + (t >> 8)) >> 8) << at
        };
        for (p, &c) in row.chunks_exact_mut(2).zip(px) {
            let v = ch(c, r) | ch(c >> 8, g) | ch(c >> 16, b);
            p.copy_from_slice(&(v as u16).to_le_bytes());
        }
    }
}

/// Pass each authored level in order, including partial chains. The caller sets
/// GL_TEXTURE_MAX_LEVEL to the last level so GL never samples missing images.
pub(super) fn dxt_levels(
    info: &ddraw::Info,
    code: u32,
    mut upload: impl FnMut(i32, u32, u32, &[u8]),
) -> (i32, bool) {
    let (mut level, mut alpha) = (0, false);
    let mut current = info;
    let mut child;
    loop {
        let (w, h) = (current.w, current.h);
        let blocks = mem().slice(current.pixels, dxt::size(w, h, code) as usize);
        alpha |= dxt::has_alpha(blocks, w, h, code);
        upload(level, w, h, blocks);
        if current.mip == 0 || (w, h) == (1, 1) {
            break;
        }
        let Some(next) = ddraw::info(current.mip) else { break };
        child = next;
        current = &child;
        level += 1;
    }
    (level, alpha)
}

/// GL takes DXT blocks as they are.
const S3TC: &str = "GL_EXT_texture_compression_s3tc";

fn upload_dxt(
    gl: &glow::Context,
    tex: glow::Texture,
    info: &ddraw::Info,
    code: u32,
    smooth: Option<[bool; 2]>,
) -> bool {
    let native = smooth.is_none() && gl.supported_extensions().contains(S3TC);
    let format = match code {
        dxt::DXT1 => glow::COMPRESSED_RGBA_S3TC_DXT1_EXT,
        dxt::DXT2 | dxt::DXT3 => glow::COMPRESSED_RGBA_S3TC_DXT3_EXT,
        _ => glow::COMPRESSED_RGBA_S3TC_DXT5_EXT,
    };
    // SAFETY: the renderer owns the current context and texture. Each slice
    // covers exactly one level, either whole compressed blocks or w*h RGBA words.
    unsafe { gl.bind_texture(glow::TEXTURE_2D, Some(tex)) };
    let (last, alpha) = dxt_levels(info, code, |level, w, h, blocks| unsafe {
        if native {
            gl.compressed_tex_image_2d(
                glow::TEXTURE_2D, level, format as i32, w as i32, h as i32,
                0, blocks.len() as i32, blocks,
            );
        } else {
            let mut px = dxt::decode(blocks, w, h, code);
            if let Some(repeat) = smooth {
                dxt::smooth_chroma(&mut px, w as usize, h as usize, repeat);
            }
            let bytes = std::slice::from_raw_parts(px.as_ptr().cast(), px.len() * 4);
            gl.tex_image_2d(
                glow::TEXTURE_2D, level, glow::RGBA8 as i32, w as i32, h as i32,
                0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(bytes)),
            );
        }
    });
    unsafe { gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, last) };
    if recomp::config::env_on("DXT_LOG") {
        let name = code.to_le_bytes().map(char::from).iter().collect::<String>();
        log!(
            "upload {name} {}x{} levels={} native={native} alpha={alpha} smooth={smooth:?}",
            info.w, info.h, last + 1
        );
    }
    alpha
}

/// A surface's pixels as RGBA bytes (in little-endian words), top or bottom row first; texels
/// inside the colour key range `key` transparent.
fn rgba(info: &ddraw::Info, bottom_first: bool, key: Option<(u32, u32)>) -> Vec<u32> {
    let mut out = Vec::new();
    rgba_into(&mut out, info, bottom_first, key);
    out
}

/// Load a picture into a texture, in twice its size where the game has it so
/// (`Game::finer_texture`): whether it had.
fn upload_finer(gl: &glow::Context, tex: glow::Texture, px: &[u32], w: u32, h: u32) -> bool {
    // (no game in the tests)
    let finer = if cfg!(test) { None } else { crate::game::game().finer_texture(px, w, h) };
    match &finer {
        Some(px) => super::gl::upload(gl, tex, px, 2 * w, 2 * h),
        None => super::gl::upload(gl, tex, px, w, h),
    }
    finer.is_some()
}

/// `rgba` into a buffer kept by the caller.
fn rgba_into(out: &mut Vec<u32>, info: &ddraw::Info, bottom_first: bool, key: Option<(u32, u32)>) {
    let m = mem();
    out.clear();
    if let Some(code) = ddraw::fourcc(&info.fmt) {
        let bytes = super::dxt::size(info.w, info.h, code) as usize;
        let px = super::dxt::decode(m.slice(info.pixels, bytes), info.w, info.h, code);
        if bottom_first {
            out.extend(px.chunks(info.w as usize).rev().flatten());
        } else {
            *out = px;
        }
        return;
    }
    out.reserve((info.w * info.h) as usize);
    let fast = Rgb16::of(info.bpp, info.fmt).filter(|_| key.is_none());
    for k in 0..info.h {
        let y = if bottom_first { info.h - 1 - k } else { k };
        let row = info.pixels + y * info.pitch;
        if let Some(f) = fast {
            f.expand(m.slice(row, 2 * info.w as usize), out);
            continue;
        }
        for x in 0..info.w {
            let v = match info.bpp {
                8 => m.rd8(row + x) as u32,
                16 => m.rd16(row + 2 * x) as u32,
                24 => m.rd16(row + 3 * x) as u32 | (m.rd8(row + 3 * x + 2) as u32) << 16,
                _ => m.rd32(row + 4 * x),
            };
            let px = if info.bpp == 8 {
                // 0RGB palette entries
                let e = info.palette.as_ref().map_or(0, |p| p[v as usize & 255]);
                (e >> 16 & 0xff) | (e & 0xff00) | (e & 0xff) << 16 | 0xff00_0000
            } else {
                texel(v, info.fmt)
            };
            let keyed = key.is_some_and(|(lo, hi)| v >= lo && v <= hi);
            out.push(if keyed { px & 0x00ff_ffff } else { px });
        }
    }
}

/// DDPIXELFORMAT flags of a bump map: signed du, dv offsets (in the red and green masks' places),
/// and luminance (in the blue mask's place).
const DDPF_BUMPLUMINANCE: u32 = 0x4_0000;
const DDPF_BUMPDUDV: u32 = 0x8_0000;

/// A bump map's texels for GL: du and dv in red and green as 128 + 128 * offset (offset in
/// -1..1, signed as stored), luminance in blue (0..255).
fn dudv(info: &ddraw::Info) -> Vec<u32> {
    let m = mem();
    let [flags, du, dv, l, _] = info.fmt;
    let signed = |v: u32, mask: u32| {
        if mask == 0 {
            return 128;
        }
        let bits = mask.count_ones();
        let raw = (v & mask) >> mask.trailing_zeros();
        // sign-extended, then as 8 bits
        let s = ((raw << (32 - bits)) as i32) >> (32 - bits);
        (128 + (s * 128 >> (bits - 1))).clamp(0, 255) as u32
    };
    let mut out = Vec::with_capacity((info.w * info.h) as usize);
    for y in 0..info.h {
        let row = info.pixels + y * info.pitch;
        for x in 0..info.w {
            let v = match info.bpp {
                16 => m.rd16(row + 2 * x) as u32,
                24 => m.rd16(row + 3 * x) as u32 | (m.rd8(row + 3 * x + 2) as u32) << 16,
                _ => m.rd32(row + 4 * x),
            };
            let lum = if flags & DDPF_BUMPLUMINANCE != 0 && l != 0 {
                channel(v, l)
            } else {
                255
            };
            out.push(signed(v, du) | signed(v, dv) << 8 | lum << 16 | 0xff00_0000);
        }
    }
    out
}

/// D3DBLEND as a GL blend factor.
fn blend(b: u32) -> u32 {
    match b {
        1 => glow::ZERO,
        3 => glow::SRC_COLOR,
        4 => glow::ONE_MINUS_SRC_COLOR,
        5 => glow::SRC_ALPHA,
        6 => glow::ONE_MINUS_SRC_ALPHA,
        7 => glow::DST_ALPHA,
        8 => glow::ONE_MINUS_DST_ALPHA,
        9 => glow::DST_COLOR,
        10 => glow::ONE_MINUS_DST_COLOR,
        11 => glow::SRC_ALPHA_SATURATE,
        _ => glow::ONE,
    }
}

/// D3DCMPFUNC as a GL comparison.
fn compare(f: u32) -> u32 {
    match f {
        1 => glow::NEVER,
        2 => glow::LESS,
        3 => glow::EQUAL,
        4 => glow::LEQUAL,
        5 => glow::GREATER,
        6 => glow::NOTEQUAL,
        7 => glow::GEQUAL,
        _ => glow::ALWAYS,
    }
}

fn argb(v: u32) -> [f32; 4] {
    [16, 8, 0, 24].map(|s| (v >> s & 0xff) as f32 / 255.0)
}

/// Whether a pixel put into a framebuffer of `phys` comes back as it was: each of the target's
/// is one of the framebuffer's, and every bit of it is a colour's.
fn exact(phys: (u32, u32), size: (u32, u32), info: &ddraw::Info) -> bool {
    let [flags, r, g, b, _] = info.fmt;
    phys == size && info.bpp == 16 && flags & 1 == 0 && r | g | b == 0xffff
}

impl Render {
    /// Delete the objects made here.
    fn delete(self, gl: &glow::Context) {
        let textures = self.textures.into_values().flatten().map(|(_, t)| t.tex);
        let blits = self.blits.into_values().map(|t| t.tex);
        // SAFETY: plain GL calls on objects made with this thread's context
        unsafe {
            for t in textures.chain(blits).chain([self.low, self.color]).chain(self.changed) {
                gl.delete_texture(t);
            }
            for b in self.ms_color.into_iter().chain([self.depth]) {
                gl.delete_renderbuffer(b);
            }
            gl.delete_buffer(self.vbo);
            for f in [self.fbo, self.low_fbo, self.resolve_fbo] {
                gl.delete_framebuffer(f);
            }
            let copier = self.copier.as_ref().map(|c| c.vao);
            for v in copier.into_iter().chain([self.vao]) {
                gl.delete_vertex_array(v);
            }
        }
        for p in [Some(self.program), self.sampled].into_iter().flatten() {
            super::gl::delete_program(gl, p.prog);
        }
        if let Some(c) = self.copier {
            super::gl::delete_program(gl, c.prog);
        }
    }

    fn new(gl: &glow::Context) -> Render {
        // `--cut-coverage`: as on a computer whose GL has no shading at each sample, to compare
        let sampled = (gl.supported_extensions().contains(PER_SAMPLE_EXTENSION)
            && !recomp::config::env_on("CUT_COVERAGE"))
        .then(|| Program::new(gl, PER_SAMPLE));
        let program = Program::new(gl, PER_PIXEL);
        unsafe {
            let vao = gl.create_vertex_array().expect("GL vertex array");
            let vbo = gl.create_buffer().expect("GL buffer");
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let stride = size_of::<Vertex>() as i32;
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 4, glow::FLOAT, false, stride, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, 16);
            gl.enable_vertex_attrib_array(2);
            gl.vertex_attrib_pointer_f32(2, 2, glow::FLOAT, false, stride, 24);
            gl.enable_vertex_attrib_array(3);
            gl.vertex_attrib_pointer_f32(3, 4, glow::UNSIGNED_BYTE, true, stride, 32);
            gl.enable_vertex_attrib_array(4);
            gl.vertex_attrib_pointer_f32(4, 4, glow::UNSIGNED_BYTE, true, stride, 36);
            gl.bind_vertex_array(None);
            Render {
                target: 0,
                size: (0, 0),
                phys: (0, 0),
                wide: 1.0,
                shown: false,
                fbo: gl.create_framebuffer().expect("GL framebuffer"),
                low_fbo: gl.create_framebuffer().expect("GL framebuffer"),
                low: super::gl::texture(gl, false),
                color: super::gl::texture(gl, true),
                resolve_fbo: gl.create_framebuffer().expect("GL framebuffer"),
                depth: gl.create_renderbuffer().expect("GL renderbuffer"),
                ms_color: None,
                samples: 0,
                ms_max: gl.get_parameter_i32(glow::MAX_SAMPLES).max(0) as u32,
                aniso_max: if gl
                    .supported_extensions()
                    .iter()
                    .any(|e| e.ends_with("texture_filter_anisotropic"))
                {
                    gl.get_parameter_f32(glow::MAX_TEXTURE_MAX_ANISOTROPY_EXT)
                } else {
                    1.0
                },
                stamp: 0,
                ahead: false,
                program,
                sampled,
                #[cfg(all(test, windows))]
                last_cut: Cut::Hard,
                vao,
                vbo,
                textures: HashMap::new(),
                smooth: false,
            smoother: None,
                blits: HashMap::new(),
                applied: None,
                params: HashMap::new(),
                batch: None,
                    spare: Vec::new(),
                moving: Vec::new(),
                part: None,
                parted: false,
                locked: None,
                read: false,
                changed: None,
                copier: None,
            }
        }
    }

    /// The framebuffer's size for a target of w x h in a window of `win`: as the window shows
    /// it, at least the target's; `wide` times as wide.
    fn phys((w, h): (u32, u32), win: (u32, u32), wide: f64) -> (u32, u32) {
        let s = super::window::fit(w, h, win.0.max(1), win.1.max(1)).2.max(1.0);
        (
            (w as f64 * s * wide).round() as u32,
            (h as f64 * s).round() as u32,
        )
    }

    /// How much wider than the target the framebuffer is in a window of `win` (widescreen).
    fn wide_for((w, h): (u32, u32), win: (u32, u32), on: bool) -> f64 {
        if !on || win.1 == 0 || h == 0 {
            return 1.0;
        }
        let k = (win.0 as f64 / win.1 as f64) / (w as f64 / h as f64);
        // a little wider is not worth it (and stays exact)
        if k < 1.01 { 1.0 } else { k.min(4.0) }
    }

    /// The game's columns left of its 0 (widescreen).
    fn left(&self) -> f64 {
        self.size.0 as f64 * (self.wide - 1.0) / 2.0
    }

    /// The vertex shader's `size`: columns, rows, columns left of 0.
    fn span(&self) -> [f32; 4] {
        [
            (self.size.0 as f64 * self.wide) as f32,
            self.size.1 as f32,
            self.left() as f32,
            0.0,
        ]
    }

    /// Widescreen: a rectangle over the target's whole screen (a flash or tint over the view,
    /// drawn 0..640 by 0..480) covers the whole picture, not only its 4:3 middle.
    fn full_screen(&self, vs: &mut [Vertex]) {
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        let edge = |p: f32, max: f32| p <= 0.0 || p >= max;
        if self.wide <= 1.0
            || !vs.iter().all(|v| edge(v.pos[0], w) && edge(v.pos[1], h))
            || !vs.iter().any(|v| v.pos[0] <= 0.0)
            || !vs.iter().any(|v| v.pos[0] >= w)
        {
            return;
        }
        let left = self.left() as f32;
        for v in vs {
            v.pos[0] += if v.pos[0] <= 0.0 { -left } else { left };
        }
    }

    /// A game x, y as the framebuffer's pixel edge (y from the top).
    fn edge(&self, x: f32, y: f32) -> (i32, i32) {
        let sx = self.phys.0 as f64 / (self.size.0.max(1) as f64 * self.wide);
        let sy = self.phys.1 as f64 / self.size.1.max(1) as f64;
        (
            ((x as f64 + self.left()) * sx).floor() as i32,
            (y as f64 * sy).floor() as i32,
        )
    }

    /// The framebuffer for a target in a window of `win`: how wide, its size and its samples.
    fn shape(info: &ddraw::Info, win: (u32, u32), wide_on: bool, msaa: u32) -> (f64, (u32, u32), u32) {
        let wide = Render::wide_for((info.w, info.h), win, wide_on);
        (wide, Render::phys((info.w, info.h), win, wide), if msaa < 2 { 0 } else { msaa })
    }

    /// Bind the framebuffer for `target`: sized for it in a window of `win`, holding its pixels.
    fn bind(
        &mut self,
        gl: &glow::Context,
        target: u32,
        info: &ddraw::Info,
        win: (u32, u32),
        wide_on: bool,
        msaa: u32,
    ) {
        let (wide, phys, samples) = Render::shape(info, win, wide_on, msaa.min(self.ms_max));
        // a new size (or MSAA) only between pictures (or with nothing drawn): the drawing is lost
        let resize = (phys != self.phys || samples != self.samples) && (self.shown || !self.ahead);
        self.shown = false;
        if target != self.target || self.size != (info.w, info.h) || self.stamp != info.stamp || resize
        {
            self.flush_batch(gl);
        }
        if target != self.target || self.size != (info.w, info.h) || resize {
            if self.ahead && !resize {
                log!("warn: Direct3D: render target changed with drawing not written back");
            }
            self.target = target;
            self.size = (info.w, info.h);
            self.phys = phys;
            self.wide = wide;
            self.stamp = 0;
            self.ahead = false;
            self.part = None;
            self.locked = None;
            self.applied = None;
            unsafe {
                let (pw, ph) = (phys.0 as i32, phys.1 as i32);
                if resize {
                    self.samples = samples;
                }
                let n = self.samples as i32;
                gl.bind_renderbuffer(glow::RENDERBUFFER, Some(self.depth));
                if n > 0 {
                    gl.renderbuffer_storage_multisample(
                        glow::RENDERBUFFER,
                        n,
                        glow::DEPTH_COMPONENT24,
                        pw,
                        ph,
                    );
                } else {
                    gl.renderbuffer_storage(glow::RENDERBUFFER, glow::DEPTH_COMPONENT24, pw, ph);
                }
                super::gl::upload(
                    gl,
                    self.color,
                    &vec![0; (phys.0 * phys.1) as usize],
                    phys.0,
                    phys.1,
                );
                super::gl::upload(
                    gl,
                    self.low,
                    &vec![0; (info.w * info.h) as usize],
                    info.w,
                    info.h,
                );
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.low_fbo));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(self.low),
                    0,
                );
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.resolve_fbo));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(self.color),
                    0,
                );
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
                if let Some(rb) = self.ms_color.take() {
                    gl.delete_renderbuffer(rb);
                }
                if n > 0 {
                    let rb = gl.create_renderbuffer().expect("GL renderbuffer");
                    gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb));
                    gl.renderbuffer_storage_multisample(glow::RENDERBUFFER, n, glow::RGBA8, pw, ph);
                    gl.framebuffer_renderbuffer(
                        glow::FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::RENDERBUFFER,
                        Some(rb),
                    );
                    self.ms_color = Some(rb);
                } else {
                    gl.framebuffer_texture_2d(
                        glow::FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::TEXTURE_2D,
                        Some(self.color),
                        0,
                    );
                }
                gl.framebuffer_renderbuffer(
                    glow::FRAMEBUFFER,
                    glow::DEPTH_ATTACHMENT,
                    glow::RENDERBUFFER,
                    Some(self.depth),
                );
                gl.disable(glow::SCISSOR_TEST);
                gl.depth_mask(true);
                gl.clear_depth_f32(1.0);
                gl.clear(glow::DEPTH_BUFFER_BIT);
            }
        }
        // the framebuffer and viewport are set where GL draws (`apply`, `clear`), not at every
        // draw (two driver calls each, hundreds of thousands a second)
        if self.stamp != info.stamp && self.ahead && self.open() {
            // locked here and unlocked by another thread
            self.put_part(gl, info);
            self.put_changed(gl, info);
            self.stamp = info.stamp;
        }
        if self.stamp != info.stamp {
            // DirectDraw wrote the pixels since: they replace the colour, the depth stays
            if self.ahead {
                log!("warn: Direct3D: drawing lost to a DirectDraw write");
            }
            // the framebuffer's first row is the bottom of the picture
            log_move("load", (info.w * info.h) as i32);
            rgba_into(&mut self.moving, info, true, None);
            super::gl::upload(gl, self.low, &self.moving, info.w, info.h);
            self.copy(gl, true);
            self.stamp = info.stamp;
            self.ahead = false;
        }
    }

    /// Each of the target's pixels is one of the framebuffer's. (With MSAA too: what `fill`,
    /// `copy_exact` and `put_part` write goes into every sample of a pixel alike, and resolved
    /// is the same again.)
    fn one_to_one(&self) -> bool {
        self.phys == self.size
    }

    fn exact(&self, info: &ddraw::Info) -> bool {
        exact(self.phys, self.size, info)
    }

    /// Write the rectangle `r` (inside the target) of the colour texture to the target's pixels.
    fn write_back(&mut self, gl: &glow::Context, info: &ddraw::Info, r: [i32; 4]) {
        log_move("read", (r[2] - r[0]) * (r[3] - r[1]));
        self.flush_batch(gl);
        self.copy(gl, false);
        let (w, h) = ((r[2] - r[0]) as usize, (r[3] - r[1]) as usize);
        self.moving.resize(w * h, 0);
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.low_fbo));
            // SAFETY: the buffer's words as bytes
            let bytes = std::slice::from_raw_parts_mut(
                self.moving.as_mut_ptr().cast::<u8>(),
                w * h * 4,
            );
            gl.read_pixels(
                r[0],
                info.h as i32 - r[3],
                w as i32,
                h as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(bytes)),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
        }
        let [_, rm, gm, bm, _] = info.fmt;
        let pack = |c: u32, mask: u32| {
            if mask == 0 {
                return 0;
            }
            let max = mask >> mask.trailing_zeros();
            (((c & 255) * max + 127) / 255) << mask.trailing_zeros()
        };
        let m = mem();
        let fast = Rgb16::of(info.bpp, info.fmt);
        for (px, y) in self.moving.chunks_exact(w).zip((r[1]..r[3]).rev()) {
            let row = info.pixels + y as u32 * info.pitch + r[0] as u32 * info.bpp / 8;
            if let Some(f) = fast {
                f.pack(px, m.slice(row, 2 * w));
                continue;
            }
            for (x, &c) in (0..).zip(px) {
                let v = pack(c, rm) | pack(c >> 8, gm) | pack(c >> 16, bm);
                match info.bpp {
                    16 => m.wr16(row + 2 * x, v as u16),
                    32 => m.wr32(row + 4 * x, v),
                    _ => {}
                }
            }
        }
    }

    /// The part locked by `lock_part` from the target's pixels into the framebuffer.
    fn put_part(&mut self, gl: &glow::Context, info: &ddraw::Info) {
        let Some(r) = self.part.take() else { return };
        self.flush_batch(gl);
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        log_move("load", w * h);
        let part = ddraw::Info {
            w: w as u32,
            h: h as u32,
            pixels: info.pixels + r[1] as u32 * info.pitch + r[0] as u32 * info.bpp / 8,
            palette: None,
            ..*info
        };
        rgba_into(&mut self.moving, &part, true, None);
        let (x0, y0) = (r[0], info.h as i32 - r[3]);
        self.applied = None;
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.low));
            // SAFETY: the buffer's words as bytes
            let bytes =
                std::slice::from_raw_parts(self.moving.as_ptr().cast::<u8>(), self.moving.len() * 4);
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                x0,
                y0,
                w,
                h,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(bytes)),
            );
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.low_fbo));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(self.fbo));
            gl.blit_framebuffer(
                x0,
                y0,
                x0 + w,
                y0 + h,
                x0,
                y0,
                x0 + w,
                y0 + h,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
        }
    }

    /// Whether a Lock by `lock_part` or `lock_picture` has not been put into the picture yet.
    fn open(&self) -> bool {
        self.part.is_some() || self.locked.is_some()
    }

    /// What the game changed since `lock_picture`, from the target's pixels into the
    /// framebuffer; the rest of the picture stays as fine as it was drawn.
    fn put_changed(&mut self, gl: &glow::Context, info: &ddraw::Info) {
        let Some(old) = self.locked.take() else { return };
        let (w, bytes) = (info.w as usize, info.bpp as usize / 8);
        let new = mem().slice(info.pixels, old.len());
        let differs = |x: usize, y: usize| {
            let at = y * info.pitch as usize + x * bytes;
            old[at..at + bytes] != new[at..at + bytes]
        };
        // the rectangle around the changed pixels
        let (mut x0, mut x1, mut y0, mut y1) = (w, 0, 0, 0);
        for y in 0..info.h as usize {
            let row = y * info.pitch as usize..y * info.pitch as usize + w * bytes;
            if old[row.clone()] == new[row] {
                continue;
            }
            if x1 == 0 {
                y0 = y;
            }
            y1 = y + 1;
            x0 = (0..x0).find(|&x| differs(x, y)).unwrap_or(x0);
            x1 = (x1..w).rfind(|&x| differs(x, y)).map_or(x1, |x| x + 1);
        }
        if x1 == 0 {
            return;
        }
        self.flush_batch(gl);
        let part = ddraw::Info {
            w: (x1 - x0) as u32,
            h: (y1 - y0) as u32,
            pixels: info.pixels + y0 as u32 * info.pitch + (x0 * bytes) as u32,
            palette: None,
            ..*info
        };
        // the others are transparent
        rgba_into(&mut self.moving, &part, false, None);
        for (k, px) in self.moving.iter_mut().enumerate() {
            let (x, y) = (x0 + k % (x1 - x0), y0 + k / (x1 - x0));
            *px = *px & 0x00ff_ffff | if differs(x, y) { 0xff00_0000 } else { 0 };
        }
        let tex = *self.changed.get_or_insert_with(|| super::gl::texture(gl, false));
        super::gl::upload(gl, tex, &self.moving, part.w, part.h);
        self.params.remove(&tex);
        self.applied = None;
        let read = self.read;
        let dr = [x0, y0, x1, y1].map(|v| v as i32);
        self.quad(gl, tex, (part.w, part.h), dr, [0, 0, part.w as i32, part.h as i32], None);
        // the texture is used again
        self.flush_batch(gl);
        self.read = read;
    }

    /// Fill the rectangle `r` (inside the target) with a pixel's colour, as loading such pixels
    /// would: beside all of the target (widescreen) it is black.
    fn fill(&mut self, gl: &glow::Context, info: &ddraw::Info, r: [i32; 4], color: u32) {
        self.flush_batch(gl);
        self.read = false;
        self.applied = None;
        let (x0, y0) = self.edge(r[0] as f32, r[1] as f32);
        let (x1, y1) = self.edge(r[2] as f32, r[3] as f32);
        let c = texel(color, info.fmt).to_le_bytes().map(|c| c as f32 / 255.0);
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            gl.color_mask(true, true, true, true);
            if self.wide > 1.0 && r == [0, 0, info.w as i32, info.h as i32] {
                gl.disable(glow::SCISSOR_TEST);
                gl.clear_color(0.0, 0.0, 0.0, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(x0, self.phys.1 as i32 - y1, (x1 - x0).max(0), (y1 - y0).max(0));
            gl.clear_color(c[0], c[1], c[2], c[3]);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
    }

    /// Copy `src`'s rectangle `sr` to `dr` pixel for pixel as `ddraw::copy` does (`one_to_one`).
    fn copy_exact(
        &mut self,
        gl: &glow::Context,
        src: u32,
        info: &ddraw::Info,
        dr: [i32; 4],
        sr: [i32; 4],
        key: Option<(u32, u32)>,
    ) {
        let size = |r: [i32; 4]| (r[2] - r[0], r[3] - r[1]);
        let ((dw, dh), (sw, sh)) = (size(dr), size(sr));
        if dw <= 0 || dh <= 0 || sw <= 0 || sh <= 0 {
            return;
        }
        let (tex, _) = self.blit_source(gl, src, info, key, false);
        self.flush_batch(gl);
        self.applied = None;
        let c = self.copier.get_or_insert_with(|| {
            let prog = super::gl::compile(gl, COPY_VS, COPY_FS);
            unsafe {
                Copier {
                    prog,
                    vao: gl.create_vertex_array().expect("GL vertex array"),
                    loc: ["dst", "src", "rows"].map(|n| gl.get_uniform_location(prog, n)),
                }
            }
        });
        let (w, h) = (self.size.0 as i32, self.size.1 as i32);
        let (x0, y0) = (dr[0].clamp(0, w), dr[1].clamp(0, h));
        let (x1, y1) = (dr[2].clamp(0, w), dr[3].clamp(0, h));
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            gl.viewport(0, 0, w, h);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(x0, h - y1, x1 - x0, y1 - y0);
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.color_mask(true, true, true, true);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.use_program(Some(c.prog));
            gl.uniform_4_i32(c.loc[0].as_ref(), dr[0], dr[1], dw, dh);
            gl.uniform_4_i32(c.loc[1].as_ref(), sr[0], sr[1], sw, sh);
            gl.uniform_1_i32(c.loc[2].as_ref(), h);
            gl.bind_vertex_array(Some(c.vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_vertex_array(None);
        }
    }

    /// Copy the target's pixels (`low`) into the framebuffer, stretched (`up`), or the
    /// framebuffer into them, shrunk. The framebuffer is bound afterwards.
    fn copy(&mut self, gl: &glow::Context, up: bool) {
        let (w, h) = (self.size.0 as i32, self.size.1 as i32);
        let (pw, ph) = (self.phys.0 as i32, self.phys.1 as i32);
        if !up {
            self.resolve(gl);
        }
        // with MSAA through `color` (a blit from a multisampled framebuffer keeps its size)
        let big = if self.samples > 0 {
            self.resolve_fbo
        } else {
            self.fbo
        };
        let (read, draw) = if up {
            (self.low_fbo, big)
        } else {
            (big, self.low_fbo)
        };
        let (x0, _) = self.edge(0.0, 0.0);
        let (x1, _) = self.edge(w as f32, 0.0);
        let (src, dst) = if up {
            ([0, 0, w, h], [x0, 0, x1, ph])
        } else {
            ([x0, 0, x1, ph], [0, 0, w, h])
        };
        unsafe {
            // the scissor cuts blits too
            gl.disable(glow::SCISSOR_TEST);
            self.applied = None;
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(read));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(draw));
            if up && self.wide > 1.0 {
                // the game's pixels have nothing beside them
                gl.color_mask(true, true, true, true);
                gl.clear_color(0.0, 0.0, 0.0, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            let filter = if (w, h) == (pw, ph) {
                glow::NEAREST
            } else {
                glow::LINEAR
            };
            gl.blit_framebuffer(
                src[0],
                src[1],
                src[2],
                src[3],
                dst[0],
                dst[1],
                dst[2],
                dst[3],
                glow::COLOR_BUFFER_BIT,
                filter,
            );
            if up && self.samples > 0 {
                // into every sample
                self.blit_same(gl, self.resolve_fbo, self.fbo);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
        }
    }

    /// With MSAA: the samples drawn resolved into `color`. The framebuffer is bound afterwards.
    fn resolve(&mut self, gl: &glow::Context) {
        if self.samples > 0 {
            self.blit_same(gl, self.fbo, self.resolve_fbo);
            unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo)) };
        }
    }

    /// The colour of one framebuffer of the framebuffer's size into another.
    fn blit_same(&mut self, gl: &glow::Context, read: glow::Framebuffer, draw: glow::Framebuffer) {
        let (pw, ph) = (self.phys.0 as i32, self.phys.1 as i32);
        unsafe {
            gl.disable(glow::SCISSOR_TEST);
            self.applied = None;
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(read));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(draw));
            gl.blit_framebuffer(
                0,
                0,
                pw,
                ph,
                0,
                0,
                pw,
                ph,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
        }
    }

    /// Draw only into a rectangle (x, y, width, height; y down; the target's pixels).
    fn scissor(&self, gl: &glow::Context, [x, y, w, h]: [u32; 4]) {
        let ((mut x0, y0), (mut x1, y1)) = (
            self.edge(x as f32, y as f32),
            self.edge((x + w) as f32, (y + h) as f32),
        );
        // widescreen: a view over the target's whole width reaches the sides
        if x == 0 && x + w >= self.size.0 {
            x0 = 0;
            x1 = self.phys.0 as i32;
        }
        unsafe {
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(x0, self.phys.1 as i32 - y1, x1 - x0, y1 - y0);
        }
    }

    /// A surface is gone: its GL textures go.
    fn forget(&mut self, gl: &glow::Context, surface: u32) {
        self.flush_batch(gl);
        let variants = self.textures.remove(&surface).unwrap_or_default();
        let blits = self.blits.extract_if(|k, _| k.0 == surface).map(|(_, t)| t);
        for t in variants.into_iter().map(|(_, t)| t).chain(blits) {
            self.params.remove(&t.tex);
            // (a name may come again: nothing is set for it any more)
            self.applied = None;
            // SAFETY: a texture made here, no draw waits with it
            unsafe { gl.delete_texture(t.tex) };
        }
    }

    fn clear(
        &mut self,
        gl: &glow::Context,
        viewport: [u32; 4],
        rects: &[[i32; 4]],
        flags: u32,
        color: u32,
        z: f32,
    ) {
        self.shown = false;
        self.flush_batch(gl);
        // sets the colour and depth masks and the scissor
        self.applied = None;
        let mut mask = 0;
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            gl.viewport(0, 0, self.phys.0 as i32, self.phys.1 as i32);
            if flags & 1 != 0 {
                let [r, g, b, a] = argb(color);
                gl.clear_color(r, g, b, a);
                gl.color_mask(true, true, true, true);
                mask |= glow::COLOR_BUFFER_BIT;
                self.ahead = true;
                self.read = false;
            }
            if flags & 2 != 0 {
                gl.clear_depth_f32(z);
                gl.depth_mask(true);
                mask |= glow::DEPTH_BUFFER_BIT;
            }
            if mask == 0 {
                return;
            }
            if rects.is_empty() {
                self.scissor(gl, viewport);
                gl.clear(mask);
            }
            for &[x0, y0, x1, y1] in rects {
                self.scissor(
                    gl,
                    [
                        x0.max(0) as u32,
                        y0.max(0) as u32,
                        (x1 - x0).max(0) as u32,
                        (y1 - y0).max(0) as u32,
                    ],
                );
                gl.clear(mask);
            }
        }
    }

    /// The GL texture of a texture surface (`load` loaded it, before this draw), whether it has
    /// transparent texels from a colour key, and alpha of its own.
    fn texture(&self, surface: u32, repeat: [bool; 2]) -> Option<(glow::Texture, bool, bool)> {
        let dxt1 = Upload::Dxt1(self.smooth.then_some(repeat));
        let mut variants = self.textures.get(&surface)?.iter();
        let (_, t) = variants.find(|(k, _)| *k == Upload::Other || *k == dxt1)?;
        Some((t.tex, t.keyed, t.alpha))
    }

    /// Load a texture surface's pixels, unless they are as loaded before. DXT1 is smoothed
    /// where `axes` (those it repeats on) are given.
    fn load(&mut self, gl: &glow::Context, surface: u32, axes: Option<[bool; 2]>) {
        let Some(info) = ddraw::info(surface) else { return };
        let code = ddraw::fourcc(&info.fmt);
        let (kind, smooth) = if code == Some(dxt::DXT1) {
            (Upload::Dxt1(axes), axes)
        } else {
            (Upload::Other, None)
        };
        // waiting draws may use the texture's old pixels
        self.flush_batch(gl);
        let variants = self.textures.entry(surface).or_default();
        // (a surface's memory may come again with another format)
        for (_, old) in variants.extract_if(.., |(k, _)| matches!(k, Upload::Other) != (kind == Upload::Other)) {
            self.params.remove(&old.tex);
            self.applied = None;
            // SAFETY: a texture made here, no draw waits with it
            unsafe { gl.delete_texture(old.tex) };
        }
        let t = match variants.iter().position(|(k, _)| *k == kind) {
            Some(i) => &mut variants[i].1,
            None => {
                let new = Tex {
                    tex: super::gl::texture(gl, false),
                    stamp: 0,
                    keyed: false,
                    alpha: false,
                    finer: false,
                    size: (info.w, info.h),
                };
                variants.push((kind, new));
                &mut variants.last_mut().unwrap().1
            }
        };
        if t.stamp != info.stamp {
            log_move("texture", (info.w * info.h) as i32);
            t.finer = false;
            t.size = (info.w, info.h);
            // v = 0 is the top row, GL's t = 0 the first row
            t.alpha = if let Some(code) = code {
                // smoothed beside the game where GL takes the blocks as they are meanwhile
                let later = smooth.filter(|_| gl.supported_extensions().contains(S3TC));
                let now = if later.is_some() { None } else { smooth };
                let alpha = upload_dxt(gl, t.tex, &info, code, now);
                if let Some(axes) = later {
                    let mut levels = Vec::new();
                    dxt_levels(&info, code, |_, w, h, blocks| levels.push((w, h, blocks.to_vec())));
                    let job = SmoothJob { surface, axes, stamp: info.stamp, levels };
                    let _ = self.smoother.get_or_insert_with(Smoother::new).jobs.send(job);
                }
                alpha
            } else {
                let px = if info.fmt[0] & DDPF_BUMPDUDV != 0 {
                    d3d_log!("bump map {surface:#x}: {}x{}, format {:x?}", info.w, info.h, info.fmt);
                    dudv(&info)
                } else {
                    rgba(&info, false, info.ckey)
                };
                t.finer = upload_finer(gl, t.tex, &px, info.w, info.h);
                // A surface handle may have been reused after a partial compressed chain.
                unsafe {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, 1000);
                    gl.generate_mipmap(glow::TEXTURE_2D);
                }
                info.fmt[0] & 1 != 0
            };
            t.stamp = info.stamp;
            t.keyed = info.ckey.is_some();
            // its parameters as GL has them now (`super::gl::texture`)
            self.params.remove(&t.tex);
            self.applied = None;
        }
    }

    /// At a flip: the textures smoothed since the last one (`Smoother`) take their new pixels,
    /// unless their surface got other pixels meanwhile or is gone.
    fn take_smoothed(&mut self, gl: &glow::Context) {
        let Some(smoother) = &self.smoother else { return };
        let done: Vec<Smoothed> = smoother.done.try_iter().collect();
        if done.is_empty() {
            return;
        }
        self.flush_batch(gl);
        for d in &done {
            let kind = Upload::Dxt1(Some(d.axes));
            let variants = self.textures.get(&d.surface);
            let Some((_, t)) = variants
                .and_then(|v| v.iter().find(|(k, t)| *k == kind && t.stamp == d.stamp))
            else {
                continue;
            };
            // SAFETY: the renderer owns the current context and texture; each slice is one
            // level's w*h RGBA words
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(t.tex));
                for (level, (w, h, px)) in d.levels.iter().enumerate() {
                    let bytes = std::slice::from_raw_parts(px.as_ptr().cast(), px.len() * 4);
                    gl.tex_image_2d(
                        glow::TEXTURE_2D, level as i32, glow::RGBA8 as i32, *w as i32, *h as i32,
                        0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(bytes)),
                    );
                }
            }
            if recomp::config::env_on("DXT_LOG") {
                log!("smoothed DXT1 {}x{} levels={}", d.levels[0].0, d.levels[0].1, d.levels.len());
            }
        }
        // (a texture was bound)
        self.applied = None;
    }

    /// The source of a DirectDraw blit as a texture (colour-keyed texels transparent), and
    /// whether it is in twice the surface's size (`Game::finer_texture`, where `finer` allows).
    fn blit_source(
        &mut self,
        gl: &glow::Context,
        src: u32,
        info: &ddraw::Info,
        key: Option<(u32, u32)>,
        finer: bool,
    ) -> (glow::Texture, bool) {
        if self
            .blits
            .get(&(src, key, finer))
            .is_none_or(|t| t.stamp != info.stamp)
        {
            self.flush_batch(gl);
        }
        let t = self.blits.entry((src, key, finer)).or_insert_with(|| Tex {
            tex: super::gl::texture(gl, false),
            stamp: 0,
            keyed: false,
            alpha: false,
            finer: false,
            size: (info.w, info.h),
        });
        if t.stamp != info.stamp {
            log_move("source", (info.w * info.h) as i32);
            // only the key makes a texel transparent, not an alpha of its own
            let [flags, r, g, b, _] = info.fmt;
            let opaque = ddraw::Info {
                fmt: [flags & !1, r, g, b, 0],
                palette: None,
                ..*info
            };
            let px = rgba(&opaque, false, key);
            if finer {
                t.finer = upload_finer(gl, t.tex, &px, info.w, info.h);
            } else {
                super::gl::upload(gl, t.tex, &px, info.w, info.h);
            }
            t.stamp = info.stamp;
            self.params.remove(&t.tex);
        }
        (t.tex, t.finer)
    }

    /// Queue a blit of `src`'s rectangle `sr` to the rectangle `dr` (`blit`): a textured quad
    /// whose colour-keyed texels are not drawn.
    fn blit(
        &mut self,
        gl: &glow::Context,
        src: u32,
        info: &ddraw::Info,
        dr: [i32; 4],
        sr: [i32; 4],
        key: Option<(u32, u32)>,
    ) {
        let (tex, finer) = self.blit_source(gl, src, info, key, true);
        let k = if finer { 2 } else { 1 };
        // (a finer one is smoothed when made smaller, too)
        let scale = if finer { (8.0, 8.0) } else { self.scale() };
        self.quad(gl, tex, (k * info.w, k * info.h), dr, sr.map(|v| k as i32 * v), Some(scale));
    }

    /// Queue the rectangle `sr` of a texture of `size` to the rectangle `dr`: its transparent
    /// texels are not drawn. `smooth`: as a picture of its own (`Enlarged`) with this many
    /// framebuffer pixels per pixel; not for pixels of the target itself.
    fn quad(
        &mut self,
        gl: &glow::Context,
        tex: glow::Texture,
        size: (u32, u32),
        dr: [i32; 4],
        sr: [i32; 4],
        smooth: Option<(f32, f32)>,
    ) {
        let sampler = Sampler {
            tex,
            params: [
                glow::NEAREST as i32,
                glow::NEAREST as i32,
                glow::CLAMP_TO_EDGE as i32,
                glow::CLAMP_TO_EDGE as i32,
                1,
            ],
        };
        let mut pipe = Pipe {
            mode: glow::TRIANGLES,
            samplers: [Some(sampler), None, None],
            cut: Cut::Hard,
            fs: Fs {
                covered: 0,
                finer: 0.0,
                enlarged: 0,
                size: self.span(),
                bump: 0,
                bump_uv: [0, 0],
                bump_mat: [0.0; 4],
                bump_l: [0.0; 2],
                textured: [1, 0],
                keyed: [1, 0],
                // the texture as it is
                ops: [[2, 2, 0], [2, 2, 0], [1, 2, 1], [1, 2, 1]],
                factor: [1.0; 4],
                alpha_func: 8,
                alpha_ref: 0.0,
                add_specular: 0,
                fog: 0,
                fog_color: [0.0; 3],
                fog_table: [0.0; 3],
            },
            blend: None,
            depth: None,
            depth_mask: false,
            cull: None,
            viewport: [0, 0, self.size.0, self.size.1],
        };
        // pixel edges are half a pixel before the centres
        let (x0, y0, x1, y1) = (
            dr[0] as f32 - 0.5,
            dr[1] as f32 - 0.5,
            dr[2] as f32 - 0.5,
            dr[3] as f32 - 0.5,
        );
        let (w, h) = (size.0 as f32, size.1 as f32);
        let (u0, v0, u1, v1) = (
            sr[0] as f32 / w,
            sr[1] as f32 / h,
            sr[2] as f32 / w,
            sr[3] as f32 / h,
        );
        let v = |x, y, u, v| Vertex {
            pos: [x, y, 0.0, 1.0],
            uv: [[u, v], [0.0; 2]],
            diffuse: !0,
            specular: 0,
        };
        let mut quad = [
            v(x0, y0, u0, v0),
            v(x1, y0, u1, v0),
            v(x0, y1, u0, v1),
            v(x1, y0, u1, v0),
            v(x1, y1, u1, v1),
            v(x0, y1, u0, v1),
        ];
        let texels = smooth.and_then(|scale| enlarged_texels(&quad, size, scale));
        if let Some(texels) = texels {
            pipe.fs.enlarged = 3;
            Enlarged { kind: 3, texels }.put(&mut quad);
            pipe.blend = Some((glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA));
        }
        self.queue(gl, pipe, &quad);
    }

    /// Queue vertices to draw with `pipe`: they join the waiting ones when its state is theirs.
    fn queue(&mut self, gl: &glow::Context, pipe: Pipe, verts: &[Vertex]) {
        match &mut self.batch {
            Some((p, v)) if *p == pipe => v.extend_from_slice(verts),
            _ => {
                self.flush_batch(gl);
                let mut v = std::mem::take(&mut self.spare);
                v.clear();
                v.extend_from_slice(verts);
                self.batch = Some((pipe, v));
            }
        }
        self.ahead = true;
        self.read = false;
    }

    /// A texture stage's sampler: the stage's texture with its filter and wrap.
    fn sampler(&self, st: &State, stage: usize) -> Option<(Sampler, bool, bool)> {
        let s = st.tex[stage];
        if s == 0 {
            return None;
        }
        let ts = &st.tss[stage];
        let mag = if ts[TSS_MAGFILTER] >= 2 {
            glow::LINEAR
        } else {
            glow::NEAREST
        };
        // linear minification is trilinear (the settings' "Textures"; "Original" is
        // bilinear): the game's textures have no smaller levels of their own (or GL's are as
        // good), and without them distant ground shimmers; 2...16 also anisotropic
        let filter = super::glide::filtering_now();
        let (min, aniso) = match ts[TSS_MINFILTER] {
            0 | 1 => (glow::NEAREST, 1),
            _ if filter == 0 => (glow::LINEAR, 1),
            _ => (glow::LINEAR_MIPMAP_LINEAR, filter.max(1) as i32),
        };
        let uv = st.wrap(stage);
        let (tex, keyed, alpha) = self.texture(s, uv.map(|v| v == glow::REPEAT as i32))?;
        Some((
            Sampler {
                tex,
                params: [
                    mag as i32,
                    min as i32,
                    uv[0],
                    uv[1],
                    aniso,
                ],
            },
            keyed,
            alpha,
        ))
    }

    /// Queue draws with the same state, each up to its end in `verts`: they join the waiting ones when their state is theirs.
    fn draws(&mut self, gl: &glow::Context, st: &State, mode: u32, verts: &mut [Vertex], ends: &[usize]) {
        self.shown = false;
        let pipe = self.pipe(st, mode);
        let mut at = 0;
        for &end in ends {
            let vs = &mut verts[at..end];
            at = end;
            self.full_screen(vs);
            // (only without depth, `enlarged`: what is left is queued at once)
            if pipe.depth.is_none() {
                let mut pipe = pipe;
                let enlarged = self.enlarged(st, &pipe, vs);
                if enlarged.kind != 0 {
                    pipe.fs.enlarged = enlarged.kind;
                    enlarged.put(vs);
                }
                self.queue(gl, pipe, vs);
            }
        }
        if pipe.depth.is_some() {
            self.queue(gl, pipe, verts);
        }
    }

    /// Framebuffer pixels per pixel of the game.
    fn scale(&self) -> (f32, f32) {
        let columns = self.size.0.max(1) as f64 * self.wide;
        ((self.phys.0 as f64 / columns) as f32, self.phys.1 as f32 / self.size.1.max(1) as f32)
    }

    /// Whether and how a draw is one of the 2D rectangles that are smoothed: one texture, texel
    /// by texel (no filter), without depth.
    fn enlarged(&self, st: &State, pipe: &Pipe, verts: &[Vertex]) -> Enlarged {
        let filtered = st.tss[0][TSS_MAGFILTER] >= 2;
        if verts.len() != 6 || pipe.depth.is_some() || filtered || pipe.fs.textured != [1, 0] {
            return Enlarged::default();
        }
        // (the texture `pipe` has just looked up; its size without asking DirectDraw)
        let tex = pipe.samplers[0].map(|s| s.tex);
        let of = self.textures.get(&st.tex[0]);
        let Some((_, t)) = of.and_then(|v| v.iter().find(|(_, t)| Some(t.tex) == tex)) else {
            return Enlarged::default();
        };
        let texels = if t.finer {
            // (smoothed when made smaller, too)
            enlarged_texels(verts, t.size, (4.0, 4.0))
                .map(|[x0, y0, x1, y1]| [2 * x0, 2 * y0, 2 * x1 + 1, 2 * y1 + 1])
        } else {
            enlarged_texels(verts, t.size, self.scale())
        };
        let Some(texels) = texels else {
            return Enlarged::default();
        };
        let kind = if pipe.blend.is_some_and(|b| b.0 == glow::SRC_ALPHA) {
            3
        } else if pipe.fs.keyed[0] != 0 || pipe.fs.alpha_func != 8 {
            2
        } else {
            1
        };
        Enlarged { kind, texels }
    }

    /// The state a draw of primitives `mode` gets from the device's state.
    fn pipe(&self, st: &State, mode: u32) -> Pipe {
        let rs = &st.rs;
        let s0 = self.sampler(st, 0);
        // (`State::stages` names the same ones)
        // stage 1 only when stage 0 is on. Environment bump mapping (stage 1 BUMPENVMAP, with
        // luminance: its texture holds offsets for stage 2's texture coordinates, no colours):
        // stage 2 is drawn as our second stage, stage 1's texture its offsets (`FS`)
        let on0 = st.tss[0][TSS_COLOROP] != 1;
        let op1 = st.tss[1][TSS_COLOROP];
        let bump_op = matches!(op1, TOP_BUMPENVMAP | TOP_BUMPENVMAPLUMINANCE);
        let offsets = if on0 && bump_op && st.tss[2][TSS_COLOROP] != 1 {
            self.sampler(st, 1)
        } else {
            None
        };
        let bump = offsets.is_some();
        let second = if bump { 2 } else { 1 };
        let on1 = on0 && op1 != 1 && (bump || !bump_op);
        let s1 = if on1 { self.sampler(st, second) } else { None };
        let colorkey = rs[RS_COLORKEYENABLE] != 0;
        let ops = |stage: usize, alpha: bool| {
            let t = &st.tss[stage];
            let mut o = [t[TSS_COLOROP], t[TSS_COLORARG1], t[TSS_COLORARG2]];
            if alpha {
                o = [t[TSS_ALPHAOP], t[TSS_ALPHAARG1], t[TSS_ALPHAARG2]];
                if o[0] == TOP_TEXTURE_ALPHA_OR_DIFFUSE {
                    o[0] = if s0.is_some_and(|s| s.2) { 2 } else { 3 };
                }
            }
            o.map(|v| v as i32)
        };
        let fog = match (rs[RS_FOGENABLE], rs[RS_FOGTABLEMODE]) {
            (0, _) => 0,
            (_, t @ 1..=3) => t as i32 + 1,
            _ => 1,
        };
        let f = |k: usize| f32::from_bits(rs[k]);
        let fc = argb(rs[RS_FOGCOLOR]);
        // the alpha test antialiased: only what is in the 3D world (its depth is tested)
        let test = rs[RS_ALPHATESTENABLE] != 0 && rs[RS_ALPHAFUNC] != 8 && rs[RS_ZENABLE] != 0;
        let cut = if !test || self.samples == 0 || !SMOOTH_CUTOUTS.get() {
            Cut::Hard
        } else if self.sampled.is_some() {
            Cut::Sampled
        } else if matches!(rs[RS_ALPHAFUNC], 5 | 7) && rs[RS_ALPHABLENDENABLE] == 0 {
            // (blending needs the alpha itself)
            Cut::Covered
        } else {
            Cut::Hard
        };
        // the bump values only with bump mapping on: draws without it stay one batch
        let (t1, t2) = if bump {
            (st.tss[1], st.tss[2])
        } else {
            ([0; 32], [0; 32])
        };
        let fs = Fs {
            size: self.span(),
            bump: if !bump {
                0
            } else if op1 == TOP_BUMPENVMAPLUMINANCE {
                2
            } else {
                1
            },
            // the vertices' sets are stage 0's and stage 2's (`draw`): the bump map reads
            // stage 2's only when it names that one and not stage 0's
            bump_uv: [
                (bump && {
                    let set = |t: &[u32; 32]| t[TSS_TEXCOORDINDEX] & 0xffff;
                    set(&t1) != set(&st.tss[0]) && set(&t1) == set(&t2)
                }) as i32,
                bump as i32,
            ],
            bump_mat: [
                f32::from_bits(t1[TSS_BUMPENVMAT00]),
                f32::from_bits(t1[TSS_BUMPENVMAT01]),
                f32::from_bits(t1[TSS_BUMPENVMAT10]),
                f32::from_bits(t1[TSS_BUMPENVMAT11]),
            ],
            bump_l: [
                f32::from_bits(t1[TSS_BUMPENVLSCALE]),
                f32::from_bits(t1[TSS_BUMPENVLOFFSET]),
            ],
            textured: [s0.is_some() as i32, s1.is_some() as i32],
            keyed: [
                (colorkey && s0.is_some_and(|s| s.1)) as i32,
                (colorkey && s1.is_some_and(|s| s.1)) as i32,
            ],
            ops: [
                ops(0, false),
                ops(0, true),
                if on1 { ops(second, false) } else { [1, 2, 1] },
                if on1 { ops(second, true) } else { [1, 2, 1] },
            ],
            factor: argb(rs[RS_TEXTUREFACTOR]),
            alpha_func: if rs[RS_ALPHATESTENABLE] != 0 {
                rs[RS_ALPHAFUNC] as i32
            } else {
                8
            },
            alpha_ref: (rs[RS_ALPHAREF] & 0xff) as f32,
            add_specular: (rs[RS_SPECULARENABLE] != 0) as i32,
            fog,
            fog_color: [fc[0], fc[1], fc[2]],
            fog_table: [
                f(RS_FOGTABLESTART),
                f(RS_FOGTABLEEND),
                f(RS_FOGTABLEDENSITY),
            ],
            covered: (cut == Cut::Covered) as i32,
            enlarged: 0,
            // n samples lie 1 / sqrt(n) of a pixel apart: that much finer a mipmap
            finer: if cut == Cut::Sampled {
                -0.5 * (self.samples as f32).log2()
            } else {
                0.0
            },
        };
        let blend = (rs[RS_ALPHABLENDENABLE] != 0).then(|| match rs[RS_SRCBLEND] {
            // the "both" factors set the destination's as well
            12 => (glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA),
            13 => (glow::ONE_MINUS_SRC_ALPHA, glow::SRC_ALPHA),
            s => (blend(s), blend(rs[RS_DESTBLEND])),
        });
        let depth_mask = rs[RS_ZWRITEENABLE] != 0 && rs[RS_ZENABLE] != 0;
        // both name the order as seen on the screen; GL's front faces are counter-clockwise
        let cull = match rs[RS_CULLMODE] {
            2 => Some(glow::BACK),
            3 => Some(glow::FRONT),
            _ => None,
        };
        Pipe {
            mode,
            samplers: [s0.map(|s| s.0), s1.map(|s| s.0), offsets.map(|s| s.0)],
            cut,
            fs,
            blend,
            depth: (rs[RS_ZENABLE] != 0).then(|| compare(rs[RS_ZFUNC])),
            depth_mask,
            cull,
            viewport: st.viewport,
        }
    }

    /// Draw the waiting draws.
    fn flush_batch(&mut self, gl: &glow::Context) {
        let Some((pipe, verts)) = self.batch.take() else {
            return;
        };
        self.apply(gl, &pipe);
        unsafe {
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            let bytes =
                std::slice::from_raw_parts(verts.as_ptr() as *const u8, size_of_val(&verts[..]));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
            // only for this draw: clears, copies and blits know nothing of it
            if pipe.cut == Cut::Covered {
                gl.enable(glow::SAMPLE_ALPHA_TO_COVERAGE);
            }
            gl.draw_arrays(pipe.mode, 0, verts.len() as i32);
            if pipe.cut == Cut::Covered {
                gl.disable(glow::SAMPLE_ALPHA_TO_COVERAGE);
            }
            gl.bind_vertex_array(None);
        }
        self.spare = verts;
    }

    /// Set GL up to draw into the target with `pipe`'s state.
    fn apply(&mut self, gl: &glow::Context, pipe: &Pipe) {
        self.applied = Some(*pipe);
        #[cfg(all(test, windows))]
        {
            self.last_cut = pipe.cut;
        }
        // Each Render owns its programs. Compare this draw's snapshot with the last
        // uniforms sent here, even when another thread changed the device state.
        let program = match (pipe.cut, &mut self.sampled) {
            (Cut::Sampled, Some(p)) => p,
            _ => &mut self.program,
        };
        let have = program.sent.replace(pipe.fs);
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            gl.viewport(0, 0, self.phys.0 as i32, self.phys.1 as i32);
            gl.use_program(Some(program.prog));
            for (k, s) in pipe.samplers.iter().enumerate() {
                let Some(s) = s else { continue };
                gl.active_texture(glow::TEXTURE0 + k as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(s.tex));
                let have = self.params.entry(s.tex).or_insert([-1; 5]);
                for (i, name) in [
                    glow::TEXTURE_MAG_FILTER,
                    glow::TEXTURE_MIN_FILTER,
                    glow::TEXTURE_WRAP_S,
                    glow::TEXTURE_WRAP_T,
                ]
                .into_iter()
                .enumerate()
                {
                    if have[i] != s.params[i] {
                        gl.tex_parameter_i32(glow::TEXTURE_2D, name, s.params[i]);
                        have[i] = s.params[i];
                    }
                }
                if have[4] != s.params[4] && self.aniso_max > 1.0 {
                    let a = (s.params[4] as f32).min(self.aniso_max);
                    gl.tex_parameter_f32(glow::TEXTURE_2D, glow::TEXTURE_MAX_ANISOTROPY_EXT, a);
                    have[4] = s.params[4];
                }
            }
            gl.active_texture(glow::TEXTURE0);
            if have != Some(pipe.fs) {
                let fs = &pipe.fs;
                let loc = &program.loc;
                gl.uniform_4_f32(loc_of!(loc, "size"), fs.size[0], fs.size[1], fs.size[2], fs.size[3]);
                gl.uniform_2_i32(loc_of!(loc, "textured"), fs.textured[0], fs.textured[1]);
                gl.uniform_1_i32(loc_of!(loc, "bump"), fs.bump);
                gl.uniform_2_i32(loc_of!(loc, "bump_uv"), fs.bump_uv[0], fs.bump_uv[1]);
                gl.uniform_4_f32_slice(loc_of!(loc, "bump_mat"), &fs.bump_mat);
                gl.uniform_2_f32_slice(loc_of!(loc, "bump_l"), &fs.bump_l);
                gl.uniform_2_i32(loc_of!(loc, "keyed"), fs.keyed[0], fs.keyed[1]);
                gl.uniform_3_i32_slice(loc_of!(loc, "color_op0"), &fs.ops[0]);
                gl.uniform_3_i32_slice(loc_of!(loc, "alpha_op0"), &fs.ops[1]);
                gl.uniform_3_i32_slice(loc_of!(loc, "color_op1"), &fs.ops[2]);
                gl.uniform_3_i32_slice(loc_of!(loc, "alpha_op1"), &fs.ops[3]);
                gl.uniform_4_f32_slice(loc_of!(loc, "factor"), &fs.factor);
                gl.uniform_1_i32(loc_of!(loc, "alpha_func"), fs.alpha_func);
                gl.uniform_1_f32(loc_of!(loc, "alpha_ref"), fs.alpha_ref);
                gl.uniform_1_i32(loc_of!(loc, "add_specular"), fs.add_specular);
                gl.uniform_1_i32(loc_of!(loc, "fog"), fs.fog);
                gl.uniform_3_f32_slice(loc_of!(loc, "fog_color"), &fs.fog_color);
                gl.uniform_3_f32_slice(loc_of!(loc, "fog_table"), &fs.fog_table);
                gl.uniform_1_i32(loc_of!(loc, "covered"), fs.covered);
                gl.uniform_1_f32(loc_of!(loc, "finer"), fs.finer);
                gl.uniform_1_i32(loc_of!(loc, "enlarged"), fs.enlarged);
            }
            match pipe.blend {
                Some((s, d)) => {
                    gl.enable(glow::BLEND);
                    gl.blend_func(s, d);
                }
                None => gl.disable(glow::BLEND),
            }
            match pipe.depth {
                Some(f) => {
                    gl.enable(glow::DEPTH_TEST);
                    gl.depth_func(f);
                }
                None => gl.disable(glow::DEPTH_TEST),
            }
            gl.depth_mask(pipe.depth_mask);
            match pipe.cull {
                Some(f) => {
                    gl.enable(glow::CULL_FACE);
                    gl.cull_face(f);
                }
                None => gl.disable(glow::CULL_FACE),
            }
            gl.color_mask(true, true, true, true);
        }
        self.scissor(gl, pipe.viewport);
    }
}

/// `name`'s index in `names`, at compile time (a name not there does not compile).
const fn index_of(names: &[&str], name: &str) -> usize {
    let mut k = 0;
    while k < names.len() {
        let (a, b) = (names[k].as_bytes(), name.as_bytes());
        if a.len() == b.len() {
            let mut i = 0;
            while i < a.len() && a[i] == b[i] {
                i += 1;
            }
            if i == a.len() {
                return k;
            }
        }
        k += 1;
    }
    panic!("no such uniform")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a vertex's parts are for a flexible vertex format: transformed and lit vertices
    /// (D3DFVF_TLVERTEX), and two sets of which the first has three coordinates.
    #[test]
    fn vertex_layouts() {
        let tl = Layout::fvf(0x1c4, 0x1000);
        assert!(tl.rhw);
        assert_eq!(tl.stride, 32);
        assert_eq!(tl.diffuse, Some((0x1010, 32)));
        assert_eq!(tl.specular, Some((0x1014, 32)));
        assert_eq!(tl.tex[0], Some((0x1018, 32)));
        assert_eq!(tl.tex[1], None);
        let two = Layout::fvf(0x4 | 0x40 | 0x200 | 1 << 16, 0);
        assert_eq!(two.stride, 16 + 4 + 12 + 8);
        assert_eq!(two.tex[1], Some((32, 40)));
    }

    /// The row loops give what the general conversions give, for every value.
    #[test]
    fn rgb16_rows() {
        for fmt in [ddraw::RGB555, ddraw::RGB565] {
            let f = Rgb16::of(16, fmt).unwrap();
            let row: Vec<u8> = (0..=u16::MAX).flat_map(u16::to_le_bytes).collect();
            let mut px = Vec::new();
            f.expand(&row, &mut px);
            for (v, &p) in px.iter().enumerate() {
                assert_eq!(p, texel(v as u32, fmt));
            }
            // and back: the same pixel, without the bit that is no colour's
            let mut back = vec![0; row.len()];
            f.pack(&px, &mut back);
            let bits = (fmt[1] | fmt[2] | fmt[3]) as u16;
            for (v, p) in back.chunks(2).enumerate() {
                assert_eq!(u16::from_le_bytes([p[0], p[1]]), v as u16 & bits);
            }
            let grey: Vec<u32> = (0..256).map(|c| c * 0x01_0101).collect();
            let mut out = vec![0; 512];
            f.pack(&grey, &mut out);
            for (c, p) in out.chunks(2).enumerate() {
                let ch = |m: u32| {
                    let at = m.trailing_zeros();
                    ((c as u32 * (m >> at) + 127) / 255) << at
                };
                let v = ch(fmt[1]) | ch(fmt[2]) | ch(fmt[3]);
                assert_eq!(u16::from_le_bytes([p[0], p[1]]) as u32, v);
            }
        }
        assert!(Rgb16::of(16, [0x41, 0x7c00, 0x3e0, 0x1f, 0x8000]).is_none());
        assert!(Rgb16::of(32, [0x40, 0xff_0000, 0xff00, 0xff, 0]).is_none());
    }

    /// An OpenGL context for a test's thread, on a window that is never shown.
    #[cfg(windows)]
    pub(super) mod gl {
        use glow::HasContext;
        use std::cell::RefCell;
        use std::ffi::{CStr, c_void};
        use std::rc::Rc;
        use windows_sys::Win32::Graphics::Gdi::GetDC;
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        use windows_sys::Win32::UI::WindowsAndMessaging::CreateWindowExA;

        #[link(name = "opengl32")]
        unsafe extern "system" {
            fn wglCreateContext(dc: *mut c_void) -> *mut c_void;
            fn wglMakeCurrent(dc: *mut c_void, rc: *mut c_void) -> i32;
            fn wglGetProcAddress(name: *const i8) -> *const c_void;
        }
        #[link(name = "gdi32")]
        unsafe extern "system" {
            fn ChoosePixelFormat(dc: *mut c_void, pfd: *const [u8; 40]) -> i32;
            fn SetPixelFormat(dc: *mut c_void, format: i32, pfd: *const [u8; 40]) -> i32;
        }

        thread_local! {
            static GL: RefCell<Option<Rc<glow::Context>>> = const { RefCell::new(None) };
            pub static MSAA: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
            /// draw on a thread of its own (`twice`)
            pub static OWN_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
            /// what `log_move` was told: "read" or "load", and the pixels
            pub static MOVED: RefCell<Vec<(&'static str, i32)>> = const { RefCell::new(Vec::new()) };
        }

        pub fn current() -> Option<Rc<glow::Context>> {
            GL.with_borrow(|g| g.clone())
        }

        /// Make this thread's context. False (said so) on a computer without OpenGL 3.3.
        pub fn make() -> bool {
            // PIXELFORMATDESCRIPTOR: size, version, DRAW_TO_WINDOW | SUPPORT_OPENGL, RGBA, 32 bits
            let mut pfd = [0u8; 40];
            pfd[0] = 40;
            pfd[2] = 1;
            pfd[4] = 0x24;
            pfd[9] = 32;
            // SAFETY: plain Win32 calls on objects made here, which live as long as the thread
            let gl = unsafe {
                let none = std::ptr::null_mut();
                let class = c"STATIC".as_ptr().cast();
                let null = std::ptr::null();
                let w = CreateWindowExA(0, class, class, 0, 0, 0, 8, 8, none, none, none, null);
                let dc = GetDC(w);
                SetPixelFormat(dc, ChoosePixelFormat(dc, &pfd), &pfd);
                let rc = wglCreateContext(dc);
                if rc.is_null() || wglMakeCurrent(dc, rc) == 0 {
                    println!("no OpenGL here: not tested");
                    return false;
                }
                let lib = GetModuleHandleA(c"opengl32.dll".as_ptr().cast());
                glow::Context::from_loader_function_cstr(|name: &CStr| {
                    let p = wglGetProcAddress(name.as_ptr().cast());
                    if p as usize > 3 {
                        return p;
                    }
                    GetProcAddress(lib, name.as_ptr().cast()).map_or(null, |f| f as *const c_void)
                })
            };
            let v = gl.version();
            if (v.major, v.minor) < (3, 3) {
                println!("only OpenGL {}.{}: not tested", v.major, v.minor);
                return false;
            }
            GL.set(Some(Rc::new(gl)));
            true
        }

        /// What the drawing thread moved, on its way to the one that waits for it.
        static ON_THE_WAY: std::sync::Mutex<Vec<(&'static str, i32)>> = std::sync::Mutex::new(Vec::new());

        pub fn hand_moved() {
            super::super::lock(&ON_THE_WAY).append(&mut MOVED.take());
        }

        pub fn take_moved() {
            MOVED.with_borrow_mut(|m| m.append(&mut super::super::lock(&ON_THE_WAY)));
        }

        /// What moved since the last call: (reads, loads) in pixels.
        pub fn moved() -> (Vec<i32>, Vec<i32>) {
            super::super::now(|| ());
            let m = MOVED.take();
            let of = |k| m.iter().filter(|e| e.0 == k).map(|e| e.1).collect();
            (of("read"), of("load"))
        }
    }

    /// A Direct3D 7 device on a 64 x 48 target, and the calls on its surfaces.
    #[cfg(windows)]
    struct Scene<C: FnMut(fn(&mut Cpu) -> u32, &[u32]) -> u32> {
        call: C,
        /// scratch guest memory
        p: u32,
        dev: u32,
        /// the window's size
        view: (u32, u32),
    }

    #[cfg(windows)]
    const W: i32 = 64;
    #[cfg(windows)]
    const H: i32 = 48;

    #[cfg(windows)]
    fn surface(
        call: &mut impl FnMut(fn(&mut Cpu) -> u32, &[u32]) -> u32,
        p: u32,
        (w, h): (i32, i32),
        fmt: [u32; 5],
    ) -> u32 {
        let m = mem();
        m.slice(p, 128).fill(0);
        for (at, v) in [(0, 124), (4, 0x1007), (8, h as u32), (12, w as u32), (0x68, 0x2000)] {
            m.wr32(p + at, v);
        }
        ddraw::pixel_format(p + 0x48, 16, fmt);
        assert_eq!(call(ddraw::DDRAW7[6].2, &[0, p, p + 124, 0]), OK);
        m.rd32(p + 124)
    }

    #[cfg(windows)]
    impl<C: FnMut(fn(&mut Cpu) -> u32, &[u32]) -> u32> Scene<C> {
        fn new(mut call: C, target: u32, p: u32) -> Self {
            assert_eq!(call(d3d7_create_device, &[0, 0, target, p]), OK);
            let dev = mem().rd32(p);
            call(dev_set_render_state, &[dev, RS_CULLMODE as u32, 1]);
            gl::moved();
            Scene { call, p, dev, view: (W as u32, H as u32) }
        }

        fn rect(&mut self, at: u32, r: Option<[i32; 4]>) -> u32 {
            let Some(r) = r else { return 0 };
            for (k, v) in (0..).zip(r) {
                mem().wr32(self.p + at + 4 * k, v as u32);
            }
            self.p + at
        }

        /// A one-coloured rectangle by Direct3D.
        fn draw(&mut self, r: [i32; 4], color: u32) {
            let m = mem();
            let v = self.p + 0x100;
            for (k, (x, y)) in (0..).zip([(0, 1), (2, 1), (0, 3), (2, 3)]) {
                let at = v + 32 * k;
                m.slice(at, 32).fill(0);
                m.wr32(at, (r[x] as f32 - 0.5).to_bits());
                m.wr32(at + 4, (r[y] as f32 - 0.5).to_bits());
                m.wr32(at + 12, 1.0f32.to_bits());
                m.wr32(at + 16, color);
            }
            let dev = self.dev;
            VIEW.set(Some((self.view, false)));
            assert_eq!((self.call)(dev_draw_primitive, &[dev, 5, 0x1c4, v, 4, 0]), OK);
        }

        fn fill(&mut self, s: u32, r: Option<[i32; 4]>, color: u32) {
            let r = self.rect(0x80, r);
            let fx = self.p;
            mem().wr32(fx + 0x50, color);
            assert_eq!((self.call)(ddraw::SURFACE[5].2, &[s, r, 0, 0, 0x400, fx]), OK);
        }

        fn blt(&mut self, dst: u32, dr: Option<[i32; 4]>, src: u32, sr: Option<[i32; 4]>, keyed: bool) {
            let (dr, sr) = (self.rect(0x80, dr), self.rect(0x90, sr));
            let flags = if keyed { 0x8000 } else { 0 };
            assert_eq!((self.call)(ddraw::SURFACE[5].2, &[dst, dr, src, sr, flags, 0]), OK);
        }

        /// Lock, give the pixels to `f` (address of the first, pitch), Unlock.
        fn lock(&mut self, s: u32, r: Option<[i32; 4]>, f: impl FnOnce(u32, u32)) {
            let r = self.rect(0x80, r);
            let desc = self.p;
            mem().wr32(desc, 124);
            assert_eq!((self.call)(ddraw::SURFACE[25].2, &[s, r, desc, 0, 0]), OK);
            f(mem().rd32(desc + 0x24), mem().rd32(desc + 0x10));
            assert_eq!((self.call)(ddraw::SURFACE[32].2, &[s, r]), OK);
        }

        fn pixels(&mut self, s: u32) -> Vec<u16> {
            let mut out = Vec::new();
            self.lock(s, None, |p, pitch| {
                for y in 0..H as u32 {
                    out.extend((0..W as u32).map(|x| mem().rd16(p + y * pitch + 2 * x)));
                }
            });
            out
        }
    }

    /// The pixel Direct3D's colour becomes in 565.
    #[cfg(windows)]
    fn rgb565(c: u32) -> u16 {
        let ch = |v: u32, max: u32| ((v & 255) * max + 127) / 255;
        (ch(c >> 16, 31) << 11 | ch(c >> 8, 63) << 5 | ch(c, 31)) as u16
    }

    /// A test with the drawing on its own thread, and on a thread beside it.
    #[cfg(windows)]
    fn twice(test: impl Fn() + Send + Sync) {
        for beside in [false, true] {
            std::thread::scope(|s| {
                let run = || {
                    gl::OWN_THREAD.set(beside);
                    test();
                    assert_eq!(draws_beside(), beside && gl::current().is_some());
                    thread_gone();
                };
                let ended = s.spawn(run).join();
                assert!(ended.is_ok(), "on a drawing thread: {beside}");
            });
        }
    }

    /// A thread that ends leaves no GL objects behind: the contexts share them.
    #[cfg(windows)]
    #[test]
    fn a_thread_that_ends_deletes_what_it_drew_with() {
        let _guard = lock(&DEVICE_TEST);
        let mut call = caller();
        if !gl::make() {
            return;
        }
        let p = alloc(0x400);
        gl::MSAA.set(4);
        let target = surface(&mut call, p, (W, H), ddraw::RGB565);
        let art = surface(&mut call, p, (40, 30), ddraw::RGB565);
        let mut s = Scene::new(&mut call, target, p);
        s.draw([0, 0, W, H], 0xff12_3456);
        s.fill(target, None, 0x2a5a);
        s.blt(target, None, art, None, false);
        let gl = gl::current().unwrap();
        let (textures, buffers, programs) = RENDER.with_borrow(|r| {
            let r = r.as_ref().unwrap();
            let blits = r.blits.values().map(|t| t.tex);
            (
                blits.chain([r.low, r.color]).collect::<Vec<_>>(),
                [r.depth, r.ms_color.unwrap()],
                [
                    Some(r.program.prog),
                    r.sampled.as_ref().map(|p| p.prog),
                    r.copier.as_ref().map(|c| c.prog),
                ],
            )
        });
        assert_eq!(textures.len(), 3);
        let left = || unsafe {
            // (a program in use stays until another is)
            gl.use_program(None);
            textures.iter().filter(|&&t| gl.is_texture(t)).count()
                + buffers.iter().filter(|&&b| gl.is_renderbuffer(b)).count()
                + programs.iter().flatten().filter(|&&p| gl.is_program(p)).count()
        };
        assert_eq!(left(), 5 + programs.iter().flatten().count());
        thread_gone();
        assert_eq!(left(), 0);
        assert!(RENDER.with_borrow(|r| r.is_none()));
        // one that never drew
        thread_gone();
        gl::MSAA.set(0);
        for s in [target, art] {
            call(ddraw::SURFACE[2].2, &[s]);
        }
    }

    /// What DirectDraw does to a render target gives the pixels it gives on a surface Direct3D
    /// never touches (the same calls on both), and the picture stays on the GPU meanwhile:
    /// fills, blits (colour key, stretched both ways, clipped), draws between them.
    #[cfg(windows)]
    #[test]
    fn directdraw_on_a_render_target() {
        twice(|| {
            let _guard = lock(&DEVICE_TEST);
            let mut call = caller();
            if !gl::make() {
                return;
            }
            let p = alloc(0x400);
            for (fmt, lossless, samples) in [
                (ddraw::RGB565, true, 0),
                (ddraw::RGB565, true, 4),
                (ddraw::RGB555, false, 0),
            ] {
                gl::MSAA.set(samples);
                let target = surface(&mut call, p, (W, H), fmt);
                let twin = surface(&mut call, p, (W, H), fmt);
                let art = surface(&mut call, p, (40, 30), fmt);
                let mut s = Scene::new(&mut call, target, p);
                s.lock(art, None, |a, pitch| {
                    for (x, y) in (0..30).flat_map(|y| (0..40).map(move |x| (x, y))) {
                        let v = if (x / 3 + y / 5) % 3 == 0 { 0x1f } else { x * 1601 + y * 97 };
                        mem().wr16(a + y * pitch + 2 * x, v as u16 & 0x7fff);
                    }
                });
                mem().wr32(p, 0x1f);
                mem().wr32(p + 4, 0x1f);
                assert_eq!((s.call)(ddraw::SURFACE[29].2, &[art, 8, p]), OK);

                // a frame as the game's: old picture, whole fill, blits, then drawing
                s.draw([0, 0, W, H], 0xff12_3456);
                assert!(ahead(target));
                gl::moved();
                let steps: [(Option<[i32; 4]>, Option<[i32; 4]>, bool); 6] = [
                    (Some([3, 2, 43, 32]), None, false),
                    (Some([20, 10, 60, 40]), None, true),
                    (None, None, false),                              // enlarged by 1.6
                    (Some([5, 5, 22, 18]), None, true),               // made smaller
                    (Some([1, 30, 60, 47]), Some([7, 3, 20, 29]), true), // part, both ways
                    (Some([50, 40, 90, 70]), None, true),             // over the edge
                ];
                for d in [target, twin] {
                    s.fill(d, None, 0x2a5a);
                    for (dr, sr, key) in steps {
                        s.blt(d, dr, art, sr, key);
                    }
                    s.fill(d, Some([10, 20, 17, 23]), 0x1234);
                    s.fill(d, Some([-5, 40, 4, 99]), 0x4321);
                }
                assert_eq!(gl::moved(), (vec![], vec![]), "nothing to read or load");
                assert!(!ahead(target), "the pixels are current");
                assert_eq!(s.pixels(target), s.pixels(twin));

                // the framebuffer holds the same: after a draw all of it comes from there
                let mut want = s.pixels(twin);
                s.fill(target, None, 0);
                for (dr, sr, key) in [(None, None, false)].into_iter().chain(steps) {
                    s.blt(target, dr, art, sr, key);
                    s.blt(twin, dr, art, sr, key);
                }
                s.draw([30, 20, 31, 21], 0xffff_ffff);
                want.clear();
                want.extend(s.pixels(twin));
                want[20 * W as usize + 30] = if lossless { 0xffff } else { 0x7fff };
                gl::moved();
                assert_eq!(s.pixels(target), want);
                assert_eq!(gl::moved().0, [W * H]);

                // part filled over a drawn picture: by GL only where it comes back exactly
                s.draw([0, 0, W, H], 0xff80_40c0);
                gl::moved();
                s.fill(target, Some([8, 8, 24, 16]), 0x3def);
                assert_eq!(gl::moved().0.is_empty(), lossless);
                assert_eq!(ahead(target), lossless);
                let px = s.pixels(target);
                assert_eq!(px[8 * W as usize + 8], 0x3def);
                assert_eq!(px[15 * W as usize + 23], 0x3def);
                if lossless {
                    assert_eq!(px[8 * W as usize + 7], rgb565(0x8040c0));
                    assert_eq!(px[16 * W as usize + 8], rgb565(0x8040c0));
                }
            }
            free(p);
        });
    }

    /// Draw, then Lock: the drawn pixels, read once. A small Lock moves only its part, both
    /// ways, and the picture goes on; the target read by a blit into another surface.
    #[cfg(windows)]
    #[test]
    fn reading_a_drawn_picture() {
        twice(|| {
            reading(0);
        });
    }

    #[cfg(windows)]
    #[test]
    fn reading_a_drawn_picture_msaa() {
        twice(|| {
            reading(4);
        });
    }

    #[cfg(windows)]
    fn reading(samples: u32) {
        let _guard = lock(&DEVICE_TEST);
        let mut call = caller();
        if !gl::make() {
            return;
        }
        gl::MSAA.set(samples);
        let p = alloc(0x400);
        let target = surface(&mut call, p, (W, H), ddraw::RGB565);
        let other = surface(&mut call, p, (W, H), ddraw::RGB565);
        let mut s = Scene::new(&mut call, target, p);
        let at = |x: i32, y: i32| (y * W + x) as usize;
        let mut want = vec![rgb565(0x305070); (W * H) as usize];
        let paint = |want: &mut Vec<u16>, r: [i32; 4], c: u16| {
            for y in r[1]..r[3] {
                want[at(r[0], y)..at(r[2], y)].fill(c);
            }
        };
        s.draw([0, 0, W, H], 0xff30_5070);
        s.draw([4, 6, 20, 9], 0xffff_8001);
        paint(&mut want, [4, 6, 20, 9], rgb565(0xff8001));
        gl::moved();
        assert_eq!(s.pixels(target), want);
        assert_eq!(s.pixels(target), want);
        assert_eq!(gl::moved().0, [W * H], "read once");

        // a part: what was drawn there, changed there, and the drawing around it kept
        s.draw([0, 30, W, 40], 0xff00_ff00);
        paint(&mut want, [0, 30, W, 40], rgb565(0x00ff00));
        gl::moved();
        s.lock(target, Some([10, 28, 20, 34]), |a, pitch| {
            assert_eq!(mem().rd16(a), rgb565(0x305070));
            assert_eq!(mem().rd16(a + 2 * pitch + 18), rgb565(0x00ff00));
            mem().wr16(a + 5 * pitch + 2, 0xabcd);
        });
        want[at(11, 33)] = 0xabcd;
        assert_eq!(gl::moved(), (vec![60], vec![60]));
        assert!(ahead(target));
        s.draw([12, 33, 14, 34], 0xffff_ffff);
        paint(&mut want, [12, 33, 14, 34], 0xffff);
        assert_eq!(s.pixels(target), want);

        // a second small Lock of a picture reads all of it, once for all that follow
        s.draw([0, 0, 1, 1], 0xffff_ffff);
        want[0] = 0xffff;
        gl::moved();
        for x in [40, 50, 60] {
            s.lock(target, Some([x, 2, x + 2, 4]), |a, _| mem().wr16(a, 7));
            want[at(x, 2)] = 7;
        }
        assert_eq!(gl::moved(), (vec![W * H], vec![]));

        // the other surface gets the drawn pixels
        s.draw([33, 11, 35, 13], 0xffff_0000);
        paint(&mut want, [33, 11, 35, 13], 0xf800);
        s.blt(other, None, target, None, false);
        assert_eq!(s.pixels(other), want);
        assert_eq!(s.pixels(target), want);
        free(p);
    }

    /// What the alpha test cuts out gets an antialiased edge: computed at each sample, and
    /// where GL cannot do that by coverage. Not without a depth test (2D: hard as before).
    #[cfg(windows)]
    #[test]
    fn cutouts_are_antialiased() {
        twice(|| {
            let _guard = lock(&DEVICE_TEST);
            let mut call = caller();
            if !gl::make() {
                return;
            }
            gl::MSAA.set(4);
            let p = alloc(0x400);
            let target = surface(&mut call, p, (W, H), ddraw::RGB565);
            let art = surface(&mut call, p, (8, 8), [0x41, 0x0f00, 0x00f0, 0x000f, 0xf000]);
            let mut s = Scene::new(&mut call, target, p);
            // white, the left half transparent
            s.lock(art, None, |a, pitch| {
                for (x, y) in (0..8).flat_map(|y| (0..8).map(move |x| (x, y))) {
                    mem().wr16(a + y * pitch + 2 * x, if x < 4 { 0x0fff } else { 0xffff });
                }
            });
            let dev = s.dev;
            for (k, v) in [(TSS_MAGFILTER, 2), (TSS_MINFILTER, 2), (TSS_ADDRESSU, 3)] {
                (s.call)(dev_set_texture_stage_state, &[dev, 0, k as u32, v]);
            }
            (s.call)(dev_set_render_state, &[dev, RS_ALPHAREF as u32, 0x60]);
            (s.call)(dev_set_render_state, &[dev, RS_ALPHAFUNC as u32, 5]);
            // a row of the picture (green, 0...63). The alpha crosses the reference in the middle
            // of column 31.
            let mut row = |depth: u32| {
                for (k, v) in [(RS_ALPHATESTENABLE, 0), (RS_ZENABLE, 0)] {
                    (s.call)(dev_set_render_state, &[dev, k as u32, v]);
                }
                (s.call)(dev7_set_texture, &[dev, 0, 0]);
                s.draw([0, 0, W, H], 0xff00_0000);
                for (k, v) in [(RS_ALPHATESTENABLE, 1), (RS_ZENABLE, depth)] {
                    (s.call)(dev_set_render_state, &[dev, k as u32, v]);
                }
                (s.call)(dev7_set_texture, &[dev, 0, art]);
                let v = s.p + 0x100;
                for (k, (x, y)) in (0..).zip([(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0f32)]) {
                    let words = [x * 65.0 - 0.5, y * 48.0 - 0.5, 0.0, 1.0].map(f32::to_bits);
                    let all = words.into_iter().chain([u32::MAX, 0, x.to_bits(), y.to_bits()]);
                    for (i, w) in (0..).zip(all) {
                        mem().wr32(v + 32 * k + 4 * i, w);
                    }
                }
                assert_eq!((s.call)(dev_draw_primitive, &[dev, 5, 0x1c4, v, 4, 0]), OK);
                let px = s.pixels(target);
                px[24 * W as usize..][..W as usize].iter().map(|v| v >> 5 & 63).collect::<Vec<_>>()
            };
            let smooth = |r: &[u16]| {
                assert!(r[..31].iter().all(|&v| v == 0), "{r:?}");
                assert!(r[32..].iter().all(|&v| v == 63), "{r:?}");
                assert!((12..=52).contains(&r[31]), "{r:?}");
            };
            let hard = |r: &[u16]| assert!(r.iter().all(|&v| v == 0 || v == 63), "{r:?}");
            hard(&row(0));
            smooth(&row(1));
            assert_eq!(last_cut(), Cut::Sampled);
            // GL without shading at each sample
            now(|| {
                render(|r, gl| super::super::gl::delete_program(gl, r.sampled.take().unwrap().prog))
            });
            smooth(&row(1));
            assert_eq!(last_cut(), Cut::Covered);
            hard(&row(0));
            gl::MSAA.set(0);
            free(p);
        });
    }

    /// Draws whose state has not changed are added to the waiting ones without a look at it
    /// (`join`), and whatever does change is seen: a state, a state set back, the texture's
    /// pixels, another texture, the target's pixels.
    #[cfg(windows)]
    #[test]
    fn draws_join_while_nothing_changes() {
        twice(|| {
            let _guard = lock(&DEVICE_TEST);
            let mut call = caller();
            if !gl::make() {
                return;
            }
            let p = alloc(0x400);
            let target = surface(&mut call, p, (W, H), ddraw::RGB565);
            let arts = [0, 1].map(|_| surface(&mut call, p, (8, 8), ddraw::RGB565));
            let mut s = Scene::new(&mut call, target, p);
            let paint = |s: &mut Scene<_>, art: u32, c: u16| {
                s.lock(art, None, |a, pitch| {
                    (0..64).for_each(|k| mem().wr16(a + k / 8 * pitch + k % 8 * 2, c));
                });
            };
            paint(&mut s, arts[0], 0xf800);
            paint(&mut s, arts[1], 0x001f);
            s.fill(target, None, 0);
            let dev = s.dev;
            let waiting = || {
                now(|| render(|r, _| r.batch.as_ref().map_or(0, |b| b.1.len()))).unwrap()
            };
            (s.call)(dev_set_render_state, &[dev, RS_ZENABLE as u32, 1]);
            (s.call)(dev_set_render_state, &[dev, RS_ZFUNC as u32, 8]);
            (s.call)(dev7_set_texture, &[dev, 0, arts[0]]);
            let column = |k: i32| [4 * k, 0, 4 * k + 4, H];
            s.draw(column(0), 0xffff_ffff);
            s.draw(column(1), 0xffff_ffff);
            // the same again is no change
            (s.call)(dev7_set_texture, &[dev, 0, arts[0]]);
            (s.call)(dev_set_render_state, &[dev, RS_ZFUNC as u32, 8]);
            s.draw(column(2), 0xffff_ffff);
            assert_eq!(waiting(), 18, "one batch");
            // the texture's pixels, with no call to the device
            paint(&mut s, arts[0], 0x07e0);
            s.draw(column(3), 0xffff_ffff);
            assert_eq!(waiting(), 6);
            (s.call)(dev7_set_texture, &[dev, 0, arts[1]]);
            s.draw(column(4), 0xffff_ffff);
            // added to what is there
            for (k, v) in [(RS_ALPHABLENDENABLE, 1), (RS_SRCBLEND, 2), (RS_DESTBLEND, 2)] {
                (s.call)(dev_set_render_state, &[dev, k as u32, v]);
            }
            s.draw(column(0), 0xffff_ffff);
            (s.call)(dev_set_render_state, &[dev, RS_ALPHABLENDENABLE as u32, 0]);
            s.draw(column(1), 0xffff_ffff);
            let row = |px: Vec<u16>| (0..6).map(|k| px[4 * k + 1]).collect::<Vec<_>>();
            assert_eq!(row(s.pixels(target)), [0xf81f, 0x001f, 0xf800, 0x07e0, 0x001f, 0]);
            // the target written by DirectDraw: the next draw is over the new pixels
            s.draw(column(2), 0xffff_ffff);
            s.fill(target, None, 0xffff);
            s.draw(column(5), 0xffff_ffff);
            assert_eq!(row(s.pixels(target)), [0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0x001f]);
            free(p);
        });
    }

    /// More draws than one `Work` takes, with other states and with the same, other pixels of
    /// their texture and blits between them: all in their order.
    #[cfg(windows)]
    #[test]
    fn many_draws_in_their_order() {
        twice(|| {
            let _guard = lock(&DEVICE_TEST);
            let mut call = caller();
            if !gl::make() {
                return;
            }
            let p = alloc(0x400);
            let target = surface(&mut call, p, (W, H), ddraw::RGB565);
            let art = surface(&mut call, p, (8, 8), ddraw::RGB565);
            let sign = surface(&mut call, p, (4, 4), ddraw::RGB565);
            let mut s = Scene::new(&mut call, target, p);
            s.fill(target, None, 0);
            let dev = s.dev;
            (s.call)(dev7_set_texture, &[dev, 0, art]);
            let mut want = vec![0u16; (W * H) as usize];
            let mut paint = |r: [i32; 4], c: u16| {
                for (x, y) in (r[1]..r[3]).flat_map(|y| (r[0]..r[2]).map(move |x| (x, y))) {
                    want[(y * W + x) as usize] = c;
                }
            };
            let mut color = 0;
            for k in 0..9000i32 {
                // (the first thousand each with a state of its own)
                if k < 1000 {
                    (s.call)(dev_set_render_state, &[dev, RS_ZFUNC as u32, 1 + k as u32 % 2]);
                }
                if k % 90 == 0 {
                    color = (k * 7919) as u16;
                    for a in [art, sign] {
                        s.lock(a, None, |a, pitch| {
                            let side = pitch / 2;
                            (0..side * side).for_each(|i| mem().wr16(a + 2 * i, color));
                        });
                    }
                }
                let (x, y) = (k * 5 % (W - 3), k * 11 % (H - 3));
                s.draw([x, y, x + 3, y + 3], 0xffff_ffff);
                paint([x, y, x + 3, y + 3], color);
                if k % 130 == 0 {
                    s.blt(target, Some([y, x / 2, y + 4, x / 2 + 4]), sign, None, false);
                    paint([y, x / 2, y + 4, x / 2 + 4], color);
                }
            }
            assert!(s.pixels(target) == want);
            free(p);
        });
    }

    /// How the last draw was cut out.
    #[cfg(windows)]
    fn last_cut() -> Cut {
        now(|| render(|r, _| r.last_cut)).unwrap()
    }

    /// A window larger than the target: what DirectDraw wrote is read as written, though the
    /// framebuffer has other pixels.
    #[cfg(windows)]
    #[test]
    fn enlarged_picture() {
        twice(|| {
            let _guard = lock(&DEVICE_TEST);
            let mut call = caller();
            if !gl::make() {
                return;
            }
            let p = alloc(0x400);
            let target = surface(&mut call, p, (W, H), ddraw::RGB565);
            let art = surface(&mut call, p, (W, H), ddraw::RGB565);
            let mut s = Scene::new(&mut call, target, p);
            let mut noise = Vec::new();
            s.lock(art, None, |a, _| {
                for k in 0..(W * H) as u32 {
                    noise.push((k * 40503 >> 3) as u16);
                    mem().wr16(a + 2 * k, noise[k as usize]);
                }
            });
            s.view = (96, 72);
            s.draw([0, 0, W, H], 0xff80_8080);
            assert_eq!(now(|| render(|r, _| r.phys)), Some((96, 72)));
            gl::moved();
            s.fill(target, None, 0x07e0);
            assert_eq!(gl::moved(), (vec![], vec![]));
            s.draw([0, 0, 1, 1], 0xff00_ff00);
            assert_eq!(gl::moved(), (vec![], vec![]), "the whole fill needs no load at any size");
            assert!(s.pixels(target).iter().all(|&v| v == 0x07e0));
            s.fill(target, None, 0);
            s.blt(target, None, art, None, false);
            assert_eq!(s.pixels(target), noise);
            free(p);
        });
    }

    /// Which draws are enlarged 2D rectangles, and what they show.
    #[test]
    fn enlarged_rectangles() {
        let quad = |x: [f32; 2], y: [f32; 2], u: [f32; 2], v: [f32; 2]| {
            [(0, 0), (1, 0), (0, 1), (1, 0), (1, 1), (0, 1)].map(|(i, j)| Vertex {
                pos: [x[i], y[j], 1.0, 1.0],
                uv: [[u[i], v[j]], [0.0; 2]],
                diffuse: !0,
                specular: 0,
            })
        };
        let q = quad([10.0, 34.0], [5.0, 29.0], [0.0, 0.75], [0.25, 1.0]);
        assert_eq!(enlarged_texels(&q, (32, 32), (3.0, 3.0)), Some([0, 8, 23, 31]));
        assert_eq!(enlarged_texels(&q, (32, 32), (1.0, 1.0)), None, "texel by pixel");
        let mirrored = quad([10.0, 34.0], [5.0, 29.0], [0.75, 0.0], [0.25, 1.0]);
        assert_eq!(enlarged_texels(&mirrored, (32, 32), (3.0, 3.0)), Some([0, 8, 23, 31]));
        let repeated = quad([10.0, 74.0], [5.0, 29.0], [0.0, 2.0], [0.25, 1.0]);
        assert_eq!(enlarged_texels(&repeated, (32, 32), (3.0, 3.0)), None);
        let mut turned = q;
        turned[0].pos[0] += 1.0;
        assert_eq!(enlarged_texels(&turned, (32, 32), (3.0, 3.0)), None);
        assert_eq!(enlarged_texels(&q[..3], (32, 32), (3.0, 3.0)), None);
    }

    /// A blitted icon in a finer framebuffer: no squares, the colour of a transparent texel
    /// nowhere, its inside as it was.
    #[cfg(windows)]
    #[test]
    fn an_enlarged_icon_is_smooth() {
        twice(|| {
            const K: i32 = 3;
            let _guard = lock(&DEVICE_TEST);
            let mut call = caller();
            if !gl::make() {
                return;
            }
            let p = alloc(0x400);
            let target = surface(&mut call, p, (W, H), ddraw::RGB565);
            let mut s = Scene::new(&mut call, target, p);
            s.view = ((W * K) as u32, (H * K) as u32);
            // a white triangle on the key colour, magenta
            let icon = surface(&mut s.call, p, (16, 16), ddraw::RGB565);
            s.lock(icon, None, |a, pitch| {
                for (x, y) in (0..16u32).flat_map(|y| (0..16u32).map(move |x| (x, y))) {
                    mem().wr16(a + y * pitch + 2 * x, if x <= y { 0xffff } else { 0xf81f });
                }
            });
            s.draw([0, 0, W, H], 0xff00_0000);
            let info = ddraw::info(icon).unwrap();
            assert!(info.w == 16);
            assert!(blit(target, icon, [8, 8, 24, 24], [0, 0, 16, 16], Some((0xf81f, 0xf81f))));
            let px = framebuffer();
            let at = |x: i32, y: i32| px[((H * K - 1 - y) * W * K + x) as usize] & 0xff_ffff;
            assert!(px.iter().all(|&c| {
                let [r, g, b, _] = c.to_le_bytes();
                r.abs_diff(g) <= 2 && r.abs_diff(b) <= 2
            }), "no key colour at the edge");
            assert_eq!(at(8 * K + 6, 20 * K), 0xff_ffff, "inside");
            assert_eq!(at(22 * K, 9 * K), 0, "outside");
            let between = px.iter().filter(|&&c| !matches!(c & 0xff_ffff, 0 | 0xff_ffff)).count();
            assert!(between > 40, "{between} pixels between");
            free(p);
        });
    }

    /// All pixels of the framebuffer, first row at the bottom.
    #[cfg(windows)]
    fn framebuffer() -> Vec<u32> {
        let read = |r: &mut Render, gl: &glow::Context| {
            r.flush_batch(gl);
            r.resolve(gl);
            let (w, h) = (r.phys.0 as i32, r.phys.1 as i32);
            let mut px = vec![0u8; (w * h * 4) as usize];
            unsafe {
                let from = if r.samples > 0 { r.resolve_fbo } else { r.fbo };
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(from));
                gl.read_pixels(
                    0,
                    0,
                    w,
                    h,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut px)),
                );
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(r.fbo));
            }
            px.chunks_exact(4).map(|p| u32::from_le_bytes(p.try_into().unwrap())).collect()
        };
        now(|| render(read)).unwrap()
    }

    /// A window larger than the target: writing a few pixels of a drawn picture (Lock of all
    /// of it, a fill of a part) leaves the rest as fine as it was drawn.
    #[cfg(windows)]
    #[test]
    fn an_enlarged_picture_stays_fine() {
        twice(|| {
            enlarged_and_written(0);
        });
    }

    #[cfg(windows)]
    #[test]
    fn an_enlarged_picture_stays_fine_msaa() {
        twice(|| {
            enlarged_and_written(4);
        });
    }

    #[cfg(windows)]
    fn enlarged_and_written(samples: u32) {
        const K: i32 = 3;
        let _guard = lock(&DEVICE_TEST);
        let mut call = caller();
        if !gl::make() {
            return;
        }
        gl::MSAA.set(samples);
        let p = alloc(0x400);
        let target = surface(&mut call, p, (W, H), ddraw::RGB565);
        let mut s = Scene::new(&mut call, target, p);
        s.view = ((W * K) as u32, (H * K) as u32);
        // art finer than the target's pixels: a texture of as many texels as the framebuffer
        let art = surface(&mut s.call, p, (W * K, H * K), ddraw::RGB565);
        s.lock(art, None, |a, pitch| {
            for (x, y) in (0..(H * K) as u32).flat_map(|y| (0..(W * K) as u32).map(move |x| (x, y))) {
                mem().wr16(a + y * pitch + 2 * x, if (x + y) % 2 == 0 { 0xffff } else { 0x001f });
            }
        });
        s.draw([0, 0, W, H], 0xff00_0000);
        s.blt(target, None, art, None, false);
        let mut want = framebuffer();
        assert!(want.contains(&0xffff_ffff) && want.contains(&0xffff_0000), "fine as drawn");
        // the target's rectangle in the framebuffer
        let paint = |want: &mut Vec<u32>, r: [i32; 4], c: u32| {
            for y in (H - r[3]) * K..(H - r[1]) * K {
                let row = (y * W * K) as usize;
                want[row + (r[0] * K) as usize..row + (r[2] * K) as usize].fill(c);
            }
        };
        let write = |r: [i32; 4], v: u16| {
            move |a: u32, pitch: u32| {
                for (x, y) in (r[1]..r[3]).flat_map(|y| (r[0]..r[2]).map(move |x| (x, y))) {
                    mem().wr16(a + y as u32 * pitch + 2 * x as u32, v);
                }
            }
        };
        gl::moved();
        s.lock(target, None, write([20, 10, 30, 12], 0xf800));
        s.lock(target, None, write([40, 40, 41, 47], 0x07e0));
        paint(&mut want, [20, 10, 30, 12], 0xff00_00ff);
        paint(&mut want, [40, 40, 41, 47], 0xff00_ff00);
        s.draw([0, 0, 2, 2], 0xffff_0000);
        paint(&mut want, [0, 0, 2, 2], 0xff00_00ff);
        assert!(framebuffer() == want, "{samples} samples: Lock");
        assert_eq!(gl::moved(), (vec![W * H], vec![]), "read once, nothing loaded");
        // (still to be shown from the GPU)
        assert!(ahead(target));

        s.fill(target, Some([50, 4, 60, 9]), 0x07e0);
        paint(&mut want, [50, 4, 60, 9], 0xff00_ff00);
        s.draw([2, 2, 4, 4], 0xffff_0000);
        paint(&mut want, [2, 2, 4, 4], 0xff00_00ff);
        assert!(framebuffer() == want, "{samples} samples: fill");
        assert_eq!(gl::moved(), (vec![], vec![]));

        // a Lock sees all that was drawn and written, also after nothing was changed in one
        s.lock(target, None, |_, _| {});
        let px = s.pixels(target);
        let at = |x: i32, y: i32| px[(y * W + x) as usize];
        assert_eq!([at(1, 1), at(3, 3), at(25, 11)], [0xf800; 3]);
        assert_eq!([at(40, 43), at(55, 6)], [0x07e0; 2]);
        assert!(framebuffer() == want, "{samples} samples: nothing changed");
        gl::MSAA.set(0);
        free(p);
    }

    /// Two threads with a context each on the same target, one after the other (the loading
    /// screen): each sees what the other drew once it is read, and a fill at once.
    #[cfg(windows)]
    #[test]
    fn two_threads_on_a_target() {
        twice(|| {
            let _guard = lock(&DEVICE_TEST);
            let mut call = caller();
            if !gl::make() {
                return;
            }
            let p = alloc(0x400);
            let target = surface(&mut call, p, (W, H), ddraw::RGB565);
            let mut s = Scene::new(&mut call, target, p);
            s.draw([0, 0, W, H], 0xffff_ffff);
            s.fill(target, None, 0x001f);
            let dev = s.dev;
            std::thread::spawn(move || {
                assert!(gl::make());
                let mut s = Scene { call: caller(), p: alloc(0x400), dev, view: (W as u32, H as u32) };
                assert!(s.pixels(target).iter().all(|&v| v == 0x001f));
                s.draw([0, 0, 8, 8], 0xffff_0000);
                let px = s.pixels(target);
                assert_eq!((px[0], px[8]), (0xf800, 0x001f));
            })
            .join()
            .unwrap();
            s.draw([8, 0, 16, 8], 0xff00_ff00);
            let px = s.pixels(target);
            assert_eq!((px[0], px[8], px[16]), (0xf800, 0x07e0, 0x001f));
            free(p);
        });
    }

    // Keep tests using the one active device independent under parallel cargo test.
    static DEVICE_TEST: Mutex<()> = Mutex::new(());

    fn caller() -> impl FnMut(fn(&mut Cpu) -> u32, &[u32]) -> u32 {
        super::super::reserve_memory();
        let m = mem();
        let mut c = Cpu::new(m);
        c.r[recomp::rt::ESP] = alloc(0x40);
        move |f, args| {
            for (k, &a) in args.iter().enumerate() {
                m.wr32(c.r[recomp::rt::ESP] + 4 + 4 * k as u32, a);
            }
            f(&mut c)
        }
    }

    fn check_depth_default((_, nargs, create): Import) {
        let _guard = lock(&DEVICE_TEST);
        let mut call = caller();
        let m = mem();
        let (desc, out) = (alloc(124), alloc(4));
        m.slice(desc, 124).fill(0);
        m.wr32(desc, 124);
        m.wr32(desc + 4, 7); // DDSD_CAPS | DDSD_HEIGHT | DDSD_WIDTH
        m.wr32(desc + 8, 12);
        m.wr32(desc + 12, 16);
        // DDSCAPS_3DDEVICE and DDSCAPS_ZBUFFER
        let [target, depth] = [0x2000, 0x20000].map(|caps| {
            m.wr32(desc + 0x68, caps);
            assert_eq!(call(ddraw::DDRAW7[6].2, &[0, desc, out, 0]), OK);
            m.rd32(out)
        });
        let release = ddraw::SURFACE[2].2;
        let attach = ddraw::SURFACE[3].2;
        let detach = ddraw::SURFACE[8].2;
        let get_attached = ddraw::SURFACE[12].2;
        let args = [0, 0, target, out, 0];
        let args = &args[..nargs as usize];
        assert_eq!(call(attach, &[target, depth]), OK);
        assert_eq!(call(release, &[depth]), 1); // only the attachment holds it now
        assert_eq!(call(create, args), OK);
        let dev = m.rd32(out);
        assert_eq!(call(dev_get_render_state, &[dev, RS_ZENABLE as u32, out]), OK);
        assert_eq!(m.rd32(out), 1);
        assert_eq!(call(get_attached, &[target, desc + 0x68, out]), OK);
        assert_eq!(m.rd32(out), depth);
        // Detaching affects the next device, not the current render state.
        assert_eq!(call(detach, &[target, 0, depth]), OK);
        assert_eq!(call(dev_get_render_state, &[dev, RS_ZENABLE as u32, out]), OK);
        assert_eq!(m.rd32(out), 1);
        assert_eq!(call(create, args), OK);
        let dev = m.rd32(out);
        assert_eq!(call(dev_get_render_state, &[dev, RS_ZENABLE as u32, out]), OK);
        assert_eq!(m.rd32(out), 0);
        // Reattach the reference from GetAttachedSurface, then destroy the target.
        assert_eq!(call(attach, &[target, depth]), OK);
        assert_eq!(call(release, &[depth]), 1);
        assert_eq!(call(release, &[target]), 0);
        assert!(ddraw::info(depth).is_none());
        free(desc);
        free(out);
    }

    #[test]
    fn d3d6_depth_default() {
        check_depth_default(D3D3[8]);
    }

    #[test]
    fn d3d7_depth_default() {
        check_depth_default(D3D7[4]);
    }

    #[test]
    fn device_state_shared_until_recreated() {
        let _guard = lock(&DEVICE_TEST);
        let mut call = caller();
        let m = mem();
        let out = alloc(64);
        assert_eq!(call(d3d7_create_device, &[0, 0, 123, out]), OK);
        let dev = m.rd32(out);
        let rect = [12, 34, 400, 300, 0.25f32.to_bits(), 0.75f32.to_bits()];
        let mut world = IDENTITY;
        world[12] = 42.0;
        std::thread::spawn(move || {
            let mut call = caller();
            let p = alloc(64);
            call(dev_set_render_state, &[dev, RS_FOGENABLE as u32, 1]);
            call(dev_set_texture_stage_state, &[dev, 1, TSS_COLOROP as u32, 4]);
            call(dev7_set_texture, &[dev, 1, 456]);
            for (i, v) in rect.into_iter().enumerate() {
                mem().wr32(p + i as u32 * 4, v);
            }
            call(dev7_set_viewport, &[dev, p]);
            for (i, v) in world.into_iter().enumerate() {
                mem().wr32(p + i as u32 * 4, v.to_bits());
            }
            call(dev7_set_transform, &[dev, 1, p]);
            call(dev7_light_enable, &[dev, 7, 1]);
        })
        .join()
        .unwrap();

        call(dev_get_render_state, &[dev, RS_FOGENABLE as u32, out]);
        assert_eq!(m.rd32(out), 1);
        call(dev_get_texture_stage_state, &[dev, 1, TSS_COLOROP as u32, out]);
        assert_eq!(m.rd32(out), 4);
        call(dev7_get_texture, &[dev, 1, out]);
        assert_eq!(m.rd32(out), 456);
        call(dev7_get_viewport, &[dev, out]);
        assert_eq!(std::array::from_fn(|i| m.rd32(out + i as u32 * 4)), rect);
        call(dev7_get_transform, &[dev, 1, out]);
        assert_eq!(read_matrix(out), world);
        assert!(device().fixed.lights[&7].1);

        assert_eq!(call(d3d7_create_device, &[0, 0, 789, out]), OK);
        let fresh = device();
        assert_eq!(fresh.state.target, 789);
        assert_eq!(fresh.state.rs[RS_LIGHTING], 1);
        assert_eq!(fresh.state.rs[RS_FOGENABLE], 0);
        assert_eq!(fresh.state.rs[RS_FOGTABLEEND], 1.0f32.to_bits());
        assert_eq!(fresh.state.rs[RS_FOGTABLEDENSITY], 1.0f32.to_bits());
        assert_eq!(&fresh.state.rs[53..60], &[1, 1, 1, 8, 0, u32::MAX, u32::MAX]);
        assert_eq!(&fresh.state.rs[145..147], &[1, 2]);
        assert_eq!(fresh.state.tss[0][TSS_ADDRESS], 1);
        assert_eq!(fresh.state.tss[1][TSS_MAXANISOTROPY], 1);
        assert_eq!(fresh.state.tss[1][TSS_COLOROP], 1);
        assert_eq!(fresh.state.tex[1], 0);
        assert_eq!(fresh.state.viewport, [0, 0, 640, 480]);
        assert_eq!(fresh.fixed.z, (0.0, 1.0));
        assert_eq!(fresh.fixed.world, IDENTITY);
        assert!(fresh.fixed.lights.is_empty());
    }

    /// A game's calls as it makes them (through guest memory), without a window: DirectX 5's
    /// texture blend set as stage 0's states, ADDRESS setting both directions, a viewport made
    /// current, a material's colour, a vertex buffer's size, a texture object and its surface.
    #[test]
    fn device_state_from_calls() {
        let _guard = lock(&DEVICE_TEST);
        let mut call = caller();
        *device() = Device::new(0, false);
        let m = mem();
        let (out, dev) = (alloc(4), 0);

        // D3DRENDERSTATE_TEXTUREMAPBLEND modulate: the texture times the diffuse colour, alpha
        // the texture's if it has one (`TOP_TEXTURE_ALPHA_OR_DIFFUSE`)
        call(dev_set_render_state, &[dev, RS_TEXTUREMAPBLEND as u32, 2]);
        call(dev_set_texture_stage_state, &[dev, 0, TSS_ADDRESS as u32, 3]);
        {
            let st = device().state.clone();
            let t = &st.tss[0];
            assert_eq!([t[TSS_COLOROP], t[TSS_COLORARG1], t[TSS_COLORARG2]], [4, 2, 0]);
            assert_eq!(t[TSS_ALPHAOP], TOP_TEXTURE_ALPHA_OR_DIFFUSE);
            assert_eq!((t[TSS_ADDRESSU], t[TSS_ADDRESSV]), (3, 3));
        }
        call(dev_get_texture_stage_state, &[dev, 0, TSS_ADDRESSV as u32, out]);
        assert_eq!(m.rd32(out), 3);

        // a viewport of 320 x 240 at (16, 8), made current
        assert_eq!(call(d3d_create_viewport, &[0, out, 0]), OK);
        let vp = m.rd32(out);
        let desc = alloc(44);
        for (k, v) in [16, 8, 320, 240].into_iter().enumerate() {
            m.wr32(desc + 4 + 4 * k as u32, v);
        }
        call(vp_set_viewport, &[vp, desc]);
        call(dev_set_current_viewport, &[dev, vp]);
        assert_eq!(device().state.viewport, [16, 8, 320, 240]);
        m.slice(desc, 44).fill(0);
        call(vp_get_viewport2, &[vp, desc]);
        assert_eq!(m.rd32(desc + 12), 320);
        assert_eq!(f32::from_bits(m.rd32(desc + 0x14)), -1.0);

        // a material's diffuse colour (four floats) as ARGB, and back
        assert_eq!(call(d3d_create_material, &[0, out, 0]), OK);
        let mat = m.rd32(out);
        let d3dmat = alloc(68);
        m.wr32(d3dmat, 68);
        for (k, v) in [1.0f32, 0.5, 0.0, 1.0].into_iter().enumerate() {
            m.wr32(d3dmat + 4 + 4 * k as u32, v.to_bits());
        }
        call(mat_set_material, &[mat, d3dmat]);
        assert_eq!(MATERIALS.lock().unwrap()[&mat], 0xffff_8000);
        m.slice(d3dmat + 4, 64).fill(0);
        call(mat_get_material, &[mat, d3dmat]);
        assert_eq!(f32::from_bits(m.rd32(d3dmat + 4)), 1.0);

        // a vertex buffer of ten TL vertices: Lock gives its memory and size
        let vbdesc = alloc(16);
        m.wr32(vbdesc, 16);
        m.wr32(vbdesc + 8, 0x1c4);
        m.wr32(vbdesc + 12, 10);
        assert_eq!(call(d3d_create_vertex_buffer, &[0, vbdesc, out, 0, 0]), OK);
        let vb = m.rd32(out);
        let (data, size) = (alloc(4), alloc(4));
        assert_eq!(call(vb_lock, &[vb, 0, data, size]), OK);
        assert_ne!(m.rd32(data), 0);
        assert_eq!(m.rd32(size), 320);

        // one texture object per surface; asked for a surface interface it gives the surface
        let surface = 0x1234_5670;
        let tex = texture_of(surface);
        assert_eq!(texture_of(surface), tex);
        let iid = alloc(16);
        m.wr32(iid, 0x0b2b_8630);
        assert_eq!(call(tex_query_interface, &[tex, iid, out]), OK);
        assert_eq!(m.rd32(out), surface);
        call(dev_set_texture, &[dev, 1, tex]);
        assert_eq!(device().state.tex[1], surface);
        surface_gone(surface);
        assert_eq!(surface_of(tex), 0);
    }
}
