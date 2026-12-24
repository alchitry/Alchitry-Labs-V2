#[cfg(test)]
use std::cell::Cell;
use std::{
    collections::{HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    ops::Range,
    path::Path,
    rc::Rc,
    sync::Arc,
};

use gpui_kit::{
    base::{Disableable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Sizable, VirtualListScrollHandle,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        diff::{Diff, DiffChangeIndicator, DiffFile, DiffHoverHighlight, DiffMode, DiffState},
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement,
        v_virtual_list,
    },
    prelude::FluentBuilder,
    *,
};

use crate::{
    language::highlight_code_block_with_palette,
    services::git::{self, GitFileEntry, GitRepoSnapshot, GitStatusKind},
    theme::SyntaxPalette,
    ui::{SmoothScrollExt, SmoothScrollHandle},
    windows::SettingsSection,
    workspace::{SharedWorkspace, WorkspaceShell},
};

const FILE_ROW_HEIGHT: Pixels = px(28.);
const COMMIT_ROW_HEIGHT: Pixels = px(38.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GitPanelTab {
    Changes,
    History,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiffSignature {
    path: String,
    staged: bool,
    patch_hash: u64,
    patch_len: usize,
}

enum LoadedDiff {
    Files {
        signature: DiffSignature,
        files: Vec<DiffFile>,
    },
    Message {
        signature: DiffSignature,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommitDiffSignature {
    oid: String,
    patch_hash: u64,
    patch_len: usize,
}

enum LoadedCommitDiff {
    Files {
        signature: CommitDiffSignature,
        files: Vec<DiffFile>,
    },
    Message {
        signature: CommitDiffSignature,
        message: String,
    },
}

pub(crate) struct GitPanel {
    focus_handle: FocusHandle,
    shared: SharedWorkspace,
    shell: WeakEntity<WorkspaceShell>,
    active_tab: GitPanelTab,
    file_list_scroll: SmoothScrollHandle,
    file_list_virtual_scroll: VirtualListScrollHandle,
    file_list_item_sizes: Rc<Vec<Size<Pixels>>>,
    commit_list_scroll: SmoothScrollHandle,
    commit_list_virtual_scroll: VirtualListScrollHandle,
    commit_list_item_sizes: Rc<Vec<Size<Pixels>>>,
    openable_paths: HashSet<String>,
    last_openable_key: Option<(u64, u64, usize)>,
    cached_staged_count: usize,
    cached_has_unstaged: bool,
    commit_input: Entity<InputState>,
    commit_message_empty: bool,
    new_branch_input: Entity<InputState>,
    diff_state: Entity<DiffState>,
    commit_diff_state: Entity<DiffState>,
    selected_path: Option<String>,
    selected_index: Option<usize>,
    selected_commit_oid: Option<String>,
    selected_commit_index: Option<usize>,
    viewing_staged_diff: bool,
    diff_mode: DiffMode,
    diff_empty_message: Option<String>,
    diff_request_id: u64,
    last_loaded_diff: Option<DiffSignature>,
    commit_diff_empty_message: Option<String>,
    commit_diff_request_id: u64,
    last_loaded_commit_diff: Option<CommitDiffSignature>,
    branch_menu_open: bool,
    creating_branch: bool,
    feedback: Option<String>,
    error: Option<String>,
    last_git_revision: u64,
    last_head_oid: Option<String>,
    last_is_dark: bool,
    #[cfg(test)]
    last_rendered_file_rows: Cell<usize>,
    _commit_subscription: Subscription,
    _branch_subscription: Subscription,
}

impl EventEmitter<PanelEvent> for GitPanel {}

impl Focusable for GitPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for GitPanel {
    fn panel_name(&self) -> &'static str {
        "GitPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for GitPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.shared.git.borrow().snapshot.files.len();
        div()
            .id("git-panel-tab")
            .test_support()
            .flex()
            .items_center()
            .gap_1p5()
            .child("Git")
            .when(count > 0, |this| {
                this.child(
                    div()
                        .px_1p5()
                        .rounded_full()
                        .bg(cx.theme().primary.alpha(0.2))
                        .text_xs()
                        .font_semibold()
                        .text_color(cx.theme().foreground)
                        .child(count.to_string()),
                )
            })
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl GitPanel {
    pub(crate) fn new(
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_dark = cx.theme().is_dark();
        let file_list_scroll = SmoothScrollHandle::default();
        let file_list_virtual_scroll =
            VirtualListScrollHandle::from(file_list_scroll.scroll_handle().clone());
        let commit_list_scroll = SmoothScrollHandle::default();
        let commit_list_virtual_scroll =
            VirtualListScrollHandle::from(commit_list_scroll.scroll_handle().clone());
        let commit_input = cx.new(|cx| InputState::new(window, cx).placeholder("Commit message"));
        let new_branch_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("New branch name"));
        let diff_state = cx.new(|cx| {
            DiffState::new(Vec::new(), cx)
                .with_mode(DiffMode::Unified)
                .with_syntax_highlighter(make_diff_highlighter(is_dark))
        });
        let commit_diff_state = cx.new(|cx| {
            DiffState::new(Vec::new(), cx)
                .with_mode(DiffMode::Unified)
                .with_syntax_highlighter(make_diff_highlighter(is_dark))
        });

        let panel_for_commit = cx.entity().downgrade();
        let shell_for_commit = shell.clone();
        let commit_subscription = cx.subscribe_in(
            &commit_input,
            window,
            move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let panel = panel_for_commit.clone();
                    let shell = shell_for_commit.clone();
                    window.defer(cx, move |window, cx| {
                        run_commit(panel, shell, window, cx);
                    });
                }
                InputEvent::Change => {
                    let is_empty = this.commit_input.read(cx).value().trim().is_empty();
                    let cleared_error = this.error.take().is_some();
                    if this.commit_message_empty != is_empty || cleared_error {
                        this.commit_message_empty = is_empty;
                        cx.notify();
                    }
                }
                _ => {}
            },
        );
        let panel_for_branch = cx.entity().downgrade();
        let shell_for_branch = shell.clone();
        let branch_subscription = cx.subscribe_in(
            &new_branch_input,
            window,
            move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let panel = panel_for_branch.clone();
                    let shell = shell_for_branch.clone();
                    window.defer(cx, move |window, cx| {
                        run_create_branch(panel, shell, window, cx);
                    });
                }
                InputEvent::Change if this.error.take().is_some() => {
                    cx.notify();
                }
                _ => {}
            },
        );

        Self {
            focus_handle: cx.focus_handle(),
            shared,
            shell,
            active_tab: GitPanelTab::Changes,
            file_list_scroll,
            file_list_virtual_scroll,
            file_list_item_sizes: Rc::new(Vec::new()),
            commit_list_scroll,
            commit_list_virtual_scroll,
            commit_list_item_sizes: Rc::new(Vec::new()),
            openable_paths: HashSet::new(),
            last_openable_key: None,
            cached_staged_count: 0,
            cached_has_unstaged: false,
            commit_input,
            commit_message_empty: true,
            new_branch_input,
            diff_state,
            commit_diff_state,
            selected_path: None,
            selected_index: None,
            selected_commit_oid: None,
            selected_commit_index: None,
            viewing_staged_diff: false,
            diff_mode: DiffMode::Unified,
            diff_empty_message: None,
            diff_request_id: 0,
            last_loaded_diff: None,
            commit_diff_empty_message: None,
            commit_diff_request_id: 0,
            last_loaded_commit_diff: None,
            branch_menu_open: false,
            creating_branch: false,
            feedback: None,
            error: None,
            last_git_revision: 0,
            last_head_oid: None,
            last_is_dark: is_dark,
            #[cfg(test)]
            last_rendered_file_rows: Cell::new(0),
            _commit_subscription: commit_subscription,
            _branch_subscription: branch_subscription,
        }
    }

    pub(crate) fn on_git_updated(&mut self, cx: &mut Context<Self>) {
        self.sync_selection_and_diff(cx);
        cx.notify();
    }

    pub(crate) fn set_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.feedback = None;
        self.error = Some(error);
        cx.notify();
    }

    pub(crate) fn set_feedback(&mut self, feedback: String, cx: &mut Context<Self>) {
        self.error = None;
        self.feedback = Some(feedback);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn selected_path(&self) -> Option<&str> {
        self.selected_path.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn diff_file_count(&self, cx: &App) -> usize {
        self.diff_state.read(cx).files().len()
    }

    #[cfg(test)]
    pub(crate) fn selected_commit_oid(&self) -> Option<&str> {
        self.selected_commit_oid.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn commit_diff_file_count(&self, cx: &App) -> usize {
        self.commit_diff_state.read(cx).files().len()
    }

    #[cfg(test)]
    pub(crate) fn last_rendered_file_rows(&self) -> usize {
        self.last_rendered_file_rows.get()
    }

    #[cfg(test)]
    pub(crate) fn scroll_file_list_to(&self, y: Pixels) {
        self.file_list_scroll
            .scroll_handle()
            .set_offset(point(px(0.), y));
    }

    #[cfg(test)]
    pub(crate) fn scroll_commit_list_to(&self, y: Pixels) {
        self.commit_list_scroll
            .scroll_handle()
            .set_offset(point(px(0.), y));
    }

    fn refresh_openable_paths_if_needed(&mut self, git_revision: u64, repo_root: Option<&Path>) {
        let generation = self.shared.generation.get();
        let doc_count = self.shared.documents.borrow().iter().count();
        let key = (git_revision, generation, doc_count);
        if self.last_openable_key == Some(key) {
            return;
        }
        self.last_openable_key = Some(key);
        self.openable_paths.clear();
        let Some(root) = repo_root else {
            return;
        };
        let canonical_root = git::normalize_cache_path(root);
        let documents = self.shared.documents.borrow();
        self.openable_paths.reserve(doc_count);
        for doc in documents.iter() {
            let canonical_doc = git::normalize_cache_path(&doc.path);
            if let Ok(rel) = canonical_doc.strip_prefix(&canonical_root) {
                self.openable_paths
                    .insert(normalize_openable_key(&git::to_git_relative_path(rel)));
            }
        }
    }

    fn is_path_openable(&self, rel_path: &str) -> bool {
        if self.openable_paths.is_empty() {
            return false;
        }
        #[cfg(windows)]
        {
            self.openable_paths
                .contains(&normalize_openable_key(rel_path))
        }
        #[cfg(not(windows))]
        {
            self.openable_paths.contains(rel_path)
        }
    }

    fn update_cached_file_metadata(&mut self, revision: u64, snapshot: &GitRepoSnapshot) {
        self.cached_staged_count = snapshot.staged_count();
        self.cached_has_unstaged = snapshot.files.iter().any(GitFileEntry::is_unstaged);
        if self.file_list_item_sizes.len() != snapshot.files.len() {
            self.file_list_item_sizes =
                Rc::new(vec![size(px(300.), FILE_ROW_HEIGHT); snapshot.files.len()]);
        }
        if self.commit_list_item_sizes.len() != snapshot.commits.len() {
            self.commit_list_item_sizes = Rc::new(vec![
                size(px(300.), COMMIT_ROW_HEIGHT);
                snapshot.commits.len()
            ]);
        }
        self.refresh_openable_paths_if_needed(revision, snapshot.repo_root.as_deref());
    }

    fn sync_selection_and_diff(&mut self, cx: &mut Context<Self>) {
        let (revision, snapshot, binary) = {
            let git = self.shared.git.borrow();
            (git.revision, Arc::clone(&git.snapshot), git.binary.clone())
        };
        self.last_git_revision = revision;
        self.update_cached_file_metadata(revision, &snapshot);

        // Sync selected commit for History view. When HEAD changes (new commit,
        // revert, reset, or branch switch), jump to the new HEAD commit; otherwise
        // preserve the commit the user is inspecting.
        let head_changed = self.last_head_oid != snapshot.head_oid;
        self.last_head_oid = snapshot.head_oid.clone();
        let selected_commit_idx = if head_changed {
            (!snapshot.commits.is_empty()).then_some(0)
        } else {
            self.selected_commit_oid
                .as_deref()
                .and_then(|oid| snapshot.commits.iter().position(|c| c.oid == oid))
                .or_else(|| (!snapshot.commits.is_empty()).then_some(0))
        };
        self.selected_commit_index = selected_commit_idx;
        let selected_commit_oid = selected_commit_idx
            .and_then(|idx| snapshot.commits.get(idx))
            .map(|c| c.oid.clone());
        self.selected_commit_oid = selected_commit_oid.clone();
        if let Some(oid) = selected_commit_oid {
            if self.active_tab == GitPanelTab::History
                && let (Some(repo_root), Some(binary)) =
                    (snapshot.repo_root.clone(), binary.clone())
            {
                self.load_diff_for_commit(repo_root, oid, binary, cx);
            }
        } else {
            self.commit_diff_request_id = self.commit_diff_request_id.wrapping_add(1);
            self.last_loaded_commit_diff = None;
            self.commit_diff_empty_message = None;
            self.commit_diff_state.update(cx, |state, cx| {
                state.set_files(Vec::new(), cx);
            });
        }

        // Sync selected modified file for Changes view.
        let selected = self
            .selected_path
            .as_deref()
            .and_then(|path| {
                snapshot
                    .files
                    .binary_search_by(|entry| entry.path.as_str().cmp(path))
                    .ok()
                    .or_else(|| snapshot.files.iter().position(|entry| entry.path == path))
            })
            .or_else(|| (!snapshot.files.is_empty()).then_some(0));

        self.selected_index = selected;
        let selected_entry = selected.and_then(|idx| snapshot.files.get(idx)).cloned();
        self.selected_path = selected_entry.as_ref().map(|entry| entry.path.clone());
        let Some(entry) = selected_entry else {
            self.diff_request_id = self.diff_request_id.wrapping_add(1);
            self.last_loaded_diff = None;
            self.diff_empty_message = None;
            self.diff_state.update(cx, |state, cx| {
                state.set_files(Vec::new(), cx);
            });
            return;
        };

        // Pick a valid diff side automatically when the current side has no changes.
        if self.viewing_staged_diff && !entry.is_staged() {
            self.viewing_staged_diff = false;
        } else if !self.viewing_staged_diff && !entry.is_unstaged() && entry.is_staged() {
            self.viewing_staged_diff = true;
        }

        let (Some(repo_root), Some(binary)) = (snapshot.repo_root.clone(), binary) else {
            return;
        };
        self.load_diff_for_entry(repo_root, entry, self.viewing_staged_diff, binary, cx);
    }

    fn load_diff_for_entry(
        &mut self,
        repo_root: std::path::PathBuf,
        entry: GitFileEntry,
        staged: bool,
        binary: alchitry_toolchain::GitBinary,
        cx: &mut Context<Self>,
    ) {
        self.diff_request_id = self.diff_request_id.wrapping_add(1);
        let request_id = self.diff_request_id;

        #[cfg(test)]
        {
            let _ = request_id;
            let loaded = compute_loaded_diff(&repo_root, &entry, staged, &binary);
            self.apply_loaded_diff(loaded, cx);
        }
        #[cfg(not(test))]
        {
            let panel = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let loaded = cx
                    .background_executor()
                    .spawn(async move { compute_loaded_diff(&repo_root, &entry, staged, &binary) })
                    .await;
                let _ = panel.update(cx, |this, cx| {
                    if this.diff_request_id != request_id {
                        return;
                    }
                    this.apply_loaded_diff(loaded, cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn apply_loaded_diff(&mut self, loaded: LoadedDiff, cx: &mut Context<Self>) {
        match loaded {
            LoadedDiff::Files { signature, files } => {
                if self.last_loaded_diff.as_ref() == Some(&signature)
                    && self.diff_empty_message.is_none()
                {
                    return;
                }
                self.last_loaded_diff = Some(signature);
                self.diff_empty_message = None;
                self.diff_state
                    .update(cx, |state, cx| state.set_files(files, cx));
            }
            LoadedDiff::Message { signature, message } => {
                if self.last_loaded_diff.as_ref() == Some(&signature)
                    && self.diff_empty_message.as_deref() == Some(message.as_str())
                {
                    return;
                }
                self.last_loaded_diff = Some(signature);
                self.diff_empty_message = Some(message);
                self.diff_state
                    .update(cx, |state, cx| state.set_files(Vec::new(), cx));
            }
        }
    }

    fn load_diff_for_commit(
        &mut self,
        repo_root: std::path::PathBuf,
        oid: String,
        binary: alchitry_toolchain::GitBinary,
        cx: &mut Context<Self>,
    ) {
        if self
            .last_loaded_commit_diff
            .as_ref()
            .is_some_and(|sig| sig.oid == oid)
        {
            return;
        }
        self.commit_diff_request_id = self.commit_diff_request_id.wrapping_add(1);
        let request_id = self.commit_diff_request_id;

        #[cfg(test)]
        {
            let _ = request_id;
            let loaded = compute_loaded_commit_diff(&repo_root, &oid, &binary);
            self.apply_loaded_commit_diff(loaded, cx);
        }
        #[cfg(not(test))]
        {
            let panel = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let loaded = cx
                    .background_executor()
                    .spawn(async move { compute_loaded_commit_diff(&repo_root, &oid, &binary) })
                    .await;
                let _ = panel.update(cx, |this, cx| {
                    if this.commit_diff_request_id != request_id {
                        return;
                    }
                    this.apply_loaded_commit_diff(loaded, cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn apply_loaded_commit_diff(&mut self, loaded: LoadedCommitDiff, cx: &mut Context<Self>) {
        match loaded {
            LoadedCommitDiff::Files { signature, files } => {
                if self.last_loaded_commit_diff.as_ref() == Some(&signature)
                    && self.commit_diff_empty_message.is_none()
                {
                    return;
                }
                self.last_loaded_commit_diff = Some(signature);
                self.commit_diff_empty_message = None;
                self.commit_diff_state
                    .update(cx, |state, cx| state.set_files(files, cx));
            }
            LoadedCommitDiff::Message { signature, message } => {
                if self.last_loaded_commit_diff.as_ref() == Some(&signature)
                    && self.commit_diff_empty_message.as_deref() == Some(message.as_str())
                {
                    return;
                }
                self.last_loaded_commit_diff = Some(signature);
                self.commit_diff_empty_message = Some(message);
                self.commit_diff_state
                    .update(cx, |state, cx| state.set_files(Vec::new(), cx));
            }
        }
    }

    fn set_active_tab(&mut self, tab: GitPanelTab, cx: &mut Context<Self>) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        self.branch_menu_open = false;
        self.sync_selection_and_diff(cx);
        cx.notify();
    }

    fn select_file(&mut self, path: String, cx: &mut Context<Self>) {
        self.selected_path = Some(path);
        self.branch_menu_open = false;
        self.sync_selection_and_diff(cx);
        cx.notify();
    }

    fn select_commit(&mut self, oid: String, cx: &mut Context<Self>) {
        self.selected_commit_oid = Some(oid);
        self.branch_menu_open = false;
        self.sync_selection_and_diff(cx);
        cx.notify();
    }

    fn set_viewing_staged(&mut self, staged: bool, cx: &mut Context<Self>) {
        if self.viewing_staged_diff == staged {
            return;
        }
        self.viewing_staged_diff = staged;
        self.sync_selection_and_diff(cx);
        cx.notify();
    }

    fn set_diff_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if self.diff_mode == mode {
            return;
        }
        self.diff_mode = mode;
        self.diff_state
            .update(cx, |state, cx| state.set_mode(mode, cx));
        self.commit_diff_state
            .update(cx, |state, cx| state.set_mode(mode, cx));
        cx.notify();
    }

    fn render_commit_rows(
        &mut self,
        visible_range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let snapshot = Arc::clone(&self.shared.git.borrow().snapshot);
        let theme = cx.theme().clone();
        let hover_bg = theme.muted.alpha(0.5);

        visible_range
            .filter_map(|index| {
                let commit = snapshot.commits.get(index)?;
                let selected = self.selected_commit_oid.as_deref() == Some(commit.oid.as_str());
                let oid_for_select = commit.oid.clone();
                let meta = format!(
                    "{} · {} · {}",
                    commit.short_oid, commit.author, commit.relative_time
                );

                let row = div()
                    .id(("git-commit-row", index))
                    .test_support()
                    .aria_label(format!("{} {}", commit.short_oid, commit.subject))
                    .w_full()
                    .h(COMMIT_ROW_HEIGHT)
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .overflow_hidden()
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .bg(if selected {
                        theme.selection
                    } else {
                        theme.background.alpha(0.0)
                    })
                    .hover(move |this| if selected { this } else { this.bg(hover_bg) })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_commit(oid_for_select.clone(), cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .when(selected || commit.is_head, |this| this.font_semibold())
                                    .text_color(theme.foreground)
                                    .child(commit.subject.clone()),
                            )
                            .when(commit.is_head, |this| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(theme.primary.alpha(0.2))
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(theme.foreground)
                                        .child("HEAD"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(meta),
                    )
                    .into_any_element();
                Some(row)
            })
            .collect()
    }

    fn render_file_rows(
        &mut self,
        visible_range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        #[cfg(test)]
        self.last_rendered_file_rows.set(visible_range.len());

        let snapshot = Arc::clone(&self.shared.git.borrow().snapshot);
        let theme = cx.theme().clone();
        let panel_handle = cx.entity().downgrade();
        let shell_handle = self.shell.clone();
        let hover_bg = theme.muted.alpha(0.5);

        visible_range
            .filter_map(|index| {
                let entry = snapshot.files.get(index)?;
                let selected = self.selected_path.as_deref() == Some(entry.path.as_str());
                let path_for_select = entry.path.clone();
                let path_for_stage = entry.path.clone();
                let path_for_open = entry.path.clone();
                let entry_for_discard = entry.clone();
                let status = entry.primary_status();
                let status_color = match status {
                    GitStatusKind::Added | GitStatusKind::Untracked => theme.success,
                    GitStatusKind::Deleted | GitStatusKind::Conflicted => theme.danger,
                    GitStatusKind::Modified
                    | GitStatusKind::Renamed
                    | GitStatusKind::TypeChanged => theme.info,
                };
                let is_openable = self.is_path_openable(&entry.path);
                let is_staged = entry.is_staged();
                let is_unstaged = entry.is_unstaged();
                let stage_panel = panel_handle.clone();
                let stage_shell = shell_handle.clone();

                let row = div()
                    .id(("git-file-row-container", index))
                    .w_full()
                    .h(FILE_ROW_HEIGHT)
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_1p5()
                    .rounded_sm()
                    .overflow_hidden()
                    .bg(if selected {
                        theme.selection
                    } else {
                        theme.background.alpha(0.0)
                    })
                    .hover(move |this| if selected { this } else { this.bg(hover_bg) })
                    .child(
                        Checkbox::new(("git-file-stage", index))
                            .checked(is_staged)
                            .tooltip(if is_staged {
                                "Staged · Click to unstage"
                            } else {
                                "Unstaged · Click to stage"
                            })
                            .on_click(move |checked, _, cx| {
                                let Some(shell) = stage_shell.upgrade() else {
                                    return;
                                };
                                let res = if *checked {
                                    shell.update(cx, |shell, cx| {
                                        shell.git_stage_file(&path_for_stage, cx)
                                    })
                                } else {
                                    shell.update(cx, |shell, cx| {
                                        shell.git_unstage_file(&path_for_stage, cx)
                                    })
                                };
                                let _ = stage_panel.update(cx, |this, cx| {
                                    this.error = res.err();
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        div()
                            .w(px(14.))
                            .flex_none()
                            .text_xs()
                            .font_semibold()
                            .text_color(status_color)
                            .child(status.code()),
                    )
                    .child(
                        div()
                            .id(("git-file-row", index))
                            .test_support()
                            .aria_label(entry.path.clone())
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_file(path_for_select.clone(), cx);
                            }))
                            .child(entry.path.clone()),
                    )
                    .when(is_openable, |this| {
                        this.child(
                            Button::new(("git-file-open", index))
                                .ghost()
                                .xsmall()
                                .label("Open")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let shell = this.shell.clone();
                                    let path = path_for_open.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.git_open_repo_file(&path, window, cx);
                                        });
                                    });
                                })),
                        )
                    })
                    .when(is_unstaged, |this| {
                        this.child(
                            Button::new(("git-file-discard", index))
                                .ghost()
                                .xsmall()
                                .label("Discard")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let shell = this.shell.clone();
                                    let entry = entry_for_discard.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.confirm_git_discard_file(entry, window, cx);
                                        });
                                    });
                                })),
                        )
                    })
                    .into_any_element();
                Some(row)
            })
            .collect()
    }

    fn render_empty_center(
        &self,
        id: &'static str,
        message: impl Into<SharedString>,
        action: Option<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        div()
            .id(id)
            .test_support()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_4()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(message.into()),
            )
            .children(action)
            .into_any_element()
    }
}

