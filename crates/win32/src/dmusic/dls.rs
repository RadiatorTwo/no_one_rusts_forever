//! DLS Level 1. A region can override the wave's sampler settings and
//! the instrument's articulation. Wave links index pool cues, not wave order.

use super::Note;
use super::riff::*;
use std::io::{Error, Result};
use std::sync::Arc;

struct Sample {
    pcm: Vec<i16>,
    rate: u32,
    sampler: Option<Sampler>,
}

#[derive(Clone, Copy)]
struct Sampler {
    root: u16,
    fine: i16,
    gain: f32,
    repeat: Option<(usize, usize)>,
}

fn sampler(data: &[u8]) -> Result<Sampler> {
    let n = dword(data, 0)? as usize;
    let repeat = match dword(data, 16)? {
        0 => None,
        1 if n >= 20 && n <= data.len() && dword(data, n + 4)? == 0 => {
            let start = dword(data, n + 8)?;
            let end = start.wrapping_add(dword(data, n + 12)?);
            Some((start as usize, end as usize))
        }
        _ => return Err(Error::other("unsupported DLS loop")),
    };
    Ok(Sampler {
        root: word(data, 4)?,
        fine: word(data, 6)? as i16,
        gain: db_gain(fixed(data, 8)?),
        repeat,
    })
}

/// A loop that does not fit its wave of `len` samples. Measured with Windows'
/// synthesizer: it ends with the wave, a start past the wave is its beginning,
/// and an empty loop is none. (Windows repeats one sample more when it cuts.)
fn fit((start, end): (usize, usize), len: usize) -> Option<(usize, usize)> {
    let start = if start > len { 0 } else { start };
    let end = end.min(len);
    (start < end).then_some((start, end))
}

fn fixed(data: &[u8], at: usize) -> Result<f32> {
    Ok(dword(data, at)? as i32 as f32 / 65536.0)
}

// DLS gain is in tenths of a decibel. Time is in timecents, 1200 per doubling.
fn db_gain(value: f32) -> f32 {
    10f32.powf(value / 200.0)
}

fn seconds(value: f32) -> f32 {
    if value <= -32768.0 {
        0.0
    } else {
        (value / 1200.0).exp2()
    }
}

#[derive(Clone, Copy)]
struct Art {
    eg_pitch: f32,
    eg_attack: f32,
    eg_decay: f32,
    eg_key_decay: f32,
    eg_sustain: f32,
    eg_release: f32,
    attack: f32,
    velocity_attack: f32,
    decay: f32,
    key_decay: f32,
    release: f32,
    sustain: f32,
    pan: f32,
    velocity_gain: f32,
    lfo_pitch: f32,
    lfo_gain: f32,
    wheel_pitch: f32,
    wheel_gain: f32,
    frequency: f32,
    delay: f32,
}

