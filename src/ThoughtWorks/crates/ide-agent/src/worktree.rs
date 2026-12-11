//! Task worktrees and the changes made in them.

use crate::model::{AgentChange, AgentChanges, AgentCommit};
use ide_core::{IdeError, IdeResult, IpcPath};
use ide_vcs::{ChangeKind, LogQuery, Repo};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, UNIX_EPOCH};

/// Serializes slug selection and `git worktree add` per canonical repository root so concurrent
/// parallel task launches never collide on branch/directory names or `.git/config.lock`.
static WORKTREE_REPO_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn repo_worktree_lock(canon_repo: &Path) -> Arc<Mutex<()>> {
    WORKTREE_REPO_LOCKS.lock().entry(canon_repo.to_path_buf()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
}

pub(crate) struct Created {
    #[cfg_attr(not(test), allow(dead_code))]
    pub path: PathBuf,
    pub cwd: PathBuf,
    pub branch: String,
    pub base: String,
    pub base_commit: String,
}

const OWNERSHIP_MARKER: &str = "openidea-worktree.json";
const OWNERSHIP_TAG: &str = "openidea-agent";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorktreeOwnership {
    owner: String,
    task_id: String,
    worktree_root: PathBuf,
    repo_root: PathBuf,
}

/// Returns the canonical root of the Git repository containing `project_root`, if any.
pub fn canonical_repo_root(project_root: &Path) -> IdeResult<Option<PathBuf>> {
    match Repo::discover(project_root)? {
        Some(repo) => Ok(Some(dunce::canonicalize(repo.root())?)),
        None => Ok(None),
    }
}

/// The repository of `path`, free to execute: the host runs every agent command that
/// reaches a repository only in a trusted project.
fn discover(path: &Path) -> IdeResult<Option<Repo>> {
    let repo = Repo::discover(path)?;
    if let Some(repo) = &repo {
        repo.set_execution_allowed(true);
    }
    Ok(repo)
}

/// The repositories of a project with nested ones (an own `.git` under the project root, not a
/// submodule), with the folder their files are named from: the root of the repository holding
/// `cwd`, else `cwd`. `None` when only the repository holding `cwd` (if any) is there.
/// Repositories in folders the outer one ignores are left out, as their files are.
fn nested_repos(cwd: &Path) -> IdeResult<Option<(PathBuf, Vec<Repo>)>> {
    let Ok(cwd) = dunce::canonicalize(cwd) else { return Ok(None) };
    let found = ide_vcs::Repos::discover_unignored(&cwd, &|_| false)?;
    if found.all().iter().all(|r| cwd.starts_with(r.root())) {
        return Ok(None);
    }
    let base = found.all().iter().map(|r| r.root()).filter(|r| cwd.starts_with(r)).max().unwrap_or(&cwd).to_path_buf();
    let mut repos = Vec::new();
    for r in found.all() {
        repos.extend(discover(r.root())?);
    }
    Ok(Some((base, repos)))
}

/// Whether the project at `cwd` holds repositories nested in it: its changes are each one's.
pub(crate) fn spans_repos(cwd: &Path) -> bool {
    nested_repos(cwd).is_ok_and(|r| r.is_some())
}

/// The repositories a turn's files are in, and the folder those files are named from.
struct TurnRepos {
    base: PathBuf,
    repos: Vec<Repo>,
    /// The project holds nested repositories: each one's `HEAD` is recorded on its own.
    nested: bool,
}

impl TurnRepos {
    fn of(cwd: &Path) -> IdeResult<Option<Self>> {
        if let Some((base, repos)) = nested_repos(cwd)? {
            return Ok(Some(Self { base, repos, nested: true }));
        }
        Ok(discover(cwd)?.map(|repo| Self { base: repo.root().to_path_buf(), repos: vec![repo], nested: false }))
    }

    /// The innermost repository holding `path`.
    fn owner(&self, path: &Path) -> Option<&Repo> {
        owning_repo(&self.repos, path)
    }

    /// `repo`'s `HEAD` as the turn `start` began.
    fn head_then<'a>(&self, start: &'a TurnStart, repo: &Repo) -> Option<&'a str> {
        if self.nested { start.heads.get(&root_key(repo.root())) } else { start.head.as_ref() }.map(String::as_str)
    }
}

fn root_key(root: &Path) -> String {
    root.to_string_lossy().into_owned()
}

fn owning_repo<'a>(repos: &'a [Repo], path: &Path) -> Option<&'a Repo> {
    repos.iter().filter(|r| path.starts_with(r.root())).max_by_key(|r| r.root().as_os_str().len())
}

/// `path` as a task in `base` names it, if it is not in a repository nested below `repo` (that
/// one lists it itself; to `repo` its folder is untracked).
fn nested_rel(base: &Path, repo: &Repo, roots: &[PathBuf], path: &Path) -> Option<String> {
    let rel = path.strip_prefix(base).ok()?;
    if path.is_dir()
        || roots.iter().any(|n| n.as_path() != repo.root() && n.starts_with(repo.root()) && path.starts_with(n))
    {
        return None;
    }
    Some(rel.to_string_lossy().replace('\\', "/"))
}

/// The uncommitted changes in every repository of the project, against each one's `HEAD`.
fn nested_changes(base: &Path, repos: &[Repo], touched: Option<&BTreeSet<String>>) -> IdeResult<Vec<AgentChange>> {
    let roots: Vec<PathBuf> = repos.iter().map(|r| r.root().to_path_buf()).collect();
    // Match deletions too: find the owner by path components, not by opening the file.
    // Display paths use slash separators and lossy Unicode (see nested_rel). If a checkout's
    // name cannot round-trip from that representation, keep the full-read fallback.
    let owners = touched
        .filter(|_| {
            roots.iter().all(|root| {
                root.strip_prefix(base).is_ok_and(|rel| base.join(rel.to_string_lossy().replace('\\', "/")) == *root)
            })
        })
        .map(|paths| {
            paths.iter().filter_map(|rel| owning_repo(repos, &base.join(rel)).map(Repo::root)).collect::<BTreeSet<_>>()
        });
    let mut out: Vec<AgentChange> = Vec::new();
    for repo in repos {
        if owners.as_ref().is_some_and(|owners| !owners.contains(repo.root())) {
            continue;
        }
        let listed = match repo.head()?.1 {
            Some(head) => changes(repo.root(), &head)?,
            None => {
                repo.status()?.into_iter().filter(|s| s.path.is_file()).map(|s| added(s.path, s.rel_path)).collect()
            }
        };
        for mut c in listed {
            let Some(rel) = nested_rel(base, repo, &roots, &c.path.0) else { continue };
            if out.iter().any(|o| o.path == c.path) {
                continue;
            }
            c.rel_path = rel;
            c.old_path = None;
            c.repo = Some(IpcPath(repo.root().to_path_buf()));
            out.push(c);
        }
    }
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(out)
}

fn repo_at(path: &Path) -> IdeResult<Repo> {
    discover(path)?.ok_or_else(|| IdeError::unavailable(format!("{} is not in a git repository", path.display())))
}

/// The current branch (or commit when detached) and its commit.
pub(crate) fn head_of(path: &Path) -> IdeResult<(String, String)> {
    let info = repo_at(path)?.branch_info()?;
    let commit = info.head_commit.ok_or_else(|| IdeError::unavailable("the repository has no commits yet"))?;
    Ok((info.head.unwrap_or_else(|| commit.clone()), commit))
}

/// `HEAD`'s commit in `cwd`, `None` outside a repository or before its first commit.
pub(crate) fn head_commit(cwd: &Path) -> IdeResult<Option<String>> {
    if spans_repos(cwd) {
        return Ok(Some("HEAD".to_owned()));
    }
    match discover(cwd)? {
        Some(repo) => Ok(repo.head()?.1),
        None => Ok(None),
    }
}

#[cfg(test)]
pub(crate) fn create(project_root: &Path, worktrees_dir: &Path, title: &str, base: Option<&str>) -> IdeResult<Created> {
    create_for_task(project_root, worktrees_dir, "", title, base)
}

/// Resolves `base` (or `HEAD` when absent) into `(base_label, commit_sha)`.
pub(crate) fn resolve_base(project_root: &Path, base: Option<&str>) -> IdeResult<(String, String)> {
    let repo = repo_at(project_root)?;
    match base.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => {
            let commit =
                repo.merge_base(b, b)?.ok_or_else(|| IdeError::not_found(format!("no branch or revision {b}")))?;
            Ok((b.to_owned(), commit))
        }
        None => head_of(project_root),
    }
}

pub(crate) struct CreateWorktreeOptions<'a> {
    pub task_id: &'a str,
    pub title: &'a str,
    pub slug_suffix: Option<&'a str>,
    pub base: Option<&'a str>,
    pub resolved_base: Option<(&'a str, &'a str)>,
}

/// `git worktree add -b agent/<slug> <dir>/<slug> <base>`.
/// Records an ownership marker in the linked worktree's private `git_dir` and preserves any
/// project-relative subdirectory inside `project_root` when `project_root` is below `repo.root()`.
pub(crate) fn create_for_task(
    project_root: &Path,
    worktrees_dir: &Path,
    task_id: &str,
    title: &str,
    base: Option<&str>,
) -> IdeResult<Created> {
    create_for_task_with_options(
        project_root,
        worktrees_dir,
        CreateWorktreeOptions { task_id, title, slug_suffix: None, base, resolved_base: None },
    )
}

pub(crate) fn create_for_task_with_options(
    project_root: &Path,
    worktrees_dir: &Path,
    opts: CreateWorktreeOptions<'_>,
) -> IdeResult<Created> {
    let repo = repo_at(project_root)?;
    let canon_repo = dunce::canonicalize(repo.root())?;
    let canon_proj = dunce::canonicalize(project_root)?;
    let rel_subdir = if canon_proj != canon_repo {
        canon_proj
            .strip_prefix(&canon_repo)
            .map_err(|_| {
                IdeError::invalid(format!(
                    "{} is outside git repository {}",
                    canon_proj.display(),
                    canon_repo.display()
                ))
            })?
            .to_path_buf()
    } else {
        PathBuf::new()
    };
    let (base, base_commit) = match opts.resolved_base {
        Some((b, c)) => (b.to_owned(), c.to_owned()),
        None => resolve_base(project_root, opts.base)?,
    };

    let repo_lock = repo_worktree_lock(&canon_repo);
    let _guard = repo_lock.lock();

    std::fs::create_dir_all(worktrees_dir).map_err(|e| IdeError::internal(e.to_string()))?;
    let branch_exists = |s: &str| {
        let r = format!("refs/heads/agent/{s}");
        repo.merge_base(&r, &r).ok().flatten().is_some()
    };
    let base_slug = slugify_with_suffix(opts.title, opts.slug_suffix);
    let slug = unique_slug(&base_slug, |s| worktrees_dir.join(s).exists() || branch_exists(s));
    let path = worktrees_dir.join(&slug);
    let branch = format!("agent/{slug}");
    repo.add_worktree(&path, &base_commit, Some(&branch))?;

    let canon_wt = match dunce::canonicalize(&path) {
        Ok(p) => p,
        Err(e) => {
            let _ = repo.remove_worktree(&path, false);
            return Err(e.into());
        }
    };
    let wt_repo = match repo_at(&canon_wt) {
        Ok(r) => r,
        Err(e) => {
            let _ = repo.remove_worktree(&path, false);
            return Err(e);
        }
    };
    let [git_dir, common_dir] = match wt_repo.metadata_dirs() {
        Ok(dirs) => dirs,
        Err(e) => {
            let _ = repo.remove_worktree(&path, false);
            return Err(e);
        }
    };
    if dunce::canonicalize(&git_dir).ok() == dunce::canonicalize(&common_dir).ok() {
        let _ = repo.remove_worktree(&path, false);
        return Err(IdeError::internal("linked worktree did not receive a separate git metadata directory"));
    }
    let marker = WorktreeOwnership {
        owner: OWNERSHIP_TAG.to_owned(),
        task_id: opts.task_id.to_owned(),
        worktree_root: canon_wt.clone(),
        repo_root: canon_repo,
    };
    if let Err(e) = serde_json::to_vec_pretty(&marker)
        .map_err(|e| IdeError::internal(e.to_string()))
        .and_then(|bytes| ide_vfs::write_atomic(&git_dir.join(OWNERSHIP_MARKER), &bytes))
    {
        let _ = repo.remove_worktree(&path, false);
        return Err(e);
    }

    if let Err(e) = repo.copy_worktree_config(&canon_wt) {
        tracing::warn!("copying .worktreeinclude into {}: {e}", canon_wt.display());
    }

    let raw_cwd = if rel_subdir.as_os_str().is_empty() { canon_wt.clone() } else { canon_wt.join(&rel_subdir) };
    if !raw_cwd.is_dir() {
        let _ = repo.remove_worktree(&path, false);
        return Err(IdeError::invalid(format!(
            "project folder {} does not exist in base revision {}",
            rel_subdir.display(),
            base
        )));
    }
    let canon_cwd = match verify_confined_worktree_subdir(&canon_wt, &raw_cwd) {
        Ok(c) => c,
        Err(e) => {
            let _ = repo.remove_worktree(&path, false);
            return Err(e);
        }
    };
    Ok(Created { path, cwd: canon_cwd, branch, base, base_commit })
}

/// Validates and opens an existing managed worktree under `worktrees_dir` so a new task can
/// reuse it. Rejects paths outside `worktrees_dir`, non-directories, non-linked repositories,
/// or worktrees belonging to a different Git repository than `project_root`. Preserves any
/// project-relative subdirectory inside `project_root` just like [`create_for_task`].
pub(crate) fn reuse_for_task(project_root: &Path, worktrees_dir: &Path, worktree_path: &Path) -> IdeResult<Created> {
    let canon_input = verify_confined_worktree_cwd(worktrees_dir, worktree_path)?;
    if !canon_input.is_dir() {
        return Err(IdeError::not_found(format!("worktree {} does not exist", worktree_path.display())));
    }
    let project_repo = repo_at(project_root)?;
    let wt_repo = repo_at(&canon_input)?;
    let [_, project_common] = project_repo.metadata_dirs()?;
    let [wt_git_dir, wt_common] = wt_repo.metadata_dirs()?;
    let canon_wt_git_dir = dunce::canonicalize(&wt_git_dir)?;
    let canon_wt_common = dunce::canonicalize(&wt_common)?;
    let canon_project_common = dunce::canonicalize(&project_common)?;
    if canon_wt_git_dir == canon_wt_common || canon_wt_common != canon_project_common {
        return Err(IdeError::invalid(format!(
            "worktree {} is not a linked worktree of this repository",
            worktree_path.display()
        )));
    }
    let canon_wt_root = dunce::canonicalize(wt_repo.root())?;
    let canon_wt_dir = dunce::canonicalize(worktrees_dir)?;
    if !canon_wt_root.starts_with(&canon_wt_dir)
        || canon_wt_root == canon_wt_dir
        || canon_wt_root.parent() != Some(canon_wt_dir.as_path())
    {
        return Err(IdeError::invalid("worktree root does not match managed worktrees directory"));
    }
    let canon_repo = dunce::canonicalize(project_repo.root())?;
    let canon_proj = dunce::canonicalize(project_root)?;
    let rel_subdir = if canon_proj != canon_repo {
        canon_proj
            .strip_prefix(&canon_repo)
            .map_err(|_| {
                IdeError::invalid(format!(
                    "{} is outside git repository {}",
                    canon_proj.display(),
                    canon_repo.display()
                ))
            })?
            .to_path_buf()
    } else {
        PathBuf::new()
    };
    let raw_cwd =
        if rel_subdir.as_os_str().is_empty() { canon_wt_root.clone() } else { canon_wt_root.join(&rel_subdir) };
    if !raw_cwd.is_dir() {
        return Err(IdeError::invalid(format!(
            "project folder {} does not exist in worktree {}",
            rel_subdir.display(),
            canon_wt_root.display()
        )));
    }
    let canon_cwd = verify_confined_worktree_subdir(&canon_wt_root, &raw_cwd)?;
    let (branch, base_commit) = head_of(&canon_cwd)?;
    Ok(Created { path: canon_wt_root, cwd: canon_cwd, branch: branch.clone(), base: branch, base_commit })
}

/// Checks out (or creates and checks out) `branch` in `cwd` using Smart checkout so uncommitted
/// edits are stashed and restored across the switch. Returns the resulting branch name, HEAD
/// commit (when available), and checkout outcome.
pub(crate) fn checkout_branch(
    cwd: &Path,
    branch: &str,
    create: bool,
) -> IdeResult<(String, Option<String>, ide_vcs::CheckoutOutcome)> {
    let name = branch.trim();
    if name.is_empty() {
        return Err(IdeError::invalid("branch name cannot be empty"));
    }
    let repo = repo_at(cwd)?;
    let options = ide_vcs::CheckoutOptions { mode: ide_vcs::CheckoutMode::Smart, ..Default::default() };
    let outcome = repo.checkout_with(name, create, &options)?;
    let (current, head_commit) = match head_of(cwd) {
        Ok((b, commit)) => (b, Some(commit)),
        Err(_) => (name.to_owned(), None),
    };
    Ok((current, head_commit, outcome))
}

