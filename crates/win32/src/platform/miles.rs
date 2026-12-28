//! Miles Sound System (`mss32.dll`, version 5 and 6): digital samples, 2D and 3D, played from
//! guest memory through the mixer in `dsound.rs` (`dsound::Sample`).
//!
//! The 3D samples use the one provider we offer ("Miles Fast 2D Positional Audio", the
//! provider every Miles install has): a sample's place as the listener has it (`Listener`: at
//! the origin, looking along +z, +x to the right, until the game moves it) gives its volume (full
//! within the minimum distance, then falling as min / distance, silent past the maximum) and
//! its pan (from x / distance).
//!
//! Sample files (`AIL_set_sample_file`) are RIFF/WAVE in guest memory: PCM plays where it is,
//! IMA ADPCM (tag 0x11) and MS ADPCM (tag 2) are decoded once into a guest block of their own.
//! RAD's movie players (Smacker, Bink) stream their sound through double buffering
//! (`AIL_sample_buffer_ready`, `AIL_load_sample_buffer`), and get these functions by
//! GetProcAddress on "MSS32.DLL". Timers are host threads calling the guest callback.
//! Streams and Redbook (CD audio) are not opened by any game yet: their close and volume
//! functions do nothing. `--ail-log 1` logs the calls.

use super::{Import, alloc, arg, free, guest_call, log, mem, new_cstr};
use recomp::rt::Cpu;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

fn trace() -> bool {
    static T: OnceLock<bool> = OnceLock::new();
    *T.get_or_init(|| recomp::config::env_on("AIL_LOG"))
}

macro_rules! ail_log {
    ($($t:tt)*) => { if trace() { log!($($t)*) } };
}

// sample status
const SMP_FREE: u32 = 1;
const SMP_DONE: u32 = 2;
const SMP_PLAYING: u32 = 4;
const SMP_STOPPED: u32 = 8;

/// One sample handle, 2D or 3D (the key is its guest block, which the game only passes back).
#[derive(Clone)]
struct Sample {
    data: u32,
    bytes: u32,
    rate: u32,
    channels: u32,
    bits: u32,
    /// 8-bit samples are signed (DIG_PCM_SIGN)
    signed8: bool,
    /// double buffering (AIL_load_sample_buffer)
    stream: Stream,
    /// AIL_set_sample_user_data's values
    user: [u32; 8],
    /// 0...127
    volume: u32,
    /// 0 left ... 64 centre ... 127 right (2D)
    pan: u32,
    /// 0: for ever, else times played
    loop_count: u32,
    /// where AIL_resume_sample begins in the data (bytes): AIL_set_sample_ms_position
    from: u32,
    status: u32,
    /// a 3D sample: its place and distances (max front, min front, max back, min back: the
    /// front pair for places ahead of the listener, z >= 0), and the distances' words as the
    /// game passed them (AIL_3D_sample_distances gives them back)
    three_d: bool,
    pos: [f32; 3],
    dist: [f32; 4],
    dist_raw: [u32; 4],
}

/// The two buffers of a stream, as mss32.dll 6 keeps them in the sample (its offsets).
#[derive(Clone, Default)]
struct Stream {
    /// a buffer was loaded since the sample was set up or started otherwise (+6Ch is 2)
    on: bool,
    /// the buffers loaded and not played to their end, the one that plays first
    queued: VecDeque<u32>,
    /// the buffer that plays, or played last (+38h)
    current: u32,
    /// what AIL_sample_buffer_ready gave out last (+3Ch)
    asked: Asked,
    /// a load of 0 bytes into this buffer: the stream ends before it (+24h, +28h)
    end: [bool; 2],
    /// the current buffer is over and the other holds nothing new (+40h)
    starved: bool,
    /// since when it is starved, as far as not counted in `behind` (`kernel32::guest_us`)
    dry_from: Option<u64>,
    /// how long it was starved since that was last reported, in µs
    behind: u64,
}

/// Breaks in a stream are reported (AIL_sample_buffer_info) once they add up to this (µs).
const BEHIND_LIMIT: u64 = 100_000;

/// How far AIL_sample_buffer_ready has given out buffers.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum Asked {
    /// none yet (-2)
    #[default]
    Nothing,
    /// buffer 0 (-1)
    First,
    /// the other one while this one was current
    During(u32),
}

/// A distance word of AIL_set_3D_sample_distances: games written for Miles 5.0h may pass
/// integers (pushed as immediates, such as 200 and 63), not floats; read as floats they are
/// denormals far under one unit, which put every sound past its maximum distance and
/// silenced it. A word whose exponent is zero (a denormal, or 0) is taken as an integer.
fn distance(w: u32) -> f32 {
    if w & 0x7f80_0000 == 0 { w as i32 as f32 } else { f32::from_bits(w) }
}

impl Sample {
    fn new(three_d: bool) -> Sample {
        Sample {
            data: 0,
            bytes: 0,
            rate: 22050,
            channels: 1,
            bits: 16,
            signed8: false,
            stream: Stream::default(),
            user: [0; 8],
            volume: 127,
            pan: 64,
            loop_count: 1,
            from: 0,
            status: SMP_DONE,
            three_d,
            pos: [0.0; 3],
            dist: [100.0, 1.0, 100.0, 1.0],
            dist_raw: [100.0f32, 1.0, 100.0, 1.0].map(f32::to_bits),
        }
    }

    /// Left and right gain: volume in proportion times the master volume; pan as Miles'
    /// linear balance, or from the place of a 3D sample.
    fn gain(&self) -> [f32; 2] {
        let master = *MASTER.lock().unwrap() as f32 / 127.0;
        let mut v = self.volume.min(127) as f32 / 127.0 * master;
        let p = if self.three_d {
            let [x, y, z] = LISTENER.lock().unwrap().seen(self.pos);
            let d = (x * x + y * y + z * z).sqrt();
            let [max, min] = if z >= 0.0 {
                [self.dist[0], self.dist[1]]
            } else {
                [self.dist[2], self.dist[3]]
            };
            if d > max {
                v = 0.0;
            } else if d > min {
                v *= min.max(0.001) / d;
            }
            if d > 0.001 { 0.5 + 0.5 * (x / d) } else { 0.5 }
        } else {
            self.pan.min(127) as f32 / 127.0
        };
        [v * (2.0 * (1.0 - p)).min(1.0), v * (2.0 * p).min(1.0)]
    }

    fn start(&self, key: u32) {
        if self.data == 0 || self.bytes == 0 {
            return;
        }
        super::dsound::sample_start(
            key,
            &super::dsound::Sample {
                data: self.data,
                bytes: self.bytes,
                rate: self.rate,
                channels: self.channels,
                bits: self.bits,
                signed8: self.signed8,
                gain: self.gain(),
                loops: if self.loop_count == 0 {
                    u32::MAX
                } else {
                    self.loop_count - 1
                },
                from: self.from,
            },
        );
    }
}

static SAMPLES: Mutex<BTreeMap<u32, Sample>> = Mutex::new(BTreeMap::new());

/// The 3D listener (AIL_open_3D_listener): where it is, where it looks and what is up for it.
/// Until a game opens and moves one it is at the origin looking along +z, +y up: a sample's
/// place is then its place relative to the listener.
struct Listener {
    handle: u32,
    pos: [f32; 3],
    face: [f32; 3],
    up: [f32; 3],
}

impl Listener {
    /// A place in the world as the listener has it: x to its right, y up, z ahead.
    fn seen(&self, p: [f32; 3]) -> [f32; 3] {
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let (f, u) = (self.face, self.up);
        // right = up x face (left-handed, as Direct3D and Miles)
        let right = [
            u[1] * f[2] - u[2] * f[1],
            u[2] * f[0] - u[0] * f[2],
            u[0] * f[1] - u[1] * f[0],
        ];
        let d = [p[0] - self.pos[0], p[1] - self.pos[1], p[2] - self.pos[2]];
        [dot(d, right), dot(d, u), dot(d, f)]
    }
}

static LISTENER: Mutex<Listener> = Mutex::new(Listener {
    handle: 0,
    pos: [0.0; 3],
    face: [0.0, 0.0, 1.0],
    up: [0.0, 1.0, 0.0],
});

/// The listener moved: every playing 3D sample sounds from another side.
fn listener_changed() {
    let playing: Vec<u32> = SAMPLES
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, s)| s.three_d && s.status == SMP_PLAYING)
        .map(|(&h, _)| h)
        .collect();
    for h in playing {
        changed(h);
    }
}
/// The digital master volume, 0...127.
static MASTER: Mutex<u32> = Mutex::new(127);

fn with_sample<R>(h: u32, f: impl FnOnce(&mut Sample) -> R) -> Option<R> {
    SAMPLES.lock().unwrap().get_mut(&h).map(f)
}

/// Update a playing sample after a change of volume, pan, place or rate.
fn changed(h: u32) {
    let s = SAMPLES.lock().unwrap().get(&h).cloned();
    if let Some(s) = s {
        super::dsound::sample_update(h, s.gain(), s.rate);
    }
}

// ---- start-up, preferences, drivers -------------------------------------------------------------

static PREFS: Mutex<BTreeMap<u32, u32>> = Mutex::new(BTreeMap::new());

fn startup(_: &mut Cpu) -> u32 {
    ail_log!("AIL_startup");
    0
}

fn shutdown(_: &mut Cpu) -> u32 {
    ail_log!("AIL_shutdown");
    for (&h, _) in SAMPLES.lock().unwrap().iter() {
        super::dsound::sample_end(h);
    }
    for (_, t) in TIMERS.lock().unwrap().iter() {
        t.run.store(false, Ordering::Relaxed);
    }
    0
}

