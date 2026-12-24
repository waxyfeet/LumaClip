// Finding a setting by its words, for the search in Settings and the one in the Library.
import type { SettingsPart } from "../state/view";

export interface FoundSetting {
  part: SettingsPart;
  /** The row's id: `openSettings(part, row)` shows it. */
  row: string;
  /** Its name as Settings shows it. */
  name: string;
}

/** The settings that every word of the query is about, best first. Stand-in: none. */
export function findSettings(_query: string): FoundSetting[] {
  return [];
}
