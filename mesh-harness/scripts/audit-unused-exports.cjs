/**
 * Lists exported symbols in packages/*\/src that nothing else references, as DELETION CANDIDATES
 * to investigate, never as proof. A name that appears anywhere else (another file, a test, a
 * string such as a dynamic import or a config key) is counted as referenced, so this errs toward
 * keeping code.
 *
 * Usage: node scripts/audit-unused-exports.cjs [out.json]
 *
 * Categories, from most to least suspicious:
 *  - unreferenced: appears nowhere outside its own definition.
 *  - ownFileOnly: used inside its own file only; the `export` keyword is unnecessary.
 *  - indexOnly: only re-exported by an index.ts: public API with no consumer in this repo.
 *  - testOnly: only tests use it: either dead code, or a test hook.
 */
const fs = require("fs");
const path = require("path");

const root = "packages";
const SKIP_DIRS = new Set(["node_modules", "dist", ".turbo"]);
function walk(dir, out = []) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    if (SKIP_DIRS.has(e.name)) continue;
    const p = path.join(dir, e.name);
    if (e.isDirectory()) walk(p, out);
    else if (/\.(ts|tsx|mjs|cjs|js)$/.test(e.name) && !/\.d\.ts$/.test(e.name)) out.push(p);
  }
  return out;
}

const norm = (f) => f.split(path.sep).join("/");
const files = walk(root).map(norm);
const isTest = (f) => /\/tests?\/|\.test\./.test(f);
const isIndex = (f) => /\/index\.ts$/.test(f);

const text = new Map();
const tokens = new Map();
for (const f of files) {
  const s = fs.readFileSync(f, "utf8");
  text.set(f, s);
  for (const t of new Set(s.match(/[A-Za-z_$][\w$]*/g) || [])) {
    if (!tokens.has(t)) tokens.set(t, new Set());
    tokens.get(t).add(f);
  }
}

const defs = [];
const exportRe = /^export (?:async )?(function\*?|class|const|interface|type|enum|abstract class) ([A-Za-z0-9_$]+)/gm;
for (const f of files) {
  if (isTest(f) || !f.includes("/src/")) continue;
  const s = text.get(f);
  let m;
  while ((m = exportRe.exec(s))) defs.push({ name: m[2], file: f, kind: m[1] });
}

const res = { unreferenced: [], ownFileOnly: [], indexOnly: [], testOnly: [] };
for (const d of defs) {
  const others = [...(tokens.get(d.name) || [])].filter((f) => f !== d.file);
  if (others.some((f) => !isTest(f) && !isIndex(f))) continue;
  const tests = others.filter(isTest);
  const idx = others.filter(isIndex);
  const own = (text.get(d.file).match(new RegExp("\\b" + d.name.replace(/\$/g, "\\$") + "\\b", "g")) || []).length;
  const label = d.file.replace("packages/", "") + " :: " + d.name + " (" + d.kind + ")";
  if (tests.length) res.testOnly.push(label);
  else if (idx.length) res.indexOnly.push(label);
  else if (own > 1) res.ownFileOnly.push(label);
  else res.unreferenced.push(label);
}

const summary = { files: files.length, exports: defs.length, unreferenced: res.unreferenced.length, ownFileOnly: res.ownFileOnly.length, indexOnly: res.indexOnly.length, testOnly: res.testOnly.length };
const out = process.argv[2];
if (out) fs.writeFileSync(out, JSON.stringify({ summary, ...res }, null, 1));
console.log(JSON.stringify(summary));
for (const k of Object.keys(res)) {
  console.log("--- " + k);
  console.log(res[k].join("\n"));
}
