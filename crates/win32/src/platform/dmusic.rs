//! LithTech's DirectMusic interfaces. Guest objects and the performance have
//! separate locks. Guest calls may enter Load recursively, so hold neither
//! lock across a stream or loader call. Only the guest side takes both locks,
//! in object -> player order.
use super::dshow::{guid, read_guid, wide_str};
use super::{Cpu, Import, alloc, arg, com_new, dsound, free, guest_call, kernel32, lock, log, mem};
use crate::dmusic::{
    self as dm, Bank, Choices, Download, Loader, Performance, Reference, Segment, Style, Which,
};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Error, Result};
use std::sync::{Arc, Mutex, Once};

const FAIL: u32 = 0x80004005;
const NO_INTERFACE: u32 = 0x80004002;
const NOT_IMPL: u32 = 0x80004001;
const INVALID: u32 = 0x80070057;
type Guid = [u8; 16];
const fn music(n: u32) -> Guid {
    guid(
        0xd2ac2800 + n,
        0xb39b,
        0x11d1,
        [0x87, 4, 0, 0x60, 8, 0x93, 0xb1, 0xbd],
    )
}
const CLS_PERF: Guid = music(0x81);
const CLS_SEG: Guid = music(0x82);
const CLS_STYLE: Guid = music(0x8a);
const CLS_BANK: Guid = guid(
    0x480ff4b0,
    0x28b2,
    0x11d1,
    [0xbe, 0xf7, 0, 0xc0, 0x4f, 0xbf, 0x8f, 0xef],
);
const UNKNOWN: Guid = guid(0, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);
const PERSIST: Guid = guid(0x109, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);
const GET_LOADER: Guid = guid(
    0x68a04844,
    0xd13d,
    0x11d1,
    [0xaf, 0xa6, 0, 0xaa, 0, 0x24, 0xd8, 0xb6],
);
const IID_PERF: Guid = guid(
    0x6fc2cae0,
    0xbc78,
    0x11d2,
    [0xaf, 0xa6, 0, 0xaa, 0, 0x24, 0xd8, 0xb6],
);
const IID_MUSIC: Guid = guid(
    0x6536115a,
    0x7b2d,
    0x11d2,
    [0xba, 0x18, 0, 0, 0xf8, 0x75, 0xac, 0x12],
);
const IID_PORT: Guid = guid(
    0x08f2d8c9,
    0x37c2,
    0x11d2,
    [0xb9, 0xf9, 0, 0, 0xf8, 0x75, 0xac, 0x12],
);
const IID_SEG: Guid = guid(
    0xf96029a2,
    0x4282,
    0x11d2,
    [0x87, 0x17, 0, 0x60, 8, 0x93, 0xb1, 0xbd],
);
const IID_STATE: Guid = guid(
    0xa3afdcc7,
    0xd3ee,
    0x11d1,
    [0xbc, 0x8d, 0, 0xa0, 0xc9, 0x22, 0xe6, 0xeb],
);
const IID_STYLE: Guid = music(0xbd);
const IID_BANK: Guid = music(0x7c);
const IID_BAND: Guid = music(0xc0);
const IID_OBJECT: Guid = music(0xb5);
const NOTIFICATION: Guid = music(0x99);
const MASTER: Guid = music(0xb1);
const DOWNLOAD: Guid = music(0xa7);

fn put_guid(p: u32, id: Guid) {
    mem().slice(p, 16).copy_from_slice(&id);
}
fn put_wide(p: u32, s: &str, capacity: usize) {
    for (i, w) in s.encode_utf16().take(capacity - 1).chain([0]).enumerate() {
        mem().wr16(p + 2 * i as u32, w);
    }
}

#[derive(Default)]
struct Resources {
    styles: BTreeMap<Reference, Arc<Style>>,
    banks: BTreeMap<Reference, Arc<Bank>>,
}
impl Loader for &Resources {
    fn style(&mut self, r: &Reference) -> Result<Arc<Style>> {
        self.styles
            .get(r)
            .cloned()
            .ok_or_else(|| Error::other("missing style"))
    }
    fn collection(&mut self, r: &Reference) -> Result<Arc<Bank>> {
        self.banks
            .get(r)
            .cloned()
            .ok_or_else(|| Error::other("missing collection"))
    }
}
enum Asset {
    Segment(Segment),
    Style(Arc<Style>),
    Bank(Arc<Bank>),
}
struct File {
    guid: Option<Guid>,
    name: String,
    asset: Asset,
    resources: Resources,
}
enum Data {
    Performance {
        music: u32,
        port: u32,
    },
    Music,
    Port {
        voices: usize,
        groups: u32,
        active: bool,
    },
    File {
        class: Guid,
        file: Option<Arc<File>>,
        bands: Vec<u32>,
    },
    Band(Download),
    BandSegment(Download),
    Motif(Arc<File>, String),
    State(u32),
}

struct Object {
    refs: u32,
    iid: Guid,
    object: u32,
    persist: u32,
    data: Data,
}
type Objects = BTreeMap<u32, Object>;
static OBJECTS: Mutex<Objects> = Mutex::new(BTreeMap::new());

