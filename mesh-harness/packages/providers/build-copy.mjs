/**
 * build-copy.mjs — tsc does not emit non-TS assets; models.json must sit next
 * to the compiled registry (dist/) so the `import ... with {type:"json"}` in
 * registry.js resolves at runtime in the built package.
 */
import { copyFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

const here = path.dirname(fileURLToPath(import.meta.url));
copyFileSync(path.join(here, "src", "models.json"), path.join(here, "dist", "models.json"));
console.log("[providers] copied src/models.json -> dist/models.json");
