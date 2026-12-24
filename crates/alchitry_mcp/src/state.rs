use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

use alchitry_boards::Board;
use alchitry_build::{TimingSummary, UtilizationSummary};
use alchitry_library::ComponentLibrary;
use alchitry_project::{ProjectInfo, Workspace};
use alchitry_python::TyChecker;
use alchitry_sim::{InteractiveSim, TestKind, TestReport};
use alchitry_waveform::{
    LoadedWaveform, PortShape, ScopeStyle, WaveformLoadOptions, load_waveform,
};
use lucid_sv::NameMap;

const MAX_BUILD_LOG_LINES: usize = 5_000;
const MAX_CACHED_WAVEFORMS: usize = 8;

#[derive(Clone, Debug, Default)]
pub struct McpConfig {
    pub default_project: Option<PathBuf>,
    pub component_paths: Vec<PathBuf>,
    pub allow_hardware: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildPhase {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl BuildPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug)]
pub struct BuildJobSnapshot {
    pub id: String,
    pub project_path: PathBuf,
    pub board: Board,
    pub build_dir: PathBuf,
    pub phase: BuildPhase,
    pub logs: Vec<String>,
    pub dropped_log_lines: usize,
    pub bitstream: Option<PathBuf>,
    pub timing: Option<TimingSummary>,
    pub utilization: Option<UtilizationSummary>,
    pub error: Option<String>,
}

impl BuildJobSnapshot {
    pub fn push_log(&mut self, line: String) {
        if self.logs.len() >= MAX_BUILD_LOG_LINES {
            self.logs.remove(0);
            self.dropped_log_lines += 1;
        }
        self.logs.push(line);
    }
}

pub struct BuildJob {
    pub cancelled: Arc<AtomicBool>,
    pub state: Arc<Mutex<BuildJobSnapshot>>,
}

#[derive(Clone, Debug)]
pub struct TraceMetadata {
    pub kind: TestKind,
    pub target_module: Option<String>,
    pub ports: Vec<PortShape>,
    pub name_map_path: Option<PathBuf>,
    pub sim_time_ps: u64,
}

impl TraceMetadata {
    pub fn from_report(report: &TestReport) -> Self {
        Self {
            kind: report.kind,
            target_module: report.target_module.clone(),
            ports: report.ports.clone(),
            name_map_path: report.name_map.clone(),
            sim_time_ps: report.sim_time_ps,
        }
    }
}

struct CachedWaveform {
    modified: Option<SystemTime>,
    waveform: Arc<LoadedWaveform>,
    last_used: u64,
}

pub struct InteractiveSimSession {
    pub project_path: PathBuf,
    pub sim: InteractiveSim,
}

pub struct ServerState {
    pub config: McpConfig,
    workspace: Workspace,
    loaded_project: Option<PathBuf>,
    last_project_info: Option<ProjectInfo>,
    builds: HashMap<String, BuildJob>,
    trace_metadata: HashMap<PathBuf, TraceMetadata>,
    waveforms: HashMap<PathBuf, CachedWaveform>,
    interactive_sims: HashMap<String, InteractiveSimSession>,
    next_id: u64,
    waveform_tick: u64,
}

impl ServerState {
    pub fn new(config: McpConfig) -> Self {
        let mut workspace = Workspace::new();
        if let Some(checker) = TyChecker::from_environment() {
            workspace.set_python_checker(checker);
        }
        Self {
            config,
            workspace,
            loaded_project: None,
            last_project_info: None,
            builds: HashMap::new(),
            trace_metadata: HashMap::new(),
            waveforms: HashMap::new(),
            interactive_sims: HashMap::new(),
            next_id: 1,
            waveform_tick: 0,
        }
    }

    pub fn next_handle(&mut self, prefix: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        format!("{prefix}-{id}")
    }

