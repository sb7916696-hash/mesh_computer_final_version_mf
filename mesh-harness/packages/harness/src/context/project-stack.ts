/**
 * What a project is built with: languages, frameworks, build tools and data stores, read
 * from the files that declare them. It looks, never runs anything, and stops at a few
 * thousand entries so a huge tree can't stall a session start.
 */
import fs from "node:fs";
import path from "node:path";

export type StackFamily = "systems" | "backend" | "frontend" | "mobile" | "data" | "infra";

export interface StackItem {
  name: string;
  family: StackFamily;
  /** The file that gave it away, relative to the root. */
  evidence: string;
}

export interface ProjectStack {
  items: StackItem[];
  /** Languages only, most common first. */
  languages: string[];
  /** Systems or concurrent code is where deeper thinking pays for itself. */
  suggestedThinking: "low" | "medium" | "high";
}

const SKIP = new Set(["node_modules", ".git", "dist", "build", "target", "out", ".next", ".venv", "venv", "__pycache__", "vendor", ".harness", ".claude", "coverage", "bin", "obj", ".gradle", ".idea", ".vscode"]);
const MAX_ENTRIES = 4000;
const MAX_DEPTH = 4;

/** By file name. */
const MARKERS: Array<[RegExp, string, StackFamily]> = [
  [/^Cargo\.toml$/, "Rust", "systems"],
  [/^go\.mod$/, "Go", "systems"],
  [/^CMakeLists\.txt$/, "CMake", "systems"],
  [/^(?:Makefile|meson\.build)$/, "Make/Meson", "systems"],
  [/\.(?:csproj|sln|fsproj)$/, "C#/.NET", "systems"],
  [/^(?:pom\.xml|build\.gradle(?:\.kts)?|settings\.gradle(?:\.kts)?)$/, "Java/Kotlin (JVM)", "backend"],
  [/^(?:pyproject\.toml|requirements(?:-\w+)?\.txt|setup\.py|Pipfile|environment\.yml)$/, "Python", "backend"],
  [/^package\.json$/, "Node.js", "backend"],
  [/^tsconfig(?:\.\w+)?\.json$/, "TypeScript", "frontend"],
  [/^(?:Gemfile)$/, "Ruby", "backend"],
  [/^composer\.json$/, "PHP", "backend"],
  [/^pubspec\.yaml$/, "Flutter/Dart", "mobile"],
  [/^(?:Dockerfile|docker-compose\.ya?ml|compose\.ya?ml)$/, "Docker", "infra"],
  [/^(?:Chart\.yaml|kustomization\.ya?ml)$/, "Kubernetes", "infra"],
  [/\.tf$/, "Terraform", "infra"],
  [/\.(?:graphql|gql)$/, "GraphQL", "backend"],
  [/\.(?:sqlite|sqlite3|db)$/, "SQLite", "data"],
  [/\.sql$/, "SQL", "data"],
  [/\.pro$/, "Qt (qmake)", "systems"],
];

/** By extension, to tell languages apart and rank them. */
const EXTENSIONS: Record<string, [string, StackFamily]> = {
  ".c": ["C", "systems"], ".h": ["C", "systems"],
  ".cpp": ["C++", "systems"], ".cc": ["C++", "systems"], ".cxx": ["C++", "systems"], ".hpp": ["C++", "systems"],
  ".rs": ["Rust", "systems"], ".go": ["Go", "systems"], ".zig": ["Zig", "systems"],
  ".cs": ["C#", "systems"], ".java": ["Java", "backend"], ".kt": ["Kotlin", "backend"], ".scala": ["Scala", "backend"],
  ".py": ["Python", "backend"], ".rb": ["Ruby", "backend"], ".php": ["PHP", "backend"], ".ex": ["Elixir", "backend"],
  ".ts": ["TypeScript", "frontend"], ".tsx": ["TypeScript", "frontend"], ".js": ["JavaScript", "frontend"], ".jsx": ["JavaScript", "frontend"],
  ".vue": ["Vue", "frontend"], ".svelte": ["Svelte", "frontend"], ".html": ["HTML/CSS", "frontend"], ".css": ["HTML/CSS", "frontend"],
  ".dart": ["Dart", "mobile"], ".swift": ["Swift", "mobile"], ".m": ["Objective-C", "mobile"],
  ".wat": ["WebAssembly", "systems"], ".wasm": ["WebAssembly", "systems"],
  ".sql": ["SQL", "data"], ".ipynb": ["Python", "data"],
};
const LANGUAGE_NAMES = new Set(Object.values(EXTENSIONS).map(([name]) => name));

