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
} from "dishui/core";
import { DetailGrid, DetailItem, StudioCallout } from "../components/StudioPrimitives";
import {
  Copy,
  Cpu,
  Download,
  FolderOpen,
  Hammer,
  Search,
  ShieldCheck,
  Stamp,
  Trash2,
} from "lucide-react";
import { api, errorMessage, formatIsoDateOnly, formatShortDate } from "../api";
import type {
  IssuedLicenseRecord,
  NavSection,
  VaultStatus,
  WorkspaceOverview,
} from "../types";

export interface LicensePageProps {
  overview: WorkspaceOverview | null;
  vault: VaultStatus | null;
  selectedPluginSlug: string;
  onSelectPluginSlug: (slug: string) => void;
  issuedLicenses: IssuedLicenseRecord[];
  onIssued: (record: IssuedLicenseRecord) => void;
  onDeleteRecord: (id: string) => Promise<void>;
  onUseForBuild: (filePath: string) => void;
  onInspectInVerify: (token: string, pluginSlug: string) => void;
  onCopyText: (text: string, label: string) => void;
  onRevealPath: (path: string) => void;
  onNavigate: (section: NavSection) => void;
  onToast: (tone: "info" | "success" | "danger", message: string) => void;
}

const DAY_PRESETS = [7, 30, 90, 365];
const HEX64_RE = /^[0-9a-f]{64}$/;

