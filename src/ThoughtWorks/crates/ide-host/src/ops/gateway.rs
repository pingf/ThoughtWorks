//! Global model management on the machine that owns the agents and their gateway.
use crate::Host;
use ide_command::command;
use ide_core::{IdeError, IdeResult};
use ide_gateway::{
    CursorLoginPoll, CursorLoginStart, GatewayConfig, GatewaySnapshot, GatewayStatus, GatewayUsageReport,
    KiroProviderStatus, ProviderProbe, ProviderSecretUpdate, UsageQuery,
};
use std::sync::Arc;

const CURSOR_PROVIDER_PLUGIN_ID: &str = "thoughtworks.cursor-provider";
const KIRO_PROVIDER_PLUGIN_ID: &str = "thoughtworks.kiro-provider";

fn require_cursor_provider_plugin(host: &Host) -> IdeResult<()> {
    let enabled = host.plugin_host().is_some_and(|p| p.is_live(CURSOR_PROVIDER_PLUGIN_ID));
    if !enabled {
        return Err(IdeError::unavailable(
            "Cursor Provider requires the official plugin 'Cursor Provider' (thoughtworks.cursor-provider) to be installed and enabled.",
        ));
    }
    Ok(())
}

fn require_kiro_provider_plugin(host: &Host) -> IdeResult<()> {
    let enabled = host.plugin_host().is_some_and(|p| p.is_live(KIRO_PROVIDER_PLUGIN_ID));
    if !enabled {
        return Err(IdeError::unavailable(
            "Kiro Provider requires the official plugin 'Kiro Provider' (thoughtworks.kiro-provider) to be installed and enabled.",
        ));
    }
    Ok(())
}

fn redact_status(mut status: GatewayStatus) -> GatewayStatus {
    // Model Gateway is strictly internal for bound agents; never expose its listening port/URL.
    status.base_url = None;
    status
}

fn redact_snapshot(mut snapshot: GatewaySnapshot) -> GatewaySnapshot {
    snapshot.status = redact_status(snapshot.status);
    snapshot
}

#[command(trust = always)]
pub fn gateway_snapshot(host: &Host) -> IdeResult<GatewaySnapshot> {
    host.gateway.snapshot().map(redact_snapshot)
}

#[command(trust = always)]
pub async fn gateway_save(
    host: &Arc<Host>,
    config: GatewayConfig,
    secrets: Vec<ProviderSecretUpdate>,
) -> IdeResult<GatewaySnapshot> {
    let owner = host.clone();
    host.blocking(move || owner.gateway_control.save(&owner.gateway, config, secrets))
        .await
        .map(redact_snapshot)
}

#[command(trust = always)]
pub async fn gateway_start(host: &Arc<Host>) -> IdeResult<GatewayStatus> {
    let status = host.gateway.start_internal().await?;
    host.gateway_control.sync_bindings(&host.gateway);
    Ok(redact_status(status))
}

#[command(trust = always)]
pub async fn gateway_stop(host: &Host) -> IdeResult<GatewayStatus> {
    host.gateway.stop().await.map(redact_status)
}

#[command(trust = always)]
pub fn gateway_token(_host: &Host) -> IdeResult<String> {
    Err(IdeError::unavailable(
        "Model Gateway is internal-only for bound agents and does not expose an external access token.",
    ))
}

#[command(trust = always)]
pub async fn gateway_usage(host: &Host, query: UsageQuery) -> IdeResult<GatewayUsageReport> {
    let gateway = host.gateway.clone();
    host.blocking(move || gateway.usage(query)).await
}

#[command(trust = always)]
pub async fn gateway_probe(host: &Host, id: String) -> IdeResult<ProviderProbe> {
    host.gateway.probe(&id).await
}

#[command(trust = always)]
pub fn gateway_cursor_login_start(host: &Host, open_browser: bool) -> IdeResult<CursorLoginStart> {
    require_cursor_provider_plugin(host)?;
    host.gateway.cursor_login_start(open_browser)
}

#[command(trust = always)]
pub async fn gateway_cursor_login_poll(host: &Host, session_id: String) -> IdeResult<CursorLoginPoll> {
    require_cursor_provider_plugin(host)?;
    host.gateway.cursor_login_poll(&session_id).await
}

#[command(trust = always)]
pub fn gateway_cursor_login_cancel(host: &Host, session_id: String) -> IdeResult<()> {
    require_cursor_provider_plugin(host)?;
    host.gateway.cursor_login_cancel(&session_id);
    Ok(())
}

#[command(trust = always)]
pub async fn gateway_kiro_status(host: &Host) -> IdeResult<KiroProviderStatus> {
    require_kiro_provider_plugin(host)?;
    host.gateway.kiro_status().await
}

#[command(trust = always)]
pub async fn gateway_kiro_login(
    host: &Host,
    method: String,
    identity_provider: Option<String>,
    region: Option<String>,
) -> IdeResult<KiroProviderStatus> {
    require_kiro_provider_plugin(host)?;
    host.gateway.kiro_login(&method, identity_provider.as_deref(), region.as_deref()).await
}

#[command(trust = always)]
pub async fn gateway_kiro_logout(host: &Host) -> IdeResult<()> {
    require_kiro_provider_plugin(host)?;
    host.gateway.kiro_logout().await
}

ide_command::domain!(
    gateway:
    gateway_cursor_login_cancel,
    gateway_cursor_login_poll,
    gateway_cursor_login_start,
    gateway_kiro_login,
    gateway_kiro_logout,
    gateway_kiro_status,
    gateway_probe,
    gateway_save,
    gateway_snapshot,
    gateway_start,
    gateway_stop,
    gateway_token,
    gateway_usage,
);
