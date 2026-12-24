// Finding a setting by its words, for the search in Settings and the one in the Library.
import type { SettingsPart } from "../state/view";
import { PARTS, ROWS, type RowId, type SettingsRow } from "./rows";

export interface FoundSetting {
  part: SettingsPart;
  /** The row's id: `openSettings(part, row)` shows it. */
  row: RowId;
  /** Its name as Settings shows it. */
  name: string;
}

const AT_MOST = 8;

const split = (text: string): string[] => text.toLowerCase().split(/[^\p{L}\p{N}]+/u).filter(Boolean);

/** How well one word fits a text: it starts a word there (3), stands inside one (1), or not (0). */
function fit(word: string, text: string | undefined): number {
  if (!text) return 0;
  const words = split(text);
  if (words.some((w) => w.startsWith(word))) return 3;
  // One or two letters stand inside nearly every text.
  return word.length > 2 && words.some((w) => w.includes(word)) ? 1 : 0;
}

/** The name counts most, then the other words for it, then what is said about it. */
function score(word: string, row: SettingsRow, part: string): number {
  return Math.max(
    fit(word, row.name) * 6,
    fit(word, row.words) * 3,
    fit(word, row.note) * 2,
    fit(word, part)
  );
}

/** The rows that every word of the query is about, best first. */
export function findRows(query: string): SettingsRow[] {
  const words = split(query);
  if (words.length === 0) return [];
  return ROWS.map((row: SettingsRow) => {
    const part = PARTS.find((p) => p.id === row.part)?.name ?? "";
    const each = words.map((word) => {
      // "hotkeys" and "folders" mean the same as one of them.
      const one = word.length > 3 && word.endsWith("s") ? word.slice(0, -1) : word;
      return Math.max(score(word, row, part), one === word ? 0 : score(one, row, part));
    });
    return { row, points: each.includes(0) ? 0 : each.reduce((a, b) => a + b) };
  })
    .filter((hit) => hit.points > 0)
    .sort((a, b) => b.points - a.points)
    .map((hit) => hit.row);
}

/** The settings that every word of the query is about, best first, at most 8. */
export const findSettings = (query: string): FoundSetting[] =>
  findRows(query)
    .slice(0, AT_MOST)
    .map(({ part, id, name }) => ({ part, row: id as RowId, name }));
