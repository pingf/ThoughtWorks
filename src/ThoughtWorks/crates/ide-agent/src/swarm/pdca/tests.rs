use super::*;
use serde_json::{Value, json};

const START: f64 = 10_000.0;
const TWO_HOURS: f64 = 7_200_000.0;

fn config(rounds: u32) -> SwarmPdcaConfig {
    SwarmPdcaConfig { enabled: true, max_rounds: Some(rounds), ..Default::default() }
}

fn state(rounds: u32) -> SwarmPdcaState {
    SwarmPdcaState::new(config(rounds), START).unwrap()
}

fn step(input: Value) -> PdcaStep {
    serde_json::from_value(input).unwrap()
}

fn plan(round: u32) -> PdcaStep {
    step(json!({"action":"pdca", "phase":"plan", "round":round, "plan":format!("Plan v{round}")}))
}

fn through_check(state: &mut SwarmPdcaState) {
    let round = state.round;
    state.advance(plan(round)).unwrap();
    state.advance(step(json!({"round":round,"phase":"do","execution":"Assigned worker, reviewed commit"}))).unwrap();
    state.advance(step(json!({"round":round,"phase":"check","verification":"2 tests passed"}))).unwrap();
}

fn act(round: u32) -> PdcaStep {
    step(json!({
        "round":round,"phase":"act","decision":"continue","improvement":"Run regression tests",
        "conclusion":"Missing coverage","feedback":"Add an integration test"
    }))
}

fn reload(state: &SwarmPdcaState) -> SwarmPdcaState {
    serde_json::from_str(&serde_json::to_string(state).unwrap()).unwrap()
}

#[test]
fn limits_are_optional_individually_and_exact_when_present() {
    let disabled: SwarmPdcaConfig = serde_json::from_value(json!({"enabled":false})).unwrap();
    disabled.validate().unwrap();
    assert!(SwarmPdcaState::new(disabled, START).is_err());
    let empty = SwarmPdcaConfig { enabled: true, ..Default::default() };
    assert!(empty.validate().is_err());
    for n in 0..=9 {
        assert_eq!(config(n).validate().is_ok(), (1..=8).contains(&n));
    }
    for n in [10, 50, 100, 300, 500] {
        SwarmPdcaConfig { max_tokens: Some(n * 1_000_000), ..empty }.validate().unwrap();
    }
    for h in [2, 3, 5, 6, 8, 12, 18, 24] {
        SwarmPdcaConfig { max_hours: Some(h), ..empty }.validate().unwrap();
    }
    for n in [0, 10, 9_999_999, 10_000_001, 200_000_000, u32::MAX] {
        assert!(SwarmPdcaConfig { max_tokens: Some(n), ..config(1) }.validate().is_err());
    }
    for h in [0, 1, 4, 7, 10, 25, u32::MAX] {
        assert!(SwarmPdcaConfig { max_hours: Some(h), ..config(1) }.validate().is_err());
    }
    assert!(serde_json::from_value::<SwarmPdcaConfig>(json!({"enabled":true,"maxRounds":1.5})).is_err());
    assert!(serde_json::from_value::<SwarmPdcaConfig>(json!({"enabled":true,"maxTokens":-1})).is_err());
}

#[test]
fn snapshot_and_tool_use_camel_case_and_require_a_round_and_phase() {
    let config: SwarmPdcaConfig =
        serde_json::from_value(json!({"enabled":true,"maxTokens":10_000_000,"maxHours":null})).unwrap();
    let s = SwarmPdcaState::new(config, START).unwrap();
    let snapshot = serde_json::to_value(&s).unwrap();
    assert_eq!(snapshot["config"]["maxTokens"], 10_000_000);
    assert_eq!(snapshot["phase"], "plan");
    assert_eq!(snapshot["rounds"][0]["tokensIncomplete"], false);
    assert_eq!(snapshot["rounds"][0]["startedMs"], START);
    assert_eq!(reload(&s), s);
    for input in [json!({"phase":"plan"}), json!({"round":1}), json!({"round":1,"phase":"skip"})] {
        assert!(serde_json::from_value::<PdcaStep>(input).is_err());
    }
}

