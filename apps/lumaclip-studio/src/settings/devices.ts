// The screens and microphones there are, and the names of those that were there before:
// the settings only know their ids, and Windows forgets a name when the plug is pulled.
import { useEffect, useState } from "react";
import { listMicrophones, listMonitors } from "../api";
import { telemetry } from "../state/recorder";
import { useStore } from "../state/store";
import type { AudioDeviceInfo, HealthProblem, MonitorInfo } from "../types";

const KEPT_AT = "device-names";
const KEPT_AT_MOST = 40;

interface Device {
  id: string;
  name: string;
}

function keptNames(): [string, string][] {
  try {
    const kept: unknown = JSON.parse(window.localStorage.getItem(KEPT_AT) ?? "[]");
    return Array.isArray(kept) ? kept : [];
  } catch {
    return [];
  }
}

function keepNames(devices: readonly Device[]) {
  const names = new Map(keptNames());
  for (const { id, name } of devices) {
    names.delete(id);
    names.set(id, name);
  }
  try {
    window.localStorage.setItem(KEPT_AT, JSON.stringify([...names].slice(-KEPT_AT_MOST)));
  } catch (e) {
    console.error(e);
  }
}

/** What a device was called when it was last connected. */
export const nameBefore = (id: string): string | null => new Map(keptNames()).get(id) ?? null;

/** Asks once, and again when the window comes back to the front; null until there is an answer. */
function useDevices<T extends Device>(list: () => Promise<T[]>): T[] | null {
  const [found, setFound] = useState<T[] | null>(null);
  useEffect(() => {
    let gone = false;
    const ask = () =>
      void list()
        .then((devices) => {
          if (gone) return;
          keepNames(devices);
          setFound(devices);
        })
        .catch(console.error);
    ask();
    window.addEventListener("focus", ask);
    return () => {
      gone = true;
      window.removeEventListener("focus", ask);
    };
  }, [list]);
  return found;
}

export const useScreens = (): MonitorInfo[] | null => useDevices(listMonitors);
export const useMicrophones = (): AudioDeviceInfo[] | null => useDevices(listMicrophones);

/** What the recorder says is wrong right now with something a row is about. */
export const useProblem = (isIt: (problem: HealthProblem) => boolean): string | undefined =>
  useStore(telemetry, (t) => t?.health.problems.find(isIt)?.text);

/** What the recorder says about keys, as one text: a list would be a new one every second. */
export const useSaidAboutKeys = (): string[] =>
  useStore(telemetry, (t) =>
    [
      ...(t?.hotkey_warnings ?? []),
      ...(t?.health.problems ?? []).filter((p) => p.fix === "key_settings").map((p) => p.text),
    ].join("\n")
  ).split("\n");
