use std::{
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewFileKind {
    Lucid,
    SystemVerilog,
    Acf,
    PythonTest,
}

impl NewFileKind {
    fn extension(self) -> &'static str {
        match self {
            Self::Lucid => "luc",
            Self::SystemVerilog => "sv",
            Self::Acf => "acf",
            Self::PythonTest => "py",
        }
    }

    fn list_key(self) -> &'static str {
        match self {
            Self::Lucid | Self::SystemVerilog => "sourceFiles",
            Self::Acf => "constraintFiles",
            Self::PythonTest => "testFiles",
        }
    }
}

pub fn create_project_file(
    project_path: impl AsRef<Path>,
    relative_path: impl AsRef<Path>,
    kind: NewFileKind,
    contents: &str,
) -> io::Result<PathBuf> {
    let relative_path = validate_relative_file_path(relative_path.as_ref(), kind)?;
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?;
    let target = project_root.join(&relative_path);
    ensure_no_symlink_parents(project_root, &relative_path)?;

    let mut json = read_project_json(&project_path)?;
    {
        let project = project_data_mut(&mut json)?;
        ensure_no_registered_collision(project, &relative_path)?;
    }
    if fs::symlink_metadata(&target).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("Project file {} already exists.", target.display()),
        ));
    }

    let mut created_directories = Vec::new();
    create_parent_directories(project_root, &relative_path, &mut created_directories)?;
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
    {
        Ok(file) => file,
        Err(error) => {
            remove_empty_directories(&created_directories);
            return Err(error);
        }
    };
    if let Err(error) = file
        .write_all(contents.as_bytes())
        .and_then(|_| file.sync_all())
    {
        let _ = fs::remove_file(&target);
        remove_empty_directories(&created_directories);
        return Err(error);
    }
    drop(file);

    let registration = project_data_mut(&mut json)
        .and_then(|project| register_reference(project, kind, &relative_path));
    if let Err(error) = registration.and_then(|_| write_project_json(&project_path, &json)) {
        let _ = fs::remove_file(&target);
        remove_empty_directories(&created_directories);
        return Err(error);
    }
    Ok(target)
}

pub fn register_project_file(
    project_path: impl AsRef<Path>,
    relative_path: impl AsRef<Path>,
    kind: NewFileKind,
) -> io::Result<()> {
    let relative_path = validate_relative_file_path(relative_path.as_ref(), kind)?;
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?;
    let target = project_root.join(&relative_path);
    ensure_no_symlink_parents(project_root, &relative_path)?;
    if !target.is_file() || fs::symlink_metadata(&target)?.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Project file {} does not exist as a regular file.",
                target.display()
            ),
        ));
    }
    let mut json = read_project_json(&project_path)?;
    let project = project_data_mut(&mut json)?;
    ensure_no_registered_collision(project, &relative_path)?;
    register_reference(project, kind, &relative_path)?;
    write_project_json(&project_path, &json)
}

pub fn save_project_as(
    source_project: impl AsRef<Path>,
    destination_directory: impl AsRef<Path>,
) -> io::Result<PathBuf> {
    let source_project = project_file_path(source_project.as_ref())?;
    let source_root = source_project
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Project has no parent."))?
        .canonicalize()?;
    let destination_directory = destination_directory.as_ref();
    let parent = existing_parent(destination_directory)?;
    let name = destination_directory
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid destination name."))?;
    alchitry_library::validate_project_name(name)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    let destination_directory = parent.join(name);
    if path_exists(&destination_directory)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "Project destination {} already exists.",
                destination_directory.display()
            ),
        ));
    }
    if path_starts_with(&destination_directory, &source_root) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A project cannot be copied into its own directory.",
        ));
    }

    let stage = create_staging_directory(&parent, name)?;
    let staged_project = stage.join(format!("{name}.alp"));
    let result = (|| {
        copy_project_tree(
            &source_root,
            &stage,
            source_project.file_name().unwrap_or_default(),
            true,
        )?;
        let mut json = read_project_json(&source_project)?;
        let project = project_data_mut(&mut json)?;
        rebase_project_references(project, &source_root, &destination_directory)?;
        project.insert("projectName".to_owned(), Value::String(name.to_owned()));
        write_new_json(&staged_project, &json)?;
        Ok::<(), io::Error>(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }
    match path_exists(&destination_directory) {
        Ok(false) => {}
        Ok(true) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "Project destination {} already exists.",
                    destination_directory.display()
                ),
            ));
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(error);
        }
    }
    if let Err(error) = fs::rename(&stage, &destination_directory) {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }
    Ok(destination_directory.join(format!("{name}.alp")))
}