export const LicensePage: React.FC<LicensePageProps> = ({
  overview,
  vault,
  selectedPluginSlug,
  onSelectPluginSlug,
  issuedLicenses,
  onIssued,
  onDeleteRecord,
  onUseForBuild,
  onInspectInVerify,
  onCopyText,
  onRevealPath,
  onNavigate,
  onToast,
}) => {
  const plugins = useMemo(
    () => (overview?.plugins ?? []).filter((p) => p.requiresLicense),
    [overview?.plugins],
  );
  const activePlugin = useMemo(
    () =>
      plugins.find((p) => p.relPath === selectedPluginSlug || p.slug === selectedPluginSlug) ??
      plugins[0] ??
      null,
    [plugins, selectedPluginSlug],
  );

  const [product, setProduct] = useState<string>(
    activePlugin?.id ?? "thoughtworks.browser-pro",
  );
  const [licensee, setLicensee] = useState<string>("");
  const [expiryMode, setExpiryMode] = useState<"days" | "until">("days");
  const [days, setDays] = useState<string>("30");
  const [untilDate, setUntilDate] = useState<string>(() => {
    const d = new Date();
    d.setUTCDate(d.getUTCDate() + 30);
    return d.toISOString().slice(0, 10);
  });
  const [device, setDevice] = useState<string>("");
  const [note, setNote] = useState<string>("");
  const [outPath, setOutPath] = useState<string>("");

  const [submitting, setSubmitting] = useState(false);
  const [detectingDevice, setDetectingDevice] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [latestIssued, setLatestIssued] = useState<IssuedLicenseRecord | null>(null);

  const [searchQuery, setSearchQuery] = useState("");
  const [pendingDelete, setPendingDelete] = useState<IssuedLicenseRecord | null>(null);

  useEffect(() => {
    if (activePlugin?.id) {
      setProduct(activePlugin.id);
    }
  }, [activePlugin?.id]);

  const pluginSync = vault?.pluginSync.find((s) => s.slug === activePlugin?.slug);
  const keyReady = vault?.licenseKey.valid === true;
  const pubMismatched = pluginSync?.status === "mismatched";

  const deviceInvalid = device.trim().length > 0 && !HEX64_RE.test(device.trim());

  const handleDetectDevice = async () => {
    if (!activePlugin) return;
    setDetectingDevice(true);
    try {
      const fp = await api.detectLocalDeviceFingerprint(activePlugin.slug);
      setDevice(fp);
      onToast("success", "已读取本机设备指纹");
    } catch (err) {
      onToast("danger", errorMessage(err));
    } finally {
      setDetectingDevice(false);
    }
  };

  const handlePickOutPath = async () => {
    const safeName = (licensee.trim() || "customer").replace(/[^a-zA-Z0-9-_]/g, "-");
    const picked = await api.saveFile("选择证书输出路径", `${safeName}.twlic`, [
      { name: "ThoughtWorks License", extensions: ["twlic"] },
    ]);
    if (picked) setOutPath(picked);
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setFormError(null);

    if (!licensee.trim()) {
      setFormError("请填写被授权人或企业名称。");
      return;
    }
    if (!product.trim()) {
      setFormError("请填写产品 ID。");
      return;
    }
    if (deviceInvalid) {
      setFormError("设备指纹必须为 64 位小写十六进制 SHA-256 字符串，或留空。");
      return;
    }

    let parsedDays: number | null = null;
    let parsedUntil: string | null = null;
    if (expiryMode === "days") {
      const num = Number.parseInt(days, 10);
      if (!Number.isInteger(num) || num <= 0 || num > 36500) {
        setFormError("有效天数必须为 1 至 36500 之间的整数。");
        return;
      }
      parsedDays = num;
    } else {
      if (!/^\d{4}-\d{2}-\d{2}$/.test(untilDate.trim())) {
        setFormError("到期日期必须采用 YYYY-MM-DD 格式。");
        return;
      }
      parsedUntil = untilDate.trim();
    }

    setSubmitting(true);
    try {
      const rec = await api.issueLicense({
        product: product.trim(),
        licensee: licensee.trim(),
        days: parsedDays,
        until: parsedUntil,
        device: device.trim() || null,
        note: note.trim() || null,
        outPath: outPath.trim() || null,
        pluginSlug: activePlugin?.slug ?? null,
        keyPath: null,
      });
      setLatestIssued(rec);
      onIssued(rec);
      onToast("success", `已为 ${rec.licensee} 签发 .twlic 证书`);
    } catch (err) {
      setFormError(errorMessage(err));
    } finally {
      setSubmitting(false);
    }
  };

  const handleSaveAs = async (rec: IssuedLicenseRecord) => {
    const safeName = rec.licensee.replace(/[^a-zA-Z0-9-_]/g, "-") || "license";
    const picked = await api.saveFile("另存为 .twlic 文件", `${safeName}.twlic`, [
      { name: "ThoughtWorks License", extensions: ["twlic"] },
    ]);
    if (!picked) return;
    try {
      await api.saveLicenseToFile(picked, rec.token);
      onToast("success", `已保存到 ${picked}`);
    } catch (err) {
      onToast("danger", errorMessage(err));
    }
  };

  const filteredLedger = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return issuedLicenses;
    return issuedLicenses.filter(
      (r) =>
        r.licensee.toLowerCase().includes(q) ||
        r.product.toLowerCase().includes(q) ||
        (r.note ?? "").toLowerCase().includes(q) ||
        (r.device ?? "").toLowerCase().includes(q),
    );
  }, [issuedLicenses, searchQuery]);

  return (
    <div className="space-y-6">
      <PageHeader
        title="签发离线 Pro 证书"
        description="使用 Ed25519 私钥离线签发 .twlic 证书，完全兼容 Browser Pro 及后续 ThoughtWorks Pro 插件验签。"
      />

      {(!keyReady || pubMismatched) && (
        <StudioCallout
          tone={pubMismatched ? "danger" : "warning"}
          title={
            !keyReady
              ? "尚未生成证书签发密钥 (license-signing.key)"
              : "签名私钥与插件内嵌的 license.pub 不匹配"
          }
          action={
            <Button type="button" size="xs" variant="primary" onClick={() => onNavigate("keys")}>
              前往密钥管理
            </Button>
          }
        >
          {!keyReady
            ? "请先在密钥管理页生成 Ed25519 证书私钥（保存在 ~/.thoughtworks/pro/license-signing.key），并将公钥同步至插件目录。"
            : "当前私钥派生的公钥与插件 license.pub 不一致，签发出的证书将无法通过插件验签。请先同步公钥并重新打包插件。"}
        </StudioCallout>
      )}

      {/* Split workbench */}
      <div className="grid grid-cols-1 gap-5 lg:grid-cols-12">
        {/* Left: Issue Form */}
        <form onSubmit={handleSubmit} className="studio-surface space-y-4 p-5 lg:col-span-6">
          <div className="flex items-center justify-between border-b border-base-300/70 pb-3">
            <h2 className="text-sm font-semibold text-base-content">证书参数配置</h2>
            <Badge variant="ghost" size="xs">
              Ed25519 · v1
            </Badge>
          </div>

          <div className="grid grid-cols-1 gap-3.5 sm:grid-cols-2">
            <div className="space-y-1.5">
              <label className="block text-xs font-medium text-base-content/75">关联插件</label>
              <Select
                aria-label="关联插件"
                value={activePlugin?.slug ?? ""}
                onChange={(v) => onSelectPluginSlug(String(v))}
                options={plugins.map((p) => ({
                  value: p.slug,
                  label: p.name,
                  detail: p.id,
                }))}
                placeholder="选择插件"
              />
            </div>

            <div className="space-y-1.5">
              <label className="block text-xs font-medium text-base-content/75">产品 ID</label>
              <Input
                value={product}
                onChange={(e) => setProduct(e.target.value)}
                placeholder="thoughtworks.browser-pro"
              />
            </div>
          </div>

          <div className="space-y-1.5">
            <label className="block text-xs font-medium text-base-content/75">
              被授权人 / 组织名称 <span className="text-error">*</span>
            </label>
            <Input
              value={licensee}
              onChange={(e) => setLicensee(e.target.value)}
              placeholder="例如：Acme Studio / 张三"
              required
            />
          </div>

          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <label className="block text-xs font-medium text-base-content/75">有效期设定</label>
              <GroupButton
                aria-label="有效期方式"
                variant="segmented"
                value={expiryMode}
                onValueChange={(v) => setExpiryMode(v as "days" | "until")}
                options={[
                  { value: "days", label: "按天数" },
                  { value: "until", label: "指定到期日" },
                ]}
              />
            </div>

            {expiryMode === "days" ? (
              <div className="space-y-2">
                <div className="flex items-center gap-2">
                  <Input
                    type="number"
                    min={1}
                    max={36500}
                    value={days}
                    onChange={(e) => setDays(e.target.value)}
                    className="w-32"
                  />
                  <span className="text-xs text-base-content/60">天</span>
                  <div className="ml-auto flex items-center gap-1.5">
                    {DAY_PRESETS.map((preset) => (
                      <button
                        key={preset}
                        type="button"
                        onClick={() => setDays(String(preset))}
                        className={`cursor-pointer rounded-md border px-2 py-1 text-xs tabular-nums transition-colors ${
                          days === String(preset)
                            ? "border-primary bg-primary/10 font-medium text-primary"
                            : "border-base-300 bg-base-100 text-base-content/70 hover:text-base-content"
                        }`}
                      >
                        {preset}天
                      </button>
                    ))}
                  </div>
                </div>
              </div>
            ) : (
              <div className="space-y-1">
                <Input
                  type="date"
                  value={untilDate}
                  onChange={(e) => setUntilDate(e.target.value)}
                />
                <p className="text-[11px] text-base-content/50">
                  证书将在所选 UTC 日期结束（次日 00:00:00Z）失效。
                </p>
              </div>
            )}
          </div>

          <div className="space-y-1.5">
            <div className="flex items-center justify-between">
              <label className="block text-xs font-medium text-base-content/75">
                设备指纹绑定（可选，64 位小写 hex）
              </label>
              <Button
                type="button"
                size="xs"
                variant="ghost"
                disabled={detectingDevice || !activePlugin}
                onClick={handleDetectDevice}
                leftSection={<Cpu className="size-3" />}
              >
                {detectingDevice ? "读取中…" : "读取本机指纹"}
              </Button>
            </div>
            <Input
              value={device}
              onChange={(e) => setDevice(e.target.value.toLowerCase())}
              placeholder="留空则不限制设备；或粘贴 tw-browser-agent --device-fingerprint 输出"
              variant={deviceInvalid ? "error" : undefined}
            />
            {deviceInvalid && (
              <p role="alert" className="text-xs text-error">
                当前长度 {device.trim().length}/64，仅允许 0-9 和小写 a-f。
              </p>
            )}
          </div>

          <div className="grid grid-cols-1 gap-3.5 sm:grid-cols-2">
            <div className="space-y-1.5">
              <label className="block text-xs font-medium text-base-content/75">备注（仅本地记录）</label>
              <Input
                value={note}
                onChange={(e) => setNote(e.target.value)}
                placeholder="订单号 / 客户渠道 / 用途"
              />
            </div>

            <div className="space-y-1.5">
              <label className="block text-xs font-medium text-base-content/75">
                输出文件路径（可选）
              </label>
              <div className="flex items-center gap-1.5">
                <Input
                  value={outPath}
                  onChange={(e) => setOutPath(e.target.value)}
                  placeholder="默认 ~/.thoughtworks/pro/issued/"
                  className="flex-1"
                />
                <Button
                  type="button"
                  size="sm"
                  variant="neutral"
                  outline
                  onClick={handlePickOutPath}
                >
                  选择
                </Button>
              </div>
            </div>
          </div>

          {formError && (
            <StudioCallout tone="danger" title="无法签发证书">
              {formError}
            </StudioCallout>
          )}

          <div className="flex items-center justify-end gap-2 pt-2">
            <Button
              type="submit"
              variant="primary"
              size="sm"
              disabled={submitting || !keyReady || pubMismatched || deviceInvalid}
              leftSection={<Stamp className="size-3.5" />}
            >
              {submitting ? "签发中…" : "签发 .twlic 证书"}
            </Button>
          </div>
        </form>

        {/* Right: Issued Certificate Result */}
        <div className="studio-surface flex flex-col p-5 lg:col-span-6">
          <div className="flex items-center justify-between border-b border-base-300/70 pb-3">
            <h2 className="text-sm font-semibold text-base-content">签发结果</h2>
            {latestIssued && (
              <Badge variant="success" size="xs" dot>
                已生成并写入台账
              </Badge>
            )}
          </div>

          {!latestIssued ? (
            <div className="flex flex-1 items-center justify-center py-8">
              <EmptyState
                variant="plain"
                fill={false}
                icon={<Stamp />}
                title="等待签发证书"
                description="填写左侧被授权人与有效期后点击签发，生成的 .twlic Token 与落盘路径将在此展示。"
              />
            </div>
          ) : (
            <div className="mt-4 flex flex-1 flex-col space-y-4">
              <DetailGrid columns={2} bordered>
                <DetailItem label="被授权人">{latestIssued.licensee}</DetailItem>
                <DetailItem label="产品">
                  <span className="font-mono-tabular text-xs">{latestIssued.product}</span>
                </DetailItem>
                <DetailItem label="签发时间">
                  <span className="font-mono-tabular text-xs">
                    {formatShortDate(latestIssued.issuedAt)}
                  </span>
                </DetailItem>
                <DetailItem label="到期时间">
                  <span className="font-mono-tabular text-xs">
                    {formatShortDate(latestIssued.expiresAt)}
                  </span>
                </DetailItem>
                <DetailItem label="设备绑定" span={2}>
                  {latestIssued.device ? (
                    <span className="font-mono-tabular text-xs break-all">
                      {latestIssued.device}
                    </span>
                  ) : (
                    <span className="text-xs text-base-content/60">不限设备（通用授权）</span>
                  )}
                </DetailItem>
                <DetailItem label="保存路径" span={2}>
                  <span className="font-mono-tabular text-xs break-all">
                    {latestIssued.filePath ?? "—"}
                  </span>
                </DetailItem>
              </DetailGrid>

              <div className="space-y-1.5">
                <div className="text-xs font-medium text-base-content/70">.twlic 证书内容</div>
                <div className="font-mono-tabular max-h-28 overflow-y-auto rounded-lg border border-base-300 bg-base-200/45 p-3 text-xs leading-5 break-all select-all">
                  {latestIssued.token}
                </div>
              </div>

              <div className="mt-auto flex flex-wrap items-center gap-2 pt-2">
                <Button
                  type="button"
                  size="sm"
                  variant="primary"
                  onClick={() => onCopyText(latestIssued.token, "证书 Token")}
                  leftSection={<Copy className="size-3.5" />}
                >
                  复制 Token
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="neutral"
                  outline
                  onClick={() => handleSaveAs(latestIssued)}
                  leftSection={<Download className="size-3.5" />}
                >
                  另存为…
                </Button>
                {latestIssued.filePath && (
                  <>
                    <Button
                      type="button"
                      size="sm"
                      variant="neutral"
                      outline
                      onClick={() => onRevealPath(latestIssued.filePath!)}
                      leftSection={<FolderOpen className="size-3.5" />}
                    >
                      定位文件
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="neutral"
                      outline
                      onClick={() => onUseForBuild(latestIssued.filePath!)}
                      leftSection={<Hammer className="size-3.5" />}
                    >
                      附带到分发包构建
                    </Button>
                  </>
                )}
              </div>
            </div>
          )}
        </div>
      </div>

      {/* Issued Certificate Ledger */}
      <section className="space-y-3">
        <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
          <div>
            <h2 className="text-sm font-semibold text-base-content">
              签发台账 ({issuedLicenses.length})
            </h2>
            <p className="text-xs text-base-content/55">
              本地保存在 <span className="font-mono-tabular">~/.thoughtworks/pro/issued-ledger.json</span>
            </p>
          </div>
          <div className="w-full sm:w-64">
            <Input
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder="搜索被授权人 / 产品 / 备注…"
              leftSection={<Search className="size-3.5 text-base-content/50" />}
            />
          </div>
        </div>

        {issuedLicenses.length === 0 ? (
          <EmptyState
            fill={false}
            icon={<Stamp />}
            title="尚无签发记录"
            description="使用上方表单签发第一份 .twlic 证书后，历史记录将沉淀在这里以便追溯、复制或随包分发。"
          />
        ) : filteredLedger.length === 0 ? (
          <EmptyState
            fill={false}
            variant="plain"
            title="无匹配记录"
            description={`没有找到包含「${searchQuery}」的证书记录。`}
            action={
              <Button type="button" size="xs" variant="ghost" onClick={() => setSearchQuery("")}>
                清空搜索条件
              </Button>
            }
          />
        ) : (
          <div className="studio-surface overflow-x-auto">
            <table className="w-full border-collapse text-left text-sm">
              <thead>
                <tr className="border-b border-base-300 bg-base-200/45 text-xs font-medium text-base-content/60">
                  <th className="px-4 py-2.5">被授权人</th>
                  <th className="px-4 py-2.5">产品</th>
                  <th className="px-4 py-2.5">到期日期</th>
                  <th className="px-4 py-2.5">设备限制</th>
                  <th className="px-4 py-2.5">备注</th>
                  <th className="px-4 py-2.5 text-right">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-base-300/70">
                {filteredLedger.map((rec) => {
                  const expired = new Date(rec.expiresAt).getTime() <= Date.now();
                  return (
                    <tr key={rec.id} className="hover:bg-base-200/30">
                      <td className="px-4 py-2.5 text-xs font-medium text-base-content">
                        {rec.licensee}
                      </td>
                      <td className="font-mono-tabular px-4 py-2.5 text-xs text-base-content/75">
                        {rec.product}
                      </td>
                      <td className="font-mono-tabular px-4 py-2.5 text-xs">
                        <span className={expired ? "text-error" : "text-base-content/80"}>
                          {formatIsoDateOnly(rec.expiresAt)}
                        </span>
                        {expired && (
                          <Badge variant="error" size="xs" className="ml-1.5">
                            已过期
                          </Badge>
                        )}
                      </td>
                      <td className="px-4 py-2.5 text-xs text-base-content/65">
                        {rec.device ? (
                          <span className="font-mono-tabular" title={rec.device}>
                            {rec.device.slice(0, 10)}…
                          </span>
                        ) : (
                          "不限设备"
                        )}
                      </td>
                      <td className="max-w-[180px] truncate px-4 py-2.5 text-xs text-base-content/60">
                        {rec.note ?? "—"}
                      </td>
                      <td className="px-4 py-2.5 text-right">
                        <div className="inline-flex items-center gap-1">
                          <Button
                            type="button"
                            size="xs"
                            variant="ghost"
                            onClick={() => onCopyText(rec.token, `${rec.licensee} 证书 Token`)}
                            title="复制 Token"
                          >
                            复制
                          </Button>
                          <Button
                            type="button"
                            size="xs"
                            variant="ghost"
                            onClick={() =>
                              onInspectInVerify(rec.token, activePlugin?.slug ?? "browser-pro")
                            }
                            title="前往验签"
                            leftSection={<ShieldCheck className="size-3" />}
                          >
                            验签
                          </Button>
                          {rec.filePath && (
                            <Button
                              type="button"
                              size="xs"
                              variant="ghost"
                              onClick={() => onUseForBuild(rec.filePath!)}
                              title="附带到下次分发打包"
                            >
                              用于打包
                            </Button>
                          )}
                          <Button
                            type="button"
                            size="xs"
                            variant="ghost"
                            onClick={() => setPendingDelete(rec)}
                            aria-label={`删除 ${rec.licensee} 的台账记录`}
                          >
                            <Trash2 className="size-3.5 text-base-content/55 hover:text-error" />
                          </Button>
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </section>

      <ConfirmDialog
        open={Boolean(pendingDelete)}
        onClose={() => setPendingDelete(null)}
        onConfirm={async () => {
          if (pendingDelete) {
            await onDeleteRecord(pendingDelete.id);
          }
        }}
        title="删除证书台账记录"
        objectName={pendingDelete?.licensee ?? ""}
        consequence="此操作仅从本地台账列表中移除记录，不会撤销已分发给客户的离线 .twlic 文件。"
        confirmLabel="移除记录"
        cancelLabel="取消"
      />
    </div>
  );
};
