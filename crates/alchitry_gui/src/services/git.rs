use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use alchitry_toolchain::{GitBinary, locate_git};

const DEFAULT_GITIGNORE: &str = "\
# Alchitry Labs build artifacts and workspace state
build/
workspace.json

# OS and FPGA tool temporary files
.DS_Store
Thumbs.db
*.jou
*.log
*.str
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GitStatusKind {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    TypeChanged,
    Conflicted,
}

impl GitStatusKind {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Untracked => "?",
            Self::TypeChanged => "T",
            Self::Conflicted => "U",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Modified => "Modified",
            Self::Added => "Added",
            Self::Deleted => "Deleted",
            Self::Renamed => "Renamed",
            Self::Untracked => "Untracked",
            Self::TypeChanged => "Type changed",
            Self::Conflicted => "Conflicted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitFileEntry {
    pub(crate) path: String,
    pub(crate) old_path: Option<String>,
    pub(crate) index_status: Option<GitStatusKind>,
    pub(crate) worktree_status: Option<GitStatusKind>,
}

impl GitFileEntry {
    pub(crate) fn is_staged(&self) -> bool {
        self.index_status.is_some()
    }

    pub(crate) fn is_unstaged(&self) -> bool {
        self.worktree_status.is_some()
    }

    pub(crate) fn is_untracked(&self) -> bool {
        self.index_status.is_none() && self.worktree_status == Some(GitStatusKind::Untracked)
    }

