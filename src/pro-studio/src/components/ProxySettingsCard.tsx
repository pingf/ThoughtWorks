import React, { useEffect, useState } from "react";
import { Badge, Button, Input, Switch } from "dishui/core";
import { ChevronDown, ChevronRight, Globe, Save, Wifi } from "lucide-react";
import { api, errorMessage } from "../api";
import type { ProxyConfig } from "../types";

export interface ProxySettingsCardProps {
  proxy: ProxyConfig | null;
  envProxyDetected: string | null;
  disabled?: boolean;
  onSaveProxyConfig: (params: {
    enabled: boolean;
    url: string | null;
    noProxy: string | null;
  }) => Promise<void>;
}

const PROXY_PRESETS = [
  { label: "Clash (7890)", url: "http://127.0.0.1:7890" },
  { label: "Clash Verge (7897)", url: "http://127.0.0.1:7897" },
  { label: "HTTP (1087)", url: "http://127.0.0.1:1087" },
  { label: "SOCKS5 (1080)", url: "socks5://127.0.0.1:1080" },
] as const;

function redactProxyForDisplay(url: string): string {
  const idx = url.indexOf("://");
  if (idx < 0) return url;
  const scheme = url.slice(0, idx);
  const rest = url.slice(idx + 3);
  const at = rest.lastIndexOf("@");
  return at >= 0 ? `${scheme}://***@${rest.slice(at + 1)}` : url;
}

