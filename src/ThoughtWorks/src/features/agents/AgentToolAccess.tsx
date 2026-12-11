/**
 * Unified per-agent injected access control:
 * - Tools: ONLY live tools actually injected by ThoughtWorks (built-in IDE MCP tools,
 *   active IDE plugin MCP tools such as Browser Pro, or ThoughtAgent's native function
 *   schema + plugin bridge). Zero hardcoded agent-internal tool guesses.
 * - MCP: ONLY live MCP servers actually injected into this agent (including ThoughtWorks'
 *   built-in IDE MCP server when enabled and supported by the driver).
 * - Skills: ONLY live skills actually staged/delivered to this agent by ThoughtWorks.
 *
 * ThoughtWorks-provided entries are explicitly badged as `ThoughtWorks Built-in`
 * (`ThoughtWorks 内置`). Unchecked items are persisted in `THOUGHTWORKS_AGENT_DISABLED_*`
 * and enforced by the MCP server / ThoughtAgent / skills staging pipeline.
 */
import { useEffect, useMemo, useRef, useState } from "react";
import clsx from "clsx";
import type { AgentAccessInventory, AgentAccessToolItem } from "@/bindings";
import { Popover } from "dishui";
import { Button, Checkbox, Icon, IconButton } from "dishui/host";
import { T } from "@/platform/i18n/T";
import { useTx } from "@/platform/i18n";
import { call, commands } from "@/platform/ipc";
import { useAgents } from "./store";
import styles from "./AgentToolAccess.module.css";

export const AGENT_DISABLED_TOOLS_ENV = "THOUGHTWORKS_AGENT_DISABLED_TOOLS";
export const AGENT_DISABLED_MCPS_ENV = "THOUGHTWORKS_AGENT_DISABLED_MCPS";
export const AGENT_DISABLED_SKILLS_ENV = "THOUGHTWORKS_AGENT_DISABLED_SKILLS";

type AccessTab = "tools" | "mcp" | "skills";

export function parseDisabledSet(raw: string | undefined): Set<string> {
  const out = new Set<string>();
  if (!raw) return out;
  for (const part of raw.split(",")) {
    const trimmed = part.trim();
    if (trimmed) out.add(trimmed);
  }
  return out;
}

export function serializeDisabledSet(set: ReadonlySet<string>): string {
  return [...set].sort().join(",");
}

const EMPTY_TOOLS: AgentAccessToolItem[] = [];
const EMPTY_MCPS: AgentAccessInventory["mcps"] = [];
const EMPTY_SKILLS: AgentAccessInventory["skills"] = [];
const EMPTY_ENV: Record<string, string> = {};
const EMPTY_EXPANDED: ReadonlySet<string> = new Set();

function useLiveAgentAccessInventory(
  active: boolean,
  agentId: string,
  driver: string | undefined,
  env: Record<string, string>,
): { inventory: AgentAccessInventory | null; loading: boolean } {
  const disabledToolsRaw = env[AGENT_DISABLED_TOOLS_ENV] ?? "";
  const disabledMcpsRaw = env[AGENT_DISABLED_MCPS_ENV] ?? "";
  const disabledSkillsRaw = env[AGENT_DISABLED_SKILLS_ENV] ?? "";
  const requestKey = `${agentId}|${driver ?? ""}|${disabledToolsRaw}|${disabledMcpsRaw}|${disabledSkillsRaw}`;
  const hasCommand = typeof commands.agentAccessInventory === "function";

  const [state, setState] = useState<{ key: string; data: AgentAccessInventory | null } | null>(null);

  useEffect(() => {
    if (!active || !hasCommand) return;
    let alive = true;
    const envArg: Record<string, string> = {};
    if (disabledToolsRaw) envArg[AGENT_DISABLED_TOOLS_ENV] = disabledToolsRaw;
    if (disabledMcpsRaw) envArg[AGENT_DISABLED_MCPS_ENV] = disabledMcpsRaw;
    if (disabledSkillsRaw) envArg[AGENT_DISABLED_SKILLS_ENV] = disabledSkillsRaw;

    void call(commands.agentAccessInventory(agentId, driver ?? null, envArg))
      .then((res) => {
        if (!alive) return;
        setState({ key: requestKey, data: res });
      })
      .catch(() => {
        if (!alive) return;
        setState({ key: requestKey, data: null });
      });
    return () => {
      alive = false;
    };
  }, [active, hasCommand, agentId, driver, disabledToolsRaw, disabledMcpsRaw, disabledSkillsRaw, requestKey]);

  if (!active || !hasCommand) {
    return { inventory: null, loading: false };
  }
  return {
    inventory: state?.data ?? null,
    loading: state?.key !== requestKey,
  };
}

