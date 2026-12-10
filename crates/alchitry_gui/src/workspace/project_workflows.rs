use std::path::{Path, PathBuf};

use crate::project::{DocumentOverlay, ProjectSession};
use alchitry_diagnostics::FileId;
use alchitry_project::{
    NewFileKind, create_project_file, delete_project_file, rename_project_file, save_project_as,
};
use gpui_kit::{Context, Focusable as _, Window};
use rfd::{AsyncFileDialog, AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};

use super::shell::WorkspaceShell;

impl WorkspaceShell {
    pub(super) fn open_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let path = AsyncFileDialog::new()
                .add_filter("Alchitry Project", &["alp"])
                .pick_file()
                .await
                .map(|file| file.path().to_path_buf());
            let _ = this.update_in(cx, |shell, window, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                let Some(path) = path else {
                    return;
                };
                shell.with_unsaved_confirmation(
                    "open another project".to_owned(),
                    true,
                    window,
                    cx,
                    move |shell, window, cx| shell.open_project_path(path, window, cx),
                );
            });
        })
        .detach();
    }

    pub(crate) fn open_project_path(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ProjectSession::open(&path) {
            Ok(session) => {
                let name = session.info.name.clone();
                let file_count = session.info.files.len();
                let diagnostic_count = session.diagnostic_count;
                self.set_session(session, window, cx);
                *self.shared.status.borrow_mut() =
                    format!("Opened {name} · {file_count} files · {diagnostic_count} diagnostics");
                self.show_create_project = false;
                self.notify_panels(cx);
            }
            Err(error) => {
                if self
                    .settings_store
                    .settings()
                    .last_project
                    .as_ref()
                    .is_some_and(|saved| saved == &path)
                {
                    self.settings_store.set_last_project(None);
                }
                *self.shared.status.borrow_mut() = format!("Could not open project: {error}");
                self.notify_panels(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn begin_create_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.templates.is_empty() {
            *self.shared.status.borrow_mut() = self
                .template_error
                .clone()
                .unwrap_or_else(|| "No bundled project templates are available.".to_owned());
            cx.notify();
            return;
        }
        self.show_settings = false;
        self.selected_template = 0;
        self.selected_board = 0;
        self.destination_parent = None;
        let default_name = self.templates[0].name.clone();
        self.name_input.update(cx, |input, cx| {
            input.set_value(default_name, window, cx);
        });
        self.show_create_project = true;
        cx.notify();
    }

    pub(super) fn choose_destination(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let path = AsyncFileDialog::new()
                .set_title("Choose project destination")
                .pick_folder()
                .await
                .map(|folder| folder.path().to_path_buf());
            let _ = this.update_in(cx, |shell, _, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                if let Some(path) = path {
                    shell.destination_parent = Some(path);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn create_selected_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(template) = self.templates.get(self.selected_template) else {
            *self.shared.status.borrow_mut() = "Select a project template.".to_owned();
            cx.notify();
            return;
        };
        let name = self.name_input.read(cx).value().to_string();
        let Some(board) = template.compatible_boards.get(self.selected_board).copied() else {
            *self.shared.status.borrow_mut() = "Select a compatible board.".to_owned();
            cx.notify();
            return;
        };
        let Some(parent) = self.destination_parent.as_ref() else {
            *self.shared.status.borrow_mut() = "Choose a destination folder first.".to_owned();
            cx.notify();
            return;
        };
        let destination = parent.join(&name);
        let template = template.clone();
        self.with_unsaved_confirmation(
            "create a new project".to_owned(),
            true,
            window,
            cx,
            move |shell, window, cx| {
                match ProjectSession::create(&template, &name, board, destination) {
                    Ok(session) => {
                        let file_count = session.info.files.len();
                        let diagnostic_count = session.diagnostic_count;
                        shell.set_session(session, window, cx);
                        *shell.shared.status.borrow_mut() = format!(
                            "Created {name} · {file_count} files · {diagnostic_count} diagnostics"
                        );
                        shell.show_create_project = false;
                        shell.notify_panels(cx);
                    }
                    Err(error) => {
                        *shell.shared.status.borrow_mut() =
                            format!("Could not create project: {error}");
                        shell.notify_panels(cx);
                    }
                }
                cx.notify();
            },
        );
    }

    pub(super) fn select_template(
        &mut self,
        offset: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.templates.is_empty() {
            return;
        }
        let count = self.templates.len() as isize;
        self.selected_template =
            (self.selected_template as isize + offset).rem_euclid(count) as usize;
        self.selected_board = 0;
        let default_name = self.templates[self.selected_template].name.clone();
        self.name_input.update(cx, |input, cx| {
            input.set_value(default_name, window, cx);
        });
        cx.notify();
    }

    pub(super) fn cycle_board(&mut self, offset: isize, cx: &mut Context<Self>) {
        let Some(template) = self.templates.get(self.selected_template) else {
            return;
        };
        if template.compatible_boards.is_empty() {
            return;
        }
        let count = template.compatible_boards.len() as isize;
        self.selected_board = (self.selected_board as isize + offset).rem_euclid(count) as usize;
        cx.notify();
    }

    pub(super) fn save_project_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.with_unsaved_confirmation(
            "save a project copy".to_owned(),
            false,
            window,
            cx,
            |shell, window, cx| shell.choose_copy_destination(window, cx),
        );
    }

    fn choose_copy_destination(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((source, name)) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| (session.info.path.clone(), session.info.name.clone()))
        else {
            *self.shared.status.borrow_mut() = "Open a project before saving a copy.".to_owned();
            cx.notify();
            return;
        };
        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let parent = AsyncFileDialog::new()
                .set_title("Choose where to save the project copy")
                .pick_folder()
                .await
                .map(|folder| folder.path().to_path_buf());
            let _ = this.update_in(cx, |shell, window, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                let Some(parent) = parent else {
                    return;
                };
                shell.create_project_copy(source, name, parent, window, cx);
            });
        })
        .detach();
    }

    fn create_project_copy(
        &mut self,
        source: PathBuf,
        name: String,
        parent: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let destination = parent.join(format!("{name} Copy"));
        match save_project_as(&source, &destination)
            .and_then(|path| ProjectSession::open(path).map_err(std::io::Error::other))
        {
            Ok(session) => {
                let new_name = session.info.name.clone();
                self.set_session(session, window, cx);
                *self.shared.status.borrow_mut() = format!("Created independent copy: {new_name}");
                self.notify_panels(cx);
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not save project copy: {error}");
            }
        }
        cx.notify();
    }

    pub(super) fn create_new_file(
        &mut self,
        kind: NewFileKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shared.session.borrow().is_none() {
            *self.shared.status.borrow_mut() = "Open a project before adding files.".to_owned();
            cx.notify();
            return;
        }
        self.show_settings = false;
        self.new_file_kind = Some(kind);
        self.new_file_error = None;
        let default_name = match kind {
            NewFileKind::Lucid | NewFileKind::SystemVerilog => "new_module",
            NewFileKind::Acf => "new_constraints",
            NewFileKind::PythonTest => "new_test",
        };
        self.new_file_name_input.update(cx, |input, cx| {
            input.set_value(default_name, window, cx);
        });
        cx.notify();
    }

    pub(super) fn submit_new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.new_file_kind else {
            return;
        };
        let name = self.new_file_name_input.read(cx).value().to_string();
        let name = match normalize_new_file_name(&name, kind) {
            Ok(name) => name,
            Err(error) => {
                self.new_file_error = Some(error);
                cx.notify();
                return;
            }
        };
        let Some(project_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            self.new_file_kind = None;
            *self.shared.status.borrow_mut() = "Open a project before adding files.".to_owned();
            cx.notify();
            return;
        };
        let relative = project_relative_file_path(kind, &name);
        let module_name = Path::new(&name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("new_module");
        let contents = match kind {
            NewFileKind::Lucid => format!("module {module_name} () {{\n}}\n"),
            NewFileKind::SystemVerilog => format!("module {module_name};\nendmodule\n"),
            NewFileKind::Acf => "// Pin and clock constraints\n".to_owned(),
            NewFileKind::PythonTest => {
                "import cocotb\n\n\n@cocotb.test()\nasync def test_placeholder(dut):\n    assert dut is not None\n".to_owned()
            }
        };
        match create_project_file(&project_path, relative, kind, &contents) {
            Ok(path) => {
                *self.shared.status.borrow_mut() = format!("Created {}", path.display());
                self.new_file_kind = None;
                self.new_file_error = None;
                self.refresh_project_preserving_overlays(window, cx, Some(path));
            }
            Err(error) => {
                self.new_file_error = Some(format!("Could not create project file: {error}"));
            }
        }
        cx.notify();
    }

    pub(super) fn cancel_new_file(&mut self, cx: &mut Context<Self>) {
        self.new_file_kind = None;
        self.new_file_error = None;
        cx.notify();
    }

    pub(crate) fn start_rename_file(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.shared.documents.borrow().get(file).cloned() else {
            return;
        };
        if doc.read_only {
            *self.shared.status.borrow_mut() =
                "Read-only component files cannot be renamed.".to_owned();
            cx.notify();
            return;
        }
        let current_name = doc
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        self.show_settings = false;
        self.show_create_project = false;
        self.new_file_kind = None;
        self.rename_target_file = Some(file);
        self.rename_error = None;
        self.rename_input.update(cx, |input, cx| {
            input.set_value(current_name, window, cx);
        });
        self.rename_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(crate) fn submit_rename_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.rename_target_file else {
            return;
        };
        let new_name = self.rename_input.read(cx).value().to_string();
        let Some(project_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            self.rename_target_file = None;
            cx.notify();
            return;
        };
        let Some(old_path) = self
            .shared
            .documents
            .borrow()
            .get(file)
            .map(|doc| doc.path.clone())
        else {
            self.rename_target_file = None;
            cx.notify();
            return;
        };
        match rename_project_file(&project_path, &old_path, &new_name) {
            Ok(new_path) => {
                *self.shared.status.borrow_mut() = format!("Renamed to {}", new_path.display());
                self.rename_target_file = None;
                self.rename_error = None;
                self.refresh_project_with_changes(
                    window,
                    cx,
                    Some(new_path.clone()),
                    Some((old_path, new_path)),
                    None,
                );
            }
            Err(error) => {
                self.rename_error = Some(format!("Could not rename file: {error}"));
            }
        }
        cx.notify();
    }

    pub(super) fn cancel_rename_file(&mut self, cx: &mut Context<Self>) {
        self.rename_target_file = None;
        self.rename_error = None;
        cx.notify();
    }

    pub(super) fn request_delete_file(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.shared.documents.borrow().get(file).cloned() else {
            return;
        };
        let Some(project_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            return;
        };
        let file_name = doc
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| doc.path.display().to_string());
        let project_root = project_path.parent();
        let deletes_from_disk =
            !doc.read_only && project_root.is_some_and(|root| doc.path.starts_with(root));
        let prompt = if deletes_from_disk {
            format!("Delete `{file_name}` from the project and disk?")
        } else {
            format!("Remove `{file_name}` from the project?")
        };
        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        let target_path = doc.path;
        cx.spawn_in(window, async move |this, cx| {
            let result = AsyncMessageDialog::new()
                .set_level(MessageLevel::Warning)
                .set_title("Delete project file")
                .set_description(prompt)
                .set_buttons(MessageButtons::YesNo)
                .show()
                .await;
            let _ = this.update_in(cx, |shell, window, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                if result != MessageDialogResult::Yes {
                    return;
                }
                shell.delete_project_file_path(project_path, target_path, window, cx);
            });
        })
        .detach();
    }

    pub(crate) fn delete_project_file_path(
        &mut self,
        project_path: PathBuf,
        target_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match delete_project_file(&project_path, &target_path) {
            Ok(()) => {
                *self.shared.status.borrow_mut() = format!("Removed {}", target_path.display());
                self.refresh_project_with_changes(window, cx, None, None, Some(target_path));
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not remove file: {error}");
            }
        }
        cx.notify();
    }

    fn refresh_project_preserving_overlays(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        newly_created: Option<PathBuf>,
    ) {
        self.refresh_project_with_changes(window, cx, newly_created, None, None);
    }

    fn refresh_project_with_changes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        focus_path: Option<PathBuf>,
        renamed: Option<(PathBuf, PathBuf)>,
        removed: Option<PathBuf>,
    ) {
        self.prune_closed_editor_panels(cx);
        let remap_path = |path: PathBuf| -> Option<PathBuf> {
            if removed
                .as_ref()
                .is_some_and(|removed_path| *removed_path == path)
            {
                return None;
            }
            if let Some((old_path, new_path)) = &renamed
                && *old_path == path
            {
                return Some(new_path.clone());
            }
            Some(path)
        };
        let (project_path, overlays, open_paths, active_path) = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                return;
            };
            let overlays = self
                .shared
                .documents
                .borrow()
                .iter()
                .filter(|document| document.dirty)
                .filter_map(|document| {
                    let path = remap_path(document.path.clone())?;
                    Some(DocumentOverlay {
                        path,
                        text: document.text.clone(),
                        role: document.role,
                    })
                })
                .collect::<Vec<_>>();
            let documents = self.shared.documents.borrow();
            let mut open_paths = Vec::new();
            for entry in &self.editor_panels {
                let file_id = entry.panel.read(cx).file;
                if let Some(document) = documents.get(file_id)
                    && let Some(mapped) = remap_path(document.path.clone())
                    && !open_paths.contains(&mapped)
                {
                    open_paths.push(mapped);
                }
            }
            let active_path = focus_path.clone().or_else(|| {
                self.shared.active_file.borrow().and_then(|id| {
                    documents
                        .get(id)
                        .and_then(|document| remap_path(document.path.clone()))
                })
            });
            if let Some(path) = focus_path.as_ref()
                && !open_paths.contains(path)
            {
                open_paths.push(path.clone());
            }
            (session.info.path.clone(), overlays, open_paths, active_path)
        };
        let session = match ProjectSession::open_with_overlays(project_path, overlays) {
            Ok(session) => session,
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not refresh project: {error}");
                return;
            }
        };
        self.set_session_with_initial(session, false, window, cx);
        if !open_paths.is_empty() {
            let ids = open_paths
                .iter()
                .filter_map(|path| {
                    self.shared
                        .documents
                        .borrow()
                        .iter()
                        .find(|document| document.path == *path)
                        .map(|document| document.id)
                })
                .collect::<Vec<_>>();
            let active = active_path.and_then(|path| {
                self.shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path == path)
                    .map(|document| document.id)
            });
            for id in ids {
                self.open_file(id, window, cx);
            }
            if let Some(active) = active {
                self.open_file(active, window, cx);
            }
        }
        self.notify_panels(cx);
    }
}

