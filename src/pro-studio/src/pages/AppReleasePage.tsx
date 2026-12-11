import React, { useEffect, useMemo, useState } from "react";
import {
  Badge,
  Button,
  ConfirmDialog,
  EmptyState,
  GroupButton,
  Input,
  PageHeader,
  Select,
  Switch,
} from "dishui/core";
import {
  ChevronDown,
  ChevronRight,
  Eye,
  FileArchive,
  FolderOpen,
  GitBranch,
  KeyRound,
  Play,
  RefreshCw,
  Rocket,
  Save,
  ShieldCheck,
  Square,
} from "lucide-react";
import { api, formatBytes, formatShortDate } from "../api";
import { ProxySettingsCard } from "../components/ProxySettingsCard";
import { StudioCallout } from "../components/StudioPrimitives";
import { TerminalLogViewer } from "../components/TerminalLogViewer";
import type {
  AppReleaseRequest,
  BuildLogEvent,
  BuildStateEvent,
  WorkspaceOverview,
} from "../types";

export interface AppReleasePageProps {
  overview: WorkspaceOverview | null;
  buildState: BuildStateEvent | null;
  buildLogs: BuildLogEvent[];
  onStartRelease: (req: AppReleaseRequest) => Promise<void>;
  onCancelBuild: () => Promise<void>;
  onClearLogs: () => void;
  onRefreshOverview: () => void;
  onSaveSigningConfig: (params: {
    appleSigningIdentity: string | null;
    appleNotaryProfile: string | null;
    appleId: string | null;
    appleTeamId: string | null;
    tauriSigningKeyPath: string | null;
  }) => Promise<void>;
  onSaveProxyConfig: (params: {
    enabled: boolean;
    url: string | null;
    noProxy: string | null;
  }) => Promise<void>;
  onCopyText: (text: string, label: string) => void;
  onRevealPath: (path: string) => void;
}

function previewNextVersion(current: string, mode: string, custom: string): string {
  const parts = current.split(".").map((n) => Number.parseInt(n, 10));
  const [maj = 0, min = 0, pat = 0] = parts;
  if (mode === "patch") return `${maj}.${min}.${pat + 1}`;
  if (mode === "minor") return `${maj}.${min + 1}.0`;
  if (mode === "major") return `${maj + 1}.0.0`;
  if (mode === "custom") return custom.trim() || current;
  return current;
}

const SEMVER_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;

const SIGNING_MODE_ADHOC = "__adhoc__";
const SIGNING_MODE_CUSTOM = "__custom__";

