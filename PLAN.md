# PLAN — The Operative: No One Lives Forever

The way through: recomp_kit's docs/GUIDE.md. Tick off what is done, note what was learned.
Framework in `crates/`: copied from recomp_kit e0aed7b 2026-12-25.

## 1. Start

- [x] EXE's SHA-256 in `VERSIONS`, `Identity` filled in (title, exe, folder, registry key)
- [x] functions found (`rtools missing <exe>` runs; or a Ghidra export in data/functions.json)
- [x] every instruction supported (`rtools missing` lists none; new ones go into recomp with a test)
- [x] imports listed (`rtools imports <exe>`); the missing ones noted at start (66, see below)

## 2. Window and menu

- [x] the game opens its window (it then stops at DirectDrawCreateEx: Direct3D 7 is next)
- [x] the main menu shows (`--shot`)
- [x] the menu answers to the mouse (`--input`: Single player, New Game, Easy leads to "Select mission"); keys not tried yet

## 3. Playing

- [ ] the first level starts and can be played as far as tested: walking, jumping, crouching,
  looking, the Escape menu, shooting and weapon change (scripted input and screenshots,
  2026-12-26). The start: cutscenes, then the first person view in UNITY's hall. Open: the
  level was not played through, and nobody has tried a real keyboard and mouse.
- [ ] sound, music, videos: speech and effects play (2026-12-26); DirectMusic starts in the
  main menu, corrections open; Bink still missing.
- [ ] saving and loading
- [ ] the whole game played through

## 4. Port

- [ ] setup from the CD or a CD image (`required`, `video_marker`)
- [ ] high resolution, widescreen, settings
- [ ] launcher in the game's look (`launcher/src/look.rs`)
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
  temp folder: GetTempPathA, GetTempFileNameA, LoadLibraryA). They have to be taken out of
  NOLF.REZ at setup and compiled with the EXE (`Game::dlls`).
- All of lithtech.exe (3921 functions found), d3d.ren (1168) and server.dll (2772) have
  .reloc, and `rtools missing` / `rtools simd` list no instruction the lifter lacks.
- What the kit lacks for this game: DirectDraw 7 / Direct3D 7 (d3d.ren: DirectDrawCreateEx;
  rustschweine has a `d3d.rs` for 7), DirectMusic (nowhere yet), Bink (binkw32.dll can be
  compiled along like Smacker; only the three logos need it), DLLs loaded while the game runs
  (LoadLibraryA / GetProcAddress answer "not available" for anything not compiled in), winsock
  (19 imports, multiplayer). Miles (88 imports, 3D providers and filters) is partly there.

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
- Speed in the menus: 180 to 235 pictures a second (window 1280x960, nothing tuned).
- Added for this: Miles' 3D listener (`miles::Listener`: place and direction, samples heard
  from there), AIL_set_3D_sample_info, AIL_decompress_ADPCM, the clock and the getters;
  filters, reverb, rooms and streams answer without doing anything (AIL_open_stream: 0).
  kernel32 OpenFile (OF_EXIST), GetProcessHeap, HeapCompact, HeapValidate,
  GetEnvironmentVariableA, EnumSystemLocalesA, FatalAppExitA; user32 LoadImageA,
  GetKeyboardLayout, MapVirtualKeyExA, MapWindowPoints; gdi32 Set/GetTextCharacterExtra
  (no spacing kept). `--trace-api=Window,Cursor` logs only imports with these parts in their
  name (all of them slowed the game too much to reach the menu).
- Open: Binkw32.dll (LoadLibraryA fails, no logo videos), winsock #4 #6 #18 #21 #151.
  DirectMusic: see "Go on here" and the state section below.

### The first mission (2026-12-26)

- The way there by script: `--input="30000:click@87,162 34000:click@87,162 38000:click@75,162
  42000:click@90,157 46000:click@588,445 51000:click@510,437 64000:Space"` (after a new build;
  16 s earlier when the code is compiled already). Space skips a cutscene, Escape opens the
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

Go on here: the state at the stop is in "### State at the stop (2026-12-26, late evening)"
below. Start there.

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

### State at the stop (2026-12-26, late evening)

Everything since commit fb29908 is uncommitted in the working tree. Also fixed:
`crates/recomp/tests/catch.rs` failed in the debug profile (now `wrapping_sub`).
Work in this order:

1. **Snow scene fog (2026-12-27).** Originally missing in 4 of 12 runs. cshell.dll takes
   FogEnable from the world at load (0x1007a180 -> 0x1007a5d0). Its loading screen draws on
   another thread (0x10041351). `d3d.ren` remembers changes globally (0x100316f1-0x1003174a,
   0x1008CA8C), but our Direct3D state was thread-local.
   Measured with a temporary trace on 431d89f in `target/fogfix/t5.log`. Thread 10 last set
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
   The independent eight-run check and frame rate comparison are still pending.

2. **DirectMusic.** The sequencer (`crates/win32/src/dmusic`) loads all 388 segments (381
   audible, 7 silent and meant to be). The COM objects (`crates/win32/src/platform/dmusic.rs`,
   hooked into `dshow.rs` and `dsound.rs`) are written; the developer was cut off by a usage
   limit before testing. Seen in one run: the menu's playlist starts in the right order
   (Silence, MedIntro, Med1, Med2 queued), and MedIntro and Med1 join on the same frame.
   Not verified: the rest of the playlist, the change into a mission, the exit, the sound
   itself. Open:
   - (a) of the findings of the comparison with real DirectMusic (`docs/DIRECTMUSIC.md`,
     section "Compared with real DirectMusic") only stopping and queueing are left: 1, 2, 15
     and 17. The engine's others are corrected (2026-12-27): all 46,544 notes without random
     ranges match (501 did not), the densest second costs about 11.5 ms CPU instead of 100.
     Not yet heard in the game;
   - (b) the test `platform::dmusic::tests::nested_load_and_player_lifetimes` fails: about
     line 1060 it asks for bank(8, false), a loop longer than the 4-sample test wave;
   - (c) `platform/dmusic.rs` indexes its tables with pointers from the guest and with
     instance ids: answer an error instead of a panic;
   - (d) QA in the game: playlist over 120 s with `--audio-out`; the way into the mission
     twice; "objects remaining" at the exit; frame rate with and without music
     (`MusicEnable 0`).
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

5. **Seen, not judged** for want of a reference: the column of weapon icons stays at the right
   edge; no muzzle flash seen on the revolver; E at a door gives a sound and no visible change.

6. After that: saving and loading, Bink, high resolution (sections 3 and 4).

Also learned:

- Scripted runs into play need Space at about 80, 95 and 108 s (two more cutscenes follow the
  first). Play starts from about 125 s with compiled code.
- The first mission's hall gives no weapon; the game's own cheat `mpkingoftehmonstars` (typed
  after T) does.
- Screenshots must go to `target/` inside the project, so that agents may open them.

### For recomp_kit (general, made here)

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
- When done, DirectMusic.
- Copying these to recomp_kit needs the user's word.
