//! A single music clock drives primary and secondary instances. A command
//! captures its target IDs when submitted, even if execution is deferred.
use super::*;
use dls::{Controls, Voice};
use std::collections::{BTreeMap, VecDeque};

pub const SECONDARY: u32 = 0x80;
pub const QUEUE: u32 = 0x100;
pub const GRID: u32 = 0x800;
pub const BEAT: u32 = 0x1000;
pub const MEASURE: u32 = 0x2000;
pub const DEFAULT: u32 = 0x4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Kind {
    Start = 0,
    End = 1,
    AlmostEnd = 2,
    Abort = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Notification {
    pub kind: Kind,
    pub instance: u64,
    pub segment: u64,
    pub frame: u64,
}

#[derive(Clone, Copy)]
pub enum Which {
    All,
    Segment(u64),
    Instance(u64),
}
impl Which {
    fn matches(self, i: &Instance) -> bool {
        match self {
            Self::All => true,
            Self::Segment(id) => id == i.score.id,
            Self::Instance(id) => id == i.id,
        }
    }
}
#[derive(Clone)]
struct Instance {
    id: u64,
    score: Arc<Score>,
    secondary: bool,
    start: f64,
    stop: Option<f64>,
    cursor: usize,
    almost: bool,
    map: BTreeMap<u32, u32>,
}
impl Instance {
    fn end(&self) -> f64 {
        self.start + self.score.ticks as f64
    }
    fn message(&self, kind: Kind, frame: u64) -> Notification {
        Notification {
            kind,
            frame,
            segment: self.score.id,
            instance: self.id,
        }
    }
}

#[derive(Clone)]
struct Ramp {
    owner: u64,
    at: f64,
    curve: Curve,
}
#[derive(Clone)]
struct Channel {
    download: Option<Download>,
    bank: Option<Arc<Bank>>,
    patch: u32,
    transpose: i16,
    pan: f32,
    values: [f32; 6],
    ramps: Vec<Ramp>,
}
impl Default for Channel {
    fn default() -> Self {
        Self {
            download: None,
            bank: None,
            patch: 0,
            transpose: 0,
            pan: 64. / 127.,
            values: [100., 127., 0., 2., 0., 8192.],
            ramps: vec![],
        }
    }
}
fn slot(cc: u8) -> usize {
    match cc {
        7 => 0,
        11 => 1,
        1 => 2,
        6 => 3,
        64 => 4,
        _ => 5,
    }
}
impl Channel {
    fn set(&mut self, cc: u8, value: f32) {
        self.ramps.retain(|r| r.curve.cc != cc);
        self.values[slot(cc)] = value;
    }
    fn finish(&mut self, owner: u64, tick: f64) {
        self.ramps.retain(|r| {
            if r.owner != owner {
                return true;
            }
            let elapsed = tick - r.at;
            let c = r.curve;
            self.values[slot(c.cc)] = match c.reset {
                Some((duration, value)) if elapsed <= (c.duration as f64 + duration as f64) => {
                    value
                }
                _ => c.value(elapsed),
            };
            false
        });
    }
    fn controls(&self, tick: f64) -> Controls {
        let mut v = self.values;
        for r in &self.ramps {
            v[slot(r.curve.cc)] = r.curve.value(tick - r.at);
        }
        Controls {
            pan: self.pan,
            gain: (v[0] * v[1] / (127. * 127.)).powi(2),
            wheel: v[2] / 127.,
            bend: (v[5] - 8192.) * v[3] * 100. / 8192.,
            sustain: v[4] >= 64.,
        }
    }
}

#[derive(Clone)]
pub struct Performance {
    rate: u32,
    limit: usize,
    master: f32,
    tempo: f64,
    meter: Meter,
    origin: f64,
    tick: f64,
    frame: u64,
    next: f64,
    serial: u64,
    active: Vec<Instance>,
    pending: Vec<Instance>,
    messages: VecDeque<Notification>,
    channels: BTreeMap<u32, Channel>,
    voices: Vec<Voice>,
}
impl Performance {
    pub fn new(rate: u32, voices: usize) -> Self {
        Self {
            rate: rate.max(1),
            limit: voices,
            master: 1.,
            tempo: 120.,
            meter: Meter {
                beat: 768,
                measure: 3072,
                grid: 192,
            },
            origin: 0.,
            tick: 0.,
            frame: 0,
            next: f64::INFINITY,
            serial: 0,
            active: vec![],
            pending: vec![],
            messages: VecDeque::new(),
            channels: BTreeMap::new(),
            voices: vec![],
        }
    }
    pub fn frame(&self) -> u64 {
        self.frame
    }
    pub fn tempo(&self) -> f64 {
        self.tempo
    }
    pub fn voice_count(&self) -> usize {
        self.voices.len()
    }
    pub fn notification(&mut self) -> Option<Notification> {
        self.messages.pop_front()
    }
    pub fn set_master_volume(&mut self, hundredth_db: i32) {
        self.master = 10f32.powf(hundredth_db.clamp(-10000, 2000) as f32 / 2000.);
    }
    pub fn download(&mut self, band: &Download) {
        for (&ch, (inst, bank)) in band.entries() {
            let c = self.channels.entry(ch).or_default();
            c.download = Some(band.clone());
            c.bank = bank.clone();
            c.patch = inst.patch;
            c.transpose = inst.transpose;
            if let Some(pan) = inst.pan {
                c.pan = pan as f32 / 127.;
            }
            if let Some(vol) = inst.volume {
                c.set(7, vol as f32);
            }
        }
    }
    pub fn unload(&mut self, band: &Download) {
        self.channels
            .retain(|_, c| !c.download.as_ref().is_some_and(|d| d.same(band)));
    }

    fn boundary(&self, mut flags: u32, resolution: u32) -> f64 {
        if flags & QUEUE != 0 {
            return self
                .active
                .iter()
                .chain(&self.pending)
                .filter(|i| !i.secondary)
                .map(Instance::end)
                .fold(self.tick, f64::max);
        }
        if flags & DEFAULT != 0 {
            flags |= resolution;
        }
        let size = if flags & MEASURE != 0 {
            self.meter.measure
        } else if flags & BEAT != 0 {
            self.meter.beat
        } else if flags & GRID != 0 {
            self.meter.grid
        } else {
            return self.tick;
        } as f64;
        self.origin + (((self.tick - self.origin) / size).floor() + 1.) * size
    }

    pub fn play(&mut self, score: Arc<Score>, flags: u32) -> u64 {
        self.serial += 1;
        let id = self.serial;
        let start = self.boundary(flags, score.resolution);
        let secondary = flags & SECONDARY != 0;
        if !secondary && flags & QUEUE == 0 {
            self.pending.retain(|i| i.secondary || i.start < start);
        }
        self.pending.push(Instance {
            id,
            score,
            start,
            secondary,
            stop: None,
            cursor: 0,
            almost: false,
            map: BTreeMap::new(),
        });
        self.dispatch();
        id
    }
    pub fn is_playing(&self, which: Which) -> bool {
        self.active.iter().any(|i| which.matches(i))
    }
    /// Includes queued starts. A replacement can discard one without a
    /// notification, so its client must be able to retire the state.
    pub(crate) fn contains_instance(&self, id: u64) -> bool {
        self.active.iter().chain(&self.pending).any(|i| i.id == id)
    }
    pub fn stop(&mut self, which: Which, flags: u32) {
        let resolution = self
            .active
            .iter()
            .find(|i| !i.secondary)
            .map_or(0, |i| i.score.resolution);
        let at = self.boundary(flags, resolution);
        for i in self.active.iter_mut().filter(|i| which.matches(i)) {
            i.stop = Some(i.stop.map_or(at, |old| old.min(at)));
        }
        self.dispatch();
    }

    fn finish(&mut self, index: usize, kind: Kind) {
        let i = self.active.remove(index);
        self.messages.push_back(i.message(kind, self.frame));
        for c in self.channels.values_mut() {
            c.finish(i.id, self.tick);
        }
        for v in self.voices.iter_mut().filter(|v| v.owner == i.id) {
            v.release();
        }
    }

    fn apply(&mut self, index: usize, at: f64, event: Event) {
        let i = &mut self.active[index];
        let map = |ch| i.map.get(&ch).copied().unwrap_or(ch);
        match event {
            Event::Tempo(t) => self.tempo = t,
            Event::Meter(m) => {
                self.origin = at;
                self.meter = m;
            }
            Event::Band(b) => self.download(&b),
            Event::Map(ch, to) => {
                i.map.insert(ch, to);
            }
            Event::Controller(ch, curve) => {
                let ch = map(ch);
                if ch != u32::MAX {
                    let c = self.channels.entry(ch).or_default();
                    c.set(curve.cc, curve.from);
                    c.ramps.push(Ramp {
                        owner: i.id,
                        at,
                        curve,
                    });
                }
            }
            Event::Note(mut n) => {
                n.channel = map(n.channel);
                let Some(c) = self.channels.get(&n.channel) else {
                    return;
                };
                let Some(bank) = &c.bank else { return };
                let key = n.key as i32 + c.transpose as i32;
                if !(0..128).contains(&key) || self.limit == 0 {
                    return;
                }
                n.key = key as u8;
                let off = i.start + n.start as f64 + n.duration as f64;
                let Some(voice) = bank.voice(c.patch, n, self.rate, i.id, off) else {
                    return;
                };
                self.voices.retain(|v| !voice.excludes(v));
                if self.voices.len() == self.limit {
                    self.voices.remove(0);
                }
                self.voices.push(voice);
            }
        }
    }
    fn step(&self) -> f64 {
        self.tempo * PPQ as f64 / (60. * self.rate as f64)
    }

    // Round to the nearest sample, and service a boundary even at the
    // exclusive end of a mix request. An end and its successor share a frame.
    fn dispatch(&mut self) {
        let due = self.tick + self.step() * 0.5;
        let mut j = 0;
        while j < self.active.len() {
            let i = &self.active[j];
            if i.end() <= due {
                self.finish(j, Kind::End);
            } else if i.stop.is_some_and(|t| t <= due) {
                self.finish(j, Kind::Abort);
            } else {
                j += 1;
            }
        }
        while let Some(p) = self.pending.iter().position(|i| i.start <= due) {
            let i = self.pending.remove(p);
            if !i.secondary {
                if let Some(old) = self.active.iter().position(|i| !i.secondary) {
                    self.finish(old, Kind::Abort);
                }
                self.origin = i.start;
            }
            self.messages.push_back(i.message(Kind::Start, self.frame));
            self.active.push(i);
        }
        self.next = self
            .pending
            .iter()
            .map(|i| i.start)
            .fold(f64::INFINITY, f64::min);
        for index in 0..self.active.len() {
            loop {
                let i = &mut self.active[index];
                let Some((tick, event)) = i.score.events.get(i.cursor) else {
                    break;
                };
                let at = i.start + *tick as f64;
                if at > due {
                    self.next = self.next.min(at);
                    break;
                }
                i.cursor += 1;
                let e = event.clone();
                self.apply(index, at, e);
            }
        }
        for i in &mut self.active {
            self.next = self.next.min(i.end()).min(i.stop.unwrap_or(f64::INFINITY));
            if !i.almost {
                let almost = i.end() - self.tempo * PPQ as f64 / 60.;
                if almost <= due {
                    i.almost = true;
                    self.messages
                        .push_back(i.message(Kind::AlmostEnd, self.frame));
                } else {
                    self.next = self.next.min(almost);
                }
            }
        }
    }

    /// Add stereo samples to the caller's bus. No loader, locks or block clock.
    pub fn mix(&mut self, frames: &mut [[f32; 2]]) {
        let mut step = self.step();
        for out in frames {
            let mut sample = [0.; 2];
            let tick = self.tick + 0.5 * step;
            self.voices.retain_mut(|v| {
                let Some(c) = self.channels.get(&v.channel) else {
                    return false;
                };
                v.sample(&c.controls(self.tick), tick, &mut sample)
            });
            out[0] += sample[0] * self.master;
            out[1] += sample[1] * self.master;
            self.tick += step;
            self.frame += 1;
            if self.tick + step * 0.5 >= self.next {
                self.dispatch();
                step = self.step();
            }
        }
    }
}