fn verify_confined_worktree_subdir(canon_wt_root: &Path, target_cwd: &Path) -> IdeResult<PathBuf> {
    let canon_cwd = dunce::canonicalize(target_cwd)?;
    let real_wt = ide_core::real_path::resolve_real(canon_wt_root);
    let real_cwd = ide_core::real_path::resolve_real(target_cwd);
    if !canon_cwd.starts_with(canon_wt_root)
        || !real_cwd.starts_with(&real_wt)
        || ide_core::real_path::reaches_git_dir(&real_wt, &real_cwd)
    {
        return Err(IdeError::invalid(format!(
            "worktree working directory {} resolves outside worktree {}",
            target_cwd.display(),
            canon_wt_root.display()
        )));
    }
    Ok(canon_cwd)
}

/// Canonicalizes `cwd` of an existing `Isolation::Worktree` task and verifies that it still
/// resolves strictly inside its own worktree checkout root under `worktrees_dir` (preventing
/// symlink escapes on reused sessions/turns).
pub(crate) fn verify_confined_worktree_cwd(worktrees_dir: &Path, cwd: &Path) -> IdeResult<PathBuf> {
    let (wt_root, wt_base) = worktree_checkout_root(worktrees_dir, cwd);
    if !wt_root.starts_with(&wt_base) || wt_root == wt_base {
        return Err(IdeError::invalid(format!(
            "worktree working directory {} is outside managed worktrees directory {}",
            cwd.display(),
            worktrees_dir.display()
        )));
    }
    let canon_wt_root = dunce::canonicalize(&wt_root)?;
    let canon_wt_dir = dunce::canonicalize(worktrees_dir)?;
    if !canon_wt_root.starts_with(&canon_wt_dir)
        || canon_wt_root == canon_wt_dir
        || canon_wt_root.parent() != Some(canon_wt_dir.as_path())
    {
        return Err(IdeError::invalid("worktree checkout root escaped managed worktrees directory"));
    }
    verify_confined_worktree_subdir(&canon_wt_root, cwd)
}

/// Returns a canonical comparison key for the managed worktree checkout root containing `path`,
/// so two tasks pointing to different subdirs or path casings of the same worktree match.
pub(crate) fn shared_worktree_root(worktrees_dir: &Path, path: &Path) -> PathBuf {
    let (root, _) = worktree_checkout_root(worktrees_dir, path);
    let resolved = dunce::canonicalize(&root).unwrap_or(root);
    normalize_path_key(resolved)
}

pub(crate) fn normalize_path_key(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.to_string_lossy().replace('/', "\\").to_lowercase())
    }
    #[cfg(not(windows))]
    {
        path
    }
}

fn first_child_under(base: &Path, path: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(base)
        && let Some(first) = rel.components().next()
    {
        return Some(base.join(first));
    }
    #[cfg(windows)]
    {
        let base_comps: Vec<String> =
            base.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect();
        let path_comps: Vec<std::path::Component<'_>> = path.components().collect();
        if path_comps.len() > base_comps.len()
            && base_comps
                .iter()
                .zip(path_comps.iter())
                .all(|(a, b)| a == &b.as_os_str().to_string_lossy().to_lowercase())
        {
            return Some(base.join(path_comps[base_comps.len()]));
        }
    }
    None
}

pub(crate) fn worktree_checkout_root(worktrees_dir: &Path, path: &Path) -> (PathBuf, PathBuf) {
    if let Some(child) = first_child_under(worktrees_dir, path) {
        return (child, worktrees_dir.to_path_buf());
    }
    if let Ok(canon_wt_dir) = dunce::canonicalize(worktrees_dir) {
        if let Some(child) = first_child_under(&canon_wt_dir, path) {
            return (child, canon_wt_dir);
        }
        if let Ok(canon_path) = dunce::canonicalize(path)
            && let Some(child) = first_child_under(&canon_wt_dir, &canon_path)
        {
            return (child, canon_wt_dir);
        }
    }
    (path.to_path_buf(), worktrees_dir.to_path_buf())
}

/// `git worktree remove --force -- <path>`. When git no longer recognizes the
/// worktree (a pruned registration, a moved repository, a deleted `.git` file)
/// it fails with "is not a working tree". A folder under `worktrees_dir` is still
/// ours, so it is removed directly to keep the task deletable (a stale
/// registration prunes later); anything else keeps git's error.
pub(crate) fn remove(project_root: &Path, worktrees_dir: &Path, path: &Path) -> IdeResult<()> {
    let (target, wt_base) = worktree_checkout_root(worktrees_dir, path);
    let repo = repo_at(project_root)?;
    let err = match repo.remove_worktree(&target, true) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    if !target.exists() {
        return Ok(());
    }
    if !target.starts_with(&wt_base) || target == wt_base {
        return Err(err);
    }
    retrying(REMOVE_ATTEMPTS, REMOVE_PAUSE, || std::fs::remove_dir_all(&target))
        .map_err(|e| IdeError::internal(format!("{}: {e}", target.display())))
}

/// Safely removes an automation worktree ONLY after verifying its private `git_dir` ownership
/// marker (`openidea-worktree.json`) matches `task_id` and `worktrees_dir`.
///
/// - When `require_clean` is `true` (zero-diff GC): verifies `HEAD == base_commit` and both the
///   Git index (staged) and working tree (unstaged + untracked) are completely clean right before
///   running **non-forced** `git worktree remove` (`force = false`). Returns `Ok(false)` without
///   modifying disk if the worktree has any commits, staged changes, unstaged edits, or untracked
///   files.
/// - Never falls back to `remove_dir_all` on any ownership or Git error: any error keeps the
///   checkout intact.
pub(crate) fn remove_owned_automation_worktree(
    project_root: &Path,
    worktrees_dir: &Path,
    cwd: &Path,
    task_id: &str,
    base_commit: Option<&str>,
    require_clean: bool,
) -> IdeResult<bool> {
    if !cwd.exists() || !worktrees_dir.exists() {
        return Ok(false);
    }
    let canon_worktrees = dunce::canonicalize(worktrees_dir)?;
    let canon_cwd = dunce::canonicalize(cwd)?;
    if !canon_cwd.starts_with(&canon_worktrees) || canon_cwd == canon_worktrees {
        return Err(IdeError::invalid("refusing to clean worktree outside managed worktrees directory"));
    }
    let main_repo = repo_at(project_root)?;
    let wt_repo = repo_at(&canon_cwd)?;
    let canon_wt_root = dunce::canonicalize(wt_repo.root())?;
    if !canon_wt_root.starts_with(&canon_worktrees)
        || canon_wt_root == canon_worktrees
        || canon_wt_root.parent() != Some(canon_worktrees.as_path())
    {
        return Err(IdeError::invalid("worktree root does not match managed worktrees directory"));
    }
    let [git_dir, wt_common] = wt_repo.metadata_dirs()?;
    let [_, main_common] = main_repo.metadata_dirs()?;
    let canon_git_dir = dunce::canonicalize(&git_dir)?;
    let canon_wt_common = dunce::canonicalize(&wt_common)?;
    let canon_main_common = dunce::canonicalize(&main_common)?;
    if canon_git_dir == canon_wt_common || canon_wt_common != canon_main_common {
        return Err(IdeError::invalid("target checkout is not a linked worktree of this repository"));
    }
    let marker_bytes = std::fs::read(canon_git_dir.join(OWNERSHIP_MARKER))
        .map_err(|_| IdeError::invalid("refusing to remove worktree without ThoughtWorks ownership marker"))?;
    let marker: WorktreeOwnership = serde_json::from_slice(&marker_bytes)
        .map_err(|_| IdeError::invalid("corrupt ThoughtWorks worktree ownership marker"))?;
    let marker_root = dunce::canonicalize(&marker.worktree_root).unwrap_or(marker.worktree_root);
    if marker.owner != OWNERSHIP_TAG || marker.task_id != task_id || marker_root != canon_wt_root {
        return Err(IdeError::invalid("worktree ownership marker does not match task"));
    }

    if require_clean {
        let Some(base) = base_commit else {
            return Ok(false);
        };
        if wt_repo.head()?.1.as_deref() != Some(base) {
            return Ok(false);
        }
        // `status()` checks BOTH HEAD↔index (staged) and index↔worktree (unstaged + untracked).
        if !wt_repo.status()?.is_empty() {
            return Ok(false);
        }
        if !wt_repo.diff_with_worktree(base)?.is_empty() {
            return Ok(false);
        }
        main_repo.remove_worktree(&canon_wt_root, false)?;
        return Ok(true);
    }

    main_repo.remove_worktree(&canon_wt_root, true)?;
    Ok(true)
}

/// On Windows a folder can't be deleted while a process still has a file in it open
/// (os error 32): an agent's helper that outlived it, an antivirus scan, the search indexer.
/// Those let go within moments, so removing is retried for a few seconds.
const REMOVE_ATTEMPTS: u32 = 10;
const REMOVE_PAUSE: Duration = Duration::from_millis(300);

fn retrying(attempts: u32, pause: Duration, mut op: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    for _ in 1..attempts {
        match op() {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => std::thread::sleep(pause),
            _ => return Ok(()),
        }
    }
    match op() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Files under `cwd` that differ from `base` (untracked files included), with line counts.
/// Outside a repository there is nothing to compare against: no changes.
pub(crate) fn changes(cwd: &Path, base: &str) -> IdeResult<Vec<AgentChange>> {
    let Some(repo) = discover(cwd)? else { return Ok(Vec::new()) };
    let root = repo.root().to_path_buf();
    let stats: std::collections::HashMap<String, (u32, u32)> =
        repo.numstat_with_worktree(base)?.into_iter().map(|(p, a, r)| (p, (a, r))).collect();
    let stat = |rel: &str| stats.get(rel).copied().unwrap_or((0, 0));
    let mut out: Vec<AgentChange> = repo
        .diff_with_worktree(base)?
        .into_iter()
        .map(|f| {
            let (added, removed) = stat(&f.path);
            AgentChange {
                path: IpcPath(root.join(&f.path)),
                rel_path: f.path,
                kind: f.kind,
                added,
                removed,
                old_path: f.old_path,
                repo: None,
            }
        })
        .collect();
    let tracked: std::collections::HashSet<String> = out.iter().map(|c| c.rel_path.clone()).collect();
    for s in repo.status()? {
        if s.unstaged == Some(ChangeKind::Untracked) && !tracked.contains(&s.rel_path) {
            out.push(added(s.path, s.rel_path));
        }
    }
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(out)
}

/// Files renamed since `rev`, by their new repository-relative path: the old path, as a deletion
/// to roll back along with the rename.
pub(crate) fn rename_sources(cwd: &Path, rev: &str) -> IdeResult<BTreeMap<String, AgentChange>> {
    if spans_repos(cwd) {
        return Ok(BTreeMap::new());
    }
    let Some(repo) = discover(cwd)? else { return Ok(BTreeMap::new()) };
    let root = repo.root().to_path_buf();
    Ok(repo
        .diff_with_worktree(rev)?
        .into_iter()
        .filter_map(|f| {
            let old = f.old_path.filter(|old| *old != f.path)?;
            let source = AgentChange {
                path: IpcPath(root.join(&old)),
                rel_path: old,
                kind: ChangeKind::Deleted,
                added: 0,
                removed: 0,
                old_path: None,
                repo: None,
            };
            Some((f.path, source))
        })
        .collect())
}

fn added(path: IpcPath, rel_path: String) -> AgentChange {
    let added = std::fs::read_to_string(&*path).map_or(0, |t| t.lines().count() as u32);
    AgentChange { path, rel_path, kind: ChangeKind::Added, added, removed: 0, old_path: None, repo: None }
}

/// The commits from `base` (exclusive) to `head` (inclusive) in `cwd`, newest first, each
/// with the files it changed against its first parent and their line counts.
pub(crate) fn commits(cwd: &Path, base: &str, head: &str) -> IdeResult<Vec<AgentCommit>> {
    if base == head {
        return Ok(Vec::new());
    }
    let Some(repo) = discover(cwd)? else { return Ok(Vec::new()) };
    let root = repo.root().to_path_buf();
    let query = LogQuery { range: Some(format!("{base}..{head}")), ..LogQuery::default() };
    let mut out = Vec::new();
    for commit in repo.log(&query)? {
        let parent = commit.parents.first().cloned();
        // A root commit has no parent to count lines against; its files still show.
        let stats: std::collections::HashMap<String, (u32, u32)> = match &parent {
            Some(parent) => repo
                .diff_numstat(parent, &commit.id, &[])?
                .into_iter()
                .map(|s| (s.path, (s.added, s.removed)))
                .collect(),
            None => std::collections::HashMap::new(),
        };
        let mut files: Vec<AgentChange> = repo
            .commit_files(&commit.id)?
            .into_iter()
            .map(|f| {
                let (added, removed) = stats.get(&f.path).copied().unwrap_or((0, 0));
                AgentChange {
                    path: IpcPath(root.join(&f.path)),
                    rel_path: f.path,
                    kind: f.kind,
                    added,
                    removed,
                    old_path: f.old_path,
                    repo: None,
                }
            })
            .collect();
        files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        out.push(AgentCommit {
            id: commit.id,
            short_id: commit.short_id,
            summary: commit.summary,
            message: commit.message,
            time_ms: commit.time_ms,
            parent,
            files,
        });
    }
    Ok(out)
}

/// Whether two paths name one file (a case-insensitive disk resolving both spellings).
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The bytes of `path` (`Some(None)`: no file there), or `None` when it is there but can't be read.
fn existing(path: &Path) -> Option<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Some(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

fn crlf_to_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for (i, &b) in bytes.iter().enumerate() {
        if !(b == b'\r' && bytes.get(i + 1) == Some(&b'\n')) {
            out.push(b);
        }
    }
    out
}

/// Where a task works and what its changes are measured against.
pub(crate) enum TaskBase {
    /// A worktree of its own: everything since the commit it was created from, the agent's
    /// own commits included.
    Worktree { cwd: PathBuf, base: String },
    /// The project's checkout, where the user works and commits too. `start` is the commit it
    /// started from (`None` in a repository without commits, or an imported session).
    Local { cwd: PathBuf, start: Option<String> },
}

impl TaskBase {
    pub(crate) fn cwd(&self) -> &Path {
        match self {
            Self::Worktree { cwd, .. } | Self::Local { cwd, .. } => cwd,
        }
    }

    /// The files the task changed, less those changed before it started and untouched since.
    pub(crate) fn changes(
        &self,
        before: &BTreeMap<String, Stamp>,
        touched: Option<&BTreeSet<String>>,
    ) -> IdeResult<Vec<AgentChange>> {
        if touched.is_some_and(BTreeSet::is_empty) {
            return Ok(Vec::new());
        }
        Ok(made_by_task(self.read_changes(before, touched)?, touched))
    }

    fn read_changes(
        &self,
        before: &BTreeMap<String, Stamp>,
        touched: Option<&BTreeSet<String>>,
    ) -> IdeResult<Vec<AgentChange>> {
        let (cwd, start) = match self {
            Self::Worktree { cwd, base } => return Ok(without_untouched(changes(cwd, base)?, before)),
            Self::Local { cwd, start } => {
                if let Some((base, repos)) = nested_repos(cwd)? {
                    return Ok(without_untouched(nested_changes(&base, &repos, touched)?, before));
                }
                (cwd, start.as_deref())
            }
        };
        let Some(repo) = discover(cwd)? else { return Ok(Vec::new()) };
        // What is uncommitted, as the Commit tool window lists it: commits made since the task
        // started drop out.
        let head = repo.branch_info()?.head_commit;
        let listed = match &head {
            Some(head) => changes(cwd, head)?,
            None => {
                let mut all: Vec<AgentChange> = repo
                    .status()?
                    .into_iter()
                    .filter(|s| s.path.is_file())
                    .map(|s| added(s.path, s.rel_path))
                    .collect();
                all.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
                all
            }
        };
        let listed = without_untouched(listed, before);
        let Some(start) = start.filter(|s| head.as_deref() != Some(*s)) else { return Ok(listed) };
        // HEAD moved (a reset, a checkout, a pull): a file that is as it was when the task
        // started is the user's doing, not the task's. Git compares tracked files, with its
        // line-ending and other filters: the bytes on disk and in the commit differ under
        // `core.autocrlf`.
        let since_start: std::collections::HashSet<String> = repo
            .diff_with_worktree(start)?
            .into_iter()
            .flat_map(|f| [Some(f.path), f.old_path].into_iter().flatten())
            .collect();
        let untracked: std::collections::HashSet<String> = repo
            .status()?
            .into_iter()
            .filter(|s| s.unstaged == Some(ChangeKind::Untracked))
            .map(|s| s.rel_path)
            .collect();
        Ok(listed
            .into_iter()
            .filter(|c| {
                if before.contains_key(&c.rel_path) {
                    return true;
                }
                let Ok(Some(at_start)) = repo.file_bytes_at(&c.path.0, Some(start)) else { return true };
                if !untracked.contains(&c.rel_path) {
                    return since_start.contains(&c.rel_path);
                }
                // Untracked since (a mixed reset): git doesn't diff it, so compare the bytes,
                // CRLF on disk matching LF committed.
                !std::fs::read(&c.path.0).is_ok_and(|now| now == at_start || crlf_to_lf(&now) == at_start)
            })
            .collect())
    }

    /// The task's uncommitted changes and, for a worktree task, the commits made since it
    /// started (newest first). Both read the same `HEAD`, so a commit landing between the two
    /// reads cannot put a file in both lists.
    pub(crate) fn grouped_changes(&self, before: &BTreeMap<String, Stamp>) -> IdeResult<AgentChanges> {
        let cwd = self.cwd();
        if spans_repos(cwd) {
            return Ok(AgentChanges { uncommitted: self.changes(before, None)?, commits: Vec::new() });
        }
        let Some(repo) = discover(cwd)? else { return Ok(AgentChanges::default()) };
        let head = repo.head()?.1;
        let uncommitted = match &head {
            Some(head) => without_untouched(changes(cwd, head)?, before),
            None => {
                // No commits yet: every file is new, as in `changes` for a local task.
                let mut all: Vec<AgentChange> = repo
                    .status()?
                    .into_iter()
                    .filter(|s| s.path.is_file())
                    .map(|s| added(s.path, s.rel_path))
                    .collect();
                all.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
                without_untouched(all, before)
            }
        };
        let commits = match (self, &head) {
            (Self::Worktree { cwd, base }, Some(head)) => commits(cwd, base, head)?,
            _ => Vec::new(),
        };
        Ok(AgentChanges { uncommitted, commits })
    }

    /// The revision the task's changed files go back to on rollback, and are compared with:
    /// the commit the task started from, or the current `HEAD` once the user committed on top
    /// of it, so those commits stay. `None` while the repository has no commits.
    pub(crate) fn rev(&self) -> IdeResult<Option<String>> {
        let (cwd, start) = match self {
            Self::Worktree { base, .. } => return Ok(Some(base.clone())),
            // Each repository goes back to its own `HEAD`.
            Self::Local { cwd, .. } if spans_repos(cwd) => return Ok(Some("HEAD".to_owned())),
            Self::Local { cwd, start } => (cwd, start.as_deref()),
        };
        let Some(repo) = discover(cwd)? else { return Ok(None) };
        let head = repo.branch_info()?.head_commit;
        // A start commit git no longer knows (garbage-collected) can't be gone back to.
        let start = start.filter(|s| repo.merge_base(s, s).ok().flatten().is_some());
        Ok(match (start, head) {
            (Some(start), Some(head)) if start != head && repo.merge_base(start, &head)?.as_deref() != Some(start) => {
                Some(start.to_owned())
            }
            (start, head) => head.or_else(|| start.map(str::to_owned)),
        })
    }
}

/// One side of an Accept (the task's worktree or the checkout): where its files really are, and
/// git's own folders for it.
struct Confined {
    root: PathBuf,
    metadata: Vec<PathBuf>,
}

impl Confined {
    fn new(root: &Path, repo: Option<&Repo>) -> IdeResult<Self> {
        let metadata = match repo {
            Some(repo) => repo.metadata_dirs()?.iter().map(|d| ide_core::real_path::resolve_real(d)).collect(),
            None => Vec::new(),
        };
        Ok(Self { root: dunce::canonicalize(root)?, metadata })
    }

    /// Whether `rel` may be read or written here: it doesn't name git's metadata under any
    /// spelling (case, trailing dots or spaces, stream suffixes, short names), stays in the tree
    /// once links are followed, and isn't a link itself.
    fn allows(&self, rel: &str) -> bool {
        use ide_core::real_path::{names_git_dir, reaches_git_dir, resolve_real};
        let path = self.root.join(rel);
        if names_git_dir(Path::new(rel)) || path.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
            return false;
        }
        let real = resolve_real(&path);
        real.starts_with(&self.root)
            && !reaches_git_dir(&self.root, &real)
            && !self.metadata.iter().any(|dir| real.starts_with(dir))
    }
}

