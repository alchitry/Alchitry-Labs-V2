use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock},
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_diagnostics::FileId;
use alchitry_library::ComponentLibrary;
use lucid_analysis::value::{Bit, BitList, StructMember, StructType, Value, Width};
use lucid_analysis::{
    Direction, ExternalModule, ModuleInterface, ParamInfo, PortInfo, parse_file, project_index,
};
use salsa::Setter as _;
use sv_adapter::{
    SvAnalysis, SvBits, SvDiagnosticFix, SvDirection, SvElaborationSession, SvLintCache, SvModule,
    SvOptions, SvSource, SvSymbolKey, SvType, analyze, analyze_with_cache, extract_module_names,
};
use text_size::{TextRange, TextSize};

use crate::{FileRole, Language, SimInterface, Workspace};

/// Scope selector for collecting SystemVerilog source and header files from a [`Workspace`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SvSourceScope {
    /// Synthesizable design files (`FileRole::Source | FileRole::Library`).
    DesignOnly,
    /// Design files plus simulation testbenches (`Source | Library | Test`).
    DesignAndTests,
    /// All non-test, non-primitive workspace SV files (used by hierarchy width resolution).
    NonTestNonPrimitive,
    /// All non-primitive workspace SV files (used by IDE analysis, hover, completion, hierarchy).
    AllNonPrimitive,
}

/// SystemVerilog configuration and per-revision caches owned by [`Workspace`].
#[derive(Default)]
pub(crate) struct SvState {
    pub(crate) input_revision: u64,
    pub(crate) cached_input_revision: Option<u64>,
    pub(crate) cached_lucid_primitives_revision: Option<u64>,
    pub(crate) cached_loaded_primitives: HashSet<String>,
    pub(crate) cached_lucid_sv_stubs: lucid_sv::SynthesizedSvStubs,
    pub(crate) cached_top_modules: Vec<String>,
    pub(crate) lint_cache: SvLintCache,
    pub(crate) completion_index: sv_adapter::SvCompletionIndex,
    pub(crate) completion_revision: Option<(u64, u64)>,
    pub(crate) elab_session: Option<(u64, u64, Option<SvElaborationSession>)>,
    pub(crate) elab_session_builds: usize,
    pub(crate) analysis_revision: u64,
    pub(crate) synced_externals_revision: Option<u64>,
    pub(crate) cached_externals: Vec<ExternalModule>,
    pub(crate) analysis: SvAnalysis,
    pub(crate) defines: Vec<(String, String)>,
    pub(crate) include_dirs: Vec<PathBuf>,
}

impl SvState {
    pub(crate) fn bump_revision(&mut self) {
        self.input_revision = self.input_revision.wrapping_add(1);
    }

    pub(crate) fn clear_config(&mut self) {
        self.defines.clear();
        self.include_dirs.clear();
        self.bump_revision();
    }

    pub(crate) fn cached_elab_session(&self) -> Option<&SvElaborationSession> {
        self.elab_session
            .as_ref()
            .and_then(|(_, _, session)| session.as_ref())
    }
}

impl Workspace {
    pub fn sv_defines(&self) -> &[(String, String)] {
        &self.sv.defines
    }

    pub fn set_sv_defines(&mut self, defines: Vec<(String, String)>) {
        if self.sv.defines != defines {
            self.sv.defines = defines.clone();
            if let Some(info) = self.project_info.as_mut() {
                info.sv_defines = defines;
            }
            self.sv.bump_revision();
            self.cached_symbols = None;
        }
    }

    pub fn sv_include_dirs(&self) -> &[PathBuf] {
        &self.sv.include_dirs
    }

    pub fn set_sv_include_dirs(&mut self, dirs: Vec<PathBuf>) {
        if self.sv.include_dirs != dirs {
            self.sv.include_dirs = dirs.clone();
            if let Some(info) = self.project_info.as_mut() {
                info.sv_include_dirs = dirs;
            }
            self.sv.bump_revision();
            self.cached_symbols = None;
        }
    }