fn articulation(items: &[Chunk<'_>]) -> Result<Art> {
    let mut art = Art {
        eg_pitch: 0.,
        eg_attack: -32768.,
        eg_decay: -32768.,
        eg_key_decay: 0.,
        eg_sustain: 1.,
        eg_release: 0.,
        attack: -32768.0,
        velocity_attack: 0.0,
        decay: -32768.0,
        key_decay: 0.0,
        release: -32768.0,
        sustain: 1.0,
        pan: 0.0,
        velocity_gain: -960.0,
        lfo_pitch: 0.0,
        lfo_gain: 0.0,
        wheel_pitch: 0.,
        wheel_gain: 0.,
        frequency: 5.0,
        delay: 0.0,
    };
    let Some(list) = items.find(b"lart") else {
        return Ok(art);
    };
    let data = list.path(&[b"art1"])?.data;
    let start = dword(data, 0)? as usize;
    let count = dword(data, 4)? as usize;
    let connections = data
        .get(start..)
        .and_then(|d| d.get(..count.checked_mul(12)?))
        .ok_or_else(|| Error::other("short DLS connection list"))?;
    for c in connections.chunks_exact(12) {
        let scale = fixed(c, 8)?;
        match (word(c, 0)?, word(c, 2)?, word(c, 4)?, word(c, 6)?) {
            (0, 0, 4, 0) => art.pan = scale / 1000.0,
            (0, 0, 0x206, 0) => art.attack = scale,
            (0, 0, 0x207, 0) => art.decay = scale,
            (0, 0, 0x209, 0) => art.release = scale,
            (0, 0, 0x20a, 0) => art.sustain = (scale / 1000.0).clamp(0.0, 1.0),
            (2, 0, 0x206, 0) => art.velocity_attack = scale,
            (3, 0, 0x207, 0) => art.key_decay = scale,
            (2, 0, 1, 1) => art.velocity_gain = scale,
            (0, 0, 0x104, 0) => art.frequency = 440.0 * ((scale - 6900.0) / 1200.0).exp2(),
            (0, 0, 0x105, 0) => art.delay = seconds(scale),
            (1, 0, 1, 0) => art.lfo_gain = scale,
            (1, 0, 3, 0) => art.lfo_pitch = scale,
            (1, 0x81, 1, 0) => art.wheel_gain = scale,
            (1, 0x81, 3, 0) => art.wheel_pitch = scale,
            (5, 0, 3, 0) => art.eg_pitch = scale,
            (0, 0, 0x30a, 0) => art.eg_attack = scale,
            (0, 0, 0x30b, 0) => art.eg_decay = scale,
            (0, 0, 0x30d, 0) => art.eg_release = seconds(scale),
            (0, 0, 0x30e, 0) => art.eg_sustain = (scale / 1000.).clamp(0., 1.),
            (3, 0, 0x30b, 0) => art.eg_key_decay = scale,
            other => {
                return Err(Error::other(format!(
                    "unsupported DLS connection {other:?}"
                )));
            }
        }
    }
    Ok(art)
}

struct Region {
    overlaps: bool,
    group: u16,
    keys: std::ops::RangeInclusive<u16>,
    velocities: std::ops::RangeInclusive<u16>,
    wave: usize,
    settings: Sampler,
    art: Art,
}

#[derive(Default)]
pub struct Bank {
    waves: Vec<Arc<Sample>>,
    patches: std::collections::BTreeMap<u32, Vec<Region>>,
}

impl Bank {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let root = chunks(riff(data, b"DLS ")?.data)?;
        let mut waves = Vec::new();
        let mut offsets = std::collections::BTreeMap::new();
        for wave in chunks(root.need(b"wvpl")?.data)? {
            if &wave.id != b"wave" {
                continue;
            }
            let fields = chunks(wave.data)?;
            let fmt = fields.need(b"fmt ")?.data;
            let rate = dword(fmt, 4)?;
            let raw = fields.need(b"data")?.data;
            if word(fmt, 0)? != 1
                || word(fmt, 2)? != 1
                || word(fmt, 14)? != 16
                || rate == 0
                || raw.is_empty()
                || raw.len() % 2 != 0
            {
                return Err(Error::other("expected mono 16-bit PCM in DLS"));
            }
            offsets.insert(wave.offset, waves.len());
            waves.push(Arc::new(Sample {
                rate,
                pcm: raw
                    .chunks_exact(2)
                    .map(|p| i16::from_le_bytes([p[0], p[1]]))
                    .collect(),
                sampler: fields.find(b"wsmp").map(|s| sampler(s.data)).transpose()?,
            }));
        }
        let table = root.need(b"ptbl")?.data;
        let base = dword(table, 0)? as usize;
        let count = dword(table, 4)?;
        let mut patches = std::collections::BTreeMap::new();
        for ins in chunks(root.need(b"lins")?.data)? {
            if &ins.id != b"ins " {
                continue;
            }
            let items = chunks(ins.data)?;
            let h = items.need(b"insh")?.data;
            let bank = dword(h, 4)?;
            let patch = (bank & 0x8000_0000) | ((bank & 0x7f7f) << 8) | dword(h, 8)?;
            let art = articulation(&items)?;
            let mut regions = Vec::new();
            for region in chunks(items.need(b"lrgn")?.data)? {
                if &region.id != b"rgn " {
                    continue;
                }
                let fields = chunks(region.data)?;
                let range = fields.need(b"rgnh")?.data;
                let cue = dword(fields.need(b"wlnk")?.data, 8)?;
                if cue >= count {
                    return Err(Error::other("DLS cue outside pool table"));
                }
                let offset = dword(
                    table
                        .get(base..)
                        .ok_or_else(|| Error::other("short pool table"))?,
                    (cue as usize).saturating_mul(4),
                )? as usize;
                let &wave = offsets
                    .get(&offset)
                    .ok_or_else(|| Error::other("invalid DLS cue"))?;
                let mut settings = fields
                    .find(b"wsmp")
                    .map(|s| sampler(s.data))
                    .transpose()?
                    .or(waves[wave].sampler)
                    .ok_or_else(|| Error::other("missing DLS sampler"))?;
                settings.repeat = settings.repeat.and_then(|r| fit(r, waves[wave].pcm.len()));
                regions.push(Region {
                    overlaps: word(range, 8)? & 1 != 0,
                    group: word(range, 10)?,
                    keys: word(range, 0)?..=word(range, 2)?,
                    velocities: word(range, 4)?..=word(range, 6)?,
                    wave,
                    settings,
                    art: if fields.find(b"lart").is_some() {
                        articulation(&fields)?
                    } else {
                        art
                    },
                });
            }
            patches.insert(patch, regions);
        }
        Ok(Self { waves, patches })
    }

    pub(super) fn voice(
        &self,
        patch: u32,
        n: Note,
        rate: u32,
        owner: u64,
        off: f64,
    ) -> Option<Voice> {
        let r = self.patches.get(&patch)?.iter().find(|r| {
            r.keys.contains(&(n.key as u16)) && r.velocities.contains(&(n.velocity as u16))
        })?;
        let wave = self.waves[r.wave].clone();
        let mut a = r.art;
        a.eg_attack = seconds(a.eg_attack);
        a.eg_decay = seconds(a.eg_decay + a.eg_key_decay * n.key as f32 / 127.);
        let s = r.settings;
        let velocity = n.velocity as f32 / 127.;
        let cents = (n.key as f64 - s.root as f64) * 100. + s.fine as f64;
        Some(Voice {
            owner,
            off,
            channel: n.channel,
            key: n.key,
            patch,
            overlaps: r.overlaps,
            group: r.group,
            rate: rate as f32,
            attack: seconds(a.attack + a.velocity_attack * velocity),
            decay: seconds(a.decay + a.key_decay * n.key as f32 / 127.),
            release: seconds(a.release),
            released: None,
            fade: None,
            volume: s.gain * db_gain(a.velocity_gain * (-velocity.log10() / 2.4).clamp(0., 1.)),
            step: wave.rate as f64 / rate as f64 * (cents / 1200.).exp2(),
            repeat: s.repeat,
            wave,
            art: a,
            pos: 0.,
            age: 0,
            until: 0,
            speed: 0.,
            gain: None,
            slope: [0.; 2],
        })
    }
}

