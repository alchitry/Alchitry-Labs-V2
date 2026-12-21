use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Component, Path},
};

use alchitry_diagnostics::FileId;
use alchitry_project::{CONSTRAINT_DIR, FileRole, ProjectFileInfo, SOURCE_DIR, TEST_DIR};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CategoryKind {
    Sources,
    Constraints,
    Testbenches,
}

impl CategoryKind {
    fn title(self) -> &'static str {
        match self {
            Self::Sources => "Sources",
            Self::Constraints => "Constraints",
            Self::Testbenches => "Testbenches",
        }
    }

    fn default_folder(self) -> &'static str {
        match self {
            Self::Sources => SOURCE_DIR,
            Self::Constraints => CONSTRAINT_DIR,
            Self::Testbenches => TEST_DIR,
        }
    }
}

#[derive(Default)]
struct FolderBuilder {
    subfolders: BTreeMap<String, FolderBuilder>,
    files: Vec<FileNodeData>,
}

#[derive(Clone)]
pub(super) struct FileNodeData {
    pub(super) id: FileId,
    pub(super) name: String,
    pub(super) read_only: bool,
    pub(super) renamable: bool,
    pub(super) deletable: bool,
}

pub(super) enum TreeNode {
    Folder {
        key: String,
        name: String,
        category: Option<CategoryKind>,
        is_root: bool,
        subtitle: Option<String>,
        children: Vec<TreeNode>,
    },
    File(FileNodeData),
    IpCore {
        key: String,
        name: String,
        stub: Option<FileNodeData>,
        xci_file: Option<FileId>,
        has_xci: bool,
        status_note: Option<&'static str>,
    },
}

fn insert_into_folder(builder: &mut FolderBuilder, segments: &[String], file: FileNodeData) {
    if let Some((first, rest)) = segments.split_first() {
        let child = builder.subfolders.entry(first.clone()).or_default();
        insert_into_folder(child, rest, file);
    } else {
        builder.files.push(file);
    }
}

fn finalize_folder(
    prefix_key: &str,
    builder: FolderBuilder,
    category: Option<CategoryKind>,
) -> Vec<TreeNode> {
    let mut nodes = Vec::new();
    let mut files = builder.files;
    files.sort_by(|left, right| left.name.cmp(&right.name));
    let mut components_folder = None;
    for (name, child_builder) in builder.subfolders {
        let key = format!("{prefix_key}/{name}");
        let children = finalize_folder(&key, child_builder, category);
        let folder = TreeNode::Folder {
            key,
            name: name.clone(),
            category,
            is_root: false,
            subtitle: None,
            children,
        };
        if name == "Components" {
            components_folder = Some(folder);
        } else {
            nodes.push(folder);
        }
    }
    for file in files {
        nodes.push(TreeNode::File(file));
    }
    if let Some(components) = components_folder {
        nodes.push(components);
    }
    nodes
}

fn component_folders(mut parts: Vec<String>, category: CategoryKind) -> Vec<String> {
    if category == CategoryKind::Constraints
        && parts
            .first()
            .is_some_and(|first| first.eq_ignore_ascii_case(category.title()))
    {
        parts.remove(0);
    }
    let mut folders = vec!["Components".to_owned()];
    folders.extend(parts);
    folders
}

fn file_tree_segments(
    file: &ProjectFileInfo,
    project_root: &Path,
    user_library_dirs: &[std::path::PathBuf],
    category: CategoryKind,
) -> (Vec<String>, String, bool) {
    let raw = file.path.to_string_lossy();
    if let Some(component_path) = raw.strip_prefix("alchitry-component:/") {
        let mut parts: Vec<String> = component_path
            .split('/')
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect();
        let file_name = parts.pop().unwrap_or_else(|| component_path.to_owned());
        return (component_folders(parts, category), file_name, false);
    }
    if file.role == FileRole::Library
        && let Some(relative) = user_library_dirs
            .iter()
            .find_map(|dir| file.path.strip_prefix(dir).ok())
    {
        let mut parts: Vec<String> = relative
            .components()
            .filter_map(|component| match component {
                Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        let file_name = parts
            .pop()
            .unwrap_or_else(|| relative.display().to_string());
        return (component_folders(parts, category), file_name, false);
    }
    if let Some(virtual_name) = raw.strip_prefix("alchitry-string:/") {
        let file_name = Path::new(virtual_name)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(virtual_name)
            .to_owned();
        return (Vec::new(), file_name, false);
    }
    let is_local = file.path.starts_with(project_root);
    let relative = file.path.strip_prefix(project_root).unwrap_or(&file.path);
    let mut parts: Vec<String> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_owned()),
            _ => None,
        })
        .collect();
    if parts
        .first()
        .is_some_and(|first| first.eq_ignore_ascii_case(category.default_folder()))
    {
        parts.remove(0);
    }
    let file_name = parts
        .pop()
        .unwrap_or_else(|| relative.display().to_string());
    let read_only = matches!(file.role, FileRole::Library | FileRole::IpStub);
    let renamable = !read_only && is_local;
    (parts, file_name, renamable)
}

