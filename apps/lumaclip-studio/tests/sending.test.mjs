// Tests of the right column of the editor: the white button, a post to a channel, and putting
// what was cut in the place of the recording.
import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { loadWindow, openPage } from "./window.mjs";

const page = openPage();
const m = await loadWindow(`
  export { OpenClipContext } from "./editor/open";
  export { destination } from "./editor/send/destination";
  export { keepHdr } from "./editor/send/Files";
  export { Send } from "./editor/send/Send";
  export { EditSession } from "./editor/session";
  export { NORMAL } from "./settings/normal";
  export { config } from "./state/config";
  export { jobChanged, jobs } from "./state/jobs";
  export { library } from "./state/library";
  export { question } from "./state/question";
  export { telemetry } from "./state/recorder";
  export { createStore } from "./state/store";
  export { dismissToast, toasts } from "./state/toasts";
`);
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);
/** Everything that waits for an answer and not for a clock. */
const settled = () => new Promise((go) => setImmediate(go));
const told = (command) => page.asked.filter(([c]) => c === command).map(([, args]) => args);
/** One click with the mouse, the `nr`th in quick succession. */
const click = (button, nr = 1) => button.props.onClick({ detail: nr });

const job = (id, kind, state, more = {}) => ({
  id, kind, clip_ids: ["a"], webhook_id: null, title: "A job", state, stage: "Waiting", progress: null, result: null,
  error: null, can_retry: false, unsure: false, created_ms: Number(id), ...more,
});

let nr = 0;
beforeEach(() => {
  nr = 0;
  page.asked.length = 0;
  page.answers = {
    // Like the program: the job is what was asked for.
    start_job: ({ request: { kind, webhook_id = null } }) => job(`${++nr}`, kind, "waiting", { webhook_id }),
    list_clips: () => m.library.get().clips,
    get_offline_state: () => ({ clips: {} }),
    list_screenshots: () => [],
  };
  m.jobs.set([]);
  m.keepHdr.set(true);
  for (const { id } of m.toasts.get()) m.dismissToast(id);
  // The pictures of the looks are not made while a game is recorded.
  m.telemetry.set({ health: { lamp: "recording", ready_secs: 84, target_secs: 120, game: "Hades II", recording_secs: null, problems: [] } });
  const settings = structuredClone(m.NORMAL);
  settings.upload.discord_webhooks = [{ id: "c1", name: "#clips", has_secret: true }];
  m.config.set(settings);
});

let clips = 0;
/** The column of a clip that nobody has changed. */
function open(to, more = {}) {
  const clip = {
    id: "a", title: "Hades II", game_name: "Hades II", duration_ms: 60_000, file_size_bytes: 5e8 + ++clips, width: 2560,
    height: 1440, fps: 60, is_hdr: true, sdr_white_nits: null, nit_timeline: [], markers: [], moment_ms: null, edit: null, uploads: [],
    origin: "replay", file_path: "D:\\a.mp4", tracks: [{ index: 0, name: "Game" }], ...more,
  };
  m.library.set((l) => ({ ...l, clips: [clip], loaded: true }));
  m.destination.set(to);
  const natural = { target_peak_nits: 203 };
  const session = new m.EditSession(clip, natural);
  const player = { address: "film", show: (address) => void (player.address = address), at: m.createStore(0) };
  const planner = { plans: m.createStore({ now: null, last: [], ladder: null, failed: null }) };
  m.OpenClipContext.value = { clip, session, player, planner, natural, friends: m.createStore(false) };
  const drawn = m.draw(m.Send, { inert: false });
  const column = {
    session, player,
    find: (words, kind = "button") => (drawn.again(), drawn.find(kind, words)),
    async press(words, nr) {
      click(column.find(words)[0], nr);
      await settled();
    },
    /** The clip begins later: it is changed. */
    cut: (start_ms) => session.change({ ...session.now, start_ms }),
    leave: drawn.leave,
  };
  return column;
}

test("the white button takes a double click for one, and says out loud why something did not work", async () => {
  const column = open("file");
  const result = { paths: ["D:\\a.mp4"], file_size_bytes: 1e7, width: 2560, height: 1440, fps: 60, copied: false, link: null, clip: null, notes: [] };
  await column.press("Save the file");
  // A short clip is finished before the second half of the click.
  m.jobChanged(job("1", "save_file", "done", { result }));
  await column.press("Saved", 2);
  eq(told("start_job").length, 1);
  await column.press("Saved");
  eq(told("start_job").length, 2, "one more click is meant");
  m.jobChanged(job("2", "save_file", "failed", { error: "The drive is full." }));
  same(column.find("The drive is full.", "p").map((p) => p.props.role), ["alert"]);
  column.leave();
});

