//! Game functions replaced by Rust functions. A hook gets the guest's registers (`Cpu`); its
//! arguments are on the guest stack above the return address (`win32::platform::arg(c, k)`).
//! `call_original(c, address)` runs the game's own function (it pops the return address
//! itself); a hook that does not call it must pop the return address (and, for stdcall, the
//! arguments) and set eax itself.
//!
//! Addresses are the reference version's (`Us(0x...)`), `.at()` gives their place in the
//! version that runs. Write what you learn about each function into data/symbols.txt.

use recomp::rt::{call_original, Cpu, Hook, EAX, ECX, ESP};
use recomp::ver::Us;
use win32::platform::{arg, guest_call, mem};

/// Every hook: (address in the version that runs, function).
pub fn all() -> Vec<(u32, Hook)> {
    let table: &[(Us, Hook)] = &[
        // (FRAME_WAIT, frame_wait),
        (UPDATE_MUZZLE_FLASH, update_muzzle_flash),
        (SERVER_UPDATE, server_update),
        (UPDATE_SERVER_SOUNDS, update_server_sounds),
        (UPDATE_CLIENT_WORLD, update_client_world),
        (UPDATE_MODEL, update_model),
        (OPEN_FILM, open_film),
    ];
    let all = table.iter().chain(&crate::wide::HOOKS);
    all.map(|&(a, h)| (a.at(), h)).collect()
}

// Example: the game's frame wait, where debug commands and savestates can run.
//
// const FRAME_WAIT: Us = Us(0x406a30);
//
// fn frame_wait(c: &mut Cpu) {
//     win32::platform::savestate::frame();
//     win32::platform::cheats::run_pending(c);
//     call_original(c, FRAME_WAIT.at());
// }

/// cshell.dll 0x100cbd20 (the DLL runs at 0x51000000, see `Game::dlls`): shows, places and
/// turns the player's muzzle flash, or hides it. thiscall, the weapon in ecx, one argument.
const UPDATE_MUZZLE_FLASH: Us = Us(0x510c_bd20);
/// lithtech.exe: a particle system's cull centre and radius from its place and the bounds of
/// its particles. cdecl, the object; writes nothing else.
const PARTICLE_CULL_SPHERE: Us = Us(0x45_ad40);

/// The muzzle flash in the weapon
const FLASH: u32 = 0x173c;
/// In the flash: its particle system (0: none), and whether the flash is hidden
const FLASH_PARTICLES: u32 = 0x70;
const FLASH_HIDDEN: u32 = 0x340;

/// The first shot has its flash too (missing in the original). The flash is drawn for one
/// frame, and the game draws that frame before the engine updates the particle systems. The
/// renderer then culls the flash by the centre of its last place, for the first shot the one
/// where it was made. So the centre is made right as soon as the flash is placed.
fn update_muzzle_flash(c: &mut Cpu) {
    let flash = c.r[ECX].wrapping_add(FLASH);
    call_original(c, UPDATE_MUZZLE_FLASH.at());
    let particles = mem().rd32(flash + FLASH_PARTICLES);
    if particles != 0 && mem().rd32(flash + FLASH_HIDDEN) == 0 {
        guest_call(c, PARTICLE_CULL_SPHERE.at(), &[particles]);
    }
}

/// lithtech.exe: opens a film with BinkOpen. thiscall, the film in ecx, three arguments (file,
/// flags, sound). Answers 0 when it is open.
const OPEN_FILM: Us = Us(0x40_1d30);
/// In the film: Bink's own (0: none). In that: the flags it was opened with
const FILM_BINK: u32 = 0x18;
const BINK_FLAGS: u32 = 0x20;
/// Bink's flag for showing every picture it decodes
const BINK_NO_SKIP: u32 = 0x8_0000;

/// The logo films do not freeze on a busy computer. Bink leaves out every picture as soon as
/// the film is more than two late, and stays late until a break in the sound sets its clock
/// anew: one picture stood for up to 23 s. With the flag the film runs on, a little late.
fn open_film(c: &mut Cpu) {
    let film = c.r[ECX];
    call_original(c, OPEN_FILM.at());
    let bink = mem().rd32(film + FILM_BINK);
    if c.r[EAX] == 0 && bink != 0 {
        let flags = mem().rd32(bink + BINK_FLAGS);
        mem().wr32(bink + BINK_FLAGS, flags | BINK_NO_SKIP);
    }
}

/// lithtech.exe: the server's frame (cutscene cameras, characters, physics, animations).
/// thiscall, the server in ecx, two arguments: flags and the client's time in seconds.
/// Answers 1 when all is well.
const SERVER_UPDATE: Us = Us(0x47_1630);
/// In the server: what is added to the client's time, and the time of its last update
const SERVER_TIME_OFFSET: u32 = 0x6b8;
const SERVER_LAST_TIME: u32 = 0x6d8;

