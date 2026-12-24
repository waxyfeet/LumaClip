// Loads a TypeScript module of the app for a test: transpiles it with the TypeScript
// compiler the project already has, together with the modules it imports by a relative
// path, and imports the result. Not for modules that import packages (React, Tauri).
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const require = createRequire(import.meta.url);
const ts = require("typescript");
const appRoot = fileURLToPath(new URL("..", import.meta.url));

export async function loadTs(relativeToAppRoot) {
  const dir = mkdtempSync(join(tmpdir(), "lumaclip-test-"));
  process.on("exit", () => rmSync(dir, { recursive: true, force: true }));
  const done = new Set();
  const outputOf = (source) => join(dir, relative(appRoot, source).replace(/\.ts$/, ".mjs"));

  function transpile(source) {
    if (done.has(source)) return;
    done.add(source);
    const { outputText } = ts.transpileModule(readFileSync(source, "utf8"), {
      compilerOptions: { module: "ESNext", target: "ES2022" },
    });
    const code = outputText.replace(/(from\s+")(\.{1,2}\/[^"]+)(")/g, (_, before, path, after) => {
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