    /// Returns the canonical SystemVerilog include search directories: the project's
    /// `source/` directory (when applicable) followed by every configured `sv_include_dirs`
    /// entry. Entries are never re-joined with the project root because `.alp` loading
    /// already resolves relative `includeDirs` against the `.alp` directory once.
    pub fn resolved_sv_include_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        let project_root = self.project_root.as_deref().or_else(|| {
            self.project_info
                .as_ref()
                .and_then(|info| info.path.parent())
        });
        if let Some(root) = project_root {
            let source_root = root.join(crate::SOURCE_DIR);
            if !source_root.as_os_str().is_empty() {
                dirs.push(source_root);
            }
        } else if !self.files.is_empty() {
            dirs.push(PathBuf::from(crate::SOURCE_DIR));
        }
        for dir in &self.sv.include_dirs {
            if !dir.as_os_str().is_empty() && !dirs.contains(dir) {
                dirs.push(dir.clone());
            }
        }
        dirs
    }

    pub fn sv_diagnostic_fixes(&mut self) -> Vec<SvDiagnosticFix> {
        self.refresh_sv_analysis();
        self.sv.analysis.diagnostic_fixes.clone()
    }

    pub fn sv_module_names(&mut self, file: FileId) -> Vec<String> {
        if let Some(entry) = self.file(file)
            && entry.role == FileRole::Primitive
        {
            let cached = cached_primitive_stub_file(&entry.path, &entry.text);
            let mut names: Vec<String> = cached.index.modules.keys().cloned().collect();
            names.sort();
            return names;
        }
        self.refresh_sv_analysis();
        self.sv
            .analysis
            .modules
            .iter()
            .filter(|module| module.file == file)
            .map(|module| module.name.clone())
            .collect()
    }

    /// Collects SystemVerilog source files (`.sv`/`.v`) and header files (`.svh`/`.vh`) from
    /// the workspace using a single canonical role filter.
    pub(crate) fn collect_sv_sources_and_headers(
        &self,
        scope: SvSourceScope,
    ) -> (Vec<SvSource>, Vec<SvSource>) {
        let mut sources = Vec::new();
        let mut headers = Vec::new();
        for file in self.files.values() {
            let role_matches = match scope {
                SvSourceScope::DesignOnly => {
                    matches!(file.role, FileRole::Source | FileRole::Library)
                }
                SvSourceScope::DesignAndTests => matches!(
                    file.role,
                    FileRole::Source | FileRole::Library | FileRole::Test
                ),
                SvSourceScope::NonTestNonPrimitive => {
                    !matches!(file.role, FileRole::Test | FileRole::Primitive)
                }
                SvSourceScope::AllNonPrimitive => file.role != FileRole::Primitive,
            };
            if !role_matches {
                continue;
            }
            match file.language {
                Language::SystemVerilog => sources.push(SvSource {
                    file: file.id,
                    path: file.path.clone(),
                    text: file.text.clone(),
                }),
                Language::SystemVerilogHeader => headers.push(SvSource {
                    file: file.id,
                    path: file.path.clone(),
                    text: file.text.clone(),
                }),
                _ => {}
            }
        }
        (sources, headers)
    }

    pub(crate) fn sv_context_sources_and_headers(&self) -> (Vec<SvSource>, Vec<SvSource>) {
        self.collect_sv_sources_and_headers(SvSourceScope::AllNonPrimitive)
    }

    pub(crate) fn synthetic_lucid_globals_source(&self) -> Vec<SvSource> {
        let Some(globals_sv) = self.sv.cached_lucid_sv_stubs.globals_sv.as_ref() else {
            return Vec::new();
        };
        vec![SvSource {
            file: alchitry_diagnostics::synthetic_files::PROJECT_LUCID_GLOBALS,
            path: PathBuf::from(alchitry_diagnostics::synthetic_files::PROJECT_LUCID_GLOBALS_PATH),
            text: globals_sv.clone(),
        }]
    }

    /// Extracts timing source-map and CDC metadata for every non-test SystemVerilog/Verilog
    /// module in the workspace, ready to merge into `lucid_sv::NameMap.sv_modules`.
    pub fn sv_timing_name_map_modules(&self) -> Vec<lucid_sv::ModuleName> {
        let (sv_sources, sv_headers) =
            self.collect_sv_sources_and_headers(SvSourceScope::DesignOnly);
        if sv_sources.is_empty() {
            return Vec::new();
        }
        let extra_sources = self.synthetic_lucid_globals_source();
        let lucid_by_sv: HashMap<String, String> = project_index(&self.db, self.project)
            .modules
            .iter()
            .filter(|(_, mref)| matches!(mref, lucid_analysis::ModuleRef::Lucid(_)))
            .map(|(lucid_name, _)| (lucid_sv::sv_signal_name(lucid_name), lucid_name.clone()))
            .collect();

        let include_dirs = self.resolved_sv_include_dirs();

        let infos = sv_adapter::extract_sv_timing_info(
            &sv_sources,
            &sv_headers,
            &self.sv.defines,
            &include_dirs,
            &extra_sources,
        );
        infos
            .into_iter()
            .map(|info| {
                let file_str = info.file.display().to_string();
                let signals = info
                    .signals
                    .into_iter()
                    .map(|sig| lucid_sv::SignalName {
                        lucid_name: sig.name.clone(),
                        sv_name: sig.name,
                        kind: sig.kind,
                        start: sig.start,
                        end: sig.end,
                        shape: sig.shape.map(convert_sv_timing_shape),
                        dims: sig.dims,
                        signed: sig.signed,
                    })
                    .collect();
                let instances = info
                    .instances
                    .into_iter()
                    .map(|inst| {
                        let lucid_mod = lucid_by_sv
                            .get(&inst.module_name)
                            .cloned()
                            .unwrap_or_else(|| inst.module_name.clone());
                        lucid_sv::InstanceName {
                            lucid_name: inst.instance_name.clone(),
                            sv_name: inst.instance_name,
                            lucid_module: lucid_mod,
                            sv_module: inst.module_name,
                            array_dims: inst.array_dims,
                            start: inst.start,
                            end: inst.end,
                        }
                    })
                    .collect();
                let timing_constraints = info
                    .timing_constraints
                    .into_iter()
                    .map(convert_sv_cdc_constraint)
                    .collect();
                lucid_sv::ModuleName {
                    lucid_module: info.name.clone(),
                    lucid_file: file_str.clone(),
                    sv_module: info.name,
                    sv_file: file_str,
                    signals,
                    instances,
                    timing_constraints,
                }
            })
            .collect()
    }

    pub(crate) fn sv_elaboration_session(&self) -> Option<SvElaborationSession> {
        let (sv_sources, sv_headers) = self.sv_context_sources_and_headers();
        if sv_sources.is_empty() {
            return None;
        }
        let lucid_stubs = self.lucid_stub_specs();
        let extra_globals = self.synthetic_lucid_globals_source();
        let include_dirs = self.resolved_sv_include_dirs();
        SvElaborationSession::new_with_config(
            &sv_sources,
            &sv_headers,
            &lucid_stubs,
            &self.sv.defines,
            &include_dirs,
            extra_globals.as_slice(),
        )
    }

    pub(crate) fn ensure_cached_sv_elab_session(&mut self) {
        let rev_key = (self.sv.input_revision, self.lucid_input_revision);
        let up_to_date = self
            .sv
            .elab_session
            .as_ref()
            .is_some_and(|(sv_rev, lucid_rev, _)| (*sv_rev, *lucid_rev) == rev_key);
        if up_to_date {
            return;
        }
        let session = self.sv_elaboration_session();
        self.sv.elab_session_builds = self.sv.elab_session_builds.saturating_add(1);
        self.sv.elab_session = Some((rev_key.0, rev_key.1, session));
    }

    pub(crate) fn elaborate_sv_sim_target(
        &self,
        sv_module: &SvModule,
        overrides: &[(String, Value)],
    ) -> Result<SimInterface, Vec<String>> {
        let mut errors = Vec::new();
        let overridable: Vec<&sv_adapter::SvParam> = sv_module
            .params
            .iter()
            .filter(|param| !param.local)
            .collect();
        let mut override_map = HashMap::<&str, &Value>::new();
        for (name, value) in overrides {
            if !overridable.iter().any(|param| param.name == *name) {
                errors.push(format!(
                    "Unknown parameter '{name}' on target module '{}'",
                    sv_module.name
                ));
                continue;
            }
            if value.integer().is_none() {
                errors.push(format!("Parameter '{name}' must be an integer"));
                continue;
            }
            override_map.insert(name.as_str(), value);
        }
        for param in &overridable {
            if !override_map.contains_key(param.name.as_str()) && !param.has_default {
                errors.push(format!(
                    "Missing required parameter '{}' on target module '{}'",
                    param.name, sv_module.name
                ));
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }

        let sv_overrides: Vec<(String, String)> = overrides
            .iter()
            .filter_map(|(name, value)| {
                let literal = value
                    .integer()
                    .map(|int| int.to_string())
                    .or_else(|| lucid_value_to_sv_literal(value))?;
                Some((name.clone(), literal))
            })
            .collect();

        let elaborated = if sv_overrides.is_empty() {
            sv_module.clone()
        } else {
            let Some(session) = self.sv_elaboration_session() else {
                return Err(vec![format!(
                    "Unable to elaborate SystemVerilog target module '{}'",
                    sv_module.name
                )]);
            };
            session
                .elaborate_module_interface(&sv_module.name, &sv_overrides)
                .ok_or_else(|| {
                    vec![format!(
                        "Unable to elaborate SystemVerilog target module '{}' with supplied parameter overrides",
                        sv_module.name
                    )]
                })?
        };

        let (interface, structs) = sv_module_to_sim_interface(&elaborated);
        Ok(SimInterface {
            sv_module: elaborated.name,
            interface,
            structs,
        })
    }

    pub(crate) fn primitive_module_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for file in self.files.values().filter(|file| {
            file.language == Language::SystemVerilog && file.role == FileRole::Primitive
        }) {
            let cached = cached_primitive_stub_file(file.path.as_path(), file.text.as_str());
            names.extend(cached.index.modules.keys().cloned());
        }
        names
    }

    fn collect_primitive_files(&self) -> Vec<(FileId, Arc<CachedPrimitiveStubFile>)> {
        let mut primitive_files: Vec<(FileId, Arc<CachedPrimitiveStubFile>)> = self
            .files
            .values()
            .filter(|file| {
                file.language == Language::SystemVerilog && file.role == FileRole::Primitive
            })
            .map(|file| {
                (
                    file.id,
                    cached_primitive_stub_file(file.path.as_path(), file.text.as_str()),
                )
            })
            .collect();
        primitive_files.sort_by(|left, right| left.1.path.cmp(&right.1.path));
        primitive_files
    }

    fn referenced_lucid_primitives(
        &self,
        primitive_files: &[(FileId, Arc<CachedPrimitiveStubFile>)],
    ) -> HashSet<String> {
        let mut referenced = HashSet::new();
        if primitive_files.is_empty() {
            return referenced;
        }
        let has_primitive = |name: &str| {
            primitive_files
                .iter()
                .any(|(_, stub)| stub.index.modules.contains_key(name))
        };
        if let Some(top) = self.effective_top()
            && has_primitive(top)
        {
            referenced.insert(top.to_owned());
        }
        for file in self
            .files
            .values()
            .filter(|file| file.language == Language::Lucid && file.role != FileRole::Primitive)
        {
            let parsed = parse_file(&self.db, file.source);
            for instance in parsed
                .syntax_node()
                .descendants()
                .filter_map(lucid_syntax::ast::ModuleInst::cast)
            {
                if let Some(name) = instance.module_name() {
                    let text = name.text();
                    if has_primitive(&text) {
                        referenced.insert(text);
                    }
                }
            }
        }
        referenced
    }

    pub(crate) fn refresh_sv_analysis(&mut self) {
        use alchitry_diagnostics::synthetic_files::{
            PROJECT_LUCID_GLOBALS, PROJECT_LUCID_GLOBALS_PATH, PROJECT_LUCID_STUBS,
            SV_LUCID_STUBS_PATH,
        };

        let desired_top_modules: Vec<String> = self
            .effective_top()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let sv_up_to_date = self.sv.cached_input_revision == Some(self.sv.input_revision);
        let lucid_up_to_date =
            self.sv.cached_lucid_primitives_revision == Some(self.lucid_input_revision);
        let tops_up_to_date = self.sv.cached_top_modules == desired_top_modules;
        if sv_up_to_date && lucid_up_to_date && tops_up_to_date {
            return;
        }

        let (user_sources, headers) = self.sv_context_sources_and_headers();
        let has_user_sv = !user_sources.is_empty() || !headers.is_empty();

        let desired_lucid_stubs = if has_user_sv {
            self.sync_lucid_file_lists();
            let sv_defined_modules: HashSet<String> = user_sources
                .iter()
                .flat_map(|source| extract_module_names(&source.path, &source.text))
                .collect();
            lucid_sv::synthesize_sv_stubs(&self.db, self.project, &sv_defined_modules)
        } else {
            lucid_sv::SynthesizedSvStubs::default()
        };

        let primitive_files = self.collect_primitive_files();
        let lucid_refs = self.referenced_lucid_primitives(&primitive_files);
        let stubs_up_to_date = self.sv.cached_lucid_sv_stubs == desired_lucid_stubs;

        if sv_up_to_date && stubs_up_to_date && (!has_user_sv || tops_up_to_date) {
            let mut missing: Vec<String> = lucid_refs
                .iter()
                .filter(|name| !self.sv.cached_loaded_primitives.contains(name.as_str()))
                .cloned()
                .collect();
            self.sv.cached_lucid_primitives_revision = Some(self.lucid_input_revision);
            if missing.is_empty() {
                return;
            }
            missing.sort();
            append_referenced_primitives(&mut self.sv.analysis, &primitive_files, &missing);
            self.sv.cached_loaded_primitives.extend(missing);
            self.sv.analysis_revision = self.sv.analysis_revision.wrapping_add(1);
            return;
        }

        let testbench_ids: HashSet<FileId> = self
            .files
            .values()
            .filter(|file| file.role == FileRole::Test)
            .map(|file| file.id)
            .collect();
        let primitive_ids: HashSet<FileId> = primitive_files.iter().map(|(id, _)| *id).collect();
        let mut loaded_primitives = HashSet::new();

        let mut synthetic_sources = Vec::new();
        let mut synthetic_ids = HashSet::new();
        if let Some(globals_sv) = desired_lucid_stubs.globals_sv.as_ref() {
            synthetic_ids.insert(PROJECT_LUCID_GLOBALS);
            synthetic_sources.push(SvSource {
                file: PROJECT_LUCID_GLOBALS,
                path: PathBuf::from(PROJECT_LUCID_GLOBALS_PATH),
                text: globals_sv.clone(),
            });
        }
        if let Some(modules_sv) = desired_lucid_stubs.modules_sv.as_ref() {
            synthetic_ids.insert(PROJECT_LUCID_STUBS);
            synthetic_sources.push(SvSource {
                file: PROJECT_LUCID_STUBS,
                path: PathBuf::from(SV_LUCID_STUBS_PATH),
                text: modules_sv.clone(),
            });
        }
        let strip_non_user = |analysis: &mut SvAnalysis, excluded: &HashSet<FileId>| {
            if excluded.is_empty() {
                return;
            }
            analysis
                .modules
                .retain(|module| !excluded.contains(&module.file));
            analysis
                .occurrences
                .retain(|occurrence| !excluded.contains(&occurrence.file));
            analysis
                .probe_sites
                .retain(|site| !excluded.contains(&site.file));
            analysis
                .diagnostics
                .retain(|diag| !excluded.contains(&diag.file));
            analysis
                .diagnostic_fixes
                .retain(|fix| !excluded.contains(&fix.file));
        };

        let defines = self.sv.defines.clone();
        let include_dirs = self.resolved_sv_include_dirs();
        let fallback_known_modules = desired_lucid_stubs.fallback_known_modules.clone();

        self.sv.analysis = if primitive_files.is_empty() {
            if !has_user_sv {
                self.sv.lint_cache.clear();
                SvAnalysis::default()
            } else {
                let mut combined_sources = synthetic_sources;
                combined_sources.extend(user_sources);
                let mut analysis = analyze_with_cache(
                    &combined_sources,
                    &headers,
                    &SvOptions {
                        lint: self.lint,
                        known_modules: fallback_known_modules,
                        skip_diagnostics_files: synthetic_ids.clone(),
                        testbench_files: testbench_ids,
                        top_modules: desired_top_modules.clone(),
                        defines,
                        include_dirs,
                    },
                    Some(&mut self.sv.lint_cache),
                );
                strip_non_user(&mut analysis, &synthetic_ids);
                analysis
            }
        } else if !has_user_sv {
            self.sv.lint_cache.clear();
            let mut analysis = SvAnalysis::default();
            let mut names: Vec<String> = lucid_refs.into_iter().collect();
            names.sort();
            append_referenced_primitives(&mut analysis, &primitive_files, &names);
            append_unindexed_primitives(&mut analysis, &primitive_files);
            loaded_primitives.extend(names);
            analysis
        } else {
            let mut base_sources = synthetic_sources;
            base_sources.extend(user_sources);
            let mut user_analysis = analyze_with_cache(
                &base_sources,
                &headers,
                &SvOptions {
                    lint: self.lint,
                    known_modules: fallback_known_modules.clone(),
                    skip_diagnostics_files: synthetic_ids.clone(),
                    testbench_files: testbench_ids.clone(),
                    top_modules: desired_top_modules.clone(),
                    defines: defines.clone(),
                    include_dirs: include_dirs.clone(),
                },
                Some(&mut self.sv.lint_cache),
            );
            strip_non_user(&mut user_analysis, &synthetic_ids);

            let sv_referenced: HashSet<String> = user_analysis
                .occurrences
                .iter()
                .filter_map(|occurrence| match &occurrence.key {
                    SvSymbolKey::Module(name)
                        if primitive_files
                            .iter()
                            .any(|(_, stub)| stub.index.modules.contains_key(name.as_str())) =>
                    {
                        Some(name.clone())
                    }
                    _ => None,
                })
                .collect();
            let mut all_names: Vec<String> = sv_referenced
                .iter()
                .chain(&lucid_refs)
                .cloned()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            all_names.sort();

            let has_unindexed = primitive_files
                .iter()
                .any(|(_, stub)| stub.index.modules.is_empty() && !stub.text.trim().is_empty());

            let mut skip_all = primitive_ids.clone();
            skip_all.extend(&synthetic_ids);

            let mut result = if sv_referenced.is_empty() && !has_unindexed {
                user_analysis
            } else if !has_unindexed {
                let sv_ref_strs: HashSet<&str> = sv_referenced.iter().map(String::as_str).collect();
                let sliced = slice_primitive_files(&primitive_files, &sv_ref_strs);
                let mut combined_sources = base_sources;
                combined_sources.extend(sliced);
                let mut combined = analyze_with_cache(
                    &combined_sources,
                    &headers,
                    &SvOptions {
                        lint: self.lint,
                        known_modules: fallback_known_modules,
                        skip_diagnostics_files: skip_all.clone(),
                        testbench_files: testbench_ids,
                        top_modules: desired_top_modules.clone(),
                        defines,
                        include_dirs,
                    },
                    Some(&mut self.sv.lint_cache),
                );
                strip_non_user(&mut combined, &skip_all);
                combined
            } else {
                let mut all_sources = base_sources;
                all_sources.extend(primitive_files.iter().map(|(file, stub)| SvSource {
                    file: *file,
                    path: stub.path.clone(),
                    text: stub.text.clone(),
                }));
                let mut combined = analyze_with_cache(
                    &all_sources,
                    &headers,
                    &SvOptions {
                        lint: self.lint,
                        known_modules: fallback_known_modules,
                        skip_diagnostics_files: skip_all.clone(),
                        testbench_files: testbench_ids,
                        top_modules: desired_top_modules.clone(),
                        defines,
                        include_dirs,
                    },
                    Some(&mut self.sv.lint_cache),
                );
                strip_non_user(&mut combined, &skip_all);
                append_unindexed_primitives(&mut combined, &primitive_files);
                combined
            };
            append_referenced_primitives(&mut result, &primitive_files, &all_names);
            loaded_primitives.extend(all_names);
            result
        };
        self.sv.cached_loaded_primitives = loaded_primitives;
        self.sv.cached_lucid_sv_stubs = desired_lucid_stubs;
        self.sv.cached_top_modules = desired_top_modules;
        self.sv.cached_input_revision = Some(self.sv.input_revision);
        self.sv.cached_lucid_primitives_revision = Some(self.lucid_input_revision);
        self.sv.analysis_revision = self.sv.analysis_revision.wrapping_add(1);
    }

    pub(crate) fn sync_primitive_stubs(&mut self) {
        let family = self.board.map(Board::family);
        let stubs = self.component_library.primitive_stubs(family);
        let desired_paths: HashSet<_> = stubs
            .iter()
            .map(|component| PathBuf::from(&component.path))
            .collect();
        let obsolete: Vec<_> = self
            .files
            .values()
            .filter(|file| file.role == FileRole::Primitive && !desired_paths.contains(&file.path))
            .map(|file| file.path.clone())
            .collect();
        for path in obsolete {
            self.remove_file(path);
        }
        for stub in stubs {
            self.upsert_file(stub.path, stub.text, FileRole::Primitive)
                .expect("embedded primitive stubs use supported source extensions");
        }
    }

    pub(crate) fn sync_external_modules(&mut self) -> Vec<ExternalModule> {
        if self.sv.synced_externals_revision == Some(self.sv.analysis_revision) {
            return self.sv.cached_externals.clone();
        }
        let mut modules = self.sv.analysis.modules.clone();
        modules.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.file.cmp(&right.file))
                .then_with(|| left.name_range.start().cmp(&right.name_range.start()))
        });
        let mut seen = HashSet::new();
        let externals: Vec<ExternalModule> = modules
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
            .collect();
        self.sv.cached_externals = externals.clone();
        self.sv.synced_externals_revision = Some(self.sv.analysis_revision);
        externals
    }
}

