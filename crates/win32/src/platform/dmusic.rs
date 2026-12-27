//! LithTech's DirectMusic interfaces. Guest objects and the performance have
//! separate locks. Guest calls may enter Load recursively, so hold neither
//! lock across a stream or loader call. Only the guest side takes both locks,
//! in object -> player order. The cache of parsed files has a lock of its own,
//! taken while neither is needed and never held over a guest call.
//!
//! Pointers from the guest are only looked up, never trusted: an unknown or
//! released object answers an error, null where a result goes E_POINTER.
use super::dshow::{guid, read_guid, wide_str};
use super::{Cpu, Import, alloc, arg, com_new, dsound, free, guest_call, kernel32, lock, log, mem};
use crate::dmusic::{
    self as dm, Bank, Choices, Download, Loader, Performance, Reference, Segment, Style, Which,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Error, Result};
use std::sync::{Arc, LazyLock, Mutex, Once, Weak};

const FAIL: u32 = 0x80004005;
const NO_INTERFACE: u32 = 0x80004002;
const NOT_IMPL: u32 = 0x80004001;
const INVALID: u32 = 0x80070057;
const POINTER: u32 = 0x80004003;
const NOT_INIT: u32 = 0x88781162;
const ALREADY_INITED: u32 = 0x88781151;
const CANNOT_FREE: u32 = 0x88781205;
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

