use std::path::{Path, PathBuf};

use crate::project::{DocumentOverlay, ProjectSession};
use alchitry_project::{NewFileKind, create_project_file, save_project_as};
use gpui_kit::{Context, Window};
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

use super::shell::WorkspaceShell;

impl WorkspaceShell {
    pub(super) fn open_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = FileDialog::new()
            .add_filter("Alchitry Project", &["alp"])
            .pick_file()
        else {
            return;
        };
        if !self.confirm_unsaved_changes("open another project", cx) {
            return;
        }
        self.open_project_path(path, window, cx);
    }

    fn open_project_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn choose_destination(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = FileDialog::new()
            .set_title("Choose project destination")
            .pick_folder()
        {
            self.destination_parent = Some(path);
        }
        cx.notify();
    }

    pub(super) fn create_selected_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.confirm_unsaved_changes("create a new project", cx) {
            return;
        }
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
        match ProjectSession::create(template, &name, board, destination) {
            Ok(session) => {
                let file_count = session.info.files.len();
                let diagnostic_count = session.diagnostic_count;
                self.set_session(session, window, cx);
                *self.shared.status.borrow_mut() =
                    format!("Created {name} · {file_count} files · {diagnostic_count} diagnostics");
                self.show_create_project = false;
                self.notify_panels(cx);
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not create project: {error}");
                self.notify_panels(cx);
            }
        }
        cx.notify();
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
        if self.shared.documents.borrow().has_unsaved_changes() {
            let result = MessageDialog::new()
                .set_level(MessageLevel::Warning)
                .set_title("Save before copying")
                .set_description("Save all open files before creating the project copy?")
                .set_buttons(MessageButtons::YesNoCancel)
                .show();
            if result != MessageDialogResult::Yes {
                return;
            }
            self.save_all(cx);
            if self.shared.documents.borrow().has_unsaved_changes() {
                return;
            }
        }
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
        let Some(parent) = FileDialog::new()
            .set_title("Choose where to save the project copy")
            .pick_folder()
        else {
            return;
        };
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
        if !self.confirm_unsaved_changes("add a project file", cx) {
            return;
        }
        let Some((project_path, root)) = self.shared.session.borrow().as_ref().map(|session| {
            (
                session.info.path.clone(),
                session
                    .info
                    .path
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .to_owned(),
            )
        }) else {
            *self.shared.status.borrow_mut() = "Open a project before adding files.".to_owned();
            cx.notify();
            return;
        };
        let (file_name, filter, extension) = match kind {
            NewFileKind::Lucid => ("new_module.luc", "Lucid Source", "luc"),
            NewFileKind::SystemVerilog => ("new_module.sv", "SystemVerilog Source", "sv"),
            NewFileKind::Acf => ("new_constraints.acf", "Alchitry Constraints", "acf"),
            NewFileKind::PythonTest => ("new_test.py", "Python Testbench", "py"),
        };
        let Some(path) = FileDialog::new()
            .set_title("Create project file")
            .set_directory(&root)
            .set_file_name(file_name)
            .add_filter(filter, &[extension])
            .save_file()
        else {
            return;
        };
        let module_name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(sanitize_module_name)
            .unwrap_or_else(|| "new_module".to_owned());
        let contents = match kind {
            NewFileKind::Lucid => format!("module {module_name} () {{\n}}\n"),
            NewFileKind::SystemVerilog => format!("module {module_name};\nendmodule\n"),
            NewFileKind::Acf => "// Pin and clock constraints\n".to_owned(),
            NewFileKind::PythonTest => {
                "import cocotb\n\n\n@cocotb.test()\nasync def test_placeholder(dut):\n    assert dut is not None\n".to_owned()
            }
        };
        let relative = match path.strip_prefix(&root) {
            Ok(relative) => relative.to_owned(),
            Err(_) => {
                *self.shared.status.borrow_mut() =
                    "New files must be created inside the project directory.".to_owned();
                cx.notify();
                return;
            }
        };
        match create_project_file(&project_path, relative, kind, &contents) {
            Ok(path) => {
                *self.shared.status.borrow_mut() = format!("Created {}", path.display());
                self.refresh_project_preserving_overlays(window, cx);
            }
            Err(error) => {
                *self.shared.status.borrow_mut() =
                    format!("Could not create project file: {error}");
            }
        }
        cx.notify();
    }

    fn refresh_project_preserving_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (project_path, overlays, open_paths, active_path, split) = {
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
                .map(|document| DocumentOverlay {
                    path: document.path.clone(),
                    text: document.text.clone(),
                    role: document.role,
                })
                .collect::<Vec<_>>();
            let documents = self.shared.documents.borrow();
            let editor_panel = self.editor_panel.read(cx);
            let open_paths = editor_panel
                .open_tabs
                .iter()
                .filter_map(|id| documents.get(*id).map(|document| document.path.clone()))
                .collect::<Vec<_>>();
            let active_path = self
                .shared
                .active_file
                .borrow()
                .and_then(|id| documents.get(id).map(|document| document.path.clone()));
            (
                session.info.path.clone(),
                overlays,
                open_paths,
                active_path,
                editor_panel.split,
            )
        };
        let session = match ProjectSession::open_with_overlays(project_path, overlays) {
            Ok(session) => session,
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not refresh project: {error}");
                return;
            }
        };
        self.set_session(session, window, cx);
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
            self.editor_panel.update(cx, |panel, cx| {
                panel.reset();
                for id in ids {
                    panel.open_file(id, window, cx);
                }
                if let Some(active) = active {
                    panel.open_file(active, window, cx);
                }
                if let Some(split) = split {
                    panel.split(split, window, cx);
                }
            });
        }
        self.notify_panels(cx);
    }
}

fn sanitize_module_name(value: &str) -> String {
    let mut name = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if name.is_empty()
        || name
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_digit())
    {
        name.insert(0, '_');
    }
    name
}

#[cfg(test)]
mod tests {
    use super::sanitize_module_name;

    #[test]
    fn new_hdl_module_names_are_valid_identifiers() {
        assert_eq!(sanitize_module_name("my counter.v1"), "my_counter_v1");
        assert_eq!(sanitize_module_name("123-counter"), "_123_counter");
    }
}
