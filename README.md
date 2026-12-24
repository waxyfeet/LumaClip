<div align="center">

<img src="docs/assets/icon.png" alt="LumaClip" width="76" height="76" />

# LumaClip

Zero-copy 10-bit HDR gameplay replay &amp; inline clipper for Windows 11 + NVIDIA RTX.

**[Download LumaClipSetup.exe](https://github.com/waxyfeet/LumaClip/releases/latest)** &nbsp;&middot;&nbsp; **[Website](https://waxyfeet.github.io/LumaClip/)** &nbsp;&middot;&nbsp; **[Releases](https://github.com/waxyfeet/LumaClip/releases)** &nbsp;&middot;&nbsp; **[Contributing](CONTRIBUTING.md)**

<br />

<img src="docs/assets/hero-library.png" alt="LumaClip Replay Library showing 10-bit HDR clips with peak nit metadata and live AV1 NVENC telemetry" width="100%" />

</div>

---

> *Fed up with how poorly NVIDIA ShadowPlay handles HDR and tired of waiting on Steam Recording to properly leverage RTX 40+ NVENC, I built my own ultra-lightweight, near-zero-overhead gameplay clipper for instant capture, quick inline editing, and effortless sharing.*

LumaClip is a native Windows 11 zero-copy D3D11 + HLSL + NVENC gameplay recorder and Tauri Studio editor focused on solving one job cleanly: **true 10-bit HDR replay fidelity, small replay files, 0% desktop GPU standby, and fast sharing without opening a full editor**.

| Built For | Intentionally Not |
|---|---|
| Windows 11 gamers on **NVIDIA RTX** GPUs (`20 / 30 / 40 / 50`) | Cross-platform, Windows 10, AMD, or Intel capture |
| True **10-bit HDR** replays with 0% GPU/NVENC/disk standby on desktop | Livestreaming, scenes, or overlays (use OBS) |
| Instant replay &rarr; inline snip/shrink &rarr; **Discord**, **Shorts/X**, or **YouTube Studio** | A full multi-track timeline NLE (use DaVinci Resolve) |
| Local-first MP4 files (`LumaClip\Clips` &amp; `LumaClip\Exports`), zero DLL injection | Cloud clip hosting, accounts, or game-hook injection |

---

## Capture &amp; HDR Fidelity

<img src="docs/assets/hdr-split.png" alt="LumaClip HDR Lab split-screen comparing original HDR highlights against GPU BT.2390 SDR tone-mapping" width="100%" />

- **10-Bit HDR &amp; Pointer Capture**: Captures the game's window via Windows 11 `Windows.Graphics.Capture` without copying its frames (borderless alt-tab resilient), or a full monitor via DXGI Desktop Duplication, which copies each frame and needs more video memory. The mouse pointer is drawn in on the GPU (`8-bit SDR`, `scRGB FP16`, and `HDR10 PQ`). Queries HDR state across every adapter and protects SDR displays under Windows Auto Color Management.
- **RTX 40+ AV1 10-Bit &amp; 20/30 HEVC Fallback**: Encodes directly from VRAM using **AV1 10-bit** or automatic **HEVC 10-bit** fallback (`hvc1` tagged) on RTX 20/30 GPUs. A **Priority** setting chooses what the encoder favours: `Game Performance` (the default: one pass on the dedicated NVENC chip, with none of the encoder features that run on the cores your game renders with, and Dual-NVENC Split-Frame only where one encoder cannot keep up, such as 4K at 120 FPS) or `Sharper Recording` (two passes with adaptive quantization, Split-Frame from 1440p up). A frame the game has not replaced is encoded again as it is instead of being converted twice.
- **0% GPU Game-Only Standby**: Sleeps idle until positive game detection passes a 2-second debounce (ignoring browsers and desktop utilities), leaving **0 MB WebView2 RAM** when the Studio window is closed to the tray. Includes path-keyed **Not a Game (Ignore)** and **Always Treat as a Game** overrides (blocking `unknown.exe` ignores so anti-cheat games aren't silenced).
- **Compact Replays**: Configurable `15s–20m` circular disk or RAM ring with CQ-VBR quality steps (`Compact`, `Balanced`, `High`, `Maximum`, or a bitrate limit you type) and `3-second` IDR GOPs. Each step is a quality target with a bitrate limit — `14 / 20 / 35 / 70 Mbps` at 1440p60 AV1 — so a 2-minute 1440p60 clip is at most ~300 MB on `Balanced` and ~1 GB on `Maximum`; calm scenes use less. Saving flushes the active GOP so the final `0–3 s` aren't clipped off, trims pauses `&gt;2 s` without audio drift, and splits cleanly on mode changes. Manual recordings are recovered after a crash; the replay buffer starts empty.

---

## Inline Editing, Shrinking &amp; Sharing

<img src="docs/assets/trim-discord.png" alt="LumaClip multi-cut inline timeline editing with Discord Smart Size-Fitter" width="100%" />

- **Instant Zero-Proxy Clip Editor**: Opens clips immediately via Range-capable local streaming with async 12-frame filmstrip &amp; waveform loading, hover skimming, chunky bracket handles, `Split Here (B)` middle-snipping + optional `Fade Cuts`, `0.5&times; / 1&times; / 2&times;` speed, `Original / 16:9 / 9:16 / 1:1` aspect crops, `0.3s` audio fades, Undo/Redo, exact `60 / 120 / 240 fps` stepping, and 1-click **Grab Still Frame** to clipboard.
- **Overwrite Original &amp; Shrink Recording**: Atomically replaces raw clips in place with rollback protection (keeping HDR &amp; separate audio lanes), or runs **Shrink Recording** (~30% smaller or half size) and verifies every frame timestamp and audio stream before swapping.
- **4-Track WASAPI Audio**: Captures Game, Voice Chat, Microphone, and Other Desktop audio into separate AAC lanes using a band-limited resampler and measured AAC priming delay (note: Other Desktop also carries voice-chat audio, Game falls back to system audio with a per-game retry budget, and unplugged mics fall back cleanly).
- **Discord Size-Fitter (`10–100 MB` &amp; Custom)**: Fits clips to **10, 20, 25, 50, or 100 MB** (or any custom `5–500 MB` limit) with a `720p` floor, whole-fraction FPS downsampling (`144 &rarr; 48/24`, `165 &rarr; 55`), source-measured bitrate ceilings, automatic overshoot re-encodes, `Ctrl+V` clipboard copy, and Credential Manager webhook uploads.
- **Platform Presets &amp; Zero-Login YouTube Studio**: One-click **Shorts / Reels / TikTok**, **X**, and **YouTube (SDR)** presets with remembered `Quality / Format / Resolution / FPS` Export controls, plus a zero-login **Export &amp; Open YouTube Studio** workflow for native 10-bit HDR uploads without Google Cloud OAuth limits.

---

## Technical Specification

| Component | Details |
|---|---|
| **Capture** | Windows Graphics Capture + DXGI Desktop Duplication (D3D11/HLSL shader pipeline, zero DLL injection) |
| **Video Encoder** | NVIDIA NVENC AV1 10-bit (`P010`, Dual-NVENC Split-Frame on RTX 40/50) &middot; HEVC 10-bit (`hvc1`) on RTX 20/30 |
| **Replay Ring** | Circular SSD/disk ring (or RAM ring), `15s–20m`, `3s` IDR GOP, partial-GOP flush on Save Replay |
| **Audio Routing** | 4-track WASAPI process loopback (48 kHz stereo AAC), band-limited resampler, mute/solo/gain/NR |
| **Storage Layout** | Flat folders under chosen root: `&lt;Root&gt;\LumaClip\Clips` &amp; `&lt;Root&gt;\LumaClip\Exports` |
| **Privacy &amp; Diagnostics** | Privacy Guard app/title blockers + redacted 1-click `.zip` diagnostics (zero usernames, webhooks, or window titles) |
| **Distribution** | Single `LumaClipSetup.exe` bundling `LumaClip.exe` + pinned shared FFmpeg `9.1` |

---

## Install &amp; Requirements

Download and run **`LumaClipSetup.exe`** from the **[Latest Release](https://github.com/waxyfeet/LumaClip/releases/latest)** — shared FFmpeg `9.1` binaries and notices are bundled automatically (zero separate setup), and upgrading preserves your existing clips, settings, webhooks, and startup choice.

The installer is not signed, so Windows may say "Windows protected your PC" when you open it: choose **More info**, then **Run anyway** (with Smart App Control switched on, Windows may block it altogether). To check your download, run `(Get-FileHash .\LumaClipSetup.exe).Hash` in PowerShell in the folder it is in and compare the result with the one in the release notes.

- **OS**: Windows 11 (64-bit) with Edge WebView2 Runtime (built into Windows 11)
- **GPU**: NVIDIA GeForce RTX 40/50-series recommended for AV1 10-bit; **RTX 20/30-series** supported via automatic HEVC 10-bit fallback

---

## Building From Source

Prerequisites:
- Rust toolchain (`stable-msvc`) &amp; Visual Studio 2022 C++ Build Tools
- Node.js 22+ &amp; npm (`npm --prefix apps\lumaclip-studio ci`)
- Shared FFmpeg build (`winget install Gyan.FFmpeg.Shared`, or pass `-FfmpegDir &lt;path-to-bin&gt;` with `ffmpeg.exe`, `ffprobe.exe`, and shared `*.dll` files)

Build and package `dist\LumaClip.exe` + `dist\LumaClipSetup.exe`:

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts\build-release.ps1
```

The script checks the FFmpeg build it is about to bundle against `scripts/ffmpeg-pin.json` (version, SHA-256 of each file, and required filters/encoders). After updating FFmpeg intentionally, run once with `-WriteFfmpegPin` and commit the pin file.

It also refuses to build from files that are not committed or a commit that is not on GitHub. For local development pass `-AllowLocalChanges`, and `-IgnoreFfmpegPin` with another FFmpeg build; the result is then called `LumaClipSetup-dev.exe`.

---

## Contributing, License &amp; FFmpeg Notice

Bug reports, PRs, and feature suggestions are welcome! See **[CONTRIBUTING.md](CONTRIBUTING.md)** for local build/test setup and PR guidelines, or export a sanitized diagnostics bundle from **Settings &rarr; Sharing &amp; System &rarr; Advanced Tooling &rarr; Export Diagnostics** and attach the `.zip` to your issue.

- **Source Code**: Licensed under the **[MIT License](LICENSE)**. The installer places it next to the program as `LUMACLIP-LICENSE.txt`, with the licences of all libraries in LumaClip in `THIRD-PARTY-NOTICES.txt`.
- **FFmpeg Bundling Notice**: Official installer builds bundle unmodified **FFmpeg** shared binaries (`ffmpeg.exe`, `ffprobe.exe`, and associated `*.dll` libraries) alongside `LumaClip.exe`, invoking them out-of-process as separate CLI executables. Depending on the FFmpeg build configuration (`Gyan.FFmpeg.Shared`), those FFmpeg binaries are distributed under the **GNU LGPL v2.1+** or **GNU GPL v3+** (`Gyan.FFmpeg.Shared` is GPL v3); the installer places FFmpeg's licence and build notice next to the binaries as `FFMPEG-LICENSE.txt` and `FFMPEG-README.txt`, with corresponding upstream source code and build notices available from [FFmpeg.org](https://ffmpeg.org/download.html) and [gyan.dev/ffmpeg/builds](https://www.gyan.dev/ffmpeg/builds/).
