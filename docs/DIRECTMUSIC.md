# DirectMusic in LithTech

This describes how the game uses DirectMusic and how the port plays it. Unmarked game facts come from static analysis or the player's US disc. **[W]** means observed in current Windows DLLs, which may differ from DirectX 7. **[H]** identifies hypotheses or implementation choices awaiting comparison. The Rust sequencer is in `crates/win32/src/dmusic`. The game calls it through the COM objects in `crates/win32/src/platform/dmusic.rs`. What was checked in the game is in PLAN.md, "Worked through", item 2.

## Game side

* `CLTDirectMusicMgr` in lithtech.exe has constructor 0x43f5b0, vtable 0x49f4f4 and global 0x4b0a58. The worker at 0x43f280 waits up to 100 ms for the performance notification event.
* The port starts with 64 voices, 64 channels and 44,100 Hz. The control files request 48 voices, 22,050 Hz and 32, 256 or 320 channels. Keep performance channel numbers wide. `"DisableMusic" "1"` in autoexec.cfg switches the music off. `"MusicEnable" "0"` does not: the game overwrites it with 1. Master volume (`GUID_PerfMasterVolume`) is a signed long in hundredths of a dB. The engine's Pause and UnPause do nothing. At the exit it calls CloseDown first and only then destroys its loader (0x4436c0), which holds one reference to every segment and style it loaded. So many objects remain at CloseDown, and none after it.
* Music comes from `MUSIC/<theme>/` in `Data/NOLF2.REZ` on CD 2. AMBUSH, BADEDUM, BADGUY, NOLFORCH and NOLFTHEME each have a theme-named TXT control file with STYLE, BAND, INTENSITY, TRANSITION and MOTIF commands. Use the data track. The separate CD audio tracks are unrelated to playback.
* At level load the manager downloads style bands, calls Band.CreateSegment and plays those segments with 0x80. The BAND entries supply the non-GM instruments. Preserve patch, volume, pan and tempo across segment boundaries. 218 segments have no band and five inherit tempo. Nine AMBUSH segments use General MIDI instruments with no collection on disc. Those instruments stay silent.

### Performance calls

The start parameter is zero in PlaySegment and Stop. A primary replaces the previous primary at the requested boundary. A secondary can coexist with it. For a deferred stop capture only the instances that play or wait at the time of the request. Both the segment and state may be null.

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

## Rust interface

1. Parse bytes with `Segment::parse`, `Style::parse`, `Band::parse` or `Bank::parse` (DLS). Supply a `Loader` for external style and collection references. It receives the optional filename and GUID. Cache those objects on the loader side. Pattern part GUIDs are local to the style.
2. Keep a seeded `Choices` stream. Call `Segment::prepare` or `style.motif(name)` followed by `Pattern::prepare` for each new take, passing the stable segment ID. Reusing an existing `Arc<Score>` reuses its choices. Preparation resolves dependencies and expands timed events, including pattern repetitions, outside the audio callback. `Band::download` resolves a band. Use the resulting handle with `Performance::download` for direct application or `Download::segment` for a timed change, and retain it for `unload`.
3. Give the audio thread ownership of a `Performance::new(output_rate, voices)`. It is Send. Submit short commands with prepared scores from game threads and return the instance ID from `play`. Keep the corresponding COM state alive through notification delivery. Use `Which` to select all, a segment ID or an instance ID for `stop` and `is_playing`. A queued start becomes playing at its boundary.
4. `mix` adds stereo floats to the destination and advances only by the supplied frames. It has no internal lock, parser or loader. Drain `notification()` into the COM queue and signal the event. Keep COM calls and loader I/O outside the mix callback. Thread handoff and event handles belong to `platform/dmusic.rs`. Keep a cache reference to shared assets to avoid final deallocation on the audio thread. The mixer can still allocate for new channels, voices and messages.

## Timing, notes and compatibility