impl Render for GitPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.theme().is_dark();
        if self.last_is_dark != is_dark {
            self.last_is_dark = is_dark;
            self.diff_state.update(cx, |state, cx| {
                state.set_syntax_highlighter(make_diff_highlighter(is_dark), cx);
            });
            self.commit_diff_state.update(cx, |state, cx| {
                state.set_syntax_highlighter(make_diff_highlighter(is_dark), cx);
            });
        }
        let current_revision = self.shared.git.borrow().revision;
        if self.last_git_revision != current_revision {
            self.sync_selection_and_diff(cx);
        }

        let has_project = self.shared.session.borrow().is_some();
        if !has_project {
            return self.render_empty_center(
                "git-empty-no-project",
                "Open or create a project to use Git.",
                None,
                cx,
            );
        }

        let snapshot = Arc::clone(&self.shared.git.borrow().snapshot);
        self.refresh_openable_paths_if_needed(current_revision, snapshot.repo_root.as_deref());
        if !snapshot.git_available {
            let shell = self.shell.clone();
            let button = Button::new("git-open-toolchain-settings")
                .primary()
                .small()
                .label("Open External Tools Settings…")
                .on_click(move |_, window, cx| {
                    let shell = shell.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.open_settings_at(SettingsSection::OpenSource, window, cx);
                        });
                    });
                })
                .into_any_element();
            return self.render_empty_center(
                "git-empty-missing-git",
                "Git is not installed. Install Git on your system or download it in Settings → External Tools.",
                Some(button),
                cx,
            );
        }

        let panel_handle = cx.entity().downgrade();
        let shell_handle = self.shell.clone();

        if !snapshot.is_repo() {
            let panel = panel_handle.clone();
            let shell = shell_handle.clone();
            let button = Button::new("git-init-repo")
                .primary()
                .small()
                .label("Initialize Git Repository")
                .on_click(move |_, _, cx| {
                    let Some(shell) = shell.upgrade() else {
                        return;
                    };
                    let result = shell.update(cx, |shell, cx| shell.git_init_repository(cx));
                    let _ = panel.update(cx, |this, cx| {
                        match result {
                            Ok(()) => {
                                this.error = None;
                                this.feedback = Some("Initialized Git repository.".to_owned());
                            }
                            Err(error) => {
                                this.feedback = None;
                                this.error = Some(error);
                            }
                        }
                        cx.notify();
                    });
                })
                .into_any_element();
            return self.render_empty_center(
                "git-empty-no-repo",
                "This project is not a Git repository yet.",
                Some(button),
                cx,
            );
        }

        let theme = cx.theme().clone();
        let branch_label = snapshot.branch.clone().unwrap_or_else(|| "HEAD".to_owned());
        let branch_button_label = if snapshot.detached {
            format!("{branch_label} (detached) ▾")
        } else {
            format!("{branch_label} ▾")
        };

        let mut toolbar = div()
            .id("git-toolbar")
            .test_support()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2p5()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar);

        let changes_tab_label = if snapshot.files.is_empty() {
            "Changes".to_owned()
        } else {
            format!("Changes ({})", snapshot.files.len())
        };
        let mut left_controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .child(
                Button::new("git-branch-picker-button")
                    .outline()
                    .small()
                    .label(branch_button_label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.branch_menu_open = !this.branch_menu_open;
                        if this.branch_menu_open {
                            this.creating_branch = false;
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("git-new-branch-button")
                    .outline()
                    .small()
                    .label("+ New Branch")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.creating_branch = !this.creating_branch;
                        if this.creating_branch {
                            this.branch_menu_open = false;
                            this.new_branch_input.focus_handle(cx).focus(window, cx);
                        }
                        cx.notify();
                    })),
            );

        if self.creating_branch {
            let panel = panel_handle.clone();
            let shell = shell_handle.clone();
            left_controls = left_controls
                .child(
                    div()
                        .w(px(180.))
                        .child(Input::new(&self.new_branch_input).small()),
                )
                .child(
                    Button::new("git-new-branch-confirm")
                        .primary()
                        .small()
                        .label("Create")
                        .on_click(move |_, window, cx| {
                            run_create_branch(panel.clone(), shell.clone(), window, cx);
                        }),
                )
                .child(
                    Button::new("git-new-branch-cancel")
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.creating_branch = false;
                            cx.notify();
                        })),
                );
        }

        left_controls = left_controls
            .child(div().w(px(1.)).h(px(16.)).mx_0p5().bg(theme.border))
            .child(
                Button::new("git-tab-changes")
                    .small()
                    .when(self.active_tab == GitPanelTab::Changes, |btn| btn.primary())
                    .when(self.active_tab != GitPanelTab::Changes, |btn| btn.outline())
                    .label(changes_tab_label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_active_tab(GitPanelTab::Changes, cx);
                    })),
            )
            .child(
                Button::new("git-tab-history")
                    .small()
                    .when(self.active_tab == GitPanelTab::History, |btn| btn.primary())
                    .when(self.active_tab != GitPanelTab::History, |btn| btn.outline())
                    .label("History")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_active_tab(GitPanelTab::History, cx);
                    })),
            );

        let summary_text = if snapshot.files.is_empty() {
            "Clean working tree".to_owned()
        } else if snapshot.files.len() == 1 {
            "1 modified file".to_owned()
        } else {
            format!("{} modified files", snapshot.files.len())
        };
        let mut right_status = div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(summary_text);
        if let Some(feedback) = &self.feedback {
            right_status = right_status.child(
                div()
                    .id("git-feedback")
                    .test_support()
                    .text_color(theme.success)
                    .child(feedback.clone()),
            );
        }
        if let Some(error) = self.error.as_ref().or(snapshot.error.as_ref()) {
            right_status = right_status.child(
                div()
                    .id("git-error")
                    .test_support()
                    .text_color(theme.danger)
                    .child(error.clone()),
            );
        }

        toolbar = toolbar.child(left_controls).child(right_status);

        // Optional inline branch switcher strip when branch menu is open
        let branch_strip = self.branch_menu_open.then(|| {
            let mut list = div()
                .id("git-branch-menu")
                .test_support()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1p5()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.muted.alpha(0.35))
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child("Branches:"),
                );
            for (index, branch) in snapshot.branches.iter().enumerate() {
                let name = branch.name.clone();
                let is_current = branch.is_current;
                let panel = panel_handle.clone();
                let shell = shell_handle.clone();
                let mut btn =
                    Button::new(("git-branch-option", index))
                        .small()
                        .label(if is_current {
                            format!("✓ {name}")
                        } else {
                            name.clone()
                        });
                btn = if is_current {
                    btn.primary()
                } else {
                    btn.outline()
                };
                list = list.child(btn.disabled(is_current).on_click(move |_, window, cx| {
                    run_switch_branch(panel.clone(), shell.clone(), name.clone(), window, cx);
                }));
            }
            list
        });

        let (left_pane, right_pane) = match self.active_tab {
            GitPanelTab::Changes => {
                // Left pane: changed files + commit box
                let staged_count = self.cached_staged_count;
                let has_unstaged = self.cached_has_unstaged;
                let has_staged = staged_count > 0;

                let mut changes_header = div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child(format!("CHANGES ({})", snapshot.files.len())),
                    );

                let mut stage_actions = div().flex().items_center().gap_1();
                if has_unstaged {
                    let panel = panel_handle.clone();
                    let shell = shell_handle.clone();
                    stage_actions = stage_actions.child(
                        Button::new("git-stage-all")
                            .ghost()
                            .xsmall()
                            .label("Stage All")
                            .on_click(move |_, _, cx| {
                                let Some(shell) = shell.upgrade() else {
                                    return;
                                };
                                let res = shell.update(cx, |shell, cx| shell.git_stage_all(cx));
                                let _ = panel.update(cx, |this, cx| {
                                    this.error = res.err();
                                    cx.notify();
                                });
                            }),
                    );
                }
                if has_staged {
                    let panel = panel_handle.clone();
                    let shell = shell_handle.clone();
                    stage_actions = stage_actions.child(
                        Button::new("git-unstage-all")
                            .ghost()
                            .xsmall()
                            .label("Unstage All")
                            .on_click(move |_, _, cx| {
                                let Some(shell) = shell.upgrade() else {
                                    return;
                                };
                                let res = shell.update(cx, |shell, cx| shell.git_unstage_all(cx));
                                let _ = panel.update(cx, |this, cx| {
                                    this.error = res.err();
                                    cx.notify();
                                });
                            }),
                    );
                }
                changes_header = changes_header.child(stage_actions);

                let file_list_body = if snapshot.files.is_empty() {
                    #[cfg(test)]
                    self.last_rendered_file_rows.set(0);
                    div()
                        .id("git-file-list-scroll")
                        .size_full()
                        .px_2()
                        .py_3()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("No modified files.")
                        .into_any_element()
                } else {
                    v_virtual_list(
                        cx.entity(),
                        "git-file-list-scroll",
                        self.file_list_item_sizes.clone(),
                        move |this, visible_range, _window, cx| {
                            this.render_file_rows(visible_range, cx)
                        },
                    )
                    .track_scroll(&self.file_list_virtual_scroll)
                    .size_full()
                    .p_1()
                    .gap_0p5()
                    .overflow_x_hidden()
                    .smooth_scroll(&self.file_list_scroll)
                    .into_any_element()
                };

                let file_scroll_region = div()
                    .id("git-file-list")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .child(file_list_body)
                    .vertical_scrollbar(&self.file_list_virtual_scroll);

                let commit_message_empty = self.commit_input.read(cx).value().trim().is_empty();
                self.commit_message_empty = commit_message_empty;
                let can_commit = !snapshot.files.is_empty() && !commit_message_empty;
                let commit_label = if staged_count > 0 {
                    format!("Commit ({staged_count} staged)")
                } else if !snapshot.files.is_empty() {
                    format!("Commit All ({})", snapshot.files.len())
                } else {
                    "Commit".to_owned()
                };

                let commit_panel = panel_handle.clone();
                let commit_shell = shell_handle.clone();
                let commit_box = div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .p_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .id("git-commit-input-wrap")
                            .test_support()
                            .child(Input::new(&self.commit_input).small()),
                    )
                    .child(
                        Button::new("git-commit-submit")
                            .primary()
                            .small()
                            .w_full()
                            .label(commit_label)
                            .disabled(!can_commit)
                            .on_click(move |_, window, cx| {
                                run_commit(commit_panel.clone(), commit_shell.clone(), window, cx);
                            }),
                    );

                let left_pane = div()
                    .w(px(320.))
                    .flex_none()
                    .h_full()
                    .flex()
                    .flex_col()
                    .border_r_1()
                    .border_color(theme.border)
                    .child(changes_header)
                    .child(file_scroll_region)
                    .child(commit_box);

                // Right pane: file diff viewer
                let selected_entry = self
                    .selected_index
                    .and_then(|idx| snapshot.files.get(idx))
                    .filter(|entry| Some(entry.path.as_str()) == self.selected_path.as_deref())
                    .or_else(|| {
                        self.selected_path.as_deref().and_then(|path| {
                            snapshot
                                .files
                                .binary_search_by(|entry| entry.path.as_str().cmp(path))
                                .ok()
                                .and_then(|idx| snapshot.files.get(idx))
                        })
                    });

                let right_pane = if let Some(entry) = selected_entry {
                    let has_both = entry.is_staged() && entry.is_unstaged();
                    let diff_header = div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .child(
                                    div()
                                        .id("git-diff-selected-path")
                                        .test_support()
                                        .text_xs()
                                        .font_semibold()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(entry.path.clone()),
                                )
                                .child(div().text_xs().text_color(theme.muted_foreground).child(
                                    if self.viewing_staged_diff {
                                        "Staged"
                                    } else {
                                        entry.primary_status().label()
                                    },
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .when(has_both, |this| {
                                    this.child(
                                        Button::new("git-diff-unstaged")
                                            .xsmall()
                                            .when(!self.viewing_staged_diff, |btn| btn.primary())
                                            .when(self.viewing_staged_diff, |btn| btn.outline())
                                            .label("Unstaged")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.set_viewing_staged(false, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("git-diff-staged")
                                            .xsmall()
                                            .when(self.viewing_staged_diff, |btn| btn.primary())
                                            .when(!self.viewing_staged_diff, |btn| btn.outline())
                                            .label("Staged")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.set_viewing_staged(true, cx);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("git-diff-mode-unified")
                                        .xsmall()
                                        .when(self.diff_mode == DiffMode::Unified, |btn| {
                                            btn.primary()
                                        })
                                        .when(self.diff_mode != DiffMode::Unified, |btn| {
                                            btn.outline()
                                        })
                                        .label("Unified")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_diff_mode(DiffMode::Unified, cx);
                                        })),
                                )
                                .child(
                                    Button::new("git-diff-mode-split")
                                        .xsmall()
                                        .when(self.diff_mode == DiffMode::Split, |btn| {
                                            btn.primary()
                                        })
                                        .when(self.diff_mode != DiffMode::Split, |btn| {
                                            btn.outline()
                                        })
                                        .label("Split")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_diff_mode(DiffMode::Split, cx);
                                        })),
                                ),
                        );

                    let diff_body = if let Some(empty_msg) = &self.diff_empty_message {
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(empty_msg.clone())
                            .into_any_element()
                    } else {
                        div()
                            .id("git-diff-viewer")
                            .test_support()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .child(
                                Diff::new(&self.diff_state)
                                    .size_full()
                                    .header_visible(false)
                                    .line_number(true)
                                    .syntax_highlight(true)
                                    .change_indicator(DiffChangeIndicator::Signs)
                                    .hover_highlight(DiffHoverHighlight::Line),
                            )
                            .into_any_element()
                    };

                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(diff_header)
                        .child(diff_body)
                } else {
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(if snapshot.files.is_empty() {
                            "Working tree clean — no diffs to display."
                        } else {
                            "Select a modified file to inspect its diff."
                        })
                };

                (left_pane, right_pane)
            }
            GitPanelTab::History => {
                let commits_header = div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child(format!("COMMITS ({})", snapshot.commits.len())),
                    );

                let commit_list_body = if snapshot.commits.is_empty() {
                    div()
                        .id("git-commit-list-scroll")
                        .size_full()
                        .px_2()
                        .py_3()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("No commits yet.")
                        .into_any_element()
                } else {
                    v_virtual_list(
                        cx.entity(),
                        "git-commit-list-scroll",
                        self.commit_list_item_sizes.clone(),
                        move |this, visible_range, _window, cx| {
                            this.render_commit_rows(visible_range, cx)
                        },
                    )
                    .track_scroll(&self.commit_list_virtual_scroll)
                    .size_full()
                    .p_1()
                    .gap_0p5()
                    .overflow_x_hidden()
                    .smooth_scroll(&self.commit_list_scroll)
                    .into_any_element()
                };

                let commit_scroll_region = div()
                    .id("git-commit-list")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .child(commit_list_body)
                    .vertical_scrollbar(&self.commit_list_virtual_scroll);

                let left_pane = div()
                    .w(px(320.))
                    .flex_none()
                    .h_full()
                    .flex()
                    .flex_col()
                    .border_r_1()
                    .border_color(theme.border)
                    .child(commits_header)
                    .child(commit_scroll_region);

                let selected_commit = self
                    .selected_commit_index
                    .and_then(|idx| snapshot.commits.get(idx))
                    .filter(|c| Some(c.oid.as_str()) == self.selected_commit_oid.as_deref())
                    .or_else(|| {
                        self.selected_commit_oid
                            .as_deref()
                            .and_then(|oid| snapshot.commits.iter().find(|c| c.oid == oid))
                    })
                    .cloned();

                let right_pane = if let Some(commit) = selected_commit {
                    let reset_disabled = commit.is_head && snapshot.files.is_empty();
                    let commit_for_revert = commit.clone();
                    let commit_for_reset = commit.clone();
                    let revert_shell = shell_handle.clone();
                    let reset_shell = shell_handle.clone();
                    let commit_meta = format!(
                        "{} · {} ({})",
                        commit.author, commit.date_short, commit.relative_time
                    );

                    let commit_header = div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .id("git-commit-diff-hash")
                                                .test_support()
                                                .flex_none()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(theme.muted.alpha(0.5))
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(commit.short_oid.clone()),
                                        )
                                        .child(
                                            div()
                                                .id("git-commit-diff-subject")
                                                .test_support()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_xs()
                                                .font_semibold()
                                                .text_color(theme.foreground)
                                                .child(commit.subject.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(commit_meta),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new("git-commit-revert")
                                        .outline()
                                        .xsmall()
                                        .label("Revert")
                                        .tooltip("Create a new commit that undoes this commit")
                                        .on_click(move |_, window, cx| {
                                            let shell = revert_shell.clone();
                                            let commit = commit_for_revert.clone();
                                            window.defer(cx, move |window, cx| {
                                                let _ = shell.update(cx, |shell, cx| {
                                                    shell.confirm_git_revert_commit(
                                                        commit, window, cx,
                                                    );
                                                });
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("git-commit-reset")
                                        .outline()
                                        .xsmall()
                                        .label("Reset to Here")
                                        .disabled(reset_disabled)
                                        .tooltip(if reset_disabled {
                                            "Already at this commit with a clean working tree"
                                        } else {
                                            "Reset current branch and tracked files to this commit"
                                        })
                                        .on_click(move |_, window, cx| {
                                            let shell = reset_shell.clone();
                                            let commit = commit_for_reset.clone();
                                            window.defer(cx, move |window, cx| {
                                                let _ = shell.update(cx, |shell, cx| {
                                                    shell.confirm_git_reset_to_commit(
                                                        commit, window, cx,
                                                    );
                                                });
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("git-diff-mode-unified")
                                        .xsmall()
                                        .when(self.diff_mode == DiffMode::Unified, |btn| {
                                            btn.primary()
                                        })
                                        .when(self.diff_mode != DiffMode::Unified, |btn| {
                                            btn.outline()
                                        })
                                        .label("Unified")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_diff_mode(DiffMode::Unified, cx);
                                        })),
                                )
                                .child(
                                    Button::new("git-diff-mode-split")
                                        .xsmall()
                                        .when(self.diff_mode == DiffMode::Split, |btn| {
                                            btn.primary()
                                        })
                                        .when(self.diff_mode != DiffMode::Split, |btn| {
                                            btn.outline()
                                        })
                                        .label("Split")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_diff_mode(DiffMode::Split, cx);
                                        })),
                                ),
                        );

                    let diff_body = if let Some(empty_msg) = &self.commit_diff_empty_message {
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(empty_msg.clone())
                            .into_any_element()
                    } else {
                        div()
                            .id("git-commit-diff-viewer")
                            .test_support()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .child(
                                Diff::new(&self.commit_diff_state)
                                    .size_full()
                                    .header_visible(true)
                                    .line_number(true)
                                    .syntax_highlight(true)
                                    .change_indicator(DiffChangeIndicator::Signs)
                                    .hover_highlight(DiffHoverHighlight::Line),
                            )
                            .into_any_element()
                    };

                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(commit_header)
                        .child(diff_body)
                } else {
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("No commits yet — make a commit in Changes to see history here.")
                };

                (left_pane, right_pane)
            }
        };

        div()
            .id("git-panel-root")
            .test_support()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.background)
            .child(toolbar)
            .children(branch_strip)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .child(left_pane)
                    .child(right_pane),
            )
            .into_any_element()
    }
}

