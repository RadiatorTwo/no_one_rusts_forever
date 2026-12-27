# DirectMusic in LithTech

This is the contract for the COM and mixer work in part 2. Unmarked game facts come from static analysis or the player's US disc. **[W]** means observed in current Windows DLLs, which may differ from DirectX 7. **[H]** identifies hypotheses or implementation choices awaiting comparison. The Rust sequencer is in `crates/win32/src/dmusic`. The game calls it through the COM objects in `crates/win32/src/platform/dmusic.rs`: seen in one run, the menu's playlist; the rest is not verified (PLAN.md, state section).

## Game side

* `CLTDirectMusicMgr` in lithtech.exe has constructor 0x43f5b0, vtable 0x49f4f4 and global 0x4b0a58. The worker at 0x43f280 waits up to 100 ms for the performance notification event.
* The port starts with 64 voices, 64 channels and 44,100 Hz. The control files request 48 voices, 22,050 Hz and 32, 256 or 320 channels. Keep performance channel numbers wide. Master volume (`GUID_PerfMasterVolume`) is a signed long in hundredths of a dB. The engine's Pause and UnPause do nothing.
* Music comes from `MUSIC/<theme>/` in `Data/NOLF2.REZ` on CD 2. AMBUSH, BADEDUM, BADGUY, NOLFORCH and NOLFTHEME each have a theme-named TXT control file with STYLE, BAND, INTENSITY, TRANSITION and MOTIF commands. Use the data track. The separate CD audio tracks are unrelated to playback.
* At level load the manager downloads style bands, calls Band.CreateSegment and plays those segments with 0x80. The BAND entries supply the non-GM instruments. Preserve patch, volume, pan and tempo across segment boundaries. 218 segments have no band and five inherit tempo. Nine AMBUSH segments use General MIDI instruments with no collection on disc. Those instruments stay silent.

### Performance calls

The start parameter is zero in PlaySegment and Stop. A primary replaces the previous primary at the requested boundary. A secondary can coexist with it. For a deferred stop capture only instances playing at the time of the request. Both the segment and state may be null.

| Flags | Meaning |
| --- | --- |
| 0 | Immediate |
| 0x80 | Secondary, including motifs and band segments |
| 0x100 | Queue after the current primary |
| 0x200 | CONTROL, also seen as 0x280 |
| 0x800 | Grid |
| 0x1000 | Beat |
| 0x2000 | Measure |
| 0x4000 | Default resolution |

Use `GUID_NOTIFICATION_SEGMENT` (D2AC2899-B39B-11D1-8704-00600893B1BD). START is 0, SEGEND 1, ALMOSTEND 2 and ABORT 4. SEGEND releases a secondary or motif state. ALMOSTEND requests the next segment. Without it the playlist stops. The game does **not** check the sender, so a motif or band notification can advance the list too. [W] dmime.dll at 0x1001dba4 sends ALMOSTEND when the last part has been queued. [H] Allow approximately one second of lead time.

The menu starts Silence immediately, stops all with 0x4000 and plays MedIntro with 0x4000. Each ALMOSTEND then queues one entry. The repeating order is Med1, Med2, Med1, Med2, Med3, Med4, Med5, Med6, Med7, Med1, Med2, Med1, Med2toEnd, Med7.

## Rust interface for part 2

1. Parse bytes with `Segment::parse`, `Style::parse`, `Band::parse` or `Bank::parse` (DLS). Supply a `Loader` for external style and collection references. It receives the optional filename and GUID. Cache those objects on the loader side. Pattern part GUIDs are local to the style.
2. Keep a seeded `Choices` stream. Call `Segment::prepare` or `style.motif(name)` followed by `Pattern::prepare` for each new take, passing the stable segment ID. Reusing an existing `Arc<Score>` reuses its choices. Preparation resolves dependencies and expands timed events, including pattern repetitions, outside the audio callback. `Band::download` resolves a band. Use the resulting handle with `Performance::download` for direct application or `Download::segment` for a timed change, and retain it for `unload`.
3. Give the audio thread ownership of a `Performance::new(output_rate, voices)`. It is Send. Submit short commands with prepared scores from game threads and return the instance ID from `play`. Keep the corresponding COM state alive through notification delivery. Use `Which` to select all, a segment ID or an instance ID for `stop` and `is_playing`. A queued start becomes playing at its boundary.
4. `mix` adds stereo floats to the destination and advances only by the supplied frames. It has no internal lock, parser or loader. Drain `notification()` into the COM queue and signal the event. Keep COM calls and loader I/O outside the mix callback. Thread handoff and event handles belong to part 2. Keep a cache reference to shared assets to avoid final deallocation on the audio thread. The mixer can still allocate for new channels, voices and messages.

## Timing, notes and compatibility

