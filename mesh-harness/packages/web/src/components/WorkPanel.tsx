/**
 * Right-hand panel for the Terminal and the shared Browser. It docks to the
 * right of the transcript, resizes horizontally, and can take the whole window
 * (the same panel, not a second copy, so the shell and page keep their state).
 * It stays mounted once opened, so hiding it keeps the scrollback alive.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { FitAddon } from "@xterm/addon-fit";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import type { BrowserSelection } from "@harness-studio/shared";
import { api } from "../lib/api";
import { errorText, useApp, type WorkPanelTab } from "../store/app";
import { Icon, type IconName } from "./icons";
import { IconButton } from "./primitives";
import { AnnotationLayer, renderAnnotated, type DrawTool, type Mark } from "./BrowserAnnotations";

const TABS: Array<{ key: WorkPanelTab; label: string; icon: IconName }> = [
  { key: "terminal", label: "Terminal", icon: "terminal" },
  { key: "browser", label: "Browser", icon: "globe" },
];

const DEFAULT_WIDTH = 560;
const MIN_WIDTH = 340;
const MAX_WIDTH = 1200;
/** Space the rail and a readable transcript keep, so the panel cannot swallow them. */
const RESERVED_WIDTH = 620;

/**
 * The panel may grow until the rest of the window still has room for the rail
 * and a readable transcript; on a small window it stops at MIN_WIDTH instead.
 */
function maxPanelWidth(): number {
  return Math.max(MIN_WIDTH, Math.min(MAX_WIDTH, window.innerWidth - RESERVED_WIDTH));
}

function clampWidth(value: number): number {
  return Math.min(maxPanelWidth(), Math.max(MIN_WIDTH, Math.round(value)));
}