#[test]
fn invalid_or_repeated_writes_leave_the_snapshot_unchanged() {
    let mut s = state(2);
    let before = s.clone();
    for invalid in [
        plan(0),
        plan(2),
        act(1),
        step(json!({"round":1,"phase":"plan","plan":"\n  "})),
        step(json!({"round":1,"phase":"plan","plan":"字".repeat(20_001)})),
        step(json!({"round":1,"phase":"plan","plan":"p","execution":"early"})),
        step(json!({"round":1,"phase":"plan","plan":"p","decision":"finish"})),
        step(json!({"round":1,"phase":"finished"})),
    ] {
        assert!(s.advance(invalid).is_err());
        assert_eq!(s, before);
    }
    s.advance(step(json!({"round":1,"phase":"plan","plan":"字".repeat(20_000)}))).unwrap();
    let after = s.clone();
    assert!(s.advance(plan(1)).is_err());
    assert!(s.advance(step(json!({"round":1,"phase":"do"}))).is_err());
    assert!(s.advance(step(json!({"round":1,"phase":"check","verification":"skip"}))).is_err());
    assert_eq!(s, after);
}

#[test]
fn act_requires_reflection_conclusion_decision_and_actionable_feedback() {
    let mut s = state(3);
    through_check(&mut s);
    let before = s.clone();
    for invalid in [
        PdcaStep { improvement: String::new(), ..act(1) },
        PdcaStep { conclusion: String::new(), ..act(1) },
        PdcaStep { decision: None, ..act(1) },
        PdcaStep { feedback: "  ".into(), ..act(1) },
    ] {
        assert!(s.advance(invalid).is_err());
        assert_eq!(s, before);
    }
    s.advance(PdcaStep { decision: Some(SwarmPdcaDecision::Finish), feedback: String::new(), ..act(1) }).unwrap();
    assert_eq!(s.exit_reason, Some(SwarmPdcaExit::Completed));
    assert_eq!(s.rounds[0].exit_reason, s.exit_reason);
    assert!(!s.active());
    assert!(s.advance(act(1)).is_err());
    assert!(s.configure(config(8), START).is_err());
}

#[test]
fn next_plan_keeps_previous_feedback_and_round_limit_stops_only_after_act() {
    let mut s = state(2);
    through_check(&mut s);
    assert!(!s.observe(START + 90.0));
    s.advance(act(1)).unwrap();
    let mut s = reload(&s);
    assert_eq!((s.phase, s.round), (SwarmPdcaPhase::Plan, 2));
    assert_eq!(s.rounds[0].ended_ms, Some(START + 90.0));
    assert_eq!(s.rounds[0].feedback, "Add an integration test");
    assert_eq!(s.rounds[0].improvement, "Run regression tests");
    assert_eq!(s.rounds[1].started_ms, START + 90.0);
    assert!(s.rounds[1].plan.is_empty());
    assert!(s.advance(plan(1)).is_err());
    assert!(!s.observe(START + 100.0));
    through_check(&mut s);
    assert!(s.advance(act(1)).is_err());
    s.advance(act(2)).unwrap();
    assert_eq!(s.phase, SwarmPdcaPhase::Finished);
    assert_eq!(s.rounds.len(), 2);
    assert_eq!(s.rounds[0].plan, "Plan v1");
    assert_eq!(s.rounds[1].plan, "Plan v2");
    assert_eq!(s.rounds[1].decision, Some(SwarmPdcaDecision::Continue));
    assert_eq!(s.rounds[1].exit_reason, Some(SwarmPdcaExit::MaxRounds));
    assert_eq!(s.rounds[1].elapsed_ms, 10.0);
    assert_eq!(s.elapsed_ms, 100.0);
    assert!(!s.observe(START + 200.0));
    assert_eq!(s.elapsed_ms, 100.0);
    assert_eq!(reload(&s), s);
}

#[test]
fn token_limit_includes_late_usage_but_attributes_it_to_the_originating_round() {
    let limits = SwarmPdcaConfig { max_tokens: Some(10_000_000), max_hours: Some(2), ..config(3) };
    let mut s = SwarmPdcaState::new(limits, START).unwrap();
    assert!(!s.add_usage(0, 10_000_000, false));
    assert!(s.add_usage(1, 9_999_998, false));
    through_check(&mut s);
    s.advance(act(1)).unwrap();
    assert!(s.add_usage(2, 1, false));
    assert!(!s.observe(START + 5.0));
    assert!(s.add_usage(1, 1, true));
    assert!(s.advance(plan(2)).is_err());
    assert!(s.observe(START + 10.0));
    assert_eq!(s.exit_reason, Some(SwarmPdcaExit::MaxTokens));
    assert_eq!(s.rounds[0].tokens, 9_999_999);
    assert!(s.rounds[0].tokens_incomplete);
    assert!(!s.rounds[1].tokens_incomplete);
    assert!(s.tokens_incomplete);
    assert_eq!(s.tokens, 10_000_000);
    assert_eq!(s.rounds[1].decision, None);
    assert_eq!(s.rounds[1].exit_reason, s.exit_reason);
    assert!(!s.observe(START + TWO_HOURS));
    assert!(s.add_usage(2, 42, false));
    assert_eq!(s.rounds[1].tokens, 43);
    assert_eq!(s.tokens, 10_000_042);
    assert_eq!(s.exit_reason, Some(SwarmPdcaExit::MaxTokens));
    assert_eq!(reload(&s), s);
}

