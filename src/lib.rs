//! The Operative: No One Lives Forever recompiled to native code with recomp_kit: who the game is and where it goes beyond
//! plain Windows. The program (main.rs) runs it; the launcher (launcher/) shows its settings.

pub mod hooks;
mod icons;
mod motion;
mod render;
mod wide;

use recomp::smc::SmcSpec;
use recomp::ver::Version;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use win32::{Game, Identity};

/// The versions of the game's EXE this port knows; the first is the reference version: every
/// address in this crate (hooks, symbols.txt) is one of its addresses (`Us(0x...)`).
static VERSIONS: [Version; 1] = [Version {
    // lithtech.exe of the US release (2000-10-08), the engine. NOLF.exe next to it is only the
    // launcher (and carries the CD's copy protection); the port starts the engine itself
    sha256: "60af3a80d91c45300ad977b788919b5cf8ba347bc5e45537f89423f34b319300",
    name: "US",
    map: None,
}];

static ID: Identity = Identity {
    title: "The Operative: No One Lives Forever",
    version: env!("CARGO_PKG_VERSION"),
    exe: "lithtech.exe",
    versions: &VERSIONS,
    // where the original installer put the game (GetModuleFileName answers with it)
    install_dir: r"C:\Program Files\Fox\No One Lives Forever",
    // the game folder's name in game_files (and on the CD, if the CD has one)
    folder: "Game",
    cd_folder: Some("Game"),
    // the CD's volume label and serial, if the game checks for its CD (GetVolumeInformationA)
    cd: None,
    // a game on several CDs, or with editions (languages) whose CDs differ: one
    // `win32::game::Edition` each, with its name, title, the names of its EXE's versions, its
    // CDs' volume labels in order (&["GAME1", "GAME2"]: the launcher then keeps an image of
    // each, and `mounts` can show the game their files) and the folder on its CDs ("": the
    // top). One edition is installed at a time (`setup::change_edition`). Empty: one CD
    editions: &[win32::game::Edition {
        name: "US",
        title: "The Operative: No One Lives Forever",
        versions: &["US"],
        // CD 1 has the engine (Game) and Data\NOLF.REZ, CD 2 Data\NOLF2.REZ
        discs: &["Nolf Disc 1", "NOLFDISC2"],
        cd_dir: "",
    }],
    computer_name: "PC",
    // the engine reads no registry (no advapi32 import); the installer's key, for the port's
    // own settings
    registry_key: r"HKEY_LOCAL_MACHINE\Software\Monolith Productions\No One Lives Forever\1.0",
    registry_seed: &[],
    // files and folders next to the EXE without which the game cannot start
    required: &[
        "d3d.ren",
        "server.dll",
        "ltmsg.dll",
        "autoexec.cfg",
        "defaults.cfg",
        "defctrls.cfg",
    ],
    // other files kept in the game folder: the game's DLLs taken out of NOLF2.REZ (`rez_dlls`),
    // the movie player's (`bink`)
    game_files: &["cshell.dll", "cres.dll", "object.lto", "sres.dll", BINK],
    // a file in the CD's video folder, if the game has videos there
    video_marker: None,
    // the game is on its CD only inside InstallShield cabinets (data1.cab): the file groups
    // not installed from them, e.g. Some(&["Uninstal Files", "AVI Files"]); None: the files
    // lie on the CD as they are
    cab_left_out: None,
    // the game is on its CD only inside an InstallShield 3 archive (`rtools isz` lists it):
    // its path on the CD, e.g. Some("SETUP/DATA.Z")
    z_archive: None,
    // network discovery (DirectPlay over UDP): 8 bytes of the game's own, question and answer
    net_magic: (b"GAMENET?", b"GAMENET!"),
    log_file: "no_one_rusts_forever.log",
};