* The clock uses 768 ticks per quarter. [H] Start at 120 BPM in 4/4 with four grids per beat. Use the segment resolution for DEFAULT, immediate if zero. Explicit boundaries choose the next division of the active meter. QUEUE appends to the primary chain: at the end of its last primary, or at the time it is stopped if that is earlier. Stop takes playing, queued and waiting instances, each aborted at the requested boundary, and none that is requested later. Reevaluate the ALMOSTEND threshold at the current tempo. Short segments may signal at start, including the one-tick band segments. CONTROL has no separate behavior yet.
* Ignore events whose grid time is at or beyond the exclusive segment end. Chords and mutes go by the grid time too, the note's offset only moves the sound. Handle multiple tempo, groove, band, mute, style and meter events. The 141 `tims` tracks include six real changes. There are 77 segments with tempo changes, 72 with mute, 33 with groove changes and two with full-length repeats. Both repeated files have repeat count ten. The 7/4 meter occurs in AMBUSH. Track groups are bit masks: a style track takes the first groove, chord and mute track that shares a bit with it. DRIVE2SEVEN uses two concurrent groups, SEVENCIND one chord track for two styles. Mutes are resolved in `prepare`, for band entries as well. Meter and tempo share one clock. Partial loops, infinite repeats and nonzero play starts remain unsupported.
* [W] In mode 14, key equals 12 times octave plus chord root minus 12 plus the interval from the root. Default root 12, chord 0x891, scale 0xab5ab5. Scale offsets 9 through 15 are negative steps, unused on this disc. Mode 16 inherits the part mode. Mode 0 is fixed pitch. The 73 chord-track segments comprise 45 AMBUSH, 27 NOLFTHEME and one BADEDUM. [H] Use the first subchord (the observed part references use level zero), extending missing chord degrees in scale thirds. [W] Pickups before tick zero sound before the boundary. With an immediate start they sound at once and keep their original note-off time. [W] A chord note above the part's highest key (`prth` byte 151, lowest in 152) moves down by octaves. Moving up from below the lowest is [H].
* 352 segments use variations. [W] Choose one of the matching plain patterns at random for each pass, then a sequential or pseudorandom enabled slot per part per pattern pass. Equal nonzero lock IDs share the choice index. [W] Random ranges in 62 AMBUSH segments add `rand % width - width / 2` in ticks or velocity units. Bytes above 190 stand for larger widths, only 242 (1000) is measured. Harmonic variation filtering and Windows random sequences remain unverified. AMBUSH also uses twelve band changes and nine style changes by segment count.
* Pitch bend occurs in 106 segments, CC1 in 121, CC64 in nine, CC6 in seven. CC7 and CC11 control volume and expression. Aftertouch in 59 segments is ignored. [H] Pitch wheel center is 8192. CC6 sets bend range in semitones, initially two. CC1 scales DLS wheel routes. CC64 holds from 64 upward. Reset-enabled curves restore their reset value when the instance is stopped or replaced within their reset window. [W] At a natural end curves and notes run on to their own end. Besides instant, linear and half-cosine interpolation, 146 segments need exponential, `1 - log10(10 - 9x)`, or logarithmic curves, `log10(1 + 9x)`. [W] A negative duration jumps to the end value. A running curve on the same controller continues beneath it and sends its own end value (AMBIENTA1).
* Nine DLS files have oversized trailing INFO metadata relative to the declared RIFF extent. Discard that list only. Missing patches, regions and channels silence the affected note. [W] A loop beyond its wave is no error: it ends with the wave, a start past the wave is its beginning, and an empty loop plays the wave once. (Measured by feeding dmsynth.dll directly. There a cut loop is one sample longer than ours.) DLS supports mono 16-bit samples, pool cues, looping, articulation, modulation and the extra EG2 pitch and key-dependent decay connections in THERAMIN and CLARINET. Eighteen regions use exclusive groups. [W] The same key on a channel replaces the old note unless region option bit 0 is set, and an equal nonzero group chokes. Both fade the old voice out. [H] Steal a fading voice first at the cap, then the oldest. Release voices when a segment is stopped or replaced, so release tails may sound after a primary join. Voice priority, pitch envelope and [H] the place of the master volume (after the 0 dB limit of each voice) have no reference comparison. Reverb remains open.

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

