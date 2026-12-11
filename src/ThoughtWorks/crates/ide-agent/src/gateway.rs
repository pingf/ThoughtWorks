//! Process-local gateway bindings. Nothing here reads or writes an agent's configuration.

use crate::provider::{Driver, ProviderSpec};
use crate::{AgentEvent, Shared};
use ide_core::{IdeError, IdeResult};
use ide_jsonrpc::Peer;
use parking_lot::{Mutex, MutexGuard, RwLockReadGuard};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Weak};

/// A host-owned gateway route for the native `claude` or `codex` provider.
///
/// Pass the gateway origin (for example `http://127.0.0.1:47821`) as `base_url`.
/// The token is passed only in the child environment; bindings are never persisted.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentGatewayBinding {
    pub base_url: String,
    pub token: String,
    pub route_id: String,
}

impl fmt::Debug for AgentGatewayBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentGatewayBinding")
            .field("base_url", &self.base_url)
            .field("token", &"[REDACTED]")
            .field("route_id", &self.route_id)
            .finish()
    }
}

/// A validated replacement of one manager's gateway bindings.
///
/// Until committed or dropped, this guard blocks new connection reservations,
/// binding changes and provider reloads. Dropping it leaves bindings, probe caches
/// and events unchanged. Keep it in a synchronous scope: never hold it across an
/// `.await` or call back into this manager while it is held.
///
/// The host can prepare each project once under its global gateway-control mutex,
/// save its configuration, then commit every guard with [`Self::commit_deferred`].
/// Invoke the returned notifications after releasing the host mutex. A failed
/// prepare or save can drop all guards without partially updating the managers.
/// Project creation must use the same host mutex so it cannot miss the update.
#[must_use = "commit the prepared bindings, or drop the guard to leave the manager unchanged"]
pub struct PreparedGatewayBindings<'a> {
    shared: &'a Shared,
    // Keep the validated driver stable until commit; lock order is providers -> gateway -> probes.
    providers: RwLockReadGuard<'a, Vec<ProviderSpec>>,
    gateway: MutexGuard<'a, State>,
    bindings: HashMap<String, AgentGatewayBinding>,
    changed: Vec<String>,
}

impl<'a> PreparedGatewayBindings<'a> {
    pub(crate) fn new(shared: &'a Shared, bindings: HashMap<String, AgentGatewayBinding>) -> IdeResult<Self> {
        let providers = shared.providers.read();
        for (id, binding) in &bindings {
            if !matches!(id.as_str(), "claude" | "codex" | "thought-agent") {
                return Err(IdeError::invalid("gateway bindings support only claude, codex, and thought-agent"));
            }
            binding.validate()?;
            if !providers.iter().any(|spec| spec.id == *id && AgentGatewayBinding::supports(spec)) {
                return Err(IdeError::invalid(
                    "gateway binding requires the matching supported driver (claude, codex app-server, or thought-agent)",
                ));
            }
        }
        let gateway = shared.gateway.lock();
        let changed = gateway.check_replace(&bindings)?;
        Ok(Self { shared, providers, gateway, bindings, changed })
    }

    /// Commits and immediately invokes the notification returned by
    /// [`Self::commit_deferred`]. Subscribers run synchronously, so use the deferred
    /// variant when holding a host lock or other managers' prepare guards.
    pub fn commit(self) {
        self.commit_deferred()();
    }

    /// Commits the already validated replacement and returns its notification.
    /// No fallible work or I/O remains. Invalidates affected probes and releases
    /// all manager locks before returning; no subscriber runs during this call.
    ///
    /// After committing all managers and releasing the host locks, invoke each
    /// returned closure to emit `Providers` if its binding changed. The closure
    /// holds no locks. Dropping it skips the notification without undoing the commit.
    #[must_use = "invoke the notification after releasing host locks"]
    pub fn commit_deferred(self) -> impl FnOnce() + 'a {
        let Self { shared, providers, mut gateway, bindings, changed } = self;
        gateway.bindings = bindings;
        {
            let mut probes = shared.probes.lock();
            for id in &changed {
                probes.remove(id);
            }
        }
        drop(gateway);
        drop(providers);
        for id in &changed {
            shared.paths.catalogs.evict_if_idle(shared, id);
        }
        let notify = !changed.is_empty();
        move || {
            if notify {
                shared.emit(AgentEvent::Providers);
            }
        }
    }
}

pub(crate) const CODEX_PROVIDER: &str = "thoughtworks_gateway";
pub(crate) const TOKEN_ENV: &str = "THOUGHTWORKS_GATEWAY_TOKEN";