fn run_commit(
    panel: WeakEntity<GitPanel>,
    shell: WeakEntity<WorkspaceShell>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(panel_entity) = panel.upgrade() else {
        return;
    };
    let message = panel_entity
        .read(cx)
        .commit_input
        .read(cx)
        .value()
        .to_string();
    if message.trim().is_empty() {
        panel_entity.update(cx, |this, cx| {
            this.error = Some("Enter a commit message.".to_owned());
            cx.notify();
        });
        return;
    }
    let Some(shell) = shell.upgrade() else {
        return;
    };
    let result = shell.update(cx, |shell, cx| shell.git_commit(&message, cx));
    panel_entity.update(cx, |this, cx| {
        match result {
            Ok(summary) => {
                this.error = None;
                this.feedback = Some(summary);
                this.commit_message_empty = true;
                this.commit_input.update(cx, |input, cx| {
                    input.set_value(String::new(), window, cx);
                });
            }
            Err(error) => {
                this.feedback = None;
                this.error = Some(error);
            }
        }
        cx.notify();
    });
}

fn run_create_branch(
    panel: WeakEntity<GitPanel>,
    shell: WeakEntity<WorkspaceShell>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(panel_entity) = panel.upgrade() else {
        return;
    };
    let name = panel_entity
        .read(cx)
        .new_branch_input
        .read(cx)
        .value()
        .to_string();
    let Some(shell) = shell.upgrade() else {
        return;
    };
    let result = shell.update(cx, |shell, cx| shell.git_create_branch(&name, cx));
    panel_entity.update(cx, |this, cx| {
        match result {
            Ok(()) => {
                this.error = None;
                this.feedback = Some(format!("Created and switched to branch '{}'.", name.trim()));
                this.creating_branch = false;
                this.branch_menu_open = false;
                this.new_branch_input.update(cx, |input, cx| {
                    input.set_value(String::new(), window, cx);
                });
            }
            Err(error) => {
                this.feedback = None;
                this.error = Some(error);
            }
        }
        cx.notify();
    });
}

