# The Operative: No One Lives Forever in Rust

The Operative: No One Lives Forever (YEAR) recompiled to native code: your own copy of the game's EXE is translated to
the machine code of your computer when the program starts, and Windows and DirectX are
replaced by Rust code (OpenGL, winit, cpal, gilrs). Runs on 64-bit Windows and Linux.

Built with [recomp_kit](https://github.com/RadiatorTwo/recomp_kit).

## Playing

You need the PC version of the game. Download the release, unpack it, and put your CD image
(.iso or .bin) next to `no_one_rusts_forever.exe` or copy the CD into `game_files` (see
`game_files/README.txt`). Start `no_one_rusts_forever-launcher.exe`
(settings, backups, Play) or `no_one_rusts_forever.exe`.

## Building

```text
cargo build --release
cargo build --release --manifest-path launcher/Cargo.toml
```

## License

MIT (the code here). The game and its files belong to their owners and are not part of this
project.
