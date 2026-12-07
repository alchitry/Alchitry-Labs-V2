use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Error, ErrorKind},
    path::{Path, PathBuf},
};

use alchitry_diagnostics::{Diagnostic, FileId, sort_and_dedup};
use lucid_analysis::value::{Bit, BitList, Value, Width};
use lucid_analysis::{
    AnalysisDatabase, Direction, ExternalModule, ModuleInterface, ModuleRef, ParamInfo, PortInfo,
    Project, SourceFile, project_diagnostics, project_index,
};
use lucid_syntax::format::format as format_lucid;
use salsa::Setter as _;
use sv_adapter::{SvAnalysis, SvDirection, SvModule, SvOptions, SvSource, SvType, analyze};
use text_size::{TextRange, TextSize};

mod symbols;

pub use symbols::{SymbolKey, SymbolOccurrence};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Lucid,
    SystemVerilog,
    SystemVerilogHeader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileRole {
    Source,
    Extern,
}

#[derive(Clone)]
pub struct WorkspaceFile {
    pub id: FileId,
    pub path: PathBuf,
    pub text: String,
    pub language: Language,
    pub role: FileRole,
    source: SourceFile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SvInputSnapshot {
    sources: Vec<(FileId, PathBuf, String)>,
    headers: Vec<(FileId, PathBuf, String)>,
    lint: bool,
}

pub struct Workspace {
    db: AnalysisDatabase,
    project: Project,
    files: BTreeMap<PathBuf, WorkspaceFile>,
    external_modules: HashMap<String, ExternalModule>,
    next_file_id: u32,
    cached_sv_snapshot: Option<SvInputSnapshot>,
    cached_sv_analysis: SvAnalysis,
    cached_symbols: Option<Vec<SymbolOccurrence>>,
    lint: bool,
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    pub fn new() -> Self {
        let db = AnalysisDatabase::default();
        let project = Project::new(&db, Vec::new(), Vec::new(), Vec::new(), None);
        Self {
            db,
            project,
            files: BTreeMap::new(),
            external_modules: HashMap::new(),
            next_file_id: 0,
            cached_sv_snapshot: None,
            cached_sv_analysis: SvAnalysis::default(),
            cached_symbols: None,
            lint: true,
        }
    }

    pub fn upsert_file(
        &mut self,
        path: impl Into<PathBuf>,
        text: impl Into<String>,
        role: FileRole,
    ) -> Result<FileId, Error> {
        let path = path.into();
        let text = text.into();
        let language = language_for_path(&path)?;
        if let Some(file) = self.files.get_mut(&path) {
            let symbols_changed =
                file.text != text || file.language != language || file.role != role;
            if file.text != text {
                file.source.set_text(&mut self.db).to(text.clone());
                file.text = text;
            }
            file.language = language;
            file.role = role;
            if symbols_changed {
                self.cached_symbols = None;
            }
            return Ok(file.id);
        }

        let id = FileId(self.next_file_id);
        self.next_file_id = self
            .next_file_id
            .checked_add(1)
            .ok_or_else(|| Error::other("workspace has exhausted its file IDs"))?;
        let source = SourceFile::new(&self.db, id, path.clone(), text.clone());
        self.files.insert(
            path.clone(),
            WorkspaceFile {
                id,
                path,
                text,
                language,
                role,
                source,
            },
        );
        self.cached_symbols = None;
        Ok(id)
    }

    pub fn remove_file(&mut self, path: impl AsRef<Path>) -> Option<FileId> {
        let removed = self.files.remove(path.as_ref()).map(|file| file.id);
        if removed.is_some() {
            self.cached_symbols = None;
        }
        removed
    }

    pub fn set_top(&mut self, top: Option<String>) {
        if self.project.top(&self.db) != &top {
            self.project.set_top(&mut self.db).to(top);
        }
    }

    pub fn set_lint_enabled(&mut self, enabled: bool) {
        self.lint = enabled;
    }

    pub fn file(&self, id: FileId) -> Option<&WorkspaceFile> {
        self.files.values().find(|file| file.id == id)
    }