// All faces share the controlling IUnknown and one reference count.
fn face(methods: &'static [Import], owner: u32) -> u32 {
    let p = com_new(methods, 4);
    mem().wr32(p + 4, if owner == 0 { p } else { owner });
    p
}
fn owner(p: u32) -> u32 {
    mem().rd32(p + 4)
}
fn new(objects: &mut Objects, data: Data) -> u32 {
    let (iid, methods) = match &data {
        Data::Performance { .. } => (IID_PERF, PERF),
        Data::Music => (IID_MUSIC, MUSIC),
        Data::Port { .. } => (IID_PORT, PORT),
        Data::File {
            class: CLS_STYLE, ..
        } => (IID_STYLE, STYLE),
        Data::File {
            class: CLS_BANK, ..
        } => (IID_BANK, BANK),
        Data::Band(_) => (IID_BAND, BAND),
        Data::State(_) => (IID_STATE, STATE),
        _ => (IID_SEG, SEGMENT),
    };
    let p = face(methods, 0);
    let (object, persist) = if matches!(data, Data::File { .. }) {
        (face(OBJECT, p), face(STREAM, p))
    } else {
        (0, 0)
    };
    objects.insert(
        p,
        Object {
            refs: 1,
            iid,
            object,
            persist,
            data,
        },
    );
    p
}
fn interface(objects: &Objects, p: u32, id: Guid) -> u32 {
    let o = &objects[&p];
    match id {
        UNKNOWN => p,
        IID_OBJECT => o.object,
        PERSIST => o.persist,
        _ if id == o.iid => p,
        _ => 0,
    }
}
pub(super) fn create(class: Guid, iid: u32, out: u32) -> Option<u32> {
    let data = match class {
        CLS_PERF => Data::Performance { music: 0, port: 0 },
        CLS_SEG | CLS_STYLE | CLS_BANK => Data::File {
            class,
            file: None,
            bands: vec![],
        },
        _ => return None,
    };
    let mut objects = lock(&OBJECTS);
    let p = new(&mut objects, data);
    let q = interface(&objects, p, read_guid(iid));
    mem().wr32(out, q);
    if q == 0 {
        release(&mut objects, p);
        return Some(NO_INTERFACE);
    }
    Some(0)
}
fn query(c: &mut Cpu) -> u32 {
    let mut objects = lock(&OBJECTS);
    let p = owner(arg(c, 0));
    let q = interface(&objects, p, read_guid(arg(c, 1)));
    mem().wr32(arg(c, 2), q);
    if q == 0 {
        return NO_INTERFACE;
    }
    retain(&mut objects, p);
    0
}
fn retain(objects: &mut Objects, p: u32) -> u32 {
    let o = objects.get_mut(&p).unwrap();
    o.refs += 1;
    o.refs
}
fn release(objects: &mut Objects, p: u32) -> u32 {
    let Some(o) = objects.get_mut(&p) else {
        return 0;
    };
    o.refs -= 1;
    if o.refs != 0 {
        return o.refs;
    }
    let o = objects.remove(&p).unwrap();
    match o.data {
        Data::Performance { music, port } => shutdown(objects, p, music, port),
        Data::File { bands, .. } => {
            for b in bands {
                release(objects, b);
            }
            free(o.object);
            free(o.persist);
        }
        Data::State(segment) => {
            release(objects, segment);
        }
        _ => {}
    }
    free(p);
    0
}
fn add_ref(c: &mut Cpu) -> u32 {
    retain(&mut lock(&OBJECTS), owner(arg(c, 0)))
}
fn release_face(c: &mut Cpu) -> u32 {
    release(&mut lock(&OBJECTS), owner(arg(c, 0)))
}

// Scratch space belongs to one call, including when the engine re-enters
// IPersistStream::Load from its own GetObject.
struct Scratch(u32);
impl Drop for Scratch {
    fn drop(&mut self) {
        free(self.0);
    }
}
impl Scratch {
    fn new(n: u32) -> Result<Self> {
        match alloc(n) {
            0 => Err(Error::other("guest allocation failed")),
            p => Ok(Self(p)),
        }
    }
}
const DESC: u32 = 0x350;
fn describe(p: u32, class: Guid, id: Option<Guid>, name: &str, file: Option<&str>) {
    let valid = 2
        | u32::from(id.is_some())
        | if name.is_empty() { 0 } else { 4 }
        | if file.is_some() { 0x10 } else { 0 };
    mem().wr32(p, DESC);
    mem().wr32(p + 4, valid);
    if let Some(id) = id {
        put_guid(p + 8, id);
    }
    put_guid(p + 0x18, class);
    put_wide(p + 0x38, name, 64);
    if let Some(path) = file {
        put_wide(p + 0x138, path, 260);
    }
}
fn descriptor(c: &mut Cpu) -> u32 {
    let p = arg(c, 1);
    if mem().rd32(p) < DESC {
        return INVALID;
    }
    let objects = lock(&OBJECTS);
    let Data::File {
        class,
        file: Some(file),
        ..
    } = &objects[&owner(arg(c, 0))].data
    else {
        return FAIL;
    };
    describe(p, *class, file.guid, &file.name, None);
    0
}