/// AIL_set_preference(number, value): returns the old value.
fn set_preference(c: &mut Cpu) -> u32 {
    let (n, v) = (arg(c, 0), arg(c, 1));
    ail_log!("AIL_set_preference({n}, {v:#x})");
    PREFS.lock().unwrap().insert(n, v).unwrap_or(0)
}

fn get_preference(c: &mut Cpu) -> u32 {
    let n = arg(c, 0);
    PREFS.lock().unwrap().get(&n).copied().unwrap_or(0)
}

/// The digital driver's block; +0x4c holds an IDirectSound (Nuclear Strike's movies read it).
const DRIVER_SIZE: u32 = 0x100;

/// The IDirectSound the driver hands out (one for the program).
fn direct_sound() -> u32 {
    static DS: OnceLock<u32> = OnceLock::new();
    *DS.get_or_init(super::dsound::new_direct_sound)
}

/// AIL_waveOutOpen(&driver, &waveout, device, PCMWAVEFORMAT): 0 when it opens.
fn wave_out_open(c: &mut Cpu) -> u32 {
    let (drv_p, wo_p, fmt) = (arg(c, 0), arg(c, 1), arg(c, 3));
    let m = mem();
    if fmt != 0 {
        ail_log!(
            "AIL_waveOutOpen({} Hz, {} ch, {} bits)",
            m.rd32(fmt + 4),
            m.rd16(fmt + 2),
            m.rd16(fmt + 14)
        );
    }
    let drv = alloc(DRIVER_SIZE);
    m.wr32(drv + 0x4c, direct_sound());
    m.wr32(drv_p, drv);
    if wo_p != 0 {
        m.wr32(wo_p, 0);
    }
    0
}

fn wave_out_close(c: &mut Cpu) -> u32 {
    free(arg(c, 0));
    0
}

/// AIL_digital_configuration(driver, &rate, &format, string): how the driver mixes.
fn digital_configuration(c: &mut Cpu) -> u32 {
    let (rate, format, text) = (arg(c, 1), arg(c, 2), arg(c, 3));
    let m = mem();
    if rate != 0 {
        m.wr32(rate, 44100);
    }
    if format != 0 {
        m.wr32(format, 3); // DIG_F_STEREO_16
    }
    if text != 0 {
        super::put_cstr(text, "DirectSound", 128);
    }
    0
}

/// AIL_get_DirectSound_info(sample, &IDirectSound, &IDirectSoundBuffer).
fn get_direct_sound_info(c: &mut Cpu) -> u32 {
    let (ds, dsb) = (arg(c, 1), arg(c, 2));
    let m = mem();
    if ds != 0 {
        m.wr32(ds, direct_sound());
    }
    if dsb != 0 {
        m.wr32(dsb, 0);
    }
    0
}

/// AIL_set_digital_master_volume(driver, 0...127).
fn set_digital_master_volume(c: &mut Cpu) -> u32 {
    *MASTER.lock().unwrap() = arg(c, 1).min(127);
    let hs: Vec<u32> = SAMPLES.lock().unwrap().keys().copied().collect();
    for h in hs {
        changed(h);
    }
    0
}

fn mem_alloc_lock(c: &mut Cpu) -> u32 {
    alloc(arg(c, 0).max(1))
}

fn mem_free_lock(c: &mut Cpu) -> u32 {
    let p = arg(c, 0);
    if p != 0 {
        free(p);
    }
    0
}

// ---- sample files -------------------------------------------------------------------------------

/// A sample file's sound, ready to play: (data, bytes, rate, channels, bits).
type Sound = (u32, u32, u32, u32, u32);

/// Decoded ADPCM and MPEG files by what they hold (a hash) and their size: a game loads other
/// files where freed ones were.
static DECODED: Mutex<BTreeMap<(u64, u32), Sound>> = Mutex::new(BTreeMap::new());

/// The bytes of decoded files kept for their next use.
const DECODED_MOST: u32 = 48 << 20;

fn hash(bytes: &[u8]) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write(bytes);
    h.finish()
}

/// Free decoded files no sample holds, until at most `most` bytes are left.
fn trim_decoded(most: u32) {
    let used: Vec<u32> = SAMPLES.lock().unwrap().values().map(|s| s.data).collect();
    let mut decoded = DECODED.lock().unwrap();
    let mut total: u32 = decoded.values().map(|s| s.1).sum();
    decoded.retain(|_, s| {
        let keep = total <= most || used.contains(&s.0);
        if !keep {
            total -= s.1;
            free(s.0);
        }
        keep
    });
}

/// 16-bit samples as bytes.
fn pcm_bytes(pcm: &[i16]) -> Vec<u8> {
    pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// A RIFF/WAVE file of 16-bit PCM in a block the game frees with AIL_mem_free_lock; its
/// address and size go to `out` and `out_size`.
fn give_wave(pcm: &[i16], rate: u32, channels: u32, out: u32, out_size: u32) {
    let n = 2 * pcm.len() as u32;
    let mut file = Vec::with_capacity(44 + n as usize);
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(36 + n).to_le_bytes());
    file.extend_from_slice(b"WAVEfmt ");
    file.extend_from_slice(&16u32.to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&(channels as u16).to_le_bytes());
    file.extend_from_slice(&rate.to_le_bytes());
    file.extend_from_slice(&(rate * 2 * channels).to_le_bytes());
    file.extend_from_slice(&(2 * channels as u16).to_le_bytes());
    file.extend_from_slice(&16u16.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&n.to_le_bytes());
    file.extend_from_slice(&pcm_bytes(pcm));
    let p = alloc(file.len() as u32);
    let m = mem();
    m.slice(p, file.len()).copy_from_slice(&file);
    if out != 0 {
        m.wr32(out, p);
    }
    if out_size != 0 {
        m.wr32(out_size, file.len() as u32);
    }
}

/// The sound of a RIFF/WAVE file at `p`; None if it is none we can play.
fn wave_file(p: u32) -> Option<Sound> {
    let m = mem();
    if m.slice(p, 4) != b"RIFF" || m.slice(p.checked_add(8)?, 4) != b"WAVE" {
        return None;
    }
    let size = m.rd32(p.checked_add(4)?).saturating_add(8);
    // the RIFF chunk's end; past the top of the address space it is the top
    let end = p.saturating_add(size);
    let mut at = p.checked_add(12)?;
    let (mut fmt, mut data) = (None, None);
    // a chunk header is 8 bytes: it must fit before the end
    while at.checked_add(8).is_some_and(|b| b <= end) {
        let (id, len) = (m.slice(at, 4).to_vec(), m.rd32(at + 4));
        let body = at + 8;
        match &id[..] {
            b"fmt " => fmt = Some((body, len)),
            // a length reaching past the end is clamped to it
            b"data" => data = Some((body, len.min(end - body))),
            _ => {}
        }
        // the next chunk, with its pad byte; a chunk reaching past the end ends the search
        let next = at as u64 + 8 + ((len as u64 + 1) & !1);
        if next > end as u64 {
            break;
        }
        at = next as u32;
    }
    let ((f, flen), (data, bytes)) = (fmt?, data?);
    // the fields read below need the 16 bytes of the PCM format, all inside the file
    if flen < 16 || !f.checked_add(flen).is_some_and(|e| e <= end) {
        return None;
    }
    let tag = m.rd16(f);
    let channels = (m.rd16(f + 2) as u32).clamp(1, 2);
    let rate = m.rd32(f + 4).max(1);
    let bits = m.rd16(f + 14) as u32;
    match tag {
        1 => Some((data, bytes, rate, channels, if bits == 8 { 8 } else { 16 })),
        // 0x55: an MP3 stream, 0x50: layer 1 or 2
        0x11 | 2 | 0x55 | 0x50 => {
            let raw = m.slice(data, bytes as usize).to_vec();
            let key = (hash(&raw), size);
            if let Some(&s) = DECODED.lock().unwrap().get(&key) {
                return Some(s);
            }
            let (pcm, rate, channels) = match tag {
                2 => {
                    let f = super::adpcm::Format::parse(m.slice(f, flen as usize))?;
                    (f.decode(&raw), rate, channels)
                }
                0x11 => {
                    let align = m.rd16(f + 12) as usize;
                    (ima_decode(&raw, align, channels as usize), rate, channels)
                }
                _ => {
                    let Some(p) = super::mp3::decode(&raw) else {
                        log!("warn: Miles sample file: {bytes} bytes of MPEG audio not decoded");
                        return None;
                    };
                    (p.samples, p.rate, p.channels)
                }
            };
            trim_decoded(DECODED_MOST);
            let bytes = pcm_bytes(&pcm);
            let n = bytes.len() as u32;
            let out = alloc(n.max(2));
            m.slice(out, bytes.len()).copy_from_slice(&bytes);
            let s = (out, n, rate, channels, 16);
            DECODED.lock().unwrap().insert(key, s);
            Some(s)
        }
        _ => {
            log!("warn: Miles sample file with format tag {tag:#x} not played");
            None
        }
    }
}

