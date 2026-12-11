import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, errorMessage, isTauriRuntime } from "./api";
import { ShellLayout } from "./components/ShellLayout";
import { StudioCallout } from "./components/StudioPrimitives";
import { AppReleasePage } from "./pages/AppReleasePage";
import { BuilderPage } from "./pages/BuilderPage";
import { KeysPage } from "./pages/KeysPage";
import { LicensePage } from "./pages/LicensePage";
import { OverviewPage } from "./pages/OverviewPage";
import { VerifyPage } from "./pages/VerifyPage";
import type {
  AppReleaseRequest,
  BuildLogEvent,
  BuildRequest,
  BuildStateEvent,
  IssuedLicenseRecord,
  NavSection,
  VaultStatus,
  WorkspaceOverview,
} from "./types";

const MAX_LOG_LINES = 2500;

export const App: React.FC = () => {
  const [activeSection, setActiveSection] = useState<NavSection>("overview");
  const [theme, setTheme] = useState<"light" | "dark">(() => {
    const saved = localStorage.getItem("tw-pro-studio-theme");
    if (saved === "light" || saved === "dark") return saved;
    return window.matchMedia?.("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  });

  const [loading, setLoading] = useState(true);
  const [overview, setOverview] = useState<WorkspaceOverview | null>(null);
  const [vault, setVault] = useState<VaultStatus | null>(null);
  const [issuedLicenses, setIssuedLicenses] = useState<IssuedLicenseRecord[]>([]);

  const [selectedPluginSlug, setSelectedPluginSlug] = useState<string>("pro/browser-pro");
  const [attachedLicensePath, setAttachedLicensePath] = useState<string>("");
  const [verifySeed, setVerifySeed] = useState<{ token: string; pluginSlug: string }>({
    token: "",
    pluginSlug: "browser-pro",
  });

  const [buildState, setBuildState] = useState<BuildStateEvent | null>(null);
  const [pluginLogs, setPluginLogs] = useState<BuildLogEvent[]>([]);
  const [appLogs, setAppLogs] = useState<BuildLogEvent[]>([]);

  const [toast, setToast] = useState<{
    tone: "info" | "success" | "danger";
    message: string;
  } | null>(null);
  const toastTimer = useRef<number | null>(null);

  const showToast = useCallback(
    (tone: "info" | "success" | "danger", message: string) => {
      setToast({ tone, message });
      if (toastTimer.current) window.clearTimeout(toastTimer.current);
      toastTimer.current = window.setTimeout(() => setToast(null), 3200);
    },
    [],
  );

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", theme);
    localStorage.setItem("tw-pro-studio-theme", theme);
  }, [theme]);

  const refreshAll = useCallback(async () => {
    if (!isTauriRuntime()) {
      setLoading(false);
      return;
    }
    setLoading(true);
    try {
      const [ov, vt, ledger, activeBuild] = await Promise.all([
        api.getWorkspaceOverview(),
        api.getVaultStatus(),
        api.listIssuedLicenses(),
        api.getBuildState(),
      ]);
      setOverview(ov);
      setVault(vt);
      setIssuedLicenses(ledger);
      if (activeBuild) setBuildState(activeBuild);
      if (
        ov.plugins.length > 0 &&
        !ov.plugins.some((p) => p.relPath === selectedPluginSlug || p.slug === selectedPluginSlug)
      ) {
        setSelectedPluginSlug(ov.plugins[0].relPath);
      }
    } catch (err) {
      showToast("danger", `加载状态失败：${errorMessage(err)}`);
    } finally {
      setLoading(false);
    }
  }, [selectedPluginSlug, showToast]);

  useEffect(() => {
    void refreshAll();
  }, [refreshAll]);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    const unlisteners: Array<() => void> = [];

    void (async () => {
      const unlog = await api.onBuildLog((evt) => {
        if (disposed) return;
        const setter = evt.kind === "app" ? setAppLogs : setPluginLogs;
        setter((prev) => {
          const next = [...prev, evt];
          return next.length > MAX_LOG_LINES ? next.slice(next.length - MAX_LOG_LINES) : next;
        });
      });
      const unstate = await api.onBuildState((evt) => {
        if (disposed) return;
        setBuildState(evt);
        if (!evt.running) {
          const label = evt.kind === "app" ? "主应用打包" : "插件构建";
          if (evt.status === "succeeded") {
            showToast("success", `${label}已完成`);
            void refreshAll();
          } else if (evt.status === "failed") {
            showToast("danger", evt.message ?? `${label}失败，请查看构建日志`);
          } else if (evt.status === "cancelled") {
            showToast("info", `已取消当前${label}任务`);
          }
        }
      });
      if (disposed) {
        unlog();
        unstate();
      } else {
        unlisteners.push(unlog, unstate);
      }
    })();

    return () => {
      disposed = true;
      for (const fn of unlisteners) fn();
    };
  }, [refreshAll, showToast]);

  const handleChangeWorkspace = useCallback(async () => {
    if (!isTauriRuntime()) return;
    const picked = await api.pickDirectory("选择 ThoughtWorks 仓库根目录或 src/ThoughtWorks");
    if (!picked) return;
    try {
      const ov = await api.setWorkspaceRoot(picked);
      setOverview(ov);
      const vt = await api.getVaultStatus();
      setVault(vt);
      if (ov.plugins.length > 0) setSelectedPluginSlug(ov.plugins[0].relPath);
      showToast("success", "已切换 ThoughtWorks 工作区");
    } catch (err) {
      showToast("danger", errorMessage(err));
    }
  }, [showToast]);

  const handleCopyText = useCallback(
    async (text: string, label: string) => {
      try {
        await navigator.clipboard.writeText(text);
        showToast("success", `已复制${label}`);
      } catch (err) {
        showToast("danger", `复制失败：${errorMessage(err)}`);
      }
    },
    [showToast],
  );

  const handleRevealPath = useCallback(
    async (path: string) => {
      try {
        await api.revealPath(path);
      } catch (err) {
        showToast("danger", errorMessage(err));
      }
    },
    [showToast],
  );

  const handleStartPluginBuild = useCallback(
    async (req: BuildRequest) => {
      setPluginLogs([]);
      try {
        const state = await api.startPluginBuild(req);
        setBuildState(state);
        setActiveSection("builder");
      } catch (err) {
        showToast("danger", errorMessage(err));
      }
    },
    [showToast],
  );

  const handleSaveSigningConfig = useCallback(
    async (params: {
      appleSigningIdentity: string | null;
      appleNotaryProfile: string | null;
      appleId: string | null;
      appleTeamId: string | null;
      tauriSigningKeyPath: string | null;
    }) => {
      try {
        const ov = await api.saveReleaseSigningConfig(params);
        setOverview(ov);
        showToast("success", "已保存默认 Apple 签名与发布配置");
      } catch (err) {
        showToast("danger", `保存签名配置失败：${errorMessage(err)}`);
      }
    },
    [showToast],
  );

  const handleSaveProxyConfig = useCallback(
    async (params: { enabled: boolean; url: string | null; noProxy: string | null }) => {
      try {
        const ov = await api.saveProxyConfig(params);
        setOverview(ov);
        showToast(
          "success",
          params.enabled ? "已保存并启用构建网络代理" : "已保存网络代理配置（当前已关闭）",
        );
      } catch (err) {
        showToast("danger", `保存代理配置失败：${errorMessage(err)}`);
      }
    },
    [showToast],
  );

  const handleStartAppRelease = useCallback(
    async (req: AppReleaseRequest) => {
      setAppLogs([]);
      try {
        const state = await api.startAppRelease(req);
        setBuildState(state);
        setActiveSection("app-release");
      } catch (err) {
        showToast("danger", errorMessage(err));
      }
    },
    [showToast],
  );

  const handleCancelBuild = useCallback(async () => {
    try {
      await api.cancelPluginBuild();
    } catch (err) {
      showToast("danger", errorMessage(err));
    }
  }, [showToast]);

  const handleDeleteLedger = useCallback(
    async (id: string) => {
      const next = await api.deleteIssuedLicense(id);
      setIssuedLicenses(next);
      showToast("info", "已从本地台账移除记录");
    },
    [showToast],
  );

  const keysAttentionCount = useMemo(() => {
    if (!vault) return 0;
    let count = 0;
    if (!vault.licenseKey.valid) count += 1;
    if (!vault.publisherKey.valid) count += 1;
    for (const p of vault.pluginSync) {
      if (p.status === "mismatched" || p.status === "missing_plugin_pub") count += 1;
    }
    return count;
  }, [vault]);

  const navigate = useCallback((section: NavSection, pluginSlug?: string) => {
    if (pluginSlug) setSelectedPluginSlug(pluginSlug);
    setActiveSection(section);
  }, []);

  const activeBuildKind: "app" | "plugin" | null = buildState?.running
    ? buildState.kind === "app"
      ? "app"
      : "plugin"
    : null;

  return (
    <ShellLayout
      activeSection={activeSection}
      onSelectSection={setActiveSection}
      theme={theme}
      onToggleTheme={() => setTheme((t) => (t === "dark" ? "light" : "dark"))}
      workspaceRoot={overview?.workspaceRoot ?? null}
      workspaceValid={overview?.workspaceValid ?? false}
      onChangeWorkspace={() => void handleChangeWorkspace()}
      activeBuildKind={activeBuildKind}
      keysAttentionCount={keysAttentionCount}
      proxyActive={Boolean(overview?.proxy?.enabled && overview?.proxy?.url)}
      toast={toast}
    >
      {!isTauriRuntime() && (
        <div className="mb-5">
          <StudioCallout tone="warning" title="当前处于纯浏览器预览模式">
            请使用 <code className="font-mono">pnpm pro-studio:dev</code> 启动独立 Tauri 桌面应用，以启用主应用打包、本地密钥库与 Cargo 插件构建能力。
          </StudioCallout>
        </div>
      )}

      {activeSection === "overview" && (
        <OverviewPage
          loading={loading}
          overview={overview}
          vault={vault}
          issuedCount={issuedLicenses.length}
          buildRunning={buildState?.running === true}
          onRefresh={() => void refreshAll()}
          onChangeWorkspace={() => void handleChangeWorkspace()}
          onNavigate={navigate}
          onPrebuildCli={() =>
            void handleStartPluginBuild({
              pluginSlug: selectedPluginSlug,
              pluginPath: null,
              mode: "prebuild-cli",
              target: null,
              allTargets: false,
              includeIndex: true,
              unsigned: false,
              publisher: null,
              licensePath: null,
              outPath: null,
              publisherKeyPath: null,
              version: null,
            })
          }
          onQuickAppRelease={() => {
            const rel = overview?.appRelease;
            const defaultIdentity =
              rel?.savedAppleSigningIdentity ??
              rel?.appleSigningIdentityEnv ??
              rel?.appleSigningIdentities[0]?.name ??
              null;
            void handleStartAppRelease({
              profile: "quick",
              arch: "host",
              bundles: (rel?.platform ?? "macos") === "macos" ? "dmg" : "all",
              versionBump: null,
              updater: false,
              notarize: false,
              verify: true,
              tag: false,
              push: false,
              appleSigningIdentity: defaultIdentity,
              appleNotaryProfile: rel?.savedAppleNotaryProfile ?? null,
              appleId: rel?.savedAppleId ?? null,
              applePassword: null,
              appleTeamId: rel?.savedAppleTeamId ?? null,
              tauriSigningKeyPath: rel?.savedTauriSigningKeyPath ?? null,
              tauriSigningKeyPassword: null,
            });
          }}
        />
      )}

      {activeSection === "app-release" && (
        <AppReleasePage
          overview={overview}
          buildState={buildState}
          buildLogs={appLogs}
          onStartRelease={handleStartAppRelease}
          onCancelBuild={handleCancelBuild}
          onClearLogs={() => setAppLogs([])}
          onRefreshOverview={() => void refreshAll()}
          onSaveSigningConfig={handleSaveSigningConfig}
          onSaveProxyConfig={handleSaveProxyConfig}
          onCopyText={(text, label) => void handleCopyText(text, label)}
          onRevealPath={(p) => void handleRevealPath(p)}
        />
      )}

      {activeSection === "builder" && (
        <BuilderPage
          overview={overview}
          vault={vault}
          selectedPluginSlug={selectedPluginSlug}
          onSelectPluginSlug={setSelectedPluginSlug}
          attachedLicensePath={attachedLicensePath}
          onChangeAttachedLicensePath={setAttachedLicensePath}
          issuedLicenses={issuedLicenses}
          buildState={buildState}
          buildLogs={pluginLogs}
          onStartBuild={handleStartPluginBuild}
          onCancelBuild={handleCancelBuild}
          onClearLogs={() => setPluginLogs([])}
          onSaveProxyConfig={handleSaveProxyConfig}
          onCopyText={(text, label) => void handleCopyText(text, label)}
          onRevealPath={(p) => void handleRevealPath(p)}
          onNavigate={navigate}
        />
      )}

      {activeSection === "licenses" && (
        <LicensePage
          overview={overview}
          vault={vault}
          selectedPluginSlug={selectedPluginSlug}
          onSelectPluginSlug={setSelectedPluginSlug}
          issuedLicenses={issuedLicenses}
          onIssued={(rec) => setIssuedLicenses((prev) => [rec, ...prev])}
          onDeleteRecord={handleDeleteLedger}
          onUseForBuild={(filePath) => {
            setAttachedLicensePath(filePath);
            const proPlugin = overview?.plugins.find((p) => p.requiresLicense);
            const current = overview?.plugins.find(
              (p) => p.relPath === selectedPluginSlug || p.slug === selectedPluginSlug,
            );
            if (proPlugin && (!current || !current.requiresLicense)) {
              setSelectedPluginSlug(proPlugin.relPath);
            }
            setActiveSection("builder");
            showToast("info", "已将证书附带到插件分发包构建配置");
          }}
          onInspectInVerify={(token, slug) => {
            setVerifySeed({ token, pluginSlug: slug });
            setActiveSection("verify");
          }}
          onCopyText={(text, label) => void handleCopyText(text, label)}
          onRevealPath={(p) => void handleRevealPath(p)}
          onNavigate={navigate}
          onToast={showToast}
        />
      )}

      {activeSection === "verify" && (
        <VerifyPage
          overview={overview}
          initialToken={verifySeed.token}
          initialPluginSlug={verifySeed.pluginSlug}
          onConsumeInitialToken={() =>
            setVerifySeed((prev) => ({ ...prev, token: "" }))
          }
        />
      )}

      {activeSection === "keys" && (
        <KeysPage
          overview={overview}
          vault={vault}
          onVaultUpdated={setVault}
          onRefreshAll={() => void refreshAll()}
          onCopyText={(text, label) => void handleCopyText(text, label)}
          onRevealPath={(p) => void handleRevealPath(p)}
          onToast={showToast}
        />
      )}
    </ShellLayout>
  );
};

export default App;