* The clock uses 768 ticks per quarter. [H] Start at 120 BPM in 4/4 with four grids per beat. Use the segment resolution for DEFAULT, immediate if zero. Explicit boundaries choose the next division of the active meter. QUEUE appends to the primary chain. Reevaluate the ALMOSTEND threshold at the current tempo. Short segments may signal at start, including the one-tick band segments. CONTROL has no separate behavior yet.
* Ignore events at or beyond the exclusive segment end. Handle multiple tempo, groove, band, mute, style and meter events. The 141 `tims` tracks include six real changes. There are 77 segments with tempo changes, 72 with mute, 33 with groove changes and two with full-length repeats. Both repeated files have repeat count ten. The 7/4 meter occurs in AMBUSH. Separate style, chord and groove tracks by track group. DRIVE2SEVEN uses two concurrent groups. [H] Mute remaps future events within an instance. Already sounding voices finish normally. Meter and tempo share one clock. Partial loops, infinite repeats and nonzero play starts remain unsupported.
* [W] In mode 14, key equals 12 times octave plus chord root minus 12 plus the interval from the root. Default root 12, chord 0x891, scale 0xab5ab5. Scale offsets 9 through 15 are negative steps, unused on this disc. Mode 16 inherits the part mode. Mode 0 is fixed pitch. The 73 chord-track segments comprise 45 AMBUSH, 27 NOLFTHEME and one BADEDUM. [H] Use the first subchord (the observed part references use level zero), extending missing chord degrees in scale thirds. Pickups before tick zero start there with their original note-off time.
* 352 segments use variations. [H] Choose the first matching plain pattern, then a sequential or pseudorandom enabled slot per part per pattern pass. Equal nonzero lock IDs share the choice index. Random ranges in 62 AMBUSH segments use centered uniform offsets in ticks or velocity units. Exact distributions, harmonic variation filtering and Windows random sequences remain unverified. AMBUSH also uses twelve band changes and nine style changes by segment count.
* Pitch bend occurs in 106 segments, CC1 in 121, CC64 in nine, CC6 in seven. CC7 and CC11 control volume and expression. Aftertouch in 59 segments is ignored. [H] Pitch wheel center is 8192. CC6 sets bend range in semitones, initially two. CC1 scales DLS wheel routes. CC64 holds from 64 upward. Reset-enabled curves restore their reset value at instance termination within their reset window. Besides instant, linear and half-cosine interpolation, 146 segments need exponential or logarithmic curves. [H] Use normalized base-100 exponentiation and its inverse. Exact Windows curve tables remain unverified.
* Nine DLS files have oversized trailing INFO metadata relative to the declared RIFF extent. Discard that list only. Missing patches, regions and channels silence the affected note. DLS supports mono 16-bit samples, pool cues, looping, articulation, modulation and the extra EG2 pitch and key-dependent decay connections in THERAMIN and CLARINET. Eighteen regions use exclusive groups. [H] Choke on equal channel, patch and nonzero group. Steal the oldest voice at the cap. Release voices on segment termination, so release tails may sound after a primary join. Envelope shape, voice priority, modulation depth and final mix gain have no reference-audio comparison. Reverb remains open.

## Reproducing the checks

Run these commands from the workspace with the player's CD 2 data image in place of `<image>`.

```text
cargo build --release -p tools
target/release/rtools dmusic <image> --check
target/release/rtools dmusic <image> --playlist Silence,MedIntro,Med1,Med2,Med1,Med2,Med3
target/release/rtools dmusic <image> --segment MUSIC/NOLFORCH/TENSION.SGT --variation 1 --events
```

The check loads control-file bands in order and starts each segment on a fresh performance at 44,100 Hz with 48 voices and seed 1. Audible means at least one nonzero sample. A load or mix failure prints the path and first error. The benchmark finds the highest rolling mean active voice count sampled every 441 frames over one second. On Windows it averages thread kernel plus user time over 64 replays of that second, excluding loading, seeking and snapshot copies.

The original one-pass renderer's first errors were unsupported tims (87), cord (73), multiple or nonzero-time events (60), mute (42), missing segment band (23), style changes (18), curves (17), short DLS chunks (15), missing channels (10), band changes (6), missing tempo (5), missing regions (3) and random ranges (2).

| Theme | Before audible | Silent | Failed | After audible | Silent | Failed |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| AMBUSH | 0 | 0 | 74 | 72 | 2 | 0 |
| BADEDUM | 19 | 1 | 86 | 105 | 1 | 0 |
| BADGUY | 0 | 0 | 135 | 134 | 1 | 0 |
| NOLFORCH | 3 | 2 | 17 | 20 | 2 | 0 |
| NOLFTHEME | 1 | 1 | 49 | 50 | 1 | 0 |
| Total | 23 | 4 | 361 | 381 | 7 | 0 |

In the release run the densest window was BADGUY/CRAZEDB1.SGT starting at frame 98,343 with 47.36 mean active voices. One second cost 104.004 ms of thread CPU (105.181 ms elapsed). This is a measurement on the development machine, including the cost of the sequencer.