fn validate_relative_file_path(path: &Path, kind: NewFileKind) -> io::Result<PathBuf> {
    let value = path.to_string_lossy();
    let extension = path.extension().and_then(|extension| extension.to_str());
    let valid_extension = extension
        .is_some_and(|extension| extension.eq_ignore_ascii_case(kind.extension()))
        || (kind == NewFileKind::SystemVerilog
            && extension.is_some_and(|extension| extension.eq_ignore_ascii_case("v")));
    if value.is_empty()
        || value.contains('\\')
        || value.contains(':')
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        || !valid_extension
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "File path must be a safe project-relative .{} path.",
                kind.extension()
            ),
        ));
    }
    Ok(path.to_owned())
}

fn project_file_path(path: &Path) -> io::Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Project path {} is not a regular file.", path.display()),
        ));
    }
    if path.extension().and_then(|extension| extension.to_str()) != Some("alp") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file must have the .alp extension.",
        ));
    }
    path.canonicalize()
}

fn read_project_json(path: &Path) -> io::Result<Value> {
    let contents = fs::read_to_string(path)?;
    serde_json::from_str(&contents)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn project_data_mut(json: &mut Value) -> io::Result<&mut Map<String, Value>> {
    let root = json.as_object_mut().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Project JSON root must be an object.",
        )
    })?;
    if root
        .get("project")
        .is_some_and(|project| project.is_object())
    {
        root.get_mut("project")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid project object."))
    } else {
        Ok(root)
    }
}

fn ensure_no_registered_collision(project: &Map<String, Value>, path: &Path) -> io::Result<()> {
    let requested = normalized_path(path);
    for key in ["sourceFiles", "constraintFiles", "testFiles"] {
        if let Some(files) = project.get(key).and_then(Value::as_array)
            && files.iter().any(|reference| {
                disk_reference_path(reference).is_some_and(|registered| {
                    paths_equal(&normalized_path(Path::new(registered)), &requested)
                })
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("Project path {} is already registered.", path.display()),
            ));
        }
    }
    if let Some(cores) = project.get("ipCores").and_then(Value::as_array) {
        for core in cores {
            let mut references = Vec::new();
            if let Some(stub) = core.get("stub") {
                references.push(stub);
            }
            if let Some(files) = core.get("files").and_then(Value::as_array) {
                references.extend(files);
            }
            if references.iter().any(|reference| {
                disk_reference_path(reference).is_some_and(|registered| {
                    paths_equal(&normalized_path(Path::new(registered)), &requested)
                })
            }) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("Project path {} is already registered.", path.display()),
                ));
            }
        }
    }
    Ok(())
}

fn disk_reference_path(reference: &Value) -> Option<&str> {
    let file = reference.get("file").unwrap_or(reference);
    if let Some(path) = file.as_str() {
        return Some(path);
    }
    let object = file.as_object()?;
    if object
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind != "DiskFile")
    {
        return None;
    }
    object.get("path")?.as_str()
}

fn register_reference(
    project: &mut Map<String, Value>,
    kind: NewFileKind,
    path: &Path,
) -> io::Result<()> {
    let files = project
        .entry(kind.list_key().to_owned())
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Project field {} must be an array.", kind.list_key()),
            )
        })?;
    files.push(serde_json::json!({
        "file": {
            "type": "DiskFile",
            "path": path.to_string_lossy().replace('\\', "/")
        }
    }));
    Ok(())
}