fn run_switch_branch(
    panel: WeakEntity<GitPanel>,
    shell: WeakEntity<WorkspaceShell>,
    name: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(panel_entity) = panel.upgrade() else {
        return;
    };
    panel_entity.update(cx, |this, cx| {
        this.branch_menu_open = false;
        cx.notify();
    });
    let Some(shell_entity) = shell.upgrade() else {
        return;
    };
    let result = shell_entity.update(cx, |shell, cx| shell.git_switch_branch(&name, window, cx));
    match result {
        Ok(()) => {
            panel_entity.update(cx, |this, cx| {
                this.error = None;
                this.feedback = Some(format!("Switched to branch '{name}'."));
                cx.notify();
            });
        }
        Err(error) => {
            panel_entity.update(cx, |this, cx| {
                this.feedback = None;
                this.error = None;
                cx.notify();
            });
            let message = format_branch_switch_error(&name, &error);
            let shell_for_dialog = shell.clone();
            window.defer(cx, move |window, cx| {
                let _ = shell_for_dialog.update(cx, |shell, cx| {
                    shell.show_git_error_dialog("Could Not Switch Branch", message, window, cx);
                });
            });
        }
    }
}

fn format_branch_switch_error(branch_name: &str, error: &str) -> String {
    const MAX_LINES: usize = 18;
    const HEAD_LINES: usize = 14;
    const TAIL_LINES: usize = 2;

    let lines: Vec<&str> = error.trim().lines().collect();
    let detail = if lines.len() > MAX_LINES {
        let omitted = lines.len() - HEAD_LINES - TAIL_LINES;
        let mut condensed = Vec::with_capacity(HEAD_LINES + TAIL_LINES + 1);
        condensed.extend_from_slice(&lines[..HEAD_LINES]);
        condensed.push("");
        let mut out = condensed.join("\n");
        out.push_str(&format!("… ({omitted} more lines)\n"));
        out.push_str(&lines[lines.len() - TAIL_LINES..].join("\n"));
        out
    } else {
        lines.join("\n")
    };
    format!("Could not switch to branch '{branch_name}':\n\n{detail}")
}

