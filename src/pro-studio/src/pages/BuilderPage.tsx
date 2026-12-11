import React, { useEffect, useMemo, useState } from "react";
import {
  Badge,
  Button,
  EmptyState,
  GroupButton,
  Input,
  PageHeader,
  Select,
  Switch,
} from "dishui/core";
import { ProxySettingsCard } from "../components/ProxySettingsCard";
import { StudioCallout } from "../components/StudioPrimitives";
import { TerminalLogViewer } from "../components/TerminalLogViewer";
import {
  FileArchive,
  FolderOpen,
  Hammer,
  Play,
  Square,
  Wrench,
} from "lucide-react";
import { api, formatBytes, formatShortDate } from "../api";
import type {
  BuildLogEvent,
  BuildRequest,
  BuildStateEvent,
  IssuedLicenseRecord,
  NavSection,
  VaultStatus,
  WorkspaceOverview,
} from "../types";

export interface BuilderPageProps {
  overview: WorkspaceOverview | null;
  vault: VaultStatus | null;
  selectedPluginSlug: string;
  onSelectPluginSlug: (slug: string) => void;
  attachedLicensePath: string;
  onChangeAttachedLicensePath: (path: string) => void;
  issuedLicenses: IssuedLicenseRecord[];
  buildState: BuildStateEvent | null;
  buildLogs: BuildLogEvent[];
  onStartBuild: (req: BuildRequest) => Promise<void>;
  onCancelBuild: () => Promise<void>;
  onClearLogs: () => void;
  onSaveProxyConfig: (params: {
    enabled: boolean;
    url: string | null;
    noProxy: string | null;
  }) => Promise<void>;
  onCopyText: (text: string, label: string) => void;
  onRevealPath: (path: string) => void;
  onNavigate: (section: NavSection) => void;
}

const PLUGIN_SEMVER_RE =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;
const PUBLISHER_ID_RE = /^[a-z0-9][a-z0-9_-]*$/;

type TierFilter = "all" | "pro" | "official" | "partner";
type VersionMode =
  | "none"
  | "artifact-patch"
  | "artifact-minor"
  | "patch"
  | "minor"
  | "major"
  | "custom";

function tierTag(tier: string): string {
  if (tier === "pro") return "Pro";
  if (tier === "partner") return "Partner";
  return "Official";
}

function tierBadgeVariant(tier: string): "primary" | "info" | "secondary" {
  if (tier === "pro") return "primary";
  if (tier === "partner") return "info";
  return "secondary";
}

function bumpSemver(base: string, bump: "patch" | "minor" | "major"): string {
  const core = base.split(/[-+]/)[0] ?? base;
  const [maj = 0, min = 0, pat = 0] = core.split(".").map((n) => Number.parseInt(n, 10) || 0);
  if (bump === "major") return `${maj + 1}.0.0`;
  if (bump === "minor") return `${maj}.${min + 1}.0`;
  return `${maj}.${min}.${pat + 1}`;
}

function comparePluginSemver(a: string, b: string): number {
  const parse = (raw: string) => {
    const withoutBuild = raw.trim().split("+")[0] ?? "";
    const dash = withoutBuild.indexOf("-");
    const core = dash >= 0 ? withoutBuild.slice(0, dash) : withoutBuild;
    const pre = dash >= 0 ? withoutBuild.slice(dash + 1).split(".") : [];
    const [maj = 0, min = 0, pat = 0] = core.split(".").map((n) => Number.parseInt(n, 10) || 0);
    return { maj, min, pat, pre };
  };
  const pa = parse(a);
  const pb = parse(b);
  if (pa.maj !== pb.maj) return pa.maj - pb.maj;
  if (pa.min !== pb.min) return pa.min - pb.min;
  if (pa.pat !== pb.pat) return pa.pat - pb.pat;
  if (pa.pre.length === 0 && pb.pre.length === 0) return 0;
  if (pa.pre.length === 0) return 1;
  if (pb.pre.length === 0) return -1;
  const len = Math.max(pa.pre.length, pb.pre.length);
  for (let i = 0; i < len; i++) {
    const ia = pa.pre[i];
    const ib = pb.pre[i];
    if (ia === undefined) return -1;
    if (ib === undefined) return 1;
    const na = /^\d+$/.test(ia) ? Number.parseInt(ia, 10) : null;
    const nb = /^\d+$/.test(ib) ? Number.parseInt(ib, 10) : null;
    if (na !== null && nb !== null) {
      if (na !== nb) return na - nb;
    } else if (na !== null) {
      return -1;
    } else if (nb !== null) {
      return 1;
    } else if (ia !== ib) {
      return ia < ib ? -1 : 1;
    }
  }
  return 0;
}

