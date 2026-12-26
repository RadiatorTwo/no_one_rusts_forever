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

- [ ] the first level starts and plays: it starts (cutscenes, then the first person view in
  UNITY's hall, 2026-12-26); walking does not work yet, see "Go on here"
- [ ] sound, music, videos: speech and effects play (2026-12-26); DirectMusic and Bink missing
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
  folder GetTempPathA names. That is the game folder here, so it writes the same bytes over
  the files `prepare` made and then loads them by that path, which `module` knows. It works,
  but: every start rewrites 2 MB, and GetTempFileNameA leaves an empty `creN.TMP` in the game
  folder each time. Open: give it a temp folder of its own and answer LoadLibraryA from there
  by file name, or hook the copy away.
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
- Open: DirectMusic (CoCreateInstance of CLSID_DirectMusicPerformance fails, the game goes
  on without music), Binkw32.dll (LoadLibraryA fails, no logo videos), winsock #4 #6 #18
  #21 #151.

### The first mission (2026-12-26)

- The way there by script: `--input="30000:click@87,162 34000:click@87,162 38000:click@75,162
  42000:click@90,157 46000:click@588,445 51000:click@510,437 64000:Space"` (after a new build;
  16 s earlier when the code is compiled already). Space skips a cutscene, Escape opens the
  game's menu.
- White figures, wrong textures on the walls, 50 fps: most textures are DXT1/3/5. d3d.ren makes
  a system memory surface with the FourCC (DDPF_RGB left set beside it), compares dwLinearSize
  with the size it expects (0x1003a7e7) and blits it onto a 565/1555/4444 texture. CreateSurface
  gave a 555 surface, so it gave up and tried again at every draw (150000 surfaces a minute).
  Now `dxt.rs` and FourCC surfaces in `ddraw.rs`; 105 to 190 fps in the mission. DXT is not in
  EnumTextureFormats yet: with it the renderer would take the textures as they are, without
  the way over 16 bits.
- Sounds: MP3, as a raw stream (AIL_decompress_ASI) or in a WAVE file (tag 0x55): `mp3.rs`
  (symphonia). All was silent because LithTech never calls AIL_start_sample: it sets
  AIL_set_sample_ms_position and calls AIL_resume_sample. In the CD's mss32.dll resume also
  starts a sample that is done (0x21113e80, status 2), from its position, and AIL_init_sample
  keeps the user data (0x21113980). Now so in `miles.rs`. Checked with `--audio-out` (levels of
  menu, briefing, cutscene), not by ear.

Go on here:

- [ ] The keyboard does nothing in the mission. Seen: the engine applies each `rangebind` of
  autoexec.cfg by IDirectInputDevice::EnumObjects (from 0x4386ba) and we answer without calling
  the callback (`dinput.rs` KM_DEVICE: `ok`). At the end of its start it writes autoexec.cfg
  anew, without the bindings it could not apply (10002 -> 6373 bytes); from then on not even
  `enabledevice "##keyboard"` is in it. To do: EnumObjects for keyboard and mouse
  (DIDEVICEOBJECTINSTANCEA: the keys with their DIK as offset, x/y/z axis, "Button 0"...), look
  at what the callback reads, SetDataFormat with the engine's own format; then take
  autoexec.cfg from CD 1 (`Game/autoexec.cfg`) again: the one in game_files is without bindings.
- [ ] The fog is missing in some runs (snow scene of the first cutscene: blue fog in most runs,
  none and glaring snow in others, with the same build). Cause not known.
- [ ] With `--background` the window's display changed to the main one (480 Hz) in some runs.
- [ ] AIL_open_stream (0: not opened), 3D samples' resume and offset: made, not seen used.

### For recomp_kit (general, made here)

- `dxt.rs` and FourCC surfaces, `mp3.rs`, Miles: resume from a position, user data over init,
  decoded files kept by content with a limit, AIL_set_3D_sample_distances@12.

- Direct3D 7 over the Direct3D 6 device, untransformed vertices, `Game::d3d_pixel_shift`,
  the Miles additions, the imports above, `--trace-api=<parts>`.

- `win32::rez` (LithTech .REZ reader, with tests), `Game::prepare`, `Game::command_line`,
  `setup::disc_images` (used by `vfs`), `setup::data_track` public.
