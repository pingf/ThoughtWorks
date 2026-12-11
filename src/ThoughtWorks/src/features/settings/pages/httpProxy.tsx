/**
 * Appearance & Behavior › System Settings › HTTP Proxy: how the IDE's own
 * connections (HTTP Client, tool / JDK / agent downloads, update checks) reach
 * the network. A manual proxy also reaches child processes as `HTTP_PROXY`.
 */
import { useId, useRef, useState } from "react";
import clsx from "clsx";
import { call, commands, isTauri } from "@/platform/ipc";
import { tx, useTx } from "@/platform/i18n";
import {
  DEFAULT_SCOPED_PROXY,
  PROXY_PORT_LIMITS,
  effectiveProxyForScope,
  proxyProblem,
  withProxyKind,
  type ProxyBaseSettingsValid,
  type ProxyKindValid,
  type ProxyModeValid,
  type ProxyScope,
  type ProxySettingsValid,
  type ScopedProxySettingsValid,
} from "@/platform/proxySettings";
import { Button, Checkbox, Input, Popup } from "dishui/host";
import { T } from "@/platform/i18n/T";
import { FormGroup, NumberInput, Row, SearchLabel } from "../components/Form";
import { usePageContext, useSetting } from "../components/context";
import { stage } from "../model/staging";
import type { PageSpec } from "./spec";
import styles from "./HttpProxy.module.css";

const MODES: Array<{ value: ProxyModeValid; label: string; hint?: string }> = [
  { value: "none", label: "No proxy" },
  {
    value: "auto",
    label: "Auto-detect proxy settings",
    hint: "Uses the system proxy: the HTTP_PROXY, HTTPS_PROXY and NO_PROXY environment variables.",
  },
  { value: "manual", label: "Manual proxy configuration" },
];

const KINDS: Array<{ value: ProxyKindValid; label: string }> = [
  { value: "http", label: "HTTP" },
  { value: "socks", label: "SOCKS" },
];

const SCOPES: Array<{ id: ProxyScope; label: string; description: string }> = [
  {
    id: "global",
    label: "Global",
    description: "Default proxy used by the IDE, tool downloads, HTTP Client, and any service inheriting global settings.",
  },
  {
    id: "database",
    label: "Database",
    description: "Independent proxy for database connections (PostgreSQL, MySQL, SQL Server, Oracle, ClickHouse, Snowflake, JDBC).",
  },
  {
    id: "git",
    label: "Git",
    description: "Independent proxy for Git operations (fetch, pull, push, clone, remote checks).",
  },
  {
    id: "agent",
    label: "Agent",
    description: "Independent proxy for AI Agents (Antigravity, Claude, Codex, Copilot, ACP) and LLM gateways.",
  },
];

/** The staged proxy settings and setters for global or per-scope fields (each written as its own key). */
function useProxy() {
  const [proxy] = useSetting<ProxySettingsValid>("proxy", "global");
  const { pageId } = usePageContext();
  const updateGlobal = (patch: Partial<ProxyBaseSettingsValid>) => {
    for (const [field, value] of Object.entries(patch)) stage(pageId, "global", `proxy.${field}`, value);
  };
  const updateScope = (scope: Exclude<ProxyScope, "global">, patch: Partial<ScopedProxySettingsValid>) => {
    for (const [field, value] of Object.entries(patch)) stage(pageId, "global", `proxy.${scope}.${field}`, value);
  };
  return { proxy, updateGlobal, updateScope };
}

