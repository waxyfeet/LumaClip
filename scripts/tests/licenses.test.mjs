import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { differences } from '../check-node-modules.mjs';
import { cratesIn, isMet, notices, npmPackagesIn, partsIn } from '../licenses.mjs';

const MIT = 'Copyright A\n\nPermission is hereby granted, free of charge, to any person';
const APACHE = `Apache License\n${'long text '.repeat(1000)}`;

function folder(t, files) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'lumaclip-scripts-'));
  t.after(() => fs.rmSync(dir, { recursive: true }));
  for (const [name, content] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(dir, name)), { recursive: true });
    fs.writeFileSync(path.join(dir, name), typeof content === 'string' ? content : JSON.stringify(content));
  }
  return dir;
}

test('a licence expression is met by what may be chosen from it', () => {
  const met = (expression, ...allowed) => isMet(expression, allowed);
  assert.ok(met('MIT OR GPL-3.0', 'MIT'));
  assert.ok(met('GPL-3.0/MIT', 'MIT'), 'the old way to write OR');
  assert.ok(!met('MIT AND GPL-3.0', 'MIT'));
  assert.ok(met('(MIT OR Apache-2.0) AND Unicode-3.0', 'Unicode-3.0', 'Apache-2.0'));
  assert.ok(!met('(MIT OR Apache-2.0) AND Unicode-3.0', 'MIT', 'Apache-2.0'));
  assert.ok(met('Apache-2.0 WITH LLVM-exception OR GPL-3.0', 'Apache-2.0 WITH LLVM-exception'));
  assert.ok(!met('Apache-2.0 WITH LLVM-exception', 'Apache-2.0'));
  assert.ok(!met('', 'MIT'));
  assert.ok(met('((MIT))', 'MIT'));
});

test('a licence expression that cannot be read to its end is left to a person', () => {
  for (const expression of [
    'MIT and GPL-3.0-only', 'MIT, GPL-3.0-only', 'MIT GPL-3.0-only', '(MIT', 'MIT)', '(MIT OR Zlib', 'MIT OR', 'MIT OR )',
    'MIT OR AND', 'MIT OR GPL-3.0-only WITH',
  ]) assert.ok(!isMet(expression, ['MIT', 'Zlib']), expression);
});

test('only what runs in the program counts, not what builds it', (t) => {
  const dir = folder(t, { 'a/LICENSE': MIT, 'a/LICENSE.spdx': 'x', 'b/NOTES.txt': MIT, 'b/README.md': 'x' });
  const crate = (name, kind, more = {}) => ({
    id: name, name, version: '1.0.0', license: 'MIT', source: 'registry', license_file: null, repository: null,
    manifest_path: path.join(dir, name, 'Cargo.toml'), targets: [{ kind: [kind] }], ...more,
  });
  const needs = (id, deps) => ({ id, deps: Object.entries(deps).map(([pkg, kind]) => ({ pkg, dep_kinds: [{ kind }] })) });
  const found = cratesIn({
    packages: [
      crate('program', 'bin', { source: null }), crate('own', 'lib', { source: null }), crate('a', 'lib'),
      crate('b', 'lib', { license_file: 'NOTES.txt' }), crate('macro', 'proc-macro'), crate('builder', 'lib'), crate('tester', 'lib'),
    ],
    resolve: { nodes: [
      needs('program', { own: null, macro: null, builder: 'build', tester: 'dev' }), needs('own', { a: null }), needs('a', { b: null }),
      needs('b', { a: null }), needs('macro', {}), needs('builder', {}), needs('tester', {}),
    ] },
  }, 'program');
  assert.deepEqual(found.map((p) => [p.name, p.texts]).sort(), [['a', [MIT]], ['b', [MIT]]]);
});

test('the packages of the window are found where Node would find them', (t) => {
  const entry = (version, dependencies) => ({ version, dependencies });
  const dir = folder(t, {
    'package-lock.json': { packages: {
      '': { dependencies: { a: '1', '@s/b': '1' }, devDependencies: { tool: '1' } },
      'node_modules/a': entry('1.0.0', { c: '2' }), 'node_modules/a/node_modules/c': entry('2.0.0'), 'node_modules/c': entry('1.0.0'),
      'node_modules/@s/b': entry('1.0.0', { c: '1', a: '1' }), 'node_modules/tool': entry('1.0.0'),
    } },
    ...Object.fromEntries(['a', 'a/node_modules/c', 'c', '@s/b'].map((place) => [`node_modules/${place}/package.json`, { license: 'ISC' }])),
  });
  assert.deepEqual(npmPackagesIn(dir).map((p) => `${p.name} ${p.version} ${p.license}`).sort(), ['@s/b 1.0.0 ISC', 'a 1.0.0 ISC', 'c 1.0.0 ISC', 'c 2.0.0 ISC']);
});

test('the notices are sorted and hold the same text only once', (t) => {
  const one = (name, license, ...texts) => ({ name, version: '1.0.0', license, source: 'https://x', texts });
  const dir = folder(t, { 'part.txt': 'part | public domain | https://part\n\nTake it.\n', 'c.txt': 'c | MIT | https://c\r\n\r\nText of c' });
  const { text, problems } = notices(
    [one('b', 'MIT', MIT), one('a', 'MIT OR Apache-2.0', APACHE, `${MIT}  `.replace('\n\n', '\n')), one('c', 'MIT'), one('d', 'MIT OR Apache-2.0', APACHE, 'Copyright D')],
    partsIn(dir),
  );
  assert.deepEqual(problems, []);
  assert.match(text, /a 1\.0\.0 \| .*\nb 1\.0\.0 \| .*\nc 1\.0\.0 \| .*\nd 1\.0\.0 \| .*\npart \| public domain \| https:\/\/part\n/);
  assert.equal(text.split('Permission is hereby').length - 1, 1);
  assert.match(text, /\na 1\.0\.0, b 1\.0\.0\n-+\n\nCopyright A/);
  assert.ok(text.includes('Text of c') && text.includes('Take it.'));
  assert.equal(text.split('Apache License').length - 1, 1, 'only for the package that has no other licence text');
});

test('a package without a text or with an unknown licence stops the release', () => {
  const { problems } = notices(
    [{ name: 'a', version: '1.0.0', license: 'MIT', texts: [] }, { name: 'b', version: '2.0.0', license: 'GPL-3.0', texts: ['x'] }],
    [],
  );
  assert.equal(problems.length, 2);
  assert.match(problems[0], /^a 1\.0\.0 has no licence text/);
  assert.match(problems[1], /^b 2\.0\.0 has the licence "GPL-3\.0"/);
});

test('packages that npm installed from another lock file are noticed', (t) => {
  const locked = { '': {}, 'node_modules/a': { version: '1.0.0', integrity: 'x' }, 'node_modules/mac': { version: '1.0.0', optional: true } };
  const dir = folder(t, { 'package-lock.json': { packages: locked } });
  const install = (packages) => {
    fs.mkdirSync(path.join(dir, 'node_modules'), { recursive: true });
    fs.writeFileSync(path.join(dir, 'node_modules/.package-lock.json'), JSON.stringify({ packages }));
  };
  assert.deepEqual(differences(dir), ['nothing is installed']);
  install({ 'node_modules/a': locked['node_modules/a'], 'node_modules/unused': { version: '1.0.0' } });
  assert.deepEqual(differences(dir), []);
  install({ 'node_modules/a': { version: '0.9.0', integrity: 'y' } });
  assert.deepEqual(differences(dir), ['a is 0.9.0, not 1.0.0']);
  install({});
  assert.deepEqual(differences(dir), ['a is missing, not 1.0.0']);
});
