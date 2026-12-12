//! Agent proxy environment, CLI propagation, redaction, and HTTP client builders.

use std::collections::BTreeSet;

pub(crate) const AGENT_PROXY_ENV: &str = "THOUGHTWORKS_AGENT_PROXY";
pub(crate) const AGENT_NO_PROXY_ENV: &str = "THOUGHTWORKS_AGENT_NO_PROXY";
pub const AGENT_MAX_SESSIONS_ENV: &str = "THOUGHTWORKS_AGENT_MAX_SESSIONS";
pub const AGENT_DISABLED_TOOLS_ENV: &str = "THOUGHTWORKS_AGENT_DISABLED_TOOLS";
pub const AGENT_DISABLED_MCPS_ENV: &str = "THOUGHTWORKS_AGENT_DISABLED_MCPS";
pub const AGENT_DISABLED_SKILLS_ENV: &str = "THOUGHTWORKS_AGENT_DISABLED_SKILLS";
pub const DEFAULT_MAX_SESSIONS_PER_AGENT: usize = 10;
pub const MIN_MAX_SESSIONS_PER_AGENT: usize = 1;
pub const MAX_MAX_SESSIONS_PER_AGENT: usize = 100;

pub fn max_sessions_for_env(env: &[(String, String)]) -> usize {
    env.iter()
        .find(|(k, _)| k == AGENT_MAX_SESSIONS_ENV)
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(MIN_MAX_SESSIONS_PER_AGENT, MAX_MAX_SESSIONS_PER_AGENT))
        .unwrap_or(DEFAULT_MAX_SESSIONS_PER_AGENT)
}

pub fn parse_disabled_list(env: &[(String, String)], key: &str) -> BTreeSet<String> {
    env.iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

const PROXY_KEYS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "GRPC_PROXY",
    "CGI_HTTP_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "grpc_proxy",
    "cgi_http_proxy",
];
const NO_PROXY_KEYS: &[&str] = &["NO_PROXY", "no_proxy", "NO_GRPC_PROXY", "no_grpc_proxy"];

fn set_env_pair(env: &mut Vec<(String, String)>, key: &str, value: String) {
    env.retain(|(k, _)| k != key);
    env.push((key.to_owned(), value));
}

/// Normalizes a user-supplied custom proxy string (adds `http://` if no scheme was specified).
fn normalize_proxy_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Agent proxy URL is empty".to_owned());
    }
    if trimmed.chars().any(char::is_whitespace) || trimmed.chars().any(char::is_control) {
        return Err("Agent proxy URL contains whitespace or control characters".to_owned());
    }
    let normalized =
        if trimmed.contains("://") { trimmed.to_owned() } else { format!("http://{trimmed}") };
    let rest = normalized.split_once("://").map_or("", |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if hostport.is_empty() {
        return Err("Agent proxy URL is missing a host".to_owned());
    }
    Ok(normalized)
}

