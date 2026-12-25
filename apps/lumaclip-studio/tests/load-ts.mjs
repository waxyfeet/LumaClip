// Loads a TypeScript module of the app for a test: transpiles it with the TypeScript
// compiler the project already has, together with the modules it imports by a relative
// path, and imports the result. The modules that one test file loads share their state, as
// in the window. Not for modules that draw (.tsx).
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const require = createRequire(import.meta.url);
const ts = require("typescript");
const appRoot = fileURLToPath(new URL("..", import.meta.url));
const dir = mkdtempSync(join(tmpdir(), "lumaclip-test-"));
process.on("exit", () => rmSync(dir, { recursive: true, force: true }));
const done = new Set();
const outputOf = (source) => join(dir, relative(appRoot, source).replace(/\.ts$/, ".mjs"));

export async function loadTs(relativeToAppRoot) {
  function transpile(source) {
    if (done.has(source)) return;
    done.add(source);
    const { outputText } = ts.transpileModule(readFileSync(source, "utf8"), {
      compilerOptions: { module: "ESNext", target: "ES2022" },
    });
    const code = outputText.replace(/(from\s+")([^"]+)(")/g, (_, before, path, after) => {
      // A package: the file is written to a folder that has none.
      if (!path.startsWith(".")) return before + import.meta.resolve(path) + after;
      transpile(resolve(dirname(source), `${path}.ts`));
      return `${before}${path}.mjs${after}`;
    });
    const out = outputOf(source);
    mkdirSync(dirname(out), { recursive: true });
    writeFileSync(out, code);
  }

  const source = join(appRoot, relativeToAppRoot);
  transpile(source);
  return import(pathToFileURL(outputOf(source)).href);
}
