//! Small, synthetic DirectMusic files. No installed game or disc required.

use super::*;

fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    if body.len() & 1 != 0 {
        out.push(0);
    }
    out
}

fn group(tag: &[u8; 4], id: &[u8; 4], parts: &[Vec<u8>]) -> Vec<u8> {
    let mut data = id.to_vec();
    data.extend(parts.concat());
    chunk(tag, &data)
}

fn list(id: &[u8; 4], parts: &[Vec<u8>]) -> Vec<u8> {
    group(b"LIST", id, parts)
}

fn form(id: &[u8; 4], parts: &[Vec<u8>]) -> Vec<u8> {
    group(b"RIFF", id, parts)
}

fn reference(name: &str) -> Vec<u8> {
    let file: Vec<_> = name
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    list(b"DMRF", &[chunk(b"file", &file)])
}

pub(crate) fn segment() -> Vec<u8> {
    let mut header = [0; 24];
    header[4..8].copy_from_slice(&PPQ.to_le_bytes());
    let mut bins = [0; 36];
    bins[0] = 9;
    bins[1] = 2;
    bins[24] = 5;
    bins[28] = 0x63;
    bins[33] = 127;
    let ins = list(b"lbin", &[chunk(b"bins", &bins), reference("bank")]);
    let band = form(b"DMBD", &[list(b"lbil", &[ins])]);
    let timed = list(b"lbnd", &[chunk(b"bdih", &[0; 4]), band]);
    let band_track = form(b"DMBT", &[list(b"lbdl", &[timed])]);
    let style = list(b"strf", &[chunk(b"stmp", &[0; 4]), reference("style")]);
    let mut tempo = vec![12, 0, 0, 0, 0, 0, 0, 0];
    tempo.extend(120f64.to_le_bytes());
    let mut cmd = [0; 16];
    cmd[0] = 12;
    cmd[12] = 31;
    let tracks = [
        chunk(b"cmnd", &cmd),
        chunk(b"tetr", &tempo),
        list(b"sttr", &[style]),
        band_track,
    ]
    .into_iter()
    .map(|t| form(b"DMTK", &[t]))
    .collect::<Vec<_>>();
    form(b"DMSG", &[chunk(b"segh", &header), list(b"trkl", &tracks)])
}

pub(crate) fn style_file() -> Vec<u8> {
    style_parts(false, 0)
}
fn style_parts(pair: bool, mode: u8) -> Vec<u8> {
    let mut header = [0; 154];
    header[..4].copy_from_slice(&[1, 4, 4, 0]);
    header[4] = 1;
    header[12] = 1; // enabled slots 0 and 2, skipping 1
    header[132] = 7;
    header[148] = 1;
    let mut notes = Vec::from(22u32.to_le_bytes());
    for (grid, variation) in [(1, 1), (2, 4)] {
        let mut row = [0; 22];
        row[0] = grid;
        row[4] = variation;
        row[8] = 192;
        row[12..14].copy_from_slice(&(-12i16).to_le_bytes());
        row[14] = 60;
        row[16] = 127;
        row[21] = 16;
        notes.extend(row);
    }
    let part = list(b"part", &[chunk(b"prth", &header), chunk(b"note", &notes)]);
    let mut prfc = [0; 22];
    prfc[0] = 7;
    prfc[16] = 5;
    prfc[18] = 7;
    prfc[21] = mode;
    let pref = list(b"pref", &[chunk(b"prfc", &prfc)]);
    let ptnh = chunk(b"ptnh", &[1, 4, 2, 0, 30, 32, 0, 0, 1, 0]);
    let mut fields = vec![ptnh, pref];
    if pair {
        prfc[16] = 6;
        fields.push(list(b"pref", &[chunk(b"prfc", &prfc)]));
        let mut settings = [0; 20];
        settings[0] = 15;
        fields.push(chunk(b"mtfs", &settings));
    }
    form(b"DMST", &[part, list(b"pttn", &fields)])
}

pub(crate) fn bank(loop_len: u8, envelope: bool) -> Vec<u8> {
    let mut fmt = [0; 16];
    fmt[0] = 1;
    fmt[2] = 1;
    fmt[4..8].copy_from_slice(&RATE.to_le_bytes());
    fmt[14] = 16;
    let wave = list(
        b"wave",
        &[
            chunk(b"fmt ", &fmt),
            chunk(b"data", &[0, 64, 0, 0, 0, 192, 0, 0]),
        ],
    );
    let first = chunk(b"JUNK", &[1]);
    let table = chunk(
        b"ptbl",
        &[8, 0, 0, 0, 1, 0, 0, 0, first.len() as u8, 0, 0, 0],
    );
    let pool = list(b"wvpl", &[first, wave]);
    let mut wsmp = [0; 36];
    wsmp[0] = 20;
    wsmp[4] = 48;
    wsmp[16] = 1;
    wsmp[20] = 16;
    wsmp[32] = loop_len;
    let range = chunk(b"rgnh", &[60, 0, 60, 0, 100, 0, 127, 0, 0, 0, 0, 0]);
    let region = list(
        b"rgn ",
        &[range, chunk(b"wlnk", &[0; 12]), chunk(b"wsmp", &wsmp)],
    );
    let h = chunk(b"insh", &[1, 0, 0, 0, 2, 0, 0, 0, 9, 0, 0, 0]);
    let mut fields = vec![h, list(b"lrgn", &[region])];
    if envelope {
        let mut connections = vec![8, 0, 0, 0, 2, 0, 0, 0];
        for dst in [0x206u16, 0x209] {
            connections.extend([0; 4]);
            connections.extend(dst.to_le_bytes());
            connections.extend([0; 2]);
            connections.extend((-4800i32 * 65536).to_le_bytes()); // 1/16 second
        }
        fields.push(list(b"lart", &[chunk(b"art1", &connections)]));
    }
    let ins = list(b"ins ", &fields);
    form(b"DLS ", &[table, pool, list(b"lins", &[ins])])
}

struct Files;
impl Loader for Files {
    fn style(&mut self, r: &Reference) -> Result<Arc<Style>> {
        assert_eq!(r.file.as_deref(), Some("style"));
        Ok(Arc::new(Style::parse(&style_file())?))
    }
    fn collection(&mut self, r: &Reference) -> Result<Arc<Bank>> {
        assert_eq!(r.file.as_deref(), Some("bank"));
        Ok(Arc::new(Bank::parse(&bank(4, false))?))
    }
}

fn take(index: u8) -> Arc<Score> {
    let mut choices = Choices::new(123);
    choices.fixed = Some(index);
    Segment::parse(&segment())
        .unwrap()
        .prepare(10, &mut Files, &mut choices)
        .unwrap()
}