function previewNextPluginVersion(
  current: string | null | undefined,
  latestArtifact: string | null | undefined,
  mode: VersionMode,
  custom: string,
): string {
  const base = current?.trim() ?? "";
  if (!base) return custom.trim() || "—";
  if (mode === "custom") return custom.trim() || base;
  if (mode === "none") return base;
  if (mode === "artifact-patch") {
    return bumpSemver(latestArtifact?.trim() || base, "patch");
  }
  if (mode === "artifact-minor") {
    return bumpSemver(latestArtifact?.trim() || base, "minor");
  }
  return bumpSemver(base, mode);
}

export const BuilderPage: React.FC<BuilderPageProps> = ({
  overview,
  vault,
  selectedPluginSlug,
  onSelectPluginSlug,
  attachedLicensePath,
  onChangeAttachedLicensePath,
  issuedLicenses,
  buildState,
  buildLogs,
  onStartBuild,
  onCancelBuild,
  onClearLogs,
  onSaveProxyConfig,
  onCopyText,
  onRevealPath,
  onNavigate,
}) => {
  const plugins = overview?.plugins ?? [];
  const activePlugin = useMemo(
    () =>
      plugins.find((p) => p.relPath === selectedPluginSlug || p.slug === selectedPluginSlug) ??
      plugins[0] ??
      null,
    [plugins, selectedPluginSlug],
  );

  const [tierFilter, setTierFilter] = useState<TierFilter>("all");
  const [mode, setMode] = useState<"dist" | "package" | "dev">("dist");
  const [targetChoice, setTargetChoice] = useState<string>("__host__");
  const [versionMode, setVersionMode] = useState<VersionMode>("none");
  const [customVersion, setCustomVersion] = useState<string>("");
  const [includeIndex, setIncludeIndex] = useState<boolean>(true);
  const [signPackage, setSignPackage] = useState<boolean>(true);
  const [publisherOverride, setPublisherOverride] = useState<string>("");
  const [customPublisherKeyPath, setCustomPublisherKeyPath] = useState<string>("");
  const [outPath, setOutPath] = useState<string>("");

  const tierCounts = useMemo(() => {
    let pro = 0;
    let official = 0;
    let partner = 0;
    for (const p of plugins) {
      if (p.tier === "pro") pro += 1;
      else if (p.tier === "partner") partner += 1;
      else official += 1;
    }
    return { all: plugins.length, pro, official, partner };
  }, [plugins]);

  const filteredPlugins = useMemo(() => {
    if (tierFilter === "all") return plugins;
    const list = plugins.filter((p) => p.tier === tierFilter);
    if (activePlugin && !list.some((p) => p.relPath === activePlugin.relPath)) {
      return [activePlugin, ...list];
    }
    return list;
  }, [plugins, tierFilter, activePlugin]);

  useEffect(() => {
    setTargetChoice("__host__");
    setOutPath("");
    setCustomPublisherKeyPath("");
    if (!activePlugin) return;
    setPublisherOverride(activePlugin.publisherNamespace || "thoughtworks");
    if (activePlugin.requiresLicense) {
      setSignPackage(true);
    } else if (activePlugin.tier === "partner") {
      setSignPackage(false);
    } else {
      setSignPackage(vault?.publisherKey.valid === true);
    }
  }, [activePlugin?.relPath]);

  useEffect(() => {
    setVersionMode("none");
    setCustomVersion("");
  }, [activePlugin?.relPath, activePlugin?.version]);

  const anyRunning = buildState?.running === true;
  const running = anyRunning && buildState?.kind === "plugin";
  const appRunning = anyRunning && buildState?.kind === "app";
  const hostTarget = overview?.toolchain.hostTarget ?? null;

  const targetOptions = useMemo(() => {
    const opts: Array<{ value: string; label: string; detail?: string }> = [
      {
        value: "__host__",
        label: hostTarget ? `本机目标 (${hostTarget})` : "本机目标（自动识别）",
      },
    ];
    for (const t of activePlugin?.targets ?? []) {
      if (t !== hostTarget) {
        opts.push({ value: t, label: t });
      }
    }
    opts.push({
      value: "__all__",
      label: "全部声明目标 (--all-targets)",
      detail: `${activePlugin?.targets.length ?? 0} 个平台`,
    });
    return opts;
  }, [activePlugin, hostTarget]);

  const currentVersion = activePlugin?.version ?? null;
  const latestArtifactVersion = activePlugin?.latestArtifactVersion ?? null;
  const artifactVersionAhead = Boolean(
    activePlugin?.artifactVersionAhead && latestArtifactVersion,
  );
  const artifactNextPatch = latestArtifactVersion
    ? bumpSemver(latestArtifactVersion, "patch")
    : null;
  const artifactNextMinor = latestArtifactVersion
    ? bumpSemver(latestArtifactVersion, "minor")
    : null;
  const customVersionInvalid =
    versionMode === "custom" && !PLUGIN_SEMVER_RE.test(customVersion.trim());
  const nextVersion = useMemo(
    () =>
      previewNextPluginVersion(
        currentVersion,
        latestArtifactVersion,
        versionMode,
        customVersion,
      ),
    [currentVersion, latestArtifactVersion, versionMode, customVersion],
  );
  const versionBumpSpec =
    versionMode === "none"
      ? null
      : versionMode === "custom"
        ? customVersion.trim()
        : versionMode === "artifact-patch" || versionMode === "artifact-minor"
          ? nextVersion
          : versionMode;
  const nextVersionNotAheadOfArtifact =
    artifactVersionAhead &&
    latestArtifactVersion !== null &&
    PLUGIN_SEMVER_RE.test(nextVersion) &&
    comparePluginSemver(nextVersion, latestArtifactVersion) <= 0;
  const effectiveSign = activePlugin?.requiresLicense ? true : signPackage;
  const effectiveUnsigned = mode !== "dev" && !effectiveSign;
  const trimmedPublisher = publisherOverride.trim();
  const publisherInvalid =
    mode !== "dev" &&
    effectiveSign &&
    trimmedPublisher.length > 0 &&
    !PUBLISHER_ID_RE.test(trimmedPublisher);
  const publisherMismatch =
    mode !== "dev" &&
    effectiveSign &&
    Boolean(activePlugin) &&
    trimmedPublisher.length > 0 &&
    !activePlugin!.id.startsWith(`${trimmedPublisher}.`);

  const pluginSync = activePlugin?.requiresLicense
    ? vault?.pluginSync.find((p) => p.slug === activePlugin.slug)
    : undefined;
  const hasCustomPubKey = customPublisherKeyPath.trim().length > 0;
  const missingPublisherKey =
    mode !== "dev" && effectiveSign && !hasCustomPubKey && !vault?.publisherKey.valid;
  const missingPluginPub =
    mode !== "dev" && Boolean(activePlugin?.requiresLicense) && !pluginSync?.pluginPublicKey;
  const missingWasmTarget =
    Boolean(activePlugin?.hasWasm) && Boolean(overview && !overview.toolchain.wasmTargetInstalled);
  const packageExt = activePlugin?.ecosystem === "openidea" ? ".oiplugin" : ".thoughtplugin";

  const canBuild =
    Boolean(overview?.workspaceValid) &&
    Boolean(activePlugin) &&
    !anyRunning &&
    !missingPublisherKey &&
    !missingPluginPub &&
    !missingWasmTarget &&
    !customVersionInvalid &&
    !publisherInvalid &&
    !publisherMismatch;

  const handleStart = async () => {
    if (!activePlugin || customVersionInvalid || publisherInvalid || publisherMismatch) return;
    await onStartBuild({
      pluginSlug: activePlugin.slug,
      pluginPath: activePlugin.relPath,
      mode,
      target:
        !activePlugin.hasSidecar || targetChoice === "__host__" || targetChoice === "__all__"
          ? null
          : targetChoice,
      allTargets: activePlugin.hasSidecar && targetChoice === "__all__",
      includeIndex: effectiveUnsigned ? false : includeIndex,
      unsigned: effectiveUnsigned,
      publisher: effectiveUnsigned ? null : trimmedPublisher || activePlugin.publisherNamespace,
      licensePath:
        mode === "dist" && activePlugin.requiresLicense && attachedLicensePath.trim()
          ? attachedLicensePath.trim()
          : null,
      outPath: mode === "dist" && outPath.trim() ? outPath.trim() : null,
      publisherKeyPath: effectiveUnsigned
        ? null
        : customPublisherKeyPath.trim() || null,
      version: versionBumpSpec,
    });
  };

  const handlePrebuildCli = async () => {
    await onStartBuild({
      pluginSlug: activePlugin?.slug ?? "browser-pro",
      pluginPath: activePlugin?.relPath ?? null,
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
    });
  };

  const handlePickPublisherKey = async () => {
    const picked = await api.pickFile("选择发布者签名私钥 (.key)");
    if (picked) setCustomPublisherKeyPath(picked);
  };

  const handlePickLicense = async () => {
    const picked = await api.pickFile("选择要附带的 .twlic 证书文件", [
      { name: "ThoughtWorks License", extensions: ["twlic"] },
    ]);
    if (picked) onChangeAttachedLicensePath(picked);
  };

  const handlePickOut = async () => {
    const defaultName = activePlugin
      ? `${activePlugin.id}-${nextVersion}-dist.zip`
      : "plugin-dist.zip";
    const picked = await api.saveFile("选择分发包输出路径", defaultName, [
      { name: "ZIP Archive", extensions: ["zip"] },
    ]);
    if (picked) setOutPath(picked);
  };

  const recentFileLicenses = issuedLicenses.filter((r) => Boolean(r.filePath)).slice(0, 6);

  return (
    <div className="space-y-6">
      <PageHeader
        title={
          <span className="flex flex-wrap items-center gap-2">
            <span>本地插件构建与打包</span>
            {activePlugin && (
              <>
                <Badge variant={tierBadgeVariant(activePlugin.tier)} size="xs">
                  {activePlugin.name}
                </Badge>
                <Badge variant="secondary" size="xs">
                  v{activePlugin.version}
                </Badge>
                {artifactVersionAhead && latestArtifactVersion && (
                  <Badge variant="warning" size="xs" dot>
                    dist 已有 v{latestArtifactVersion}
                  </Badge>
                )}
              </>
            )}
          </span>
        }
        description="支持 Pro、Official 与 Partner 本地插件的编译、打包与离线分发（自动适配 Sidecar / WASM / Web / 声明式插件）。"
        actions={
          <div className="flex items-center gap-2">
            <Button
              type="button"
              variant="neutral"
              outline
              size="sm"
              disabled={!overview?.workspaceValid || running}
              onClick={handlePrebuildCli}
              leftSection={<Wrench className="size-3.5" />}
            >
              预编译打包 CLI
            </Button>
            {running ? (
              <Button
                type="button"
                variant="destructive"
                size="sm"
                onClick={onCancelBuild}
                leftSection={<Square className="size-3.5" />}
              >
                取消构建
              </Button>
            ) : (
              <Button
                type="button"
                variant="primary"
                size="sm"
                disabled={!canBuild}
                onClick={handleStart}
                leftSection={<Play className="size-3.5" />}
              >
                开始构建与打包
              </Button>
            )}
          </div>
        }
      />

      {appRunning && (
        <StudioCallout tone="info" title="当前有 ThoughtWorks 主应用打包任务正在运行">
          为避免 Cargo 编译锁冲突，请等待主应用打包完成或取消后再启动插件构建。
        </StudioCallout>
      )}

      {/* Pre-flight diagnostic callouts */}
      {(missingPublisherKey || missingPluginPub || missingWasmTarget) && (
        <StudioCallout
          tone="warning"
          title="构建前需完成环境或密钥配置"
          action={
            missingPublisherKey || missingPluginPub ? (
              <Button type="button" size="xs" variant="primary" onClick={() => onNavigate("keys")}>
                前往密钥管理
              </Button>
            ) : undefined
          }
        >
          <ul className="list-disc space-y-1 pl-4 text-xs">
            {missingPublisherKey && (
              <li>
                缺少发布打包密钥（package-signing.key），无法为 {packageExt} 签名；
                {!activePlugin?.requiresLicense && "非 Pro 插件也可关闭下方「发布者签名」以输出无签名本地包。"}
              </li>
            )}
            {missingPluginPub && (
              <li>
                Pro 插件目录尚未配置有效的 <code className="font-mono">license.pub</code> 公钥。
              </li>
            )}
            {missingWasmTarget && (
              <li>
                当前插件包含 Rust/WASM 组件，缺少目标 <code className="font-mono">wasm32-wasip2</code>，请执行{" "}
                <code className="font-mono">rustup target add wasm32-wasip2</code>。
              </li>
            )}
          </ul>
        </StudioCallout>
      )}

      {/* Build configuration card */}
      <div className="studio-surface p-5 space-y-5">
        <div className="space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <label className="block text-xs font-medium text-base-content/75">
              目标本地插件
            </label>
            <GroupButton
              aria-label="按插件类别筛选"
              variant="segmented"
              value={tierFilter}
              onValueChange={(v) => {
                const next = v as TierFilter;
                setTierFilter(next);
                if (next !== "all" && activePlugin && activePlugin.tier !== next) {
                  const firstMatch = plugins.find((p) => p.tier === next);
                  if (firstMatch) onSelectPluginSlug(firstMatch.relPath);
                }
              }}
              options={[
                { value: "all", label: `全部 (${tierCounts.all})`, disabled: running },
                { value: "pro", label: `Pro (${tierCounts.pro})`, disabled: running },
                { value: "official", label: `Official (${tierCounts.official})`, disabled: running },
                { value: "partner", label: `Partner (${tierCounts.partner})`, disabled: running },
              ]}
            />
          </div>

          <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
            <div className="space-y-1.5">
              <Select
                aria-label="目标本地插件"
                disabled={running || filteredPlugins.length === 0}
                value={activePlugin?.relPath ?? ""}
                onChange={(val) => onSelectPluginSlug(String(val))}
                options={filteredPlugins.map((p) => ({
                  value: p.relPath,
                  label: `[${tierTag(p.tier)}] ${p.name} (v${p.version})`,
                  detail:
                    p.artifactVersionAhead && p.latestArtifactVersion
                      ? `dist 已有 v${p.latestArtifactVersion} · ${p.id} · ${p.relPath}`
                      : `${p.id} · ${p.relPath}`,
                }))}
                placeholder="选择插件"
              />
              {activePlugin && (
                <div className="flex flex-wrap items-center gap-1.5 pt-0.5 text-[11px] text-base-content/60">
                  <Badge variant={tierBadgeVariant(activePlugin.tier)} size="xs">
                    {tierTag(activePlugin.tier)}
                  </Badge>
                  <span className="font-mono-tabular">plugins/{activePlugin.relPath}</span>
                  <span>·</span>
                  <span>
                    {[
                      activePlugin.hasSidecar ? "Sidecar" : null,
                      activePlugin.hasWasm ? "WASM" : null,
                      activePlugin.hasWeb ? "Web" : null,
                    ]
                      .filter(Boolean)
                      .join(" + ") || "声明式"}
                  </span>
                  <span>·</span>
                  <span className="font-mono-tabular">{packageExt}</span>
                </div>
              )}
            </div>

            <div className="space-y-1.5">
              <GroupButton
                aria-label="打包模式"
                variant="segmented"
                value={mode}
                onValueChange={(v) => setMode(v as "dist" | "package" | "dev")}
                options={[
                  { value: "dist", label: "分发压缩包 (-dist.zip)", disabled: running },
                  { value: "package", label: `插件包 (${packageExt})`, disabled: running },
                  { value: "dev", label: "开发挂载 (--dev)", disabled: running },
                ]}
              />
            </div>
          </div>
        </div>

        <div className="space-y-3 border-t border-base-300/70 pt-4">
          {artifactVersionAhead && latestArtifactVersion && activePlugin && (
            <StudioCallout
              tone={
                mode !== "dev" && nextVersionNotAheadOfArtifact ? "warning" : "info"
              }
              title={
                mode === "dev"
                  ? `源码版本（v${currentVersion}）低于 dist/ 历史产物（v${latestArtifactVersion}）`
                  : nextVersionNotAheadOfArtifact
                    ? `检测到 dist/ 已有更高版本产物（v${latestArtifactVersion} > 源码 v${currentVersion}）`
                    : `本次打包将直接发布 v${nextVersion} 并同步更新源码版本`
              }
              action={
                mode !== "dev" && nextVersionNotAheadOfArtifact && artifactNextPatch ? (
                  <div className="flex flex-wrap items-center gap-1.5">
                    <Button
                      type="button"
                      size="xs"
                      variant="primary"
                      disabled={running}
                      onClick={() => setVersionMode("artifact-patch")}
                    >
                      递增至 v{artifactNextPatch}
                    </Button>
                    <Button
                      type="button"
                      size="xs"
                      variant="neutral"
                      outline
                      disabled={running}
                      onClick={() => {
                        setVersionMode("custom");
                        setCustomVersion(latestArtifactVersion);
                      }}
                    >
                      对齐 v{latestArtifactVersion}
                    </Button>
                  </div>
                ) : undefined
              }
            >
              {mode === "dev" ? (
                <p className="text-xs">
                  开发挂载（<code className="font-mono">--dev</code>）读取{" "}
                  <code className="font-mono">plugins/{activePlugin.relPath}/plugin.toml</code>
                  ；如需让源码与历史产物版本保持一致，可在下方选择版本号策略。
                </p>
              ) : nextVersionNotAheadOfArtifact ? (
                <p className="text-xs">
                  当前 <code className="font-mono">plugins/{activePlugin.relPath}/plugin.toml</code>{" "}
                  为 <span className="font-mono-tabular font-medium">v{currentVersion}</span>，但{" "}
                  <code className="font-mono">dist/</code> 目录中已存在{" "}
                  <span className="font-mono-tabular font-medium">v{latestArtifactVersion}</span>{" "}
                  历史包。按当前目标 <span className="font-mono-tabular font-medium">v{nextVersion}</span>{" "}
                  打包将产出低于或重复于历史产物的版本号，建议基于{" "}
                  <span className="font-mono-tabular font-medium">v{latestArtifactVersion}</span> 递增。
                </p>
              ) : (
                <p className="text-xs">
                  目标版本 <span className="font-mono-tabular font-medium">v{nextVersion}</span> 高于{" "}
                  <code className="font-mono">dist/</code> 最高历史产物{" "}
                  <span className="font-mono-tabular font-medium">v{latestArtifactVersion}</span>
                  ，打包前会自动回写源码 <code className="font-mono">plugin.toml</code>（v{currentVersion} → v{nextVersion}）。
                </p>
              )}
            </StudioCallout>
          )}

          <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
            <div className="space-y-2 lg:col-span-5">
              <div className="flex items-center justify-between gap-2">
                <label className="text-xs font-medium text-base-content/75">版本号策略</label>
                <span className="font-mono-tabular text-xs text-base-content/60">
                  {!currentVersion
                    ? "—"
                    : versionMode === "none"
                      ? `保持 v${currentVersion}`
                      : `v${currentVersion} → v${nextVersion}`}
                </span>
              </div>
              <Select
                aria-label="版本号策略"
                disabled={running || !activePlugin}
                value={versionMode}
                onChange={(v) => setVersionMode(String(v) as VersionMode)}
                options={[
                  {
                    value: "none",
                    label: currentVersion ? `保持当前版本 (v${currentVersion})` : "保持当前版本",
                  },
                  ...(artifactVersionAhead && latestArtifactVersion && artifactNextPatch && artifactNextMinor
                    ? [
                        {
                          value: "artifact-patch",
                          label: `基于历史产物补丁升级 (v${latestArtifactVersion} +patch)`,
                          detail: `→ v${artifactNextPatch}`,
                        },
                        {
                          value: "artifact-minor",
                          label: `基于历史产物次版本升级 (v${latestArtifactVersion} +minor)`,
                          detail: `→ v${artifactNextMinor}`,
                        },
                      ]
                    : []),
                  {
                    value: "patch",
                    label: "补丁升级 (patch)",
                    detail: currentVersion
                      ? `→ v${previewNextPluginVersion(currentVersion, latestArtifactVersion, "patch", "")}`
                      : undefined,
                  },
                  {
                    value: "minor",
                    label: "次版本升级 (minor)",
                    detail: currentVersion
                      ? `→ v${previewNextPluginVersion(currentVersion, latestArtifactVersion, "minor", "")}`
                      : undefined,
                  },
                  {
                    value: "major",
                    label: "主版本升级 (major)",
                    detail: currentVersion
                      ? `→ v${previewNextPluginVersion(currentVersion, latestArtifactVersion, "major", "")}`
                      : undefined,
                  },
                  { value: "custom", label: "指定精确版本号 (x.y.z)" },
                ]}
              />
              {versionMode === "custom" && (
                <div className="space-y-1">
                  <Input
                    value={customVersion}
                    disabled={running}
                    onChange={(e) => setCustomVersion(e.target.value)}
                    placeholder={
                      latestArtifactVersion && artifactVersionAhead && artifactNextPatch
                        ? `例如：${artifactNextPatch} 或 ${artifactNextMinor ?? "0.2.0"}-beta.1`
                        : currentVersion
                          ? `例如：${previewNextPluginVersion(currentVersion, latestArtifactVersion, "patch", "")} 或 ${previewNextPluginVersion(currentVersion, latestArtifactVersion, "minor", "")}-beta.1`
                          : "例如：0.2.0 或 0.2.0-beta.1"
                    }
                    variant={customVersionInvalid ? "error" : undefined}
                    className="font-mono"
                  />
                  {customVersionInvalid && (
                    <p role="alert" className="text-xs text-error">
                      请输入标准语义化版本号（如 0.2.0 或 0.2.0-beta.1）。
                    </p>
                  )}
                </div>
              )}
            </div>

            <div className="flex items-center rounded-lg border border-base-300/70 bg-base-200/30 px-3.5 py-2.5 text-[11px] leading-5 text-base-content/65 lg:col-span-7">
              <div className="space-y-1">
                <div>
                  当前版本读取自{" "}
                  <code className="font-mono text-base-content/80">
                    {activePlugin ? `plugins/${activePlugin.relPath}/plugin.toml` : "plugin.toml"}
                  </code>
                  {currentVersion && (
                    <>
                      （
                      <span className="font-mono-tabular font-medium text-base-content/85">
                        v{currentVersion}
                      </span>
                      ）
                    </>
                  )}
                  {latestArtifactVersion && (
                    <>
                      ；<code className="font-mono text-base-content/80">dist/</code> 最高历史产物为{" "}
                      <span
                        className={`font-mono-tabular font-medium ${
                          artifactVersionAhead ? "text-warning" : "text-base-content/85"
                        }`}
                      >
                        v{latestArtifactVersion}
                      </span>
                    </>
                  )}
                  。
                </div>
                <div>
                  选择版本升级或指定精确版本后，打包前将自动同步更新源码目录的{" "}
                  <code className="font-mono">plugin.toml</code>
                  （及同目录下的 <code className="font-mono">Cargo.toml</code> /{" "}
                  <code className="font-mono">web-src/package.json</code>），并以新版本产出{" "}
                  <code className="font-mono">{packageExt}</code> 与{" "}
                  <code className="font-mono">marketplace-index.json</code>。
                </div>
              </div>
            </div>
          </div>
        </div>

        {mode !== "dev" && (
          <div className="space-y-4 border-t border-base-300/70 pt-4">
            {/* Signing options for non-Pro plugins (or info for Pro plugins) */}
            {!activePlugin?.requiresLicense && (
              <div className="space-y-3 rounded-lg border border-base-300/80 bg-base-200/25 p-3.5">
                <div className="flex items-center justify-between gap-3">
                  <div>
                    <div className="text-xs font-medium text-base-content">
                      使用发布者密钥签名 ({packageExt})
                    </div>
                    <div className="text-[11px] text-base-content/55">
                      {effectiveSign
                        ? `将使用发布者命名空间「${trimmedPublisher || activePlugin?.publisherNamespace}」生成 SIGNATURE.json。`
                        : "关闭后输出未签名本地包（--unsigned），无需私钥即可在本地安装验证；分发包不含 marketplace-index.json。"}
                    </div>
                  </div>
                  <Switch
                    aria-label="使用发布者密钥签名"
                    checked={effectiveSign}
                    disabled={running}
                    onChange={setSignPackage}
                  />
                </div>

                {effectiveSign && (
                  <div className="grid grid-cols-1 gap-3 border-t border-base-300/60 pt-3 md:grid-cols-2">
                    <div className="space-y-1">
                      <label className="block text-xs font-medium text-base-content/75">
                        发布者命名空间 (--publisher)
                      </label>
                      <Input
                        value={publisherOverride}
                        disabled={running}
                        onChange={(e) => setPublisherOverride(e.target.value)}
                        placeholder={activePlugin?.publisherNamespace ?? "thoughtworks"}
                        className="font-mono"
                      />
                      {publisherInvalid ? (
                        <p className="text-[11px] text-error">
                          需为小写字母/数字/连字符标识（如 thoughtworks、envision）。
                        </p>
                      ) : publisherMismatch ? (
                        <p className="text-[11px] text-error">
                          发布者必须匹配插件 ID 前缀（应为 <code className="font-mono">{activePlugin?.publisherNamespace}</code>）。
                        </p>
                      ) : null}
                    </div>

                    <div className="space-y-1">
                      <label className="block text-xs font-medium text-base-content/75">
                        自定义发布私钥（可选，留空使用密钥库默认私钥）
                      </label>
                      <div className="flex items-center gap-1.5">
                        <Input
                          value={customPublisherKeyPath}
                          disabled={running}
                          onChange={(e) => setCustomPublisherKeyPath(e.target.value)}
                          placeholder="默认 ~/.thoughtworks/pro/package-signing.key"
                          className="flex-1 font-mono text-xs"
                        />
                        <Button
                          type="button"
                          size="sm"
                          variant="neutral"
                          outline
                          disabled={running}
                          onClick={handlePickPublisherKey}
                        >
                          浏览…
                        </Button>
                        {customPublisherKeyPath && (
                          <Button
                            type="button"
                            size="sm"
                            variant="ghost"
                            disabled={running}
                            onClick={() => setCustomPublisherKeyPath("")}
                          >
                            清除
                          </Button>
                        )}
                      </div>
                    </div>
                  </div>
                )}
              </div>
            )}

            <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
              {activePlugin?.hasSidecar && (
                <div className="space-y-1.5">
                  <label className="block text-xs font-medium text-base-content/75">
                    Sidecar 编译目标
                  </label>
                  <Select
                    aria-label="Sidecar 编译目标"
                    disabled={running}
                    value={targetChoice}
                    onChange={(val) => setTargetChoice(String(val))}
                    options={targetOptions}
                  />
                  <p className="text-[11px] text-base-content/50">
                    跨平台打包（如在 macOS 编译 Windows/Linux）需提前配置对应交叉编译工具链。
                  </p>
                </div>
              )}

              {mode === "dist" && (
                <div className="space-y-3">
                  <div className="flex items-center justify-between rounded-lg border border-base-300/80 bg-base-200/35 px-3 py-2.5">
                    <div>
                      <div className="text-xs font-medium text-base-content">
                        包含 marketplace-index.json
                      </div>
                      <div className="text-[11px] text-base-content/55">
                        {effectiveUnsigned
                          ? "未签名包无法生成索引文件，开启发布者签名后可用"
                          : "供离线分发时随包校验发布者公钥与元数据"}
                      </div>
                    </div>
                    <Switch
                      aria-label="包含 marketplace-index.json"
                      checked={!effectiveUnsigned && includeIndex}
                      disabled={running || effectiveUnsigned}
                      onChange={setIncludeIndex}
                    />
                  </div>
                </div>
              )}
            </div>
          </div>
        )}

        {mode === "dist" && (
          <div className="grid grid-cols-1 gap-4 border-t border-base-300/70 pt-4 md:grid-cols-2">
            {activePlugin?.requiresLicense && (
              <div className="space-y-1.5">
                <label className="block text-xs font-medium text-base-content/75">
                  附带客户证书 (.twlic，可选)
                </label>
                <div className="flex items-center gap-2">
                  <Input
                    value={attachedLicensePath}
                    disabled={running}
                    onChange={(e) => onChangeAttachedLicensePath(e.target.value)}
                    placeholder="留空则打包不含证书的通用分发包"
                    className="flex-1"
                  />
                  <Button
                    type="button"
                    size="sm"
                    variant="neutral"
                    outline
                    disabled={running}
                    onClick={handlePickLicense}
                  >
                    浏览…
                  </Button>
                  {attachedLicensePath && (
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      disabled={running}
                      onClick={() => onChangeAttachedLicensePath("")}
                    >
                      清除
                    </Button>
                  )}
                </div>
                {recentFileLicenses.length > 0 && (
                  <div className="flex flex-wrap items-center gap-1.5 pt-1">
                    <span className="text-[11px] text-base-content/50">最近签发：</span>
                    {recentFileLicenses.map((rec) => (
                      <button
                        key={rec.id}
                        type="button"
                        disabled={running}
                        onClick={() => rec.filePath && onChangeAttachedLicensePath(rec.filePath)}
                        className="cursor-pointer rounded border border-base-300 bg-base-200/60 px-2 py-0.5 text-[11px] text-base-content/75 transition-colors hover:border-primary/50 hover:text-base-content disabled:opacity-50"
                      >
                        {rec.licensee}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            )}

            <div className="space-y-1.5">
              <label className="block text-xs font-medium text-base-content/75">
                自定义输出路径（可选）
              </label>
              <div className="flex items-center gap-2">
                <Input
                  value={outPath}
                  disabled={running}
                  onChange={(e) => setOutPath(e.target.value)}
                  placeholder="默认输出到插件 dist/ 目录"
                  className="flex-1"
                />
                <Button
                  type="button"
                  size="sm"
                  variant="neutral"
                  outline
                  disabled={running}
                  onClick={handlePickOut}
                >
                  另存为…
                </Button>
              </div>
            </div>
          </div>
        )}

        <ProxySettingsCard
          proxy={overview?.proxy ?? null}
          envProxyDetected={overview?.envProxyDetected ?? null}
          disabled={anyRunning}
          onSaveProxyConfig={onSaveProxyConfig}
        />
      </div>

      {/* Live Streaming Terminal */}
      <TerminalLogViewer
        title="实时构建日志"
        emptyMessage="点击上方「开始构建与打包」后，将在此实时输出 Cargo 与打包脚本日志。"
        copyLabel="构建日志"
        heightClassName="h-[270px]"
        badgeKind="plugin"
        runningLabel="构建进行中"
        succeededLabel="构建成功"
        failedLabel="构建失败"
        buildState={buildState}
        running={running}
        logs={buildLogs}
        onCopyText={onCopyText}
        onClearLogs={onClearLogs}
      />

      {/* Output Artifacts Table */}
      <section className="space-y-2.5">
        <div className="flex items-center justify-between">
          <div>
            <h2 className="text-sm font-semibold text-base-content">构建产物 ({activePlugin?.name ?? "—"})</h2>
            <p className="text-xs text-base-content/55">
              位于 <span className="font-mono-tabular">{activePlugin ? `${activePlugin.dir}/dist` : "—"}</span>
            </p>
          </div>
          {activePlugin && (
            <Button
              type="button"
              size="xs"
              variant="neutral"
              outline
              onClick={() => onRevealPath(`${activePlugin.dir}/dist`)}
              leftSection={<FolderOpen className="size-3.5" />}
            >
              打开 dist 目录
            </Button>
          )}
        </div>

        {!activePlugin || activePlugin.artifacts.length === 0 ? (
          <EmptyState
            fill={false}
            icon={<FileArchive />}
            title="暂无已生成的产物"
            description="运行一次构建后，生成的 .thoughtplugin、-dist.zip 和 marketplace-index.json 将显示在这里。"
            action={
              <Button
                type="button"
                size="sm"
                variant="primary"
                disabled={!canBuild}
                onClick={handleStart}
                leftSection={<Hammer className="size-3.5" />}
              >
                立即构建
              </Button>
            }
          />
        ) : (
          <div className="studio-surface overflow-hidden">
            <table className="w-full border-collapse text-left text-sm">
              <thead>
                <tr className="border-b border-base-300 bg-base-200/45 text-xs font-medium text-base-content/60">
                  <th className="px-4 py-2.5">文件名</th>
                  <th className="px-4 py-2.5">类型</th>
                  <th className="px-4 py-2.5 text-right">大小</th>
                  <th className="px-4 py-2.5">更新时间</th>
                  <th className="px-4 py-2.5 text-right">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-base-300/70">
                {activePlugin.artifacts.map((art) => (
                  <tr key={art.path} className="hover:bg-base-200/30">
                    <td className="font-mono-tabular px-4 py-2.5 text-xs font-medium text-base-content">
                      {art.name}
                    </td>
                    <td className="px-4 py-2.5">
                      <Badge
                        size="xs"
                        variant={
                          art.kind === "thoughtplugin"
                            ? "primary"
                            : art.kind === "dist-zip"
                              ? "success"
                              : "secondary"
                        }
                      >
                        {art.kind}
                      </Badge>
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
                          onClick={() => onCopyText(art.path, "文件路径")}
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
    </div>
  );
};
