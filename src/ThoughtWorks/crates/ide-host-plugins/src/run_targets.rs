//! Project-owned registrations, retained across idle instance reclamation.
use super::api::{PluginApi, Shared};
use super::{PluginEvent, PluginHost};
use ide_core::{IdeError, IdeResult};
use ide_plugin::{HostError, PluginRunTarget};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredRunTarget {
    /// Opaque selector id, namespaced by the host.
    pub id: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub target: PluginRunTarget,
    pub prompt: bool,
}

pub(super) type Targets = std::collections::BTreeMap<(PathBuf, String), RegisteredRunTarget>;
fn selector(plugin: &str, id: &str) -> String {
    format!("plugin-target:{}:{plugin}{id}", plugin.len())
}
impl Shared {
    fn target_answer_file(&self, root: &Path, id: &str) -> PathBuf {
        let key = format!("{}\0{id}", root.display());
        self.data_dir.join(".run-target-answers").join(blake3::hash(key.as_bytes()).to_hex().as_str())
    }
    pub(super) fn withdraw_run_targets(&self, plugin: Option<&str>, root: Option<&Path>) {
        let mut targets = self.run_targets.lock();
        let before = targets.len();
        targets.retain(|(r, _), t| !(plugin.is_none_or(|p| p == t.plugin_id) && root.is_none_or(|path| path == r)));
        if before != targets.len() {
            drop(targets);
            self.sink.emit(None, PluginEvent::RunTargetsChanged);
        }
    }
}
impl PluginApi {
    pub(super) fn register_target(
        &self,
        root: &Path,
        target: PluginRunTarget,
        generation: Option<u64>,
    ) -> Result<(), HostError> {
        ide_remote::plugin_target::validate(&target).map_err(|e| HostError::Invalid(e.to_string()))?;
        let workspace = self.shared.workspace().ok_or(HostError::Cancelled)?;
        if !workspace.projects().iter().any(|r| r == root) {
            return Err(HostError::NotFound("project is not open".into()));
        }
        if !workspace.trusted(root) {
            return Err(HostError::Denied("project is not trusted".into()));
        }
        if let Some(expected) = generation {
            let current = self.shared.project_generation(root)?;
            if expected < current {
                return Err(HostError::Stale);
            }
        }
        self.approved_program_in_project(&target.program, Some(root))?;
        let blocked = self.shared.prompts_blocked.lock();
        if blocked.contains(self.pkg.id()) {
            return Err(HostError::Cancelled);
        }
        let id = selector(self.pkg.id(), &target.id);
        let mut targets = self.shared.run_targets.lock();
        if !targets.contains_key(&(root.into(), id.clone()))
            && targets.iter().filter(|((r, _), t)| r == root && t.plugin_id == self.pkg.id()).count() >= 32
        {
            return Err(HostError::Invalid("at most 32 targets per plugin and project".into()));
        }
        let prompt = !self.shared.target_answer_file(root, &id).exists();
        targets.insert(
            (root.into(), id.clone()),
            RegisteredRunTarget {
                id,
                plugin_id: self.pkg.id().into(),
                plugin_name: self.pkg.manifest.name.clone(),
                target,
                prompt,
            },
        );
        drop(targets);
        drop(blocked);
        self.shared.sink.emit(None, PluginEvent::RunTargetsChanged);
        Ok(())
    }
    pub(super) fn unregister_target(&self, root: &Path, id: &str) {
        if self.shared.run_targets.lock().remove(&(root.into(), selector(self.pkg.id(), id))).is_some() {
            self.shared.sink.emit(None, PluginEvent::RunTargetsChanged);
        }
    }
}
impl PluginHost {
    /// Drops registrations when their project closes or loses trust.
    pub fn withdraw_project_run_targets(&self, root: &Path) {
        self.shared.withdraw_run_targets(None, Some(root));
    }
    pub fn run_targets(&self, root: &Path) -> Vec<RegisteredRunTarget> {
        self.shared.run_targets.lock().iter().filter(|((r, _), _)| r == root).map(|(_, t)| t.clone()).collect()
    }
    /// Prepares a user launch, including the optional plugin validation gate.
    pub fn prepare_run_target_launch(
        &self,
        root: &Path,
        id: &str,
        config: &ide_run::RunConfig,
        operation: ide_plugin::RunTargetOperation,
        cancel: &ide_core::CancellationToken,
    ) -> IdeResult<ide_run::RunConfig> {
        if !self.shared.workspace().is_some_and(|w| w.trusted(root)) {
            return Err(IdeError::new(ide_core::error::ErrorKind::PermissionDenied, "project is not trusted"));
        }
        let target = self
            .shared
            .run_targets
            .lock()
            .get(&(root.into(), id.into()))
            .cloned()
            .ok_or_else(|| IdeError::not_found("plugin run target is no longer available"))?;
        let program = self.program_for_project(&target.plugin_id, &target.target.program, Some(root))?;
        let wrapped = ide_remote::plugin_target::prepare(root, &target.target, &program, config)?;
        if self.get(&target.plugin_id)?.meta.lock().has_run_target_validation {
            if cancel.is_cancelled() {
                return Err(IdeError::cancelled());
            }
            let info = ide_plugin::RunTargetLaunch {
                operation,
                program: ide_run::wrap::program_name(&config.command),
                cwd: wrapped.cwd.as_ref().unwrap().to_string_lossy().into_owned(),
            };
            let project_root = root.to_path_buf();
            let invocation =
                ide_plugin::Invocation { workspace_root: Some(project_root.clone()), ..Default::default() };
            let (target_id, timeout) = (target.target.id.clone(), self.limits.timeout);
            let result = self.code_call_with_budget(
                &target.plugin_id,
                invocation,
                "validating the run target",
                Some(cancel),
                Some(timeout),
                move |rt, _| {
                    rt.validate_run_target(
                        project_root.to_string_lossy().into_owned(),
                        target_id.clone(),
                        info.clone(),
                        timeout,
                    )
                },
            );
            match result {
                Ok(Ok(())) => {}
                Ok(Err(message)) => return Err(IdeError::invalid(format!("{}: {message}", target.plugin_name))),
                Err(error) if error.kind == ide_core::error::ErrorKind::Cancelled => return Err(error),
                Err(error) => return Err(IdeError::unavailable(format!("{}: {error}", target.plugin_name))),
            }
            if cancel.is_cancelled() {
                return Err(IdeError::cancelled());
            }
            self.program_for_project(&target.plugin_id, &target.target.program, Some(root))?;
        }
        Ok(wrapped)
    }

    /// Records the user's answer for a plugin run target prompt; `apply_settings` runs only when
    /// `use_target` is true and no prior answer exists.
    pub fn answer_run_target(
        &self,
        root: &Path,
        id: &str,
        use_target: bool,
        apply_settings: impl FnOnce() -> IdeResult<()>,
    ) -> IdeResult<()> {
        let mut targets = self.shared.run_targets.lock();
        let target = targets
            .get_mut(&(root.to_path_buf(), id.into()))
            .ok_or_else(|| IdeError::not_found("plugin run target is no longer available"))?;
        let file = self.shared.target_answer_file(root, id);
        if file.exists() {
            target.prompt = false;
            return Ok(());
        }
        if use_target {
            self.program_for_project(&target.plugin_id, &target.target.program, Some(root))?;
            apply_settings()?;
        }
        std::fs::create_dir_all(file.parent().unwrap())?;
        std::fs::write(file, if use_target { "use" } else { "not-now" })?;
        target.prompt = false;
        drop(targets);
        self.shared.sink.emit(None, PluginEvent::RunTargetsChanged);
        Ok(())
    }
}
