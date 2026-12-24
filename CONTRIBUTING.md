# Contributing to LumaClip

Thanks for helping improve **LumaClip**! LumaClip is a Windows 11 D3D11 + NVENC gameplay clipper and Tauri Studio editor.

---

## 1. Development Prerequisites

- **OS:** Windows 11 (64-bit) with Edge WebView2 Runtime (preinstalled on Windows 11)
- **GPU:** NVIDIA RTX 20 / 30 / 40 / 50 series with up-to-date drivers (AV1 10-bit on RTX 40+, automatic HEVC 10-bit fallback on RTX 20/30)
- **Rust:** `stable-msvc` toolchain (`rustup toolchain install stable-x86_64-pc-windows-msvc`)
- **C++ Build Tools:** Visual Studio 2022 Community / Build Tools with the **Desktop development with C++** workload (needed by `ring` and `libsqlite3-sys`)
- **Node.js:** v22+ with `npm`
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
| `crates/lumaclip-upload` | Windows Credential Manager secret storage, Discord webhooks |
| `crates/lumaclip-daemon` | Game detection (`game_detect.rs`), hotkeys, capture/standby pipeline |
| `crates/lumaclip-installer` | Self-extracting `LumaClipSetup.exe` & uninstaller stub |
| `apps/lumaclip-studio` | React/TypeScript Studio UI + Tauri v2 host (`src-tauri/`) |
| `scripts/` | Release build + FFmpeg bundling into `dist\` (`build-release.ps1`), licence texts (`licenses.mjs`) and tests for both |

---

## 3. Building & Testing Locally

Install frontend dependencies once:

```powershell
npm --prefix apps\lumaclip-studio ci
```

### Run Unit Tests
From a Visual Studio x64 Developer Prompt (or after calling `vcvars64.bat`):

```powershell
cargo test --workspace
npm --prefix apps\lumaclip-studio run build
npm --prefix apps\lumaclip-studio test
cargo test --manifest-path apps\lumaclip-studio\src-tauri\Cargo.toml
```

If you change something in `scripts\`, also run:

```powershell
node --test "scripts/tests/*.test.mjs"
pwsh -NoProfile -File scripts\test-scripts.ps1
```

The export tests need `ffmpeg.exe` on your `PATH` and skip themselves without it. Any full build will do; `$env:PATH = "$(scripts\get-ffmpeg.ps1);$env:PATH"` downloads the one that releases are made with into `target\ffmpeg` and uses that.

All of these run on every pull request (`.github/workflows/ci.yml`), which also builds `LumaClipSetup.exe`, installs it, installs it again as an update and removes it. The CI runner has no NVIDIA GPU, no HDR display and no audio devices, so capture, NVENC, WASAPI and the Studio UI still need a manual pass on real hardware before a release.

### Build Release `LumaClip.exe` + `LumaClipSetup.exe`
```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts\build-release.ps1
```

The script checks the FFmpeg it is about to bundle: it must have the filters and encoders
LumaClip uses, and it must be the build pinned in `scripts/ffmpeg-pin.json` (version and
SHA-256 of each file). After updating FFmpeg on purpose, run once with `-WriteFfmpegPin`
and commit the file. For a development build with another FFmpeg, pass `-IgnoreFfmpegPin`.
- It only builds what is committed and pushed, so that everybody can look at the source of a setup. For anything else pass `-AllowLocalChanges`. What is built with a switch for development is called `LumaClipSetup-dev.exe` and is not for release.
- It stops when a library has no licence text, or a licence that is not on the list in `scripts/licenses.mjs`. Look at the licence before you add it there.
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
- **No secrets in config or logs:** Webhook URLs and tokens belong in Windows Credential Manager via `lumaclip-upload::secrets` (max 2560 UTF-16 bytes) — never in `config.toml` or `lumaclip.log`.
- **Clean flat storage:** Keep recordings in `<Root>\LumaClip\Clips\` and exports in `<Root>\LumaClip\Exports\` via `lumaclip_core::resolve_storage_layout`.
- **No personal paths or binaries in Git:** Never commit `.exe`, `.dll`, `.mp4`, `.db`, `.log`, or hardcoded local paths (`C:\Users\...`).

---

## 5. Reporting Bugs

When filing an issue, please include:
1. Windows 11 build, GPU model/driver, and monitor setup (SDR vs. HDR, single vs. multi-monitor).
2. A **sanitized diagnostics bundle** exported via **Settings → Sharing & System → Advanced Tooling → Export Diagnostics** (`.zip` automatically redacts usernames, webhooks, and tokens).
3. Steps to reproduce cleanly.

---

## 6. Pull Request Checklist

- [ ] `npm --prefix apps\lumaclip-studio run build` passes with 0 TypeScript/Vite errors, and `npm --prefix apps\lumaclip-studio test` with 0 failures.
- [ ] `cargo test --workspace` and `cargo test --manifest-path apps\lumaclip-studio\src-tauri\Cargo.toml` pass with 0 failures.
- [ ] New non-trivial UI/backend behavior includes unit tests where feasible.
- [ ] Any user-facing settings/controls stay concise and plain-English (with `<HelpTip />` tooltips for non-obvious options).
- [ ] PRs are submitted under the repository's [MIT License](LICENSE).

---

## 7. Making a Release

1. Set the new version in `Cargo.toml`, `apps\lumaclip-studio\src-tauri\Cargo.toml`, `apps\lumaclip-studio\src-tauri\tauri.conf.json`, `apps\lumaclip-studio\package.json`, `apps\lumaclip-studio\package-lock.json` (twice, at the top) and `docs\index.html` (four times). Run `cargo check` in the main folder and in `apps\lumaclip-studio\src-tauri`, so that both `Cargo.lock` files get it too. The build stops if one was forgotten.
2. Commit, push, and wait for the checks on GitHub.
3. Build the setup from that commit, in one of two ways:
   - **On GitHub:** run the **Installer** workflow by hand, or push the tag `v<version>`. The files are kept with the run as `LumaClipSetup`. GitHub confirms where they were built, and everybody can check that with `gh attestation verify`.
   - **On your computer:** run `npm --prefix apps\lumaclip-studio ci`, then `pwsh -NoProfile -ExecutionPolicy Bypass -File scripts\build-release.ps1`. The files are in `dist\`.
4. Install `LumaClipSetup.exe` over the version before, with LumaClip running. Look whether settings, clips and *Start with Windows* are as they were, then record, save and export something, and run the smoke test above.
5. Make the release on GitHub with the tag `v<version>` on that commit. Attach `LumaClipSetup.exe` and `SHA256SUMS.txt`. Write what is new, and put the text of `release-notes.md` below it: it has the hash of this very file.

No workflow makes or changes a release. That is always done by a person.

### Signing

Setup is not signed yet. [SignPath Foundation](https://signpath.org) signs open-source programs free of charge, and the **Installer** workflow is prepared for it. It leaves these steps out until the owner of the repository has done this:

1. Apply for the project at signpath.org. Their conditions are there, for example what the website of the project has to say about signing.
2. When the project is accepted, install SignPath's app for GitHub in this repository, and add GitHub as a trusted build system to the project in SignPath.
3. Give the project in SignPath a signing policy, and an artifact configuration that signs the one or two programs in the ZIP file that it gets:
   ```xml
   <artifact-configuration xmlns="http://signpath.io/artifact-configuration/v1">
     <zip-file>
       <pe-file-set>
         <include path="*.exe" min-matches="1" max-matches="2" />
         <for-each>
           <authenticode-sign />
         </for-each>
       </pe-file-set>
     </zip-file>
   </artifact-configuration>
   ```
4. In the settings of this repository, under **Secrets and variables &rarr; Actions**, add the variables `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT_SLUG` and `SIGNPATH_POLICY_SLUG`, and the secret `SIGNPATH_API_TOKEN`.

Each run then asks for two signatures: first for the program and its uninstaller, then for the setup with them in it. FFmpeg is not signed: it is not ours.
