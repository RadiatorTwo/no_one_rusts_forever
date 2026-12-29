//! VSync and Max FPS (`frame_limit`) reach the game: in the menu, and at each picture shown.
//! A process of its own, since the game's folder (its registry file) is set once.

use no_one_rusts_forever::GAME;
use std::time::{Duration, Instant};
use win32::Game;
use win32::platform::{self, frame_limit};

/// How long the game takes for `n` pictures that cost nothing to draw.
fn pictures(n: u32) -> Duration {
    GAME.before_flip();
    let start = Instant::now();
    for _ in 0..n {
        GAME.before_flip();
    }
    start.elapsed()
}

#[test]
fn the_settings_hold_the_pictures_back() {
    let dir = std::env::temp_dir().join(format!("nolf_pace_test_{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    win32::game::set(&GAME);
    assert!(platform::set_game_dir(dir.clone()));

    let names: Vec<_> = GAME.options().iter().flat_map(|p| p.rows.iter().map(|r| r.name)).collect();
    assert!(names.contains(&"VSync") && names.contains(&"Max FPS"), "{names:?}");

    frame_limit::set_vsync(false);
    frame_limit::set_max_fps(60);
    let limited = pictures(12);
    frame_limit::set_max_fps(0);
    let free = pictures(12);
    std::fs::remove_dir_all(dir).unwrap();
    // 12 pictures at 60 a second: 200 ms
    assert!((190..400).contains(&limited.as_millis()), "{limited:?}");
    assert!(free < Duration::from_millis(50), "{free:?}");
}
