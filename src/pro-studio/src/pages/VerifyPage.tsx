import React, { useEffect, useMemo, useState } from "react";
import {
  Badge,
  Button,
  GroupButton,
  Input,
  PageHeader,
  Select,
  Textarea,
} from "dishui/core";
import { DetailGrid, DetailItem, StudioCallout } from "../components/StudioPrimitives";
import { FileKey2, ShieldCheck } from "lucide-react";
import { api, errorMessage, formatShortDate } from "../api";
import type { VerifyLicenseResult, WorkspaceOverview } from "../types";

export interface VerifyPageProps {
  overview: WorkspaceOverview | null;
  initialToken: string;
  initialPluginSlug: string;
  onConsumeInitialToken: () => void;
}

export const VerifyPage: React.FC<VerifyPageProps> = ({
  overview,
  initialToken,
  initialPluginSlug,
  onConsumeInitialToken,
}) => {
  const plugins = useMemo(
    () => (overview?.plugins ?? []).filter((p) => p.requiresLicense),
    [overview?.plugins],
  );
  const [token, setToken] = useState("");
  const [filePath, setFilePath] = useState("");
  const [pubSource, setPubSource] = useState<"plugin" | "custom">("plugin");
  const [pluginSlug, setPluginSlug] = useState(
    initialPluginSlug || plugins[0]?.slug || "browser-pro",
  );
  const [customPub, setCustomPub] = useState("");
  const [expectedProduct, setExpectedProduct] = useState("");
  const [expectedDevice, setExpectedDevice] = useState("");

  const [verifying, setVerifying] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<VerifyLicenseResult | null>(null);

  const selectedPlugin = useMemo(
    () =>
      plugins.find((p) => p.relPath === pluginSlug || p.slug === pluginSlug) ?? plugins[0] ?? null,
    [plugins, pluginSlug],
  );

  useEffect(() => {
    if (initialToken) {
      setToken(initialToken);
      setFilePath("");
      if (initialPluginSlug) setPluginSlug(initialPluginSlug);
      onConsumeInitialToken();
    }
  }, [initialToken, initialPluginSlug, onConsumeInitialToken]);

  const handlePickFile = async () => {
    const picked = await api.pickFile("选择要验证的 .twlic 文件", [
      { name: "ThoughtWorks License", extensions: ["twlic"] },
    ]);
    if (picked) {
      setFilePath(picked);
      setToken("");
    }
  };

  const handleVerify = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    setVerifying(true);
    try {
      const res = await api.verifyLicense({
        token: token.trim() || null,
        filePath: filePath.trim() || null,
        publicKey: pubSource === "custom" ? customPub.trim() || null : null,
        pluginSlug: pubSource === "plugin" ? selectedPlugin?.slug ?? null : null,
        expectedProduct: expectedProduct.trim() || null,
        expectedDevice: expectedDevice.trim() || null,
      });
      setResult(res);
    } catch (err) {
      setResult(null);
      setError(errorMessage(err));
    } finally {
      setVerifying(false);
    }
  };

  const toneForResult = (r: VerifyLicenseResult): "success" | "warning" | "danger" => {
    if (r.valid && r.status === "valid") return "success";
    if (r.valid) return "warning";
    return "danger";
  };

  return (
    <div className="space-y-6">
      <PageHeader
        title="离线证书校验"
        description="使用插件内嵌的 license.pub（或指定公钥）离线验证 .twlic 证书的 Ed25519 签名、有效期与设备指纹。"
      />

      <form onSubmit={handleVerify} className="studio-surface space-y-4 p-5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <label className="text-xs font-medium text-base-content/75">
            证书来源（粘贴 Token 或加载 .twlic 文件）
          </label>
          <Button
            type="button"
            size="xs"
            variant="neutral"
            outline
            onClick={handlePickFile}
            leftSection={<FileKey2 className="size-3.5" />}
          >
            打开 .twlic 文件…
          </Button>
        </div>

        {filePath && (
          <div className="flex items-center justify-between rounded-lg border border-base-300 bg-base-200/40 px-3 py-2 text-xs">
            <span className="font-mono-tabular truncate text-base-content/80">
              已选择文件：{filePath}
            </span>
            <Button
              type="button"
              size="xs"
              variant="ghost"
              onClick={() => setFilePath("")}
            >
              改用文本粘贴
            </Button>
          </div>
        )}

        {!filePath && (
          <Textarea
            rows={4}
            value={token}
            onChange={(e) => setToken(e.target.value)}
            placeholder="粘贴 <base64url(payload)>.<base64url(signature)> 格式的 .twlic 内容…"
            className="font-mono-tabular text-xs"
          />
        )}

        <div className="grid grid-cols-1 gap-4 border-t border-base-300/70 pt-4 md:grid-cols-2">
          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <label className="text-xs font-medium text-base-content/75">验签公钥来源</label>
              <GroupButton
                aria-label="公钥来源"
                variant="segmented"
                value={pubSource}
                onValueChange={(v) => setPubSource(v as "plugin" | "custom")}
                options={[
                  { value: "plugin", label: "插件 license.pub" },
                  { value: "custom", label: "自定义公钥" },
                ]}
              />
            </div>

            {pubSource === "plugin" ? (
              <Select
                aria-label="选择插件公钥"
                value={selectedPlugin?.slug ?? ""}
                onChange={(v) => setPluginSlug(String(v))}
                options={plugins.map((p) => ({
                  value: p.slug,
                  label: p.name,
                  detail: p.licensePub ? `${p.licensePub.slice(0, 14)}…` : "未配置",
                }))}
                placeholder="选择插件"
              />
            ) : (
              <Input
                value={customPub}
                onChange={(e) => setCustomPub(e.target.value)}
                placeholder="43 位 base64url Ed25519 公钥"
              />
            )}
          </div>

          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <div className="space-y-1.5">
              <label className="block text-xs font-medium text-base-content/75">
                期望产品 ID（可选）
              </label>
              <Input
                value={expectedProduct}
                onChange={(e) => setExpectedProduct(e.target.value)}
                placeholder="留空不限定"
              />
            </div>

            <div className="space-y-1.5">
              <label className="block text-xs font-medium text-base-content/75">
                待比对设备指纹（可选）
              </label>
              <Input
                value={expectedDevice}
                onChange={(e) => setExpectedDevice(e.target.value.toLowerCase())}
                placeholder="64 位 hex"
              />
            </div>
          </div>
        </div>

        <div className="flex justify-end pt-1">
          <Button
            type="submit"
            variant="primary"
            size="sm"
            disabled={verifying || (!token.trim() && !filePath.trim())}
            leftSection={<ShieldCheck className="size-3.5" />}
          >
            {verifying ? "校验中…" : "立即校验"}
          </Button>
        </div>
      </form>

      {error && (
        <StudioCallout tone="danger" title="校验执行失败">
          {error}
        </StudioCallout>
      )}

      {result && (
        <div className="space-y-4">
          <StudioCallout
            tone={toneForResult(result)}
            title={
              <span className="flex items-center gap-2">
                <span>{result.valid ? "验签通过" : "验签未通过"}</span>
                <Badge
                  size="xs"
                  variant={
                    result.valid && result.status === "valid"
                      ? "success"
                      : result.valid
                        ? "warning"
                        : "error"
                  }
                >
                  {result.status}
                </Badge>
              </span>
            }
          >
            {result.message}
          </StudioCallout>

          {result.payload && (
            <div className="studio-surface p-5 space-y-3">
              <h3 className="text-sm font-semibold text-base-content">证书声明详情</h3>
              <DetailGrid columns={3} bordered>
                <DetailItem label="被授权人">{result.payload.licensee}</DetailItem>
                <DetailItem label="产品 ID">
                  <span className="font-mono-tabular text-xs">{result.payload.product}</span>
                </DetailItem>
                <DetailItem label="协议版本">v{result.payload.v}</DetailItem>
                <DetailItem label="签发时间">
                  <span className="font-mono-tabular text-xs">
                    {formatShortDate(result.payload.issuedAt)}
                  </span>
                </DetailItem>
                <DetailItem label="到期时间">
                  <span className="font-mono-tabular text-xs">
                    {formatShortDate(result.payload.expiresAt)}
                  </span>
                </DetailItem>
                <DetailItem label="剩余天数">
                  {result.remainingDays !== null ? (
                    <span
                      className={`font-mono-tabular font-medium ${
                        result.isExpired ? "text-error" : "text-success"
                      }`}
                    >
                      {result.isExpired ? "已过期" : `${result.remainingDays} 天`}
                    </span>
                  ) : (
                    "—"
                  )}
                </DetailItem>
                <DetailItem label="绑定设备指纹" span={3}>
                  {result.payload.device ? (
                    <span className="font-mono-tabular text-xs break-all">
                      {result.payload.device}
                    </span>
                  ) : (
                    <span className="text-xs text-base-content/60">未绑定特定设备</span>
                  )}
                </DetailItem>
              </DetailGrid>
            </div>
          )}
        </div>
      )}
    </div>
  );
};
