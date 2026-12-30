# Round 2 Technical Spec — R6: Share a Link (BYO Dropbox)

> **Status:** Proposal & architecture spec for review (`2026-12-30`). No application code has been modified.
> **Interactive mockup:** [cloud-share-mockup.html](cloud-share-mockup.html)

---

## 1. Deep Audit of LumaClip's Current "Send it to" & Compression Architecture

Every claim below is verified directly against the v2.2.0 + Round 1 codebase.

### 1.1 Existing Destinations (`apps/lumaclip-studio/src/editor/send/`)

| Destination | Backend Export Mode | Codec & Rate Control | Audio & Loudness | Caching / Transport |
| --- | --- | --- | --- | --- |
| **Discord** (`Discord.tsx`, `Send.tsx`, `Post.tsx`) | `ExportMode::DiscordAutoFit` (`crates/lumaclip-export/src/discord_fit.rs`) | H.264 (or AV1 if `default_discord_use_av1` & HW capable), targets **96%** of decimal MB (`limit_mb * 1_000_000 * 0.96`). Resolution ladder `2160 → 1440 → 1080 → 720` (`MIN_OUTPUT_HEIGHT = 720` on short side), whole-fraction `reduced_fps()` (`144→48→24`, `165→55`, `120→60→30`), BPP floor `0.068` (H.264) / `0.042` (AV1). Up to **2 overshoot retries** (`discord_retry_video_kbps`). `H264_NVENC_MAX_DIMENSION = 4096` guard for super-ultrawide (`5120×1440`). | Adaptive stereo/mono bitrate `64 / 96 / 128 / 160 kbps`, mixed down, `normalize_loudness = true`. | Fingerprinted cache `Exports/For Discord/.copies.json` (**14-day TTL**). Clipboard copy via `copy_files_to_clipboard_if`, or direct webhook post via `lumaclip_upload::discord::post` (`counted()` 64 KiB pipe, 50 ms cancel poll, 120 s stall timeout, 429 retry ≤ 30 s, `MaybePosted` non-retry, `without_address()` secret scrubbing, recorded in `clips.uploads_json`). |
| **Shorts, TikTok, Reels** (`Files.tsx`, `destination.ts`, `utils/exports.ts`) | `ExportMode::GpuToneMapSdr` + `forPhones(upright)` | Auto-9:16 crop (undone cleanly on destination switch if untouched). **H.264**, short side `1080`, max `60 fps`, `ExportQuality::Best`. | Mixed down, loudness normalized. | Written to `Exports/`. Never modifies original. |
| **YouTube** (`Files.tsx`) | `ExportMode::LosslessHdr` | **Stream copy** on plain trim (discloses `hidden_lead_ms` ≤ 3 s via `keptBeforeStart` / `notes_on`); re-encodes only on cuts, speed change, or crop. | Preserves original audio. | Written to `Exports/`, offers `Open YouTube Studio` button (`openYoutubeStudio`). |
| **A file** (`Files.tsx`, `crates/lumaclip-export/src/lib.rs`) | `LosslessHdr` (when `Keep HDR` on) or `GpuToneMapSdr` | User choices (`export_choices`): `Smaller / Balanced / Best`, `Auto / H.264 / HEVC / AV1`, height, fps. SDR uses **Source-Matched Bitrate Ceiling** (`source_matched_maxrate_kbps`, see §1.2). | Mixed down, loudness normalized. | Written to `Exports/`. |

### 1.2 How LumaClip's Source-Matched SDR Rate Control Works (`crates/lumaclip-export/src/lib.rs`)

For non-Discord SDR exports (`sdr_video_plan`), LumaClip **does not** use a dumb fixed bitrate or unbounded `-cq`. It derives an exact per-clip ceiling from the source file's MP4 index (`Mp4Index::busiest_second_kbps`):

- **Base `-cq` (`sdr_cq`):**
  - Codec baseline: `h264_nvenc = 21`, `hevc_nvenc = 23`, `av1_nvenc = 24`.
  - Resolution offset: `≤ 1080p → +0`, `1081–1440p → +1`, `> 1440p → +2`.
  - Quality offset: `Smaller → +4`, `Balanced → +0`, `Best → -3`.
