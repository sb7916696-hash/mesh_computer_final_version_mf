/**
 * Application-level state: providers, catalog, workspace, session list, shell
 * chrome and transient toasts. Session contents live in `store/session.ts`.
 */
import { create } from "zustand";
import type {
  CatalogResponse,
  HealthResponse,
  McpListResponse,
  ProviderListResponse,
  SessionListResponse,
  WorkspaceGetResponse,
} from "@harness-studio/shared";
import type { WorkspaceTrustResponse } from "@harness-studio/shared";
import { api, ApiError } from "../lib/api";

export type ProviderView = ProviderListResponse["providers"][number];
export type SessionSummary = SessionListResponse["sessions"][number];
export type WorkspaceView = WorkspaceGetResponse;
export type CatalogView = CatalogResponse;
export type McpServerView = McpListResponse["servers"][number];
export type HealthView = HealthResponse;
export type Theme = "dark" | "light";
export type Density = "compact" | "comfortable";
export type ToastTone = "info" | "warn" | "error";

export interface Toast {
  id: number;
  text: string;
  tone: ToastTone;
}

/** Text another panel (for example the Browser) wants appended to the composer. */
export interface ComposerInsert {
  id: number;
  text: string;
  /** Images to attach with it, such as a marked-up browser screenshot. */
  files?: File[];
}

export type WorkPanelTab = "terminal" | "browser";

const TRUST_DISMISSED_KEY = "vel.trust-dismissed";

function trustDismissed(fingerprint: string | null): boolean {
  if (fingerprint === null) return false;
  try {
    return localStorage.getItem(TRUST_DISMISSED_KEY + "." + fingerprint) !== null;
  } catch {
    return false;
  }
}

function rememberTrustDismissed(fingerprint: string | null): void {
  if (fingerprint === null) return;
  try {
    localStorage.setItem(TRUST_DISMISSED_KEY + "." + fingerprint, "1");
  } catch {
    /* the prompt simply returns next time */
  }
}

const THEME_KEY = "hs.theme";
const DENSITY_KEY = "hs.density";

let toastSeq = 0;
let composerSeq = 0;
let toastTimer: ReturnType<typeof setTimeout> | null = null;

export function errorText(error: unknown): string {
  if (error instanceof ApiError) return error.message;
  return error instanceof Error ? error.message : String(error);
}

/** One the user has set up wins, then one running locally, then Anthropic, whose models are always listed. */
export function pickDefaultProvider(providers: ProviderView[]): ProviderView | null {
  const withModels = providers.filter((p) => p.models.some((m) => !m.id.endsWith("/*")));
  return (
    withModels.find((p) => p.keyHint !== null && p.status === "connected") ??
    withModels.find((p) => p.status === "connected") ??
    withModels.find((p) => p.id === "anthropic") ??
    withModels[0] ??
    null
  );
}

/** The provider's first free model when it lists any, so a new key works without credits. */
export function pickDefaultModel(provider: ProviderView): string | null {
  const usable = provider.models.filter((m) => !m.id.endsWith("/*") && m.supportsTools !== false);
  const free = usable.find((m) => /\(free\)\s*$/i.test(m.displayName ?? ""));
  return free?.id ?? usable[0]?.id ?? provider.models[0]?.id ?? null;
}

export function hashSessionId(): string | null {
  const match = /^#\/s\/([^/?#]+)/.exec(window.location.hash);
  return match?.[1] === undefined ? null : decodeURIComponent(match[1]);
}

function writeHash(id: string | null): void {
  const next = id === null ? "#/" : "#/s/" + encodeURIComponent(id);
  if (window.location.hash === next) return;
  try {
    window.history.replaceState(null, "", next);
  } catch {
    window.location.hash = next;
  }
}

function applyTheme(theme: Theme): void {
  document.documentElement.dataset.theme = theme;
}

function applyDensity(density: Density): void {
  document.documentElement.dataset.density = density;
}

interface AppState {
  booted: boolean;
  bootError: string | null;
  health: HealthView | null;
  providers: ProviderView[];
  catalog: CatalogView | null;
  workspace: WorkspaceView | null;
  mcpServers: McpServerView[];
  sessions: SessionSummary[];
  activeSessionId: string | null;
  theme: Theme;
  density: Density;
  railOpen: boolean;
  inspectorOpen: boolean;
  settingsOpen: boolean;
  workspaceDialogOpen: boolean;
  modelPickerOpen: boolean;
  workPanel: WorkPanelTab | null;
  toast: Toast | null;
  composerInsert: ComposerInsert | null;
  trust: WorkspaceTrustResponse | null;
  trustDialogOpen: boolean;