    pub(crate) fn primary_status(&self) -> GitStatusKind {
        self.worktree_status
            .or(self.index_status)
            .unwrap_or(GitStatusKind::Modified)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitBranchInfo {
    pub(crate) name: String,
    pub(crate) is_current: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitCommitInfo {
    pub(crate) oid: String,
    pub(crate) short_oid: String,
    pub(crate) subject: String,
    pub(crate) author: String,
    pub(crate) date_short: String,
    pub(crate) relative_time: String,
    pub(crate) is_head: bool,
    pub(crate) is_merge: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GitLineChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GitLineChange {
    pub(crate) kind: GitLineChangeKind,
    /// 0-based inclusive start line index in the current document.
    /// For [`GitLineChangeKind::Deleted`], this is the line index before which
    /// lines were removed (or `line_count` when removed at the end of the file).
    pub(crate) start_line: usize,
    /// 0-based exclusive end line index in the current document.
    /// Equals `start_line` for [`GitLineChangeKind::Deleted`].
    pub(crate) end_line: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GitRepoSnapshot {
    pub(crate) git_available: bool,
    pub(crate) git_version: Option<String>,
    pub(crate) repo_root: Option<PathBuf>,
    pub(crate) branch: Option<String>,
    pub(crate) detached: bool,
    pub(crate) head_oid: Option<String>,
    pub(crate) has_commits: bool,
    pub(crate) branches: Vec<GitBranchInfo>,
    pub(crate) commits: Vec<GitCommitInfo>,
    pub(crate) files: Vec<GitFileEntry>,
    pub(crate) error: Option<String>,
}

impl GitRepoSnapshot {
    pub(crate) fn staged_count(&self) -> usize {
        self.files.iter().filter(|file| file.is_staged()).count()
    }

    pub(crate) fn is_repo(&self) -> bool {
        self.repo_root.is_some()
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct GitWorkspaceState {
    pub(crate) binary: Option<GitBinary>,
    pub(crate) snapshot: Arc<GitRepoSnapshot>,
    pub(crate) revision: u64,
    /// Cached `HEAD` contents keyed by canonical (or normalized) file path.
    /// `None` value means the file is not present in `HEAD` (e.g. untracked or
    /// unborn repo).
    pub(crate) head_contents: HashMap<PathBuf, Option<String>>,
}

impl GitWorkspaceState {
    pub(crate) fn head_content_for(&self, path: &Path) -> Option<Option<&str>> {
        let key = normalize_cache_path(path);
        self.head_contents
            .get(&key)
            .map(|content| content.as_deref())
    }
}

pub(crate) fn normalize_cache_path(path: &Path) -> PathBuf {
    alchitry_toolchain::canonicalize_path(path).unwrap_or_else(|_| path.to_path_buf())
}

fn run_git_bytes(binary: &GitBinary, cwd: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut command = binary.command();
    command
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args);
    let output = command
        .output()
        .map_err(|error| format!("Failed to run git: {error}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if !stderr.is_empty() {
            Err(stderr)
        } else {
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !stdout.is_empty() {
                Err(stdout)
            } else {
                Err(format!(
                    "git {} failed with status {}",
                    args.first().copied().unwrap_or_default(),
                    output.status
                ))
            }
        }
    }
}

fn run_git_text(binary: &GitBinary, cwd: &Path, args: &[&str]) -> Result<String, String> {
    let bytes = run_git_bytes(binary, cwd, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(crate) fn resolve_git() -> Option<GitBinary> {
    locate_git()
}

/// Initializes a new Git repository in `project_dir` and creates a default
/// `.gitignore` if one does not already exist.
pub(crate) fn init_repo(project_dir: &Path, binary: &GitBinary) -> Result<(), String> {
    run_git_text(binary, project_dir, &["init"])?;
    let gitignore = project_dir.join(".gitignore");
    if !gitignore.exists() {
        fs::write(&gitignore, DEFAULT_GITIGNORE).map_err(|error| {
            format!("Repository initialized, but could not write .gitignore: {error}")
        })?;
    }
    Ok(())
}

/// Initializes a new Git repository in `project_dir`, creates a default
/// `.gitignore` if absent, stages all project files, and creates an initial
/// commit with `message`.
pub(crate) fn init_repo_with_initial_commit(
    project_dir: &Path,
    message: &str,
    binary: &GitBinary,
) -> Result<(), String> {
    init_repo(project_dir, binary)?;
    stage_all(project_dir, binary)?;

    let mut args = Vec::new();
    let has_name = run_git_text(binary, project_dir, &["config", "--get", "user.name"])
        .is_ok_and(|value| !value.trim().is_empty());
    let has_email = run_git_text(binary, project_dir, &["config", "--get", "user.email"])
        .is_ok_and(|value| !value.trim().is_empty());
    if !has_name {
        args.extend(["-c", "user.name=Alchitry Labs"]);
    }
    if !has_email {
        args.extend(["-c", "user.email=alchitry@localhost"]);
    }
    args.extend(["commit", "-m", message]);
    run_git_text(binary, project_dir, &args)?;
    Ok(())
}

/// Loads a full snapshot of the Git repository status for `project_dir`.
pub(crate) fn load_snapshot(
    project_dir: Option<&Path>,
    binary: Option<&GitBinary>,
) -> GitRepoSnapshot {
    let Some(binary) = binary else {
        return GitRepoSnapshot {
            git_available: false,
            ..Default::default()
        };
    };
    let git_version = binary.version();
    let Some(project_dir) = project_dir else {
        return GitRepoSnapshot {
            git_available: true,
            git_version,
            ..Default::default()
        };
    };
    if !project_dir.is_dir() {
        return GitRepoSnapshot {
            git_available: true,
            git_version,
            ..Default::default()
        };
    }

    let Ok(toplevel) = run_git_text(binary, project_dir, &["rev-parse", "--show-toplevel"]) else {
        return GitRepoSnapshot {
            git_available: true,
            git_version,
            ..Default::default()
        };
    };
    let repo_root = normalize_cache_path(Path::new(toplevel.trim()));

    let head_oid = run_git_text(binary, &repo_root, &["rev-parse", "--verify", "HEAD"])
        .ok()
        .map(|oid| oid.trim().to_owned())
        .filter(|oid| !oid.is_empty());
    let has_commits = head_oid.is_some();

    let (branch, detached) =
        match run_git_text(binary, &repo_root, &["symbolic-ref", "--short", "HEAD"]) {
            Ok(name) if !name.trim().is_empty() => (Some(name.trim().to_owned()), false),
            _ => match run_git_text(binary, &repo_root, &["rev-parse", "--short", "HEAD"]) {
                Ok(short) if !short.trim().is_empty() => (Some(short.trim().to_owned()), true),
                _ => (None, false),
            },
        };

    let mut branches = run_git_text(binary, &repo_root, &["branch", "--format=%(refname:short)"])
        .ok()
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(|name| GitBranchInfo {
                    is_current: !detached && branch.as_deref() == Some(name),
                    name: name.to_owned(),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    // Ensure an unborn branch (fresh `git init` before the first commit) still
    // appears in the branch list.
    if !detached
        && let Some(current) = &branch
        && !branches.iter().any(|item| item.name == *current)
    {
        branches.insert(
            0,
            GitBranchInfo {
                name: current.clone(),
                is_current: true,
            },
        );
    }

    let commits = if has_commits {
        load_commits(&repo_root, head_oid.as_deref(), binary)
    } else {
        Vec::new()
    };

    let (files, error) = match run_git_bytes(
        binary,
        &repo_root,
        &["status", "--porcelain=v1", "-z", "-uall"],
    ) {
        Ok(bytes) => (parse_porcelain_z(&bytes), None),
        Err(error) => (Vec::new(), Some(error)),
    };

    GitRepoSnapshot {
        git_available: true,
        git_version,
        repo_root: Some(repo_root),
        branch,
        detached,
        head_oid,
        has_commits,
        branches,
        commits,
        files,
        error,
    }
}

const MAX_COMMIT_HISTORY: &str = "200";

fn load_commits(
    repo_root: &Path,
    head_oid: Option<&str>,
    binary: &GitBinary,
) -> Vec<GitCommitInfo> {
    run_git_text(
        binary,
        repo_root,
        &[
            "log",
            "-n",
            MAX_COMMIT_HISTORY,
            "--format=%H%x1f%h%x1f%s%x1f%an%x1f%cs%x1f%cr%x1f%P%x1e",
        ],
    )
    .ok()
    .map(|text| parse_commit_log(&text, head_oid))
    .unwrap_or_default()
}

pub(crate) fn parse_commit_log(text: &str, head_oid: Option<&str>) -> Vec<GitCommitInfo> {
    text.split('\x1e')
        .filter_map(|record| {
            let record = record.trim_start_matches(['\r', '\n']);
            if record.is_empty() {
                return None;
            }
            let mut fields = record.split('\x1f');
            let oid = fields.next()?.trim().to_owned();
            if oid.is_empty() {
                return None;
            }
            let short_oid = fields.next()?.trim().to_owned();
            let subject = fields.next()?.to_owned();
            let author = fields.next()?.to_owned();
            let date_short = fields.next()?.trim().to_owned();
            let relative_time = fields.next()?.trim().to_owned();
            let parents = fields.next().unwrap_or_default();
            let is_merge = parents.split_whitespace().count() > 1;
            let is_head = head_oid.is_some_and(|head| head == oid);
            Some(GitCommitInfo {
                oid,
                short_oid,
                subject,
                author,
                date_short,
                relative_time,
                is_head,
                is_merge,
            })
        })
        .collect()
}

/// Loads `HEAD` contents for a set of file paths within `repo_root`.
pub(crate) fn load_head_contents(
    repo_root: &Path,
    has_commits: bool,
    paths: &[PathBuf],
    binary: &GitBinary,
) -> HashMap<PathBuf, Option<String>> {
    let canonical_root = normalize_cache_path(repo_root);
    let mut results = HashMap::with_capacity(paths.len());
    for path in paths {
        let key = normalize_cache_path(path);
        if !key.starts_with(&canonical_root) {
            continue;
        }
        if !has_commits {
            results.insert(key, None);
            continue;
        }
        let Ok(relative) = key.strip_prefix(&canonical_root) else {
            continue;
        };
        let git_path = to_git_relative_path(relative);
        let spec = format!("HEAD:{git_path}");
        let content = run_git_bytes(binary, &canonical_root, &["show", &spec])
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        results.insert(key, content);
    }
    results
}

pub(crate) fn to_git_relative_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn stage_file(repo_root: &Path, path: &str, binary: &GitBinary) -> Result<(), String> {
    run_git_text(binary, repo_root, &["add", "--", path])?;
    Ok(())
}

pub(crate) fn unstage_file(
    repo_root: &Path,
    path: &str,
    has_commits: bool,
    binary: &GitBinary,
) -> Result<(), String> {
    if has_commits {
        run_git_text(binary, repo_root, &["reset", "HEAD", "--", path])?;
    } else {
        run_git_text(binary, repo_root, &["rm", "--cached", "--", path])?;
    }
    Ok(())
}

pub(crate) fn stage_all(repo_root: &Path, binary: &GitBinary) -> Result<(), String> {
    run_git_text(binary, repo_root, &["add", "-A"])?;
    Ok(())
}

pub(crate) fn unstage_all(
    repo_root: &Path,
    has_commits: bool,
    binary: &GitBinary,
) -> Result<(), String> {
    if has_commits {
        run_git_text(binary, repo_root, &["reset", "HEAD"])?;
    } else {
        run_git_text(binary, repo_root, &["rm", "-r", "--cached", "--", "."])?;
    }
    Ok(())
}

pub(crate) fn discard_file(
    repo_root: &Path,
    entry: &GitFileEntry,
    binary: &GitBinary,
) -> Result<(), String> {
    if entry.is_untracked() {
        let target = repo_root.join(&entry.path);
        if target.is_file() {
            fs::remove_file(&target)
                .map_err(|error| format!("Could not remove untracked file: {error}"))?;
        }
        return Ok(());
    }
    run_git_text(binary, repo_root, &["checkout", "--", &entry.path])?;
    Ok(())
}

pub(crate) fn commit(
    repo_root: &Path,
    message: &str,
    stage_all_first: bool,
    binary: &GitBinary,
) -> Result<String, String> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err("Enter a commit message.".to_owned());
    }
    if stage_all_first {
        stage_all(repo_root, binary)?;
    }
    run_git_text(binary, repo_root, &["commit", "-m", trimmed])
}

pub(crate) fn create_branch(
    repo_root: &Path,
    name: &str,
    binary: &GitBinary,
) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Enter a branch name.".to_owned());
    }
    run_git_text(
        binary,
        repo_root,
        &["check-ref-format", "--branch", trimmed],
    )
    .map_err(|_| format!("'{trimmed}' is not a valid branch name."))?;
    run_git_text(binary, repo_root, &["checkout", "-b", trimmed])?;
    Ok(())
}

pub(crate) fn switch_branch(
    repo_root: &Path,
    name: &str,
    binary: &GitBinary,
) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Select a branch to switch to.".to_owned());
    }
    run_git_text(binary, repo_root, &["checkout", trimmed])?;
    Ok(())
}

/// Creates a new commit that undoes the changes introduced by `oid`.
/// If the revert fails mid-operation (for example due to a conflict), any
/// in-progress revert state is aborted so the repository stays clean.
pub(crate) fn revert_commit(
    repo_root: &Path,
    oid: &str,
    is_merge: bool,
    binary: &GitBinary,
) -> Result<(), String> {
    let trimmed = oid.trim();
    if trimmed.is_empty() {
        return Err("Select a commit to revert.".to_owned());
    }
    let result = if is_merge {
        run_git_text(
            binary,
            repo_root,
            &["revert", "--no-edit", "-m", "1", trimmed],
        )
    } else {
        run_git_text(binary, repo_root, &["revert", "--no-edit", trimmed])
    };
    match result {
        Ok(_) => Ok(()),
        Err(error) => {
            if run_git_text(binary, repo_root, &["rev-parse", "--verify", "REVERT_HEAD"]).is_ok() {
                let _ = run_git_text(binary, repo_root, &["revert", "--abort"]);
            }
            Err(error)
        }
    }
}

/// Hard-resets `HEAD` (and the current branch) as well as tracked working tree
/// files to `oid`.
pub(crate) fn reset_to_commit(
    repo_root: &Path,
    oid: &str,
    binary: &GitBinary,
) -> Result<(), String> {
    let trimmed = oid.trim();
    if trimmed.is_empty() {
        return Err("Select a commit to reset to.".to_owned());
    }
    run_git_text(binary, repo_root, &["reset", "--hard", trimmed])?;
    Ok(())
}

const MAX_DIFF_BYTES: usize = 512 * 1024;
const MAX_DIFF_LINES: usize = 8_000;

fn format_diff_size(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / MIB)
    } else {
        format!("{:.0} KiB", (bytes as f64 / KIB).max(1.0))
    }
}

fn validate_diff_size(patch: String) -> Result<String, String> {
    if patch.len() > MAX_DIFF_BYTES {
        return Err(format!(
            "Diff is too large to display ({}).",
            format_diff_size(patch.len() as u64)
        ));
    }
    let line_count = patch.bytes().filter(|&b| b == b'\n').count();
    if line_count > MAX_DIFF_LINES {
        return Err(format!(
            "Diff is too large to display ({line_count} lines)."
        ));
    }
    Ok(patch)
}

/// Computes a unified diff patch for `entry`.
/// When `staged` is true, inspects staged index changes (`git diff --cached`).
/// When `staged` is false, inspects unstaged worktree changes (or synthesizes a
/// patch for untracked files).
pub(crate) fn file_diff(
    repo_root: &Path,
    entry: &GitFileEntry,
    staged: bool,
    binary: &GitBinary,
) -> Result<String, String> {
    let patch = if staged {
        run_git_text(
            binary,
            repo_root,
            &[
                "diff",
                "--cached",
                "--no-color",
                "--unified=3",
                "--",
                &entry.path,
            ],
        )?
    } else if entry.is_untracked() {
        return synthesize_untracked_diff(repo_root, &entry.path);
    } else {
        run_git_text(
            binary,
            repo_root,
            &["diff", "--no-color", "--unified=3", "--", &entry.path],
        )?
    };
    validate_diff_size(patch)
}

/// Computes a unified diff patch showing all file changes introduced by `oid`.
pub(crate) fn commit_diff(
    repo_root: &Path,
    oid: &str,
    binary: &GitBinary,
) -> Result<String, String> {
    let patch = run_git_text(
        binary,
        repo_root,
        &[
            "show",
            "--format=",
            "--patch",
            "--no-color",
            "--unified=3",
            "-m",
            "--first-parent",
            oid,
        ],
    )?;
    validate_diff_size(patch)
}

fn synthesize_untracked_diff(repo_root: &Path, rel_path: &str) -> Result<String, String> {
    let full_path = repo_root.join(rel_path);
    let metadata = fs::metadata(&full_path)
        .map_err(|error| format!("Could not read untracked file `{rel_path}`: {error}"))?;
    if metadata.len() > MAX_DIFF_BYTES as u64 {
        return Err(format!(
            "File is too large to display diff ({}).",
            format_diff_size(metadata.len())
        ));
    }
    let bytes = fs::read(&full_path)
        .map_err(|error| format!("Could not read untracked file `{rel_path}`: {error}"))?;
    let probe_len = bytes.len().min(8192);
    if bytes[..probe_len].contains(&0) {
        return Ok(format!(
            "diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\nBinary files /dev/null and b/{rel_path} differ\n"
        ));
    }
    let text = String::from_utf8_lossy(&bytes);
    if text.is_empty() {
        return Ok(format!(
            "diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel_path}\n"
        ));
    }
    let normalized = text.replace("\r\n", "\n");
    let has_trailing_newline = normalized.ends_with('\n');
    let lines: Vec<&str> = normalized
        .strip_suffix('\n')
        .unwrap_or(&normalized)
        .split('\n')
        .collect();
    if lines.len() > MAX_DIFF_LINES {
        return Err(format!(
            "File is too large to display diff ({} lines).",
            lines.len()
        ));
    }
    let mut patch = format!(
        "diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{} @@\n",
        lines.len()
    );
    for line in lines {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    if !has_trailing_newline {
        patch.push_str("\\ No newline at end of file\n");
    }
    Ok(patch)
}

/// Parses `git status --porcelain=v1 -z -uall` output into sorted file entries.
pub(crate) fn parse_porcelain_z(bytes: &[u8]) -> Vec<GitFileEntry> {
    let mut entries = Vec::new();
    let mut parts = bytes.split(|&byte| byte == 0);
    while let Some(record) = parts.next() {
        if record.len() < 4 || record[2] != b' ' {
            continue;
        }
        let x = record[0] as char;
        let y = record[1] as char;
        let path = String::from_utf8_lossy(&record[3..]).into_owned();
        let old_path = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            parts
                .next()
                .map(|old| String::from_utf8_lossy(old).into_owned())
        } else {
            None
        };
        let (index_status, worktree_status) = parse_status_codes(x, y);
        entries.push(GitFileEntry {
            path,
            old_path,
            index_status,
            worktree_status,
        });
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    entries
}

fn parse_status_codes(x: char, y: char) -> (Option<GitStatusKind>, Option<GitStatusKind>) {
    if x == '?' && y == '?' {
        return (None, Some(GitStatusKind::Untracked));
    }
    if x == '!' && y == '!' {
        return (None, None);
    }
    let is_conflict = x == 'U' || y == 'U' || matches!((x, y), ('D', 'D') | ('A', 'A'));
    if is_conflict {
        return (
            Some(GitStatusKind::Conflicted),
            Some(GitStatusKind::Conflicted),
        );
    }
    (parse_single_code(x), parse_single_code(y))
}

fn parse_single_code(code: char) -> Option<GitStatusKind> {
    match code {
        'M' => Some(GitStatusKind::Modified),
        'A' | 'C' => Some(GitStatusKind::Added),
        'D' => Some(GitStatusKind::Deleted),
        'R' => Some(GitStatusKind::Renamed),
        'T' => Some(GitStatusKind::TypeChanged),
        'U' => Some(GitStatusKind::Conflicted),
        _ => None,
    }
}

/// Computes line-level modifications between an optional `HEAD` baseline and the
/// current document text, suitable for rendering editor gutter modification bars.
pub(crate) fn diff_lines(base: Option<&str>, current: &str) -> Vec<GitLineChange> {
    let new_lines = split_diff_lines(current);
    let Some(base_text) = base else {
        if new_lines.is_empty() {
            return Vec::new();
        }
        return vec![GitLineChange {
            kind: GitLineChangeKind::Added,
            start_line: 0,
            end_line: new_lines.len(),
        }];
    };
    let old_lines = split_diff_lines(base_text);

    // Trim matching prefix and suffix so typical single-line edits only run
    // Myers on the tiny changed middle window.
    let mut prefix = 0usize;
    let min_len = old_lines.len().min(new_lines.len());
    while prefix < min_len && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }
    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix && new_end > prefix && old_lines[old_end - 1] == new_lines[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    if prefix == old_end && prefix == new_end {
        return Vec::new();
    }

    let old_slice = &old_lines[prefix..old_end];
    let new_slice = &new_lines[prefix..new_end];

    let ops = myers_line_ops(old_slice, new_slice);
    let mut changes = Vec::new();
    let mut new_idx = prefix;
    let mut i = 0;
    while i < ops.len() {
        match ops[i] {
            DiffOp::Equal => {
                new_idx += 1;
                i += 1;
            }
            DiffOp::Delete | DiffOp::Insert => {
                let mut del_count = 0usize;
                let mut ins_count = 0usize;
                let start_new = new_idx;
                while i < ops.len() && ops[i] != DiffOp::Equal {
                    match ops[i] {
                        DiffOp::Delete => del_count += 1,
                        DiffOp::Insert => {
                            ins_count += 1;
                            new_idx += 1;
                        }
                        DiffOp::Equal => unreachable!(),
                    }
                    i += 1;
                }
                if del_count == 0 && ins_count > 0 {
                    changes.push(GitLineChange {
                        kind: GitLineChangeKind::Added,
                        start_line: start_new,
                        end_line: start_new + ins_count,
                    });
                } else if ins_count == 0 && del_count > 0 {
                    changes.push(GitLineChange {
                        kind: GitLineChangeKind::Deleted,
                        start_line: start_new,
                        end_line: start_new,
                    });
                } else {
                    let modified_count = del_count.min(ins_count);
                    changes.push(GitLineChange {
                        kind: GitLineChangeKind::Modified,
                        start_line: start_new,
                        end_line: start_new + modified_count,
                    });
                    if ins_count > modified_count {
                        changes.push(GitLineChange {
                            kind: GitLineChangeKind::Added,
                            start_line: start_new + modified_count,
                            end_line: start_new + ins_count,
                        });
                    }
                }
            }
        }
    }
    changes
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffOp {
    Equal,
    Delete,
    Insert,
}

fn split_diff_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    let body = body.strip_suffix('\r').unwrap_or(body);
    body.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

/// Myers O(ND) shortest edit script with a bounded search cap for very large
/// unrelated rewrites so live editor diffing stays instantaneous.
fn myers_line_ops(old: &[&str], new: &[&str]) -> Vec<DiffOp> {
    let n = old.len();
    let m = new.len();
    if n == 0 {
        return vec![DiffOp::Insert; m];
    }
    if m == 0 {
        return vec![DiffOp::Delete; n];
    }
    const MAX_D: usize = 512;
    let max_d = (n + m).min(MAX_D);
    let offset = max_d as isize;
    let mut v = vec![0isize; 2 * max_d + 1];
    let mut trace: Vec<Vec<isize>> = Vec::new();

    for d in 0..=max_d {
        trace.push(v.clone());
        let d_i = d as isize;
        let mut k = -d_i;
        while k <= d_i {
            let idx = (k + offset) as usize;
            let mut x = if k == -d_i || (k != d_i && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;
            while (x as usize) < n && (y as usize) < m && old[x as usize] == new[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if (x as usize) >= n && (y as usize) >= m {
                return backtrack_myers(&trace, old, new, offset);
            }
            k += 2;
        }
    }

    // Fallback for huge rewrites exceeding MAX_D: treat middle window as delete+insert.
    let mut ops = Vec::with_capacity(n + m);
    ops.resize(n, DiffOp::Delete);
    ops.resize(n + m, DiffOp::Insert);
    ops
}

fn backtrack_myers(trace: &[Vec<isize>], old: &[&str], new: &[&str], offset: isize) -> Vec<DiffOp> {
    let mut ops = Vec::new();
    let mut x = old.len() as isize;
    let mut y = new.len() as isize;

    for (d, v) in trace.iter().enumerate().rev() {
        let d_i = d as isize;
        let k = x - y;
        let prev_k = if d == 0 {
            0
        } else if k == -d_i
            || (k != d_i && v[(k - 1 + offset) as usize] < v[(k + 1 + offset) as usize])
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = v[(prev_k + offset) as usize];
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            ops.push(DiffOp::Equal);
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            if x == prev_x {
                ops.push(DiffOp::Insert);
            } else {
                ops.push(DiffOp::Delete);
            }
            x = prev_x;
            y = prev_y;
        }
    }
    ops.reverse();
    ops
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_toolchain::locate_git;

    use super::{
        GitLineChange, GitLineChangeKind, GitStatusKind, commit, commit_diff, create_branch,
        diff_lines, discard_file, file_diff, init_repo, load_head_contents, load_snapshot,
        parse_commit_log, parse_porcelain_z, reset_to_commit, revert_commit, stage_file,
        switch_branch, unstage_file,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-git-svc-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parse_porcelain_z_handles_modified_untracked_staged_and_renamed_entries() {
        let raw = b" M source/top.luc\0A  source/new.luc\0?? notes with space.txt\0R  dest.luc\0orig.luc\0";
        let entries = parse_porcelain_z(raw);
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].path, "dest.luc");
        assert_eq!(entries[0].old_path.as_deref(), Some("orig.luc"));
        assert_eq!(entries[0].index_status, Some(GitStatusKind::Renamed));
        assert!(entries[0].is_staged());

        assert_eq!(entries[1].path, "notes with space.txt");
        assert!(entries[1].is_untracked());

        assert_eq!(entries[2].path, "source/new.luc");
        assert_eq!(entries[2].index_status, Some(GitStatusKind::Added));

        assert_eq!(entries[3].path, "source/top.luc");
        assert_eq!(entries[3].worktree_status, Some(GitStatusKind::Modified));
        assert!(!entries[3].is_staged());
    }

    #[test]
    fn diff_lines_reports_added_modified_and_deleted_regions() {
        let base = "line 1\nline 2\nline 3\nline 4\n";
        assert!(diff_lines(Some(base), base).is_empty());

        // Single-line modification + appended line
        let edited = "line 1\nline 2 changed\nline 3\nline 4\nline 5\n";
        assert_eq!(
            diff_lines(Some(base), edited),
            vec![
                GitLineChange {
                    kind: GitLineChangeKind::Modified,
                    start_line: 1,
                    end_line: 2,
                },
                GitLineChange {
                    kind: GitLineChangeKind::Added,
                    start_line: 4,
                    end_line: 5,
                },
            ]
        );

        // Pure deletion
        let deleted = "line 1\nline 4\n";
        assert_eq!(
            diff_lines(Some(base), deleted),
            vec![GitLineChange {
                kind: GitLineChangeKind::Deleted,
                start_line: 1,
                end_line: 1,
            }]
        );

        // Untracked / new file
        assert_eq!(
            diff_lines(None, "a\nb\n"),
            vec![GitLineChange {
                kind: GitLineChangeKind::Added,
                start_line: 0,
                end_line: 2,
            }]
        );
    }

    #[test]
    fn git_repo_lifecycle_init_stage_commit_diff_and_branches() {
        let Some(binary) = locate_git() else {
            return;
        };
        let temp = TempDir::new("lifecycle");
        init_repo(&temp.0, &binary).unwrap();
        assert!(temp.0.join(".git").exists());
        let gitignore_path = temp.0.join(".gitignore");
        assert!(gitignore_path.is_file());
        let gitignore = fs::read_to_string(&gitignore_path).unwrap();
        assert!(
            gitignore
                .lines()
                .any(|line| line.trim() == "workspace.json"),
            "default .gitignore should ignore workspace.json, got:\n{gitignore}"
        );

        // Configure repo-local author identity for deterministic test commits.
        assert!(
            binary
                .command()
                .current_dir(&temp.0)
                .args(["config", "user.name", "Alchitry Test"])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            binary
                .command()
                .current_dir(&temp.0)
                .args(["config", "user.email", "test@alchitry.com"])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            binary
                .command()
                .current_dir(&temp.0)
                .args(["config", "core.autocrlf", "false"])
                .status()
                .unwrap()
                .success()
        );

        let top = temp.0.join("top.luc");
        fs::write(&top, "module top () {\n}\n").unwrap();
        fs::write(temp.0.join("workspace.json"), "{}\n").unwrap();

        let snap = load_snapshot(Some(&temp.0), Some(&binary));
        assert!(snap.is_repo());
        assert!(!snap.has_commits);
        assert!(
            !snap.files.iter().any(|f| f.path == "workspace.json"),
            "workspace.json should be gitignored, got: {:?}",
            snap.files
        );
        let top_entry = snap.files.iter().find(|f| f.path == "top.luc").unwrap();
        assert!(top_entry.is_untracked());

        let untracked_patch = file_diff(
            snap.repo_root.as_deref().unwrap(),
            top_entry,
            false,
            &binary,
        )
        .unwrap();
        assert!(untracked_patch.contains("+++ b/top.luc"));
        assert!(untracked_patch.contains("+module top () {"));

        stage_file(&temp.0, "top.luc", &binary).unwrap();
        let snap = load_snapshot(Some(&temp.0), Some(&binary));
        assert!(
            snap.files
                .iter()
                .find(|f| f.path == "top.luc")
                .unwrap()
                .is_staged()
        );

        unstage_file(&temp.0, "top.luc", snap.has_commits, &binary).unwrap();
        let snap = load_snapshot(Some(&temp.0), Some(&binary));
        assert!(
            snap.files
                .iter()
                .find(|f| f.path == "top.luc")
                .unwrap()
                .is_untracked()
        );

        commit(&temp.0, "Initial commit", true, &binary).unwrap();
        let snap = load_snapshot(Some(&temp.0), Some(&binary));
        assert!(snap.has_commits);
        assert!(snap.files.is_empty());
        let initial_branch = snap.branch.clone().unwrap();

        // Modify file and inspect diff + head content cache
        fs::write(&top, "module top () {\n    sig x\n}\n").unwrap();
        let snap = load_snapshot(Some(&temp.0), Some(&binary));
        let mod_entry = snap.files.iter().find(|f| f.path == "top.luc").unwrap();
        let patch = file_diff(
            snap.repo_root.as_deref().unwrap(),
            mod_entry,
            false,
            &binary,
        )
        .unwrap();
        assert!(patch.contains("+    sig x"));

        let heads = load_head_contents(
            snap.repo_root.as_deref().unwrap(),
            snap.has_commits,
            std::slice::from_ref(&top),
            &binary,
        );
        let head_text = heads.values().next().unwrap().as_deref().unwrap();
        assert_eq!(head_text, "module top () {\n}\n");

        // Discard restores the file
        discard_file(&temp.0, mod_entry, &binary).unwrap();
        assert_eq!(fs::read_to_string(&top).unwrap(), "module top () {\n}\n");

        // Create and switch branches
        create_branch(&temp.0, "feature/uart", &binary).unwrap();
        let snap = load_snapshot(Some(&temp.0), Some(&binary));
        assert_eq!(snap.branch.as_deref(), Some("feature/uart"));
        assert!(
            snap.branches
                .iter()
                .any(|b| b.name == "feature/uart" && b.is_current)
        );

        switch_branch(&temp.0, &initial_branch, &binary).unwrap();
        let snap = load_snapshot(Some(&temp.0), Some(&binary));
        assert_eq!(snap.branch.as_deref(), Some(initial_branch.as_str()));

        // Oversized untracked files are rejected before reading into memory.
        let huge = temp.0.join("huge.txt");
        fs::write(&huge, vec![b'a'; 600 * 1024]).unwrap();
        let snap = load_snapshot(Some(&temp.0), Some(&binary));
        let huge_entry = snap.files.iter().find(|f| f.path == "huge.txt").unwrap();
        let err = file_diff(
            snap.repo_root.as_deref().unwrap(),
            huge_entry,
            false,
            &binary,
        )
        .unwrap_err();
        assert!(
            err.contains("too large"),
            "expected too-large message, got: {err}"
        );
    }

    #[test]
    fn parse_commit_log_extracts_metadata_head_and_merge_flags() {
        let raw = concat!(
            "aaaa1111\x1faaaa111\x1fMerge branch 'feat'\x1fAlice\x1f2026-12-24\x1f5 minutes ago\x1fbbbb2222 cccc3333\x1e\n",
            "bbbb2222\x1fbbbb222\x1fFix UART | timing\x1fBob\x1f2026-12-23\x1f1 day ago\x1fdddd4444\x1e\n",
            "dddd4444\x1fdddd444\x1fInitial commit\x1fBob\x1f2026-12-22\x1f2 days ago\x1f\x1e\n",
        );
        let commits = parse_commit_log(raw, Some("aaaa1111"));
        assert_eq!(commits.len(), 3);
        assert!(commits[0].is_head);
        assert!(commits[0].is_merge);
        assert_eq!(commits[0].short_oid, "aaaa111");
        assert_eq!(commits[0].subject, "Merge branch 'feat'");

        assert!(!commits[1].is_head);
        assert!(!commits[1].is_merge);
        assert_eq!(commits[1].subject, "Fix UART | timing");
        assert_eq!(commits[1].author, "Bob");
        assert_eq!(commits[1].date_short, "2026-12-23");
        assert_eq!(commits[1].relative_time, "1 day ago");

        assert!(!commits[2].is_head);
        assert!(!commits[2].is_merge);
        assert_eq!(commits[2].oid, "dddd4444");
    }

    #[test]
    fn git_commit_history_diff_revert_and_reset_rollback() {
        let Some(binary) = locate_git() else {
            return;
        };
        let temp = TempDir::new("history-rollback");
        init_repo(&temp.0, &binary).unwrap();
        assert!(
            binary
                .command()
                .current_dir(&temp.0)
                .args(["config", "user.name", "Alchitry Test"])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            binary
                .command()
                .current_dir(&temp.0)
                .args(["config", "user.email", "test@alchitry.com"])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            binary
                .command()
                .current_dir(&temp.0)
                .args(["config", "core.autocrlf", "false"])
                .status()
                .unwrap()
                .success()
        );

        let top = temp.0.join("top.luc");
        fs::write(&top, "module top () {\n    // v1\n}\n").unwrap();
        commit(&temp.0, "Commit v1", true, &binary).unwrap();

        fs::write(&top, "module top () {\n    // v2\n}\n").unwrap();
        commit(&temp.0, "Commit v2", true, &binary).unwrap();

        fs::write(&top, "module top () {\n    // v3\n}\n").unwrap();
        commit(&temp.0, "Commit v3", true, &binary).unwrap();

        let snap = load_snapshot(Some(&temp.0), Some(&binary));
        assert_eq!(snap.commits.len(), 3);
        assert_eq!(snap.commits[0].subject, "Commit v3");
        assert!(snap.commits[0].is_head);
        assert_eq!(snap.commits[1].subject, "Commit v2");
        assert!(!snap.commits[1].is_head);
        assert_eq!(snap.commits[2].subject, "Commit v1");

        // Commit diff shows changes introduced by commit v2.
        let v2_patch = commit_diff(&temp.0, &snap.commits[1].oid, &binary).unwrap();
        assert!(v2_patch.contains("-    // v1"));
        assert!(v2_patch.contains("+    // v2"));

        // Reverting v2 while v3 edited the same line conflicts and must abort cleanly.
        let conflict_err = revert_commit(&temp.0, &snap.commits[1].oid, false, &binary);
        assert!(conflict_err.is_err());
        let after_abort = load_snapshot(Some(&temp.0), Some(&binary));
        assert!(
            after_abort.files.is_empty(),
            "failed revert must abort cleanly and leave working tree clean"
        );

        // Reverting HEAD (v3) succeeds and restores v2 contents as a new commit.
        revert_commit(&temp.0, &snap.commits[0].oid, false, &binary).unwrap();
        assert_eq!(
            fs::read_to_string(&top).unwrap(),
            "module top () {\n    // v2\n}\n"
        );
        let after_revert = load_snapshot(Some(&temp.0), Some(&binary));
        assert_eq!(after_revert.commits.len(), 4);
        assert!(after_revert.commits[0].subject.contains("Revert"));

        // Resetting back to v1 moves HEAD to v1 and restores v1 file contents.
        let v1_oid = snap.commits[2].oid.clone();
        reset_to_commit(&temp.0, &v1_oid, &binary).unwrap();
        assert_eq!(
            fs::read_to_string(&top).unwrap(),
            "module top () {\n    // v1\n}\n"
        );
        let after_reset = load_snapshot(Some(&temp.0), Some(&binary));
        assert_eq!(after_reset.commits.len(), 1);
        assert_eq!(after_reset.commits[0].oid, v1_oid);
        assert!(after_reset.commits[0].is_head);
    }
}