- **Source-matched ceiling (`source_matched_maxrate_kbps`):**
  - Codec weight ratio: `codec_weight(out) / codec_weight(src)` where `H.264 = 1.0`, `HEVC = 0.7`, `AV1 = 0.6`.
  - Spatial scale: `pixel_ratio.clamp(0.01, 1.0).powf(0.75)`.
  - Frame pacing scale: `(out_fps / src_fps) * further_apart.powf(0.25)` where `further_apart = (speed * src_fps / out_fps).max(1.0)`.
  - Opening burst compensation: `out_secs / (out_secs + 0.6)` (`NVENC_OPENING_BURST_SECS = 0.6`).
  - Safety margin: `× 0.95`.
- **Table cap (`sdr_maxrate_cap_kbps`):** clamped to `min(source_cap, table_cap)` where H.264/HEVC is `1.30×` AV1 (`18 / 28 Mbps` at 1080p, `28 / 45 Mbps` at 1440p, `45 / 70 Mbps` at 4K for `<100 / ≥100 fps`).
- **Quality ceiling share (`ceiling_share`):** `Smaller = 0.50`, `Balanced = 0.75`, `Best = 1.00`.

### 1.3 HDR → SDR Pipeline & Fallback (`Route`, `Looks.tsx`)
- Primary route: **CUDA decode → Vulkan `libplacebo` tone-mapping → NVENC encode** (single GPU pass, zero host bounce).
- Automatic fallback (`Route::after`): disables `card_tonemaps` (falls back to CPU `zscale`) and/or `card_decodes` on driver/Vulkan failures, surfacing `tonemap_cpu_fallback` warning note (`CPU_TONEMAP_NOTE`).
- Look presets (`Looks.tsx`): `Natural`, `Brighter`, `Vivid`, plus `Adjust` sliders (`Brightness`, `Colour`, `Contrast`). Preview thumbnails are skipped automatically while recording a game so the GPU isn't contended.

### 1.4 The Exact Gap — "The 2-Minute Cliff"
On the user's screenshot of a **2:01.3 clip** sent to **Free Discord (20 MB)**:
- `DiscordAutoFit` must crush it to **`720p 30 fps, less smooth` (`18.3 MB`)** — and anything over ~4 minutes at 20 MB is refused outright as **`Too long`**.
- Conversely, sending the raw LumaClip recording (`AV1/HEVC 10-bit HDR`, often 300–800 MB for 2 minutes) fails fast browser sharing: it takes minutes on 20–50 Mbps residential uplinks, looks washed out or won't decode in browsers/phones, and lacks a zero-login disappearing link.

**Goal of R6 (`Share link`):** Fill the gap between **crushed 20 MB Discord uploads** and **huge raw HDR files** with a **Steam-style disappearing share link (default 2 days)** backed by the user's own cloud storage (**BYO Dropbox** first, extensible via `CloudShareProvider`).

---

## 2. Why BYO Dropbox & Extensible Provider Design

