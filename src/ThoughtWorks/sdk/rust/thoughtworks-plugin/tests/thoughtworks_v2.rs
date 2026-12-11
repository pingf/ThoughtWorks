use openidea_plugin::mock::MockHost;
use openidea_plugin::{Error, NewTask, thoughtworks};

#[test]
fn thoughtworks_v2_engine_info_and_capabilities_work_under_mock_host() {
    {
        let _host = MockHost::install().with_capabilities(&["agents", "sidecar:agent"]);
        let info = thoughtworks::engine_info();
        assert_eq!(info.engine_version, "2.0.0");
        assert_eq!(info.openidea_compat_version, "1.23.0");
        assert_eq!(info.ecosystem, "thoughtworks");

        assert!(thoughtworks::has_capability("agents"));
        assert!(thoughtworks::has_capability("sidecar:agent"));
        assert!(!thoughtworks::has_capability("sidecar:other"));
        assert_eq!(thoughtworks::sidecar_call("agent", "ping", "{}"), Ok("null".into()));

        let fork_id = thoughtworks::fork_agent_session("claude", "sess-1", "/repo").unwrap();
        assert!(fork_id.starts_with("mock-agent-task-"));

        let task_id = thoughtworks::start_agent_task(&NewTask {
            provider: "claude".into(),
            prompt: "Inspect workspace".into(),
            fork: None,
        })
        .unwrap();
        assert!(task_id.starts_with("mock-agent-task-"));
    }

    {
        let _host = MockHost::install().with_capabilities(&[]);
        assert!(!thoughtworks::has_capability("agents"));
        assert_eq!(
            thoughtworks::fork_agent_session("claude", "sess-1", "/repo"),
            Err(Error::Denied("agents".into()))
        );
        assert_eq!(
            thoughtworks::sidecar_call("agent", "ping", "{}"),
            Err(Error::Denied("sidecar:agent".into()))
        );
    }
}