/// Controllers and envelopes are evaluated at this distance, on frames that do
/// not depend on the caller's blocks. The gain runs in a line between them.
const CONTROL: u64 = 32;

/// How long a voice without a release, or one that is cut, fades in seconds.
/// The real synthesizer fades over one block of its mixer: 20 ms when it was
/// asked for 20 ms at a time, 4.5 ms for 4.5 ms. [H] 20 ms while it plays.
const FADE: f32 = 0.02;

/// Measured: 6 dB above the pan law, and each side of a voice stops at 0 dB.
const BOOST: f32 = 1.9952623;
const PAN_FLOOR: f32 = 0.0559; // -25.05 dB

#[derive(Clone)]
pub(super) struct Voice {
    pub owner: u64,
    pub off: f64,
    pub channel: u32,
    key: u8,
    patch: u32,
    overlaps: bool,
    group: u16,
    wave: Arc<Sample>,
    repeat: Option<(usize, usize)>,
    art: Art,
    rate: f32,
    attack: f32,
    decay: f32,
    release: f32,
    released: Option<(u64, f32)>,
    fade: Option<u64>,
    volume: f32,
    step: f64,
    pos: f64,
    age: u64,
    /// The frame of the next evaluation, and what holds until then.
    until: u64,
    speed: f64,
    gain: Option<[f32; 2]>,
    slope: [f32; 2],
}

