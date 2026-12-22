use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
};

use globset::{Glob, GlobSet, GlobSetBuilder};
use goblin::{
    Object,
    mach::{Mach, SingleArch},
};

use crate::{
    ToolchainError,
    platform::{Platform, PlatformSpec, Profile, ProfileSpec, PythonSource, profile_specs},
};

pub(crate) fn trim_tree(
    root: &Path,
    profiles: &[Profile],
    platform: &PlatformSpec,
) -> Result<(), ToolchainError> {
    let specs: Vec<_> = profile_specs()?
        .into_iter()
        .filter(|spec| profiles.contains(&spec.profile))
        .collect();
    let globs = build_globs(&specs)?;
    let all_paths = collect_files(root)?;
    let mut kept = HashSet::new();
    for path in &all_paths {
        let relative = relative_string(root, path)?;
        if globs.is_match(&relative)
            && !is_debug_binary(path)
            && !is_unused_iverilog_codegen(path)
            && !is_pruned_python(path, platform)
            && is_allowed_python_path(&relative, platform)
        {
            kept.insert(path.clone());
        }
    }

    close_dependencies(root, &all_paths, &mut kept, platform)?;

    for path in all_paths.iter().rev() {
        if !kept.contains(path) && path.exists() {
            let metadata = fs::symlink_metadata(path)?;
            if metadata.file_type().is_symlink() || metadata.is_file() {
                fs::remove_file(path)?;
            }
        }
    }
    remove_empty_dirs(root)?;
    Ok(())
}

pub(crate) fn check_size(
    _root: &Path,
    profiles: &[Profile],
    platform: &PlatformSpec,
    size_bytes: u64,
) -> Result<(), ToolchainError> {
    let budget = profile_specs()?
        .into_iter()
        .filter(|spec| profiles.contains(&spec.profile))
        .filter_map(|spec| spec.budget_bytes.get(platform.platform.key()).copied())
        .fold(0u64, u64::saturating_add);
    if budget != 0 && size_bytes > budget {
        return Err(ToolchainError::InvalidConfig(format!(
            "trimmed profile size is {:.1} MiB, over its {:.1} MiB budget",
            size_bytes as f64 / (1024.0 * 1024.0),
            budget as f64 / (1024.0 * 1024.0)
        )));
    }
    Ok(())
}

fn build_globs(specs: &[ProfileSpec]) -> Result<GlobSet, ToolchainError> {
    let mut builder = GlobSetBuilder::new();
    for pattern in specs.iter().flat_map(|spec| &spec.keep_globs) {
        builder.add(Glob::new(pattern).map_err(|error| {
            ToolchainError::InvalidConfig(format!("invalid keep glob `{pattern}`: {error}"))
        })?);
    }
    builder
        .build()
        .map_err(|error| ToolchainError::InvalidConfig(error.to_string()))
}

fn collect_files(root: &Path) -> Result<Vec<PathBuf>, ToolchainError> {
    let mut output = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.is_dir() {
                pending.push(path);
            } else {
                output.push(path);
            }
        }
    }
    output.sort();
    Ok(output)
}

fn relative_string(root: &Path, path: &Path) -> Result<String, ToolchainError> {
    Ok(path
        .strip_prefix(root)
        .map_err(|error| ToolchainError::InvalidConfig(error.to_string()))?
        .to_string_lossy()
        .replace('\\', "/"))
}

fn is_debug_binary(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    name.ends_with("_dbg") || name.ends_with("_dbg.exe")
}

fn is_unused_iverilog_codegen(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "tgt")
        && path
            .file_stem()
            .and_then(|name| name.to_str())
            .is_some_and(|name| matches!(name, "vhdl" | "pcb" | "vlog95"))
}