/// Formats a proxy URL for logs/diagnostics with any embedded `user:pass@` credentials stripped.
pub(crate) fn redact_proxy_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let split_at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(split_at);
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    format!("{scheme}://{hostport}{suffix}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EffectiveAgentProxy {
    /// Explicitly bypass all proxies (`THOUGHTWORKS_AGENT_PROXY=direct` or `ProxyScope::Agent = None`).
    Direct { source: &'static str },
    /// Per-agent custom proxy URL (`THOUGHTWORKS_AGENT_PROXY=http://...` / `socks5h://...`).
    Custom { url: String, no_proxy: String },
    /// IDE Settings › HTTP Proxy › Agent scope (or Global when inheriting) is Manual.
    ScopedManual { settings: ide_core::proxy_settings::ProxySettings, source: &'static str },
    /// IDE Settings › HTTP Proxy › Agent scope explicitly chose Auto while Global proxy is Manual
    /// (clear any Global manual proxy vars injected by `process::prepare`).
    ScopedAutoOverridingGlobal,
    /// Inherit system / shell / explicit env proxy as-is (`Auto`).
    Inherit,
    /// Configured proxy is malformed or incomplete (e.g. Manual mode without host).
    Invalid(String),
}

fn resolve_agent_proxy(
    env: &[(String, String)],
    global_proxy: &ide_core::proxy_settings::ProxySettings,
) -> EffectiveAgentProxy {
    let custom_proxy = env
        .iter()
        .rev()
        .find(|(k, _)| k == AGENT_PROXY_ENV)
        .map(|(_, v)| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    let custom_no_proxy = env
        .iter()
        .rev()
        .find(|(k, _)| k == AGENT_NO_PROXY_ENV)
        .map(|(_, v)| v.trim().to_owned())
        .filter(|v| !v.is_empty());

    if let Some(mode) = custom_proxy {
        if mode.eq_ignore_ascii_case("direct")
            || mode.eq_ignore_ascii_case("none")
            || mode.eq_ignore_ascii_case("off")
        {
            return EffectiveAgentProxy::Direct { source: "agent setting" };
        }
        return match normalize_proxy_url(&mode) {
            Ok(url) => EffectiveAgentProxy::Custom {
                url,
                no_proxy: custom_no_proxy.unwrap_or_else(|| "localhost,127.0.0.1,::1".to_owned()),
            },
            Err(problem) => EffectiveAgentProxy::Invalid(problem),
        };
    }

    let source = if global_proxy.agent.use_global { "global proxy" } else { "agent scope proxy" };
    let scoped = global_proxy.for_scope(ide_core::proxy_settings::ProxyScope::Agent);
    match scoped.mode {
        ide_core::proxy_settings::ProxyMode::None => EffectiveAgentProxy::Direct { source },
        ide_core::proxy_settings::ProxyMode::Manual => {
            if let Some(problem) = scoped.problem() {
                EffectiveAgentProxy::Invalid(format!("ThoughtWorks {source} is invalid: {problem}"))
            } else {
                EffectiveAgentProxy::ScopedManual { settings: scoped, source }
            }
        }
        ide_core::proxy_settings::ProxyMode::Auto if global_proxy.manual() => {
            EffectiveAgentProxy::ScopedAutoOverridingGlobal
        }
        ide_core::proxy_settings::ProxyMode::Auto => EffectiveAgentProxy::Inherit,
    }
}

fn apply_agent_proxy_env_with(
    env: &mut Vec<(String, String)>,
    global_proxy: &ide_core::proxy_settings::ProxySettings,
) {
    match resolve_agent_proxy(env, global_proxy) {
        EffectiveAgentProxy::Direct { .. } | EffectiveAgentProxy::Invalid(_) => {
            for key in PROXY_KEYS {
                set_env_pair(env, key, String::new());
            }
            for key in NO_PROXY_KEYS {
                set_env_pair(env, key, "*".to_owned());
            }
        }
        EffectiveAgentProxy::Custom { url, no_proxy } => {
            for key in PROXY_KEYS {
                set_env_pair(env, key, url.clone());
            }
            for key in NO_PROXY_KEYS {
                set_env_pair(env, key, no_proxy.clone());
            }
        }
        EffectiveAgentProxy::ScopedManual { settings: scoped, .. } => {
            for key in PROXY_KEYS.iter().chain(NO_PROXY_KEYS.iter()) {
                env.retain(|(k, _)| k != key);
            }
            for (k, v) in scoped.child_env() {
                if let (Ok(ks), Some(Ok(vs))) = (k.into_string(), v.map(std::ffi::OsString::into_string)) {
                    set_env_pair(env, &ks, vs);
                }
            }
        }
        EffectiveAgentProxy::ScopedAutoOverridingGlobal => {
            // Only clear vars when the agent didn't explicitly supply its own `HTTP_PROXY` etc.
            for key in PROXY_KEYS.iter().chain(NO_PROXY_KEYS.iter()) {
                if !env.iter().any(|(k, _)| k == key) {
                    set_env_pair(env, key, String::new());
                }
            }
        }
        EffectiveAgentProxy::Inherit => {}
    }
}

/// Applies per-agent proxy overrides (`THOUGHTWORKS_AGENT_PROXY` / `THOUGHTWORKS_AGENT_NO_PROXY`)
/// to `env`, or falls back to the global IDE `ProxyScope::Agent` settings when unset.
pub(crate) fn apply_agent_proxy_env(env: &mut Vec<(String, String)>) {
    let global_proxy = ide_core::proxy_settings::proxy();
    apply_agent_proxy_env_with(env, &global_proxy);
}

const ENV_PROXY_LOOKUP_KEYS: &[&str] = &[
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "GRPC_PROXY",
    "grpc_proxy",
];

fn extract_env_proxy_url(env: &[(String, String)]) -> Option<String> {
    ENV_PROXY_LOOKUP_KEYS.iter().find_map(|&key| {
        env.iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
            .and_then(|v| normalize_proxy_url(v).ok())
    })
}

fn extract_os_env_proxy_url(env: &[(std::ffi::OsString, std::ffi::OsString)]) -> Option<String> {
    ENV_PROXY_LOOKUP_KEYS.iter().find_map(|&key| {
        env.iter()
            .rev()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| v.to_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .and_then(|v| normalize_proxy_url(v).ok())
    })
}

fn extract_process_proxy_url() -> Option<String> {
    ENV_PROXY_LOOKUP_KEYS.iter().find_map(|&key| {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .and_then(|v| normalize_proxy_url(&v).ok())
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StrictAgentProxy {
    /// Redacted summary safe for logs and user-facing error messages.
    pub summary: String,
    /// Configured proxy URL (when a proxy is active), used for explicit inline env injection.
    pub proxy_url: Option<String>,
}

pub(crate) fn resolve_strict_agent_proxy_with(
    env: &[(String, String)],
    shell_env: &[(std::ffi::OsString, std::ffi::OsString)],
    include_process_env: bool,
    global_proxy: &ide_core::proxy_settings::ProxySettings,
) -> Result<StrictAgentProxy, String> {
    match resolve_agent_proxy(env, global_proxy) {
        EffectiveAgentProxy::Direct { source } => {
            Ok(StrictAgentProxy { summary: format!("direct ({source})"), proxy_url: None })
        }
        EffectiveAgentProxy::Custom { url, .. } => Ok(StrictAgentProxy {
            summary: format!("agent proxy {}", redact_proxy_url(&url)),
            proxy_url: Some(url),
        }),
        EffectiveAgentProxy::ScopedManual { settings: scoped, source } => {
            let proxy_url = scoped.proxy_url();
            let summary = proxy_url.as_deref().map(redact_proxy_url).unwrap_or_else(|| "direct".to_owned());
            Ok(StrictAgentProxy { summary: format!("{source} {summary}"), proxy_url })
        }
        EffectiveAgentProxy::ScopedAutoOverridingGlobal => {
            if let Some(url) = extract_env_proxy_url(env) {
                Ok(StrictAgentProxy {
                    summary: format!("agent env {}", redact_proxy_url(&url)),
                    proxy_url: Some(url),
                })
            } else {
                Ok(StrictAgentProxy { summary: "auto (agent scope)".to_owned(), proxy_url: None })
            }
        }
        EffectiveAgentProxy::Inherit => {
            let url = extract_env_proxy_url(env)
                .or_else(|| extract_os_env_proxy_url(shell_env))
                .or_else(|| include_process_env.then(extract_process_proxy_url).flatten());
            if let Some(url) = url {
                Ok(StrictAgentProxy {
                    summary: format!("env proxy {}", redact_proxy_url(&url)),
                    proxy_url: Some(url),
                })
            } else {
                Ok(StrictAgentProxy { summary: "auto (system env)".to_owned(), proxy_url: None })
            }
        }
        EffectiveAgentProxy::Invalid(problem) => Err(problem),
    }
}

fn apply_agent_proxy_command_with(
    cmd: &mut std::process::Command,
    env: &[(String, String)],
    global_proxy: &ide_core::proxy_settings::ProxySettings,
) {
    let _ = apply_strict_agent_proxy_command_with(cmd, env, global_proxy, false);
}

pub(crate) fn apply_strict_agent_proxy_command_with(
    cmd: &mut std::process::Command,
    env: &[(String, String)],
    global_proxy: &ide_core::proxy_settings::ProxySettings,
    fail_on_invalid: bool,
) -> Result<String, String> {
    match resolve_agent_proxy(env, global_proxy) {
        EffectiveAgentProxy::Direct { source } => {
            for key in PROXY_KEYS {
                cmd.env_remove(key);
            }
            for key in NO_PROXY_KEYS {
                cmd.env(key, "*");
            }
            Ok(format!("direct ({source})"))
        }
        EffectiveAgentProxy::Custom { url, no_proxy } => {
            for key in PROXY_KEYS.iter().chain(NO_PROXY_KEYS.iter()) {
                cmd.env_remove(key);
            }
            for key in PROXY_KEYS {
                cmd.env(key, &url);
            }
            for key in NO_PROXY_KEYS {
                cmd.env(key, &no_proxy);
            }
            Ok(format!("agent proxy {}", redact_proxy_url(&url)))
        }
        EffectiveAgentProxy::ScopedManual { settings: scoped, source } => {
            for key in PROXY_KEYS.iter().chain(NO_PROXY_KEYS.iter()) {
                cmd.env_remove(key);
            }
            for (k, v) in scoped.child_env() {
                match v {
                    Some(val) => {
                        cmd.env(k, val);
                    }
                    None => {
                        cmd.env_remove(k);
                    }
                }
            }
            let summary = scoped.proxy_url().map(|u| redact_proxy_url(&u)).unwrap_or_else(|| "direct".to_owned());
            Ok(format!("{source} {summary}"))
        }
        EffectiveAgentProxy::ScopedAutoOverridingGlobal => {
            for key in PROXY_KEYS.iter().chain(NO_PROXY_KEYS.iter()) {
                if !env.iter().any(|(k, _)| k == key) {
                    cmd.env_remove(key);
                }
            }
            Ok("auto (agent scope)".to_owned())
        }
        EffectiveAgentProxy::Inherit => Ok("auto (system env)".to_owned()),
        EffectiveAgentProxy::Invalid(problem) => {
            for key in PROXY_KEYS {
                cmd.env_remove(key);
            }
            for key in NO_PROXY_KEYS {
                cmd.env(key, "*");
            }
            if fail_on_invalid {
                Err(problem)
            } else {
                tracing::warn!("{problem}; falling back to direct for agent child process");
                Ok("direct (invalid proxy config)".to_owned())
            }
        }
    }
}

/// Applies per-agent proxy settings (or `ProxyScope::Agent` fallback) directly onto a `std::process::Command`.
/// Call after `prepare`, `shell_env`, and explicit `env` so Agent proxy precedence is always authoritative.
pub(crate) fn apply_agent_proxy_command(cmd: &mut std::process::Command, env: &[(String, String)]) {
    let global_proxy = ide_core::proxy_settings::proxy();
    apply_agent_proxy_command_with(cmd, env, &global_proxy);
}

/// Returns an internal cache key capturing the active proxy route for an agent's `env`.
/// Not meant for logging (may include proxy credentials); used solely to invalidate cached
/// quota/backoff state whenever the user changes proxy settings.
pub(crate) fn agent_proxy_fingerprint(env: &[(String, String)]) -> String {
    let global_proxy = ide_core::proxy_settings::proxy();
    match resolve_agent_proxy(env, &global_proxy) {
        EffectiveAgentProxy::Direct { .. } => "direct".to_owned(),
        EffectiveAgentProxy::Custom { url, no_proxy } => format!("custom:{url}|{no_proxy}"),
        EffectiveAgentProxy::ScopedManual { settings, .. } => {
            format!("manual:{}|{}", settings.proxy_url().unwrap_or_default(), settings.no_proxy)
        }
        EffectiveAgentProxy::ScopedAutoOverridingGlobal => match extract_env_proxy_url(env) {
            Some(url) => format!("scoped-auto:{url}"),
            None => "scoped-auto".to_owned(),
        },
        EffectiveAgentProxy::Inherit => match extract_env_proxy_url(env) {
            Some(url) => format!("inherit:{url}"),
            None => "inherit".to_owned(),
        },
        EffectiveAgentProxy::Invalid(problem) => format!("invalid:{problem}"),
    }
}

/// Installs `rustls`'s `ring` crypto provider once so `reqwest` (built with `rustls-no-provider`)
/// never panics when constructing an HTTP client in desktop, server, or unit tests.
pub(crate) fn ensure_rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Builds a loopback `reqwest::Client` bypassing system proxies.
pub(crate) fn build_loopback_http_client() -> Result<reqwest::Client, reqwest::Error> {
    ensure_rustls_provider();
    reqwest::Client::builder().no_proxy().build()
}

/// Builds a `reqwest::Client` honoring per-agent `THOUGHTWORKS_AGENT_PROXY` (`direct` or custom URL),
/// falling back to IDE Settings › HTTP Proxy › Agent scope (`ProxyScope::Agent`).
pub(crate) fn build_agent_http_client(env: &[(String, String)]) -> Result<reqwest::Client, reqwest::Error> {
    let global_proxy = ide_core::proxy_settings::proxy();
    build_agent_http_client_with(env, &global_proxy)
}

fn build_agent_http_client_with(
    env: &[(String, String)],
    global_proxy: &ide_core::proxy_settings::ProxySettings,
) -> Result<reqwest::Client, reqwest::Error> {
    ensure_rustls_provider();
    let mut builder = reqwest::Client::builder();
    match resolve_agent_proxy(env, global_proxy) {
        EffectiveAgentProxy::Direct { .. } | EffectiveAgentProxy::Invalid(_) => {
            builder = builder.no_proxy();
        }
        EffectiveAgentProxy::Custom { url, no_proxy } => {
            if let Ok(proxy) = reqwest::Proxy::all(&url) {
                let proxy = proxy.no_proxy(reqwest::NoProxy::from_string(&no_proxy));
                builder = builder.proxy(proxy);
            }
        }
        EffectiveAgentProxy::ScopedManual { settings: scoped, .. } => {
            builder = builder.proxy(reqwest::Proxy::custom(move |url| match scoped.route(url.host_str()) {
                ide_core::proxy_settings::ProxyRoute::Via(via) => Some(via),
                ide_core::proxy_settings::ProxyRoute::Direct | ide_core::proxy_settings::ProxyRoute::System => None,
            }));
        }
        EffectiveAgentProxy::ScopedAutoOverridingGlobal | EffectiveAgentProxy::Inherit => {}
    }
    builder.build()
}

#[cfg(test)]
mod agent_proxy_tests {
    use super::*;
    use ide_core::proxy_settings::{ProxyKind, ProxyMode, ProxySettings, ScopedProxySettings};
    use std::ffi::OsStr;

    fn manual_global(host: &str, port: u16) -> ProxySettings {
        ProxySettings { mode: ProxyMode::Manual, kind: ProxyKind::Http, host: host.into(), port, ..Default::default() }
    }

    fn cmd_env_map(cmd: &std::process::Command) -> std::collections::HashMap<String, Option<String>> {
        cmd.get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v.and_then(OsStr::to_str).map(str::to_owned))))
            .collect()
    }

    #[test]
    fn per_agent_custom_proxy_overrides_global_and_stale_env() {
        let global = manual_global("global.proxy", 8080);
        let raw_env = vec![
            ("HTTP_PROXY".into(), "http://stale:1111".into()),
            (AGENT_PROXY_ENV.into(), "socks5h://127.0.0.1:19543".into()),
            (AGENT_NO_PROXY_ENV.into(), "localhost,.internal".into()),
        ];

        let mut env = raw_env.clone();
        apply_agent_proxy_env_with(&mut env, &global);
        let map: std::collections::HashMap<_, _> = env.into_iter().collect();
        assert_eq!(map.get("HTTPS_PROXY").map(String::as_str), Some("socks5h://127.0.0.1:19543"));
        assert_eq!(map.get("ALL_PROXY").map(String::as_str), Some("socks5h://127.0.0.1:19543"));
        assert_eq!(map.get("GRPC_PROXY").map(String::as_str), Some("socks5h://127.0.0.1:19543"));
        assert_eq!(map.get("grpc_proxy").map(String::as_str), Some("socks5h://127.0.0.1:19543"));
        assert_eq!(map.get("NO_PROXY").map(String::as_str), Some("localhost,.internal"));
        assert_eq!(map.get("no_grpc_proxy").map(String::as_str), Some("localhost,.internal"));

        let mut cmd = std::process::Command::new("agy");
        cmd.env("HTTPS_PROXY", "http://global.proxy:8080");
        apply_agent_proxy_command_with(&mut cmd, &raw_env, &global);
        let cmap = cmd_env_map(&cmd);
        assert_eq!(cmap.get("HTTPS_PROXY"), Some(&Some("socks5h://127.0.0.1:19543".into())));
        assert_eq!(cmap.get("GRPC_PROXY"), Some(&Some("socks5h://127.0.0.1:19543".into())));
        assert_eq!(cmap.get("NO_PROXY"), Some(&Some("localhost,.internal".into())));
        assert_eq!(cmap.get("no_grpc_proxy"), Some(&Some("localhost,.internal".into())));
    }

    #[test]
    fn scoped_agent_direct_clears_global_manual_proxy() {
        let mut global = manual_global("global.proxy", 8080);
        global.agent = ScopedProxySettings { use_global: false, mode: ProxyMode::None, ..Default::default() };

        let mut env = vec![
            ("HTTPS_PROXY".into(), "http://global.proxy:8080".into()),
            ("grpc_proxy".into(), "http://global.proxy:8080".into()),
        ];
        apply_agent_proxy_env_with(&mut env, &global);
        let map: std::collections::HashMap<_, _> = env.into_iter().collect();
        assert_eq!(map.get("HTTPS_PROXY").map(String::as_str), Some(""));
        assert_eq!(map.get("grpc_proxy").map(String::as_str), Some(""));
        assert_eq!(map.get("NO_PROXY").map(String::as_str), Some("*"));
        assert_eq!(map.get("no_grpc_proxy").map(String::as_str), Some("*"));

        let mut cmd = std::process::Command::new("agy");
        cmd.env("HTTPS_PROXY", "http://global.proxy:8080");
        cmd.env("GRPC_PROXY", "http://global.proxy:8080");
        apply_agent_proxy_command_with(&mut cmd, &[], &global);
        let cmap = cmd_env_map(&cmd);
        assert_eq!(cmap.get("HTTPS_PROXY"), Some(&None));
        assert_eq!(cmap.get("GRPC_PROXY"), Some(&None));
        assert_eq!(cmap.get("NO_PROXY"), Some(&Some("*".into())));
        assert_eq!(cmap.get("no_grpc_proxy"), Some(&Some("*".into())));
    }

    #[test]
    fn scoped_agent_manual_overwrites_stale_proxy_in_env_and_command() {
        let mut global = manual_global("global.proxy", 8080);
        global.agent = ScopedProxySettings {
            use_global: false,
            mode: ProxyMode::Manual,
            kind: ProxyKind::Socks,
            host: "127.0.0.1".into(),
            port: 10808,
            ..Default::default()
        };

        let mut env = vec![("HTTPS_PROXY".into(), "http://stale:9999".into())];
        apply_agent_proxy_env_with(&mut env, &global);
        let map: std::collections::HashMap<_, _> = env.into_iter().collect();
        assert_eq!(map.get("HTTPS_PROXY").map(String::as_str), Some("socks5h://127.0.0.1:10808"));
        assert_eq!(map.get("ALL_PROXY").map(String::as_str), Some("socks5h://127.0.0.1:10808"));
        assert_eq!(map.get("GRPC_PROXY").map(String::as_str), Some("socks5h://127.0.0.1:10808"));

        let mut cmd = std::process::Command::new("agy");
        cmd.env("HTTPS_PROXY", "http://stale:9999");
        apply_agent_proxy_command_with(&mut cmd, &[], &global);
        let cmap = cmd_env_map(&cmd);
        assert_eq!(cmap.get("HTTPS_PROXY"), Some(&Some("socks5h://127.0.0.1:10808".into())));
        assert_eq!(cmap.get("GRPC_PROXY"), Some(&Some("socks5h://127.0.0.1:10808".into())));
    }

    #[test]
    fn scoped_agent_auto_clears_global_manual_proxy() {
        let mut global = manual_global("global.proxy", 8080);
        global.agent = ScopedProxySettings { use_global: false, mode: ProxyMode::Auto, ..Default::default() };

        let mut cmd = std::process::Command::new("agy");
        cmd.env("HTTPS_PROXY", "http://global.proxy:8080");
        apply_agent_proxy_command_with(&mut cmd, &[], &global);
        let cmap = cmd_env_map(&cmd);
        assert_eq!(cmap.get("HTTPS_PROXY"), Some(&None));
    }

    #[test]
    fn resolves_effective_agent_proxy_precedence() {
        let mut global = manual_global("global.proxy", 8080);
        global.agent = ScopedProxySettings {
            use_global: false,
            mode: ProxyMode::Manual,
            kind: ProxyKind::Http,
            host: "127.0.0.1".into(),
            port: 7890,
            ..Default::default()
        };
        assert!(matches!(
            resolve_agent_proxy(&[], &global),
            EffectiveAgentProxy::ScopedManual { ref settings, source: "agent scope proxy" } if settings.port == 7890
        ));
        assert_eq!(
            resolve_agent_proxy(&[(AGENT_PROXY_ENV.into(), "direct".into())], &global),
            EffectiveAgentProxy::Direct { source: "agent setting" }
        );
        assert_eq!(
            resolve_agent_proxy(
                &[
                    (AGENT_PROXY_ENV.into(), "http://127.0.0.1:7897".into()),
                    (AGENT_NO_PROXY_ENV.into(), "localhost,127.0.0.1".into()),
                ],
                &global
            ),
            EffectiveAgentProxy::Custom {
                url: "http://127.0.0.1:7897".into(),
                no_proxy: "localhost,127.0.0.1".into(),
            }
        );
        assert_eq!(
            resolve_agent_proxy(&[(AGENT_PROXY_ENV.into(), "127.0.0.1:23897".into())], &global),
            EffectiveAgentProxy::Custom {
                url: "http://127.0.0.1:23897".into(),
                no_proxy: "localhost,127.0.0.1,::1".into(),
            }
        );
        assert_eq!(resolve_agent_proxy(&[], &ProxySettings::default()), EffectiveAgentProxy::Inherit);
    }

    #[test]
    fn strict_agent_proxy_fails_closed_on_invalid_manual_and_redacts_credentials() {
        let invalid_global = manual_global("   ", 8080);
        let mut cmd = std::process::Command::new("agy");
        cmd.env("HTTPS_PROXY", "http://leaked:9999");
        cmd.env("CGI_HTTP_PROXY", "http://leaked:9999");
        let err = apply_strict_agent_proxy_command_with(&mut cmd, &[], &invalid_global, true).unwrap_err();
        assert!(err.contains("global proxy"), "unexpected error: {err}");
        let cmap = cmd_env_map(&cmd);
        assert_eq!(cmap.get("HTTPS_PROXY"), Some(&None));
        assert_eq!(cmap.get("CGI_HTTP_PROXY"), Some(&None));
        assert_eq!(cmap.get("NO_PROXY"), Some(&Some("*".into())));

        let mut cmd2 = std::process::Command::new("agy");
        cmd2.env("HTTPS_PROXY", "http://leaked:9999");
        let summary = apply_strict_agent_proxy_command_with(
            &mut cmd2,
            &[(AGENT_PROXY_ENV.into(), "http://user:secret@127.0.0.1:23897".into())],
            &ProxySettings::default(),
            true,
        )
        .unwrap();
        assert_eq!(summary, "agent proxy http://127.0.0.1:23897");
        assert!(!summary.contains("secret"));
        let cmap2 = cmd_env_map(&cmd2);
        assert_eq!(cmap2.get("HTTPS_PROXY"), Some(&Some("http://user:secret@127.0.0.1:23897".into())));
        assert_eq!(cmap2.get("CGI_HTTP_PROXY"), Some(&Some("http://user:secret@127.0.0.1:23897".into())));
    }
}