/** Dependencies that name a framework, from package.json and Python requirement files. */
const PACKAGES: Array<[RegExp, string, StackFamily]> = [
  [/^react$/, "React", "frontend"], [/^next$/, "Next.js", "frontend"], [/^vue$/, "Vue", "frontend"], [/^svelte$|^@sveltejs\/kit$/, "Svelte", "frontend"],
  [/^@angular\/core$/, "Angular", "frontend"], [/^tailwindcss$/, "Tailwind", "frontend"], [/^react-native$/, "React Native", "mobile"],
  [/^electron$/, "Electron", "frontend"], [/^express$|^fastify$|^koa$|^@nestjs\/core$/, "Node web server", "backend"],
  [/^better-sqlite3$|^sqlite3$/, "SQLite", "data"], [/^pg$|^postgres$/, "PostgreSQL", "data"], [/^prisma$|^@prisma\/client$/, "Prisma", "data"],
  [/^graphql$/, "GraphQL", "backend"], [/^@grpc\/grpc-js$|^grpcio$/, "gRPC", "backend"],
  [/^fastapi$/, "FastAPI", "backend"], [/^django$/i, "Django", "backend"], [/^flask$/i, "Flask", "backend"],
  [/^torch$|^pytorch$/, "PyTorch", "data"], [/^tensorflow$/, "TensorFlow", "data"], [/^pandas$/, "pandas", "data"], [/^numpy$/, "NumPy", "data"],
  [/^psycopg2?(?:-binary)?$|^asyncpg$/, "PostgreSQL", "data"], [/^sqlalchemy$/i, "SQLAlchemy", "data"],
];

function packageNames(file: string, base: string): string[] {
  try {
    const text = fs.readFileSync(file, "utf-8");
    if (base === "package.json") {
      const doc = JSON.parse(text) as Record<string, Record<string, string> | undefined>;
      return [...Object.keys(doc.dependencies ?? {}), ...Object.keys(doc.devDependencies ?? {})];
    }
    // requirements.txt / pyproject.toml: the name at the start of each dependency line or string.
    return [...text.matchAll(/^\s*["']?([A-Za-z0-9_.-]+)\s*(?:[=<>~!\[;"'\s]|$)/gm)].map((m) => (m[1] ?? "").toLowerCase());
  } catch {
    return [];
  }
}

export function analyzeProjectStack(root: string): ProjectStack {
  const items = new Map<string, StackItem>();
  const counts = new Map<string, number>();
  const add = (name: string, family: StackFamily, evidence: string): void => {
    if (!items.has(name)) items.set(name, { name, family, evidence });
  };
  let seen = 0;
  const walk = (dir: string, depth: number): void => {
    if (depth > MAX_DEPTH || seen > MAX_ENTRIES) return;
    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      if (++seen > MAX_ENTRIES) return;
      const full = path.join(dir, entry.name);
      const rel = path.relative(root, full).replace(/\\/g, "/");
      if (entry.isDirectory()) {
        if (!SKIP.has(entry.name) && !entry.name.startsWith(".")) walk(full, depth + 1);
        continue;
      }
      for (const [pattern, name, family] of MARKERS) if (pattern.test(entry.name)) add(name, family, rel);
      if (entry.name === "package.json" || /^requirements.*\.txt$|^pyproject\.toml$/.test(entry.name)) {
        for (const pkg of packageNames(full, entry.name)) {
          for (const [pattern, name, family] of PACKAGES) if (pattern.test(pkg)) add(name, family, rel);
        }
      }
      const ext = path.extname(entry.name).toLowerCase();
      const lang = EXTENSIONS[ext];
      if (lang !== undefined) {
        counts.set(lang[0], (counts.get(lang[0]) ?? 0) + 1);
        add(lang[0], lang[1], rel);
      }
    }
  };
  walk(root, 0);
  const languages = [...counts.entries()].sort((a, b) => b[1] - a[1]).map(([name]) => name).filter((name) => LANGUAGE_NAMES.has(name));
  const list = [...items.values()];
  const systems = list.some((i) => ["Rust", "C", "C++", "Go", "Zig"].includes(i.name));
  const many = new Set(list.map((i) => i.family)).size >= 3;
  return { items: list, languages, suggestedThinking: systems ? "high" : many ? "medium" : "low" };
}

/** One line for the system prompt. */
export function describeStack(stack: ProjectStack): string | null {
  if (stack.items.length === 0) return null;
  const byFamily = new Map<StackFamily, string[]>();
  for (const item of stack.items) byFamily.set(item.family, [...(byFamily.get(item.family) ?? []), item.name]);
  return [...byFamily.entries()].map(([family, names]) => family + ": " + [...new Set(names)].join(", ")).join("; ");
}