fn compute_loaded_diff(
    repo_root: &Path,
    entry: &GitFileEntry,
    staged: bool,
    binary: &alchitry_toolchain::GitBinary,
) -> LoadedDiff {
    let make_sig = |payload: &str| {
        let mut hasher = DefaultHasher::new();
        payload.hash(&mut hasher);
        DiffSignature {
            path: entry.path.clone(),
            staged,
            patch_hash: hasher.finish(),
            patch_len: payload.len(),
        }
    };
    match git::file_diff(repo_root, entry, staged, binary) {
        Ok(patch) => {
            let signature = make_sig(&patch);
            if patch.trim().is_empty() {
                return LoadedDiff::Message {
                    signature,
                    message: "No text differences to display.".to_owned(),
                };
            }
            let language = diff_language_for_path(&entry.path);
            match DiffFile::parse(&patch) {
                Ok(mut parsed) if !parsed.is_empty() => {
                    if let Some(lang) = language {
                        parsed = parsed
                            .into_iter()
                            .map(|file| file.with_language(lang))
                            .collect();
                    }
                    LoadedDiff::Files {
                        signature,
                        files: parsed,
                    }
                }
                Ok(_) => LoadedDiff::Message {
                    signature,
                    message: "No text differences to display.".to_owned(),
                },
                Err(error) => LoadedDiff::Message {
                    signature,
                    message: format!("Could not parse diff: {error}"),
                },
            }
        }
        Err(error) => LoadedDiff::Message {
            signature: make_sig(&error),
            message: error,
        },
    }
}