pub(crate) fn module_interface(module: &SvModule) -> ModuleInterface {
    let localparam_names: HashSet<&str> = module
        .params
        .iter()
        .filter(|parameter| parameter.local)
        .map(|parameter| parameter.name.as_str())
        .collect();
    ModuleInterface {
        name: module.name.clone(),
        params: module
            .params
            .iter()
            .filter(|parameter| !parameter.local)
            .map(|parameter| ParamInfo {
                name: parameter.name.clone(),
                has_default: parameter.has_default,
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
            .map(|port| {
                let sv_dims_default_only = port.param_dependent
                    && (port.dims_depend_on_local
                        || port.dims.is_empty()
                        || exprs_use_any_ident(&port.dims, &localparam_names)
                        || exprs_use_any_ident(&port.unpacked_ranges, &localparam_names));
                let sv_dims = if port.param_dependent {
                    if !sv_dims_default_only {
                        Some(port.dims.clone())
                    } else {
                        let concrete = sv_type_concrete_dims(&port.ty);
                        (!concrete.is_empty()).then_some(concrete)
                    }
                } else {
                    None
                };
                let sv_unpacked_dims = if sv_dims_default_only
                    || exprs_use_any_ident(&port.unpacked_ranges, &localparam_names)
                {
                    sv_type_unpacked_ranges(&port.ty)
                } else {
                    port.unpacked_ranges.clone()
                };
                PortInfo {
                    name: port.name.clone(),
                    direction: match port.direction {
                        SvDirection::Input => Direction::Input,
                        SvDirection::Output => Direction::Output,
                        SvDirection::InOut | SvDirection::Ref | SvDirection::Unspecified => {
                            Direction::InOut
                        }
                    },
                    signed: port.signed,
                    width: if port.param_dependent {
                        unknown_width(&port.ty)
                    } else {
                        concrete_width(&port.ty)
                    },
                    sv_dims,
                    sv_unpacked_dims,
                    sv_dims_default_only,
                }
            })
            .collect(),
    }
}

fn exprs_use_any_ident(exprs: &[String], idents: &HashSet<&str>) -> bool {
    if idents.is_empty() {
        return false;
    }
    exprs.iter().any(|expr| {
        let bytes = expr.as_bytes();
        let mut idx = 0;
        while idx < bytes.len() {
            if bytes[idx].is_ascii_alphabetic() || bytes[idx] == b'_' {
                let start = idx;
                while idx < bytes.len()
                    && (bytes[idx].is_ascii_alphanumeric() || bytes[idx] == b'_')
                {
                    idx += 1;
                }
                if idents.contains(&expr[start..idx]) {
                    return true;
                }
            } else {
                idx += 1;
            }
        }
        false
    })
}

fn sv_type_concrete_dims(ty: &SvType) -> Vec<String> {
    let mut dims = Vec::new();
    let mut current = ty;
    loop {
        match current {
            SvType::Array { size, element, .. } => {
                dims.push(size.to_string());
                current = element;
            }
            SvType::Bits { width, range } => {
                if *width > 1 || range.is_some() {
                    dims.push(width.to_string());
                }
                break;
            }
            SvType::Struct { width, .. } => {
                if *width > 1 {
                    dims.push(width.to_string());
                }
                break;
            }
            SvType::Unknown => break,
        }
    }
    dims
}

fn sv_type_unpacked_ranges(ty: &SvType) -> Vec<String> {
    let mut ranges = Vec::new();
    let mut current = ty;
    while let SvType::Array {
        range,
        packed: false,
        element,
        ..
    } = current
    {
        ranges.push(format!("[{}:{}]", range.left, range.right));
        current = element;
    }
    ranges
}

fn sv_module_to_sim_interface(module: &SvModule) -> (ModuleInterface, Vec<StructType>) {
    let mut structs = Vec::new();
    let params = module
        .params
        .iter()
        .filter(|parameter| !parameter.local)
        .map(|parameter| ParamInfo {
            name: parameter.name.clone(),
            has_default: parameter.has_default,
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
        .collect();
    let ports = module
        .ports
        .iter()
        .map(|port| PortInfo {
            name: port.name.clone(),
            direction: match port.direction {
                SvDirection::Input => Direction::Input,
                SvDirection::Output => Direction::Output,
                SvDirection::InOut | SvDirection::Ref | SvDirection::Unspecified => {
                    Direction::InOut
                }
            },
            signed: port.signed,
            width: sv_type_to_sim_width(&port.ty, &mut structs),
            sv_dims: None,
            sv_unpacked_dims: port.unpacked_ranges.clone(),
            sv_dims_default_only: false,
        })
        .collect();
    (
        ModuleInterface {
            name: module.name.clone(),
            params,
            ports,
        },
        structs,
    )
}

fn sv_type_to_sim_width(ty: &SvType, structs: &mut Vec<StructType>) -> Width {
    match ty {
        SvType::Bits { width, .. } => Width::Bits(*width),
        SvType::Array { size, element, .. } => {
            Width::Array(*size, Box::new(sv_type_to_sim_width(element, structs)))
        }
        SvType::Struct { name, members, .. } => {
            let member_list = members
                .iter()
                .map(|(member_name, member_ty)| StructMember {
                    name: member_name.clone(),
                    width: sv_type_to_sim_width(member_ty, structs),
                    signed: false,
                    scalar: None,
                })
                .collect();
            let id = structs.len() as u32;
            structs.push(StructType {
                id,
                name: name.clone().unwrap_or_else(|| format!("sv_struct_{id}")),
                members: member_list,
            });
            Width::Struct(id)
        }
        SvType::Unknown => Width::Unknown,
    }
}

fn concrete_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits { width, .. } | SvType::Struct { width, .. } => Width::Bits(*width),
        SvType::Array { size, element, .. } => {
            Width::Array(*size, Box::new(concrete_width(element)))
        }
        SvType::Unknown => Width::Unknown,
    }
}

fn unknown_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits { .. } | SvType::Struct { .. } | SvType::Unknown => Width::UnknownBits,
        SvType::Array { element, .. } => Width::UnknownArray(Box::new(concrete_width(element))),
    }
}

