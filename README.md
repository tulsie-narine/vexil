# Vexil

A desktop video editor for Windows. Vexil opens straight into a blank project: import your recordings, clips and music, layer them on the timeline, frame a face-cam in a circle, and export.

**[Download Vexil 1.0.0](https://github.com/tulsie-narine/vexil/releases/latest)**

## Install

1. Download `VexilSetup-1.0.0.exe` from the [latest release](https://github.com/tulsie-narine/vexil/releases/latest).
2. Run it. Windows may show a SmartScreen warning because the installer isn't code-signed yet: choose **More info**, then **Run anyway**.
3. Choose **Install for all users** (installs to `C:\Program Files\Vexil`, needs administrator rights) or **Install for me only** (no administrator rights needed).
4. Tick **Create a desktop shortcut** if you want one. Vexil also adds a Start menu entry.

To remove it, use **Settings > Apps > Installed apps > Vexil > Uninstall**.

There is also a portable zip (`Vexil-1.0.0-windows-x64-portable.zip`): unzip it anywhere and run `Vexil.exe`.

Vexil checks this repository for new releases when it starts. When one is out, an **Update available** button appears at the top of the editor.

## Features

- **Timeline with layers:** add as many video, image, text, shape, mask and audio tracks as you need. Drag a track up or down to change what sits in front, including tracks behind the main video.
- **Overlay videos:** picture-in-picture clips that fill their box and crop like the main video. Add rounding up to a full circle, a border in a solid colour or a gradient, and **Crop to square (1:1)** for a true circle. Use zoom and left/right and up/down sliders to frame a face inside it.
- **Audio:** waveforms on every clip with audio, per-clip volume and mute, any number of audio tracks, fades, and **Detach audio**. Detach audio is on the right-click menu of a main clip or an overlay video and moves the clip's sound to its own track.
- **Magic wand:** one click to brighten the picture and raise the volume.
- **Projects:** save, and save as, to a `.vexil` project. Projects from Cap (`.cap`) open too.
- **Import progress:** a percentage counter while a large file is being imported.
- **Export:** MP4 or GIF at the size and quality you choose.

## Building from source

Requirements: Windows 10 or 11 (x64), Node 24+, Bun 1.4.4, Rust via rustup, and Visual Studio 2022 Build Tools with the C++ workload plus the "C++ Clang tools" and "C++ CMake tools" components.

```powershell
bun install
bun run cap-setup
bash scripts/prepare-gpui-dependency.sh
cd apps/desktop-gpui
cargo build
```

`cap-setup` downloads FFmpeg, DXC and ONNX Runtime into `target/`. `prepare-gpui-dependency.sh` checks out the patched GPUI next to this repository (`../zed-cap`). The first build takes ten to fifteen minutes.

To run a development build, put the native libraries on the path:

```powershell
$env:Path = "$PWD\..\..\target\debug;$PWD\..\..\target\ffmpeg\bin;$env:Path"; .\target\debug\Vexil.exe
```

Set `VEXIL_APP_DATA_DIR` to keep a development build's projects and settings apart from an installed copy.

### Building the installer

Install [Inno Setup 6](https://jrsoftware.org/isinfo.php) (`winget install JRSoftware.InnoSetup`), then:

```powershell
powershell -ExecutionPolicy Bypass -File apps\desktop-gpui\installer\build.ps1 -Version 1.0.0
```

This builds the release, gathers `Vexil.exe` with its DLLs, and writes `VexilSetup-<version>.exe` and the portable zip to `apps\desktop-gpui\target\installer`.

## Layout

- `apps/desktop-gpui`: the app (native Rust with a [GPUI](https://www.gpui.rs/) interface, its own Cargo workspace). `installer/` holds the Inno Setup script.
- `crates/*`: the media engine: `editor` (playback, audio), `rendering` (GPU compositing), `project` (the project and timeline format), `export`, plus decoding, encoding and audio crates.
- `scripts/`: setup scripts.

## License

Vexil started as the editor from [Cap](https://github.com/CapSoftware/Cap), Copyright (c) 2023-present Cap Software, Inc.

- Code in the `cap-camera*` and `scap-*` crate families is licensed under the MIT License. See [licenses/LICENSE-MIT](licenses/LICENSE-MIT).
- Third-party components are licensed under the original license provided by their owner.
- All other content is available under the AGPLv3 license as defined in [LICENSE](LICENSE).
