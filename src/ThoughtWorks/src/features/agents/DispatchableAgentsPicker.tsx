/**
 * Swarm composer toolbar control for configuring:
 * 1. Which worker agents the swarm coordinator is allowed to dispatch (allowlist + role/isolation overrides).
 * 2. Return contracts constraining dispatched agents' output format, required fields, length, and strictness.
 * 3. Whether planned dataflow graphs require explicit user approval before execution.
 */
import clsx from "clsx";
import { Button, Checkbox, Icon, IconButton, Input, Popup, Select, Spinner, Toggle, type SelectOption } from "dishui/host";
import { useEffect, useMemo, useRef, useState } from "react";
import type {
  AgentConfigOption,
  AgentProvider,
  AgentReturnContract,
  DispatchableAgentRule,
  Isolation,
  ReturnFormat,
  ThoughtDispatchPolicy,
} from "@/bindings";
import { formatMessage, useTx } from "@/platform/i18n";
import { useProject } from "@/platform/project";
import { T } from "@/ui";
import { configPickerOptions } from "./ConfigPickers";
import { isDispatchPolicyEmpty, loadRememberedDispatchPolicy, rememberDispatchPolicy } from "./dispatchPolicyMemory";
import { THOUGHT_AGENT_PROVIDER, providerIcon } from "./model";
import { refreshModelsForProvider, useAgents } from "./store";
import styles from "./DispatchableAgentsPicker.module.css";

const MODEL_DEFAULT_VALUE = "__default__";

export interface DispatchableAgentsPickerProps {
  policy: ThoughtDispatchPolicy | null | undefined;
  onChange: (next: ThoughtDispatchPolicy) => void;
  disabled?: boolean;
  /** Coordinator agent (provider id) whose choices are remembered: every edit is saved for it. */
  rememberFor?: string;
  /**
   * Also restore `rememberFor`'s saved policy on mount or coordinator change, when the policy is empty
   * or still the previous coordinator's. Only for the New Task draft: an existing task's policy is its own.
   */
  restore?: boolean;
  /** Optional providers override for isolated unit tests. */
  providers?: readonly (Pick<AgentProvider, "id" | "name" | "installed"> & {
    config?: readonly AgentConfigOption[];
  })[];
  /** Optional model refresh override for isolated unit tests. */
  onRefreshModels?: (providerId: string, force: boolean) => void | Promise<void>;
}

const EMPTY_POLICY: ThoughtDispatchPolicy = { agents: [], defaultReturnContract: null, requirePlanApproval: false };

/** JSON with object keys sorted, so equal policies compare equal whatever their key order. */
function stableJson(value: unknown): string {
  return JSON.stringify(value, (_key, v: unknown) =>
    v && typeof v === "object" && !Array.isArray(v)
      ? Object.fromEntries(Object.entries(v as Record<string, unknown>).sort(([a], [b]) => a.localeCompare(b)))
      : v,
  );
}

const samePolicy = (a: ThoughtDispatchPolicy | null | undefined, b: ThoughtDispatchPolicy | null | undefined) =>
  stableJson(a ?? null) === stableJson(b ?? null);

const EMPTY_CONTRACT: AgentReturnContract = {
  format: "freeform",
  requiredFields: [],
  schema: null,
  maxChars: null,
  instructions: null,
  strict: false,
};

function parseFields(raw: string): string[] {
  return raw
    .split(/[,，\n]/)
    .map((s) => s.trim())
    .filter(Boolean);
}

function isContractEmpty(c: AgentReturnContract | null | undefined): boolean {
  if (!c) return true;
  return (
    (c.format ?? "freeform") === "freeform" &&
    (c.requiredFields ?? []).length === 0 &&
    !c.schema?.trim() &&
    !(c.maxChars && c.maxChars > 0) &&
    !c.instructions?.trim() &&
    !c.strict
  );
}

