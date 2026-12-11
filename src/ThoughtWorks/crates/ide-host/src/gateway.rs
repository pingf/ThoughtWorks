//! Coordinates global gateway configuration with all project-local agent managers.
use crate::Host;
use ide_agent::{AgentGatewayBinding, AgentManager};
use ide_core::{IdeError, IdeResult};
use ide_gateway::{GatewayConfig, GatewayService, GatewaySnapshot, ProviderSecretUpdate};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

pub(crate) struct GatewayControl {
    // A manager is registered before its project is published. Weak references also
    // cover projects still opening, without keeping closed projects alive.
    managers: Mutex<Vec<Weak<AgentManager>>>,
}

impl GatewayControl {
    pub fn new() -> Self {
        Self { managers: Mutex::new(Vec::new()) }
    }

    pub fn register(&self, service: &GatewayService, manager: &Arc<AgentManager>) {
        let mut managers = self.managers.lock();
        managers.retain(|m| m.strong_count() > 0);
        let prepared = service.ensure_ready().and_then(|()| {
            let snapshot = service.snapshot()?;
            manager.prepare_gateway_bindings(bindings(service, &snapshot.config)?)
        });
        managers.push(Arc::downgrade(manager));
        let notify = prepared.map(|guard| guard.commit_deferred());
        drop(managers);
        match notify {
            Ok(notify) => notify(),
            // Source editing remains available; process launches recheck and fail closed.
            Err(error) => tracing::warn!(%error, "cannot initialize project gateway bindings"),
        }
    }

    pub fn sync_bindings(&self, service: &GatewayService) {
        let mut registered = self.managers.lock();
        registered.retain(|m| m.strong_count() > 0);
        let managers: Vec<_> = registered.iter().filter_map(Weak::upgrade).collect();
        let notifications: Vec<_> = match service
            .ensure_ready()
            .and_then(|()| service.snapshot())
            .and_then(|snapshot| bindings(service, &snapshot.config))
        {
            Ok(next) => managers
                .iter()
                .filter_map(|m| m.prepare_gateway_bindings(next.clone()).ok())
                .map(|guard| guard.commit_deferred())
                .collect(),
            Err(error) => {
                tracing::warn!(%error, "cannot synchronize project gateway bindings");
                Vec::new()
            }
        };
        drop(registered);
        for notify in notifications {
            notify();
        }
    }

    pub fn save(
        &self,
        service: &GatewayService,
        mut config: GatewayConfig,
        secrets: Vec<ProviderSecretUpdate>,
    ) -> IdeResult<GatewaySnapshot> {
        ide_gateway::migrate_bindings(&mut config);
        let mut registered = self.managers.lock();
        registered.retain(|m| m.strong_count() > 0);
        let managers: Vec<_> = registered.iter().filter_map(Weak::upgrade).collect();
        let next = bindings(service, &config)?;
        let prepared =
            managers.iter().map(|m| m.prepare_gateway_bindings(next.clone())).collect::<IdeResult<Vec<_>>>()?;
        let snapshot = service.save(config, secrets)?;
        let notifications: Vec<_> = prepared.into_iter().map(|binding| binding.commit_deferred()).collect();
        drop(registered);
        for notify in notifications {
            notify();
        }
        Ok(snapshot)
    }

    pub fn check_launch(&self, service: &GatewayService, manager: &AgentManager, provider: &str) -> IdeResult<()> {
        if !matches!(provider, "claude" | "codex" | "thought-agent") {
            return Ok(());
        }
        let registered = self.managers.lock();
        service.ensure_ready()?;
        let snapshot = service.snapshot()?;
        let bound = snapshot.config.agent_bindings.iter().any(|b| b.agent_id == provider);
        if bound && !snapshot.status.running {
            return Err(IdeError::unavailable(
                "Start the Model Gateway in Settings > Tools > Model Gateway before using a bound agent",
            ));
        }
        let notify = manager.prepare_gateway_bindings(bindings(service, &snapshot.config)?)?.commit_deferred();
        drop(registered);
        notify();
        Ok(())
    }
}

fn default_dynamic_model(config: &GatewayConfig, agent_id: &str) -> String {
    let protocol = if agent_id == "claude" {
        ide_gateway::ModelProtocol::Anthropic
    } else {
        ide_gateway::ModelProtocol::OpenAi
    };
    if let Some(route) = config.routes.iter().find(|r| {
        r.enabled
            && r.targets.iter().any(|t| {
                config
                    .providers
                    .iter()
                    .any(|p| p.id == t.provider_id && p.enabled && p.protocol == protocol)
            })
    }) {
        return route.id.clone();
    }
    if let Some((p, m)) = config
        .providers
        .iter()
        .filter(|p| p.enabled && p.protocol == protocol)
        .find_map(|p| p.models.first().map(|m| (p, m)))
    {
        return format!("{}/{}", p.id, m.id);
    }
    ide_gateway::DYNAMIC_GATEWAY_BINDING.to_owned()
}

fn bindings(service: &GatewayService, config: &GatewayConfig) -> IdeResult<HashMap<String, AgentGatewayBinding>> {
    let token = service.token()?;
    let base_url = service
        .internal_base_url()
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", config.settings.port));
    Ok(config
        .agent_bindings
        .iter()
        .map(|binding| {
            let route_id = if binding.route_id == ide_gateway::DYNAMIC_GATEWAY_BINDING {
                default_dynamic_model(config, &binding.agent_id)
            } else {
                binding.route_id.clone()
            };
            (
                binding.agent_id.clone(),
                AgentGatewayBinding {
                    base_url: base_url.clone(),
                    token: token.clone(),
                    route_id,
                },
            )
        })
        .collect())
}

impl Host {
    /// Starts the internal-only Model Gateway automatically on host startup so bound agents
    /// work immediately without manual activation or exposing any external port.
    pub fn start_gateway_on_startup(self: &Arc<Self>) {
        let host = self.clone();
        self.runtime.spawn(async move {
            match host.gateway.start_internal().await {
                Ok(_) => host.gateway_control.sync_bindings(&host.gateway),
                Err(error) => tracing::warn!(%error, "cannot auto-start internal model gateway"),
            }
        });
    }

    /// Recheck persisted bindings before a process can start or resume. A stopped
    /// gateway produces an actionable error instead of silently using vendor login.
    pub(crate) fn check_agent_gateway(&self, manager: &AgentManager, provider: &str) -> IdeResult<()> {
        self.gateway_control.check_launch(&self.gateway, manager, provider)
    }

    /// Desktop exit can bypass Drop. Finish in-flight accounting before the runtime ends.
    pub fn shutdown_gateway_on_exit(&self) {
        let gateway = self.gateway.clone();
        let runtime = self.runtime.clone();
        let wait = move || match std::thread::Builder::new().name("thoughtworks-gateway-stop".into()).spawn(move || {
            if let Err(error) = runtime.block_on(gateway.stop()) {
                tracing::warn!(%error, "gateway shutdown");
            }
        }) {
            Ok(thread) => {
                let _ = thread.join();
            }
            Err(error) => tracing::warn!(%error, "cannot start gateway shutdown"),
        };
        if tokio::runtime::Handle::try_current()
            .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        {
            tokio::task::block_in_place(wait);
        } else {
            wait();
        }
    }
}
