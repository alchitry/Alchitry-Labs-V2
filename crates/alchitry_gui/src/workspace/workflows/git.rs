use std::path::{Path, PathBuf};

use alchitry_toolchain::GitBinary;
#[cfg(test)]
use alchitry_toolchain::GitSource;
use gpui_kit::*;

use crate::{
    services::git::{
        self, GitCommitInfo, GitFileEntry, GitRepoSnapshot, commit as git_commit_op,
        create_branch as git_create_branch_op, discard_file as git_discard_file_op,
        init_repo as git_init_repo_op, load_head_contents, load_snapshot,
        reset_to_commit as git_reset_to_commit_op, revert_commit as git_revert_commit_op,
        stage_all as git_stage_all_op, stage_file as git_stage_file_op,
        switch_branch as git_switch_branch_op, unstage_all as git_unstage_all_op,
        unstage_file as git_unstage_file_op,
    },
    ui::ConfirmationPrompt,
    workspace::WorkspaceShell,
};

impl WorkspaceShell {
    pub(crate) fn resolve_git_binary(&self) -> Option<GitBinary> {
        #[cfg(test)]
        if let Some(stores) = &self.toolchain_stores_override {
            return if stores.use_host_env {
                alchitry_toolchain::locate_git_in(&stores.git_user)
            } else {
                stores.git_user.active().map(|installed| GitBinary {
                    path: installed.path,
                    root: Some(installed.root),
                    source: GitSource::Managed,
                })
            };
        }
        git::resolve_git()
    }

    pub(crate) fn project_directory(&self) -> Option<PathBuf> {
        self.shared
            .session
            .borrow()
            .as_ref()
            .and_then(|session| session.info.path.parent().map(Path::to_path_buf))
    }