| Approach | Zero-Server / $0 Cost | No Moderation / DMCA Liability | Zero OAuth Audit Friction | Auto-Expiry | Inline Discord Embed | Decision |
| --- | :---: | :---: | :---: | :---: | :---: | --- |
| **LumaClip-hosted R2 + Worker** | Up to free tier | **No** (anon upload host = abuse/DMCA/CSAM risk at scale) | N/A | Native 48 h lifecycle | Yes | **Rejected** (doesn't scale safely past a friend group) |
| **Google Drive (BYO)** | Yes | Yes | **No** (OAuth verification >100 users + annual CASA audit risk) | No | No | **Rejected** |
| **Litterbox (`catbox.moe`)** | Yes | Yes | N/A | 1h–72h | Yes | **Rejected** (ToS forbids unapproved app embedding; AU/UK ISP DNS blocks) |
| **Streamable** | Free acct only | Yes | N/A | 90 d | Yes | **Rejected** (no public upload API) |
| **BYO Dropbox (OAuth PKCE + App Folder)** | **Yes ($0 forever)** | **Yes** (user's own account) | **Yes** (PKCE public client; free Production toggle lifts 500-user dev cap) | **Yes** (native on Paid + app-managed sweep on Free & Paid) | No (clean no-login browser player) | **Primary — Ship First** |
| **BYO S3 / Cloudflare R2** | **Yes** (R2 10 GB free, $0 egress) | **Yes** | N/A (access keys) | Native bucket lifecycle | **Yes** (direct `.mp4` + Range) | **Future plugin** via `CloudShareProvider` |

### Provider Abstraction (`crates/lumaclip-upload/src/cloud/mod.rs`)

```rust
pub trait CloudShareProvider: Send + Sync {
    fn id(&self) -> &'static str; // "dropbox" | future "s3"
    fn account_info(&self, cancel: &AtomicBool) -> Result<CloudAccountInfo, CloudError>;
    fn upload_file(
        &self,
        local_path: &Path,
        remote_name: &str,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(Sending),
    ) -> Result<UploadedRemoteFile, CloudError>;
    fn create_share_link(
        &self,
        remote_path: &str,
        expires_at: Option<DateTime<Utc>>,
        cancel: &AtomicBool,
    ) -> Result<CreatedShareLink, CloudError>;
    fn delete_file(&self, remote_path: &str, cancel: &AtomicBool) -> Result<DeleteOutcome, CloudError>;
    fn disconnect(&self, delete_remote_folder: bool, cancel: &AtomicBool) -> Result<(), CloudError>;
}
```

Putting Dropbox behind `CloudShareProvider` keeps `jobs/`, `db.rs`, IPC commands, and React UI completely provider-agnostic.

---

## 3. Video Compression & Encoding Rules for `Share link`

**Core rule:** Reuse `crates/lumaclip-export`'s existing `run_export_cancellable`, `sdr_video_plan`, `source_matched_maxrate_kbps`, `reduced_fps`, and `Route` — **zero duplicated encoder/rate-control code.**

### 3.1 Three Presets

| Preset | Label | Mode & `OutputOptions` | Target Specs | Audio & Privacy | Typical 2:01 1440p60 Size |
| --- | --- | --- | --- | --- | --- |
| `web_ready` *(default)* | **Web-ready** | `GpuToneMapSdr { tonemap, use_av1: false }`<br>`OutputOptions { quality: Balanced, codec: H264, max_height: 1080 (1920 upright), max_fps: 60 }` | **1080p, up to 60 fps**, H.264 8-bit SDR, `-movflags +faststart`. Never upscales. `reduced_fps()` whole-fraction cadence (`144→48`, `165→55`, `120→60`). Uses `sdr_cq = 21`, `ceiling_share = 0.75`. | Loudness-normalized stereo AAC. `hidden_lead_ms = 0` (no pre-trim frames leak). | **~55–95 MB** (fast browser play on Chrome/Safari/iOS/Android; fast ~15–30 s upload on 30 Mbps uplink) |
| `sharp` | **Sharp** | `GpuToneMapSdr { tonemap, use_av1: false }`<br>`OutputOptions { quality: Best, codec: H264, max_height: 1440 (2560 upright), max_fps: 60 }` | **Up to 1440p, up to 60 fps**, H.264 8-bit SDR, `-movflags +faststart`. Hidden or shown disabled when source short side ≤ 1080 *(actually offered only if source short side > 1080; otherwise `Web-ready` already matches source height and `Sharp` becomes "Best quality at 1080p" — see below)*. Uses `sdr_cq = 21/22 - 3`, `ceiling_share = 1.0`. | Loudness-normalized stereo AAC. `hidden_lead_ms = 0`. | **~110–180 MB** |
| `original` | **Original** | `ExportMode::LosslessHdr` | Bit-exact stream copy on plain trim (`AV1/HEVC 10-bit HDR`). Re-encodes only on cuts/speed/crop. | Keeps original audio tracks & HDR. **Discloses both** HDR browser caveat (when `is_hdr`) **and** `keptBeforeStart` (`≤ 3 s` pre-trim frames when `start_ms > 0`). | **~250–650 MB** (slowest upload; may require Dropbox transcode or download to play properly) |

> **Important refinement for `Web-ready` / `Sharp` on 1080p sources:**
> - If `min(src_w, src_h) <= 1080`, `Web-ready` is `1080p Balanced` and `Sharp` is `1080p Best` (both H.264 SDR, never upscaled).
> - If `min(src_w, src_h) > 1080`, `Web-ready` is `1080p Balanced` and `Sharp` is `1440p Best` (capped to source).

### 3.2 Super-Ultrawide H.264 Guard (Critical Bug Prevention!)
In `crates/lumaclip-export/src/lib.rs`, `sdr_video_encoder` currently flips from `h264_nvenc` to `av1_nvenc`/`hevc_nvenc` when `width > 4096 || height > 4096` (e.g., `5120×1440`).
For `Share link` (`Web-ready` and `Sharp`), silently emitting AV1/HEVC would **break browser playback on Safari/older devices and stall Dropbox's player**.
- **Required rule:** Add a small `clamp_to_h264_max(w, h)` guard (mirroring `discord_fit.rs:124-129`) when `output.codec == ExportCodec::H264` and a new flag (or explicit `force_h264: true` on `OutputOptions` / `ExportRequest`) is set, scaling `5120×1440` down to **`4096×1152`** (even-aligned) so output is **always H.264** for web-ready links.

### 3.3 Honest Size Estimate Formula (Client-Side Preview)
Unlike `DiscordAutoFit`, CQ-VBR depends on scene motion, so the UI **never** promises an exact MB cap — it displays **`about XX MB`**:
- `original`: `(clip.file_size_bytes * (edit.end_ms - edit.start_ms)) / max(1, clip.duration_ms)` (same formula as `Files.tsx::copiedSize`).
- `web_ready` / `sharp`: estimate from `min(source_scaled_kbps, sdr_maxrate_cap_kbps * ceiling_share)` × `0.60` typical motion factor + `160 kbps` audio × `effective_dur_secs / 8`.
- Updated in real time as the user trims, cuts, changes speed, crops, or toggles preset.

### 3.4 Look on Normal Screens (`<Looks />`)
Reuse existing `Looks` component identically: shown whenever `clip.is_hdr && preset !== "original"`.

---

## 4. Dropbox OAuth 2.0 PKCE, App Folder Sandbox & Secrets

### 4.1 Hard Platform Constraint: Exact Redirect URI Matching
Dropbox **forbids dynamic/ephemeral loopback ports** (`http://127.0.0.1:0/...`). Every `redirect_uri` must match byte-for-byte with one pre-registered in the Dropbox App Console.

- **Exact 3-port loopback fallback** (register all 3 in Dropbox App Console):
  1. `http://127.0.0.1:47621/dropbox/callback`
  2. `http://127.0.0.1:47622/dropbox/callback`
  3. `http://127.0.0.1:47623/dropbox/callback`
- **Last-resort fallback:** If all 3 ports are bound by other software, omit `redirect_uri` so Dropbox shows the auth code on-screen for manual paste in LumaClip (zero chance of permanently bricking connect).

### 4.2 PKCE Flow & Security Rules
- `code_verifier`: 64 random bytes (`OsRng`), Base64URL without padding (RFC 7636).
- `code_challenge`: `BASE64URL(SHA256(code_verifier))`, `code_challenge_method=S256`.
- `state`: 32 random bytes, verified constant-time on callback to prevent CSRF.
- Authorize URL: `https://www.dropbox.com/oauth2/authorize` with `token_access_type=offline`, `response_type=code`, `client_id=<DROPBOX_APP_KEY>`, `scope=files.content.write files.content.read sharing.write sharing.read account_info.read`.
- Local HTTP listener binds `127.0.0.1:<port>` only, **120 s timeout**, cancellable, replies with a minimal dark HTML confirmation page (`"Connected to LumaClip — you can close this tab."`).
- Token exchange & refresh: `POST https://api.dropboxapi.com/oauth2/token` (no client secret needed — pure public PKCE client).
- **App Folder sandbox:** Dropbox restricts LumaClip strictly to `/Apps/LumaClip/`. LumaClip **cannot** read, list, or touch any other file or folder in the user's Dropbox.

### 4.3 Credential Storage (`crates/lumaclip-upload/src/secrets.rs`)
- Store **only** the `refresh_token` in Windows Credential Manager under key `cloud_dropbox_refresh` (well under `MAX_CRED_UTF16_BYTES = 2560`; verify length via existing `validate_secret_length`).
- Hold short-lived 4-hour `access_token` **in memory only** (`parking_lot::Mutex<Option<AccessToken>>`), refreshing lazily when `< 60 s` left or on HTTP `401`.
- Non-secret metadata stored in `UploadConfig::cloud_share`: `provider`, `account_email`, `default_retention`, `default_preset`.
- **Zero secret leaks:** Mirror `discord.rs::without_address()` — scrub `Authorization` headers, `access_token`, `refresh_token`, and `code` from every `anyhow` / `Display` / `Debug` error and log line.

### 4.4 Maintainer Dropbox App Console Checklist
1. Create a **Scoped access → App folder** app named `LumaClip` (folder becomes `/Apps/LumaClip`).
2. Enable permissions: `account_info.read`, `files.content.read`, `files.content.write`, `sharing.read`, `sharing.write`.
3. Register the 3 redirect URIs:
   - `http://127.0.0.1:47621/dropbox/callback`
   - `http://127.0.0.1:47622/dropbox/callback`
   - `http://127.0.0.1:47623/dropbox/callback`
4. Bake the **public** App Key (`DROPBOX_APP_KEY`, not a secret) into `crates/lumaclip-upload/src/cloud/dropbox.rs` (overridable by env var for dev/self-builds).
5. Before public release, click **Apply for production** in Dropbox Console to lift the 500-user Development mode cap (free, no CASA audit).

---

## 5. Chunked Upload Engine, Deduplication & Failure Safety

### 5.1 End-to-End Flow

```mermaid
sequenceDiagram
    actor User
    participant UI as Send.tsx ("Share link")
    participant Job as JobQueue (src-tauri)
    participant Exp as lumaclip-export
    participant DBX as Dropbox API
    participant DB as SQLite (shared_links)

    User->>UI: Click "Share link"
    UI->>Job: invoke("start_job", ShareLink request)
    Job->>DB: Check active shared_links by made_of fingerprint
    alt Active non-expired link exists
        DB-->>Job: Return existing URL
        Job-->>UI: Copy URL to clipboard (0 encode, 0 upload)
    else No matching link
        Job->>Exp: run_export_cancellable -> Exports/Shared/<tmp>.mp4
        Exp-->>Job: Progress 0..100% ("Making the copy")
        Job->>DBX: upload_session/start -> append_v2 (8 MiB chunks) -> finish
        Note over DBX: /Shared/<stem>_<short_id>.mp4 (mute: true)
        DBX-->>Job: Progress via 64 KiB counted() pipe ("Uploading X of Y MB")
        Job->>DBX: create_shared_link_with_settings(public, expires?)
        alt Free Basic account refuses expires
            Job->>DBX: Retry without expires (native_expiry = false)
        end
        DBX-->>Job: Shared URL
        Job->>DB: Insert shared_links + append UploadRecord
        Job->>Job: Delete local staging MP4 + copy URL to clipboard
        Job-->>UI: "Link copied" + active link card
    end
```

### 5.2 Upload Protocol Details (`crates/lumaclip-upload/src/cloud/dropbox.rs`)
- **Chunk size:** **8 MiB** (`8 * 1024 * 1024`, a multiple of Dropbox's recommended 4 MiB boundary). Bounds memory usage to 8 MiB regardless of clip size (works seamlessly for stitched 2 GB clips).
- **Single-file fast path:** Files ≤ 8 MiB complete in a single `upload_session/finish` (or `upload` endpoint) — keeping one unified code path via `upload_session` avoids drift.
- **Progress & cancellation:** Reuse `discord.rs`'s `counted()` 64 KiB pipe pattern, 50 ms cancel polling, and 120 s stall timeout per chunk.
- **Retries:**
  - `401 invalid_access_token` → refresh token once in-flight and retry the failed request.
  - `429 rate_limit` → honor `Retry-After` if ≤ 30 s, wait with cancel polling, retry once per chunk.
  - `5xx` / transient connection reset on `append_v2` → retry up to 2 times using exact `offset` (Dropbox idempotently rejects mismatched offset with `correct_offset` if a chunk already landed!).
- **Commit metadata:**
  ```json
  {
    "path": "/Shared/Hades_II_boss_a1b2c3d4.mp4",
    "mode": "add",
    "autorename": true,
    "mute": true
  }
  ```
  `mute: true` suppresses noisy Dropbox desktop tray notifications on the user's PC.
- **Staging & disk hygiene:**
  - Export writes into `Exports/Shared/.making_<uuid>.mp4`.
  - **On upload failure or cancel:** keep the staged file temporarily so clicking **`Try again`** skips re-encoding (same pattern as `Made` in `jobs/sending.rs`), swept automatically after 14 days by `Copies::remove_old` (or removed immediately on job cancel if user dismisses).
  - **On success:** delete the local staging `.mp4` immediately after `shared_links` commit so local disk usage doesn't double!
- **Orphan remote cleanup:**
  - If `upload_session/finish` succeeds but `create_shared_link_with_settings` fails, persist a `shared_links` row with `status = 'delete_failed'` (or retry link creation on the known `remote_path` during `Try again`!) so retrying never uploads the same video twice and cleanup never loses track of it.

### 5.3 Idempotent Deduplication (`made_of` Fingerprint)
```rust
let made_of = json!([
    env!("CARGO_PKG_VERSION"),
    clip.id,
    clip.file_size_bytes,
    clip.duration_ms,
    edit_without_stamp,
    preset,      // "web_ready" | "sharp" | "original"
    provider_id, // "dropbox"
]).to_string();
```
If an `active` row exists with the same `made_of` and (`expires_at IS NULL || expires_at > Utc::now()`):
- Skip export & upload completely.
- Copy the live URL to the clipboard immediately and show `"Link copied (already uploaded)"`.

---

## 6. Two-Layer Auto-Expiry & SQLite Schema

### 6.1 Downgrade-Safe Table (`crates/lumaclip-core/src/db.rs`)
Add a dedicated table `shared_links` (older LumaClip versions ignore unknown tables, matching `screenshots`):

```sql
CREATE TABLE IF NOT EXISTS shared_links (
    id              TEXT PRIMARY KEY,
    clip_id         TEXT NOT NULL,
    provider        TEXT NOT NULL,              -- "dropbox"
    remote_path     TEXT NOT NULL,              -- "/Shared/clip_abc123.mp4"
    url             TEXT NOT NULL,              -- "https://www.dropbox.com/scl/fi/..."
    file_size_bytes INTEGER NOT NULL,
    preset          TEXT NOT NULL,              -- "web_ready" | "sharp" | "original"
    made_of         TEXT NOT NULL,              -- dedup fingerprint
    created_at      TEXT NOT NULL,              -- RFC 3339 UTC
    expires_at      TEXT,                       -- RFC 3339 UTC, NULL for "keep"
    native_expiry   INTEGER NOT NULL DEFAULT 0, -- 1 if Dropbox enforced server-side expiry
    status          TEXT NOT NULL DEFAULT 'active' -- active | expired | revoked | delete_failed
);
CREATE INDEX IF NOT EXISTS idx_shared_links_clip ON shared_links(clip_id);
CREATE INDEX IF NOT EXISTS idx_shared_links_status_exp ON shared_links(status, expires_at);
```
Also append a standard `UploadRecord { provider: "dropbox", url, uploaded_at }` to `clips.uploads_json` so existing upload history stays consistent.

### 6.2 Retention Options
- **`2 days`** *(default — mirrors Steam Quick Share)*
- **`7 days`**
- **`30 days`**
- **`Keep`** (`expires_at = NULL`, manual revoke only)

### 6.3 Two-Layer Expiration Sweep
1. **Layer 1 — Server-side (Paid Dropbox):** Pass `settings.expires` (ISO 8601 UTC) to `create_shared_link_with_settings`. Link stops working at the exact second even when the user's PC is powered off.
2. **Layer 2 — App-managed cleanup (Free *and* Paid Dropbox):**
   - Runs quietly on a background thread **10 s after startup (skipped if recording a game!)** and lazily before any new `Share link` upload.
   - Finds all rows where `status IN ('active', 'delete_failed') AND expires_at IS NOT NULL AND expires_at <= now`.
   - Calls `provider.delete_file(&row.remote_path)`.
   - On `Deleted` or `NotFound` (`path_lookup/not_found` — user manually deleted it in Dropbox) → mark `status = 'expired'`.
   - On transient error (offline) → keep `status = 'delete_failed'` and retry next sweep silently (never pops error toasts on startup!).
   - Deleting a local clip in LumaClip does **not** kill an already-shared link immediately (the remote copy lives until `expires_at` or manual revoke from Settings → Sharing).

---

## 7. UX, Copy & Placement

Matches LumaClip's dark design tokens (`base.css`, `send.css`, `settings.css`) and plain, direct voice.

### 7.1 Editor → `Send it to` (5th Destination)
- Insert **`Share link`** directly below **`Discord`** (icon: `link` — new 18×18 stroke icon in `src/kit/icons.tsx`):
  - Connected: `Share link` · right label `Dropbox · 2 days` (or active retention).
  - Disconnected: `Share link` · right label `Dropbox`.
- **Overflow nudge in `Discord.tsx`:** When `!now.fits` or `now.below_sharpness_floor`, show a single subtle inline link:
  > *Or share at 1080p 60 via a Dropbox link.*
  Clicking switches destination to `share_link` (keeping exact trim/cut/look!).
- **Honesty line (always shown on `Share link`):**
  > *Opens in the browser — no Dropbox account needed. Clicking it in Discord opens a browser tab rather than playing inside chat.*
- **Disconnected state:** Calm 3-line pitch (your own Dropbox `/Apps/LumaClip`, auto-deletes after 2 days, no sign-in for friends) + white **`Connect Dropbox`** button (transitions cleanly to `Waiting for browser…` + `Cancel` + fallback `Paste code instead`).
- **Connected state:**
  - Big output line: **`1080p`** `60 fps, Web-ready` (updates live for `Sharp` / `Original`).
  - Facts line: `2:01.3, about 68 MB` · `Dropbox` link (opens Settings → Sharing).
  - `Quality` segmented control: `Web-ready` | `Sharp` | `Original`.
  - `Keep link` segmented control: `2 days` | `7 days` | `30 days` | `Keep`.
  - `<Looks />` section when `clip.is_hdr && preset !== "original"`.
  - HDR / pre-trim notices only when `preset === "original"`.
  - Active-link card when already uploaded for this edit/preset: `Expires in 1d 19h` (or `Kept until deleted`), **`Copy link`**, **`Open`**, **`Delete link`** (inline confirm, no heavy modal).
  - Primary white button: **`Share link`** → animated two-stage progress bar (`Making the copy` → `Uploading 24 of 68 MB`) → **`Link copied`**.
  - Footer pair: `Replace` + `More`.

### 7.2 Settings → `Sharing` (`SharingPart.tsx`)
Add a single `cloud-share` row under `channels`:
- Connected: `squiggle@example.com` + thin quota bar (`1.4 TB of 2 TB used`), **Default quality** (`Web-ready / Sharp / Original`), **Keep links for** (`2 days / 7 days / 30 days / Keep`), **`Disconnect`** button (with optional unchecked checkbox: *"Also delete /Apps/LumaClip/Shared"*).
- Expandable **Active shared links (N)** list showing clip title, preset, expiry countdown, **`Copy`**, **`Delete`**, and **`Clean up expired`** button.
- R3 **Simple Settings** keeps its clean 5 story rows unchanged (no clutter).

### 7.3 `UploadConfig` Extension (`crates/lumaclip-core/src/config.rs`)
```rust
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudShareConfig {
    /// None until the user connects a provider ("dropbox").
    pub provider: Option<String>,
    pub account_email: Option<String>,
    pub default_retention: ShareRetention, // TwoDays (default) | SevenDays | ThirtyDays | Keep
    pub default_preset: SharePreset,       // WebReady (default) | Sharp | Original
}
```
Added to `UploadConfig` with `#[serde(default)]` so older configs load seamlessly and older LumaClip builds ignore the extra key.

---

## 8. Protect List, Edge Cases & Open Questions

### Protect List (Zero Regressions)
- `Discord` Auto-Fit (`discord_fit.rs`, `Discord.tsx`, `Copies` 14-day cache, `PostToChannel` webhook).
- `FirstStart.tsx` (full-screen onboarding + v2.2.0 sequential `useSavedAtOnce`).
- Separate voice track (`Sound.tsx`) and cut-outs/speed (`Cuts.tsx`, `Tools.tsx`).
- `StitchClips` (R4), `Replay` RAM limits (R5), `Simple | Advanced` settings (R3), `docs/` untouched.

### Edge-Case Matrix

| Case | Behavior |
| --- | --- |
| **Free Dropbox (2 GB) rejects `expires`** | Catch `not_authorized`/`no_permission`, retry `create_shared_link_with_settings` without `expires`, save `native_expiry = false`. Background sweep deletes file at `expires_at` to kill link & free space. |
| **Mid-upload disconnect / sleep** | Cancel/fail cleanly, keep local staging MP4 for instant `Try again` (skips re-encode), never save broken link row. |
| **Dropbox quota full (`insufficient_space`)** | Non-retryable clear message naming required MB vs free MB + button to open Settings → Active shared links to clear expired clips. |
| **Token revoked in Dropbox web UI (`401` on refresh)** | Mark disconnected in UI with calm message (*"Dropbox access ended. Reconnect to share links."*), keep existing link history readable. |
| **Super-ultrawide (`5120×1440`)** | Clamped to `4096×1152` H.264 for `Web-ready` / `Sharp` — never silently flips to AV1/HEVC. |
| **User deletes file directly on Dropbox** | Delete/sweep sees `path_lookup/not_found` → treats as already removed and updates row status cleanly. |
| **Stitched clip (R4) > 200 MB** | Works seamlessly via 8 MiB chunked `upload_session` (zero 150 MB `/files/upload` ceiling). |
| **Local clip deleted while link is active** | Remote link lives until `expires_at` (or user clicks `Delete` under Settings → Active shared links). |

### Open Questions Before Implementation

> [!IMPORTANT]
> 1. **UI Placement:** Should **`Share link`** be the **5th top-level destination** under `Discord` (as mocked in [cloud-share-mockup.html](cloud-share-mockup.html)), or tucked inside `Discord`'s panel? *(Recommendation: 5th destination — keeps `Discord` pure and lets `Share link` own its own `Web-ready / Sharp / Original` presets and expiry.)*
> 2. **Dropbox App Key:** Ready to register a free Dropbox App Console app (`App Folder`, 3 redirect URIs) so we can bake the public `DROPBOX_APP_KEY` into builds, or should we support a dev/env override first while testing?
> 3. **Scope for Round 2:** Ship **BYO Dropbox only** in Round 2 (keeping `CloudShareProvider` trait ready), and hold **BYO S3 / Cloudflare R2** for Round 3 only if users ask for custom-domain Discord inline embeds?
