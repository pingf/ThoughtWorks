/**
 * The composer's Swarm switch: the task coordinates a team of agents instead of doing the work alone.
 * On desktop the toggle itself renders as an icon-only button at the far left of the composer bar
 * (before `+`); when active, `SwarmModeSelect` lets the user switch between Blackboard and Conductor.
 */
import clsx from "clsx";
import { useEffect, useState } from "react";
import { useTx } from "@/platform/i18n";
import { useProject } from "@/platform/project";
import { Icon, Select, tooltipAttrs } from "dishui/host";
import {
  setDraftSwarmMode,
  swarmAvailable,
  swarmDefaultModeOf,
  useDraftSwarmMode,
  type SwarmMode,
} from "./swarm";
import styles from "./Composer.module.css";

const MODE_OPTIONS = [
  { value: "blackboard", label: "Blackboard" },
  { value: "conductor", label: "Conductor" },
];

export function SwarmModeSelect({
  mode: modeProp,
  onModeChange,
  disabled = false,
}: {
  mode?: SwarmMode;
  onModeChange?: (mode: SwarmMode) => void;
  disabled?: boolean;
}) {
  const tx = useTx();
  const draftMode = useDraftSwarmMode();
  const swarmSettings = useProject((s) => s.settings?.agents?.swarm);
  const effectiveMode: SwarmMode = modeProp ?? draftMode ?? swarmDefaultModeOf(swarmSettings);
  const handleModeChange = (next: string) => {
    const chosen: SwarmMode = next === "conductor" ? "conductor" : "blackboard";
    if (onModeChange) onModeChange(chosen);
    else setDraftSwarmMode(chosen);
  };
  const modeTip =
    effectiveMode === "conductor"
      ? tx("Conductor mode: members report to their boss; handoffs route through the coordinator.")
      : tx("Blackboard mode: members can @-mention each other directly.");
  return (
    <span {...tooltipAttrs(modeTip, undefined, true)} data-testid="swarm-mode-select">
      <Select
        aria-label={tx("Swarm mode")}
        variant="ghost"
        disabled={disabled}
        value={effectiveMode}
        options={MODE_OPTIONS}
        onChange={handleModeChange}
      />
    </span>
  );
}

export function SwarmToggle({
  on,
  onChange,
  mode: modeProp,
  onModeChange,
  disabled = false,
  lockedOn = false,
  lockedTip,
  phone = false,
  showMode = true,
}: {
  on: boolean;
  phone?: boolean;
  disabled?: boolean;
  lockedOn?: boolean;
  lockedTip?: string;
  showMode?: boolean;
  onChange: (on: boolean) => void;
  mode?: SwarmMode;
  onModeChange?: (mode: SwarmMode) => void;
}) {
  const tx = useTx();
  const available = useSwarmAvailable();
  const draftMode = useDraftSwarmMode();
  const swarmSettings = useProject((s) => s.settings?.agents?.swarm);
  const effectiveMode: SwarmMode = modeProp ?? draftMode ?? swarmDefaultModeOf(swarmSettings);
  const handleModeChange = (next: string) => {
    const chosen: SwarmMode = next === "conductor" ? "conductor" : "blackboard";
    if (onModeChange) onModeChange(chosen);
    else setDraftSwarmMode(chosen);
  };
  const modeTip =
    effectiveMode === "conductor"
      ? tx("Conductor mode: members report to their boss; handoffs route through the coordinator.")
      : tx("Blackboard mode: members can @-mention each other directly.");
  const tip =
    lockedOn && on && lockedTip
      ? lockedTip
      : available
        ? tx("Swarm: the agent leads a team of agents that work in parallel, each in its own task.")
        : tx("Swarm is unavailable for this project.");
  const toggleDisabled = disabled || (!available && !on) || (lockedOn && on);
  if (phone)
    return (
      <>
        <div className={styles.phoneRow}>
          <span>{tx("Swarm")}</span>
          <Select
            aria-label={tx("Swarm")}
            title={tip}
            variant="ghost"
            disabled={toggleDisabled}
            value={on ? "on" : "off"}
            options={[
              { value: "off", label: "Off" },
              { value: "on", label: "On" },
            ]}
            onChange={(v) => onChange(v === "on")}
          />
        </div>
        {on && (
          <div className={styles.phoneRow}>
            <span>{tx("Swarm mode")}</span>
            <Select
              aria-label={tx("Swarm mode")}
              title={modeTip}
              variant="ghost"
              disabled={disabled}
              value={effectiveMode}
              options={MODE_OPTIONS}
              onChange={handleModeChange}
            />
          </div>
        )}
      </>
    );
  return (
    <>
      <button
        type="button"
        className={clsx(styles.swarmButton, on && styles.swarmButtonActive)}
        aria-label={tx("Swarm")}
        aria-pressed={on}
        disabled={toggleDisabled}
        data-testid="swarm-toggle"
        onClick={() => onChange(!on)}
        {...tooltipAttrs(tip)}
      >
        <Icon name="swarm" size={14} />
      </button>
      {on && showMode && <SwarmModeSelect mode={modeProp} onModeChange={onModeChange} disabled={disabled} />}
    </>
  );
}

export function useSwarmAvailable(): boolean {
  const [available, setAvailable] = useState(true);
  useEffect(() => {
    let live = true;
    const check = () => void swarmAvailable().then((v) => live && setAvailable(v));
    check();
    window.addEventListener("focus", check);
    return () => {
      live = false;
      window.removeEventListener("focus", check);
    };
  }, []);
  return available;
}