export const ProxySettingsCard: React.FC<ProxySettingsCardProps> = ({
  proxy,
  envProxyDetected,
  disabled = false,
  onSaveProxyConfig,
}) => {
  const [expanded, setExpanded] = useState<boolean>(false);
  const [enabled, setEnabled] = useState<boolean>(false);
  const [url, setUrl] = useState<string>("");
  const [noProxy, setNoProxy] = useState<string>("");
  const [hydrated, setHydrated] = useState<boolean>(false);
  const [saving, setSaving] = useState<boolean>(false);
  const [testing, setTesting] = useState<boolean>(false);
  const [testResult, setTestResult] = useState<{
    tone: "success" | "danger";
    message: string;
  } | null>(null);

  useEffect(() => {
    if (!proxy || hydrated) return;
    setEnabled(proxy.enabled);
    setUrl(proxy.url ?? "");
    setNoProxy(proxy.noProxy ?? "");
    setHydrated(true);
  }, [proxy, hydrated]);

  const savedEnabled = proxy?.enabled ?? false;
  const savedUrl = proxy?.url ?? "";
  const isDirty =
    enabled !== savedEnabled ||
    url.trim() !== savedUrl.trim() ||
    noProxy.trim() !== (proxy?.noProxy ?? "").trim();

  const handleSave = async () => {
    setSaving(true);
    setTestResult(null);
    try {
      await onSaveProxyConfig({
        enabled,
        url: url.trim() || null,
        noProxy: noProxy.trim() || null,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleTest = async () => {
    const target = url.trim();
    if (!target) {
      setTestResult({
        tone: "danger",
        message: "请先填写代理地址，例如 http://127.0.0.1:7890",
      });
      return;
    }
    setTesting(true);
    setTestResult(null);
    try {
      const msg = await api.testProxyConnection(target);
      setTestResult({ tone: "success", message: msg });
    } catch (err) {
      setTestResult({ tone: "danger", message: errorMessage(err) });
    } finally {
      setTesting(false);
    }
  };

  return (
    <div className="border-t border-base-300/70 pt-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <button
          type="button"
          onClick={() => setExpanded((v) => !v)}
          className="flex cursor-pointer items-center gap-1.5 text-xs font-medium text-base-content/80 hover:text-base-content"
        >
          {expanded ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
          <Globe className="size-3.5 text-primary" />
          <span>网络代理配置（Apple 公证 / 依赖下载）</span>
          {savedEnabled && savedUrl ? (
            <Badge variant="success" size="xs" className="ml-1 font-mono-tabular">
              已启用 · {redactProxyForDisplay(savedUrl)}
            </Badge>
          ) : envProxyDetected ? (
            <Badge variant="info" size="xs" className="ml-1 font-mono-tabular">
              系统环境代理 · {envProxyDetected}
            </Badge>
          ) : (
            <Badge variant="ghost" size="xs" className="ml-1">
              直连（未配置代理）
            </Badge>
          )}
          {isDirty && (
            <Badge variant="warning" size="xs">
              未保存
            </Badge>
          )}
        </button>

        {expanded && (
          <div className="flex items-center gap-1.5">
            <Button
              type="button"
              size="xs"
              variant="ghost"
              disabled={disabled || testing || !url.trim()}
              onClick={() => void handleTest()}
              leftSection={<Wifi className="size-3" />}
            >
              {testing ? "测试中…" : "测试连通性"}
            </Button>
            <Button
              type="button"
              size="xs"
              variant="neutral"
              outline
              disabled={disabled || saving}
              onClick={() => void handleSave()}
              leftSection={<Save className="size-3" />}
            >
              {saving ? "保存中…" : "保存代理配置"}
            </Button>
          </div>
        )}
      </div>

      {expanded && (
        <div className="mt-3 space-y-3 rounded-lg border border-base-300/80 bg-base-200/30 p-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <div className="text-xs font-medium text-base-content">为构建、插件打包与 Apple 公证启用代理</div>
              <div className="text-[11px] text-base-content/55">
                启用后自动注入 <code className="font-mono">HTTP_PROXY / HTTPS_PROXY / ALL_PROXY</code>，并作用于中间证书下载与 <code className="font-mono">notarytool</code>。
              </div>
            </div>
            <Switch
              aria-label="启用网络代理"
              checked={enabled}
              disabled={disabled}
              onChange={(checked) => {
                setEnabled(checked);
                if (checked && !url.trim()) {
                  setUrl("http://127.0.0.1:7890");
                }
              }}
            />
          </div>

          <div className="grid grid-cols-1 gap-3 md:grid-cols-12">
            <div className="space-y-1.5 md:col-span-7">
              <label className="block text-xs font-medium text-base-content/75">
                代理地址（支持 http://、https://、socks5://、socks5h://）
              </label>
              <Input
                value={url}
                disabled={disabled}
                onChange={(e) => {
                  setUrl(e.target.value);
                  setTestResult(null);
                }}
                placeholder="例如：http://127.0.0.1:7890 或 socks5://127.0.0.1:7890"
              />
              <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                <span className="text-[11px] text-base-content/50">常用端口：</span>
                {PROXY_PRESETS.map((preset) => (
                  <button
                    key={preset.url}
                    type="button"
                    disabled={disabled}
                    onClick={() => {
                      setUrl(preset.url);
                      setEnabled(true);
                      setTestResult(null);
                    }}
                    className="cursor-pointer rounded border border-base-300 bg-base-100 px-2 py-0.5 text-[11px] text-base-content/75 transition-colors hover:border-primary/50 hover:text-base-content disabled:opacity-50"
                  >
                    {preset.label}
                  </button>
                ))}
              </div>
            </div>

            <div className="space-y-1.5 md:col-span-5">
              <label className="block text-xs font-medium text-base-content/75">
                绕过代理列表（NO_PROXY，可选）
              </label>
              <Input
                value={noProxy}
                disabled={disabled}
                onChange={(e) => setNoProxy(e.target.value)}
                placeholder="localhost,127.0.0.1,::1"
              />
              <p className="text-[11px] text-base-content/50">
                留空默认绕过 <code className="font-mono">localhost,127.0.0.1,::1</code>。
              </p>
            </div>
          </div>

          {testResult && (
            <div
              role="status"
              className={`rounded-md border px-2.5 py-1.5 text-xs ${
                testResult.tone === "success"
                  ? "border-success/35 bg-success/10 text-success"
                  : "border-error/35 bg-error/10 text-error"
              }`}
            >
              {testResult.message}
            </div>
          )}
        </div>
      )}
    </div>
  );
};
