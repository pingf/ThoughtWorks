import React from "react";
import { Badge, Button } from "dishui/core";
import {
  FolderOpen,
  Globe,
  Hammer,
  KeyRound,
  LayoutDashboard,
  Moon,
  Rocket,
  ShieldCheck,
  Stamp,
  Sun,
} from "lucide-react";
import type { NavSection } from "../types";
import studioPkg from "../../package.json";

export interface ShellLayoutProps {
  activeSection: NavSection;
  onSelectSection: (section: NavSection) => void;
  theme: "light" | "dark";
  onToggleTheme: () => void;
  workspaceRoot: string | null;
  workspaceValid: boolean;
  onChangeWorkspace: () => void;
  activeBuildKind: "app" | "plugin" | null;
  keysAttentionCount: number;
  proxyActive?: boolean;
  toast: { tone: "info" | "success" | "danger"; message: string } | null;
  children: React.ReactNode;
}

const NAV_ITEMS: Array<{
  id: NavSection;
  label: string;
  subtitle: string;
  icon: React.FC<{ className?: string }>;
}> = [
  { id: "overview", label: "工作台概览", subtitle: "主应用、插件与环境", icon: LayoutDashboard },
  { id: "app-release", label: "主应用打包", subtitle: "ThoughtWorks 发行包", icon: Rocket },
  { id: "builder", label: "插件构建打包", subtitle: "Pro / Official / Partner", icon: Hammer },
  { id: "licenses", label: "签发证书", subtitle: "生成与管理 .twlic", icon: Stamp },
  { id: "verify", label: "证书校验", subtitle: "离线验签与诊断", icon: ShieldCheck },
  { id: "keys", label: "密钥管理", subtitle: "双密钥与公钥同步", icon: KeyRound },
];

function compactPath(path: string | null): string {
  if (!path) return "未选择工作区";
  const parts = path.split(/[\\/]/).filter(Boolean);
  if (parts.length <= 2) return path;
  return `…/${parts.slice(-2).join("/")}`;
}

export const ShellLayout: React.FC<ShellLayoutProps> = ({
  activeSection,
  onSelectSection,
  theme,
  onToggleTheme,
  workspaceRoot,
  workspaceValid,
  onChangeWorkspace,
  activeBuildKind,
  keysAttentionCount,
  proxyActive = false,
  toast,
  children,
}) => {
  return (
    <div className="flex h-screen w-screen overflow-hidden bg-base-100 text-base-content">
      {/* Sidebar */}
      <aside className="flex w-[236px] shrink-0 flex-col border-r border-base-300 bg-base-200/45 select-none">
        {/* Brand */}
        <div className="flex items-center gap-2.5 border-b border-base-300 px-4 py-3.5">
          <div className="flex size-7 shrink-0 items-center justify-center rounded-md bg-primary text-xs font-semibold tracking-tight text-primary-content">
            TW
          </div>
          <div className="min-w-0 flex-1">
            <div className="truncate text-sm font-semibold leading-tight text-base-content">
              Pro Studio
            </div>
            <div className="truncate text-[11px] leading-tight text-base-content/55">
              ThoughtWorks 打包与签发台
            </div>
          </div>
        </div>

        {/* Navigation */}
        <nav aria-label="主导航" className="flex-1 space-y-1 overflow-y-auto px-2.5 py-3">
          {NAV_ITEMS.map((item) => {
            const Icon = item.icon;
            const active = activeSection === item.id;
            const showRunning =
              (item.id === "app-release" && activeBuildKind === "app") ||
              (item.id === "builder" && activeBuildKind === "plugin");
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => onSelectSection(item.id)}
                aria-current={active ? "page" : undefined}
                className={`group flex w-full cursor-pointer items-center gap-2.5 rounded-lg px-2.5 py-2 text-left transition-colors duration-150 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary ${
                  active
                    ? "bg-base-100 text-base-content shadow-xs ring-1 ring-base-300/80"
                    : "text-base-content/75 hover:bg-base-200/80 hover:text-base-content"
                }`}
              >
                <Icon
                  className={`size-4 shrink-0 ${
                    active ? "text-primary" : "text-base-content/55 group-hover:text-base-content/80"
                  }`}
                />
                <div className="min-w-0 flex-1">
                  <div className="truncate text-sm font-medium leading-tight">{item.label}</div>
                  <div className="truncate text-[11px] leading-tight text-base-content/50">
                    {item.subtitle}
                  </div>
                </div>
                {showRunning && (
                  <Badge variant="info" size="xs" dot>
                    构建中
                  </Badge>
                )}
                {item.id === "keys" && keysAttentionCount > 0 && (
                  <Badge variant="warning" size="xs">
                    {keysAttentionCount}
                  </Badge>
                )}
              </button>
            );
          })}
        </nav>

        {/* Footer workspace + theme */}
        <div className="space-y-2 border-t border-base-300 p-3">
          <button
            type="button"
            onClick={onChangeWorkspace}
            title={workspaceRoot ?? "点击选择 ThoughtWorks 仓库目录"}
            className="flex w-full cursor-pointer items-center gap-2 rounded-lg border border-base-300 bg-base-100 px-2.5 py-1.5 text-left transition-colors duration-150 hover:border-base-content/25 focus-visible:outline-2 focus-visible:outline-primary"
          >
            <FolderOpen className="size-3.5 shrink-0 text-base-content/60" />
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-1.5">
                <span className="truncate text-xs font-medium text-base-content">
                  {compactPath(workspaceRoot)}
                </span>
              </div>
              <div className="text-[11px] text-base-content/50">
                {workspaceValid ? "工作区已连接" : "点击选择仓库"}
              </div>
            </div>
          </button>

          <div className="flex items-center justify-between px-0.5">
            <div className="flex items-center gap-1.5">
              <span className="font-mono-tabular text-[11px] text-base-content/45">
                v{studioPkg.version}
              </span>
              {proxyActive && (
                <Badge variant="success" size="xs">
                  <span className="inline-flex items-center gap-1">
                    <Globe className="size-2.5" />
                    代理已开启
                  </span>
                </Badge>
              )}
            </div>
            <Button
              type="button"
              variant="ghost"
              size="xs"
              onClick={onToggleTheme}
              aria-label={theme === "dark" ? "切换到浅色主题" : "切换到深色主题"}
              leftSection={
                theme === "dark" ? <Sun className="size-3.5" /> : <Moon className="size-3.5" />
              }
            >
              {theme === "dark" ? "浅色" : "深色"}
            </Button>
          </div>
        </div>
      </aside>

      {/* Main content */}
      <main className="relative flex min-w-0 flex-1 flex-col overflow-hidden bg-base-100">
        {toast && (
          <div
            role="status"
            aria-live="polite"
            className={`pointer-events-none fixed right-6 top-4 z-50 flex items-center gap-2 rounded-lg border px-3.5 py-2 text-xs font-medium shadow-sm ${
              toast.tone === "success"
                ? "border-success/35 bg-base-100 text-base-content"
                : toast.tone === "danger"
                  ? "border-error/35 bg-base-100 text-error"
                  : "border-base-300 bg-base-100 text-base-content"
            }`}
          >
            <span
              className={`size-2 rounded-full ${
                toast.tone === "success"
                  ? "bg-success"
                  : toast.tone === "danger"
                    ? "bg-error"
                    : "bg-info"
              }`}
            />
            {toast.message}
          </div>
        )}
        <div className="min-h-0 flex-1 overflow-y-auto px-7 py-6">
          <div className="mx-auto w-full max-w-[1140px]">{children}</div>
        </div>
      </main>
    </div>
  );
};
