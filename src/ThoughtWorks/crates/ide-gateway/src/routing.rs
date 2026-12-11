use std::collections::HashMap;

use crate::{config::Secrets, *};
use ide_core::{IdeError, IdeResult};

#[derive(Default)]
pub(crate) struct Scheduler {
    rounds: HashMap<String, Round>,
}
#[derive(Default)]
struct Round {
    next: usize,
    weights: Vec<i64>,
}

#[derive(Clone)]
pub(crate) struct Candidate {
    pub provider: ModelProvider,
    pub model: GatewayModel,
    pub key: Option<String>,
    pub weight: u32,
}

pub(crate) struct Plan {
    pub route_id: Option<String>,
    pub candidates: Vec<Candidate>,
}

impl Scheduler {
    pub fn plan(
        &mut self,
        config: &GatewayConfig,
        secrets: &Secrets,
        requested: &str,
        agent: Option<&str>,
        protocol: ModelProtocol,
    ) -> IdeResult<Plan> {
        let forced = agent
            .map(|id| {
                config
                    .agent_bindings
                    .iter()
                    .find(|b| b.agent_id == id)
                    .map(|b| b.route_id.as_str())
                    .ok_or_else(|| IdeError::invalid("agent has no route binding"))
            })
            .transpose()?;
        let resolved_owned: String;
        let model: &str = match (agent, forced) {
            (Some(_), Some(bound)) => {
                if config.routes.iter().any(|r| r.id == requested) || requested.contains('/') {
                    requested
                } else if let Some(p) = config
                    .providers
                    .iter()
                    .find(|p| p.enabled && p.protocol == protocol && p.models.iter().any(|m| m.id == requested))
                {
                    resolved_owned = format!("{}/{requested}", p.id);
                    resolved_owned.as_str()
                } else if bound != DYNAMIC_GATEWAY_BINDING {
                    bound
                } else if let Some(r) = config.routes.iter().find(|r| {
                    r.enabled
                        && r.targets.iter().any(|t| {
                            config
                                .providers
                                .iter()
                                .any(|p| p.id == t.provider_id && p.enabled && p.protocol == protocol)
                        })
                }) {
                    r.id.as_str()
                } else if let Some((p, m)) = config
                    .providers
                    .iter()
                    .filter(|p| p.enabled && p.protocol == protocol)
                    .find_map(|p| p.models.first().map(|m| (p, m)))
                {
                    resolved_owned = format!("{}/{}", p.id, m.id);
                    resolved_owned.as_str()
                } else {
                    return Err(IdeError::unavailable(
                        "no enabled provider with a saved model is available for this protocol",
                    ));
                }
            }
            (_, None) => requested,
            (None, Some(bound)) => bound,
        };
        if let Some(route) = config.routes.iter().find(|r| r.id == model) {
            if !route.enabled {
                return Err(IdeError::unavailable("route is disabled"));
            }
            let mut candidates = Vec::new();
            for t in &route.targets {
                let Some(p) = config.providers.iter().find(|p| p.id == t.provider_id && p.enabled) else {
                    continue;
                };
                if p.protocol != protocol {
                    continue;
                }
                let m = p
                    .models
                    .iter()
                    .find(|m| m.id == t.model)
                    .ok_or_else(|| IdeError::invalid("route model is unavailable"))?;
                candidates.push(Candidate {
                    provider: p.clone(),
                    model: m.clone(),
                    key: secrets.get(&p.id).cloned(),
                    weight: t.weight,
                });
            }
            if candidates.is_empty() {
                return Err(IdeError::unavailable(
                    "route has no enabled target for this protocol; cross-protocol translation is unsupported",
                ));
            }
            let round = self.rounds.entry(format!("{}:{:?}", route.id, protocol)).or_default();
            let first = match route.strategy {
                RouteStrategy::Priority => 0,
                RouteStrategy::RoundRobin => {
                    let index = round.next % candidates.len();
                    round.next = (index + 1) % candidates.len();
                    index
                }
                RouteStrategy::Weighted => {
                    if round.weights.len() != candidates.len() {
                        round.weights = vec![0; candidates.len()];
                    }
                    let mut best = 0;
                    let mut total = 0;
                    for (i, c) in candidates.iter().enumerate() {
                        round.weights[i] += i64::from(c.weight);
                        total += i64::from(c.weight);
                        if round.weights[i] > round.weights[best] {
                            best = i;
                        }
                    }
                    round.weights[best] -= total;
                    best
                }
            };
            // Pick once per logical request, then try every remaining target at most once.
            candidates.rotate_left(first);
            Ok(Plan { route_id: Some(route.id.clone()), candidates })
        } else {
            let (provider, model) = model
                .split_once('/')
                .ok_or_else(|| IdeError::not_found("model must name a route or provider/model"))?;
            let p = config
                .providers
                .iter()
                .find(|p| p.id == provider && p.enabled)
                .ok_or_else(|| IdeError::not_found("provider is unavailable"))?;
            if p.protocol != protocol {
                return Err(IdeError::invalid("cross-protocol translation is unsupported"));
            }
            let m = p
                .models
                .iter()
                .find(|m| m.id == model)
                .ok_or_else(|| IdeError::not_found("model is not configured"))?;
            Ok(Plan {
                route_id: None,
                candidates: vec![Candidate {
                    provider: p.clone(),
                    model: m.clone(),
                    key: secrets.get(&p.id).cloned(),
                    weight: 1,
                }],
            })
        }
    }
}

pub(crate) fn retry_status(status: u16) -> bool {
    matches!(status, 401 | 403 | 408 | 429 | 500..=599)
}
