export interface ArtifactInfo {
  name: string;
  path: string;
  kind: "thoughtplugin" | "dist-zip" | "oiplugin" | "index" | "other" | string;
  sizeBytes: number;
  modifiedAt: string;
}

export type PluginTier = "pro" | "official" | "partner";

export interface ProPluginInfo {
  slug: string;
  relPath: string;
  tier: PluginTier | string;
  id: string;
  name: string;
  version: string;
  description: string;
  engine: string;
  ecosystem: "thoughtworks" | "openidea" | string;
  publisherNamespace: string;
  dir: string;
  requiresLicense: boolean;
  hasWasm: boolean;
  hasWeb: boolean;
  hasSidecar: boolean;
  licensePubPath: string;
  licensePub: string | null;
  targets: string[];
  artifacts: ArtifactInfo[];
  latestArtifactVersion: string | null;
  artifactVersionAhead: boolean;
}

export interface AppArtifactInfo {
  name: string;
  path: string;
  arch: "host" | "arm64" | "x64" | "universal" | string;
  kind: "dmg" | "app" | "updater" | "sig" | "sha256" | "installer" | string;
  sizeBytes: number;
  modifiedAt: string;
  isDir: boolean;
}

export interface AppleSigningIdentityInfo {
  sha1: string;
  name: string;
  kind: "developer-id" | "apple-development" | "self-signed" | string;
  teamId: string | null;
  notarizable: boolean;
}

export interface AppReleaseInfo {
  productName: string;
  version: string;
  identifier: string;
  platform: "macos" | "windows" | "linux" | string;
  gitBranch: string | null;
  gitCommit: string | null;
  gitDirty: boolean;
  targetDir: string;
  hasReleaseScript: boolean;
  appleSigningIdentityEnv: string | null;
  appleNotaryProfileEnv: string | null;
  appleIdEnv: string | null;
  appleTeamIdEnv: string | null;
  applePasswordEnv: boolean;
  tauriUpdaterKeyEnv: boolean;
  appleSigningIdentities: AppleSigningIdentityInfo[];
  savedAppleSigningIdentity: string | null;
  savedAppleNotaryProfile: string | null;
  savedAppleId: string | null;
  savedAppleTeamId: string | null;
  savedTauriSigningKeyPath: string | null;
  artifacts: AppArtifactInfo[];
}

export interface ToolCheck {
  name: string;
  available: boolean;
  version: string | null;
  detail: string | null;
}

export interface ToolchainStatus {
  hostTarget: string | null;
  wasmTargetInstalled: boolean;
  pluginCliPath: string | null;
  checks: ToolCheck[];
}

export interface ProxyConfig {
  enabled: boolean;
  url: string | null;
  noProxy: string | null;
}

export interface WorkspaceOverview {
  workspaceRoot: string | null;
  workspaceValid: boolean;
  appRelease: AppReleaseInfo | null;
  plugins: ProPluginInfo[];
  toolchain: ToolchainStatus;
  proxy: ProxyConfig;
  envProxyDetected: string | null;
}

export interface KeyStatusInfo {
  path: string;
  exists: boolean;
  valid: boolean;
  publicKey: string | null;
  keyFormat: string;
  permissionsOk: boolean;
  permissionsNote: string | null;
  error: string | null;
}

export interface PluginKeySyncInfo {
  slug: string;
  id: string;
  name: string;
  licensePubPath: string;
  pluginPublicKey: string | null;
  status: "matched" | "mismatched" | "missing_plugin_pub" | "missing_signing_key" | string;
}

export interface VaultStatus {
  licenseKey: KeyStatusInfo;
  publisherKey: KeyStatusInfo;
  pluginSync: PluginKeySyncInfo[];
}

export interface LicensePayload {
  v: number;
  product: string;
  licensee: string;
  issuedAt: string;
  expiresAt: string;
  device?: string | null;
}

export interface IssueLicenseRequest {
  product: string;
  licensee: string;
  days: number | null;
  until: string | null;
  device: string | null;
  note: string | null;
  outPath: string | null;
  pluginSlug: string | null;
  keyPath: string | null;
}

export interface IssuedLicenseRecord {
  id: string;
  product: string;
  licensee: string;
  issuedAt: string;
  expiresAt: string;
  device: string | null;
  token: string;
  filePath: string | null;
  note: string | null;
  createdAt: string;
}

export interface VerifyLicenseResult {
  valid: boolean;
  status: string;
  message: string;
  payload: LicensePayload | null;
  remainingDays: number | null;
  isExpired: boolean;
}

export interface BuildRequest {
  pluginSlug: string;
  pluginPath?: string | null;
  mode: "dist" | "package" | "dev" | "prebuild-cli";
  target: string | null;
  allTargets: boolean;
  includeIndex: boolean;
  unsigned?: boolean;
  publisher?: string | null;
  licensePath: string | null;
  outPath: string | null;
  publisherKeyPath: string | null;
  version: string | null;
}

export interface AppReleaseRequest {
  profile: "quick" | "full" | "dry-run";
  arch: "host" | "arm64" | "x64" | "universal";
  bundles: "dmg" | "app" | "all";
  versionBump: string | null;
  updater: boolean;
  notarize: boolean;
  verify: boolean;
  tag: boolean;
  push: boolean;
  appleSigningIdentity: string | null;
  appleNotaryProfile: string | null;
  appleId?: string | null;
  applePassword?: string | null;
  appleTeamId?: string | null;
  tauriSigningKeyPath: string | null;
  tauriSigningKeyPassword: string | null;
}

export interface BuildLogEvent {
  kind: "plugin" | "app" | string;
  stream: "stdout" | "stderr" | "system" | string;
  line: string;
  timestamp: string;
}

export interface BuildStateEvent {
  kind: "plugin" | "app" | string;
  running: boolean;
  status: "running" | "succeeded" | "failed" | "cancelled" | string;
  targetLabel: string;
  mode: string;
  commandPreview: string;
  exitCode: number | null;
  message: string | null;
}

export type NavSection = "overview" | "app-release" | "builder" | "licenses" | "verify" | "keys";