pub(super) fn build_project_tree(session: &crate::services::project::ProjectSession) -> TreeNode {
    let project_root = session.info.path.parent().unwrap_or_else(|| Path::new("."));
    let user_library_dirs = session.component_library.component_directories();
    let mut sources = FolderBuilder::default();
    let mut constraints = FolderBuilder::default();
    let mut tests = FolderBuilder::default();
    let mut ip_stubs: HashMap<FileId, FileNodeData> = HashMap::new();

    for file in &session.info.files {
        if file.role == FileRole::IpStub {
            let name = file
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| file.path.display().to_string());
            ip_stubs.insert(
                file.id,
                FileNodeData {
                    id: file.id,
                    name,
                    read_only: true,
                    renamable: false,
                    deletable: false,
                },
            );
            continue;
        }
        let category = match file.role {
            FileRole::Test => CategoryKind::Testbenches,
            _ if file.language.is_constraint() => CategoryKind::Constraints,
            _ => CategoryKind::Sources,
        };
        let (folders, name, renamable) =
            file_tree_segments(file, project_root, &user_library_dirs, category);
        let read_only = file.role == FileRole::Library;
        let node = FileNodeData {
            id: file.id,
            name,
            read_only,
            renamable,
            deletable: true,
        };
        let target = match category {
            CategoryKind::Sources => &mut sources,
            CategoryKind::Constraints => &mut constraints,
            CategoryKind::Testbenches => &mut tests,
        };
        insert_into_folder(target, &folders, node);
    }

    let mut root_children = vec![
        TreeNode::Folder {
            key: "group:Sources".to_owned(),
            name: CategoryKind::Sources.title().to_owned(),
            category: Some(CategoryKind::Sources),
            is_root: false,
            subtitle: None,
            children: finalize_folder("group:Sources", sources, Some(CategoryKind::Sources)),
        },
        TreeNode::Folder {
            key: "group:Constraints".to_owned(),
            name: CategoryKind::Constraints.title().to_owned(),
            category: Some(CategoryKind::Constraints),
            is_root: false,
            subtitle: None,
            children: finalize_folder(
                "group:Constraints",
                constraints,
                Some(CategoryKind::Constraints),
            ),
        },
        TreeNode::Folder {
            key: "group:Testbenches".to_owned(),
            name: CategoryKind::Testbenches.title().to_owned(),
            category: Some(CategoryKind::Testbenches),
            is_root: false,
            subtitle: None,
            children: finalize_folder("group:Testbenches", tests, Some(CategoryKind::Testbenches)),
        },
    ];

    if !session.info.ip_cores.is_empty() {
        let mut cores: Vec<(usize, &alchitry_project::IpCoreInfo)> =
            session.info.ip_cores.iter().enumerate().collect();
        cores.sort_by(|left, right| left.1.name.cmp(&right.1.name));
        let ip_children = cores
            .into_iter()
            .map(|(index, core)| {
                let stub = core.stub.and_then(|id| ip_stubs.get(&id).cloned());
                let has_xci = core.xci.as_ref().is_some_and(|path| path.is_file());
                let status_note = match (has_xci, stub.is_some()) {
                    (false, false) => Some("(missing XCI & stub)"),
                    (true, false) => Some("(missing stub)"),
                    (false, true) => Some("(missing XCI)"),
                    (true, true) => None,
                };
                TreeNode::IpCore {
                    key: format!("ip:{index}:{}", core.name),
                    name: core.name.clone(),
                    stub,
                    xci_file: core.xci_file,
                    has_xci,
                    status_note,
                }
            })
            .collect();
        root_children.push(TreeNode::Folder {
            key: "group:IpCores".to_owned(),
            name: "IP Cores".to_owned(),
            category: None,
            is_root: false,
            subtitle: None,
            children: ip_children,
        });
    }

    TreeNode::Folder {
        key: "root".to_owned(),
        name: session.info.name.clone(),
        category: None,
        is_root: true,
        subtitle: Some(project_root.display().to_string()),
        children: root_children,
    }
}

