//! Git context menu invocations and native revision comparisons for plugins.

use super::api::PluginApi;
use super::ui_points::{GIT_BRANCH_CONTEXT_MENU, GIT_BRANCHES_POPUP_MENU, MENUS};
use super::{PluginHost, WindowRequest};
use ide_core::{CancellationToken, IdeError, IdeResult, ipc_path::to_ipc};
use ide_plugin::{GitActionBranch, GitActionContext, HostError, Invocation, RevisionComparison};
use ide_vcs::{Repo, Repos};
use std::{collections::HashSet, path::Path, time::Duration};

fn repository<'a>(repos: &'a Repos, path: &str) -> Option<&'a Repo> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return None;
    }
    repos.at_root(path).filter(|repo| !repo.is_stale()).map(AsRef::as_ref)
}

fn valid_branch(branch: &GitActionBranch) -> bool {
    let namespace = if branch.remote { "refs/remotes/" } else { "refs/heads/" };
    !branch.name.is_empty()
        && branch.full_ref.len() <= 4096
        && branch.full_ref.strip_prefix(namespace) == Some(branch.name.as_str())
        && ide_vcs::is_valid_reference_name(&branch.full_ref)
}

fn validated_context(mut context: GitActionContext, repos: &Repos) -> IdeResult<GitActionContext> {
    if context.repositories.is_empty() || context.branch.as_ref().is_some_and(|branch| !valid_branch(branch)) {
        return Err(IdeError::invalid("invalid Git menu context"));
    }
    let mut seen = HashSet::new();
    let mut repositories = Vec::with_capacity(context.repositories.len());
    for path in &context.repositories {
        let repo =
            repository(repos, path).ok_or_else(|| IdeError::not_found("Git repository is outside this project"))?;
        let root = to_ipc(repo.root());
        if seen.insert(root.clone()) {
            repositories.push(root);
        }
    }
    context.repositories = repositories;
    Ok(context)
}

impl PluginHost {
    pub fn run_git_command(
        &self,
        plugin: &str,
        command: &str,
        mut invocation: Invocation,
        context: GitActionContext,
        repos: &Repos,
    ) -> IdeResult<Option<String>> {
        let menu = if context.branch.is_some() { GIT_BRANCH_CONTEXT_MENU } else { GIT_BRANCHES_POPUP_MENU };
        let key = format!("{menu}/{command}");
        if !self.ui.items(MENUS, Some(plugin)).iter().any(|item| item.key == key) {
            return Err(IdeError::not_found("the plugin does not declare this Git menu command"));
        }
        invocation.git_action = Some(validated_context(context, repos)?);
        self.run_command(plugin, command, None, invocation)
    }
}

fn validated_comparison(mut comparison: RevisionComparison, repos: &Repos) -> Result<RevisionComparison, HostError> {
    for id in [&mut comparison.left, &mut comparison.right] {
        if !ide_vcs::is_full_commit_id(id) {
            return Err(HostError::Invalid("expected full Git commit object IDs".into()));
        }
        id.make_ascii_lowercase();
    }
    for label in [&comparison.left_label, &comparison.right_label].into_iter().flatten() {
        super::execution::label(label, 256)?;
    }
    let repo = repository(repos, &comparison.repository)
        .ok_or_else(|| HostError::NotFound("Git repository is outside this project".into()))?;
    for id in [&comparison.left, &comparison.right] {
        if !repo.contains_commit_id(id).map_err(|error| HostError::Failed(error.message))? {
            return Err(HostError::NotFound(format!("commit {id} is not in this repository")));
        }
    }
    comparison.repository = to_ipc(repo.root());
    Ok(comparison)
}

impl PluginApi {
    pub(super) fn open_git_comparison(
        &self,
        invocation: &Invocation,
        comparison: RevisionComparison,
        cancel: &CancellationToken,
        timeout: Duration,
    ) -> Result<(), HostError> {
        let workspace = self.shared.workspace().ok_or_else(|| HostError::NotFound("window project".into()))?;
        let client = invocation.client.as_deref().ok_or_else(|| HostError::NotFound("invoking window".into()))?;
        let (root, repos, closed) = workspace.git_comparison_project(client)?;
        // The window has opened another project since the plugin was invoked.
        if invocation.workspace_root.as_deref() != Some(&root) {
            return Err(HostError::Cancelled);
        }
        let comparison = validated_comparison(comparison, &repos)?;
        let request = WindowRequest::RevisionComparison { comparison, project: to_ipc(&root) };
        self.window_request_until(client, request, cancel, timeout, || {
            closed.is_cancelled() || workspace.project_of(client).as_deref() != Some(&root)
        })
        .map(|_| ())
    }
}

impl PluginHost {
    #[doc(hidden)]
    pub fn test_open_git_comparison(
        &self,
        root: &Path,
        invocation: &Invocation,
        comparison: RevisionComparison,
        cancel: &CancellationToken,
        timeout: Duration,
    ) -> Result<(), HostError> {
        let manifest = ide_extension::Manifest::parse(
            "id = \"test\"\nname = \"Test\"\nversion = \"1.0.0\"\nengines.openidea = \"^1.21\"\n",
        )
        .unwrap();
        let api =
            PluginApi { pkg: ide_extension::Package::new(manifest, root.to_path_buf()), shared: self.shared.clone() };
        api.open_git_comparison(invocation, comparison, cancel, timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_action_context_keeps_the_full_ref_and_known_roots() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        ide_vcs::init(project.path()).unwrap();
        ide_vcs::init(outside.path()).unwrap();
        let repos = Repos::discover(project.path(), &|_| false).unwrap();
        let root = to_ipc(repos.primary().unwrap().root());
        let mut context = GitActionContext {
            repositories: vec![root.clone(), root.clone()],
            branch: Some(GitActionBranch {
                name: "origin/release".into(),
                full_ref: "refs/remotes/origin/release".into(),
                remote: true,
            }),
        };
        let checked = validated_context(context.clone(), &repos).unwrap();
        assert_eq!(checked.repositories, [root]);
        assert_eq!(checked.branch, context.branch);
        context.branch.as_mut().unwrap().full_ref = "refs/heads/origin/release".into();
        assert!(validated_context(context, &repos).is_err());
        let other = GitActionContext { repositories: vec![to_ipc(outside.path())], branch: None };
        assert!(validated_context(other, &repos).is_err());
    }

    #[test]
    fn git_comparisons_reject_refs_and_missing_objects() {
        let project = tempfile::tempdir().unwrap();
        ide_vcs::init(project.path()).unwrap();
        let repos = Repos::discover(project.path(), &|_| false).unwrap();
        let mut comparison = RevisionComparison {
            repository: to_ipc(repos.primary().unwrap().root()),
            left: "HEAD~1".into(),
            right: "b".repeat(40),
            left_label: None,
            right_label: None,
        };
        assert!(matches!(validated_comparison(comparison.clone(), &repos), Err(HostError::Invalid(_))));
        comparison.left = "a".repeat(40);
        assert!(matches!(validated_comparison(comparison, &repos), Err(HostError::NotFound(_))));
    }
}
