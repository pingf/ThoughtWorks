import { useRef, useState } from "react";
import { Checkbox, IconButton, Popup, Select, tooltipAttrs } from "dishui/host";
import type { SwarmPdcaConfig } from "@/bindings";
import { useTx } from "@/platform/i18n";
import styles from "./SwarmPdcaSettings.module.css";

const ROUNDS = [1, 2, 3, 4, 5, 6, 7, 8];
const TOKENS = [10, 50, 100, 300, 500].map((millions) => millions * 1_000_000);
const HOURS = [2, 3, 5, 6, 8, 12, 18, 24];

function hasLimit(config: SwarmPdcaConfig) {
  return config.maxRounds != null || config.maxTokens != null || config.maxHours != null;
}

interface SwarmPdcaSettingsProps {
  config?: SwarmPdcaConfig | null;
  onChange: (next: SwarmPdcaConfig) => void;
  phone: boolean;
  disabled?: boolean;
  finished?: boolean;
}

export function SwarmPdcaSettings({ config, onChange, phone, disabled, finished }: SwarmPdcaSettingsProps) {
  const tx = useTx();
  const [open, setOpen] = useState(false);
  const anchor = useRef<HTMLButtonElement>(null);
  const hint = finished
    ? tx("This swarm has finished. PDCA settings are read-only.")
    : tx("Plan, execute, verify and save each round’s improvements to shared project memory.");
  const toggle = (
    <Checkbox
      label="PDCA"
      checked={!!config?.enabled}
      disabled={disabled || finished}
      onChange={(enabled) => {
        setOpen(enabled && !phone);
        if (!enabled) onChange({ enabled: false });
        else onChange(config && hasLimit(config) ? { ...config, enabled } : { enabled, maxRounds: 3 });
      }}
    />
  );
  const limits = config?.enabled && (
    <PdcaLimits config={config} onChange={onChange} disabled={disabled || finished} phone={phone} />
  );
  if (phone) {
    return (
      <div className={styles.phone}>
        {toggle}
        <span className={styles.hint}>{hint}</span>
        {limits}
      </div>
    );
  }

  return (
    <div className={styles.control}>
      <span {...tooltipAttrs(hint, undefined, true)}>{toggle}</span>
      {limits && (
        <>
          <IconButton
            ref={anchor}
            icon="chevron-down"
            size="small"
            title={tx("PDCA limits")}
            aria-haspopup="dialog"
            aria-expanded={open}
            onClick={() => setOpen((shown) => !shown)}
          />
          <Popup
            open={open}
            onClose={() => setOpen(false)}
            placement="top-start"
            anchor={anchor}
            trapFocus
            aria-label={tx("PDCA limits")}
            className={styles.popup}
          >
            <strong>{tx("PDCA limits")}</strong>
            <span className={styles.hint}>{hint}</span>
            {limits}
          </Popup>
        </>
      )}
    </div>
  );
}

function PdcaLimits({ config, onChange, disabled, phone }: SwarmPdcaSettingsProps & { config: SwarmPdcaConfig }) {
  const tx = useTx();
  const [missingLimit, setMissingLimit] = useState(false);
  const fields = [
    { key: "maxRounds", label: tx("Maximum rounds"), values: ROUNDS },
    { key: "maxTokens", label: tx("Total tokens"), values: TOKENS },
    { key: "maxHours", label: tx("Elapsed time (hours)"), values: HOURS },
  ] as const;

  return (
    <div className={styles.limits}>
      {fields.map(({ key, label, values }) => (
        <div key={key} className={styles.field}>
          <span>{label}</span>
          <Select
            aria-label={label}
            disabled={disabled}
            variant={phone ? "ghost" : "framed"}
            rowHeight={phone ? 44 : undefined}
            value={String(config[key] ?? "none")}
            options={[
              { value: "none", label: tx("No limit") },
              ...values.map((n) => ({
                value: String(n),
                label: key === "maxTokens" ? `${n / 1_000_000}M` : String(n),
                verbatim: true,
              })),
            ]}
            onChange={(value) => {
              const next = { ...config, [key]: value === "none" ? null : Number(value) };
              const valid = hasLimit(next);
              setMissingLimit(!valid);
              if (valid) onChange(next);
            }}
          />
        </div>
      ))}
      {missingLimit ? (
        <span role="alert" className={styles.error}>
          {tx("Set another limit before removing the last one.")}
        </span>
      ) : (
        <span className={styles.hint}>{tx("PDCA stops when any limit is reached. Time includes pauses.")}</span>
      )}
      {config.maxTokens != null && config.maxRounds == null && config.maxHours == null && (
        <span className={styles.hint} role="status">
          {tx("Missing usage can delay the token limit. Set a round or time limit as a fallback.")}
        </span>
      )}
    </div>
  );
}