    pub fn diagnostics(&mut self) -> Vec<Diagnostic> {
        let sources = self.sv_sources(Language::SystemVerilog);
        let headers = self.sv_sources(Language::SystemVerilogHeader);
        let snapshot = SvInputSnapshot {
            sources: snapshot_sources(&sources),
            headers: snapshot_sources(&headers),
            lint: self.lint,
        };
        if self.cached_sv_snapshot.as_ref() != Some(&snapshot) {
            self.cached_sv_analysis = analyze(
                &sources,
                &headers,
                &SvOptions {
                    lint: self.lint,
                    known_modules: Vec::new(),
                },
            );
            self.cached_sv_snapshot = Some(snapshot);
        }

        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);
        let lucid_diagnostics = project_diagnostics(&self.db, self.project);
        let known_modules = lucid_module_names(project_index(&self.db, self.project));
        let mut diagnostics = lucid_diagnostics;
        diagnostics.extend(
            self.cached_sv_analysis
                .diagnostics
                .iter()
                .filter(|diagnostic| !is_known_lucid_module_diagnostic(diagnostic, &known_modules))
                .cloned(),
        );
        sort_and_dedup(&mut diagnostics, |file| {
            self.file(file)
                .map(|file| file.path.as_path())
                .unwrap_or_else(|| Path::new(""))
        });
        diagnostics
    }

    pub fn symbol_occurrences(&mut self) -> Vec<SymbolOccurrence> {
        let _ = self.diagnostics();
        if self.cached_symbols.is_none() {
            self.cached_symbols = Some(symbols::collect(self));
        }
        self.cached_symbols.clone().unwrap_or_default()
    }

    pub fn occurrence_at(&mut self, file: FileId, offset: TextSize) -> Option<SymbolOccurrence> {
        self.symbol_occurrences()
            .into_iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))
    }

    pub fn references(&mut self, file: FileId, offset: TextSize) -> Vec<SymbolOccurrence> {
        let occurrences = self.symbol_occurrences();
        let Some(target) = occurrences
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))
        else {
            return Vec::new();
        };
        let key = target.key.clone();
        occurrences
            .into_iter()
            .filter(|occurrence| occurrence.key == key)
            .collect()
    }

    pub fn definition(&mut self, file: FileId, offset: TextSize) -> Option<SymbolOccurrence> {
        let occurrences = self.symbol_occurrences();
        let target = occurrences
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))?;
        let key = target.key.clone();
        occurrences
            .into_iter()
            .find(|occurrence| occurrence.key == key && occurrence.decl)
    }

    pub fn rename(
        &mut self,
        file: FileId,
        offset: TextSize,
        new_name: &str,
    ) -> Result<Vec<(FileId, TextRange, String)>, String> {
        let occurrences = self.symbol_occurrences();
        let Some(target) = occurrences
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))
        else {
            return Err("no renameable symbol at this position".to_owned());
        };
        let key = target.key.clone();
        let occurrences: Vec<_> = occurrences
            .into_iter()
            .filter(|occurrence| occurrence.key == key)
            .collect();
        if !occurrences.iter().any(|occurrence| occurrence.decl) {
            return Err("symbol declaration is outside the workspace".to_owned());
        }
        if occurrences
            .iter()
            .any(|occurrence| !symbols::valid_identifier(occurrence.language, new_name))
        {
            return Err(format!(
                "`{new_name}` is not a valid identifier in every affected language"
            ));
        }
        let mut seen = HashSet::new();
        Ok(occurrences
            .into_iter()
            .filter(|occurrence| seen.insert((occurrence.file, occurrence.range)))
            .map(|occurrence| (occurrence.file, occurrence.range, new_name.to_owned()))
            .collect())
    }

    pub fn format(&self, file: FileId) -> Result<String, String> {
        let source = self
            .file(file)
            .ok_or_else(|| "file is not in this workspace".to_owned())?;
        match source.language {
            Language::Lucid => Ok(format_lucid(&source.text)),
            Language::SystemVerilog | Language::SystemVerilogHeader => {
                sv_adapter::format(&source.path, &source.text)
            }
        }
    }

    fn sv_sources(&self, language: Language) -> Vec<SvSource> {
        self.files
            .values()
            .filter(|file| file.language == language)
            .map(|file| SvSource {
                file: file.id,
                path: file.path.clone(),
                text: file.text.clone(),
            })
            .collect()
    }

    fn sync_external_modules(&mut self) -> Vec<ExternalModule> {
        let mut modules = self.cached_sv_analysis.modules.clone();
        modules.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.file.cmp(&right.file))
                .then_with(|| left.name_range.start().cmp(&right.name_range.start()))
        });
        let mut seen = HashSet::new();
        modules
            .into_iter()
            .filter(|module| seen.insert(module.name.clone()))
            .map(|module| {
                let interface = module_interface(&module);
                let location = Some((module.file, module.name_range));
                let external = if let Some(external) = self.external_modules.get(&module.name) {
                    *external
                } else {
                    let external = ExternalModule::new(&self.db, interface.clone(), location);
                    self.external_modules.insert(module.name.clone(), external);
                    external
                };
                if external.interface(&self.db) != &interface {
                    external.set_interface(&mut self.db).to(interface);
                }
                if external.location(&self.db) != location {
                    external.set_location(&mut self.db).to(location);
                }
                external
            })
            .collect()
    }

    fn sync_lucid_project_inputs(&mut self, externals: Vec<ExternalModule>) {
        let mut files = Vec::new();
        let mut extern_files = Vec::new();
        for file in self
            .files
            .values()
            .filter(|file| file.language == Language::Lucid)
        {
            match file.role {
                FileRole::Source => files.push(file.source),
                FileRole::Extern => extern_files.push(file.source),
            }
        }
        if self.project.files(&self.db).as_slice() != files.as_slice() {
            self.project.set_files(&mut self.db).to(files);
        }
        if self.project.extern_files(&self.db).as_slice() != extern_files.as_slice() {
            self.project.set_extern_files(&mut self.db).to(extern_files);
        }
        if self.project.externals(&self.db).as_slice() != externals.as_slice() {
            self.project.set_externals(&mut self.db).to(externals);
        }
    }
}