function ProxyOptions() {
  const { proxy, updateGlobal, updateScope } = useProxy();
  const [scope, setScope] = useState<ProxyScope>("global");
  const name = useId();
  const kindName = useId();
  const ids = {
    host: useId(),
    port: useId(),
    noProxy: useId(),
    login: useId(),
    password: useId(),
  };

  const isGlobal = scope === "global";
  const scopedConfig: ScopedProxySettingsValid = isGlobal ? DEFAULT_SCOPED_PROXY : (proxy[scope] ?? DEFAULT_SCOPED_PROXY);
  const inheriting = !isGlobal && scopedConfig.useGlobal;
  const active: ProxyBaseSettingsValid = isGlobal ? proxy : scopedConfig;
  const effective = effectiveProxyForScope(proxy, scope);

  const updateActive = (patch: Partial<ProxyBaseSettingsValid>) => {
    if (isGlobal) updateGlobal(patch);
    else updateScope(scope, patch);
  };

  const manual = !inheriting && active.mode === "manual";
  const auth = manual && active.authenticate;
  const problem = inheriting ? null : proxyProblem(active);
  const scopeMeta = SCOPES.find((s) => s.id === scope)!;

  return (
    <div className={styles.page}>
      <div className={styles.scopeTabs} role="tablist" aria-label={tx("Proxy scope")}>
        {SCOPES.map((s) => {
          const custom = s.id !== "global" && !(proxy[s.id]?.useGlobal ?? true);
          return (
            <button
              key={s.id}
              type="button"
              role="tab"
              aria-selected={scope === s.id}
              className={clsx(styles.scopeTab, scope === s.id && styles.scopeTabActive)}
              onClick={() => setScope(s.id)}
            >
              <SearchLabel text={s.label} />
              {custom && <span className={styles.scopeDot} title={tx("Custom proxy configured")} />}
            </button>
          );
        })}
      </div>
      <div className={styles.scopeDesc}>
        <T>{scopeMeta.description}</T>
      </div>
      {!isGlobal && (
        <div className={styles.toggle}>
          <Checkbox
            checked={scopedConfig.useGlobal}
            onChange={(useGlobal) => updateScope(scope, { useGlobal })}
            label={<SearchLabel text="Use global proxy settings" />}
          />
        </div>
      )}
      <div className={styles.modes} role="radiogroup" aria-label={tx("Proxy")}>
        {MODES.map((m) => (
          <div key={m.value}>
            <label className={clsx(styles.radioRow, inheriting && styles.disabled)}>
              <input
                type="radio"
                name={`${name}-${scope}`}
                checked={active.mode === m.value}
                disabled={inheriting}
                onChange={() => updateActive({ mode: m.value })}
              />
              <SearchLabel text={m.label} />
            </label>
            {m.hint && (
              <div className={styles.hint}>
                <T>{m.hint}</T>
              </div>
            )}
          </div>
        ))}
      </div>
      <div className={styles.manual}>
        <div className={styles.kinds} role="radiogroup" aria-label={tx("Proxy type")}>
          {KINDS.map((k) => (
            <label key={k.value} className={clsx(styles.radioRow, !manual && styles.disabled)}>
              <input
                type="radio"
                name={`${kindName}-${scope}`}
                checked={active.kind === k.value}
                disabled={!manual}
                onChange={() => updateActive(withProxyKind(active, k.value))}
              />
              <SearchLabel text={k.label} />
            </label>
          ))}
        </div>
        <FormGroup>
          <Row label="Host name" htmlFor={ids.host}>
            <Input
              id={ids.host}
              className={styles.field}
              disabled={!manual}
              value={active.host}
              onChange={(e) => updateActive({ host: e.target.value })}
            />
          </Row>
          <Row label="Port number" htmlFor={ids.port}>
            <NumberInput
              id={ids.port}
              value={active.port}
              onChange={(port) => updateActive({ port })}
              {...PROXY_PORT_LIMITS}
              integer
              disabled={!manual}
              aria-label="Port number"
            />
          </Row>
          <Row
            label="No proxy for"
            htmlFor={ids.noProxy}
            hint="Comma-separated host names; * matches any characters, e.g. *.example.com, 192.168.*"
          >
            <Input
              id={ids.noProxy}
              className={styles.field}
              disabled={!manual}
              value={active.noProxy}
              onChange={(e) => updateActive({ noProxy: e.target.value })}
            />
          </Row>
        </FormGroup>
        <div className={styles.toggle}>
          <Checkbox
            checked={active.authenticate}
            disabled={!manual}
            onChange={(authenticate) => updateActive({ authenticate })}
            label={<SearchLabel text="Proxy authentication" />}
          />
        </div>
        <FormGroup indented>
          <Row label="Login" htmlFor={ids.login}>
            <Input
              id={ids.login}
              className={styles.field}
              disabled={!auth}
              value={active.login}
              onChange={(e) => updateActive({ login: e.target.value })}
            />
          </Row>
          <Row label="Password" htmlFor={ids.password}>
            <Input
              id={ids.password}
              type="password"
              className={styles.field}
              disabled={!auth}
              value={active.password}
              onChange={(e) => updateActive({ password: e.target.value })}
            />
          </Row>
        </FormGroup>
      </div>
      {problem && (
        <div className={styles.error} role="alert">
          <T>{problem}</T>
        </div>
      )}
      <CheckConnection proxy={effective} />
    </div>
  );
}