/// IMA ADPCM (tag 0x11), blocks of `align` bytes: per channel a header (sample, step index),
/// then 4-bit codes in groups of 4 bytes per channel. Interleaved 16-bit output.
fn ima_decode(raw: &[u8], align: usize, channels: usize) -> Vec<i16> {
    const STEPS: [i32; 89] = [
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60,
        66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371,
        408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878,
        2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845,
        8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086,
        29794, 32767,
    ];
    const INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];
    let mut out = Vec::new();
    if align < 4 * channels || channels == 0 {
        return out;
    }
    for block in raw.chunks(align) {
        if block.len() < 4 * channels {
            break;
        }
        let mut pred = [0i32; 2];
        let mut index = [0i32; 2];
        for ch in 0..channels {
            let h = &block[4 * ch..];
            pred[ch] = i16::from_le_bytes([h[0], h[1]]) as i32;
            index[ch] = (h[2] as i32).clamp(0, 88);
        }
        for &p in pred.iter().take(channels) {
            out.push(p as i16);
        }
        let body = &block[4 * channels..];
        // 8 samples per channel in each group of 4 bytes per channel
        let groups = body.len() / (4 * channels);
        let start = out.len();
        out.resize(start + groups * 8 * channels, 0);
        for g in 0..groups {
            for ch in 0..channels {
                let bytes = &body[(g * channels + ch) * 4..][..4];
                for (k, &b) in bytes.iter().enumerate() {
                    for (n, nib) in [b & 15, b >> 4].into_iter().enumerate() {
                        let step = STEPS[index[ch] as usize];
                        let mut diff = step >> 3;
                        if nib & 4 != 0 {
                            diff += step;
                        }
                        if nib & 2 != 0 {
                            diff += step >> 1;
                        }
                        if nib & 1 != 0 {
                            diff += step >> 2;
                        }
                        pred[ch] = if nib & 8 != 0 {
                            pred[ch] - diff
                        } else {
                            pred[ch] + diff
                        }
                        .clamp(-32768, 32767);
                        index[ch] = (index[ch] + INDEX[(nib & 7) as usize]).clamp(0, 88);
                        let i = g * 8 + k * 2 + n;
                        out[start + i * channels + ch] = pred[ch] as i16;
                    }
                }
            }
        }
    }
    out
}

/// Put a file's sound into sample `h`: 1 when it can be played, else 0.
fn set_file(h: u32, file: u32) -> u32 {
    let sound = wave_file(file);
    ail_log!("AIL_set_sample_file({h:#x}, {file:#x}) -> {sound:?}");
    let Some((data, bytes, rate, channels, bits)) = sound else {
        return 0;
    };
    super::dsound::sample_end(h);
    with_sample(h, |s| {
        (s.data, s.bytes, s.rate, s.channels, s.bits) = (data, bytes, rate, channels, bits);
        s.status = SMP_DONE;
        s.stream = Stream::default();
    })
    .map_or(0, |_| 1)
}

// ---- samples, 2D and 3D -------------------------------------------------------------------------

fn new_handle(three_d: bool) -> u32 {
    let h = alloc(0x100);
    SAMPLES.lock().unwrap().insert(h, Sample::new(three_d));
    ail_log!("AIL_allocate_sample_handle(3D: {three_d}) -> {h:#x}");
    h
}

fn allocate_sample_handle(_: &mut Cpu) -> u32 {
    new_handle(false)
}

fn allocate_3d_sample_handle(_: &mut Cpu) -> u32 {
    new_handle(true)
}

fn release_sample_handle(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    ail_log!("AIL_release_sample_handle({h:#x})");
    if SAMPLES.lock().unwrap().remove(&h).is_some() {
        super::dsound::sample_end(h);
        free(h);
    }
    0
}

fn init_sample(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    super::dsound::sample_end(h);
    // the user data stays (mss32.dll: the game finds its own sound of the handle by it)
    with_sample(h, |s| {
        *s = Sample {
            user: s.user,
            ..Sample::new(s.three_d)
        }
    });
    0
}

/// AIL_set_sample_file(S, file, block): 1 when it can be played.
fn set_sample_file(c: &mut Cpu) -> u32 {
    set_file(arg(c, 0), arg(c, 1))
}

/// AIL_set_3D_sample_file(S, file): 1 when it can be played.
fn set_3d_sample_file(c: &mut Cpu) -> u32 {
    set_file(arg(c, 0), arg(c, 1))
}

fn set_sample_playback_rate(c: &mut Cpu) -> u32 {
    let (h, rate) = (arg(c, 0), arg(c, 1));
    with_sample(h, |s| s.rate = rate.max(1));
    changed(h);
    0
}

fn sample_playback_rate(c: &mut Cpu) -> u32 {
    with_sample(arg(c, 0), |s| s.rate).unwrap_or(0)
}

fn set_sample_volume(c: &mut Cpu) -> u32 {
    let (h, v) = (arg(c, 0), arg(c, 1));
    with_sample(h, |s| s.volume = v);
    changed(h);
    0
}

fn set_sample_pan(c: &mut Cpu) -> u32 {
    let (h, p) = (arg(c, 0), arg(c, 1));
    with_sample(h, |s| s.pan = p);
    changed(h);
    0
}

fn set_sample_loop_count(c: &mut Cpu) -> u32 {
    let n = arg(c, 1);
    with_sample(arg(c, 0), |s| s.loop_count = n);
    0
}

/// AIL_set_3D_position(object, x, y, z): a sample's place, or the listener's.
fn set_3d_position(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    let f = |k| f32::from_bits(arg(c, k));
    let pos = [f(1), f(2), f(3)];
    if is_listener(h) {
        LISTENER.lock().unwrap().pos = pos;
        listener_changed();
        return 0;
    }
    with_sample(h, |s| s.pos = pos);
    changed(h);
    0
}

fn is_listener(h: u32) -> bool {
    h != 0 && LISTENER.lock().unwrap().handle == h
}

/// AIL_3D_position(object, &x, &y, &z)
fn get_3d_position(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    let pos = if is_listener(h) {
        LISTENER.lock().unwrap().pos
    } else {
        with_sample(h, |s| s.pos).unwrap_or([0.0; 3])
    };
    for (k, v) in (1..).zip(pos) {
        if arg(c, k) != 0 {
            mem().wr32(arg(c, k), v.to_bits());
        }
    }
    0
}

/// AIL_open_3D_listener(provider): the one listener.
fn open_3d_listener(_: &mut Cpu) -> u32 {
    let mut l = LISTENER.lock().unwrap();
    if l.handle == 0 {
        l.handle = alloc(16);
    }
    l.handle
}

/// AIL_set_3D_orientation(object, face x, y, z, up x, y, z): the listener's (a sample's has
/// no use without sound cones).
fn set_3d_orientation(c: &mut Cpu) -> u32 {
    let f = |k| f32::from_bits(arg(c, k));
    if is_listener(arg(c, 0)) {
        let unit = |v: [f32; 3], or: [f32; 3]| {
            let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if n > 1e-6 { v.map(|x| x / n) } else { or }
        };
        {
            let mut l = LISTENER.lock().unwrap();
            l.face = unit([f(1), f(2), f(3)], [0.0, 0.0, 1.0]);
            l.up = unit([f(4), f(5), f(6)], [0.0, 1.0, 0.0]);
        }
        listener_changed();
    }
    0
}

/// AIL_3D_orientation(object, &face x, y, z, &up x, y, z)
fn get_3d_orientation(c: &mut Cpu) -> u32 {
    let (face, up) = {
        let l = LISTENER.lock().unwrap();
        (l.face, l.up)
    };
    for (k, v) in (1..).zip(face.into_iter().chain(up)) {
        if arg(c, k) != 0 {
            mem().wr32(arg(c, k), v.to_bits());
        }
    }
    0
}

/// AIL_3D_velocity(object, &x, &y, &z): nothing moves by itself here.
fn get_3d_velocity(c: &mut Cpu) -> u32 {
    for k in 1..4 {
        if arg(c, k) != 0 {
            mem().wr32(arg(c, k), 0);
        }
    }
    0
}

/// A float answer of 0 (AIL_3D_sample_obstruction, occlusion: nothing is in the way).
fn float_zero(c: &mut Cpu) -> u32 {
    c.fpush(0.0);
    0
}

fn sample_volume(c: &mut Cpu) -> u32 {
    with_sample(arg(c, 0), |s| s.volume).unwrap_or(0)
}

fn sample_pan(c: &mut Cpu) -> u32 {
    with_sample(arg(c, 0), |s| s.pan).unwrap_or(64)
}

fn digital_master_volume(_: &mut Cpu) -> u32 {
    *MASTER.lock().unwrap()
}

/// AIL_ms_count(): Miles' millisecond clock.
fn ms_count(_: &mut Cpu) -> u32 {
    super::kernel32::guest_ms()
}

/// AILSOUNDINFO: format tag, data, its length, rate, bits, channels, samples, block size.
fn sound_info(p: u32) -> [u32; 8] {
    std::array::from_fn(|k| mem().rd32(p + 4 * k as u32))
}

/// AIL_set_3D_sample_info(S, AILSOUNDINFO*): PCM the game parsed out of a file itself; 1 when
/// it can be played.
fn set_3d_sample_info(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    let [tag, data, bytes, rate, bits, channels, ..] = sound_info(arg(c, 1));
    ail_log!("AIL_set_3D_sample_info({h:#x}): tag {tag:#x}, {bytes} bytes, {rate} Hz, {bits} bits, {channels} ch");
    if tag != 1 {
        log!("warn: Miles 3D sample with format tag {tag:#x} not played");
        return 0;
    }
    super::dsound::sample_end(h);
    with_sample(h, |s| {
        (s.data, s.bytes, s.rate) = (data, bytes, rate.max(1));
        (s.channels, s.bits) = (channels.clamp(1, 2), if bits == 8 { 8 } else { 16 });
        s.status = SMP_DONE;
    })
    .map_or(0, |_| 1)
}