The finite playlist uses the NOLFTHEME bands, treats setup notifications separately and queues each specified successor on the preceding primary's ALMOSTEND. The game itself has the broader notification behavior described above. For this immediate sequence of calls, Silence and MedIntro both have zero default resolution, so Silence starts and aborts at frame zero. No game-thread delay was simulated. The following intervals are half-open. Each end and the next start were logged at the same frame. Peaks and RMS are measured over both channels.

| Entry | Frames | Mix peak | Mix RMS | WAV peak | WAV RMS |
| --- | --- | ---: | ---: | ---: | ---: |
| Silence | 0–0 | — | — | — | — |
| MedIntro | 0–235200 | .721588 | .089001 | .684875 | .084474 |
| Med1 | 235200–548800 | .488416 | .091225 | .463562 | .086584 |
| Med2 | 548800–862400 | .571895 | .089884 | .542816 | .085311 |
| Med1 | 862400–1176000 | .585768 | .091841 | .555969 | .087169 |
| Med2 | 1176000–1489600 | .571895 | .089884 | .542816 | .085311 |
| Med3 | 1489600–1803200 | .948210 | .135193 | .899963 | .128316 |

`target/playlist.wav` has 1,803,200 stereo 16-bit frames (40.888889 seconds). The pre-gain peak and RMS were .948210 and .099680. One gain of .949157 produced a PCM peak of .899963 and RMS of .094609, measured by reading back the file and dividing by 32768. This checks scheduling and sample levels. Listening comparisons and in-game playback remain open.

## Compared with real DirectMusic (2026-12-26)

A reviewer played all 388 segments through the 32-bit DirectMusic of Windows 11 (10.0.26100,
which may differ from DirectX 7's) and logged 49,891 notes. Of 46,544 notes without random
ranges, 501 did not match ours.

NOT YET CORRECTED (line numbers as of 21:40):

1. `performance.rs` stop ignores queued and waiting segments. Real DirectMusic aborts them too
   (Stop all with 0, 0x4000, 0x800, 0x1000; a segment or state that waits is aborted at once),
   and not starts requested after the Stop.
2. QUEUE must use the earlier of end and scheduled stop.
3. A band entry without the PATCH flag (dwFlags & 1) keeps the channel's instrument. Ours sets
   patch 0 and no bank: 55 of 76 BADGUY segments on channels 228-237 after AMBIENTBRIDGE1.
4. Pickup notes (712 in 156 segments) sound before the boundary while the previous segment
   plays. Ours drops or squashes them (`style.rs` 471, 493).
5. At a natural end notes keep their full length. Only Stop and replacement cut them (358
   notes in 139 segments).
6. Chord, end cutoff and mute go by the grid time without the note's offset (`style.rs` 474,
   492).
7. Curves: exponential is `1 - log10(10 - 9x)`, logarithmic `log10(1 + 9x)` (`mod.rs` 120; the
   test `shapes_hold_endpoints` fixes the wrong values).
8. Pan: `sqrt(p/127)` right, `sqrt((127-p)/127)` left, floor near -25 dB. Real is 6 dB louder
   and clips each voice at 0 dB (`dls.rs` 419).
9. Track groups are bit masks (`style.rs` 570; SEVENCIND).
10. Of several matching patterns one is chosen at random (`style.rs` 370; SNEAK1, SWINGB3).
11. Random range bytes above 190: 191-212: `190 + 5(n-190)`; 213-232: `300 + 10(n-212)`;
    above: `500 + 50(n-232)`. Only byte 242 is measured (`mod.rs` 79).
12. Grid time: `g/gpb*beat + g%gpb*(beat/gpb)`, grid length cut off first (`style.rs` 234).
13. A release without a time fades over about 20 ms (`dls.rs` 362).
14. The same key on a channel replaces the old note unless region option bit 0 is set
    (`dls.rs` 328).
15. Stop with DEFAULT takes the stopped segment's own resolution.
16. Muted channels get no patch and no volume.
17. Pending segments thrown out by a new primary get an Abort.
18. 104 ms CPU per second for the densest segment: evaluate the controls about every 32
    samples.

Confirmed:

- ALMOSTEND 0.90 to 0.99 s before the end.
- Band segments send ALMOSTEND at once, before START, then END a tick later. Motifs send all
  three.
- A non-queued primary aborts queued and later waiting segments.
- QUEUE with nothing playing starts at once.
- Variations are drawn anew at each pass; sequential ones start from 0 at each play.
- Sine and linear curves, the square law of velocity, CC7 and CC11.
- Block size does not matter. No drift in 33 minutes. No panic on about 27,000 damaged files.

With 4, 6 and 12 corrected in a private copy (`target/dmusic_ref/harness/engfix/style.rs`),
BADEDUM, BADGUY, NOLFORCH and NOLFTHEME match in all 32,534 notes. That is the target.

Not checked: reverb (missing in ours), voice stealing, pitch envelope, listening.

The comparison's programs and logs are in `target/dmusic_ref` (git-ignored, with extracted
music: never commit).
