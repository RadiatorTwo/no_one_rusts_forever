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
}
impl Instance {
    fn end(&self) -> f64 {
        self.start + self.score.ticks as f64
    }
    /// The end, or an earlier stop.
    fn last(&self) -> f64 {
        self.stop.map_or(self.end(), |stop| stop.min(self.end()))
    }
    /// Stopped before it can start.
    fn cancelled(&self) -> bool {
        self.stop.is_some_and(|stop| stop <= self.start)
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
    /// A jump during the curve: its value, and the curve's own at that time.
    jump: Option<(f32, f32)>,
}
impl Ramp {
    fn running(&self, tick: f64) -> bool {
        tick < self.at + self.curve.duration as f64
    }
    // Curves are sent as controller messages, one per change. So a jump
    // lasts until the curve sends its next value, at the latest its end.
    fn value(&self, tick: f64) -> f32 {
        let own = self.curve.value(tick - self.at);
        match self.jump {
            Some((to, from)) if self.running(tick) && own.round() == from => to,
            _ => own,
        }
    }
}

/// Frames to music time since the last change of tempo. Counting from there
/// keeps the result independent of the caller's blocks.
#[derive(Clone, Copy)]
struct Clock {
    frame: u64,
    tick: f64,
    step: f64,
}
impl Clock {
    const SLACK: f64 = 1e-6;
    fn at(&self, frame: u64) -> f64 {
        self.tick + (frame - self.frame) as f64 * self.step
    }
    /// Events are due at the nearest frame.
    fn due(&self, tick: f64) -> f64 {
        tick + self.step * (0.5 + Self::SLACK)
    }
    /// The first frame at which `tick` is due.
    fn frame_of(&self, tick: f64) -> u64 {
        let frames = ((tick - self.tick) / self.step - 0.5 - Self::SLACK).ceil();
        self.frame.saturating_add(frames.max(0.) as u64)
    }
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
            pan: 64.,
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
    fn start(&mut self, owner: u64, at: f64, curve: Curve) {
        let running = self
            .ramps
            .iter_mut()
            .find(|r| r.curve.cc == curve.cc && r.running(at));
        if let (0, None, Some(r)) = (curve.duration, curve.reset, running) {
            r.jump = Some((curve.to, r.curve.value(at - r.at).round()));
            return;
        }
        self.set(curve.cc, curve.from);
        self.ramps.push(Ramp {
            owner,
            at,
            curve,
            jump: None,
        });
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
                _ => r.value(tick),
            };
            false
        });
    }
    fn controls(&self, tick: f64) -> Controls {
        let mut v = self.values;
        for r in &self.ramps {
            v[slot(r.curve.cc)] = r.value(tick);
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
    clock: Clock,
    next: f64,
    serial: u64,
    active: Vec<Instance>,
    /// Waiting for their start. Their pickups sound already.
    pending: Vec<Instance>,
    /// Ended, with events whose offset lies past the end.
    ended: Vec<Instance>,
    messages: VecDeque<Notification>,
    channels: BTreeMap<u32, Channel>,
    voices: Vec<Voice>,
}
impl Performance {
    pub fn new(rate: u32, voices: usize) -> Self {
        let rate = rate.max(1);
        Self {
            rate,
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
            clock: Clock {
                frame: 0,
                tick: 0.,
                step: step(120., rate),
            },
            next: f64::INFINITY,
            serial: 0,
            active: vec![],
            pending: vec![],
            ended: vec![],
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
            if let Some(patch) = inst.patch {
                c.download = Some(band.clone());
                c.bank = bank.clone();
                c.patch = patch;
            }
            if let Some(transpose) = inst.transpose {
                c.transpose = transpose;
            }
            if let Some(pan) = inst.pan {
                c.pan = pan as f32;
            }
            if let Some(vol) = inst.volume {
                c.set(7, vol as f32);
            }
        }
        self.refresh();
    }
    pub fn unload(&mut self, band: &Download) {
        self.channels
            .retain(|_, c| !c.download.as_ref().is_some_and(|d| d.same(band)));
        self.refresh();
    }
    fn refresh(&mut self) {
        for v in &mut self.voices {
            v.refresh();
        }
    }

    fn boundary(&self, mut flags: u32, resolution: u32) -> f64 {
        if flags & QUEUE != 0 {
            // The last primary to start replaces those before it.
            return self
                .active
                .iter()
                .chain(&self.pending)
                .filter(|i| !i.secondary && !i.cancelled())
                .max_by(|a, b| a.start.total_cmp(&b.start))
                .map_or(self.tick, |i| i.last().max(self.tick));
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
            let (kept, dropped) = std::mem::take(&mut self.pending)
                .into_iter()
                .partition(|i| i.secondary || i.start < start);
            self.pending = kept;
            for i in dropped {
                self.finish(i, Kind::Abort);
            }
        }
        self.pending.push(Instance {
            id,
            score,
            start,
            secondary,
            stop: None,
            cursor: 0,
            almost: false,
        });
        self.dispatch();
        id
    }
    pub fn is_playing(&self, which: Which) -> bool {
        self.active.iter().any(|i| which.matches(i))
    }
    /// Includes queued starts.
    pub(crate) fn contains_instance(&self, id: u64) -> bool {
        self.active.iter().chain(&self.pending).any(|i| i.id == id)
    }
    /// Playing and waiting instances, but none requested after this. DEFAULT
    /// is each instance's own resolution. [H] Also when all are stopped.
    pub fn stop(&mut self, which: Which, flags: u32) {
        let all = self.active.iter().chain(&self.pending);
        let stops: Vec<_> = all
            .map(|i| {
                let at = self.boundary(flags, i.score.resolution);
                which.matches(i).then_some(at)
            })
            .collect();
        let all = self.active.iter_mut().chain(&mut self.pending);
        for (i, at) in all.zip(stops) {
            i.stop = i.stop.into_iter().chain(at).reduce(f64::min);
        }
        self.dispatch();
    }

    fn finish(&mut self, i: Instance, kind: Kind) {
        self.messages.push_back(i.message(kind, self.frame));
        // At its natural end notes and curves keep their length.
        if kind == Kind::Abort {
            self.silence(i.id);
        } else if i.cursor < i.score.events.len() {
            self.ended.push(i);
        }
    }
    fn silence(&mut self, instance: u64) {
        for c in self.channels.values_mut() {
            c.finish(instance, self.tick);
        }
        for v in self.voices.iter_mut().filter(|v| v.owner == instance) {
            v.release();
        }
    }

    fn apply(&mut self, instance: u64, start: f64, at: f64, event: Event) {
        match event {
            Event::Tempo(t) => {
                self.tempo = t;
                self.clock = Clock {
                    frame: self.frame,
                    tick: self.tick,
                    step: step(t, self.rate),
                };
            }
            Event::Meter(m) => {
                self.origin = at;
                self.meter = m;
            }
            Event::Band(b) => self.download(&b),
            Event::Controller(ch, curve) => {
                self.channels
                    .entry(ch)
                    .or_default()
                    .start(instance, at, curve);
            }
            Event::Note(mut n) => {
                let Some(c) = self.channels.get(&n.channel) else {
                    return;
                };
                let Some(bank) = &c.bank else { return };
                let key = n.key as i32 + c.transpose as i32;
                let off = start + n.start as f64 + n.duration as f64;
                // A pickup can be over before its segment starts at once.
                if !(0..128).contains(&key) || self.limit == 0 || off <= self.tick {
                    return;
                }
                n.key = key as u8;
                let Some(voice) = bank.voice(c.patch, n, self.rate, instance, off) else {
                    return;
                };
                self.voices
                    .retain_mut(|old| !voice.replaces(old) || old.cut());
                if self.voices.len() >= self.limit {
                    let oldest = self.voices.iter().position(Voice::fading).unwrap_or(0);
                    self.voices.remove(oldest);
                }
                self.voices.push(voice);
            }
        }
    }

    // Round to the nearest sample, and service a boundary even at the
    // exclusive end of a mix request. An end and its successor share a frame.
    fn dispatch(&mut self) {
        let due = self.clock.due(self.tick);
        let mut j = 0;
        while j < self.active.len() {
            let i = &self.active[j];
            if i.end() <= due {
                let i = self.active.remove(j);
                self.finish(i, Kind::End);
            } else if i.stop.is_some_and(|t| t <= due) {
                let i = self.active.remove(j);
                self.finish(i, Kind::Abort);
            } else {
                j += 1;
            }
        }
        // A stop at the time of the start comes first, without a START.
        let stopped = |i: &Instance| i.stop.is_some_and(|t| t <= due);
        while let Some(p) = self.pending.iter().position(stopped) {
            let i = self.pending.remove(p);
            self.finish(i, Kind::Abort);
        }
        while let Some(p) = self.pending.iter().position(|i| i.start <= due) {
            let i = self.pending.remove(p);
            if !i.secondary {
                if let Some(old) = self.active.iter().position(|i| !i.secondary) {
                    let old = self.active.remove(old);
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
            .map(|i| i.stop.map_or(i.start, |stop| stop.min(i.start)))
            .fold(f64::INFINITY, f64::min);
        self.ended = self.run(|p| &mut p.ended, due);
        self.active = self.run(|p| &mut p.active, due);
        self.pending = self.run(|p| &mut p.pending, due);
        self.ended.retain(|i| i.cursor < i.score.events.len());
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
        self.refresh();
    }
    /// Apply the due events of one list of instances and return the list.
    fn run(&mut self, list: impl Fn(&mut Self) -> &mut Vec<Instance>, due: f64) -> Vec<Instance> {
        let mut instances = std::mem::take(list(self));
        for i in &mut instances {
            while let Some((tick, event)) = i.score.events.get(i.cursor) {
                let at = i.start + *tick as f64;
                if at > due {
                    self.next = self.next.min(at);
                    break;
                }
                i.cursor += 1;
                self.apply(i.id, i.start, at, event.clone());
            }
        }
        instances
    }

    /// Add stereo samples to the caller's bus. No loader, locks or block clock.
    pub fn mix(&mut self, mut frames: &mut [[f32; 2]]) {
        while !frames.is_empty() {
            let mut bus = [[0.; 2]; 256];
            let next = self.clock.frame_of(self.next).max(self.frame + 1);
            let count = (next - self.frame).min(frames.len().min(bus.len()) as u64) as usize;
            let (out, rest) = frames.split_at_mut(count);
            let (clock, frame, channels) = (self.clock, self.frame, &self.channels);
            self.voices.retain_mut(|v| {
                let Some(c) = channels.get(&v.channel) else {
                    return false;
                };
                let off = clock.frame_of(v.off);
                let controls = |frame| c.controls(clock.at(frame));
                v.render(frame, off, controls, &mut bus[..count])
            });
            for (out, sample) in out.iter_mut().zip(&bus) {
                out[0] += sample[0] * self.master;
                out[1] += sample[1] * self.master;
            }
            self.frame += count as u64;
            self.tick = self.clock.at(self.frame);
            if self.frame >= next {
                self.dispatch();
            }
            frames = rest;
        }
    }
}

/// Ticks per frame.
fn step(tempo: f64, rate: u32) -> f64 {
    tempo * PPQ as f64 / (60. * rate as f64)
}
