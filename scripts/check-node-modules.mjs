// Are the packages in node_modules the ones that package-lock.json names? A window that is
// built with others is not the one in the repository. Downloads and changes nothing.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

/** What `npm ci` would change, as one line per package. */
export function differences(windowDir) {
  const read = (file) => JSON.parse(fs.readFileSync(path.join(windowDir, file), 'utf8')).packages;
  const locked = read('package-lock.json');
  let installed;
  try {
    // npm's own note of what it installed last.
    installed = read('node_modules/.package-lock.json');
  } catch {
    return ['nothing is installed'];
  }
  const found = [];
  for (const [where, wanted] of Object.entries(locked)) {
    if (where === '' || wanted.link) continue;
    const there = installed[where];
    // Packages for other systems are left out by npm. Ones that are no longer needed do no
    // harm: nothing asks for them.
    if (!there && wanted.optional) continue;
    if (there?.version !== wanted.version || there?.integrity !== wanted.integrity) {
      const name = where.replace(/^.*node_modules\//, '');
      found.push(`${name} is ${there ? there.version : 'missing'}, not ${wanted.version}`);
    }
  }
  return found;
}

if (fs.realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const windowDir = path.join(path.dirname(fileURLToPath(import.meta.url)), '../apps/lumaclip-studio');
  const found = differences(process.argv[2] ?? windowDir);
  if (found.length > 0) {
    const more = found.length > 10 ? [`and ${found.length - 10} more`] : [];
    console.error(['Not as in package-lock.json:', ...found.slice(0, 10), ...more].join('\n  '));
    process.exit(1);
  }
}