fn score(id: u64, ticks: i64, events: Vec<(i64, Event)>) -> Arc<Score> {
    Arc::new(Score {
        id,
        ticks,
        resolution: GRID,
        events,
    })
}
fn silent(id: u64) -> Arc<Score> {
    score(id, 6144, vec![])
}
/// The test wave's peak, panned hard left.
const LEFT: [f32; 2] = [0.5, 0.5 * 1.9952623 * 0.0559];

fn advance(p: &mut Performance, count: usize) -> Vec<[f32; 2]> {
    let mut out = vec![[0.; 2]; count];
    p.mix(&mut out);
    out
}

#[test]
fn segment_to_pcm_with_variations_signed_offsets_loop_and_pan() {
    for (index, tick) in [(0, 180), (1, 372)] {
        let take = take(index);
        let notes = take.notes().collect::<Vec<_>>();
        assert_eq!(notes.len(), 1);
        assert_eq!((notes[0].start, notes[0].channel), (tick, 5));
        let mut p = Performance::new(RATE, 48);
        p.play(take, 0);
        let frames = advance(&mut p, 22050);
        let first = (tick as f64 * 22050. / 768.).round() as usize;
        assert!(frames[..first].iter().all(|&x| x == [0., 0.]));
        assert_eq!(frames[first], LEFT);
        assert_eq!(frames[first + 1], LEFT.map(|x| -x));
        assert_eq!(frames[first + 100], LEFT);
        // A note-off after 5512.5 frames, then a fade of 882.
        assert_eq!(frames[first + 5510], LEFT);
        assert!((frames[first + 5954][0] - 0.25).abs() < 0.001);
        assert_eq!(frames[first + 6400], [0., 0.]);
        assert!(!p.is_playing(Which::All));
    }
}

#[test]
fn attack_release_and_missing_region() {
    let synth = Bank::parse(&bank(4, true)).unwrap();
    let mut n = Note {
        start: 0,
        duration: 0,
        channel: 5,
        key: 60,
        velocity: 127,
    };
    let mut v = synth.voice(521, n, RATE, 1, 4000.).unwrap();
    let controls = |_| dls::Controls {
        pan: 0.,
        gain: 0.25,
        wheel: 0.,
        bend: 0.,
        sustain: false,
    };
    let peak = 0.125 * 1.9952623;
    let mut frames = vec![[0f32; 2]; 8000];
    assert!(!v.render(0, 4000, controls, &mut frames));
    assert_eq!(frames[0][0], 0.);
    assert!((frames[1378][0] - peak / 2.).abs() < 0.001);
    assert!((frames[3000][0] - peak).abs() < 1e-6);
    assert!((frames[4000][0] - peak).abs() < 1e-6);
    // 96 dB in 1/16 second: 1000 frames are 34.8 dB.
    let level = 20. * (frames[5000][0] / peak).log10();
    assert!((level + 34.83).abs() < 0.1, "{level}");
    assert_eq!(frames[7000][0], 0.);
    n.velocity = 99;
    assert!(synth.voice(521, n, RATE, 1, 4000.).is_none());
}

#[test]
fn boundaries_and_replacement() {
    for (flag, frame) in [
        (0, 10),
        (GRID, 192),
        (DEFAULT, 192),
        (BEAT, 768),
        (MEASURE, 3072),
        (QUEUE, 6144),
    ] {
        let mut p = Performance::new(1536, 48);
        let old = p.play(silent(1), 0);
        advance(&mut p, 10);
        let new = p.play(silent(2), flag);
        if frame > 10 {
            advance(&mut p, frame - 11);
            assert!(p.is_playing(Which::Instance(old)));
            assert!(!p.is_playing(Which::Instance(new)));
            advance(&mut p, 1);
        }
        assert!(!p.is_playing(Which::Instance(old)));
        assert!(p.is_playing(Which::Instance(new)));
        assert_eq!(p.frame(), frame as u64);
    }
}

#[test]
fn stop_only_captures_current_instances() {
    let mut p = Performance::new(1536, 48);
    let primary = p.play(silent(1), 0);
    let old = p.play(silent(2), SECONDARY);
    p.stop(Which::All, BEAT);
    let new = p.play(silent(2), SECONDARY | 0x200);
    advance(&mut p, 768);
    assert!(!p.is_playing(Which::Instance(primary)));
    assert!(!p.is_playing(Which::Instance(old)));
    assert!(p.is_playing(Which::Instance(new)));
    p.stop(Which::Segment(2), 0);
    assert!(!p.is_playing(Which::All));
}

#[test]
fn modulation_wheel_reaches_dls_lfo_gain() {
    struct WheelBank;
    impl Loader for WheelBank {
        fn collection(&mut self, _: &Reference) -> Result<Arc<Bank>> {
            let mut data = bank(4, true);
            // Replace the attack route with LFO * CC1 -> gain (-12 dB).
            let at = data.windows(4).position(|w| w == b"art1").unwrap() + 16;
            data[at..at + 8].copy_from_slice(&[1, 0, 0x81, 0, 1, 0, 0, 0]);
            data[at + 8..at + 12].copy_from_slice(&(-120i32 * 65536).to_le_bytes());
            Ok(Arc::new(Bank::parse(&data)?))
        }
        fn style(&mut self, r: &Reference) -> Result<Arc<Style>> {
            Files.style(r)
        }
    }
    let take = Segment::parse(&segment())
        .unwrap()
        .prepare(1, &mut WheelBank, &mut Choices::new(1))
        .unwrap();
    let mut p = Performance::new(RATE, 48);
    p.play(take, 0);
    let wheel = Curve {
        cc: 1,
        shape: 1,
        duration: 0,
        from: 0.,
        to: 127.,
        reset: None,
    };
    p.play(
        score(2, 768, vec![(0, Event::Controller(5, wheel)), (0, tone(5))]),
        SECONDARY,
    );
    let out = advance(&mut p, 2206);
    assert_eq!(out[0], LEFT);
    // The 5 Hz LFO reaches its first maximum at 50 ms.
    let peak = 0.5 * 1.9952623 * 10f32.powf(-0.6);
    assert!((out[2205][0].abs() - peak).abs() < 1e-5);
}