pub(crate) fn sv_bits_to_lucid_param(value: &SvBits) -> Value {
    let raw = BitList::new(
        value
            .bits
            .iter()
            .map(|bit| if *bit { Bit::B1 } else { Bit::B0 })
            .collect(),
        value.signed,
    );
    // SystemVerilog unsized integer literals (e.g. `#(.SIZE(16))`) elaborate as
    // 32-bit signed `int`. Narrow them to Lucid's minimum-bit literal width so
    // concatenations and widths inside Lucid behave like native Lucid literals.
    if value.bits.len() == 32
        && value.signed
        && let Some(int) = raw.to_bigint(true)
    {
        let width = BitList::minimum_bits(&int);
        let signed = value.bits.last().copied().unwrap_or(false);
        return Value::Bits(BitList::from_bigint(&int, width, signed));
    }
    Value::Bits(raw)
}

pub(crate) fn lucid_value_to_sv_literal(value: &Value) -> Option<String> {
    match value {
        Value::Bits(bits) => {
            if bits.bits.is_empty() {
                return None;
            }
            let digits = bits
                .bits
                .iter()
                .rev()
                .map(|bit| bit.as_char())
                .collect::<String>();
            Some(format!(
                "{}'{}b{digits}",
                bits.width(),
                if bits.signed { "s" } else { "" }
            ))
        }
        Value::Array(values) => Some(format!(
            "{{{}}}",
            values
                .iter()
                .rev()
                .map(lucid_value_to_sv_literal)
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        )),
        _ => None,
    }
}

