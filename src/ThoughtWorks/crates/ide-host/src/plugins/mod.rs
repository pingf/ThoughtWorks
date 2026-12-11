//! Host adapter and `#[command]` entry points for the `ide-host-plugins` crate.

pub use ide_host_plugins::*;
pub use workspace::HostWorkspace;

pub mod commands;
pub mod commit;
pub mod index_ops;
pub mod remote_host;
pub mod run_targets;
pub mod search;
pub mod views;
mod workspace;

use crate::Host;
use ide_core::IdeResult;

impl PluginTerminalHost for Host {
    fn contains_terminal(&self, id: ide_core::TerminalId) -> bool {
        self.terminals.contains(id)
    }

    fn kill_terminal(&self, id: ide_core::TerminalId) -> IdeResult<()> {
        self.terminals.kill(id)
    }

    fn write_terminal(&self, id: ide_core::TerminalId, data: &str) -> IdeResult<()> {
        self.terminals.write(id, data)
    }

    fn spawn_terminal_program(
        &self,
        window: &str,
        options: ide_terminal::TerminalOptions,
        output: Emit<String>,
        completion: Option<ide_terminal::TerminalExitHook>,
    ) -> IdeResult<ide_terminal::TerminalInfo> {
        self.terminals.spawn_program(
            options,
            (self.terminal_key(window), self.owner_window(window).to_owned()),
            self.window_sink(window),
            Box::new(move |data| output(data)),
            completion,
        )
    }
}

impl PluginRunHost for Host {
    fn running_run_pid(&self, run: ide_core::RunId, config_id: &str) -> Option<u32> {
        crate::ops::run::run_list(self)
            .into_iter()
            .find(|r| r.id == run && r.config_id == config_id)
            .filter(|r| r.running)
            .and_then(|r| r.pid)
    }
}

#[cfg(test)]
mod host_tests {
    use super::*;
    use ide_core::{CancellationToken, TextEdit, ipc_path::to_ipc};
    use ide_host_plugins::ide_plugin::{HostError, Invocation, RevisionComparison};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    struct SimpleWorkspace(PathBuf);

    impl PluginWorkspace for SimpleWorkspace {
        fn projects(&self) -> Vec<PathBuf> {
            vec![self.0.clone()]
        }
        fn buffer_text(&self, _: &Path) -> Option<String> {
            None
        }
        fn document(&self, _: &Path) -> Option<(u64, String)> {
            None
        }
        fn apply_edits(&self, _: &Path, _: u64, _: &[TextEdit], _: bool) -> Result<u64, HostError> {
            Err(HostError::Stale)
        }
        fn trusted(&self, _: &Path) -> bool {
            true
        }
        fn project_of(&self, client: &str) -> Option<PathBuf> {
            (client == "main").then(|| self.0.clone())
        }
        fn publish_diagnostics(&self, _: &str, _: &Path, _: Vec<ide_core::Diagnostic>) -> Result<(), HostError> {
            Ok(())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn host_shutdown_discards_queued_filesystem_batches() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap().join("project");
        std::fs::create_dir(&root).unwrap();
        let backend = crate::Host::new(crate::HostConfig {
            config_dir: tmp.path().join("config"),
            data_dir: tmp.path().join("data"),
            local_data_dir: tmp.path().join("data"),
            languages: Arc::new(ide_language::LanguageRegistry::load(None).unwrap()),
            syntax: Arc::default(),
            sink_for: Box::new(|_| Arc::new(ide_core::NullSink)),
            owner: |window| window,
            runtime: tokio::runtime::Handle::current(),
            project_environment: false,
        });
        backend.open_project("main", &root).unwrap();
        let active = backend.project("main").unwrap().files_events_active.clone();
        let plugins =
            PluginHost::new(tmp.path().join("plugins"), Arc::new(|_: Option<&str>, _| {}), Default::default()).unwrap();
        plugins.set_workspace(Some(Arc::new(SimpleWorkspace(root.clone()))));
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ide-plugin/tests/fixtures/files-events");
        plugins.install_from_dir(&fixture, &Consent::all()).unwrap();
        let batch = ide_vfs::FsBatch { created: vec![root.join("new.rs")], ..Default::default() };
        plugins.post_files_changed("main", &root, &active, &batch);
        assert!(plugins.has_queued_events());
        backend.shutdown().await;
        plugins.flush_events();
        assert_eq!(plugins.instances(), 0, "host shutdown must discard queued filesystem batches");
        plugins.post_files_changed("main", &root, &active, &batch);
        assert!(!plugins.has_queued_events(), "a retained watcher cannot post after host shutdown");
    }