fn ensure_no_symlink_parents(root: &Path, relative: &Path) -> io::Result<()> {
    let mut current = root.to_owned();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "Project path {} traverses a symbolic link.",
                        current.display()
                    ),
                ));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "Project path parent {} is not a directory.",
                        current.display()
                    ),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn create_parent_directories(
    root: &Path,
    relative: &Path,
    created: &mut Vec<PathBuf>,
) -> io::Result<()> {
    let mut current = root.to_owned();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        current.push(component.as_os_str());
        if !current.exists() {
            match fs::create_dir(&current) {
                Ok(()) => created.push(current.clone()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    remove_empty_directories(created);
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

fn remove_empty_directories(directories: &[PathBuf]) {
    for directory in directories.iter().rev() {
        let _ = fs::remove_dir(directory);
    }
}

fn write_project_json(path: &Path, json: &Value) -> io::Result<()> {
    let temporary = write_temporary_json(path, json)?;
    #[cfg(not(windows))]
    {
        if let Err(error) = fs::rename(&temporary, path) {
            let _ = fs::remove_file(temporary);
            return Err(error);
        }
    }
    #[cfg(windows)]
    {
        let backup = unique_sibling_path(path, "backup");
        if let Err(error) = fs::rename(path, &backup) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        if let Err(error) = fs::rename(&temporary, path) {
            let _ = fs::rename(&backup, path);
            let _ = fs::remove_file(temporary);
            return Err(error);
        }
        let _ = fs::remove_file(backup);
    }
    Ok(())
}

fn write_new_json(path: &Path, json: &Value) -> io::Result<()> {
    let contents = serde_json::to_vec_pretty(json)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(&contents)?;
    file.sync_all()
}

fn write_temporary_json(path: &Path, json: &Value) -> io::Result<PathBuf> {
    let contents = serde_json::to_vec_pretty(json)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    for _ in 0..100 {
        let temporary = unique_sibling_path(path, "tmp");
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(&contents).and_then(|_| file.sync_all()) {
                    let _ = fs::remove_file(&temporary);
                    return Err(error);
                }
                return Ok(temporary);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to reserve a temporary project file",
    ))
}

fn unique_sibling_path(path: &Path, suffix: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{file_name}.{suffix}-{}-{id}", std::process::id()))
}

fn existing_parent(path: &Path) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !parent.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Destination parent {} does not exist.", parent.display()),
        ));
    }
    parent.canonicalize()
}

fn path_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn create_staging_directory(parent: &Path, name: &str) -> io::Result<PathBuf> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".{name}.stage-{}-{id}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to reserve a project staging directory",
    ))
}

fn copy_project_tree(
    source: &Path,
    destination: &Path,
    project_file: &std::ffi::OsStr,
    is_project_root: bool,
) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let source_path = entry.path();
        let name = entry.file_name();
        if is_project_root
            && name == project_file
            && source_path
                .extension()
                .and_then(|extension| extension.to_str())
                == Some("alp")
        {
            continue;
        }
        let relative = source_path
            .strip_prefix(source)
            .expect("walked path is below project root");
        if is_generated_project_asset(relative) {
            continue;
        }
        let metadata = fs::symlink_metadata(&source_path)?;
        if metadata.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Project copy cannot safely include symbolic link {}.",
                    source_path.display()
                ),
            ));
        }
        let destination_path = destination.join(&name);
        if metadata.is_dir() {
            fs::create_dir(&destination_path)?;
            copy_project_tree(&source_path, &destination_path, project_file, false)?;
        } else if metadata.is_file() {
            fs::copy(source_path, destination_path)?;
        }
    }
    Ok(())
}