// IStream::Read at the current position. Read exactly one bounded RIFF form,
// including when the stream is a view into a larger resource.
type Call = fn(&mut Cpu, u32, &[u32]) -> u32;
fn method(c: &mut Cpu, offset: u32, args: &[u32]) -> u32 {
    guest_call(c, mem().rd32(mem().rd32(args[0]) + offset), args)
}
fn read_form(c: &mut Cpu, stream: u32, call: Call) -> Result<Vec<u8>> {
    let tmp = Scratch::new(65540)?;
    let p = tmp.0;
    let mut data = Vec::new();
    let mut size = 8;
    loop {
        let n = (size - data.len()).min(65536) as u32;
        mem().wr32(p, 0);
        let hr = call(c, 12, &[stream, p + 4, n, p]);
        let got = mem().rd32(p);
        if (hr as i32) < 0 || got == 0 || got > n {
            return Err(Error::other("short IStream read"));
        }
        data.extend_from_slice(mem().slice(p + 4, got as usize));
        if data.len() == 8 {
            let len = u32::from_le_bytes(data[4..8].try_into().unwrap());
            if !data.starts_with(b"RIFF") || !(4..=64 * 1024 * 1024).contains(&len) {
                return Err(Error::other("invalid music RIFF header"));
            }
            size = 8 + len as usize;
        }
        if data.len() == size {
            return Ok(data);
        }
    }
}
fn loader(c: &mut Cpu, stream: u32, call: Call) -> u32 {
    let Ok(tmp) = Scratch::new(20) else { return 0 };
    let p = tmp.0;
    put_guid(p, GET_LOADER);
    if call(c, 0, &[stream, p, p + 16]) != 0 {
        return 0;
    }
    let get = mem().rd32(p + 16);
    if get == 0 {
        return 0;
    }
    mem().wr32(p + 16, 0);
    let hr = call(c, 12, &[get, p + 16]);
    call(c, 8, &[get]);
    if hr == 0 { mem().rd32(p + 16) } else { 0 }
}
fn resolve(
    c: &mut Cpu,
    loader: u32,
    call: Call,
    r: &Reference,
    class: Guid,
    iid: Guid,
) -> Option<Arc<File>> {
    if loader == 0 {
        return None;
    }
    let tmp = Scratch::new(DESC + 20).ok()?;
    let p = tmp.0;
    describe(p, class, r.guid, "", r.file.as_deref());
    put_guid(p + DESC, iid);
    if call(c, 12, &[loader, p, p + DESC, p + DESC + 16]) != 0 {
        return None;
    }
    let q = mem().rd32(p + DESC + 16);
    if q == 0 {
        return None;
    }
    let mut objects = lock(&OBJECTS);
    let p = owner(q);
    let file = match &objects.get(&p)?.data {
        Data::File { file, .. } => file.clone(),
        _ => None,
    };
    release(&mut objects, p);
    file
}
fn parse(c: &mut Cpu, class: Guid, stream: u32, call: Call) -> Result<File> {
    let data = read_form(c, stream, call)?;
    let (guid, name) = dm::descriptor(&data)?;
    let mut resources = Resources::default();
    let mut asset = match class {
        CLS_BANK => Asset::Bank(Arc::new(Bank::parse(&data)?)),
        CLS_STYLE => Asset::Style(Arc::new(Style::parse(&data)?)),
        _ => Asset::Segment(Segment::parse(&data)?),
    };
    let mut loader_ptr = None;
    let mut lookup = |r: &Reference, class, iid| {
        let ptr = *loader_ptr.get_or_insert_with(|| loader(c, stream, call));
        resolve(c, ptr, call, r, class, iid)
    };
    let mut collection = |r: &Reference| {
        resources.banks.entry(r.clone()).or_insert_with(|| {
            if let Some(f) = lookup(r, CLS_BANK, IID_BANK) {
                if let Asset::Bank(b) = &f.asset {
                    return b.clone();
                }
            }
            // The General MIDI collection is optional.
            Arc::new(Bank::default())
        });
    };
    match &mut asset {
        Asset::Style(s) => s.collections().for_each(collection),
        Asset::Segment(s) => {
            s.collections().for_each(&mut collection);
            s.resolve_styles(|r| {
                if resources.styles.contains_key(r) {
                    return true;
                }
                if let Some(f) = lookup(r, CLS_STYLE, IID_STYLE) {
                    if let Asset::Style(style) = &f.asset {
                        resources.styles.insert(r.clone(), style.clone());
                        return true;
                    }
                }
                false
            });
        }
        Asset::Bank(_) => {}
    }
    if let Some(ptr) = loader_ptr.filter(|&p| p != 0) {
        call(c, 8, &[ptr]);
    }
    Ok(File {
        guid,
        name,
        asset,
        resources,
    })
}
fn load_stream(c: &mut Cpu, call: Call) -> u32 {
    let p = owner(arg(c, 0));
    let Data::File { class, .. } = lock(&OBJECTS)[&p].data else {
        return FAIL;
    };
    let file = match parse(c, class, arg(c, 1), call) {
        Ok(f) => Arc::new(f),
        Err(e) => {
            log!("warn: DirectMusic load: {e}");
            return FAIL;
        }
    };
    let mut objects = lock(&OBJECTS);
    let Data::File { file: slot, .. } = &mut objects.get_mut(&p).unwrap().data else {
        return FAIL;
    };
    *slot = Some(file);
    0
}
fn load(c: &mut Cpu) -> u32 {
    load_stream(c, method)
}

