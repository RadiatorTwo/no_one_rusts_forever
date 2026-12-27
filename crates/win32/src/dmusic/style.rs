//! Style parts are shared by GUID. Keep their signed grid offsets until
//! pattern expansion, including pickups before a pattern boundary.
use super::riff::*;
use super::*;
use std::collections::BTreeMap;
use std::io::Error;

fn name(fields: &[Chunk<'_>]) -> Result<String> {
    fields
        .find(b"UNFO")
        .map(|u| wide(u.path(&[b"UNAM"])?.data))
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(super) fn reference(r: Chunk<'_>) -> Result<Reference> {
    let f = chunks(r.data)?;
    let file = f.find(b"file").map(|c| wide(c.data)).transpose()?;
    let guid = f.find(b"guid").map(|c| bytes(c.data, 0)).transpose()?;
    if file.is_none() && guid.is_none() {
        return Err(Error::other("empty reference"));
    }
    Ok(Reference { file, guid })
}

pub struct Band {
    pub name: String,
    instruments: BTreeMap<u32, Instrument>,
}

#[derive(Clone)]
pub(super) struct Instrument {
    /// Without a patch the channel keeps the instrument it has.
    pub patch: Option<u32>,
    pub pan: Option<u8>,
    pub volume: Option<u8>,
    pub transpose: Option<i16>,
    file: Option<Reference>,
}

#[derive(Clone)]
pub struct Download(Arc<BTreeMap<u32, (Instrument, Option<Arc<Bank>>)>>);
impl Download {
    pub fn segment(&self, id: u64) -> Arc<Score> {
        Arc::new(Score {
            id,
            resolution: 0,
            ticks: 1,
            events: vec![(0, Event::Band(self.clone()))],
        })
    }
    pub(super) fn entries(&self) -> impl Iterator<Item = (&u32, &(Instrument, Option<Arc<Bank>>))> {
        self.0.iter()
    }
    pub(super) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    // A muted channel gets neither patch nor volume.
    fn route(self, mutes: &Mutes, at: i64) -> Self {
        if mutes.is_empty() {
            return self;
        }
        let routed = self
            .entries()
            .filter_map(|(&ch, entry)| Some((route(mutes, at, ch)?, entry.clone())));
        Self(Arc::new(routed.collect()))
    }
}
impl Band {
    fn collections(&self) -> impl Iterator<Item = &Reference> {
        self.instruments.values().filter_map(|i| i.file.as_ref())
    }
    pub fn parse(data: &[u8]) -> Result<Self> {
        Self::read(riff(data, b"DMBD")?)
    }
    pub(super) fn read(root: Chunk<'_>) -> Result<Self> {
        let mut instruments = BTreeMap::new();
        for entry in chunks(root.path(&[b"lbil"])?.data)? {
            if &entry.id != b"lbin" {
                continue;
            }
            let fields = chunks(entry.data)?;
            let b = fields.need(b"bins")?.data;
            let flags = dword(b, 28)?;
            let [pan, volume] = bytes(b, 32)?;
            instruments.insert(
                dword(b, 24)?,
                Instrument {
                    patch: (flags & 1 != 0).then_some(dword(b, 0)?),
                    file: fields.find(b"DMRF").map(reference).transpose()?,
                    pan: (flags & 0x20 != 0).then_some(pan),
                    volume: (flags & 0x40 != 0).then_some(volume),
                    transpose: if flags & 0x80 != 0 {
                        Some(word(b, 34)? as i16)
                    } else {
                        (flags & 1 != 0).then_some(0) // a new patch resets it
                    },
                },
            );
        }
        Ok(Self {
            name: name(&chunks(root.data)?)?,
            instruments,
        })
    }
    pub fn download(&self, loader: &mut impl Loader) -> Result<Download> {
        let mut out = BTreeMap::new();
        for (&ch, i) in &self.instruments {
            let bank = i.file.as_ref().map(|r| loader.collection(r)).transpose()?;
            out.insert(ch, (i.clone(), bank));
        }
        Ok(Download(Arc::new(out)))
    }
}

impl Meter {
    pub(super) fn read(h: &[u8]) -> Result<Self> {
        let [beats, unit] = bytes(h, 0)?;
        let grids = word(h, 2)? as i64;
        if beats == 0 || unit == 0 || grids == 0 {
            return Err(Error::other("invalid time signature"));
        }
        let beat = 4 * PPQ as i64 / unit as i64;
        if grids > beat {
            return Err(Error::other("invalid grid"));
        }
        Ok(Self {
            beat,
            measure: beat * beats as i64,
            grid: beat / grids,
        })
    }
    fn length(self, measures: u16) -> Result<i64> {
        if measures == 0 {
            return Err(Error::other("empty pattern or part"));
        }
        Ok(self.measure * measures as i64)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Chord {
    pub root: u8,
    pub scale_root: u8,
    pub chord: u32,
    pub scale: u32,
}
impl Default for Chord {
    fn default() -> Self {
        Self {
            root: 12,
            scale_root: 0,
            chord: 0x891,
            scale: 0xab5ab5,
        }
    }
}
impl Chord {
    fn pitch(self, value: u16, mode: u8) -> Option<u8> {
        if mode == 0 {
            return u8::try_from(value).ok().filter(|v| *v <= 127);
        }
        let degree = ((value >> 8) & 15) as usize;
        let steps = ((value >> 4) & 15) as i32;
        let steps = if steps > 8 { steps - 16 } else { steps };
        let accidental = ((value as i16) << 12 >> 12) as i32;
        let mut interval = (0..24).filter(|i| self.chord & (1 << i) != 0).nth(degree);
        // Beyond the supplied chord, continue in thirds on the default scale.
        let mut extra = 0;
        if interval.is_none() {
            interval = (0..24).rev().find(|i| self.chord & (1 << i) != 0);
            extra = 2 * (degree as i32 + 1 - (self.chord & 0xffffff).count_ones() as i32);
        }
        let mut at = self.root as i32 + interval?;
        let steps = steps + extra;
        for _ in 0..steps.abs() {
            let delta = (1..=24).map(|d| d * steps.signum()).find(|d| {
                let bit = (at + d - self.scale_root as i32).rem_euclid(24);
                self.scale & (1 << bit) != 0
            })?;
            at += delta;
        }
        let key = 12 * (value >> 12) as i32 + at - 12 + accidental;
        (0..128).contains(&key).then_some(key as u8)
    }
}

/// The channel changes of a mute track. None is a muted channel.
type Mutes = BTreeMap<(u32, i64), Option<u32>>;

fn route(mutes: &Mutes, at: i64, channel: u32) -> Option<u32> {
    mutes
        .range((channel, i64::MIN)..=(channel, at))
        .next_back()
        .map_or(Some(channel), |(_, &to)| to)
}

struct Part {
    length: i64,
    choices: Vec<u32>,
    /// The keys the part's chord notes stay within.
    keys: (u8, u8),
    rows: Vec<Timed>,
}
struct Timed {
    /// Chords, mutes and ends go by the grid. Only the sound is offset.
    grid: i64,
    offset: i64,
    variations: u32,
    row: Row,
}
enum Row {
    Note {
        value: u16,
        mode: u8,
        duration: u32,
        velocity: u8,
        ranges: [u8; 3],
    },
    Curve(Curve),
}
fn curve(r: &[u8], duration: u32, reset: u32) -> Result<Option<Curve>> {
    let cc = match r[24] {
        3 => 128, // 14-bit pitch wheel
        4 if matches!(r[26], 1 | 6 | 7 | 11 | 64) => r[26],
        5 | 6 => return Ok(None),
        _ => return Err(Error::other("unsupported controller")),
    };
    if r[25] > 4 {
        return Err(Error::other("unsupported curve shape"));
    }
    Ok(Some(Curve {
        // Some are negative. Those jump to their end value.
        duration: (duration as i32).max(0) as u32,
        cc,
        shape: r[25],
        from: word(r, 18)? as i16 as f32,
        to: word(r, 20)? as i16 as f32,
        reset: if r[27] & 1 != 0 {
            Some((reset, word(r, 22)? as i16 as f32))
        } else {
            None
        },
    }))
}
impl Part {
    // Notes outside move by octaves. The disc only has notes above. A range
    // without room for every note is left alone, unmeasured.
    fn fit(&self, mut key: u8) -> u8 {
        let (low, high) = self.keys;
        if low <= 116 && high >= low + 11 {
            while key > high {
                key -= 12;
            }
            while key < low {
                key += 12;
            }
        }
        key
    }
    fn read(items: &[Chunk<'_>]) -> Result<Self> {
        let h = items.need(b"prth")?.data;
        let meter = Meter::read(h)?;
        let length = meter.length(word(h, 148)?)?;
        let mut choices = Vec::new();
        for i in 0..32 {
            if dword(h, 4 + i * 4)? & 0x1fff_ffff != 0 {
                choices.push(1 << i);
            }
        }
        let [high, low] = bytes(h, 151)?;
        let mut rows = Vec::new();
        let grids = word(h, 2)? as i64;
        for item in items {
            let (size, offset) = match &item.id {
                b"note" => (22, 12),
                b"crve" => (28, 16),
                _ => continue,
            };
            for r in records(item.data, size)? {
                // The grid length is cut off first: seven grids do not fill a beat.
                let grid = dword(r, 0)? as i32 as i64;
                let grid = grid / grids * meter.beat + grid % grids * meter.grid;
                let shift = word(r, offset)? as i16 as i64;
                let duration = dword(r, 8)?;
                let row = if offset == 12 {
                    let mode = if r[21] == 16 {
                        bytes::<1>(h, 150)?[0]
                    } else {
                        r[21]
                    };
                    if !matches!(mode, 0 | 14) || r[20] != 0 {
                        return Err(Error::other("unsupported note mode or inversion"));
                    }
                    Row::Note {
                        value: word(r, 14)?,
                        mode,
                        duration,
                        velocity: r[16],
                        ranges: bytes(r, 17)?,
                    }
                } else {
                    let Some(c) = curve(r, duration, dword(r, 12)?)? else {
                        continue;
                    };
                    Row::Curve(c)
                };
                rows.push(Timed {
                    grid,
                    offset: shift,
                    variations: dword(r, 4)?,
                    row,
                });
            }
        }
        Ok(Self {
            length,
            choices,
            keys: (low, high),
            rows,
        })
    }
}

struct PartRef {
    channel: u32,
    lock: u8,
    random: bool,
    part: Arc<Part>,
}
pub struct Pattern {
    pub name: String,
    pub motif: bool,
    pub(super) meter: Meter,
    groove: std::ops::RangeInclusive<u8>,
    embellishment: u16,
    pub(super) length: i64,
    parts: Vec<PartRef>,
    settings: Option<[u32; 5]>,
    band: Option<Band>,
}
pub struct Style {
    pub bands: Vec<Band>,
    pub patterns: Vec<Pattern>,
}
impl Style {
    pub(crate) fn collections(&self) -> impl Iterator<Item = &Reference> {
        self.bands
            .iter()
            .chain(self.patterns.iter().filter_map(|p| p.band.as_ref()))
            .flat_map(Band::collections)
    }
    pub fn parse(data: &[u8]) -> Result<Self> {
        let items = chunks(riff(data, b"DMST")?.data)?;
        let mut parts = BTreeMap::new();
        let mut bands = Vec::new();
        let mut patterns = Vec::new();
        for item in &items {
            match &item.id {
                b"DMBD" => bands.push(Band::read(*item)?),
                b"part" => {
                    let fields = chunks(item.data)?;
                    parts.insert(
                        bytes::<16>(fields.need(b"prth")?.data, 132)?,
                        Arc::new(Part::read(&fields)?),
                    );
                }
                _ => {}
            }
        }
        for item in items.iter().filter(|i| &i.id == b"pttn") {
            let fields = chunks(item.data)?;
            let h = fields.need(b"ptnh")?.data;
            let meter = Meter::read(h)?;
            let length = meter.length(word(h, 8)?)?;
            let embellishment = word(h, 6)?;
            let mut refs = Vec::new();
            for r in fields.iter().filter(|i| &i.id == b"pref") {
                let p = r.path(&[b"prfc"])?.data;
                let id = bytes::<16>(p, 0)?;
                let channel = if p.len() >= 28 {
                    dword(p, 24)?
                } else {
                    word(p, 16)? as u32
                };
                let [lock, _, _, mode] = bytes(p, 18)?;
                if mode > 1 {
                    return Err(Error::other("unsupported variation mode"));
                }
                refs.push(PartRef {
                    channel,
                    lock,
                    random: mode == 1,
                    part: parts
                        .get(&id)
                        .ok_or_else(|| Error::other("unknown pattern part"))?
                        .clone(),
                });
            }
            let settings = if let Some(c) = fields.find(b"mtfs") {
                Some([
                    dword(c.data, 0)?,
                    dword(c.data, 4)?,
                    dword(c.data, 8)?,
                    dword(c.data, 12)?,
                    dword(c.data, 16)?,
                ])
            } else {
                None
            };
            patterns.push(Pattern {
                name: name(&fields)?,
                motif: embellishment & 16 != 0,
                meter,
                groove: h[4]..=h[5],
                embellishment,
                length,
                parts: refs,
                settings,
                band: fields.find(b"DMBD").map(Band::read).transpose()?,
            });
        }
        Ok(Self { bands, patterns })
    }
    fn matching(&self, groove: u8) -> Result<Vec<&Pattern>> {
        let found = self
            .patterns
            .iter()
            .filter(|p| p.embellishment == 0 && p.groove.contains(&groove))
            .collect::<Vec<_>>();
        if found.is_empty() {
            return Err(Error::other(format!("no pattern for groove {groove}")));
        }
        Ok(found)
    }
    pub fn motif(&self, name: &str) -> Option<&Pattern> {
        self.patterns
            .iter()
            .find(|p| p.motif && p.name.eq_ignore_ascii_case(name))
    }
}

impl Pattern {
    pub fn prepare(
        &self,
        id: u64,
        loader: &mut impl Loader,
        rng: &mut Choices,
    ) -> Result<Arc<Score>> {
        let [repeats, start, lo, hi, resolution] = self.settings.unwrap_or_default();
        if start != 0 || lo != 0 || hi != 0 && hi as i64 != self.length || repeats > 1024 {
            return Err(Error::other("unsupported motif loop"));
        }
        let ticks = self.length * (repeats as i64 + 1);
        let mut events = vec![(0, Event::Meter(self.meter))];
        if let Some(b) = &self.band {
            events.push((0, Event::Band(b.download(loader)?)));
        }
        let mut budget = Budget::new();
        let (chords, mutes) = (vec![], Mutes::new());
        for cycle in 0..=repeats {
            let pass = Pass {
                start: cycle as i64 * self.length,
                end: ticks,
                cycle,
                chords: &chords,
                mutes: &mutes,
            };
            self.expand(pass, rng, &mut budget, &mut events)?;
        }
        events.sort_by_key(|e| e.0);
        Ok(Arc::new(Score {
            id,
            resolution,
            ticks,
            events,
        }))
    }

    fn expand(
        &self,
        pass: Pass<'_>,
        rng: &mut Choices,
        budget: &mut Budget,
        events: &mut Vec<(i64, Event)>,
    ) -> Result<()> {
        budget.spend(self.parts.len() + 1)?;
        let Pass { start, end, .. } = pass;
        let mut locks = BTreeMap::new();
        for r in &self.parts {
            let part = &r.part;
            if part.choices.is_empty() {
                continue;
            }
            let mut select = || match rng.fixed {
                Some(index) => index as u32,
                None if r.random => rng.next(),
                None => pass.cycle,
            };
            let index = if r.lock == 0 {
                select()
            } else {
                *locks.entry(r.lock).or_insert_with(select)
            };
            let mask = part.choices[index as usize % part.choices.len()];
            for origin in (start..end.min(start + self.length)).step_by(part.length as usize) {
                budget.spend(part.rows.len() + 1)?;
                for t in part.rows.iter().filter(|t| t.variations & mask != 0) {
                    let grid = origin + t.grid;
                    if grid >= end {
                        continue;
                    }
                    let Some(channel) = route(pass.mutes, grid, r.channel) else {
                        continue;
                    };
                    let mut at = grid + t.offset;
                    let event = match t.row {
                        Row::Curve(c) => Event::Controller(channel, c),
                        Row::Note {
                            value,
                            mode,
                            duration,
                            velocity,
                            ranges,
                        } => {
                            at += rng.jitter(ranges[0]);
                            let duration = (duration as i64 + rng.jitter(ranges[1]))
                                .clamp(1, i32::MAX as i64)
                                as u32;
                            let velocity =
                                (velocity as i64 + rng.jitter(ranges[2])).clamp(1, 127) as u8;
                            let n = pass.chords.partition_point(|c| c.0 <= grid);
                            let chord = match n {
                                0 => Chord::default(),
                                _ => pass.chords[n - 1].1,
                            };
                            let Some(key) = chord.pitch(value, mode) else {
                                continue;
                            };
                            let key = if mode == 0 { key } else { part.fit(key) };
                            Event::Note(Note {
                                start: at,
                                duration,
                                channel,
                                key,
                                velocity,
                            })
                        }
                    };
                    events.push((at, event));
                }
            }
        }
        Ok(())
    }
}

/// One run through a pattern, and what the segment's other tracks add to it.
#[derive(Clone, Copy)]
struct Pass<'a> {
    start: i64,
    end: i64,
    cycle: u32,
    chords: &'a [(i64, Chord)],
    mutes: &'a Mutes,
}

// Bound work even for corrupt repeat counts and very short, empty parts.
struct Budget(usize);
impl Budget {
    fn new() -> Self {
        Self(4_000_000)
    }
    fn spend(&mut self, n: usize) -> Result<()> {
        self.0 = self
            .0
            .checked_sub(n)
            .ok_or_else(|| Error::other("excessive score expansion"))?;
        Ok(())
    }
}

pub struct Segment {
    ticks: i64,
    repeats: u32,
    resolution: u32,
    events: Vec<(i64, Event)>, // tempo and meter
    // Tracks with their groups, a bit mask. Simultaneous styles can have
    // grooves of their own at the same tick and still share a chord track.
    sequences: Vec<(u32, Vec<Sequenced>)>,
    bands: Vec<(u32, Vec<(i64, Band)>)>,
    styles: Vec<(u32, Vec<(i64, Reference)>)>,
    grooves: Vec<(u32, Vec<(i64, u8)>)>,
    chords: Vec<(u32, Vec<(i64, Chord)>)>,
    mutes: Vec<(u32, Mutes)>,
}
struct Sequenced {
    grid: i64,
    offset: i64,
    channel: u32,
    event: Event,
}

/// The first track that shares a group with the one that asks.
fn shared<T>(tracks: &[(u32, T)], groups: u32) -> Option<&T> {
    tracks.iter().find(|t| t.0 & groups != 0).map(|t| &t.1)
}

impl Segment {
    pub(crate) fn collections(&self) -> impl Iterator<Item = &Reference> {
        self.bands
            .iter()
            .flat_map(|(_, bands)| bands)
            .flat_map(|(_, b)| b.collections())
    }
    pub(crate) fn resolve_styles(&mut self, mut available: impl FnMut(&Reference) -> bool) {
        for (_, styles) in &mut self.styles {
            styles.retain(|(_, r)| available(r));
        }
    }
    pub fn parse(data: &[u8]) -> Result<Self> {
        let root = riff(data, b"DMSG")?;
        let h = root.path(&[b"segh"])?.data;
        let ticks = dword(h, 4)? as i32 as i64;
        let repeats = dword(h, 0)?;
        let hi = dword(h, 16)?;
        if ticks <= 0
            || dword(h, 8)? != 0
            || repeats > 1024
            || repeats != 0 && (dword(h, 12)? != 0 || hi != 0 && hi as i64 != ticks)
        {
            return Err(Error::other("invalid length or unsupported loop"));
        }
        let mut s = Self {
            ticks,
            repeats,
            resolution: dword(h, 20)?,
            events: vec![],
            sequences: vec![],
            bands: vec![],
            styles: vec![],
            grooves: vec![],
            chords: vec![],
            mutes: vec![],
        };
        let time = |d: &[u8]| -> Result<i64> { Ok((dword(d, 0)? as i32).max(0) as i64) };
        for tr in chunks(root.path(&[b"trkl"])?.data)? {
            if &tr.id != b"DMTK" {
                continue;
            }
            let items = chunks(tr.data)?;
            let group = items
                .find(b"trkh")
                .map(|c| dword(c.data, 20))
                .transpose()?
                .unwrap_or(1);
            for item in items {
                match &item.id {
                    b"trkh" | b"guid" | b"vers" => {}
                    b"cmnd" | b"tetr" | b"mute" | b"tims" => {
                        let min = match &item.id {
                            b"cmnd" => 10,
                            b"tims" => 8,
                            _ => 12,
                        };
                        let (mut grooves, mut mutes) = (vec![], Mutes::new());
                        for d in records(item.data, min)? {
                            let at = time(d)?;
                            if at >= ticks {
                                continue;
                            }
                            let e = match &item.id {
                                b"cmnd" => {
                                    grooves.push((at, d[8]));
                                    continue;
                                }
                                b"mute" => {
                                    let to = dword(d, 8)?;
                                    let to = (to != u32::MAX).then_some(to);
                                    mutes.insert((dword(d, 4)?, at), to);
                                    continue;
                                }
                                b"tims" => Event::Meter(Meter::read(&d[4..])?),
                                _ => {
                                    let bpm = f64::from_le_bytes(bytes(
                                        d,
                                        if d.len() >= 16 { 8 } else { 4 },
                                    )?);
                                    if !(1.0..=1000.).contains(&bpm) {
                                        return Err(Error::other("invalid tempo"));
                                    }
                                    Event::Tempo(bpm)
                                }
                            };
                            s.events.push((at, e));
                        }
                        match &item.id {
                            b"cmnd" => s.grooves.push((group, grooves)),
                            b"mute" => s.mutes.push((group, mutes)),
                            _ => {}
                        }
                    }
                    b"seqt" => {
                        let mut events = vec![];
                        for list in chunks(item.data)? {
                            let notes = &list.id == b"evtl";
                            if !notes && &list.id != b"curl" {
                                return Err(Error::other("unknown sequence list"));
                            }
                            for r in records(list.data, if notes { 17 } else { 28 })? {
                                let grid = dword(r, 0)? as i32 as i64;
                                if grid >= ticks {
                                    continue;
                                }
                                let offset = word(r, if notes { 12 } else { 16 })? as i16 as i64;
                                let channel = dword(r, if notes { 8 } else { 12 })?;
                                let duration = dword(r, 4)?;
                                let e = if notes {
                                    if r[14] & 0xf0 != 0x90 {
                                        return Err(Error::other(format!(
                                            "unsupported MIDI status {}",
                                            r[14]
                                        )));
                                    }
                                    Event::Note(Note {
                                        start: grid + offset,
                                        duration,
                                        channel,
                                        key: r[15],
                                        velocity: r[16],
                                    })
                                } else {
                                    let Some(c) = curve(r, duration, dword(r, 8)?)? else {
                                        continue;
                                    };
                                    Event::Controller(channel, c)
                                };
                                events.push(Sequenced {
                                    grid,
                                    offset,
                                    channel,
                                    event: e,
                                });
                            }
                        }
                        s.sequences.push((group, events));
                    }
                    b"sttr" => {
                        let mut styles = vec![];
                        for r in chunks(item.data)?.iter().filter(|r| &r.id == b"strf") {
                            let at = time(r.path(&[b"stmp"])?.data)?;
                            if at < ticks {
                                styles.push((at, reference(r.path(&[b"DMRF"])?)?));
                            }
                        }
                        s.styles.push((group, styles));
                    }
                    b"DMBT" => {
                        let mut bands = vec![];
                        for r in chunks(item.path(&[b"lbdl"])?.data)?
                            .iter()
                            .filter(|r| &r.id == b"lbnd")
                        {
                            // One lies a tick before the start and is sent there.
                            let at = dword(r.path(&[b"bdih"])?.data, 0)? as i32 as i64;
                            if at < ticks {
                                bands.push((at, Band::read(r.path(&[b"DMBD"])?)?));
                            }
                        }
                        s.bands.push((group, bands));
                    }
                    b"cord" => {
                        let mut chords = vec![];
                        for c in chunks(item.data)?.iter().filter(|c| &c.id == b"crdb") {
                            let d = c.data;
                            let size = dword(d, 0)? as usize;
                            let at = time(d.get(36..).ok_or_else(|| Error::other("short chord"))?)?;
                            if at >= ticks {
                                continue;
                            }
                            let sub = d
                                .get(4..)
                                .and_then(|d| d.get(size..))
                                .ok_or_else(|| Error::other("short chord list"))?;
                            if size < 37 || dword(sub, 0)? == 0 || dword(sub, 4)? < 18 {
                                return Err(Error::other("invalid subchord"));
                            }
                            let [root, scale_root] = bytes(sub, 24)?;
                            chords.push((
                                at,
                                Chord {
                                    root,
                                    scale_root,
                                    chord: dword(sub, 8)?,
                                    scale: dword(sub, 12)?,
                                },
                            ));
                        }
                        chords.sort_by_key(|e| e.0);
                        s.chords.push((group, chords));
                    }
                    id => {
                        return Err(Error::other(format!(
                            "unsupported track {}",
                            String::from_utf8_lossy(id)
                        )));
                    }
                }
            }
        }
        Ok(s)
    }

    pub fn prepare(
        &self,
        id: u64,
        loader: &mut impl Loader,
        rng: &mut Choices,
    ) -> Result<Arc<Score>> {
        let unmuted = Mutes::new();
        let mutes = |groups| shared(&self.mutes, groups).unwrap_or(&unmuted);
        // Bands go first, for the notes at the same tick.
        let mut base = Vec::new();
        for (groups, bands) in &self.bands {
            for (at, b) in bands {
                // Before the start the mutes at the start hold already.
                let band = b.download(loader)?.route(mutes(*groups), (*at).max(0));
                base.push((*at, Event::Band(band)));
            }
        }
        base.extend(self.events.iter().cloned());
        for (groups, events) in &self.sequences {
            for s in events {
                let Some(channel) = route(mutes(*groups), s.grid, s.channel) else {
                    continue;
                };
                let event = match s.event.clone() {
                    Event::Note(n) => Event::Note(Note { channel, ..n }),
                    Event::Controller(_, c) => Event::Controller(channel, c),
                    other => other,
                };
                base.push((s.grid + s.offset, event));
            }
        }
        let mut players = Vec::new();
        for (groups, styles) in &self.styles {
            let mut changes = BTreeMap::new();
            for (at, r) in styles {
                changes.entry(*at).or_insert((None, None)).0 = Some(loader.style(r)?);
            }
            for &(at, g) in shared(&self.grooves, *groups).into_iter().flatten() {
                changes.entry(at).or_insert((None, None)).1 = Some(g);
            }
            let chords = shared(&self.chords, *groups).map_or(&[][..], Vec::as_slice);
            players.push((changes, chords, mutes(*groups), 0));
        }
        let mut events = Vec::new();
        let mut budget = Budget::new();
        for pass in 0..=self.repeats {
            budget.spend(base.len() + players.len())?;
            let origin = self.ticks * pass as i64;
            let mut local = base.clone();
            for (changes, chords, mutes, cycle) in &mut players {
                budget.spend(changes.len())?;
                let mut changes = changes.iter().peekable();
                let (mut style, mut groove) = (None, 1);
                while let Some((&at, (new, g))) = changes.next() {
                    if new.is_some() {
                        style = new.clone();
                    }
                    if let Some(g) = g {
                        groove = *g;
                    }
                    let Some(st) = &style else { continue };
                    let patterns = st.matching(groove)?;
                    let end = changes.peek().map_or(self.ticks, |&(&t, _)| t);
                    let mut start = at;
                    while start < end {
                        let pattern = patterns[rng.pick(patterns.len())];
                        if start == at
                            && new.is_some()
                            && !base
                                .iter()
                                .any(|(t, e)| *t == at && matches!(e, Event::Meter(_)))
                        {
                            local.push((at, Event::Meter(pattern.meter)));
                        }
                        let pass = Pass {
                            start,
                            end,
                            cycle: *cycle,
                            chords,
                            mutes,
                        };
                        pattern.expand(pass, rng, &mut budget, &mut local)?;
                        *cycle += 1;
                        start += pattern.length;
                    }
                }
            }
            for (at, mut event) in local {
                if let Event::Note(n) = &mut event {
                    n.start += origin;
                }
                events.push((origin + at, event));
            }
        }
        events.sort_by_key(|e| e.0);
        Ok(Arc::new(Score {
            id,
            resolution: self.resolution,
            ticks: self.ticks * (self.repeats as i64 + 1),
            events,
        }))
    }
}

#[test]
fn signed_steps_and_chord_root() {
    let c = Chord::default();
    assert_eq!(c.pitch(0x50f0, 14), Some(59));
    assert_eq!(c.pitch(0x5090, 14), Some(48));
    assert_eq!(c.pitch(0x511f, 14), Some(64));
    let minor = Chord {
        root: 14,
        chord: 0x89,
        ..c
    };
    assert_eq!(minor.pitch(0x5100, 14), Some(65));
}
