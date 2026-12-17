// Loads a TypeScript module of the app for a test: transpiles it with the TypeScript
// compiler the project already has and imports the result. Only for modules without
// imports of their own (src/types.ts).
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const require = createRequire(import.meta.url);
const ts = require("typescript");

export async function loadTs(relativeToAppRoot) {
  const appRoot = fileURLToPath(new URL("..", import.meta.url));
  const source = readFileSync(join(appRoot, relativeToAppRoot), "utf8");
  const { outputText } = ts.transpileModule(source, {
    compilerOptions: { module: "ESNext", target: "ES2020" },
  });
  const dir = mkdtempSync(join(tmpdir(), "lumaclip-test-"));
  process.on("exit", () => rmSync(dir, { recursive: true, force: true }));
  const out = join(dir, "module.mjs");
  writeFileSync(out, outputText);
  return import(pathToFileURL(out).href);
}
