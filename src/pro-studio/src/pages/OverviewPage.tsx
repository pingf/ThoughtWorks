import React, { useMemo, useState } from "react";
import { Badge, Button, EmptyState, GroupButton, Input, PageHeader, Skeleton } from "dishui/core";
import { StudioCallout } from "../components/StudioPrimitives";
import {
  CheckCircle2,
  FolderOpen,
  GitBranch,
  Hammer,
  KeyRound,
  Package,
  RefreshCw,
  Rocket,
  Search,
  Stamp,
  Wrench,
  XCircle,
} from "lucide-react";
import type { NavSection, ProPluginInfo, VaultStatus, WorkspaceOverview } from "../types";

type TierFilter = "all" | "pro" | "official" | "partner";

function tierLabel(tier: string): string {
  if (tier === "pro") return "Pro";
  if (tier === "partner") return "Partner";
  return "Official";
}

function tierBadgeVariant(tier: string): "primary" | "info" | "secondary" {
  if (tier === "pro") return "primary";
  if (tier === "partner") return "info";
  return "secondary";
}

function pluginCapabilities(plugin: ProPluginInfo): string[] {
  const caps: string[] = [];
  if (plugin.hasSidecar) caps.push("Sidecar");
  if (plugin.hasWasm) caps.push("WASM");
  if (plugin.hasWeb) caps.push("Web");
  if (caps.length === 0) caps.push("声明式");
  return caps;
}

export interface OverviewPageProps {
  loading: boolean;
  overview: WorkspaceOverview | null;
  vault: VaultStatus | null;
  issuedCount: number;
  buildRunning: boolean;
  onRefresh: () => void;
  onChangeWorkspace: () => void;
  onNavigate: (section: NavSection, pluginSlug?: string) => void;
  onPrebuildCli: () => void;
  onQuickAppRelease: () => void;
}