#[test]
fn notifications_and_queue() {
    let mut p = Performance::new(1536, 48);
    let id = p.play(silent(7), 0);
    let msg = |kind, frame| {
        Some(Notification {
            kind,
            frame,
            segment: 7,
            instance: id,
        })
    };
    assert_eq!(p.notification(), msg(Kind::Start, 0));
    advance(&mut p, 4607);
    assert_eq!(p.notification(), None);
    advance(&mut p, 1);
    assert_eq!(p.notification(), msg(Kind::AlmostEnd, 4608));
    let next = p.play(silent(7), QUEUE);
    advance(&mut p, 1536);
    assert_eq!(p.notification(), msg(Kind::End, 6144));
    assert_eq!(
        p.notification(),
        Some(Notification {
            kind: Kind::Start,
            frame: 6144,
            segment: 7,
            instance: next
        })
    );
}

fn tone(channel: u32) -> Event {
    Event::Note(Note {
        start: 0,
        duration: 768,
        key: 60,
        channel,
        velocity: 127,
    })
}

#[test]
fn tempo_inheritance_missing_band_and_master() {
    let mut p = Performance::new(RATE, 48);
    p.play(take(0), 0);
    advance(&mut p, 22050);
    p.set_master_volume(-2000);
    p.play(
        score(2, 768, vec![(0, tone(5)), (384, Event::Tempo(60.))]),
        0,
    );
    assert_eq!(advance(&mut p, 1)[0], LEFT.map(|x| x * 0.1));
    advance(&mut p, 33073);
    assert!(p.is_playing(Which::Segment(2)));
    advance(&mut p, 1);
    assert!(!p.is_playing(Which::All));
    // Let the note's fade pass. Channel 10 has no instrument.
    advance(&mut p, 1000);
    p.play(score(3, 768, vec![(0, tone(10))]), 0);
    assert_eq!(p.tempo(), 60.);
    assert_eq!(advance(&mut p, 44100), vec![[0.; 2]; 44100]);
    assert!(!p.is_playing(Which::All));
}

#[test]
fn shapes_hold_endpoints() {
    for (shape, mid) in [
        (0, 0.5),
        (1, 1.),
        (2, 1. - 5.5f32.log10()),
        (3, 5.5f32.log10()),
        (4, 0.5),
    ] {
        let c = Curve {
            duration: 100,
            cc: 11,
            shape,
            from: 0.,
            to: 1.,
            reset: None,
        };
        assert_eq!(c.value(0.), if shape == 1 { 1. } else { 0. });
        assert!((c.value(50.) - mid).abs() < 1e-6);
        assert_eq!(c.value(120.), 1.);
        if shape == 4 {
            assert!((c.value(25.) - 0.1464466).abs() < 1e-6);
        }
    }
}

#[test]
fn tolerant_metadata_and_strict_structure() {
    let mut bytes = bank(4, false);
    let meta = list(b"INFO", &[chunk(b"ICMT", b"1234")]);
    bytes.extend(&meta);
    let n = bytes.len() as u32 - 12;
    bytes[4..8].copy_from_slice(&n.to_le_bytes());
    assert!(Bank::parse(&bytes).is_ok());
    let offset = bytes.len() - meta.len() + 8;
    bytes[offset..offset + 4].copy_from_slice(b"wave");
    assert!(Bank::parse(&bytes).is_err());
    let data = segment();
    for n in 0..data.len() {
        assert!(Segment::parse(&data[..n]).is_err());
    }
    let mut invalid = data.clone();
    let pos = invalid.windows(4).position(|w| w == b"DMRF").unwrap();
    invalid[pos + 4..pos + 8].copy_from_slice(b"junk");
    assert!(Segment::parse(&invalid).is_err());
    let mut late = data;
    let pos = late.windows(4).position(|w| w == b"stmp").unwrap();
    late[pos + 8..pos + 12].copy_from_slice(&PPQ.to_le_bytes());
    let s = Segment::parse(&late)
        .unwrap()
        .prepare(1, &mut Files, &mut Choices::new(1))
        .unwrap();
    assert_eq!(s.notes().count(), 0);
}

#[test]
fn identical_playlist_across_block_sizes() {
    fn send<T: Send>() {}
    send::<Performance>();
    let run = |block| {
        let mut p = Performance::new(RATE, 48);
        let mut frames = vec![[0.; 2]; 66150];
        let mut messages = vec![];
        let mut notes = vec![];
        let mut queue = [take(0), take(1), take(0)].into_iter();
        for s in queue.clone() {
            notes.extend(s.notes().copied());
        }
        p.play(queue.next().unwrap(), 0);
        for b in frames.chunks_mut(block) {
            p.mix(b);
            while let Some(m) = p.notification() {
                messages.push(m);
                if m.kind == Kind::AlmostEnd {
                    if let Some(s) = queue.next() {
                        p.play(s, QUEUE);
                    }
                }
            }
        }
        assert_eq!(messages.iter().filter(|m| m.kind == Kind::End).count(), 3);
        (frames, notes, messages)
    };
    let a = run(64);
    for b in [441, 5000] {
        let other = run(b);
        assert!(a == other);
    }
}

#[test]
fn locked_parts_share_fresh_choices_on_each_repeat() {
    for mode in [0, 1] {
        let style = Style::parse(&style_parts(true, mode)).unwrap();
        let run = || {
            style.patterns[0]
                .prepare(1, &mut Files, &mut Choices::new(73))
                .unwrap()
        };
        let take = run();
        let notes = take.notes().collect::<Vec<_>>();
        assert_eq!(notes.len(), 32);
        assert!(take.notes().eq(run().notes()));
        let mut offsets = Vec::new();
        for (i, pair) in notes.chunks_exact(2).enumerate() {
            assert_eq!(pair[0].start, pair[1].start);
            assert_ne!(pair[0].channel, pair[1].channel);
            let at = pair[0].start - i as i64 * 768;
            offsets.push(at);
            if mode == 0 {
                assert_eq!(at, [180, 372][i % 2]);
            }
        }
        assert!(offsets.contains(&180) && offsets.contains(&372));
    }
}

#[test]
fn meter_track_and_late_invalid_events() {
    let mut header = [0; 24];
    header[4..8].copy_from_slice(&6144u32.to_le_bytes());
    let mut rows = vec![8, 0, 0, 0, 0, 0, 0, 0, 7, 4, 4, 0];
    rows.extend(6144u32.to_le_bytes());
    rows.extend([0; 4]);
    let track = form(b"DMTK", &[chunk(b"tims", &rows)]);
    let data = form(b"DMSG", &[chunk(b"segh", &header), list(b"trkl", &[track])]);
    let score = Segment::parse(&data)
        .unwrap()
        .prepare(1, &mut Files, &mut Choices::new(1))
        .unwrap();
    let mut p = Performance::new(1536, 48);
    p.play(score, 0);
    let next = p.play(silent(3), MEASURE);
    advance(&mut p, 5375);
    assert!(!p.is_playing(Which::Instance(next)));
    advance(&mut p, 1);
    assert!(p.is_playing(Which::Instance(next)));
}

