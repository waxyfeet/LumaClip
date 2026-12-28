<div align="center">

<img src="docs/assets/icon.png" alt="LumaClip" width="76" height="76" />

# LumaClip

**High-quality clips. ShadowPlay-level performance. A whole lot more built in.**

The gameplay recorder built for NVIDIA RTX, in one Windows 11 app.

**[Download LumaClipSetup.exe](https://github.com/waxyfeet/LumaClip/releases/latest)** &nbsp;&middot;&nbsp; **[Website](https://waxyfeet.github.io/LumaClip/)** &nbsp;&middot;&nbsp; **[Releases](https://github.com/waxyfeet/LumaClip/releases)** &nbsp;&middot;&nbsp; **[Contributing](CONTRIBUTING.md)**

<br />

<img src="docs/assets/library.jpg" alt="The Library of LumaClip: the clips of an evening, with the brightness of each HDR clip (demo clips)" width="100%" />

</div>

---

- **Quality**: 10-bit HDR, AV1 on RTX 40 and 50 cards, and a bitrate limit you can set as high as 200 Mbps. In our own side-by-side, it looks better than ShadowPlay.
- **Performance**: 0.3 FPS from ShadowPlay on average in [our benchmark](https://waxyfeet.github.io/LumaClip/performance.html). Runs of the same recorder differ by as much. (One game on one PC, 1440p60, seven runs from `Balanced` to the sharpest quality, mouse pointer visible.)
- **Built in**: a library, a ten-second editor, copies that fit Discord, upright videos for Shorts and TikTok, and separate tracks for game, voice and microphone.

LumaClip records your games on the video encoder of an NVIDIA RTX card. One key saves the last minutes, and everything after that is in the same app: go through the evening, cut a clip, choose what friends hear, and paste it in Discord.

It is a native recorder written in Rust that works on the graphics card from capture to encoder. Nothing is injected into your games, there is no account, and your clips are ordinary MP4 files on your own drive.

| Built For | Intentionally Not |
|---|---|
| Windows 11 gamers on **NVIDIA RTX** GPUs (`20 / 30 / 40 / 50`) | Cross-platform, Windows 10, AMD, or Intel capture |
| Recording in the background while you play: **instant replay**, **full recordings** and **screenshots** | Livestreaming, scenes, or overlays (use OBS) |
| Sorting, cutting and sharing in the same app: **Discord**, **Shorts/TikTok/Reels**, or **YouTube** | A full multi-track timeline NLE (use DaVinci Resolve) |
| Games in **10-bit HDR**, and copies that look right on a normal screen | Recordings of anything but games by default |
| Local-first MP4 files (`LumaClip\Clips` &amp; `LumaClip\Exports`), zero DLL injection | Cloud clip hosting, accounts, or game-hook injection |

---

## Light on the Game

<img src="docs/assets/performance.png" alt="Time added to every frame in the Gears of War: E-Day benchmark: ShadowPlay 0.89 ms, LumaClip 2.2.0 0.98 ms, LumaClip 2.1.0 1.39 ms, Steam 1.46 ms" width="100%" />

With the mouse pointer on the screen, LumaClip 2.2.0 is on par with ShadowPlay in this benchmark: the difference is no larger than from one run to the next. It takes 29% less time from each frame than 2.1.0. One game, one PC: **[the runs, and what the figures do not say](https://waxyfeet.github.io/LumaClip/performance.html)**.

- **The encoder is a chip of its own.** With `Keep the game smooth`, the default, LumaClip leaves out the encoder features that would run on the cores your game renders with.
- **No picture is converted twice.** A frame the game has not replaced is encoded again as it is.
- **It sleeps until a game is open.** On the desktop it uses no GPU, encoder or disk for recording.
- **The window costs nothing while it is closed.** Only the native recorder is left, without a browser engine in memory.

---

## From the Key to the Chat

- **One key, and the last minutes are safe**: `Alt+F10` saves the replay (`15s–20m`) up to the moment you press it; a second key can save only the last 30 seconds. A short tone answers the key, another one says that the file is complete, and a third one, with a message, that something could not be saved.
- **`Ctrl+C` in the Library, `Ctrl+V` in Discord**: LumaClip makes a copy that fits what your Discord takes (`10 / 20 / 25 / 50 / 100 MB`, or any size from `5` to `500 MB`), in the best picture that size can hold and never below `720` lines, and puts it on the clipboard. Or it posts to a channel of yours, with your own words and nothing added. Clips can also be dragged into any other program.
- **A Library of evenings**: clips stand by the evening they were played. When some of the last one was not recorded, a sentence says how much, and why. The small bars under a clip show how bright it was, in amber where it went beyond a normal screen. Several saves of one moment lie on a pile.
- **Go through the night**: plays the clips of an evening one after the other. `&uarr;` gives a star, `Enter` keeps, `&darr;` deletes, and just typing gives a name. Nothing is deleted before you finish.
- **Nothing is lost quietly**: a deleted clip can be brought back for 10 seconds, then it goes to the Recycle Bin. The storage limit takes the oldest clips without a star on the drive you record to, also to the Recycle Bin, and says which. Clips are deleted for good only where the drive has no Recycle Bin or one that is too small for them, or when the limit needs room on a drive that is nearly full, and LumaClip says so before. A clip that could not be saved waits and is tried again. One light tells what the recorder does, and the last 10 seconds can be played at any time as proof.

---

## Capture &amp; HDR Fidelity

<img src="docs/assets/editor.jpg" alt="The editor of LumaClip: the last 30 seconds of a clip are kept, and it says what they will look like in Discord (demo clip)" width="100%" />

- **10-Bit HDR &amp; Pointer Capture**: Captures only the game, in the way that costs it least: its window, via Windows 11 `Windows.Graphics.Capture` (borderless alt-tab resilient), or its monitor, via DXGI Desktop Duplication, while nothing but the game and the mouse pointer can be seen there and the pointer is not to be recorded. (With the pointer over a window, Windows draws every picture of it twice.) The change is made inside the recording, so a clip stays in one piece. An overlay that covers the whole screen, like Discord's, can be in the picture of the monitor; `The game's own window` keeps it out at all times. The mouse pointer is drawn in on the GPU (`8-bit SDR`, `scRGB FP16`, and `HDR10 PQ`). Queries HDR state across every adapter and protects SDR displays under Windows Auto Color Management.
- **RTX 40+ AV1 10-Bit &amp; 20/30 HEVC Fallback**: Encodes directly from VRAM using **AV1 10-bit** or automatic **HEVC 10-bit** fallback (`hvc1` tagged) on RTX 20/30 GPUs. When a game needs the whole graphics card, `Keep the game smooth` is the default: one pass on the dedicated NVENC chip, with none of the encoder features that run on the cores your game renders with, and Dual-NVENC Split-Frame only where one encoder cannot keep up, such as 4K at 120 FPS. `Keep the recording sharp` uses two passes with adaptive quantization, and Split-Frame from 1440p up. A frame the game has not replaced is encoded again as it is instead of being converted twice.
- **0% GPU Game-Only Standby**: Sleeps until a game is open (browsers and desktop programs are left out), and needs **0 MB WebView2 RAM** while its window is closed to the tray. A program that is taken for a game, or a game that is not, is put right with one click, by its full path.
- **Compact Replays**: Configurable `15s–20m` circular disk or RAM ring with CQ-VBR quality steps (`Small files`, `Balanced`, `High`, `Highest`, or a bitrate limit you type) and `3-second` IDR GOPs. Each step is a quality target with a bitrate limit — `14 / 20 / 35 / 70 Mbps` at 1440p60 AV1 — so a 2-minute 1440p60 clip is at most ~300 MB on `Balanced` and ~1 GB on `Highest`; calm scenes use less. Saving flushes the active GOP so the final `0–3 s` aren't clipped off, and a break in the game (paused, a private window) is left out without picture and sound drifting apart. Manual recordings are recovered after a crash; the replay buffer starts empty.
- **Private windows stay private**: while a password manager or another program on your list is in front, only the game's own picture and the game's own sound are recorded. Where the whole screen is recorded, nothing is as long as such a window can be seen.

---

## The Ten-Second Editor

<img src="docs/assets/night.jpg" alt="Going through the clips of an evening with three keys: star it, keep, delete (demo clips)" width="100%" />

- **Starts where it matters**: `15 s / 30 s / 1 min / All` keep the end of the clip, and each one says what it will look like in Discord ("720p, 60 fps, good"). One line tells how many seconds to take off for the next better picture. `X` cuts out what is marked. Speed (`0.5&times; / 1&times; / 2&times;`), shape (`16:9 / 9:16 / 1:1`), fades, exact stepping, and a picture of the frame to the clipboard are there too. What you set is kept with the clip.
- **What friends see**: `H` changes between the HDR original and the exact picture that a normal screen will show, made by the exporter itself. Three looks (`Natural`, `Brighter`, `Vivid`) and sliders to adjust them.
- **Send it to**: Discord, Shorts / TikTok / Reels (upright, 1080p), YouTube (stays HDR), or a file with format, quality, size and frame rate of your choice. Copies are made one after the other, behind the game, also with the window closed.
- **Exact cuts without encoding**: a trimmed recording starts on the exact picture although nothing is encoded again; its HDR and its separate sound tracks stay. It can be a clip of its own or replace the original, which goes only after the new file has been read back and checked. **Make the recording smaller** (by a third, or half the size) is checked picture by picture.
- **Screenshots too**: `Alt+F1` (or the key you set) takes one of the game; of an HDR game, the original (`.jxr`) can be kept next to it. They stand below the clips of the same evening, and *Clips* and *Screenshots* at the top left show only the one or the other. `C` crops one, `Ctrl+Z` leads all the way back to the picture as it was taken, and `Ctrl+C` copies it for Discord. The file itself is never changed.
- **4-Track WASAPI Audio**: Game, voice chat, microphone and everything else are recorded into separate AAC tracks; each can be muted, made louder or freed of noise afterwards. (Everything else also carries the voice chat, and the game track falls back to all sound when Windows does not offer the game's own; the panel says so.)

---

## Technical Specification

| Component | Details |
|---|---|
| **Capture** | Windows Graphics Capture + DXGI Desktop Duplication (D3D11/HLSL shader pipeline, zero DLL injection) |
| **Video Encoder** | NVIDIA NVENC AV1 10-bit (`P010`, Dual-NVENC Split-Frame on RTX 40/50) &middot; HEVC 10-bit (`hvc1`) on RTX 20/30 |
| **Replay Ring** | Circular SSD/disk ring (or RAM ring), `15s–20m`, `3s` IDR GOP, partial-GOP flush on Save Replay |
| **Audio Routing** | 4-track WASAPI process loopback (48 kHz stereo AAC), band-limited resampler, mute / volume / noise reduction |
| **Storage Layout** | Flat folders under chosen root: `&lt;Root&gt;\LumaClip\Clips` &amp; `&lt;Root&gt;\LumaClip\Exports` |
| **Library** | One SQLite file, copied on every day LumaClip runs (the last 7 days and one copy of each of the last 7 months are kept); clips are ordinary MP4 files that any player opens |
| **Privacy &amp; Diagnostics** | Program and title lists that leave picture and sound out + redacted 1-click `.zip` report (zero usernames, webhooks, or window titles) |
| **Distribution** | Single `LumaClipSetup.exe` bundling `LumaClip.exe` + pinned shared FFmpeg `9.1` |

---

## Install &amp; Requirements

Download and run **`LumaClipSetup.exe`** from the **[Latest Release](https://github.com/waxyfeet/LumaClip/releases/latest)** — shared FFmpeg `9.1` binaries and notices are bundled automatically (zero separate setup), and upgrading preserves your existing clips, settings, webhooks, and startup choice.

The installer is not signed, so Windows may say "Windows protected your PC" when you open it: choose **More info**, then **Run anyway** (with Smart App Control switched on, Windows may block it altogether). To check your download, run `(Get-FileHash .\LumaClipSetup.exe).Hash` in PowerShell in the folder it is in and compare the result with the one in the release notes.

- **OS**: Windows 11 (64-bit) with Edge WebView2 Runtime (built into Windows 11)
- **GPU**: NVIDIA GeForce RTX 40/50-series recommended for AV1 10-bit; **RTX 20/30-series** supported via automatic HEVC 10-bit fallback
- **Games**: borderless or windowed. A game in *exclusive* full screen can keep its picture from every other program; the light then turns red and says so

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

Bug reports, PRs, and feature suggestions are welcome! See **[CONTRIBUTING.md](CONTRIBUTING.md)** for local build/test setup and PR guidelines, or save a cleaned report in **Settings &rarr; Rarely needed &rarr; Save a report about a problem** and attach the `.zip` to your issue.

- **Source Code**: Licensed under the **[MIT License](LICENSE)**. The installer places it next to the program as `LUMACLIP-LICENSE.txt`, with the licences of all libraries in LumaClip in `THIRD-PARTY-NOTICES.txt`.
- **FFmpeg Bundling Notice**: Official installer builds bundle unmodified **FFmpeg** shared binaries (`ffmpeg.exe`, `ffprobe.exe`, and associated `*.dll` libraries) alongside `LumaClip.exe`, invoking them out-of-process as separate CLI executables. Depending on the FFmpeg build configuration (`Gyan.FFmpeg.Shared`), those FFmpeg binaries are distributed under the **GNU LGPL v2.1+** or **GNU GPL v3+** (`Gyan.FFmpeg.Shared` is GPL v3); the installer places FFmpeg's licence and build notice next to the binaries as `FFMPEG-LICENSE.txt` and `FFMPEG-README.txt`, with corresponding upstream source code and build notices available from [FFmpeg.org](https://ffmpeg.org/download.html) and [gyan.dev/ffmpeg/builds](https://www.gyan.dev/ffmpeg/builds/).
