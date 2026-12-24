# Contributing to LumaClip

Thanks for helping improve **LumaClip**! LumaClip is an early-alpha Windows 11 zero-copy D3D11 + NVENC gameplay clipper and Tauri Studio editor.

---

## 1. Development Prerequisites

- **OS:** Windows 11 (64-bit) with Edge WebView2 Runtime (preinstalled on Windows 11)
- **GPU:** NVIDIA RTX 20 / 30 / 40 / 50 series with up-to-date drivers (AV1 10-bit on RTX 40+, automatic HEVC 10-bit fallback on RTX 20/30)
- **Rust:** `stable-msvc` toolchain (`rustup toolchain install stable-x86_64-pc-windows-msvc`)
- **C++ Build Tools:** Visual Studio 2022 Community / Build Tools with the **Desktop development with C++** workload (needed by `ring` and `libsqlite3-sys`)
- **Node.js:** v20+ with `npm`
- **FFmpeg (Shared Build):**
  ```powershell
  winget install --id Gyan.FFmpeg.Shared -e
  ```
  > Use a **shared** build (`ffmpeg.exe`, `ffprobe.exe`, and `av*.dll` / `sw*.dll`) rather than a 400+ MB static `full_build` so installer bundles stay compact.

---

## 2. Project Layout

| Path | Responsibility |
|---|---|
| `crates/lumaclip-core` | Config (`AppConfig`), `LumaClipPaths` & `resolve_storage_layout`, SQLite `ClipCatalog`, HDR types |
| `crates/lumaclip-capture` | `Windows.Graphics.Capture`, DXGI Desktop Duplication, Win11 ACM/HDR monitor detection, HLSL GPU color pipeline |
| `crates/lumaclip-encode` | NVENC C FFI & 10-bit AV1/HEVC session encoding (3s GOP, Game Performance / Sharper Recording encoder modes, split-frame) |
| `crates/lumaclip-audio` | Multi-track WASAPI capture (Game PID tree, Voice Chat, Mic, Desktop), resampling, Media Foundation AAC |
| `crates/lumaclip-buffer` | Disk/RAM GOP circular ring buffer & MP4/fMP4 muxing |
| `crates/lumaclip-export` | Final Cut timeline editing (`ffmpeg.rs` sibling-first lookup), `libplacebo` HDR→SDR tone mapping, Discord size-fitting |
| `crates/lumaclip-upload` | Windows Credential Manager secret storage, Discord webhooks, YouTube PKCE upload |
| `crates/lumaclip-daemon` | Game detection (`game_detect.rs`), hotkeys, capture/standby pipeline |
| `crates/lumaclip-installer` | Self-extracting `LumaClipSetup.exe` & uninstaller stub |
| `apps/lumaclip-studio` | React/TypeScript Studio UI + Tauri v2 host (`src-tauri/`) |
| `scripts/build-release.ps1` | End-to-end release build + FFmpeg bundling into `dist\` |

---

## 3. Building & Testing Locally

Install frontend dependencies once:

```powershell
npm --prefix apps\lumaclip-studio install
```

### Run Unit Tests
From a Visual Studio x64 Developer Prompt (or after calling `vcvars64.bat`):

```powershell
cargo test --workspace
cargo test --manifest-path apps\lumaclip-studio\src-tauri\Cargo.toml
npm --prefix apps\lumaclip-studio run build
```

The same three commands run on every pull request (`.github/workflows/ci.yml`). They cover the pure logic only: the CI runner has no NVIDIA GPU, no HDR display and no audio devices, so capture, NVENC, WASAPI and the Studio UI still need a manual pass on real hardware before a release.

### Build Release `LumaClip.exe` + `LumaClipSetup.exe`
```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts\build-release.ps1
```

The script checks the FFmpeg it is about to bundle: it must have the filters and encoders
LumaClip uses, and it must be the build pinned in `scripts/ffmpeg-pin.json` (version and
SHA-256 of each file). After updating FFmpeg on purpose, run once with `-WriteFfmpegPin`
and commit the file. For a development build with another FFmpeg, pass `-IgnoreFfmpegPin`.
- Release builds must keep `--features custom-protocol` enabled so the UI assets embed directly inside `LumaClip.exe` without requiring a Vite dev server.
- To point to a custom shared FFmpeg `bin\` folder, pass `-FfmpegDir <path>`.

### Live GPU Smoke Test
Close any running LumaClip tray instance first (single-instance mutex applies), then run:

```powershell
dist\LumaClip.exe --smoke-test 4
```

Verify the output reports `DECODE_INTEGRITY=PASS`.

---

## 4. Architecture & Safety Guardrails

- **Zero DLL injection:** Capture and audio must rely solely on documented Windows APIs (`Windows.Graphics.Capture`, DXGI Desktop Duplication, WASAPI process loopback). Never inject into game processes.
- **No secrets in config or logs:** Webhook URLs, tokens, and OAuth credentials belong in Windows Credential Manager via `lumaclip-upload::secrets` (max 2560 UTF-16 bytes) — never in `config.toml` or `lumaclip.log`.
- **Clean flat storage:** Keep recordings in `<Root>\Clips\` and exports in `<Root>\Exports\` via `lumaclip_core::resolve_storage_layout`.
- **No personal paths or binaries in Git:** Never commit `.exe`, `.dll`, `.mp4`, `.db`, `.log`, or hardcoded local paths (`C:\Users\...`).

---

## 5. Reporting Bugs

When filing an issue, please include:
1. Windows 11 build, GPU model/driver, and monitor setup (SDR vs. HDR, single vs. multi-monitor).
2. A **sanitized diagnostics bundle** exported via **Settings → Sharing & System → Advanced Tooling → Export Diagnostics** (`.zip` automatically redacts usernames, webhooks, and tokens).
3. Steps to reproduce cleanly.

---

## 6. Pull Request Checklist

- [ ] `npm --prefix apps\lumaclip-studio run build` passes with 0 TypeScript/Vite errors.
- [ ] `cargo test --workspace` and `cargo test --manifest-path apps\lumaclip-studio\src-tauri\Cargo.toml` pass with 0 failures.
- [ ] New non-trivial UI/backend behavior includes unit tests where feasible.
- [ ] Any user-facing settings/controls stay concise and plain-English (with `<HelpTip />` tooltips for non-obvious options).
- [ ] PRs are submitted under the repository's [MIT License](LICENSE).