fn compute_loaded_commit_diff(
    repo_root: &Path,
    oid: &str,
    binary: &alchitry_toolchain::GitBinary,
) -> LoadedCommitDiff {
    let make_sig = |payload: &str| {
        let mut hasher = DefaultHasher::new();
        payload.hash(&mut hasher);
        CommitDiffSignature {
            oid: oid.to_owned(),
            patch_hash: hasher.finish(),
            patch_len: payload.len(),
        }
    };
    match git::commit_diff(repo_root, oid, binary) {
        Ok(patch) => {
            let signature = make_sig(&patch);
            if patch.trim().is_empty() {
                return LoadedCommitDiff::Message {
                    signature,
                    message: "Empty commit — no file changes to display.".to_owned(),
                };
            }
            match DiffFile::parse(&patch) {
                Ok(parsed) if !parsed.is_empty() => {
                    let files = parsed
                        .into_iter()
                        .map(|file| {
                            if let Some(lang) = diff_language_for_path(file.path()) {
                                file.with_language(lang)
                            } else {
                                file
                            }
                        })
                        .collect();
                    LoadedCommitDiff::Files { signature, files }
                }
                Ok(_) => LoadedCommitDiff::Message {
                    signature,
                    message: "No text differences to display.".to_owned(),
                },
                Err(error) => LoadedCommitDiff::Message {
                    signature,
                    message: format!("Could not parse diff: {error}"),
                },
            }
        }
        Err(error) => LoadedCommitDiff::Message {
            signature: make_sig(&error),
            message: error,
        },
    }
}

fn normalize_openable_key(rel_path: &str) -> String {
    #[cfg(windows)]
    {
        rel_path.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        rel_path.to_owned()
    }
}

fn make_diff_highlighter(
    is_dark: bool,
) -> impl Fn(&str, &str) -> Vec<(std::ops::Range<usize>, HighlightStyle)> + Send + Sync + 'static {
    let palette = if is_dark {
        SyntaxPalette::default()
    } else {
        SyntaxPalette::light()
    };
    move |language: &str, code: &str| highlight_code_block_with_palette(language, code, palette)
}

fn diff_language_for_path(path: &str) -> Option<&'static str> {
    let ext = Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "luc" => Some("lucid"),
        "acf" => Some("acf"),
        "xdc" => Some("xdc"),
        "pcf" => Some("pcf"),
        "sdc" => Some("sdc"),
        "sv" | "svh" | "v" | "vh" => Some("systemverilog"),
        "py" => Some("python"),
        _ => None,
    }
}