/// The game's own code, which CD 2 has only inside Data\NOLF2.REZ, at its top: the client
/// (cshell.dll) and its texts and pictures (cres.dll), the server's objects (object.lto) and
/// texts (sres.dll). The engine copies each out of the .REZ and loads the copy; here they are
/// taken out once and compiled with the engine.
const REZ_DLLS: [&str; 4] = ["cshell.dll", "cres.dll", "object.lto", "sres.dll"];
/// the .REZ files on the CDs (CD, path), in the order the launcher names them
const REZ: [(usize, &str); 2] = [(0, "Data/NOLF.REZ"), (1, "Data/NOLF2.REZ")];

/// Take `REZ_DLLS` out of CD 2's NOLF2.REZ into the game folder (each under another name
/// until it is whole).
fn rez_dlls(game_dir: &Path) -> Result<(), String> {
    if REZ_DLLS.iter().all(|n| game_dir.join(n).is_file()) {
        return Ok(());
    }
    let (disc, path) = REZ[1];
    let (file, image) = on_disc(disc, path)?;
    let fail = |e: std::io::Error| format!("Cannot read {path} on {}: {e}", image.display());
    let mut rez = win32::rez::Rez::open(file).map_err(fail)?;
    eprintln!("setup: taking the game's DLLs from {path} on {}", image.display());
    for name in REZ_DLLS {
        let f = rez
            .find(name)
            .cloned()
            .ok_or_else(|| format!("{path} on {} holds no {name}", image.display()))?;
        let bytes = rez.read(&f).map_err(fail)?;
        put_file(game_dir, name, &bytes)?;
    }
    Ok(())
}

/// The file `path` in the image of CD `disc`, and that image.
fn on_disc(disc: usize, path: &str) -> Result<(win32::iso::IsoFile, PathBuf), String> {
    let (n, label) = (disc + 1, ID.editions[0].discs[disc]);
    let image = win32::setup::disc_images()
        .get(disc)
        .cloned()
        .flatten()
        .ok_or_else(|| {
            format!(
                "The image of CD {n} ({label}) was not found. It holds {path}, a part of the \
                 game. Put it next to the image of the other CD and start again."
            )
        })?;
    let track = win32::setup::data_track(&image);
    let mut iso = win32::iso::Iso::open(&track)
        .ok_or_else(|| format!("{} is not a CD image", image.display()))?;
    let mut at = iso.root();
    for part in path.split('/') {
        at = iso
            .get(&at, part)
            .ok_or_else(|| format!("{} holds no {path}: is it CD {n}?", image.display()))?;
    }
    let file = iso
        .open_file(&at)
        .map_err(|e| format!("Cannot read {path} on {}: {e}", image.display()))?;
    Ok((file, image))
}

/// Write a file into the game folder, under another name until it is whole.
fn put_file(game_dir: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    let to = game_dir.join(name);
    let part = game_dir.join(format!("{name}.part"));
    std::fs::write(&part, bytes)
        .and_then(|()| std::fs::rename(&part, &to))
        .map_err(|e| format!("{}: {e}", to.display()))
}

/// The player of the logo films (CD 1, `MOVIES`), compiled with the engine, which loads it by
/// name and does without the films when it cannot.
const BINK: &str = "binkw32.dll";
/// where CD 1 has it, and the films
const BINK_ON_DISC: (usize, &str) = (0, "Game/binkw32.dll");
const MOVIES: (usize, &str) = (0, "Movies");
/// The one on the CD. Another file is not loaded: nobody has tried whether it compiles.
static BINK_VERSIONS: [Version; 1] = [Version {
    sha256: "6b33d3f6a522f08be15bf57a9af39aa6bcaaea3233e37b8dd66447a8f8871b59",
    name: "US",
    map: None,
}];
/// Whether the game folder has it (`prepare`; `dlls` names it only then).
static HAS_BINK: AtomicBool = AtomicBool::new(false);

