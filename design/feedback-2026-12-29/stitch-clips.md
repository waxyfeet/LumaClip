# LumaClip Feature Spec — Stitch Clips Together (Lossless Join)

**Date:** 2026-12-29  
**Origin:** Waxxy (feature request + Library multi-select screenshot)  
**Interactive Mockup:** [stitch-mockup.html](./stitch-mockup.html) (open directly in any browser or HTML Preview; works offline)

---

## 1. Plain-English End Result

Select 2 or more clips in the Library and click **Stitch together** in the bottom selection bar (or right-click menu). A clean confirmation dialog orders them chronologically (oldest first) with drag-and-drop and up/down reordering and uses a **3-tier model** with zero silent quality loss:

1. **Tier 1 — Instant Lossless (default):** When video and audio match, stream-copies everything in under a second (`100%` original quality, HDR, and separate audio tracks).
2. **Tier 2 — Lossless Video + Audio Silence Pad:** When video matches and only audio track count differs (e.g., Discord wasn't running during one clip: `2 tracks` vs `3 tracks`), keeps video `100%` untouched (`-c:v copy`) and pads the missing lane with silence so separate voice/mic controls stay intact.
3. **Tier 3 — Opt-In Convert to Match (Lowest Common Denominator):** When video formats differ (resolution, FPS, codec, or HDR + SDR), flags **only the true outlier(s)** (majority-anchor rule) and gives two clear 1-click choices: **Remove** the outlier for instant lossless stitching, or toggle **Convert all N clips to match** to run a single-pass GPU encode to the lowest common denominator (`Convert & stitch`).

Original clips stay untouched by default, with an opt-in **Delete original clips after** toggle (off by default) that moves them to the Recycle Bin once the new clip is safely saved. Stitching automatically drops subtle join-point markers at each clip seam (so `,` / `.` in the Editor jump straight to every join), places the stitched clip right beside its source session in the Library, and opens it straight in LumaClip's Editor just like any other recording.

---

## 2. Formal Use Cases

### UC-S1: Stitch Compatible Clips (Happy Path — Lossless Stream Copy)

- **Actor:** User browsing the Library with multiple clips from the same session (e.g., consecutive replays `19:07`, `19:09`, `19:10`).
- **Precondition:** At least 2 reachable clips are selected in the Library (`Library.tsx` / `Bar.tsx`).
- **Trigger:** User clicks **Stitch together** in `.lib-bar` (when `clips.length >= 2`, **Stitch together** becomes the primary action on the bar: `Stitch together · Star · Delete · More ▾ · ×`, while multi-clip **Copy for Discord** moves cleanly inside **More ▾** so Library organization stays distinct from heavy batch encoding) or selects **Stitch together** in the multi-selection right-click menu (`PickedMenu`). Single-clip cards, the Editor, and 1-clip selection keep **Copy for Discord** as the primary button.
- **Main Flow:**
  1. The **Stitch clips together** dialog opens.
  2. Selected clips are pre-sorted **oldest first** (`playedAt` ascending — opposite of the Library's newest-first order) so consecutive replays play forward naturally (`19:07 → 19:09 → 19:10`).
  3. Each row displays: order number (`1`, `2`, `3`), drag handle, thumbnail, timestamp & game, title, duration, format summary (`1440p 60 HDR · 3 tracks`), up/down reorder buttons (`↑` / `↓`), and a remove button (`×`).
  4. Below the list, a single compatibility summary confirms:  
     `1440p · 60 fps · HDR · 3 audio tracks · Lossless — original quality, nothing re-encoded`  
     along with total combined duration and approximate total size.
  5. Optional fields: **Name** (defaults to placeholder like `"vodka (3 clips)"`), **`Open in editor when done`** toggle, and **`Delete original clips after`** toggle (**off by default**, see `UC-S5`).
  6. User clicks **Stitch together**.
  7. A background `JobRequest::StitchClips` job runs FFmpeg concat stream copy (`-f concat -safe 0 -i list.txt -map 0 -c copy -movflags +faststart`) into an `Unfinished` temp file in `clips_dir`.
  8. Post-flight verification reads the finished MP4 via `Mp4Index::read` to confirm integrity, exact duration, and size.
  9. Atomic rename gives the file its final name (`{stem}_stitch_{short_id}.mp4`), inserts a new `ClipRecord` (`origin: ClipOrigin::Edit`, `recorded_at: Some(newest.happened_at())`, preserving each source clip's existing markers offset by cumulative clip duration plus an auto-added `stitch_join` marker at every clip seam for `Clip 2`, `Clip 3`, …), triggers thumbnail generation, and leaves every source clip and file untouched unless `delete_originals` was explicitly turned on (`UC-S5`).
  10. Selection clears. If *"Open in editor when done"* is checked, the Editor opens the new clip; otherwise a toast announces `"New clip is in the Library"` with an **Open** action.
- **Acceptance Criteria:**
  - **Stitch together** only appears when ≥ 2 clips are selected.
  - Zero video or audio re-encoding occurs (100% stream copy, preserves 10-bit HDR and separate audio lanes).
  - Originals are never modified or deleted.
  - Reordering via drag-and-drop and `↑` / `↓` buttons both determine the exact output playback order.
  - Join-point markers appear at every clip boundary in the Editor (`Overview.tsx` / `Strip.tsx`, navigable via `,` / `.`) without overriding `ClipRecord::moment()` / `momentOf()`.

### UC-S2: Back-to-Back Overlapping Replays

- **Actor:** User who pressed `Save Replay` twice within 2 minutes (e.g., `19:09` 2:02 and `19:10` 2:01 overlap by ~1 min).
- **Precondition:** Two adjacent clips in the ordered stitch list come from the same `game_exe` and their `[playedAt - duration_ms, playedAt]` intervals overlap.
- **Main Flow:**
  1. Dialog displays a quiet, non-blocking informational hint:  
     *"Clips 2 and 3 overlap by about 1 min — you can cut out the repeated part in the editor afterwards."*
  2. **Stitch together** remains enabled and joins the clips verbatim without dropping or guessing frames.
- **Acceptance Criteria:**
  - Reordering clips re-evaluates adjacent overlap hints live.
  - Overlap never blocks stitching.

### UC-S3: Format Mismatch & Opt-In Lowest-Common-Denominator Fallback (3-Tier Model)

- **Actor:** User who selected clips with mismatched audio lanes or video formats (e.g., 3 × `1440p 60 HDR AV1` + 1 × `1080p 60 SDR HEVC`).
- **Majority-Anchor Rule:** Compatibility is anchored on the **most common video+audio format** (tie-break: longest combined duration, then earliest clip) — never blindly on clip #1 — so only the true outlier(s) are flagged.
- **Tier 2 — Audio-Only Mismatch (Automatic Lossless Video + Silence Pad):**
  - When all clips share identical video parameters (`width`, `height`, `fps`, `codec`, `is_hdr`) and only audio track count differs (e.g., `2 tracks` vs `3 tracks`):
    1. Video stays **100% lossless (`-c:v copy`)**.
    2. The missing audio lane is padded with silence (`anullsrc` → 192k AAC / `AAC_SILENT_FRAME`) so all tracks remain separate and aligned in the Editor.
    3. A calm info note explains: *"Lossless video — missing audio track will be silent during clip X."* Primary button remains **`Stitch together`**.
- **Tier 3 — Video Mismatch (Never Silent — Explicit 1-Click Choice):**
  - When any clip differs in `width`, `height`, `fps`, `codec`, or `is_hdr`:
    1. Outlier row(s) are highlighted with a `--bad` (`#ff7466`) left bar and plain-English reason (e.g., `"1080p (vs 1440p), SDR (vs HDR), HEVC (vs AV1), 2 audio tracks (vs 3)"`).
    2. Banner offers two clear paths:
       - **Keep it lossless:** Click **Remove** on the flagged outlier row(s) → immediately returns to Tier 1 instant lossless stitching.
       - **Keep all N clips:** Toggle **`Convert all N clips to match`** (**off by default** on every open).
    3. When **`Convert all N clips to match`** is turned **ON**, the dialog shows the exact deterministic Lowest Common Denominator (LCD) target — zero extra dropdowns:
       - **Resolution:** lowest height (`lanczos` + `setsar=1`; letterbox `pad` if aspect ratios differ).
       - **Frame rate:** lowest FPS (e.g., `120` + `60` → `60 fps`).
       - **Color:** stays **10-bit HDR (`Rec.2020 PQ`, `p010le`)** if *all* clips are HDR; otherwise converts HDR clips to **SDR (`Rec.709`)** via `LOOK_NATURAL` (`libplacebo` BT.2390 with `zscale` CPU fallback). *(Inverse tone-mapping SDR → HDR is never done.)*
       - **Codec:** best GPU codec (`av1_nvenc` on RTX 40+, `hevc_nvenc` on RTX 20/30, `-preset p5 -cq 24`, 3 s GOP so the new clip still trims cleanly in the Editor).
       - **Audio:** union of separate audio tracks (`[Game, Voice chat, My microphone]`), padding missing lanes with silence so per-track muting still works.
    4. Outlier rows switch from red errors to calm conversion notes (e.g., `1440p HDR → 1080p SDR`), and the primary button enables with the label **`Convert & stitch`**.
- **Acceptance Criteria:**
  - In a `3 × 1440p HDR + 1 × 1080p SDR` selection, **only** the `1080p SDR` outlier is flagged (regardless of chronological position).
  - LumaClip **never** silently re-encodes when the user expects a lossless stitch.
  - `Convert all N clips to match` always defaults `false` when the dialog opens.
  - Removing the outlier(s) immediately restores instant lossless **`Stitch together`**.

### UC-S4: Clips With Saved Editor Trims / Offline Clips

- **Saved non-destructive `clip.edit`:** If any clip in the list has an existing Editor trim/cut (`clip.edit !== null`), the dialog shows a quiet note: *"Uses the full original recordings so nothing is re-encoded."*
- **Offline / unreachable clip:** Flagged inline (*"Not connected right now"*) with a 1-click **Remove** button; **Stitch together** stays disabled while an offline clip remains in the list.
- **Fewer than 2 clips left:** If the user removes rows down to 1 clip, the dialog shows `"Select at least 2 clips to stitch together"` and disables **Stitch together**.

### UC-S5: Delete Original Clips After Stitching (Opt-In, Off by Default)

- **Actor:** User who wants to replace the separate source clips with the single stitched clip to save space and keep the Library tidy.
- **Precondition:** Stitch dialog is open with ≥ 2 valid, compatible clips.
- **Main Flow:**
  1. The **Delete original clips after** toggle defaults to **OFF** on **every** dialog open (never persisted/sticky, preventing accidental deletion on a later stitch).
  2. When turned **ON**, the footer notice switches from *"Original clips are never changed or deleted."* to an amber warning: *"Moves the N original clips to the Recycle Bin once the new clip is safely saved."*
  3. **Strict safety order:** The daemon only moves source clips to the Recycle Bin (via the existing Recycle Bin delete path) and removes them from `ClipCatalog` **after** the stitched MP4 passes `Mp4Index::read`, atomic rename completes, and the new `ClipRecord` is committed to SQLite.
  4. If stitching fails or is cancelled at any step, **zero** original clips are deleted.
  5. When done, the toast confirms both creation and cleanup (e.g., `"vodka (3 clips)" ready · 3 originals moved to Recycle Bin`).
- **Alternate Flow A (Drive without Recycle Bin):**
  - On drives/shares without a Recycle Bin (same rule as `StoragePart` / `recycle.rs`), the amber wording states honestly: *"Deletes the N original clips for good once the new clip is safely saved."*
- **Alternate Flow B (Starred source clip):**
  - If any source clip is starred, an inline note calls it out explicitly so a starred clip is never deleted silently (e.g., *"Includes 1 starred clip."*).
- **Acceptance Criteria:**
  - Toggle is always `false` when the dialog opens.
  - Failed or cancelled stitch jobs never delete any source clip.
  - Originals remain untouched if the new MP4 fails post-flight verification or SQLite insert fails.

---

## 3. Technical Grounding & Codebase Audit

### Verified Reuse Opportunities (Minimal New Code)

LumaClip already has almost every building block needed for this feature:
- **Multi-select bar & right-click menu:** `apps/lumaclip-studio/src/library/Bar.tsx` and `MoreMenu.tsx` (`PickedMenu`) already receive the exact `clips: ClipRecord[]` selection.
- **Background job queue & atomic writes:** `apps/lumaclip-studio/src-tauri/src/jobs.rs` and `jobs/saving.rs` (`SaveAsClip` pattern) already handle `Unfinished::making(&clips_dir)`, atomic rename, catalogue insert rollback on error, thumbnail queueing, and tray balloons.
- **Library origin enum:** `ClipOrigin::Edit` in `crates/lumaclip-core/src/db.rs` (line 119) already exists — **zero SQLite schema migration** and 100% backwards-compatible with older LumaClip builds.
- **MP4 verification & container reading:** `Mp4Index::read` in `crates/lumaclip-export/src/mp4_index.rs` already reads exact MP4 duration, edit lists, and stream metadata.

### Files to Add / Update

| Layer | File | Change |
| :--- | :--- | :--- |
| **Frontend UI** | `apps/lumaclip-studio/src/library/Bar.tsx` (lines 34–61) | When `clips.length >= 2`, render **Stitch together** as the primary button (`btn main`) alongside `Star`, `Delete`, `More ▾`, and `×`, moving multi-clip **Copy for Discord** out of the primary bar slot (keep `Copy for Discord` primary when `clips.length === 1`). |
| **Frontend UI** | `apps/lumaclip-studio/src/library/MoreMenu.tsx` (lines 75–98) | Add **Stitch together** item to `PickedMenu` when `clips.length >= 2`, and add **Copy for Discord** inside `pickedItems(clips)` (`More ▾`) when `clips.length >= 2` (note: `"Separate files, up to 10 clips"`). |
| **Frontend UI** | `apps/lumaclip-studio/src/library/StitchDialog.tsx` *(new)* | Reorderable list (drag + `↑`/`↓`), **majority-anchor** compatibility checker, 3-tier banner (Lossless / Audio Pad / Opt-In LCD Convert), overlap detector, trim note, optional title field, *"Open in editor when done"* toggle, *"Delete original clips after"* toggle (always defaults `false`). |
| **Core DB** | `crates/lumaclip-core/src/db.rs` | Add `MarkerKind::StitchJoin` (`"stitch_join"`) so clip seams stay distinct from `ManualPin` (leaving `ClipRecord::moment()` untouched) and `AutoAudioSpike`. |
| **Frontend Types** | `apps/lumaclip-studio/src/types.ts` | Add `\| { kind: "stitch_clips"; clip_ids: string[]; title?: string \| null; allow_convert?: boolean; delete_originals?: boolean }` to `JobRequest`, and add `"stitch_join"` to `HighlightMarker["kind"]`. |
| **Frontend UI** | `apps/lumaclip-studio/src/editor/Overview.tsx` & `Strip.tsx` | Return `m.label ?? "Clip join"` from `markName(m)` in `Overview.tsx` and style `.ed-mark.join` subtly while `,` / `.` in `Strip.tsx` navigate them automatically. |
| **Tauri Jobs** | `apps/lumaclip-studio/src-tauri/src/jobs.rs` | Add `JobRequest::StitchClips { clip_ids: Vec<String>, title: Option<String>, #[serde(default)] allow_convert: bool, #[serde(default)] delete_originals: bool }` (preserving caller-supplied order!), wire `new_job`, `told_by_balloon`, and `part::title_of`. |
| **Tauri Jobs** | `apps/lumaclip-studio/src-tauri/src/jobs/saving.rs` | Add `pub(crate) struct StitchClips` modeled on `SaveAsClip`: atomic temp file `{stem}_stitch_{short_id}.mp4`, insert `ClipRecord` (`origin: ClipOrigin::Edit`, `created_at: Utc::now()`, `recorded_at: Some(newest.happened_at())`, merged `hdr_stats` max, preserved `mastering_display` / `sdr_white_nits` / `tracks`, cumulative-offset source `markers` + auto-generated `MarkerKind::StitchJoin` seam markers (`timestamp_ms: cumulative_ms`, `label: Some(...)`), and cumulative-offset `nit_timeline`). **Only after** SQLite insert succeeds, if `delete_originals` is `true`, recycle each source file (via existing Recycle Bin helper), remove its row from `ClipCatalog`, and clean up its editor cache/thumbnail. |
| **Export Crate** | `crates/lumaclip-export/src/stitch.rs` *(new)* | Pre-flight stream match check (`Mp4Index::read` / `ffprobe` for codec, width, height, fps, HDR, audio stream count & codec). Executes **Tier 1** (`ffmpeg -f concat -safe 0 -i <list> -map 0 -c copy -movflags +faststart`), **Tier 2** (`-c:v copy` + `anullsrc` AAC silence pad for missing lanes), or **Tier 3** (when `allow_convert: true`: unified single-pass `filter_complex` concat GPU encode via `av1_nvenc` / `hevc_nvenc` CQ 24, `lanczos` + `setsar=1` + letterbox `pad`, `LOOK_NATURAL` `libplacebo`/`zscale`, `preserve_audio_tracks`). Post-flight `Mp4Index::read` returns verified `duration_ms` and `file_size_bytes`. |

### Important Edge Cases Noted in Code Audit

1. **Why NOT selective re-encode + `-f concat -c copy`?** Re-encoding only the outlier clip and stream-copying the live recordings fails because `lumaclip-encode` (direct `nvEncodeAPI`) and FFmpeg's `av1_nvenc`/`hevc_nvenc` emit slightly different `av1C`/`hvcC` sequence headers and timescales. Splicing them with `-c copy` breaks WebView2 `<video>` playback (LumaClip's own Editor) and Discord. A unified single-pass `filter_complex` GPU concat runs at ~7×–13× realtime on RTX 40+ (~25–45 s for a 6-minute stitch) and guarantees clean, spec-compliant playback everywhere.
2. **MP4 Edit Lists (`elst`) on previously trimmed clips:** Clips created by LumaClip's smart-cut lossless trim (`_trim_`) can retain an edit-list offset (`hidden_lead_ms`) from the preceding keyframe. When FFmpeg's `concat` demuxer stream-copies an input with non-zero `elst` offsets, verify with `Mp4Index::read` during pre-flight / post-flight tests that timestamps remain monotonic and duration matches sum-of-sources (or fall back to Tier 3 warning if a clip carries a non-zero lead offset).
3. **FFmpeg concat path escaping on Windows:** Escape single quotes as `'\''` inside the concat manifest file and pass forward slashes or standard Windows paths consistently (UTF-8 temp file).
4. **Silent audio lane padding helper:** `crates/lumaclip-buffer/src/mp4_muxer.rs` (line 21) already defines `AAC_SILENT_FRAME: [u8; 7] = [0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0E]`, useful if Tier 2 pads streams directly or via FFmpeg `anullsrc`.
5. **Marker forward/downgrade compatibility:** `parse_json_vec_or_legacy_empty` in `crates/lumaclip-core/src/db.rs` deserializes `Vec<HighlightMarker>` strictly today. During implementation, verify downgrade/forward-compat tolerance if an older build encounters the unknown `"stitch_join"` `MarkerKind` variant.

---

## 4. Locked-In Design Decisions

- **3-tier model:** Tier 1 instant lossless stream copy (`-f concat -c copy`); Tier 2 lossless video + silence-padded missing audio lanes; Tier 3 opt-in single-pass GPU LCD convert (`allow_convert`, default `false`).
- **Majority-anchor compatibility check:** Flags only the true outlier(s) rather than blindly anchoring on clip #1.
- **Delete original clips after:** Opt-in (`delete_originals`, always defaults `false`, never sticky) and strictly post-commit after `Mp4Index::read`, atomic rename, and SQLite insert succeed.
- **Multi-select bar declutter:** When 2+ clips are selected, `Stitch together` is the primary bar action and multi-clip `Copy for Discord` moves into `More ▾`.
- **Automatic join-point markers:** Every clip seam gets a subtle `MarkerKind::StitchJoin` (`"stitch_join"`) marker so `,` / `.` in the Editor jump straight to each join without overriding `ClipRecord::moment()` / `momentOf()`.
- **Library placement:** `recorded_at = Some(newest.happened_at())` so the stitched clip stays grouped right beside its source session in the Library.

---

## 5. Interactive Mockup

👉 Open [stitch-mockup.html](./stitch-mockup.html) to try:
- Clicking cards in the authentic LumaClip Library (`vodka` clips modeled on your screenshot)
- Seeing **Stitch together** appear in the bottom selection bar only when ≥ 2 clips are selected
- Reordering clips oldest-first via **drag-and-drop** or **`↑` / `↓`** buttons
- Live **overlap advisory** (`19:09` + `19:10`) and **editor-trim note** (`20:20` trimmed clip)
- **Format mismatch guardrail** (selecting `Americas · 1080p SDR, 2 tracks` disables Stitch with inline Remove)
- Completing the stitch to see the new lossless clip appear in **Tonight** with all originals untouched