#[test]
fn voice_limit_sustain_pitch_wheel_and_data_entry() {
    let mut p = Performance::new(RATE, 1);
    let first = take(0);
    let band = first
        .events
        .iter()
        .find_map(|(_, e)| match e {
            Event::Band(b) => Some(b),
            _ => None,
        })
        .unwrap();
    p.download(band);
    let set = |cc, to| {
        Event::Controller(
            5,
            Curve {
                cc,
                from: 0.,
                to,
                shape: 1,
                duration: 0,
                reset: None,
            },
        )
    };
    let short = Event::Note(Note {
        start: 0,
        duration: 10,
        key: 60,
        channel: 5,
        velocity: 127,
    });
    p.play(
        score(
            1,
            768,
            vec![
                (0, set(64, 127.)),
                (0, set(6, 24.)),
                (0, set(128, 12288.)),
                (0, short.clone()),
                (0, short),
                (50, set(64, 0.)),
            ],
        ),
        0,
    );
    assert_eq!(p.voice_count(), 1);
    // Half of a 24-semitone bend raises the loop step from two to four.
    assert_eq!(advance(&mut p, 500), vec![LEFT; 500]);
    advance(&mut p, 2000);
    assert_eq!(p.voice_count(), 0);
    p.unload(band);
    p.play(score(2, 768, vec![(0, tone(5))]), 0);
    assert_eq!(p.voice_count(), 0);
}

#[test]
fn simultaneous_style_tracks_keep_their_own_grooves() {
    struct TwoStyles;
    impl Loader for TwoStyles {
        fn collection(&mut self, _: &Reference) -> Result<Arc<Bank>> {
            panic!("there are no bands here")
        }
        fn style(&mut self, r: &Reference) -> Result<Arc<Style>> {
            let mut data = style_file();
            if r.file.as_deref() == Some("second") {
                let h = data.windows(4).position(|w| w == b"ptnh").unwrap() + 8;
                data[h + 4..h + 6].copy_from_slice(&[50, 50]);
                let p = data.windows(4).position(|w| w == b"prfc").unwrap() + 8;
                data[p + 16] = 6;
            }
            Ok(Arc::new(Style::parse(&data)?))
        }
    }
    let mut header = [0; 24];
    header[4..8].copy_from_slice(&PPQ.to_le_bytes());
    let mut tracks = vec![];
    for (group, file, groove) in [(1, "first", 31), (2, "second", 50)] {
        let mut h = [0; 32];
        h[20] = group;
        let mut cmd = [0; 16];
        cmd[0] = 12;
        cmd[12] = groove;
        let style = list(b"strf", &[chunk(b"stmp", &[0; 4]), reference(file)]);
        for item in [chunk(b"cmnd", &cmd), list(b"sttr", &[style])] {
            tracks.push(form(b"DMTK", &[chunk(b"trkh", &h), item]));
        }
    }
    let data = form(b"DMSG", &[chunk(b"segh", &header), list(b"trkl", &tracks)]);
    let take = Segment::parse(&data)
        .unwrap()
        .prepare(1, &mut TwoStyles, &mut Choices::new(1))
        .unwrap();
    assert_eq!(take.notes().map(|n| n.channel).collect::<Vec<_>>(), [5, 6]);
}

#[test]
fn tempo_track_inside_a_repeat() {
    let mut header = [0; 24];
    header[0] = 1;
    header[4..8].copy_from_slice(&PPQ.to_le_bytes());
    let mut tempi = 12u32.to_le_bytes().to_vec();
    for (at, bpm) in [(0u32, 120f64), (384, 60.), (768, f64::NAN)] {
        tempi.extend(at.to_le_bytes());
        tempi.extend(bpm.to_le_bytes());
    }
    let track = form(b"DMTK", &[chunk(b"tetr", &tempi)]);
    let data = form(b"DMSG", &[chunk(b"segh", &header), list(b"trkl", &[track])]);
    let take = Segment::parse(&data)
        .unwrap()
        .prepare(1, &mut Files, &mut Choices::new(1))
        .unwrap();
    let mut p = Performance::new(RATE, 48);
    p.play(take, 0);
    advance(&mut p, 33075);
    assert_eq!(p.tempo(), 120.);
    advance(&mut p, 33074);
    assert!(p.is_playing(Which::All));
    advance(&mut p, 1);
    assert!(!p.is_playing(Which::All));
}

fn resolved(id: u64, resolution: u32) -> Arc<Score> {
    Arc::new(Score {
        id,
        ticks: 6144,
        resolution,
        events: vec![],
    })
}
/// Kind, instance and frame of all notifications but ALMOSTEND.
fn heard(p: &mut Performance) -> Vec<(Kind, u64, u64)> {
    std::iter::from_fn(|| p.notification())
        .filter(|n| n.kind != Kind::AlmostEnd)
        .map(|n| (n.kind, n.instance, n.frame))
        .collect()
}

#[test]
fn stop_aborts_queued_and_waiting_starts_but_no_later_ones() {
    use Kind::*;
    for (flags, at) in [(0, 10), (DEFAULT, 192), (GRID, 192), (BEAT, 768)] {
        let mut p = Performance::new(1536, 48);
        let playing = p.play(silent(1), 0);
        advance(&mut p, 10);
        let motif = p.play(silent(2), SECONDARY | MEASURE);
        let queued = p.play(silent(3), QUEUE);
        let last = p.play(silent(4), QUEUE);
        p.stop(Which::All, flags);
        let later = p.play(silent(5), SECONDARY | BEAT);
        advance(&mut p, 13000);
        let mut expected = vec![(Start, playing, 0)];
        expected.extend([playing, motif, queued, last].map(|i| (Abort, i, at)));
        expected.extend([(Start, later, 768), (End, later, 6912)]);
        assert_eq!(heard(&mut p), expected, "{flags:#x}");
    }
    // One waiting segment or instance alone. The others keep their times.
    for by_segment in [true, false] {
        let mut p = Performance::new(1536, 48);
        let first = p.play(silent(1), 0);
        let second = p.play(silent(2), QUEUE);
        let third = p.play(silent(3), QUEUE);
        advance(&mut p, 10);
        p.stop(
            if by_segment {
                Which::Segment(2)
            } else {
                Which::Instance(second)
            },
            0,
        );
        advance(&mut p, 12289);
        assert_eq!(
            heard(&mut p),
            [
                (Start, first, 0),
                (Abort, second, 10),
                (End, first, 6144),
                (Start, third, 12288)
            ]
        );
    }
}

