// Collects the licences of everything that LumaClip's own programs are made of in one text,
// from the sources that Cargo and npm have on this computer already:
//   node scripts/licenses.mjs dist/THIRD-PARTY-NOTICES.txt
// Fails when a package has no licence text, or a licence that nobody has looked at yet.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');

/** All of these allow what LumaClip does: to ship the code with its notice. For MPL-2.0 the
 * source has to be offered as well: the address of every package is in the list. */
const ALLOWED = [
  '0BSD', 'Apache-2.0', 'Apache-2.0 WITH LLVM-exception', 'BSD-2-Clause', 'BSD-3-Clause', 'BSL-1.0',
  'CC0-1.0', 'CDLA-Permissive-2.0', 'ISC', 'MIT', 'MIT-0', 'MPL-2.0', 'Unicode-3.0', 'Unlicense', 'Zlib',
];

/** Packages that come without a text, and the one that has it: from the same authors, or for
 * the MPL, which names nobody, just the same licence. */
const SAME_TEXT_AS = {
  'alloc-stdlib': 'alloc-no-stdlib',
  selectors: 'cssparser',
  'webview2-com-sys': 'webview2-com',
};

/** Whether a licence expression ("MIT OR Apache-2.0", in old packages "MIT/Apache-2.0") can
 * be met with these licences only. One that cannot be read to its end is for a person. */
export function isMet(expression, allowed) {
  const tokens = expression.replaceAll('/', ' OR ').match(/[()]|[^\s()]+/g) ?? [];
  let isReadable = true;
  const next = (word) => tokens[0] === word && Boolean(tokens.shift());
  const name = () => {
    const word = tokens.shift() ?? '';
    if (/^([()]|AND|OR|WITH)?$/.test(word)) isReadable = false;
    return word;
  };
  const one = () => {
    if (next('(')) {
      const met = either();
      if (!next(')')) isReadable = false;
      return met;
    }
    const licence = name();
    return allowed.includes(next('WITH') ? `${licence} WITH ${name()}` : licence);
  };
  const all = () => {
    let met = one();
    while (next('AND')) met = one() && met;
    return met;
  };
  const either = () => {
    let met = all();
    while (next('OR')) met = all() || met;
    return met;
  };
  return either() && isReadable && tokens.length === 0;
}

/** The packages from elsewhere whose code is in a program: what `name` needs to run, without
 * what is only needed to build it. `metadata` is what `cargo metadata` prints. */
export function cratesIn(metadata, name) {
  const packages = new Map(metadata.packages.map((p) => [p.id, p]));
  const nodes = new Map(metadata.resolve.nodes.map((n) => [n.id, n]));
  const found = new Map();
  const open = metadata.packages.filter((p) => p.name === name).map((p) => p.id);
  if (open.length === 0) throw new Error(`cargo metadata knows no ${name}`);
  while (open.length > 0) {
    const id = open.pop();
    const p = packages.get(id);
    // Macros run in the compiler.
    if (found.has(id) || p.targets.some((t) => t.kind.includes('proc-macro'))) continue;
    found.set(id, p);
    for (const dep of nodes.get(id).deps) {
      if (dep.dep_kinds.some((kind) => kind.kind === null)) open.push(dep.pkg);
    }
  }
  return [...found.values()].filter((p) => p.source).map((p) => ({
    name: p.name,
    version: p.version,
    license: p.license,
    source: p.repository ?? `https://crates.io/crates/${p.name}`,
    texts: textsIn(path.dirname(p.manifest_path), p.license_file),
  }));
}