fn normalize_new_file_name(value: &str, kind: NewFileKind) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("Enter a file name.".to_owned());
    }
    if value.contains(['/', '\\']) || value.contains([':', '<', '>', '"', '|', '?', '*']) {
        return Err("Enter a file name without path separators or reserved characters.".to_owned());
    }
    if value.ends_with(['.', ' ']) || value.chars().any(char::is_control) {
        return Err("File names cannot end with a dot or space.".to_owned());
    }
    let extension = match kind {
        NewFileKind::Lucid => "luc",
        NewFileKind::SystemVerilog => "sv",
        NewFileKind::Acf => "acf",
        NewFileKind::PythonTest => "py",
    };
    let stem = match value.rsplit_once('.') {
        Some((stem, supplied_extension)) if supplied_extension.eq_ignore_ascii_case(extension) => {
            stem
        }
        Some((_, supplied_extension)) if !supplied_extension.is_empty() => {
            return Err(format!(
                "This file type requires the .{extension} extension."
            ));
        }
        _ => value,
    };
    if stem.is_empty()
        || !stem
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
        || stem
            .chars()
            .next()
            .is_some_and(|character| !character.is_ascii_alphabetic() && character != '_')
    {
        return Err("Use a name starting with a letter or underscore, followed by letters, digits, or underscores.".to_owned());
    }
    if matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return Err("This name is reserved by Windows.".to_owned());
    }
    Ok(format!("{stem}.{extension}"))
}

