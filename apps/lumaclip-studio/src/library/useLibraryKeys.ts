import { useKeys } from "../kit/keys";
import { library, refreshByHand } from "../state/library";
import { toast, undoNewest } from "../state/toasts";
import type { ClipRecord } from "../types";
import { awaySentence, unreachablePlaceOf } from "../utils/offline";
import { askWhatToCopy, clipsById, open, pickedClips, remove, toggleStar, toSend } from "./actions";
import { BAR } from "./Bar";
import { goToSearch } from "./Find";
import {
  cardOf,
  closePile,
  focusedCard,
  isFiltered,
  memory,
  move,
  nothingHasKeyboard,
  openPile,
  pickAll,
  pickNone,
  place,
  showAll,
  step,
  togglePicked,
} from "./place";
import { togglePreview } from "./preview";
import type { Step } from "./shelf";

const STEPS: Record<string, Step> = {
  ArrowLeft: "left",
  ArrowRight: "right",
  ArrowUp: "up",
  ArrowDown: "down",
  Home: "first",
  End: "last",
};

const isHead = (key: string) => key.startsWith("head-");
/** The card with the keyboard and the clips behind it, the one on top first. */
function here(): { key: string; clips: ClipRecord[] } | null {
  const key = focusedCard();
  const ids = key && memory.clips.get(key);
  if (!key || !ids) return null;
  const clips = clipsById(new Set(ids));
  const top = clips.find((c) => c.id === key);
  return top ? { key, clips: [top, ...clips.filter((c) => c !== top)] } : null;
}

/** The arrows belong to the cards unless the keyboard is in another part of the screen. */
const isAtCards = () => nothingHasKeyboard() || document.activeElement?.closest(".lib-list") !== null;

/** The keys of the Library. What lies on top (menus, dialogs, fields) hears them first. */
export function useLibraryKeys(showKeys: () => void) {
  useKeys((key, e) => {
    const { picked, pile } = place.get();
    if (key in STEPS) return isAtCards() && (step(STEPS[key]), true);
    // Held down, a key would go on with the clip that comes next. The browser may do its own
    // with it (scroll, go on to the next button), but not with these two.
    if (e.repeat) return key === "Space" || key === "Ctrl+A";
    switch (key) {
      case "Ctrl+F":
      case "/":
        goToSearch();
        return true;
      case "?":
        showKeys();
        return true;
      case "F5":
        void refreshByHand();
        return true;
      case "Ctrl+A":
        pickAll();
        return true;
      case "Ctrl+Z":
        return undoNewest();
      case "Escape":
        if (picked.size > 0) pickNone();
        else if (pile) closePile();
        else if (isFiltered(place.get())) showAll();
        else return false;
        return true;
    }

    const focused = focusedCard();
    if (key === "Enter" && focused && isHead(focused)) return closePile(), true;
    const card = here();
    // What is selected comes before the card that has the keyboard.
    const clips = picked.size > 0 ? pickedClips() : (card?.clips ?? []);
    if (key === "Ctrl+C") {
      // Text that somebody marked is copied as text.
      if (clips.length === 0 || window.getSelection()?.toString()) return false;
      const away = picked.size > 0 ? null : unreachablePlaceOf(library.get().offline.clips, clips[0].id);
      // Its card has no button to copy, so the menu would have no place.
      if (away) toast(awaySentence(away), { bad: true, key: "away" });
      else if (picked.size > 0) askWhatToCopy(toSend(clips), { key: BAR });
      else askWhatToCopy(clips.slice(0, 1), { key: card!.key });
      return true;
    }
    if (key === "Delete" && clips.length > 0) return void remove(clips), true;
    if (key === "S" && clips.length > 0) return toggleStar(picked.size > 0 ? clips : clips.slice(0, 1)), true;

    // It would scroll the page.
    if (!card) return key === "Space" && focused !== null;
    const [clip, ...below] = card.clips;
    switch (key) {
      case "Enter":
        if (below.length > 0) openPile({ key: card.key, save: null, clip, below });
        else open(clip);
        return true;
      case "Space": {
        const stage = cardOf(card.key)?.querySelector<HTMLElement>(".lib-stage");
        if (stage) togglePreview(clip, stage);
        return true;
      }
      case "F2":
        move({ naming: card.key });
        return true;
      case "X":
        togglePicked(card.key);
        return true;
    }
    return false;
  });
}
