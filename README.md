# Video Editor

A standalone desktop video editor, extracted from the editor in [Cap](https://github.com/CapSoftware/Cap). The app opens straight into a blank project: import video and audio clips, arrange them on the timeline, and export.

Everything that was not the editor has been removed: screen recording, screenshots, meetings, notes, the web app, the mobile app, the browser extension and Cap's cloud services.

## Layout

- `apps/desktop-gpui`: the editor app (native Rust with a [GPUI](https://www.gpui.rs/) interface, its own Cargo workspace).
- `crates/*`: the media engine: `editor` (playback, audio), `rendering` (GPU compositing), `project` (the project and timeline format), `export`, plus decoding, encoding and audio crates.
- `scripts/`: setup and packaging scripts.

## Building on Windows

Requirements: Node 24+, Bun 1.4.4, Rust via rustup, and Visual Studio 2022 Build Tools with the C++ workload plus the "C++ Clang tools" and "C++ CMake tools" components.

```powershell
bun install
bun run cap-setup
bash scripts/prepare-gpui-dependency.sh
cd apps/desktop-gpui
cargo build
```

`cap-setup` downloads FFmpeg, DXC and ONNX Runtime into `target/`. `prepare-gpui-dependency.sh` checks out the patched gpui next to this repository (`../zed-cap`). The first build takes about ten to fifteen minutes.

To run it, put the native libraries on the path:

```powershell
$env:Path = "$PWD\..\..\target\debug;$env:Path"; .\target\debug\cap-gpui.exe
```

Set `CAP_GPUI_APP_DATA_DIR` to keep a development build's projects and settings apart from an installed copy.

## License

Derived from Cap, Copyright (c) 2023-present Cap Software, Inc.

- Code in the `cap-camera*` and `scap-*` crate families is licensed under the MIT License. See [licenses/LICENSE-MIT](licenses/LICENSE-MIT).
- Third-party components are licensed under the original license provided by their owner.
- All other content is available under the AGPLv3 license as defined in [LICENSE](LICENSE).