export function WorkPanel() {
  const panel = useApp((s) => s.workPanel);
  const setWorkPanel = useApp((s) => s.setWorkPanel);
  const [opened, setOpened] = useState<Set<WorkPanelTab>>(new Set());
  const [shells, setShells] = useState<number[]>([1]);
  const [activeShell, setActiveShell] = useState(1);
  const [width, setWidth] = useState(() => clampWidth(DEFAULT_WIDTH));
  const [expanded, setExpanded] = useState(false);
  const drag = useRef<{ startX: number; startWidth: number } | null>(null);
  const lastTab = useRef<WorkPanelTab>("terminal");
  if (panel !== null) lastTab.current = panel;
  const tab = lastTab.current;

  useEffect(() => {
    if (panel !== null) {
      setOpened((current) => (current.has(panel) ? current : new Set(current).add(panel)));
      return;
    }
    setExpanded(false);
  }, [panel]);

  // A smaller window shrinks the panel, never the other way round.
  useEffect(() => {
    const onResize = (): void => setWidth((value) => clampWidth(value));
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  // Escape leaves full screen but keeps the panel open.
  useEffect(() => {
    if (!expanded) return;
    const onKey = (event: KeyboardEvent): void => {
      if (event.key !== "Escape") return;
      event.stopPropagation();
      setExpanded(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [expanded]);

  return (
    <div
      className={
        panel === null
          ? "hidden"
          : expanded
            ? "fixed inset-0 z-50 flex flex-col overflow-hidden bg-surface"
            : "relative flex shrink-0 flex-col overflow-hidden border-l border-line bg-surface"
      }
      style={expanded ? undefined : { width: width + "px" }}
      data-testid="work-panel"
      data-expanded={expanded ? "true" : "false"}
    >
      {!expanded && (
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize panel"
          title="Drag to resize, double-click to reset"
          className="group absolute inset-y-0 left-0 z-10 flex w-1.5 cursor-col-resize items-center justify-center hover:bg-accent/15"
          onPointerDown={(event) => {
            event.preventDefault();
            drag.current = { startX: event.clientX, startWidth: width };
            event.currentTarget.setPointerCapture(event.pointerId);
          }}
          onPointerMove={(event) => {
            const start = drag.current;
            if (start === null) return;
            const next = start.startWidth - (event.clientX - start.startX);
            setWidth(clampWidth(next));
          }}
          onPointerUp={(event) => {
            drag.current = null;
            event.currentTarget.releasePointerCapture(event.pointerId);
          }}
          onPointerCancel={() => {
            drag.current = null;
          }}
          onDoubleClick={() => setWidth(DEFAULT_WIDTH)}
          data-testid="work-panel-resize"
        >
          <span className="h-10 w-0.5 rounded-full bg-line-strong group-hover:bg-accent" />
        </div>
      )}
      <div className="flex h-9 shrink-0 items-center gap-1 border-b border-line px-1.5">
        {TABS.map((item) => (
          <button
            key={item.key}
            type="button"
            onClick={() => setWorkPanel(item.key)}
            className={
              "inline-flex h-6 items-center gap-1 rounded-sm px-1.5 font-mono text-[11px] " +
              (tab === item.key ? "bg-surface-3 text-fg" : "text-muted hover:bg-surface-2")
            }
            data-testid={"work-tab-" + item.key}
          >
            <Icon name={item.icon} size={11} />
            {item.label}
          </button>
        ))}
        {tab === "terminal" && (
          <div className="ml-2 flex items-center gap-0.5 border-l border-line pl-2">
            {shells.map((shell, index) => (
              <span
                key={shell}
                className={
                  "inline-flex h-6 items-center gap-1 rounded-sm px-1.5 font-mono text-[10px] " +
                  (shell === activeShell ? "bg-surface-2 text-fg" : "text-faint")
                }
              >
                <button type="button" onClick={() => setActiveShell(shell)} data-testid={"shell-tab-" + index}>
                  shell {index + 1}
                </button>
                {shells.length > 1 && (
                  <button
                    type="button"
                    aria-label={"Close shell " + (index + 1)}
                    className="hover:text-danger"
                    onClick={() => {
                      const rest = shells.filter((s) => s !== shell);
                      setShells(rest);
                      if (shell === activeShell) setActiveShell(rest[rest.length - 1] ?? 1);
                    }}
                  >
                    <Icon name="x" size={9} />
                  </button>
                )}
              </span>
            ))}
            <IconButton
              icon="plus"
              size={11}
              label="New shell"
              disabled={shells.length >= 6}
              onClick={() => {
                const next = Math.max(...shells) + 1;
                setShells([...shells, next]);
                setActiveShell(next);
              }}
              data-testid="shell-new"
            />
          </div>
        )}
        <div className="ml-auto flex items-center gap-0.5">
          <IconButton
            icon={expanded ? "collapse" : "expand"}
            size={12}
            label={expanded ? "Exit full screen (Esc)" : "Full screen"}
            onClick={() => setExpanded((value) => !value)}
            data-testid="work-panel-expand"
          />
          <IconButton
            icon="x"
            size={12}
            label="Hide panel"
            onClick={() => {
              setExpanded(false);
              setWorkPanel(null);
            }}
            data-testid="work-panel-close"
          />
        </div>
      </div>
      <div className="relative min-h-0 flex-1 overflow-hidden">
        {opened.has("terminal") &&
          shells.map((shell) => <TerminalView key={shell} visible={panel === "terminal" && shell === activeShell} />)}
        {opened.has("browser") && <BrowserView visible={panel === "browser"} />}
      </div>
    </div>
  );
}

function cssVar(name: string): string {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
}

function terminalTheme(): { background: string; foreground: string; cursor: string; selectionBackground: string } {
  return {
    background: cssVar("--hs-code-bg"),
    foreground: cssVar("--hs-fg"),
    cursor: cssVar("--hs-accent"),
    selectionBackground: cssVar("--hs-line-strong"),
  };
}

function TerminalView({ visible }: { visible: boolean }) {
  const host = useRef<HTMLDivElement | null>(null);
  const [generation, setGeneration] = useState(0);
  const [exited, setExited] = useState(false);
  const toastNow = useApp((s) => s.toastNow);
  const theme = useApp((s) => s.theme);
  const termRef = useRef<Terminal | null>(null);

  // Restyled in place: changing theme must not restart the shell.
  useEffect(() => {
    if (termRef.current !== null) termRef.current.options.theme = terminalTheme();
  }, [theme]);

  useEffect(() => {
    const node = host.current;
    if (node === null) return;
    let disposed = false;
    let termId: string | null = null;
    let source: EventSource | null = null;
    setExited(false);

    const term = new Terminal({
      cursorBlink: true,
      fontFamily: cssVar("--font-mono") || "monospace",
      fontSize: 12,
      scrollback: 5000,
      theme: terminalTheme(),
    });
    termRef.current = term;
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(node);
    const fitNow = (): void => {
      if (node.clientWidth > 0 && node.clientHeight > 0) fit.fit();
    };
    fitNow();

    // Keystrokes are sent in order, one request at a time.
    let pending = "";
    let sending = false;
    const flush = (): void => {
      if (sending || pending === "" || termId === null) return;
      const data = pending;
      pending = "";
      sending = true;
      api
        .terminalInput(termId, data)
        .catch(() => undefined)
        .finally(() => {
          sending = false;
          flush();
        });
    };
    const send = (data: string): void => {
      pending += data;
      flush();
    };

    api
      .createTerminal(Math.max(term.cols, 10), Math.max(term.rows, 4))
      .then((created) => {
        if (disposed) {
          void api.closeTerminal(created.id).catch(() => undefined);
          return;
        }
        termId = created.id;
        source = new EventSource("/api/terminals/" + encodeURIComponent(created.id) + "/events");
        source.addEventListener("data", (event) => {
          term.write(JSON.parse((event as MessageEvent<string>).data) as string);
        });
        source.addEventListener("exit", () => {
          term.write("\r\n\x1b[2m[process exited]\x1b[0m\r\n");
          source?.close();
          setExited(true);
        });

        if (created.pty) {
          term.onData(send);
          return;
        }
        // Plain pipes have no line editor, so the client echoes and sends whole lines.
        let line = "";
        term.onData((data) => {
          if (data === "\r") {
            term.write("\r\n");
            send(line + "\n");
            line = "";
          } else if (data === "\x7f") {
            if (line.length > 0) {
              line = line.slice(0, -1);
              term.write("\b \b");
            }
          } else if (data >= " ") {
            line += data;
            term.write(data);
          }
        });
      })
      .catch((error: unknown) => toastNow(errorText(error), "error"));

    const observer = new ResizeObserver(() => {
      fitNow();
      if (termId !== null && term.cols >= 10 && term.rows >= 4) {
        void api.terminalResize(termId, term.cols, term.rows).catch(() => undefined);
      }
    });
    observer.observe(node);

    return () => {
      disposed = true;
      observer.disconnect();
      source?.close();
      if (termId !== null) void api.closeTerminal(termId).catch(() => undefined);
      termRef.current = null;
      term.dispose();
    };
  }, [generation, toastNow]);

  return (
    <div className={"absolute inset-0 flex-col overflow-hidden " + (visible ? "flex" : "hidden")} data-testid="terminal-view">
      <div ref={host} className="min-h-0 flex-1 overflow-hidden bg-code-bg p-1" />
      {exited && (
        <button
          type="button"
          onClick={() => setGeneration((value) => value + 1)}
          className="absolute right-2 top-2 h-6 rounded-sm border border-line bg-surface-2 px-2 text-[11px] text-muted hover:text-fg"
          data-testid="terminal-restart"
        >
          Start a new shell
        </button>
      )}
    </div>
  );
}

function BrowserView({ visible }: { visible: boolean }) {
  const [address, setAddress] = useState("");
  const [isOpen, setIsOpen] = useState(false);
  const [title, setTitle] = useState("");
  const [frame, setFrame] = useState(0);
  const [size, setSize] = useState({ width: 1280, height: 800 });
  const [error, setError] = useState<string | null>(null);
  const [picking, setPicking] = useState(false);
  const [inspecting, setInspecting] = useState(false);
  const [selection, setSelection] = useState<BrowserSelection | null>(null);
  const [comment, setComment] = useState("");
  /** Drawing over the page: the tool in hand and the marks so far. The view stops following the page meanwhile. */
  const [drawTool, setDrawTool] = useState<DrawTool | null>(null);
  const [marks, setMarks] = useState<Mark[]>([]);
  const [note, setNote] = useState("");
  const [imgBox, setImgBox] = useState({ left: 0, top: 0, width: 0, height: 0 });
  const image = useRef<HTMLImageElement | null>(null);
  const drawing = drawTool !== null || marks.length > 0;
  const drawingRef = useRef(false);
  drawingRef.current = drawing;
  const editing = useRef(false);
  const commentBox = useRef<HTMLTextAreaElement | null>(null);
  const insertIntoComposer = useApp((s) => s.insertIntoComposer);

  const applyStatus = useCallback((status: Awaited<ReturnType<typeof api.browserStatus>>): void => {
    setIsOpen(status.open);
    setTitle(status.title ?? "");
    setSize({ width: status.width, height: status.height });
    if (status.url !== null && !editing.current) setAddress(status.url);
  }, []);

  // The agent drives the same page, so the view follows it while visible.
  useEffect(() => {
    if (!visible) return;
    const tick = (): void => {
      api
        .browserStatus()
        .then((status) => {
          if (drawingRef.current) return;
          applyStatus(status);
          if (status.open) setFrame((value) => value + 1);
        })
        .catch(() => undefined);
    };
    tick();
    const timer = window.setInterval(tick, 1000);
    return () => window.clearInterval(timer);
  }, [visible, applyStatus]);

  const run = (work: Promise<Awaited<ReturnType<typeof api.browserStatus>>>): void => {
    setError(null);
    work
      .then((status) => {
        applyStatus(status);
        setFrame((value) => value + 1);
      })
      .catch((failure: unknown) => setError(errorText(failure)));
  };

  const clearSelection = useCallback((): void => {
    setPicking(false);
    setSelection(null);
    setComment("");
    void api.browserClearSelection().catch(() => undefined);
  }, []);

  // A hidden panel must not leave its outline on the page the agent sees.
  useEffect(() => {
    if (!visible) clearSelection();
  }, [visible, clearSelection]);

  /* Where the screenshot sits in the surface, so the drawing layer covers exactly it. */
  const measure = useCallback((): void => {
    const node = image.current;
    if (node === null) return;
    setImgBox({ left: node.offsetLeft, top: node.offsetTop, width: node.clientWidth, height: node.clientHeight });
  }, []);
  useEffect(() => {
    const node = image.current;
    if (node === null || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, [isOpen, measure]);

  const stopDrawing = (): void => {
    setDrawTool(null);
    setMarks([]);
    setNote("");
  };

  const chooseTool = (tool: DrawTool): void => {
    if (picking || selection !== null) clearSelection();
    measure();
    setDrawTool(drawTool === tool ? null : tool);
  };

  const addDrawingToPrompt = (): void => {
    const node = image.current;
    if (node === null || marks.length === 0) return;
    renderAnnotated(node, marks, size.width, size.height)
      .then((file) => {
        insertIntoComposer(
          "Annotated screenshot of " + address + " (marked in red): " + (note.trim() === "" ? "look at what I marked and fix it." : note.trim()),
          [file],
        );
        stopDrawing();
      })
      .catch((failure: unknown) => setError(errorText(failure)));
  };

  const navigate = (): void => {
    editing.current = false;
    if (address.trim() === "") return;
    clearSelection();
    stopDrawing();
    run(api.browserNavigate(address.trim()));
  };

  const runToolbar = (action: "back" | "forward" | "reload"): void => {
    clearSelection();
    stopDrawing();
    run(api.browserAction({ action }));
  };

  /** Maps the clicked screenshot pixel back to the page's 1280×800 viewport. */
  const pickElement = (x: number, y: number): void => {
    if (inspecting) return;
    setInspecting(true);
    setError(null);
    api
      .browserSelect(x, y)
      .then((response) => {
        setSelection(response.selection);
        setPicking(false);
        setComment("");
        setFrame((value) => value + 1);
        requestAnimationFrame(() => commentBox.current?.focus());
      })
      .catch((failure: unknown) => setError(errorText(failure)))
      .finally(() => setInspecting(false));
  };

  const addSelectionToPrompt = (): void => {
    if (selection === null) return;
    const lines = [
      "Selected element in the browser:",
      "page: " + selection.url,
      "selector: " + selection.selector,
      "element: <" + selection.tag + (selection.id === null ? "" : "#" + selection.id) + ">",
    ];
    if (selection.text !== "") lines.push('text: "' + selection.text + '"');
    lines.push(
      "change: " +
        (comment.trim() === ""
          ? "Inspect this element and suggest an improvement."
          : comment.trim()),
    );
    insertIntoComposer(lines.join("\n"));
    clearSelection();
  };

  return (
    <div className={"absolute inset-0 flex-col overflow-hidden " + (visible ? "flex" : "hidden")} data-testid="browser-view">
      <div className="flex h-8 shrink-0 items-center gap-1 border-b border-line px-1.5">
        <IconButton icon="chevron-right" className="rotate-180" size={12} label="Back" disabled={!isOpen} onClick={() => runToolbar("back")} />
        <IconButton icon="chevron-right" size={12} label="Forward" disabled={!isOpen} onClick={() => runToolbar("forward")} />
        <IconButton icon="refresh" size={12} label="Reload" disabled={!isOpen} onClick={() => runToolbar("reload")} />
        <IconButton
          icon="target"
          size={12}
          label={picking ? "Cancel element selection (Esc)" : "Select an element to annotate"}
          active={picking}
          disabled={!isOpen || inspecting}
          onClick={() => {
            if (picking) {
              clearSelection();
              return;
            }
            setSelection(null);
            setComment("");
            setDrawTool(null);
            setPicking(true);
          }}
          data-testid="browser-pick"
        />
        <IconButton icon="edit" size={12} label="Pencil: draw on the page" active={drawTool === "pencil"} disabled={!isOpen} onClick={() => chooseTool("pencil")} data-testid="browser-tool-pencil" />
        <IconButton icon="square" size={12} label="Rectangle: box an area" active={drawTool === "rect"} disabled={!isOpen} onClick={() => chooseTool("rect")} data-testid="browser-tool-rect" />
        <IconButton icon="type" size={12} label="Text: add a note on the page" active={drawTool === "text"} disabled={!isOpen} onClick={() => chooseTool("text")} data-testid="browser-tool-text" />
        {drawing && <IconButton icon="x" size={12} label="Stop drawing and clear the marks" onClick={stopDrawing} data-testid="browser-tool-close" />}
        <input
          value={address}
          onChange={(event) => {
            editing.current = true;
            setAddress(event.target.value);
          }}
          onKeyDown={(event) => {
            if (event.key === "Enter") navigate();
          }}
          onBlur={() => {
            editing.current = false;
          }}
          placeholder="Enter a URL"
          className="h-6 min-w-0 flex-1 rounded-sm border border-line bg-surface-2 px-1.5 font-mono text-[11px] text-fg outline-none focus:border-accent"
          data-testid="browser-address"
          aria-label="Address"
        />
        {title !== "" && <span className="hidden max-w-[240px] truncate font-mono text-[10px] text-faint md:inline">{title}</span>}
      </div>
      {error !== null && (
        <div className="shrink-0 border-b border-line px-2 py-1 font-mono text-[10px] text-danger" data-testid="browser-error">
          {error}
        </div>
      )}
      <div
        className="relative flex min-h-0 flex-1 items-center justify-center overflow-hidden bg-canvas p-1 outline-none focus:ring-1 focus:ring-accent/50"
        tabIndex={0}
        data-testid="browser-surface"
        onWheel={(event) => {
          if (isOpen && !drawing) run(api.browserAction({ action: "scroll", deltaY: event.deltaY }));
        }}
        onKeyDown={(event) => {
          if (event.key === "Escape" && (picking || selection !== null)) {
            event.preventDefault();
            clearSelection();
            return;
          }
          if (drawing) {
            if (event.key === "Escape") stopDrawing();
            if ((event.ctrlKey || event.metaKey) && event.key === "z") setMarks((all) => all.slice(0, -1));
            return;
          }
          if (!isOpen || event.ctrlKey || event.metaKey) return;
          event.preventDefault();
          if (event.key.length === 1) run(api.browserAction({ action: "type", text: event.key }));
          else run(api.browserAction({ action: "press", key: event.key }));
        }}
      >
        {isOpen ? (
          <img
            ref={image}
            onLoad={measure}
            src={"/api/browser/screenshot?f=" + frame}
            alt={title !== "" ? "Page: " + title : "Browser page"}
            draggable={false}
            className={
              "max-h-full max-w-full object-contain " +
              (picking ? "cursor-crosshair" : "cursor-pointer")
            }
            data-testid="browser-frame"
            onClick={(event) => {
              const box = event.currentTarget.getBoundingClientRect();
              const x = Math.round(((event.clientX - box.left) / box.width) * size.width);
              const y = Math.round(((event.clientY - box.top) / box.height) * size.height);
              if (picking) pickElement(x, y);
              else run(api.browserAction({ action: "click", x, y }));
            }}
          />
        ) : (
          <div className="self-center px-4 text-center text-[11px] leading-5 text-faint">
            Enter a URL above. The agent uses this same browser, and you can watch and take over at any time.
          </div>
        )}

        {isOpen && drawTool !== null && imgBox.width > 0 && (
          <div className="absolute z-10" style={{ left: imgBox.left, top: imgBox.top, width: imgBox.width, height: imgBox.height }}>
            <AnnotationLayer width={size.width} height={size.height} tool={drawTool} marks={marks} onAdd={(mark) => setMarks((all) => [...all, mark])} />
          </div>
        )}
        {isOpen && drawTool === null && marks.length > 0 && imgBox.width > 0 && (
          <div className="pointer-events-none absolute z-10" style={{ left: imgBox.left, top: imgBox.top, width: imgBox.width, height: imgBox.height }}>
            <AnnotationLayer width={size.width} height={size.height} tool="pencil" marks={marks} onAdd={() => undefined} />
          </div>
        )}

        {marks.length > 0 && (
          <div className="absolute inset-x-2 bottom-2 z-20 rounded-md border border-danger/50 bg-surface p-2 shadow-lg" data-testid="browser-drawing-card">
            <textarea
              value={note}
              onChange={(event) => setNote(event.target.value)}
              onKeyDown={(event) => {
                event.stopPropagation();
                if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
                  event.preventDefault();
                  addDrawingToPrompt();
                }
              }}
              placeholder="What should change? (Ctrl+Enter to add the marked-up screenshot)"
              rows={2}
              className="hs-scroll block w-full resize-none rounded-sm border border-line bg-surface-2 px-1.5 py-1 text-[11px] leading-4 text-fg outline-none focus:border-accent"
              data-testid="browser-drawing-note"
              aria-label="What should change in the marked areas"
            />
            <div className="mt-1 flex items-center gap-1">
              <span className="flex-1 font-mono text-[10px] text-faint">{marks.length} mark{marks.length === 1 ? "" : "s"}</span>
              <button type="button" onClick={() => setMarks((all) => all.slice(0, -1))} className="rounded-sm border border-line bg-surface-2 px-2 py-0.5 font-mono text-[11px] text-muted hover:text-fg" data-testid="browser-drawing-undo">
                Undo
              </button>
              <button type="button" onClick={stopDrawing} className="rounded-sm border border-line bg-surface-2 px-2 py-0.5 font-mono text-[11px] text-muted hover:text-fg" data-testid="browser-drawing-clear">
                Clear
              </button>
              <button type="button" onClick={addDrawingToPrompt} className="rounded-sm border border-accent/50 bg-accent px-2 py-0.5 font-mono text-[11px] font-medium text-accent-fg hover:opacity-90" data-testid="browser-drawing-add">
                Add to prompt
              </button>
            </div>
          </div>
        )}

        {picking && (
          <div
            className="pointer-events-none absolute left-1/2 top-2 z-20 -translate-x-1/2 rounded-sm border border-accent/50 bg-surface px-2 py-1 font-mono text-[10px] text-accent shadow-lg"
            data-testid="browser-pick-hint"
          >
            {inspecting ? "Inspecting…" : "Click an element on the page to annotate it"}
          </div>
        )}

        {selection !== null && (
          <div
            className="absolute inset-x-2 bottom-2 z-20 rounded-md border border-accent/50 bg-surface p-2 shadow-lg"
            data-testid="browser-selection-card"
          >
            <div className="flex items-center gap-1">
              <Icon name="target" size={11} className="shrink-0 text-accent" />
              <span
                className="min-w-0 flex-1 truncate font-mono text-[11px] text-fg"
                title={selection.selector}
                data-testid="browser-selection-selector"
              >
                {selection.selector}
              </span>
              <span className="shrink-0 font-mono text-[10px] text-faint">&lt;{selection.tag}&gt;</span>
              <button
                type="button"
                onClick={clearSelection}
                className="shrink-0 text-faint hover:text-fg"
                aria-label="Clear selection"
                data-testid="browser-selection-close"
              >
                <Icon name="x" size={10} />
              </button>
            </div>
            <div className="mt-0.5 truncate font-mono text-[10px] text-faint" title={selection.text}>
              {selection.text !== "" ? selection.text : selection.html}
            </div>
            <textarea
              ref={commentBox}
              value={comment}
              onChange={(event) => setComment(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
                  event.preventDefault();
                  addSelectionToPrompt();
                }
                if (event.key === "Escape") {
                  event.preventDefault();
                  clearSelection();
                }
              }}
              placeholder="What should change here? (Ctrl+Enter to add)"
              rows={2}
              className="hs-scroll mt-1 block w-full resize-none rounded-sm border border-line bg-surface-2 px-1.5 py-1 text-[11px] leading-4 text-fg outline-none focus:border-accent"
              data-testid="browser-comment"
              aria-label="Comment on the selected element"
            />
            <div className="mt-1 flex items-center justify-end gap-1">
              <button
                type="button"
                onClick={clearSelection}
                className="rounded-sm border border-line bg-surface-2 px-2 py-0.5 font-mono text-[11px] text-muted hover:text-fg"
                data-testid="browser-selection-cancel"
              >
                Cancel
              </button>
              <button
                type="button"
                onClick={addSelectionToPrompt}
                className="rounded-sm border border-accent/50 bg-accent px-2 py-0.5 font-mono text-[11px] font-medium text-accent-fg hover:opacity-90"
                data-testid="browser-selection-add"
              >
                Add to prompt
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
