//! Shared management contract for model providers, routing and the local gateway.
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ModelProtocol {
    OpenAi,
    Anthropic,
    Gemini,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayModel {
    pub id: String,
    pub name: String,
    pub input_price: Option<f64>,
    pub output_price: Option<f64>,
    pub cache_read_price: Option<f64>,
    pub cache_write_price: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ModelProvider {
    pub id: String,
    pub name: String,
    pub protocol: ModelProtocol,
    pub base_url: String,
    pub enabled: bool,
    pub models: Vec<GatewayModel>,
    pub has_api_key: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct RouteTarget {
    pub provider_id: String,
    pub model: String,
    pub weight: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum RouteStrategy {
    Priority,
    RoundRobin,
    Weighted,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ModelRoute {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub strategy: RouteStrategy,
    pub targets: Vec<RouteTarget>,
}

/// Sentinel `route_id` meaning the agent binds to the Gateway dynamically without locking to a
/// single route: it can switch freely among all enabled compatible provider models and routes.
pub const DYNAMIC_GATEWAY_BINDING: &str = "*";

/// Applies only to processes started by ThoughtWorks; never edits external agent configuration.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentRouteBinding {
    pub agent_id: String,
    pub route_id: String,
}

/// Proxy mode for an independent service (Model Gateway or ThoughtReverie).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum GatewayProxyMode {
    /// Inherit the IDE's Agent / Global HTTP Proxy setting.
    #[default]
    Inherit,
    /// Connect directly without any proxy.
    Direct,
    /// Route through the configured custom proxy URL.
    Custom,
}

/// Independent proxy configuration for Model Gateway or ThoughtReverie.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct GatewayProxyConfig {
    pub mode: GatewayProxyMode,
    /// Proxy URL when `mode == Custom` (e.g. `http://127.0.0.1:7890` or `socks5://127.0.0.1:1080`).
    pub url: String,
    /// Comma-separated hosts/domains to bypass the custom proxy. Defaults to `localhost,127.0.0.1,::1`.
    pub no_proxy: String,
}

impl GatewayProxyConfig {
    pub fn sanitized(mut self) -> Self {
        self.url = self.url.trim().to_owned();
        self.no_proxy = self.no_proxy.trim().to_owned();
        self
    }

    pub fn normalized_url(&self) -> ide_core::IdeResult<String> {
        let trimmed = self.url.trim();
        if trimmed.is_empty() {
            return Err(ide_core::IdeError::invalid("proxy URL is required when custom proxy is selected"));
        }
        if trimmed.chars().any(char::is_whitespace) || trimmed.chars().any(char::is_control) {
            return Err(ide_core::IdeError::invalid("proxy URL must not contain whitespace or control characters"));
        }
        let candidate = if trimmed.contains("://") { trimmed.to_owned() } else { format!("http://{trimmed}") };
        let parsed = reqwest::Url::parse(&candidate)
            .map_err(|_| ide_core::IdeError::invalid("invalid proxy URL"))?;
        if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h" | "socks4" | "socks4a")
            || parsed.host_str().is_none()
            || parsed.port() == Some(0)
        {
            return Err(ide_core::IdeError::invalid(
                "proxy URL must use http, https, or socks5 with a valid host",
            ));
        }
        Ok(candidate)
    }

    pub fn validate(&self) -> ide_core::IdeResult<()> {
        if self.url.len() > 2048 || self.no_proxy.len() > 4096 {
            return Err(ide_core::IdeError::invalid("proxy configuration exceeds size limits"));
        }
        if self.mode == GatewayProxyMode::Custom {
            let _ = self.normalized_url()?;
        }
        Ok(())
    }

    pub fn effective_no_proxy(&self) -> String {
        let trimmed = self.no_proxy.trim();
        if trimmed.is_empty() {
            "localhost,127.0.0.1,::1".to_owned()
        } else {
            trimmed.to_owned()
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewaySettings {
    pub port: u16,
    pub timeout_seconds: u32,
    #[serde(default)]
    pub proxy: GatewayProxyConfig,
}
impl Default for GatewaySettings {
    fn default() -> Self {
        Self { port: 47821, timeout_seconds: 120, proxy: GatewayProxyConfig::default() }
    }
}

/// Wiki text leaves the application only after explicit consent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingSettings {
    pub provider_id: String,
    pub model: String,
    pub dimensions: u32,
    pub consent: bool,
    pub local_only: bool,
}

impl EmbeddingSettings {
    pub fn index_model(&self) -> String {
        format!("{}/{}:{}", self.provider_id, self.model, self.dimensions)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct GatewayConfig {
    pub revision: u64,
    pub providers: Vec<ModelProvider>,
    pub routes: Vec<ModelRoute>,
    pub agent_bindings: Vec<AgentRouteBinding>,
    pub settings: GatewaySettings,
    pub embedding: Option<EmbeddingSettings>,
}

/// Absent keys are retained; an empty value explicitly removes the key.
#[derive(Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSecretUpdate {
    pub provider_id: String,
    pub api_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayStatus {
    pub running: bool,
    pub base_url: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewaySnapshot {
    pub config: GatewayConfig,
    pub status: GatewayStatus,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageQuery {
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub provider_id: Option<String>,
    pub agent_id: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayUsageRecord {
    #[serde(default = "chat_usage_kind")]
    pub kind: String,
    pub id: String,
    pub request_id: String,
    pub time_ms: i64,
    pub agent_id: Option<String>,
    pub route_id: Option<String>,
    pub provider_id: String,
    pub requested_model: String,
    pub model: String,
    pub status: u16,
    pub success: bool,
    pub final_attempt: bool,
    pub latency_ms: u64,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub estimated_cost: Option<f64>,
    pub error: Option<String>,
}

fn chat_usage_kind() -> String {
    "chat".into()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayUsageSummary {
    pub requests: u64,
    pub attempts: u64,
    pub failures: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub estimated_cost: f64,
    pub unpriced_attempts: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayUsageReport {
    pub summary: GatewayUsageSummary,
    pub records: Vec<GatewayUsageRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ProviderProbe {
    pub models: Vec<String>,
    pub latency_ms: u64,
}

/// Started PKCE browser OAuth session for adding an independent Cursor account provider.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CursorLoginStart {
    pub session_id: String,
    pub login_url: String,
}

/// Polling outcome for a pending Cursor multi-account browser OAuth login.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum CursorLoginPoll {
    Pending,
    #[serde(rename_all = "camelCase")]
    Completed {
        access_token: String,
        account: Option<String>,
        tier: Option<String>,
        auth_id: Option<String>,
        suggested_name: String,
        base_url: String,
        models: Vec<String>,
    },
    Failed {
        error: String,
    },
}

/// Active local `kiro-cli` authentication status and discovered models for binding a Kiro provider.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct KiroProviderStatus {
    pub authenticated: bool,
    pub account: Option<String>,
    pub account_type: Option<String>,
    pub start_url: Option<String>,
    pub region: Option<String>,
    pub suggested_name: String,
    pub base_url: String,
    pub models: Vec<String>,
}

/// Optional reasoning / thinking compute controls for in-process background agents.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatReasoningOptions {
    /// Reasoning effort level (`"low"` | `"medium"` | `"high"` | `"xhigh"`), if explicitly requested.
    pub effort: Option<String>,
    /// Extended thinking token budget (Anthropic / Gemini thinking models), if > 0.
    pub thinking_budget_tokens: Option<u32>,
}

/// Independent model endpoint for in-process background agents (such as ThoughtReverie)
/// that bypass Gateway routes and call an LLM provider directly.
#[derive(Clone, Debug)]
pub struct DirectChatEndpoint {
    pub protocol: ModelProtocol,
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub timeout_seconds: u32,
    pub proxy: GatewayProxyConfig,
}

/// Result of an in-process single-turn chat completion via [`crate::GatewayService`].
#[derive(Clone, Debug)]
pub struct GatewayChatResponse {
    pub text: String,
    pub model_used: String,
    pub provider_id: Option<String>,
    pub route_id: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub latency_ms: u64,
}