fn style_item(c: &mut Cpu, motif: bool) -> u32 {
    let (p, name, out) = (arg(c, 0), wide_str(arg(c, 1)), arg(c, 2));
    mem().wr32(out, 0);
    let mut objects = lock(&OBJECTS);
    let Data::File { file: Some(f), .. } = &objects[&p].data else {
        return FAIL;
    };
    let f = f.clone();
    let Asset::Style(s) = &f.asset else {
        return FAIL;
    };
    let q = if motif {
        if s.motif(&name).is_none() {
            return FAIL;
        }
        new(&mut objects, Data::Motif(f, name))
    } else {
        let Some(b) = s.bands.iter().find(|b| b.name.eq_ignore_ascii_case(&name)) else {
            return FAIL;
        };
        let Ok(d) = b.download(&mut &f.resources) else {
            return FAIL;
        };
        let q = new(&mut objects, Data::Band(d));
        // LithTech borrows these until the style goes away.
        if let Data::File { bands, .. } = &mut objects.get_mut(&p).unwrap().data {
            bands.push(q);
        }
        q
    };
    mem().wr32(out, q);
    0
}
fn get_band(c: &mut Cpu) -> u32 {
    style_item(c, false)
}
fn get_motif(c: &mut Cpu) -> u32 {
    style_item(c, true)
}
fn create_segment(c: &mut Cpu) -> u32 {
    let mut objects = lock(&OBJECTS);
    let Data::Band(b) = &objects[&arg(c, 0)].data else {
        return FAIL;
    };
    let data = Data::BandSegment(b.clone());
    mem().wr32(arg(c, 1), new(&mut objects, data));
    0
}
fn set_param(c: &mut Cpu) -> u32 {
    if read_guid(arg(c, 1)) == DOWNLOAD {
        0
    } else {
        NOT_IMPL
    }
}
fn get_segment(c: &mut Cpu) -> u32 {
    let Data::State(p) = lock(&OBJECTS)[&arg(c, 0)].data else {
        return FAIL;
    };
    // The engine borrows this pointer from the state.
    mem().wr32(arg(c, 1), p);
    0
}

