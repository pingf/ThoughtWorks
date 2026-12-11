//! IPC commands for ThoughtReverie background dreaming / meditation agent (L1 / L2 / L3 tiers).

use crate::Host;
use crate::reverie::{
    ReverieConfig, ReverieConnectionTest, ReverieRunDetail, ReverieRunRecord, ReverieSnapshot, ReverieTier,
    ReverieTrigger,
};
use ide_command::command;
use ide_core::IdeResult;
use std::sync::Arc;

/// Returns ThoughtReverie's current configuration, live monitoring status, and run history.
#[command(trust = always)]
pub fn reverie_snapshot(host: &Host) -> IdeResult<ReverieSnapshot> {
    Ok(host.reverie.snapshot(host))
}

/// Saves ThoughtReverie configuration and optional independent per-tier API keys (pass `Some("")` to clear).
#[command(trust = always)]
pub async fn reverie_save_config(
    host: &Arc<Host>,
    config: ReverieConfig,
    custom_api_key: Option<String>,
    l2_custom_api_key: Option<String>,
    l3_custom_api_key: Option<String>,
) -> IdeResult<ReverieSnapshot> {
    let owner = host.clone();
    host.blocking(move || {
        owner
            .reverie
            .save_config_with_tier_keys(owner.as_ref(), config, custom_api_key, l2_custom_api_key, l3_custom_api_key)
    })
    .await
}

/// Triggers an immediate ThoughtReverie meditation cycle for `tier` (`l1` default, `l2`, or `l3`).
/// Pass `dry_run = true` to preview without writing.
#[command(trust = always)]
pub async fn reverie_run_now(
    host: &Arc<Host>,
    window: &str,
    dry_run: bool,
    tier: Option<ReverieTier>,
) -> IdeResult<ReverieRunRecord> {
    let trigger = if dry_run { ReverieTrigger::DryRun } else { ReverieTrigger::Manual };
    host.reverie
        .run_cycle_for_tier(host, Some(window), trigger, tier.unwrap_or(ReverieTier::L1))
        .await
}

/// Cancels an in-progress ThoughtReverie meditation cycle.
#[command(trust = always)]
pub fn reverie_cancel(host: &Host) -> IdeResult<bool> {
    Ok(host.reverie.cancel_active(host))
}

/// Tests ThoughtReverie's configured (or draft) Model Gateway, independent model, or proxied agent connection
/// for the specified `tier` (`l1` default, `l2`, or `l3`).
#[command(trust = always)]
pub async fn reverie_test_connection(
    host: &Host,
    window: &str,
    config: Option<ReverieConfig>,
    custom_api_key: Option<String>,
    tier: Option<ReverieTier>,
) -> IdeResult<ReverieConnectionTest> {
    host.reverie
        .test_connection_for_tier(host, Some(window), config, custom_api_key, tier.unwrap_or(ReverieTier::L1))
        .await
}

/// Clears persisted ThoughtReverie run history.
#[command(trust = always)]
pub async fn reverie_clear_history(host: &Arc<Host>) -> IdeResult<ReverieSnapshot> {
    let owner = host.clone();
    host.blocking(move || owner.reverie.clear_history(owner.as_ref())).await
}

/// Returns execution steps, window/project provenance, and agent context excerpts for one meditation run.
#[command(trust = always)]
pub async fn reverie_run_detail(host: &Arc<Host>, run_id: String) -> IdeResult<ReverieRunDetail> {
    let owner = host.clone();
    host.blocking(move || owner.reverie.run_detail(&run_id)).await
}

ide_command::domain!(
    reverie:
    reverie_cancel,
    reverie_clear_history,
    reverie_run_detail,
    reverie_run_now,
    reverie_save_config,
    reverie_snapshot,
    reverie_test_connection,
);
