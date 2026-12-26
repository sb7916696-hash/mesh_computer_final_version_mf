/**
 * THE-VEL shell: rail · header · stream · inspector, with the composer
 * docked at the bottom and overlays for model/workspace/settings (master §11).
 */
import { Suspense, lazy, useEffect, useState } from "react";
import { SessionRail } from "../components/SessionRail";
import { Header } from "../components/Header";
import { SessionStream } from "../components/SessionStream";
import { Composer } from "../components/Composer";
import { Inspector } from "../components/Inspector";
import { ActivityBar } from "../components/ActivityBar";
import { ApprovalStack } from "../components/ApprovalStack";
import { ModelPicker } from "../components/ModelPicker";
import { SettingsDrawer } from "../components/SettingsDrawer";
import { TrustDialog } from "../components/TrustDialog";
import { WorkspaceDialog } from "../components/WorkspaceDialog";
import { Toast } from "../components/Toast";
import { StatusLine } from "../components/FeatureSections";
import { ChatStatusLine } from "../components/ChatStatusLine";
import { Icon } from "../components/icons";
import { api } from "../lib/api";
import { actionFor, setShortcuts } from "../lib/keybindings";
import { commandRunning } from "../lib/parts";
import { useApp } from "../store/app";
import { useSession } from "../store/session";

const WorkPanel = lazy(() => import("../components/WorkPanel").then((m) => ({ default: m.WorkPanel })));

export function App() {
  const booted = useApp((s) => s.booted);
  const bootError = useApp((s) => s.bootError);
  const init = useApp((s) => s.init);
  const activeSessionId = useApp((s) => s.activeSessionId);
  const railOpen = useApp((s) => s.railOpen);
  const inspectorOpen = useApp((s) => s.inspectorOpen);
  const mode = useSession((s) => s.detail?.mode);
  const workPanel = useApp((s) => s.workPanel);
  // Loaded on first open: the terminal library is the bulk of the bundle.
  const [workPanelUsed, setWorkPanelUsed] = useState(false);
  useEffect(() => {
    if (workPanel !== null) setWorkPanelUsed(true);
  }, [workPanel]);

  useEffect(() => {
    void init();
  }, [init]);

  useEffect(() => {
    if (activeSessionId === null) {
      useSession.getState().unload();
      return;
    }
    void useSession.getState().load(activeSessionId);
  }, [activeSessionId]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent): void => {
      const session = useSession.getState();
      const action = actionFor(event, commandRunning(session.parts));
      if (action === null) return;
      event.preventDefault();
      const app = useApp.getState();
      switch (action) {
        case "newSession":
          void app.newSession();
          break;
        case "toggleRail":
          app.toggleRail();
          break;
        case "toggleInspector":
          app.toggleInspector();
          break;
        case "modelPicker":
          app.setModelPickerOpen(!app.modelPickerOpen);
          break;
        case "settings":
          app.setSettingsOpen(true);
          break;
        case "terminal":
          app.setWorkPanel(app.workPanel === "terminal" ? null : "terminal");
          break;
        case "backgroundCommand":
          void session.moveToBackground();
          break;
        case "sendNow":
          // In the composer, it handles this itself and takes the draft along.
          void session.sendQueuedNow();
          break;
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  useEffect(() => {
    api
      .userSettings()
      .then((res) => setShortcuts(res.settings.keybindings))
      .catch(() => undefined); // the defaults stand in
  }, []);

  if (bootError !== null) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-2 p-6 text-center">
        <Icon name="alert" size={20} />
        <div className="text-[13px] text-danger">The harness server is unreachable.</div>
        <div className="max-w-md font-mono text-[11px] text-faint">{bootError}</div>
        <button
          type="button"
          onClick={() => void init()}
          className="mt-1 rounded-sm border border-line bg-surface-2 px-2 py-1 text-[11px] text-muted hover:text-fg"
          data-testid="boot-retry"
        >
          Retry
        </button>
      </div>
    );
  }

  if (!booted) {
    return (
      <div className="flex h-full items-center justify-center">
        <div className="font-mono text-[11px] text-faint">connecting to harness…</div>
      </div>
    );
  }

  return (
    <div className="flex h-full w-full overflow-hidden bg-canvas text-fg" data-testid="app-shell">
      {railOpen && <SessionRail />}

      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
        <Header />
        <div className="flex min-h-0 flex-1 overflow-hidden">
          <main className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
            {mode === "bypass" && (
              <div
                data-testid="bypass-banner"
                role="alert"
                className="flex items-center gap-2 border-b border-danger/60 bg-danger/15 px-3 py-1.5 font-mono text-[11px] text-danger"
              >
                <Icon name="alert" size={12} />
                <span className="font-semibold uppercase tracking-wider">Bypass mode</span>
                <span className="text-danger/90">
                  permission prompts are disabled for this session — every tool call runs without asking
                </span>
              </div>
            )}
            {activeSessionId === null ? (
              <div className="flex flex-1 items-center justify-center font-mono text-[11px] text-faint">
                no session selected
              </div>
            ) : (
              <>
                <SessionStream />
                <ApprovalStack />
                <ActivityBar />
                <StatusLine />
                <ChatStatusLine />
                <Composer />
              </>
            )}
          </main>
          {workPanelUsed && (
            <Suspense fallback={null}>
              <WorkPanel />
            </Suspense>
          )}
          {inspectorOpen && workPanel === null && <Inspector />}
        </div>
      </div>

      <ModelPicker />
      <SettingsDrawer />
      <WorkspaceDialog />
      <TrustDialog />
      <Toast />
    </div>
  );
}
