// A question that has to be answered before something goes on. For what cannot be taken
// back; everything else is done at once and offers Undo.
import { createStore } from "./store";

export interface Question {
  title: string;
  text: string;
  /** What the button does, not "Yes": "Delete for good". */
  yes: string;
  no?: string;
  /** The answer cannot be taken back: "no" has the keyboard. */
  danger?: boolean;
}

export const question = createStore<(Question & { answer: (yes: boolean) => void }) | null>(null);

export function ask(q: Question): Promise<boolean> {
  question.get()?.answer(false);
  return new Promise((resolve) => {
    question.set({
      ...q,
      answer: (yes) => {
        question.set(null);
        resolve(yes);
      },
    });
  });
}