// Audio sees only prepared scores, opaque IDs and host notification records.
// A state owns its segment. The player holds a state until its last queued
// notification has been handed off. Each outstanding PMsg owns another ref.
struct Playing {
    state: u32,
    _score: Arc<dm::Score>,
}
struct Player {
    engine: Performance,
    port: u32,
    active: bool,
    volume: i32,
    event: u32,
    notify: bool,
    messages: VecDeque<dm::Notification>,
    states: BTreeMap<u64, Playing>,
}
static PLAYERS: Mutex<BTreeMap<u32, Player>> = Mutex::new(BTreeMap::new());
impl Player {
    fn drain(&mut self) {
        let before = self.messages.len();
        while let Some(n) = self.engine.notification() {
            if self.notify {
                self.messages.push_back(n);
            }
        }
        if self.event != 0 && self.messages.len() != before {
            kernel32::set_event_state(self.event, true);
        }
    }
    fn reap(&mut self) -> Vec<Playing> {
        let mut retired = vec![];
        self.states.retain(|&id, s| {
            if self.engine.contains_instance(id) || self.messages.iter().any(|m| m.instance == id) {
                return true;
            }
            retired.push(Playing {
                state: s.state,
                _score: s._score.clone(),
            });
            false
        });
        retired
    }
    fn which(&self, segment: u32, state: u32) -> Which {
        if state != 0 {
            Which::Instance(
                self.states
                    .iter()
                    .find(|(_, s)| s.state == state)
                    .map_or(0, |(&id, _)| id),
            )
        } else if segment != 0 {
            Which::Segment(segment as u64)
        } else {
            Which::All
        }
    }
}
pub(super) fn mix(out: &mut [[f32; 2]]) {
    for player in lock(&PLAYERS).values_mut().filter(|p| p.active) {
        player.engine.mix(out);
        player.drain();
    }
}
fn retire(objects: &mut Objects, states: impl IntoIterator<Item = Playing>) {
    for s in states {
        release(objects, s.state);
    }
}
fn init(c: &mut Cpu) -> u32 {
    let p = arg(c, 0);
    let rate = dsound::output_rate();
    let mut objects = lock(&OBJECTS);
    let music = new(&mut objects, Data::Music);
    objects.get_mut(&p).unwrap().data = Data::Performance { music, port: 0 };
    if arg(c, 1) != 0 {
        mem().wr32(arg(c, 1), music);
    }
    lock(&PLAYERS).insert(
        p,
        Player {
            engine: Performance::new(rate, 64),
            port: 0,
            active: false,
            volume: 0,
            event: 0,
            notify: false,
            states: BTreeMap::new(),
            messages: VecDeque::new(),
        },
    );
    0
}
fn create_port(c: &mut Cpu) -> u32 {
    let params = arg(c, 2);
    let valid = if params != 0 && mem().rd32(params) >= 0x20 {
        mem().rd32(params + 4)
    } else {
        0
    };
    let voices = if valid & 1 != 0 {
        mem().rd32(params + 8)
    } else {
        64
    };
    let groups = if valid & 2 != 0 {
        mem().rd32(params + 12).max(1)
    } else {
        1
    };
    let port = new(
        &mut lock(&OBJECTS),
        Data::Port {
            voices: voices as usize,
            groups,
            active: false,
        },
    );
    mem().wr32(arg(c, 3), port);
    log!("DirectMusic port: {voices} voices, {groups} groups");
    0
}
fn activate(c: &mut Cpu) -> u32 {
    let port = arg(c, 0);
    let mut objects = lock(&OBJECTS);
    let Data::Port { active, .. } = &mut objects.get_mut(&port).unwrap().data else {
        return FAIL;
    };
    *active = arg(c, 1) != 0;
    for player in lock(&PLAYERS).values_mut().filter(|p| p.port == port) {
        player.active = *active;
    }
    0
}
fn assign(c: &mut Cpu) -> u32 {
    let Data::Port { groups, .. } = lock(&OBJECTS)[&arg(c, 2)].data else {
        return FAIL;
    };
    if (1..=groups).contains(&arg(c, 3)) && arg(c, 1) < groups {
        0
    } else {
        INVALID
    }
}
fn change_port(c: &mut Cpu, add: bool) -> u32 {
    let (p, port) = (arg(c, 0), arg(c, 1));
    let rate = dsound::output_rate();
    let mut objects = lock(&OBJECTS);
    let Data::Port { voices, active, .. } = objects[&port].data else {
        return INVALID;
    };
    let Data::Performance { port: old, .. } = &mut objects.get_mut(&p).unwrap().data else {
        return FAIL;
    };
    if !add && *old != port {
        return INVALID;
    }
    let next = if add { port } else { 0 };
    let old = std::mem::replace(old, next);
    let mut engine = Performance::new(rate, voices);
    let states = {
        let mut players = lock(&PLAYERS);
        let Some(player) = players.get_mut(&p) else {
            return FAIL;
        };
        player.port = next;
        player.active = add && active;
        engine.set_master_volume(player.volume);
        std::mem::swap(&mut player.engine, &mut engine);
        player.messages.clear();
        std::mem::take(&mut player.states)
    };
    if add {
        retain(&mut objects, port);
    }
    retire(&mut objects, states.into_values());
    release(&mut objects, old);
    0
}
fn add_port(c: &mut Cpu) -> u32 {
    change_port(c, true)
}
fn remove_port(c: &mut Cpu) -> u32 {
    change_port(c, false)
}
fn shutdown(objects: &mut Objects, p: u32, music: u32, port: u32) {
    let player = lock(&PLAYERS).remove(&p);
    if let Some(player) = player {
        retire(objects, player.states.into_values());
        release(objects, music);
        release(objects, port);
    }
}
fn close(c: &mut Cpu) -> u32 {
    let p = arg(c, 0);
    let mut objects = lock(&OBJECTS);
    let Data::Performance { music, port } = objects[&p].data else {
        return FAIL;
    };
    shutdown(&mut objects, p, music, port);
    objects.get_mut(&p).unwrap().data = Data::Performance { music: 0, port: 0 };
    log!("DirectMusic closed, {} objects remaining", objects.len());
    0
}
fn download(c: &mut Cpu, apply: bool) -> u32 {
    let objects = lock(&OBJECTS);
    let Data::Band(b) = &objects[&arg(c, 0)].data else {
        return FAIL;
    };
    let mut players = lock(&PLAYERS);
    let Some(player) = players.get_mut(&arg(c, 1)) else {
        return FAIL;
    };
    if apply {
        player.engine.download(b)
    } else {
        player.engine.unload(b)
    }
    0
}
fn band_download(c: &mut Cpu) -> u32 {
    download(c, true)
}
fn band_unload(c: &mut Cpu) -> u32 {
    download(c, false)
}
fn set_global(c: &mut Cpu) -> u32 {
    if read_guid(arg(c, 1)) != MASTER || arg(c, 3) != 4 {
        return NOT_IMPL;
    }
    let volume = mem().rd32(arg(c, 2)) as i32;
    let mut players = lock(&PLAYERS);
    let Some(player) = players.get_mut(&arg(c, 0)) else {
        return FAIL;
    };
    player.volume = volume;
    player.engine.set_master_volume(volume);
    0
}
fn prepare(objects: &Objects, segment: u32) -> Result<Arc<dm::Score>> {
    static RNG: std::sync::LazyLock<Mutex<Choices>> =
        std::sync::LazyLock::new(|| Mutex::new(Choices::new(1)));
    let id = segment as u64;
    match &objects[&segment].data {
        Data::File { file: Some(f), .. } => {
            if let Asset::Segment(s) = &f.asset {
                return s.prepare(id, &mut &f.resources, &mut lock(&RNG));
            }
        }
        Data::Motif(f, name) => {
            if let Asset::Style(s) = &f.asset {
                if let Some(m) = s.motif(name) {
                    return m.prepare(id, &mut &f.resources, &mut lock(&RNG));
                }
            }
        }
        Data::BandSegment(b) => return Ok(b.segment(id)),
        _ => {}
    }
    Err(Error::other("expected loaded segment"))
}
fn label(objects: &Objects, segment: u32) -> &str {
    match &objects[&segment].data {
        Data::File { file: Some(f), .. } => &f.name,
        Data::Motif(_, name) => name,
        _ => "band",
    }
}
fn play(c: &mut Cpu) -> u32 {
    let (p, segment, flags, out) = (arg(c, 0), arg(c, 1), arg(c, 2), arg(c, 5));
    if out != 0 {
        mem().wr32(out, 0);
    }
    let mut objects = lock(&OBJECTS);
    let score = match prepare(&objects, segment) {
        Ok(s) => s,
        Err(e) => {
            log!(
                "warn: DirectMusic prepare {}: {e}",
                label(&objects, segment)
            );
            return FAIL;
        }
    };
    retain(&mut objects, segment);
    let state = new(&mut objects, Data::State(segment));
    let retired = {
        let mut players = lock(&PLAYERS);
        let Some(player) = players.get_mut(&p) else {
            release(&mut objects, state);
            return FAIL;
        };
        let id = player.engine.play(score.clone(), flags);
        player.states.insert(
            id,
            Playing {
                state,
                _score: score,
            },
        );
        player.drain();
        player.reap()
    };
    if out != 0 {
        retain(&mut objects, state);
        mem().wr32(out, state);
    }
    log!(
        "DirectMusic play {} flags={flags:#x}",
        label(&objects, segment)
    );
    retire(&mut objects, retired);
    0
}
fn stop(c: &mut Cpu) -> u32 {
    let mut objects = lock(&OBJECTS);
    let retired = {
        let mut players = lock(&PLAYERS);
        let Some(player) = players.get_mut(&arg(c, 0)) else {
            return FAIL;
        };
        player
            .engine
            .stop(player.which(arg(c, 1), arg(c, 2)), arg(c, 4));
        player.drain();
        player.reap()
    };
    retire(&mut objects, retired);
    0
}
fn is_playing(c: &mut Cpu) -> u32 {
    let players = lock(&PLAYERS);
    let Some(player) = players.get(&arg(c, 0)) else {
        return 1;
    };
    u32::from(!player.engine.is_playing(player.which(arg(c, 1), arg(c, 2))))
}
fn notify(c: &mut Cpu) -> u32 {
    if read_guid(arg(c, 1)) != NOTIFICATION {
        return NOT_IMPL;
    }
    let mut players = lock(&PLAYERS);
    let Some(player) = players.get_mut(&arg(c, 0)) else {
        return FAIL;
    };
    player.notify = true;
    0
}
fn handle(c: &mut Cpu) -> u32 {
    let mut players = lock(&PLAYERS);
    let Some(player) = players.get_mut(&arg(c, 0)) else {
        return FAIL;
    };
    player.event = arg(c, 1);
    if player.event != 0 && !player.messages.is_empty() {
        kernel32::set_event_state(player.event, true);
    }
    0
}
fn notification(c: &mut Cpu) -> u32 {
    let out = arg(c, 1);
    mem().wr32(out, 0);
    let mut objects = lock(&OBJECTS);
    let (n, state, retired) = {
        let mut players = lock(&PLAYERS);
        let Some(player) = players.get_mut(&arg(c, 0)) else {
            return 1;
        };
        let Some(n) = player.messages.pop_front() else {
            return 1;
        };
        (n, player.states[&n.instance].state, player.reap())
    };
    let msg = alloc(0x58);
    if msg == 0 {
        retire(&mut objects, retired);
        return FAIL;
    }
    retain(&mut objects, state);
    retire(&mut objects, retired);
    mem().wr32(msg, 0x58);
    mem().wr32(msg + 0x34, state);
    put_guid(msg + 0x38, NOTIFICATION);
    mem().wr32(msg + 0x48, n.kind as u32);
    mem().wr32(out, msg);
    if matches!(n.kind, dm::Kind::Start | dm::Kind::End | dm::Kind::Abort) {
        log!(
            "DirectMusic frame {} {:?} {}",
            n.frame,
            n.kind,
            label(&objects, n.segment as u32)
        );
    }
    0
}
fn free_msg(c: &mut Cpu) -> u32 {
    let msg = arg(c, 1);
    release(&mut lock(&OBJECTS), mem().rd32(msg + 0x34));
    free(msg);
    0
}
fn ok(_: &mut Cpu) -> u32 {
    0
}