/// Ledger entry for one path actually written or deleted on disk by [`accept_with_ledger`].
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AppliedFileRecord {
    /// BLAKE3 hex digest of the bytes written at `rel` (`None` when `Accept` deleted `rel`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<String>,
    /// File name under `store_dir/{task_id}.applied/` holding the exact pre-accept bytes
    /// replaced by `Accept` (`None` when `rel` was absent before `Accept` ran).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_blob: Option<String>,
    /// Original spelling on a case-insensitive disk when `Accept` performed a case-only rename
    /// (`old` -> `rel`) in place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renamed_from_case: Option<String>,
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn digest_of(bytes: Option<&[u8]>) -> Option<String> {
    bytes.map(blake3_hex)
}

fn save_replaced_blob(applied_dir: Option<&Path>, prior: Option<&[u8]>) -> IdeResult<Option<String>> {
    let Some(bytes) = prior else { return Ok(None) };
    let name = blake3_hex(bytes);
    if let Some(dir) = applied_dir {
        let dest = dir.join(&name);
        if !dest.is_file() {
            std::fs::create_dir_all(dir)?;
            std::fs::write(&dest, bytes)?;
        }
    }
    Ok(Some(name))
}

/// Canonical local checkout root that [`accept`] writes into for `root`.
pub(crate) fn local_checkout_root(root: &Path) -> PathBuf {
    let raw = discover(root).ok().flatten().map_or_else(|| root.to_path_buf(), |r| r.root().to_path_buf());
    dunce::canonicalize(&raw).unwrap_or(raw)
}

fn prune_empty_parents(path: &Path, stop_at: &Path) {
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir == stop_at || !dir.starts_with(stop_at) {
            break;
        }
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        current = dir.parent();
    }
}

/// Copies the task's `changes` (against `base`) from the worktree `cwd` into the
/// local checkout `root`, uncommitted: the user reviews and commits them with the
/// VCS tools. Files the checkout changed itself are left alone and reported, so
/// accepting never destroys the user's own edits. Returns accepted and skipped paths.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn accept(
    root: &Path,
    cwd: &Path,
    base: &str,
    changes: &[AgentChange],
) -> IdeResult<crate::AgentAcceptOutcome> {
    Ok(accept_with_ledger(root, cwd, base, changes, None, &BTreeMap::new())?.0)
}

/// Like [`accept`], and also records **only** the repo-relative paths `Accept` actually modified,
/// created, deleted, or renamed on `local_root`, together with the exact bytes it replaced in
/// `applied_dir`, so [`unaccept`] restores those exact bytes (including CRLF line endings) and
/// never touches files `Accept` left alone.
pub(crate) fn accept_with_ledger(
    root: &Path,
    cwd: &Path,
    base: &str,
    changes: &[AgentChange],
    applied_dir: Option<&Path>,
    prev_applied: &BTreeMap<String, AppliedFileRecord>,
) -> IdeResult<(crate::AgentAcceptOutcome, BTreeMap<String, AppliedFileRecord>)> {
    let repo = repo_at(cwd)?;
    // Change paths are repository-relative, and the task's project may be a folder inside it.
    let local = discover(root)?;
    let local_root = local.as_ref().map_or_else(|| root.to_path_buf(), |r| r.root().to_path_buf());
    // Paths come from what the agent left in its worktree: neither side may lead into git's own
    // files or out through a link.
    let task_side = Confined::new(repo.root(), Some(&repo))?;
    let checkout_side = Confined::new(&local_root, local.as_ref())?;
    let copyable = |rel: &str| task_side.allows(rel) && checkout_side.allows(rel);
    let renamed_from: BTreeMap<String, String> =
        repo.diff_with_worktree(base)?.into_iter().filter_map(|f| Some((f.path, f.old_path?))).collect();
    type TargetBytes = (Option<Vec<u8>>, Option<Vec<u8>>);
    // Returns `Some((task_bytes, prior_local_bytes))` when `rel` may be updated, or `None` when
    // the checkout changed it itself.
    let target = |rel: &str| -> IdeResult<Option<TargetBytes>> {
        let in_task = repo.root().join(rel);
        let current = std::fs::read(&in_task).ok();
        // A file there that can't be read is the checkout's own: never written over.
        let Some(local_bytes) = existing(&local_root.join(rel)) else { return Ok(None) };
        if local_bytes == current {
            return Ok(Some((current, local_bytes)));
        }
        // Re-accepting the same task after a follow-up turn may update a path it wrote earlier.
        if prev_applied.get(rel).is_some_and(|rec| rec.written == digest_of(local_bytes.as_deref())) {
            return Ok(Some((current, local_bytes)));
        }
        let base_bytes = repo.file_bytes_at(&in_task, Some(base))?;
        // The checkout may hold the committed LF text with CRLF line ends (`core.autocrlf`).
        let unchanged = match (&local_bytes, &base_bytes) {
            (Some(now), Some(at_base)) => now == at_base || crlf_to_lf(now) == *at_base,
            (now, at_base) => now == at_base,
        };
        Ok(unchanged.then_some((current, local_bytes)))
    };
    let mut ledger: BTreeMap<String, AppliedFileRecord> = BTreeMap::new();
    // Puts `bytes` (`None`: nothing) at `rel` of the checkout. Only records `rel` in `ledger`
    // when the file on disk actually changed!
    let write = |ledger: &mut BTreeMap<String, AppliedFileRecord>,
                 rel: &str,
                 bytes: Option<Vec<u8>>,
                 prior: Option<Vec<u8>>|
     -> IdeResult<()> {
        if prior == bytes {
            return Ok(());
        }
        let replaced_blob = match prev_applied.get(rel).filter(|rec| rec.written == digest_of(prior.as_deref())) {
            Some(rec) => rec.replaced_blob.clone(),
            None => save_replaced_blob(applied_dir, prior.as_deref())?,
        };
        let digest = digest_of(bytes.as_deref());
        let local = local_root.join(rel);
        match bytes {
            Some(bytes) => {
                if let Some(parent) = local.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&local, bytes)?;
            }
            None => match std::fs::remove_file(&local) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => prune_empty_parents(&local, &local_root),
            },
        }
        ledger.insert(rel.to_owned(), AppliedFileRecord { written: digest, replaced_blob, renamed_from_case: None });
        Ok(())
    };
    let mut accepted = Vec::with_capacity(changes.len());
    let mut skipped = Vec::new();
    let skip = |path: &str| crate::AgentAcceptSkipped {
        path: path.to_owned(),
        reason: "the checkout has changes of its own to it; accept it by hand".to_owned(),
    };
    let refuse = |path: &str| crate::AgentAcceptSkipped {
        path: path.to_owned(),
        reason: "it leads into git's own files or through a link, so it is not copied".to_owned(),
    };
    for change in changes {
        let old = renamed_from.get(&change.rel_path);
        if !copyable(&change.rel_path) {
            skipped.push(refuse(&change.rel_path));
            continue;
        }
        if let Some(old) = old.filter(|old| !copyable(old)) {
            skipped.push(refuse(old));
            continue;
        }
        // A case-only rename (`a.txt` → `A.txt`). Where the disk resolves both
        // spellings to one file it is renamed in place and refreshed with the task's bytes.
        let case_only =
            old.is_some_and(|o| o != &change.rel_path && o.to_lowercase() == change.rel_path.to_lowercase());
        if case_only {
            let old = old.expect("case_only implies a rename source");
            let (old_path, new_path) = (local_root.join(old), local_root.join(&change.rel_path));
            if same_file(&old_path, &new_path) {
                let prior_pair = match target(old)? {
                    Some(pair) => Some(pair),
                    None => target(&change.rel_path)?,
                };
                let Some((_, prior_bytes)) = prior_pair else {
                    skipped.push(skip(&change.rel_path));
                    continue;
                };
                let replaced_blob = save_replaced_blob(applied_dir, prior_bytes.as_deref())?;
                std::fs::rename(&old_path, &new_path)?;
                let task_bytes = std::fs::read(repo.root().join(&change.rel_path)).ok();
                let digest = digest_of(task_bytes.as_deref());
                if prior_bytes != task_bytes {
                    match task_bytes {
                        Some(bytes) => std::fs::write(&new_path, bytes)?,
                        None => {
                            let _ = std::fs::remove_file(&new_path);
                        }
                    }
                }
                ledger.insert(
                    change.rel_path.clone(),
                    AppliedFileRecord { written: digest, replaced_blob, renamed_from_case: Some(old.clone()) },
                );
                accepted.push(change.rel_path.clone());
                continue;
            } else {
                let Some((old_target, old_prior)) = target(old)? else {
                    skipped.push(skip(old));
                    continue;
                };
                let task_bytes = std::fs::read(repo.root().join(&change.rel_path)).ok();
                let Some(at_new) = existing(&new_path) else {
                    skipped.push(skip(&change.rel_path));
                    continue;
                };
                if at_new.is_some() && at_new != task_bytes {
                    skipped.push(skip(&change.rel_path));
                    continue;
                }
                write(&mut ledger, &change.rel_path, task_bytes, at_new)?;
                write(&mut ledger, old, old_target, old_prior)?;
                accepted.push(change.rel_path.clone());
                continue;
            }
        }
        let Some((bytes, prior)) = target(&change.rel_path)? else {
            skipped.push(skip(&change.rel_path));
            continue;
        };
        write(&mut ledger, &change.rel_path, bytes, prior)?;
        accepted.push(change.rel_path.clone());
        // A rename also takes the file away from its old path (a case-only rename
        // is handled above).
        if !case_only && let Some(old) = old {
            match target(old)? {
                Some((old_bytes, old_prior)) => write(&mut ledger, old, old_bytes, old_prior)?,
                None => skipped.push(skip(old)),
            }
        }
    }
    Ok((crate::AgentAcceptOutcome { accepted, skipped }, ledger))
}

/// Reverts only the files recorded in `applied` back to the exact bytes stored in `applied_dir`
/// when [`accept_with_ledger`] replaced them, leaving untouched any file edited afterwards.
pub(crate) fn unaccept(
    root: &Path,
    applied_dir: &Path,
    applied: &BTreeMap<String, AppliedFileRecord>,
) -> IdeResult<crate::AgentAcceptOutcome> {
    if applied.is_empty() {
        return Ok(crate::AgentAcceptOutcome { accepted: Vec::new(), skipped: Vec::new() });
    }
    let local = discover(root)?;
    let local_root = local.as_ref().map_or_else(|| root.to_path_buf(), |r| r.root().to_path_buf());
    let checkout_side = Confined::new(&local_root, local.as_ref())?;
    let mut reverted = Vec::with_capacity(applied.len());
    let mut skipped = Vec::new();
    let skip = |path: &str| crate::AgentAcceptSkipped {
        path: path.to_owned(),
        reason: "the checkout has changes of its own to it; revert it by hand".to_owned(),
    };
    let refuse = |path: &str| crate::AgentAcceptSkipped {
        path: path.to_owned(),
        reason: "it leads into git's own files or through a link, so it is not touched".to_owned(),
    };

    let write_exact = |rel: &str, bytes: Option<Vec<u8>>| -> IdeResult<()> {
        let local_path = local_root.join(rel);
        if std::fs::read(&local_path).ok() == bytes {
            return Ok(());
        }
        match bytes {
            Some(bytes) => {
                if let Some(parent) = local_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&local_path, bytes)?;
            }
            None => match std::fs::remove_file(&local_path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => prune_empty_parents(&local_path, &local_root),
            },
        }
        Ok(())
    };

    let load_replaced = |rec: &AppliedFileRecord| -> IdeResult<Option<Vec<u8>>> {
        match rec.replaced_blob.as_deref() {
            None => Ok(None),
            Some(blob) => {
                if blob.contains(['/', '\\', '.']) {
                    return Err(IdeError::invalid("invalid applied backup blob name"));
                }
                let path = applied_dir.join(blob);
                let bytes = std::fs::read(&path)
                    .map_err(|e| IdeError::internal(format!("missing pre-accept backup {}: {e}", path.display())))?;
                Ok(Some(bytes))
            }
        }
    };

    for (rel, rec) in applied {
        if !checkout_side.allows(rel) {
            skipped.push(refuse(rel));
            continue;
        }
        if let Some(old) = rec.renamed_from_case.as_deref() {
            if !checkout_side.allows(old) {
                skipped.push(refuse(rel));
                continue;
            }
            let (old_path, new_path) = (local_root.join(old), local_root.join(rel));
            let Some(now) = existing(&new_path) else {
                skipped.push(skip(rel));
                continue;
            };
            if digest_of(now.as_deref()) != rec.written {
                skipped.push(skip(rel));
                continue;
            }
            let prior_bytes = load_replaced(rec)?;
            if same_file(&old_path, &new_path) && new_path.exists() {
                std::fs::rename(&new_path, &old_path)?;
                write_exact(old, prior_bytes)?;
            } else {
                write_exact(rel, None)?;
                write_exact(old, prior_bytes)?;
            }
            reverted.push(rel.clone());
            continue;
        }

        let local_path = local_root.join(rel);
        let Some(local_bytes) = existing(&local_path) else {
            skipped.push(skip(rel));
            continue;
        };
        if digest_of(local_bytes.as_deref()) != rec.written {
            skipped.push(skip(rel));
            continue;
        }
        let prior_bytes = load_replaced(rec)?;
        write_exact(rel, prior_bytes)?;
        reverted.push(rel.clone());
    }
    Ok(crate::AgentAcceptOutcome { accepted: reverted, skipped })
}

