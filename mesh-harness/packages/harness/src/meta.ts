function pkgVersion(): string {
  // Single source of truth is the shared package; hard-fork safe.
  return "0.1.0";
}

export const version = pkgVersion();