export const OverviewPage: React.FC<OverviewPageProps> = ({
  loading,
  overview,
  vault,
  issuedCount,
  buildRunning,
  onRefresh,
  onChangeWorkspace,
  onNavigate,
  onPrebuildCli,
  onQuickAppRelease,
}) => {
  const plugins = overview?.plugins ?? [];
  const [tierFilter, setTierFilter] = useState<TierFilter>("all");
  const [pluginQuery, setPluginQuery] = useState("");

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
    const q = pluginQuery.trim().toLowerCase();
    return plugins.filter((p) => {
      if (tierFilter !== "all" && p.tier !== tierFilter) return false;
      if (!q) return true;
      return (
        p.name.toLowerCase().includes(q) ||
        p.id.toLowerCase().includes(q) ||
        p.relPath.toLowerCase().includes(q) ||
        p.description.toLowerCase().includes(q)
      );
    });
  }, [plugins, tierFilter, pluginQuery]);

  const syncMatched =
    vault?.pluginSync.filter((p) => p.status === "matched").length ?? 0;
  const syncTotal = vault?.pluginSync.length ?? 0;

  return (
    <div className="space-y-6">
      <PageHeader
        title="工作台概览"
        description="统一管理 ThoughtWorks 主应用打包发布、本地插件构建（Pro / Official / Partner）及 Ed25519 离线证书签发。"
        actions={
          <div className="flex items-center gap-2">
            <Button
              type="button"
              variant="neutral"
              outline
              size="sm"
              onClick={onChangeWorkspace}
              leftSection={<FolderOpen className="size-3.5" />}
            >
              切换工作区
            </Button>
            <Button
              type="button"
              variant="neutral"
              outline
              size="sm"
              onClick={onRefresh}
              leftSection={<RefreshCw className="size-3.5" />}
            >
              刷新状态
            </Button>
          </div>
        }
      />

      {!loading && (!overview || !overview.workspaceValid) && (
        <StudioCallout
          tone="warning"
          title="尚未连接到 ThoughtWorks 仓库"
          action={
            <Button type="button" size="xs" variant="primary" onClick={onChangeWorkspace}>
              选择仓库目录
            </Button>
          }
        >
          请选择包含 <code className="font-mono text-xs">plugins/</code> 与{" "}
          <code className="font-mono text-xs">scripts/pack-plugin.ts</code> 的目录（可选择仓库根目录或{" "}
          <code className="font-mono text-xs">src/ThoughtWorks</code>）。
        </StudioCallout>
      )}

      {/* Summary metric row */}
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
        <div className="studio-surface p-4">
          <div className="flex items-center justify-between">
            <span className="text-xs font-medium text-base-content/60">已发现本地插件</span>
            <Package className="size-4 text-base-content/45" />
          </div>
          <div className="mt-2 flex flex-wrap items-baseline gap-x-2 gap-y-1">
            <span className="tabular-nums text-2xl font-semibold text-base-content">
              {loading ? "—" : plugins.length}
            </span>
            <span className="text-xs text-base-content/55">
              Pro {tierCounts.pro} · Official {tierCounts.official} · Partner {tierCounts.partner}
            </span>
          </div>
          <div className="mt-3 flex items-center justify-between gap-2">
            <Button
              type="button"
              variant="ghost"
              size="xs"
              onClick={() => onNavigate("builder")}
            >
              前往构建打包 →
            </Button>
            <span className="text-[11px] text-base-content/50">
              已签发证书 <strong className="tabular-nums text-base-content/80">{issuedCount}</strong> 份
            </span>
          </div>
        </div>

        <div className="studio-surface p-4">
          <div className="flex items-center justify-between">
            <span className="text-xs font-medium text-base-content/60">证书签发密钥 (.twlic)</span>
            <Stamp className="size-4 text-base-content/45" />
          </div>
          <div className="mt-2 flex items-center gap-2">
            {vault?.licenseKey.valid ? (
              <Badge variant="success" size="sm" dot>
                密钥就绪
              </Badge>
            ) : (
              <Badge variant="warning" size="sm" dot>
                未配置
              </Badge>
            )}
            <span className="tabular-nums text-xs text-base-content/60">
              公钥同步 {syncMatched}/{syncTotal}
            </span>
          </div>
          <div className="mt-3">
            <Button
              type="button"
              variant="ghost"
              size="xs"
              onClick={() => onNavigate(vault?.licenseKey.valid ? "licenses" : "keys")}
            >
              {vault?.licenseKey.valid ? "签发新证书 →" : "前往生成密钥 →"}
            </Button>
          </div>
        </div>

        <div className="studio-surface p-4">
          <div className="flex items-center justify-between">
            <span className="text-xs font-medium text-base-content/60">
              发布打包密钥 (.thoughtplugin)
            </span>
            <KeyRound className="size-4 text-base-content/45" />
          </div>
          <div className="mt-2 flex items-center gap-2">
            {vault?.publisherKey.valid ? (
              <Badge variant="success" size="sm" dot>
                密钥就绪
              </Badge>
            ) : (
              <Badge variant="warning" size="sm" dot>
                未配置
              </Badge>
            )}
            <span className="text-xs text-base-content/60">
              {vault?.publisherKey.permissionsNote ?? "独立于证书密钥"}
            </span>
          </div>
          <div className="mt-3">
            <Button type="button" variant="ghost" size="xs" onClick={() => onNavigate("keys")}>
              管理双密钥库 →
            </Button>
          </div>
        </div>
      </div>

      {/* ThoughtWorks Main App Card */}
      {overview?.appRelease && (
        <section className="space-y-3">
          <div className="flex items-center justify-between">
            <div>
              <h2 className="text-sm font-semibold text-base-content">ThoughtWorks 桌面主应用</h2>
              <p className="text-xs text-base-content/55">
                安全加固发行构建（无 sourcemap / 路径脱敏 / SHA-256 校验 / 可选公证与自动更新）
              </p>
            </div>
          </div>

          <div className="studio-surface flex flex-col gap-4 p-4 sm:flex-row sm:items-center sm:justify-between">
            <div className="min-w-0 flex-1 space-y-1.5">
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-sm font-semibold text-base-content">
                  {overview.appRelease.productName}
                </span>
                <span className="font-mono-tabular rounded bg-base-200 px-1.5 py-0.5 text-[11px] text-base-content/75">
                  {overview.appRelease.identifier}
                </span>
                <Badge variant="primary" size="xs">
                  v{overview.appRelease.version}
                </Badge>
                {overview.appRelease.gitBranch && (
                  <Badge variant="ghost" size="xs">
                    <span className="inline-flex items-center gap-1 font-mono-tabular">
                      <GitBranch className="size-3" />
                      {overview.appRelease.gitBranch}
                      {overview.appRelease.gitCommit ? `@${overview.appRelease.gitCommit}` : ""}
                    </span>
                  </Badge>
                )}
                {overview.appRelease.gitDirty && (
                  <Badge variant="warning" size="xs" dot>
                    未提交改动
                  </Badge>
                )}
              </div>
              <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-base-content/55">
                <span>
                  当前平台：
                  <span className="font-mono-tabular text-base-content/80">
                    {overview.appRelease.platform}
                  </span>
                </span>
                <span>
                  已有发行产物：
                  <strong className="tabular-nums text-base-content/80">
                    {overview.appRelease.artifacts.length}
                  </strong>{" "}
                  个文件
                </span>
                <span>
                  签名环境：
                  <span className="text-base-content/80">
                    {overview.appRelease.appleSigningIdentityEnv ? "Developer ID" : "Ad-hoc"}
                  </span>
                </span>
              </div>
            </div>

            <div className="flex shrink-0 items-center gap-2">
              <Button
                type="button"
                size="sm"
                variant="neutral"
                outline
                disabled={buildRunning}
                onClick={onQuickAppRelease}
                leftSection={<Rocket className="size-3.5" />}
              >
                快速打包 (--fast)
              </Button>
              <Button
                type="button"
                size="sm"
                variant="primary"
                onClick={() => onNavigate("app-release")}
              >
                进入发布台 →
              </Button>
            </div>
          </div>
        </section>
      )}

      {/* Local Plugins Section */}
      <section className="space-y-3">
        <div className="flex flex-col gap-3 sm:flex-row sm:items-end sm:justify-between">
          <div>
            <h2 className="text-sm font-semibold text-base-content">本地插件清单</h2>
            <p className="text-xs text-base-content/55">
              工作区路径：
              <span className="font-mono-tabular">
                {overview?.workspaceRoot ?? "未连接"}
              </span>
            </p>
          </div>

          {plugins.length > 0 && (
            <div className="flex flex-wrap items-center gap-2">
              <GroupButton
                aria-label="按插件类别筛选"
                variant="segmented"
                value={tierFilter}
                onValueChange={(v) => setTierFilter(v as TierFilter)}
                options={[
                  { value: "all", label: `全部 (${tierCounts.all})` },
                  { value: "pro", label: `Pro (${tierCounts.pro})` },
                  { value: "official", label: `Official (${tierCounts.official})` },
                  { value: "partner", label: `Partner (${tierCounts.partner})` },
                ]}
              />
              <div className="w-48">
                <Input
                  size="sm"
                  value={pluginQuery}
                  onChange={(e) => setPluginQuery(e.target.value)}
                  placeholder="搜索插件名 / ID…"
                  leftSection={<Search className="size-3.5 text-base-content/50" />}
                />
              </div>
            </div>
          )}
        </div>

        {loading ? (
          <div className="studio-surface space-y-3 p-4">
            <Skeleton className="h-5 w-48" />
            <Skeleton className="h-12 w-full" />
          </div>
        ) : plugins.length === 0 ? (
          <EmptyState
            fill={false}
            icon={<Package />}
            title="未发现本地插件"
            description="在工作区的 plugins/pro/、plugins/official/ 或 plugins/partner/ 下未找到包含 plugin.toml 的插件目录。"
            action={
              <Button type="button" size="sm" variant="primary" onClick={onChangeWorkspace}>
                选择 ThoughtWorks 仓库
              </Button>
            }
          />
        ) : filteredPlugins.length === 0 ? (
          <EmptyState
            fill={false}
            variant="plain"
            title="无匹配插件"
            description="当前筛选条件下没有匹配的本地插件。"
            action={
              <Button
                type="button"
                size="xs"
                variant="ghost"
                onClick={() => {
                  setTierFilter("all");
                  setPluginQuery("");
                }}
              >
                重置筛选
              </Button>
            }
          />
        ) : (
          <div className="space-y-3">
            {filteredPlugins.map((plugin: ProPluginInfo) => {
              const sync = plugin.requiresLicense
                ? vault?.pluginSync.find((s) => s.slug === plugin.slug)
                : undefined;
              const caps = pluginCapabilities(plugin);
              return (
                <div
                  key={plugin.relPath}
                  className="studio-surface flex flex-col gap-4 p-4 sm:flex-row sm:items-center sm:justify-between"
                >
                  <div className="min-w-0 flex-1 space-y-1.5">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-sm font-semibold text-base-content">
                        {plugin.name}
                      </span>
                      <Badge variant={tierBadgeVariant(plugin.tier)} size="xs">
                        {tierLabel(plugin.tier)}
                      </Badge>
                      <span className="font-mono-tabular rounded bg-base-200 px-1.5 py-0.5 text-[11px] text-base-content/75">
                        {plugin.id}
                      </span>
                      <Badge variant="secondary" size="xs">
                        v{plugin.version}
                      </Badge>
                      {plugin.artifactVersionAhead && plugin.latestArtifactVersion && (
                        <Badge variant="warning" size="xs" dot>
                          dist 已有 v{plugin.latestArtifactVersion}
                        </Badge>
                      )}
                      <Badge variant="ghost" size="xs">
                        {plugin.ecosystem === "openidea" ? "OpenIDEA" : "ThoughtWorks"} {plugin.engine}
                      </Badge>
                      {caps.map((cap) => (
                        <Badge key={cap} variant="ghost" size="xs">
                          {cap}
                        </Badge>
                      ))}
                      {plugin.requiresLicense &&
                        (sync?.status === "matched" ? (
                          <Badge variant="success" size="xs" dot>
                            license.pub 已同步
                          </Badge>
                        ) : sync?.status === "mismatched" ? (
                          <Badge variant="error" size="xs" dot>
                            license.pub 不匹配
                          </Badge>
                        ) : (
                          <Badge variant="warning" size="xs" dot>
                            license.pub 未同步
                          </Badge>
                        ))}
                    </div>
                    {plugin.description && (
                      <p className="line-clamp-2 text-xs leading-5 text-base-content/65">
                        {plugin.description}
                      </p>
                    )}
                    <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-base-content/55">
                      <span>
                        路径：
                        <span className="font-mono-tabular text-base-content/75">
                          plugins/{plugin.relPath}
                        </span>
                      </span>
                      {plugin.hasSidecar && (
                        <span>
                          目标平台：
                          <span className="font-mono-tabular text-base-content/80">
                            {plugin.targets.join(", ")}
                          </span>
                        </span>
                      )}
                      <span>
                        已有产物：
                        <strong className="tabular-nums text-base-content/80">
                          {plugin.artifacts.length}
                        </strong>{" "}
                        个文件
                      </span>
                    </div>
                  </div>

                  <div className="flex shrink-0 items-center gap-2">
                    {plugin.requiresLicense && (
                      <Button
                        type="button"
                        size="sm"
                        variant="neutral"
                        outline
                        onClick={() => onNavigate("licenses", plugin.relPath)}
                        leftSection={<Stamp className="size-3.5" />}
                      >
                        签发证书
                      </Button>
                    )}
                    <Button
                      type="button"
                      size="sm"
                      variant="primary"
                      onClick={() => onNavigate("builder", plugin.relPath)}
                      leftSection={<Hammer className="size-3.5" />}
                    >
                      构建打包
                    </Button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </section>

      {/* Toolchain Health Matrix */}
      <section className="space-y-3">
        <div className="flex items-center justify-between">
          <div>
            <h2 className="text-sm font-semibold text-base-content">构建工具链检查</h2>
            <p className="text-xs text-base-content/55">
              验证本机 Rust / WASI / Node.js 与打包 CLI 是否就绪。
            </p>
          </div>
          {overview?.workspaceValid && !overview.toolchain.pluginCliPath && (
            <Button
              type="button"
              size="xs"
              variant="neutral"
              outline
              disabled={buildRunning}
              onClick={onPrebuildCli}
              leftSection={<Wrench className="size-3.5" />}
            >
              预编译 thoughtworks-plugin CLI
            </Button>
          )}
        </div>

        <div className="studio-surface overflow-hidden">
          <table className="w-full border-collapse text-left text-sm">
            <thead>
              <tr className="border-b border-base-300 bg-base-200/45 text-xs font-medium text-base-content/60">
                <th className="px-4 py-2.5">组件</th>
                <th className="px-4 py-2.5">状态</th>
                <th className="px-4 py-2.5">版本 / 标识</th>
                <th className="px-4 py-2.5">说明</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-base-300/70">
              {(overview?.toolchain.checks ?? []).map((check) => (
                <tr key={check.name} className="hover:bg-base-200/30">
                  <td className="px-4 py-2.5 text-xs font-medium text-base-content">
                    {check.name}
                  </td>
                  <td className="px-4 py-2.5">
                    {check.available ? (
                      <span className="inline-flex items-center gap-1.5 text-xs text-success">
                        <CheckCircle2 className="size-3.5" />
                        就绪
                      </span>
                    ) : (
                      <span className="inline-flex items-center gap-1.5 text-xs text-warning">
                        <XCircle className="size-3.5" />
                        待准备
                      </span>
                    )}
                  </td>
                  <td className="font-mono-tabular px-4 py-2.5 text-xs text-base-content/80">
                    {check.version ?? "—"}
                  </td>
                  <td className="px-4 py-2.5 text-xs text-base-content/60">
                    {check.detail ?? "—"}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
    </div>
  );
};