fn is_generated_project_asset(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component.as_os_str().to_string_lossy().as_ref(),
            ".git"
                | "target"
                | "build"
                | "out"
                | ".cache"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".ruff_cache"
                | "__pycache__"
                | ".Xil"
                | ".runs"
        )
    }) || path
        .extension()
        .is_some_and(|extension| matches!(extension.to_string_lossy().as_ref(), "pyc" | "pyo"))
}

fn rebase_project_references(
    project: &mut Map<String, Value>,
    source_root: &Path,
    destination_root: &Path,
) -> io::Result<()> {
    for key in ["sourceFiles", "constraintFiles", "testFiles"] {
        if let Some(files) = project.get_mut(key).and_then(Value::as_array_mut) {
            for reference in files {
                rebase_file_reference(reference, source_root, destination_root)?;
            }
        }
    }
    if let Some(cores) = project.get_mut("ipCores").and_then(Value::as_array_mut) {
        for core in cores {
            if let Some(stub) = core.get_mut("stub") {
                rebase_file_reference(stub, source_root, destination_root)?;
            }
            if let Some(files) = core.get_mut("files").and_then(Value::as_array_mut) {
                for file in files {
                    rebase_file_reference(file, source_root, destination_root)?;
                }
            }
        }
    }
    Ok(())
}

fn rebase_file_reference(
    reference: &mut Value,
    source_root: &Path,
    destination_root: &Path,
) -> io::Result<()> {
    let file = if reference.get("file").is_some() {
        reference
            .get_mut("file")
            .expect("file field exists after checking it")
    } else {
        reference
    };
    let is_string = file.is_string();
    let Some(path_value) = (if let Some(path) = file.as_str() {
        Some(path.to_owned())
    } else {
        let Some(object) = file.as_object() else {
            return Ok(());
        };
        if object
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind != "DiskFile")
        {
            return Ok(());
        }
        object
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }) else {
        return Ok(());
    };
    let original = PathBuf::from(&path_value);
    let target = if original.is_absolute() {
        original
    } else {
        source_root.join(original)
    };
    let target = target.canonicalize().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "Unable to preserve project reference {}: {error}",
                target.display()
            ),
        )
    })?;
    let rebased = if target.starts_with(source_root) {
        target
            .strip_prefix(source_root)
            .expect("checked prefix")
            .to_owned()
    } else {
        relative_path(destination_root, &target).unwrap_or(target)
    };
    let rebased = rebased.to_string_lossy().replace('\\', "/");
    if is_string {
        *file = Value::String(rebased);
    } else if let Some(object) = file.as_object_mut()
        && let Some(path) = object.get_mut("path")
    {
        *path = Value::String(rebased);
    }
    Ok(())
}

fn relative_path(from: &Path, to: &Path) -> Option<PathBuf> {
    let from = from.components().collect::<Vec<_>>();
    let to = to.components().collect::<Vec<_>>();
    let common = from
        .iter()
        .zip(&to)
        .take_while(|(left, right)| left == right)
        .count();
    if common == 0 {
        return None;
    }
    let mut result = PathBuf::new();
    for component in &from[common..] {
        if matches!(component, Component::Normal(_)) {
            result.push("..");
        }
    }
    for component in &to[common..] {
        result.push(component.as_os_str());
    }
    Some(result)
}

fn normalized_path(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::CurDir => None,
            Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_owned()),
            Component::RootDir => Some("/".to_owned()),
            Component::Prefix(prefix) => Some(prefix.as_os_str().to_string_lossy().into_owned()),
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn paths_equal(left: &str, right: &str) -> bool {
    #[cfg(windows)]
    {
        left.eq_ignore_ascii_case(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn path_starts_with(path: &Path, base: &Path) -> bool {
    let path_components = path.components().collect::<Vec<_>>();
    let base_components = base.components().collect::<Vec<_>>();
    path_components.len() >= base_components.len()
        && path_components
            .iter()
            .zip(base_components.iter())
            .all(|(path, base)| {
                #[cfg(windows)]
                {
                    path.as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&base.as_os_str().to_string_lossy())
                }
                #[cfg(not(windows))]
                {
                    path == base
                }
            })
}
