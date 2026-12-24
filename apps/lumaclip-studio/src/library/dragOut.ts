// Dragging a card out of the window drops the recording into another program. The page only
// starts it: from then on Windows has the mouse. (Dropped on LumaClip itself nothing
// happens: nothing in the window listens for files.)
import { startDragOut } from "../api";
import { toastError } from "../state/toasts";
import { stopPreview } from "./preview";

let dragged = false;

/** For `dragstart` of a picture: takes these clips along instead of what the browser would. */
export function dragOut(e: React.DragEvent, ids: string[]) {
  e.preventDefault();
  dragged = true;
  stopPreview();
  startDragOut(ids)
    .catch((reason) => toastError("It could not be dragged out", reason))
    // The mouse button that ends it can still arrive here as a click.
    .finally(() => window.setTimeout(() => (dragged = false), 300));
}

/** The click that ends a drag is none. */
export const wasDragged = () => dragged;