#[test]
fn stop_at_the_time_of_a_start_comes_first() {
    let mut p = Performance::new(1536, 48);
    p.play(silent(1), 0);
    advance(&mut p, 10);
    let old = p.play(silent(2), SECONDARY | BEAT);
    p.stop(Which::All, BEAT);
    let new = p.play(silent(3), BEAT);
    heard(&mut p);
    advance(&mut p, 1000);
    let heard = heard(&mut p);
    assert!(heard.contains(&(Kind::Abort, old, 768)));
    assert!(!heard.contains(&(Kind::Start, old, 768)));
    assert_eq!(heard.last(), Some(&(Kind::Start, new, 768)));
    // An aborted wait takes its pickups along.
    let mut p = Performance::new(1536, 48);
    p.download(&band(&[(5, 0x63, 127)]));
    p.play(score(1, 1536, vec![]), 0);
    p.play(score(2, 1536, vec![timed(-384, 768)]), QUEUE);
    advance(&mut p, 1200);
    assert_eq!(p.voice_count(), 1);
    p.stop(Which::Segment(2), 0);
    advance(&mut p, 40);
    assert_eq!(p.voice_count(), 0);
}

#[test]
fn queue_follows_the_earlier_of_end_and_stop() {
    // After a stop of all at the next beat: there, not at the segment's end.
    let mut p = Performance::new(1536, 48);
    let old = p.play(silent(1), 0);
    p.play(silent(2), QUEUE);
    advance(&mut p, 10);
    p.stop(Which::All, BEAT);
    let new = p.play(silent(3), QUEUE);
    heard(&mut p);
    advance(&mut p, 800);
    let events = heard(&mut p);
    assert_eq!(events[0], (Kind::Abort, old, 768));
    assert_eq!(events.last(), Some(&(Kind::Start, new, 768)));
    // A stop past the end changes nothing.
    let mut p = Performance::new(1536, 48);
    p.play(score(1, 700, vec![]), 0);
    p.stop(Which::All, BEAT);
    let new = p.play(silent(3), QUEUE);
    advance(&mut p, 700);
    assert_eq!(heard(&mut p).last(), Some(&(Kind::Start, new, 700)));
    // A short primary that waits ends the long one, the queue follows it.
    let mut p = Performance::new(1536, 48);
    p.play(silent(1), 0);
    p.play(score(2, 100, vec![]), BEAT);
    let new = p.play(silent(3), QUEUE);
    advance(&mut p, 900);
    assert_eq!(heard(&mut p).last(), Some(&(Kind::Start, new, 868)));
}

#[test]
fn default_stop_takes_the_resolution_of_the_stopped_segment() {
    let mut p = Performance::new(1536, 48);
    let primary = p.play(resolved(1, MEASURE), 0);
    let motif = p.play(resolved(2, BEAT), SECONDARY);
    let other = p.play(resolved(3, 0), SECONDARY);
    advance(&mut p, 10);
    heard(&mut p);
    p.stop(Which::Segment(3), DEFAULT);
    p.stop(Which::Instance(motif), DEFAULT);
    p.stop(Which::Segment(1), DEFAULT);
    advance(&mut p, 4000);
    assert_eq!(
        heard(&mut p),
        [(other, 10), (motif, 768), (primary, 3072)].map(|(i, at)| (Kind::Abort, i, at))
    );
}

#[test]
fn a_primary_aborts_the_waiting_starts_it_throws_out() {
    let mut p = Performance::new(1536, 48);
    let first = p.play(silent(1), 0);
    advance(&mut p, 10);
    heard(&mut p);
    let measure = p.play(silent(2), MEASURE);
    let queued = p.play(silent(3), QUEUE);
    let motif = p.play(silent(4), SECONDARY | MEASURE);
    let beat = p.play(silent(5), BEAT);
    // At once, not at the new one's start. A secondary stays.
    assert_eq!(
        heard(&mut p),
        [measure, queued].map(|i| (Kind::Abort, i, 10))
    );
    // One that starts earlier stays as well.
    let later = p.play(silent(6), MEASURE);
    assert_eq!(heard(&mut p), []);
    advance(&mut p, 3100);
    assert_eq!(
        heard(&mut p),
        [
            (Kind::Abort, first, 768),
            (Kind::Start, beat, 768),
            (Kind::Start, motif, 3072),
            (Kind::Abort, beat, 3072),
            (Kind::Start, later, 3072)
        ]
    );
}

#[test]
fn loops_that_do_not_fit_their_wave() {
    // Up, 0, down, 0, played at double speed. A loop of all is the reference.
    let render = |start: u32, len: u32| {
        let mut data = bank(4, false);
        let at = data.windows(4).position(|w| w == b"wsmp").unwrap() + 8;
        data[at + 28..at + 32].copy_from_slice(&start.to_le_bytes());
        data[at + 32..at + 36].copy_from_slice(&len.to_le_bytes());
        let Event::Note(n) = tone(5) else {
            unreachable!()
        };
        let bank = Bank::parse(&data).unwrap();
        let mut v = bank.voice(521, n, RATE, 1, 1000.).unwrap();
        let controls = |_| dls::Controls {
            pan: 0.,
            gain: 1.,
            wheel: 0.,
            bend: 0.,
            sustain: false,
        };
        let mut out = vec![[0f32; 2]; 64];
        v.render(0, 1000, controls, &mut out);
        out
    };
    let whole = render(0, 4);
    assert!(whole[40..].iter().any(|x| x[0] != 0.));
    for (start, len) in [(0, 8), (0, 100_000), (5, 1), (2000, 100)] {
        assert_eq!(render(start, len), whole, "{start}+{len}");
    }
    // Empty: the wave sounds once.
    for (start, len) in [(0, 0), (2, 0), (4, 4), (2, u32::MAX)] {
        let out = render(start, len);
        assert_eq!(out[..2], whole[..2], "{start}+{len}");
        assert!(out[2..].iter().all(|x| *x == [0.; 2]), "{start}+{len}");
    }
}

// Files for the findings of the comparison with Windows' DirectMusic.

