/** Narrow platform helpers shared by the harness package. */
export function isWindows(): boolean {
  return process.platform === "win32";
}

export const WINDOWS_SHELL = "cmd.exe";