/// Are these pointer arguments of a call not null?
fn given(c: &Cpu, args: &[u32]) -> bool {
    args.iter().all(|&n| arg(c, n) != 0)
}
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
impl Resources {
    /// The same objects under the same names?
    fn same(&self, other: &Self) -> bool {
        fn same<T>(a: &BTreeMap<Reference, Arc<T>>, b: &BTreeMap<Reference, Arc<T>>) -> bool {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|((r, x), (s, y))| r == s && Arc::ptr_eq(x, y))
        }
        same(&self.styles, &other.styles) && same(&self.banks, &other.banks)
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

/// The parsed files that are in use, by the SHA-256 of their bytes, so that
/// each is held once. LithTech's loader finds an object only by the GUID in
/// its file. The game's DLS files have none, so it loads them again for every
/// segment that refers to them. It asks for segments by name, loads them again
/// at every level start and keeps the old ones until the exit. Names and the
/// GUIDs of references do not tell files apart: themes have collections of the
/// same name and GUID with other contents.
struct Cache {
    banks: Shared<Weak<Bank>>,
    styles: Shared<Weak<Style>>,
    /// What a file refers to is not in its bytes: one entry for each set.
    files: Shared<Vec<Weak<File>>>,
}
type Shared<T> = BTreeMap<[u8; 32], T>;
static CACHE: Mutex<Cache> = Mutex::new(Cache {
    banks: BTreeMap::new(),
    styles: BTreeMap::new(),
    files: BTreeMap::new(),
});
/// The object of these contents that is in use, or a new one.
fn shared<T>(
    cache: &mut Shared<Weak<T>>,
    hash: [u8; 32],
    parse: impl FnOnce() -> Result<T>,
) -> Result<Arc<T>> {
    if let Some(known) = cache.get(&hash).and_then(Weak::upgrade) {
        return Ok(known);
    }
    let new = Arc::new(parse()?);
    cache.retain(|_, known| known.strong_count() != 0);
    cache.insert(hash, Arc::downgrade(&new));
    Ok(new)
}
impl Cache {
    fn file(&mut self, hash: [u8; 32], file: File) -> Arc<File> {
        let known = self.files.get(&hash).into_iter().flatten();
        if let Some(known) = known
            .filter_map(Weak::upgrade)
            .find(|known| known.resources.same(&file.resources))
        {
            return known;
        }
        self.files.retain(|_, known| {
            known.retain(|k| k.strong_count() != 0);
            !known.is_empty()
        });
        let file = Arc::new(file);
        let same_bytes = self.files.entry(hash).or_default();
        same_bytes.push(Arc::downgrade(&file));
        file
    }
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
struct Objects {
    all: BTreeMap<u32, Object>,
    /// IDirectMusicObject and IPersistStream of a file: the file.
    faces: BTreeMap<u32, u32>,
    /// Notifications the guest has not freed: their states.
    messages: BTreeMap<u32, u32>,
}
static OBJECTS: Mutex<Objects> = Mutex::new(Objects {
    all: BTreeMap::new(),
    faces: BTreeMap::new(),
    messages: BTreeMap::new(),
});
impl Objects {
    /// The object behind any of its interfaces. All of them share the
    /// controlling IUnknown and one reference count.
    fn owner(&self, p: u32) -> u32 {
        self.faces.get(&p).copied().unwrap_or(p)
    }
    fn data(&self, p: u32) -> Option<&Data> {
        self.all.get(&p).map(|o| &o.data)
    }
    fn data_mut(&mut self, p: u32) -> Option<&mut Data> {
        self.all.get_mut(&p).map(|o| &mut o.data)
    }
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
    let p = com_new(methods, 0);
    let (object, persist) = if matches!(data, Data::File { .. }) {
        let faces = (com_new(OBJECT, 0), com_new(STREAM, 0));
        objects.faces.extend([(faces.0, p), (faces.1, p)]);
        faces
    } else {
        (0, 0)
    };
    objects.all.insert(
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
    let Some(o) = objects.all.get(&p) else {
        return 0;
    };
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
    if iid == 0 || out == 0 {
        return Some(POINTER);
    }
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
    if !given(c, &[1, 2]) {
        return POINTER;
    }
    let mut objects = lock(&OBJECTS);
    let p = objects.owner(arg(c, 0));
    if !objects.all.contains_key(&p) {
        mem().wr32(arg(c, 2), 0);
        return INVALID;
    }
    let q = interface(&objects, p, read_guid(arg(c, 1)));
    mem().wr32(arg(c, 2), q);
    if q == 0 {
        return NO_INTERFACE;
    }
    retain(&mut objects, p);
    0
}
fn retain(objects: &mut Objects, p: u32) -> u32 {
    objects.all.get_mut(&p).map_or(0, |o| {
        o.refs += 1;
        o.refs
    })
}
fn release(objects: &mut Objects, p: u32) -> u32 {
    let Some(o) = objects.all.get_mut(&p) else {
        return 0;
    };
    if o.refs > 1 {
        o.refs -= 1;
        return o.refs;
    }
    let Some(o) = objects.all.remove(&p) else {
        return 0;
    };
    match o.data {
        Data::Performance { music, port } => shutdown(objects, p, music, port),
        Data::File { bands, .. } => {
            for b in bands {
                release(objects, b);
            }
            for face in [o.object, o.persist] {
                objects.faces.remove(&face);
                free(face);
            }
        }
        // Released by the guest itself: its style must not do it again, the
        // address may belong to another object by then.
        Data::Band(_) => {
            for o in objects.all.values_mut() {
                if let Data::File { bands, .. } = &mut o.data {
                    bands.retain(|&b| b != p);
                }
            }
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
    let mut objects = lock(&OBJECTS);
    let p = objects.owner(arg(c, 0));
    retain(&mut objects, p)
}
fn release_face(c: &mut Cpu) -> u32 {
    let mut objects = lock(&OBJECTS);
    let p = objects.owner(arg(c, 0));
    release(&mut objects, p)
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
    if p == 0 {
        return POINTER;
    }
    if mem().rd32(p) < DESC {
        return INVALID;
    }
    let objects = lock(&OBJECTS);
    let Some(Data::File {
        class,
        file: Some(file),
        ..
    }) = objects.data(objects.owner(arg(c, 0)))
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
            data.reserve_exact(len as usize);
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
    let p = objects.owner(q);
    let file = match objects.data(p) {
        Some(Data::File { file, .. }) => file.clone(),
        _ => None,
    };
    release(&mut objects, p);
    file
}
fn parse(c: &mut Cpu, class: Guid, stream: u32, call: Call) -> Result<Arc<File>> {
    let data = read_form(c, stream, call)?;
    let hash: [u8; 32] = Sha256::digest(&data).into();
    let (guid, name) = dm::descriptor(&data)?;
    let mut resources = Resources::default();
    let mut asset = match class {
        CLS_BANK => Asset::Bank(shared(&mut lock(&CACHE).banks, hash, || {
            Bank::parse(&data)
        })?),
        CLS_STYLE => Asset::Style(shared(&mut lock(&CACHE).styles, hash, || {
            Style::parse(&data)
        })?),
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
            static NONE: LazyLock<Arc<Bank>> = LazyLock::new(Arc::default);
            NONE.clone()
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
    let file = File {
        guid,
        name,
        asset,
        resources,
    };
    Ok(lock(&CACHE).file(hash, file))
}
fn load_stream(c: &mut Cpu, call: Call) -> u32 {
    if arg(c, 1) == 0 {
        return POINTER;
    }
    let (p, class) = {
        let objects = lock(&OBJECTS);
        let p = objects.owner(arg(c, 0));
        match objects.data(p) {
            Some(Data::File { class, .. }) => (p, *class),
            _ => return INVALID,
        }
    };
    let file = match parse(c, class, arg(c, 1), call) {
        Ok(f) => f,
        Err(e) => {
            log!("warn: DirectMusic load: {e}");
            return FAIL;
        }
    };
    let mut objects = lock(&OBJECTS);
    // The guest may have released the object while its stream was read.
    let Some(Data::File { file: slot, .. }) = objects.data_mut(p) else {
        return FAIL;
    };
    *slot = Some(file);
    0
}
fn load(c: &mut Cpu) -> u32 {
    load_stream(c, method)
}

fn style_item(c: &mut Cpu, motif: bool) -> u32 {
    if !given(c, &[1, 2]) {
        return POINTER;
    }
    let (p, name, out) = (arg(c, 0), wide_str(arg(c, 1)), arg(c, 2));
    mem().wr32(out, 0);
    let mut objects = lock(&OBJECTS);
    let Some(Data::File { file: Some(f), .. }) = objects.data(p) else {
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
        if let Some(Data::File { bands, .. }) = objects.data_mut(p) {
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
    if !given(c, &[1]) {
        return POINTER;
    }
    let mut objects = lock(&OBJECTS);
    let Some(Data::Band(b)) = objects.data(arg(c, 0)) else {
        return INVALID;
    };
    let data = Data::BandSegment(b.clone());
    mem().wr32(arg(c, 1), new(&mut objects, data));
    0
}
fn set_param(c: &mut Cpu) -> u32 {
    if !given(c, &[1]) {
        return POINTER;
    }
    if read_guid(arg(c, 1)) == DOWNLOAD {
        0
    } else {
        NOT_IMPL
    }
}
fn get_segment(c: &mut Cpu) -> u32 {
    if !given(c, &[1]) {
        return POINTER;
    }
    let objects = lock(&OBJECTS);
    let Some(&Data::State(p)) = objects.data(arg(c, 0)) else {
        return INVALID;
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
    if !matches!(objects.data(p), Some(Data::Performance { .. })) {
        return INVALID;
    }
    if lock(&PLAYERS).contains_key(&p) {
        return ALREADY_INITED;
    }
    let music = new(&mut objects, Data::Music);
    if let Some(data) = objects.data_mut(p) {
        *data = Data::Performance { music, port: 0 };
    }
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
    if !given(c, &[3]) {
        return POINTER;
    }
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
    let Some(Data::Port { active, .. }) = objects.data_mut(port) else {
        return INVALID;
    };
    *active = arg(c, 1) != 0;
    for player in lock(&PLAYERS).values_mut().filter(|p| p.port == port) {
        player.active = *active;
    }
    0
}
fn assign(c: &mut Cpu) -> u32 {
    let objects = lock(&OBJECTS);
    if !matches!(objects.data(arg(c, 0)), Some(Data::Performance { .. })) {
        return INVALID;
    }
    let Some(&Data::Port { groups, .. }) = objects.data(arg(c, 2)) else {
        return INVALID;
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
    let Some(&Data::Port { voices, active, .. }) = objects.data(port) else {
        return INVALID;
    };
    let Some(Data::Performance { port: old, .. }) = objects.data_mut(p) else {
        return INVALID;
    };
    // Before the port is noted: nothing would release it again.
    if !lock(&PLAYERS).contains_key(&p) {
        return NOT_INIT;
    }
    if !add && *old != port {
        return INVALID;
    }
    let next = if add { port } else { 0 };
    let old = std::mem::replace(old, next);
    let mut engine = Performance::new(rate, voices);
    let states = {
        let mut players = lock(&PLAYERS);
        let Some(player) = players.get_mut(&p) else {
            return NOT_INIT;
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
    let Some(Data::Performance { music, port }) = objects.data_mut(p) else {
        return INVALID;
    };
    let (music, port) = (std::mem::take(music), std::mem::take(port));
    shutdown(&mut objects, p, music, port);
    log!(
        "DirectMusic closed, {} objects remaining",
        objects.all.len()
    );
    0
}
fn download(c: &mut Cpu, apply: bool) -> u32 {
    let objects = lock(&OBJECTS);
    let Some(Data::Band(b)) = objects.data(arg(c, 0)) else {
        return INVALID;
    };
    let mut players = lock(&PLAYERS);
    let Some(player) = players.get_mut(&arg(c, 1)) else {
        return without_player(&objects, arg(c, 1));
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
    if !given(c, &[1, 2]) {
        return POINTER;
    }
    if read_guid(arg(c, 1)) != MASTER || arg(c, 3) != 4 {
        return NOT_IMPL;
    }
    let volume = mem().rd32(arg(c, 2)) as i32;
    let objects = lock(&OBJECTS);
    let mut players = lock(&PLAYERS);
    let Some(player) = players.get_mut(&arg(c, 0)) else {
        return without_player(&objects, arg(c, 0));
    };
    player.volume = volume;
    player.engine.set_master_volume(volume);
    0
}
fn prepare(objects: &Objects, segment: u32) -> Result<Arc<dm::Score>> {
    static RNG: LazyLock<Mutex<Choices>> = LazyLock::new(|| Mutex::new(Choices::new(1)));
    let id = segment as u64;
    match objects.data(segment) {
        Some(Data::File { file: Some(f), .. }) => {
            if let Asset::Segment(s) = &f.asset {
                return s.prepare(id, &mut &f.resources, &mut lock(&RNG));
            }
        }
        Some(Data::Motif(f, name)) => {
            if let Asset::Style(s) = &f.asset {
                if let Some(m) = s.motif(name) {
                    return m.prepare(id, &mut &f.resources, &mut lock(&RNG));
                }
            }
        }
        Some(Data::BandSegment(b)) => return Ok(b.segment(id)),
        _ => {}
    }
    Err(Error::other("expected loaded segment"))
}
fn label(objects: &Objects, segment: u32) -> &str {
    match objects.data(segment) {
        Some(Data::File { file: Some(f), .. }) => &f.name,
        Some(Data::Motif(_, name)) => name,
        Some(Data::BandSegment(_)) => "band",
        _ => "unknown",
    }
}
fn play(c: &mut Cpu) -> u32 {
    let (p, segment, flags, out) = (arg(c, 0), arg(c, 1), arg(c, 2), arg(c, 5));
    if out != 0 {
        mem().wr32(out, 0);
    }
    let mut objects = lock(&OBJECTS);
    if segment == 0 {
        return POINTER;
    }
    if !objects.all.contains_key(&segment) {
        return INVALID;
    }
    if !lock(&PLAYERS).contains_key(&p) {
        return without_player(&objects, p);
    }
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
            return NOT_INIT;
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
/// Why a performance has no player.
fn without_player(objects: &Objects, p: u32) -> u32 {
    match objects.data(p) {
        Some(Data::Performance { .. }) => NOT_INIT,
        _ => INVALID,
    }
}
/// A segment and a state to stop or ask for. Both may be null.
fn target(objects: &Objects, segment: u32, state: u32) -> bool {
    let segment = segment == 0
        || matches!(
            objects.data(segment),
            Some(Data::File { .. } | Data::Motif(..) | Data::BandSegment(_))
        );
    segment && (state == 0 || matches!(objects.data(state), Some(Data::State(_))))
}
fn stop(c: &mut Cpu) -> u32 {
    let mut objects = lock(&OBJECTS);
    let retired = {
        let mut players = lock(&PLAYERS);
        let Some(player) = players.get_mut(&arg(c, 0)) else {
            return without_player(&objects, arg(c, 0));
        };
        if !target(&objects, arg(c, 1), arg(c, 2)) {
            return INVALID;
        }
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
    let objects = lock(&OBJECTS);
    let players = lock(&PLAYERS);
    let Some(player) = players.get(&arg(c, 0)) else {
        return without_player(&objects, arg(c, 0));
    };
    if !target(&objects, arg(c, 1), arg(c, 2)) {
        return INVALID;
    }
    u32::from(!player.engine.is_playing(player.which(arg(c, 1), arg(c, 2))))
}
fn notify(c: &mut Cpu) -> u32 {
    if !given(c, &[1]) {
        return POINTER;
    }
    if read_guid(arg(c, 1)) != NOTIFICATION {
        return NOT_IMPL;
    }
    let objects = lock(&OBJECTS);
    let mut players = lock(&PLAYERS);
    let Some(player) = players.get_mut(&arg(c, 0)) else {
        return without_player(&objects, arg(c, 0));
    };
    player.notify = true;
    0
}
fn handle(c: &mut Cpu) -> u32 {
    let objects = lock(&OBJECTS);
    let mut players = lock(&PLAYERS);
    let Some(player) = players.get_mut(&arg(c, 0)) else {
        return without_player(&objects, arg(c, 0));
    };
    player.event = arg(c, 1);
    if player.event != 0 && !player.messages.is_empty() {
        kernel32::set_event_state(player.event, true);
    }
    0
}
fn notification(c: &mut Cpu) -> u32 {
    let out = arg(c, 1);
    if out == 0 {
        return POINTER;
    }
    mem().wr32(out, 0);
    let mut objects = lock(&OBJECTS);
    let (n, state, retired) = {
        let mut players = lock(&PLAYERS);
        let Some(player) = players.get_mut(&arg(c, 0)) else {
            return without_player(&objects, arg(c, 0));
        };
        let Some(n) = player.messages.pop_front() else {
            return 1;
        };
        // `reap` keeps the state as long as a message waits.
        let Some(state) = player.states.get(&n.instance).map(|s| s.state) else {
            return 1;
        };
        (n, state, player.reap())
    };
    let msg = alloc(0x58);
    if msg == 0 {
        retire(&mut objects, retired);
        return FAIL;
    }
    retain(&mut objects, state);
    retire(&mut objects, retired);
    objects.messages.insert(msg, state);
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
    if msg == 0 {
        return POINTER;
    }
    let mut objects = lock(&OBJECTS);
    let Some(state) = objects.messages.remove(&msg) else {
        return CANNOT_FREE;
    };
    release(&mut objects, state);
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
    thread_local!(static OTHER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    fn fake(c: &mut Cpu, offset: u32, a: &[u32]) -> u32 {
        // No lock is held over a call into the guest.
        assert!(OBJECTS.try_lock().is_ok() && PLAYERS.try_lock().is_ok());
        assert!(CACHE.try_lock().is_ok());
        match (a[0], offset) {
            (_, 0) => {
                assert_eq!(read_guid(a[1]), GET_LOADER);
                mem().wr32(a[2], 1);
            }
            // The game's loader and a second one with other files.
            (1, 12) => mem().wr32(a[1], if OTHER.get() { 3 } else { 2 }),
            (2 | 3, 12) => {
                let desc = a[1];
                assert_eq!(mem().rd32(desc), DESC);
                assert_eq!(mem().rd32(desc + 4), 0x12);
                let bytes = match wide_str(desc + 0x138).as_str() {
                    // The same name, other contents.
                    "bank" if a[0] == 3 => bank(4, true),
                    "bank" => bank(8, false),
                    "style" => style_file(),
                    _ => panic!(),
                };
                let q = file(c, read_guid(desc + 0x18), read_guid(a[2]), bytes);
                mem().wr32(a[3], q);
            }
            (1..=3, 8) => {}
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
        let _alone = lock(&dsound::MIX_TEST);
        crate::platform::reserve_memory();
        let mut c = Cpu::new(mem());
        let tmp = Scratch::new(128).unwrap();
        let out = tmp.0;
        let param = out + 16;
        let seg = file(&mut c, CLS_SEG, IID_SEG, segment());
        let style = file(&mut c, CLS_STYLE, IID_STYLE, style_file());
        assert_eq!(lock(&OBJECTS).all.len(), 2);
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
                assert!(!lock(&OBJECTS).all.contains_key(&port));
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
        assert!(!lock(&OBJECTS).all.contains_key(&state));
        assert_eq!(invoke(&mut c, play, &[perf, seg, 0, 0, 0, 0]), 0);
        assert_eq!(invoke(&mut c, release_face, &[seg]), 1);
        assert_eq!(invoke(&mut c, close, &[perf]), 0);
        assert_eq!(invoke(&mut c, release_face, &[perf]), 0);
        assert!(lock(&PLAYERS).is_empty());
        nothing_left();
    }
    fn nothing_left() {
        let objects = lock(&OBJECTS);
        assert!(objects.all.is_empty() && objects.faces.is_empty());
        assert!(objects.messages.is_empty());
    }

    /// A performance with an active port of 48 voices and notifications.
    fn performance(c: &mut Cpu, out: u32) -> (u32, u32, u32) {
        let param = out + 16;
        put_guid(param, IID_PERF);
        assert_eq!(create(CLS_PERF, param, out), Some(0));
        let perf = mem().rd32(out);
        assert_eq!(invoke(c, init, &[perf, out, 0, 0]), 0);
        let music = mem().rd32(out);
        assert_eq!(invoke(c, create_port, &[music, 0, 0, out, 0]), 0);
        let port = mem().rd32(out);
        assert_eq!(invoke(c, activate, &[port, 1]), 0);
        assert_eq!(invoke(c, add_port, &[perf, port]), 0);
        put_guid(param, NOTIFICATION);
        assert_eq!(invoke(c, notify, &[perf, param]), 0);
        (perf, music, port)
    }

    #[test]
    fn unknown_null_and_released_objects_answer_an_error() {
        let _alone = lock(&dsound::MIX_TEST);
        crate::platform::reserve_memory();
        let mut c = Cpu::new(mem());
        let tmp = Scratch::new(DESC + 256).unwrap();
        let (out, guids, name, desc) = (tmp.0, tmp.0 + 64, tmp.0 + 128, tmp.0 + 256);
        mem().wr32(desc, DESC);
        put_guid(guids, MASTER);
        put_guid(guids + 16, NOTIFICATION);
        put_guid(guids + 32, UNKNOWN);
        put_wide(name, "none", 32);
        let seg = file(&mut c, CLS_SEG, IID_SEG, segment());
        let (perf, music, port) = performance(&mut c, out);
        put_guid(guids, MASTER);
        put_guid(guids + 16, NOTIFICATION);
        let gone = file(&mut c, CLS_STYLE, IID_STYLE, style_file());
        let gone_face = lock(&OBJECTS).all[&gone].object;
        assert_eq!(invoke(&mut c, release_face, &[gone]), 0);

        type Method = fn(&mut Cpu) -> u32;
        // Each call is right but for the argument that is replaced: 99.
        let calls: &[(&str, Method, &[u32])] = &[
            ("QueryInterface", query, &[99, guids + 32, out]),
            ("GetDescriptor", descriptor, &[99, desc]),
            ("Load", load, &[99, desc]),
            ("GetBand", get_band, &[99, name, out]),
            ("GetMotif", get_motif, &[99, name, out]),
            ("CreateSegment", create_segment, &[99, out]),
            ("GetSegment", get_segment, &[99, out]),
            ("Init", init, &[99, out, 0, 0]),
            ("Activate", activate, &[99, 1]),
            ("AssignPChannelBlock", assign, &[99, 0, port, 1]),
            ("AssignPChannelBlock", assign, &[perf, 0, 99, 1]),
            ("AddPort", add_port, &[99, port]),
            ("AddPort", add_port, &[perf, 99]),
            ("RemovePort", remove_port, &[99, port]),
            ("RemovePort", remove_port, &[perf, 99]),
            ("CloseDown", close, &[99]),
            ("Download", band_download, &[99, perf]),
            ("Unload", band_unload, &[99, perf]),
            ("SetGlobalParam", set_global, &[99, guids, out, 4]),
            ("PlaySegment", play, &[99, seg, 0, 0, 0, out]),
            ("PlaySegment", play, &[perf, 99, 0, 0, 0, out]),
            ("Stop", stop, &[99, 0, 0, 0, 0]),
            ("IsPlaying", is_playing, &[99, 0, 0]),
            ("AddNotificationType", notify, &[99, guids + 16]),
            ("SetNotificationHandle", handle, &[99, 0, 0, 0]),
            ("GetNotificationPMsg", notification, &[99, out]),
            ("FreePMsg", free_msg, &[perf, 99]),
        ];
        // Null, an address nobody reserved, released ones, and no object.
        let bad = [0, 0x0000_0123, 0xffff_fff0, gone, gone_face, out];
        let failed = |hr: u32| (hr as i32) < 0;
        for &p in &bad {
            for (name, f, args) in calls {
                let args: Vec<_> = args.iter().map(|&a| if a == 99 { p } else { a }).collect();
                let hr = invoke(&mut c, f, &args);
                assert!(failed(hr), "{name} {args:x?}: {hr:#x}");
            }
            assert_eq!(invoke(&mut c, add_ref, &[p]), 0);
            assert_eq!(invoke(&mut c, release_face, &[p]), 0);
            // Null means all here.
            if p != 0 {
                assert_eq!(invoke(&mut c, stop, &[perf, p, 0, 0, 0]), INVALID);
                assert_eq!(invoke(&mut c, stop, &[perf, 0, p, 0, 0]), INVALID);
                assert_eq!(invoke(&mut c, is_playing, &[perf, p, 0]), INVALID);
                assert_eq!(invoke(&mut c, is_playing, &[perf, 0, p]), INVALID);
            }
        }
        // Objects of the wrong kind. `music` answers none of these methods.
        for (name, f, args) in calls.iter().filter(|c| c.0 != "QueryInterface") {
            let args: Vec<_> = args
                .iter()
                .map(|&a| if a == 99 { music } else { a })
                .collect();
            let hr = invoke(&mut c, f, &args);
            assert!(failed(hr), "{name} {args:x?}: {hr:#x}");
        }
        // Null where a result or a parameter goes.
        let nulls: &[(Method, &[u32])] = &[
            (query, &[seg, 0, out]),
            (query, &[seg, guids + 32, 0]),
            (get_segment, &[seg, 0]),
            (create_segment, &[seg, 0]),
            (get_band, &[seg, 0, out]),
            (get_motif, &[seg, name, 0]),
            (create_port, &[music, 0, 0, 0, 0]),
            (set_param, &[seg, 0]),
            (set_global, &[perf, guids, 0, 4]),
            (notify, &[perf, 0]),
            (notification, &[perf, 0]),
            (load, &[seg, 0]),
            (descriptor, &[seg, 0]),
        ];
        for (i, (f, args)) in nulls.iter().enumerate() {
            assert_eq!(invoke(&mut c, f, args), POINTER, "{i}");
        }
        assert_eq!(create(CLS_SEG, 0, out), Some(POINTER));
        assert_eq!(create(CLS_SEG, guids, 0), Some(POINTER));

        // The good ones still work, and closing twice is harmless.
        assert_eq!(invoke(&mut c, init, &[perf, out, 0, 0]), ALREADY_INITED);
        assert_eq!(invoke(&mut c, play, &[perf, seg, 0, 0, 0, 0]), 0);
        assert_eq!(invoke(&mut c, is_playing, &[perf, seg, 0]), 0);
        assert_eq!(invoke(&mut c, close, &[perf]), 0);
        assert_eq!(invoke(&mut c, close, &[perf]), 0);
        for (f, args) in [
            (play as Method, &[perf, seg, 0, 0, 0, 0][..]),
            (stop, &[perf, 0, 0, 0, 0]),
            (is_playing, &[perf, 0, 0]),
            (add_port, &[perf, port]),
            (notification, &[perf, out]),
        ] {
            assert_eq!(invoke(&mut c, f, args), NOT_INIT);
        }
        for p in [port, seg, perf] {
            assert_eq!(invoke(&mut c, release_face, &[p]), 0);
        }
        nothing_left();
    }

    #[test]
    fn stale_messages_states_and_bands() {
        let _alone = lock(&dsound::MIX_TEST);
        crate::platform::reserve_memory();
        let mut c = Cpu::new(mem());
        let tmp = Scratch::new(128).unwrap();
        let out = tmp.0;
        let seg = file(&mut c, CLS_SEG, IID_SEG, segment());
        let (perf, _, port) = performance(&mut c, out);
        assert_eq!(invoke(&mut c, release_face, &[port]), 1);

        // Queued starts report their abort, then their states go.
        let mut states = vec![];
        for _ in 0..3 {
            assert_eq!(invoke(&mut c, play, &[perf, seg, 0x100, 0, 0, out]), 0);
            states.push(mem().rd32(out));
            assert_eq!(invoke(&mut c, release_face, &[states[states.len() - 1]]), 1);
        }
        assert_eq!(invoke(&mut c, stop, &[perf, 0, 0, 0, 0]), 0);
        let mut aborted = vec![];
        while invoke(&mut c, notification, &[perf, out]) == 0 {
            let msg = mem().rd32(out);
            if mem().rd32(msg + 0x48) == dm::Kind::Abort as u32 {
                aborted.push(mem().rd32(msg + 0x34));
            }
            // What the guest writes into its message does not matter.
            mem().wr32(msg + 0x34, seg);
            assert_eq!(invoke(&mut c, free_msg, &[perf, msg]), 0);
            assert_eq!(invoke(&mut c, free_msg, &[perf, msg]), CANNOT_FREE);
        }
        assert_eq!(aborted, states);
        for s in states {
            assert_eq!(invoke(&mut c, stop, &[perf, 0, s, 0, 0]), INVALID);
            assert_eq!(invoke(&mut c, get_segment, &[s, out]), INVALID);
        }

        // A band the guest released itself is not released again.
        let style = file(&mut c, CLS_STYLE, IID_STYLE, style_file());
        let band = {
            let objects = &mut *lock(&OBJECTS);
            let p = new(objects, Data::Band(dm::tests::silent_band()));
            if let Some(Data::File { bands, .. }) = objects.data_mut(style) {
                bands.push(p);
            }
            p
        };
        assert_eq!(invoke(&mut c, band_download, &[band, perf]), 0);
        assert_eq!(invoke(&mut c, release_face, &[band]), 0);
        assert_eq!(invoke(&mut c, band_unload, &[band, perf]), INVALID);
        let Some(Data::File { bands, .. }) = lock(&OBJECTS).all.remove(&style).map(|o| o.data)
        else {
            panic!()
        };
        assert!(bands.is_empty());
        lock(&OBJECTS).faces.clear();

        assert_eq!(invoke(&mut c, release_face, &[seg]), 0);
        assert_eq!(invoke(&mut c, release_face, &[perf]), 0);
        assert!(lock(&PLAYERS).is_empty());
        nothing_left();
    }

    /// The parsed banks, styles and files in use.
    fn in_use() -> (usize, usize, usize) {
        fn count<'a, T: 'a>(known: impl Iterator<Item = &'a Weak<T>>) -> usize {
            known.filter(|k| k.strong_count() != 0).count()
        }
        let cache = lock(&CACHE);
        (
            count(cache.banks.values()),
            count(cache.styles.values()),
            count(cache.files.values().flatten()),
        )
    }
    fn of(p: u32) -> Arc<File> {
        match lock(&OBJECTS).data(p) {
            Some(Data::File { file: Some(f), .. }) => f.clone(),
            _ => panic!(),
        }
    }
    fn only<T>(known: &BTreeMap<Reference, Arc<T>>) -> &Arc<T> {
        assert_eq!(known.len(), 1);
        known.values().next().unwrap()
    }
    /// `segment()` with another tempo: other bytes, the same references.
    fn second_segment() -> Vec<u8> {
        let mut bytes = segment();
        let at = bytes
            .windows(8)
            .position(|w| w == 120f64.to_le_bytes())
            .unwrap();
        bytes[at..at + 8].copy_from_slice(&90f64.to_le_bytes());
        bytes
    }

    #[test]
    fn a_collection_of_several_segments_is_held_once() {
        let _alone = lock(&dsound::MIX_TEST);
        crate::platform::reserve_memory();
        let mut c = Cpu::new(mem());
        assert_eq!(in_use(), (0, 0, 0));
        let a = file(&mut c, CLS_SEG, IID_SEG, segment());
        let b = file(&mut c, CLS_SEG, IID_SEG, second_segment());
        let (x, y) = (of(a), of(b));
        assert!(!Arc::ptr_eq(&x, &y));
        assert!(Arc::ptr_eq(
            only(&x.resources.banks),
            only(&y.resources.banks)
        ));
        assert!(Arc::ptr_eq(
            only(&x.resources.styles),
            only(&y.resources.styles)
        ));
        assert_eq!(in_use(), (1, 1, 2));
        drop((x, y));
        // One of them goes, the other still has its collection.
        assert_eq!(invoke(&mut c, release_face, &[a]), 0);
        assert_eq!(in_use(), (1, 1, 1));
        assert_eq!(invoke(&mut c, release_face, &[b]), 0);
        assert_eq!(in_use(), (0, 0, 0));
        nothing_left();
    }

    #[test]
    fn loading_again_adds_nothing() {
        let _alone = lock(&dsound::MIX_TEST);
        crate::platform::reserve_memory();
        let mut c = Cpu::new(mem());
        let load = |c: &mut Cpu| {
            [segment(), second_segment()].map(|bytes| file(c, CLS_SEG, IID_SEG, bytes))
        };
        // Load, release, load again.
        for _ in 0..3 {
            let segments = load(&mut c);
            assert_eq!(in_use(), (1, 1, 2));
            for p in segments {
                assert_eq!(invoke(&mut c, release_face, &[p]), 0);
            }
            assert_eq!(in_use(), (0, 0, 0));
            nothing_left();
        }
        // LithTech's loader keeps the objects of every level until the exit.
        let mut kept = vec![];
        for level in 1..=3 {
            kept.extend(load(&mut c));
            assert_eq!(lock(&OBJECTS).all.len(), 2 * level);
            assert_eq!(in_use(), (1, 1, 2));
        }
        for p in kept {
            assert_eq!(invoke(&mut c, release_face, &[p]), 0);
        }
        assert_eq!(in_use(), (0, 0, 0));
        nothing_left();
        // The cache forgets what is gone when it takes in something new.
        let p = file(&mut c, CLS_BANK, IID_BANK, bank(4, false));
        {
            let cache = lock(&CACHE);
            assert_eq!((cache.banks.len(), cache.files.len()), (1, 1));
        }
        assert_eq!(invoke(&mut c, release_face, &[p]), 0);
    }

    #[test]
    fn same_name_with_other_contents_is_another_object() {
        let _alone = lock(&dsound::MIX_TEST);
        crate::platform::reserve_memory();
        let mut c = Cpu::new(mem());
        let a = file(&mut c, CLS_SEG, IID_SEG, segment());
        OTHER.set(true);
        let b = file(&mut c, CLS_SEG, IID_SEG, segment());
        OTHER.set(false);
        let again = file(&mut c, CLS_SEG, IID_SEG, segment());
        let (x, y, z) = (of(a), of(b), of(again));
        // The segments are the same byte for byte, what "bank" names is not.
        assert!(!Arc::ptr_eq(&x, &y));
        assert!(!Arc::ptr_eq(
            only(&x.resources.banks),
            only(&y.resources.banks)
        ));
        assert!(Arc::ptr_eq(&x, &z));
        drop((x, y, z));
        assert_eq!(in_use(), (2, 1, 2));
        for p in [a, b, again] {
            assert_eq!(invoke(&mut c, release_face, &[p]), 0);
        }
        assert_eq!(in_use(), (0, 0, 0));
        nothing_left();
    }

    #[test]
    fn references_outlive_a_cleared_loader_cache() {
        let _alone = lock(&dsound::MIX_TEST);
        crate::platform::reserve_memory();
        let mut c = Cpu::new(mem());
        let tmp = Scratch::new(128).unwrap();
        let out = tmp.0;
        // The loader's own references to the collection and the style.
        let cached = [
            file(&mut c, CLS_BANK, IID_BANK, bank(8, false)),
            file(&mut c, CLS_STYLE, IID_STYLE, style_file()),
        ];
        let seg = file(&mut c, CLS_SEG, IID_SEG, segment());
        assert_eq!(in_use(), (1, 1, 3));
        // ClearCache releases them. The segment still has both.
        for p in cached {
            assert_eq!(invoke(&mut c, release_face, &[p]), 0);
        }
        assert_eq!(in_use(), (1, 1, 1));
        let bank_in_use = only(&of(seg).resources.banks).clone();
        let again = file(&mut c, CLS_BANK, IID_BANK, bank(8, false));
        assert!(matches!(&of(again).asset, Asset::Bank(b) if Arc::ptr_eq(b, &bank_in_use)));
        drop(bank_in_use);
        assert_eq!(invoke(&mut c, release_face, &[again]), 0);

        // Released while it plays: it is heard, then nothing is left.
        let (perf, _, port) = performance(&mut c, out);
        assert_eq!(invoke(&mut c, release_face, &[port]), 1);
        assert_eq!(invoke(&mut c, play, &[perf, seg, 0, 0, 0, 0]), 0);
        assert_eq!(invoke(&mut c, release_face, &[seg]), 1);
        let mut pcm = vec![[0.; 2]; 44100];
        mix(&mut pcm);
        assert!(pcm.iter().flatten().any(|&v| v != 0.));
        assert_eq!(invoke(&mut c, release_face, &[perf]), 0);
        assert_eq!(in_use(), (0, 0, 0));
        assert!(lock(&PLAYERS).is_empty());
        nothing_left();
    }

    #[test]
    fn object_released_while_its_stream_is_read() {
        fn release_and_read(c: &mut Cpu, offset: u32, a: &[u32]) -> u32 {
            let object = mem().rd32(a[0]);
            if offset == 12 && object != 0 {
                assert_eq!(invoke(c, release_face, &[object]), 0);
                mem().wr32(a[0], 0);
            }
            fake(c, offset, &[a[0] + 4, a[1], a[2], a[3]])
        }
        let _alone = lock(&dsound::MIX_TEST);
        crate::platform::reserve_memory();
        let mut c = Cpu::new(mem());
        let bytes = bank(4, false);
        let tmp = Scratch::new(64 + bytes.len() as u32).unwrap();
        let (guid, out, stream) = (tmp.0, tmp.0 + 16, tmp.0 + 32);
        put_guid(guid, PERSIST);
        assert_eq!(create(CLS_BANK, guid, out), Some(0));
        let object = mem().rd32(out);
        mem().wr32(stream, object);
        mem().slice(stream + 8, bytes.len()).copy_from_slice(&bytes);
        let load = |c: &mut Cpu| load_stream(c, release_and_read);
        assert_eq!(invoke(&mut c, load, &[object, stream]), FAIL);
        nothing_left();
    }
}