  setWorkPanel: (tab: WorkPanelTab | null) => void;
  insertIntoComposer: (text: string, files?: File[]) => void;
  clearComposerInsert: () => void;
  refreshTrust: () => Promise<void>;
  setTrustDialogOpen: (open: boolean) => void;
  grantTrust: () => Promise<void>;
  revokeTrust: () => Promise<void>;
  /** "Keep restricted": remembered for these exact settings, on this browser. */
  dismissTrust: () => void;
  init: () => Promise<void>;
  refreshSessions: () => Promise<void>;
  refreshWorkspace: () => Promise<void>;
  refreshProviders: () => Promise<void>;
  refreshMcp: () => Promise<void>;
  selectSession: (id: string | null) => void;
  /** With a name, the session runs in a new git worktree on its own branch. */
  newSession: (worktree?: string) => Promise<void>;
  deleteSession: (id: string) => Promise<void>;
  /** "missing" means the folder doesn't exist and `create` wasn't set. */
  switchWorkspace: (path: string, create?: boolean) => Promise<"ok" | "missing" | "failed">;
  setTheme: (theme: Theme) => void;
  toggleTheme: () => void;
  setDensity: (density: Density) => void;
  toggleRail: () => void;
  toggleInspector: () => void;
  setSettingsOpen: (open: boolean) => void;
  setWorkspaceDialogOpen: (open: boolean) => void;
  setModelPickerOpen: (open: boolean) => void;
  toastNow: (text: string, tone?: ToastTone) => void;
  dismissToast: () => void;
}