/// AIL_decompress_ADPCM(AILSOUNDINFO*, &file, &size): the IMA ADPCM sound as a 16-bit PCM
/// RIFF/WAVE file in a block of AIL_mem_alloc_lock's (the game frees it); 1 when done.
fn decompress_adpcm(c: &mut Cpu) -> u32 {
    let (out, out_size) = (arg(c, 1), arg(c, 2));
    let [tag, data, bytes, rate, _, channels, _, block] = sound_info(arg(c, 0));
    let channels = channels.clamp(1, 2);
    if tag != 0x11 || block == 0 {
        log!("warn: AIL_decompress_ADPCM: format tag {tag:#x} not decoded");
        return 0;
    }
    let m = mem();
    let raw = m.slice(data, bytes as usize).to_vec();
    let pcm = ima_decode(&raw, block as usize, channels as usize);
    give_wave(&pcm, rate, channels, out, out_size);
    1
}

/// AIL_decompress_ASI(data, size, extension, &out, &out size, callback): MPEG audio (the only
/// kind of ASI codec Miles came with here) as a 16-bit PCM RIFF/WAVE file in a block of
/// AIL_mem_alloc_lock's; 1 when done.
fn decompress_asi(c: &mut Cpu) -> u32 {
    let (data, bytes, out, out_size) = (arg(c, 0), arg(c, 1), arg(c, 3), arg(c, 4));
    let raw = mem().slice(data, bytes as usize).to_vec();
    let Some(p) = super::mp3::decode(&raw) else {
        log!(
            "warn: AIL_decompress_ASI({}): {bytes} bytes not decoded",
            super::cstr(arg(c, 2))
        );
        return 0;
    };
    ail_log!(
        "AIL_decompress_ASI: {bytes} bytes -> {} samples, {} Hz, {} ch",
        p.samples.len() / p.channels as usize,
        p.rate,
        p.channels
    );
    give_wave(&p.samples, p.rate, p.channels, out, out_size);
    1
}

/// AIL_open_stream(driver, file name, memory): streams are not played yet (0: not opened).
fn open_stream(c: &mut Cpu) -> u32 {
    log!("warn: AIL_open_stream({}): streams are not played yet", super::cstr(arg(c, 1)));
    0
}

fn one(_: &mut Cpu) -> u32 {
    1
}

/// AIL_set_3D_sample_distances(S, max front, min front, max back, min back).
fn set_3d_sample_distances(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    let raw = [arg(c, 1), arg(c, 2), arg(c, 3), arg(c, 4)];
    let dist = raw.map(distance);
    ail_log!("AIL_set_3D_sample_distances({h:#x}, {dist:?})");
    with_sample(h, |s| (s.dist, s.dist_raw) = (dist, raw));
    changed(h);
    0
}

/// AIL_set_3D_sample_distances(S, max, min), as Miles 6 has it: the same on every side.
fn set_3d_sample_distances_6(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    let raw = [arg(c, 1), arg(c, 2), arg(c, 1), arg(c, 2)];
    with_sample(h, |s| (s.dist, s.dist_raw) = (raw.map(distance), raw));
    changed(h);
    0
}

/// AIL_3D_sample_distances(S, &max front, &min front, &max back, &min back): the words the
/// game set.
fn sample_3d_distances(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    let raw = with_sample(h, |s| s.dist_raw).unwrap_or([0; 4]);
    let m = mem();
    for (k, v) in (1..).zip(raw) {
        let p = arg(c, k);
        if p != 0 {
            m.wr32(p, v);
        }
    }
    0
}

fn start_sample(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    let s = with_sample(h, |s| {
        s.status = SMP_PLAYING;
        s.from = 0;
        s.stream = Stream::default();
        s.clone()
    });
    if let Some(s) = s {
        ail_log!(
            "AIL_start_sample({h:#x}): {} bytes at {:#x}, {} Hz, loops {}, volume {}, gain {:?}",
            s.bytes,
            s.data,
            s.rate,
            s.loop_count,
            s.volume,
            s.gain()
        );
        s.start(h);
    }
    0
}

/// AIL_stop_sample: paused where it is (AIL_resume_sample goes on).
fn stop_sample(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    with_sample(h, |s| {
        s.played(h);
        if s.status == SMP_PLAYING {
            s.status = SMP_STOPPED;
        }
        // (while it is stopped it is not behind)
        s.stream.count_break();
        s.stream.dry_from = None;
    });
    super::dsound::sample_pause(h, true);
    0
}

/// AIL_resume_sample(S): a stopped sample goes on; one that is done or was only just given its
/// data plays from its position (mss32.dll 6: status 8 or 2). LithTech starts every sound so,
/// after AIL_set_sample_ms_position, and never calls AIL_start_sample.
fn resume_sample(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    let before = status(h);
    if before != SMP_STOPPED && before != SMP_DONE {
        return 0;
    }
    let s = with_sample(h, |s| {
        if before == SMP_STOPPED || s.data != 0 && s.bytes != 0 {
            s.status = SMP_PLAYING;
        }
        if before == SMP_DONE {
            s.stream = Stream::default();
        }
        s.clone()
    });
    if before == SMP_STOPPED {
        // (a stream that had run dry has nothing to go on with until the next load)
        if s.is_some_and(|s| !s.stream.starved) {
            super::dsound::sample_pause(h, false);
        }
    } else if let Some(s) = s {
        ail_log!("AIL_resume_sample({h:#x}): from {} of {} bytes at {:#x}", s.from, s.bytes, s.data);
        s.start(h);
    }
    0
}

/// AIL_set_sample_ms_position(S, ms): from the start of the data.
fn set_sample_ms_position(c: &mut Cpu) -> u32 {
    let (h, ms) = (arg(c, 0), arg(c, 1));
    let at = with_sample(h, |s| {
        let block = s.channels * s.bits / 8;
        let frame = s.rate as u64 * ms as u64 / 1000;
        s.from = (frame * block as u64).min(s.bytes as u64) as u32;
        s.from
    });
    super::dsound::sample_seek(h, at.unwrap_or(0));
    0
}

/// AIL_set_3D_sample_offset(S, bytes)
fn set_3d_sample_offset(c: &mut Cpu) -> u32 {
    let (h, at) = (arg(c, 0), arg(c, 1));
    with_sample(h, |s| s.from = at.min(s.bytes));
    super::dsound::sample_seek(h, at);
    0
}

fn end_sample(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    with_sample(h, |s| {
        s.played(h);
        s.status = SMP_DONE;
        s.stream.queued.clear();
        s.stream.starved = s.stream.on;
    });
    super::dsound::sample_end(h);
    0
}

fn sample_status(c: &mut Cpu) -> u32 {
    status(arg(c, 0))
}

/// A sample's status now: one played to its end is done; a stream only when its end was loaded
/// (`Sample::played`), one that waits for its next buffer is still playing.
fn status(h: u32) -> u32 {
    let (st, stream) = with_sample(h, |s| {
        s.played(h);
        (s.status, s.stream.on)
    })
    .unwrap_or((SMP_FREE, false));
    if stream {
        return st;
    }
    if st == SMP_PLAYING && !super::dsound::sample_playing(h) {
        with_sample(h, |s| s.status = SMP_DONE);
        return SMP_DONE;
    }
    st
}

// ---- double buffering (the movie players' sound) ------------------------------------------------

// sample formats (AIL_set_sample_type) and flags
const DIG_F_16BITS_MASK: u32 = 1;
const DIG_F_STEREO_MASK: u32 = 2;
const DIG_PCM_SIGN: u32 = 1;

/// AIL_set_sample_type(S, format, flags)
fn set_sample_type(c: &mut Cpu) -> u32 {
    let (format, flags) = (arg(c, 1), arg(c, 2));
    with_sample(arg(c, 0), |s| {
        s.channels = if format & DIG_F_STEREO_MASK != 0 { 2 } else { 1 };
        s.bits = if format & DIG_F_16BITS_MASK != 0 { 16 } else { 8 };
        s.signed8 = flags & DIG_PCM_SIGN != 0;
    });
    0
}

/// AIL_set_sample_address(S, data, bytes)
fn set_sample_address(c: &mut Cpu) -> u32 {
    let (data, bytes) = (arg(c, 1), arg(c, 2));
    with_sample(arg(c, 0), |s| (s.data, s.bytes) = (data, bytes));
    0
}

/// AIL_minimum_sample_buffer_size(driver, rate, format): bytes for a streaming buffer.
fn minimum_sample_buffer_size(c: &mut Cpu) -> u32 {
    let (rate, format) = (arg(c, 1), arg(c, 2));
    let block = (1 + (format & DIG_F_16BITS_MASK)) * (1 + (format & DIG_F_STEREO_MASK) / 2);
    // 50 ms, in 2 KB steps
    ((rate * block / 20).div_ceil(2048) * 2048).max(2048)
}

impl Stream {
    /// Add the break that lasts to `behind`, up to now.
    fn count_break(&mut self) {
        if let Some(from) = &mut self.dry_from {
            let now = super::kernel32::guest_us();
            self.behind += now.saturating_sub(*from);
            *from = now;
        }
    }

    /// Whether the player is to be told that the stream ran dry; what was told starts anew.
    /// Not at the stream's end, where nothing more is to come.
    fn report_break(&mut self) -> bool {
        self.count_break();
        let report = self.starved && self.end == [false; 2] && self.behind >= BEHIND_LIMIT;
        if report {
            self.behind = 0;
        }
        report
    }
}