export const AppReleasePage: React.FC<AppReleasePageProps> = ({
  overview,
  buildState,
  buildLogs,
  onStartRelease,
  onCancelBuild,
  onClearLogs,
  onRefreshOverview,
  onSaveSigningConfig,
  onSaveProxyConfig,
  onCopyText,
  onRevealPath,
}) => {
  const appInfo = overview?.appRelease ?? null;
  const isMac = (appInfo?.platform ?? "macos") === "macos";
  const detectedIdentities = appInfo?.appleSigningIdentities ?? [];

  const [profile, setProfile] = useState<"quick" | "full">("quick");
  const [arch, setArch] = useState<"host" | "arm64" | "x64" | "universal">("host");
  const [bundles, setBundles] = useState<"dmg" | "app" | "all">(isMac ? "dmg" : "all");
  const [versionMode, setVersionMode] = useState<string>("none");
  const [customVersion, setCustomVersion] = useState<string>("");

  const [verify, setVerify] = useState<boolean>(true);
  const [updater, setUpdater] = useState<boolean>(false);
  const [notarize, setNotarize] = useState<boolean>(false);
  const [gitTag, setGitTag] = useState<boolean>(false);
  const [gitPush, setGitPush] = useState<boolean>(false);

  const [showSigning, setShowSigning] = useState<boolean>(true);
  const [signingSelection, setSigningSelection] = useState<string>(SIGNING_MODE_ADHOC);
  const [customSigningIdentity, setCustomSigningIdentity] = useState<string>("");
  const [appleNotaryProfile, setAppleNotaryProfile] = useState<string>("");
  const [appleId, setAppleId] = useState<string>("");
  const [appleTeamId, setAppleTeamId] = useState<string>("");
  const [applePassword, setApplePassword] = useState<string>("");
  const [tauriSigningKeyPath, setTauriSigningKeyPath] = useState<string>("");
  const [tauriSigningKeyPassword, setTauriSigningKeyPassword] = useState<string>("");
  const [signingHydrated, setSigningHydrated] = useState<boolean>(false);
  const [savingSigning, setSavingSigning] = useState<boolean>(false);

  const [confirmGitRelease, setConfirmGitRelease] = useState<boolean>(false);

  useEffect(() => {
    if (!appInfo || signingHydrated) return;
    const preferred =
      appInfo.savedAppleSigningIdentity ??
      appInfo.appleSigningIdentityEnv ??
      appInfo.appleSigningIdentities[0]?.name ??
      "";
    if (!preferred) {
      setSigningSelection(SIGNING_MODE_ADHOC);
    } else if (
      appInfo.appleSigningIdentities.some((item) => item.name === preferred || item.sha1 === preferred)
    ) {
      const matched = appInfo.appleSigningIdentities.find(
        (item) => item.name === preferred || item.sha1 === preferred,
      )!;
      setSigningSelection(matched.name);
      if (matched.teamId && !appInfo.savedAppleTeamId && !appInfo.appleTeamIdEnv) {
        setAppleTeamId(matched.teamId);
      }
    } else {
      setSigningSelection(SIGNING_MODE_CUSTOM);
      setCustomSigningIdentity(preferred);
    }
    if (appInfo.savedAppleNotaryProfile) setAppleNotaryProfile(appInfo.savedAppleNotaryProfile);
    if (appInfo.savedAppleId) setAppleId(appInfo.savedAppleId);
    if (appInfo.savedAppleTeamId) setAppleTeamId(appInfo.savedAppleTeamId);
    if (appInfo.savedTauriSigningKeyPath) setTauriSigningKeyPath(appInfo.savedTauriSigningKeyPath);
    setSigningHydrated(true);
  }, [appInfo, signingHydrated]);

  const effectiveSigningIdentity = useMemo(() => {
    if (signingSelection === SIGNING_MODE_ADHOC) return "";
    if (signingSelection === SIGNING_MODE_CUSTOM) return customSigningIdentity.trim();
    return signingSelection.trim();
  }, [signingSelection, customSigningIdentity]);

  const selectedIdentityInfo = useMemo(
    () =>
      detectedIdentities.find(
        (item) => item.name === effectiveSigningIdentity || item.sha1 === effectiveSigningIdentity,
      ) ?? null,
    [detectedIdentities, effectiveSigningIdentity],
  );

  const isDeveloperIdSelected =
    selectedIdentityInfo?.kind === "developer-id" ||
    effectiveSigningIdentity.startsWith("Developer ID Application:");
  const isAppleDevSelected =
    selectedIdentityInfo?.kind === "apple-development" ||
    effectiveSigningIdentity.startsWith("Apple Development:") ||
    effectiveSigningIdentity.startsWith("Mac Developer:");

  const anyRunning = buildState?.running === true;
  const appRunning = anyRunning && buildState?.kind === "app";
  const otherRunning = anyRunning && buildState?.kind !== "app";

  const customVersionInvalid =
    versionMode === "custom" && !SEMVER_RE.test(customVersion.trim());
  const versionBumpSpec =
    versionMode === "none"
      ? null
      : versionMode === "custom"
        ? customVersion.trim()
        : versionMode;

  const currentVersion = appInfo?.version ?? "0.1.0";
  const nextVersion = useMemo(
    () => previewNextVersion(currentVersion, versionMode, customVersion),
    [currentVersion, versionMode, customVersion],
  );

  const updaterNeedsKey =
    updater && !appInfo?.tauriUpdaterKeyEnv && !tauriSigningKeyPath.trim();
  const hasAppleIdNotaryCreds =
    Boolean(appleId.trim() || appInfo?.appleIdEnv) &&
    Boolean(appleTeamId.trim() || appInfo?.appleTeamIdEnv) &&
    Boolean(applePassword || appInfo?.applePasswordEnv);
  const notarizeNeedsCreds =
    notarize &&
    !appInfo?.appleNotaryProfileEnv &&
    !appleNotaryProfile.trim() &&
    !hasAppleIdNotaryCreds;
  const notarizeNeedsDeveloperId = notarize && isMac && !isDeveloperIdSelected;

  const canRun =
    Boolean(overview?.workspaceValid) &&
    Boolean(appInfo?.hasReleaseScript) &&
    !anyRunning &&
    !customVersionInvalid;

  const buildRequest = (overrideProfile?: "quick" | "full" | "dry-run"): AppReleaseRequest => ({
    profile: overrideProfile ?? profile,
    arch: isMac ? arch : "host",
    bundles,
    versionBump: versionBumpSpec,
    updater,
    notarize: isMac ? notarize : false,
    verify,
    tag: Boolean(versionBumpSpec) && gitTag,
    push: Boolean(versionBumpSpec) && gitTag && gitPush,
    appleSigningIdentity: effectiveSigningIdentity || null,
    appleNotaryProfile: appleNotaryProfile.trim() || null,
    appleId: appleId.trim() || null,
    applePassword: applePassword || null,
    appleTeamId: appleTeamId.trim() || null,
    tauriSigningKeyPath: tauriSigningKeyPath.trim() || null,
    tauriSigningKeyPassword: tauriSigningKeyPassword || null,
  });

  const handleSaveSigningDefaults = async () => {
    setSavingSigning(true);
    try {
      await onSaveSigningConfig({
        appleSigningIdentity: effectiveSigningIdentity || null,
        appleNotaryProfile: appleNotaryProfile.trim() || null,
        appleId: appleId.trim() || null,
        appleTeamId: appleTeamId.trim() || null,
        tauriSigningKeyPath: tauriSigningKeyPath.trim() || null,
      });
    } finally {
      setSavingSigning(false);
    }
  };

  const handleTriggerRelease = async () => {
    if (versionBumpSpec && (gitTag || gitPush)) {
      setConfirmGitRelease(true);
      return;
    }
    await onStartRelease(buildRequest());
  };

  const handleDryRun = async () => {
    await onStartRelease(buildRequest("dry-run"));
  };

  const handlePickUpdaterKey = async () => {
    const picked = await api.pickFile("选择 Tauri Updater 私钥文件 (.key)");
    if (picked) setTauriSigningKeyPath(picked);
  };

  const artifacts = appInfo?.artifacts ?? [];

  return (
    <div className="space-y-6">
      <PageHeader
        title={
          <span className="flex flex-wrap items-center gap-2">
            <span>ThoughtWorks 主应用打包</span>
            {appInfo && (
              <Badge variant="secondary" size="xs">
                v{appInfo.version}
              </Badge>
            )}
            {appInfo?.gitBranch && (
              <Badge variant="ghost" size="xs">
                <span className="inline-flex items-center gap-1 font-mono-tabular">
                  <GitBranch className="size-3" />
                  {appInfo.gitBranch}
                  {appInfo.gitCommit ? `@${appInfo.gitCommit}` : ""}
                </span>
              </Badge>
            )}
            {appInfo?.gitDirty && (
              <Badge variant="warning" size="xs" dot>
                存在未提交改动
              </Badge>
            )}
          </span>
        }
        description="执行 ThoughtWorks 桌面端安全加固编译、产物审计、SHA-256 校验与可选签名公证（复用 scripts/release.ts）。"
        actions={
          <div className="flex items-center gap-2">
            <Button
              type="button"
              variant="neutral"
              outline
              size="sm"
              disabled={!canRun}
              onClick={() => void handleDryRun()}
              leftSection={<Eye className="size-3.5" />}
            >
              预演计划 (--dry-run)
            </Button>
            {appRunning ? (
              <Button
                type="button"
                variant="destructive"
                size="sm"
                onClick={onCancelBuild}
                leftSection={<Square className="size-3.5" />}
              >
                取消打包
              </Button>
            ) : (
              <Button
                type="button"
                variant="primary"
                size="sm"
                disabled={!canRun}
                onClick={() => void handleTriggerRelease()}
                leftSection={<Play className="size-3.5" />}
              >
                开始打包发布
              </Button>
            )}
          </div>
        }
      />

      {otherRunning && (
        <StudioCallout tone="info" title="当前有 Pro 插件构建任务正在运行">
          为避免 Cargo target 目录锁冲突，请等待当前插件构建完成或取消后再启动主应用打包。
        </StudioCallout>
      )}

      {(updaterNeedsKey || notarizeNeedsCreds || notarizeNeedsDeveloperId) && (
        <StudioCallout tone="warning" title="检测到已勾选选项需要补充签名凭据">
          <ul className="list-disc space-y-1 pl-4 text-xs">
            {updaterNeedsKey && (
              <li>
                已开启自动更新产物（Updater），但未检测到{" "}
                <code className="font-mono">TAURI_SIGNING_PRIVATE_KEY</code>，请在下方「Apple 证书签名与发布凭据」指定私钥文件。
              </li>
            )}
            {notarizeNeedsDeveloperId && (
              <li>
                已开启 Apple 公证（--notarize），公证要求使用{" "}
                <code className="font-mono">Developer ID Application</code> 证书（当前为{" "}
                {effectiveSigningIdentity ? effectiveSigningIdentity : "Ad-hoc 未签名"}）。
              </li>
            )}
            {notarizeNeedsCreds && (
              <li>
                已开启 Apple 公证（--notarize），但未检测到公证凭据，请在下方填写{" "}
                <code className="font-mono">APPLE_NOTARY_PROFILE</code> 或{" "}
                <code className="font-mono">APPLE_ID + APPLE_TEAM_ID + App 专用密码</code>。
              </li>
            )}
          </ul>
        </StudioCallout>
      )}

      {/* Release Configuration Surface */}
      <div className="studio-surface space-y-5 p-5">
        {/* Row 1: Profile + Arch + Bundles */}
        <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
          <div className="space-y-1.5 lg:col-span-5">
            <label className="block text-xs font-medium text-base-content/75">编译规格</label>
            <GroupButton
              aria-label="编译规格"
              variant="segmented"
              value={profile}
              onValueChange={(v) => setProfile(v as "quick" | "full")}
              options={[
                { value: "quick", label: "快速发布 (--fast · ThinLTO)", disabled: anyRunning },
                { value: "full", label: "完整发布 (opt-level=3)", disabled: anyRunning },
              ]}
            />
            <p className="text-[11px] text-base-content/50">
              {profile === "quick"
                ? "16 codegen-units + ThinLTO，保留全部生产安全加固，适合日常高频出包。"
                : "opt-level=3 + cgu=1 极致体积与性能优化，适合正式对外大版本发布。"}
            </p>
          </div>

          {isMac && (
            <div className="space-y-1.5 lg:col-span-4">
              <label className="block text-xs font-medium text-base-content/75">macOS 架构</label>
              <GroupButton
                aria-label="macOS 目标架构"
                variant="segmented"
                value={arch}
                onValueChange={(v) => setArch(v as "host" | "arm64" | "x64" | "universal")}
                options={[
                  { value: "host", label: "本机", disabled: anyRunning },
                  { value: "arm64", label: "arm64", disabled: anyRunning },
                  { value: "x64", label: "x64", disabled: anyRunning },
                  { value: "universal", label: "Universal", disabled: anyRunning },
                ]}
              />
            </div>
          )}

          <div className={`space-y-1.5 ${isMac ? "lg:col-span-3" : "lg:col-span-7"}`}>
            <label className="block text-xs font-medium text-base-content/75">安装包格式</label>
            <Select
              aria-label="安装包格式"
              disabled={anyRunning}
              value={bundles}
              onChange={(v) => setBundles(String(v) as "dmg" | "app" | "all")}
              options={[
                { value: "dmg", label: "macOS DMG 安装镜像", detail: ".dmg" },
                { value: "app", label: "仅 .app 应用包", detail: ".app" },
                { value: "all", label: "当前平台全部格式", detail: "all" },
              ]}
            />
          </div>
        </div>

        {/* Row 2: Version Bump & Switches */}
        <div className="grid grid-cols-1 gap-4 border-t border-base-300/70 pt-4 lg:grid-cols-12">
          <div className="space-y-2 lg:col-span-5">
            <div className="flex items-center justify-between">
              <label className="text-xs font-medium text-base-content/75">版本号策略</label>
              <span className="font-mono-tabular text-xs text-base-content/60">
                {versionMode === "none"
                  ? `保持 v${currentVersion}`
                  : `v${currentVersion} → v${nextVersion}`}
              </span>
            </div>
            <Select
              aria-label="版本号策略"
              disabled={anyRunning}
              value={versionMode}
              onChange={(v) => {
                const next = String(v);
                setVersionMode(next);
                if (next === "none") {
                  setGitTag(false);
                  setGitPush(false);
                }
              }}
              options={[
                { value: "none", label: `保持当前版本 (v${currentVersion})` },
                {
                  value: "patch",
                  label: "补丁升级 (patch)",
                  detail: `→ v${previewNextVersion(currentVersion, "patch", "")}`,
                },
                {
                  value: "minor",
                  label: "次版本升级 (minor)",
                  detail: `→ v${previewNextVersion(currentVersion, "minor", "")}`,
                },
                {
                  value: "major",
                  label: "主版本升级 (major)",
                  detail: `→ v${previewNextVersion(currentVersion, "major", "")}`,
                },
                { value: "custom", label: "指定精确版本号 (x.y.z)" },
              ]}
            />
            {versionMode === "custom" && (
              <div className="space-y-1">
                <Input
                  value={customVersion}
                  disabled={anyRunning}
                  onChange={(e) => setCustomVersion(e.target.value)}
                  placeholder="例如：0.2.0"
                  variant={customVersionInvalid ? "error" : undefined}
                />
                {customVersionInvalid && (
                  <p role="alert" className="text-xs text-error">
                    请输入标准语义化版本号（如 0.2.0）。
                  </p>
                )}
              </div>
            )}
          </div>

          <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2 lg:col-span-7">
            <div className="flex items-center justify-between rounded-lg border border-base-300/80 bg-base-200/35 px-3 py-2">
              <div className="pr-2">
                <div className="flex items-center gap-1.5 text-xs font-medium text-base-content">
                  <ShieldCheck className="size-3.5 text-success" />
                  <span>构建后加固审计</span>
                </div>
                <div className="text-[11px] text-base-content/55">
                  校验零 sourcemap、无 mcp-bridge 与路径脱敏
                </div>
              </div>
              <Switch
                aria-label="构建后加固审计"
                checked={verify}
                disabled={anyRunning}
                onChange={setVerify}
              />
            </div>

            <div className="flex items-center justify-between rounded-lg border border-base-300/80 bg-base-200/35 px-3 py-2">
              <div className="pr-2">
                <div className="text-xs font-medium text-base-content">自动更新产物 (.sig)</div>
                <div className="text-[11px] text-base-content/55">
                  生成 .tar.gz 与签名，用于在线静默更新
                </div>
              </div>
              <Switch
                aria-label="生成自动更新产物"
                checked={updater}
                disabled={anyRunning}
                onChange={setUpdater}
              />
            </div>

            {isMac && (
              <div className="flex items-center justify-between rounded-lg border border-base-300/80 bg-base-200/35 px-3 py-2">
                <div className="pr-2">
                  <div className="text-xs font-medium text-base-content">Apple 公证与装订</div>
                  <div className="text-[11px] text-base-content/55">
                    提交 DMG 至 notarytool 并执行 stapler
                  </div>
                </div>
                <Switch
                  aria-label="Apple 公证与装订"
                  checked={notarize}
                  disabled={anyRunning}
                  onChange={setNotarize}
                />
              </div>
            )}

            <div className="flex items-center justify-between rounded-lg border border-base-300/80 bg-base-200/35 px-3 py-2">
              <div className="pr-2">
                <div className="text-xs font-medium text-base-content">Git Commit & Tag</div>
                <div className="text-[11px] text-base-content/55">
                  {versionMode === "none"
                    ? "需先选择版本升级策略"
                    : `自动提交 chore: v${nextVersion} 并打标签`}
                </div>
              </div>
              <div className="flex items-center gap-2">
                <Switch
                  aria-label="Git Commit 和 Tag"
                  checked={gitTag}
                  disabled={anyRunning || versionMode === "none"}
                  onChange={(checked) => {
                    setGitTag(checked);
                    if (!checked) setGitPush(false);
                  }}
                />
              </div>
            </div>

            {gitTag && versionMode !== "none" && (
              <div className="flex items-center justify-between rounded-lg border border-warning/40 bg-warning/10 px-3 py-2 sm:col-span-2">
                <div className="pr-2">
                  <div className="text-xs font-medium text-base-content">
                    推送提交与 Tag 至 origin (--push)
                  </div>
                  <div className="text-[11px] text-base-content/65">
                    构建成功后自动执行 git push origin HEAD v{nextVersion}
                  </div>
                </div>
                <Switch
                  aria-label="推送到远程仓库"
                  checked={gitPush}
                  disabled={anyRunning}
                  onChange={setGitPush}
                />
              </div>
            )}
          </div>
        </div>

        {/* Apple Signing & Notarization Configuration */}
        <div className="border-t border-base-300/70 pt-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <button
              type="button"
              onClick={() => setShowSigning((s) => !s)}
              className="flex cursor-pointer items-center gap-1.5 text-xs font-medium text-base-content/80 hover:text-base-content"
            >
              {showSigning ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
              <KeyRound className="size-3.5 text-primary" />
              <span>Apple 证书签名与发布凭据</span>
              {isDeveloperIdSelected ? (
                <Badge variant="success" size="xs" className="ml-1">
                  Developer ID · 可对外公证发布
                </Badge>
              ) : isAppleDevSelected ? (
                <Badge variant="info" size="xs" className="ml-1">
                  Apple Development · 固定开发签名
                </Badge>
              ) : effectiveSigningIdentity ? (
                <Badge variant="secondary" size="xs" className="ml-1">
                  自定义签名证书
                </Badge>
              ) : (
                <Badge variant="ghost" size="xs" className="ml-1">
                  Ad-hoc（未选证书）
                </Badge>
              )}
              {appInfo?.tauriUpdaterKeyEnv && (
                <Badge variant="success" size="xs">
                  已检测到 Updater Key
                </Badge>
              )}
            </button>

            {showSigning && (
              <div className="flex items-center gap-1.5">
                {isMac && (
                  <Button
                    type="button"
                    size="xs"
                    variant="ghost"
                    disabled={anyRunning}
                    onClick={onRefreshOverview}
                    leftSection={<RefreshCw className="size-3" />}
                  >
                    刷新钥匙串证书 ({detectedIdentities.length})
                  </Button>
                )}
                <Button
                  type="button"
                  size="xs"
                  variant="neutral"
                  outline
                  disabled={anyRunning || savingSigning}
                  onClick={() => void handleSaveSigningDefaults()}
                  leftSection={<Save className="size-3" />}
                >
                  {savingSigning ? "保存中…" : "保存为默认配置"}
                </Button>
              </div>
            )}
          </div>

          {showSigning && (
            <div className="mt-3 space-y-3.5">
              {isMac && (
                <div className="space-y-2 rounded-lg border border-base-300/80 bg-base-200/30 p-3">
                  <div className="grid grid-cols-1 gap-3 md:grid-cols-12">
                    <div className="space-y-1.5 md:col-span-8">
                      <label className="block text-xs font-medium text-base-content/75">
                        macOS 代码签名证书（APPLE_SIGNING_IDENTITY）
                      </label>
                      <Select
                        aria-label="macOS 代码签名证书"
                        disabled={anyRunning}
                        value={signingSelection}
                        onChange={(v) => {
                          const next = String(v);
                          setSigningSelection(next);
                          const matched = detectedIdentities.find((item) => item.name === next);
                          if (matched?.teamId && !appleTeamId.trim()) {
                            setAppleTeamId(matched.teamId);
                          }
                        }}
                        options={[
                          ...detectedIdentities.map((item) => ({
                            value: item.name,
                            label: item.name,
                            detail:
                              item.kind === "developer-id"
                                ? `Developer ID · 可公证 (${item.sha1.slice(0, 8)})`
                                : item.kind === "apple-development"
                                  ? `开发证书 (${item.sha1.slice(0, 8)})`
                                  : `自签名 (${item.sha1.slice(0, 8)})`,
                          })),
                          {
                            value: SIGNING_MODE_CUSTOM,
                            label: "手动输入证书名称或 SHA-1 指纹…",
                            detail: "custom",
                          },
                          {
                            value: SIGNING_MODE_ADHOC,
                            label: "不使用证书（Ad-hoc 本地签名）",
                            detail: "ad-hoc",
                          },
                        ]}
                      />
                    </div>

                    <div className="space-y-1.5 md:col-span-4">
                      <label className="block text-xs font-medium text-base-content/75">
                        Team ID（APPLE_TEAM_ID）
                      </label>
                      <Input
                        value={appleTeamId}
                        disabled={anyRunning}
                        onChange={(e) => setAppleTeamId(e.target.value)}
                        placeholder={
                          selectedIdentityInfo?.teamId ??
                          appInfo?.appleTeamIdEnv ??
                          "例如：56353MUZ8T"
                        }
                      />
                    </div>
                  </div>

                  {signingSelection === SIGNING_MODE_CUSTOM && (
                    <Input
                      value={customSigningIdentity}
                      disabled={anyRunning}
                      onChange={(e) => setCustomSigningIdentity(e.target.value)}
                      placeholder="输入完整的 Developer ID Application: ... 或 40 位 SHA-1 证书指纹"
                    />
                  )}

                  {isAppleDevSelected && (
                    <p className="text-[11px] text-base-content/65">
                      当前为 <code className="font-mono">Apple Development</code> 个人开发证书：打包后会使用固定代码签名（本机重装不再重复弹钥匙串授权，适合自用与内测）。如需面向公网分发并开启 Apple 公证，请在 Xcode → Accounts → Manage Certificates 申请并切换为{" "}
                      <code className="font-mono">Developer ID Application</code> 证书。
                    </p>
                  )}
                  {isDeveloperIdSelected && (
                    <p className="text-[11px] text-success">
                      已选用 <code className="font-mono">Developer ID Application</code> 正式发布证书，将启用 Hardened Runtime 签名；配合下方公证凭据并开启「Apple 公证与装订」即可生成可公开发布的 DMG。
                    </p>
                  )}
                </div>
              )}

              <div className="grid grid-cols-1 gap-3.5 md:grid-cols-2">
                {isMac && (
                  <>
                    <div className="space-y-1.5">
                      <label className="block text-xs font-medium text-base-content/70">
                        公证钥匙串 Profile（APPLE_NOTARY_PROFILE，推荐）
                      </label>
                      <Input
                        value={appleNotaryProfile}
                        disabled={anyRunning}
                        onChange={(e) => setAppleNotaryProfile(e.target.value)}
                        placeholder={
                          appInfo?.appleNotaryProfileEnv ??
                          "xcrun notarytool store-credentials 保存的 profile 名称"
                        }
                      />
                    </div>

                    <div className="space-y-1.5">
                      <label className="block text-xs font-medium text-base-content/70">
                        或使用 Apple ID 公证（APPLE_ID）
                      </label>
                      <Input
                        value={appleId}
                        disabled={anyRunning}
                        onChange={(e) => setAppleId(e.target.value)}
                        placeholder={appInfo?.appleIdEnv ?? "your@icloud.com（填写 Profile 时可留空）"}
                      />
                    </div>

                    <div className="space-y-1.5 md:col-span-2">
                      <label className="block text-xs font-medium text-base-content/70">
                        App 专用密码（APPLE_PASSWORD，仅当使用 Apple ID 公证时填写，不落盘、日志自动脱敏）
                      </label>
                      <Input
                        type="password"
                        value={applePassword}
                        disabled={anyRunning}
                        onChange={(e) => setApplePassword(e.target.value)}
                        placeholder={
                          appInfo?.applePasswordEnv
                            ? "已从环境变量检测到 APPLE_PASSWORD（留空即复用）"
                            : "xxxx-xxxx-xxxx-xxxx（在 account.apple.com 生成）"
                        }
                      />
                    </div>
                  </>
                )}

                <div className="space-y-1.5">
                  <label className="block text-xs font-medium text-base-content/70">
                    Tauri Updater 私钥文件（TAURI_SIGNING_PRIVATE_KEY）
                  </label>
                  <div className="flex items-center gap-2">
                    <Input
                      value={tauriSigningKeyPath}
                      disabled={anyRunning}
                      onChange={(e) => setTauriSigningKeyPath(e.target.value)}
                      placeholder="选择 minisign 私钥文件路径（内容绝不输出到日志）"
                      className="flex-1"
                    />
                    <Button
                      type="button"
                      size="sm"
                      variant="neutral"
                      outline
                      disabled={anyRunning}
                      onClick={handlePickUpdaterKey}
                    >
                      浏览…
                    </Button>
                  </div>
                </div>

                <div className="space-y-1.5">
                  <label className="block text-xs font-medium text-base-content/70">
                    Updater 私钥密码（可选）
                  </label>
                  <Input
                    type="password"
                    value={tauriSigningKeyPassword}
                    disabled={anyRunning}
                    onChange={(e) => setTauriSigningKeyPassword(e.target.value)}
                    placeholder="TAURI_SIGNING_PRIVATE_KEY_PASSWORD"
                  />
                </div>
              </div>
            </div>
          )}
        </div>

        {/* Network Proxy Configuration */}
        <ProxySettingsCard
          proxy={overview?.proxy ?? null}
          envProxyDetected={overview?.envProxyDetected ?? null}
          disabled={anyRunning}
          onSaveProxyConfig={onSaveProxyConfig}
        />
      </div>

      {/* Live Streaming Release Console */}
      <TerminalLogViewer
        title="主应用打包日志"
        emptyMessage="点击「预演计划 (--dry-run)」查看构建参数，或点击「开始打包发布」启动 ThoughtWorks 桌面端编译与审计。"
        copyLabel="主应用构建日志"
        heightClassName="h-[280px]"
        badgeKind="app"
        runningLabel="打包进行中"
        succeededLabel="打包成功"
        failedLabel="打包失败"
        buildState={buildState}
        running={appRunning}
        logs={buildLogs}
        onCopyText={onCopyText}
        onClearLogs={onClearLogs}
      />

      {/* Release Artifacts Table */}
      <section className="space-y-2.5">
        <div className="flex items-center justify-between">
          <div>
            <h2 className="text-sm font-semibold text-base-content">
              主应用发行产物 ({artifacts.length})
            </h2>
            <p className="text-xs text-base-content/55">
              目标目录：<span className="font-mono-tabular">{appInfo?.targetDir ?? "—"}</span>
            </p>
          </div>
          {appInfo?.targetDir && (
            <Button
              type="button"
              size="xs"
              variant="neutral"
              outline
              onClick={() => onRevealPath(appInfo.targetDir)}
              leftSection={<FolderOpen className="size-3.5" />}
            >
              打开 target 目录
            </Button>
          )}
        </div>

        {artifacts.length === 0 ? (
          <EmptyState
            fill={false}
            icon={<FileArchive />}
            title="尚未扫描到发行产物"
            description="执行一次主应用打包后，生成的 .dmg、.app、更新包与 .sha256 校验文件将汇总显示在这里。"
            action={
              <Button
                type="button"
                size="sm"
                variant="primary"
                disabled={!canRun}
                onClick={() => void handleTriggerRelease()}
                leftSection={<Rocket className="size-3.5" />}
              >
                立即开始快速打包
              </Button>
            }
          />
        ) : (
          <div className="studio-surface overflow-x-auto">
            <table className="w-full border-collapse text-left text-sm">
              <thead>
                <tr className="border-b border-base-300 bg-base-200/45 text-xs font-medium text-base-content/60">
                  <th className="px-4 py-2.5">产物名称</th>
                  <th className="px-4 py-2.5">类型</th>
                  <th className="px-4 py-2.5">架构</th>
                  <th className="px-4 py-2.5 text-right">大小</th>
                  <th className="px-4 py-2.5">更新时间</th>
                  <th className="px-4 py-2.5 text-right">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-base-300/70">
                {artifacts.map((art) => (
                  <tr key={art.path} className="hover:bg-base-200/30">
                    <td className="font-mono-tabular px-4 py-2.5 text-xs font-medium text-base-content">
                      {art.name}
                    </td>
                    <td className="px-4 py-2.5">
                      <Badge
                        size="xs"
                        variant={
                          art.kind === "dmg" || art.kind === "installer"
                            ? "primary"
                            : art.kind === "app"
                              ? "success"
                              : art.kind === "updater"
                                ? "info"
                                : "secondary"
                        }
                      >
                        {art.kind}
                      </Badge>
                    </td>
                    <td className="font-mono-tabular px-4 py-2.5 text-xs text-base-content/70">
                      {art.arch}
                    </td>
                    <td className="font-mono-tabular px-4 py-2.5 text-right text-xs text-base-content/75">
                      {formatBytes(art.sizeBytes)}
                    </td>
                    <td className="font-mono-tabular px-4 py-2.5 text-xs text-base-content/60">
                      {formatShortDate(art.modifiedAt)}
                    </td>
                    <td className="px-4 py-2.5 text-right">
                      <div className="inline-flex items-center gap-1">
                        <Button
                          type="button"
                          size="xs"
                          variant="ghost"
                          onClick={() => onCopyText(art.path, "产物路径")}
                        >
                          复制路径
                        </Button>
                        <Button
                          type="button"
                          size="xs"
                          variant="ghost"
                          onClick={() => onRevealPath(art.path)}
                        >
                          在访达中显示
                        </Button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      <ConfirmDialog
        open={confirmGitRelease}
        onClose={() => setConfirmGitRelease(false)}
        onConfirm={async () => {
          await onStartRelease(buildRequest());
        }}
        title="确认执行版本变更与 Git 发布操作"
        objectName={`ThoughtWorks v${nextVersion}`}
        consequence={
          gitPush
            ? `将把版本号修改为 v${nextVersion}、构建安装包、创建 Git 提交与标签，并推送至 origin 远程仓库。`
            : `将把版本号修改为 v${nextVersion}、构建安装包，并在本地创建 Git 发布提交与标签 v${nextVersion}。`
        }
        confirmLabel="确认并开始打包"
        cancelLabel="取消"
      />
    </div>
  );
};
