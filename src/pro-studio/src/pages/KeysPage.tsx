import React, { useState } from "react";
import {
  Badge,
  Button,
  ConfirmDialog,
  PageHeader,
} from "dishui/core";
import { DetailGrid, DetailItem, StudioCallout } from "../components/StudioPrimitives";
import { Copy, FolderOpen, KeyRound, RefreshCw, ShieldAlert } from "lucide-react";
import { api, errorMessage } from "../api";
import type { VaultStatus, WorkspaceOverview } from "../types";

export interface KeysPageProps {
  overview: WorkspaceOverview | null;
  vault: VaultStatus | null;
  onVaultUpdated: (next: VaultStatus) => void;
  onRefreshAll: () => void;
  onCopyText: (text: string, label: string) => void;
  onRevealPath: (path: string) => void;
  onToast: (tone: "info" | "success" | "danger", message: string) => void;
}

export const KeysPage: React.FC<KeysPageProps> = ({
  overview,
  vault,
  onVaultUpdated,
  onRefreshAll,
  onCopyText,
  onRevealPath,
  onToast,
}) => {
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [confirmKind, setConfirmKind] = useState<"license" | "publisher" | null>(null);

  const licenseExists = vault?.licenseKey.exists === true;
  const publisherExists = vault?.publisherKey.exists === true;

  const handleGenerateLicenseKey = async (overwrite: boolean) => {
    setBusyAction("gen-license");
    try {
      const defaultPro = overview?.plugins.find((p) => p.requiresLicense);
      const defaultSlug = defaultPro?.slug ?? null;
      const next = await api.generateLicenseKey(overwrite, defaultSlug);
      onVaultUpdated(next);
      onRefreshAll();
      onToast(
        "success",
        defaultSlug
          ? `已生成证书私钥并同步公钥至 ${defaultSlug}/license.pub`
          : "已生成 Ed25519 证书私钥",
      );
    } catch (err) {
      onToast("danger", errorMessage(err));
      throw err;
    } finally {
      setBusyAction(null);
    }
  };

  const handleGeneratePublisherKey = async (overwrite: boolean) => {
    setBusyAction("gen-publisher");
    try {
      const next = await api.generatePublisherKey(overwrite);
      onVaultUpdated(next);
      onToast("success", "已生成发布打包私钥（32-byte raw seed base64）");
    } catch (err) {
      onToast("danger", errorMessage(err));
      throw err;
    } finally {
      setBusyAction(null);
    }
  };

  const handleSyncPluginPub = async (slug: string) => {
    setBusyAction(`sync-${slug}`);
    try {
      const next = await api.syncLicensePub(slug);
      onVaultUpdated(next);
      onRefreshAll();
      onToast("success", `已将证书公钥同步到 plugins/pro/${slug}/license.pub`);
    } catch (err) {
      onToast("danger", errorMessage(err));
    } finally {
      setBusyAction(null);
    }
  };

  const handlePickCustomKey = async (kind: "license" | "publisher") => {
    const picked = await api.pickFile(
      kind === "license" ? "选择证书私钥文件 (.key)" : "选择发布打包私钥文件 (.key)",
    );
    if (!picked) return;
    try {
      const next = await api.setKeyPaths(
        kind === "license" ? picked : null,
        kind === "publisher" ? picked : null,
      );
      onVaultUpdated(next);
      onToast("success", `已切换${kind === "license" ? "证书" : "发布"}私钥路径`);
    } catch (err) {
      onToast("danger", errorMessage(err));
    }
  };

  return (
    <div className="space-y-6">
      <PageHeader
        title="双密钥安全库"
        description="严格隔离「证书签发密钥」与「插件包发布密钥」，所有私钥均存储在仓库目录之外并以 0600 权限保护。"
        actions={
          <Button
            type="button"
            variant="neutral"
            outline
            size="sm"
            onClick={onRefreshAll}
            leftSection={<RefreshCw className="size-3.5" />}
          >
            刷新检测
          </Button>
        }
      />

      <StudioCallout tone="info" title="两套 Ed25519 密钥职责严格分离">
        <div className="space-y-1 text-xs">
          <p>
            <strong>1. 证书签发密钥（license-signing.key）</strong>：PKCS#8 PEM 格式，用于签发{" "}
            <code className="font-mono">.twlic</code> 客户授权证书；其 43 位 base64url 公钥写入插件的{" "}
            <code className="font-mono">license.pub</code> 并编译进 WASM / sidecar。
          </p>
          <p>
            <strong>2. 发布打包密钥（package-signing.key）</strong>：32 字节原始种子 Base64 格式，用于为{" "}
            <code className="font-mono">.thoughtplugin</code> 归档生成{" "}
            <code className="font-mono">SIGNATURE.json</code> 与{" "}
            <code className="font-mono">marketplace-index.json</code>。切勿混用两类密钥。
          </p>
        </div>
      </StudioCallout>

      {/* Card 1: License Signing Key */}
      <section className="studio-surface space-y-4 p-5">
        <div className="flex flex-wrap items-start justify-between gap-3 border-b border-base-300/70 pb-3.5">
          <div className="space-y-1">
            <div className="flex items-center gap-2">
              <KeyRound className="size-4 text-primary" />
              <h2 className="text-sm font-semibold text-base-content">
                证书签发密钥 (License Signing Key)
              </h2>
              {vault?.licenseKey.valid ? (
                <Badge variant="success" size="xs" dot>
                  已就绪
                </Badge>
              ) : (
                <Badge variant="warning" size="xs" dot>
                  {vault?.licenseKey.exists ? "格式无效" : "未生成"}
                </Badge>
              )}
            </div>
            <p className="text-xs text-base-content/55">
              用于离线签发 .twlic 证书，公钥写入插件的 license.pub。
            </p>
          </div>

          <div className="flex items-center gap-2">
            <Button
              type="button"
              size="xs"
              variant="neutral"
              outline
              onClick={() => handlePickCustomKey("license")}
            >
              指定已有文件…
            </Button>
            {licenseExists ? (
              <Button
                type="button"
                size="xs"
                variant="destructive"
                outline
                disabled={busyAction !== null}
                onClick={() => setConfirmKind("license")}
                leftSection={<ShieldAlert className="size-3.5" />}
              >
                轮换覆盖密钥
              </Button>
            ) : (
              <Button
                type="button"
                size="xs"
                variant="primary"
                disabled={busyAction !== null}
                onClick={() => void handleGenerateLicenseKey(false)}
              >
                {busyAction === "gen-license" ? "生成中…" : "生成证书密钥"}
              </Button>
            )}
          </div>
        </div>

        <DetailGrid columns={2}>
          <DetailItem label="私钥路径" span={2}>
            <div className="flex items-center gap-2">
              <span className="font-mono-tabular text-xs break-all">
                {vault?.licenseKey.path ?? "—"}
              </span>
              {vault?.licenseKey.exists && (
                <Button
                  type="button"
                  size="xs"
                  variant="ghost"
                  onClick={() => onRevealPath(vault.licenseKey.path)}
                  leftSection={<FolderOpen className="size-3" />}
                >
                  定位
                </Button>
              )}
            </div>
          </DetailItem>
          <DetailItem label="密钥格式">
            <span className="text-xs">{vault?.licenseKey.keyFormat ?? "—"}</span>
          </DetailItem>
          <DetailItem label="文件权限">
            {vault?.licenseKey.permissionsNote ? (
              <Badge
                size="xs"
                variant={vault.licenseKey.permissionsOk ? "success" : "warning"}
              >
                {vault.licenseKey.permissionsNote}
              </Badge>
            ) : (
              "—"
            )}
          </DetailItem>
          <DetailItem label="派生公钥 (base64url · license.pub)" span={2}>
            {vault?.licenseKey.publicKey ? (
              <div className="flex items-center gap-2">
                <code className="font-mono-tabular rounded bg-base-200 px-2 py-1 text-xs">
                  {vault.licenseKey.publicKey}
                </code>
                <Button
                  type="button"
                  size="xs"
                  variant="ghost"
                  onClick={() =>
                    onCopyText(vault.licenseKey.publicKey!, "证书公钥 (base64url)")
                  }
                  leftSection={<Copy className="size-3" />}
                >
                  复制
                </Button>
              </div>
            ) : (
              <span className="text-xs text-base-content/55">
                {vault?.licenseKey.error ?? "—"}
              </span>
            )}
          </DetailItem>
        </DetailGrid>

        {/* Plugin license.pub sync table */}
        {(vault?.pluginSync.length ?? 0) > 0 && (
          <div className="space-y-2 border-t border-base-300/70 pt-4">
            <div className="text-xs font-semibold text-base-content/80">
              各 Pro 插件 license.pub 同步状态
            </div>
            <div className="overflow-hidden rounded-lg border border-base-300">
              <table className="w-full border-collapse text-left text-xs">
                <thead>
                  <tr className="border-b border-base-300 bg-base-200/45 font-medium text-base-content/60">
                    <th className="px-3.5 py-2">插件</th>
                    <th className="px-3.5 py-2">同步状态</th>
                    <th className="px-3.5 py-2">插件内当前 license.pub</th>
                    <th className="px-3.5 py-2 text-right">操作</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-base-300/70">
                  {vault!.pluginSync.map((item) => (
                    <tr key={item.slug}>
                      <td className="px-3.5 py-2 font-medium text-base-content">
                        {item.name}
                        <span className="font-mono-tabular ml-1.5 text-base-content/50">
                          ({item.slug})
                        </span>
                      </td>
                      <td className="px-3.5 py-2">
                        {item.status === "matched" ? (
                          <Badge variant="success" size="xs" dot>
                            已匹配
                          </Badge>
                        ) : item.status === "mismatched" ? (
                          <Badge variant="error" size="xs" dot>
                            不匹配
                          </Badge>
                        ) : item.status === "missing_plugin_pub" ? (
                          <Badge variant="warning" size="xs" dot>
                            插件未配置
                          </Badge>
                        ) : (
                          <Badge variant="secondary" size="xs" dot>
                            待生成私钥
                          </Badge>
                        )}
                      </td>
                      <td className="font-mono-tabular px-3.5 py-2 text-base-content/70">
                        {item.pluginPublicKey ?? "（未配置）"}
                      </td>
                      <td className="px-3.5 py-2 text-right">
                        <Button
                          type="button"
                          size="xs"
                          variant={item.status === "matched" ? "ghost" : "primary"}
                          disabled={
                            !vault?.licenseKey.valid ||
                            item.status === "matched" ||
                            busyAction !== null
                          }
                          onClick={() => void handleSyncPluginPub(item.slug)}
                        >
                          {busyAction === `sync-${item.slug}`
                            ? "同步中…"
                            : item.status === "matched"
                              ? "已一致"
                              : "同步 license.pub"}
                        </Button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        )}
      </section>

      {/* Card 2: Publisher Package Signing Key */}
      <section className="studio-surface space-y-4 p-5">
        <div className="flex flex-wrap items-start justify-between gap-3 border-b border-base-300/70 pb-3.5">
          <div className="space-y-1">
            <div className="flex items-center gap-2">
              <KeyRound className="size-4 text-base-content/70" />
              <h2 className="text-sm font-semibold text-base-content">
                发布打包密钥 (Publisher Package Key)
              </h2>
              {vault?.publisherKey.valid ? (
                <Badge variant="success" size="xs" dot>
                  已就绪
                </Badge>
              ) : (
                <Badge variant="warning" size="xs" dot>
                  {vault?.publisherKey.exists ? "格式无效" : "未生成"}
                </Badge>
              )}
            </div>
            <p className="text-xs text-base-content/55">
              用于给 .thoughtplugin 插件归档签名，兼容 thoughtworks-plugin pack / index 命令。
            </p>
          </div>

          <div className="flex items-center gap-2">
            <Button
              type="button"
              size="xs"
              variant="neutral"
              outline
              onClick={() => handlePickCustomKey("publisher")}
            >
              指定已有文件…
            </Button>
            {publisherExists ? (
              <Button
                type="button"
                size="xs"
                variant="destructive"
                outline
                disabled={busyAction !== null}
                onClick={() => setConfirmKind("publisher")}
                leftSection={<ShieldAlert className="size-3.5" />}
              >
                轮换覆盖密钥
              </Button>
            ) : (
              <Button
                type="button"
                size="xs"
                variant="primary"
                disabled={busyAction !== null}
                onClick={() => void handleGeneratePublisherKey(false)}
              >
                {busyAction === "gen-publisher" ? "生成中…" : "生成发布密钥"}
              </Button>
            )}
          </div>
        </div>

        <DetailGrid columns={2}>
          <DetailItem label="私钥路径" span={2}>
            <div className="flex items-center gap-2">
              <span className="font-mono-tabular text-xs break-all">
                {vault?.publisherKey.path ?? "—"}
              </span>
              {vault?.publisherKey.exists && (
                <Button
                  type="button"
                  size="xs"
                  variant="ghost"
                  onClick={() => onRevealPath(vault.publisherKey.path)}
                  leftSection={<FolderOpen className="size-3" />}
                >
                  定位
                </Button>
              )}
            </div>
          </DetailItem>
          <DetailItem label="密钥格式">
            <span className="text-xs">{vault?.publisherKey.keyFormat ?? "—"}</span>
          </DetailItem>
          <DetailItem label="文件权限">
            {vault?.publisherKey.permissionsNote ? (
              <Badge
                size="xs"
                variant={vault.publisherKey.permissionsOk ? "success" : "warning"}
              >
                {vault.publisherKey.permissionsNote}
              </Badge>
            ) : (
              "—"
            )}
          </DetailItem>
          <DetailItem label="发布者公钥 (Standard Base64 · marketplace-index.json)" span={2}>
            {vault?.publisherKey.publicKey ? (
              <div className="flex items-center gap-2">
                <code className="font-mono-tabular rounded bg-base-200 px-2 py-1 text-xs">
                  {vault.publisherKey.publicKey}
                </code>
                <Button
                  type="button"
                  size="xs"
                  variant="ghost"
                  onClick={() =>
                    onCopyText(vault.publisherKey.publicKey!, "发布者公钥 (Base64)")
                  }
                  leftSection={<Copy className="size-3" />}
                >
                  复制
                </Button>
              </div>
            ) : (
              <span className="text-xs text-base-content/55">
                {vault?.publisherKey.error ?? "—"}
              </span>
            )}
          </DetailItem>
        </DetailGrid>
      </section>

      {/* High-risk overwrite ConfirmDialog */}
      <ConfirmDialog
        open={confirmKind !== null}
        onClose={() => setConfirmKind(null)}
        onConfirm={async () => {
          if (confirmKind === "license") {
            await handleGenerateLicenseKey(true);
          } else if (confirmKind === "publisher") {
            await handleGeneratePublisherKey(true);
          }
        }}
        requireName
        title={confirmKind === "license" ? "轮换证书签发私钥" : "轮换发布打包私钥"}
        objectName={confirmKind === "license" ? "license-signing.key" : "package-signing.key"}
        namePrompt="为防止误覆盖旧私钥，请输入文件名确认"
        consequence={
          confirmKind === "license"
            ? "覆盖现有证书私钥后，旧私钥将不可恢复；所有历史版本插件（内嵌旧 license.pub）将无法验证新签发的证书，必须同步 license.pub 并重新打包。"
            : "覆盖现有发布私钥后，新打出的 .thoughtplugin 包将使用新发布者公钥签名，旧版本 IDE 索引将无法验证新包。"
        }
        confirmLabel="确认覆盖生成"
        cancelLabel="取消"
      />
    </div>
  );
};