/// The server's clock keeps to real time above 100 pictures a second (in the original it runs
/// ahead: 2.7 times too fast at 270). The engine takes no step below 10 ms, a shorter one
/// counts as 10. So the server waits until 10 ms have passed; the client goes on drawing.
/// (Shorter steps are no way out: the game's characters then walk at less than half speed.)
fn server_update(c: &mut Cpu) {
    let server = c.r[ECX];
    let float = |a| f32::from_bits(mem().rd32(a));
    let now = f32::from_bits(arg(c, 1)) + float(server + SERVER_TIME_OFFSET);
    if server_due(now, float(server + SERVER_LAST_TIME)) {
        return call_original(c, SERVER_UPDATE.at());
    }
    c.r[EAX] = 1;
    // the return address and the two arguments
    c.r[ESP] += 12;
}

/// Whether the server's next step is due. The times are whole milliseconds in f32 seconds, so
/// 10 ms may read as a little less. A clock that went back (a loaded game) is the engine's
/// business.
fn server_due(now: f32, last: f32) -> bool {
    !(0.0..0.0099).contains(&(now - last))
}

/// lithtech.exe: the server's sounds, the first thing moved in a step (called only from
/// 0x4717e1, before the objects). thiscall, the server in ecx, one argument: the step.
const UPDATE_SERVER_SOUNDS: Us = Us(0x47_1480);
/// In the server: the length of this step, and the game time with the step already added
const SERVER_STEP: u32 = 0x6b0;
const SERVER_GAME_TIME: u32 = 0x6cc;

/// The server's animations (0x466c5e) keep their speed, as the client's do in
/// `update_client_world`. They get the milliseconds the game time went on, which holds the
/// engine's limits for a step (10 to 200 ms) and nothing for an update that was left out.
fn update_server_sounds(c: &mut Cpu) {
    let server = c.r[ECX];
    whole_step(server + SERVER_GAME_TIME, server + SERVER_STEP);
    call_original(c, UPDATE_SERVER_SOUNDS.at());
}

/// lithtech.exe: what the client moves after drawing: models, particles, sprites, textures.
/// thiscall, the client in ecx, no arguments.
const UPDATE_CLIENT_WORLD: Us = Us(0x41_5bd0);
/// In the client: the length of this frame, and its time, in seconds
const CLIENT_FRAME_TIME: u32 = 0x1240;
const CLIENT_TIME: u32 = 0x1244;

/// In the client: its shell while a world runs, else 0
const CLIENT_SHELL: u32 = 0x14f4;
/// In the shell: the server's game time as last told, and how far it went on in this frame
const SHELL_SERVER_TIME: u32 = 0x18;
const SHELL_SERVER_STEP: u32 = 0x1c;

/// Animations keep their speed at every frame rate. The engine moves them by whole
/// milliseconds and drops the rest: 3 ms, in f32 seconds a little less, counted as 2 (16 %
/// slower at 300 pictures a second). Here each frame gets the milliseconds its clock went on:
/// the client's for models and sprites, the server's for the world's textures (0x415b83).
fn update_client_world(c: &mut Cpu) {
    let client = c.r[ECX];
    let shell = mem().rd32(client + CLIENT_SHELL);
    let frame = whole_step(client + CLIENT_TIME, client + CLIENT_FRAME_TIME);
    let step = (shell != 0).then(|| whole_step(shell + SHELL_SERVER_TIME, shell + SHELL_SERVER_STEP));
    call_original(c, UPDATE_CLIENT_WORLD.at());
    mem().wr32(client + CLIENT_FRAME_TIME, frame);
    if let Some(step) = step {
        mem().wr32(shell + SHELL_SERVER_STEP, step);
    }
}

/// lithtech.exe: ILTModel::UpdateMainTracker, for models the game moves itself (the loading
/// screen's, on a thread of its own). thiscall, two arguments: the model and the seconds.
const UPDATE_MODEL: Us = Us(0x44_fdb0);

/// The seconds are the difference of two whole milliseconds, without the clock itself: the
/// nearest whole number is the right one.
fn update_model(c: &mut Cpu) {
    let seconds = c.r[ESP] + 8;
    whole_step(seconds, seconds);
    call_original(c, UPDATE_MODEL.at());
}

/// `whole_ms` for the clock and the step at these addresses. The step as it was.
fn whole_step(clock: u32, step: u32) -> u32 {
    let float = |a| f32::from_bits(mem().rd32(a));
    let was = mem().rd32(step);
    mem().wr32(step, whole_ms(float(clock), float(step)).to_bits());
    was
}