/// Collects the keys of nodes that start collapsed: the "Components" folder
/// together with every folder nested inside it, plus each IP core that has a
/// stub file so the stub is hidden until the core is expanded.
pub(super) fn collect_default_collapsed_keys(node: &TreeNode, keys: &mut HashSet<String>) {
    match node {
        TreeNode::Folder {
            key,
            name,
            children,
            ..
        } => {
            if name == "Components" || key.contains("/Components/") {
                keys.insert(key.clone());
            }
            for child in children {
                collect_default_collapsed_keys(child, keys);
            }
        }
        TreeNode::IpCore {
            key, stub: Some(_), ..
        } => {
            keys.insert(key.clone());
        }
        TreeNode::File(_) | TreeNode::IpCore { stub: None, .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use alchitry_diagnostics::FileId;
    use alchitry_project::{FileRole, Language, ProjectFileInfo};

    use super::{CategoryKind, file_tree_segments};

    #[test]
    fn component_constraints_strip_redundant_constraints_folder() {
        let project_root = Path::new("/project");
        let builtin = ProjectFileInfo {
            id: FileId(1),
            path: PathBuf::from("alchitry-component:/Constraints/alchitry.acf"),
            language: Language::Acf,
            role: FileRole::Library,
        };
        assert_eq!(
            file_tree_segments(&builtin, project_root, &[], CategoryKind::Constraints),
            (
                vec!["Components".to_owned()],
                "alchitry.acf".to_owned(),
                false
            )
        );

        let nested_builtin = ProjectFileInfo {
            id: FileId(2),
            path: PathBuf::from("alchitry-component:/Constraints/Custom/board.acf"),
            language: Language::Acf,
            role: FileRole::Library,
        };
        assert_eq!(
            file_tree_segments(
                &nested_builtin,
                project_root,
                &[],
                CategoryKind::Constraints
            ),
            (
                vec!["Components".to_owned(), "Custom".to_owned()],
                "board.acf".to_owned(),
                false
            )
        );

        let user_lib = PathBuf::from("/user/components");
        let user_constraint = ProjectFileInfo {
            id: FileId(3),
            path: user_lib.join("Constraints/io.acf"),
            language: Language::Acf,
            role: FileRole::Library,
        };
        assert_eq!(
            file_tree_segments(
                &user_constraint,
                project_root,
                &[user_lib],
                CategoryKind::Constraints,
            ),
            (vec!["Components".to_owned()], "io.acf".to_owned(), false)
        );

        let source_component = ProjectFileInfo {
            id: FileId(4),
            path: PathBuf::from("alchitry-component:/Conditioning/reset_conditioner.luc"),
            language: Language::Lucid,
            role: FileRole::Library,
        };
        assert_eq!(
            file_tree_segments(&source_component, project_root, &[], CategoryKind::Sources),
            (
                vec!["Components".to_owned(), "Conditioning".to_owned()],
                "reset_conditioner.luc".to_owned(),
                false
            )
        );
    }

    #[test]
    fn local_files_strip_category_default_folder() {
        let project_root = Path::new("/project");
        let source = ProjectFileInfo {
            id: FileId(1),
            path: project_root.join("source/top.luc"),
            language: Language::Lucid,
            role: FileRole::Source,
        };
        assert_eq!(
            file_tree_segments(&source, project_root, &[], CategoryKind::Sources),
            (Vec::new(), "top.luc".to_owned(), true)
        );

        let constraint = ProjectFileInfo {
            id: FileId(2),
            path: project_root.join("constraint/pins.acf"),
            language: Language::Acf,
            role: FileRole::Source,
        };
        assert_eq!(
            file_tree_segments(&constraint, project_root, &[], CategoryKind::Constraints),
            (Vec::new(), "pins.acf".to_owned(), true)
        );

        let test = ProjectFileInfo {
            id: FileId(3),
            path: project_root.join("tests/test_top.py"),
            language: Language::Python,
            role: FileRole::Test,
        };
        assert_eq!(
            file_tree_segments(&test, project_root, &[], CategoryKind::Testbenches),
            (Vec::new(), "test_top.py".to_owned(), true)
        );
    }
}