impl Sample {
    /// Bring the stream up to what the voice has played. A buffer that is over gives way to the
    /// other if that was loaded; if not, the sample is done when the other was loaded with 0
    /// bytes, else it keeps playing and waits (mss32.dll 0x21111be0, 0x211119c0).
    fn played(&mut self, h: u32) {
        let s = &mut self.stream;
        if !s.on {
            return;
        }
        for _ in 0..super::dsound::sample_take_done(h) {
            s.queued.pop_front();
            s.current = s.queued.front().copied().unwrap_or(s.current);
        }
        if self.status == SMP_STOPPED || super::dsound::sample_playing(h) {
            return;
        }
        // (one still queued here ended since the count was taken, or was too short to play)
        s.current = s.queued.back().copied().unwrap_or(s.current);
        s.queued.clear();
        if self.status == SMP_PLAYING {
            if !s.starved {
                s.starved = true;
                s.dry_from = super::dsound::sample_over_at(h);
            }
            if s.end[(s.current ^ 1) as usize] {
                self.status = SMP_DONE;
            }
        }
    }
}

/// AIL_sample_buffer_ready(S): the buffer to fill next, or -1. Each is given out once: first 0,
/// then 1, then the one that is over when the other begins (mss32.dll 0x21114180). After a load
/// of 0 bytes none begins any more, so the answer stays -1 (Bink fills until it is -1).
fn sample_buffer_ready(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    with_sample(h, |s| {
        s.played(h);
        let s = &mut s.stream;
        match s.asked {
            Asked::Nothing => {
                s.end[1] = false;
                s.asked = Asked::First;
                0
            }
            Asked::First => {
                s.asked = Asked::During(s.current);
                1
            }
            Asked::During(b) if b == s.current => u32::MAX,
            Asked::During(_) => {
                s.asked = Asked::During(s.current);
                s.current ^ 1
            }
        }
    })
    .unwrap_or(u32::MAX)
}

/// AIL_load_sample_buffer(S, buffer, data, bytes): plays after the current one. 0 bytes: the
/// stream ends with the current one; the status stays as it is until then (mss32.dll
/// 0x21114100).
fn load_sample_buffer(c: &mut Cpu) -> u32 {
    let (h, n, data, bytes) = (arg(c, 0), arg(c, 1) & 1, arg(c, 2), arg(c, 3));
    ail_log!("AIL_load_sample_buffer({h:#x}, {n}, {data:#x}, {bytes})");
    let start = with_sample(h, |s| {
        s.played(h);
        let st = &mut s.stream;
        // a player that loads without having asked is not asked for the same buffer again (the
        // original would; its data would then be replaced before it was heard)
        match st.asked {
            Asked::Nothing if n == 0 => st.asked = Asked::First,
            Asked::First if n == 1 => st.asked = Asked::During(st.current),
            Asked::During(b) if b != st.current && n != st.current => {
                st.asked = Asked::During(st.current)
            }
            _ => {}
        }
        st.end[n as usize] = bytes == 0;
        let dry = std::mem::take(&mut st.starved);
        st.count_break();
        st.dry_from = None;
        if bytes == 0 {
            return None;
        }
        st.on = true;
        if s.status == SMP_STOPPED && !dry {
            super::dsound::sample_pause(h, false);
        }
        s.status = SMP_PLAYING;
        if super::dsound::sample_playing(h) {
            if st.queued.is_empty() {
                // a sound started otherwise: it is the current buffer
                st.queued.push_back(st.current);
            }
            st.queued.push_back(n);
            super::dsound::sample_queue(h, data, bytes);
            return None;
        }
        st.queued = [n].into();
        st.current = n;
        let mut one = s.clone();
        (one.data, one.bytes, one.loop_count, one.from) = (data, bytes, 1, 0);
        Some(one)
    });
    if let Some(Some(s)) = start {
        s.start(h);
    }
    0
}

/// AIL_sample_buffer_info(S, &pos0, &len0, &pos1, &len1): how far each buffer has played
/// (not tracked: a queued buffer counts as not started, the others as empty). The original
/// answers 1 while the sample has run dry (mss32.dll 0x21114250, +40h). Bink then puts up to
/// 750 ms of silence in and sets the film's clock anew. Here only once the breaks add up to
/// `BEHIND_LIMIT`: we run dry sooner than the original, which mixes some 60 ms ahead, and each
/// short break on a busy machine became one of 0.6 s. Never answering 1 is no way out: the
/// film's clock then runs away from the sound, and Bink shows no picture until the film's end.
fn sample_buffer_info(c: &mut Cpu) -> u32 {
    let h = arg(c, 0);
    let (queued, dry) = with_sample(h, |s| {
        s.played(h);
        let dry = s.status == SMP_PLAYING && s.stream.report_break();
        (s.stream.queued.clone(), dry)
    })
    .unwrap_or_default();
    let m = mem();
    for b in 0..2u32 {
        let (pos, len) = (arg(c, 1 + 2 * b), arg(c, 2 + 2 * b));
        if pos != 0 {
            m.wr32(pos, 0);
        }
        if len != 0 {
            m.wr32(len, if queued.contains(&b) { 1 } else { 0 });
        }
    }
    dry as u32
}

/// AIL_set_sample_user_data(S, index, value)
fn set_sample_user_data(c: &mut Cpu) -> u32 {
    let (k, v) = (arg(c, 1) as usize, arg(c, 2));
    with_sample(arg(c, 0), |s| {
        if let Some(u) = s.user.get_mut(k) {
            *u = v;
        }
    });
    0
}

/// AIL_sample_user_data(S, index)
fn sample_user_data(c: &mut Cpu) -> u32 {
    let k = arg(c, 1) as usize;
    with_sample(arg(c, 0), |s| s.user.get(k).copied().unwrap_or(0)).unwrap_or(0)
}

/// AIL_register_EOB_callback(S, callback): never called (the players poll instead); the old
/// one is returned.
fn register_eob_callback(c: &mut Cpu) -> u32 {
    ail_log!("AIL_register_EOB_callback({:#x}, {:#x}) ignored", arg(c, 0), arg(c, 1));
    0
}

// ---- timers -------------------------------------------------------------------------------------

struct Timer {
    callback: u32,
    user: u32,
    hz: Arc<AtomicU32>,
    run: Arc<AtomicBool>,
}

static TIMERS: Mutex<BTreeMap<u32, Timer>> = Mutex::new(BTreeMap::new());

fn register_timer(c: &mut Cpu) -> u32 {
    let callback = arg(c, 0);
    let mut t = TIMERS.lock().unwrap();
    let id = t.keys().next_back().map_or(1, |k| k + 1);
    t.insert(
        id,
        Timer {
            callback,
            user: 0,
            hz: Arc::new(AtomicU32::new(100)),
            run: Arc::new(AtomicBool::new(false)),
        },
    );
    ail_log!("AIL_register_timer({callback:#x}) -> {id}");
    id
}

fn set_timer_user(c: &mut Cpu) -> u32 {
    let (id, user) = (arg(c, 0), arg(c, 1));
    TIMERS
        .lock()
        .unwrap()
        .get_mut(&id)
        .map_or(0, |t| std::mem::replace(&mut t.user, user))
}

fn set_timer_frequency(c: &mut Cpu) -> u32 {
    let (id, hz) = (arg(c, 0), arg(c, 1));
    if let Some(t) = TIMERS.lock().unwrap().get(&id) {
        t.hz.store(hz.max(1), Ordering::Relaxed);
    }
    0
}

/// AIL_set_timer_period(timer, microseconds)
fn set_timer_period(c: &mut Cpu) -> u32 {
    let (id, us) = (arg(c, 0), arg(c, 1));
    if let Some(t) = TIMERS.lock().unwrap().get(&id) {
        t.hz.store((1_000_000 / us.max(1)).max(1), Ordering::Relaxed);
    }
    0
}

/// AIL_start_timer: callback(user) on its own thread at the timer's frequency.
fn start_timer(c: &mut Cpu) -> u32 {
    let id = arg(c, 0);
    let t = TIMERS.lock().unwrap();
    let Some(t) = t.get(&id) else { return 0 };
    if t.run.swap(true, Ordering::Relaxed) {
        return 0;
    }
    let (callback, user, hz, run) = (t.callback, t.user, t.hz.clone(), t.run.clone());
    let stack = super::thread_stack();
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let mut tc = super::thread_cpu(stack);
            let mut due = Instant::now();
            while run.load(Ordering::Relaxed) {
                due += Duration::from_secs_f64(1.0 / hz.load(Ordering::Relaxed) as f64);
                let now = Instant::now();
                if due > now {
                    std::thread::sleep(due - now);
                } else if now - due > Duration::from_millis(200) {
                    due = now; // far behind (a pause): no catching up
                }
                if run.load(Ordering::Relaxed) {
                    guest_call(&mut tc, callback, &[user]);
                }
            }
        })
        .expect("cannot start a timer thread");
    0
}

fn stop_timer(c: &mut Cpu) -> u32 {
    if let Some(t) = TIMERS.lock().unwrap().get(&arg(c, 0)) {
        t.run.store(false, Ordering::Relaxed);
    }
    0
}

fn release_timer_handle(c: &mut Cpu) -> u32 {
    if let Some(t) = TIMERS.lock().unwrap().remove(&arg(c, 0)) {
        t.run.store(false, Ordering::Relaxed);
    }
    0
}

// ---- 3D providers -------------------------------------------------------------------------------

