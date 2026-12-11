use super::*;

#[test]
fn parses_unauthenticated_status_json() {
    let raw = r#"
Tip: You can start the Cursor CLI with `agent` (same as `cursor-agent`).
{
  "status": "unauthenticated",
  "isAuthenticated": false,
  "hasAccessToken": false,
  "hasRefreshToken": false,
  "message": "Not logged in"
}
"#;
    let parsed = parse_status_output(raw);
    assert_eq!(parsed.authenticated, Some(false));
    assert_eq!(parsed.account, None);
    assert_eq!(parsed.tier, None);
}

#[test]
fn parses_authenticated_status_and_about_json() {
    let status_raw = r#"{
  "status": "authenticated",
  "isAuthenticated": true,
  "email": "alice@example.com"
}"#;
    let about_raw = r#"{
  "cliVersion": "2026.11.11-043ef28",
  "subscriptionTier": "Pro",
  "userEmail": "alice@example.com"
}"#;
    let status = parse_status_output(status_raw);
    let about = parse_about_output(about_raw);
    let built = build_auth_status("cursor", &status, &about);

    assert_eq!(built.provider, "cursor");
    assert!(built.authenticated);
    assert_eq!(built.tier.as_deref(), Some("Pro"));
    assert_eq!(built.account.as_deref(), Some("alice@example.com"));
    assert_eq!(built.version.as_deref(), Some("2026.11.11-043ef28"));
    assert!(built.can_logout);
    assert_eq!(built.methods.len(), 1);
    assert_eq!(built.methods[0].id, "cursor_login");
    assert!(built.limits.is_empty());
}

#[test]
fn ignores_unknown_and_not_logged_in_placeholders() {
    let status_raw = r#"{ "status": "unauthenticated", "isAuthenticated": false }"#;
    let about_raw = r#"{
  "cliVersion": "2026.11.11-043ef28",
  "subscriptionTier": "Unknown",
  "userEmail": "Not logged in"
}"#;
    let built = build_auth_status("cursor", &parse_status_output(status_raw), &parse_about_output(about_raw));
    assert!(!built.authenticated);
    assert_eq!(built.tier, None);
    assert_eq!(built.account, None);
    assert_eq!(built.version.as_deref(), Some("2026.11.11-043ef28"));
}

#[test]
fn enhances_initialize_result_when_agent_info_is_missing() {
    let mut init = json!({
        "protocolVersion": 1,
        "agentCapabilities": { "loadSession": true }
    });
    enhance_initialize_result(&mut init);
    assert_eq!(init.pointer("/agentInfo/name").and_then(Value::as_str), Some("cursor-agent"));

    let mut existing = json!({
        "protocolVersion": 1,
        "agentInfo": { "name": "cursor-custom", "version": "1.0" }
    });
    enhance_initialize_result(&mut existing);
    assert_eq!(existing.pointer("/agentInfo/name").and_then(Value::as_str), Some("cursor-custom"));
}

#[tokio::test]
#[ignore = "requires a locally installed `cursor-agent` CLI"]
async fn live_cursor_cli_auth_status() {
    let spec = crate::provider::builtin_spec("cursor").expect("cursor built-in provider");
    assert_eq!(spec.driver, crate::provider::Driver::Cursor);
    let cwd = std::env::current_dir().unwrap();
    let status = auth_status(&spec, &cwd).await.expect("live cursor auth_status");
    assert_eq!(status.provider, "cursor");
    assert!(status.version.is_some(), "expected cursor-agent version: {status:?}");
    assert!(status.can_logout);
    assert!(status.methods.iter().any(|m| m.id == "cursor_login"));
}
