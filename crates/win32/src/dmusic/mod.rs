//! DirectMusic in music time (768 ticks per quarter). Parse and prepare on
//! the loader thread. Only immutable, resolved scores cross into playback.
mod dls;
mod performance;
mod riff;
mod style;
#[cfg(test)]
pub(crate) mod tests;

pub use dls::Bank;
pub use performance::*;
use std::io::Result;
use std::sync::Arc;
pub use style::{Band, Download, Pattern, Segment, Style};

pub const RATE: u32 = 44100;
const PPQ: u32 = 768;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Reference {
    pub file: Option<String>,
    pub guid: Option<[u8; 16]>,
}

/// Metadata used by the loader's object cache. Collections use the DLS
/// equivalents of DirectMusic's GUID and Unicode name chunks.
pub(crate) fn descriptor(data: &[u8]) -> Result<(Option<[u8; 16]>, String)> {
    use riff::*;
    let fields = chunks(riff(data, &bytes(data, 8)?)?.data)?;
    let guid = fields
        .find(b"guid")
        .or_else(|| fields.find(b"dlid"))
        .map(|c| bytes(c.data, 0))
        .transpose()?;
    let mut name = String::new();
    if let Some(info) = fields.find(b"UNFO") {
        if let Some(n) = chunks(info.data)?.find(b"UNAM") {
            name = wide(n.data)?;
        }
    } else if let Some(info) = fields.find(b"INFO") {
        if let Some(n) = chunks(info.data)?.find(b"INAM") {
            name = n
                .data
                .iter()
                .take_while(|&&b| b != 0)
                .map(|&b| b as char)
                .collect();
        }
    }
    Ok((guid, name))
}

/// The caller controls search paths, object identity and caching.
pub trait Loader {
    fn style(&mut self, reference: &Reference) -> Result<Arc<Style>>;
    fn collection(&mut self, reference: &Reference) -> Result<Arc<Bank>>;
}

/// Keep one stream across preparations. Prepare again for a fresh take.
pub struct Choices {
    state: u32,
    pub fixed: Option<u8>,
}
impl Choices {
    pub fn new(seed: u32) -> Self {
        Self {
            state: seed.max(1),
            fixed: None,
        }
    }
    fn next(&mut self) -> u32 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.state = x;
        x
    }
    fn pick(&mut self, count: usize) -> usize {
        match self.fixed {
            Some(index) => index as usize % count,
            None if count > 1 => self.next() as usize % count,
            None => 0,
        }
    }
    /// `width` values around zero: 11 gives -5 to 5, 10 gives -5 to 4.
    fn jitter(&mut self, range: u8) -> i64 {
        match random_width(range) {
            0 => 0,
            width => (self.next() % width) as i64 - width as i64 / 2,
        }
    }
}

/// Range bytes up to 190 are the width itself, larger ones grow in steps of
/// 5, 10 and 50. Above 190 only byte 242 (1000) was measured against
/// Windows. It is the only one on the disc, and only for durations.
fn random_width(range: u8) -> u32 {
    let n = range as u32;
    match n {
        0..=190 => n,
        191..=212 => 190 + 5 * (n - 190),
        213..=232 => 300 + 10 * (n - 212),
        _ => 500 + 50 * (n - 232),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Note {
    pub start: i64,
    pub duration: u32,
    pub channel: u32,
    pub key: u8,
    pub velocity: u8,
}

#[derive(Clone, Copy)]
struct Meter {
    beat: i64,
    measure: i64,
    grid: i64,
}

#[derive(Clone, Copy)]
struct Curve {
    duration: u32,
    cc: u8,
    shape: u8,
    from: f32,
    to: f32,
    reset: Option<(u32, f32)>,
}
impl Curve {
    fn value(self, elapsed: f64) -> f32 {
        if self.duration == 0 || self.shape == 1 {
            return self.to;
        }
        let x = (elapsed / self.duration as f64).clamp(0., 1.) as f32;
        let t = match self.shape {
            2 => 1. - (10. - 9. * x).log10(),
            3 => (1. + 9. * x).log10(),
            4 => 0.5 - 0.5 * (std::f32::consts::PI * x).cos(),
            _ => x,
        };
        self.from + (self.to - self.from) * t
    }
}

#[derive(Clone)]
enum Event {
    Tempo(f64),
    Meter(Meter),
    Band(Download),
    Controller(u32, Curve),
    Note(Note),
}

/// Events are sorted by time. Pickups lie before zero, and an offset can
/// put an event past the end.
pub struct Score {
    id: u64,
    resolution: u32,
    ticks: i64,
    events: Vec<(i64, Event)>,
}
impl Score {
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn ticks(&self) -> i64 {
        self.ticks
    }
    pub fn notes(&self) -> impl Iterator<Item = &Note> {
        self.events.iter().filter_map(|(_, e)| {
            if let Event::Note(n) = e {
                Some(n)
            } else {
                None
            }
        })
    }
}