pub(super) struct Controls {
    pub pan: f32,
    pub gain: f32,
    pub wheel: f32,
    pub bend: f32,
    pub sustain: bool,
}
impl Voice {
    /// The same key sounds once per channel unless the region allows more.
    pub fn replaces(&self, old: &Self) -> bool {
        self.channel == old.channel
            && (self.key == old.key && !self.overlaps
                || self.group != 0 && self.group == old.group && self.patch == old.patch)
    }
    /// Fade out quickly. False if nothing was heard yet.
    pub fn cut(&mut self) -> bool {
        self.fade.get_or_insert(self.age);
        self.until = 0;
        self.age != 0
    }
    pub fn fading(&self) -> bool {
        self.fade.is_some()
    }
    /// Something changed: evaluate again at the next frame.
    pub fn refresh(&mut self) {
        self.until = 0;
    }
    fn envelope(&self, t: f32) -> f32 {
        if t < self.attack {
            return t / self.attack;
        }
        let floor = 1. - self.art.sustain;
        let decay = if self.decay > 0. {
            ((t - self.attack) / self.decay).min(floor)
        } else {
            floor
        };
        if decay == 0. {
            1.
        } else {
            db_gain(-960. * decay)
        }
    }
    pub fn release(&mut self) {
        if self.released.is_none() {
            self.released = Some((self.age, self.envelope(self.age as f32 / self.rate)));
            if self.release < FADE {
                self.fade.get_or_insert(self.age);
            }
            self.until = 0;
        }
    }

    /// The gains of both sides at an age, or None once the voice has ended.
    fn level(&self, age: u64, c: &Controls) -> Option<[f32; 2]> {
        let since = |at: u64| (age - at) as f32 / self.rate;
        let envelope = match self.released {
            None => self.envelope(since(0)),
            Some((_, held)) if self.release < FADE => held,
            Some((at, _)) if since(at) >= self.release => return None,
            Some((at, held)) => held * db_gain(-960. * since(at) / self.release),
        };
        let fade = match self.fade {
            None => 1.,
            Some(at) if since(at) >= FADE => return None,
            Some(at) => 1. - since(at) / FADE,
        };
        let a = &self.art;
        let tremolo = a.lfo_gain + c.wheel * a.wheel_gain;
        let tremolo = match tremolo {
            0. => 1.,
            depth => db_gain(self.lfo(since(0)) * depth),
        };
        let gain = BOOST * envelope * self.volume * c.gain * tremolo;
        let pan = (c.pan + 128. * a.pan).clamp(0., 127.) / 127.;
        Some([1. - pan, pan].map(|p| (gain * p.sqrt().max(PAN_FLOOR)).min(1.) * fade))
    }
    fn lfo(&self, t: f32) -> f32 {
        if t < self.art.delay {
            return 0.;
        }
        ((t - self.art.delay) * std::f32::consts::TAU * self.art.frequency).sin()
    }
    fn cents(&self, c: &Controls) -> f32 {
        let a = &self.art;
        let t = self.age as f32 / self.rate;
        let mut cents = c.bend;
        let vibrato = a.lfo_pitch + c.wheel * a.wheel_pitch;
        if vibrato != 0. {
            cents += self.lfo(t) * vibrato;
        }
        if a.eg_pitch != 0. {
            let level = |time: f32| {
                if time < a.eg_attack {
                    time / a.eg_attack
                } else if a.eg_decay > 0. {
                    (1. - (time - a.eg_attack) / a.eg_decay).max(a.eg_sustain)
                } else {
                    a.eg_sustain
                }
            };
            let eg = match self.released {
                None => level(t),
                Some((at, _)) if a.eg_release > 0. => (level(at as f32 / self.rate)
                    - (self.age - at) as f32 / self.rate / a.eg_release)
                    .max(0.),
                _ => 0.,
            };
            cents += eg * a.eg_pitch;
        }
        cents
    }