struct PrimitiveStubIndex {
    preamble: Range<usize>,
    modules: HashMap<String, Range<usize>>,
}

struct CachedPrimitiveStubFile {
    path: PathBuf,
    text: String,
    index: PrimitiveStubIndex,
    parsed_modules: Mutex<HashMap<String, Arc<SvAnalysis>>>,
    full_analysis: OnceLock<Arc<SvAnalysis>>,
}

impl CachedPrimitiveStubFile {
    fn module_analysis(&self, name: &str) -> Option<Arc<SvAnalysis>> {
        if let Some(existing) = self
            .parsed_modules
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
            .cloned()
        {
            return Some(existing);
        }
        let range = self.index.modules.get(name)?;
        let mut snippet = String::with_capacity(self.index.preamble.len() + 1 + range.len());
        snippet.push_str(&self.text[self.index.preamble.clone()]);
        snippet.push('\n');
        let snippet_module_start = snippet.len();
        snippet.push_str(&self.text[range.clone()]);

        let canonical = SvSource {
            file: FileId(0),
            path: self.path.clone(),
            text: snippet,
        };
        let mut analysis = analyze(
            &[canonical],
            &[],
            &SvOptions {
                lint: false,
                skip_diagnostics_files: HashSet::from([FileId(0)]),
                ..SvOptions::default()
            },
        );
        for module in &mut analysis.modules {
            module.name_range =
                shift_text_range(module.name_range, snippet_module_start, range.start);
        }
        for occurrence in &mut analysis.occurrences {
            occurrence.range =
                shift_text_range(occurrence.range, snippet_module_start, range.start);
            match &mut occurrence.key {
                SvSymbolKey::Local(_, local_range, _)
                | SvSymbolKey::Class(_, local_range)
                | SvSymbolKey::Field(_, local_range)
                | SvSymbolKey::Macro(_, local_range) => {
                    *local_range =
                        shift_text_range(*local_range, snippet_module_start, range.start);
                }
                _ => {}
            }
        }
        let arc = Arc::new(analysis);
        let mut guard = self
            .parsed_modules
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Some(Arc::clone(
            guard
                .entry(name.to_owned())
                .or_insert_with(|| Arc::clone(&arc)),
        ))
    }

