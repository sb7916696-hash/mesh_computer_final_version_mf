/**
 * Which shell the Bash tool runs commands in. On Windows that is Git Bash when it is
 * installed, as coding models overwhelmingly write POSIX commands (`ls`, `rm -rf`,
 * `tail`), then PowerShell, and cmd.exe only if even that is missing. The model is told
 * which one it has: guessing wrong means every command fails and the turn is spent
 * recovering from that.
 */
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { isWindows } from "./platform.js";

export interface ShellInfo {
  kind: "git-bash" | "powershell" | "cmd" | "sh";
  file: string;
  /** How to pass a command line to `file`. */
  args(command: string): string[];
  /** Node quotes arguments for the C runtime; cmd.exe tokenizes the line itself. */
  verbatim: boolean;
  /** Extra environment for the shell. */
  env: Record<string, string>;
  /** Named in the system prompt and the tool description. */
  label: string;
  /** What the model has to know to write commands that work. */
  guidance: string;
}

const CMD: ShellInfo = {
  kind: "cmd",
  file: "cmd.exe",
  args: (command) => ["/d", "/s", "/c", command],
  verbatim: true,
  env: {},
  label: "cmd.exe",
  guidance: "Commands run in Windows cmd.exe, so POSIX tools such as ls, rm, cat, head and tail do not exist. Use dir, del, rmdir, type, and chain with &&.",
};

const SH: ShellInfo = {
  kind: "sh",
  file: "/bin/sh",
  args: (command) => ["-c", command],
  verbatim: false,
  env: {},
  label: "/bin/sh",
  guidance: "Commands run in a POSIX shell.",
};

function gitBashAt(file: string): ShellInfo {
  return {
    kind: "git-bash",
    file,
    args: (command) => ["-c", command],
    verbatim: false,
    // Stops Git Bash rewriting `/F` in `taskkill /F` into a file path.
    env: { MSYS_NO_PATHCONV: "1", MSYS2_ARG_CONV_EXCL: "*" },
    label: "Git Bash",
    guidance: "Commands run in Git Bash on Windows: use POSIX syntax (ls, rm -rf, cat, grep, &&) with forward slashes. PowerShell commands such as Remove-Item do not work here.",
  };
}

/**
 * Runs before the command: 5.1 would write progress bars into the output as XML, and
 * decode its children's text with the old console code page.
 */
const POWERSHELL_SETUP = "$ProgressPreference='SilentlyContinue';try{[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new($false);$OutputEncoding=[Console]::OutputEncoding}catch{}";
/** Runs after it: PowerShell's own exit code says only that something failed, not what the program returned. */
const POWERSHELL_EXIT = "if ($?) { exit 0 } elseif ($LASTEXITCODE) { exit $LASTEXITCODE } else { exit 1 }";

export function powerShellAt(file: string): ShellInfo {
  return {
    kind: "powershell",
    file,
    // Bypass applies to this process only, so scripts run on a default install; Group Policy still wins.
    args: (command) => ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", POWERSHELL_SETUP + "\n" + command + "\n" + POWERSHELL_EXIT],
    verbatim: false,
    env: {},
    label: "PowerShell",
    guidance: "Commands run in PowerShell on Windows, because Git Bash isn't installed: use PowerShell syntax (Get-ChildItem, Remove-Item -Recurse -Force, Get-Content, Select-Object -Last) and chain with ; since && needs PowerShell 7.",
  };
}

/** The first line of `where.exe`, or null when it isn't on PATH. */
function onPath(program: string): string | null {
  try {
    const found = execFileSync("where.exe", [program], { encoding: "utf-8", windowsHide: true, timeout: 3_000, stdio: ["ignore", "pipe", "ignore"] }).split(/\r?\n/)[0]?.trim();
    return found ? found : null;
  } catch {
    return null;
  }
}

/** Where Git Bash is, or null. Never the WSL launcher in System32: that is another machine. */
export function findGitBash(env: NodeJS.ProcessEnv = process.env, exists: (p: string) => boolean = fs.existsSync): string | null {
  const roots = [env.ProgramW6432, env.ProgramFiles, env["ProgramFiles(x86)"], env.LOCALAPPDATA && path.win32.join(env.LOCALAPPDATA, "Programs")];
  const candidates = [
    env.THEVEL_GIT_BASH_PATH,
    ...roots.map((root) => root && path.win32.join(root, "Git", "bin", "bash.exe")),
  ];
  for (const candidate of candidates) if (candidate && exists(candidate)) return candidate;
  const git = onPath("git.exe");
  // <install>\cmd\git.exe → <install>\bin\bash.exe
  const bash = git !== null ? path.win32.join(path.win32.dirname(path.win32.dirname(git)), "bin", "bash.exe") : "";
  return bash !== "" && exists(bash) ? bash : null;
}

/** PowerShell 7 if it's installed, otherwise the 5.1 that comes with Windows, or null. */
export function findPowerShell(
  env: NodeJS.ProcessEnv = process.env,
  exists: (p: string) => boolean = fs.existsSync,
  lookup: (program: string) => string | null = onPath,
): string | null {
  const seven = [env.ProgramW6432, env.ProgramFiles].map((root) => root && path.win32.join(root, "PowerShell", "7", "pwsh.exe"));
  const bundled = env.SystemRoot && path.win32.join(env.SystemRoot, "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
  const pwsh = lookup("pwsh.exe") ?? seven.find((candidate) => candidate && exists(candidate));
  if (pwsh) return pwsh;
  return (bundled && exists(bundled) ? bundled : null) ?? lookup("powershell.exe");
}

/**
 * The Windows ids of everything started under `roots`, read from Git Bash's `ps -el`. Git
 * Bash's fork and exec leave Windows parent ids pointing at processes that have gone, so
 * Windows can't see these as a tree. Bash's own table still knows who started what.
 */
export function gitBashDescendants(psOutput: string, roots: ReadonlySet<number>): number[] {
  const rows = psOutput.split(/\r?\n/).flatMap((line) => {
    const m = /^\s*[A-Z]?\s*(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s/.exec(line);
    return m === null ? [] : [{ pid: Number(m[1]), parent: Number(m[2]), group: Number(m[3]), win: Number(m[4]) }];
  });
  const inside = new Set(rows.filter((r) => roots.has(r.win)).map((r) => r.pid));
  for (let grew = inside.size > 0; grew; ) {
    grew = false;
    for (const row of rows) {
      if (!inside.has(row.pid) && (inside.has(row.parent) || inside.has(row.group))) {
        inside.add(row.pid);
        grew = true;
      }
    }
  }
  return rows.filter((r) => inside.has(r.pid) && !roots.has(r.win)).map((r) => r.win);
}

/** Git Bash's `ps`, next to the bash in use. */
export function gitBashPs(bashFile: string): string {
  const dir = path.win32.dirname(bashFile);
  return path.win32.basename(dir).toLowerCase() === "bin" && path.win32.basename(path.win32.dirname(dir)).toLowerCase() === "usr"
    ? path.win32.join(dir, "ps.exe")
    : path.win32.join(path.win32.dirname(dir), "usr", "bin", "ps.exe");
}

let cached: ShellInfo | null = null;

export function resolveShell(): ShellInfo {
  if (cached !== null) return cached;
  if (!isWindows()) cached = SH;
  else {
    const bash = findGitBash();
    const powerShell = bash === null ? findPowerShell() : null;
    cached = bash !== null ? gitBashAt(bash) : powerShell !== null ? powerShellAt(powerShell) : CMD;
  }
  return cached;
}