fn project_relative_file_path(kind: NewFileKind, name: &str) -> PathBuf {
    let folder = match kind {
        NewFileKind::Lucid | NewFileKind::SystemVerilog => "source",
        NewFileKind::Acf => "constraints",
        NewFileKind::PythonTest => "testbench",
    };
    Path::new(folder).join(name)
}

#[cfg(test)]
mod tests {
    use super::{normalize_new_file_name, project_relative_file_path};
    use alchitry_project::NewFileKind;
    use std::path::Path;

    #[test]
    fn new_file_names_are_validated_and_receive_the_kind_extension() {
        assert_eq!(
            normalize_new_file_name("Counter", NewFileKind::Lucid).unwrap(),
            "Counter.luc"
        );
        assert_eq!(
            normalize_new_file_name("counter.sv", NewFileKind::SystemVerilog).unwrap(),
            "counter.sv"
        );
        assert!(normalize_new_file_name("", NewFileKind::Acf).is_err());
        assert!(normalize_new_file_name("../bad", NewFileKind::Lucid).is_err());
        assert!(normalize_new_file_name("9bad", NewFileKind::SystemVerilog).is_err());
        assert!(normalize_new_file_name("bad.txt", NewFileKind::Acf).is_err());
        assert!(normalize_new_file_name("CON", NewFileKind::PythonTest).is_err());
    }

    #[test]
    fn new_files_use_the_folder_for_their_project_role() {
        assert_eq!(
            project_relative_file_path(NewFileKind::Lucid, "module.luc"),
            Path::new("source/module.luc")
        );
        assert_eq!(
            project_relative_file_path(NewFileKind::Acf, "board.acf"),
            Path::new("constraints/board.acf")
        );
        assert_eq!(
            project_relative_file_path(NewFileKind::PythonTest, "test.py"),
            Path::new("testbench/test.py")
        );
    }
}