const TOOL_GROUP_ORDER = [
  "browser",
  "memory",
  "wiki",
  "multiAgent",
  "macosUi",
  "files",
  "search",
  "editors",
  "symbols",
  "debug",
  "shell",
  "vcs",
  "database",
  "http",
  "devcontainer",
  "automations",
  "plugin",
  "other",
] as const;

export function AgentToolAccessPanel({
  agentId,
  driver,
  env,
  disabled = false,
  onUpdateEnv,
}: {
  agentId: string;
  driver?: string;
  env: Record<string, string>;
  disabled?: boolean;
  onUpdateEnv: (next: Record<string, string>) => Promise<void> | void;
}) {
  const tx = useTx();
  const [tab, setTab] = useState<AccessTab>("tools");
  const [saving, setSaving] = useState(false);
  const [expandedState, setExpandedState] = useState<{ agentId: string; groups: ReadonlySet<string> }>(() => ({
    agentId,
    groups: EMPTY_EXPANDED,
  }));
  const expandedGroups = expandedState.agentId === agentId ? expandedState.groups : EMPTY_EXPANDED;
  const { inventory, loading } = useLiveAgentAccessInventory(true, agentId, driver, env);

  const toolsList = inventory?.tools ?? EMPTY_TOOLS;
  const mcpList = inventory?.mcps ?? EMPTY_MCPS;
  const skillList = inventory?.skills ?? EMPTY_SKILLS;

  const disabledTools = useMemo(() => parseDisabledSet(env[AGENT_DISABLED_TOOLS_ENV]), [env]);
  const disabledMcps = useMemo(() => parseDisabledSet(env[AGENT_DISABLED_MCPS_ENV]), [env]);
  const disabledSkills = useMemo(() => parseDisabledSet(env[AGENT_DISABLED_SKILLS_ENV]), [env]);

  const disabledToolCount = useMemo(
    () => toolsList.filter((t) => disabledTools.has(t.id)).length,
    [disabledTools, toolsList],
  );
  const disabledMcpCount = useMemo(
    () => mcpList.filter((m) => disabledMcps.has(m.id)).length,
    [disabledMcps, mcpList],
  );
  const disabledSkillCount = useMemo(
    () => skillList.filter((s) => disabledSkills.has(s.id)).length,
    [disabledSkills, skillList],
  );
  const totalDisabled = disabledToolCount + disabledMcpCount + disabledSkillCount;

  const toggleItems = async (envKey: string, current: ReadonlySet<string>, ids: readonly string[], checked: boolean) => {
    const nextSet = new Set(current);
    for (const id of ids) {
      if (checked) nextSet.delete(id);
      else nextSet.add(id);
    }
    const nextEnv = { ...env };
    const serialized = serializeDisabledSet(nextSet);
    if (serialized) nextEnv[envKey] = serialized;
    else delete nextEnv[envKey];
    setSaving(true);
    try {
      await onUpdateEnv(nextEnv);
    } finally {
      setSaving(false);
    }
  };

  const toggleItem = (envKey: string, current: ReadonlySet<string>, id: string, checked: boolean) =>
    toggleItems(envKey, current, [id], checked);

  const toggleGroupExpanded = (groupKey: string) => {
    setExpandedState((prev) => {
      const base = prev.agentId === agentId ? prev.groups : EMPTY_EXPANDED;
      const next = new Set(base);
      if (next.has(groupKey)) next.delete(groupKey);
      else next.add(groupKey);
      return { agentId, groups: next };
    });
  };

  const enableAll = async () => {
    const nextEnv = { ...env };
    delete nextEnv[AGENT_DISABLED_TOOLS_ENV];
    delete nextEnv[AGENT_DISABLED_MCPS_ENV];
    delete nextEnv[AGENT_DISABLED_SKILLS_ENV];
    setSaving(true);
    try {
      await onUpdateEnv(nextEnv);
    } finally {
      setSaving(false);
    }
  };

  const busy = disabled || saving;

  const groupLabels: Record<string, string> = useMemo(
    () => ({
      browser: tx("Browser Pro"),
      memory: tx("Memory"),
      wiki: tx("LLM Wiki"),
      multiAgent: tx("Multi-Agent"),
      macosUi: tx("macOS UI"),
      files: tx("Files & Edit"),
      search: tx("Search"),
      editors: tx("Editor"),
      symbols: tx("Code & Symbols"),
      debug: tx("Debugger"),
      shell: tx("Shell & Run"),
      vcs: tx("Git & VCS"),
      database: tx("Database"),
      http: tx("HTTP Client"),
      devcontainer: tx("Dev Container"),
      automations: tx("Automations"),
      plugin: tx("Plugins"),
      other: tx("Other"),
    }),
    [tx],
  );

  const groupedTools = useMemo(() => {
    const buckets = new Map<string, AgentAccessToolItem[]>();
    for (const item of toolsList) {
      const list = buckets.get(item.group) ?? [];
      list.push(item);
      buckets.set(item.group, list);
    }
    const buildGroup = (key: string, items: AgentAccessToolItem[]) => {
      const label = groupLabels[key] ?? key;
      const hasBuiltin = items.some((t) => t.builtin);
      const sourceLabels = Array.from(
        new Set(
          items
            .filter((t) => t.pluginId && t.sourceLabel && t.sourceLabel !== label)
            .map((t) => t.sourceLabel),
        ),
      );
      return { key, label, items, hasBuiltin, sourceLabels };
    };
    const ordered: ReturnType<typeof buildGroup>[] = [];
    for (const key of TOOL_GROUP_ORDER) {
      const items = buckets.get(key);
      if (items && items.length > 0) {
        ordered.push(buildGroup(key, items));
        buckets.delete(key);
      }
    }
    for (const [key, items] of buckets.entries()) {
      if (items.length > 0) {
        ordered.push(buildGroup(key, items));
      }
    }
    return ordered;
  }, [toolsList, groupLabels]);

  const toolsEmptyMessage = useMemo(() => {
    if (loading && !inventory) return tx("Loading injected tools…");
    if (!inventory) return tx("No injected tools available for this agent.");
    if (!inventory.supportsMcp && inventory.driver !== "thought-agent") {
      return tx("This agent driver does not accept injected tools or MCP servers from ThoughtWorks.");
    }
    if (!inventory.builtinMcpEnabled && inventory.driver !== "thought-agent") {
      return tx("ThoughtWorks Built-in MCP Server is turned off in Settings › Agents › IDE MCP Server.");
    }
    if (!inventory.receivesBuiltinTools) {
      return tx("ThoughtWorks Built-in MCP Server is disabled for this agent.");
    }
    return tx("No injected tools available for this agent.");
  }, [inventory, loading, tx]);

  const mcpEmptyMessage = useMemo(() => {
    if (loading && !inventory) return tx("Loading injected MCP servers…");
    if (inventory?.driver === "thought-agent") {
      return tx("ThoughtWorker uses ThoughtWorks Built-in tools directly in-process instead of external MCP servers.");
    }
    if (inventory && !inventory.supportsMcp) {
      return tx("This agent driver does not support MCP server injection.");
    }
    return tx("No MCP servers are injected for this agent.");
  }, [inventory, loading, tx]);

  const skillsEmptyMessage = useMemo(() => {
    if (loading && !inventory) return tx("Loading injected skills…");
    if (inventory && !inventory.supportsSkills) {
      return tx("This agent driver does not receive staged skills from ThoughtWorks.");
    }
    return tx("No active skills are injected for this agent.");
  }, [inventory, loading, tx]);

  return (
    <div className={styles.panel}>
      <div className={styles.header}>
        <div className={styles.tabs} role="tablist" aria-label={tx("Tool access categories")}>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "tools"}
            className={clsx(styles.tab, tab === "tools" && styles.tabActive)}
            onClick={() => setTab("tools")}
          >
            <T>Tools</T>
            <span className={styles.tabCount}>
              {toolsList.length - disabledToolCount}/{toolsList.length}
            </span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "mcp"}
            className={clsx(styles.tab, tab === "mcp" && styles.tabActive)}
            onClick={() => setTab("mcp")}
          >
            <T>MCP</T>
            <span className={styles.tabCount}>
              {mcpList.length - disabledMcpCount}/{mcpList.length}
            </span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "skills"}
            className={clsx(styles.tab, tab === "skills" && styles.tabActive)}
            onClick={() => setTab("skills")}
          >
            <T>Skills</T>
            <span className={styles.tabCount}>
              {skillList.length - disabledSkillCount}/{skillList.length}
            </span>
          </button>
        </div>
        {totalDisabled > 0 && (
          <div className={styles.summaryActions}>
            <Button size="small" variant="ghost" disabled={busy} onClick={() => void enableAll()}>
              <T>Enable all</T>
            </Button>
          </div>
        )}
      </div>

      <div className={styles.list}>
        {tab === "tools" &&
          (groupedTools.length === 0 ? (
            <div className={styles.empty}>{toolsEmptyMessage}</div>
          ) : (
            <div className={styles.tree} role="tree" aria-label={tx("Tools")}>
              {groupedTools.map((group) => {
                const expanded = expandedGroups.has(group.key);
                const totalCount = group.items.length;
                const selectedCount = group.items.filter((t) => !disabledTools.has(t.id)).length;
                const allSelected = totalCount > 0 && selectedCount === totalCount;
                const someSelected = selectedCount > 0 && selectedCount < totalCount;
                return (
                  <div
                    key={group.key}
                    className={styles.treeNode}
                    role="treeitem"
                    aria-expanded={expanded}
                  >
                    <div className={styles.treeParent}>
                      <IconButton
                        icon={expanded ? "chevron-down" : "chevron-right"}
                        size="small"
                        iconSize={12}
                        className={styles.treeToggle}
                        title={expanded ? tx`Collapse ${group.label}` : tx`Expand ${group.label}`}
                        aria-expanded={expanded}
                        onClick={() => toggleGroupExpanded(group.key)}
                      />
                      <Checkbox
                        checked={allSelected}
                        indeterminate={someSelected}
                        disabled={busy}
                        aria-label={group.label}
                        onChange={() =>
                          void toggleItems(
                            AGENT_DISABLED_TOOLS_ENV,
                            disabledTools,
                            group.items.map((t) => t.id),
                            !allSelected,
                          )
                        }
                      />
                      <button
                        type="button"
                        className={styles.treeParentLabel}
                        onClick={() => toggleGroupExpanded(group.key)}
                      >
                        <span className={styles.treeParentName}>{group.label}</span>
                        <span
                          className={clsx(
                            styles.treeCount,
                            selectedCount < totalCount && styles.treeCountPartial,
                          )}
                        >
                          {selectedCount}/{totalCount}
                        </span>
                      </button>
                      <span className={styles.itemBadges}>
                        {group.hasBuiltin && (
                          <span className={styles.builtinBadge}>
                            <T>ThoughtWorks Built-in</T>
                          </span>
                        )}
                        {group.sourceLabels.map((src) => (
                          <span key={src} className={styles.sourceBadge}>
                            {src}
                          </span>
                        ))}
                      </span>
                    </div>
                    {expanded && (
                      <div className={styles.treeChildren} role="group">
                        {group.items.map((tool) => {
                          const checked = !disabledTools.has(tool.id);
                          return (
                            <div
                              key={tool.id}
                              className={styles.treeChild}
                              role="treeitem"
                              aria-selected={checked}
                              title={tool.description || undefined}
                            >
                              <Checkbox
                                checked={checked}
                                disabled={busy}
                                label={tool.label}
                                onChange={(next) =>
                                  void toggleItem(AGENT_DISABLED_TOOLS_ENV, disabledTools, tool.id, next)
                                }
                              />
                            </div>
                          );
                        })}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          ))}

        {tab === "mcp" &&
          (mcpList.length === 0 ? (
            <div className={styles.empty}>{mcpEmptyMessage}</div>
          ) : (
            mcpList.map((srv) => {
              const checked = !disabledMcps.has(srv.id);
              const metaParts = srv.builtin
                ? [srv.toolCount != null ? `${srv.toolCount} tools` : null, srv.transport].filter(Boolean)
                : [srv.scope, srv.transport];
              return (
                <div key={srv.id} className={styles.item}>
                  <Checkbox
                    checked={checked}
                    disabled={busy}
                    label={srv.label}
                    onChange={(next) => void toggleItem(AGENT_DISABLED_MCPS_ENV, disabledMcps, srv.id, next)}
                  />
                  <span className={styles.itemBadges}>
                    {srv.builtin && (
                      <span className={styles.builtinBadge}>
                        <T>ThoughtWorks Built-in</T>
                      </span>
                    )}
                    <span className={styles.itemMeta}>{metaParts.join(" · ")}</span>
                  </span>
                </div>
              );
            })
          ))}

        {tab === "skills" &&
          (skillList.length === 0 ? (
            <div className={styles.empty}>{skillsEmptyMessage}</div>
          ) : (
            skillList.map((sk) => {
              const checked = !disabledSkills.has(sk.id);
              return (
                <div key={sk.id} className={styles.item}>
                  <Checkbox
                    checked={checked}
                    disabled={busy}
                    label={sk.label}
                    onChange={(next) => void toggleItem(AGENT_DISABLED_SKILLS_ENV, disabledSkills, sk.id, next)}
                  />
                  <span className={styles.itemBadges}>
                    {sk.builtin && (
                      <span className={styles.builtinBadge}>
                        <T>ThoughtWorks Built-in</T>
                      </span>
                    )}
                    <span className={styles.itemMeta}>
                      {sk.source} · {sk.delivery}
                    </span>
                  </span>
                </div>
              );
            })
          ))}
      </div>
    </div>
  );
}

/** Compact trigger + Popover for the interactive agent composer (SessionComposer & HomeEditor). */
export function AgentToolAccessButton({
  providerId,
  disabled = false,
}: {
  providerId: string;
  disabled?: boolean;
}) {
  const tx = useTx();
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const provider = useAgents((s) => s.providers.find((p) => p.id === providerId));
  const [optimistic, setOptimistic] = useState<{ id: string; env: Record<string, string> } | null>(null);
  const currentEnv = optimistic?.id === providerId ? optimistic.env : (provider?.env ?? EMPTY_ENV);

  const { inventory } = useLiveAgentAccessInventory(true, providerId, provider?.driver, currentEnv);

  const disabledCount = useMemo(() => {
    if (!inventory) return 0;
    const dTools = parseDisabledSet(currentEnv[AGENT_DISABLED_TOOLS_ENV]);
    const dMcps = parseDisabledSet(currentEnv[AGENT_DISABLED_MCPS_ENV]);
    const dSkills = parseDisabledSet(currentEnv[AGENT_DISABLED_SKILLS_ENV]);
    return (
      inventory.tools.filter((t) => dTools.has(t.id)).length +
      inventory.mcps.filter((m) => dMcps.has(m.id)).length +
      inventory.skills.filter((s) => dSkills.has(s.id)).length
    );
  }, [inventory, currentEnv]);

  const handleUpdateEnv = async (next: Record<string, string>) => {
    setOptimistic({ id: providerId, env: next });
    try {
      await call(commands.agentSetEnv(providerId, next));
    } finally {
      setOptimistic((cur) => (cur?.env === next ? null : cur));
    }
  };

  return (
    <>
      <Button
        ref={triggerRef}
        variant="ghost"
        size="small"
        className={styles.trigger}
        disabled={disabled}
        title={tx("Configure accessible tools, MCP servers, and skills for this agent")}
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <Icon name="settings" size={13} />
        <span>
          <T>Tools</T>
        </span>
        {disabledCount > 0 && <span className={styles.triggerBadge}>-{disabledCount}</span>}
      </Button>
      <Popover
        open={open}
        onClose={() => setOpen(false)}
        anchor={triggerRef}
        placement="top-start"
        className={styles.popover}
        aria-label={tx("Agent tool access")}
      >
        <div className={styles.popoverTitle}>
          <span>{provider?.name ?? providerId}</span>
        </div>
        <AgentToolAccessPanel
          agentId={providerId}
          driver={provider?.driver}
          env={currentEnv}
          disabled={disabled}
          onUpdateEnv={handleUpdateEnv}
        />
      </Popover>
    </>
  );
}