fn language_for_path(path: &Path) -> Result<Language, Error> {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "luc" => Ok(Language::Lucid),
        "sv" | "v" => Ok(Language::SystemVerilog),
        "svh" | "vh" => Ok(Language::SystemVerilogHeader),
        _ => Err(Error::new(
            ErrorKind::InvalidInput,
            format!("unsupported source file extension: {}", path.display()),
        )),
    }
}

fn snapshot_sources(sources: &[SvSource]) -> Vec<(FileId, PathBuf, String)> {
    sources
        .iter()
        .map(|source| (source.file, source.path.clone(), source.text.clone()))
        .collect()
}

fn module_interface(module: &SvModule) -> ModuleInterface {
    ModuleInterface {
        name: module.name.clone(),
        params: module
            .params
            .iter()
            .filter(|parameter| !parameter.local)
            .map(|parameter| ParamInfo {
                name: parameter.name.clone(),
                default: parameter.default.as_ref().map(|value| {
                    Value::Bits(BitList::new(
                        value
                            .bits
                            .iter()
                            .map(|bit| if *bit { Bit::B1 } else { Bit::B0 })
                            .collect(),
                        value.signed,
                    ))
                }),
                has_constraint: false,
            })
            .collect(),
        ports: module
            .ports
            .iter()
            .map(|port| PortInfo {
                name: port.name.clone(),
                direction: match port.direction {
                    SvDirection::Input => Direction::Input,
                    SvDirection::Output => Direction::Output,
                    SvDirection::InOut => Direction::InOut,
                },
                signed: port.signed,
                width: if port.param_dependent {
                    unknown_width(&port.ty)
                } else {
                    concrete_width(&port.ty)
                },
            })
            .collect(),
    }
}

fn concrete_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits(width) => Width::Bits(*width),
        SvType::Array(size, element) => Width::Array(*size, Box::new(concrete_width(element))),
        SvType::Unknown => Width::Unknown,
    }
}

fn unknown_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits(_) | SvType::Unknown => Width::UnknownBits,
        SvType::Array(_, element) => Width::UnknownArray(Box::new(concrete_width(element))),
    }
}

fn lucid_module_names(index: &lucid_analysis::ProjectIndex<'_>) -> HashSet<String> {
    index
        .modules
        .iter()
        .filter(|&(_, module)| matches!(module, ModuleRef::Lucid(_)))
        .map(|(name, _)| name.clone())
        .collect()
}

fn is_known_lucid_module_diagnostic(diagnostic: &Diagnostic, names: &HashSet<String>) -> bool {
    if diagnostic.code != "unknown-definition" {
        return false;
    }
    let Some((_, name)) = diagnostic.message.split_once("called `") else {
        return false;
    };
    let name = name.split('`').next().unwrap_or_default();
    names.contains(name)
}

#[cfg(test)]
mod tests {
    use super::{FileRole, Language, Workspace};

    #[test]
    fn classifies_lucid_systemverilog_and_header_paths() {
        let mut workspace = Workspace::new();
        let lucid = workspace
            .upsert_file(
                "src/top.luc",
                "module top () {}".to_owned(),
                FileRole::Source,
            )
            .unwrap();
        let sv = workspace
            .upsert_file(
                "rtl/top.sv",
                "module top; endmodule".to_owned(),
                FileRole::Source,
            )
            .unwrap();
        let header = workspace
            .upsert_file(
                "rtl/defs.svh",
                "`define WIDTH 8".to_owned(),
                FileRole::Extern,
            )
            .unwrap();

        assert_eq!(workspace.file(lucid).unwrap().language, Language::Lucid);
        assert_eq!(
            workspace.file(sv).unwrap().language,
            Language::SystemVerilog
        );
        assert_eq!(
            workspace.file(header).unwrap().language,
            Language::SystemVerilogHeader
        );
    }
}