Before the corrections of 2026-12-27 the densest window was BADGUY/CRAZEDB1.SGT starting at frame 98,343 with 47.36 mean active voices. One second cost 104.004 ms of thread CPU (105.181 ms elapsed). This is a measurement on the development machine, including the cost of the sequencer.

The finite playlist uses the NOLFTHEME bands, treats setup notifications separately and queues each specified successor on the preceding primary's ALMOSTEND. The game itself has the broader notification behavior described above. For this immediate sequence of calls, Silence and MedIntro both have zero default resolution, so Silence starts and aborts at frame zero. No game-thread delay was simulated. The following intervals are half-open. Each end and the next start were logged at the same frame. Peaks and RMS are measured over both channels.

| Entry | Frames | Mix peak | Mix RMS | WAV peak | WAV RMS |
| --- | --- | ---: | ---: | ---: | ---: |
| Silence | 0–0 | — | — | — | — |
| MedIntro | 0–235200 | 1.428712 | .177215 | .705811 | .087549 |
| Med1 | 235200–548800 | .974550 | .180922 | .481445 | .089381 |
| Med2 | 548800–862400 | 1.099375 | .180198 | .543121 | .089023 |
| Med1 | 862400–1176000 | 1.155381 | .182190 | .570801 | .090007 |
| Med2 | 1176000–1489600 | 1.099375 | .180198 | .543121 | .089023 |
| Med3 | 1489600–1803200 | 1.821705 | .247909 | .899963 | .122474 |

`target/playlist.wav` has 1,803,200 stereo 16-bit frames (40.888889 seconds). The pre-gain peak and RMS were 1.821705 and .193764. One gain of .494043 produced a PCM peak of .899963 and RMS of .095725, measured by reading back the file and dividing by 32768. Measured again on 2026-12-27, after the pan correction (6 dB louder). The game has its own master volume. This checks scheduling and sample levels. Listening comparisons remain open.

## Compared with real DirectMusic (2026-12-26, corrected 2026-12-27)