    fn git(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git").current_dir(root).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn git_comparison_opens_in_the_invoking_window() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        std::fs::create_dir(&root).unwrap();
        ide_vcs::init(&root).unwrap();
        for subject in ["first", "second"] {
            git(
                &root,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    subject,
                ],
            );
        }
        let left = git(&root, &["rev-parse", "HEAD~1"]);
        let right = git(&root, &["rev-parse", "HEAD"]);
        let host = Arc::new(crate::Host::new(crate::HostConfig::for_test(temp.path())));
        host.trust.decide(&root, true, false).unwrap();
        let project = host.open_project("main", &root).unwrap();
        project.refresh_repositories();
        let (tx, rx) = std::sync::mpsc::channel();
        let plugins = PluginHost::new(
            temp.path().join("plugins"),
            Arc::new(move |client: Option<&str>, event| {
                if let PluginEvent::WindowRequest { request_id, request, .. } = event {
                    tx.send((client.map(str::to_owned), request_id, request)).unwrap();
                }
            }),
            ide_host_plugins::ide_plugin::Limits::default(),
        )
        .unwrap();
        plugins.set_workspace(Some(Arc::new(HostWorkspace(Arc::downgrade(&host)))));
        let canonical_root = to_ipc(project.repos().primary().unwrap().root());
        let invocation = Invocation {
            client: Some("main".into()),
            workspace_root: Some(project.root.clone()),
            ..Default::default()
        };
        let comparison = RevisionComparison {
            repository: to_ipc(&root.join(".")),
            left: left.to_ascii_uppercase(),
            right: right.clone(),
            left_label: Some("Base".into()),
            right_label: None,
        };
        for answer in [CommandAnswer::Value(None), CommandAnswer::Failed("compare tool unavailable".into())] {
            std::thread::scope(|scope| {
                let request = comparison.clone();
                let plugins = &plugins;
                let root = &root;
                let invocation = &invocation;
                let result = scope.spawn(move || {
                    plugins.test_open_git_comparison(
                        root,
                        invocation,
                        request,
                        &CancellationToken::new(),
                        Duration::from_secs(10),
                    )
                });
                let (client, id, request) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
                assert_eq!(client.as_deref(), Some("main"));
                assert_eq!(
                    request,
                    WindowRequest::RevisionComparison {
                        comparison: RevisionComparison {
                            repository: canonical_root.clone(),
                            left: left.clone(),
                            ..comparison.clone()
                        },
                        project: to_ipc(&project.root),
                    },
                );
                assert!(!result.is_finished());
                assert!(!plugins.answer_command("other", &id, CommandAnswer::Value(None)));
                let expected = match &answer {
                    CommandAnswer::Failed(error) => Err(HostError::Failed(error.clone())),
                    _ => Ok(()),
                };
                assert!(plugins.answer_command("main", &id, answer));
                assert_eq!(result.join().unwrap(), expected);
            });
        }
        // The window has switched projects since the plugin was invoked.
        let stale_invocation = Invocation { workspace_root: Some(temp.path().join("previous")), ..invocation.clone() };
        assert!(matches!(
            plugins.test_open_git_comparison(
                &root,
                &stale_invocation,
                comparison.clone(),
                &CancellationToken::new(),
                Duration::ZERO,
            ),
            Err(HostError::Cancelled)
        ));
        assert!(rx.try_recv().is_err());
        // Closing the project ends a request the window has not answered yet.
        std::thread::scope(|scope| {
            let (plugins, root, invocation, comparison) = (&plugins, &root, &invocation, &comparison);
            let waiting = scope.spawn(move || {
                plugins.test_open_git_comparison(
                    root,
                    invocation,
                    comparison.clone(),
                    &CancellationToken::new(),
                    Duration::from_secs(30),
                )
            });
            let (_, id, _) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            host.close_project("main");
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !waiting.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(waiting.is_finished());
            assert_eq!(waiting.join().unwrap(), Err(HostError::Cancelled));
            assert!(!plugins.answer_command("main", &id, CommandAnswer::Value(None)));
        });
        assert!(matches!(
            plugins.test_open_git_comparison(&root, &invocation, comparison, &CancellationToken::new(), Duration::ZERO),
            Err(HostError::NotFound(_))
        ));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn git_comparison_repositories_follow_the_invoking_window_for_a_shared_member() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let member = temp.path().join("member");
        let host = Arc::new(crate::Host::new(crate::HostConfig::for_test(temp.path())));
        for root in [&project, &member] {
            std::fs::create_dir(root).unwrap();
            ide_vcs::init(root).unwrap();
            host.trust.decide(root, true, false).unwrap();
        }
        host.open_project("group", &project).unwrap();
        crate::ops::project::attach_workspace(&host, "group", &member).unwrap();
        host.open_project("direct", &member).unwrap();
        let workspace = HostWorkspace(Arc::downgrade(&host));
        let (_, group, _) = workspace.git_comparison_project("group").unwrap();
        let (_, direct, _) = workspace.git_comparison_project("direct").unwrap();
        assert!(group.at_root(&project).is_some());
        assert!(group.at_root(&member).is_some());
        assert!(direct.at_root(&member).is_some());
        assert!(direct.at_root(&project).is_none());
        host.close_project("direct");
        assert!(matches!(workspace.git_comparison_project("direct"), Err(HostError::NotFound(_))));
    }
}