    fn full_analysis(&self) -> Arc<SvAnalysis> {
        Arc::clone(self.full_analysis.get_or_init(|| {
            let canonical = SvSource {
                file: FileId(0),
                path: self.path.clone(),
                text: self.text.clone(),
            };
            Arc::new(analyze(
                &[canonical],
                &[],
                &SvOptions {
                    lint: false,
                    skip_diagnostics_files: HashSet::from([FileId(0)]),
                    ..SvOptions::default()
                },
            ))
        }))
    }
}

fn shift_text_range(
    range: TextRange,
    snippet_module_start: usize,
    orig_module_start: usize,
) -> TextRange {
    let start = u32::from(range.start()) as usize;
    let end = u32::from(range.end()) as usize;
    if start < snippet_module_start {
        return range;
    }
    let new_start = orig_module_start + (start - snippet_module_start);
    let new_end = orig_module_start + (end - snippet_module_start);
    TextRange::new(
        TextSize::from(new_start as u32),
        TextSize::from(new_end as u32),
    )
}

/// Warms the process-wide primitive stub index cache for the bundled FPGA
/// families. Safe to call from a background thread at startup.
pub fn warm_primitive_sv_cache() {
    let library = ComponentLibrary::default();
    for family in [FpgaFamily::Artix7, FpgaFamily::Ice40] {
        for stub in library.primitive_stubs(Some(family)) {
            let _ = cached_primitive_stub_file(Path::new(&stub.path), stub.text.as_str());
        }
    }
}

