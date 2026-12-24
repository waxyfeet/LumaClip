import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ClipEditor } from "./components/ClipEditor";
import { ClipLibrary } from "./components/ClipLibrary";
import { SettingsModal } from "./components/SettingsModal";
import { SetupWizardModal } from "./components/SetupWizardModal";
import { TopBar } from "./components/TopBar";
import type {
  AppConfig,
  ClipRecord,
  DaemonTelemetry,
  DeleteClipOutcome,
  OfflineState,
  HardwareCapabilities,
  PreparedEditorBundle,
  RecorderUiEvent,
  SettingsTab,
  StorageStats,
} from "./types";
import {
  deleteClipMessage,
  exeEntryFileName,
  libraryRefreshMessage,
  libraryRefreshPendingMessage,
  removeOfflineMessage,
  summarizeOfflineClips,
  unreachablePlaceOf,
} from "./types";
import {
  clipsListed,
  forgetOldSaves,
  kindOfSavedClip,
  newClipIds,
  replaySaveUnderWay,
  saveEnded,
  saveStarted,
  savedMessage,
  savesSeenInStatus,
  savesToShow,
  savingMessage,
  type PendingSave,
} from "./utils/pendingSaves";

export function App() {
  const [mediaBaseUrl, setMediaBaseUrl] = useState("");
  const [telemetry, setTelemetry] = useState<DaemonTelemetry | null>(null);
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [clips, setClips] = useState<ClipRecord[]>([]);
  const [storage, setStorage] = useState<StorageStats>({
    unstarred_bytes: 0,
    cap_gb: 50,
  });
  // Which clips cannot be reached right now (their drive is not connected, their folder
  // is gone). Read apart from the list: it means asking Windows about drives.
  const [offlineState, setOfflineState] = useState<OfflineState>({ clips: {} });
  const offlineSeqRef = useRef({ started: 0, applied: 0, running: 0 });
  // The drive state now on screen, readable at once (the state itself follows a render later).
  const offlineShownRef = useRef<OfflineState>({ clips: {} });
  // The list now on screen, for code that runs outside a render.
  const clipsRef = useRef<ClipRecord[]>([]);
  // The listed clips that cannot be reached, counted and their places named.
  const offline = useMemo(
    () => summarizeOfflineClips(clips, offlineState.clips),
    [clips, offlineState]
  );
  // Whether the storage figures have been read at least once (they are zeros until then).
  const [storageKnown, setStorageKnown] = useState(false);
  // Whether the clip list has been read at least once, and why the last read failed (null
  // when it worked). Until the first answer `clips` is empty without meaning "no clips".
  const [libraryLoaded, setLibraryLoaded] = useState(false);
  const [libraryError, setLibraryError] = useState<string | null>(null);
  const libraryErrorRef = useRef<string | null>(null);
  libraryErrorRef.current = libraryError;
  // True while a refresh the user asked for (Try Again, the refresh button, F5) is running.
  const [libraryRetrying, setLibraryRetrying] = useState(false);
  // When the Library was last re-read because the window came back to the front.
  const lastReturnRefreshRef = useRef(0);
  // Refreshes of the clip list overlap (a save, a focus change and a recorder event can
  // each start one), so their answers can arrive out of order. Numbered in starting order:
  // the last one started, the newest whose list is on screen, the newest that failed.
  // `storage` is the newest whose storage figures are on screen.
  const librarySeqRef = useRef({ started: 0, applied: 0, failed: 0, storage: 0 });

  const [filter, setFilter] = useState<string>("all");
  const [search, setSearch] = useState("");
  const [savingReplay, setSavingReplay] = useState(false);
  // The saves the recorder has under way, and the ones that were over a moment ago: the
  // "Saving..." card, the busy Save Replay button, the mark on a clip that has just come
  // in. Kept here and not in the Library, which is off screen while the editor is open.
  // The ref is the list as it is now, for code that runs outside a render; every change
  // goes through `changePendingSaves`.
  const [pendingSaves, setPendingSaves] = useState<PendingSave[]>([]);
  const pendingSavesRef = useRef<PendingSave[]>([]);
  const changePendingSaves = useCallback(
    (change: (pending: PendingSave[]) => PendingSave[]) => {
      const next = change(pendingSavesRef.current);
      if (next !== pendingSavesRef.current) {
        pendingSavesRef.current = next;
        setPendingSaves(next);
      }
    },
    []
  );
  const [capturingTest, setCapturingTest] = useState(false);
  const [togglingReplay, setTogglingReplay] = useState(false);
  const [showSettings, setShowSettings] = useState(false);
  const [settingsInitialTab, setSettingsInitialTab] = useState<SettingsTab>("video");
  const [showWizard, setShowWizard] = useState(false);
  const autoOpenedWizardRef = useRef(false);

  const openSettings = useCallback((initialTab: SettingsTab = "video") => {
    setSettingsInitialTab(initialTab);
    setShowSettings(true);
  }, []);

  const [activeBundle, setActiveBundle] = useState<PreparedEditorBundle | null>(null);
  const activeBundleRef = useRef<PreparedEditorBundle | null>(null);
  activeBundleRef.current = activeBundle;
  const [thumbVersions, setThumbVersions] = useState<Record<string, number>>({});
  const [hardware, setHardware] = useState<HardwareCapabilities | null>(null);
  const [hardwareError, setHardwareError] = useState<string | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const toastTimerRef = useRef<number | null>(null);

  const showToast = useCallback((msg: string) => {
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    setToast(msg);
    toastTimerRef.current = window.setTimeout(() => {
      setToast(null);
      toastTimerRef.current = null;
    }, 4500);
  }, []);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
    };
  }, []);

  /**
   * Finds out which clips cannot be reached right now. Gives what is on screen afterwards
   * (the answer, or a newer one that got there first), or null when it could not be found
   * out (what is on screen then stays as it was).
   */
  const readOfflineState = useCallback(async (): Promise<OfflineState | null> => {
    const seqs = offlineSeqRef.current;
    const seq = ++seqs.started;
    seqs.running += 1;
    try {
      const state = await invoke<OfflineState>("get_offline_state");
      // An older answer arriving late must not replace a newer one.
      if (seq > seqs.applied) {
        seqs.applied = seq;
        offlineShownRef.current = state;
        setOfflineState(state);
      }
      return offlineShownRef.current;
    } catch (e) {
      console.error(e);
      return null;
    } finally {
      seqs.running -= 1;
    }
  }, []);

  /**
   * Reads the clip list again. Gives the list now on screen (also when a newer read got
   * there first), or null when it could not be read.
   */
  const refreshLibrary = useCallback(async (): Promise<ClipRecord[] | null> => {
    // Which clips can be reached is asked alongside, and not waited for. One question at
    // a time: with a share that is switched off each one can take many seconds.
    if (offlineSeqRef.current.running === 0) void readOfflineState();

    invoke<AppConfig>("get_config")
      .then((cfg) => {
        setConfig(cfg);
        if (!cfg.onboarding_completed && !autoOpenedWizardRef.current) {
          autoOpenedWizardRef.current = true;
          setShowWizard(true);
        }
      })
      .catch((e) => console.error(e));

    const seqs = librarySeqRef.current;
    const seq = ++seqs.started;
    // The list and the storage figures are read separately: the figures failing (they need
    // the settings file) must not be reported as the clip list failing, and the list must
    // not wait for them (reading the settings looks at the clips folder, which can take a
    // while on a share that is switched off).
    void invoke<StorageStats>("get_storage_stats").then(
      (stats) => {
        // An older answer arriving late must not replace newer figures.
        if (seq < seqs.storage) return;
        seqs.storage = seq;
        setStorage(stats);
        setStorageKnown(true);
      },
      // The last figures that were read stay (or the dash, if none were).
      (e) => console.error(e)
    );
    const [listResult] = await Promise.allSettled([
      invoke<ClipRecord[]>("list_clips", {
        query: { hdr_only: false, starred_only: false },
      }),
    ]);

    if (listResult.status === "fulfilled") {
      // An older answer arriving late must not replace a newer list.
      if (seq < seqs.applied) return clipsRef.current;
      seqs.applied = seq;
      const list = listResult.value;
      clipsRef.current = list;
      setClips(list);
      setLibraryLoaded(true);
      // A newer refresh has already failed: this list is the newest there is, and still
      // possibly out of date, so that failure stays on screen.
      if (seqs.failed < seq) setLibraryError(null);
      setActiveBundle((prev) => {
        if (!prev) return null;
        const updated = list.find((c) => c.id === prev.clip.id);
        return updated ? { ...prev, clip: updated } : prev;
      });
      return list;
    } else {
      console.error(listResult.reason);
      seqs.failed = Math.max(seqs.failed, seq);
      // The list on screen (if any) stays: it is the last one that was read. A failure
      // older than that list says nothing about it.
      if (seq > seqs.applied) setLibraryError(String(listResult.reason));
      return null;
    }
  }, [readOfflineState]);

  /**
   * Drops the entries of clips whose files were deleted, then reads the list again when
   * there is a reason to. `always` reads it whatever the outcome. Gives how many entries
   * were dropped, whether the check against the files could be made at all, and the list
   * now on screen (null when it was not read, or could not be).
   */
  const reconcileAndRefresh = useCallback(
    async (force: boolean, always = false) => {
      let removed = 0;
      let checked = true;
      let list: ClipRecord[] | null = null;
      try {
        removed = await invoke<number>("reconcile_library", { force });
        // While the last read is shown as failed, every chance to read again is taken
        // (coming back to the window is one): the error would otherwise stay until asked.
        if (removed > 0 || force || always || libraryErrorRef.current !== null) {
          list = await refreshLibrary();
        }
      } catch (e) {
        console.warn("Library reconcile failed:", e);
        checked = false;
        if (force || always || libraryErrorRef.current !== null) {
          list = await refreshLibrary();
        }
      }
      return { removed, checked, list };
    },
    [refreshLibrary]
  );

  /**
   * Coming back to the window: a drive may have been taken out or put back meanwhile, and
   * nothing else tells the Library, so the list is read again (not more than every few
   * seconds: a click into the window is a focus change too).
   */
  const refreshOnReturn = useCallback(() => {
    const now = Date.now();
    const always = now - lastReturnRefreshRef.current >= 3000;
    if (always) lastReturnRefreshRef.current = now;
    void reconcileAndRefresh(false, always);
  }, [reconcileAndRefresh]);

  const telemetryInFlightRef = useRef(false);
  const lastUnfocusedPollRef = useRef(0);
  const pollTelemetry = useCallback((force = false) => {
    if (document.hidden) return;
    if (!force && !document.hasFocus()) {
      const now = Date.now();
      if (now - lastUnfocusedPollRef.current < 3000) return;
      lastUnfocusedPollRef.current = now;
    }
    if (telemetryInFlightRef.current) return;
    telemetryInFlightRef.current = true;
    invoke<DaemonTelemetry>("get_daemon_telemetry")
      .then((tel) => {
        setTelemetry(tel);
        // The recorder's own list of saves under way: it puts a save on screen that
        // started while this window was not listening, and takes one down whose end
        // never arrived here (that one may have made a clip, so the list is read again).
        const now = Date.now();
        let missedEnds = 0;
        changePendingSaves((pending) => {
          const seen = savesSeenInStatus(pending, tel.saves_in_progress ?? [], now);
          missedEnds = seen.missedEnds;
          return forgetOldSaves(seen.pending, now);
        });
        if (missedEnds > 0) void refreshLibrary();
      })
      .catch((e) => console.error(e))
      .finally(() => {
        telemetryInFlightRef.current = false;
      });
  }, [changePendingSaves, refreshLibrary]);

  useEffect(() => {
    let mounted = true;
    (async () => {
      try {
        const baseUrl = await invoke<string>("get_media_base_url");
        if (mounted) setMediaBaseUrl(baseUrl);
      } catch (e) {
        console.error(e);
      }
      if (mounted) {
        await refreshLibrary();
        void reconcileAndRefresh(false);
        pollTelemetry(true);
        invoke<HardwareCapabilities>("get_system_hardware")
          .then((hw) => {
            if (mounted) {
              setHardware(hw);
              setHardwareError(null);
            }
          })
          .catch((e) => {
            if (mounted) setHardwareError(String(e));
          });
      }
    })();

    const timer = window.setInterval(() => pollTelemetry(false), 1200);
    const onVisibility = () => {
      if (!document.hidden && document.hasFocus()) {
        pollTelemetry(true);
        if (!activeBundleRef.current) {
          refreshOnReturn();
        }
      }
    };
    const onFocus = () => {
      // Gentle compositor wakeup after DWM/fullscreen game transitions on multi-monitor setups
      document.documentElement.style.transform = "translateZ(0)";
      window.requestAnimationFrame(() => {
        document.documentElement.style.transform = "";
      });
      pollTelemetry(true);
      if (!activeBundleRef.current) {
        refreshOnReturn();
      }
    };
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("focus", onFocus);

    return () => {
      mounted = false;
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("focus", onFocus);
    };
  }, [refreshLibrary, reconcileAndRefresh, refreshOnReturn, pollTelemetry]);

  useEffect(() => {
    const unlistenReconcilePromise = listen<number>("library-reconciled", () => {
      void refreshLibrary();
    });
    const unlistenPromise = listen<RecorderUiEvent>("recorder-event", (event) => {
      const ev = event.payload;
      if (ev.kind === "save_started") {
        // The first sign that the hotkey did something: until now there was none before
        // the clip itself turned up.
        // Old saves are forgotten here as well: the status poll, which does it otherwise,
        // stands still while the window is minimised, and saves keep coming.
        const now = Date.now();
        changePendingSaves((pending) => forgetOldSaves(saveStarted(pending, ev.save, now), now));
        showToast(savingMessage(ev.save.kind));
      } else if (ev.kind === "save_ended") {
        // How it went is said by what follows ("replay_saved", a notice, or the answer
        // to the button); the card stays until the clip is in the list.
        changePendingSaves((pending) => saveEnded(pending, ev.save_id, ev.clip_id, Date.now()));
      } else if (ev.kind === "replay_saved") {
        const kind = kindOfSavedClip(pendingSavesRef.current, ev.clip_id) ?? "replay";
        showToast(savedMessage(kind, ev.game_name, ev.duration_ms));
        refreshLibrary();
      } else if (ev.kind === "thumbnail_ready") {
        setClips((prev) => {
          const next = prev.map((c) =>
            c.id === ev.clip_id ? { ...c, thumbnail_path: ev.thumbnail_path } : c
          );
          clipsRef.current = next;
          return next;
        });
        setThumbVersions((prev) => ({
          ...prev,
          [ev.clip_id]: (prev[ev.clip_id] ?? 0) + 1,
        }));
      } else if (ev.kind === "screenshot_saved") {
        showToast(`Screenshot saved: ${ev.game_name}${ev.is_hdr ? " (HDR)" : ""}`);
      } else if (ev.kind === "marker_dropped") {
        showToast(`Highlight pin dropped: ${ev.label}`);
      } else if (ev.kind === "manual_record_toggled") {
        pollTelemetry(true);
        // Stopped is all that is true at this point. If anything was recorded, the file is
        // written next, announced by "save_started", and the clip is listed when
        // "replay_saved" arrives; a recording with nothing in it is dropped without either.
        showToast(ev.recording ? "Manual recording started." : "Manual recording stopped.");
      } else if (ev.kind === "replay_toggled") {
        pollTelemetry(true);
        refreshLibrary();
        showToast(
          ev.enabled
            ? "Instant Replay ON — ready (Game-Only Standby until a game starts)"
            : "Instant Replay OFF — 0% GPU/CPU/disk"
        );
      } else if (ev.kind === "status_changed") {
        pollTelemetry(true);
      } else if (ev.kind === "pipeline_error") {
        showToast(`Capture notice: ${ev.message}`);
      }
    });
    return () => {
      unlistenReconcilePromise.then((unlisten) => unlisten());
      unlistenPromise.then((unlisten) => unlisten());
    };
  }, [changePendingSaves, pollTelemetry, refreshLibrary, showToast]);

  const handleToggleReplay = async (enabled: boolean) => {
    setTogglingReplay(true);
    try {
      await invoke("daemon_set_replay_enabled", { enabled });
      pollTelemetry(true);
      await refreshLibrary();
    } catch (e) {
      showToast(String(e));
    } finally {
      setTogglingReplay(false);
    }
  };

  const handleSaveReplay = async () => {
    setSavingReplay(true);
    try {
      await invoke<string>("daemon_save_replay", { durationSecs: null });
      showToast("Instant replay saved!");
      await refreshLibrary();
    } catch (e) {
      showToast(String(e));
    } finally {
      setSavingReplay(false);
    }
  };

  const handleCaptureTestClip = async () => {
    setCapturingTest(true);
    showToast("Capturing 4-second GPU test clip...");
    try {
      await invoke<string>("capture_test_clip");
      showToast("4-second test clip captured!");
      await refreshLibrary();
      pollTelemetry(true);
    } catch (e) {
      showToast(`Test capture failed: ${e}`);
    } finally {
      setCapturingTest(false);
    }
  };

  const handleTogglePause = async () => {
    if (!telemetry) return;
    const nextPaused = telemetry.state !== "paused";
    try {
      await invoke("daemon_set_paused", { paused: nextPaused });
      showToast(nextPaused ? "Capture paused." : "Capture resumed.");
      pollTelemetry(true);
    } catch (e) {
      showToast(String(e));
    }
  };

  const handleDropMarker = async () => {
    try {
      await invoke("daemon_drop_marker", { label: null });
      showToast("Highlight pin dropped!");
    } catch (e) {
      showToast(String(e));
    }
  };

  const handleToggleManualRecord = async () => {
    try {
      await invoke("daemon_toggle_manual_record");
      pollTelemetry(true);
      await refreshLibrary();
    } catch (e) {
      showToast(String(e));
    }
  };

  const handleIgnoreGameExe = async (exeName: string) => {
    try {
      await invoke("ignore_game_exe", { exeName });
      showToast(
        `Ignored "${exeEntryFileName(exeName)}" — returning to 0% GPU Standby. Undo under Settings > Video > Advanced.`
      );
      // The recorder changed the lists in the settings. Without this, Settings would open
      // on the old lists (no entry to undo) and saving there would write them back.
      invoke<AppConfig>("get_config")
        .then(setConfig)
        .catch(() => {});
      pollTelemetry(true);
      await refreshLibrary();
    } catch (e) {
      showToast(`Failed to ignore app: ${e}`);
    }
  };

  const handleOpenClip = async (clip: ClipRecord) => {
    try {
      const bundle = await invoke<PreparedEditorBundle>("prepare_clip_editor", {
        clipId: clip.id,
      });
      setActiveBundle(bundle);
      // It opened although the Library had it down as not reachable: the drive is back.
      if (unreachablePlaceOf(offlineState.clips, clip.id)) void refreshLibrary();
    } catch (e) {
      showToast(`Failed to open editor: ${e}`);
      // The reason may be a drive that has just been taken out: show that on the cards.
      void refreshLibrary();
    }
  };

  // Read on every draw: the status is polled about once a second while the window is in
  // front, which is often enough for a card or a mark to go when its time is up.
  const nowMs = Date.now();
  const listedClipIds = useMemo(() => new Set(clips.map((c) => c.id)), [clips]);
  const savesShown = savesToShow(pendingSaves, listedClipIds, nowMs);
  const newClips = newClipIds(pendingSaves, nowMs);
  // After every draw, on purpose: what is remembered here is what that draw put on screen.
  // A save whose clip is in the list never gets a card again (the clip may be deleted a
  // moment later), and a clip's "New" mark starts to run out only once the clip has been
  // in front of the user: the Library on screen and the window in use. A clip saved from
  // inside a game, with this window open behind it, keeps its mark until the user is
  // back. Nothing to remember gives the same list back, so this ends after one more draw
  // at most.
  const libraryInView = !activeBundle;
  useEffect(() => {
    const inFront = libraryInView && !document.hidden && document.hasFocus();
    changePendingSaves((pending) => clipsListed(pending, listedClipIds, inFront, Date.now()));
  });

  return (
    <div className="app-shell">
      <TopBar
        telemetry={telemetry}
        savingReplay={savingReplay || replaySaveUnderWay(pendingSaves)}
        togglingReplay={togglingReplay}
        onToggleReplay={handleToggleReplay}
        onSaveReplay={handleSaveReplay}
        onTogglePause={handleTogglePause}
        onDropMarker={handleDropMarker}
        onToggleManualRecord={handleToggleManualRecord}
        onOpenFolder={() =>
          invoke("open_clips_folder").catch((e) => showToast(String(e)))
        }
        onOpenSettings={() => openSettings("video")}
      />

      {activeBundle && config ? (
        <ClipEditor
          key={activeBundle.clip.id}
          bundle={activeBundle}
          config={config}
          onBack={() => {
            setActiveBundle(null);
            refreshLibrary();
          }}
          onClipChanged={refreshLibrary}
          onExportChoicesRemembered={(choices) =>
            setConfig((c) => (c ? { ...c, export_choices: choices } : c))
          }
          onClipUpdated={(updated) => {
            setActiveBundle((prev) => (prev ? { ...prev, clip: updated } : null));
            setThumbVersions((prev) => ({
              ...prev,
              [updated.id]: (prev[updated.id] ?? 0) + 1,
            }));
            refreshLibrary();
          }}
          onOpenSettings={openSettings}
          onNotify={showToast}
        />
      ) : (
        <ClipLibrary
          clips={clips}
          libraryLoaded={libraryLoaded}
          libraryError={libraryError}
          libraryRetrying={libraryRetrying}
          storageKnown={storageKnown}
          mediaBaseUrl={mediaBaseUrl}
          thumbVersions={thumbVersions}
          telemetry={telemetry}
          config={config}
          hardware={hardware}
          hardwareError={hardwareError}
          capturingTest={capturingTest}
          togglingReplay={togglingReplay}
          selectedFilter={filter}
          search={search}
          pendingSaves={savesShown}
          newClipIds={newClips}
          unstarredBytes={Math.max(0, storage.unstarred_bytes - offline.unstarredBytes)}
          unreachable={offlineState.clips}
          offline={offline}
          clipsDriveOffline={offlineState.clips_drive_offline ?? null}
          capGb={storage.cap_gb}
          onFilterChange={setFilter}
          onSearchChange={setSearch}
          onOpenClip={handleOpenClip}
          onRefreshLibrary={() => {
            if (libraryRetrying) return;
            setLibraryRetrying(true);
            // Asked now, so the answer is from after the click, and waited for below.
            const reachability = readOfflineState();
            void reconcileAndRefresh(true)
              .then(async ({ removed, checked }) => {
                const seqs = librarySeqRef.current;
                // A read that failed is on screen as an error (also when it is a newer
                // read than the one that gave this list); no toast on top of that. When
                // this read failed and a newer one put a list on screen (`list` is null
                // then), that list is what the refresh reports.
                if (seqs.failed > seqs.applied) return;
                if (!checked) {
                  showToast(
                    "The Library was read again, but LumaClip could not check it against the files on disk."
                  );
                  return;
                }
                // The drives are not waited for without end: Windows can take a long
                // time to give up on a share that is switched off. The cards and the
                // notice follow when the answer comes.
                const answer = await Promise.race([
                  reachability,
                  new Promise<"slow">((resolve) => window.setTimeout(() => resolve("slow"), 4000)),
                ]);
                // Looked at again after the wait: the notice describes what is on screen
                // now, not the list from before it.
                if (seqs.failed > seqs.applied) return;
                const shown = clipsRef.current;
                showToast(
                  answer === "slow"
                    ? libraryRefreshPendingMessage(shown.length, removed)
                    : libraryRefreshMessage(
                        shown.length,
                        removed,
                        answer ? summarizeOfflineClips(shown, answer.clips) : null
                      )
                );
              })
              .finally(() => setLibraryRetrying(false));
          }}
          onOpenSettings={() => openSettings("video")}
          onOpenStorageSettings={() => openSettings("buffer")}
          onRemoveOfflineClips={async (clipIds) => {
            try {
              const count = await invoke<number>("remove_offline_clips", { clipIds });
              showToast(removeOfflineMessage(clipIds.length, count));
            } catch (e) {
              showToast(`Could not remove the clips: ${e}`);
            }
            await refreshLibrary();
          }}
          onToggleStar={async (clip) => {
            try {
              await invoke("star_clip", { clipId: clip.id, starred: !clip.starred });
              await refreshLibrary();
            } catch (e) {
              showToast(String(e));
            }
          }}
          onDeleteClip={async (clip, keepFile) => {
            try {
              const outcome = await invoke<DeleteClipOutcome>("delete_clip", {
                clipId: clip.id,
                keepFile,
              });
              showToast(deleteClipMessage(clip.title, outcome));
              if (outcome.result === "place_is_back" || outcome.result === "place_is_away") {
                // The delete was refused because the cards were out of date about this
                // clip. What the refusal says is put on the card at once, so that the
                // trash button asks the right question next time, and an answer that was
                // already on its way (from before the drive changed) is not allowed to
                // undo that: only a question asked from now on counts.
                const place = outcome.result === "place_is_away" ? outcome.place : null;
                offlineSeqRef.current.applied = offlineSeqRef.current.started;
                const corrected = { ...offlineShownRef.current.clips };
                if (place) corrected[clip.id] = place;
                else delete corrected[clip.id];
                const next = { ...offlineShownRef.current, clips: corrected };
                offlineShownRef.current = next;
                setOfflineState(next);
                void readOfflineState();
              }
            } catch (e) {
              showToast(`Delete failed: ${e}`);
            }
            await refreshLibrary();
          }}
          onPruneStorage={async () => {
            try {
              const count = await invoke<number>("prune_unstarred");
              showToast(
                count > 0 ? `Cleaned ${count} old unstarred clip(s).` : "Storage is within cap."
              );
              await refreshLibrary();
            } catch (e) {
              showToast(String(e));
            }
          }}
          onCaptureTestClip={handleCaptureTestClip}
          onToggleReplay={handleToggleReplay}
          onIgnoreGameExe={handleIgnoreGameExe}
        />
      )}

      {showSettings && config && (
        <SettingsModal
          config={config}
          initialTab={settingsInitialTab}
          onClose={() => setShowSettings(false)}
          onSave={async (newCfg) => {
            await invoke("update_config", { config: newCfg });
            setConfig(newCfg);
            pollTelemetry(true);
            showToast("Settings saved & applied.");
            // The clips folder may now be on another drive: the Library says when the
            // drive clips are saved to is not connected.
            void refreshLibrary();
          }}
          onOpenWizard={() => setShowWizard(true)}
        />
      )}

      {showWizard && config && (
        <SetupWizardModal
          config={config}
          replayEnabled={telemetry?.replay_enabled ?? config.replay_enabled}
          onClose={() => {
            setShowWizard(false);
            // Closing the first-run wizard counts as "seen": without this it re-opened
            // every time the window was opened from the tray. Only that one flag is
            // written: a whole-config save from here would also rewrite autostart.
            if (!config.onboarding_completed) {
              invoke("mark_onboarding_completed")
                .then(() => setConfig((c) => (c ? { ...c, onboarding_completed: true } : c)))
                .catch(() => {});
            }
          }}
          onComplete={async (finalCfg, captureTestAfter) => {
            await invoke("update_config", { config: finalCfg });
            setConfig(finalCfg);
            setShowWizard(false);
            if (captureTestAfter) {
              await handleCaptureTestClip();
            } else {
              showToast("LumaClip setup complete!");
              pollTelemetry(true);
            }
          }}
        />
      )}

      {toast && (
        <div
          role="status"
          aria-live="polite"
          style={{
            position: "fixed",
            bottom: 18,
            right: 18,
            background: "var(--bg-elevated)",
            border: "1px solid var(--accent-cyan)",
            color: "var(--text-primary)",
            padding: "9px 14px",
            borderRadius: 8,
            fontSize: 12.5,
            boxShadow: "0 10px 30px rgba(0,0,0,0.55)",
            zIndex: 100,
            maxWidth: 460,
          }}
        >
          {toast}
        </div>
      )}
    </div>
  );
}
