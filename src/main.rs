//! The Operative: No One Lives Forever recompiled to native code with recomp_kit.
//!
//! ```text
//! no_one_rusts_forever [path to the EXE]     the game (default: game_files next to the program)
//! ```

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    win32::run(&no_one_rusts_forever::GAME)
}