type CheckState = { status: "idle" | "running" } | { status: "ok" | "failed"; text: string };

/** Check connection…: asks for a URL and GETs it with the settings as edited. */
function CheckConnection({ proxy }: { proxy: ProxyBaseSettingsValid }) {
  const t = useTx();
  const anchor = useRef<HTMLButtonElement>(null);
  const urlId = useId();
  const [open, setOpen] = useState(false);
  const [url, setUrl] = useState("http://");
  const [state, setState] = useState<CheckState>({ status: "idle" });
  const check = async () => {
    setState({ status: "running" });
    try {
      const status = await call(commands.proxyCheckConnection(proxy, url));
      setState({ status: "ok", text: t`Connection successful: ${status}` });
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      setState({
        status: "failed",
        text: t`Problem with connection: ${message}`,
      });
    }
  };
  const running = state.status === "running";
  return (
    <div className={styles.check}>
      <Button
        variant="secondary"
        ref={anchor}
        size="small"
        disabled={!isTauri() || !!proxyProblem(proxy)}
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <T>Check connection…</T>
      </Button>
      <Popup
        open={open}
        onClose={() => setOpen(false)}
        anchor={anchor}
        placement="bottom-start"
        offset={4}
        aria-label="Check connection"
      >
        <form
          className={styles.popup}
          onSubmit={(e) => {
            e.preventDefault();
            if (!running && url.trim()) void check();
          }}
        >
          <label htmlFor={urlId}>
            <T>Enter any URL to check connection to:</T>
          </label>
          <span className={styles.urlRow}>
            <Input id={urlId} autoFocus className={styles.wide} value={url} onChange={(e) => setUrl(e.target.value)} />
            <Button size="small" type="submit" disabled={running || !url.trim()}>
              <T>Check</T>
            </Button>
          </span>
          <span
            role="status"
            className={clsx(
              styles.result,
              state.status === "ok" && styles.ok,
              state.status === "failed" && styles.error,
            )}
          >
            {state.status === "ok" || state.status === "failed" ? state.text : running ? t("Connecting…") : ""}
          </span>
        </form>
      </Popup>
    </div>
  );
}

export const HTTP_PROXY_PAGE: PageSpec = {
  id: "general.httpProxy",
  title: "HTTP Proxy",
  order: 2,
  keywords: ["proxy", "network", "socks", "http_proxy", "no_proxy", "connection"],
  sections: [
    {
      options: [
        {
          kind: "custom",
          label: "Manual proxy configuration",
          keywords: [
            "No proxy",
            "Auto-detect proxy settings",
            "Host name",
            "Port number",
            "No proxy for",
            "Proxy authentication",
            "Login",
            "Password",
            "Check connection…",
          ],
          component: ProxyOptions,
        },
      ],
    },
  ],
};