// Slot counts include this and both halves of each 64-bit argument.
macro_rules! entry {
    ($name:expr,$slots:literal,$f:ident) => {
        ($name, $slots, $f)
    };
    ($name:expr,$slots:literal) => {
        ($name, $slots, |_| {
            static FIRST: Once = Once::new();
            FIRST.call_once(|| log!("warn: {} is not implemented", $name));
            NOT_IMPL
        })
    };
}
macro_rules! table {
    ($table:ident,$iface:literal,$($method:literal $slots:literal $($f:ident)?),* $(,)?)=>{
        static $table:&[Import]=&[
            (concat!($iface,"::QueryInterface"),3,query),
            (concat!($iface,"::AddRef"),1,add_ref),
            (concat!($iface,"::Release"),1,release_face),
            $(entry!(concat!($iface,"::",$method),$slots $(,$f)?)),*
        ];
    }
}

table!(PERF,"IDirectMusicPerformance2",
    "Init" 4 init, "PlaySegment" 6 play, "Stop" 5 stop, "GetSegmentState" 3,
    "SetPrepareTime" 2, "GetPrepareTime" 2, "SetBumperLength" 2, "GetBumperLength" 2,
    "SendPMsg" 2, "MusicToReferenceTime" 3, "ReferenceToMusicTime" 4, "IsPlaying" 3 is_playing,
    "GetTime" 3, "AllocPMsg" 3, "FreePMsg" 2 free_msg, "GetGraph" 2, "SetGraph" 2,
    "SetNotificationHandle" 4 handle, "GetNotificationPMsg" 2 notification,
    "AddNotificationType" 2 notify, "RemoveNotificationType" 2,
    "AddPort" 2 add_port, "RemovePort" 2 remove_port, "AssignPChannelBlock" 4 assign,
    "AssignPChannel" 5, "PChannelInfo" 5, "DownloadInstrument" 9, "Invalidate" 3,
    "GetParam" 7, "SetParam" 6, "GetGlobalParam" 4, "SetGlobalParam" 4 set_global,
    "GetLatencyTime" 2, "GetQueueTime" 2, "AdjustTime" 3, "CloseDown" 1 close,
    "GetResolvedTime" 5, "MIDIToMusic" 6, "MusicToMIDI" 6, "TimeToRhythm" 7, "RhythmToTime" 7);