/// The frame time that gives, times 1000 and cut off, the whole milliseconds between the frame
/// before and `now`. Worked out of the two times, so nothing adds up over many frames.
fn whole_ms(now: f32, frame: f32) -> f32 {
    let ms = |t: f32| (t as f64 * 1000.0).round();
    let whole = ms(now) - ms(now - frame);
    let time = (whole / 1000.0) as f32;
    // never just below the whole number
    if (time as f64) * 1000.0 < whole {
        time.next_up()
    } else {
        time
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The engine's clock at a picture: whole milliseconds, in f32 seconds.
    fn clock(start_ms: u64, fps: f64, n: u64) -> f32 {
        ((start_ms + (n as f64 * 1000.0 / fps) as u64) as f64 / 1000.0) as f32
    }

    #[test]
    fn server_time_is_real_time() {
        // at the start and after two hours
        for start in [20_000, 7_200_000] {
            for fps in [30.0, 60.0, 100.0, 120.0, 144.0, 300.0, 480.0, 590.0, 1000.0] {
                let first = clock(start, fps, 0);
                let (mut last, mut game) = (first, 0.0);
                for n in 1..=(20.0 * fps) as u64 {
                    let now = clock(start, fps, n);
                    if server_due(now, last) {
                        // the engine's own limits (0x471782)
                        game += (now - last).clamp(0.01, 0.2) as f64;
                        last = now;
                    }
                }
                let real = (last - first) as f64;
                assert!((game / real - 1.0).abs() < 0.01, "{start} {fps}: {game} of {real}");
            }
        }
        // a clock set back is not held up
        assert!(server_due(1.0, 50.0));
    }

    #[test]
    fn animation_time_is_real_time() {
        for start in [20_000, 7_200_000] {
            for fps in [30.0, 60.0, 144.0, 300.0, 590.0, 1000.0, 2000.0] {
                let (mut last, mut total) = (clock(start, fps, 0), 0);
                for n in 1..=(20.0 * fps) as u64 {
                    let now = clock(start, fps, n);
                    // as the engine does it (0x415d27)
                    total += (whole_ms(now, now - last) as f64 * 1000.0) as i64;
                    last = now;
                }
                assert!((total - 20_000).abs() <= 2, "{start} {fps}: {total} ms of 20000");
            }
        }
        assert_eq!(whole_ms(5.0, 0.0), 0.0);
    }

    /// What the engine makes of a time (0x415d2d, 0x466c5e).
    fn cut(time: f32) -> i64 {
        (time as f64 * 1000.0) as i64
    }

    #[test]
    fn whole_ms_does_not_drift_over_hours() {
        for hours in [0, 1, 3, 4] {
            for fps in [40.0, 60.0, 120.0, 240.0, 1000.0] {
                let start = hours * 3_600_000 + 1234;
                let (mut last, mut total) = (clock(start, fps, 0), 0);
                for n in 1..=(300.0 * fps) as u64 {
                    let now = clock(start, fps, n);
                    total += cut(whole_ms(now, now - last));
                    last = now;
                }
                assert!((total - 300_000).abs() <= 2, "{hours} h {fps}: {total} ms of 300000");
            }
        }
    }

    /// The server's own steps: some updates are left out, the others kept within the engine's
    /// limits. Its animations and the world's textures go on as far as its game time.
    #[test]
    fn server_animations_follow_the_game_time() {
        for hours in [0, 1, 3, 4] {
            // the server's clock is ahead of the client's after a game was loaded
            for offset in [0.0, 100.037] {
                for fps in [4.0, 40.0, 60.0, 77.0, 120.0, 240.0, 1000.0] {
                    let start = hours * 3_600_000 + 1234;
                    let first = clock(start, fps, 0) + offset;
                    let (mut last, mut game, mut told) = (first, first, first);
                    let (mut models, mut textures, mut left_out) = (0, 0, 0);
                    for n in 1..=(60.0 * fps) as u64 {
                        let now = clock(start, fps, n) + offset;
                        if server_due(now, last) {
                            let step = (now - last).clamp(0.01, 0.2);
                            last = now;
                            game += step;
                            models += cut(whole_ms(game, step));
                        } else {
                            left_out += 1;
                        }
                        // the shell's step (0x413c01): 0 when the server was left out
                        textures += cut(whole_ms(game, game - told));
                        told = game;
                    }
                    let went = (game as f64 - first as f64) * 1000.0;
                    let at = format!("{hours} h +{offset} {fps}: {went} ms");
                    assert_eq!(left_out > 0, fps > 100.0, "{at}");
                    assert!((models as f64 - went).abs() <= 60.0, "{at}, models {models}");
                    assert!((textures as f64 - went).abs() <= 2.0, "{at}, textures {textures}");
                    // below 5 pictures a second the engine's 200 ms hold the game back
                    let real = if fps < 5.0 { 48_000.0 } else { 60_000.0 };
                    assert!((went / real - 1.0).abs() < 0.01, "{at} of {real}");
                }
            }
        }
    }

    /// Steps without a clock: the nearest whole number, never one less after the cut.
    #[test]
    fn a_step_alone_is_rounded() {
        for ms in 0..20_000 {
            let step = (ms as f64 / 1000.0) as f32;
            for step in [step.next_down(), step, step.next_up()] {
                assert_eq!(cut(whole_ms(step, step)), ms, "{step}");
            }
        }
        // the loading screen's, measured
        assert_eq!(cut(whole_ms(0.123999596, 0.123999596)), 124);
    }
}