fn band_file(entries: &[(u8, u8, u8)]) -> Vec<u8> {
    let entries = entries.iter().map(|&(channel, flags, volume)| {
        let mut b = [0; 36];
        b[..2].copy_from_slice(&[9, 2]);
        b[24] = channel;
        b[28] = flags;
        b[32..36].copy_from_slice(&[64, volume, 0, 0]);
        list(b"lbin", &[chunk(b"bins", &b), reference("bank")])
    });
    form(b"DMBD", &[list(b"lbil", &entries.collect::<Vec<_>>())])
}
fn band(entries: &[(u8, u8, u8)]) -> Download {
    let band = Band::parse(&band_file(entries)).unwrap();
    band.download(&mut Files).unwrap()
}
/// For the COM tests.
pub(crate) fn silent_band() -> Download {
    band(&[])
}
fn player() -> Performance {
    let mut p = Performance::new(RATE, 48);
    p.download(&band(&[(5, 0x63, 127)]));
    p
}
fn rows(size: u32, rows: &[Vec<u8>]) -> Vec<u8> {
    [size.to_le_bytes().to_vec(), rows.concat()].concat()
}
fn words(values: &[i32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
fn note(grid: i32, offset: i16, value: u16, mode: u8, ranges: [u8; 3]) -> Vec<u8> {
    let mut row = words(&[grid, -1, 96]);
    row.extend(offset.to_le_bytes());
    row.extend(value.to_le_bytes());
    row.push(100);
    row.extend(ranges);
    row.extend([0, mode]);
    row
}
/// A style of one-beat patterns for groove 1, each with a part on `channel`.
fn style(channel: u8, grids: u8, keys: [u8; 2], patterns: &[Vec<Vec<u8>>]) -> Vec<u8> {
    let mut items = vec![];
    for (i, notes) in patterns.iter().enumerate() {
        let mut header = [0; 154];
        header[..3].copy_from_slice(&[1, 4, grids]);
        header[4] = 1;
        header[132] = i as u8 + 1;
        header[148] = 1;
        header[151..153].copy_from_slice(&keys);
        let notes = chunk(b"note", &rows(22, notes));
        items.push(list(b"part", &[chunk(b"prth", &header), notes]));
        let mut prfc = [0; 22];
        prfc[0] = i as u8 + 1;
        prfc[16] = channel;
        let pref = list(b"pref", &[chunk(b"prfc", &prfc)]);
        let ptnh = chunk(b"ptnh", &[1, 4, grids, 0, 1, 1, 0, 0, 1, 0]);
        items.push(list(b"pttn", &[ptnh, pref]));
    }
    form(b"DMST", &items)
}
fn style_track(name: &str) -> Vec<u8> {
    let timed = list(b"strf", &[chunk(b"stmp", &[0; 4]), reference(name)]);
    list(b"sttr", &[timed])
}
fn band_track(at: i32, entries: &[(u8, u8, u8)]) -> Vec<u8> {
    let header = chunk(b"bdih", &at.to_le_bytes());
    let timed = list(b"lbnd", &[header, band_file(entries)]);
    form(b"DMBT", &[list(b"lbdl", &[timed])])
}
fn chord_track(chords: &[(i32, u8)]) -> Vec<u8> {
    let chords = chords.iter().map(|&(at, root)| {
        let mut data = 40u32.to_le_bytes().to_vec();
        data.resize(36, 0);
        data.extend(at.to_le_bytes());
        data.resize(44, 0);
        data.extend(words(&[1, 18, 0x891, 0xab5ab5, -1, 1]));
        data.extend([root, 0]);
        chunk(b"crdb", &data)
    });
    list(b"cord", &chords.collect::<Vec<_>>())
}
fn mute_track(mutes: &[[i32; 3]]) -> Vec<u8> {
    let mutes = mutes.iter().map(|m| words(m)).collect::<Vec<_>>();
    chunk(b"mute", &rows(12, &mutes))
}
fn segment_of(ticks: i32, tracks: &[(u8, Vec<u8>)]) -> Segment {
    let tracks = tracks.iter().map(|(groups, track)| {
        let mut h = [0; 32];
        h[20] = *groups;
        form(b"DMTK", &[chunk(b"trkh", &h), track.clone()])
    });
    let tracks = list(b"trkl", &tracks.collect::<Vec<_>>());
    let header = chunk(b"segh", &words(&[0, ticks, 0, 0, 0, 0]));
    Segment::parse(&form(b"DMSG", &[header, tracks])).unwrap()
}
struct Styles(Vec<(&'static str, Vec<u8>)>);
impl Loader for Styles {
    fn style(&mut self, r: &Reference) -> Result<Arc<Style>> {
        let found = self.0.iter().find(|s| r.file.as_deref() == Some(s.0));
        Ok(Arc::new(Style::parse(&found.unwrap().1)?))
    }
    fn collection(&mut self, r: &Reference) -> Result<Arc<Bank>> {
        Files.collection(r)
    }
}
const ALL_KEYS: [u8; 2] = [127, 0];

fn prepare(s: &Segment, style: Vec<u8>, seed: u32) -> Arc<Score> {
    let mut files = Styles(vec![("style", style)]);
    s.prepare(1, &mut files, &mut Choices::new(seed)).unwrap()
}
fn timed(start: i64, duration: u32) -> (i64, Event) {
    let Event::Note(n) = tone(5) else {
        unreachable!()
    };
    let n = Note {
        start,
        duration,
        ..n
    };
    (start, Event::Note(n))
}
fn sounds(p: &mut Performance, frames: usize) -> bool {
    advance(p, frames).iter().any(|x| *x != [0.; 2])
}

fn loudest(p: &mut Performance, frames: usize) -> f32 {
    let out = advance(p, frames);
    out.iter().fold(0., |peak, x| peak.max(x[0].abs()))
}

#[test]
fn band_entry_without_patch_keeps_the_instrument() {
    let mut p = player();
    // Volume alone, then no flag at all, then a new patch without a bank.
    p.download(&band(&[(5, 0x40, 32)]));
    p.play(score(1, 768, vec![timed(0, 96)]), 0);
    let quiet = advance(&mut p, 100)[0][0];
    assert!(quiet > 0. && quiet < 0.1, "{quiet}");
    p.download(&band(&[(5, 0, 0)]));
    p.play(score(1, 768, vec![timed(0, 96)]), 0);
    assert_eq!(p.voice_count(), 2);
}

#[test]
fn pickups_sound_before_a_queued_start() {
    let mut p = Performance::new(1536, 48);
    p.download(&band(&[(5, 0x63, 127)]));
    let old = p.play(score(1, 1536, vec![]), 0);
    let new = p.play(score(2, 1536, vec![timed(-384, 192)]), QUEUE);
    assert!(!sounds(&mut p, 1152));
    assert!(sounds(&mut p, 1));
    assert!(p.is_playing(Which::Instance(old)) && !p.is_playing(Which::Instance(new)));
    advance(&mut p, 191 + 32);
    assert_eq!(p.voice_count(), 0);
    // A start that is thrown out takes its pickups along.
    let mut p = Performance::new(1536, 48);
    p.download(&band(&[(5, 0x63, 127)]));
    p.play(score(1, 1536, vec![]), 0);
    p.play(score(2, 1536, vec![timed(-384, 768)]), QUEUE);
    advance(&mut p, 1200);
    assert_eq!(p.voice_count(), 1);
    p.play(silent(3), 0);
    advance(&mut p, 40);
    assert_eq!(p.voice_count(), 0);
}

#[test]
fn pickups_of_an_immediate_start_keep_their_end() {
    let mut p = Performance::new(1536, 48);
    p.download(&band(&[(5, 0x63, 127)]));
    let events = vec![timed(-768, 383), timed(-384, 484)];
    p.play(score(1, 1536, events), 0);
    assert_eq!(p.voice_count(), 1); // the first one is over
    assert!(loudest(&mut p, 100) > 0.45);
    advance(&mut p, 32);
    assert_eq!(p.voice_count(), 0);
}

#[test]
fn natural_end_keeps_notes_and_curves() {
    let curve = Curve {
        duration: 768,
        cc: 11,
        shape: 0,
        from: 0.,
        to: 127.,
        reset: Some((768, 0.)),
    };
    let events = vec![
        timed(0, 1536),
        (384, Event::Controller(5, curve)),
        timed(800, 384), // an offset past the end
    ];
    let mut p = Performance::new(1536, 48);
    p.download(&band(&[(5, 0x63, 127)]));
    p.play(score(1, 768, events.clone()), 0);
    advance(&mut p, 799);
    assert!(!p.is_playing(Which::All));
    assert_eq!(p.voice_count(), 1);
    advance(&mut p, 2);
    assert_eq!(p.voice_count(), 2); // the old note is fading
    advance(&mut p, 352);
    assert!(loudest(&mut p, 30) > 0.45); // the curve arrived
    // Stop and replacement do cut them.
    for replace in [false, true] {
        let mut p = Performance::new(1536, 48);
        p.download(&band(&[(5, 0x63, 127)]));
        p.play(score(1, 768, events.clone()), 0);
        advance(&mut p, 700);
        if replace {
            p.play(silent(2), 0);
        } else {
            p.stop(Which::All, 0);
        }
        advance(&mut p, 32);
        assert_eq!(p.voice_count(), 0);
        assert!(!sounds(&mut p, 500));
    }
}

#[test]
fn chord_mute_and_end_go_by_the_grid() {
    // Grid 0 played 12 ticks early, and grid 3 past the end of its beat.
    let notes = vec![
        note(0, -12, 0x5000, 14, [0; 3]),
        note(3, 200, 0x5000, 14, [0; 3]),
    ];
    let tracks = [
        (1, style_track("style")),
        (1, chord_track(&[(0, 12), (768, 14)])),
        (1, mute_track(&[[768, 5, 9], [1536, 5, -1]])),
    ];
    let take = prepare(
        &segment_of(2304, &tracks),
        style(5, 4, ALL_KEYS, &[notes]),
        1,
    );
    let notes = take.notes().map(|n| (n.start, n.key, n.channel));
    assert_eq!(
        notes.collect::<Vec<_>>(),
        [(-12, 60, 5), (756, 62, 9), (776, 60, 5), (1544, 62, 9)]
    );
}

#[test]
fn grid_length_is_cut_off_first() {
    let notes = [4, 5, 6].map(|g| note(g, 0, 60, 0, [0; 3])).to_vec();
    let s = segment_of(1536, &[(1, style_track("style"))]);
    let take = prepare(&s, style(5, 5, ALL_KEYS, &[notes]), 1);
    // A grid is 153 ticks, a beat still 768.
    let starts = take.notes().map(|n| n.start).collect::<Vec<_>>();
    assert_eq!(starts, [612, 768, 921, 1380]);
}

#[test]
fn chord_notes_stay_in_the_range_of_their_part() {
    let notes = vec![
        note(0, 0, 0x5100, 14, [0; 3]), // 64, and 62 is the highest
        note(1, 0, 0x5000, 14, [0; 3]),
        note(2, 0, 64, 0, [0; 3]), // fixed keys are not touched
    ];
    let s = segment_of(768, &[(1, style_track("style"))]);
    for (keys, expected) in [([62, 40], [52, 60, 64]), ([0, 0], [64, 60, 64])] {
        let take = prepare(&s, style(5, 4, keys, &[notes.clone()]), 1);
        let keys = take.notes().map(|n| n.key).collect::<Vec<_>>();
        assert_eq!(keys, expected);
    }
}

#[test]
fn track_groups_are_bit_masks() {
    // Two styles share one chord track. Only the first is muted.
    let tracks = [
        (3, chord_track(&[(0, 14)])),
        (1, style_track("first")),
        (2, style_track("second")),
        (1, mute_track(&[[0, 5, -1]])),
    ];
    let part = |channel| {
        let notes = [5, 6].map(|k| note(0, 0, k << 12, 14, [0; 3])).to_vec();
        style(channel, 4, ALL_KEYS, &[notes])
    };
    let run = |second| {
        let mut files = Styles(vec![("first", part(5)), ("second", part(second))]);
        let take = segment_of(768, &tracks)
            .prepare(1, &mut files, &mut Choices::new(1))
            .unwrap();
        take.notes().map(|n| (n.channel, n.key)).collect::<Vec<_>>()
    };
    assert_eq!(run(5), [(5, 62), (5, 74)]);
    assert_eq!(run(6), [(6, 62), (6, 74)]);
}

#[test]
fn matching_patterns_are_chosen_at_random_per_pass() {
    let patterns = [60, 61, 62].map(|key| vec![note(0, 0, key, 0, [0; 3])]);
    let s = segment_of(768 * 60, &[(1, style_track("style"))]);
    let run = |seed| prepare(&s, style(5, 4, ALL_KEYS, &patterns), seed);
    let keys = run(7).notes().map(|n| n.key).collect::<Vec<_>>();
    assert_eq!(keys.len(), 60);
    for key in 60..63 {
        assert!(keys.iter().filter(|&&k| k == key).count() > 5);
    }
    assert!(run(7).notes().eq(run(7).notes()));
    assert!(!run(7).notes().eq(run(8).notes()));
}

#[test]
fn random_ranges() {
    for (byte, width) in [
        (0, 0),
        (190, 190),
        (191, 195),
        (212, 300),
        (213, 310),
        (232, 500),
        (233, 550),
        (242, 1000), // the only measured one above 190
        (255, 1650),
    ] {
        assert_eq!(random_width(byte), width);
    }
    let mut c = Choices::new(5);
    for (byte, low, high) in [(11, -5, 5), (10, -5, 4), (242, -500, 499), (0, 0, 0)] {
        let all = (0..50_000).map(|_| c.jitter(byte)).collect::<Vec<_>>();
        assert_eq!(all.iter().min(), Some(&low));
        assert_eq!(all.iter().max(), Some(&high));
    }
}

#[test]
fn muted_channels_get_no_band_entry() {
    let tracks = [
        (
            1,
            band_track(-1, &[(5, 0x63, 127), (6, 0x63, 127), (7, 0x63, 127)]),
        ),
        (1, mute_track(&[[0, 5, -1], [0, 6, 8]])),
    ];
    let take = prepare(&segment_of(768, &tracks), vec![], 1);
    let mut p = Performance::new(RATE, 48);
    p.play(take, 0);
    for (channel, voices) in [(5, 0), (6, 0), (7, 1), (8, 2)] {
        p.play(score(2, 768, vec![(0, tone(channel))]), SECONDARY);
        assert_eq!(p.voice_count(), voices, "channel {channel}");
    }
}

#[test]
fn pan_law() {
    // Measured with Windows' synthesizer at volume 64 and full velocity, in
    // dB against the middle, which is at -8.86.
    for (pan, left, right) in [
        (0, 2.95, -22.1),
        (8, 2.75, -9.05),
        (32, 1.75, -2.95),
        (64, 0., 0.),
        (96, -3.15, 1.75),
        (127, -22.1, 2.95),
    ] {
        let level = |volume| {
            let mut data = band_file(&[(5, 0x63, volume)]);
            let at = data.windows(4).position(|w| w == b"bins").unwrap() + 8;
            data[at + 32] = pan;
            let band = Band::parse(&data).unwrap().download(&mut Files).unwrap();
            let mut p = Performance::new(RATE, 48);
            p.download(&band);
            p.play(score(1, 768, vec![(0, tone(5))]), 0);
            advance(&mut p, 1)[0].map(|x| 20. * (x / 0.5).log10())
        };
        let quiet = level(64);
        assert!((quiet[0] + 8.86 - left).abs() < 0.11, "{pan}: {quiet:?}");
        assert!((quiet[1] + 8.86 - right).abs() < 0.11, "{pan}: {quiet:?}");
        // Each side stops at 0 dB.
        let loud = level(127);
        assert!(loud[0] <= 0. && loud[1] <= 0. && loud[0].max(loud[1]) == 0.);
        assert!((loud[0].min(loud[1]) - (quiet[0].min(quiet[1]) + 11.9).min(0.)).abs() < 0.1);
    }
}

#[test]
fn same_key_replaces_the_old_note_unless_the_region_overlaps() {
    let mut data = bank(4, false);
    let synth = Bank::parse(&data).unwrap();
    let at = data.windows(4).position(|w| w == b"rgnh").unwrap() + 8;
    data[at + 8] = 1;
    let layered = Bank::parse(&data).unwrap();
    let Event::Note(n) = tone(5) else {
        unreachable!()
    };
    let other = Note { channel: 6, ..n };
    let voice = |b: &Bank, n| b.voice(521, n, RATE, 1, 9000.).unwrap();
    assert!(voice(&synth, n).replaces(&voice(&synth, n)));
    assert!(!voice(&synth, n).replaces(&voice(&synth, other)));
    assert!(!voice(&layered, n).replaces(&voice(&synth, n)));

    // The old one fades over 20 ms, even on a held pedal.
    let mut p = player();
    p.play(score(1, 3072, vec![timed(0, 3072), timed(512, 384)]), 0);
    advance(&mut p, 14700);
    assert_eq!(p.voice_count(), 2);
    let both = advance(&mut p, 1000);
    assert!(both[0][0].abs() > 0.99);
    assert!((both[441][0].abs() - 0.75).abs() < 0.001);
    assert_eq!(p.voice_count(), 1);
    // And the new one's end leaves silence.
    advance(&mut p, 11025);
    assert_eq!(p.voice_count(), 0);
}

#[test]
fn jump_during_a_curve_does_not_end_it() {
    let curve = |duration, from, to| {
        let c = Curve {
            duration,
            cc: 11,
            shape: 0,
            from,
            to,
            reset: None,
        };
        Event::Controller(5, c)
    };
    // As in AMBIENTA1: a level curve, a jump to zero within, and the
    // curve's end value after that.
    let events = vec![
        timed(0, 3072),
        (0, curve(384, 127., 127.)),
        (192, curve(0, 107., 0.)),
    ];
    let mut p = player();
    p.play(score(1, 3072, events), 0);
    let out = advance(&mut p, 11200);
    assert_eq!(out[5000][0].abs(), 0.5);
    assert_eq!(out[5600], [0.; 2]);
    assert_eq!(out[11000], [0.; 2]);
    assert_eq!(out[11100][0].abs(), 0.5);
}

#[test]
fn negative_curve_durations_and_values() {
    let mut row = words(&[0, -52, 0, 5]);
    row.extend([0; 2]);
    row.extend((-9420i16).to_le_bytes());
    row.extend(100i16.to_le_bytes());
    row.extend([0, 0, 4, 4, 11, 0]);
    let track = list(b"seqt", &[chunk(b"curl", &rows(28, &[row]))]);
    let take = prepare(&segment_of(768, &[(1, track)]), vec![], 1);
    let Some((0, Event::Controller(5, c))) = take.events.first() else {
        panic!("no curve")
    };
    assert_eq!((c.duration, c.from, c.value(0.)), (0, -9420., 100.));
}

#[test]
fn control_steps_do_not_depend_on_blocks() {
    let curve = Curve {
        duration: 700,
        cc: 11,
        shape: 4,
        from: 0.,
        to: 127.,
        reset: None,
    };
    let bend = Curve {
        cc: 128,
        from: 0.,
        to: 16383.,
        ..curve
    };
    let events = vec![
        (0, Event::Controller(5, curve)),
        timed(0, 301),
        (100, Event::Controller(5, bend)),
        (150, Event::Tempo(133.7)),
        timed(200, 1000),
        timed(701, 50),
    ];
    let run = |block| {
        let mut p = player();
        p.play(score(1, 768, events.clone()), 0);
        let mut out = vec![[0.; 2]; 40000];
        out.chunks_mut(block).for_each(|b| p.mix(b));
        out
    };
    let whole = run(40000);
    for block in [1, 31, 32, 441] {
        assert!(run(block) == whole, "{block}");
    }
    // A volume curve has no steps that can be heard.
    let steps = whole[..4000].iter().step_by(4);
    let steps = steps.map(|x| x[0].abs()).collect::<Vec<_>>();
    assert!(steps.windows(2).all(|w| (w[1] - w[0]).abs() < 0.02));
}