A reviewer played all 388 segments through the 32-bit DirectMusic of Windows 11 (10.0.26100,
which may differ from DirectX 7's) and logged 49,891 notes. The comparison was run again after
the corrections of 2026-12-27 against the same logs:

| | Before | After |
| --- | ---: | ---: |
| Notes without random ranges not matching, of 46,544 | 501 | 0 |
| of these in BADEDUM, BADGUY, NOLFORCH, NOLFTHEME, of 32,534 | 273 | 0 |
| Notes with random ranges outside ours, of 3,347 | 98 | 0 |
| Curves not matching, of 3,820 | 18 | 0 |
| Segments with other patch messages | 90 | 2 |

"Matching" means that the note is among those our variations and patterns can give. The two
segments left are MSUBAMBIENT and SUBAMBIENT: ten repeats, and the real log ends before them.
The checker now knows the width of range byte 242. With its old limit it counted 222, not 98.

Corrected, each with a synthetic test in `crates/win32/src/dmusic/tests.rs`:

3. A band entry without the PATCH flag (dwFlags & 1) keeps the channel's instrument. BADGUY
   segments that lose energy after AMBIENTBRIDGE1: 55 of 76 before, 20 after. In the three
   looked at, that bridge's flagged entries set lower volumes and patches without a collection.
4. Pickup notes, curves and bands sound before the boundary while the previous segment plays.
5. At a natural end notes and curves keep their full length. Stop and replacement cut them.
6. Chord, end cutoff and mute go by the grid time without the note's offset.
7. The exponential and logarithmic curves, see above. Largest difference from the logged
   controller output 0.017 of the range (0.25 before). Also negative durations and end values,
   and jumps during a curve.
8. Pan: `sqrt(p/127)` right, `sqrt((127-p)/127)` left, floor -25 dB, 6 dB louder, and each side
   of a voice stops at 0 dB. Within 0.11 dB of the measured levels.
9. Track groups are bit masks.
10. Of several matching patterns one is chosen at random for each pass.
11. Random range bytes above 190: 191-212: `190 + 5(n-190)`; 213-232: `300 + 10(n-212)`;
    above: `500 + 50(n-232)`. Only byte 242 is measured, the code says so. The offsets are
    `rand % width - width / 2` (ours had one value too many).
12. Grid time: `g/gpb*beat + g%gpb*(beat/gpb)`, grid length cut off first.
13. A release without a time, or under 20 ms, fades in a line over 20 ms. The length is [H]:
    the real synthesizer fades over one block of its mixer (20 ms when asked for 20 ms at a
    time, 4.5 ms for 4.5 ms; `probe/synth4.cpp`). The block during playback was not measured.
14. The same key on a channel replaces the old note unless region option bit 0 is set. The old
    one fades likewise, whatever its release, and so do notes of an exclusive group.
16. Muted channels get no patch and no volume. A band just before the start obeys the mutes at
    the start.
18. Controllers and envelopes are evaluated every 32 samples, the gain runs in a line between.
    The second that was densest before (BADGUY/CRAZEDB1): about 100 ms CPU before, about
    11.5 ms after. The densest now is in AMBUSH/DRIVE3 with about 14 ms. Approximate, other
    programs were running.

Found on the way: the key range of a part (SEVENCIND), see "Timing".

Stopping and queueing, also corrected with tests:

1. Stop aborts queued and waiting segments too, at the Stop's own boundary and without a START,
   but not starts requested after the Stop. A stop and a start at the same time: the stop first.
2. QUEUE uses the earlier of end and scheduled stop. The last primary to start counts, since it
   replaces those before it, even if they would last longer (not in the logs, follows from the
   replacement).
15. Stop with DEFAULT takes the stopped segment's own resolution. [H] Stop all: each its own.
17. Waiting primaries thrown out by a new primary get an Abort at once, not at its start.

Seen in the logs and not copied:

- Windows forgets a Stop all with 0x2000 or 0x1000 when the boundary is further away than its
  prepare time (`only2000`, `stopq2000`, `b_far1000`: the music plays on). Ours stops there.
- After a Stop of one segment at a distant boundary, Windows sends ALMOSTEND about a second
  before that stop and an END after the ABORT (`seg2000`, `sta2000`). Ours sends only the ABORT.

Open, not decided by the logs:

- Whether Stop all also cuts notes that outlive a segment's natural end. Ours leaves them.
- A band entry with a patch but no collection is silent in ours. The real synthesizer may find
  the patch in a collection another band downloaded.
- The note-off of an older note with the same key: ours ends only its own voice.

Confirmed:

- ALMOSTEND 0.90 to 0.99 s before the end.
- Band segments send ALMOSTEND at once, before START, then END a tick later. Motifs send all
  three.
- A non-queued primary aborts queued and later waiting segments.
- QUEUE with nothing playing starts at once.
- Variations are drawn anew at each pass; sequential ones start from 0 at each play.
- Sine and linear curves, the square law of velocity, CC7 and CC11.
- Block size does not matter (checked again). No drift in 33 minutes. No panic of ours on about
  28,000 damaged files (again after the corrections).

Not checked: reverb (missing in ours), voice stealing, pitch envelope, listening.

The comparison's programs and logs are in `target/dmusic_ref` (git-ignored, with extracted
music: never commit). `run_new.sh` there copies the engine from `crates/win32/src/dmusic` and
runs the comparison again; `ctargetnew/release/harness.exe bench`, from `harness/`, measures the
CPU time. `before/` holds the engine before the corrections.