/// Take `BINK` from CD 1 if the game folder lacks it (one set up before the port played the
/// films, too). Whether it is there now, and is the known one.
fn bink(game_dir: &Path) -> Result<bool, String> {
    let known = |data: &[u8]| recomp::ver::of_exe(&BINK_VERSIONS, data).is_some();
    let file = game_dir.join(BINK);
    if !file.is_file() {
        let (disc, path) = BINK_ON_DISC;
        let (mut from, image) = on_disc(disc, path)?;
        let mut bytes = Vec::new();
        from.read_to_end(&mut bytes)
            .map_err(|e| format!("Cannot read {path} on {}: {e}", image.display()))?;
        if !known(&bytes) {
            return Err(format!("{path} on {} is not the known one", image.display()));
        }
        eprintln!("setup: taking {path} from {}", image.display());
        put_file(game_dir, BINK, &bytes)?;
        return Ok(true);
    }
    let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    if known(&bytes) {
        Ok(true)
    } else {
        Err(format!("{} is not the one of CD 1", file.display()))
    }
}

// FontData.fnt is generated by cshell. In the 1.01 cache, a 555 display splits
// NUMBERFONTFORE's double quote at column 12. A rebuilt 565 cache has no such
// boundary, so it survives subsequent starts without a separate version marker.
fn split_number_font(data: &[u8]) -> bool {
    const RECORD: usize = 0x3f4;
    let Some((header, records)) = data.split_at_checked(8) else {
        return false;
    };
    header[..4] == 1.01_f32.to_le_bytes()
        && records.len() % RECORD == 0
        && header[4..] == ((records.len() / RECORD) as u32).to_le_bytes()
        && records.chunks_exact(RECORD).any(|r| {
            r.starts_with(b"INTERFACE\\\\FONTS\\\\NUMBERFONTFORE.PCX\0")
                && r[256..272] == [0, 7, 12, 17].map(u32::to_le_bytes).as_flattened()[..]
        })
}