/// Formats a bounded diff summary of a worktree's changes against `base` (up to `max_bytes`)
/// for an AI Judge evaluation prompt.
pub(crate) fn diff_summary_for_judge(
    cwd: &Path,
    base: &str,
    before: &BTreeMap<String, Stamp>,
    max_bytes: usize,
) -> IdeResult<String> {
    let Some(repo) = discover(cwd)? else {
        return Ok("(not a git repository)".to_owned());
    };
    let list = without_untouched(changes(cwd, base)?, before);
    if list.is_empty() {
        return Ok("(no file changes)".to_owned());
    }
    let mut out = String::new();
    out.push_str(&format!("Changed files ({}):\n", list.len()));
    for c in &list {
        out.push_str(&format!("  - {} ({:?}, +{} -{}\n", c.rel_path, c.kind, c.added, c.removed));
        out.pop();
        out.push_str(")\n");
    }
    out.push('\n');
    for c in &list {
        if out.len() >= max_bytes {
            out.push_str("\n… [diff truncated to fit evaluation budget] …\n");
            break;
        }
        let full = repo.root().join(&c.rel_path);
        let old_bytes = repo.file_bytes_at(&full, Some(base))?.unwrap_or_default();
        let new_bytes = std::fs::read(&full).unwrap_or_default();
        if old_bytes.contains(&0) || new_bytes.contains(&0) {
            out.push_str(&format!("--- {}\n(binary file)\n\n", c.rel_path));
            continue;
        }
        let old_text = String::from_utf8_lossy(&old_bytes);
        let new_text = String::from_utf8_lossy(&new_bytes);
        let new_lines: Vec<&str> = new_text.lines().collect();
        let hunks = ide_vcs::diff_hunks(&old_text, &new_text);
        if hunks.is_empty() {
            continue;
        }
        out.push_str(&format!("--- a/{}\n+++ b/{}\n", c.old_path.as_deref().unwrap_or(&c.rel_path), c.rel_path));
        for h in hunks {
            if out.len() >= max_bytes {
                break;
            }
            out.push_str(&format!("@@ -{},{} +{},{} @@\n", h.old_start + 1, h.old_lines, h.start + 1, h.lines));
            for line in h.old_text.lines() {
                out.push('-');
                out.push_str(line);
                out.push('\n');
                if out.len() >= max_bytes {
                    break;
                }
            }
            let start = h.start as usize;
            let end = (start + h.lines as usize).min(new_lines.len());
            for &line in &new_lines[start..end] {
                out.push('+');
                out.push_str(line);
                out.push('\n');
                if out.len() >= max_bytes {
                    break;
                }
            }
        }
        out.push('\n');
    }
    Ok(out)
}

/// Size and modification time of a file, `None` once it is gone.
pub(crate) type Stamp = Option<(u64, u128)>;

pub(crate) fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some((meta.len(), modified))
}

/// The files already changed in `cwd` against `HEAD`, stamped so later edits to them show.
pub(crate) fn snapshot(cwd: &Path) -> IdeResult<BTreeMap<String, Stamp>> {
    // Paths and stamps only: no diff and no line counts, which read every untracked file
    // and held up starting a task in a checkout with many of them.
    if let Some((base, repos)) = nested_repos(cwd)? {
        let roots: Vec<PathBuf> = repos.iter().map(|r| r.root().to_path_buf()).collect();
        let mut out = BTreeMap::new();
        for repo in &repos {
            for s in repo.status()? {
                if let Some(rel) = nested_rel(&base, repo, &roots, &s.path) {
                    out.insert(rel, stamp(&s.path));
                }
                if let Some(old) = &s.renamed_from
                    && let Some(rel) = nested_rel(&base, repo, &roots, &repo.root().join(old))
                {
                    out.entry(rel).or_insert(None);
                }
            }
        }
        return Ok(out);
    }
    let Some(repo) = Repo::discover(cwd)? else { return Ok(BTreeMap::new()) };
    let mut out = BTreeMap::new();
    for s in repo.status()? {
        out.insert(s.rel_path, stamp(&s.path));
        if let Some(old) = s.renamed_from {
            out.entry(old).or_insert(None);
        }
    }
    Ok(out)
}

/// The files whose state changed between two snapshots of a checkout: edited, new, deleted,
/// or back to as committed.
pub(crate) fn changed_between(start: &BTreeMap<String, Stamp>, end: &BTreeMap<String, Stamp>) -> Vec<String> {
    let mut changed: Vec<String> =
        end.iter().filter(|(path, stamp)| start.get(*path) != Some(*stamp)).map(|(path, _)| path.clone()).collect();
    changed.extend(start.keys().filter(|path| !end.contains_key(*path)).cloned());
    changed
}

/// The changes among `changes` that the task made, when it records the files its turns
/// changed (`None`: every change counts).
pub(crate) fn made_by_task(changes: Vec<AgentChange>, touched: Option<&BTreeSet<String>>) -> Vec<AgentChange> {
    let Some(touched) = touched else { return changes };
    changes
        .into_iter()
        .filter(|c| touched.contains(&c.rel_path) || c.old_path.as_ref().is_some_and(|old| touched.contains(old)))
        .collect()
}

/// Drops the changes that were there before the task and haven't been touched since.
pub(crate) fn without_untouched(changes: Vec<AgentChange>, before: &BTreeMap<String, Stamp>) -> Vec<AgentChange> {
    changes.into_iter().filter(|c| before.get(&c.rel_path).is_none_or(|s| *s != stamp(&c.path))).collect()
}

/// Files larger than this that were changed before the task keep no copy: they can't be rolled back.
const SAVED_MAX: u64 = 8 * 1024 * 1024;
/// Maximum number of files snapshotted in a single `before` or `turn` checkpoint.
pub(crate) const SAVED_MAX_FILES: usize = 1_500;
/// Maximum total uncompressed bytes snapshotted in a single `before` or `turn` checkpoint.
pub(crate) const SAVED_MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum number of recent turns whose file backup copies are retained per task.
pub(crate) const MAX_RETAINED_TURN_SNAPSHOTS: usize = 20;

const MANIFEST_FILE: &str = "manifest.json";
const BLOB_MAGIC: &[u8; 4] = b"TWB1";
const BLOB_FLAG_RAW: u8 = 0;
const BLOB_FLAG_DEFLATE: u8 = 1;
const BLOB_COMPRESS_MIN_BYTES: usize = 256;

/// Synchronizes snapshot blob writers (read lock) against `gc_unused_blobs` (write lock)
/// per canonical store directory so GC never deletes an in-flight blob before its manifest lands.
static BLOB_STORE_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<RwLock<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn blob_store_lock(store_dir: &Path) -> Arc<RwLock<()>> {
    let key = dunce::canonicalize(store_dir).unwrap_or_else(|_| store_dir.to_path_buf());
    BLOB_STORE_LOCKS.lock().entry(key).or_insert_with(|| Arc::new(RwLock::new(()))).clone()
}

fn store_dir_for_snapshot(dir: &Path) -> &Path {
    dir.parent().unwrap_or(dir)
}

fn blobs_root(store_dir: &Path) -> PathBuf {
    store_dir.join("blobs")
}

fn blob_path(store_dir: &Path, hash: &str) -> Option<PathBuf> {
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(blobs_root(store_dir).join(&hash[..2]).join(hash))
}

fn is_incompressible_ext(rel: &str) -> bool {
    let Some(ext) = Path::new(rel).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg"
            | "jpeg"
            | "png"
            | "gif"
            | "webp"
            | "avif"
            | "heic"
            | "ico"
            | "mp3"
            | "mp4"
            | "mov"
            | "mkv"
            | "avi"
            | "webm"
            | "ogg"
            | "flac"
            | "zip"
            | "gz"
            | "tgz"
            | "bz2"
            | "xz"
            | "zst"
            | "7z"
            | "rar"
            | "jar"
            | "war"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
            | "pdf"
            | "wasm"
            | "dmg"
            | "pkg"
            | "exe"
            | "dll"
            | "so"
            | "dylib"
            | "a"
            | "o"
            | "rlib"
            | "db"
            | "duckdb"
            | "sqlite"
            | "sqlite3"
            | "redb"
    )
}

fn encode_blob(bytes: &[u8], rel: &str) -> Vec<u8> {
    use std::io::Write;
    if bytes.len() >= BLOB_COMPRESS_MIN_BYTES && !is_incompressible_ext(rel) {
        let mut encoder = flate2::write::DeflateEncoder::new(
            Vec::with_capacity(bytes.len() / 2 + 8),
            flate2::Compression::fast(),
        );
        if encoder.write_all(bytes).is_ok()
            && let Ok(compressed) = encoder.finish()
            && compressed.len() + 5 < bytes.len() * 9 / 10
        {
            let mut out = Vec::with_capacity(5 + compressed.len());
            out.extend_from_slice(BLOB_MAGIC);
            out.push(BLOB_FLAG_DEFLATE);
            out.extend_from_slice(&compressed);
            return out;
        }
    }
    let mut out = Vec::with_capacity(5 + bytes.len());
    out.extend_from_slice(BLOB_MAGIC);
    out.push(BLOB_FLAG_RAW);
    out.extend_from_slice(bytes);
    out
}

fn decode_blob(data: Vec<u8>) -> Option<Vec<u8>> {
    use std::io::Read;
    if data.len() >= 5 && &data[..4] == BLOB_MAGIC {
        match data[4] {
            BLOB_FLAG_RAW => Some(data[5..].to_vec()),
            BLOB_FLAG_DEFLATE => {
                let mut decoder = flate2::read::DeflateDecoder::new(&data[5..]);
                let mut out = Vec::new();
                decoder.read_to_end(&mut out).ok()?;
                Some(out)
            }
            _ => None,
        }
    } else {
        Some(data)
    }
}

fn put_blob(store_dir: &Path, bytes: &[u8], rel: &str) -> IdeResult<String> {
    let hash = blake3::hash(bytes).to_hex().to_string();
    let Some(dst) = blob_path(store_dir, &hash) else {
        return Err(IdeError::internal("invalid blake3 digest"));
    };
    if dst.is_file() {
        return Ok(hash);
    }
    let parent = dst.parent().expect("blob path has shard dir");
    std::fs::create_dir_all(parent)?;
    let encoded = encode_blob(bytes, rel);
    let tmp = parent.join(format!(".{hash}.{}.tmp", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, &encoded)?;
    match std::fs::rename(&tmp, &dst) {
        Ok(()) => Ok(hash),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            if dst.is_file() { Ok(hash) } else { Err(e.into()) }
        }
    }
}

fn read_blob(store_dir: &Path, hash: &str) -> Option<Vec<u8>> {
    let path = blob_path(store_dir, hash)?;
    let raw = std::fs::read(path).ok()?;
    decode_blob(raw)
}

pub(crate) fn read_manifest(dir: &Path) -> BTreeMap<String, String> {
    let path = dir.join(MANIFEST_FILE);
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, String>>(&bytes).ok())
        .unwrap_or_default()
}

/// Returns `(entry_key, blob_hash, on_disk_blob_bytes)` for every entry recorded in `dir/manifest.json`.
pub(crate) fn manifest_entries_with_sizes(dir: &Path) -> Vec<(String, String, u64)> {
    let store_dir = store_dir_for_snapshot(dir);
    read_manifest(dir)
        .into_iter()
        .map(|(key, hash)| {
            let size = blob_path(store_dir, &hash)
                .and_then(|p| std::fs::metadata(p).ok())
                .map(|m| m.len())
                .unwrap_or(0);
            (key, hash, size)
        })
        .collect()
}

fn write_manifest(dir: &Path, manifest: &BTreeMap<String, String>) -> IdeResult<()> {
    let path = dir.join(MANIFEST_FILE);
    if manifest.is_empty() {
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => return Ok(()),
        }
    }
    std::fs::create_dir_all(dir)?;
    let bytes = serde_json::to_vec(manifest).map_err(|e| IdeError::internal(e.to_string()))?;
    ide_vfs::write_atomic(&path, &bytes)?;
    Ok(())
}

/// Picks files eligible for snapshot backup within [`SAVED_MAX`], [`SAVED_MAX_FILES`], and
/// [`SAVED_MAX_TOTAL_BYTES`]. When a checkout has thousands of dirty/staged files (e.g. bulk
/// media or package stores), recently modified source/text files are prioritized first.
fn select_files_for_snapshot<'a>(
    root: &Path,
    before: &'a BTreeMap<String, Stamp>,
    max_files: usize,
    max_total_bytes: u64,
) -> Vec<(&'a String, &'a Stamp, PathBuf, u64)> {
    let mut candidates: Vec<(&'a String, &'a Stamp, PathBuf, u64, u128)> = Vec::new();
    let mut total_bytes: u64 = 0;
    for (rel, stamp) in before {
        let Some((_, modified_ns)) = *stamp else {
            continue;
        };
        let path = root.join(rel);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > SAVED_MAX {
            continue;
        }
        let len = meta.len();
        total_bytes = total_bytes.saturating_add(len);
        candidates.push((rel, stamp, path, len, modified_ns));
    }
    if candidates.len() <= max_files && total_bytes <= max_total_bytes {
        return candidates.into_iter().map(|(rel, stamp, path, len, _)| (rel, stamp, path, len)).collect();
    }
    let original_count = candidates.len();
    candidates.sort_by(|a, b| {
        is_incompressible_ext(a.0)
            .cmp(&is_incompressible_ext(b.0))
            .then_with(|| b.4.cmp(&a.4))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.0.cmp(b.0))
    });
    let mut selected = Vec::with_capacity(candidates.len().min(max_files));
    let mut used_bytes: u64 = 0;
    for (rel, stamp, path, len, _) in candidates {
        if selected.len() >= max_files {
            break;
        }
        if used_bytes.saturating_add(len) > max_total_bytes {
            continue;
        }
        used_bytes = used_bytes.saturating_add(len);
        selected.push((rel, stamp, path, len));
    }
    tracing::info!(
        total_dirty = original_count,
        total_bytes,
        kept_files = selected.len(),
        kept_bytes = used_bytes,
        "capped agent workspace snapshot to stay within storage budget"
    );
    selected
}

/// Removes blobs under `<store_dir>/blobs` not referenced by any remaining `*.before` or `*.turn`
/// manifest (plus any additional `extra_referenced` hashes, e.g. from DuckDB snapshot refs).
/// Returns the number of deleted blob files.
pub(crate) fn gc_unused_blobs(store_dir: &Path, extra_referenced: Option<&HashSet<String>>) -> usize {
    let lock = blob_store_lock(store_dir);
    let _guard = lock.write();
    let blobs = blobs_root(store_dir);
    if !blobs.is_dir() {
        return 0;
    }
    let mut referenced: HashSet<String> = extra_referenced.cloned().unwrap_or_default();
    if let Ok(entries) = std::fs::read_dir(store_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !(name.ends_with(".before") || name.ends_with(".turn")) {
                continue;
            }
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            for hash in read_manifest(&path).into_values() {
                referenced.insert(hash);
            }
        }
    }
    let mut deleted = 0usize;
    let Ok(shards) = std::fs::read_dir(&blobs) else {
        return 0;
    };
    for shard in shards.flatten() {
        let shard_path = shard.path();
        if !shard_path.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&shard_path) else {
            continue;
        };
        let mut remaining = 0usize;
        for file in files.flatten() {
            let file_name = file.file_name();
            let file_name = file_name.to_string_lossy();
            if file_name.starts_with('.') {
                let _ = std::fs::remove_file(file.path());
                continue;
            }
            if !referenced.contains(file_name.as_ref()) {
                if std::fs::remove_file(file.path()).is_ok() {
                    deleted += 1;
                } else {
                    remaining += 1;
                }
            } else {
                remaining += 1;
            }
        }
        if remaining == 0 {
            let _ = std::fs::remove_dir(&shard_path);
        }
    }
    let _ = std::fs::remove_dir(&blobs);
    deleted
}

fn saved_name(rel: &str) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    rel.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

/// Copies the files in `before` (already changed in the checkout at `cwd` when the task started)
/// into the project's content-addressed blob pool and writes a single manifest in `dir`, so
/// rolling back the task's changes restores the user's own edits without duplicating blobs across
/// tasks. Returns whether anything was saved.
pub(crate) fn save_before(cwd: &Path, before: &BTreeMap<String, Stamp>, dir: &Path) -> IdeResult<bool> {
    save_before_with_limits(cwd, before, dir, SAVED_MAX_FILES, SAVED_MAX_TOTAL_BYTES)
}

fn save_before_with_limits(
    cwd: &Path,
    before: &BTreeMap<String, Stamp>,
    dir: &Path,
    max_files: usize,
    max_total_bytes: u64,
) -> IdeResult<bool> {
    let root = match nested_repos(cwd)? {
        Some((base, _)) => base,
        None => match Repo::discover(cwd)? {
            Some(repo) => repo.root().to_path_buf(),
            None => return Ok(false),
        },
    };
    let store_dir = store_dir_for_snapshot(dir);
    let lock = blob_store_lock(store_dir);
    let _guard = lock.read();
    let selected = select_files_for_snapshot(&root, before, max_files, max_total_bytes);
    let mut manifest = BTreeMap::new();
    for (rel, _, path, _) in selected {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.len() as u64 > SAVED_MAX {
            continue;
        }
        let hash = put_blob(store_dir, &bytes, rel)?;
        manifest.insert(rel.clone(), hash);
    }
    if manifest.is_empty() {
        return Ok(false);
    }
    write_manifest(dir, &manifest)?;
    Ok(true)
}

fn restore_content(
    cwd: &Path,
    rev: Option<&str>,
    change: &AgentChange,
    before: &BTreeMap<String, Stamp>,
    saved: Option<&Path>,
) -> IdeResult<Option<Vec<u8>>> {
    match before.get(&change.rel_path) {
        Some(None) => Ok(None),
        Some(Some(_)) => {
            let bytes = saved.and_then(|d| saved_copy(d, &change.rel_path)).ok_or_else(|| {
                IdeError::invalid(format!(
                    "{} had changes of yours when the task started that weren't saved; roll it back in Git instead",
                    change.rel_path
                ))
            })?;
            Ok(Some(bytes))
        }
        None => match rev {
            Some(rev) => {
                let at = change.repo.as_ref().map_or(cwd, |r| r.0.as_path());
                let repo = Repo::discover(at)?.ok_or_else(|| IdeError::invalid("not in a git repository"))?;
                repo.file_bytes_at(&change.path.0, Some(rev))
            }
            None => Ok(None),
        },
    }
}

