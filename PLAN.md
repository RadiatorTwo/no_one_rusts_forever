# PLAN — The Operative: No One Lives Forever

The way through: recomp_kit's docs/GUIDE.md. Tick off what is done, note what was learned.
Framework in `crates/`: copied from recomp_kit e0aed7b 2026-12-25.

## 1. Start

- [x] EXE's SHA-256 in `VERSIONS`, `Identity` filled in (title, exe, folder, registry key)
- [x] functions found (`rtools missing <exe>` runs; or a Ghidra export in data/functions.json)
- [x] every instruction supported (`rtools missing` lists none; new ones go into recomp with a test)
- [x] imports listed (`rtools imports <exe>`); the missing ones noted at start (66, see below)

## 2. Window and menu

- [x] the game opens its window (Direct3D 7: "Direct3D 7 and the menus")
- [x] the main menu shows (`--shot`)
- [x] the menu answers to the mouse (`--input`: Single player, New Game, Easy leads to "Select mission"); keys not tried yet

## 3. Playing

- [ ] the first level starts and can be played as far as tested: walking, jumping, crouching,
  looking, the Escape menu, shooting and weapon change (scripted input and screenshots,
  2026-12-26). The start: cutscenes, then the first person view in UNITY's hall. Open: the
  level was not played through, and nobody has tried a real keyboard and mouse.
- [ ] sound, music, videos: speech and effects play (2026-12-26); DirectMusic plays in
  the menu and the first mission (2026-12-27), not yet judged by ear; the three
  Bink logo films play in full and can be skipped (2026-12-27), also on a busy computer
  (2026-12-28); not judged by ear either.
- [ ] saving and loading: works for the autosave, F6/F9, slots, after a restart, Continue,
  after death and with a save of an older build (2026-12-27). Overwriting an occupied slot and
  F9 without a quick save were tried by QA on 2026-12-27 and are right. Still untried: equipment
  carried over a level change, Linux.
- [ ] the whole game played through

## 4. Port

- [ ] setup from the CD or a CD image (`required`, `video_marker`)
- [x] high resolution, widescreen, settings ("Widescreen and high resolution")
- [x] launcher in the game's look (`launcher/src/look.rs`): all drawn, colours measured in the menus,
  the tabs as the game's list of words at the left (`Look::side_tabs` in `crates/launcher`)
- [ ] gamepad
- [ ] release (tag `v*`)

## Learned

(what was found out and why, dead ends included)

### The CDs and the files (2026-12-26)

- CD 1 ("Nolf Disc 1", mode 1): `Game/` holds the engine as plain files (lithtech.exe,
  d3d.ren, server.dll, ltmsg.dll, mss32.dll with its .m3d/.flt/.asi parts, binkw32.dll, the
  .cfg files), `Data/NOLF.REZ` (618 MB), `Movies/` three Bink logos. The InstallShield 3
  installer (SETUP.INS) only copies these: no archive to unpack.
- CD 2 ("NOLFDISC2", mode 2): `Data/NOLF2.REZ` (300 MB, game data the game needs) and 11
  audio tracks. The audio tracks are the soundtrack album, a bonus for a CD player: the engine
  imports nothing that plays a CD (winmm: only timeGetTime). The game's music is DirectMusic
  (`CLTDirectMusicMgr` in lithtech.exe, made with CoCreateInstance), its files in the .REZ.
- NOLF.exe is the launcher and carries SafeDisc (sections stxt774/stxt371, 733 KB appended;
  secdrv.sys, 00000409.016/.256 on the CD). lithtech.exe has none: the port runs the engine
  itself with the launcher's command line (`-rez NOLF.REZ -rez NOLF2.REZ`, to be confirmed)
  and never touches NOLF.exe.
- The game's own code is not on the CD as files: lithtech.exe loads cshell.dll, cres.dll,
  cresl.dll (client), object.lto, sres.dll (server) out of the .REZ (it copies them to the
  temp folder: GetTempPathA, GetTempFileNameA, LoadLibraryA). They are taken out of
  NOLF2.REZ at setup (`rez_dlls`) and compiled with the EXE (`Game::dlls`).
- All of lithtech.exe (3921 functions found), d3d.ren (1168) and server.dll (2772) have
  .reloc, and `rtools missing` / `rtools simd` list no instruction the lifter lacks.
- What the kit lacked for this game. Made here since: DirectDraw 7 / Direct3D 7 (`d3d.rs`,
  `ddraw.rs`), DirectMusic (`dmusic.rs`), Bink (binkw32.dll compiled along). Still so: DLLs loaded
  while the game runs (LoadLibraryA / GetProcAddress answer "not available" for anything not
  compiled in), winsock (19 imports, multiplayer), parts of Miles (88 imports, 3D providers and
  filters).

### Until the window (2026-12-26)

- Start: `lithtech.exe -windowtitle "..." -rez NOLF.REZ -rez NOLF2.REZ` (`Game::command_line`;
  the launcher's real line is not confirmed, NOLF.exe is encrypted). The two .REZ stay in the
  CD images (`Game::mounts`), the engine reads them there.
- Setup: `required` are the engine's files in CD 1's `Game/`. `Game::prepare` (`rez_dlls`)
  takes cshell.dll, cres.dll, object.lto and sres.dll out of CD 2's `Data/NOLF2.REZ` (they
  lie at its top) with `win32::rez`. `setup::disc_images` finds CD 2 beside CD 1 without the
  launcher's `launcher.cfg`.
- The EXE and seven DLLs are compiled as one image (23673 functions): ltmsg.dll, d3d.ren,
  server.dll, cres.dll, sres.dll, cshell.dll, object.lto, each moved above the heap
  (0x50000000...). The first start compiles for about a minute, later ones take 3.5 s to
  the window.
- The engine copies cshell.dll and cres.dll out of the .REZ itself at every start, into the
  folder GetTempPathA names. Before, that was the game folder: every start rewrote 2 MB
  there, and GetTempFileNameA left an empty `creN.TMP` in the game folder each time.
  Done: GetTempPathA answers `game_files/Game/WINDOWS/TEMP`, and empty .TMP files of earlier
  runs are removed at the first call. The clean-up has a unit test but was not checked in
  the game. 22 old empty creN.TMP files lie in `game_files/Game` and may be deleted by hand.
- `cresl.dll` (texts of another language) is not on the US CDs; the engine asks for it and
  goes on without.
- Still missing at this point (the start's list): DirectDrawCreateEx; 46 of Miles (3D
  samples, listener, filters, streams); winsock #4 #6 #18 #21 #151; kernel32 OpenFile,
  GetEnvironmentVariableA, EnumSystemLocalesA, FatalAppExitA, GetProcessHeap, HeapCompact,
  HeapValidate; user32 LoadImageA, GetKeyboardLayout, MapVirtualKeyExA, MapWindowPoints;
  gdi32 Get/SetTextCharacterExtra. GetProcAddress for DirectDrawEnumerateExA and
  IsProcessorFeaturePresent answers 0 (both optional).

### Direct3D 7 and the menus (2026-12-26)

- d3d.ren asks for IDirectDraw7 (DirectDrawCreateEx), IDirect3D7 and IDirect3DDevice7. They
  are a thin layer over the kit's Direct3D 6 device (`d3d.rs`, "Direct3D 7"; `ddraw.rs`
  DDRAW7, the surface table with IDirectDrawSurface7's four more methods): the same state and
  drawing, the viewport, material, lights and transforms as the device's own state, a
  texture is its surface. The device is the HAL without hardware transform.
- The renderer turns lighting off (render state 137 = 0) and, in the menus, draws only
  pre-transformed vertices (FVF 0x1c4), also from vertex buffers. It makes buffers for
  untransformed ones too (0x1c2, 0x2c2): `Fixed::place` transforms those on the CPU into the
  same pre-transformed vertices. Not seen drawn yet, so not checked against a picture.
  Lights are not computed (a warning says so if a game wants them).
- LithTech puts its 2D half a pixel off: a rectangle over columns 0...639 goes from -0.01 to
  639.99. In a window larger than 640x480 the left column and top row stayed open (seen as a
  bright edge while the start picture fades). `Game::d3d_pixel_shift` (0.49 here) moves every
  pre-transformed vertex to the pixel's edge.
- The start picture is dark at first and at its end: that is its fade, not a fault. The
  white woman in the main menu was a fault of ours (DXT textures, below).
- The mouse: the menus take WM_MOUSEMOVE and the button messages through a window procedure
  cshell.dll puts in with SetWindowLongA (0x1007cd00 in the file; mouse move 0x10033f90,
  left button 0x10033cc0). The engine also reads DirectInput every frame and sets the
  cursor to the window's middle (GetWindowRect, SetCursorPos from 0x4032e4).