export const useApp = create<AppState>()((set, get) => ({
  booted: false,
  bootError: null,
  health: null,
  providers: [],
  catalog: null,
  workspace: null,
  mcpServers: [],
  sessions: [],
  activeSessionId: null,
  theme: "dark",
  density: "compact",
  railOpen: true,
  inspectorOpen: true,
  settingsOpen: false,
  workspaceDialogOpen: false,
  modelPickerOpen: false,
  workPanel: null,
  toast: null,
  composerInsert: null,
  trust: null,
  trustDialogOpen: false,

  setWorkPanel(tab) {
    set({ workPanel: tab });
  },

  insertIntoComposer(text, files) {
    const value = text.trim();
    if (value === "" && (files === undefined || files.length === 0)) return;
    set({ composerInsert: { id: ++composerSeq, text: value, ...(files !== undefined && files.length > 0 ? { files } : {}) } });
  },

  clearComposerInsert() {
    set({ composerInsert: null });
  },

  async refreshTrust() {
    try {
      const trust = await api.workspaceTrust();
      const needsDecision = trust.state === "untrusted" || trust.state === "changed";
      set({ trust, trustDialogOpen: needsDecision && !trustDismissed(trust.fingerprint) });
    } catch (error) {
      get().toastNow(errorText(error), "error");
    }
  },

  setTrustDialogOpen(open) {
    set({ trustDialogOpen: open });
  },

  async grantTrust() {
    const fingerprint = get().trust?.fingerprint;
    if (fingerprint == null) return;
    try {
      const trust = await api.trustWorkspace(fingerprint);
      set({ trust, trustDialogOpen: false });
      get().toastNow("Folder trusted", "info");
      await Promise.all([get().refreshProviders(), get().refreshMcp()]);
    } catch (error) {
      // The files changed after they were shown: show the new contents instead.
      get().toastNow(errorText(error), "error");
      await get().refreshTrust();
    }
  },

  async revokeTrust() {
    try {
      const trust = await api.revokeWorkspaceTrust();
      rememberTrustDismissed(trust.fingerprint);
      set({ trust, trustDialogOpen: false });
      get().toastNow("Folder no longer trusted", "info");
      await Promise.all([get().refreshProviders(), get().refreshMcp()]);
    } catch (error) {
      get().toastNow(errorText(error), "error");
    }
  },

  dismissTrust() {
    rememberTrustDismissed(get().trust?.fingerprint ?? null);
    set({ trustDialogOpen: false });
  },

  async init() {
    const storedTheme = localStorage.getItem(THEME_KEY);
    const theme: Theme = storedTheme === "light" ? "light" : "dark";
    const storedDensity = localStorage.getItem(DENSITY_KEY);
    const density: Density = storedDensity === "comfortable" ? "comfortable" : "compact";
    applyTheme(theme);
    applyDensity(density);
    set({ theme, density });

    try {
      const [health, providers, catalog, workspace, mcp] = await Promise.all([
        api.health(),
        api.providers(),
        api.catalog(),
        api.workspace(),
        api.mcp(),
      ]);
      set({
        health,
        providers: providers.providers,
        catalog,
        workspace,
        mcpServers: mcp.servers,
        booted: true,
        bootError: null,
      });
    } catch (error) {
      set({ bootError: errorText(error), booted: false });
      return;
    }

    await get().refreshTrust();
    await get().refreshSessions();

    const fromHash = hashSessionId();
    const sessions = get().sessions;
    let active = fromHash !== null && sessions.some((s) => s.id === fromHash)
      ? fromHash
      : sessions[0]?.id ?? null;

    if (active === null) {
      try {
        const provider = pickDefaultProvider(get().providers);
        const modelId = provider !== null ? pickDefaultModel(provider) : null;
        const created = await api.createSession({
          workspacePath: get().workspace?.path ?? "",
          ...(provider !== null ? { providerId: provider.id } : {}),
          ...(modelId !== null ? { modelId } : {}),
        });
        await get().refreshSessions();
        active = created.id;
      } catch (error) {
        set({ bootError: errorText(error) });
        return;
      }
    }

    get().selectSession(active);
  },

  async refreshSessions() {
    try {
      const response = await api.sessions();
      const sessions = [...response.sessions].sort((a, b) => b.updatedAt - a.updatedAt);
      set({ sessions });
    } catch (error) {
      set({ toast: { id: ++toastSeq, text: errorText(error), tone: "error" } });
    }
  },

  async refreshWorkspace() {
    try {
      set({ workspace: await api.workspace() });
    } catch (error) {
      get().toastNow(errorText(error), "error");
    }
  },

  async refreshProviders() {
    try {
      const response = await api.providers();
      set({ providers: response.providers });
    } catch (error) {
      get().toastNow(errorText(error), "error");
    }
  },

  async refreshMcp() {
    try {
      const response = await api.mcp();
      set({ mcpServers: response.servers });
    } catch (error) {
      get().toastNow(errorText(error), "error");
    }
  },

  selectSession(id) {
    set({ activeSessionId: id });
    writeHash(id);
  },

  async newSession(worktree) {
    const workspace = get().workspace;
    if (workspace === null) return;
    const provider = pickDefaultProvider(get().providers);
    const modelId = provider !== null ? pickDefaultModel(provider) : null;
    // Settings may have changed since the last check, e.g. after a `git pull`.
    void get().refreshTrust();
    try {
      const created = await api.createSession({
        workspacePath: workspace.path,
        ...(provider !== null ? { providerId: provider.id } : {}),
        ...(modelId !== null ? { modelId } : {}),
        ...(worktree !== undefined ? { worktree } : {}),
      });
      await get().refreshSessions();
      get().selectSession(created.id);
    } catch (error) {
      get().toastNow(errorText(error), "error");
    }
  },

  async deleteSession(id) {
    try {
      await api.deleteSession(id);
      const remaining = get().sessions.filter((s) => s.id !== id);
      set({ sessions: remaining });
      if (get().activeSessionId === id) {
        const next = remaining[0]?.id ?? null;
        get().selectSession(next);
        if (next === null) await get().newSession();
      }
      await get().refreshSessions();
    } catch (error) {
      get().toastNow(errorText(error), "error");
    }
  },

  async switchWorkspace(path, create = false) {
    try {
      const workspace = await api.setWorkspace(path, create);
      set({ workspace, workspaceDialogOpen: false, sessions: [], activeSessionId: null });
      await Promise.all([get().refreshTrust(), get().refreshProviders(), get().refreshMcp()]);
      await get().refreshSessions();
      const first = get().sessions[0]?.id ?? null;
      if (first !== null) get().selectSession(first);
      else await get().newSession();
      get().toastNow("Now working in " + workspace.path, "info");
      return "ok";
    } catch (error) {
      if (error instanceof ApiError && error.code === "workspace.not_found") return "missing";
      get().toastNow(errorText(error), "error");
      return "failed";
    }
  },

  setTheme(theme) {
    localStorage.setItem(THEME_KEY, theme);
    applyTheme(theme);
    set({ theme });
  },

  toggleTheme() {
    get().setTheme(get().theme === "dark" ? "light" : "dark");
  },

  setDensity(density) {
    localStorage.setItem(DENSITY_KEY, density);
    applyDensity(density);
    set({ density });
  },

  toggleRail: () => set((s) => ({ railOpen: !s.railOpen })),
  // The right column holds one thing at a time: the terminal/browser panel or
  // the todo/file inspector. This button always brings the inspector forward.
  toggleInspector: () =>
    set((s) =>
      s.workPanel !== null ? { workPanel: null, inspectorOpen: true } : { inspectorOpen: !s.inspectorOpen },
    ),
  setSettingsOpen: (open) => set({ settingsOpen: open }),
  setWorkspaceDialogOpen: (open) => set({ workspaceDialogOpen: open }),
  setModelPickerOpen: (open) => set({ modelPickerOpen: open }),

  toastNow(text, tone = "info") {
    const toast: Toast = { id: ++toastSeq, text, tone };
    set({ toast });
    if (toastTimer !== null) clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      if (get().toast?.id === toast.id) set({ toast: null });
    }, 4_500);
  },

  dismissToast() {
    if (toastTimer !== null) clearTimeout(toastTimer);
    toastTimer = null;
    set({ toast: null });
  },
}));
