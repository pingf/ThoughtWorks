/**
 * Compact session header at the top of a conversation: agent identity, workspace/branch/worktree,
 * PR & Resources popovers, and terminal shortcut. Keeps environment metadata out of the composer.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { AgentEntry, AgentTask, Branch } from "@/bindings";
import { executeAction } from "@/platform/actions";
import { choosePath } from "@/platform/choosePath";
import { call, commands } from "@/platform/ipc";
import { useTx } from "@/platform/i18n";
import { basename, useProject } from "@/platform/project";
import { Icon, IconButton, Spinner, showContextMenu } from "dishui/host";
import { T } from "@/ui";
import { editorService, notifications } from "@/workbench/contributions";
import { showError } from "@/workbench/messages";
import clsx from "clsx";
import { AgentBranchPicker } from "../AgentBranchPicker";
import quotaStyles from "../AntigravityStatusBar.module.css";
import { AntigravityQuotaDetails } from "../AntigravityStatusBar";
import { attemptDisplayLabel, collectBatchTasks } from "../compareModel";
import styles from "../Session.module.css";
import { SessionAssets } from "../SessionAssets";
import { formatSentAt } from "../conversation";
import { branchLabel, hasTaskTerminal, isBusy, sessionKey, statusLabel } from "../model";
import {
  agentIcon,
  openComparison,
  openTask,
  refreshAgentLimits,
  setAgentWorkspace,
  setTaskWorkspace,
  useAgents,
} from "../store";
import { taskMenu } from "../taskActions";
import { useNow } from "./shared";

export function SessionHeader({
  task,
  entries,
  entriesRevision,
  head,
  onFocusComposer,
}: {
  task: AgentTask;
  entries: readonly AgentEntry[] | null;
  /** Bumped when `entries` was grown in place. */
  entriesRevision: number;
  head: string | null;
  onFocusComposer: () => void;
}) {
  const tx = useTx();
  const icon = useAgents((s) => agentIcon(task.provider, s.providers));
  const agentName = useAgents((s) => s.providers.find((p) => p.id === task.provider)?.name ?? task.provider);
  const project = useProject((s) => s.project);
  const projectRoot = task.projectRoot ?? project?.root ?? null;
  const projectName = project?.workspace && projectRoot ? basename(projectRoot) : project?.name;
  const workspacePath = task.cwd || projectRoot || "";
  const workspaceLabel = workspacePath ? basename(workspacePath) : projectName;
  const local = task.isolation !== "worktree";
  const busy = isBusy(task.status);
  const canChangeWorkspace = local && !busy && task.status !== "archived";
  const handlePickWorkspace = async () => {
    if (!canChangeWorkspace) return;
    const picked = await choosePath({
      directory: true,
      title: tx("Select workspace for this conversation"),
      defaultPath: workspacePath || project?.root || undefined,
    });
    if (!picked) return;
    try {
      await setTaskWorkspace(task.id, picked);
      setAgentWorkspace(project?.root, task.provider, picked);
    } catch (e) {
      void showError(tx("Failed to change workspace"), e instanceof Error ? e.message : String(e));
    }
  };
  const [quotaOpen, setQuotaOpen] = useState(false);
  const isAntigravity = task.provider === "antigravity";
  const showLimits = useProject((s) => s.settings?.agents?.showUsageLimits !== false);
  const reportedLimits = useAgents((s) => s.limits.get(task.provider));
  const authStatus = useAgents((s) => s.authStatus.get(task.provider));
  const authBusy = useAgents((s) => s.authBusy.has(task.provider));
  const authError = useAgents((s) => s.authError.get(task.provider));
  const antigravityLimits = isAntigravity && showLimits ? (reportedLimits ?? authStatus?.limits ?? []) : [];
  const quotaNow = useNow(60_000);
  const rawBranch = local ? head : branchLabel(task.branch) || null;
  const [checkedOut, setCheckedOut] = useState<{ taskId: string; raw: string | null; branch: string } | null>(null);
  const branch =
    checkedOut && checkedOut.taskId === task.id && checkedOut.raw === rawBranch ? checkedOut.branch : rawBranch;
  const [branchesState, setBranchesState] = useState<{ repo: string | null; list: Branch[] }>({
    repo: project?.workspace ? projectRoot : null,
    list: [],
  });
  const loadBranchesSeq = useRef(0);
  const currentRepo = project?.workspace ? projectRoot : null;
  useEffect(() => {
    loadBranchesSeq.current += 1;
  }, [currentRepo]);
  const branches = branchesState.repo === currentRepo ? branchesState.list : [];
  const loadBranches = useCallback(() => {
    if (typeof commands.vcsBranches !== "function") return;
    const seq = ++loadBranchesSeq.current;
    const repo = currentRepo;
    void call(commands.vcsBranches(repo))
      .then((list) => {
        if (loadBranchesSeq.current === seq) setBranchesState({ repo, list });
      })
      .catch(() => undefined);
  }, [currentRepo]);

  const tasksMap = useAgents((s) => s.tasks);
  const batchGroup = useMemo(
    () => (task.batch ? collectBatchTasks(tasksMap.values(), task.batch.id) : null),
    [task.batch, tasksMap],
  );
  const pickedModel = task.status !== "archived" && task.config.some((o) => o.category === "model");
  return (
    <>
      <div
        className={styles.sessionHeader}
        data-testid="session-header"
        onContextMenu={(e) => {
          e.preventDefault();
          showContextMenu(e, taskMenu([task]));
        }}
      >
        <div className={styles.sessionHeaderLeft} title={task.cwd}>
          <span className={styles.fact} title={agentName}>
            <Icon name={icon} size={13} />
            <span className={clsx(styles.factText, styles.providerName)}>{agentName}</span>
          </span>
          {workspaceLabel &&
            (canChangeWorkspace ? (
              <button
                type="button"
                className={styles.fact}
                style={{ border: 0, background: "none", padding: 0, font: "inherit", cursor: "pointer" }}
                title={`${workspacePath}\n${tx("Click to change workspace for this agent")}`}
                onClick={() => void handlePickWorkspace()}
              >
                <Icon name="folder" size={13} />
                <span className={styles.factText}>{workspaceLabel}</span>
              </button>
            ) : project?.workspace && projectName ? (
              <span className={styles.fact} title={workspacePath}>
                <Icon name="folder" size={13} />
                <span className={styles.factText}>{projectName}</span>
              </span>
            ) : null)}
        {branch && (
          <span className={clsx(styles.fact, local && styles.shownElsewhere)}>
            <AgentBranchPicker
              mode="checkout"
              branches={branches}
              value={branch}
              repo={local ? (project?.workspace ? projectRoot : null) : null}
              taskId={local ? undefined : task.id}
              disabled={busy || task.status === "archived"}
              title={
                busy
                  ? tx("Stop the current turn to switch branches")
                  : local
                    ? tx`Branch: ${branch}`
                    : tx`Worktree branch: ${branch}`
              }
              onOpen={loadBranches}
              onCheckedOut={(next) => setCheckedOut({ taskId: task.id, raw: rawBranch, branch: next })}
            />
          </span>
        )}
        {!local && (
          <button
            type="button"
            className={styles.statusChip}
            title={tx`Worktree: ${task.cwd} (click to copy path)`}
            onClick={() => {
              void navigator.clipboard?.writeText(task.cwd);
              notifications().notify({ level: "info", title: tx("Copied worktree path"), body: task.cwd });
            }}
          >
            <T>Worktree</T>
          </button>
        )}
        {task.model && !pickedModel && <span className={styles.fact}>{task.model}</span>}
        {!!task.stats?.compressions && (
          <span className={styles.fact} title={tx("The agent compressed the conversation to fit its context")}>
            {tx("compressed ×{count}").replace("{count}", String(task.stats.compressions))}
          </span>
        )}
        {task.status === "limited" && (
          <span className={styles.state}>
            <T>{statusLabel(task.status)}</T>
            {task.resetsMs != null && ` · ${tx`resets ${formatSentAt(task.resetsMs)}`}`}
          </span>
        )}
      </div>

        <div className={styles.sessionHeaderRight}>
          {task.swarm?.member === "coordinator" && (
            <IconButton
              size="small"
              icon="swarm"
              title="Open Swarm"
              onClick={() => void executeAction("agents.openSwarm", task.swarm?.swarmId)}
            />
          )}
          {task.batch && batchGroup && (batchGroup.attempts.length > 1 || batchGroup.judge) && (
            <>
              <button
                type="button"
                className={styles.statusChip}
                title={tx("Open Model Comparison")}
                onClick={() => openComparison(task.batch!.id)}
              >
                <Icon name="scale" size={12} />
                <span>{tx`Compare (${batchGroup.attempts.length})`}</span>
              </button>
              {batchGroup.attempts.map((sibling, idx) => (
                <button
                  key={sibling.id}
                  type="button"
                  className={styles.statusChip}
                  aria-current={sibling.id === task.id ? "true" : undefined}
                  title={attemptDisplayLabel(sibling, idx)}
                  onClick={(e) => {
                    if (sibling.id === task.id) return;
                    if (e.altKey || e.metaKey || e.ctrlKey) {
                      void editorService().openInput(
                        {
                          kind: "agent-session",
                          key: sessionKey(sibling.id),
                          data: { task: sibling.id, title: sibling.title },
                        },
                        { side: true, focus: true },
                      );
                    } else {
                      openTask(sibling.id);
                    }
                  }}
                >
                  <span>{`#${idx + 1}`}</span>
                </button>
              ))}
            </>
          )}
          {isAntigravity && showLimits && (
            <button
              type="button"
              className={styles.statusChip}
              aria-expanded={quotaOpen}
              title={authError ?? tx("View or refresh Antigravity quota")}
              onClick={() => {
                const opening = !quotaOpen;
                setQuotaOpen(opening);
                if (opening && !authBusy) void refreshAgentLimits("antigravity");
              }}
            >
              {authBusy ? <Spinner size={10} /> : <Icon name="agent-antigravity" size={11} />}
              <span className={styles.statusChipLabel}>{authBusy ? <T>Quota…</T> : <T>Quota</T>}</span>
            </button>
          )}
          <SessionAssets
            task={task}
            entries={entries}
            entriesRevision={entriesRevision}
            head={head}
            placement="bottom-end"
            onFocusComposer={onFocusComposer}
          />
          {hasTaskTerminal(task, projectRoot) && (
            <IconButton
              size="small"
              icon="terminal"
              title="Terminal"
              onClick={() => void executeAction("terminal.openAt", task.cwd)}
            />
          )}
        </div>
      </div>
      {isAntigravity && showLimits && quotaOpen && (
        <div className={quotaStyles.panel} style={{ margin: "6px 12px 0" }}>
          <div className={quotaStyles.header}>
            <span className={quotaStyles.identity}>
              <Icon name="agent-antigravity" size={14} />
              <span className={quotaStyles.tier}>
                {authStatus?.tier ? authStatus.tier : <T>Antigravity Quota</T>}
              </span>
            </span>
            <span className={quotaStyles.actions}>
              {authBusy ? (
                <span className={quotaStyles.busy}>
                  <Spinner size={12} />
                  <T>Refreshing…</T>
                </span>
              ) : (
                <IconButton
                  size="small"
                  icon="refresh"
                  title={tx("Refresh quota")}
                  aria-label={tx("Refresh quota")}
                  onClick={() => void refreshAgentLimits("antigravity")}
                />
              )}
              <IconButton
                size="small"
                icon="close"
                title={tx("Hide quota details")}
                aria-label={tx("Hide quota details")}
                onClick={() => setQuotaOpen(false)}
              />
            </span>
          </div>
          {antigravityLimits.length > 0 ? (
            <AntigravityQuotaDetails limits={antigravityLimits} now={quotaNow} />
          ) : authError ? (
            <div className={quotaStyles.error}>{authError}</div>
          ) : (
            <div className={quotaStyles.busy}>
              {authBusy ? <T>Loading Antigravity quota…</T> : <T>No quota data reported yet.</T>}
            </div>
          )}
        </div>
      )}
    </>
  );
}