- `--input` counts from the program's start, and every new build compiles for 15 to 18 s
  first: clicks before about 30 s hit the start pictures. Clicks at 30, 36 and 42 s go
  Single player, New Game, Easy and end at "Select mission".
- Speed in the menus: 180 to 235 pictures a second (window 1280x960, the game at 640x480,
  nothing tuned).
- Added for this: Miles' 3D listener (`miles::Listener`: place and direction, samples heard
  from there), AIL_set_3D_sample_info, AIL_decompress_ADPCM, the clock and the getters;
  filters, reverb, rooms and streams answer without doing anything (AIL_open_stream: 0).
  kernel32 OpenFile (OF_EXIST), GetProcessHeap, HeapCompact, HeapValidate,
  GetEnvironmentVariableA, EnumSystemLocalesA, FatalAppExitA; user32 LoadImageA,
  GetKeyboardLayout, MapVirtualKeyExA, MapWindowPoints; gdi32 Set/GetTextCharacterExtra
  (no spacing kept). `--trace-api=Window,Cursor` logs only imports with these parts in their
  name (all of them slowed the game too much to reach the menu).
- Open: winsock #4 #6 #18 #21 #151.
  DirectMusic: see item 2 of "Worked through" and `docs/DIRECTMUSIC.md`.

### The first mission (2026-12-26)

- The way there by script: `--input="30000:click@87,162 34000:click@87,162 38000:click@75,162
  42000:click@90,157 46000:click@588,445 51000:click@510,437 64000:Space"` (after a new build;
  16 s earlier when the code is compiled already). These times need `--no-video` since the logo
  films play ("The logo films"). Space skips a cutscene, Escape opens the
  game's menu.
- White figures, wrong textures on the walls, 50 fps: most textures are DXT1/3/5. d3d.ren makes
  a system memory surface with the FourCC (DDPF_RGB left set beside it), compares dwLinearSize
  with the size it expects (0x1003a7e7) and blits it onto a 565/1555/4444 texture. CreateSurface
  gave a 555 surface, so it gave up and tried again at every draw (150000 surfaces a minute).
  The first fix added `dxt.rs` and FourCC surfaces in `ddraw.rs` (105 to 190 fps in the
  mission). The renderer now takes DXT textures directly. See item 4 below.
- Sounds: MP3, as a raw stream (AIL_decompress_ASI) or in a WAVE file (tag 0x55): `mp3.rs`
  (symphonia). All was silent because LithTech never calls AIL_start_sample: it sets
  AIL_set_sample_ms_position and calls AIL_resume_sample. In the CD's mss32.dll resume also
  starts a sample that is done (0x21113e80, status 2), from its position, and AIL_init_sample
  keeps the user data (0x21113980). Now so in `miles.rs`. Checked with `--audio-out` (levels of
  menu, briefing, cutscene), not by ear.

Go on here: "### What is next (2026-12-28)" below. Start there.

- [x] The keyboard does nothing in the mission: fixed. Cause: the engine applies each
  `rangebind` of autoexec.cfg by IDirectInputDevice::EnumObjects (from 0x4386ba), and we
  answered without calling the callback (`dinput.rs` KM_DEVICE). Now EnumObjects and
  SetDataFormat, with the game's own format, for keyboard and mouse; the bindings survive in
  autoexec.cfg.
- [ ] With `--background` the window's display changed to the main one (480 Hz) in some runs.
  Fixed: Windows showed the window on the main display before it was moved; now it stays
  hidden until it is in place (4 runs before, 4 after). Open: a change of display in the
  middle of a run was not seen again and not explained; independent check still open.
- [x] Shared Direct3D device state fixes the intermittent loss of fog. See item 1 below.
- [ ] AIL_open_stream (0: not opened), 3D samples' resume and offset: made, not seen used.

### What is next (2026-12-28)

Done on 2026-12-28: DirectMusic's memory and two more leaks ("Memory over several missions"),
the films under CPU load ("The logo films"), QA of the game's speed ("Game speed at every frame
rate"). Checked by QA before: fog, ammunition counter, direct DXT textures and smoothing (commit
bd3c339), the first shot's flash, local time, saving, the pictures without read-backs. Open, in
this order:

1. The final frame rate on a quiet computer is not measured (with `--vsync=0 --max-fps=0`: the
   pictures are paced now).
2. VSync and Max FPS: done on 2026-12-29 ("VSync and Max FPS"). Open: fullscreen.
3. Widescreen and high resolution: done on 2026-12-29 ("Widescreen and high resolution").
   The dark wedge at the left edge of the hall is the turning UNITY emblem, no fault.
4. The bullet tracer's hard edge: done on 2026-12-29 ("The bullet's tracer" under the muzzle
   flash).
5. Smoother cutscene cameras ("Open" under "Game speed at every frame rate"); then section 4.

For the user to judge: the music (`target/dmusic_play/menu.wav`, `mission.wav`) and the films by
ear, the mouse cursor in the menu (not visible in screenshots), a real keyboard and mouse.

Learned about working with agents: a task ends with its turn, so runs left in the background are
lost; a new EXE compiles 15 to 30 s first, which a time limit must allow for.

### Speed in a level (2026-12-30)

- Measured (`target/perf/`: go.py, cmp.py, raw.py, host.py, sym.py; never commit) with the player's
  settings (2560x1440, 8x, unlimited) and their saved game in m01s03 (a cutscene, then play), a
  window in the background, 5800X3D and RTX 4090: 255 to 275 pictures a second over 30 s, single
  pictures of 70 to 95 ms, runs of 12 to 20 ms.
- Where the game thread is (`--sample --sample-raw`, 30 s): d3d.ren 49 to 51 %, lithtech.exe 26 %,
  our code 18 to 20 %, the GPU's driver under 2 %. d3d.ren's three largest are x87 through and
  through (0x10008fd4 8.5 %, 0x10006840 6.2 %, 0x10007620 6.1 %; a model's vertices 0x1007cbd4,
  0x1007b480, 0x1007a6b0 about 8 %), lithtech.exe's 0x434360 5 %, 0x489270 3 %. 530 to 1040
  DrawPrimitive calls a picture.
- **Done:** functions of the DLLs are found by a hash table (`rt::Far`) instead of a binary search
  over 20 000: `rt_lookup` 9.3 % -> 1.3 % of the samples; pictures a second 257 to 270 -> 269 to
  273 (two runs each, the runs differ by 5 %).
- **Done:** DXT1 textures are smoothed on threads of their own (`d3d::Smoother`) and drawn from
  their blocks until then. The game loads a texture when it first draws it; ten in one picture
  were 70 to 95 ms (at 14 s of the run, a cut of the camera), now 29 to 38. 75 of 75 came smoothed.
- `--prof` now logs every import call of 3 ms and more and every picture of 12 ms and more with
  their times ("prof: slow call", "prof: long picture"): a hitch's cause stands beside it.
- **Done:** x87 arithmetic under 24 bits to nearest (the control word the game draws with) is
  shorter (`lift/x87.rs`, `floats`): values known to have 24 bits (floats loaded, results of
  this arithmetic, `Lifter::f24`) are not tested again, the result's range is one test instead
  of two, an exact zero (a product with zero) no longer takes the general way of ~60
  instructions, and a store to a float is the SSE's conversion. An operation was ~22 host
  instructions and is 10 to 13. 278 to 287 -> 334 to 342 pictures a second (two runs each).
  recomp's x87 tests pass unchanged.
- **Done:** d3d.ren's three largest functions are Rust (`src/render.rs`, GUIDE 8a point 4): a
  model piece's vertices through the bones with their colour from the lights (0x10008fd4, both
  its ways: one level of detail, and between two), and its triangles against the view's edges,
  back faces out, through the projection into the vertex buffer (0x10007620, and 0x10006840
  for models drawn behind the rest). The same operations in the same order on `f32` (the
  game draws under 24 bits to nearest); under another control word, or with a function per
  vertex that the hook does not know, the game's own runs (none did in the test run).
  `--check-hooks` runs both and compares every byte (the vertices, and for the triangles
  what goes to Direct3D): 380 000 calls in the test run, 0 different. Pictures a second:
  337 and 344 -> 406 and 407 (runs taken in turns). d3d.ren 53 % -> 35 % of the game thread.
  - The game's function that cuts a triangle at the view's edges (0x10003c40) leaves three
    bytes of each new corner as they were in memory (the specular colour: whatever was on the
    stack). The hook sets them to what the other corners have.
  - The cache of compiled code was valid for one set of hooks only, without saying so: a
    switch that hooks one function more (`--check-hooks`) read the other's file and stopped
    with "DuplicateDefinition". The hooks are part of its key now (`jit::with_hooks`).
    In recomp_kit too (pushed 2026-12-30).
