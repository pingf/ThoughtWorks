import { Badge, Button, ConfirmDialog, Input, ProgressBar, Textarea } from "dishui/core";
import { useCallback, useEffect, useRef, useState } from "react";
import { bridge, postControl, setTheme } from "./bridge";
import type { GuideBox, GuideState } from "./GuideLayer";
import { LiveView } from "./LiveView";
import { t } from "./messages";
import styles from "./panel.module.css";

type Lock = "idle" | "locked" | "takenOver";
type License = { valid: boolean; error?: string; expiresAt?: string };
type Download = { stage: string; received?: number; total?: number; error?: string };
type Pending = { resolve: () => void; reject: (error: Error) => void };
type DestructiveAction = "forceUnlock" | "clearProfile";
type ChoiceOption = { value: string; label: string; selector?: string; xpath?: string };
type StepParam = {
  key: string;
  stepIndex: number;
  label: string;
  control: "text" | "password" | "checkbox" | "select" | "multiselect" | "radio" | "choice" | string;
  defaultValue: string | boolean | string[];
  options?: ChoiceOption[];
};
type RecordingState = { recording: boolean; stepCount: number; pauseMs: number; steps: string[]; params?: StepParam[] };
type RecordingSummary = {
  id: string;
  name: string;
  fileName: string;
  path: string;
  stepCount: number;
  pauseMs: number;
  createdAt: string;
  params?: StepParam[];
};
type ReplayState = {
  state: "running" | "done" | "stopped" | "error";
  id: string;
  name: string;
  current: number;
  total: number;
  stepLabel?: string;
  error?: string;
};