    pub(crate) fn refresh_git_status(&mut self, cx: &mut Context<Self>) {
        let project_dir = self.project_directory();
        let document_paths: Vec<PathBuf> = self
            .shared
            .documents
            .borrow()
            .iter()
            .filter(|doc| !doc.read_only)
            .map(|doc| doc.path.clone())
            .collect();
        let binary = self.resolve_git_binary();
        let project_revision = self.project_revision;
        self.git_refresh_id = self.git_refresh_id.wrapping_add(1);
        let refresh_id = self.git_refresh_id;

        #[cfg(test)]
        {
            let _ = (project_revision, refresh_id);
            let (snapshot, head_contents) =
                compute_git_refresh(project_dir.as_deref(), &document_paths, binary.as_ref());
            self.apply_git_refresh(binary, snapshot, head_contents, cx);
        }
        #[cfg(not(test))]
        {
            let shell = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let (binary, snapshot, head_contents) = cx
                    .background_executor()
                    .spawn(async move {
                        let (snapshot, head_contents) = compute_git_refresh(
                            project_dir.as_deref(),
                            &document_paths,
                            binary.as_ref(),
                        );
                        (binary, snapshot, head_contents)
                    })
                    .await;
                let _ = shell.update(cx, |shell, cx| {
                    if shell.project_revision != project_revision
                        || shell.git_refresh_id != refresh_id
                    {
                        return;
                    }
                    shell.apply_git_refresh(binary, snapshot, head_contents, cx);
                });
            })
            .detach();
        }
    }

    fn apply_git_refresh(
        &mut self,
        binary: Option<GitBinary>,
        snapshot: GitRepoSnapshot,
        head_contents: std::collections::HashMap<PathBuf, Option<String>>,
        cx: &mut Context<Self>,
    ) {
        {
            let mut git = self.shared.git.borrow_mut();
            let changed = *git.snapshot != snapshot
                || git.head_contents != head_contents
                || git.binary != binary;
            git.binary = binary;
            git.snapshot = std::sync::Arc::new(snapshot);
            git.head_contents = head_contents;
            if changed {
                git.revision = git.revision.wrapping_add(1);
            }
        }
        self.prune_closed_editor_panels(cx);
        for entry in &self.editor_panels {
            entry
                .panel
                .update(cx, |panel, cx| panel.update_git_gutter(cx));
        }
        self.git_panel
            .update(cx, |panel, cx| panel.on_git_updated(cx));
        cx.notify();
    }

    pub(crate) fn git_init_repository(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let project_dir = self
            .project_directory()
            .ok_or_else(|| "Open or create a project first.".to_owned())?;
        let binary = self
            .resolve_git_binary()
            .ok_or_else(|| "Git is not installed.".to_owned())?;
        git_init_repo_op(&project_dir, &binary)?;
        *self.shared.status.borrow_mut() = "Initialized Git repository.".to_owned();
        self.refresh_git_status(cx);
        Ok(())
    }

    pub(crate) fn git_stage_file(
        &mut self,
        path: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let _ = self.shared.documents.borrow_mut().save_all();
        let (repo_root, binary) = self.require_git_repo()?;
        git_stage_file_op(&repo_root, path, &binary)?;
        self.refresh_git_status(cx);
        Ok(())
    }

    pub(crate) fn git_unstage_file(
        &mut self,
        path: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (repo_root, binary) = self.require_git_repo()?;
        let has_commits = self.shared.git.borrow().snapshot.has_commits;
        git_unstage_file_op(&repo_root, path, has_commits, &binary)?;
        self.refresh_git_status(cx);
        Ok(())
    }

    pub(crate) fn git_stage_all(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let _ = self.shared.documents.borrow_mut().save_all();
        let (repo_root, binary) = self.require_git_repo()?;
        git_stage_all_op(&repo_root, &binary)?;
        self.refresh_git_status(cx);
        Ok(())
    }

    pub(crate) fn git_unstage_all(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let (repo_root, binary) = self.require_git_repo()?;
        let has_commits = self.shared.git.borrow().snapshot.has_commits;
        git_unstage_all_op(&repo_root, has_commits, &binary)?;
        self.refresh_git_status(cx);
        Ok(())
    }

    pub(crate) fn show_git_error_dialog(
        &mut self,
        title: impl Into<String>,
        message: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_confirmation_dialog(
            title,
            ConfirmationPrompt::info(message, "OK"),
            window,
            cx,
            |_, _, _, _| {},
        );
    }

    pub(crate) fn confirm_git_discard_file(
        &mut self,
        entry: GitFileEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path_label = entry.path.clone();
        let message = if entry.is_untracked() {
            format!("Delete untracked file '{path_label}'? This cannot be undone.")
        } else {
            format!("Discard uncommitted changes in '{path_label}'? This cannot be undone.")
        };
        let prompt = ConfirmationPrompt::new(message, "Discard", "Cancel").destructive();
        self.open_confirmation_dialog(
            "Discard Changes",
            prompt,
            window,
            cx,
            move |shell, confirmed, window, cx| {
                if !confirmed {
                    return;
                }
                match shell.git_discard_file_now(&entry, window, cx) {
                    Ok(()) => {
                        *shell.shared.status.borrow_mut() =
                            format!("Discarded changes in {}.", entry.path);
                    }
                    Err(error) => {
                        shell
                            .git_panel
                            .update(cx, |panel, cx| panel.set_error(error, cx));
                    }
                }
            },
        );
    }

    fn git_discard_file_now(
        &mut self,
        entry: &GitFileEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (repo_root, binary) = self.require_git_repo()?;
        git_discard_file_op(&repo_root, entry, &binary)?;
        self.reload_documents_from_disk_after_git(window, cx);
        self.refresh_git_status(cx);
        Ok(())
    }

    pub(crate) fn git_commit(
        &mut self,
        message: &str,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let _ = self.shared.documents.borrow_mut().save_all();
        let (repo_root, binary) = self.require_git_repo()?;
        let snapshot = self.shared.git.borrow().snapshot.clone();
        let stage_all_first = snapshot.staged_count() == 0;
        let summary = git_commit_op(&repo_root, message, stage_all_first, &binary)?;
        let first_line = summary
            .lines()
            .next()
            .unwrap_or("Created commit.")
            .to_owned();
        *self.shared.status.borrow_mut() = format!("Git commit: {first_line}");
        self.refresh_git_status(cx);
        Ok(first_line)
    }

    pub(crate) fn git_create_branch(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (repo_root, binary) = self.require_git_repo()?;
        git_create_branch_op(&repo_root, name, &binary)?;
        *self.shared.status.borrow_mut() = format!("Switched to new branch '{}'.", name.trim());
        self.refresh_git_status(cx);
        Ok(())
    }

    pub(crate) fn git_switch_branch(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let _ = self.shared.documents.borrow_mut().save_all();
        let (repo_root, binary) = self.require_git_repo()?;
        git_switch_branch_op(&repo_root, name, &binary)?;
        *self.shared.status.borrow_mut() = format!("Switched to branch '{}'.", name.trim());
        self.reload_documents_from_disk_after_git(window, cx);
        self.refresh_git_status(cx);
        Ok(())
    }

    pub(crate) fn confirm_git_revert_commit(
        &mut self,
        commit: GitCommitInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = format!(
            "Create a new commit that undoes '{}' ({})?",
            commit.subject, commit.short_oid
        );
        let prompt = ConfirmationPrompt::new(message, "Revert", "Cancel");
        let shell_weak = cx.entity().downgrade();
        self.open_confirmation_dialog(
            "Revert Commit",
            prompt,
            window,
            cx,
            move |shell, confirmed, window, cx| {
                if !confirmed {
                    return;
                }
                match shell.git_revert_commit_now(&commit, window, cx) {
                    Ok(()) => {
                        let summary = format!("Reverted commit {}.", commit.short_oid);
                        *shell.shared.status.borrow_mut() = summary.clone();
                        shell
                            .git_panel
                            .update(cx, |panel, cx| panel.set_feedback(summary, cx));
                    }
                    Err(error) => {
                        let detail = format!(
                            "Could not revert commit {} ('{}'):\n\n{error}",
                            commit.short_oid, commit.subject
                        );
                        let shell_for_dialog = shell_weak.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell_for_dialog.update(cx, |shell, cx| {
                                shell.show_git_error_dialog(
                                    "Could Not Revert Commit",
                                    detail,
                                    window,
                                    cx,
                                );
                            });
                        });
                    }
                }
            },
        );
    }

    fn git_revert_commit_now(
        &mut self,
        commit: &GitCommitInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let _ = self.shared.documents.borrow_mut().save_all();
        let (repo_root, binary) = self.require_git_repo()?;
        git_revert_commit_op(&repo_root, &commit.oid, commit.is_merge, &binary)?;
        self.reload_documents_from_disk_after_git(window, cx);
        self.refresh_git_status(cx);
        Ok(())
    }

    pub(crate) fn confirm_git_reset_to_commit(
        &mut self,
        commit: GitCommitInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_label = {
            let git = self.shared.git.borrow();
            match (git.snapshot.detached, git.snapshot.branch.as_deref()) {
                (false, Some(branch)) => format!("branch '{branch}'"),
                _ => "HEAD".to_owned(),
            }
        };
        let message = format!(
            "Reset {target_label} to commit {} ('{}')?\n\nThis will discard all commits after it and any uncommitted changes to tracked files. This cannot be undone.",
            commit.short_oid, commit.subject
        );
        let prompt = ConfirmationPrompt::new(message, "Reset", "Cancel").destructive();
        let shell_weak = cx.entity().downgrade();
        self.open_confirmation_dialog(
            "Reset to Commit",
            prompt,
            window,
            cx,
            move |shell, confirmed, window, cx| {
                if !confirmed {
                    return;
                }
                match shell.git_reset_to_commit_now(&commit, window, cx) {
                    Ok(()) => {
                        let summary = format!("Reset to commit {}.", commit.short_oid);
                        *shell.shared.status.borrow_mut() = summary.clone();
                        shell
                            .git_panel
                            .update(cx, |panel, cx| panel.set_feedback(summary, cx));
                    }
                    Err(error) => {
                        let detail = format!(
                            "Could not reset to commit {} ('{}'):\n\n{error}",
                            commit.short_oid, commit.subject
                        );
                        let shell_for_dialog = shell_weak.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell_for_dialog.update(cx, |shell, cx| {
                                shell.show_git_error_dialog(
                                    "Could Not Reset to Commit",
                                    detail,
                                    window,
                                    cx,
                                );
                            });
                        });
                    }
                }
            },
        );
    }

    fn git_reset_to_commit_now(
        &mut self,
        commit: &GitCommitInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let _ = self.shared.documents.borrow_mut().save_all();
        let (repo_root, binary) = self.require_git_repo()?;
        git_reset_to_commit_op(&repo_root, &commit.oid, &binary)?;
        self.reload_documents_from_disk_after_git(window, cx);
        self.refresh_git_status(cx);
        Ok(())
    }

    pub(crate) fn git_open_repo_file(
        &mut self,
        rel_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self.shared.git.borrow().snapshot.repo_root.clone() else {
            return;
        };
        let target = git::normalize_cache_path(&repo_root.join(rel_path));
        let file_id = self
            .shared
            .documents
            .borrow()
            .iter()
            .find(|doc| git::normalize_cache_path(&doc.path) == target)
            .map(|doc| doc.id);
        if let Some(file_id) = file_id {
            self.open_file(file_id, window, cx);
        }
    }

    fn require_git_repo(&self) -> Result<(PathBuf, GitBinary), String> {
        let binary = self
            .resolve_git_binary()
            .ok_or_else(|| "Git is not installed.".to_owned())?;
        let repo_root = self
            .shared
            .git
            .borrow()
            .snapshot
            .repo_root
            .clone()
            .ok_or_else(|| "This project is not a Git repository.".to_owned())?;
        Ok((repo_root, binary))
    }

    fn reload_documents_from_disk_after_git(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed_ids = self.shared.documents.borrow().external_changes();
        if !changed_ids.is_empty() {
            self.resolve_external_changes(&changed_ids, true, window, cx);
        }
        // Also reload project structure if `.alp` or source file list changed across branches.
        let project_path = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone());
        if let Some(path) = project_path
            && path.is_file()
        {
            self.refresh_project_preserving_overlays(window, cx, None);
        }
    }
}

fn compute_git_refresh(
    project_dir: Option<&Path>,
    document_paths: &[PathBuf],
    binary: Option<&GitBinary>,
) -> (
    GitRepoSnapshot,
    std::collections::HashMap<PathBuf, Option<String>>,
) {
    let snapshot = load_snapshot(project_dir, binary);
    let head_contents = match (snapshot.repo_root.as_deref(), binary) {
        (Some(repo_root), Some(binary)) => {
            load_head_contents(repo_root, snapshot.has_commits, document_paths, binary)
        }
        _ => std::collections::HashMap::new(),
    };
    (snapshot, head_contents)
}