fn refresh_font_cache(dir: &Path) -> std::io::Result<()> {
    let path = dir.join("FontData.fnt");
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() <= 8 + 0x3f4 * 256 => {
            if split_number_font(&std::fs::read(&path)?) {
                std::fs::remove_file(path)?;
            }
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    Ok(())
}

pub struct MyGame;

impl Game for MyGame {
    fn identity(&self) -> &'static Identity {
        &ID
    }

    fn functions(&self, img: &recomp::image::Image) -> Vec<(u32, u32, String)> {
        // a Ghidra export, when there is one (only function boundaries: fine to commit):
        // recomp::image::load_functions(include_str!("../data/functions.json"))
        // or read at run time from a command-line option (`config::env("FUNCTIONS")` is
        // `--functions=<file>`):
        // let path = recomp::config::env("FUNCTIONS").unwrap_or_else(|| "data/functions.json".into());
        // recomp::image::load_functions(&std::fs::read_to_string(&path).unwrap())
        let mut code = recomp::discover::Code::new(img);
        let mut seeds = vec![(img.entry, "entry".into())];
        // the DllMain and exports of the game's DLLs (`dlls`), else they are never compiled
        seeds.extend(win32::platform::module::seeds());
        // every hooked function (some are called only through a pointer)
        seeds.extend(hooks::all().into_iter().map(|(a, _)| (a, format!("hook_{a:x}"))));
        recomp::discover::find_functions(&mut code, &seeds)
    }

    fn smc(&self) -> SmcSpec {
        // self-modifying code beyond `mov [code], x` (see `rtools smc`). A game that copies
        // code variants from a table over its own code (a software renderer for the 555 and
        // 565 pixel formats) names the table, an address of the reference version:
        // SmcSpec {
        //     patch_tables: vec![recomp::smc::PatchTable { at: recomp::ver::Us(0x48ea20).at(), variants: 2 }],
        //     imm_fields: Vec::new(),
        // }
        SmcSpec::default()
    }

    fn prepare(&self, game_dir: &Path) -> Result<(), String> {
        rez_dlls(game_dir)?;
        // without it the game starts all the same, only without the films
        let bink = bink(game_dir).unwrap_or_else(|e| {
            eprintln!("setup: no logo films: {e}");
            false
        });
        HAS_BINK.store(bink, Ordering::Relaxed);
        refresh_font_cache(game_dir).map_err(|e| format!("FontData.fnt: {e}"))
    }

    fn ddraw_rgb565(&self) -> bool {
        true
    }

    fn display_modes(&self) -> Option<Vec<(u32, u32)>> {
        Some(wide::modes())
    }

    fn d3d_dxt_textures(&self) -> bool {
        true
    }

    fn d3d_smooth_dxt1(&self) -> bool {
        win32::platform::options::SMOOTH_DXT1.get()
    }

    fn finer_texture(&self, px: &[u32], w: u32, h: u32) -> Option<Vec<u32>> {
        icons::finer(px, w, h)
    }

    fn options(&self) -> Vec<win32::platform::options::Page> {
        use win32::platform::options;
        vec![options::Page {
            title: "Graphics",
            rows: vec![
                options::window_size(),
                options::fullscreen(),
                options::widescreen(),
                options::anti_aliasing(),
                options::smooth_cutouts(),
                options::vsync(),
                options::max_fps(),
                options::smooth_dxt1(),
            ],
        }]
    }

    /// Each picture waits for its turn (VSync, Max FPS). The client takes its time step from
    /// the clock and the server's steps are kept by `hooks`, so any rate will do. The turn is
    /// handed over meanwhile: while the loading screen waits, the level loads on.
    fn before_flip(&self) {
        use win32::platform::{frame_limit, tween::Pacer, without_turn};
        static PACER: Pacer = Pacer::new();
        wide::picture();
        without_turn(|| frame_limit::pace(&PACER, std::time::Duration::ZERO));
    }

    fn dlls(&self) -> &'static [(&'static str, u32)] {
        // the engine's parts and the game's own code (`REZ_DLLS`). Each wants 0x10000000,
        // inside our heap: they go above it, by their relocations
        const DLLS: &[(&str, u32)] = &[
            ("ltmsg.dll", 0x5000_0000),
            ("d3d.ren", 0x5010_0000),
            ("server.dll", 0x5020_0000),
            ("cres.dll", 0x5030_0000),
            ("sres.dll", 0x5040_0000),
            ("cshell.dll", 0x5100_0000),
            ("object.lto", 0x5200_0000),
            // the last: left out when the player's files lack it
            (BINK, 0x5300_0000),
        ];
        if HAS_BINK.load(Ordering::Relaxed) {
            DLLS
        } else {
            &DLLS[..DLLS.len() - 1]
        }
    }

    fn d3d_pixel_shift(&self) -> f32 {
        // the renderer draws a rectangle over pixels 0...n-1 from -0.01 to n-0.01
        0.49
    }

    fn command_line(&self) -> String {
        // as the launcher (NOLF.exe) starts the engine: the game's name and its .REZ files
        let rez: String = REZ
            .iter()
            .map(|(_, p)| format!(" -rez {}", p.rsplit('/').next().unwrap()))
            .collect();
        // --no-video: the game's own switch (cshell.dll 0x10035c80); it is not saved
        let films = if win32::platform::dshow::no_video() {
            " +DisableMovies 1"
        } else {
            ""
        };
        format!("{} -windowtitle \"{}\"{rez}{films}", ID.exe, ID.title)
    }

    fn mounts(&self) -> Vec<win32::platform::vfs::Mount> {
        // the .REZ files and the films stay in the CD images; the engine looks for them next to
        // itself (the installer put the .REZ files there)
        REZ.iter()
            .chain([&MOVIES])
            .map(|&(disc, path)| win32::platform::vfs::Mount {
                guest: format!("{}\\{}", ID.install_dir, path.rsplit('/').next().unwrap()),
                to: win32::platform::vfs::Target::Disc(disc, path),
            })
            .collect()
    }

    fn hooks(&self) -> Vec<(u32, recomp::rt::Hook)> {
        hooks::all()
    }

    fn on_start(&self) {
        recomp::image::set_symbols(include_str!("../data/symbols.txt"));
    }
}

/// The game, for the program (main.rs) and the launcher (launcher/).
pub static GAME: MyGame = MyGame;