table!(MUSIC,"IDirectMusic",
    "EnumPort" 3, "CreateMusicBuffer" 4, "CreatePort" 5 create_port, "EnumMasterClock" 3,
    "GetMasterClock" 3, "SetMasterClock" 2, "Activate" 2, "GetDefaultPort" 2, "SetDirectSound" 3 ok);
table!(PORT,"IDirectMusicPort",
    "PlayBuffer" 2, "SetReadNotificationHandle" 2, "Read" 2, "DownloadInstrument" 5,
    "UnloadInstrument" 2, "GetLatencyClock" 2, "GetRunningStats" 2, "Compact" 1,
    "GetCaps" 2, "DeviceIoControl" 8, "SetNumChannelGroups" 2, "GetNumChannelGroups" 2,
    "Activate" 2 activate, "SetChannelPriority" 4, "GetChannelPriority" 4, "SetDirectSound" 3, "GetFormat" 4);
table!(SEGMENT,"IDirectMusicSegment",
    "GetLength" 2, "SetLength" 2, "GetRepeats" 2, "SetRepeats" 2, "GetDefaultResolution" 2,
    "SetDefaultResolution" 2, "GetTrack" 5, "GetTrackGroup" 3, "InsertTrack" 3, "RemoveTrack" 2,
    "InitPlay" 4, "GetGraph" 2, "SetGraph" 2, "AddNotificationType" 2, "RemoveNotificationType" 2,
    "GetParam" 7, "SetParam" 6 set_param, "Clone" 4, "SetStartPoint" 2,
    "GetStartPoint" 2, "SetLoopPoints" 3, "GetLoopPoints" 3, "SetPChannelsUsed" 3);
table!(STATE,"IDirectMusicSegmentState",
    "GetRepeats" 2, "GetSegment" 2 get_segment, "GetStartTime" 2, "GetSeek" 2, "GetStartPoint" 2);
table!(STYLE,"IDirectMusicStyle",
    "GetBand" 3 get_band, "EnumBand" 3, "GetDefaultBand" 2, "EnumMotif" 3, "GetMotif" 3 get_motif,
    "GetDefaultChordMap" 2, "EnumChordMap" 3, "GetChordMap" 3, "GetTimeSignature" 2,
    "GetEmbellishmentLength" 5, "GetTempo" 2);
table!(BAND,"IDirectMusicBand","CreateSegment" 2 create_segment,"Download" 2 band_download,"Unload" 2 band_unload);
table!(BANK,"IDirectMusicCollection","GetInstrument" 3,"EnumInstrument" 5);
table!(OBJECT,"IDirectMusicObject","GetDescriptor" 2 descriptor,"SetDescriptor" 2,"ParseDescriptor" 3);
table!(STREAM,"IPersistStream","GetClassID" 2,"IsDirty" 1,"Load" 2 load,"Save" 3,"GetSizeMax" 2);

#[cfg(test)]
mod tests {
    use super::*;
    use dm::tests::{bank, segment, style_file};
    use recomp::rt::ESP;

    fn invoke(c: &mut Cpu, f: impl FnOnce(&mut Cpu) -> u32, args: &[u32]) -> u32 {
        let stack = Scratch::new(64).unwrap();
        let saved = c.r[ESP];
        c.r[ESP] = stack.0;
        for (i, &v) in args.iter().enumerate() {
            mem().wr32(stack.0 + 4 + i as u32 * 4, v);
        }
        let result = f(c);
        c.r[ESP] = saved;
        result
    }