function triggerScriptDownload(fileName: string, content: string) {
  try {
    const blob = new Blob([content], { type: "text/javascript;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = fileName.endsWith(".wry.js") ? fileName : `${fileName}.wry.js`;
    document.body.appendChild(link);
    link.click();
    link.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  } catch {
    /* ignore download errors in headless test environments */
  }
}

function lockState(value: string): Lock | undefined {
  switch (value.toLowerCase().replaceAll("_", "").replaceAll("-", "")) {
    case "idle":
      return "idle";
    case "agentlocked":
      return "locked";
    case "takenover":
      return "takenOver";
    default:
      return undefined;
  }
}

export function App() {
  const [license, setLicense] = useState<License>();
  const [verifying, setVerifying] = useState(false);
  const [licenseTimeout, setLicenseTimeout] = useState(false);
  const [lock, setLock] = useState<Lock>();
  const [holder, setHolder] = useState("");
  const [location, setLocation] = useState("");
  const [guide, setGuide] = useState<GuideState>();
  const [download, setDownload] = useState<Download>();
  const [error, setError] = useState("");
  const [confirmation, setConfirmation] = useState<DestructiveAction>();
  const [recording, setRecording] = useState<RecordingState>({
    recording: false,
    stepCount: 0,
    pauseMs: 900,
    steps: [],
  });
  const [recordings, setRecordings] = useState<RecordingSummary[]>([]);
  const [replay, setReplay] = useState<ReplayState | null>(null);
  const [scriptsOpen, setScriptsOpen] = useState(false);
  const [scriptName, setScriptName] = useState("");
  const [pauseMs, setPauseMs] = useState(900);
  const [expandedScriptId, setExpandedScriptId] = useState<string | null>(null);
  const [scriptOverrides, setScriptOverrides] = useState<Record<string, Record<string, string | boolean | string[]>>>({});
  const importFileRef = useRef<HTMLInputElement>(null);
  const nextId = useRef(0);
  const guideSeq = useRef(0);
  const locationRef = useRef("");
  const [viewId] = useState(() => crypto.getRandomValues(new Uint32Array(4)).join("-"));
  const pending = useRef(new Map<string, Pending>());

  useEffect(() => {
    setTheme(bridge?.theme);
    const untheme = bridge?.onThemeChange?.(setTheme);
    const requests = pending.current;
    const unlisten = bridge?.onMessage((text) => {
      let message;
      try {
        message = JSON.parse(text);
      } catch {
        return;
      }
      switch (message?.type) {
        case "license":
          if (message.viewId !== viewId || typeof message.valid !== "boolean") break;
          setLicense(message);
          setVerifying(false);
          setLicenseTimeout(false);
          if (!message.valid) {
            setLock(undefined);
            setConfirmation(undefined);
          }
          break;
        case "lock": {
          if (typeof message.state !== "string") break;
          const nextLock = lockState(message.state);
          setLock(nextLock);
          setHolder(typeof message.holder === "string" ? message.holder : "");
          if (nextLock !== "locked") {
            setGuide(undefined);
          }
          break;
        }
        case "location":
          if (typeof message.url === "string") {
            const changed = locationRef.current !== "" && locationRef.current !== message.url;
            locationRef.current = message.url;
            setLocation(message.url);
            if (changed) {
              const nextSeq = ++guideSeq.current;
              setGuide((prev) =>
                prev
                  ? {
                      ...prev,
                      seq: nextSeq,
                      clearHighlightSeq: nextSeq,
                      box: undefined,
                      label: undefined,
                      text: undefined,
                      selectable: false,
                    }
                  : prev,
              );
            }
          }
          break;
        case "cursor": {
          if (!Number.isFinite(message.x) || !Number.isFinite(message.y)) break;
          const rawBox = message.box;
          const box: GuideBox | undefined =
            rawBox &&
            Number.isFinite(rawBox.x) &&
            Number.isFinite(rawBox.y) &&
            Number.isFinite(rawBox.width) &&
            Number.isFinite(rawBox.height)
              ? { x: rawBox.x, y: rawBox.y, width: rawBox.width, height: rawBox.height }
              : undefined;
          setGuide({
            seq: ++guideSeq.current,
            x: message.x,
            y: message.y,
            action: typeof message.action === "string" ? message.action : undefined,
            phase: message.phase === "thinking" ? "thinking" : message.phase === "resting" ? "resting" : "active",
            box,
            label: typeof message.label === "string" ? message.label : undefined,
            tag: typeof message.tag === "string" ? message.tag : undefined,
            text: typeof message.text === "string" ? message.text : undefined,
            selectable: message.selectable === true,
            durationMs: Number.isFinite(message.durationMs) ? message.durationMs : undefined,
          });
          break;
        }
        case "guide": {
          const action = typeof message.action === "string" ? message.action : undefined;
          const phase =
            message.phase === "thinking" ? "thinking" : message.phase === "resting" ? "resting" : undefined;
          const hardClearsHighlight =
            message.clearHighlight === true ||
            (message.clearBox === true && action !== "snapshot" && action !== "locate") ||
            (action !== undefined && (action === "navigate" || action === "scroll" || action === "tabs"));
          const clearsBox =
            hardClearsHighlight ||
            message.clearBox === true ||
            phase === "thinking" ||
            (action !== undefined &&
              (action === "snapshot" || action === "locate" || action === "press" || action === "thinking"));
          const nextSeq = ++guideSeq.current;
          setGuide((prev) => ({
            ...(prev ?? { seq: 0 }),
            seq: nextSeq,
            clearHighlightSeq: hardClearsHighlight ? nextSeq : prev?.clearHighlightSeq,
            action: action ?? prev?.action,
            phase: phase ?? prev?.phase ?? "active",
            box: clearsBox ? undefined : prev?.box,
            label:
              typeof message.label === "string"
                ? message.label
                : clearsBox
                  ? undefined
                  : prev?.label,
            text:
              typeof message.text === "string"
                ? message.text
                : clearsBox
                  ? undefined
                  : prev?.text,
            dx: Number.isFinite(message.dx) ? message.dx : undefined,
            dy: Number.isFinite(message.dy) ? message.dy : undefined,
            selectable: clearsBox ? false : prev?.selectable,
          }));
          break;
        }
        case "download":
          if (typeof message.stage === "string") setDownload(message.stage === "done" ? undefined : message);
          break;
        case "recording":
          setRecording({
            recording: message.recording === true,
            stepCount: Number.isFinite(message.stepCount) ? message.stepCount : 0,
            pauseMs: Number.isFinite(message.pauseMs) ? message.pauseMs : 900,
            steps: Array.isArray(message.steps)
              ? message.steps.filter((s: unknown): s is string => typeof s === "string")
              : [],
          });
          break;
        case "recordings":
          if (Array.isArray(message.items)) {
            setRecordings(message.items as RecordingSummary[]);
          }
          break;
        case "recordingExport":
          if (typeof message.script === "string") {
            triggerScriptDownload(
              typeof message.fileName === "string" ? message.fileName : "recording.wry.js",
              message.script,
            );
          }
          break;
        case "replay":
          if (typeof message.state === "string") {
            const nextReplay: ReplayState = {
              state: message.state as ReplayState["state"],
              id: typeof message.id === "string" ? message.id : "",
              name: typeof message.name === "string" ? message.name : "",
              current: Number.isFinite(message.current) ? message.current : 0,
              total: Number.isFinite(message.total) ? message.total : 0,
              stepLabel: typeof message.stepLabel === "string" ? message.stepLabel : undefined,
              error: typeof message.error === "string" ? message.error : undefined,
            };
            if (nextReplay.state === "running") {
              setReplay(nextReplay);
            } else {
              setReplay(null);
              if (nextReplay.state === "error" && nextReplay.error) {
                setError(nextReplay.error);
              }
            }
          }
          break;
        case "controlResult": {
          const request = requests.get(message.requestId);
          if (typeof message.error === "string") request?.reject(new Error(message.error));
          else request?.resolve();
          break;
        }
        case "error":
          if (message.code === "LICENSE_REQUIRED") setLicense({ valid: false, error: message.code });
          else if (typeof message.message === "string") setError(message.message);
          break;
      }
    });
    bridge?.postMessage(JSON.stringify({ type: "licenseStatus", viewId }));
    return () => {
      untheme?.();
      unlisten?.();
      for (const request of requests.values()) request.reject(new Error(t.disconnected));
    };
  }, [viewId]);

  useEffect(() => {
    if (!bridge || (!verifying && license)) return;
    const timer = window.setTimeout(() => {
      setVerifying(false);
      setLicenseTimeout(true);
    }, 10_000);
    return () => window.clearTimeout(timer);
  }, [license, verifying]);

  useEffect(() => {
    if (!license?.valid || !license.expiresAt) return;
    const refresh = () => {
      if (Date.now() >= Date.parse(license.expiresAt!)) setLicense({ valid: false, error: "LICENSE_EXPIRED" });
    };
    const timer = window.setInterval(refresh, 1000);
    refresh();
    return () => window.clearInterval(timer);
  }, [license]);

  const request = useCallback(
    (data: object) =>
      new Promise<void>((resolve, reject) => {
        const requestId = `${viewId}:${++nextId.current}`;
        const finish = (failure?: Error) => {
          window.clearTimeout(timer);
          pending.current.delete(requestId);
          if (failure) reject(failure);
          else resolve();
        };
        const timer = window.setTimeout(() => finish(new Error(t.timeout)), 15_000);
        pending.current.set(requestId, { resolve: () => finish(), reject: finish });
        Promise.resolve()
          .then(() => postControl({ ...data, requestId }))
          .catch(finish);
      }),
    [viewId],
  );

  const ready = useCallback(() => {
    setError("");
    request({ type: "ready" }).catch((failure: Error) => setError(failure.message));
  }, [request]);

  if (!bridge)
    return (
      <section className={styles.center} role="status">
        {t.unavailable}
      </section>
    );
  if (!license?.valid) {
    return (
      <Activation
        loading={!license && !licenseTimeout}
        busy={verifying}
        error={licenseTimeout ? t.timeout : license?.error}
        activate={(token) => {
          setVerifying(true);
          setLicenseTimeout(false);
          bridge?.postMessage(JSON.stringify({ type: "activateLicense", license: token, viewId }));
        }}
      />
    );
  }

  const canControl = lock === "idle" || lock === "takenOver";
  const lockLabel =
    lock === "locked" ? t.agent : lock === "takenOver" ? t.user : lock === "idle" ? t.idle : t.connecting;
  const takeover = confirmation === "forceUnlock";

  return (
    <main className={styles.panel}>
      <header className={styles.toolbar}>
        <Address
          key={location}
          location={location}
          disabled={!canControl}
          navigate={async (url) => {
            setError("");
            await request({ type: "navigate", url });
          }}
        />
        <div className={styles.controls}>
          <span role="status" aria-live="polite">
            <Badge
              className={styles.statusBadge}
              size="sm"
              dot
              outline
              variant={lock === "locked" ? "warning" : lock === "takenOver" ? "success" : "ghost"}
              title={holder || lockLabel}
            >
              {lockLabel}
            </Badge>
          </span>
          {lock === "locked" && (
            <Button type="button" size="xs" outline onClick={() => setConfirmation("forceUnlock")}>
              {t.takeover}
            </Button>
          )}
          <Button
            type="button"
            size="xs"
            variant={recording.recording ? "error" : "ghost"}
            outline={recording.recording}
            disabled={replay?.state === "running"}
            onClick={() => {
              setError("");
              const action = recording.recording ? "recordStop" : "recordStart";
              if (!recording.recording) setScriptsOpen(true);
              request({ type: action, pauseMs }).catch((failure: Error) => setError(failure.message));
            }}
          >
            {recording.recording && <span className={styles.recDot} aria-hidden="true" />}
            {recording.recording
              ? `${t.stopRecord}${recording.stepCount > 0 ? ` (${recording.stepCount})` : ""}`
              : t.record}
          </Button>
          <Button
            type="button"
            size="xs"
            variant={scriptsOpen ? "primary" : "ghost"}
            onClick={() => {
              const next = !scriptsOpen;
              setScriptsOpen(next);
              if (next) {
                request({ type: "recordList" }).catch((failure: Error) => setError(failure.message));
              }
            }}
          >
            {t.scripts}
            {recordings.length > 0 ? ` (${recordings.length})` : ""}
          </Button>
          <Button
            type="button"
            size="xs"
            variant="ghost"
            disabled={!canControl}
            title={canControl ? undefined : lockLabel}
            onClick={() => setConfirmation("clearProfile")}
          >
            {t.clear}
          </Button>
        </div>
      </header>
      {replay?.state === "running" && (
        <section className={styles.replayBanner} role="status" data-testid="replay-banner">
          <div className={styles.replayMeta}>
            <Badge size="sm" variant="accent" dot>
              {t.replaying} {replay.current}/{replay.total}
            </Badge>
            <span>{replay.name}</span>
            {replay.stepLabel && <span>· {replay.stepLabel}</span>}
          </div>
          <Button
            type="button"
            size="xs"
            variant="error"
            outline
            onClick={() => {
              request({ type: "recordStopReplay" }).catch((failure: Error) => setError(failure.message));
            }}
          >
            {t.stopReplay}
          </Button>
        </section>
      )}
      {scriptsOpen && (
        <section className={styles.scriptDrawer} aria-label={t.scripts} data-testid="script-drawer">
          <div className={styles.scriptSaveRow}>
            <Input.Text
              className={styles.scriptNameInput}
              type="text"
              value={scriptName}
              onChange={(event) => setScriptName(event.target.value)}
              placeholder={t.scriptNamePlaceholder}
              aria-label={t.scriptNamePlaceholder}
              autoComplete="off"
              spellCheck={false}
            />
            <label>
              <span>{t.pauseLabel}: </span>
              <select
                className={styles.pauseSelect}
                aria-label={t.pauseLabel}
                value={pauseMs}
                onChange={(event) => setPauseMs(Number(event.target.value))}
              >
                <option value={500}>0.5s</option>
                <option value={900}>0.9s</option>
                <option value={1500}>1.5s</option>
                <option value={2500}>2.5s</option>
              </select>
            </label>
            <Button
              type="button"
              size="xs"
              variant="primary"
              disabled={recording.stepCount === 0}
              onClick={() => {
                setError("");
                request({ type: "recordSave", name: scriptName, pauseMs })
                  .then(() => setScriptName(""))
                  .catch((failure: Error) => setError(failure.message));
              }}
            >
              {t.saveScript}
            </Button>
            {recording.stepCount > 0 && (
              <Button
                type="button"
                size="xs"
                variant="ghost"
                onClick={() => {
                  request({ type: "recordClear" }).catch((failure: Error) => setError(failure.message));
                }}
              >
                {t.clearSteps}
              </Button>
            )}
            <input
              ref={importFileRef}
              type="file"
              accept=".js,.wry.js,.json,text/javascript"
              hidden
              onChange={async (event) => {
                const selected = event.currentTarget.files?.[0];
                event.currentTarget.value = "";
                if (!selected) return;
                try {
                  const content = await selected.text();
                  await request({
                    type: "recordImport",
                    name: selected.name.replace(/\.wry\.js$/i, "").replace(/\.js$/i, ""),
                    content,
                  });
                } catch (failure) {
                  setError(failure instanceof Error ? failure.message : t.failed);
                }
              }}
            />
            <Button
              type="button"
              size="xs"
              variant="ghost"
              onClick={() => importFileRef.current?.click()}
            >
              {t.importScript}
            </Button>
          </div>
          {recording.steps.length > 0 && (
            <div className={styles.stepChips}>
              {recording.steps.map((step, index) => (
                <span key={`${index}-${step}`} className={styles.stepChip}>
                  {index + 1}. {step}
                </span>
              ))}
            </div>
          )}
          {recordings.length === 0 ? (
            <div className={styles.scriptEmpty}>{t.noScripts}</div>
          ) : (
            <div className={styles.scriptList}>
              {recordings.map((item) => {
                const params = item.params ?? [];
                const overrides = scriptOverrides[item.id] ?? {};
                const hasOverrides = Object.keys(overrides).length > 0;
                const expanded = expandedScriptId === item.id;
                const updateOverride = (key: string, value: string | boolean | string[]) => {
                  setScriptOverrides((prev) => ({
                    ...prev,
                    [item.id]: { ...(prev[item.id] ?? {}), [key]: value },
                  }));
                };
                return (
                  <div key={item.id} className={styles.scriptCard} data-script-id={item.id}>
                    <div className={styles.scriptHeader}>
                      <div className={styles.scriptInfo}>
                        <span className={styles.scriptTitle}>{item.name}</span>
                        <span className={styles.scriptSub}>
                          {item.stepCount} {t.stepsUnit} · {(item.pauseMs / 1000).toFixed(1)}s · {item.fileName}
                        </span>
                      </div>
                      <div className={styles.scriptActions}>
                        {params.length > 0 && (
                          <Button
                            type="button"
                            size="xs"
                            variant={expanded ? "primary" : "ghost"}
                            outline={expanded || hasOverrides}
                            onClick={() => setExpandedScriptId(expanded ? null : item.id)}
                          >
                            {t.params} ({params.length})
                          </Button>
                        )}
                        <Button
                          type="button"
                          size="xs"
                          variant="primary"
                          disabled={replay?.state === "running"}
                          onClick={() => {
                            setError("");
                            request({
                              type: "recordReplay",
                              id: item.id,
                              pauseMs,
                              ...(hasOverrides ? { overrides } : {}),
                            }).catch((failure: Error) => setError(failure.message));
                          }}
                        >
                          {t.replay}
                        </Button>
                        <Button
                          type="button"
                          size="xs"
                          variant="ghost"
                          onClick={() => {
                            request({ type: "recordExport", id: item.id }).catch((failure: Error) =>
                              setError(failure.message),
                            );
                          }}
                        >
                          {t.exportScript}
                        </Button>
                        <Button
                          type="button"
                          size="xs"
                          variant="ghost"
                          onClick={() => {
                            request({ type: "recordDelete", id: item.id }).catch((failure: Error) =>
                              setError(failure.message),
                            );
                          }}
                        >
                          {t.deleteScript}
                        </Button>
                      </div>
                    </div>
                    {expanded && params.length > 0 && (
                      <div className={styles.paramGrid} data-testid={`script-params-${item.id}`}>
                        {params.map((param) => {
                          const current = param.key in overrides ? overrides[param.key] : param.defaultValue;
                          const opts = param.options ?? [];
                          return (
                            <div key={param.key} className={styles.paramRow} data-param-key={param.key}>
                              <span className={styles.paramLabel} title={param.label}>
                                {param.label}
                              </span>
                              {param.control === "checkbox" ? (
                                <label className={styles.paramCheckLabel}>
                                  <input
                                    type="checkbox"
                                    aria-label={param.label}
                                    checked={Boolean(current)}
                                    onChange={(event) => updateOverride(param.key, event.currentTarget.checked)}
                                  />
                                  <span>{Boolean(current) ? t.checkedLabel : t.uncheckedLabel}</span>
                                </label>
                              ) : param.control === "multiselect" && opts.length > 0 ? (
                                <div className={styles.choiceGroup} role="group" aria-label={param.label}>
                                  {opts.map((opt) => {
                                    const selectedList = Array.isArray(current) ? current.map(String) : [];
                                    const active =
                                      selectedList.includes(opt.value) || selectedList.includes(opt.label);
                                    return (
                                      <button
                                        key={opt.value}
                                        type="button"
                                        aria-pressed={active}
                                        className={`${styles.choicePill} ${active ? styles.choicePillActive : ""}`}
                                        onClick={() => {
                                          const next = active
                                            ? selectedList.filter((v) => v !== opt.value && v !== opt.label)
                                            : [...selectedList, opt.value];
                                          updateOverride(param.key, next);
                                        }}
                                      >
                                        {opt.label || opt.value}
                                      </button>
                                    );
                                  })}
                                </div>
                              ) : (param.control === "radio" ||
                                  param.control === "choice" ||
                                  param.control === "select") &&
                                opts.length > 0 ? (
                                opts.length <= 4 ? (
                                  <div className={styles.choiceGroup} role="radiogroup" aria-label={param.label}>
                                    {opts.map((opt) => {
                                      const strVal = String(current ?? "");
                                      const active = strVal === opt.value || strVal === opt.label;
                                      return (
                                        <button
                                          key={opt.value}
                                          type="button"
                                          role="radio"
                                          aria-checked={active}
                                          className={`${styles.choicePill} ${active ? styles.choicePillActive : ""}`}
                                          onClick={() => updateOverride(param.key, opt.value)}
                                        >
                                          {opt.label || opt.value}
                                        </button>
                                      );
                                    })}
                                  </div>
                                ) : (
                                  <select
                                    className={styles.pauseSelect}
                                    aria-label={param.label}
                                    value={String(current ?? "")}
                                    onChange={(event) => updateOverride(param.key, event.target.value)}
                                  >
                                    {opts.map((opt) => (
                                      <option key={opt.value} value={opt.value}>
                                        {opt.label || opt.value}
                                      </option>
                                    ))}
                                  </select>
                                )
                              ) : (
                                <Input.Text
                                  className={styles.paramInput}
                                  type={param.control === "password" ? "password" : "text"}
                                  aria-label={param.label}
                                  value={String(current ?? "")}
                                  onChange={(event) => updateOverride(param.key, event.target.value)}
                                  autoComplete="off"
                                  spellCheck={false}
                                />
                              )}
                            </div>
                          );
                        })}
                        {hasOverrides && (
                          <div className={styles.paramFooter}>
                            <Button
                              type="button"
                              size="xs"
                              variant="ghost"
                              onClick={() =>
                                setScriptOverrides((prev) => {
                                  const next = { ...prev };
                                  delete next[item.id];
                                  return next;
                                })
                              }
                            >
                              {t.resetParams}
                            </Button>
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </section>
      )}
      {download && <DownloadStatus download={download} />}
      {error && (
        <div className={styles.error} role="alert">
          {error}
        </div>
      )}
      <LiveView
        canControl={canControl}
        showGuide={lock === "locked"}
        agentLocked={lock === "locked"}
        guide={guide}
        onReady={ready}
        onError={setError}
      />
      {lock === "takenOver" && <footer className={styles.footer}>{t.paused}</footer>}
      {confirmation && (
        <ConfirmDialog
          open
          onClose={() => setConfirmation(undefined)}
          onConfirm={async () => {
            await request({ type: confirmation });
            setConfirmation(undefined);
          }}
          objectName={takeover ? t.browserSession : t.browserProfile}
          title={takeover ? t.takeover : t.clear}
          consequence={takeover ? t.takeoverConsequence : t.clearConsequence}
          confirmLabel={takeover ? t.takeover : t.clear}
          cancelLabel={t.cancel}
          pendingLabel={t.running}
          failureMessage={t.failed}
        />
      )}
    </main>
  );
}

function Activation({
  activate,
  loading,
  busy,
  error,
}: {
  activate: (token: string) => void;
  loading: boolean;
  busy: boolean;
  error?: string;
}) {
  const [token, setToken] = useState("");
  const [fileError, setFileError] = useState("");
  const file = useRef<HTMLInputElement>(null);
  const detail = error === "LICENSE_EXPIRED" ? t.expired : error === "LICENSE_REQUIRED" ? undefined : error;
  return (
    <section className={styles.center}>
      <form
        className={styles.activation}
        onSubmit={(event) => {
          event.preventDefault();
          if (token.trim() && !busy) activate(token.trim());
        }}
      >
        <div className={styles.activationHeader}>
          <h1>{t.activateTitle}</h1>
          <p>{loading ? t.checkLicense : t.activateHint}</p>
        </div>
        <Textarea
          id="license"
          autoComplete="off"
          spellCheck={false}
          rows={4}
          label={t.license}
          value={token}
          disabled={busy || loading}
          onChange={(event) => {
            setToken(event.target.value);
            setFileError("");
          }}
          maxLength={8192}
          error={fileError || detail}
        />
        <input
          type="file"
          ref={file}
          accept=".twlic,text/plain"
          hidden
          onChange={async (event) => {
            const selected = event.currentTarget.files?.[0];
            event.currentTarget.value = "";
            if (!selected) return;
            try {
              if (selected.size > 8192 + 2) throw new Error();
              setToken((await selected.text()).trim());
              setFileError("");
            } catch {
              setFileError(t.importError);
            }
          }}
        />
        <div className={styles.activationActions}>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            disabled={busy || loading}
            onClick={() => file.current?.click()}
          >
            {t.import}
          </Button>
          <Button type="submit" variant="accent" size="sm" disabled={busy || loading || !token.trim()}>
            {busy ? t.activating : t.activate}
          </Button>
        </div>
      </form>
    </section>
  );
}

function Address({
  location,
  disabled,
  navigate,
}: {
  location: string;
  disabled: boolean;
  navigate: (url: string) => Promise<void>;
}) {
  const [value, setValue] = useState(location);
  const [error, setError] = useState("");
  return (
    <form
      className={styles.address}
      onSubmit={async (event) => {
        event.preventDefault();
        const text = value.trim();
        try {
          const url = new URL(/^[a-z][a-z\d+.-]*:/i.test(text) ? text : `https://${text}`);
          if (url.protocol !== "http:" && url.protocol !== "https:") throw new Error();
          try {
            await navigate(url.href);
          } catch (failure) {
            setError(failure instanceof Error ? failure.message : t.failed);
          }
        } catch {
          setError(t.invalidUrl);
        }
      }}
    >
      <Input.Text
        className={styles.addressInput}
        type="text"
        value={value}
        onChange={(event) => {
          setValue(event.target.value);
          setError("");
        }}
        readOnly={disabled}
        aria-label={t.address}
        aria-invalid={Boolean(error)}
        placeholder={t.address}
        title={error || (disabled ? location : undefined)}
        autoComplete="off"
        spellCheck={false}
      />
      <Button type="submit" size="xs" variant="primary" disabled={disabled || !value.trim()}>
        {t.go}
      </Button>
      {error && (
        <span className={styles.addressError} role="alert">
          {error}
        </span>
      )}
    </form>
  );
}

function DownloadStatus({ download }: { download: Download }) {
  const progress =
    download.total && download.received != null
      ? Math.max(0, Math.min(1, download.received / download.total))
      : undefined;
  const label = download.stage === "verify" ? t.checkDownload : download.stage === "extract" ? t.unpack : t.download;
  if (download.error)
    return (
      <div className={styles.error} role="alert">
        {t.downloadError} {download.error}
      </div>
    );
  return (
    <section className={styles.download}>
      <div>
        <span>{label}</span>
        {progress !== undefined && <span>{Math.round(progress * 100)}%</span>}
      </div>
      <ProgressBar value={progress} label={label} height={3} />
    </section>
  );
}