fn index_primitive_stub(text: &str) -> PrimitiveStubIndex {
    let mut preamble_end = 0usize;
    let mut saw_first_module = false;
    let mut current: Option<(String, usize)> = None;
    let mut modules = HashMap::new();
    let mut offset = 0usize;

    for raw_line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);

        if current.is_none() {
            if let Some(rest) = line.strip_prefix("module ") {
                let trimmed = rest.trim_start();
                let name_len = trimmed
                    .bytes()
                    .take_while(|byte| {
                        byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'$'
                    })
                    .count();
                if name_len > 0 {
                    if !saw_first_module {
                        preamble_end = line_start;
                        saw_first_module = true;
                    }
                    let name = trimmed[..name_len].to_owned();
                    current = Some((name, line_start));
                }
            }
        } else if line.trim() == "endmodule"
            && let Some((name, start)) = current.take()
        {
            modules.insert(name, start..offset);
        }
    }

    PrimitiveStubIndex {
        preamble: 0..preamble_end,
        modules,
    }
}

fn cached_primitive_stub_file(path: &Path, text: &str) -> Arc<CachedPrimitiveStubFile> {
    static CACHE: LazyLock<Mutex<Vec<Arc<CachedPrimitiveStubFile>>>> =
        LazyLock::new(|| Mutex::new(Vec::new()));

    {
        let guard = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard
            .iter()
            .find(|entry| entry.path.as_path() == path && entry.text.as_str() == text)
        {
            return Arc::clone(existing);
        }
    }

    let entry = Arc::new(CachedPrimitiveStubFile {
        path: path.to_path_buf(),
        text: text.to_owned(),
        index: index_primitive_stub(text),
        parsed_modules: Mutex::new(HashMap::new()),
        full_analysis: OnceLock::new(),
    });

    let mut guard = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = guard
        .iter()
        .find(|item| item.path.as_path() == path && item.text.as_str() == text)
    {
        return Arc::clone(existing);
    }
    guard.push(Arc::clone(&entry));
    entry
}