/// Rolls `change` back: to the copy saved when the task started when the file had changes
/// then (`before`, `saved` holding the copies), otherwise to `rev` (removed when `rev` lacks
/// it, or when there is no `rev`: the repository had no commits).
pub(crate) fn restore(
    cwd: &Path,
    rev: Option<&str>,
    change: &AgentChange,
    before: &BTreeMap<String, Stamp>,
    saved: Option<&Path>,
) -> IdeResult<()> {
    put(&change.path.0, restore_content(cwd, rev, change, before, saved)?)
}

/// The files the task changed since it started, with what to put back. Fails, changing
/// nothing, when one can't be put back.
pub(crate) fn plan_restore(
    at: &TaskBase,
    before: &BTreeMap<String, Stamp>,
    saved: Option<&Path>,
    touched: Option<&BTreeSet<String>>,
) -> IdeResult<Vec<PutBack>> {
    let changes = made_by_task(at.changes(before, None)?, touched);
    let rev = at.rev()?;
    let sources = match rev.as_deref() {
        Some(rev) => rename_sources(at.cwd(), rev)?,
        None => Default::default(),
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for change in &changes {
        for change in std::iter::once(change).chain(sources.get(&change.rel_path)) {
            if !seen.insert(change.rel_path.clone()) {
                continue;
            }
            let content = restore_content(at.cwd(), rev.as_deref(), change, before, saved)?;
            out.push(PutBack { rel: change.rel_path.clone(), path: change.path.0.clone(), content });
        }
    }
    Ok(out)
}

/// Writes `content` to `path`, or removes the file when there is none.
fn put(path: &Path, content: Option<Vec<u8>>) -> IdeResult<()> {
    match content {
        Some(bytes) => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, bytes)?;
        }
        None => match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        },
    }
    Ok(())
}

/// The bytes of the copy of `rel` saved in `dir`, if there is one.
/// Reads the CAS manifest first, falling back to legacy raw per-file copies.
pub(crate) fn saved_copy(dir: &Path, rel: &str) -> Option<Vec<u8>> {
    if let Some(hash) = read_manifest(dir).get(rel)
        && let Some(bytes) = read_blob(store_dir_for_snapshot(dir), hash)
    {
        return Some(bytes);
    }
    std::fs::read(dir.join(saved_name(rel))).ok()
}

/// The checkout as one of the task's turns started: what that turn's changes are compared with
/// and rolled back to. Recorded like the task's own start: `HEAD`, the files already changed,
/// and copies of those.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TurnStart {
    /// `HEAD` then (`None` outside a repository or before its first commit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// With nested repositories, each one's `HEAD` then, by its root.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub heads: BTreeMap<String, String>,
    /// The files already changed then, stamped.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub before: BTreeMap<String, Stamp>,
    /// The files among `before` with a copy in the task's turn folder.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub saved: BTreeSet<String>,
    /// The files that changed while the turn ran, recorded as it ended (`None` while it runs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<BTreeSet<String>>,
    /// The copies are named by file and stamp, so the turns share them; the turn recorded
    /// before that named them by file alone.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stamped: bool,
    /// Wall-clock time (ms since UNIX epoch) when this turn snapshot was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<f64>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The name of the copy of `rel` as stamped `stamp`: the same while the file is unchanged.
fn turn_copy_name(rel: &str, stamp: &Stamp) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(rel.as_bytes());
    hasher.update(&[0]);
    if let Some((len, modified)) = stamp {
        hasher.update(&[1]);
        hasher.update(&len.to_le_bytes());
        hasher.update(&modified.to_le_bytes());
    }
    let hex = hasher.finalize().to_hex();
    format!("t{}", &hex[..16])
}

impl TurnStart {
    /// The name of the copy saved of `rel` as the turn began.
    fn copy_name(&self, rel: &str) -> Option<String> {
        if !self.stamped {
            return Some(saved_name(rel));
        }
        Some(turn_copy_name(rel, self.before.get(rel)?))
    }
}

/// Records the checkout at `cwd` as a turn starts, storing file contents in the project's
/// deduplicated CAS blob pool and recording references in `dir/manifest.json`.
/// A copy an earlier turn saved of a file unchanged since is reused without re-reading the file.
pub(crate) fn start_turn(cwd: &Path, dir: &Path) -> IdeResult<TurnStart> {
    start_turn_with_limits(cwd, dir, SAVED_MAX_FILES, SAVED_MAX_TOTAL_BYTES)
}

fn start_turn_with_limits(
    cwd: &Path,
    dir: &Path,
    max_files: usize,
    max_total_bytes: u64,
) -> IdeResult<TurnStart> {
    let started_ms = Some(crate::now_ms());
    let Some(at) = TurnRepos::of(cwd)? else {
        return Ok(TurnStart { stamped: true, started_ms, ..Default::default() });
    };
    let mut heads = BTreeMap::new();
    let head = if at.nested {
        for repo in &at.repos {
            heads.extend(repo.head()?.1.map(|h| (root_key(repo.root()), h)));
        }
        None
    } else {
        at.repos[0].head()?.1
    };
    // As the turn's end is read, so the two compare.
    let before = snapshot(cwd)?;
    let store_dir = store_dir_for_snapshot(dir);
    let lock = blob_store_lock(store_dir);
    let _guard = lock.read();
    let mut manifest = read_manifest(dir);
    let mut manifest_changed = false;
    let mut saved = BTreeSet::new();
    let selected = select_files_for_snapshot(&at.base, &before, max_files, max_total_bytes);
    for (rel, stamp, path, _) in selected {
        let key = turn_copy_name(rel, stamp);
        if let Some(hash) = manifest.get(&key)
            && blob_path(store_dir, hash).is_some_and(|p| p.is_file())
        {
            saved.insert(rel.clone());
            continue;
        }
        if dir.join(&key).is_file() {
            saved.insert(rel.clone());
            continue;
        }
        // One that can't be copied is listed but can't be rolled back, as a large one.
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.len() as u64 > SAVED_MAX {
            continue;
        }
        if let Ok(hash) = put_blob(store_dir, &bytes, rel) {
            manifest.insert(key, hash);
            manifest_changed = true;
            saved.insert(rel.clone());
        }
    }
    if manifest_changed {
        write_manifest(dir, &manifest)?;
    }
    Ok(TurnStart { head, heads, before, saved, changed: None, stamped: true, started_ms })
}

