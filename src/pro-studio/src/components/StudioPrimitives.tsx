import React from "react";
import { AlertTriangle, CheckCircle2, Info, XCircle } from "lucide-react";

export type BannerTone = "info" | "success" | "warning" | "danger" | "neutral";

const TONE_STYLE: Record<BannerTone, string> = {
  info: "border-info/35 bg-info/10 text-base-content",
  success: "border-success/35 bg-success/10 text-base-content",
  warning: "border-warning/40 bg-warning/10 text-base-content",
  danger: "border-error/35 bg-error/10 text-base-content",
  neutral: "border-base-300 bg-base-200/60 text-base-content",
};

const TONE_ICON_COLOR: Record<BannerTone, string> = {
  info: "text-info",
  success: "text-success",
  warning: "text-warning",
  danger: "text-error",
  neutral: "text-base-content/60",
};

export interface StudioCalloutProps {
  tone?: BannerTone;
  title?: React.ReactNode;
  action?: React.ReactNode;
  className?: string;
  children?: React.ReactNode;
}

export const StudioCallout: React.FC<StudioCalloutProps> = ({
  tone = "info",
  title,
  action,
  className = "",
  children,
}) => {
  const assertive = tone === "warning" || tone === "danger";
  const Icon =
    tone === "success"
      ? CheckCircle2
      : tone === "warning"
        ? AlertTriangle
        : tone === "danger"
          ? XCircle
          : Info;

  return (
    <div
      role={assertive ? "alert" : "status"}
      className={`flex items-start gap-2.5 rounded-lg border p-3.5 text-sm leading-5 ${TONE_STYLE[tone]} ${className}`.trim()}
    >
      <Icon className={`mt-0.5 size-4 shrink-0 ${TONE_ICON_COLOR[tone]}`} />
      <div className="min-w-0 flex-1">
        {title && <div className="font-semibold text-base-content">{title}</div>}
        {children && (
          <div className={title ? "mt-1 text-base-content/80" : "text-base-content/90"}>
            {children}
          </div>
        )}
      </div>
      {action && <div className="shrink-0">{action}</div>}
    </div>
  );
};

export interface DetailGridProps {
  columns?: 2 | 3;
  bordered?: boolean;
  className?: string;
  children: React.ReactNode;
}

export const DetailGrid: React.FC<DetailGridProps> = ({
  columns = 2,
  bordered = false,
  className = "",
  children,
}) => {
  const cols =
    columns === 3
      ? "grid-cols-1 sm:grid-cols-2 lg:grid-cols-3"
      : "grid-cols-1 sm:grid-cols-2";
  return (
    <dl
      className={`grid gap-x-6 gap-y-3 ${cols} ${
        bordered ? "rounded-lg border border-base-300 bg-base-100 p-4" : ""
      } ${className}`.trim()}
    >
      {children}
    </dl>
  );
};

export interface DetailItemProps {
  label: React.ReactNode;
  span?: 1 | 2 | 3;
  children?: React.ReactNode;
}

export const DetailItem: React.FC<DetailItemProps> = ({ label, span = 1, children }) => {
  const spanClass =
    span === 3 ? "sm:col-span-2 lg:col-span-3" : span === 2 ? "sm:col-span-2" : "";
  const empty =
    children === null || children === undefined || children === "" || children === false;
  return (
    <div className={`flex min-w-0 flex-col gap-0.5 ${spanClass}`.trim()}>
      <dt className="text-xs font-medium text-base-content/55">{label}</dt>
      <dd className={`text-sm break-words ${empty ? "text-base-content/45" : "text-base-content"}`}>
        {empty ? "—" : children}
      </dd>
    </div>
  );
};