#[test]
fn only_the_split_number_font_cache_is_stale() {
    let mut data = vec![0; 8 + 0x3f4];
    data[..4].copy_from_slice(&1.01_f32.to_le_bytes());
    data[4] = 1;
    let name = b"INTERFACE\\\\FONTS\\\\NUMBERFONTFORE.PCX";
    data[8..8 + name.len()].copy_from_slice(name);
    data[268] = 7;
    data[272] = 12;
    data[276] = 17;
    assert!(split_number_font(&data));
    assert!(!split_number_font(&data[..300]));
    data[272] = 17;
    data[276] = 34;
    assert!(!split_number_font(&data));
}

#[test]
fn the_movie_player_is_compiled_only_when_it_is_there() {
    let has = |b| {
        HAS_BINK.store(b, Ordering::Relaxed);
        let names: Vec<_> = GAME.dlls().iter().map(|d| d.0).collect();
        (names.len(), names.contains(&BINK))
    };
    let (without, with) = (has(false), has(true));
    HAS_BINK.store(false, Ordering::Relaxed);
    assert_eq!(without, (7, false));
    assert_eq!(with, (8, true));

    // a file that is not the CD's stays as it is and is not loaded
    let dir = std::env::temp_dir().join(format!("nolf_bink_test_{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join(BINK), b"MZ").unwrap();
    assert!(bink(&dir).is_err());
    assert_eq!(std::fs::read(dir.join(BINK)).unwrap(), b"MZ");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn temporary_files_and_extracted_modules_stay_out_of_the_install_directory() {
    use recomp::rt::{Cpu, ESP};
    use std::fs;
    use win32::platform::{self, cstr, host_path, mem, put_cstr};

    // Exercise the real path resolver and imports with an empty test installation.
    let root = std::env::temp_dir().join(format!("nolf_temp_test_{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let game = root.join("Game");
    fs::create_dir(&game).unwrap();
    win32::game::set(&GAME);
    assert!(platform::set_game_dir(game.clone()));
    platform::reserve_memory();
    let mut cpu = Cpu::new(mem());
    let stack = platform::alloc(640);
    cpu.r[ESP] = stack;
    let (dir, prefix, file) = (stack + 32, stack + 300, stack + 320);
    let mut call = |name: &str, args: &[u32]| {
        let import = platform::kernel32::IMPORTS.iter().find(|i| i.0 == name).unwrap();
        assert_eq!(import.1 as usize, args.len());
        for (i, &v) in args.iter().enumerate() {
            mem().wr32(stack + 4 + 4 * i as u32, v);
        }
        import.2(&mut cpu)
    };
    let needed = call("GetTempPathA", &[0, 0]);
    assert!((2..=260).contains(&needed));
    assert_eq!(call("GetTempPathA", &[needed, dir]), needed - 1);
    let path = cstr(dir);
    assert!(path.ends_with('\\'));
    let temp = host_path(&path);
    assert!(temp.is_dir() && temp.starts_with(&game) && temp != game);
    for name in REZ_DLLS {
        fs::write(game.join(name), b"installed").unwrap();
        put_cstr(file, &format!("{path}{name}"), 260);
        // GENERIC_WRITE, CREATE_ALWAYS, as when extracting from the archive.
        let h = call("CreateFileA", &[file, 0x4000_0000, 0, 0, 2, 0, 0]);
        assert_ne!(h, u32::MAX);
        assert_eq!(call("CloseHandle", &[h]), 1);
        assert!(temp.join(name).is_file());
        assert_eq!(fs::read(game.join(name)).unwrap(), b"installed");
    }
    put_cstr(prefix, "cres", 16);
    fs::write(temp.join("cre1.TMP"), b"keep").unwrap();
    assert_eq!(call("GetTempFileNameA", &[dir, prefix, 0, file]), 2);
    assert_eq!(host_path(&cstr(file)), temp.join("cre2.TMP"));
    assert!(temp.join("cre2.TMP").is_file());
    assert_eq!(fs::read(temp.join("cre1.TMP")).unwrap(), b"keep");
    assert!(!game.join("cre2.TMP").exists());
    platform::free(stack);
    fs::remove_dir_all(root).unwrap();
}