/// The one provider: its handle and name.
const PROVIDER: u32 = 1;
const PROVIDER_NAME: &str = "Miles Fast 2D Positional Audio";

/// AIL_enumerate_3D_providers(&next, &provider, &name): 1 while there is one more.
fn enumerate_3d_providers(c: &mut Cpu) -> u32 {
    let (next, dest, name) = (arg(c, 0), arg(c, 1), arg(c, 2));
    let m = mem();
    if m.rd32(next) != 0 {
        return 0;
    }
    static NAME: OnceLock<u32> = OnceLock::new();
    m.wr32(next, 1);
    m.wr32(dest, PROVIDER);
    m.wr32(name, *NAME.get_or_init(|| new_cstr(PROVIDER_NAME)));
    1
}

/// AIL_open_3D_provider(provider): M3D_NOERR (0) for ours.
fn open_3d_provider(c: &mut Cpu) -> u32 {
    ail_log!("AIL_open_3D_provider({:#x})", arg(c, 0));
    if arg(c, 0) == PROVIDER { 0 } else { 1 }
}

fn close_3d_provider(_: &mut Cpu) -> u32 {
    0
}

/// AIL_set_3D_provider_preference(provider, name, &value): the old value, which we do not keep.
fn set_3d_provider_preference(c: &mut Cpu) -> u32 {
    ail_log!("AIL_set_3D_provider_preference({})", super::cstr(arg(c, 1)));
    0
}

/// AIL_3D_provider_attribute(provider, name, &value): how many samples it mixes, 0 for
/// every other attribute.
fn provider_3d_attribute(c: &mut Cpu) -> u32 {
    let name = super::cstr(arg(c, 1));
    ail_log!("AIL_3D_provider_attribute({name})");
    let v = arg(c, 2);
    if v != 0 {
        let n = if name == "Maximum supported samples" { 64 } else { 0 };
        mem().wr32(v, n);
    }
    0
}

// ---- streams and Redbook (never opened) ---------------------------------------------------------

fn nothing(_: &mut Cpu) -> u32 {
    0
}