    pub fn component_library(&self, extra_paths: &[PathBuf]) -> ComponentLibrary {
        let mut paths = self.config.component_paths.clone();
        for path in extra_paths {
            if !paths.contains(path) {
                paths.push(path.clone());
            }
        }
        ComponentLibrary::new(paths)
    }

    pub fn resolve_project_path(&self, requested: Option<&str>) -> Result<PathBuf, String> {
        if let Some(raw) = requested {
            let path = PathBuf::from(raw);
            return resolve_alp_target(&path);
        }
        if let Some(default_project) = &self.config.default_project {
            return resolve_alp_target(default_project);
        }
        if let Some(loaded) = &self.loaded_project
            && loaded.is_file()
        {
            return Ok(loaded.clone());
        }
        let cwd = std::env::current_dir()
            .map_err(|error| format!("failed to read current working directory: {error}"))?;
        find_single_alp_in_dir(&cwd)?.ok_or_else(|| {
            "no .alp project specified and none found in current directory; pass `project` path or start `alchitry mcp --project <file.alp>`".to_owned()
        })
    }

    pub fn load_project(
        &mut self,
        project_path: &Path,
        extra_components: &[PathBuf],
    ) -> Result<ProjectInfo, String> {
        let resolved = resolve_alp_target(project_path)?;
        let canonical = canonical_or_clone(&resolved);
        let text = fs::read_to_string(&canonical)
            .map_err(|error| format!("failed to read {}: {error}", canonical.display()))?;
        let library = self.component_library(extra_components);
        if self.loaded_project.as_deref() != Some(canonical.as_path()) {
            self.workspace = Workspace::new();
            if let Some(checker) = TyChecker::from_environment() {
                self.workspace.set_python_checker(checker);
            }
        }
        let info = self.workspace.load_project(&canonical, text, &library);
        self.loaded_project = Some(canonical);
        self.last_project_info = Some(info.clone());
        Ok(info)
    }

    pub fn workspace_mut(&mut self) -> &mut Workspace {
        &mut self.workspace
    }

    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    pub fn register_build(&mut self, id: String, job: BuildJob) {
        self.builds.insert(id, job);
    }

    pub fn build(&self, id: &str) -> Option<&BuildJob> {
        self.builds.get(id)
    }

    pub fn build_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.builds.keys().cloned().collect();
        ids.sort();
        ids
    }

    pub fn record_trace_metadata(&mut self, report: &TestReport) {
        if let Some(waveform) = &report.waveform {
            let key = canonical_or_clone(waveform);
            self.trace_metadata
                .insert(key.clone(), TraceMetadata::from_report(report));
            // Invalidate any previously cached trace for this path.
            self.waveforms.remove(&key);
        }
    }

    pub fn load_waveform_cached(
        &mut self,
        trace_path: &Path,
        target_module_override: Option<&str>,
        name_map_override: Option<&Path>,
    ) -> Result<Arc<LoadedWaveform>, String> {
        let canonical = canonical_or_clone(trace_path);
        let modified = fs::metadata(&canonical)
            .ok()
            .and_then(|m| m.modified().ok());

        let has_override = target_module_override.is_some() || name_map_override.is_some();
        if !has_override
            && let Some(cached) = self.waveforms.get_mut(&canonical)
            && cached.modified == modified
        {
            self.waveform_tick += 1;
            cached.last_used = self.waveform_tick;
            return Ok(cached.waveform.clone());
        }

        let meta = self.trace_metadata.get(&canonical).cloned();
        let style = match meta.as_ref().map(|m| m.kind) {
            Some(TestKind::SystemVerilog) => ScopeStyle::Testbench,
            _ => ScopeStyle::Dut,
        };
        let target_module = target_module_override
            .map(str::to_owned)
            .or_else(|| meta.as_ref().and_then(|m| m.target_module.clone()));

        let name_map_path = name_map_override
            .map(Path::to_path_buf)
            .or_else(|| meta.as_ref().and_then(|m| m.name_map_path.clone()))
            .or_else(|| auto_discover_name_map(&canonical));

        let loaded_name_map: Option<NameMap> = name_map_path
            .as_deref()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok());

        let ports: Vec<PortShape> = meta.as_ref().map(|m| m.ports.clone()).unwrap_or_default();
        let sim_time_ps_hint = meta.as_ref().map_or(0, |m| m.sim_time_ps);

        let options = WaveformLoadOptions {
            style,
            target_module: target_module.as_deref(),
            ports: &ports,
            name_map: loaded_name_map.as_ref(),
            sim_time_ps_hint,
        };
        let waveform = Arc::new(load_waveform(&canonical, &options)?);

        if !has_override {
            if self.waveforms.len() >= MAX_CACHED_WAVEFORMS
                && let Some(oldest_key) = self
                    .waveforms
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(key, _)| key.clone())
            {
                self.waveforms.remove(&oldest_key);
            }
            self.waveform_tick += 1;
            self.waveforms.insert(
                canonical,
                CachedWaveform {
                    modified,
                    waveform: waveform.clone(),
                    last_used: self.waveform_tick,
                },
            );
        }

        Ok(waveform)
    }

    pub fn insert_interactive_sim(&mut self, id: String, session: InteractiveSimSession) {
        self.interactive_sims.insert(id, session);
    }

    pub fn interactive_sim(&self, id: &str) -> Option<&InteractiveSimSession> {
        self.interactive_sims.get(id)
    }

    pub fn remove_interactive_sim(&mut self, id: &str) -> Option<InteractiveSimSession> {
        self.interactive_sims.remove(id)
    }

    pub fn interactive_sim_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.interactive_sims.keys().cloned().collect();
        ids.sort();
        ids
    }
}

