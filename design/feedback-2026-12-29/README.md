# LumaClip Feedback Round 1 — Use Cases, Technical Spec & Mockups

**Date:** 2026-12-29  
**Source:** Discord user-testing conversation between **MrSquiggle** (tester) and **Waxxy** (author) — 5 screenshots  
**Interactive Mockups:** [mockups.html](./mockups.html) (open directly in any browser; works offline)

> **Folder note:** Placed in `design/feedback-2026-12-29/` so internal product specs and prototypes stay separate from `docs/` (the public GitHub Pages site).

---

## 1. Overview & Feedback Traceability

### Protect List (Explicitly Praised — Must Not Regress)

| What MrSquiggle Praised | Codebase Location | Protection Rule |
| :--- | :--- | :--- |
| Plain-language interactive setup sentences (*"like it's a user story in a sprint … being able to click it to change the settings — inspired"*) | `apps/lumaclip-studio/src/start/FirstStart.tsx`, `sentences.ts`, `Choices.tsx` | Reuse the exact sentence/choice grammar in Settings **Simple** mode without removing or watering down First Start. |
| Discord-like categorized Settings layout | `apps/lumaclip-studio/src/settings/Settings.tsx`, `Nav.tsx`, `Row.tsx` | Keep the existing sidebar + single-column rows intact as **Advanced** mode (default on upgrade). |
| Automatic Discord resolution/FPS fitting + ladder coaching (*"Take 7.7 s off and it goes out in 1440p — chef's kiss"*) | `apps/lumaclip-studio/src/editor/send/Discord.tsx`, `ladder.ts`, `crates/lumaclip-export/src/discord_fit.rs` | Do not add manual knobs to the Discord panel in this round; keep zero-click auto-fit untouched. |
| Separate voice chat track + 1-click mute | `apps/lumaclip-studio/src/editor/Sound.tsx` | Leave unchanged. |
| Cut-outs with tiny fade + overall speed and low-knob simplicity | `apps/lumaclip-studio/src/editor/Cuts.tsx`, `Tools.tsx` | Preserve simplicity — resist turning LumaClip into OBS. |

### Scope Matrix

