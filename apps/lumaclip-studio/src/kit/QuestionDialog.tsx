import { question } from "../state/question";
import { useStore } from "../state/store";
import { Dialog } from "./Dialog";

/** Shows what `ask` asked. */
export function QuestionDialog() {
  const q = useStore(question);
  if (!q) return null;
  return (
    <Dialog key={q.title} title={q.title} onClose={() => q.answer(false)} className="question">
      <p>{q.text}</p>
      <div className="row end">
        <button type="button" className="btn" data-autofocus={q.danger || undefined} onClick={() => q.answer(false)}>
          {q.no ?? "Cancel"}
        </button>
        <button
          type="button"
          className={q.danger ? "btn danger" : "btn main"}
          data-autofocus={q.danger ? undefined : true}
          onClick={() => q.answer(true)}
        >
          {q.yes}
        </button>
      </div>
    </Dialog>
  );
}
