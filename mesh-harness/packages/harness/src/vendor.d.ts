// @vscode/ripgrep ships untyped (JS vendoring the rg binary); declare the only
// member the harness uses. Attribution: THIRD_PARTY_NOTICES.md.
declare module "@vscode/ripgrep" {
  export const rgPath: string;
}