| ID | Feedback Item | Status | Summary |
| :--- | :--- | :--- | :--- |
| **R1** | `"89 clips or more"` copy feels backwards | **In Scope (Build)** | Replace with neutral `"~89 clips"` wording and clarify the footnote. |
| **R2** | Editor start trim handle stops working after mouse scroll (moves playhead instead); clicking **All** resets it | **In Scope (Build)** | Dock off-screen handle pill (click to reveal / drag inward to trim), add conditional `Reset zoom` button, allow horizontal wheel pan, and make **All** always reset zoom. |
| **R3** | Re-access plain-language clickable settings after onboarding | **In Scope (Build)** | Add `Simple | Advanced` segmented toggle inside Settings header; **Option A (Story Rows + Inline Chips)** locked in ([variations](./simple-settings-variations.html#a)). |
| **R4** | Stitch multiple clips together into a new clip (new feature) | **In Scope (Build)** | 3-tier concat/silence-pad/opt-in LCD convert, majority-anchor check, opt-in delete originals (off by default), automatic join-point markers, and `recorded_at = newest.happened_at()`. See [stitch-clips.md](./stitch-clips.md) & [stitch-mockup.html](./stitch-mockup.html). |
| **R5** | Promote RAM replay buffer (`ram_only`) out of *Rarely needed* with guardrails | **In Scope (Build)** | Move *Where the replay waits* into **Recording**, limit RAM mode to `30 s` / `1 min` / `2 min`, expose installed RAM, and enforce 3-layer UI + daemon safeguards. |
| **D1** | Discord per-clip override to force `720p, 30 fps` (formerly `#3`) | **Deferred (Backlog)** | See Section 6. |
| **D2** | AMD GPU hardware encoding support (formerly `R6`) | **Deferred (Future Spike)** | See Section 6. |

---

## 2. R1 — Neutral Storage Cap Copy (`~89 clips`)

### Plain-English End Result

When choosing how much drive space unstarred clips may use, each storage option displays an intuitive approximate clip count (`~89 clips`, `~178 clips`, `~357 clips`, `~715 clips`, `~1,789 clips`) instead of `"89 clips or more"`. Users immediately understand what the cap holds without stumbling over worst-case bitrate wording.

### Use Case

#### UC-1: Choose Unstarred Storage Cap

- **Actor:** User configuring storage in First Start or Settings (**Simple** mode).
- **Precondition:** Settings form is loaded; current recording profile (duration, resolution, FPS, quality, codec) is known.
- **Trigger:** User clicks the underlined storage limit phrase (`Above 50 GB, move the oldest ones without a star to the Recycle Bin`).
- **Main Flow:**
  1. The inline choice list opens directly below the sentence.
  2. Each GB tier (`25 GB`, `50 GB`, `100 GB`, `200 GB`, `500 GB`, plus any custom saved value) shows its approximate clip count prefixed with `~` and formatted with locale thousands separators (e.g., `~89 clips`, `~1,789 clips`).
  3. `No limit` continues to show `until the drive is full`.
  4. Below the list, the footnote reads:  
     *"Estimated for 2-minute clips (calm scenes fit more). A clip with a star is never touched and does not count."*
  5. Selecting a tier updates the draft/config and closes or updates the sentence immediately.
- **Alternate Flow A (Tighter cap would remove existing unstarred clips):**
  - When `outlook && outlook.over_count > 0`, the existing `limitText(outlook)` warning remains in the footnote instead of the generic estimate note.
  - Selecting a tighter cap still triggers the existing `agreesToLimit` confirmation dialog.
- **Alternate Flow B (User changes replay duration, resolution, FPS, or quality):**
  - Opening the limit list reflects the recalculated `~N clips` count immediately using the current `draft` values.
- **Acceptance Criteria:**
  - Zero occurrences of `"clips or more"` remain in `Choices.tsx` or elsewhere in `apps/lumaclip-studio/src/`.
  - At the default 1440p60 Balanced AV1 profile (`20 Mbps` cap) with 2-minute clips, the displayed figures are `~89 clips`, `~178 clips`, `~357 clips`, `~715 clips`, and `~1,789 clips`.
  - Numbers ≥ 1,000 include comma grouping (`~1,789 clips`).

### Technical Grounding & Codebase Impact

- **Why the original text existed:** `Choices.tsx` computes `bytes(secs)` using the **worst-case VBR bitrate ceiling** (`recordingBitrateLimitMbps`), so `Math.floor((gb * 1024 ** 3) / bytes(secs))` is mathematically a lower bound (at least 89 clips fit because calm scenes use less bitrate). Phrasing that lower bound as `"89 clips or more"` reads backwards next to a maximum storage cap.
- **Files to update:**
  - `apps/lumaclip-studio/src/start/Choices.tsx` (lines 191–212, `case "limit"`):
    - Change `worth` from `` `${Math.floor((gb * 1024 ** 3) / bytes(secs)).toLocaleString("en")} clips or more` `` to `` `~${Math.floor((gb * 1024 ** 3) / bytes(secs)).toLocaleString("en")} clips` ``.
    - Change fallback footnote from `` `Counted with clips of ${lengthName(secs)}. A clip with a star is never touched and does not count.` `` to `` `Estimated for ${lengthName(secs).replace(/(\d+) (minute|second)s?/, "$1-$2")} clips (calm scenes fit more). A clip with a star is never touched and does not count.` `` *(or `"Estimated with clips of 2 minutes (calm scenes fit more)..."` for clean phrasing on compound lengths like `"1 minute 30 seconds"`)*.
  - `apps/lumaclip-studio/tests/firstStart.test.mjs`: Confirmed no existing assertion checks `"clips or more"`; optionally add a quick assertion covering the `~` format if helper extraction is done.

### Interactive Mockup

👉 Open [mockups.html#r1](./mockups.html#r1) — toggle **Before / After**, switch clip lengths, and click any GB tier to see live recalculation.

---

## 3. R2 — Editor Start/End Trim Handles & Zoom Usability Fix

### Plain-English End Result

Zooming into the editor timeline with the mouse wheel never leaves the user stranded without trim handles or causes drags near the left edge to move the playhead by mistake. Whenever the clip's start or end lies outside the zoomed view, a docked edge pill clearly indicates it is off-screen, lets the user click to pan right back to it or drag inward to pull the trim boundary directly into view, provides a conditional `Reset zoom` button whenever zoomed, and ensures clicking **All** always restores the full-clip view.

### Verified Root Cause

1. **`apps/lumaclip-studio/src/editor/Strip.tsx` (lines 60–68):** Scrolling the mouse wheel over `.ed-strip` calls `zoomView(view.get(), by, timeOf(e.clientX), clip.duration_ms)`. A single scroll-up notch zooms around the cursor and pushes `view.from` slightly past `edit.start_ms` (or `view.to` before `edit.end_ms`).
2. **`apps/lumaclip-studio/src/editor/KeptFrame.tsx` (line 89):** `if (place < -0.001 || place > 1.001) return null;` completely unmounts the Start (or End) `Handle` DOM element when it leaves the viewport.
3. **`apps/lumaclip-studio/src/editor/KeptFrame.tsx` (lines 45, 130):** `.ed-kept` and `.ed-times .start` clamp `place` using `inside(left)` to `0%`, so visually it *looks* like the clip still starts right at the left edge even though the handle is gone. Pointer drags there fall straight through to `.ed-strip`'s `onPointerDown`, which calls `player.seek(from)` and moves the playhead instead.
4. **`apps/lumaclip-studio/src/editor/open.ts` (lines 55–61):** `follow()` only resets `view` when `start_ms` or `end_ms` actually changes. If the clip is already kept from `0` to `duration_ms`, clicking **All** does not reset zoom at all.

### Use Cases

#### UC-2: Recover or Adjust an Off-Screen Start/End Handle While Zoomed

- **Actor:** User trimming a clip in the Editor.
- **Precondition:** User has zoomed `.ed-strip` so that `edit.start_ms < view.from` (left off-screen) and/or `edit.end_ms > view.to` (right off-screen).
- **Main Flow:**
  1. The clamped edge of `.ed-kept` drops its solid end bracket and renders an open/faded edge (`off-left` / `off-right`), signaling that kept footage continues beyond the viewport.
  2. `.ed-times .start` (or `.end`) displays a directional cue: `‹ 0:00.0` (or `2:00.0 ›`).
  3. In place of the unmounted handle, a compact **docked edge pill** (`.ed-handle.offscreen.start` / `.end`) renders pinned to the edge with `onPointerDown` stopping propagation so drags never accidentally seek the playhead.
  4. **Click (pointer moves < 3 px):** Smoothly pans/reframes `view` so the real handle is visible again with standard padding (`viewOf` or `moveView` keeping current zoom span), and focuses the real handle for keyboard nudging.
  5. **Drag inward (pointer moves ≥ 3 px):** Pulls `edit.start_ms` (or `edit.end_ms`) straight into the visible strip at the pointer's time (`timeOf(e.clientX)`), calling `session.drag(next)` while moving and `session.drop()` on pointer up so the action is undoable via `Ctrl+Z`. Pressing `Escape` cancels and restores `before`.
- **Alternate Flow A (Horizontal panning):**
  - `Shift + Wheel` or horizontal trackpad/tilt wheel (`Math.abs(e.deltaX) > Math.abs(e.deltaY)`) pans `view` horizontally via `moveView` without changing zoom level.
- **Acceptance Criteria:**
  - Dragging at the left/right edge of `.ed-kept` while zoomed **never** falls through to seek the playhead.
  - Clicking an off-screen edge pill brings that handle into view without altering `start_ms` or `end_ms`.
  - Dragging an off-screen edge pill inward moves the corresponding trim boundary accurately and pushes one history step on release.
  - Both Start and End handles behave identically.

#### UC-3: Reset Zoom Explicitly or via `Keep last → All`

- **Actor:** User inspecting or trimming a zoomed clip.
- **Precondition:** Timeline is zoomed (`view.from > 0 || view.to < clip.duration_ms`).
- **Main Flow:**
  1. A compact `Reset zoom` button appears at the right side of the `Overview` row (hidden when showing the full clip so it adds zero clutter in the default view).
  2. Clicking `Reset zoom` — or double-clicking anywhere on `.ed-bar` — immediately sets `view` to `{ from: 0, to: clip.duration_ms }`.
- **Alternate Flow A (`Keep last → All`):**
  - Clicking **All** (or pressing `4`) in `KeepLast` (`Tools.tsx`) always calls `view.set(viewOf(session.now, clip.duration_ms))`, even when `start_ms === 0 && end_ms === clip.duration_ms` already.
- **Acceptance Criteria:**
  - `Reset zoom` is invisible when `view.from === 0 && view.to === clip.duration_ms`.
  - Double-clicking `.ed-bar` resets zoom to the full clip.
  - Clicking **All** resets zoom reliably whether or not `start_ms`/`end_ms` changed.

### Technical Grounding & Codebase Impact

- `apps/lumaclip-studio/src/editor/KeptFrame.tsx`:
  - Replace `if (place < -0.001 || place > 1.001) return null;` with `<OffscreenHandle />` docked at `0%` / `100%`.
  - Pass `offLeft = left < -0.001` and `offRight = right > 1.001` to `.ed-kept` (`className="ed-kept off-left"`, etc.) and to `Times` (adding `‹ ` / ` ›` indicators).
  - Ensure `OffscreenHandle` uses `usePull` (which already calls `e.stopPropagation()` and handles `Escape` cancellation + 3 px click threshold via `end(moved)`!). On `!moved`, pan `view` to reveal the handle (`moveView` if zoom span allows margin, or `viewOf`). On `move`, convert pointer position to ms via `timeAt(view.get(), ...)` and call `moved(before, targetMs)`.
- `apps/lumaclip-studio/src/editor/strip.css`:
  - Add `.ed-handle.offscreen`, `.ed-kept.off-left` / `.ed-kept.off-right` (gradient/open border fade), and arrow styling.
- `apps/lumaclip-studio/src/editor/Strip.tsx`:
  - Update the `wheel` listener (lines 60–68): if `e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)`, pan horizontally using `moveView` instead of zooming.
- `apps/lumaclip-studio/src/editor/Overview.tsx` & `overview.css`:
  - Add conditional `Reset zoom` button when `seen.from > 0 || seen.to < whole`.
  - Add `onDoubleClick` handler on `.ed-bar` to reset `view` to `{ from: 0, to: whole }`.
- `apps/lumaclip-studio/src/editor/Tools.tsx`:
  - In `KeepLast`'s `keep(secs)`, explicitly call `view.set(viewOf(session.now, clip.duration_ms))` when `secs === null` (ensuring **All** always resets zoom even if `edit` did not change).
- `apps/lumaclip-studio/tests/editor.test.mjs`:
  - Add regression assertions for any pure helper added (e.g., `revealView(view, targetMs, durationMs)` keeping zoom span while revealing an off-screen boundary).

### Interactive Mockup

👉 Open [mockups.html#r2](./mockups.html#r2) — toggle **Before (Current Bug) / After (Proposed Fix)**, scroll the mouse wheel on the timeline strip, try dragging the left edge, click the docked `‹` pill, drag it inward, and test `Reset zoom` and `All`.

---

## 4. R3 — Settings `Simple` / `Advanced` Mode

### Plain-English End Result

Users can switch Settings at any time between **Simple** (the interactive plain-language sentences from first start, editable right inside the Settings dialog) and **Advanced** (the full Discord-like categorized Settings list) using a single `Simple | Advanced` toggle in the Settings header. Both views edit the exact same draft with shared validation, unsaved-change tracking, Cancel confirmation, and Save behavior.

### Use Cases

#### UC-4: Switch Settings Between `Simple` and `Advanced`

- **Actor:** User opening Settings from Library, Editor, or Tray.
- **Precondition:** Settings dialog is open and `form` is loaded.
- **Trigger:** User clicks `Simple` or `Advanced` in the Settings header segmented control.
- **Main Flow:**
  1. Settings header shows: **`Settings`** | **`Simple | Advanced`** segmented control (`.seg`) | **Search input** (shown in `Advanced`) | **Close (`×`)**.
  2. Default mode for existing installs (no stored preference) is `Advanced`, preserving muscle memory. Once toggled, the chosen mode persists in `localStorage` under `"lumaclip.settings.mode"`.
  3. Switching to **Simple** replaces the sidebar + categorized rows with a clean centered single column rendering the interactive plain-language sentences (including the new clickable `on the disk` / `in memory` phrase from **R5**). Clicking any underlined phrase opens its `.fs-choices` drawer right below that sentence.
  4. Editing in **Simple** mutates the same `form.draft` as **Advanced** (does **not** auto-save immediately — uses the shared Settings footer showing e.g. `1 change: Keep ready | Cancel | Save`, consistent with Settings' transaction model and `agreesToLimit` check on Save).
  5. Switching back to **Advanced** retains all unsaved changes, highlights the updated values, and keeps the footer change count intact.
- **Alternate Flow A (Deep link from outside Settings):**
  - Calling `openSettings(part, row)` with a specific `row` (e.g., `DiscordLimit` → `"Another size"` or `Post` → `"Add a channel"`) automatically switches the dialog to `Advanced` so the requested row can be scrolled into view, focused, and highlighted.
- **Alternate Flow B (`Ctrl+F` while in `Simple`):**
  - Pressing `Ctrl+F` switches Settings to `Advanced` and focuses/selects the search input.
- **Alternate Flow C (Re-running the onboarding test):**
  - At the bottom of **Simple** mode, a subtle link reads: *"Want to check your mic and save a test clip? **Run the setup test**."* Clicking it runs `leave(() => showStart(true))`, respecting the unsaved-changes confirmation dialog.
- **Alternate Flow D (Validation error on Save):**
  - If `Save` fails on a row validation error (e.g., invalid folder path in `clips-folder`), Settings automatically switches to `Advanced` and focuses the failing row so the inline error message is visible.
- **Acceptance Criteria:**
  - Zero divergence between First Start sentences and Simple Settings sentences (both render a shared `<SentenceList />` component).
  - Unsaved changes survive toggling `Simple ↔ Advanced` arbitrarily without data loss or duplicate change entries.
  - Deep links (`row !== null`) and `Ctrl+F` always land cleanly in `Advanced`.
  - First Start itself continues to auto-save immediately via `useSavedAtOnce` (unchanged).

#### Locked-In Visual Direction — Option A: Story Rows + Inline Chips

Reference prototype: [simple-settings-variations.html#a](./simple-settings-variations.html#a) (synced into [mockups.html#r3](./mockups.html#r3)).

- **Fixed Settings header:** Left side holds **`Settings`** and the **`Simple | Advanced`** segmented control (`.seg`). Right cluster is pinned with `margin-left: auto`: shows a quiet **`Find a setting (Ctrl F)`** trigger button in **Simple** (clicking switches to **Advanced** and focuses Search) and the full search input in **Advanced**, with close (`×`) always pinned far right.
- **5 compact two-column story rows (zero scroll at rest):** Left `124px` rail holds a monochrome `15px` SVG icon and category label (`Replay`, `Sound`, `Storage`, `Privacy`, `App`). Right column renders `15.5px / 1.75` prose.
- **Tactile inline token chips (`.chip`):** `var(--lifted)` fill, `1px solid var(--line)` border, `6px` radius, `var(--live)` border when expanded, and a `5px` `--live` cyan dot (`.mod-dot`) inside any chip modified from `saved`.
- **Live telemetry meta line under `Replay`:** Displays `Up to 319 MB of 64 GB memory · typically ~191 MB` when in memory mode, or `Fixed file on disk · minimal RAM` on disk.
- **Inline drawer & quiet footer:** Clicking any chip opens its `.fs-choices` drawer directly beneath that sentence row. A quiet footer row at the bottom holds `Run setup test`.
- **First Start preserved:** `FirstStart.tsx` keeps its full-screen hero onboarding presentation while sharing `sentences.ts` and `Choices.tsx` with Simple Settings.

### Technical Grounding & Codebase Impact

- **Extract shared `<SentenceList />` component** (e.g., `apps/lumaclip-studio/src/start/SentenceList.tsx`):
  - Renders `sentences(draft, around)` with clickable `<Part>` chips and inline `<Choices>` drawers using the locked-in Option A story-row layout inside Settings (and the full-screen presentation in `FirstStart.tsx`).
  - Used by **both** `FirstStart.tsx` (with `useSavedAtOnce`) and `SimpleSettings` inside `Settings.tsx` (with Settings' draft + `Save` footer).
- `apps/lumaclip-studio/src/settings/Settings.tsx` & `settings.css`:
  - Add `mode: "simple" | "advanced"` initialized from `localStorage.getItem("lumaclip.settings.mode")` (default `"advanced"`).
  - Add `.seg` toggle inside `.set-head` and pin `.set-head-right` (`margin-left: auto`) holding the quiet `Find a setting (Ctrl F)` trigger (in `Simple`) or search input (in `Advanced`) beside `×`.
  - When `mode === "simple"`, hide `<Nav />` and expand `.set-column` across both grid columns (`grid-column: 1 / -1`) with centered two-column Option A rows (`124px` rail + `15.5px` prose).
  - Override `mode` to `"advanced"` in: `useEffect` when `asked !== null`, `tell()` when `wrong.row !== null`, clicking `Find a setting`, and `useKeys` on `Ctrl+F`.
  - Reuse `useOutlook(draft.buffer.max_unstarred_storage_gb, draft.buffer.clips_dir)`, `useScreens()`, and `useMicrophones()` (already available inside `Settings`) to feed `SentenceList`.
- `apps/lumaclip-studio/src/start/sentences.ts` & `Choices.tsx`:
  - Add `"place"` (`on the disk` / `in memory`) inline part to Sentence 1 (see **R5** below).
  - Note for `Choices.tsx` `case "folder"`: in `FirstStart` it calls `pickClipsFolder()` immediately; in `SimpleSettings` it writes to `draft.buffer.clips_dir` just like `FirstStart`, and Settings' `Save` commits it.
- `apps/lumaclip-studio/src/settings/RarePart.tsx`:
  - Keep the `first-start` row intact (searchable via `"setup"`, `"wizard"`, `"onboarding"`). No duplicate logic since both call `leave(() => showStart(true))`.

### Interactive Mockup

👉 Open [mockups.html#r3](./mockups.html#r3) — Option A is synced directly into the **R3** Settings dialog (toggle **Simple | Advanced**, click any chip, watch the cyan modified dot and live `Replay` telemetry update, try `Find a setting` / `Ctrl+F`). See [simple-settings-variations.html](./simple-settings-variations.html) to compare all 4 variations that were evaluated.

---

## 5. R5 — RAM Replay Buffer Promoted to `Recording` + 3-Layer Safeguards

### Plain-English End Result

Users who want zero continuous SSD writes and faster instant-replay saves can switch **Where the replay waits** between **On the disk** and **In memory** directly inside **Recording** settings (and in **Simple** mode). In memory mode, choices are intentionally capped to `30 seconds`, `1 minute`, and `2 minutes`, the UI clearly shows worst-case and typical memory usage against the PC's installed RAM, and automatic UI + daemon safeguards prevent starving a game or causing out-of-memory crashes.

### Empirical Memory Footprint Matrix

Calculated from LumaClip's real CQ-VBR tables (`crates/lumaclip-core/src/config.rs` lines 305–360 and `apps/lumaclip-studio/src/utils/recording.ts` lines 38–43), including **4 seconds** GOP headroom and **3 × 192 kbps** audio tracks. `ring.rs` stores `Arc<GopChunk>` dynamically (does not pre-allocate blank memory upfront), and `crates/lumaclip-buffer/tests/memory_is_given_back.rs` already verifies Windows reclaims memory when the ring clears. Typical gameplay averages ~60% of the CQ-VBR ceiling.

| Profile (AV1 — add +30% for HEVC) | Max Mbps | **30 sec** *(Max / Typical)* | **1 min** *(Max / Typical)* | **2 min** *(Max / Typical)* | **5 min** *(Excluded in RAM)* |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **1080p 60 Balanced** | 12 | 54 MB / ~32 MB | 101 MB / ~60 MB | 196 MB / ~118 MB | 480 MB / ~288 MB |
| **1440p 60 Balanced** *(default)* | 20 | 88 MB / ~53 MB | 165 MB / ~99 MB | **319 MB / ~191 MB** | 783 MB / ~470 MB |
| **4K 60 Balanced** | 32 | 139 MB / ~83 MB | 261 MB / ~157 MB | **506 MB / ~304 MB** | 1.24 GB / ~745 MB |
| **1440p 60 High** | 35 | 152 MB / ~91 MB | 285 MB / ~171 MB | **553 MB / ~332 MB** | 1.36 GB / ~815 MB |
| **4K 60 High** | 55 | 237 MB / ~142 MB | 446 MB / ~268 MB | **864 MB / ~518 MB** | 2.12 GB / ~1.27 GB |
| **4K 120 High** | 82 | 352 MB / ~211 MB | 663 MB / ~398 MB | **1.28 GB / ~770 MB** | 3.15 GB / ~1.89 GB |
| **4K 120 Maximum** | 140 | 598 MB / ~359 MB | 1.13 GB / ~677 MB | **2.18 GB / ~1.31 GB** | 5.36 GB / ~3.22 GB |
| **4K 120 Max + HEVC** | 182 | 777 MB / ~466 MB | 1.47 GB / ~880 MB | **2.84 GB / ~1.70 GB** | 6.97 GB / ~4.18 GB |
| **Custom 200 Mbps + HEVC** | 260 | 1.11 GB / ~665 MB | 2.09 GB / ~1.25 GB | **4.05 GB / ~2.43 GB** | 9.95 GB / ~5.97 GB |

**Why `30 seconds`, `1 minute`, and `2 minutes`?** For typical 1080p–4K Balanced/High setups, 2 minutes in RAM uses only **~190–520 MB typical** (under 0.9 GB worst case). Excluding 5+ minutes eliminates the multi-gigabyte tail (5–10+ GB at 5 min, 20–40 GB at 20 min) while covering the core *"slams hotkey to save funny moment"* instant-replay use case.

### 3-Layer Safeguard Architecture

1. **Layer 1 — Curated RAM Presets & Auto-Stepdown (UI)**
   - Define `RAM_LENGTHS_SECS = [30, 60, 120]` and `MAX_RAM_REPLAY_SECS = 120`.
   - When `storage_mode === "ram_only"`, **Keep ready** shows only `30 seconds`, `1 minute`, and `2 minutes` — hiding `5 min / 10 min / 20 min` and omitting `"Another length"` custom typing.
   - Switching `disk_circular → ram_only` while `replay_duration_secs > 120` auto-clamps the draft to `120` (or the largest safe preset under 25% of installed RAM) and displays an inline note: *"In memory keeps up to 2 minutes (changed from 5 minutes)."*
   - Remembering the previous disk duration in component state allows restoring it if the user toggles back to **On the disk** before saving.

2. **Layer 2 — System RAM Awareness (UI Soft Warning + Hard Option Guard)**
   - Expose `total_ram_bytes: u64` on `HardwareCapabilities` via Win32 `GlobalMemoryStatusEx`.
   - Row note displays worst-case and typical footprint against installed RAM (live-updating with Resolution, FPS, Quality, and Codec):  
     *"Takes up to 319 MB of your 64 GB memory (typically ~191 MB). Nothing is written to disk until you save."*
   - **Soft warning (amber):** Shown if `total_ram_bytes < 16 GiB` **or** `estimated_max_ram > total_ram_bytes * 0.15` — recommends **On the disk** to leave more memory for games.
   - **Hard option guard:** Any duration preset where `estimated_max_ram > total_ram_bytes * 0.25` is disabled with note `"Too large for this PC's memory"`. If raising Quality/FPS/Codec pushes the currently selected RAM preset over 25%, automatically step down to the largest safe preset (if even `30 s` exceeds 25%, show a prominent warning recommending **On the disk**).

3. **Layer 3 — Daemon Runtime Safety Ceiling (`footage.rs` + `ring.rs`)**
   - In `crates/lumaclip-daemon/src/pipeline/footage.rs` (`RingPlan::of`): When `storage_mode == RingStorageMode::RamOnly`, enforce `secs = secs.min(120)` **and** apply `in_memory(free_memory_bytes())` (capping replay length to `free / 4`, min `30 s`). *(Today `in_memory()` is only invoked on disk-failure fallback, never when the user explicitly chooses `ram_only`.)*
   - In `crates/lumaclip-buffer/src/ring.rs`: Add an optional `max_ram_bytes: Option<u64>` ceiling on `RingShared` so `RamOnly` tracks live `footage_bytes` and drops oldest GOPs if memory ever exceeds the cap — guaranteeing OOM safety even under hand-edited `config.toml` or extreme Custom bitrate bursts. Surface any active constraint via the existing `limited_to_secs` / `room_for_secs()` path.

### Use Cases

#### UC-5: Switch Replay Buffer from Disk to Memory with Auto-Stepdown

- **Actor:** User in Settings → **Recording** (or **Simple** mode).
- **Precondition:** `storage_mode === "disk_circular"`, `replay_duration_secs === 300` (5 minutes), 64 GB installed RAM.
- **Main Flow:**
  1. User selects **In memory** in **Where the replay waits**.
  2. `draft.buffer.replay_duration_secs` automatically steps down from `300` to `120` (2 minutes).
  3. An inline note explains: *"In memory keeps up to 2 minutes (changed from 5 minutes)."*
  4. **Keep ready** narrows to `30 seconds`, `1 minute`, `2 minutes` (no custom input).
  5. Row note updates live to show worst-case and typical RAM against `64 GB`.
  6. Footer displays the unsaved change(s) and `Save` commits the new mode (taking effect from the next game via existing `waitsForNextGame` behavior).
- **Alternate Flow A (User changes their mind before saving):**
  - Switching back to **On the disk** before pressing `Save` restores `replay_duration_secs = 300` and clears the stepdown note.

#### UC-6: Adjust Quality/FPS While in RAM Mode on a Constrained-RAM PC

- **Actor:** User on an 8 GB or 16 GB PC with `storage_mode === "ram_only"`.
- **Precondition:** `16 GB` PC, `2 minutes` selected, `1440p 60 Balanced` (319 MB max — fine).
- **Main Flow (16 GB + 4K 120 Max + HEVC = 2.84 GB max at 2 min, ~17.8% of 16 GB):**
  1. Because `2.84 GB > 15% of 16 GB (2.4 GB)`, an **amber soft warning** appears recommending **On the disk** or a shorter duration.
  2. If the user picks **Custom 200 Mbps + HEVC** (4.05 GB max at 2 min = 25.3% of 16 GB), the `2 minutes` option becomes disabled (`"Too large for this PC's memory"`) and the active selection automatically steps down to `1 minute` (2.09 GB max, 13.1%).
- **Main Flow (8 GB PC):**
  1. Because `total_ram_bytes < 16 GiB`, **In memory** always displays an amber advisory note recommending **On the disk** for gaming headroom.
  2. Any preset > 25% of 8 GB (2 GB) is disabled.

#### UC-7: Daemon Runtime RAM Protection

- **Actor:** LumaClip recording daemon starting a game session.
- **Precondition:** User hand-edited `config.toml` to set `storage_mode = "ram_only"` and `replay_duration_secs = 600` (10 minutes), or physical free RAM drops sharply before game launch.
- **Main Flow:**
  1. `RingPlan::of` clamps `secs` to `120` max for `RamOnly`.
  2. `RingPlan::in_memory(free_memory_bytes())` further caps `secs` to fit within 25% of currently available physical RAM (never below `30 s`).
  3. During recording, if live GOP bytes exceed `max_ram_bytes`, `RingWriter` drops oldest GOPs to stay under budget and reports the reduced window via `limited_to_secs`.
- **Acceptance Criteria:**
  - `RingPlan::of` never allocates more than 120 s or 25% of free RAM in `ram_only` mode.
  - Live `footage_bytes` enforcement prevents runaway RAM growth on Custom bitrate spikes.
  - Unit tests cover 600 s hand-edited config clamping, low-free-RAM capping, and live byte eviction.

### Technical Grounding & Codebase Impact

- `apps/lumaclip-studio/src/utils/recording.ts`:
  - Add `export const RAM_LENGTHS_SECS: readonly number[] = [30, 60, 120];`
  - Add `export const MAX_RAM_REPLAY_SECS = 120;`
  - Add `typicalMemoryBytes` (~60% of video max + audio) and RAM guard helpers (`RAM_WARN_SHARE = 0.15`, `RAM_MAX_SHARE = 0.25`, `MIN_RECOMMENDED_RAM_BYTES = 16 * 1024 ** 3`).
- `crates/lumaclip-capture/src/display.rs` (line 60) & `apps/lumaclip-studio/src/types.ts` (line 657):
  - Add `total_ram_bytes: u64` / `total_ram_bytes: number` to `HardwareCapabilities`, populated via Win32 `GlobalMemoryStatusEx`.
- `apps/lumaclip-studio/src/settings/RecordingPart.tsx`:
  - Move `ReplayPlaceRow` from `RarePart.tsx` into `RecordingPart.tsx` directly below `keep-ready`.
  - Filter `keep-ready` `OwnNumber` options to `RAM_LENGTHS_SECS` (and hide `another`) when `storage_mode === "ram_only"`, disabling presets exceeding 25% of `total_ram_bytes`.
  - Implement auto-stepdown + restore-on-toggle-back and inline amber/error advisories.
- `apps/lumaclip-studio/src/settings/RarePart.tsx` & `rows.ts`:
  - Remove `ReplayPlaceRow` from `RarePart.tsx`.
  - In `rows.ts`, change `replay-place` `part` from `"rare"` to `"recording"` (keeping all keywords: `buffer ram memory disk ssd wear ring folder drive`).
- `apps/lumaclip-studio/src/start/sentences.ts` & `Choices.tsx`:
  - Add `"place"` clickable part to Sentence 1 (`on the disk` / `in memory`) and mirror RAM duration preset guards in `case "length"`.
- `crates/lumaclip-daemon/src/pipeline/footage.rs` & `crates/lumaclip-buffer/src/ring.rs`:
  - Call `secs.min(120)` and `in_memory(free_memory_bytes())` in `RingPlan::of` when `mode == RingStorageMode::RamOnly`.
  - Track live `footage_bytes` in `RingShared` with optional `max_ram_bytes` ceiling, evicting oldest GOPs when exceeded.
  - Note: Check `apps/lumaclip-studio/src/settings/Settings.tsx` `typedProblem` — `"replay-place"` remains valid since the row ID stays `"replay-place"`.

### Interactive Mockup

👉 Open [mockups.html#r5](./mockups.html#r5) — switch between **64 GB / 16 GB / 8 GB PC profiles**, trigger the **5 min Disk → RAM** auto-stepdown, push Quality/Codec to see the 15% amber warning and 25% hard option disable, and watch the live memory bar and daemon runtime cap respond.

---

## 6. Deferred / Backlog Items

### D1 — Discord Per-Clip Resolution / FPS Override (Formerly `#3`)

- **Request:** *"Is there a way to force it to 720 anyway? If I wanted to on this clip screen to make it say, 720, 30fps?"*
- **Verdict:** **Defer to Backlog.**
- **Rationale:**
  1. **Exploratory question, not observed pain:** Immediately before and after asking, MrSquiggle praised Auto-Fit (*"I fucking LOVE that it just auto changes"*, *"it just does the thing … peak mate"*). No clip actually looked bad or oversized.
  2. **High cross-layer cost (6 layers):** Touches `discord_fit.rs` (plus resolution-scaled bitrate ceilings so forcing `720p 30` on a 15 s clip actually shrinks the file instead of wasting 19 MB), `ExportMode::DiscordAutoFit`, `plan_discord_lengths` binary search, `CopyForDiscord` / `PostToChannel` + `made_of` cache key, `KeepLast` badges, and `Ladder` / advice copy.
  3. **Duplicate mental model:** The **`A file`** destination (`apps/lumaclip-studio/src/editor/send/Files.tsx`) already provides explicit Size, FPS, Quality, and Format controls.
- **Trigger to Revisit:** Reopen only if testers report specific high-motion clips where Discord Auto-Fit looks soft near the `0.068` BPP floor, or repeatedly want smaller-than-cap Discord files without changing their global `20 MB` Discord limit setting.

### D2 — AMD GPU Hardware Encoding Support (Formerly `R6`)

- **Request:** *"Any way to make it work with AMD GPUs? so people like wind can use it?"*
- **Verdict:** **Defer to Future Research Spike** (requires AMD hardware to verify claims).
- **Grounded Codebase Audit:**
  - **Already vendor-agnostic:** Capture (`WGC` / `DXGI`), HLSL compute shaders (`color_convert.hlsl`), WASAPI + Media Foundation AAC audio, ring buffer, database, and Studio UI.
  - **NVIDIA lock-in is isolated to 3 places:**
    1. `crates/lumaclip-capture/src/gpu_pipeline.rs` (`find_nvidia_adapter` hard-selects an NVIDIA adapter).
    2. `crates/lumaclip-encode/src/nvenc.rs` (direct `nvEncodeAPI` C bindings — requires introducing an `Encoder` trait and a D3D11 zero-copy AMD **AMF** backend).
    3. `crates/lumaclip-export/src/lib.rs` (selects `*_nvenc` FFmpeg encoders — would need `*_amf` encoder selection alongside existing CPU tone-map fallback).
- **Trigger to Revisit:** When AMD test hardware is available to benchmark zero-copy AMF overhead and validate claims honestly.

---

## 7. Implementation Checklist (For Next Phase via `/plan`)

1. **R1** — Update `Choices.tsx` `case "limit"` copy + footnote.
2. **R2** — Add `OffscreenHandle` + edge fade in `KeptFrame.tsx` & `strip.css`; horizontal wheel pan in `Strip.tsx`; `Reset zoom` + double-click in `Overview.tsx`; force zoom reset on **All** in `Tools.tsx`; add unit tests in `editor.test.mjs`.
3. **R3** — Extract `<SentenceList />`, implement locked-in **Option A (Story Rows + Inline Chips)** inside `Settings.tsx` / `settings.css` with `Simple | Advanced` toggle, `Find a setting (Ctrl F)` header trigger, `localStorage` persistence, and auto-switch to `Advanced` on deep-link / `Ctrl+F` / validation error.
4. **R4** — Stitch Clips Together ([stitch-clips.md](./stitch-clips.md)): add `MarkerKind::StitchJoin` (`"stitch_join"`) in `db.rs` (verifying forward/downgrade tolerance), `stitch.rs` 3-tier engine, `StitchClips` job in `jobs.rs` / `jobs/saving.rs` (setting `recorded_at = Some(newest.happened_at())`, offset source + seam markers, and post-commit recycle), `StitchDialog.tsx`, `Bar.tsx` / `MoreMenu.tsx` updates, and `Overview.tsx` / `Strip.tsx` join-marker rendering.
5. **R5** — Add `total_ram_bytes` to `HardwareCapabilities`, add RAM helpers in `utils/recording.ts`, move `ReplayPlaceRow` to `RecordingPart.tsx` + update `rows.ts` & `RarePart.tsx`, add `"place"` sentence part, and enforce runtime `120 s` + `free / 4` + live `max_ram_bytes` ceiling in `footage.rs` and `ring.rs`.
6. **Verification** — Run `npm test` (frontend tests), `cargo test` (buffer/daemon/capture unit tests), and manual QA on Zoom/Trim, Simple↔Advanced draft persistence, Stitch Clips (all 3 tiers + join markers + delete originals), and RAM mode guardrails.
