<div align="center">

# pebl

A small Dynamic Island for Windows that stays out of your way.

[![Release](https://img.shields.io/github/v/release/celtics-5/pebl?style=flat-square&color=6d4aff)](https://github.com/celtics-5/pebl/releases/latest)
[![Windows 10 | 11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078d4?style=flat-square)](https://github.com/celtics-5/pebl/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-555?style=flat-square)](LICENSE)

**[Download pebl.exe](https://github.com/celtics-5/pebl/releases/latest)**

</div>

pebl is a small pill that sits at the top of your screen. Hover over it and it opens into a card with a few things I kept reaching for: what's playing, clipboard history, file search, a calculator, a timer and screenshots. Move the mouse away and it closes again.

https://github.com/user-attachments/assets/88da41b1-91b7-48c7-86e1-be2090d597e2

## Features

- **Media**: cover art, a waveform, a progress bar you can drag, and playback controls. There's also a lyrics view that follows along with the song when synced lyrics are available.
- **Clipboard history**: text, images and files. You can search it, pin entries, and drag them into other apps.
- **File search** across your user folder (AppData aside), or the whole drive if you turn that on.
- **Screenshots**, plus image search with Google Lens.
- **Calculator** with unit conversions, and a **timer**.
- **Performance**: CPU, GPU and memory graphs.
- **Volume**, and the time and weather in the closed pill.
- A settings window with light and dark themes, accent colours and an option to start with Windows.

## Getting started

1. Download `pebl.exe` from the [latest release](https://github.com/celtics-5/pebl/releases/latest) and run it. There's no installer.
2. Hover over the pill at the top of your screen to open it.
3. Open settings from the gear tile to turn on **Start with Windows**.

The exe isn't signed yet, so Windows might show a SmartScreen warning the first time. Click **More info**, then **Run anyway**.

### Tips

- Right-click an empty part of the card to keep it open.
- In file search, drag a result into any app, press **Ctrl+C** to copy its path, or **Ctrl+Enter** to open its folder.
- Clipboard entries can be dragged out too, straight into a chat or a folder.

## Why I made it

I wanted a Dynamic Island on Windows that barely touches system resources, so I made one.

pebl is a single native exe, not a web page wrapped in a browser. It only draws while something on it is moving, and when you're not using it, it does nothing: no CPU and no background timers.

It's also completely free. There's no account to make, no sign-in and no paid tier.

## Privacy

Your data stays on your PC in `%APPDATA%\pebl`. pebl only goes online for:

- the weather, using your approximate location (rounded to about 10 km)
- lyrics for the song that's playing, only while the lyrics view is open
- Google Lens, only when you run an image search

## Requirements

Windows 10 or 11. pebl is designed for Windows 11, so on Windows 10 the settings window has a plain background instead of Mica. Image search needs the WebView2 runtime, which comes with Windows 11; on Windows 10 you may need to [install it](https://developer.microsoft.com/microsoft-edge/webview2/).

## Building from source

You'll need [Rust](https://rustup.rs) with the MSVC toolchain.

```powershell
cd app
cargo build --release
.\target\release\pebl.exe
```

pebl is written in Rust and draws with DirectComposition, Direct2D and DirectWrite through the `windows` crate.

## Made with AI

I built pebl with a lot of help from Claude Code.

## License

[MIT](LICENSE)