/// Removes the copies in `dir` that none of `turns` uses any more (both CAS manifest entries
/// and any legacy raw files).
pub(crate) fn prune_turn_copies<'a>(dir: &Path, turns: impl IntoIterator<Item = &'a TurnStart>) {
    let used: BTreeSet<String> =
        turns.into_iter().flat_map(|t| t.saved.iter().filter_map(move |rel| t.copy_name(rel))).collect();
    let store_dir = store_dir_for_snapshot(dir);
    let mut pruned_manifest = false;
    {
        let lock = blob_store_lock(store_dir);
        let _guard = lock.read();
        let mut manifest = read_manifest(dir);
        if !manifest.is_empty() {
            let prev_len = manifest.len();
            manifest.retain(|k, _| used.contains(k));
            if manifest.len() != prev_len {
                let _ = write_manifest(dir, &manifest);
                pruned_manifest = true;
            }
        }
        if let Ok(read) = std::fs::read_dir(dir) {
            for entry in read.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name == MANIFEST_FILE {
                    continue;
                }
                if !used.contains(name.as_ref()) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
    if pruned_manifest {
        let _ = gc_unused_blobs(store_dir, None);
    }
}

/// A file to put back as it was.
pub(crate) struct PutBack {
    /// Relative to the checkout, as the task names it.
    pub rel: String,
    pub path: PathBuf,
    /// `None`: there was no file.
    pub content: Option<Vec<u8>>,
}

/// The files among `rels` that differ from how they were as the turn `start` began, with what
/// to put back. Fails, changing nothing, when one can't be put back.
pub(crate) fn rewind(cwd: &Path, start: &TurnStart, dir: &Path, rels: &BTreeSet<String>) -> IdeResult<Vec<PutBack>> {
    let Some(at) = TurnRepos::of(cwd)? else { return Ok(Vec::new()) };
    let mut lower_counts: BTreeMap<String, usize> = BTreeMap::new();
    for rel in rels {
        *lower_counts.entry(rel.to_lowercase()).or_default() += 1;
    }
    let mut out = Vec::new();
    for rel in rels {
        let path = at.base.join(rel);
        // A folder (a submodule, say) has nothing to put back.
        if path.is_dir() {
            continue;
        }
        let then = at_turn_start(&at, rel, start, dir)?;
        // On a case-insensitive disk, `existing(&path)` can read a case-only rename's new name;
        // keep the write so `put_back` deletes the new name and recreates the old one.
        let case_collision = lower_counts.get(&rel.to_lowercase()).is_some_and(|&n| n > 1);
        if !case_collision && existing(&path).is_some_and(|now| now == then) {
            continue;
        }
        out.push(PutBack { rel: rel.clone(), path, content: then });
    }
    Ok(out)
}

/// Writes what `rewind` or `plan_restore` planned, returning the files back to their saved
/// pre-task copy so `before` can be restamped.
pub(crate) fn put_back(
    mut planned: Vec<PutBack>,
    before: &BTreeMap<String, Stamp>,
    saved: Option<&Path>,
) -> IdeResult<Vec<(String, Stamp)>> {
    // Removals first so a case-only rename on a case-insensitive disk ends at its old name.
    planned.sort_by_key(|f| f.content.is_some());
    let mut restamped = Vec::new();
    for file in planned {
        let should_restamp = matches!(before.get(&file.rel), Some(Some(_)))
            && file
                .content
                .as_deref()
                .is_some_and(|bytes| saved.and_then(|d| saved_copy(d, &file.rel)).as_deref() == Some(bytes));
        put(&file.path, file.content)?;
        if should_restamp {
            restamped.push((file.rel, stamp(&file.path)));
        }
    }
    Ok(restamped)
}

/// Files that changed in `cwd` since a turn started, with the post-turn snapshot stamps and
/// repository base root needed for local-checkout attribution.
pub(crate) struct TurnDelta {
    pub(crate) base_root: Option<PathBuf>,
    pub(crate) end: BTreeMap<String, Stamp>,
    pub(crate) worktree: Vec<String>,
    pub(crate) committed: BTreeSet<String>,
}

/// The files that changed in `cwd` since the turn `start` began, returning detailed working-tree
/// stamps and committed paths separately so local tasks can attribute changes accurately.
pub(crate) fn changed_in_turn_detailed(cwd: &Path, start: &TurnStart) -> IdeResult<TurnDelta> {
    let end = snapshot(cwd)?;
    let worktree = changed_between(&start.before, &end);
    let mut committed = BTreeSet::new();
    let Some(at) = TurnRepos::of(cwd)? else {
        return Ok(TurnDelta { base_root: None, end, worktree, committed });
    };
    for repo in &at.repos {
        let (Some(from), Some(to)) = (at.head_then(start, repo), repo.head()?.1) else { continue };
        if from == to {
            continue;
        }
        // Named from the base, as the working tree's files are.
        let prefix = rel_in(&at.base, repo.root())?;
        let named = |rel: String| if prefix.is_empty() { rel } else { format!("{prefix}/{rel}") };
        for f in repo.diff_revisions(from, &to)? {
            committed.extend(f.old_path.map(named));
            committed.insert(named(f.path));
        }
    }
    Ok(TurnDelta { base_root: Some(at.base), end, worktree, committed })
}

/// The files that changed in `cwd` since the turn `start` began: in the working tree (as
/// `changed_between` sees them), and in the commits made since.
pub(crate) fn changed_in_turn(cwd: &Path, start: &TurnStart) -> IdeResult<(Vec<String>, BTreeSet<String>)> {
    let delta = changed_in_turn_detailed(cwd, start)?;
    let mut all: BTreeSet<String> = delta.worktree.iter().cloned().collect();
    all.extend(delta.committed);
    Ok((delta.worktree, all))
}

/// The content of `rel` as the turn `start` began (`None`: no file), its copies in `dir`.
fn at_turn_start(at: &TurnRepos, rel: &str, start: &TurnStart, dir: &Path) -> IdeResult<Option<Vec<u8>>> {
    match start.before.get(rel) {
        Some(None) => Ok(None),
        Some(Some(_)) => match start
            .saved
            .contains(rel)
            .then(|| {
                let name = start.copy_name(rel)?;
                if let Some(hash) = read_manifest(dir).get(&name)
                    && let Some(bytes) = read_blob(store_dir_for_snapshot(dir), hash)
                {
                    return Some(bytes);
                }
                std::fs::read(dir.join(name)).ok()
            })
            .flatten()
        {
            Some(bytes) => Ok(Some(bytes)),
            None => Err(IdeError::invalid(format!(
                "{rel} had changes when the turn started that weren't saved; roll it back in Git instead"
            ))),
        },
        None => {
            let path = at.base.join(rel);
            match at.owner(&path).and_then(|repo| Some((repo, at.head_then(start, repo)?))) {
                Some((repo, head)) => repo.file_bytes_at(&path, Some(head)),
                None => Ok(None),
            }
        }
    }
}

/// Added and removed lines from `old` to `new`; none for binary content.
fn line_stats(old: Option<&[u8]>, new: Option<&[u8]>) -> (u32, u32) {
    if [old, new].iter().flatten().any(|b| b.contains(&0)) {
        return (0, 0);
    }
    let text = |b: Option<&[u8]>| b.map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
    ide_vcs::diff_hunks(&text(old), &text(new))
        .iter()
        .fold((0, 0), |(added, removed), h| (added + h.lines, removed + h.old_lines))
}

/// The files among `changed` that differ from how they were as the turn `start` began.
pub(crate) fn turn_changes(
    cwd: &Path,
    start: &TurnStart,
    dir: &Path,
    changed: &BTreeSet<String>,
) -> IdeResult<Vec<AgentChange>> {
    let Some(at) = TurnRepos::of(cwd)? else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for rel in changed {
        let path = at.base.join(rel);
        // A folder (a submodule, say) or a file that can't be read has nothing to compare.
        let Some(now) = existing(&path) else { continue };
        let (kind, (added, removed)) = match at_turn_start(&at, rel, start, dir) {
            Ok(then) if then == now => continue,
            Ok(then) => {
                let kind = match (&then, &now) {
                    (None, _) => ChangeKind::Added,
                    (_, None) => ChangeKind::Deleted,
                    _ => ChangeKind::Modified,
                };
                (kind, line_stats(then.as_deref(), now.as_deref()))
            }
            // Its start wasn't saved: listed, without counts.
            Err(_) => (ChangeKind::Modified, (0, 0)),
        };
        out.push(AgentChange {
            rel_path: rel.clone(),
            kind,
            added,
            removed,
            old_path: None,
            repo: at.nested.then(|| at.owner(&path).map(|r| IpcPath(r.root().to_path_buf()))).flatten(),
            path: IpcPath(path),
        });
    }
    Ok(out)
}

/// The text of `path` as the turn `start` began, `None` when there was no file.
pub(crate) fn turn_text(cwd: &Path, path: &Path, start: &TurnStart, dir: &Path) -> IdeResult<Option<String>> {
    let Some(at) = TurnRepos::of(cwd)? else { return Ok(None) };
    let rel = rel_in(&at.base, path)?;
    if !start.before.contains_key(&rel)
        && let Some(head) = at.owner(&at.base.join(&rel)).and_then(|repo| at.head_then(start, repo))
    {
        return file_at(cwd, path, head);
    }
    let Some(bytes) = at_turn_start(&at, &rel, start, dir)? else { return Ok(None) };
    let encoding = match ide_vfs::load_text(path) {
        Ok(loaded) => encoding_rs::Encoding::for_label(loaded.encoding.as_bytes()).unwrap_or(encoding_rs::UTF_8),
        Err(_) => ide_vfs::detect_encoding(&bytes, None),
    };
    Ok(Some(encoding.decode(&bytes).0.into_owned()))
}

/// `path` relative to the repository at `root`, with `/` separators.
fn rel_in(root: &Path, path: &Path) -> IdeResult<String> {
    let rel = path
        .strip_prefix(root)
        .map(Path::to_path_buf)
        .ok()
        .or_else(|| {
            // Another spelling of the same place (a link, `/var` and `/private/var`); the file may be gone.
            let root = dunce::canonicalize(root).ok()?;
            let parent = dunce::canonicalize(path.parent()?).ok()?;
            Some(parent.strip_prefix(&root).ok()?.join(path.file_name()?))
        })
        .ok_or_else(|| IdeError::invalid(format!("{} is outside the repository", path.display())))?;
    Ok(rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
}

/// Puts `change` back as it was when the turn `start` began.
pub(crate) fn restore_turn(cwd: &Path, start: &TurnStart, dir: &Path, change: &AgentChange) -> IdeResult<()> {
    let at = TurnRepos::of(cwd)?
        .ok_or_else(|| IdeError::unavailable(format!("{} is not in a git repository", cwd.display())))?;
    put(&change.path.0, at_turn_start(&at, &change.rel_path, start, dir)?)
}

pub(crate) fn file_at(cwd: &Path, path: &Path, rev: &str) -> IdeResult<Option<String>> {
    // With nested repositories, the file's own one.
    let at = if spans_repos(cwd) { path.parent().unwrap_or(cwd) } else { cwd };
    let Some(repo) = discover(at)? else { return Ok(None) };
    let encoding = match ide_vfs::load_text(path) {
        Ok(loaded) => encoding_rs::Encoding::for_label(loaded.encoding.as_bytes()).unwrap_or(encoding_rs::UTF_8),
        Err(_) => ide_vfs::detect_encoding(&repo.file_bytes_at(path, Some(rev))?.unwrap_or_default(), None),
    };
    repo.file_at(path, Some(rev), encoding)
}

fn decode_bytes_for(path: &Path, bytes: &[u8]) -> String {
    let encoding = match ide_vfs::load_text(path) {
        Ok(loaded) => encoding_rs::Encoding::for_label(loaded.encoding.as_bytes()).unwrap_or(encoding_rs::UTF_8),
        Err(_) => ide_vfs::detect_encoding(bytes, None),
    };
    encoding.decode(bytes).0.into_owned()
}

/// Whether `before` still represents the baseline for uncommitted files in `at` (i.e. `HEAD` has
/// not moved since the task started, or the task spans nested repos / has no start commit).
fn before_baseline_active(at: &TaskBase) -> IdeResult<bool> {
    match at {
        TaskBase::Worktree { cwd, base } => {
            let Some(repo) = discover(cwd)? else { return Ok(false) };
            Ok(repo.head()?.1.as_deref() == Some(base.as_str()))
        }
        TaskBase::Local { cwd, start } => {
            if spans_repos(cwd) || start.is_none() {
                return Ok(true);
            }
            let Some(repo) = discover(cwd)? else { return Ok(false) };
            Ok(repo.head()?.1.as_deref() == start.as_deref())
        }
    }
}

/// Returns the pre-task bytes (`Some(None)` if absent before the task, `Some(Some(bytes))` if
/// present) when `rel_path` was already dirty/staged in `before` and its pre-task content is known.
/// Returns `None` when `rel_path` was clean at task start or no pre-task content can be determined.
fn pre_task_bytes(
    repo_dir: &Path,
    path: &Path,
    rel_path: &str,
    before: &BTreeMap<String, Stamp>,
    saved: Option<&Path>,
    allow_index_fallback: bool,
    now: Option<&[u8]>,
) -> Option<Option<Vec<u8>>> {
    match before.get(rel_path)? {
        None => Some(None),
        Some(_) => {
            if let Some(bytes) = saved.and_then(|dir| saved_copy(dir, rel_path)) {
                return Some(Some(bytes));
            }
            // When the repo had more dirty files than `SAVED_MAX_FILES` (e.g. a freshly staged
            // tree before the first commit), `git diff HEAD` reports the entire file as Added.
            // Fall back to the staged index blob (`:`) when it differs from the working tree so
            // incremental edits on top of a staged new file show only the delta.
            if allow_index_fallback
                && let Ok(Some(repo)) = discover(repo_dir)
                && let Ok(Some(index_bytes)) = repo.file_bytes_at(path, Some(":"))
                && now != Some(index_bytes.as_slice())
            {
                return Some(Some(index_bytes));
            }
            None
        }
    }
}

/// Recomputes `kind`, `added`, and `removed` for files that already had uncommitted/staged changes
/// in `before`, comparing against their pre-task content instead of `HEAD`. Drops files whose
/// bytes on disk are identical to their pre-task snapshot (e.g. mtime-only touches).
pub(crate) fn adjust_for_before(
    at: &TaskBase,
    changes: Vec<AgentChange>,
    before: &BTreeMap<String, Stamp>,
    saved: Option<&Path>,
) -> IdeResult<Vec<AgentChange>> {
    if before.is_empty() || changes.is_empty() || !before_baseline_active(at)? {
        return Ok(changes);
    }
    let mut out = Vec::with_capacity(changes.len());
    for mut change in changes {
        if !before.contains_key(&change.rel_path) {
            out.push(change);
            continue;
        }
        let Some(now) = existing(&change.path.0) else {
            out.push(change);
            continue;
        };
        let repo_dir = change.repo.as_ref().map_or_else(|| at.cwd(), |r| r.0.as_path());
        let allow_index = change.kind == ChangeKind::Added;
        match pre_task_bytes(repo_dir, &change.path.0, &change.rel_path, before, saved, allow_index, now.as_deref()) {
            None => out.push(change),
            Some(then) if then == now => {
                // Content matches pre-task baseline byte-for-byte; do not list as changed.
            }
            Some(then) => {
                change.kind = match (&then, &now) {
                    (None, _) => ChangeKind::Added,
                    (_, None) => ChangeKind::Deleted,
                    _ => ChangeKind::Modified,
                };
                let (added, removed) = line_stats(then.as_deref(), now.as_deref());
                change.added = added;
                change.removed = removed;
                out.push(change);
            }
        }
    }
    Ok(out)
}

/// Content of `path` as `view` (`SinceStart` or `Group`) compares it: the pre-task snapshot when
/// `path` was already dirty/staged before the task started and `HEAD` hasn't moved, else `rev`.
pub(crate) fn base_text_for(
    at: &TaskBase,
    path: &Path,
    view: crate::model::AgentChangesView,
    before: &BTreeMap<String, Stamp>,
    saved: Option<&Path>,
) -> IdeResult<Option<String>> {
    if !before.is_empty()
        && before_baseline_active(at)?
        && let Some(turn_repos) = TurnRepos::of(at.cwd())?
        && let Ok(rel) = rel_in(&turn_repos.base, path)
        && before.contains_key(&rel)
    {
        let repo_dir = turn_repos.owner(path).map_or_else(|| at.cwd(), Repo::root);
        let now = existing(path).flatten();
        // Allow index fallback when `path` is not present in HEAD (staged new file).
        let absent_in_head = discover(repo_dir)?
            .and_then(|r| {
                let head = r.head().ok()?.1?;
                r.file_bytes_at(path, Some(&head)).ok()
            })
            .flatten()
            .is_none();
        if let Some(then) =
            pre_task_bytes(repo_dir, path, &rel, before, saved, absent_in_head, now.as_deref())
        {
            return Ok(then.map(|bytes| decode_bytes_for(path, &bytes)));
        }
    }
    let rev = match view {
        crate::model::AgentChangesView::Group => head_commit(at.cwd())?,
        _ => at.rev()?,
    };
    match rev {
        Some(rev) => file_at(at.cwd(), path, &rev),
        None => Ok(None),
    }
}

/// A short ASCII branch-safe name from the task title.
pub(crate) fn slugify(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 32 {
            break;
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() { "task".to_owned() } else { out.to_owned() }
}

pub(crate) fn slugify_with_suffix(title: &str, suffix: Option<&str>) -> String {
    let base = slugify(title);
    let Some(raw_suffix) = suffix.map(slugify_unbounded).filter(|s| !s.is_empty()) else {
        return base;
    };
    let suffix = match raw_suffix.get(..raw_suffix.len().min(20)) {
        Some(s) => s.trim_end_matches('-'),
        None => raw_suffix.as_str(),
    };
    if suffix.is_empty() {
        return base;
    }
    let max_base = 44usize.saturating_sub(suffix.len() + 1).max(12);
    let trimmed_base = base.get(..base.len().min(max_base)).unwrap_or(&base).trim_end_matches('-');
    let trimmed_base = if trimmed_base.is_empty() { "task" } else { trimmed_base };
    format!("{trimmed_base}-{suffix}")
}

fn slugify_unbounded(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

fn unique_slug(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_owned();
    }
    (2..).map(|n| format!("{base}-{n}")).find(|s| !taken(s)).expect("unbounded")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_is_retried_while_a_file_is_still_in_use() {
        use std::io::{Error, ErrorKind};
        // A sharing violation as Windows reports it (os error 32), a vanished folder, other errors.
        let in_use = || Error::from_raw_os_error(32);
        for (fails, outcome) in [(0, true), (3, true), (REMOVE_ATTEMPTS - 1, true), (REMOVE_ATTEMPTS, false)] {
            let mut calls = 0;
            let r = retrying(REMOVE_ATTEMPTS, Duration::ZERO, || {
                calls += 1;
                if calls <= fails { Err(in_use()) } else { Ok(()) }
            });
            assert_eq!(r.is_ok(), outcome, "{fails} failures");
            assert_eq!(calls, (fails + 1).min(REMOVE_ATTEMPTS));
        }
        let mut calls = 0;
        let gone = retrying(REMOVE_ATTEMPTS, Duration::ZERO, || {
            calls += 1;
            if calls == 1 { Err(in_use()) } else { Err(Error::from(ErrorKind::NotFound)) }
        });
        assert!(gone.is_ok(), "deleted meanwhile: done");
        assert_eq!(calls, 2);
    }

    #[cfg(windows)]
    #[test]
    fn removing_waits_for_a_windows_file_lock_to_be_released() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let worktrees = tmp.path().join("wt");
        let created = create(&repo, &worktrees, "Locked file", None).unwrap();
        let file = std::fs::OpenOptions::new().read(true).share_mode(0).open(created.path.join("a.txt")).unwrap();
        assert_eq!(std::fs::remove_file(created.path.join("a.txt")).unwrap_err().raw_os_error(), Some(32));
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(800));
            drop(file);
        });
        let result = remove(&repo, &worktrees, &created.path);
        release.join().unwrap();
        result.unwrap();
        assert!(!created.path.exists());
    }

    #[test]
    fn slugs_are_branch_safe() {
        assert_eq!(slugify("Fix lexer UTF-16 columns!"), "fix-lexer-utf-16-columns");
        assert_eq!(slugify("修复 lexer 越界"), "lexer");
        assert_eq!(slugify("修复越界"), "task");
        assert_eq!(slugify(&"a".repeat(50)).len(), 32);
        assert_eq!(unique_slug("x", |s| s == "x" || s == "x-2"), "x-3");
    }

    #[test]
    fn outside_a_repository_there_is_nothing_to_compare() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("plain");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();

        assert!(changes(&dir, "HEAD").unwrap().is_empty());
        assert!(snapshot(&dir).unwrap().is_empty());
        assert_eq!(file_at(&dir, &dir.join("a.txt"), "HEAD").unwrap(), None);
        assert!(create(&dir, &tmp.path().join("wt"), "Edit A", None).is_err());
        assert!(remove(&dir, tmp.path(), &dir).is_err());
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                // Hermetic line endings: a developer or CI runner with
                // `core.autocrlf=true` would otherwise check the fixtures out as CRLF.
                "-c",
                "core.autocrlf=false",
            ])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    #[cfg(unix)]
    #[test]
    fn attributed_changes_only_diff_the_owning_checkout() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap().join("project");
        for n in 0..15 {
            let repo = root.join(format!("repo{n:02}"));
            std::fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("a.txt"), "one\n").unwrap();
            git(&repo, &["add", "a.txt"]);
            git(&repo, &["commit", "-q", "-m", "initial"]);
            std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        }
        // Count real Git diff processes, not walks to discover the topology.
        let git = tmp.path().join("count-git");
        let log = tmp.path().join("count-git.log");
        std::fs::write(
            &git,
            "#!/bin/sh\nfor arg do\nif [ \"$arg\" = diff ]; then pwd >> \"$0.log\"; break; fi\ndone\nexec git \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
        let at = TaskBase::Local { cwd: root, start: None };
        let before = BTreeMap::new();
        let one = BTreeSet::from(["repo07/a.txt".to_owned()]);
        let read = |touched: Option<&BTreeSet<String>>| {
            std::fs::write(&log, "").unwrap();
            let start = std::time::Instant::now();
            let changes = ide_vcs::with_git_executable(Some(&git), || at.changes(&before, touched).unwrap());
            let elapsed = start.elapsed();
            let calls = std::fs::read_to_string(&log).unwrap();
            eprintln!("change read: touched={:?} elapsed={elapsed:?}", touched.map(BTreeSet::len));
            (changes, calls.lines().count())
        };
        let (all, full_calls) = read(None);
        let (selected, selected_calls) = read(Some(&one));
        let (empty, empty_calls) = read(Some(&BTreeSet::new()));
        assert_eq!(all.len(), 15);
        assert_eq!(
            serde_json::to_value(selected).unwrap(),
            serde_json::to_value(made_by_task(all, Some(&one))).unwrap()
        );
        assert!(empty.is_empty());
        eprintln!("git diff children: full {full_calls}, one touched {selected_calls}, none touched {empty_calls}");
        assert!(selected_calls > 0);
        assert_eq!(selected_calls * 15, full_calls);
        assert_eq!(empty_calls, 0);
    }

    #[test]
    fn a_project_with_nested_repositories_sees_changes_in_each_one() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let (nested, deeper) = (root.join("libs/validation"), root.join("libs/validation/pkg/sdk"));
        for repo in [&root, &nested, &deeper] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("a.txt"), "one\n").unwrap();
            git(repo, &["add", "a.txt"]);
            git(repo, &["commit", "-q", "-m", "init"]);
        }
        assert!(spans_repos(&root));
        std::fs::write(root.join("mine.txt"), "the user's\n").unwrap();
        let before = snapshot(&root).unwrap();
        assert_eq!(before.keys().collect::<Vec<_>>(), ["mine.txt"]);

        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        std::fs::write(nested.join("a.txt"), "two\n").unwrap();
        std::fs::write(nested.join("b.txt"), "new\n").unwrap();
        std::fs::write(deeper.join("a.txt"), "two\n").unwrap();
        let at = TaskBase::Local { cwd: root.clone(), start: None };
        let changed = at.changes(&before, None).unwrap();
        let listed: Vec<(&str, &Path)> =
            changed.iter().map(|c| (c.rel_path.as_str(), c.repo.as_ref().unwrap().0.as_path())).collect();
        assert_eq!(
            listed,
            [
                ("a.txt", root.as_path()),
                ("libs/validation/a.txt", nested.as_path()),
                ("libs/validation/b.txt", nested.as_path()),
                ("libs/validation/pkg/sdk/a.txt", deeper.as_path()),
            ]
        );
        assert_eq!(at.grouped_changes(&before).unwrap().uncommitted.len(), 4);
        assert_eq!(file_at(&root, &nested.join("a.txt"), "HEAD").unwrap().as_deref(), Some("one\n"));

        let rev = at.rev().unwrap();
        for change in &changed {
            restore(&root, rev.as_deref(), change, &before, None).unwrap();
        }
        for repo in [&root, &nested, &deeper] {
            assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\n");
        }
        assert!(!nested.join("b.txt").exists());
        assert!(root.join("mine.txt").exists(), "the user's own change stays");
        // A deleted file cannot be canonicalized, but still belongs to its innermost repo.
        std::fs::remove_file(deeper.join("a.txt")).unwrap();
        let removed = at.changes(&before, Some(&BTreeSet::from(["libs/validation/pkg/sdk/a.txt".into()]))).unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].repo.as_ref().unwrap().0, deeper);
        assert_eq!(removed[0].kind, ChangeKind::Deleted);
    }

    #[test]
    fn repositories_in_folders_the_project_ignores_are_not_tracked() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let kept = root.join("libs").join("kept");
        let (excluded, ignored) = (root.join("research").join("clones").join("x"), root.join("scratch").join("y"));
        for repo in [&root, &kept, &excluded, &ignored] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("a.txt"), "one\n").unwrap();
            if repo == &root {
                std::fs::write(root.join(".gitignore"), "scratch/\n").unwrap();
            }
            git(repo, &["add", "-A"]);
            git(repo, &["commit", "-q", "-m", "init"]);
        }
        std::fs::write(root.join(".git/info/exclude"), "research/clones\n").unwrap();
        // Clones the user keeps aside, with work of their own in them.
        std::fs::remove_file(excluded.join("a.txt")).unwrap();
        std::fs::remove_file(ignored.join("a.txt")).unwrap();

        let dir = tmp.path().join("turns");
        let start = start_turn(&root, &dir).unwrap();
        let key = |p: &Path| root_key(p);
        assert_eq!(start.heads.keys().cloned().collect::<Vec<_>>(), [key(&root), key(&kept)]);
        assert!(start.before.is_empty(), "{:?}", start.before.keys().collect::<Vec<_>>());

        std::fs::write(kept.join("a.txt"), "two\n").unwrap();
        let (changed, _) = changed_in_turn(&root, &start).unwrap();
        assert_eq!(changed, ["libs/kept/a.txt"]);
    }

    #[test]
    fn worktree_changes_are_listed_against_the_base() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let created = create(&repo, &tmp.path().join("wt"), "Edit A", None).unwrap();
        assert_eq!(created.branch, "agent/edit-a");
        assert_eq!(created.base, "main");
        std::fs::write(created.path.join("a.txt"), "one\nTWO\nthree\n").unwrap();
        std::fs::write(created.path.join("new.txt"), "x\ny\n").unwrap();

        let got = changes(&created.path, &created.base_commit).unwrap();
        let summary: Vec<_> = got.iter().map(|c| (c.rel_path.as_str(), c.kind, c.added, c.removed)).collect();
        assert_eq!(summary, [("a.txt", ChangeKind::Modified, 2, 1), ("new.txt", ChangeKind::Added, 2, 0)]);
        let base_text = file_at(&created.path, &created.path.join("a.txt"), &created.base_commit).unwrap();
        assert_eq!(base_text.as_deref(), Some("one\ntwo\n"));

        // Changes already in the checkout drop out until they are edited again.
        let before = snapshot(&created.path).unwrap();
        std::fs::write(created.path.join("b.txt"), "b\n").unwrap();
        let rels = |c: Vec<AgentChange>| c.into_iter().map(|c| c.rel_path).collect::<Vec<_>>();
        let after = changes(&created.path, "HEAD").unwrap();
        assert_eq!(rels(without_untouched(after, &before)), ["b.txt"]);
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(created.path.join("new.txt"), "x\ny\nz\n").unwrap();
        let after = changes(&created.path, "HEAD").unwrap();
        assert_eq!(rels(without_untouched(after, &before)), ["b.txt", "new.txt"]);

        // A second task with the same title gets its own worktree.
        assert_eq!(create(&repo, &tmp.path().join("wt"), "Edit A", None).unwrap().branch, "agent/edit-a-2");
        remove(&repo, &tmp.path().join("wt"), &created.path).unwrap();
        assert!(!created.path.exists());
    }

    #[test]
    fn a_turn_copies_only_what_changed_since_the_last_one() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let store = tmp.path().join("store");
        let dir = store.join("task1.turn");
        let set = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<BTreeSet<_>>();
        let at = |turn: &TurnStart, rel: &str| {
            at_turn_start(&TurnRepos::of(&repo).unwrap().unwrap(), rel, turn, &dir).unwrap()
        };

        std::fs::write(repo.join("a.txt"), "turn 1\n").unwrap();
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        let first = start_turn(&repo, &dir).unwrap();
        assert_eq!(first.saved, set(&["a.txt", "b.txt"]));
        let b_key = first.copy_name("b.txt").unwrap();
        let b_hash = read_manifest(&dir).get(&b_key).cloned().unwrap();
        let b_blob = blob_path(&store, &b_hash).unwrap();
        // Overwriting the CAS blob proves a later turn reuses the existing manifest entry without re-hashing.
        std::fs::write(&b_blob, encode_blob(b"kept\n", "b.txt")).unwrap();

        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(repo.join("a.txt"), "turn two\n").unwrap();
        let second = start_turn(&repo, &dir).unwrap();
        assert_eq!(second.saved, set(&["a.txt", "b.txt"]));
        assert_eq!(at(&second, "a.txt").as_deref(), Some(&b"turn two\n"[..]));
        assert_eq!(at(&second, "b.txt").as_deref(), Some(&b"kept\n"[..]));
        // The first turn keeps its own copy of the file changed since.
        assert_eq!(at(&first, "a.txt").as_deref(), Some(&b"turn 1\n"[..]));

        // Back as committed: nothing to keep a copy of, and the committed text is the start.
        git(&repo, &["checkout", "--", "a.txt"]);
        let third = start_turn(&repo, &dir).unwrap();
        assert_eq!(third.saved, set(&["b.txt"]));
        assert_eq!(at(&third, "a.txt").as_deref(), Some(&b"base\n"[..]));

        // Dropping the earlier turns drops the manifest keys and unreferenced CAS blobs only they used.
        prune_turn_copies(&dir, [&third]);
        assert_eq!(read_manifest(&dir).len(), 1);
        assert_eq!(at(&third, "b.txt").as_deref(), Some(&b"kept\n"[..]));
        // Only b's blob remains in the CAS pool.
        let remaining_blobs: usize = std::fs::read_dir(blobs_root(&store))
            .unwrap()
            .flatten()
            .filter_map(|shard| std::fs::read_dir(shard.path()).ok())
            .map(|files| files.count())
            .sum();
        assert_eq!(remaining_blobs, 1);
    }

    #[test]
    fn cas_deduplicates_across_before_and_turn_and_compresses_text() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "init\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let repeated_text = "pub fn hello() { println!(\"world\"); }\n".repeat(200);
        std::fs::write(repo.join("big.rs"), &repeated_text).unwrap();
        let store = tmp.path().join("store");
        let before1 = store.join("task1.before");
        let turn1 = store.join("task1.turn");
        let before2 = store.join("task2.before");

        let snap = snapshot(&repo).unwrap();
        assert!(save_before(&repo, &snap, &before1).unwrap());
        assert!(save_before(&repo, &snap, &before2).unwrap());
        let turn = start_turn(&repo, &turn1).unwrap();
        assert!(turn.saved.contains("big.rs"));

        // All three manifests point to a single compressed blob on disk.
        let mut blob_files = Vec::new();
        for shard in std::fs::read_dir(blobs_root(&store)).unwrap().flatten() {
            for f in std::fs::read_dir(shard.path()).unwrap().flatten() {
                blob_files.push(f.path());
            }
        }
        assert_eq!(blob_files.len(), 1, "expected 1 deduplicated blob across 3 snapshots");
        let on_disk_len = std::fs::metadata(&blob_files[0]).unwrap().len() as usize;
        assert!(on_disk_len < repeated_text.len() / 4, "expected deflate compression for text blob");
        assert_eq!(saved_copy(&before1, "big.rs").as_deref(), Some(repeated_text.as_bytes()));
        assert_eq!(saved_copy(&before2, "big.rs").as_deref(), Some(repeated_text.as_bytes()));
        assert_eq!(
            at_turn_start(&TurnRepos::of(&repo).unwrap().unwrap(), "big.rs", &turn, &turn1).unwrap().as_deref(),
            Some(repeated_text.as_bytes())
        );

        // Removing all snapshot dirs and running GC removes every blob and the blobs folder.
        std::fs::remove_dir_all(&before1).unwrap();
        std::fs::remove_dir_all(&before2).unwrap();
        std::fs::remove_dir_all(&turn1).unwrap();
        assert_eq!(gc_unused_blobs(&store, None), 1);
        assert!(!blobs_root(&store).exists());
    }

    #[test]
    fn snapshot_budget_caps_files_and_prioritizes_source_over_media() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("init.txt"), "x").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        std::fs::write(repo.join("photo.jpg"), vec![0xffu8; 4096]).unwrap();
        std::fs::write(repo.join("main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(repo.join("lib.rs"), "pub fn a() {}\n").unwrap();

        let store = tmp.path().join("store");
        let before_dir = store.join("task.before");
        let snap = snapshot(&repo).unwrap();
        assert!(save_before_with_limits(&repo, &snap, &before_dir, 2, 1024 * 1024).unwrap());
        let manifest = read_manifest(&before_dir);
        assert_eq!(manifest.len(), 2);
        assert!(manifest.contains_key("main.rs"));
        assert!(manifest.contains_key("lib.rs"));
        assert!(!manifest.contains_key("photo.jpg"));
    }

    #[test]
    fn legacy_raw_snapshot_files_remain_readable() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("legacy.before");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(saved_name("old.txt")), b"legacy before").unwrap();
        assert_eq!(saved_copy(&dir, "old.txt").as_deref(), Some(&b"legacy before"[..]));
    }

    #[test]
    fn put_back_removes_new_name_before_writing_old_name_for_case_only_rename() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("A.txt"), "upper\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let dir = tmp.path().join("turn");
        let start = start_turn(&repo, &dir).unwrap();
        git(&repo, &["mv", "A.txt", "a.txt"]);
        let changed = changed_in_turn(&repo, &start).unwrap().1;
        let planned = rewind(&repo, &start, &dir, &changed).unwrap();
        put_back(planned, &BTreeMap::new(), None).unwrap();

        assert_eq!(std::fs::read_to_string(repo.join("A.txt")).unwrap(), "upper\n");
        let entries: Vec<String> = std::fs::read_dir(&repo)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != ".git")
            .collect();
        assert_eq!(entries, ["A.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_turns_start_is_found_through_another_spelling_of_the_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = dunce::canonicalize(tmp.path()).unwrap().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        std::fs::write(repo.join("a.txt"), "turn 1\n").unwrap();
        let dir = tmp.path().join("turn");
        let start = start_turn(&repo, &dir).unwrap();
        std::fs::write(repo.join("a.txt"), "turn 2\n").unwrap();
        std::fs::write(repo.join("new.txt"), "new\n").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        for at in [&repo, &link] {
            assert_eq!(turn_text(&repo, &at.join("a.txt"), &start, &dir).unwrap().as_deref(), Some("turn 1\n"));
            assert_eq!(turn_text(&repo, &at.join("new.txt"), &start, &dir).unwrap(), None);
        }
        assert!(turn_text(&repo, &tmp.path().join("elsewhere.txt"), &start, &dir).is_err());
    }

    #[test]
    fn commits_since_the_base_are_listed_with_their_files() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let created = create(&repo, &tmp.path().join("wt"), "Edit A", None).unwrap();
        assert!(commits(&created.path, &created.base_commit, &created.base_commit).unwrap().is_empty());

        std::fs::write(created.path.join("a.txt"), "one\ntwo\n").unwrap();
        git(&created.path, &["add", "."]);
        git(&created.path, &["commit", "-q", "-m", "change a"]);
        std::fs::write(created.path.join("b.txt"), "b\n").unwrap();
        git(&created.path, &["add", "."]);
        git(&created.path, &["commit", "-q", "-m", "add b"]);

        let head = head_of(&created.path).unwrap().1;
        let log = commits(&created.path, &created.base_commit, &head).unwrap();
        assert_eq!(log.iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(), ["add b", "change a"]);
        assert_eq!(log[0].files.iter().map(|f| f.rel_path.as_str()).collect::<Vec<_>>(), ["b.txt"]);
        assert_eq!((log[0].files[0].added, log[0].files[0].removed), (1, 0));
        assert_eq!(log[1].files.iter().map(|f| f.rel_path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
        assert_eq!((log[1].files[0].added, log[1].files[0].removed), (1, 0));
        assert!(log.iter().all(|c| c.parent.is_some() && !c.message.is_empty()));

        // Nothing is uncommitted after the commits; editing a committed file brings it back.
        let at = TaskBase::Worktree { cwd: created.path.clone(), base: created.base_commit.clone() };
        let grouped = at.grouped_changes(&BTreeMap::new()).unwrap();
        assert!(grouped.uncommitted.is_empty());
        assert_eq!(grouped.commits.len(), 2);
        std::fs::write(created.path.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let grouped = at.grouped_changes(&BTreeMap::new()).unwrap();
        assert_eq!(grouped.uncommitted.iter().map(|c| c.rel_path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
        assert_eq!(grouped.commits.len(), 2);
    }

    #[test]
    fn a_rename_in_a_commit_keeps_its_old_path() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let base = head_of(&repo).unwrap().1;

        std::fs::rename(repo.join("a.txt"), repo.join("b.txt")).unwrap();
        std::fs::write(repo.join("b.txt"), "one\ntwo\nthree\nfour\nFIVE\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "rename a"]);

        let head = head_of(&repo).unwrap().1;
        let log = commits(&repo, &base, &head).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].files.len(), 1);
        assert_eq!(log[0].files[0].rel_path, "b.txt");
        assert_eq!(log[0].files[0].old_path.as_deref(), Some("a.txt"));
        assert_eq!(log[0].files[0].kind, ChangeKind::Renamed);
    }

    #[test]
    fn a_local_task_has_no_commits() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();

        let at = TaskBase::Local { cwd: repo.clone(), start: None };
        let grouped = at.grouped_changes(&BTreeMap::new()).unwrap();
        assert!(grouped.commits.is_empty());
        assert_eq!(grouped.uncommitted.iter().map(|c| c.rel_path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
    }

    #[test]
    fn a_broken_worktree_registration_still_leaves_a_deletable_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        // A pruned registration (the repository moved, `git worktree prune` ran).
        let created = create(&repo, &tmp.path().join("wt"), "Edit A", None).unwrap();
        let registration = repo.join(".git/worktrees").join(created.path.file_name().unwrap());
        std::fs::remove_dir_all(registration).unwrap();
        remove(&repo, &tmp.path().join("wt"), &created.path).unwrap();
        assert!(!created.path.exists());

        // A deleted `.git` file in the worktree itself.
        let created = create(&repo, &tmp.path().join("wt"), "Edit B", None).unwrap();
        std::fs::remove_file(created.path.join(".git")).unwrap();
        remove(&repo, &tmp.path().join("wt"), &created.path).unwrap();
        assert!(!created.path.exists());

        // A folder outside the worktrees directory is never deleted by hand.
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("keep.txt"), "x\n").unwrap();
        assert!(remove(&repo, &tmp.path().join("wt"), &elsewhere).is_err());
        assert!(elsewhere.join("keep.txt").exists());
    }

    fn accept_repo() -> (tempfile::TempDir, PathBuf, Created) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        // Hermetic line endings: a machine with `core.autocrlf=true` would check
        // the fixtures and the worktree out as CRLF.
        git(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(repo.join("gone.txt"), "bye\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let created = create(&repo, &tmp.path().join("wt"), "Edit A", None).unwrap();
        (tmp, repo, created)
    }

    fn listed(cwd: &Path, base: &str) -> Vec<AgentChange> {
        without_untouched(changes(cwd, base).unwrap(), &BTreeMap::new())
    }

    #[test]
    fn accept_moves_a_renamed_file_and_maps_paths_from_a_project_folder() {
        let (_tmp, repo, created) = accept_repo();
        std::fs::create_dir(created.path.join("app")).unwrap();
        git(&created.path, &["mv", "a.txt", "app/moved.txt"]);
        std::fs::write(created.path.join("app/new.txt"), "n\n").unwrap();
        git(&created.path, &["add", "."]);
        git(&created.path, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "move"]);

        // The task's project is the repository's `app` folder.
        let project = repo.join("app");
        std::fs::create_dir(&project).unwrap();
        let changes = listed(&created.path, &created.base_commit);
        let outcome = accept(&project, &created.path, &created.base_commit, &changes).unwrap();
        assert!(outcome.skipped.is_empty(), "{:?}", outcome.skipped);
        assert_eq!(std::fs::read_to_string(repo.join("app/moved.txt")).unwrap(), "one\ntwo\n");
        assert_eq!(std::fs::read_to_string(repo.join("app/new.txt")).unwrap(), "n\n");
        assert!(!repo.join("a.txt").exists(), "the rename's old path is gone");
        assert!(!repo.join("app/app").exists());
    }

    #[test]
    fn accept_treats_a_crlf_checkout_of_the_base_as_unchanged() {
        let (_tmp, repo, created) = accept_repo();
        // The checkout holds the committed text with CRLF line ends, as core.autocrlf leaves it.
        std::fs::write(repo.join("a.txt"), "one\r\ntwo\r\n").unwrap();
        std::fs::write(created.path.join("a.txt"), "one\nTWO\n").unwrap();
        git(&created.path, &["mv", "gone.txt", "kept.txt"]);
        std::fs::write(repo.join("gone.txt"), "bye\r\n").unwrap();
        let changes = listed(&created.path, &created.base_commit);
        let outcome = accept(&repo, &created.path, &created.base_commit, &changes).unwrap();
        assert!(outcome.skipped.is_empty(), "{:?}", outcome.skipped);
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\nTWO\n");
        assert!(repo.join("kept.txt").exists() && !repo.join("gone.txt").exists());
    }

    #[test]
    fn accept_applies_a_case_only_rename() {
        let (_tmp, repo, created) = accept_repo();
        git(&created.path, &["mv", "a.txt", "A.txt"]);
        let changes = listed(&created.path, &created.base_commit);
        let outcome = accept(&repo, &created.path, &created.base_commit, &changes).unwrap();
        assert!(outcome.skipped.is_empty(), "{:?}", outcome.skipped);
        let names: Vec<_> = std::fs::read_dir(&repo)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.eq_ignore_ascii_case("a.txt"))
            .collect();
        assert_eq!(names, ["A.txt"]);
    }

    #[test]
    fn a_case_only_rename_keeps_a_file_the_checkout_has_at_the_new_name() {
        let (_tmp, repo, created) = accept_repo();
        std::fs::write(repo.join("A.txt"), "mine\n").unwrap();
        if std::fs::read_to_string(repo.join("a.txt")).unwrap() == "mine\n" {
            eprintln!("this disk doesn't tell a.txt from A.txt; nothing to check");
            return;
        }
        git(&created.path, &["mv", "a.txt", "A.txt"]);
        let changes = listed(&created.path, &created.base_commit);
        let outcome = accept(&repo, &created.path, &created.base_commit, &changes).unwrap();
        assert_eq!(outcome.skipped.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(), ["A.txt"]);
        assert_eq!(std::fs::read_to_string(repo.join("A.txt")).unwrap(), "mine\n");
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\ntwo\n");
    }

    #[cfg(unix)]
    #[test]
    fn accept_leaves_a_checkout_file_it_cannot_read() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, repo, created) = accept_repo();
        std::fs::write(created.path.join("new.txt"), "task\n").unwrap();
        std::fs::write(repo.join("new.txt"), "mine\n").unwrap();
        std::fs::set_permissions(repo.join("new.txt"), std::fs::Permissions::from_mode(0o200)).unwrap();
        if std::fs::read(repo.join("new.txt")).is_ok() {
            eprintln!("running as a user that reads any file; nothing to check");
            return;
        }
        let changes = listed(&created.path, &created.base_commit);
        let outcome = accept(&repo, &created.path, &created.base_commit, &changes).unwrap();
        std::fs::set_permissions(repo.join("new.txt"), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(outcome.skipped.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(), ["new.txt"]);
        assert_eq!(std::fs::read_to_string(repo.join("new.txt")).unwrap(), "mine\n");
    }

    #[cfg(windows)]
    #[test]
    fn accept_does_not_write_into_the_checkouts_git_folder_through_its_short_name() {
        let (_tmp, repo, created) = accept_repo();
        if !repo.join("GIT~1").join("HEAD").is_file() {
            eprintln!("8.3 short names are disabled on this volume; nothing to check");
            return;
        }
        // Written in the worktree under the name the checkout's `.git` folder also has.
        let wt = &created.path;
        std::fs::rename(wt.join(".git"), wt.join("gitfile")).unwrap();
        std::fs::create_dir_all(wt.join("GIT~1").join("hooks")).unwrap();
        std::fs::write(wt.join("GIT~1").join("hooks").join("pre-commit"), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::rename(wt.join("gitfile"), wt.join(".git")).unwrap();
        std::fs::write(wt.join("a.txt"), "one\nTWO\n").unwrap();

        let changes = listed(wt, &created.base_commit);
        assert!(changes.iter().any(|c| c.rel_path == "GIT~1/hooks/pre-commit"), "control: git lists it");
        let outcome = accept(&repo, wt, &created.base_commit, &changes).unwrap();
        assert!(!repo.join(".git").join("hooks").join("pre-commit").exists(), "{outcome:?}");
        assert_eq!(outcome.accepted, ["a.txt"]);
        assert_eq!(outcome.skipped.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(), ["GIT~1/hooks/pre-commit"]);
    }

    #[test]
    fn accept_refuses_paths_that_lead_into_git_metadata_under_any_spelling() {
        let (tmp, repo, _created) = accept_repo();
        let checkout = Confined::new(&repo, Repo::discover(&repo).unwrap().as_ref()).unwrap();
        for rel in [
            ".git/hooks/pre-commit",
            ".GIT/hooks/pre-commit",
            ".git./hooks/pre-commit",
            ".git /hooks/pre-commit",
            ".git::$INDEX_ALLOCATION/hooks/pre-commit",
            "sub/.git/config",
            "../outside.txt",
        ] {
            assert!(!checkout.allows(rel), "{rel}");
        }
        assert!(checkout.allows("src/new.txt"));
        assert!(checkout.allows(".github/workflows/ci.yml"));

        // git's folder under another name inside the tree (`--separate-git-dir`).
        let separate = tmp.path().join("separate");
        std::fs::create_dir(&separate).unwrap();
        git(&separate, &["init", "-q", "--separate-git-dir", "meta", "-b", "main"]);
        let side = Confined::new(&separate, Repo::discover(&separate).unwrap().as_ref()).unwrap();
        assert!(!side.allows("meta/hooks/pre-commit"));
        assert!(side.allows("metadata.txt"));
    }

    /// A link the task left in its worktree, or a linked folder in the checkout: neither is followed.
    #[test]
    fn accept_does_not_follow_links_on_either_side() {
        let (tmp, repo, created) = accept_repo();
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret\n").unwrap();
        // A folder link in the checkout (a junction on Windows, which needs no privilege).
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, repo.join("linked")).unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(repo.join("linked"))
                .arg(&outside)
                .output()
                .unwrap()
                .status
                .success()
        );
        std::fs::create_dir(created.path.join("linked")).unwrap();
        std::fs::write(created.path.join("linked/new.txt"), "x\n").unwrap();
        std::fs::write(created.path.join("a.txt"), "one\nTWO\n").unwrap();
        // A file link in the worktree, where the platform lets this user create one.
        #[cfg(unix)]
        let file_link = std::os::unix::fs::symlink(outside.join("secret.txt"), created.path.join("copied.txt"));
        #[cfg(windows)]
        let file_link = std::os::windows::fs::symlink_file(outside.join("secret.txt"), created.path.join("copied.txt"));
        if let Err(e) = &file_link {
            eprintln!("no file link ({e}); checking the folder link only");
        }

        let changes: Vec<_> = listed(&created.path, &created.base_commit);
        let outcome = accept(&repo, &created.path, &created.base_commit, &changes).unwrap();
        assert!(!outside.join("new.txt").exists(), "{outcome:?}");
        assert!(!repo.join("copied.txt").exists(), "{outcome:?}");
        assert!(outcome.accepted.contains(&"a.txt".to_owned()));
        let refused: Vec<_> = outcome.skipped.iter().map(|s| s.path.as_str()).collect();
        if file_link.is_ok() {
            assert_eq!(refused, ["copied.txt", "linked/new.txt"]);
        } else {
            assert_eq!(refused, ["linked/new.txt"]);
        }
    }

    #[test]
    fn accept_copies_new_modified_and_deleted_files_into_the_checkout() {
        let (_tmp, repo, created) = accept_repo();
        std::fs::write(created.path.join("a.txt"), "one\nTWO\n").unwrap();
        std::fs::write(created.path.join("new.txt"), "x\n").unwrap();
        std::fs::remove_file(created.path.join("gone.txt")).unwrap();

        let outcome =
            accept(&repo, &created.path, &created.base_commit, &listed(&created.path, &created.base_commit)).unwrap();
        assert!(outcome.skipped.is_empty());
        assert_eq!(outcome.accepted, ["a.txt", "gone.txt", "new.txt"]);
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\nTWO\n");
        assert_eq!(std::fs::read_to_string(repo.join("new.txt")).unwrap(), "x\n");
        assert!(!repo.join("gone.txt").exists());

        // Accepting again changes nothing: the checkout already matches.
        let again =
            accept(&repo, &created.path, &created.base_commit, &listed(&created.path, &created.base_commit)).unwrap();
        assert!(again.skipped.is_empty());
        assert_eq!(again.accepted, ["a.txt", "gone.txt", "new.txt"]);
    }

    #[test]
    fn a_local_task_goes_back_to_its_start_unless_the_user_committed_on_top_of_it() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        let local = |start: Option<&str>| TaskBase::Local { cwd: repo.clone(), start: start.map(str::to_owned) };
        let head = || head_of(&repo).unwrap().1;
        let commit = |name: &str| {
            std::fs::write(repo.join(name), "x\n").unwrap();
            git(&repo, &["add", "."]);
            git(&repo, &["commit", "-q", "-m", name]);
            head_of(&repo).unwrap().1
        };

        assert_eq!(local(None).rev().unwrap(), None, "no commits yet");
        let first = commit("a.txt");
        assert_eq!(local(None).rev().unwrap(), Some(first.clone()), "an imported session: HEAD");
        let start = commit("b.txt");
        assert_eq!(local(Some(&start)).rev().unwrap(), Some(start.clone()), "HEAD where it started");
        let ahead = commit("c.txt");
        assert_eq!(local(Some(&start)).rev().unwrap(), Some(ahead), "committed on top: HEAD");
        git(&repo, &["reset", "-q", "--soft", &first]);
        assert_eq!(local(Some(&start)).rev().unwrap(), Some(start.clone()), "moved back: the start");
        git(&repo, &["checkout", "-q", "-b", "side"]);
        commit("d.txt");
        assert_eq!(local(Some(&start)).rev().unwrap(), Some(start.clone()), "another branch: the start");
        let gone = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(local(Some(gone)).rev().unwrap(), Some(head()), "an unknown start: HEAD");
        let worktree = TaskBase::Worktree { cwd: repo.clone(), base: start.clone() };
        assert_eq!(worktree.rev().unwrap(), Some(start));
    }

    #[test]
    fn accept_leaves_files_the_checkout_changed_itself() {
        let (_tmp, repo, created) = accept_repo();
        std::fs::write(created.path.join("a.txt"), "one\nTWO\n").unwrap();
        std::fs::write(created.path.join("gone.txt"), "bye\nbye\n").unwrap();
        std::fs::write(repo.join("a.txt"), "one\nMINE\n").unwrap();

        let outcome =
            accept(&repo, &created.path, &created.base_commit, &listed(&created.path, &created.base_commit)).unwrap();
        assert_eq!(outcome.accepted, ["gone.txt"]);
        assert_eq!(outcome.skipped.len(), 1);
        assert_eq!(outcome.skipped[0].path, "a.txt");
        assert!(!outcome.skipped[0].reason.is_empty());
        // The user's own edit survives; the other file comes over.
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\nMINE\n");
        assert_eq!(std::fs::read_to_string(repo.join("gone.txt")).unwrap(), "bye\nbye\n");
    }

    #[test]
    fn a_turn_changed_the_files_whose_state_moved() {
        let start: BTreeMap<String, Stamp> =
            [("edited", Some((1, 1))), ("same", Some((2, 2))), ("reverted", Some((3, 3)))]
                .into_iter()
                .map(|(p, s)| (p.to_owned(), s))
                .collect();
        let end: BTreeMap<String, Stamp> = [("edited", Some((1, 9))), ("same", Some((2, 2))), ("new", Some((4, 4)))]
            .into_iter()
            .map(|(p, s)| (p.to_owned(), s))
            .collect();
        let mut changed = changed_between(&start, &end);
        changed.sort();
        assert_eq!(changed, ["edited", "new", "reverted"]);
    }

    #[test]
    fn owned_worktree_cleanup_preserves_subproject_cwd_catches_staged_changes_and_verifies_ownership() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let sub = repo.join("packages").join("subapp");
        std::fs::create_dir_all(&sub).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("root.txt"), "root\n").unwrap();
        std::fs::write(sub.join("index.ts"), "export const x = 1;\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let wt_dir = tmp.path().join("wt");
        let created = create_for_task(&sub, &wt_dir, "task-1", "Sub Audit", None).unwrap();
        assert_eq!(
            dunce::canonicalize(&created.cwd).unwrap(),
            dunce::canonicalize(&created.path).unwrap().join("packages").join("subapp"),
            "project-relative cwd inside parent repo must be preserved inside worktree"
        );

        // Wrong task_id is refused and keeps the checkout untouched.
        assert!(
            remove_owned_automation_worktree(
                &sub,
                &wt_dir,
                &created.cwd,
                "wrong-task",
                Some(&created.base_commit),
                true,
            )
            .is_err()
        );
        assert!(created.path.exists());

        // Staged-only change (index differs from HEAD while working tree matches HEAD!) is NOT clean!
        std::fs::write(created.cwd.join("index.ts"), "export const x = 2;\n").unwrap();
        git(&created.path, &["add", "packages/subapp/index.ts"]);
        std::fs::write(created.cwd.join("index.ts"), "export const x = 1;\n").unwrap();
        let removed_staged =
            remove_owned_automation_worktree(&sub, &wt_dir, &created.cwd, "task-1", Some(&created.base_commit), true)
                .unwrap();
        assert!(!removed_staged, "staged-only index change must prevent zero-diff worktree GC");
        assert!(created.path.exists());

        // Reset index back to HEAD -> zero-diff GC removes the worktree via non-forced `git worktree remove`.
        git(&created.path, &["reset", "-q", "HEAD", "--", "packages/subapp/index.ts"]);
        let removed_clean =
            remove_owned_automation_worktree(&sub, &wt_dir, &created.cwd, "task-1", Some(&created.base_commit), true)
                .unwrap();
        assert!(removed_clean);
        assert!(!created.path.exists());

        // Foreign / manually created git worktree inside `wt_dir` without ownership marker is NEVER deleted.
        let manual_wt = wt_dir.join("foreign");
        git(&repo, &["worktree", "add", "-q", "-b", "manual-branch", manual_wt.to_str().unwrap(), "HEAD"]);
        assert!(
            remove_owned_automation_worktree(&repo, &wt_dir, &manual_wt, "task-2", Some(&created.base_commit), false,)
                .is_err()
        );
        assert!(manual_wt.exists(), "worktree without OpenIDEA ownership marker must never be deleted");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_subproject_cwd_escaping_worktree_is_rejected_on_create_and_reuse() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "nope\n").unwrap();

        let repo = tmp.path().join("repo");
        let packages = repo.join("packages");
        std::fs::create_dir_all(&packages).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "core.autocrlf", "false"]);

        // 1a. Direct symlink pointing outside git is rejected immediately.
        let escape_link = packages.join("escape");
        std::os::unix::fs::symlink(&outside, &escape_link).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "symlink escape"]);

        let wt_dir = tmp.path().join("wt");
        assert!(create_for_task(&escape_link, &wt_dir, "task-escape-direct", "Escape", None).is_err());

        // 1b. Committed symlink in `HEAD` (`packages/tricky -> ../../outside`) while the main
        //     checkout temporarily has a real directory at `packages/tricky`: `git worktree add`
        //     checks out `HEAD`'s symlink inside the worktree, and `verify_confined_worktree_subdir`
        //     must catch the escape and clean up the worktree!
        let tricky = packages.join("tricky");
        std::os::unix::fs::symlink(&outside, &tricky).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "committed tricky symlink"]);
        std::fs::remove_file(&tricky).unwrap();
        std::fs::create_dir_all(&tricky).unwrap();

        let Err(err) = create_for_task(&tricky, &wt_dir, "task-escape-head", "Tricky", None) else {
            panic!("expected committed symlink escaping worktree root to be rejected");
        };
        assert!(
            err.to_string().contains("outside worktree") || err.to_string().contains("escapes worktree root"),
            "unexpected error for committed symlink cwd: {err}"
        );

        // 2. Normal directory at creation time, later replaced with an escaping symlink before reuse,
        //    must be rejected by `verify_confined_worktree_cwd`!
        let legit_sub = packages.join("legit");
        std::fs::create_dir_all(&legit_sub).unwrap();
        std::fs::write(legit_sub.join("ok.txt"), "ok\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "legit sub"]);

        let created = create_for_task(&legit_sub, &wt_dir, "task-reuse", "Legit", None).unwrap();
        let verified = super::verify_confined_worktree_cwd(&wt_dir, &created.cwd).unwrap();
        assert!(verified.starts_with(dunce::canonicalize(&created.path).unwrap()));

        std::fs::remove_dir_all(&created.cwd).unwrap();
        std::os::unix::fs::symlink(&outside, &created.cwd).unwrap();
        let reuse_err = super::verify_confined_worktree_cwd(&wt_dir, &created.cwd).unwrap_err();
        assert!(
            reuse_err.to_string().contains("outside worktree") || reuse_err.to_string().contains("escapes"),
            "symlink swap on worktree reuse must be rejected: {reuse_err}"
        );
    }

    #[test]
    fn reuse_for_task_validates_confinement_and_repo_membership() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let other = tmp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        git(&other, &["init", "-q", "-b", "main"]);
        std::fs::write(other.join("b.txt"), "world\n").unwrap();
        git(&other, &["add", "."]);
        git(&other, &["commit", "-q", "-m", "init other"]);

        let wt_dir = tmp.path().join("wt");
        let created = create_for_task(&repo, &wt_dir, "task-1", "Feature work", None).unwrap();

        // Reusing a managed worktree of the same repository succeeds and reports its live branch.
        let reused = super::reuse_for_task(&repo, &wt_dir, &created.cwd).unwrap();
        assert_eq!(reused.cwd, created.cwd);
        assert_eq!(reused.branch, created.branch);
        assert_eq!(reused.base_commit, created.base_commit);

        // Paths outside `worktrees_dir` are rejected.
        assert!(super::reuse_for_task(&repo, &wt_dir, &repo).is_err());

        // Worktrees belonging to a different repository are rejected.
        let other_wt = create_for_task(&other, &wt_dir, "task-2", "Other work", None).unwrap();
        assert!(super::reuse_for_task(&repo, &wt_dir, &other_wt.cwd).is_err());
    }

    #[test]
    fn checkout_branch_creates_and_switches_branches_in_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let wt_dir = tmp.path().join("wt");
        let created = create_for_task(&repo, &wt_dir, "task-1", "Feature work", None).unwrap();

        let (branch, head_commit, outcome) = super::checkout_branch(&created.cwd, "feat/follow-up", true).unwrap();
        assert_eq!(outcome, ide_vcs::CheckoutOutcome::Done);
        assert_eq!(branch, "feat/follow-up");
        assert_eq!(head_commit.as_deref(), Some(created.base_commit.as_str()));

        let (back, back_commit, outcome) = super::checkout_branch(&created.cwd, &created.branch, false).unwrap();
        assert_eq!(outcome, ide_vcs::CheckoutOutcome::Done);
        assert_eq!(back, created.branch);
        assert_eq!(back_commit.as_deref(), Some(created.base_commit.as_str()));
    }

    #[test]
    fn reuse_for_task_resolves_subdir_consistently_and_rejects_standalone_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let sub = repo.join("packages").join("app");
        std::fs::create_dir_all(&sub).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(sub.join("a.txt"), "hello\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let wt_dir = tmp.path().join("wt");
        let created = create_for_task(&sub, &wt_dir, "task-sub", "Subdir work", None).unwrap();
        assert!(created.cwd.ends_with(Path::new("packages").join("app")));

        // Passing either the worktree root or the subdir cwd resolves to the same subdir cwd.
        let reused_from_root = super::reuse_for_task(&sub, &wt_dir, &created.path).unwrap();
        assert_eq!(reused_from_root.cwd, created.cwd);
        assert_eq!(reused_from_root.path, dunce::canonicalize(&created.path).unwrap());

        let reused_from_sub = super::reuse_for_task(&sub, &wt_dir, &created.cwd).unwrap();
        assert_eq!(reused_from_sub.cwd, created.cwd);

        // `shared_worktree_root` matches root and subdir (and mixed casing on Windows).
        assert_eq!(
            super::shared_worktree_root(&wt_dir, &created.path),
            super::shared_worktree_root(&wt_dir, &created.cwd)
        );
        #[cfg(windows)]
        {
            let upper = PathBuf::from(created.cwd.to_string_lossy().to_uppercase());
            assert_eq!(
                super::shared_worktree_root(&wt_dir, &created.path),
                super::shared_worktree_root(&wt_dir, &upper)
            );
        }

        // A standalone repo placed directly inside `worktrees_dir` (not a linked worktree) is rejected.
        let standalone = wt_dir.join("standalone");
        std::fs::create_dir_all(&standalone).unwrap();
        git(&standalone, &["init", "-q", "-b", "main"]);
        std::fs::write(standalone.join("x.txt"), "x\n").unwrap();
        git(&standalone, &["add", "."]);
        git(&standalone, &["commit", "-q", "-m", "standalone"]);
        assert!(super::reuse_for_task(&standalone, &wt_dir, &standalone).is_err());
    }
}