/** The npm packages in the window: its dependencies and theirs, not the tools. */
export function npmPackagesIn(windowDir) {
  const lock = JSON.parse(fs.readFileSync(path.join(windowDir, 'package-lock.json'), 'utf8')).packages;
  const found = new Set();
  const add = (parent, name) => {
    // Like Node: the nearest node_modules that has it.
    for (let dir = parent; ; dir = dir.replace(/(^|\/)node_modules\/(@[^/]+\/)?[^/]+$/, '')) {
      const place = `${dir ? `${dir}/` : ''}node_modules/${name}`;
      if (lock[place]) {
        if (!found.has(place)) {
          found.add(place);
          Object.keys(lock[place].dependencies ?? {}).forEach((dep) => add(place, dep));
        }
        return;
      }
      if (dir === '') throw new Error(`package-lock.json has no ${name}`);
    }
  };
  Object.keys(lock[''].dependencies ?? {}).forEach((dep) => add('', dep));
  return [...found].map((place) => {
    const name = place.replace(/^.*node_modules\//, '');
    const dir = path.join(windowDir, place);
    const { license } = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'));
    return {
      name,
      version: lock[place].version,
      license,
      source: `https://www.npmjs.com/package/${name}`,
      texts: textsIn(dir),
    };
  });
}

function textsIn(dir, named) {
  return fs
    .readdirSync(dir)
    .filter((file) => /^(licen[cs]e|copying|copyright|notice|unlicense)/i.test(file) || file === named)
    .filter((file) => !file.endsWith('.spdx') && fs.statSync(path.join(dir, file)).isFile())
    .map((file) => tidy(fs.readFileSync(path.join(dir, file), 'utf8')));
}

const tidy = (text) => text.replace(/^\uFEFF/, '').replace(/\r\n?/g, '\n').replace(/[ \t]+$/gm, '').replace(/^\n+|\n+$/g, '');

/** What is in the programs without being a package, and texts that their packages lack. The
 * files begin with "name | licence | address", then comes the text. */
export function partsIn(dir) {
  return fs.readdirSync(dir).filter((file) => file.endsWith('.txt')).map((file) => {
    const [head, ...text] = tidy(fs.readFileSync(path.join(dir, file), 'utf8')).split('\n');
    const [name, license, source] = head.split(' | ');
    return { name, version: '', license, source, texts: [tidy(text.join('\n'))] };
  });
}

const isApache = (text) => /apache license/i.test(text) && text.length > 5000;
/** A licence, and not just a note about who wrote it. */
const permits = (text) => /permission is hereby|permission to use|redistribution and use|unencumbered|freely, subject/i.test(text);
const byName = (a, b) => (a.name.toLowerCase() < b.name.toLowerCase() ? -1 : a.name === b.name ? a.version.localeCompare(b.version) : 1);

/** The finished text, and what is wrong with it. */
export function notices(packages, parts) {
  const problems = [];
  const all = new Map(packages.map((p) => [`${p.name} ${p.version}`, p]));
  const named = (list, name) => list.find((p) => p.name === name);
  for (const p of all.values()) {
    if (p.texts.length === 0) {
      const from = SAME_TEXT_AS[p.name] ?? p.name;
      const own = named(packages, from)?.texts ?? [];
      p.texts = own.length > 0 ? own : (named(parts, from)?.texts ?? []);
    }
    if (p.texts.length === 0) {
      problems.push(`${p.name} ${p.version} has no licence text. Put one in scripts/licenses.`);
    }
    if (!isMet(p.license ?? '', ALLOWED)) {
      problems.push(`${p.name} ${p.version} has the licence "${p.license}". Look at it, and add it to scripts/licenses.mjs if LumaClip may ship it.`);
    }
    // Where there is a choice, the long text of the Apache licence is not needed.
    const others = p.texts.filter((text) => !isApache(text));
    if (others.some(permits) && isMet(p.license ?? '', ALLOWED.filter((name) => name !== 'Apache-2.0'))) {
      p.texts = others;
    }
  }

  const sorted = [...all.values(), ...parts.filter((p) => !named(packages, p.name))].sort(byName);
  const texts = new Map();
  for (const p of sorted) {
    for (const text of p.texts) {
      const key = text.replace(/\s+/g, ' ').trim().toLowerCase();
      if (!texts.has(key)) texts.set(key, { text, users: [] });
      const users = texts.get(key).users;
      const user = `${p.name} ${p.version}`.trim();
      if (!users.includes(user)) users.push(user);
    }
  }
  const line = '-'.repeat(80);
  const text = [
    'LumaClip is made with the work of others. This is what is in LumaClip.exe and in setup,',
    'with the licences and where to find the source. Something that may be used under one of',
    'several licences is used under the one whose text is here.',
    '',
    'FFmpeg comes with LumaClip as programs of its own: see FFMPEG-LICENSE.txt and',
    'FFMPEG-README.txt.',
    '',
    ...sorted.map((p) => `${`${p.name} ${p.version}`.trim()} | ${p.license} | ${p.source}`),
    ...[...texts.values()].flatMap(({ text, users }) => ['', line, ...wrap(users), line, '', text]),
    '',
  ].join('\n');
  return { text, problems };
}

function wrap(names) {
  const lines = [''];
  for (const [i, name] of names.entries()) {
    const word = name + (i < names.length - 1 ? ', ' : '');
    if (lines.at(-1) && (lines.at(-1) + word).trimEnd().length > 80) lines.push('');
    lines[lines.length - 1] += word;
  }
  return lines.map((text) => text.trimEnd());
}

function metadata(manifest, ...more) {
  const args = ['metadata', '--format-version=1', '--offline', '--locked', '--filter-platform=x86_64-pc-windows-msvc'];
  const options = { cwd: root, maxBuffer: 1 << 28, stdio: ['ignore', 'pipe', 'inherit'] };
  return JSON.parse(execFileSync('cargo', [...args, '--manifest-path', manifest, ...more], options));
}

if (fs.realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { text, problems } = notices(
    [
      ...cratesIn(metadata('apps/lumaclip-studio/src-tauri/Cargo.toml', '--features=custom-protocol'), 'lumaclip-studio'),
      ...cratesIn(metadata('Cargo.toml'), 'lumaclip-installer'),
      ...npmPackagesIn(path.join(root, 'apps/lumaclip-studio')),
    ],
    partsIn(path.join(root, 'scripts/licenses')),
  );
  if (problems.length > 0) {
    console.error(problems.join('\n'));
    process.exit(1);
  }
  if (process.argv[2]) fs.writeFileSync(process.argv[2], text);
}
