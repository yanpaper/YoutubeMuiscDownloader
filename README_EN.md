<p align="center">
  <img src="assets/app.png" width="96" alt="YouTube Playlist Downloader Icon" />
</p>

# YouTube Playlist Downloader (Windows GUI)

**English** | [한국어](README.md)

A standalone **single-executable (`.exe`)** Rust GUI application for downloading YouTube and YouTube Music playlists as **MP3** or **MP4** on Windows 10/11.

> The previous Python CLI implementation remains preserved in the Git commit history.

## Features

- **Single Executable (`.exe`)**: Built with pure Rust (`eframe` / `egui`), running without Node.js, Python, or WebView2 runtime dependencies.
- **Playlist Review with Thumbnails**: Fetches playlist entries before downloading and displays **video thumbnails, titles, channel names, and durations** with instant search filtering.
- **MP3 / MP4 Format & Quality Presets**:
  - **MP3 (Audio)**: ffmpeg VBR quality `0` (best) through `9` (smallest size)
  - **MP4 (Video)**: `Best`, `1080p`, `720p`, or `480p` (`--merge-output-format mp4`)
- **Per-Track Include / Exclude**: Toggle individual tracks via checkboxes, use `Select All` / `Deselect All` / `Invert`, or import an existing `blacklist.txt`.
- **Flexible Output Directory**:
  - Defaults to your Windows System **Downloads** folder with an auto-sanitized `<playlist_name>` subfolder.
  - Browse for any custom folder or disable subfolder creation.
- **Tool Detection & One-Click Installer**: Automatically detects `yt-dlp` and `ffmpeg` and downloads/updates them directly from the top bar when missing.
- **Advanced Options**: Thumbnail embedding, metadata tagging, Android player client fallback (`403` workaround), and Netscape-format cookie file (`--cookies`).

## Quick Start

1. Launch `ytm-downloader-gui.exe`.
2. If `yt-dlp` or `ffmpeg` is shown as missing in the top bar, click **`누락 도구 자동 설치`** (Auto-install missing tools).
3. Paste a YouTube or YouTube Music playlist URL and click **`불러오기`** (or press `Enter`).
4. Review the loaded tracks and uncheck any videos you want to skip.
5. Choose your format (`MP3` or `MP4`), quality, and output folder, then click **`선택 항목 다운로드`**.

## External Tool Discovery Order

The application looks for `yt-dlp` and `ffmpeg` in the following order:

1. Next to `ytm-downloader-gui.exe` (`yt-dlp.exe`, `ffmpeg.exe`)
2. App local bin directory (`%LOCALAPPDATA%\ytm-downloader-gui\bin`)
3. System `PATH` (including `python -m yt_dlp` fallback for `yt-dlp`)

> The built-in installer downloads `yt-dlp.exe` and `ffmpeg.exe` into `%LOCALAPPDATA%\ytm-downloader-gui\bin`.

## Building from Source

### Requirements

- Windows 10 or Windows 11
- Rust toolchain (`x86_64-pc-windows-gnu` or `x86_64-pc-windows-msvc`)
- On `x86_64-pc-windows-gnu`, `windres` (from MinGW-W64 binutils) is required to compile the Windows icon resource (`assets/app.rc`).

### Test & Release Build

```powershell
# Run unit tests
cargo test

# Type & compile check
cargo check --all-targets

# Build standalone release executable
cargo build --release
```

The compiled executable is created at `target\release\ytm-downloader-gui.exe`.

## Troubleshooting

- **Auto-install fails**: Check your network/firewall or place `yt-dlp.exe` and `ffmpeg.exe` in the same folder as `ytm-downloader-gui.exe`, then click **`재탐색`**.
- **Login or age-restricted content**: Export a Netscape-format cookie file from your browser and select it under `▶ 고급 옵션`.
- **Extraction / 403 errors**: Update `yt-dlp` from the top bar or enable **Android 클라이언트 fallback** in `▶ 고급 옵션`.

## License

[MIT License](LICENSE)
