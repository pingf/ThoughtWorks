//! PDCA snapshots and transitions. The swarm owner provides the clock and usage events,
//! enforces coordinator permissions, persists changes and writes project memory.

use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SwarmPdcaConfig {
    pub enabled: bool,
    #[specta(optional)]
    pub max_rounds: Option<u32>,
    #[specta(optional)]
    pub max_tokens: Option<u32>,
    #[specta(optional)]
    pub max_hours: Option<u32>,
}

impl SwarmPdcaConfig {
    pub fn validate(&self) -> IdeResult<()> {
        if self.enabled && self.max_rounds.is_none() && self.max_tokens.is_none() && self.max_hours.is_none() {
            return Err(IdeError::invalid("PDCA requires at least one limit: maxRounds, maxTokens or maxHours"));
        }
        if self.max_rounds.is_some_and(|n| !(1..=8).contains(&n)) {
            return Err(IdeError::invalid("PDCA maxRounds must be between 1 and 8"));
        }
        if self
            .max_tokens
            .is_some_and(|n| !matches!(n, 10_000_000 | 50_000_000 | 100_000_000 | 300_000_000 | 500_000_000))
        {
            return Err(IdeError::invalid("PDCA maxTokens must be 10, 50, 100, 300 or 500 million tokens"));
        }
        if self.max_hours.is_some_and(|n| !matches!(n, 2 | 3 | 5 | 6 | 8 | 12 | 18 | 24)) {
            return Err(IdeError::invalid("PDCA maxHours must be 2, 3, 5, 6, 8, 12, 18 or 24"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SwarmPdcaPhase {
    Plan,
    Do,
    Check,
    Act,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SwarmPdcaDecision {
    Continue,
    Finish,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SwarmPdcaExit {
    Completed,
    MaxRounds,
    MaxTokens,
    MaxHours,
}

/// One report per round, including the current (possibly partial) round.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SwarmPdcaRound {
    pub round: u32,
    pub started_ms: f64,
    pub ended_ms: Option<f64>,
    pub elapsed_ms: f64,
    pub tokens: u64,
    pub tokens_incomplete: bool,
    pub plan: String,
    pub execution: String,
    pub verification: String,
    pub improvement: String,
    pub conclusion: String,
    pub feedback: String,
    /// The coordinator's request. A configured limit can override 'continue'.
    pub decision: Option<SwarmPdcaDecision>,
    pub exit_reason: Option<SwarmPdcaExit>,
    pub memory_id: Option<String>,
    pub memory_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SwarmPdcaState {
    pub config: SwarmPdcaConfig,
    /// The next step the coordinator must submit.
    pub phase: SwarmPdcaPhase,
    pub round: u32,
    pub started_ms: f64,
    pub elapsed_ms: f64,
    pub tokens: u64,
    pub tokens_incomplete: bool,
    pub exit_reason: Option<SwarmPdcaExit>,
    pub rounds: Vec<SwarmPdcaRound>,
}

/// Top-level swarm(action: "pdca") arguments. Round and phase are required on every write.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdcaStep {
    pub round: u32,
    pub phase: SwarmPdcaPhase,
    #[serde(default)]
    pub plan: String,
    #[serde(default)]
    pub execution: String,
    #[serde(default)]
    pub verification: String,
    #[serde(default)]
    pub improvement: String,
    #[serde(default)]
    pub conclusion: String,
    #[serde(default)]
    pub feedback: String,
    pub decision: Option<SwarmPdcaDecision>,
}

impl SwarmPdcaState {
    pub fn new(config: SwarmPdcaConfig, now_ms: f64) -> IdeResult<Self> {
        config.validate()?;
        if !config.enabled {
            return Err(IdeError::invalid("Cannot start a disabled PDCA cycle"));
        }
        if !now_ms.is_finite() || now_ms < 0.0 {
            return Err(IdeError::invalid("Invalid PDCA start time"));
        }
        Ok(Self {
            config,
            phase: SwarmPdcaPhase::Plan,
            round: 1,
            started_ms: now_ms,
            elapsed_ms: 0.0,
            tokens: 0,
            tokens_incomplete: false,
            exit_reason: None,
            rounds: vec![SwarmPdcaRound { round: 1, started_ms: now_ms, ..Default::default() }],
        })
    }

    pub fn active(&self) -> bool {
        self.config.enabled && self.phase != SwarmPdcaPhase::Finished
    }

    pub fn configure(&mut self, config: SwarmPdcaConfig, now_ms: f64) -> IdeResult<()> {
        config.validate()?;
        if !config.enabled {
            self.config.enabled = false;
            return Ok(());
        }
        if self.phase == SwarmPdcaPhase::Finished && self.config != config {
            return Err(IdeError::invalid("Cannot change a finished PDCA cycle"));
        }
        self.config = config;
        self.observe(now_ms);
        Ok(())
    }

    /// Credit each request once, to the round in which it started. In particular the
    /// response containing the Act tool call can settle after the next round began.
    pub fn add_usage(&mut self, round: u32, tokens: u64, incomplete: bool) -> bool {
        let Some(report) = self.rounds.iter_mut().find(|r| r.round == round) else {
            return false;
        };
        report.tokens = report.tokens.saturating_add(tokens);
        report.tokens_incomplete |= incomplete;
        self.tokens = self.tokens.saturating_add(tokens);
        self.tokens_incomplete |= incomplete;
        true
    }

    /// Poll before accepting new work, including on resume. Returns true only on
    /// the first transition to Finished. Count wall time even across restarts.
    pub fn observe(&mut self, now_ms: f64) -> bool {
        if !self.active() {
            return false;
        }
        if now_ms.is_finite() {
            self.elapsed_ms = self.elapsed_ms.max(now_ms - self.started_ms);
        }
        let now = self.started_ms + self.elapsed_ms;
        if let Some(report) = self.rounds.last_mut() {
            report.elapsed_ms = (now - report.started_ms).max(0.0);
        }
        // The current round is allowed to complete at equality. A lower limit
        // applied mid-round may already have been exhausted by earlier rounds.
        let reason = if self.config.max_tokens.is_some_and(|n| self.tokens >= u64::from(n)) {
            SwarmPdcaExit::MaxTokens
        } else if self.config.max_hours.is_some_and(|h| self.elapsed_ms >= f64::from(h) * 3_600_000.0) {
            SwarmPdcaExit::MaxHours
        } else if self.config.max_rounds.is_some_and(|n| self.round > n) {
            SwarmPdcaExit::MaxRounds
        } else {
            return false;
        };
        self.finish(reason);
        true
    }

    fn finish(&mut self, reason: SwarmPdcaExit) {
        self.phase = SwarmPdcaPhase::Finished;
        self.exit_reason = Some(reason);
        if let Some(report) = self.rounds.last_mut() {
            report.ended_ms = Some(self.started_ms + self.elapsed_ms);
            report.exit_reason = Some(reason);
        }
    }
}