fn slice_primitive_files(
    primitive_files: &[(FileId, Arc<CachedPrimitiveStubFile>)],
    referenced: &HashSet<&str>,
) -> Vec<SvSource> {
    let mut sliced = Vec::new();
    for (file, stub) in primitive_files {
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for &name in referenced {
            if let Some(range) = stub.index.modules.get(name) {
                ranges.push(range.clone());
            }
        }
        if ranges.is_empty() {
            continue;
        }
        ranges.sort_by_key(|range| range.start);
        let capacity =
            stub.index.preamble.len() + ranges.iter().map(|range| range.len() + 1).sum::<usize>();
        let mut snippet = String::with_capacity(capacity);
        snippet.push_str(&stub.text[stub.index.preamble.clone()]);
        for range in ranges {
            snippet.push('\n');
            snippet.push_str(&stub.text[range]);
        }
        sliced.push(SvSource {
            file: *file,
            path: stub.path.clone(),
            text: snippet,
        });
    }
    sliced
}

fn append_remapped_single_file(target: &mut SvAnalysis, analysis: &SvAnalysis, file_id: FileId) {
    for module in &analysis.modules {
        let mut remapped = module.clone();
        remapped.file = file_id;
        target.modules.push(remapped);
    }
    for occurrence in &analysis.occurrences {
        let mut remapped = occurrence.clone();
        remapped.file = file_id;
        match &mut remapped.key {
            SvSymbolKey::Local(file, _, _)
            | SvSymbolKey::Class(file, _)
            | SvSymbolKey::Field(file, _)
            | SvSymbolKey::Macro(file, _)
            | SvSymbolKey::Include(file) => {
                *file = file_id;
            }
            _ => {}
        }
        target.occurrences.push(remapped);
    }
}

fn append_referenced_primitives(
    target: &mut SvAnalysis,
    primitive_files: &[(FileId, Arc<CachedPrimitiveStubFile>)],
    names: &[String],
) {
    for name in names {
        for (file_id, stub) in primitive_files {
            if let Some(analysis) = stub.module_analysis(name) {
                append_remapped_single_file(target, &analysis, *file_id);
            }
        }
    }
}

fn append_unindexed_primitives(
    target: &mut SvAnalysis,
    primitive_files: &[(FileId, Arc<CachedPrimitiveStubFile>)],
) {
    for (file_id, stub) in primitive_files {
        if stub.index.modules.is_empty() && !stub.text.trim().is_empty() {
            let analysis = stub.full_analysis();
            append_remapped_single_file(target, &analysis, *file_id);
        }
    }
}

fn convert_sv_timing_shape(shape: sv_adapter::SvTimingShape) -> lucid_sv::SignalShape {
    match shape {
        sv_adapter::SvTimingShape::Bits { width } => lucid_sv::SignalShape::Bits { width },
        sv_adapter::SvTimingShape::Array { len, elem } => lucid_sv::SignalShape::Array {
            len,
            elem: Box::new(convert_sv_timing_shape(*elem)),
        },
        sv_adapter::SvTimingShape::Struct { fields } => lucid_sv::SignalShape::Struct {
            fields: fields
                .into_iter()
                .map(|field| lucid_sv::StructFieldShape {
                    name: field.name,
                    shape: convert_sv_timing_shape(field.shape),
                })
                .collect(),
        },
    }
}

fn convert_sv_cdc_endpoint(ep: sv_adapter::SvCdcEndpoint) -> lucid_sv::TimingEndpoint {
    match ep.kind {
        sv_adapter::SvCdcEndpointKind::Register => lucid_sv::TimingEndpoint::Register {
            sv_name: ep.name,
            indices: ep.indices,
        },
        sv_adapter::SvCdcEndpointKind::Port => lucid_sv::TimingEndpoint::Port {
            sv_name: ep.name,
            indices: ep.indices,
        },
        sv_adapter::SvCdcEndpointKind::Instance => lucid_sv::TimingEndpoint::Instance {
            sv_name: ep.name,
            indices: ep.indices,
        },
    }
}

fn convert_sv_cdc_constraint(
    constraint: sv_adapter::SvCdcConstraint,
) -> lucid_sv::ModuleTimingConstraint {
    match constraint {
        sv_adapter::SvCdcConstraint::AsyncReg { endpoint } => {
            lucid_sv::ModuleTimingConstraint::AsyncReg {
                endpoint: convert_sv_cdc_endpoint(endpoint),
            }
        }
        sv_adapter::SvCdcConstraint::CdcMaxDelay { from, to, max_ps } => {
            lucid_sv::ModuleTimingConstraint::CdcMaxDelay {
                from: convert_sv_cdc_endpoint(from),
                to: convert_sv_cdc_endpoint(to),
                max_ps,
            }
        }
        sv_adapter::SvCdcConstraint::FalsePath { from, to } => {
            lucid_sv::ModuleTimingConstraint::FalsePath {
                from: convert_sv_cdc_endpoint(from),
                to: convert_sv_cdc_endpoint(to),
            }
        }
        sv_adapter::SvCdcConstraint::FalsePathEndpoint { endpoint } => {
            lucid_sv::ModuleTimingConstraint::FalsePathEndpoint {
                endpoint: convert_sv_cdc_endpoint(endpoint),
            }
        }
    }
}
