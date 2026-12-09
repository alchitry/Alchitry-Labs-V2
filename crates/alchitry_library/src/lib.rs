use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use alchitry_boards::FpgaFamily;
use flate2::read::GzDecoder;
use include_dir::{Dir, DirEntry, include_dir};
use serde::Deserialize;

include!(concat!(env!("OUT_DIR"), "/primitive_models.rs"));

static COMPONENTS: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/library/components");
const XILINX_STUBS: &str = include_str!("../library/primitives/xilinx_7series/stubs.v");
const ICE40_STUBS: &str = include_str!("../library/primitives/ice40/stubs.v");
const ICE40_MODELS: &str = include_str!("../library/primitives/ice40/cells_sim.v");

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComponentSource {
    Builtin,
    Directory(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComponentOrigin {
    Builtin,
    Directory(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    pub path: String,
    pub name: String,
    pub description: String,
    pub supported_boards: Vec<String>,
    pub text: String,
    pub origin: ComponentOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentLibrary {
    sources: Vec<ComponentSource>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Metadata {
    name: Option<String>,
    description: Option<String>,
    #[serde(default, rename = "supportedBoards")]
    supported_boards: Vec<String>,
}

impl Default for ComponentLibrary {
    fn default() -> Self {
        Self {
            sources: vec![ComponentSource::Builtin],
        }
    }
}

impl ComponentLibrary {
    pub fn new(user_directories: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            sources: std::iter::once(ComponentSource::Builtin)
                .chain(user_directories.into_iter().map(ComponentSource::Directory))
                .collect(),
        }
    }

    pub fn from_sources(sources: Vec<ComponentSource>) -> Self {
        Self { sources }
    }

    pub fn sources(&self) -> &[ComponentSource] {
        &self.sources
    }

    pub fn find(&self, requested: &str) -> Option<Component> {
        let requested = normalize_requested_path(requested)?;
        if let Some(component) = primitive_component(&requested) {
            return Some(component);
        }
        for (path, bytes) in builtin_files() {
            if matches_component_path(&path, &requested)
                && let Some(component) =
                    component_from_bytes(&path, bytes, ComponentOrigin::Builtin)
            {
                return Some(component);
            }
        }

        for source in &self.sources {
            let ComponentSource::Directory(directory) = source else {
                continue;
            };
            let mut candidates = Vec::new();
            collect_directory(directory, directory, &mut candidates);
            candidates.sort_by(|left, right| left.0.cmp(&right.0));
            for (relative, path) in candidates {
                if !matches_component_path(&relative, &requested) {
                    continue;
                }
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                let virtual_path = path.to_string_lossy().into_owned();
                if let Some(component) = component_from_bytes(
                    &virtual_path,
                    &bytes,
                    ComponentOrigin::Directory(directory.clone()),
                ) {
                    return Some(component);
                }
            }
        }
        None
    }

    pub fn list(&self) -> Vec<Component> {
        let mut components = builtin_files()
            .into_iter()
            .filter_map(|(path, bytes)| {
                component_from_bytes(&path, bytes, ComponentOrigin::Builtin)
            })
            .collect::<Vec<_>>();
        for source in &self.sources {
            let ComponentSource::Directory(directory) = source else {
                continue;
            };
            let mut candidates = Vec::new();
            collect_directory(directory, directory, &mut candidates);
            candidates.sort_by(|left, right| left.0.cmp(&right.0));
            for (_, path) in candidates {
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                if let Some(component) = component_from_bytes(
                    &path.to_string_lossy(),
                    &bytes,
                    ComponentOrigin::Directory(directory.clone()),
                ) {
                    components.push(component);
                }
            }
        }
        components
    }

    pub fn primitive_stubs(&self, family: Option<FpgaFamily>) -> Vec<Component> {
        let mut stubs = Vec::new();
        if family.is_none() || family == Some(FpgaFamily::Artix7) {
            stubs.push(
                primitive_component("primitives/xilinx_7series/stubs.v")
                    .expect("embedded Xilinx stubs are valid UTF-8"),
            );
        }
        if family.is_none() || family == Some(FpgaFamily::Ice40) {
            stubs.push(
                primitive_component("primitives/ice40/stubs.v")
                    .expect("embedded iCE40 stubs are valid UTF-8"),
            );
        }
        stubs
    }

    pub fn primitive_model(&self, family: FpgaFamily, module: &str) -> Option<String> {
        match family {
            FpgaFamily::Artix7 => decode_xilinx_model(module),
            FpgaFamily::Ice40 if module.starts_with("SB_") => Some(ICE40_MODELS.to_owned()),
            FpgaFamily::Ice40 => None,
        }
    }

    pub fn primitive_models(
        &self,
        family: Option<FpgaFamily>,
        modules: &[String],
    ) -> Vec<(String, String)> {
        let xilinx_names = XILINX_MODELS
            .iter()
            .map(|(name, _)| *name)
            .collect::<std::collections::HashSet<_>>();
        let want_xilinx = family == Some(FpgaFamily::Artix7)
            || (family.is_none()
                && modules
                    .iter()
                    .any(|name| xilinx_names.contains(name.as_str())));
        let want_ice40 = family == Some(FpgaFamily::Ice40)
            || (family.is_none() && modules.iter().any(|name| name.starts_with("SB_")));
        let mut result = Vec::new();

        if want_xilinx {
            let mut pending = modules
                .iter()
                .filter(|name| xilinx_names.contains(name.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            pending.push("glbl".to_owned());
            let mut included = std::collections::HashSet::new();
            while let Some(name) = pending.pop() {
                if !included.insert(name.clone()) {
                    continue;
                }
                let Some(text) = decode_xilinx_model(&name) else {
                    continue;
                };
                for identifier in text.split(|character: char| {
                    !(character == '_' || character.is_ascii_alphanumeric())
                }) {
                    if xilinx_names.contains(identifier) && !included.contains(identifier) {
                        pending.push(identifier.to_owned());
                    }
                }
                result.push((format!("{name}.v"), text));
            }
        }

        if want_ice40 && modules.iter().any(|name| name.starts_with("SB_")) {
            result.push(("cells_sim.v".to_owned(), ICE40_MODELS.to_owned()));
        }
        result.sort_by(|left, right| left.0.cmp(&right.0));
        result
    }
}

fn decode_xilinx_model(module: &str) -> Option<String> {
    let (_, compressed) = XILINX_MODELS.iter().find(|(name, _)| *name == module)?;
    let mut text = String::new();
    GzDecoder::new(*compressed).read_to_string(&mut text).ok()?;
    Some(text)
}

fn primitive_component(path: &str) -> Option<Component> {
    let text = match path {
        "primitives/xilinx_7series/stubs.v" => XILINX_STUBS,
        "primitives/ice40/stubs.v" => ICE40_STUBS,
        _ => return None,
    };
    component_from_bytes(path, text.as_bytes(), ComponentOrigin::Builtin)
}

fn builtin_files() -> Vec<(String, &'static [u8])> {
    let mut files = Vec::new();
    collect_embedded(&COMPONENTS, "", &mut files);
    files.sort_by(|left, right| left.0.cmp(&right.0));
    files
}

fn collect_embedded(
    directory: &Dir<'static>,
    prefix: &str,
    output: &mut Vec<(String, &'static [u8])>,
) {
    for entry in directory.entries() {
        match entry {
            DirEntry::Dir(child) => {
                let path = join_relative(
                    prefix,
                    child
                        .path()
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .as_ref(),
                );
                collect_embedded(child, &path, output);
            }
            DirEntry::File(file) if is_component_file(file.path()) => {
                let path = join_relative(
                    prefix,
                    file.path()
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .as_ref(),
                );
                output.push((path, file.contents()));
            }
            DirEntry::File(_) => {}
        }
    }
}

fn collect_directory(root: &Path, directory: &Path, output: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_directory(root, &path, output);
        } else if path.is_file()
            && is_component_file(&path)
            && let Ok(relative) = path.strip_prefix(root)
        {
            output.push((relative.to_string_lossy().replace('\\', "/"), path));
        }
    }
}

fn is_component_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("luc" | "v" | "sv" | "acf")
    )
}

fn component_from_bytes(path: &str, bytes: &[u8], origin: ComponentOrigin) -> Option<Component> {
    let text = std::str::from_utf8(bytes).ok()?.to_owned();
    let metadata = parse_metadata(&text);
    let file_name = Path::new(path)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(path);
    let path = match &origin {
        ComponentOrigin::Builtin => format!("alchitry-component:/{}", path.trim_start_matches('/')),
        ComponentOrigin::Directory(_) => path.to_owned(),
    };
    Some(Component {
        path,
        name: metadata.name.unwrap_or_else(|| humanize(file_name)),
        description: metadata.description.unwrap_or_default(),
        supported_boards: metadata.supported_boards,
        text,
        origin,
    })
}

fn parse_metadata(text: &str) -> Metadata {
    let Some(header) = text.strip_prefix("/**") else {
        return Metadata::default();
    };
    let Some((json, _)) = header.split_once("**/") else {
        return Metadata::default();
    };
    let json = format!("{{{}}}", json.trim());
    serde_json::from_str(&json).unwrap_or_default()
}

fn normalize_requested_path(path: &str) -> Option<String> {
    let path = path
        .strip_prefix("alchitry-component:")
        .unwrap_or(path)
        .replace('\\', "/");
    let path = path.trim_start_matches('/');
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            _ => parts.push(part.to_owned()),
        }
    }
    if parts.is_empty() {
        return None;
    }
    if let Some(file_name) = parts.last_mut() {
        *file_name = snake_case_file_name(file_name);
    }
    Some(parts.join("/"))
}

fn matches_component_path(path: &str, requested: &str) -> bool {
    let normalized = path.replace('\\', "/");
    if normalized == requested || normalized.strip_prefix("library/components/") == Some(requested)
    {
        return true;
    }
    if requested.contains('/') {
        return false;
    }
    let file_name = Path::new(&normalized)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if let Some(extension) = Path::new(requested)
        .extension()
        .and_then(|extension| extension.to_str())
    {
        file_name == requested
            || Path::new(file_name)
                .file_stem()
                .and_then(|stem| stem.to_str())
                == Path::new(requested)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                && Path::new(file_name)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    == Some(extension)
    } else {
        Path::new(file_name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            == Some(requested)
    }
}

fn snake_case_file_name(name: &str) -> String {
    let path = Path::new(name);
    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return name.to_owned();
    };
    let extension = path.extension().and_then(|extension| extension.to_str());
    let mut result = String::new();
    let chars = stem.chars().collect::<Vec<_>>();
    for (index, ch) in chars.iter().copied().enumerate() {
        if ch.is_ascii_uppercase() {
            let previous_is_lower = index > 0
                && (chars[index - 1].is_ascii_lowercase() || chars[index - 1].is_ascii_digit());
            let acronym_end = index > 0
                && chars[index - 1].is_ascii_uppercase()
                && chars
                    .get(index + 1)
                    .is_some_and(|next| next.is_ascii_lowercase());
            if (previous_is_lower || acronym_end) && !result.ends_with('_') {
                result.push('_');
            }
            result.push(ch.to_ascii_lowercase());
        } else {
            result.push(ch);
        }
    }
    if let Some(extension) = extension {
        format!("{result}.{extension}")
    } else {
        result
    }
}

fn humanize(file_stem: &str) -> String {
    file_stem
        .split(['_', '-', ' '])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn join_relative(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}