impl Drop for ServerState {
    fn drop(&mut self) {
        for job in self.builds.values() {
            job.cancelled.store(true, Ordering::SeqCst);
        }
        self.interactive_sims.clear();
    }
}

pub fn canonical_or_clone(path: &Path) -> PathBuf {
    alchitry_toolchain::canonicalize_path(path).unwrap_or_else(|_| path.to_path_buf())
}

pub fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|actual| actual.eq_ignore_ascii_case(extension))
}

fn resolve_alp_target(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        if has_extension(path, "alp") {
            return Ok(path.to_path_buf());
        }
        return Err(format!(
            "expected a .alp project file or directory containing one, got {}",
            path.display()
        ));
    }
    if path.is_dir() {
        return find_single_alp_in_dir(path)?
            .ok_or_else(|| format!("no .alp project file found inside {}", path.display()));
    }
    Err(format!("project path does not exist: {}", path.display()))
}

fn find_single_alp_in_dir(dir: &Path) -> Result<Option<PathBuf>, String> {
    let entries =
        fs::read_dir(dir).map_err(|error| format!("failed to list {}: {error}", dir.display()))?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && has_extension(&path, "alp") {
            found.push(path);
        }
    }
    found.sort();
    match found.as_slice() {
        [] => Ok(None),
        [only] => Ok(Some(only.clone())),
        many => {
            let list = many
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "multiple .alp projects found in {}; specify `project` explicitly: {list}",
                dir.display()
            ))
        }
    }
}

fn auto_discover_name_map(trace_path: &Path) -> Option<PathBuf> {
    let mut cursor = trace_path.parent();
    for _ in 0..4 {
        let dir = cursor?;
        for candidate in [
            dir.join("name_map.json"),
            dir.join("staged").join("name_map.json"),
            dir.join("source").join("name_map.json"),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        cursor = dir.parent();
    }
    None
}

pub fn parse_board_arg(name: &str) -> Result<Board, String> {
    Board::from_name(name).ok_or_else(|| {
        let valid = alchitry_boards::BOARDS
            .iter()
            .map(|b| b.name())
            .collect::<Vec<_>>()
            .join(", ");
        format!("unknown board '{name}'; expected one of: {valid}")
    })
}