- **Done:** in a run under 24 bits to nearest an x87 value is a float wherever it can be (a
  float loaded, a result, fld1/fldz, a 16-bit fild, fchs/fabs of one): an operation on two of
  them is the F32 operation and four instructions on its bits (a normal float above FLT_MIN,
  or an exact zero), without conversions and joins (`lift/x87.rs`: `arith24`, `floats32`,
  `normal32`). Where that is not the FPU's result the run goes on in a careful version from
  that instruction (`leave24`, `Lifter::slow24`: the registers in `Cpu::st`, each operation
  `rt_fpu_round`). An operand that is no float keeps the double way. `Lifter::f24` is gone.
  Test `x87_float_chain` (tests/x87.rs), `x87_bench` with 0x07f: 17 to 19 ns a point -> 9.5
  (the plain double version 8.0). With the hooks: 475 and 478 -> 509, 527 and 520 pictures
  a second. `--check-hooks` with it: 540 000 calls, 0 different (the game's three functions
  run through this code there), and the picture is right (a screenshot in the yard).
  Not measured: how often game code leaves to the careful version. In recomp_kit too
  (pushed 2026-12-30).
- All states once more on a quiet machine (the runs above were taken while other builds ran:
  only pairs taken in turns compare): start of the day 294, with lookup, smoother and the
  first x87 change 378, with the hooks 475 and 478, with the float operations 509 to 527.
  The player's aim, as GUIDE 8a's: about 1000 on this computer. **Not reached.**