test("a post goes on where it was when its panel is opened again, and is not sent twice", async () => {
  const settings = structuredClone(m.config.get());
  settings.upload.discord_webhooks.push({ id: "c2", name: "best of", has_secret: true });
  m.config.set(settings);
  const column = open("discord", { is_hdr: false });
  const post = (state, more) => m.jobChanged(job("1", "post_to_channel", state, { webhook_id: "c1", ...more }));
  const openPanel = async (channel) => {
    await column.press("Post in a channel");
    await column.press(channel);
  };
  const closePanel = () => column.press("Post in a channel");
  const button = () => column.find("").find((b) => b.props.className?.startsWith("btn main job"));
  const says = () => button().props.children[1];
  const press = async () => {
    click(button());
    await settled();
  };
  await openPanel("#clips");
  eq(says(), "Post");
  await press();
  await closePanel();
  post("running", { stage: "Sending 4 of 18 MB", progress: 0.22 });

  await openPanel("#clips");
  eq(says(), "Sending 4 of 18 MB, 22 %");
  await press();
  eq(told("start_job").length, 1, "it is on its way");
  await closePanel();
  m.jobChanged(job("2", "post_to_channel", "running", { webhook_id: "c2", clip_ids: ["another"], stage: "Sending 1 of 9 MB" }));
  await openPanel("#best of");
  eq(says(), "Post", "nothing of this clip goes there");
  await closePanel();

  await openPanel("#clips");
  const why = "Discord did not confirm the post. Look in #clips before you post it again.";
  post("failed", { unsure: true, error: why });
  same([says(), column.find(why, "p").length], ["Not sure that it arrived", 1]);
  await press();
  same([says(), told("start_job").length], ["Post", 1], "that click has only read it");
  await press();
  eq(told("start_job").length, 2);
  column.leave();
});

test("the original is replaced by a button beside \"Save the file\", after a question", async () => {
  const column = open("file");
  const button = () => column.find("Replace the original")[0];
  same([button().props.disabled, column.find("Nothing is changed yet", "p").length], [true, 1], "and why is there to read");
  column.cut(45_000);
  same([button().props.disabled, column.find("Nothing is changed yet", "p").length], [false, 0]);
  eq(column.find("Saving a file leaves the recording as it is.", "p").length, 1);

  await column.press("Replace the original");
  same([m.question.get().danger, m.question.get().yes], [true, "Replace it"]);
  assert.match(m.question.get().text, /0:45\.0 of it is cut away\..* This cannot be undone\.$/);
  m.question.get().answer(false);
  await settled();
  same([told("start_job"), column.player.address], [[], "film"]);

  await column.press("Replace the original");
  m.question.get().answer(true);
  await settled();
  await settled();
  const request = { kind: "replace_original", clip_id: "a", edit: column.session.now, keep_hdr: true };
  same(told("start_job"), [{ request }]);
  eq(column.player.address, null, "Windows does not replace a file that is being played");

  column.player.show("film");
  page.answers.start_job = () => Promise.reject("The clip is being copied.");
  await column.press("Replace the original");
  m.question.get().answer(true);
  await settled();
  await settled();
  eq(column.player.address, "film", "nothing was replaced");
  column.leave();
});

test("\"Replace the original\" is in the menu only where it has no button", async () => {
  for (const [to, buttons] of [["file", 1], ["youtube", 1], ["shorts", 1], ["discord", 0]]) {
    const column = open(to, { is_hdr: false });
    eq(column.find("Replace the original").length, buttons, to);
    await column.press("More");
    eq(column.find("Make the recording smaller").length, 1);
    eq(column.find("Replace the original").length, 1, `${to}, with the menu`);
    column.leave();
  }
});

test("the question says when the choices for a file do not count for the recording", async () => {
  const asked = async (to, more, choices = {}) => {
    m.config.set((c) => ({ ...c, export_choices: { quality: "balanced", codec: "auto", max_height: null, max_fps: null, ...choices } }));
    const column = open(to, more);
    column.cut(45_000);
    await column.press("Replace the original");
    const { text, answer } = m.question.get();
    answer(false);
    column.leave();
    return text.includes("The choices for a file (size, quality, colours) do not count here.");
  };
  const sdr = { is_hdr: false };
  eq(await asked("file", {}), false, "HDR is kept, as in the recording");
  eq(await asked("youtube", {}), false);
  eq(await asked("file", sdr), false, "nothing is chosen");
  eq(await asked("file", sdr, { max_height: 720 }), true);
  eq(await asked("file", sdr, { codec: "h264" }), true);
  eq(await asked("shorts", sdr), true, "that file is for phones");
  m.keepHdr.set(false);
  eq(await asked("file", {}), true, "the recording stays HDR");
});