    fn file(c: &mut Cpu, class: Guid, iid: Guid, bytes: Vec<u8>) -> u32 {
        let tmp = Scratch::new(32 + bytes.len() as u32).unwrap();
        let p = tmp.0;
        put_guid(p, IID_OBJECT);
        assert_eq!(create(class, p, p + 16), Some(0));
        let obj = mem().rd32(p + 16);
        put_guid(p, PERSIST);
        assert_eq!(invoke(c, query, &[obj, p, p + 16]), 0);
        let persist = mem().rd32(p + 16);
        let stream = p + 20;
        mem().slice(stream + 4, bytes.len()).copy_from_slice(&bytes);
        assert_eq!(invoke(c, |c| load_stream(c, fake), &[persist, stream]), 0);
        assert_eq!(invoke(c, release_face, &[persist]), 1);
        put_guid(p, iid);
        assert_eq!(invoke(c, query, &[obj, p, p + 16]), 0);
        assert_eq!(invoke(c, release_face, &[obj]), 1);
        mem().rd32(p + 16)
    }
    fn fake(c: &mut Cpu, offset: u32, a: &[u32]) -> u32 {
        match (a[0], offset) {
            (_, 0) => {
                assert_eq!(read_guid(a[1]), GET_LOADER);
                mem().wr32(a[2], 1);
            }
            (1, 12) => mem().wr32(a[1], 2),
            (2, 12) => {
                let desc = a[1];
                assert_eq!(mem().rd32(desc), DESC);
                assert_eq!(mem().rd32(desc + 4), 0x12);
                let bytes = match wide_str(desc + 0x138).as_str() {
                    "bank" => bank(8, false),
                    "style" => style_file(),
                    _ => panic!(),
                };
                let q = file(c, read_guid(desc + 0x18), read_guid(a[2]), bytes);
                mem().wr32(a[3], q);
            }
            (1 | 2, 8) => {}
            (p, 12) => {
                let at = mem().rd32(p);
                let n = a[2].min(31);
                let source = mem().slice(p + 4 + at, n as usize);
                mem().slice(a[1], n as usize).copy_from_slice(source);
                mem().wr32(p, at + n);
                mem().wr32(a[3], n);
            }
            _ => panic!(),
        }
        0
    }

    #[test]
    fn nested_load_and_player_lifetimes() {
        crate::platform::reserve_memory();
        let mut c = Cpu::new(mem());
        let tmp = Scratch::new(128).unwrap();
        let out = tmp.0;
        let param = out + 16;
        let seg = file(&mut c, CLS_SEG, IID_SEG, segment());
        let style = file(&mut c, CLS_STYLE, IID_STYLE, style_file());
        assert_eq!(lock(&OBJECTS).len(), 2);
        put_wide(param, "missing", 32);
        for f in [get_band, get_motif] {
            mem().wr32(out, 123);
            assert_eq!(invoke(&mut c, f, &[style, param, out]), FAIL);
            assert_eq!(mem().rd32(out), 0);
        }
        assert_eq!(invoke(&mut c, release_face, &[style]), 0);
        put_guid(param, IID_PERF);
        assert_eq!(create(CLS_PERF, param, out), Some(0));
        let perf = mem().rd32(out);
        assert_eq!(invoke(&mut c, init, &[perf, out, 0, 0]), 0);
        let music = mem().rd32(out);
        put_guid(param, NOTIFICATION);
        assert_eq!(invoke(&mut c, notify, &[perf, param]), 0);
        assert_eq!(invoke(&mut c, notification, &[perf, out]), 1);
        for voices in [64, 48] {
            mem().wr32(param, 32);
            mem().wr32(param + 4, 15);
            mem().wr32(param + 8, voices);
            mem().wr32(param + 12, 2);
            assert_eq!(invoke(&mut c, create_port, &[music, 0, param, out, 0]), 0);
            let port = mem().rd32(out);
            assert_eq!(invoke(&mut c, activate, &[port, 1]), 0);
            assert_eq!(invoke(&mut c, add_port, &[perf, port]), 0);
            assert_eq!(invoke(&mut c, assign, &[perf, 1, port, 2]), 0);
            assert_eq!(invoke(&mut c, assign, &[perf, 2, port, 3]), INVALID);
            assert_eq!(invoke(&mut c, release_face, &[port]), 1);
            if voices == 64 {
                assert_eq!(invoke(&mut c, remove_port, &[perf, port]), 0);
                assert!(!lock(&OBJECTS).contains_key(&port));
            }
        }
        assert_eq!(invoke(&mut c, play, &[perf, seg, 0, 0, 0, out]), 0);
        let state = mem().rd32(out);
        assert_eq!(invoke(&mut c, release_face, &[state]), 1);
        let mut pcm = vec![[0.; 2]; 44100];
        mix(&mut pcm);
        assert!(pcm.iter().flatten().any(|&v| v != 0.));
        for kind in [0, 2, 1] {
            assert_eq!(invoke(&mut c, notification, &[perf, out]), 0);
            let msg = mem().rd32(out);
            assert_eq!(mem().rd32(msg + 0x34), state);
            assert_eq!(read_guid(msg + 0x38), NOTIFICATION);
            assert_eq!(mem().rd32(msg + 0x48), kind);
            assert_eq!(invoke(&mut c, get_segment, &[state, out]), 0);
            assert_eq!(mem().rd32(out), seg);
            assert_eq!(invoke(&mut c, free_msg, &[perf, msg]), 0);
        }
        assert_eq!(invoke(&mut c, notification, &[perf, out]), 1);
        assert!(!lock(&OBJECTS).contains_key(&state));
        assert_eq!(invoke(&mut c, play, &[perf, seg, 0, 0, 0, 0]), 0);
        assert_eq!(invoke(&mut c, release_face, &[seg]), 1);
        assert_eq!(invoke(&mut c, close, &[perf]), 0);
        assert_eq!(invoke(&mut c, release_face, &[perf]), 0);
        assert!(lock(&PLAYERS).is_empty());
        assert!(lock(&OBJECTS).is_empty());
    }
}
