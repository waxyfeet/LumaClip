// Runs parts of the window without a browser, for what `loadTs` cannot load: the real
// modules and components, with stand-ins for React (react.mjs), for the page and for the
// program behind it.
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build, normalizePath } from "vite";

const app = fileURLToPath(new URL("..", import.meta.url));
const REACT = fileURLToPath(new URL("react.mjs", import.meta.url));
/** Is not on the disk: it stands in `src` for what a test wants of the modules there. */
const ENTRY = normalizePath(join(app, "src", "under-test.ts"));
const NOTHING = "\0nothing";

/** Loads modules together, so that they share their state: `export { place } from "./library/place";` */
export async function loadWindow(exports) {
  const standIns = {
    name: "stand-ins",
    enforce: "pre",
    resolveId(id) {
      if (normalizePath(id) === ENTRY) return ENTRY;
      if (/^react(-dom)?(\/|$)/.test(id)) return REACT;
      return id.endsWith(".css") ? NOTHING : null;
    },
    load: (id) => (id === ENTRY ? `export { draw } from "react"; ${exports}` : id === NOTHING ? "" : null),
  };
  const [{ output }] = await build({
    configFile: false,
    root: app,
    logLevel: "error",
    plugins: [standIns],
    build: { write: false, minify: false, target: "esnext", lib: { entry: ENTRY, formats: ["es"] } },
  });
  const dir = mkdtempSync(join(tmpdir(), "lumaclip-test-"));
  process.on("exit", () => rmSync(dir, { recursive: true, force: true }));
  const file = join(dir, "window.mjs");
  writeFileSync(file, output[0].code);
  return import(pathToFileURL(file).href);
}

/**
 * A page with nothing but cards on it: enough for which of them has the keyboard and what a
 * key does. `answers`: what the program says to a command; `asked`: what it was told to do.
 */
export function openPage() {
  const cards = new Map();
  /** Who listens to the window, by event. */
  const heard = {};
  class HTMLElement {
    constructor(card) {
      this.dataset = card ? { card } : {};
    }
    closest = (what) => (this.dataset.card && ["[data-card]", ".lib-list"].includes(what) ? this : null);
    matches = () => false;
    querySelector = () => this;
    focus = () => void (document.activeElement = this);
    scrollIntoView() {}
  }
  const body = new HTMLElement();
  const page = {
    answers: {},
    asked: [],
    /** Puts these cards on the page. One that is taken off it loses the keyboard. */
    stand(keys) {
      for (const [key, card] of cards) {
        if (keys.includes(key)) continue;
        if (document.activeElement === card) body.focus();
        cards.delete(key);
      }
      for (const key of keys) if (!cards.has(key)) cards.set(key, new HTMLElement(key));
    },
    /** A key goes down; `repeat`: it is held. True when the page had something to do for it. */
    press(key, more = {}) {
      let used = false;
      const e = { key, target: document.activeElement, repeat: false, ...more, preventDefault: () => (used = true) };
      for (const hear of [...heard.keydown]) hear(e);
      return used;
    },
    /** A button of the mouse goes down somewhere. */
    point() {
      for (const hear of [...(heard.pointerdown ?? [])]) hear({});
    },
  };
  Object.assign(globalThis, {
    HTMLElement,
    HTMLButtonElement: class extends HTMLElement {},
    HTMLInputElement: class extends HTMLElement {},
    HTMLTextAreaElement: class extends HTMLElement {},
    ResizeObserver: class {
      observe() {}
      disconnect() {}
    },
    CSS: { escape: (text) => text },
    document: {
      body,
      activeElement: body,
      hidden: false,
      hasFocus: () => true,
      querySelectorAll: () => [],
      querySelector: (what) => cards.get(/^\[data-card="(.+)"\]$/.exec(what)?.[1]) ?? null,
      addEventListener() {},
      removeEventListener() {},
    },
    window: {
      // Those of the moment: a test may have put a clock of its own in their place.
      setTimeout(f, ms) {
        const timer = setTimeout(f, ms);
        timer.unref?.();
        return timer;
      },
      clearTimeout: (timer) => clearTimeout(timer),
      addEventListener(what, f, on) {
        (heard[what] ??= new Set()).add(f);
        on?.signal?.addEventListener("abort", () => heard[what].delete(f));
      },
      removeEventListener: (what, f) => void heard[what]?.delete(f),
      getSelection: () => "",
      matchMedia: () => ({ matches: false, addEventListener() {} }),
      __TAURI_INTERNALS__: {
        transformCallback: () => 0,
        async invoke(command, args) {
          page.asked.push([command, args]);
          return page.answers[command]?.(args);
        },
      },
    },
  });
  return page;
}
