# LumaClip

> *Fed up with how poorly NVIDIA ShadowPlay handles HDR and tired of waiting on Steam Recording to properly leverage RTX 40+ NVENC, I built my own ultra-lightweight, near-zero-overhead gameplay clipper for instant capture, quick inline editing, and effortless sharing.*

LumaClip is a native Windows 11 zero-copy D3D11 + HLSL + NVENC gameplay recorder and Tauri Studio editor designed around 10-bit HDR fidelity, tiny instant-replay file sizes, and zero background GPU waste when you aren't in a game.

## Key Features

- **Zero-Copy 10-Bit HDR Capture & Encoding**: Captures games via Windows 11 `Windows.Graphics.Capture` (borderless alt-tab safe) or DXGI Desktop Duplication, preserves full Rec.2020 PQ (`P010` / `scRGB`) HDR with per-clip MaxCLL/MaxFALL metadata, and encodes directly from VRAM using **RTX 40+ AV1 10-bit** (with Dual-NVENC Split-Frame at 1440p/4K) or automatic **HEVC 10-bit fallback** on RTX 20/30 GPUs.
- **0% GPU Game-Only Standby**: Automatically sleeps at 0% GPU/NVENC/disk until a detected game launches, using positive game signals plus a 1-click **Not a Game (Ignore)** toggle.
- **3-Second GOP Compact Replays**: Recalibrated CQ-VBR tiers (`Compact`, `Balanced`, `Archival`) and 3-second IDR intervals typically land around 100–180 MB for a 2-minute 1440p60 clip instead of 500+ MB raw dumps (quality-targeted, not size-capped: very busy scenes can be larger).
- **Final Cut-Style Inline Clip Editor**: Opens clips instantaneously via direct Range-capable streaming with async waveform + 12-frame filmstrip hydration, hover skimming, chunky bracket handles, `B` blade middle-snipping, speed (`0.5×` / `1×` / `2×`), crop presets (`Original`, `16:9`, `9:16`, `1:1`), `0.3s` audio fades, HDR Lab split-screen tone-mapping preview (an approximation; the exported file is tone-mapped by FFmpeg), 1-click **Grab Still Frame** to clipboard, and **Shrink Recording** to re-encode a saved clip in place to about 70% or half its size (length, resolution, HDR and audio lanes kept).
- **Discord 10 MB Auto-Fit & Multi-Track Audio**: Captures Game, Voice Chat, Microphone, and Other Desktop audio into separate AAC lanes (Other Desktop also contains voice-chat audio, and Game falls back to all system audio when per-app capture is unavailable), and fits clips cleanly into Discord's **10 MB free tier** (or 20 / 25 / 50 / 100 MB, or any size you type) with GPU `libplacebo` HDR->SDR tone mapping and automatic clipboard copy — re-encoding automatically if the first pass overshoots, and telling you up front when a selection is too long to fit.
- **Sanitized 1-Click Diagnostics**: Export a redacted `.zip` (`Settings → Sharing & System → Advanced Tooling`) containing GPU/monitor specs, FFmpeg status, recent logs, and redacted config (zero usernames, webhooks, or OAuth tokens).

## Requirements

- **OS**: Windows 11 (64-bit) with Edge WebView2 Runtime (built into Windows 11)
- **GPU**: NVIDIA GeForce RTX 40-series+ recommended for AV1 10-bit; **RTX 20/30-series** supported via automatic HEVC 10-bit fallback
- **FFmpeg**: Shared FFmpeg build (`ffmpeg.exe`, `ffprobe.exe`, and `*.dll`) bundled cleanly by the installer next to `LumaClip.exe` (or auto-detected from `PATH`)

## Building From Source

Prerequisites:
- Rust toolchain (`stable-msvc`) & Visual Studio 2022 C++ Build Tools
- Node.js 20+ & npm (`npm --prefix apps\lumaclip-studio install`)
- Shared FFmpeg build (`winget install Gyan.FFmpeg.Shared`, or pass `-FfmpegDir <path-to-bin>` with `ffmpeg.exe`, `ffprobe.exe`, and shared `*.dll` files)

Build and package `dist\LumaClip.exe` + `dist\LumaClipSetup.exe`:

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts\build-release.ps1
```

The script checks the FFmpeg it is about to bundle: it must have the filters and encoders
LumaClip uses, and it must be the build pinned in `scripts/ffmpeg-pin.json` (version and
SHA-256 of each file). After updating FFmpeg on purpose, run once with `-WriteFfmpegPin`
and commit the file. For a development build with another FFmpeg, pass `-IgnoreFfmpegPin`.

## Alpha Status & Contributing

LumaClip is in **early alpha** and actively evolving through real-world gameplay testing — especially multi-monitor HDR capture, automated clip sizing for Discord's 10 MB free tier, and hardware compatibility across RTX 20/30/40/50 cards.

Bug reports, PRs, and feature suggestions are welcome! See [CONTRIBUTING.md](CONTRIBUTING.md) for local build/test setup and PR guidelines, or export a sanitized diagnostics bundle from Settings → **Sharing & System** → **Advanced Tooling** → **Export Diagnostics** and attach the `.zip` to your GitHub issue.

## License & FFmpeg Notice

- **LumaClip** source code is licensed under the [MIT License](LICENSE).
- **FFmpeg Bundling Notice**: Official installer builds bundle unmodified **FFmpeg** shared binaries (`ffmpeg.exe`, `ffprobe.exe`, and associated `*.dll` libraries) alongside `LumaClip.exe`, invoking them out-of-process as separate CLI executables. Depending on the FFmpeg build configuration (`Gyan.FFmpeg.Shared`), those FFmpeg binaries are distributed under the **GNU LGPL v2.1+** or **GNU GPL v3+** (the recommended `Gyan.FFmpeg.Shared` build is GPL v3); the installer places FFmpeg's licence and build notice next to the binaries as `FFMPEG-LICENSE.txt` and `FFMPEG-README.txt`, with corresponding upstream source code and build notices available from [FFmpeg.org](https://ffmpeg.org/download.html) and [gyan.dev/ffmpeg/builds](https://www.gyan.dev/ffmpeg/builds/).