fn is_pruned_python(path: &Path, platform: &PlatformSpec) -> bool {
    let text = path.to_string_lossy().replace('\\', "/");
    if matches!(platform.python, PythonSource::Standalone { .. })
        && (text.contains("libexec/python3.")
            || text.contains("bin/python3.")
            || text.contains("lib/python3.11/site-packages/")
            || (text.contains("lib/python3.")
                && (text.contains("/__pycache__/") || text.contains("/_tkinter"))))
    {
        return true;
    }
    for directory in [
        "/test/",
        "/idlelib/",
        "/tkinter/",
        "/ensurepip/",
        "/lib2to3/",
    ] {
        if text.contains(directory) {
            return true;
        }
    }
    false
}

fn is_allowed_python_path(relative: &str, platform: &PlatformSpec) -> bool {
    let Some((_, tail)) = relative.split_once("lib/python3.11/site-packages/") else {
        return true;
    };
    if matches!(platform.python, PythonSource::Standalone { .. }) {
        return false;
    }
    let package = tail.split('/').next().unwrap_or(tail);
    [
        "cocotb",
        "cocotb_tools",
        "cocotb-",
        "find_libpython",
        "find_libpython-",
        "pytest",
        "_pytest",
        "pytest-",
        "pluggy",
        "pluggy-",
        "iniconfig",
        "iniconfig-",
        "packaging",
        "packaging-",
        "colorama",
        "colorama-",
        "pygments",
        "pygments-",
        "py",
        "py-",
    ]
    .iter()
    .any(|allowed| {
        if allowed.ends_with('-') {
            package.starts_with(allowed)
        } else {
            package == *allowed
                || package
                    .strip_suffix(".py")
                    .or_else(|| package.strip_suffix(".pth"))
                    .is_some_and(|stem| stem == *allowed)
        }
    })
}

fn close_dependencies(
    root: &Path,
    all_paths: &[PathBuf],
    kept: &mut HashSet<PathBuf>,
    platform: &PlatformSpec,
) -> Result<(), ToolchainError> {
    let mut libraries = BTreeMap::<String, Vec<PathBuf>>::new();
    for path in all_paths {
        if !path.is_file() || is_pruned_python(path, platform) {
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let Some(first) = relative
            .components()
            .next()
            .and_then(|part| part.as_os_str().to_str())
        else {
            continue;
        };
        if platform.lib_dirs.iter().any(|directory| directory == first)
            && let Some(name) = path.file_name().and_then(|name| name.to_str())
        {
            let lower = name.to_ascii_lowercase();
            if platform
                .lib_exts
                .iter()
                .any(|extension| lower.contains(extension))
            {
                libraries.entry(lower).or_default().push(path.clone());
            }
        }
    }
    let mut pending: VecDeque<_> = kept.iter().cloned().collect();
    let mut scanned = HashSet::new();
    while let Some(path) = pending.pop_front() {
        if !scanned.insert(path.clone()) {
            continue;
        }
        if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink())
            && let Ok(link_target) = fs::read_link(&path)
        {
            let resolved = if link_target.is_absolute() {
                link_target
            } else {
                path.parent()
                    .map(|parent| parent.join(&link_target))
                    .unwrap_or(link_target)
            };
            let normalized = normalize_path(&resolved);
            if normalized.starts_with(root)
                && fs::symlink_metadata(&normalized).is_ok()
                && kept.insert(normalized.clone())
            {
                pending.push_back(normalized);
            }
        }
        if !path.is_file() {
            continue;
        }
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(_) => continue,
        };
        for dependency in dependency_names(&data, platform.binary_format) {
            if platform.binary_format == crate::BinaryFormat::Macho
                && let Some(resolved) = resolve_macho_dependency(root, &path, &dependency)
            {
                keep_with_symlinks(root, &resolved, kept, &mut pending);
                continue;
            }
            let basename = Path::new(&dependency)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(&dependency)
                .to_ascii_lowercase();
            if let Some(matches) = libraries.get(&basename) {
                for library in matches {
                    if kept.insert(library.clone()) {
                        pending.push_back(library.clone());
                    }
                }
                continue;
            }
            if is_system_library(&dependency, platform.platform) {
                continue;
            }
        }
    }
    Ok(())
}