pub const IMPORTS: &[Import] = &[
    ("_AIL_startup@0", 0, startup),
    ("_AIL_shutdown@0", 0, shutdown),
    ("_AIL_set_preference@8", 2, set_preference),
    ("_AIL_get_preference@4", 1, get_preference),
    ("_AIL_waveOutOpen@16", 4, wave_out_open),
    ("_AIL_waveOutClose@4", 1, wave_out_close),
    ("_AIL_digital_configuration@16", 4, digital_configuration),
    ("_AIL_get_DirectSound_info@12", 3, get_direct_sound_info),
    ("_AIL_set_digital_master_volume@8", 2, set_digital_master_volume),
    ("_AIL_mem_alloc_lock@4", 1, mem_alloc_lock),
    ("_AIL_mem_free_lock@4", 1, mem_free_lock),
    ("_AIL_allocate_sample_handle@4", 1, allocate_sample_handle),
    ("_AIL_release_sample_handle@4", 1, release_sample_handle),
    ("_AIL_init_sample@4", 1, init_sample),
    ("_AIL_set_sample_file@12", 3, set_sample_file),
    ("_AIL_set_sample_playback_rate@8", 2, set_sample_playback_rate),
    ("_AIL_sample_playback_rate@4", 1, sample_playback_rate),
    ("_AIL_set_sample_volume@8", 2, set_sample_volume),
    ("_AIL_set_sample_pan@8", 2, set_sample_pan),
    ("_AIL_set_sample_loop_count@8", 2, set_sample_loop_count),
    ("_AIL_start_sample@4", 1, start_sample),
    ("_AIL_stop_sample@4", 1, stop_sample),
    ("_AIL_resume_sample@4", 1, resume_sample),
    ("_AIL_end_sample@4", 1, end_sample),
    ("_AIL_sample_status@4", 1, sample_status),
    ("_AIL_enumerate_3D_providers@12", 3, enumerate_3d_providers),
    ("_AIL_open_3D_provider@4", 1, open_3d_provider),
    ("_AIL_close_3D_provider@4", 1, close_3d_provider),
    ("_AIL_set_3D_provider_preference@12", 3, set_3d_provider_preference),
    ("_AIL_3D_provider_attribute@12", 3, provider_3d_attribute),
    ("_AIL_allocate_3D_sample_handle@4", 1, allocate_3d_sample_handle),
    ("_AIL_release_3D_sample_handle@4", 1, release_sample_handle),
    ("_AIL_set_3D_sample_file@8", 2, set_3d_sample_file),
    ("_AIL_set_3D_sample_volume@8", 2, set_sample_volume),
    ("_AIL_set_3D_sample_loop_count@8", 2, set_sample_loop_count),
    ("_AIL_set_3D_sample_distances@20", 5, set_3d_sample_distances),
    ("_AIL_set_3D_sample_distances@12", 3, set_3d_sample_distances_6),
    ("_AIL_3D_sample_distances@20", 5, sample_3d_distances),
    ("_AIL_set_3D_position@16", 4, set_3d_position),
    ("_AIL_start_3D_sample@4", 1, start_sample),
    ("_AIL_stop_3D_sample@4", 1, stop_sample),
    ("_AIL_resume_3D_sample@4", 1, resume_sample),
    ("_AIL_end_3D_sample@4", 1, end_sample),
    ("_AIL_3D_sample_status@4", 1, sample_status),
    ("_AIL_set_sample_type@12", 3, set_sample_type),
    ("_AIL_set_sample_address@12", 3, set_sample_address),
    (
        "_AIL_minimum_sample_buffer_size@12",
        3,
        minimum_sample_buffer_size,
    ),
    ("_AIL_sample_buffer_ready@4", 1, sample_buffer_ready),
    ("_AIL_load_sample_buffer@16", 4, load_sample_buffer),
    ("_AIL_sample_buffer_info@20", 5, sample_buffer_info),
    ("_AIL_set_sample_user_data@12", 3, set_sample_user_data),
    ("_AIL_sample_user_data@8", 2, sample_user_data),
    ("_AIL_register_EOB_callback@8", 2, register_eob_callback),
    ("_AIL_serve@0", 0, nothing),
    ("_AIL_lock@0", 0, nothing),
    ("_AIL_unlock@0", 0, nothing),
    ("_AIL_register_timer@4", 1, register_timer),
    ("_AIL_set_timer_user@8", 2, set_timer_user),
    ("_AIL_set_timer_frequency@8", 2, set_timer_frequency),
    ("_AIL_set_timer_period@8", 2, set_timer_period),
    ("_AIL_start_timer@4", 1, start_timer),
    ("_AIL_stop_timer@4", 1, stop_timer),
    ("_AIL_release_timer_handle@4", 1, release_timer_handle),
    ("_AIL_ms_count@0", 0, ms_count),
    ("_AIL_digital_master_volume@4", 1, digital_master_volume),
    ("_AIL_digital_handle_release@4", 1, one),
    ("_AIL_digital_handle_reacquire@4", 1, one),
    ("_AIL_sample_volume@4", 1, sample_volume),
    ("_AIL_sample_pan@4", 1, sample_pan),
    // a part of the sample to loop, a place to start from: the whole sample from its start
    ("_AIL_set_sample_loop_block@12", 3, nothing),
    ("_AIL_set_3D_sample_loop_block@12", 3, nothing),
    ("_AIL_set_sample_ms_position@8", 2, set_sample_ms_position),
    ("_AIL_set_3D_sample_offset@8", 2, set_3d_sample_offset),
    // reverb and filters (the .flt files): none
    ("_AIL_set_sample_reverb@16", 4, nothing),
    ("_AIL_set_sample_processor@12", 3, nothing),
    ("_AIL_enumerate_filters@12", 3, nothing),
    ("_AIL_enumerate_filter_sample_attributes@12", 3, nothing),
    ("_AIL_filter_sample_attribute@12", 3, nothing),
    ("_AIL_set_filter_sample_preference@12", 3, nothing),
    ("_AIL_decompress_ADPCM@12", 3, decompress_adpcm),
    ("_AIL_decompress_ASI@24", 6, decompress_asi),
    // the 3D listener and what our provider does not do: rooms, things in the way, speeds
    ("_AIL_open_3D_listener@4", 1, open_3d_listener),
    ("_AIL_close_3D_listener@4", 1, nothing),
    ("_AIL_3D_position@16", 4, get_3d_position),
    ("_AIL_set_3D_orientation@28", 7, set_3d_orientation),
    ("_AIL_3D_orientation@28", 7, get_3d_orientation),
    ("_AIL_3D_velocity@16", 4, get_3d_velocity),
    ("_AIL_set_3D_velocity_vector@16", 4, nothing),
    ("_AIL_set_3D_room_type@8", 2, nothing),
    ("_AIL_3D_room_type@4", 1, nothing),
    ("_AIL_set_3D_sample_obstruction@8", 2, nothing),
    ("_AIL_set_3D_sample_occlusion@8", 2, nothing),
    ("_AIL_3D_sample_obstruction@4", 1, float_zero),
    ("_AIL_set_3D_sample_effects_level@8", 2, nothing),
    ("_AIL_set_3D_sample_preference@12", 3, nothing),
    ("_AIL_set_3D_sample_info@8", 2, set_3d_sample_info),
    ("_AIL_set_3D_sample_playback_rate@8", 2, set_sample_playback_rate),
    ("_AIL_set_3D_user_data@12", 3, set_sample_user_data),
    ("_AIL_3D_user_data@8", 2, sample_user_data),
    // streams: none is opened yet (`open_stream`)
    ("_AIL_open_stream@12", 3, open_stream),
    ("_AIL_start_stream@4", 1, nothing),
    ("_AIL_pause_stream@8", 2, nothing),
    ("_AIL_set_stream_ms_position@8", 2, nothing),
    ("_AIL_set_stream_pan@8", 2, nothing),
    ("_AIL_set_stream_volume@8", 2, nothing),
    ("_AIL_set_stream_playback_rate@8", 2, nothing),
    ("_AIL_set_stream_user_data@12", 3, nothing),
    ("_AIL_stream_pan@4", 1, nothing),
    ("_AIL_stream_volume@4", 1, nothing),
    ("_AIL_close_stream@4", 1, nothing),
    ("_AIL_set_stream_loop_count@8", 2, nothing),
    ("_AIL_redbook_close@4", 1, nothing),
    ("_AIL_redbook_set_volume@8", 2, nothing),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The limiter's delay of what is mixed (`dsound::LOOKAHEAD`) at `RATE`.
    const LATE: usize = 44;
    const RATE: u32 = 22050;
    /// The tests that play share the one mixer: one at a time.
    static MIXER: Mutex<()> = Mutex::new(());

    /// A RIFF/WAVE file in guest memory: 8-bit unsigned mono PCM at `RATE`.
    fn wave_8bit(data: &[u8]) -> u32 {
        let m = mem();
        let n = data.len() as u32;
        let p = alloc(44 + n);
        let mut h = Vec::new();
        h.extend_from_slice(b"RIFF");
        h.extend_from_slice(&(36 + n).to_le_bytes());
        h.extend_from_slice(b"WAVEfmt ");
        h.extend_from_slice(&16u32.to_le_bytes());
        for w in [1u16, 1] {
            h.extend_from_slice(&w.to_le_bytes());
        }
        h.extend_from_slice(&RATE.to_le_bytes());
        h.extend_from_slice(&RATE.to_le_bytes());
        for w in [1u16, 8] {
            h.extend_from_slice(&w.to_le_bytes());
        }
        h.extend_from_slice(b"data");
        h.extend_from_slice(&n.to_le_bytes());
        h.extend_from_slice(data);
        m.slice(p, h.len()).copy_from_slice(&h);
        p
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    /// A game's calls as it makes them (through guest memory) and what the mixer plays: a 2D
    /// sample panned left that ends by itself; 3D samples with integer distances (Miles 5.0h)
    /// in front of and behind the listener; a movie player's double buffering, the second
    /// buffer played right after the first.
    #[test]
    fn samples_into_the_mixer() {
        let _one = MIXER.lock().unwrap_or_else(|e| e.into_inner());
        super::super::reserve_memory();
        let m = mem();
        let mut c = Cpu::new(m);
        c.r[recomp::rt::ESP] = alloc(0x40);
        let mut call = |f: fn(&mut Cpu) -> u32, args: &[u32]| {
            for (k, &a) in args.iter().enumerate() {
                m.wr32(c.r[recomp::rt::ESP] + 4 + 4 * k as u32, a);
            }
            f(&mut c)
        };
        // 100 frames of +0.5
        let file = wave_8bit(&[0xc0; 100]);

        // 2D, all to the left; it plays once and is done
        let s = call(allocate_sample_handle, &[0]);
        assert_eq!(call(set_sample_file, &[s, file, 0]), 1);
        call(set_sample_pan, &[s, 0]);
        call(start_sample, &[s]);
        assert_eq!(call(sample_status, &[s]), SMP_PLAYING);
        let out = super::super::dsound::mix_now(LATE + 100, RATE);
        assert!(out[LATE..].iter().all(|f| near(f[0], 0.5) && near(f[1], 0.0)), "{:?}", &out[LATE..LATE + 4]);
        assert_eq!(call(sample_status, &[s]), SMP_DONE);
        super::super::dsound::mix_now(LATE, RATE);

        // LithTech's way: the data by its address, a position, then resume, never start; the
        // user data stays over init. 25 of the 100 frames in, 75 are left
        call(set_sample_user_data, &[s, 0, 0x1234]);
        call(init_sample, &[s]);
        assert_eq!(call(sample_user_data, &[s, 0]), 0x1234);
        call(resume_sample, &[s]);
        assert_eq!(call(sample_status, &[s]), SMP_DONE, "no data yet");
        let data = alloc(100);
        m.slice(data, 100).fill(0xc0);
        call(set_sample_type, &[s, 0, 0]);
        call(set_sample_pan, &[s, 0]);
        call(set_sample_address, &[s, data, 100]);
        call(set_sample_playback_rate, &[s, 1000]);
        call(set_sample_ms_position, &[s, 25]);
        assert_eq!(with_sample(s, |s| s.from), Some(25));
        call(set_sample_playback_rate, &[s, RATE]);
        call(resume_sample, &[s]);
        assert_eq!(call(sample_status, &[s]), SMP_PLAYING);
        let out = super::super::dsound::mix_now(LATE + 90, RATE);
        assert!(near(out[LATE][0], 0.5) && near(out[LATE + 74][0], 0.5));
        assert!(near(out[LATE + 76][0], 0.0));
        assert_eq!(call(sample_status, &[s]), SMP_DONE);
        super::super::dsound::mix_now(LATE, RATE);

        // 3D: the distances as the integers 200 and 63 (front), 200 and 43 (back), given back
        // as passed; twice the minimum distance away is half as loud, from the middle
        let s = call(allocate_3d_sample_handle, &[0]);
        assert_eq!(call(set_3d_sample_file, &[s, file]), 1);
        call(set_3d_sample_distances, &[s, 200, 63, 200, 43]);
        let words = alloc(16);
        call(sample_3d_distances, &[s, words, words + 4, words + 8, words + 12]);
        assert_eq!([0, 4, 8, 12].map(|k| m.rd32(words + k)), [200, 63, 200, 43]);
        for z in [126.0f32, -86.0] {
            call(set_3d_position, &[s, 0, 0, z.to_bits()]);
            call(start_sample, &[s]);
            let out = super::super::dsound::mix_now(LATE + 50, RATE);
            assert!(out[LATE..].iter().all(|f| near(f[0], 0.25) && near(f[1], 0.25)), "z {z}: {:?}", &out[LATE..LATE + 4]);
            call(end_sample, &[s]);
            super::super::dsound::mix_now(LATE, RATE);
        }
        // past the maximum distance: silent
        call(set_3d_position, &[s, 0, 0, 201.0f32.to_bits()]);
        call(start_sample, &[s]);
        let out = super::super::dsound::mix_now(LATE + 50, RATE);
        assert!(out.iter().all(|f| *f == [0.0; 2]));
        call(end_sample, &[s]);

        // double buffering: signed 8-bit mono, buffer 0 (+0.5) then buffer 1 (-0.5)
        let s = call(allocate_sample_handle, &[0]);
        call(set_sample_type, &[s, 0, DIG_PCM_SIGN]);
        call(set_sample_pan, &[s, 127]);
        let (b0, b1) = (alloc(50), alloc(50));
        m.slice(b0, 50).fill(0x40);
        m.slice(b1, 50).fill(0xc0);
        call(load_sample_buffer, &[s, 0, b0, 50]);
        assert_eq!(call(sample_buffer_ready, &[s]), 1);
        call(load_sample_buffer, &[s, 1, b1, 50]);
        assert_eq!(call(sample_buffer_ready, &[s]), u32::MAX);
        let out = super::super::dsound::mix_now(LATE + 75, RATE);
        assert!(out[LATE..LATE + 50].iter().all(|f| near(f[1], 0.5)));
        assert!(out[LATE + 50..].iter().all(|f| near(f[1], -0.5)), "no gap between the buffers");
        // the first is played: it can be filled again
        assert_eq!(call(sample_buffer_ready, &[s]), 0);
        call(release_sample_handle, &[s]);
    }

    /// A stream as Bink plays it, against mss32.dll 6: each buffer is asked for once, one that
    /// comes late is waited for, and a load of 0 bytes ends the stream.
    #[test]
    fn a_stream_ends_with_a_load_of_0_bytes() {
        let _one = MIXER.lock().unwrap_or_else(|e| e.into_inner());
        const NONE: u32 = u32::MAX;
        super::super::reserve_memory();
        let m = mem();
        let mut c = Cpu::new(m);
        c.r[recomp::rt::ESP] = alloc(0x40);
        let mut call = |f: fn(&mut Cpu) -> u32, args: &[u32]| {
            for (k, &a) in args.iter().enumerate() {
                m.wr32(c.r[recomp::rt::ESP] + 4 + 4 * k as u32, a);
            }
            f(&mut c)
        };
        let mix = |n| super::super::dsound::mix_now(n, RATE);
        let data = alloc(100);
        m.slice(data, 100).fill(0x40);

        // the end in either buffer (buffers 0 and 1 full, or 0, 1 and 0 again)
        for end in [0, 1] {
            let s = call(allocate_sample_handle, &[0]);
            call(set_sample_type, &[s, 0, DIG_PCM_SIGN]);
            let load = |n: u32, bytes: u32| [s, n, if bytes == 0 { 0 } else { data }, bytes];
            assert_eq!(call(sample_buffer_ready, &[s]), 0);
            call(load_sample_buffer, &load(0, 100));
            assert_eq!(call(sample_buffer_ready, &[s]), 1);
            assert_eq!(call(sample_buffer_ready, &[s]), NONE, "given out once");
            call(load_sample_buffer, &load(1, 100));
            assert_eq!(call(sample_buffer_ready, &[s]), NONE, "both are full");
            mix(150);
            assert_eq!(call(sample_buffer_ready, &[s]), 0);
            if end == 1 {
                call(load_sample_buffer, &load(0, 100));
                assert_eq!(call(sample_buffer_ready, &[s]), NONE);
                mix(100);
                assert_eq!(call(sample_buffer_ready, &[s]), 1);
            }
            call(load_sample_buffer, &load(end, 0));
            assert_eq!(call(sample_buffer_ready, &[s]), NONE);
            assert_eq!(call(sample_status, &[s]), SMP_PLAYING, "the last buffer still plays");
            mix(100);
            assert_eq!(call(sample_status, &[s]), SMP_DONE);
            assert_eq!(call(sample_buffer_ready, &[s]), NONE, "over");
            // AIL_init_sample: a new stream
            call(init_sample, &[s]);
            assert_eq!(call(sample_buffer_ready, &[s]), 0);
            call(release_sample_handle, &[s]);
        }

        // too late with a buffer: the sample waits for it and goes on, then ends
        let s = call(allocate_sample_handle, &[0]);
        call(set_sample_type, &[s, 0, DIG_PCM_SIGN]);
        assert_eq!(call(sample_buffer_ready, &[s]), 0);
        call(load_sample_buffer, &[s, 0, data, 100]);
        assert_eq!(call(sample_buffer_ready, &[s]), 1);
        mix(LATE + 200);
        assert_eq!(call(sample_status, &[s]), SMP_PLAYING, "waits");
        // stopped and resumed meanwhile: the old buffer is not heard again
        call(stop_sample, &[s]);
        call(resume_sample, &[s]);
        assert!(mix(50).iter().all(|f| *f == [0.0; 2]));
        call(load_sample_buffer, &[s, 1, data, 100]);
        assert_eq!(call(sample_buffer_ready, &[s]), 0);
        // stopped in the middle: the buffers stay, and it goes on where it was
        mix(50);
        call(stop_sample, &[s]);
        assert_eq!(call(sample_buffer_ready, &[s]), NONE);
        assert_eq!(call(sample_status, &[s]), SMP_STOPPED);
        mix(200);
        call(resume_sample, &[s]);
        mix(25);
        assert_eq!(call(sample_status, &[s]), SMP_PLAYING);
        mix(50);
        // the end loaded after the last buffer was over
        call(load_sample_buffer, &[s, 0, 0, 0]);
        assert_eq!(call(sample_status, &[s]), SMP_DONE);
        assert_eq!(call(sample_buffer_ready, &[s]), NONE);
        call(release_sample_handle, &[s]);
    }

    /// AIL_sample_buffer_info reports that a stream ran dry once its breaks add up, and then
    /// counts anew; not while it plays or is stopped, nor at its end.
    #[test]
    fn a_stream_reports_long_breaks() {
        let _one = MIXER.lock().unwrap_or_else(|e| e.into_inner());
        super::super::reserve_memory();
        let m = mem();
        let mut c = Cpu::new(m);
        c.r[recomp::rt::ESP] = alloc(0x40);
        let mut call = |f: fn(&mut Cpu) -> u32, args: &[u32]| {
            for (k, &a) in args.iter().enumerate() {
                m.wr32(c.r[recomp::rt::ESP] + 4 + 4 * k as u32, a);
            }
            f(&mut c)
        };
        let play_out = || {
            super::super::dsound::mix_now(LATE + 300, RATE);
        };
        let wait = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
        let data = alloc(100);
        m.slice(data, 100).fill(0x40);
        let s = call(allocate_sample_handle, &[0]);
        let info = [s, 0, 0, 0, 0];
        call(set_sample_type, &[s, 0, DIG_PCM_SIGN]);
        assert_eq!(call(sample_buffer_info, &info), 0, "nothing loaded yet");
        call(load_sample_buffer, &[s, 0, data, 100]);
        wait(110);
        assert_eq!(call(sample_buffer_info, &info), 0, "plays");
        // two breaks, each too short alone (with the time the test itself takes)
        play_out();
        assert_eq!(call(sample_buffer_info, &info), 0, "just ran dry");
        wait(60);
        call(load_sample_buffer, &[s, 1, data, 100]);
        assert_eq!(call(sample_buffer_info, &info), 0, "plays again");
        play_out();
        wait(60);
        assert_eq!(call(sample_buffer_info, &info), 1, "60 + 60 ms");
        assert_eq!(call(sample_buffer_info, &info), 0, "told once");
        // stopped: no break
        call(stop_sample, &[s]);
        wait(110);
        assert_eq!(call(sample_buffer_info, &info), 0, "stopped");
        call(resume_sample, &[s]);
        assert_eq!(call(sample_buffer_info, &info), 0, "stopped time does not count");
        // the end is loaded: nothing to report however long it is over
        call(load_sample_buffer, &[s, 0, data, 100]);
        call(load_sample_buffer, &[s, 1, 0, 0]);
        play_out();
        wait(110);
        assert_eq!(call(sample_buffer_info, &info), 0, "over");
        assert_eq!(call(sample_status, &[s]), SMP_DONE);
        call(release_sample_handle, &[s]);
    }

    /// IMA ADPCM: a block's header sample first, then the codes from the low nibble on.
    #[test]
    fn ima_adpcm() {
        let pcm = ima_decode(&[0, 0, 0, 0, 0x77, 0, 0, 0], 8, 1);
        assert_eq!(pcm.len(), 9);
        assert_eq!(&pcm[..3], &[0, 11, 41]);
    }

    /// A fmt body of `tag` with `len` bytes, the first 16 holding 8-bit mono PCM fields.
    fn fmt_body(tag: u16, len: usize) -> Vec<u8> {
        let mut b = Vec::new();
        for w in [tag, 1] {
            b.extend_from_slice(&w.to_le_bytes());
        }
        b.extend_from_slice(&RATE.to_le_bytes());
        b.extend_from_slice(&RATE.to_le_bytes());
        for w in [1u16, 8] {
            b.extend_from_slice(&w.to_le_bytes());
        }
        b.resize(len, 0);
        b
    }

    /// A RIFF/WAVE file in guest memory from `(id, declared length, body)` chunks; the RIFF
    /// size is the bytes that follow it.
    fn riff(chunks: &[(&[u8; 4], u32, &[u8])]) -> u32 {
        let mut body = b"WAVE".to_vec();
        for (id, len, data) in chunks {
            body.extend_from_slice(*id);
            body.extend_from_slice(&len.to_le_bytes());
            body.extend_from_slice(data);
            if data.len() % 2 == 1 {
                body.push(0);
            }
        }
        let mut h = b"RIFF".to_vec();
        h.extend_from_slice(&(body.len() as u32).to_le_bytes());
        h.extend_from_slice(&body);
        let m = mem();
        let p = alloc(h.len() as u32);
        m.slice(p, h.len()).copy_from_slice(&h);
        p
    }

    /// Damaged WAVE files: a chunk length past the end ends the search, a `data` chunk is
    /// clamped to the end and played, a `fmt ` chunk shorter than its fields or past the end
    /// is no sound.
    #[test]
    fn wave_file_damaged_chunks() {
        super::super::reserve_memory();
        let pcm = [0x40u8, 0xc0, 0x40, 0xc0];
        let fmt = fmt_body(1, 16);

        // normal: 4 bytes of 8-bit PCM
        let p = riff(&[(b"fmt ", 16, &fmt), (b"data", 4, &pcm)]);
        let (d, bytes, rate, channels, bits) = wave_file(p).expect("normal file");
        assert_eq!((bytes, rate, channels, bits), (4, RATE, 1, 8));
        assert_eq!(mem().slice(d, 4), &pcm[..]);

        // data length 0xffffffff: clamped to the bytes in the file, and played
        let p = riff(&[(b"fmt ", 16, &fmt), (b"data", u32::MAX, &pcm)]);
        let (_, bytes, ..) = wave_file(p).expect("data length past the end");
        assert_eq!(bytes, 4);

        // unknown chunk with length 0xffffffff after data: the search ends there, the data played
        let p = riff(&[(b"fmt ", 16, &fmt), (b"data", 4, &pcm), (b"junk", u32::MAX, &[1, 2, 3])]);
        let (_, bytes, ..) = wave_file(p).expect("chunk past the end after data");
        assert_eq!(bytes, 4);

        // fmt of 8 bytes: its fields are not all there
        let p = riff(&[(b"fmt ", 8, &fmt[..8]), (b"data", 4, &pcm)]);
        assert!(wave_file(p).is_none(), "8-byte fmt");

        // fmt length past the end: the file ends inside it
        let p = riff(&[(b"fmt ", 16, &fmt[..12])]);
        assert!(wave_file(p).is_none(), "fmt past the end");
        let p = riff(&[(b"fmt ", u32::MAX, &fmt)]);
        assert!(wave_file(p).is_none(), "fmt length 0xffffffff");
    }

    /// IMA ADPCM (tag 0x11) with its usual 20-byte fmt: still played.
    #[test]
    fn wave_file_ima_fmt_20() {
        super::super::reserve_memory();
        // one 4-byte block: header (sample 0, index 0), no codes
        let mut fmt = fmt_body(0x11, 20);
        fmt[12..14].copy_from_slice(&4u16.to_le_bytes());
        let p = riff(&[(b"fmt ", 20, &fmt), (b"data", 4, &[0, 0, 0, 0])]);
        assert!(wave_file(p).is_some());
    }
}