    /// Set speed and gains for the frames up to the next evaluation. False
    /// if the voice has ended.
    fn evaluate(&mut self, frame: u64, off: u64, controls: &impl Fn(u64) -> Controls) -> bool {
        let mut until = (frame / CONTROL + 1) * CONTROL;
        if frame < off {
            until = until.min(off);
        }
        let c = controls(until);
        if frame >= off && !c.sustain {
            self.release();
        }
        // End on the frame, not at the next step.
        let rest = |at: u64, length: f32| {
            let end = at + (length * self.rate).ceil() as u64;
            end.saturating_sub(self.age).max(1)
        };
        if let Some(at) = self.fade {
            until = until.min(frame + rest(at, FADE));
        }
        if let (Some((at, _)), true) = (self.released, self.release >= FADE) {
            until = until.min(frame + rest(at, self.release));
        }
        let now = match self.gain {
            Some(gain) => Some(gain),
            None => self.level(self.age, &controls(frame)),
        };
        let (Some(now), true) = (now, self.level(self.age, &c).is_some()) else {
            return false;
        };
        let frames = until - frame;
        let next = self.level(self.age + frames, &c).unwrap_or_default();
        self.gain = Some(now);
        self.slope = [0, 1].map(|i| (next[i] - now[i]) / frames as f32);
        let cents = self.cents(&c);
        self.speed = if cents == 0. {
            self.step
        } else {
            self.step * (cents as f64 / 1200.).exp2()
        };
        self.until = until;
        true
    }

    /// Add the frames from `frame` on. `off` is the frame of the note-off,
    /// `controls` gives the channel's state at a frame. False once ended.
    pub fn render(
        &mut self,
        frame: u64,
        off: u64,
        controls: impl Fn(u64) -> Controls,
        out: &mut [[f32; 2]],
    ) -> bool {
        let mut done = 0;
        while done < out.len() {
            let at = frame + done as u64;
            if at >= self.until && !self.evaluate(at, off, &controls) {
                return false;
            }
            let count = (self.until - at).min((out.len() - done) as u64) as usize;
            if !self.run(&mut out[done..done + count]) {
                return false;
            }
            done += count;
        }
        true
    }
    fn run(&mut self, out: &mut [[f32; 2]]) -> bool {
        let pcm = &self.wave.pcm;
        let mut gain = self.gain.unwrap_or_default();
        for out in out.iter_mut() {
            if let Some((lo, hi)) = self.repeat {
                if self.pos >= hi as f64 {
                    self.pos = lo as f64 + (self.pos - hi as f64) % (hi - lo) as f64;
                }
            } else if self.pos >= pcm.len() as f64 {
                return false;
            }
            let i = self.pos as usize;
            let next = match self.repeat {
                Some((lo, hi)) if i + 1 == hi => lo,
                _ => (i + 1).min(pcm.len() - 1),
            };
            let x = pcm[i] as f32;
            let sample = (x + (pcm[next] as f32 - x) * (self.pos - i as f64) as f32) / 32768.;
            for side in 0..2 {
                out[side] += sample * gain[side];
                gain[side] += self.slope[side];
            }
            self.pos += self.speed;
        }
        self.gain = Some(gain);
        self.age += out.len() as u64;
        true
    }
}