#[test]
fn wall_time_survives_clock_rollback_and_restart_preserving_partial_work() {
    let limits = SwarmPdcaConfig { max_hours: Some(2), max_tokens: Some(10_000_000), ..config(2) };
    let mut s = SwarmPdcaState::new(limits, START).unwrap();
    s.advance(plan(1)).unwrap();
    assert!(!s.observe(START + TWO_HOURS - 1.0));
    assert!(!s.observe(START - 1000.0));
    assert_eq!(s.elapsed_ms, TWO_HOURS - 1.0);
    assert_eq!(s.rounds[0].elapsed_ms, s.elapsed_ms);
    let mut s = reload(&s);
    assert!(s.observe(START + TWO_HOURS));
    let report = &s.rounds[0];
    assert_eq!(report.plan, "Plan v1");
    assert!(report.execution.is_empty());
    assert!(report.verification.is_empty());
    assert_eq!(report.decision, None);
    assert_eq!(report.ended_ms, Some(START + TWO_HOURS));
    assert_eq!(report.exit_reason, Some(SwarmPdcaExit::MaxHours));
    assert!(s.record_memory(1, Ok("invented".into())).is_err());
}

#[test]
fn lowering_limits_and_disabling_do_not_reset_history() {
    let mut s = state(8);
    through_check(&mut s);
    s.advance(act(1)).unwrap();
    let before = s.clone();
    assert!(s.configure(config(9), START + 50.0).is_err());
    assert_eq!(s, before);
    s.configure(SwarmPdcaConfig::default(), START + 100.0).unwrap();
    assert!(!s.active());
    assert_eq!(s.config.max_rounds, Some(8));
    assert!(s.advance(plan(2)).is_err());
    assert!(!s.observe(START + 200.0));
    s.configure(config(2), START + 300.0).unwrap();
    assert!(s.active());
    assert_eq!(s.elapsed_ms, 300.0);
    s.configure(config(1), START + 400.0).unwrap();
    assert_eq!(s.exit_reason, Some(SwarmPdcaExit::MaxRounds));
    assert_eq!(s.rounds[0], before.rounds[0]);
    assert_eq!(s.rounds[1].ended_ms, Some(START + 400.0));
}

#[test]
fn no_round_cap_is_implied_by_an_independent_time_budget() {
    let limits = SwarmPdcaConfig { enabled: true, max_hours: Some(2), ..Default::default() };
    let mut s = SwarmPdcaState::new(limits, START).unwrap();
    for round in 1..=8 {
        through_check(&mut s);
        s.advance(act(round)).unwrap();
    }
    assert_eq!(s.round, 9);
    assert!(s.observe(START + TWO_HOURS));
}

#[test]
fn untrusted_large_token_counts_saturate_and_cannot_bypass_the_limit() {
    let mut s = state(1);
    s.add_usage(1, 100, false);
    s.add_usage(1, u64::MAX, false);
    assert_eq!(s.tokens, u64::MAX);
    assert_eq!(s.rounds[0].tokens, u64::MAX);
    s.configure(SwarmPdcaConfig { max_tokens: Some(500_000_000), ..config(1) }, START).unwrap();
    assert_eq!(s.exit_reason, Some(SwarmPdcaExit::MaxTokens));
}

#[test]
fn asynchronous_memory_retries_do_not_advance_or_overwrite_success() {
    let mut s = state(2);
    through_check(&mut s);
    assert!(s.record_memory(1, Ok("early".into())).is_err());
    s.advance(act(1)).unwrap();
    assert!(s.record_memory(2, Ok("wrong round".into())).is_err());
    s.record_memory(1, Err("read-only".into())).unwrap();
    let mut s = reload(&s);
    assert_eq!(s.rounds[0].memory_error.as_deref(), Some("read-only"));
    s.record_memory(1, Ok("saved".into())).unwrap();
    assert_eq!(s.rounds[0].memory_error, None);
    assert_eq!(s.rounds[0].memory_id.as_deref(), Some("saved"));
    let after = s.clone();
    s.record_memory(1, Ok("saved".into())).unwrap();
    s.record_memory(1, Err("timeout".into())).unwrap();
    assert!(s.record_memory(1, Ok("other".into())).is_err());
    assert_eq!(s, after);
    through_check(&mut s);
    s.advance(act(2)).unwrap();
    s.record_memory(2, Ok("final".into())).unwrap();
    assert_eq!(s.rounds[1].memory_id.as_deref(), Some("final"));
}