fn resolve_macho_dependency(root: &Path, loader: &Path, dependency: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(rel) = dependency.strip_prefix("@rpath/") {
        candidates.push(root.join("Frameworks").join(rel));
        candidates.push(root.join("lib").join(rel));
        if let Some(parent) = loader.parent() {
            candidates.push(parent.join(rel));
        }
    } else if let Some(rel) = dependency.strip_prefix("@loader_path/") {
        if let Some(parent) = loader.parent() {
            candidates.push(parent.join(rel));
        }
    } else {
        let rel = dependency.strip_prefix("@executable_path/")?;
        candidates.push(root.join("libexec").join(rel));
        if let Some(parent) = loader.parent() {
            candidates.push(parent.join(rel));
        }
    }

    candidates.into_iter().find_map(|candidate| {
        let normalized = normalize_path(&candidate);
        (normalized.starts_with(root)
            && (fs::symlink_metadata(&normalized).is_ok() || normalized.exists()))
        .then_some(normalized)
    })
}

fn keep_with_symlinks(
    root: &Path,
    target: &Path,
    kept: &mut HashSet<PathBuf>,
    pending: &mut VecDeque<PathBuf>,
) {
    if let Ok(relative) = target.strip_prefix(root) {
        let mut cursor = root.to_path_buf();
        for component in relative.components() {
            cursor.push(component.as_os_str());
            if fs::symlink_metadata(&cursor).is_ok_and(|metadata| metadata.file_type().is_symlink())
                && kept.insert(cursor.clone())
            {
                pending.push_back(cursor.clone());
            }
        }
    }
    if fs::symlink_metadata(target).is_ok() && kept.insert(target.to_path_buf()) {
        pending.push_back(target.to_path_buf());
    }
    if let (Ok(canonical), Ok(canonical_root)) = (target.canonicalize(), root.canonicalize())
        && let Ok(relative) = canonical.strip_prefix(&canonical_root)
    {
        let resolved = root.join(relative);
        if kept.insert(resolved.clone()) {
            pending.push_back(resolved);
        }
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn dependency_names(bytes: &[u8], format: crate::BinaryFormat) -> Vec<String> {
    let Ok(object) = Object::parse(bytes) else {
        return Vec::new();
    };
    match (format, object) {
        (crate::BinaryFormat::Elf, Object::Elf(elf)) => elf
            .libraries
            .iter()
            .map(|name| (*name).to_owned())
            .collect(),
        (crate::BinaryFormat::Pe, Object::PE(pe)) => {
            pe.libraries.iter().map(|name| (*name).to_owned()).collect()
        }
        (crate::BinaryFormat::Macho, Object::Mach(Mach::Binary(macho))) => {
            macho.libs.iter().map(|name| (*name).to_owned()).collect()
        }
        (crate::BinaryFormat::Macho, Object::Mach(Mach::Fat(fat))) => {
            let mut names = Vec::new();
            for index in 0..fat.narches {
                if let Ok(SingleArch::MachO(macho)) = fat.get(index) {
                    names.extend(macho.libs.iter().map(|name| (*name).to_owned()));
                }
            }
            names
        }
        _ => Vec::new(),
    }
}

fn is_system_library(name: &str, platform: Platform) -> bool {
    let full = name.to_ascii_lowercase();
    let basename = Path::new(name)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(name)
        .to_ascii_lowercase();
    match platform {
        Platform::WindowsX64 => {
            basename.starts_with("api-ms-win-")
                || basename.starts_with("ext-ms-win-")
                || matches!(
                    basename.as_str(),
                    "kernel32.dll"
                        | "user32.dll"
                        | "advapi32.dll"
                        | "shell32.dll"
                        | "ole32.dll"
                        | "oleaut32.dll"
                        | "ws2_32.dll"
                        | "ntdll.dll"
                        | "msvcrt.dll"
                        | "ucrtbase.dll"
                        | "vcruntime140.dll"
                        | "bcrypt.dll"
                        | "comdlg32.dll"
                        | "gdi32.dll"
                        | "setupapi.dll"
                )
        }
        Platform::LinuxX64 | Platform::LinuxArm64 => {
            basename.starts_with("ld-linux")
                || [
                    "libc.so",
                    "libm.so",
                    "libdl.so",
                    "libpthread.so",
                    "librt.so",
                    "libresolv.so",
                    "libutil.so",
                ]
                .iter()
                .any(|prefix| basename.starts_with(prefix))
        }
        Platform::DarwinArm64 => {
            full.starts_with("/usr/lib/")
                || full.starts_with("/system/library/")
                || basename.starts_with("libsystem")
        }
    }
}

fn remove_empty_dirs(root: &Path) -> Result<(), ToolchainError> {
    let mut dirs = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            }
        }
        dirs.push(directory);
    }
    dirs.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for directory in dirs {
        if directory != root && fs::read_dir(&directory)?.next().is_none() {
            fs::remove_dir(directory)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{
        build_globs, check_size, dependency_names, is_allowed_python_path, is_pruned_python,
        is_system_library, resolve_macho_dependency, trim_tree,
    };
    use crate::{
        BinaryFormat, Platform, Profile, ToolchainError,
        platform::{PythonSource, platform_spec, profile_specs},
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("alchitry-trim-{label}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn windows_system_imports_are_not_treated_as_missing() {
        assert!(is_system_library("KERNEL32.dll", Platform::WindowsX64));
        assert!(is_system_library(
            "api-ms-win-core-file-l1-2-0.dll",
            Platform::WindowsX64
        ));
        assert!(!is_system_library(
            "libcocotbvpi_icarus.dll",
            Platform::WindowsX64
        ));
    }

    #[test]
    fn darwin_system_libraries_recognize_system_paths_and_libsystem() {
        assert!(is_system_library(
            "/usr/lib/libz.1.dylib",
            Platform::DarwinArm64
        ));
        assert!(is_system_library(
            "/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation",
            Platform::DarwinArm64
        ));
        assert!(is_system_library(
            "libSystem.B.dylib",
            Platform::DarwinArm64
        ));
        assert!(!is_system_library(
            "@rpath/libpython3.11.dylib",
            Platform::DarwinArm64
        ));
        assert!(!is_system_library(
            "/opt/homebrew/lib/libfoo.dylib",
            Platform::DarwinArm64
        ));
    }

    #[test]
    fn standalone_python_prunes_the_mingw_runtime_but_keeps_its_overlay() {
        let spec = platform_spec(Platform::WindowsX64).unwrap();
        assert!(matches!(spec.python, PythonSource::Standalone { .. }));
        assert!(is_pruned_python(
            Path::new("lib/python3.11/site-packages/pip/__init__.py"),
            &spec
        ));
        assert!(is_pruned_python(
            Path::new("lib/python3.11/__pycache__/site.cpython-311.pyc"),
            &spec
        ));
        assert!(is_pruned_python(Path::new("libexec/python3.11"), &spec));
        assert!(!is_pruned_python(
            Path::new("lib/python3.11/encodings/__init__.py"),
            &spec
        ));
        assert!(!is_pruned_python(Path::new("python/python.exe"), &spec));
    }

    #[test]
    fn is_pruned_python_drops_unneeded_stdlib_dirs_on_oss_cad_platforms() {
        let spec = platform_spec(Platform::LinuxX64).unwrap();
        assert!(is_pruned_python(
            Path::new("lib/python3.11/test/test_os.py"),
            &spec
        ));
        assert!(is_pruned_python(
            Path::new("lib/python3.11/tkinter/__init__.py"),
            &spec
        ));
        assert!(is_pruned_python(
            Path::new("lib/python3.11/idlelib/idle.py"),
            &spec
        ));
        assert!(is_pruned_python(
            Path::new("lib/python3.11/ensurepip/__init__.py"),
            &spec
        ));
        assert!(is_pruned_python(
            Path::new("lib/python3.11/lib2to3/refactor.py"),
            &spec
        ));
        assert!(!is_pruned_python(Path::new("libexec/python3.11"), &spec));
        assert!(!is_pruned_python(
            Path::new("lib/python3.11/site-packages/cocotb/__init__.py"),
            &spec
        ));
    }

    #[test]
    fn is_allowed_python_path_filters_site_packages_by_platform_and_allowlist() {
        let linux = platform_spec(Platform::LinuxX64).unwrap();
        let windows = platform_spec(Platform::WindowsX64).unwrap();

        assert!(is_allowed_python_path("bin/yosys", &linux));
        assert!(is_allowed_python_path("bin/yosys.exe", &windows));
        assert!(is_allowed_python_path(
            "lib/python3.11/site-packages/cocotb/__init__.py",
            &linux
        ));
        assert!(is_allowed_python_path(
            "lib/python3.11/site-packages/pytest-8.0.0.dist-info/METADATA",
            &linux
        ));
        assert!(is_allowed_python_path(
            "lib/python3.11/site-packages/find_libpython.py",
            &linux
        ));
        assert!(!is_allowed_python_path(
            "lib/python3.11/site-packages/pip/__init__.py",
            &linux
        ));
        assert!(!is_allowed_python_path(
            "lib/python3.11/site-packages/cocotb/__init__.py",
            &windows
        ));
    }

    #[test]
    fn elf_runtime_libraries_are_classified_as_system_libraries() {
        assert!(is_system_library("libc.so.6", Platform::LinuxX64));
        assert!(!is_system_library("libpython3.11.so", Platform::LinuxX64));
        assert!(dependency_names(b"not an executable", BinaryFormat::Elf).is_empty());
    }

    #[test]
    fn sim_keep_list_includes_verilator_build_files_and_elf_loader() {
        let sim = profile_specs()
            .unwrap()
            .into_iter()
            .filter(|spec| spec.profile == Profile::Sim)
            .collect::<Vec<_>>();
        let globs = build_globs(&sim).unwrap();
        assert!(globs.is_match("share/verilator/include/verilated.mk"));
        assert!(globs.is_match("lib/ld-linux-x86-64.so.2"));
        assert!(globs.is_match("libexec/realpath"));
        assert!(globs.is_match("bin/tabbypy3"));
    }

    #[test]
    fn yosys_keep_lists_include_lib_yosys_abc() {
        for profile in [Profile::Ice40, Profile::Artix7] {
            let specs = profile_specs()
                .unwrap()
                .into_iter()
                .filter(|spec| spec.profile == profile)
                .collect::<Vec<_>>();
            let globs = build_globs(&specs).unwrap();
            assert!(
                globs.is_match("lib/yosys-abc"),
                "profile {profile} must keep lib/yosys-abc"
            );
        }
    }

    #[test]
    fn macho_rpath_resolves_bundled_frameworks() {
        let temp = TempDir::new("macho-rpath");
        let root = temp.path();
        let fw_binary =
            root.join("Frameworks/QtOpenGLWidgets.framework/Versions/A/QtOpenGLWidgets");
        fs::create_dir_all(fw_binary.parent().unwrap()).unwrap();
        fs::write(&fw_binary, b"macho").unwrap();
        let loader = root.join("libexec/nextpnr-ice40");
        fs::create_dir_all(loader.parent().unwrap()).unwrap();
        fs::write(&loader, b"macho").unwrap();

        let resolved = resolve_macho_dependency(
            root,
            &loader,
            "@rpath/QtOpenGLWidgets.framework/Versions/A/QtOpenGLWidgets",
        );
        assert_eq!(resolved.as_deref(), Some(fw_binary.as_path()));
    }

    #[test]
    fn macho_loader_and_executable_paths_resolve_inside_root_and_reject_traversal() {
        let temp = TempDir::new("macho-loader");
        let root = temp.path().join("tree");
        let sibling = root.join("lib/libhelper.dylib");
        let loader = root.join("lib/libmain.dylib");
        let exec_dep = root.join("libexec/helper.dylib");
        let outside = temp.path().join("outside.dylib");
        for path in [&sibling, &loader, &exec_dep, &outside] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"macho").unwrap();
        }

        assert_eq!(
            resolve_macho_dependency(&root, &loader, "@loader_path/libhelper.dylib").as_deref(),
            Some(sibling.as_path())
        );
        assert_eq!(
            resolve_macho_dependency(&root, &loader, "@executable_path/helper.dylib").as_deref(),
            Some(exec_dep.as_path())
        );
        assert_eq!(
            resolve_macho_dependency(&root, &loader, "@loader_path/../../outside.dylib"),
            None
        );
        assert_eq!(
            resolve_macho_dependency(&root, &loader, "/usr/lib/libz.1.dylib"),
            None
        );
    }

    #[test]
    fn trim_tree_keeps_matching_files_prunes_debug_and_unused_codegens_and_removes_empty_dirs() {
        let temp = TempDir::new("e2e");
        let root = temp.path();
        let write_file = |rel: &str| {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"data").unwrap();
        };

        write_file("libexec/iverilog");
        write_file("libexec/verilator_bin_dbg");
        write_file("lib/ivl/vvp.tgt");
        write_file("lib/ivl/vhdl.tgt");
        write_file("lib/ivl/pcb.tgt");
        write_file("lib/ivl/vlog95.tgt");
        write_file("share/unused/garbage.txt");
        write_file("lib/python3.11/test/test_drop.py");

        #[cfg(unix)]
        {
            let target = root.join("lib/ivl/real_target");
            fs::write(&target, b"real").unwrap();
            std::os::unix::fs::symlink(&target, root.join("libexec/vvp")).unwrap();
        }

        let spec = platform_spec(Platform::LinuxX64).unwrap();
        trim_tree(root, &[Profile::Sim], &spec).unwrap();

        assert!(root.join("libexec/iverilog").is_file());
        assert!(root.join("lib/ivl/vvp.tgt").is_file());
        assert!(!root.join("libexec/verilator_bin_dbg").exists());
        assert!(!root.join("lib/ivl/vhdl.tgt").exists());
        assert!(!root.join("lib/ivl/pcb.tgt").exists());
        assert!(!root.join("lib/ivl/vlog95.tgt").exists());
        assert!(!root.join("share/unused").exists());
        assert!(!root.join("lib/python3.11/test").exists());
        #[cfg(unix)]
        {
            assert!(fs::symlink_metadata(root.join("libexec/vvp")).is_ok());
            assert!(root.join("lib/ivl/real_target").is_file());
        }
    }

    #[test]
    fn check_size_enforces_single_and_combined_profile_budgets() {
        let temp = TempDir::new("budget");
        let spec = platform_spec(Platform::LinuxX64).unwrap();
        let specs = profile_specs().unwrap();
        let sim_budget = specs
            .iter()
            .find(|s| s.profile == Profile::Sim)
            .unwrap()
            .budget_bytes[spec.platform.key()];
        let ice40_budget = specs
            .iter()
            .find(|s| s.profile == Profile::Ice40)
            .unwrap()
            .budget_bytes[spec.platform.key()];

        assert!(check_size(temp.path(), &[Profile::Sim], &spec, sim_budget).is_ok());
        assert!(matches!(
            check_size(temp.path(), &[Profile::Sim], &spec, sim_budget + 1),
            Err(ToolchainError::InvalidConfig(_))
        ));
        assert!(
            check_size(
                temp.path(),
                &[Profile::Sim, Profile::Ice40],
                &spec,
                sim_budget + ice40_budget
            )
            .is_ok()
        );
        assert!(matches!(
            check_size(
                temp.path(),
                &[Profile::Sim, Profile::Ice40],
                &spec,
                sim_budget + ice40_budget + 1
            ),
            Err(ToolchainError::InvalidConfig(_))
        ));
    }
}
