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
        assert_eq!(frames[first], [0.5, 0.]);
        assert_eq!(frames[first + 1], [-0.5, 0.]);
        assert_eq!(frames[first + 100], [0.5, 0.]);
        assert_eq!(frames[first + 5600], [0., 0.]);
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
    let c = dls::Controls {
        pan: 0.,
        gain: 1.,
        wheel: 0.,
        bend: 0.,
        sustain: false,
    };
    let mut frames = vec![[0.; 2]; 8000];
    for (i, f) in frames.iter_mut().enumerate() {
        if !v.sample(&c, i as f64, f) {
            break;
        }
    }
    assert_eq!(frames[0][0], 0.);
    assert!((frames[1378][0] - 0.25).abs() < 0.001);
    assert_eq!(frames[3000][0], 0.5);
    assert_eq!(frames[4000][0], 0.5);
    assert!(frames[4500][0] > 0. && frames[4500][0] < 0.5);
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
    assert_eq!(out[0], [0.5, 0.]);
    // The 5 Hz LFO reaches its first maximum at 50 ms.
    assert!((out[2205][0].abs() - 0.5 * 10f32.powf(-0.6)).abs() < 1e-5);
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
fn tempo_inheritance_band_mute_and_master() {
    let mut p = Performance::new(RATE, 48);
    p.play(take(0), 0);
    advance(&mut p, 22050);
    p.set_master_volume(-2000);
    p.play(
        score(2, 768, vec![(0, tone(5)), (384, Event::Tempo(60.))]),
        0,
    );
    assert_eq!(advance(&mut p, 1)[0], [0.05, 0.]);
    advance(&mut p, 33073);
    assert!(p.is_playing(Which::Segment(2)));
    advance(&mut p, 1);
    assert!(!p.is_playing(Which::All));
    p.play(
        score(
            3,
            768,
            vec![(0, Event::Map(5, u32::MAX)), (0, tone(5)), (0, tone(10))],
        ),
        0,
    );
    assert_eq!(p.tempo(), 60.);
    assert_eq!(advance(&mut p, 44100), vec![[0.; 2]; 44100]);
    assert!(!p.is_playing(Which::All));
}

#[test]
fn shapes_hold_endpoints() {
    for (shape, mid) in [
        (0, 0.5),
        (1, 1.),
        (2, 9. / 99.),
        (3, 50.5f32.log10() / 2.),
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
    assert!(Bank::parse(&bank(5, false)).is_err());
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
    assert_eq!(advance(&mut p, 500), vec![[0.5, 0.]; 500]);
    advance(&mut p, 1000);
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