- **Done (2027-01-01):** the lifter does for whole functions what it did for straight runs only
  (`lift/flow.rs`, `lift::Body`, tests/bodies.rs):
  - What is stored in and loaded from `Cpu` around a call or return: only registers that may
    have changed (`flow::dirty`) and flags that somebody reads (`Flow`, over the whole program:
    what each function reads of the flags it is entered with, and what it leaves as it was, are
    kept apart; with both in one, one helper of the C library made 24 051 functions "read"
    their caller's flags, now it is 160). Before, every call and return computed all flags and
    wrote 16 fields. Assumed: who calls or jumps through a pointer in memory hands over no
    flags and reads none afterwards.
  - A function that rounds is there three times: for 24 bits to nearest (floats, no mode
    asked), a careful one it goes to where a result is no normal float (and back at the next
    loop head), and the general one. Loops in it change between them where the control word
    does.
  - `fcom`, `fnstsw ax`, `test ah, n` (or `sahf`) and the jump are one comparison (was ~25
    instructions); popped x87 registers are not written back.
  - Found by the new test: a store below a float's normal numbers was one unit off under the
    truncating control words (`rt_fpu_round`; it rounded to 24 bits, then again).
  - Pictures a second, old and new in turns: 416 -> 549 (EXE renamed), 452 -> 525 and 437 ->
    479 (the EXE's real name), one more pair (413 -> 453) was disturbed by other programs; with
    the sampler 476 -> 575. So 10 to 32 %, about 20 % on average, on a machine that was not
    quiet: the same old EXE (`all1.exe`) gave 509 to 527
    on 2026-12-30 and 442 that day. `--check-hooks`: 460 000 calls, 0 different. The picture
    in the yard is right. Compiling everything (once per version, then from the cache) took
    21 to 25 s instead of 17.
  - Not checked: other missions than m01s03.
- **Done (2027-01-01, the second round):** 381 -> 465 and 505 -> 530 pictures a second, two runs
  each in turns, in the cutscene after loading (the camera's way is the same in every run),
  on a machine that was not quiet. In cycles of the game's thread a picture: 8.28 -> 6.49
  million (-22 %) and 5.91 -> 5.75 million (-3 %).
  - The lifter knows registers along a straight run of instructions as an earlier value and a
    displacement, and what the flags are of (`lift.rs`: `known`, `flags_of`; tests/straight.rs):
    addresses go into the instruction, a comparison and its jump are two instructions. The
    FPU's control word is asked where it is used, not after every call. Code 5 to 25 % smaller.
  - A call through a pointer looks into `Cpu::called` first (1024 places), `_ftol` is known by
    its bytes and lifted as a conversion (tests/calls.rs). With the line above: -3 and -6 % (two series; single runs differ by more).
  - 860 DrawPrimitive calls a picture, nearly all with the state of the one before: they join
    the waiting ones without looking at it (`d3d::Render::join`, `Told::version`,
    `ddraw::last_stamp`; test `draws_join_while_nothing_changes`). Each copied the 2 KB of
    state before. Direct3D's drawing and state calls keep the turn (`QUICK_D3D`), as Glide's;
    LeaveCriticalSection wakes others only if one waits. The renderer's hooks read and write
    four floats at once. With these: about -19 %.
  - The test of each 24-bit result was 9 % of the game's thread and the way for a zero 5 %
    more: sums and roots are only tested for infinite and NaN (a sum of floats below their
    normal numbers is exact), a zero product by its operands' bits (`floats32`, `zero_bits`).
  - `--check-hooks`: 460 000 calls, 0 different; pictures of the yard are right. `cargo test`
    passes (`next_picture_at_a_refresh` is timing: it failed once beside other test runs,
    never alone). Not checked: other missions than m01s03, Linux (only `recomp` was compiled
    for it).
- **Done (2027-01-02):** OpenGL is called on a thread of its own beside the game's (`d3d.rs`, "the
  drawing thread"; `draw_thread.rs`; `--draw-thread=0` the way without). 660 -> 724 pictures a
  second, three runs each in turns, the new one ahead in every pair; the game's thread 4.82 -> 4.33
  million cycles a picture (-10 %).
  - The game's thread copies a draw's vertices out of the game's memory as they are (`Work::take`)
    and goes on; making lists of them, transforming them, the state, GL and handing the picture
    to the present thread are the other one's. That works 0.1 to 0.2 ms a picture, so there is
    room in it. At most one picture is on its way (a flip waits for the one before), and with
    VSync a flip waits as before: no delay added.
  - The drawing thread never reads the game's memory on its own: what moves pixels (a texture not
    loaded yet, a target DirectDraw wrote, a Lock of the picture) is done while the game's thread
    waits (`now`). In a level that is next to nothing: 0.02 textures a picture, no read-backs
    (`--readback-log` counts textures and blit sources too now).
  - Less than the 20 % hoped for: the driver has threads of its own, so GL's calls alone were
    5 to 6 %; the vertices brought the rest. The whole fill of the back buffer, at every picture,
    first made both threads wait for each other and ate the gain.
  - The Direct3D tests run with and without the thread (`twice`); new: `many_draws_in_their_order`,
    draw_thread.rs's own. `--check-hooks` 520 000 calls, 0 different. Looked at: title, menus,
    loading, the cutscene, play with HUD, a video, VSync, a small window without anti-aliasing.
    Not checked: other missions than m01s03, Linux, fullscreen.
- To compare two versions on a machine that is not quiet: `msper.py` sets the milliseconds a picture
  of each module side by side; the game's own code must be the same in both, else the difference
  is the machine's.
- `--picture-log` has a column `kcycles`: thousands of cycles the game's thread worked on the
  picture, and since 2027-01-02 `drawing`: the drawing thread's milliseconds. It compares better than pictures a second on a machine that is not quiet. The
  scripted walk does not compare: its keys go by the clock, so the player ends up elsewhere
  depending on the time of loading (another view, 25 % more or less work).
- **Measure under the EXE's real name** (`target/perf/old/`, `new/no_one_rusts_forever.exe`): the
  NVIDIA driver spent 2.8 % of the game thread's time under that name and 24 % under
  `body3.exe` (it seems to work on a thread of its own only for the name it knows). Names of
  our functions: only from a build with line tables (`--config
  'profile.release.debug="line-tables-only"' --target-dir target/prof`, then `lines.py`); without
  them a private function shows as the public one before it.
- **Open**, by what they would bring (profile of 2027-01-01 after the second round):
  1. What is left of drawing on the game's thread, about 5 %: the copy of the state for each batch
     (2 KB, 1 %), waking the drawing thread (0.8 %), a draw's own way (2.5 %). `ddraw::s_blt`
     1.3 % in one line (ddraw.rs, the read of the source).
  2. The game's own code, 59 % (d3d.ren 35 %, lithtech.exe 21 %), in hundreds of functions:
     d3d.ren 0x1007b480 4.0 %, lithtech.exe 0x489270 3.2 %, d3d.ren 0x1007cbd4 2.8 %,
     lithtech.exe 0x434360 2.7 %, d3d.ren 0x1007a6b0 2.0 %. Ways: nothing is known of the
     registers in functions with jump tables, a larger limit for lifting small functions into
     their callers, and hooks, each worth what its function takes.
  3. The 29 ms left of the texture hitch (the other formats' pixels and mipmaps, the copy in
     `ddraw::load`) and the runs of 12 to 20 ms without a slow call (the game's code: which
     function is not known).
  4. Window messages took 10 % in one profile of three (probably the mouse over the window):
     not looked into. Fullscreen and a real mouse cannot be run in the background: not measured.

### Memory over several missions (2026-12-28)

- Measured (`target/mem/`: run.py, sheet.py, a folder a run; never commit): menu, New Game, the
  cutscenes, the hall, back to the menu, again and again in one process. Private MB in the menu
  after each time; before = QA's build of 2026-12-27, music on 842 -> 1440 -> 1915:

  | | start | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 |
  |---|---|---|---|---|---|---|---|---|---|
  | shared banks (`CACHE`), music on | 492 | 731 | 841 | 950 | 1053 | | | | |
  | the same, `DisableMusic` | 479 | 713 | 819 | 935 | 1034 | | | | |
  | + `Render` deleted, music on | 490 | 655 | 684 | 712 | 722 | 765 | 786 | 816 | 820 |
  | + contexts kept, music on | 491 | 637 | 647 | 651 | 645 | | | | |
  | + contexts kept, `DisableMusic` | 476 | 609 | 614 | 624 | 614 | | | | |
  | + stacks freed (as committed), music on | 492 | 615 | 636 | 642 | 634 | | | | |

- Four causes, each fixed:
  - DirectMusic: every segment brought its own parsed banks (some 370 MB a mission with what
    follows). `CACHE` in `platform/dmusic.rs` works: music now takes 10 to 35 MB in all.
  - The loading screen is drawn by a thread of its own, new for each level. At its end the
    framebuffers, textures and programs of its `Render` stayed, because GL contexts share them:
    100 MB each time with anti-aliasing. `d3d::thread_gone` deletes them (test in `d3d.rs`), and
    `window::close_here` is now also called when a guest thread ends by itself.
  - The rest, some 20 MB a level, was in neither the guest's heap nor GL's textures. It is gone
    since a thread's GL context goes to the next one that draws (`Shared::give_back`) instead of
    being deleted. That the driver keeps it is concluded from that, not proven.
  - The 1 MB stacks of ended guest threads were never given back (two a level). Now
    `reap_threads` in `kernel32.rs`, at the next CreateThread.
- Left: the game's own heap grows by some 0.2 MB a level (28 surfaces and 2300 small blocks stay).
  Not looked into.
- New: `--mem-log`, every 10 s what takes memory.
- The order of the pieces was the same in the runs before and after. The note comparison was run
  again on the state with changed Stop and Queue: all 46,544 notes without random ranges match,
  all 3,347 with them lie within. The playlist table in `docs/DIRECTMUSIC.md` is up to date.
- Open: "1 GL contexts still in use at the end" in the log at some exits (exit code 0). Seen
  before these changes too.

### Worked through (items of 2026-12-26)

1. **Snow scene fog (2026-12-27).** Originally missing in 4 of 12 runs. cshell.dll takes
   FogEnable from the world at load (0x1007a180 -> 0x1007a5d0). Its loading screen draws on
   another thread (0x10041351). `d3d.ren` remembers changes globally (0x100316f1-0x1003174a,
   0x1008CA8C), but our Direct3D state was thread-local.
   Measured with a temporary trace on cb2764c in `target/fogfix/t5.log`. Thread 10 last set
   state 28 (FOGENABLE) to 1 at 40364 ms on device 0x12a8fb0. Thread 2 drew at 41657 ms
   with 0 and never set 1 during the capture (`t5-046194.png`, clear sky). In `t4.log`
   thread 2 set 1 at 39359 ms and drew with 1 at 39365 ms (`t4-044665.png`, blue fog).
   `d3d.rs` now shares one locked device, resets it on creation and snapshots state for
   each draw before entering DirectDraw or GL. GL objects and applied uniforms remain local
   to each renderer. Cross-thread setters/getters and recreation are covered by a unit test.
   With a 1280x960 game framebuffer, add (320,240) to the clicks in “The first mission”
   for the centered 640x480 menu. Omit Space to stay in the snow scene.
   Both release runs showed fog (`target/fogfix/fixed1-044964.png` and
   `target/fogfix/fixed2-044436.png`). Commands are in `target/fogfix/runs.txt`.
   QA: fog in 12 of 12 runs. The shared state costs no measurable frame rate.

2. **DirectMusic.** The sequencer (`crates/win32/src/dmusic`) loads all 388 segments (381
   audible, 7 silent and meant to be). The COM objects are in
   `crates/win32/src/platform/dmusic.rs`, hooked into `dshow.rs` and `dsound.rs`.
   Done (2026-12-27):
   - All findings of the comparison with real DirectMusic (`docs/DIRECTMUSIC.md`, section
     "Compared with real DirectMusic") are corrected, each with a synthetic test. All 46,544
     notes without random ranges match, also after the changes to stopping and queueing (run
     again on 2026-12-28). The densest second costs about 12 ms CPU instead of 100.
   - A DLS loop longer than its wave was refused by our loader. Windows' synthesizer plays it
     (measured, `target/dmusic_play/probe/loop.cpp`), now ours does too.
   - Unknown, null and released objects answer an HRESULT. The tables are never indexed with a
     value from the guest, and no lock is held over a call into the guest (tested).
   - In the game (`target/dmusic_play/logs/`, cmd.txt has the command lines): the menu's
     playlist ran 145 s through its whole order and round again, every end and next start on the
     same frame, no silence between, nothing clipped (peak -5.6 dBFS). Once into the first
     mission: the music changes from the menu to the cutscenes' level and to the hall, queued
     segments are aborted at a change. Both runs ended with exit code 0.
   - "objects remaining" at CloseDown (49 after the menu, 291 after the mission) are no leak:
     the game's own loader keeps every segment and style until its destructor (0x4436c0), which
     runs after CloseDown. Counted with a temporary build in two shorter runs: 0 at the end.
   Open:
   - nobody has listened to it; an independent check (QA) with the way into the mission twice;
   - frame rate with and without music (`"DisableMusic" "1"` in autoexec.cfg switches it off;
     `MusicEnable 0` does not, the game writes 1 back);
   - reverb, and the points under "Open" and "not copied" in `docs/DIRECTMUSIC.md`.
   The comparison's programs and logs are in `target/dmusic_ref` (git-ignored, with extracted
   music: never commit).

3. **Ammunition counter fixed (2026-12-27).** cshell.dll 0x1009de9b-0x1009df23 draws
   `%d/%d` using [0x1011b458] for the shadow and [0x1011b45c] for the yellow text.
   lithtech.exe 0x45d504 truncates v * (2^bits - 1) / 255. In 555 the (8,8,8) pixels
   in column 12 of NUMBERFONTFORE.PCX became black. The scanner at 0x100ed4b0 took
   that column for a separator inside the double quote and shifted the following glyphs.
   In 565 the same pixels give (0,4,0). NOLF now requests 565 for unformatted surfaces.
   The US CD directories and both REZ indexes contain no FontData.fnt. Game::prepare
   removes only the generated 1.01 cache with the known split (foreground offsets
   0,7,12,17). The scratch game rebuilt it with 0,7,17,34. The second run kept its file ID
   and SHA-256 and logged no cache writes. The offsets and widths of the slash and
   all ten digits match the shadow. Enlarged screenshots in `target/pic565/sheet-final-135000-True.png`
   show the same glyphs in both layers for 10/390, 9/391, 8/392, 7/393 and 6/394.

4. **Colours and DXT (2026-12-27).** Reverse engineering traced the green and purple
   bands to the original DXT1 blocks in MT0414.DTX. The pink muzzle light comes from
   FX.TXT DLightFX3 and d3d.ren's 2c - 255 at 0x1006b34a. This rules out 16-bit
   display rounding as the main cause. The muzzle light itself is left as authored.
   With S3TCEnable, d3d.ren enumerates formats at 0x1003adfb, selects at 0x10037ef0
   and uses them at 0x100385a0. Size checks at 0x1003a684 and 0x1003a7e7 use the size
   from 0x10079e30, which the reverse engineer found agrees with dxt::size for all
   2610 DXT textures. NOLF now advertises DXT1/3/5. In `target/pic565/final.log`,
   `--dxt-log` recorded 126 DXT1, 5 DXT3 and 6 DXT5 native GL uploads with one
   to four authored levels. Reviewed the splash, menus, briefing, snowy scene with
   blue fog, hall, shots and Escape menu. No channel swaps or unwanted colour cast
   seen. Commands and screenshots are in `target/pic565/` (runs.txt, final-*.png).

   **Optional DXT1 smoothing.** F10 → Graphics → Reduce banding, on by default for
   NOLF. Other games keep the old path unless they opt in. On upload, decode each
   supplied DXT1 level to RGBA and average RGB minus rounded 8-bit luma over 5×5
   texels. Wrap only repeating axes. Reject differences above 24 in any chroma
   component (an empirical cutoff), transparent texels and colours with any channel
   outside 24–231. The latter avoids bias near saturation. Keep each texel's luma and
   alpha. Cache uploads by address mode and setting so switching works during play.
   DXT1 with smoothing off and all DXT3/5 still use native S3TC when available.

   In `target/smooth/`, `bench.rs` and `bench.py` measure RMS R−G about each 8×8
   tile's mean. MT0414 fell from 10.96 to 3.68, MT0222 from 3.64 to 1.37, WD0166
   from 11.16 to 9.19 and OBJ0003 from 11.86 to 11.55. `survey.rs` and `survey.py`
   checked 1,862 DXT1 base levels under TEX with dimensions 64–256 (40.71 MP).
   Luma and alpha matched throughout. Worst mean change in any channel was 0.30/255,
   down from 2.56 on WD0067 without the saturation guard. CPU cost on the 5800X3D
   was 47.8–50.2 ms/MP for smoothing plus 1.3–1.5 ms/MP for decoding, excluding GL
   transfer (`idle-survey.txt`, `final-survey.txt`). About 0.17 s CPU in total for
   the 3.46 MP in 126 DXT1 uploads through the hall (`colors.log`, estimate).
   All ten DXT tests passed. Only the DirectMusic test in item 2 failed in the workspace.

   Screenshots and commands are in `target/smooth/` (`runs.txt`, `pair-*.png`, off
   left, on right). Toggled via F10 in the same run (`pair-menu.png`). Screen R−G
   RMS about 24×24 means fell from 1.65 to 0.44 on the wall (light-098130 → 103629)
   and 4.24 to 0.93 during the shot (098549 → 104048), area 384×264 at (40,60).
   The diagonal stripes are clearest in `pair-door.png` and `pair-edge.png`. On the
   bright panel, 192×144 at (65,40), noise fell from 5.65 to 1.46 and under muzzle
   light from 8.24 to 2.11. Faint mottling remains. The pink light and metal trim
   are intact. Compared the two posters, flowers, UNITY hall, faces and clothing
   (`off-*` with native S3TC, `colors-*` with the final filter). No obvious loss of
   edges or small details. Subtle colour grain within the cutoff can be softened.

5. **Play in the first mission, judged (2026-12-27).** All as in the original, by the code
   and by runs (`target/re_play/`: runs.txt, pictures; with extracted data, never commit):
   - Ammunition: the cheat `mpkingoftehmonstars` also sets infinite ammunition ([0x1011aca4]
     in cshell.dll, [0x101d0434] in object.lto). The counter shows the total minus the
     magazine, so only the way it is split changes. With both flags cleared the total falls
     normally (measured).
   - The column of weapon icons is the permanent display of the hotkeys (cshell.dll
     0x100a2220, 0x100a2470), hidden only by a BindingIconAlpha below 0.1.
   - The muzzle flash is drawn for one frame (0.0075 s in the game's data). Screenshots at
     long intervals miss it.
   - The door is painted level geometry without a Door object. E plays its surface's sound,
     Locked.wav (object.lto 0x100fdf90). Real doors (Door55, Door56) open.

   **Fixed, better than the original: the first shot had no flash.** The game draws the frame
   (cshell.dll 0x10072f80 -> 0x1007a900 -> lithtech.exe 0x408c50) before the engine updates
   the particle systems (0x415bd0). d3d.ren (0x100508b0) culled the flash by the centre of the
   place where it was made: flash at (2.4,-2.8,14.0), centre at (800.2,92.8,-1659.8). The hook
   on cshell.dll 0x100cbd20 (`update_muzzle_flash`) calls the engine's own 0x45ad40 for the
   flash's particle system once it is placed. That computes only its cull centre and radius.
   The engine reads neither to link the object, and the call that places it links it already.
   Pictures of every frame around three shots: `target/flash/sheet.png` (runs.txt, run.py,
   sheet.py). Before, shot 1 has none; now it has. Shots 2 and 3 have it in both, with the
   same centre and radius. Checked with the revolver only.

   **The bullet's tracer** had a hard vertical edge near the gun, in the original too
   (2026-12-29: gone, `target/aa/c1.png`). A tracer is a ribbon with one piece for every frame,
   3.5 units wide, drawn by adding. cshell.dll 0x100b9313 lays its width along the camera's up
   axis, so a slanting ribbon ended in an upright cut. `update_tracer` and `add_piece`
   (`src/hooks.rs`) now
   - give the ribbon a rotation of its own whose up axis is square to the tracer and to the way
     from the eye. Only clearing the flag (the experiment of 2026-12-27) is not enough: the game
     then goes by the tracer's way in the camera's view, almost straight ahead, and the gun's
     kick turned the ribbon on its edge for some frames;
   - let the brightness grow over the first 25 units. It goes by the distance, not by the
     pieces: those are 20 units long at 250 pictures a second and 170 at 30. A long one gets a
     point more where the full brightness begins.
   Checked in UNITY's hall with weapons 2 and 7, looking down and up, at 5, 8, 14, 25 and 33 ms
   a picture, in 4:3, 16:9 and 21:9. Not looked at: the tracers of other people's shots (the
   same function) and Linux.

Also learned:

- Scripted runs into play need Space at about 80, 95 and 108 s (two more cutscenes follow the
  first). Play starts from about 125 s with compiled code.
- The first mission's hall gives no weapon; the game's own cheat `mpkingoftehmonstars` (typed
  after T) does.
- Screenshots must go to `target/` inside the project, so that agents may open them.

### Reading the picture back (2026-12-27)

- What it was: at 1280x960 the menu copied the whole picture (4.9 MB as RGBA) twice from GL
  into the DirectDraw surface and twice back in every frame, the mission once each way. Two
  callers (d3d.ren's addresses by its own base 0x10000000):
  - 0x100263c5, every frame: Blt with DDBLT_COLORFILL over the whole back buffer. The old
    picture was read back only to be overwritten.
  - 0x10036a16, menus and loading screen: Lock of the whole back buffer with DDLOCK_WAIT
    only, from lithtech.exe 0x40e946. That is the engine's FillRect 0x40e800 (surface,
    rectangle, colour; client interface +0x1cc, called by cshell.dll 0x10001b43 ff.): it
    locks all of the screen, fills one rectangle (0x45d390) and unlocks.
- Now (`d3d.rs`, `ddraw.rs`): a fill of all of the target drops the picture (`discard`) and
  is repeated by GL; so are fills and blits (colour key, stretched) onto a target that is in
  step, where a framebuffer pixel is a pixel of the game (`repeat_fill`, `repeat_blit`). The
  surface's own pixels are still written at once, so other threads see them. In 565 a fill
  of a part stays on the GPU, and the first small Lock of a picture moves only its rectangle.
  The 555/565 conversions are row loops without divisions. 555 targets keep their old way
  for partial fills and Locks.
- Counted with `--readback-log` (new: every 2 s, reads and loads a flip with the game's
  address): menu 2 reads + 2 loads -> 1 + 1; mission 1 + 1 -> 0; start pictures 1 read + 2
  loads -> 0.
- The menu's Lock (1 read, 1 load a frame) is gone since 2026-12-29: the hook `fill_rect` on
  0x40e800 (next section). A start picture in a window larger than the game's picture, or at
  640x480, still loads once a frame.
- The 180 to 235 pictures a second of 2026-12-26 were at 640x480 (`target/dis/
  autoexec_before.cfg`; since then the config says 1280x960). The same EXE from before this
  change made 201 to 249 in the menu at 640x480 and 37 to 40 at 1280x960: nothing had got
  slower.
- Provisional times (other agents were compiling): menu at 1280x960 25 ms -> 6.5 ms,
  snow scene and hall 16 to 17 ms -> 4 to 5.4 ms; menu at 640x480 4 to 5 ms -> 0.6 ms. The
  final numbers are a separate task.
- Pictures before and after (`target/readback/`: runs.txt, sheet.png, pairs.py): start
  pictures, loading screen and the second cutscene identical in every pixel; in menus,
  briefing, snow, hall, counter and Escape menu only what moves differs.
- Tests in `d3d.rs` draw with a GL context of their own on a hidden window (Windows; they
  say so and pass where there is no OpenGL 3.3).

### A Lock no longer blurs the picture (2026-12-29)

- Reported: while the weapon choice is open (Shift, `NextWeapon`), the rest of the picture is
  coarse. Cause: the white frame around the chosen weapon is a FillRect (0x40e800), which locks
  all of the screen. Since the game runs at 480 rows in a larger window, a Lock shrank the
  picture to the game's pixels and loaded it enlarged again. The menus had it too, in every
  picture (FillRect for what lies beside them).
- Now, in the kit: after a Lock only the pixels the game changed go into the drawn picture
  (`d3d::lock_picture`, `unlock`), and a fill of a part is always done by GL there. This also
  covers the engine's other three functions that lock the screen: DrawSurfaceSolidColor,
  DrawSurfaceMasked and 0x40cde0 (texts). Those were not seen locking the screen in play.
- In the port: `fill_rect` (`src/hooks.rs`) fills by the GPU, with the engine's own conversion of
  the colour. Without it the menu fell from about 240 to 150 pictures a second, by reading back
  and comparing.
- Checked (`target/aa/`: go.py; never commit) at 1280x720, 1920x1080 with MSAA and 2560x1440:
  weapon choice, main menu, player status; `--readback-log` shows no Lock in the menu or in play,
  the frame and the menu's sides have the same place and colour as by the engine. Tests:
  `an_enlarged_picture_stays_fine` (with MSAA too). Not looked at: 21:9, Linux.

### Game speed at every frame rate (2026-12-27)

- What it was: cutscenes ran 2 to 2.7 times too fast at high frame rates. lithtech.exe's server
  update (0x471630, once a client frame) takes no step below 0.01 s (0x471782-0x4717ba). Above
  100 pictures a second its game time runs at about fps/100. Cutscene cameras, characters, server
  physics and animations follow it; the client and the player use real time. The original does
  the same; it had shown up only since the read-backs are gone.
- Now (`src/hooks.rs`): `server_update` leaves the server alone until 10 ms have passed. The
  client draws on, so there is no limit on the frame rate. A smaller step instead is no way out:
  with 1 ms the characters walk at 24 instead of 59 units/s (`target/re_pace`, run t0).
- A second fault of the original found on the way: client animations are moved by whole
  milliseconds, cut off (0x415d27, 0x415e67, 0x415f3c). 3 ms in f32 seconds counts as 2, so they
  ran 6 % slower at 120 and 11 % slower at 226 pictures a second. `update_client_world` gives each
  frame the milliseconds its clock went on.
- Not possible to keep: a picture between two server steps shows the cutscene camera where it
  was, so cutscenes move at 70 to 100 steps a second at any higher frame rate. Smoothing only the
  camera would make the characters it follows jitter against it.
- The hooks work only from the engine's own times and keep nothing between frames, so
  recordings and savestates need nothing new. The same scripted input (as a recording is played)
  ended at the same distance walked to 0.6 % in 3 runs; no real recording was replayed.
- Measured in `target/pace/` (scripts, runs.txt, pictures; never commit), before = `target/readback/after.exe`:

  | | right | before | now |
  |---|---|---|---|
  | shots 1280x960, ms (4 runs) | 5797 / 10105 / 3002 | 2089 / 4825 / 660 (QA) | 6013-6022 / 9779-9815 / 2988-2996 |
  | shots 640x480, ms (5 runs) | same | 2382 / 4910 / 677 (`re_pace`, cnew) | 6012-6048 / 9767-9827 / 2986-2996 |
  | shots at 40 fps, ms | same | | 6029 / 9768 / 2994 |

  | in the hall | before, 117-123 fps | now, 128-183 fps | now, 40 fps |
  |---|---|---|---|
  | server time / real time | 1.23-1.33 | 1.00-1.02 | 1.00 |
  | walking, units/s | 288 | 284-288 | 297-299 |
  | jump, height and time | 77.1, 0.54 s | 76.5-76.8, 0.54 s | 79.2, 0.51-0.52 s |
  | client animations / real time | 0.94 | 1.00-1.01 | 1.00 |
  | characters walking, units/s | 72.7 | 59.4-59.6 | 59.3-59.4 |
  | ms a shot, ms to reload (one run each) | 225, 2046 | 204, 1836 | 213, 1872 |

  Fade in of the bathroom scene (10 to 90 %) 2127 ms at full speed, 2058 at 40 fps (a picture
  every 75 ms). Restaurant, speech recorded: the subtitles stand for the same time to 60 ms at
  both rates (the first line, over the fading place name, to 330 ms), start 0.2 to 0.3 s later at
  40 fps, the voices 0.15 s later. Before, that dialogue came about 35 s too early.
- QA (2026-12-28, `target/pace/qa/`), 3 runs each at 60 pictures a second and unlimited (218 to
  277): server, client and animations 1.000 of real time in all six; walking 290-293 and 281-282
  units/s; jump 78.0 and 76.1; 302-315 and 302 ms a shot (weapon 4), 205-214 and 201-202 (weapon
  2); characters 59.8-60.0 units/s. Shots of the second cutscene, 3 runs each at 1280x960 and
  640x480: 9588-9642 / 2990-3023 ms, so 9.6 s is the second one's right length. Quick save, quick
  load, pause and the Escape menu with the build of 2026-12-28, one run each: the clock stands in
  the pause and runs on at 1.00.
- Frame rate at 1280x960, old and new side by side while other agents ran games (compare only
  with each other): menu 106 -> 104, snow scene 139 -> 155, hall 185 -> 205 fps; longest frame in
  the hall 27.5 -> 23.3 ms. On a quiet computer: not measured.
- The rest of the animations (2026-12-28). The engine cuts a step to whole milliseconds in seven
  places (0x415b83, 0x415c1c, 0x415d2d, 0x415e6d, 0x415f42, 0x44fdc7, 0x466c5e). Now all are right:
  - world textures: `update_client_world` also corrects the shell's server step (+1Ch), by the
    server time beside it (+18h), which is exactly the server's game time (checked every frame);
  - server models: `update_server_sounds` (0x471480, the first call of a step) corrects the step
    S+6B0h by the game time S+6CCh. That already holds the 10 ms minimum and the 200 ms limit,
    and nothing for a skipped update. Unit test over 0 to 4 hours, 4 to 1000 pictures a second;
  - models the game moves itself: `update_model` (0x44fdb0). Only the loading screen's were seen.
    It gets no clock, only the seconds, so they are rounded to the nearest millisecond.

  Animation time / real time, saved game in the hall, exact frame rates, the world not drawn
  (`target/pace/anim.sh`, never commit). Before: 1 run (and the Reverse Engineer's 2); now: 2 runs,
  equal to 0.001 except the menu:

  | pictures a second | 60 | 120 | 240 | unlimited (about 1500) |
  |---|---|---|---|---|
  | server models, before -> now | 0.969 -> 1.000 | 0.964 -> 1.000 | 0.967 -> 1.000 | 0.952 -> 1.000 |
  | world textures, before -> now | 0.959 -> 1.000 | 0.954 -> 1.000 | 0.976 -> 1.000 | 0.938 -> 1.000 |
  | client models and sprites | 1.000 | 1.000 | 1.000 | 1.000 |
  | menu models and sprites | 1.001 | 1.000-1.002 | 0.999-1.000 | 1.000-1.001 |
  | loading screen's models, now | 1.000 | 1.000 | 1.000 | 1.000 |
  | ms a shot, gun 2 | 214-217 | 207-208 | 204 | 201 |
  | ms a shot, gun 4 | 315 | 307-308 | 303 | 301 |
  | reload gun 2 (1633 ms long) | 1650 | 1637 | 1634-1638 | 1634 |
  | reload gun 4 (1800 ms long) | 1817 | 1809 | 1804-1805 | 1803-1804 |

  The part of a frame more per shot and reload is the original's own end of an animation.
  The real EXE, drawn, 231 pictures a second: server animations 0.999 (before 0.974).
- Shots of the second cutscene now (`cutp.sh`, 640x480, 2 valid runs each at 60, 120, 240 and
  unlimited): 6010-6032 / 9610-9630 / 2987-2998 ms. The second one was 9767-9827 before: it waits
  for a server animation, which no longer runs late (the Reverse Engineer's build: 9926 without,
  9779 with the correction). It is now the same at every frame rate, 4.7 to 4.9 % below the 10105
  given as right. That is the length with the slow animations (10126 in his run at 60).
- Four drawn games at once stall this computer (1 s a frame): measure cutscenes two at a time, each
  with the `compiled.bin` of its own EXE. A run with a stall over 0.2 s does not count.
- **Open:** with the server's step of 10 ms the cutscene camera moves only about 80 times a second:
  at 240 pictures a second it stands still in 67 % of the frames (Reverse Engineer). The engine's
  `Prediction` does not help, the server sends the camera with the teleport flag 0x200 every time.
  Feasible: an interpolation of our own between two places, with cuts told by the distance (normal
  steps are at most 0.6 units, cuts at least 288).
- **Open, before copying to recomp_kit:** `gl_here` in `crates/win32/src/platform/window.rs` keeps
  only one spare GL context. Several threads that begin to draw while the window's thread waits for
  them without pumping messages could wait forever. Not seen in this game.
- Walking was 4 to 5 % faster at 40 than at 180 pictures a second: solved, see "Walking at edges".

### Walking at edges (2026-12-30)

Reported: walking at edges goes wrong, worse at a high frame rate. Three causes, all in the
original, all fixed in `src/motion.rs`:

- The ground under a box (lithtech.exe 0x41a100) was a polygon's plane without its end: at an edge
  the box was lifted by a corner that is beyond the polygon, lost the ground, fell, was lifted
  again. At 30 pictures a second hops of up to 20 units, at 600 the player hung at the edge while
  the fall speed grew. Now the corners count only as deep as the polygon's part inside the box.
- cshell.dll 0x1005abd0 drops a way shorter than 0.1 unit: many a picture's at a high rate. Kept and
  added to the next one.
- The speed limit comes before the whole frame's acceleration: 330, 305, 286 units/s at 30, 60, 600
  pictures a second. The player's movement now runs in steps of at most 4 ms: 286 at each.

The same scripted walk, all ways up and down added, at 30 / 60 / 600 pictures a second: 415 / 539 /
4474 units before (stuck at 600), 292 / 310 / 324 now. Left: at 600 single pictures (3 ms) off the
ground on slopes, about 6 %, not visible. `--player-log=file` writes place, speed and camera
of every picture.

### An uneasy picture at 30 pictures a second (2026-12-30)

- Measured even before the fixes: the time between pictures (33.3 ms +- 0.2), the game's time step.
- Uneven: the walk (above: 15 % too fast, hops of 20 units, the camera with it), and the mouse. Our
  DirectInput buffer holds 256 events a device; a mouse with 8000 reports a second fills it in 16 ms
  and the rest of the picture's motion was lost: a turn of 1709 degrees became 827 at 30 pictures a
  second. Motion of the same millisecond is now one event (`add_motion` in dinput.rs): 1709 at 30,
  each picture's turn the same within 3 %. At 1000 reports nothing was lost before either.
- Not tested: fullscreen, and by hand with a real mouse.
- Possible still: at a low Max FPS the finished picture waits for its turn (about 31 of 33 ms), so what
  is seen is a picture older than it need be. Drawing after the wait would halve that.

### HUD icons and texts (2026-12-30)

The game draws its 2D for 480 rows; the renderer enlarged it with every texel a square.

- 2D rectangles of one unfiltered texture without depth, and DirectDraw blits onto the picture, are
  smoothed (`Enlarged` in d3d.rs): Catmull-Rom out of 4x4 texels, none from outside the drawn
  rectangle, colours weighted by alpha.
- The HUD's icons are 24x24 (`INTERFACE/PHOTOS/.../X_SM.PCX`), the weapon choice's 48x48 (`X.PCX`).
  The renderer now gets the large one for the small one (`Game::finer_texture`, `src/icons.rs`),
  recognised by its pixels: d3d.ren has them in the top left of a 32x32 tile, colours up to 17 of 255
  lower (cut to 16, then to 15 bits). All 73 have a large one.
- What a rectangle shows (`Enlarged::texels`) goes with its vertices, not as a uniform: letters stay
  one batch. Old and new in turns, five runs each: 3.75 and
  3.81 ms a picture (median), the runs of either 3.5 to 4.0 (OBS was running).
- `--shot` stopped after the first pictures in four of about 30 runs, while the game ran on at 870
  pictures a second without handing any over: as a minimised
  window would, but that is a guess: with the window watched all pictures were written.

### Widescreen and high resolution (2026-12-29)

- The game runs at 480 rows and as many columns as the window's shape gives (`src/wide.rs`:
  640 at 4:3, 854 at 16:9, 1146 at 3440x1440, 1920 at most), so menus, texts and the displays keep
  their size; the kit draws that at the window's resolution. The displays lie at the edges, the
  menus and the loading screen in the middle, beside them the game's own menu colour.
- The view keeps its height and gets wider (90 to 106 degrees at 16:9, 121.6 at 21:9), zoom and
  cutscenes too: the camera's field of view is widened for the time of one drawing (0x411510). The
  menus' camera (their figures) keeps its width instead and gets lower: the figures lie farther out
  the more columns there are.
- Masks: the scope stays round (its slight oval is the original's), black beside it; diving mask,
  space visor and noise are widened with the view.
- Another shape of the window, or Widescreen on and off, is taken 0.3 s later in the running game:
  the renderer starts anew as after the game's own display menu, then an open menu page is opened
  again (it places its lines only then). Not while a film plays or a level loads: after it.
- **The renderer has to be loaded anew.** d3d.ren frees its vertex buffer at the end but keeps the
  size, and drew no walls when started again. Windows gives a DLL fresh data with every load; so
  does the kit now (`module::detach`: DllMain's end, then the data as in the file).
- The game's own display menu is given only the size that fits (`Game::display_modes`) and then
  has no line for the resolution; leaving it changes nothing (0x1000e6d0).
- Resolution, Fullscreen, Widescreen and Anti-aliasing are in the F10 menu and the launcher.
- Checked with screenshots (`target/wide/`: go.py, runs.txt; never commit) at 1280x960, 1280x720
  and 1720x720: menus, briefing, loading, first cutscene, play, scope, the masks (put up by hand,
  not met in play), the mouse in the menus, changes of the window in menu and play.
- Unlimited, saved game in the hall: 262 pictures a second at 640x480, 249 at 2560x1440 (one run
  each).
- The weapon in the hand has a field of view of its own (the camera's and 20 to 35 degrees more),
  and d3d.ren sizes it by the tangent of the sum, not by one over it as the rest of the view: with
  the widened view it was drawn too wide. What it adds is put right for the time of its drawing
  (0x10017c44). At 4:3, 16:9 and 21:9 it now covers the same pixels, counted from the middle.
- cshell.dll divides the size of every particle by the screen's width: smoke, sparks and muzzle
  flashes shrank with the columns. Put right when they are drawn (0x1000e090). Bright pixels of the
  rifle's flash: 25000 at 4:3; at 21:9 10000 before, 25000 now (two runs each).
- Fullscreen works (seen by the player, 2026-12-29). **Open:** Alt+Enter in the running game was
  not reported on.

### Anti-aliasing for leaves and cables (2026-12-29)

- Palms, ferns, cables and awning fringes are cut out of their triangles by the alpha test
  (alpha > 60h, depth tested and written). The test was one answer for a whole pixel, so
  multisampling did nothing for them.
- Now the shader runs at each sample for these draws only (`d3d::Cut::Sampled`: a second program
  with `sample in`, the texture read from a mipmap finer by the samples). Without
  GL_ARB_gpu_shader5 the way of Black & White: how much of the pixel is inside is guessed from the
  alpha and its change, and GL's alpha to coverage picks the samples (`Cut::Covered`; the edges a
  little dotted). Not for draws without a depth test (2D).
- Setting "Smooth leaves" (F10 menu and launcher, `SmoothCutouts`, on by default; needs
  Anti-aliasing). For one run: `--smooth-cutouts=0`; `--cut-coverage` forces the second way.
- Surfaces with a lightmap (the fringes) are drawn twice, the second time only at equal depth and
  without the test: it meets the same samples, no seams (seen in screenshots).
- Checked (`target/aa/`: go.py, world.sh, cmp.py; never commit): the first view of m01s01 at 2x,
  4x, 8x and the second way at 4x; test `cutouts_are_antialiased`. Turning by a fraction of a
  pixel a step before the plants in m01s02 (854x480, 4x): a pixel's jumping back and forth 22.3 before,
  18.4 now, the wall beside them the same. Time between two pictures at 2560x1440 there, three
  runs each: medians 4.6 to 5.7 ms before and 4.4 to 5.0 now at 4x, 4.4 to 4.9 and 4.6 to 5.6 at
  8x: no difference beyond the runs' own.
- `autoexec.cfg` with `"runworld" "Worlds\m01s01"` starts a level directly (the engine removes the
  line at the end of the run).

### VSync and Max FPS (2026-12-29)

- `Game::before_flip` (`src/lib.rs`) waits in `frame_limit::pace` at every Flip, the turn handed
  over, so the other threads run on. Both are in the F10 menu and the launcher (Graphics), taken
  at once and saved. Defaults: VSync on, Max FPS the display's rate.
- For one run, not saved: `--vsync=0/1`, `--max-fps=<n>` (any number, 0 unlimited). **Measure
  with `--vsync=0 --max-fps=0`**, else the display's rate is the limit. `--picture-log=file` now
  has DirectDraw's pictures too, and the log's "perf:" lines the wait for the pace.
- Measured (`target/vsync/`: go.py, ana.py, runs.txt; never commit), window of 854x480 on the 240
  Hz display, saved game in the hall, one run each. Time between two pictures in ms:

  | | hall, fps | median | 1 % and 99 % | loading, s |
  |---|---|---|---|---|
  | unlimited | 186 | 4.97 | 2.82, 12.46 | 5.9 |
  | default (240 Hz) | 176 | 4.46 | 3.03, 12.53 | 5.3 |
  | VSync, 144 | 142 | 8.30 | 4.16, 9.96 | 5.4 |
  | VSync, 60 | 60.0 | 16.67 | 16.63, 16.70 | 5.6 |
  | no VSync, 60 | 60.0 | 16.67 | 16.62, 16.69 | 5.8 |

  The menu at the default: 240 a second, 4.05 to 4.25 ms. The logo films and the start of the menu
  after them take the same time unlimited, at the default and at 30 (the menu begins to
  load 51 s after the first picture).
- **Open:** fullscreen (there the driver keeps a picture ready, `gl::set_queue`) and the 480 Hz
  display were not tried: test runs stay in the background, and `set_fullscreen` does nothing there.

### Saving and loading (2026-12-27)

- Files in `Save`: Save0000.ini (the list: world, title, time), Quick.sav, Reload.sav
  (autosave), SlotNN.sav, Kpalv.sav (what is kept over a level change), Summary.sav. A saved
  game is 590 KB to 1.25 MB. Saving takes 0.13 to 0.25 s, the first load about 5 s, later
  ones about 1 s. Functions: `data/symbols.txt`; runs: `target/re_saves/runs.txt`.
- After loading the magazine is full, as in the original code. No ammunition is lost.
- The list showed UTC: we answered UTC for local time and no time zone. Now `TimeZone` in
  `kernel32.rs` is the one source for GetLocalTime, GetTimeZoneInformation,
  FileTimeToLocalFileTime and back (today's offset, as in Windows). On Linux it is worked out
  of localtime_r. The .ini holds UTC (time_t), so older saves show the right time too.
  Picture: `target/timezone/save_list.png` (runs.txt).
- `--record` and savestates do not hold the date and time: a replay sees the clock of its own
  day, as before.

### The logo films (2026-12-27)

- binkw32.dll of CD 1 is compiled along (0x53000000, 659 functions). `prepare` takes it from
  the CD image into the game folder, for older installations too. It is not in `required`: when
  it is missing, or is not the CD's (SHA-256), `Game::dlls` leaves it out, the engine's
  LoadLibraryA fails and the game goes on to the menu. The films stay in the image (mount
  `Movies`); without them the menu comes as well.
- `--no-video` adds `+DisableMovies 1` to the engine's command line. It is not saved in
  autoexec.cfg.
- **Scripted runs:** with the films the menu comes about 45 s later (first seen at 55.4 s
  instead of 10.7 s, code compiled already). `--no-video` keeps the times of "The first
  mission"; without it add 45 s to every time.
- Miles: at a film's end Bink loads 0 bytes and fills until AIL_sample_buffer_ready says -1
  (0x1000893a-0x10008ae3). We went on asking for the buffer, so it never left that loop.
  mss32.dll 6 (0x21114100, 0x21114180, mixer 0x21111be0): ready gives each buffer out once (0,
  1, then the one that is over when the other begins); a load of 0 bytes marks the end and
  leaves the status; the sample is done when the buffer before it is over. Without the end
  loaded it stays "playing" and waits. Now so in `miles.rs` (`Stream`), with a test.
  Not as there: a buffer loaded without having been asked for is not asked for again.
- AIL_sample_buffer_info answers 1 in the original when the sample has run dry. Tried and taken
  back: Bink then adds silence and holds the film. With four games at once that made up to
  7 breaks of 0.6 s in a run; the probe build, which answers 0, had none at the same load.
- **Films froze on a busy computer (2026-12-28, fixed).** Bink's clock is timeGetTime;
  BinkCopyToBuffer (0x10008e19) leaves out every picture once the film is more than two late, and
  only a reported gap in the sound (0x1000897c) sets the clock anew. We never reported one. Now
  `sample_buffer_info` answers 1 once the gaps add up to 100 ms (`BEHIND_LIMIT`, not while
  stopped nor at the end; test in `miles.rs`), and the hook `open_film` sets Bink's no-skip flag.
  Measured (`target/re_bink/`: lrun.py, ana.py, runs Zo*, Zn*), 8 threads of load on the game's
  two processors:

  | first film | before, 3 runs | now, 5 runs |
  |---|---|---|
  | one picture stands for | 12.0 / 13.1 / 14.6 s | 1.0 s at most, 0 to 4 pauses over 0.5 s |
  | pictures left out of 139 | 107-109 | 0 |

  Without load (one run, all three films): no picture left out, no pause over 0.5 s, no gap in
  the sound within a film.
- Checked (`target/bink/`: runs.txt, go.py, pictures; never commit): three runs with all films,
  in windows of 1280x960 and 1600x1200, sound recorded: no gap of 20 ms or more within a film.
  Escape, Space and click each skip a film. A new installation, an older one without the DLL, CD 1
  without the DLL and without Movies all reach the menu or the films. All ended with exit code 0.
- Open: nobody has listened to the films or compared them with the original on Windows; Linux
  not tried; the pad's A does not skip (`Game::video_playing`).

### For recomp_kit (general, made here)

- Miles streams as in mss32.dll 6: the end by a load of 0 bytes, buffers given out once
  (`Stream` in `miles.rs`), `dshow::no_video` public. Other games' streams were not run with it.

- `Game::ddraw_rgb565` and `Game::d3d_dxt_textures` default to false. DirectDraw
  honours explicit masks, including 555/565 blits at equal depth. GDI surface DCs
  use those masks and device-dependent cursors follow the display format.
- DXT textures use native S3TC where available, with RGBA decoding per level as a
  fallback. Preserve supplied mip chains, invalidate uploads on lower-level writes
  and check actual DXT1 transparent selectors. Compressed locks and copies support
  full levels. Reject incompatible copies, fills, keys and DCs on compressed targets.

- `dxt.rs` and FourCC surfaces, `mp3.rs`, Miles: resume from a position, user data over init,
  decoded files kept by content with a limit, AIL_set_3D_sample_distances@12.

- Direct3D 7 over the Direct3D 6 device, untransformed vertices, `Game::d3d_pixel_shift`,
  the Miles additions, the imports above, `--trace-api=<parts>`.

- `win32::rez` (LithTech .REZ reader, with tests), `Game::prepare`, `Game::command_line`,
  `setup::disc_images` (used by `vfs`), `setup::data_track` public.

- DirectInput: EnumObjects and SetDataFormat for keyboard and mouse (`dinput.rs`).
- The temp folder: GetTempPathA answers the game's folder, and empty .TMP files of earlier
  runs are removed at the first call.
- `--background`: the window stays hidden until it is placed on its display.
- Direct3D in `d3d.rs` shares state across threads for the active device, restores defaults
  on creation and snapshots each draw independently of the thread's GL context.
- Fewer read-backs and loads of a Direct3D target, `--readback-log`, and the GL tests
  ("Reading the picture back"). A Lock in a larger window keeps the picture fine
  (`d3d::lock_picture`).
- Local time and the time zone (`TimeZone` in `kernel32.rs`, windows-sys feature
  Win32_System_Time).
- GL: a guest thread that ends deletes what it drew with and hands its context on; its stack goes
  back to the heap. `--mem-log`. (Glide's and the other renderers' objects of such threads are
  not deleted yet.) Freed stacks change where later blocks lie: try Future Cop's savestate check.
- Miles: AIL_sample_buffer_info reports long breaks. Other games with Bink were not run with it.
- FreeLibrary: a game DLL's DllMain at the end and fresh data at the next load (`module.rs`).
- Anti-aliasing of what the alpha test cuts out (`d3d::Cut`, `options::smooth_cutouts`).
- `Game::display_modes`; `window::open_size`; a frame of almost the window's shape covers it
  (`fit_as`); Direct3D tells the mouse the game's size (`set_screen` in `d3d::show`); `d3d::black`;
  screenshots end at the window; script items `size@WxH` and `point@x,y` (window pixels).
- When done, DirectMusic.
- Copying these to recomp_kit needs the user's word.