// These can select another backend or override Authorization despite the local API key.
pub(crate) const CLAUDE_REMOVE_ENV: &[&str] = &[
    "ANTHROPIC_BEARER_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "ANTHROPIC_CUSTOM_HEADERS",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

impl AgentGatewayBinding {
    pub(crate) fn validate(&self) -> IdeResult<()> {
        let base = self.base_url.trim_end_matches('/');
        let authority = base.strip_prefix("http://").or_else(|| base.strip_prefix("https://"));
        if authority.is_none_or(|s| s.is_empty() || s.starts_with('/'))
            || base.chars().any(|c| c.is_whitespace() || c.is_control())
            || base.contains(['?', '#', '@'])
        {
            return Err(IdeError::invalid(
                "gateway base_url must be an HTTP(S) URL without credentials, query or fragment",
            ));
        }
        if self.token.is_empty() || self.token.contains(['\0', '\r', '\n']) {
            return Err(IdeError::invalid("gateway token must be nonempty and contain no NUL or line breaks"));
        }
        if self.route_id.trim().is_empty() || self.route_id.contains('\0') {
            return Err(IdeError::invalid("gateway route_id must be nonempty and contain no NUL"));
        }
        Ok(())
    }

    pub(crate) fn supports(spec: &ProviderSpec) -> bool {
        matches!((spec.id.as_str(), spec.driver), ("claude", Driver::Claude))
            || (spec.id == "codex" && spec.driver == Driver::Codex && spec.args.iter().any(|a| a == "app-server"))
            || (spec.id == "thought-agent" && spec.driver == Driver::ThoughtAgent)
    }

    /// Applies only to a private launch-spec clone, never to the provider catalog.
    pub(crate) fn apply(&self, spec: &mut ProviderSpec) {
        let base = self.base_url.trim_end_matches('/');
        match spec.driver {
            Driver::Claude => {
                spec.env.retain(|(key, _)| !CLAUDE_REMOVE_ENV.iter().any(|k| key.eq_ignore_ascii_case(k)));
                set_env(spec, "ANTHROPIC_BASE_URL", &format!("{base}/agent/claude"));
                set_env(spec, "ANTHROPIC_AUTH_TOKEN", &self.token);
                set_env(spec, "ANTHROPIC_API_KEY", &self.token);
                for key in [
                    "ANTHROPIC_MODEL",
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                    "ANTHROPIC_DEFAULT_SONNET_MODEL",
                    "ANTHROPIC_DEFAULT_OPUS_MODEL",
                    "ANTHROPIC_SMALL_FAST_MODEL",
                ] {
                    set_env(spec, key, &self.route_id);
                }
            }
            Driver::Codex => {
                // TOML's value serializer quotes strings and inline tables, including newlines,
                // quotes and backslashes. Each assignment is one argv entry, never shell text.
                let provider = toml::Value::try_from(CodexProvider {
                    name: "ThoughtWorks Gateway",
                    base_url: format!("{base}/agent/codex/v1"),
                    env_key: TOKEN_ENV,
                    wire_api: "responses",
                    requires_openai_auth: false,
                })
                .expect("gateway provider contains only TOML primitives");
                let overrides = [
                    format!("model_provider={}", toml::Value::String(CODEX_PROVIDER.into())),
                    format!("model_providers.{CODEX_PROVIDER}={provider}"),
                    format!("model={}", toml::Value::String(self.route_id.clone())),
                ];
                let at = spec.args.iter().position(|a| a == "app-server").expect("validated app-server arguments");
                spec.args.splice(at..at, overrides.into_iter().flat_map(|v| ["-c".to_owned(), v]));
                set_env(spec, TOKEN_ENV, &self.token);
            }
            Driver::ThoughtAgent => {
                set_env(spec, "THOUGHT_AGENT_GATEWAY_URL", &format!("{base}/agent/thought-agent/v1"));
                set_env(spec, "THOUGHT_AGENT_GATEWAY_TOKEN", &self.token);
                set_env(spec, "THOUGHT_AGENT_GATEWAY_MODEL", &self.route_id);
                set_env(spec, TOKEN_ENV, &self.token);
            }
            Driver::Acp | Driver::Copilot | Driver::Cursor | Driver::Antigravity | Driver::Nova => {
                unreachable!("validated gateway provider")
            }
        }
        spec.gateway = Some(self.clone());
        spec.login_hint = "Check the ThoughtWorks gateway binding and service.".into();
    }
}

#[derive(serde::Serialize)]
struct CodexProvider {
    name: &'static str,
    base_url: String,
    env_key: &'static str,
    wire_api: &'static str,
    requires_openai_auth: bool,
}

fn set_env(spec: &mut ProviderSpec, key: &str, value: &str) {
    spec.env.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
    spec.env.push((key.to_owned(), value.to_owned()));
}

#[derive(Default)]
pub(crate) struct State {
    pub bindings: HashMap<String, AgentGatewayBinding>,
    uses: Vec<Weak<Connection>>,
}

/// A reservation starts before reading the launch spec and lasts as long as the live
/// session (or probe). Weak entries do not keep a process alive. Failed/cancelled
/// connection attempts release their reservation by dropping it.
pub(crate) struct Connection {
    provider: String,
    peer: Mutex<Option<Peer>>,
}

impl Connection {
    pub fn connected(&self, peer: &Peer) {
        *self.peer.lock() = Some(peer.clone());
    }
}

impl State {
    pub fn reserve(&mut self, provider: &str) -> Arc<Connection> {
        self.uses.retain(|c| c.strong_count() > 0);
        let connection = Arc::new(Connection { provider: provider.to_owned(), peer: Mutex::new(None) });
        self.uses.push(Arc::downgrade(&connection));
        connection
    }

    fn check_replace(&self, bindings: &HashMap<String, AgentGatewayBinding>) -> IdeResult<Vec<String>> {
        let changed: Vec<String> = ["claude", "codex"]
            .into_iter()
            .filter(|id| self.bindings.get(*id) != bindings.get(*id))
            .map(str::to_owned)
            .collect();
        for connection in self.uses.iter().filter_map(Weak::upgrade) {
            if changed.contains(&connection.provider) && connection.peer.lock().as_ref().is_none_or(|p| !p.is_closed())
            {
                return Err(IdeError::unavailable(format!(
                    "cannot change {} gateway binding while a session or probe is connected or starting; close the session and retry",
                    connection.provider
                )));
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
mod tests;