function normalizePolicy(
  agents: DispatchableAgentRule[],
  defaultReturnContract: AgentReturnContract | null,
  requirePlanApproval: boolean,
): ThoughtDispatchPolicy {
  return {
    agents,
    defaultReturnContract: isContractEmpty(defaultReturnContract) ? null : defaultReturnContract,
    requirePlanApproval,
  };
}

export function DispatchableAgentsPicker({
  policy,
  onChange: onChangeProp,
  disabled = false,
  rememberFor,
  restore = false,
  providers: providersProp,
  onRefreshModels,
}: DispatchableAgentsPickerProps) {
  const tx = useTx();
  const storeProviders = useAgents((s) => s.providers);
  const modelCatalogs = useAgents((s) => s.modelCatalogs);
  const modelRequests = useAgents((s) => s.modelRequests);
  const projectTrusted = useProject((s) => s.project?.trusted !== false);
  const allProviders = providersProp ?? storeProviders;
  const [open, setOpen] = useState(false);
  const [expandedAgentId, setExpandedAgentId] = useState<string | null>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const autoFetchedRef = useRef(new Set<string>());
  const restoredForRef = useRef<string | undefined>(undefined);

  const onChange = (next: ThoughtDispatchPolicy) => {
    if (rememberFor) rememberDispatchPolicy(rememberFor, next);
    onChangeProp(next);
  };

  useEffect(() => {
    if (!restore || !rememberFor || disabled) return;
    const previous = restoredForRef.current;
    if (previous === rememberFor) return;
    restoredForRef.current = rememberFor;
    const remembered = loadRememberedDispatchPolicy(rememberFor);
    // A policy still carrying the previous coordinator's choices follows the newly selected one.
    const carried = previous !== undefined && samePolicy(policy, loadRememberedDispatchPolicy(previous));
    if (!isDispatchPolicyEmpty(policy) && !carried) return;
    const next = remembered ?? EMPTY_POLICY;
    if (!samePolicy(policy ?? EMPTY_POLICY, next)) onChangeProp(next);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [restore, rememberFor, disabled]);

  const candidates = useMemo(() => {
    return allProviders
      .filter((p) => p.id !== THOUGHT_AGENT_PROVIDER)
      .sort((a, b) => Number(b.installed) - Number(a.installed) || a.name.localeCompare(b.name));
  }, [allProviders]);

  const loadModels = (providerId: string, force: boolean) => {
    if (!projectTrusted) return;
    if (onRefreshModels) {
      void onRefreshModels(providerId, force);
    } else {
      void refreshModelsForProvider(providerId, force);
    }
  };

  useEffect(() => {
    if (!open) {
      autoFetchedRef.current.clear();
      return;
    }
    if (!projectTrusted) return;
    for (const p of candidates) {
      if (!p.installed) continue;
      if (autoFetchedRef.current.has(p.id)) continue;
      const catalog = modelCatalogs.get(p.id);
      const hasModels = (catalog?.config ?? p.config)?.some(
        (o) => o.category === "model" && o.values.length > 0,
      );
      if (!hasModels && !catalog?.refreshing && !modelRequests.has(p.id)) {
        autoFetchedRef.current.add(p.id);
        loadModels(p.id, false);
      }
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, projectTrusted, candidates]);

  const currentAgents = policy?.agents ?? [];
  const defaultContract: AgentReturnContract = policy?.defaultReturnContract ?? EMPTY_CONTRACT;
  const requirePlanApproval = policy?.requirePlanApproval ?? false;

  const isRuleEnabled = (providerId: string): boolean => {
    if (currentAgents.length === 0) return true;
    return currentAgents.find((r) => r.providerId === providerId)?.enabled ?? false;
  };

  const ruleFor = (providerId: string): DispatchableAgentRule | undefined =>
    currentAgents.find((r) => r.providerId === providerId);

  const installedCandidates = useMemo(() => candidates.filter((p) => p.installed), [candidates]);
  const enabledCount = useMemo(
    () => installedCandidates.filter((p) => isRuleEnabled(p.id)).length,
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [installedCandidates, currentAgents],
  );
  const totalCount = installedCandidates.length;

  const hasCustomization =
    currentAgents.length > 0 || !isContractEmpty(defaultContract) || requirePlanApproval;

  const ensureAllRules = (): DispatchableAgentRule[] => {
    if (currentAgents.length > 0) {
      const existing = new Map(currentAgents.map((r) => [r.providerId, r]));
      const out = [...currentAgents];
      for (const p of candidates) {
        if (!existing.has(p.id)) {
          out.push({
            providerId: p.id,
            enabled: false,
            model: null,
            isolation: null,
            roleHint: null,
            returnContract: null,
          });
        }
      }
      return out;
    }
    return candidates.map((p) => ({
      providerId: p.id,
      enabled: p.installed,
      model: null,
      isolation: null,
      roleHint: null,
      returnContract: null,
    }));
  };

  const updateAgentRule = (providerId: string, patch: Partial<DispatchableAgentRule>) => {
    const base = ensureAllRules();
    const idx = base.findIndex((r) => r.providerId === providerId);
    const next =
      idx >= 0
        ? base.map((r, i) => (i === idx ? { ...r, ...patch } : r))
        : [
            ...base,
            {
              providerId,
              enabled: true,
              model: null,
              isolation: null,
              roleHint: null,
              returnContract: null,
              ...patch,
            },
          ];
    onChange(normalizePolicy(next, defaultContract, requirePlanApproval));
  };

  const setAllEnabled = (enabled: boolean) => {
    const next = candidates.map((p) => {
      const existing = ruleFor(p.id);
      return {
        providerId: p.id,
        enabled: enabled ? p.installed : false,
        model: existing?.model ?? null,
        isolation: existing?.isolation ?? null,
        roleHint: existing?.roleHint ?? null,
        returnContract: existing?.returnContract ?? null,
      };
    });
    onChange(normalizePolicy(next, defaultContract, requirePlanApproval));
  };

  const updateDefaultContract = (patch: Partial<AgentReturnContract>) => {
    const nextContract: AgentReturnContract = { ...defaultContract, ...patch };
    onChange(normalizePolicy(currentAgents, nextContract, requirePlanApproval));
  };

  const handleReset = () => {
    onChange(EMPTY_POLICY);
  };

  const formatOptions: Array<{ value: ReturnFormat; label: string }> = [
    { value: "freeform", label: tx("Freeform") },
    { value: "json", label: tx("Structured JSON") },
    { value: "markdownSections", label: tx("Markdown Sections") },
    { value: "summaryOnly", label: tx("Summary Only") },
  ];

  const countLabel =
    totalCount === 0 ? "0" : enabledCount === totalCount ? String(enabledCount) : `${enabledCount}/${totalCount}`;

  return (
    <>
      <Button
        ref={triggerRef}
        variant="ghost"
        size="small"
        disabled={disabled}
        className={clsx(styles.trigger, hasCustomization && styles.triggerActive)}
        title={formatMessage(tx("Dispatchable agents ({enabled}/{total}) and return constraints"), {
          enabled: enabledCount,
          total: totalCount,
        })}
        aria-label={tx("Dispatchable Agents")}
        aria-haspopup="dialog"
        aria-expanded={open}
        data-testid="dispatchable-agents-trigger"
        onClick={() => setOpen((v) => !v)}
      >
        <Icon name="branch" size={13} />
        <span>
          <T>Agents</T>
        </span>
        <span className={styles.triggerCount}>{countLabel}</span>
        {hasCustomization && <span className={styles.overrideDot} aria-hidden />}
      </Button>

      <Popup
        open={open}
        anchor={triggerRef}
        placement="top-start"
        offset={6}
        onClose={() => setOpen(false)}
        aria-label={tx("Dispatchable Agents & Return Policy")}
        className={styles.popup}
      >
        <div className={styles.header}>
          <div className={styles.headerTitleWrap}>
            <span className={styles.title}>
              <T>Dispatchable Agents</T>
            </span>
            <span className={styles.subtitle}>
              <T>Choose which agents this swarm can schedule and constrain their return format.</T>
            </span>
          </div>
          <div className={styles.headerActions}>
            {hasCustomization && (
              <Button variant="ghost" size="small" className={styles.resetBtn} onClick={handleReset}>
                <T>Reset</T>
              </Button>
            )}
          </div>
        </div>

        <div className={styles.section}>
          <div className={styles.approvalRow}>
            <div className={styles.approvalInfo}>
              <span className={styles.approvalLabel}>
                <T>Approve plan dataflow graph before execution</T>
              </span>
              <span className={styles.approvalHint}>
                <T>Pause after planning nodes, dataflow edges, and wait conditions so you can review and start.</T>
              </span>
            </div>
            <Toggle
              checked={requirePlanApproval}
              aria-label={tx("Approve plan dataflow graph before execution")}
              onChange={(checked) => onChange(normalizePolicy(currentAgents, defaultContract, checked))}
            />
          </div>
        </div>

        <div className={styles.section}>
          <div className={styles.sectionHeader}>
            <span className={styles.sectionTitle}>
              <T>Default Return Contract</T>
            </span>
          </div>
          <div className={styles.formGrid}>
            <label className={styles.field}>
              <span className={styles.fieldLabel}>
                <T>Return Format</T>
              </span>
              <Select
                aria-label={tx("Return Format")}
                value={defaultContract.format ?? "freeform"}
                options={formatOptions}
                onChange={(val) => updateDefaultContract({ format: val as ReturnFormat })}
              />
            </label>
            <label className={styles.field}>
              <span className={styles.fieldLabel}>
                <T>Max Characters</T>
              </span>
              <Input
                type="number"
                aria-label={tx("Max Characters")}
                placeholder={tx("Unlimited")}
                value={defaultContract.maxChars ? String(defaultContract.maxChars) : ""}
                onChange={(e) => {
                  const parsed = Number.parseInt(e.target.value.trim(), 10);
                  updateDefaultContract({ maxChars: Number.isFinite(parsed) && parsed > 0 ? parsed : null });
                }}
              />
            </label>
            <label className={clsx(styles.field, styles.fieldFull)}>
              <span className={styles.fieldLabel}>
                <T>Required Fields / Sections (comma-separated)</T>
              </span>
              <Input
                aria-label={tx("Required Fields / Sections")}
                placeholder={tx("e.g. status, summary, artifacts, risks")}
                value={(defaultContract.requiredFields ?? []).join(", ")}
                onChange={(e) => updateDefaultContract({ requiredFields: parseFields(e.target.value) })}
              />
            </label>
            <label className={clsx(styles.field, styles.fieldFull)}>
              <span className={styles.fieldLabel}>
                <T>Return Constraint Instructions</T>
              </span>
              <textarea
                className={styles.textarea}
                aria-label={tx("Return Constraint Instructions")}
                placeholder={tx("Optional constraints appended to every dispatched agent prompt…")}
                value={defaultContract.instructions ?? ""}
                onChange={(e) => updateDefaultContract({ instructions: e.target.value || null })}
              />
            </label>
            <div className={styles.fieldFull}>
              <Checkbox
                checked={!!defaultContract.strict}
                label={tx("Strict enforcement (auto-retry or pause for feedback if return contract fails)")}
                onChange={(strict) => updateDefaultContract({ strict })}
              />
            </div>
          </div>
        </div>

        <div className={styles.section}>
          <div className={styles.sectionHeader}>
            <span className={styles.sectionTitle}>
              <T>Allowed Worker Agents</T>
            </span>
            <div className={styles.sectionActions}>
              <button type="button" className={styles.linkBtn} onClick={() => setAllEnabled(true)}>
                <T>Enable All</T>
              </button>
              <button type="button" className={styles.linkBtn} onClick={() => setAllEnabled(false)}>
                <T>Disable All</T>
              </button>
            </div>
          </div>

          <div className={styles.agentList}>
            {candidates.map((p) => {
              const enabled = isRuleEnabled(p.id);
              const rule = ruleFor(p.id);
              const expanded = expandedAgentId === p.id;
              const agentContract = rule?.returnContract ?? null;
              const catalog = modelCatalogs.get(p.id);
              const refreshingModels = modelRequests.has(p.id) || !!catalog?.refreshing;
              const modelOption = (catalog?.config ?? p.config)?.find((o) => o.category === "model");
              const rawModelOptions: SelectOption[] = modelOption
                ? configPickerOptions(modelOption, [], false)
                : [];
              const defaultModelLabel = modelOption?.current
                ? (modelOption.values.find((v) => v.value === modelOption.current)?.name ?? modelOption.current)
                : undefined;
              const selectedModel = rule?.model ?? null;
              const modelOptions: SelectOption[] = [
                {
                  value: MODEL_DEFAULT_VALUE,
                  label: tx("Agent Default"),
                  detail: defaultModelLabel,
                  verbatimDetail: true,
                },
                ...rawModelOptions,
                ...(selectedModel && !rawModelOptions.some((o) => !o.section && o.value === selectedModel)
                  ? [{ value: selectedModel, label: selectedModel, verbatim: true }]
                  : []),
              ];
              const hasOverride =
                !!rule?.model || !!rule?.roleHint || !!rule?.isolation || !isContractEmpty(agentContract);

              return (
                <div key={p.id} className={clsx(styles.agentCard, enabled && styles.agentCardEnabled)}>
                  <div className={styles.agentRow}>
                    <div className={styles.agentIdentity}>
                      <Icon name={providerIcon(p.id)} size={14} />
                      <div className={styles.agentNameWrap}>
                        <span className={styles.agentName}>
                          <span>{p.name}</span>
                          {!p.installed && (
                            <span className={styles.pill}>
                              <T>Not installed</T>
                            </span>
                          )}
                          {hasOverride && (
                            <span className={clsx(styles.pill, styles.pillAccent)}>
                              <T>Custom</T>
                            </span>
                          )}
                        </span>
                        <span className={styles.agentSub}>
                          {rule?.roleHint ? rule.roleHint : p.id}
                        </span>
                      </div>
                    </div>
                    <div className={styles.agentControls}>
                      <IconButton
                        icon={expanded ? "chevron-down" : "chevron-right"}
                        size="small"
                        iconSize={12}
                        className={styles.expandBtn}
                        title={formatMessage(tx("Configure {name}"), { name: p.name })}
                        aria-expanded={expanded}
                        onClick={() => setExpandedAgentId(expanded ? null : p.id)}
                      />
                      <Toggle
                        checked={enabled}
                        disabled={disabled || !p.installed}
                        aria-label={formatMessage(tx("Allow dispatching {name}"), { name: p.name })}
                        onChange={(checked) => updateAgentRule(p.id, { enabled: checked })}
                      />
                    </div>
                  </div>

                  {p.installed && (
                    <div className={clsx(styles.agentModelRow, !enabled && styles.agentModelRowMuted)}>
                      <span className={styles.agentModelLabel}>
                        <T>Model</T>
                      </span>
                      <Select
                        className={styles.agentModelSelect}
                        aria-label={formatMessage(tx("Model for {name}"), { name: p.name })}
                        value={selectedModel ?? MODEL_DEFAULT_VALUE}
                        options={modelOptions}
                        searchable={rawModelOptions.length > 6}
                        disabled={disabled || !enabled}
                        onOpen={() => {
                          if (!refreshingModels && rawModelOptions.length === 0) loadModels(p.id, false);
                        }}
                        onChange={(val) =>
                          updateAgentRule(p.id, {
                            model: val === MODEL_DEFAULT_VALUE ? null : val,
                          })
                        }
                      />
                      {refreshingModels ? (
                        <span
                          className={styles.agentModelSpinner}
                          title={tx("Loading models…")}
                          aria-label={tx("Loading models…")}
                        >
                          <Spinner size={12} />
                        </span>
                      ) : (
                        <IconButton
                          size="small"
                          icon="refresh"
                          disabled={disabled || !projectTrusted}
                          title={
                            catalog?.error
                              ? `${tx("Refresh models")} (${catalog.error})`
                              : tx("Refresh models")
                          }
                          aria-label={formatMessage(tx("Refresh models for {name}"), { name: p.name })}
                          onClick={() => loadModels(p.id, true)}
                        />
                      )}
                    </div>
                  )}

                  {expanded && (
                    <div className={styles.agentDetails}>
                      <div className={styles.formGrid}>
                        <label className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>Role / Specialty Hint</T>
                          </span>
                          <Input
                            aria-label={tx("Role / Specialty Hint")}
                            placeholder={tx("e.g. Backend, UI, Security Review")}
                            value={rule?.roleHint ?? ""}
                            onChange={(e) => updateAgentRule(p.id, { roleHint: e.target.value || null })}
                          />
                        </label>
                        <label className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>Default Isolation</T>
                          </span>
                          <Select
                            aria-label={tx("Default Isolation")}
                            value={rule?.isolation ?? "default"}
                            options={[
                              { value: "default", label: tx("Inherit") },
                              { value: "local", label: tx("Local") },
                              { value: "worktree", label: tx("Worktree") },
                            ]}
                            onChange={(val) =>
                              updateAgentRule(p.id, {
                                isolation: val === "default" ? null : (val as Isolation),
                              })
                            }
                          />
                        </label>
                        <label className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>Override Return Format</T>
                          </span>
                          <Select
                            aria-label={tx("Override Return Format")}
                            value={agentContract?.format ?? "inherit"}
                            options={[
                              { value: "inherit", label: tx("Use Default") },
                              ...formatOptions,
                            ]}
                            onChange={(val) => {
                              if (val === "inherit") {
                                updateAgentRule(p.id, { returnContract: null });
                              } else {
                                updateAgentRule(p.id, {
                                  returnContract: {
                                    ...(agentContract ?? EMPTY_CONTRACT),
                                    format: val as ReturnFormat,
                                  },
                                });
                              }
                            }}
                          />
                        </label>
                        <label className={styles.field}>
                          <span className={styles.fieldLabel}>
                            <T>Override Max Chars</T>
                          </span>
                          <Input
                            type="number"
                            aria-label={tx("Override Max Chars")}
                            placeholder={tx("Default")}
                            value={agentContract?.maxChars ? String(agentContract.maxChars) : ""}
                            onChange={(e) => {
                              const parsed = Number.parseInt(e.target.value.trim(), 10);
                              const next: AgentReturnContract = {
                                ...(agentContract ?? EMPTY_CONTRACT),
                                maxChars: Number.isFinite(parsed) && parsed > 0 ? parsed : null,
                              };
                              updateAgentRule(p.id, {
                                returnContract: isContractEmpty(next) ? null : next,
                              });
                            }}
                          />
                        </label>
                        <label className={clsx(styles.field, styles.fieldFull)}>
                          <span className={styles.fieldLabel}>
                            <T>Override Required Fields</T>
                          </span>
                          <Input
                            aria-label={tx("Override Required Fields")}
                            placeholder={tx("Comma-separated fields for this agent")}
                            value={(agentContract?.requiredFields ?? []).join(", ")}
                            onChange={(e) => {
                              const next: AgentReturnContract = {
                                ...(agentContract ?? EMPTY_CONTRACT),
                                requiredFields: parseFields(e.target.value),
                              };
                              updateAgentRule(p.id, {
                                returnContract: isContractEmpty(next) ? null : next,
                              });
                            }}
                          />
                        </label>
                      </div>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </div>

        <div className={styles.footer}>
          <span>
            <T>Enforced by the graph state machine and worker dispatcher for this session.</T>
          </span>
        </div>
      </Popup>
    </>
  );
}
