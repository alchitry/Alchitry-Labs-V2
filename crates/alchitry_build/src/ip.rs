use std::{
    ffi::OsString,
    fs,
    path::{Component, Path, PathBuf},
    process::{Command, ExitStatus},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_library::mig_project;
use alchitry_toolchain::process;

use crate::{BuildError, resolve_vivado_executable};

const IP_CORE_START_MARKER: &str = "ALCHITRY_IP_CORE_START:";

pub fn ip_regeneration_script(board: Board, cores_dir: &Path, xci_files: &[PathBuf]) -> String {
    let project_directory = cores_dir.join("managed_ip_project");
    let project_file = project_directory.join("managed_ip_project.xpr");
    let mut script = format!(
        "if {{[file exists {}]}} {{\n    open_project {}\n    set_property PART {{{}}} [current_project]\n}} else {{\n    create_project -ip managed_ip_project {} -part {{{}}} -force\n}}\nset_property target_language Verilog [current_project]\n",
        tcl(&project_file),
        tcl(&project_file),
        board.fpga_part(),
        tcl(&project_directory),
        board.fpga_part(),
    );

    script.push_str(
        "foreach ip_file [get_files -quiet -all -filter {FILE_TYPE == IP}] {\n    if {![file exists $ip_file]} {\n        catch { remove_files $ip_file }\n    }\n}\nset target_xci_files [list]\n",
    );

    for xci in xci_files {
        let xci = tcl(xci);
        script.push_str(&format!(
            "if {{[llength [get_files -quiet -all [list {xci}]]] == 0}} {{\n    add_files -norecurse [list {xci}]\n}}\nlappend target_xci_files [file normalize {xci}]\n"
        ));
    }

    script.push_str(
        "set ip_cores [list]\nforeach ip [get_ips -quiet -all] {\n    if {[llength $target_xci_files] == 0 || [lsearch -exact $target_xci_files [file normalize [get_property IP_FILE $ip]]] >= 0} {\n        lappend ip_cores $ip\n    }\n}\nforeach ip $ip_cores {\n    set ip_name [get_property NAME $ip]\n    puts \"ALCHITRY_IP_CORE_START:$ip_name\"\n    flush stdout\n    if {[get_property IS_LOCKED $ip]} { upgrade_ip $ip }\n    reset_target all $ip\n    generate_target all $ip\n    set run_name [format \"%s_synth_1\" $ip_name]\n    if {[llength [get_runs -quiet $run_name]] == 0} { create_ip_run $ip }\n    reset_run $run_name\n    launch_runs $run_name\n    wait_on_run $run_name\n    if {![string equal [get_property PROGRESS [get_runs $run_name]] \"100%\"]} { error \"Out-of-context synthesis failed for $ip_name\" }\n}\nclose_project\n",
    );
    script
}

pub fn ip_project_file(cores_dir: &Path) -> PathBuf {
    cores_dir
        .join("managed_ip_project")
        .join("managed_ip_project.xpr")
}

pub fn create_ip_project_script(board: Board, cores_dir: &Path) -> String {
    create_ip_project_script_with_xci(board, cores_dir, &[])
}

fn create_ip_project_script_with_xci(
    board: Board,
    cores_dir: &Path,
    xci_files: &[PathBuf],
) -> String {
    let project_directory = cores_dir.join("managed_ip_project");
    let mut script = format!(
        "create_project managed_ip_project {} -part {{{}}} -ip -force\n",
        tcl(&project_directory),
        board.fpga_part(),
    );
    for xci in xci_files {
        script.push_str(&format!("add_files -norecurse [list {}]\n", tcl(xci)));
    }
    script.push_str("close_project\n");
    script
}

pub fn mig_core_script(board: Board, cores_dir: &Path) -> String {
    let xci_file = cores_dir.join("mig_7series_0").join("mig_7series_0.xci");
    let ip_user_files_directory = cores_dir.join("ip_user_files");
    let simulation_directory = cores_dir.join("ip_user_files").join("sim_scripts");
    let ip_static_directory = cores_dir.join("ip_user_files").join("ipstatic");
    let managed_directory = cores_dir.join("managed_ip_project");
    format!(
        "open_project {}\nset_property PART {{{}}} [current_project]\nset xci_file {}\nset existing_mig [get_files -quiet -all [list $xci_file]]\nif {{[llength $existing_mig] > 0}} {{\n    catch {{ remove_files $existing_mig }}\n}}\nset existing_mig_ip [get_ips -quiet -all mig_7series_0]\nif {{[llength $existing_mig_ip] > 0}} {{\n    catch {{ remove_files [get_files -quiet -of_objects $existing_mig_ip] }}\n}}\nset existing_mig_run [get_runs -quiet mig_7series_0_synth_1]\nif {{[llength $existing_mig_run] > 0}} {{\n    catch {{ delete_runs $existing_mig_run }}\n}}\ncreate_ip -name mig_7series -vendor xilinx.com -library ip -module_name mig_7series_0 -dir {}\nset_property -dict [list CONFIG.XML_INPUT_FILE {{../managed_ip_project/mig.prj}} CONFIG.RESET_BOARD_INTERFACE {{Custom}} CONFIG.MIG_DONT_TOUCH_PARAM {{Custom}} CONFIG.BOARD_MIG_PARAM {{Custom}}] [get_ips mig_7series_0]\ngenerate_target all [get_files [list $xci_file]]\ncatch {{ config_ip_cache -export [get_ips -all mig_7series_0] }}\nexport_ip_user_files -of_objects [get_files [list $xci_file]] -no_script -sync -force -quiet\ncreate_ip_run [get_files -of_objects [get_fileset sources_1] [list $xci_file]]\nlaunch_runs -jobs 16 mig_7series_0_synth_1\nwait_on_run mig_7series_0_synth_1\nif {{![string equal [get_property PROGRESS [get_runs mig_7series_0_synth_1]] \"100%\"]}} {{ error \"Out-of-context synthesis failed for mig_7series_0\" }}\nexport_simulation -of_objects [get_files [list $xci_file]] -directory {} -ip_user_files_dir {} -ipstatic_source_dir {} -lib_map_path [list {{modelsim={}/managed_ip_project.cache/compile_simlib/modelsim}} {{questa={}/managed_ip_project.cache/compile_simlib/questa}} {{ies={}/managed_ip_project.cache/compile_simlib/ies}} {{xcelium={}/managed_ip_project.cache/compile_simlib/xcelium}} {{vcs={}/managed_ip_project.cache/compile_simlib/vcs}} {{riviera={}/managed_ip_project.cache/compile_simlib/riviera}}] -use_ip_compiled_libs -force -quiet\nclose_project\n",
        tcl(&ip_project_file(cores_dir)),
        board.fpga_part(),
        tcl(&xci_file),
        tcl(cores_dir),
        tcl(&simulation_directory),
        tcl(&ip_user_files_directory),
        tcl(&ip_static_directory),
        tcl_path_contents(&managed_directory),
        tcl_path_contents(&managed_directory),
        tcl_path_contents(&managed_directory),
        tcl_path_contents(&managed_directory),
        tcl_path_contents(&managed_directory),
        tcl_path_contents(&managed_directory),
    )
}

pub fn render_initial_ip_script(template_script: &str, cores_dir: &Path) -> String {
    let core_dir = cores_dir
        .display()
        .to_string()
        .replace('\\', "/")
        .replace('}', "\\}");
    let core_dir_esc = core_dir.replace(' ', "\\ ");
    let mut script = template_script
        .replace("$CORE_DIR_ESC", &core_dir_esc)
        .replace("$CORE_DIR", &core_dir);
    if !script.trim_end().ends_with("close_project") {
        if !script.ends_with('\n') {
            script.push('\n');
        }
        script.push_str("close_project\n");
    }
    script
}

pub fn initialize_template_ip_cores(
    board: Board,
    cores_dir: &Path,
    requires_mig: bool,
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    mut output: impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    ensure_vivado_board(board)?;
    let cores_dir = absolute_path(cores_dir)?;
    let initial_script = cores_dir.join("initial.tcl");
    let has_initial_script = initial_script.is_file();
    if !has_initial_script && !requires_mig {
        return Err(BuildError::Unsupported(vec![
            "Project template does not define any initial IP cores.".to_owned(),
        ]));
    }

    let mut last_status = None;
    if has_initial_script {
        let vivado = resolve_vivado_executable(vivado_path)?;
        fs::create_dir_all(&cores_dir)?;
        ensure_valid_ip_project(board, &cores_dir, &vivado, cancelled, &mut output)?;
        let raw_script = fs::read_to_string(&initial_script)?;
        let run_script = cores_dir.join("run_initial.tcl");
        fs::write(
            &run_script,
            render_initial_ip_script(&raw_script, &cores_dir),
        )?;
        let status = run_vivado_script(
            &vivado,
            &run_script,
            &cores_dir,
            "Vivado initial IP generation",
            cancelled,
            &mut output,
        )?;
        let _ = fs::remove_file(&run_script);
        last_status = Some(status);
    }

    if requires_mig {
        last_status = Some(generate_mig_core(
            board,
            &cores_dir,
            vivado_path,
            cancelled,
            &mut output,
        )?);
    }

    Ok(last_status.expect("at least one initial IP step ran"))
}

pub fn open_ip_catalog(
    board: Board,
    cores_dir: &Path,
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    mut output: impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    ensure_vivado_board(board)?;
    let vivado = resolve_vivado_executable(vivado_path)?;
    let cores_dir = absolute_path(cores_dir)?;
    fs::create_dir_all(&cores_dir)?;
    ensure_valid_ip_project(board, &cores_dir, &vivado, cancelled, &mut output)?;
    let project_file = ip_project_file(&cores_dir);

    let mut command = Command::new(vivado);
    command
        .args(["-nojournal", "-nolog"])
        .arg(&project_file)
        .current_dir(&cores_dir);
    let status = process::run(&mut command, cancelled, &mut output)?;
    if !status.success() {
        return Err(BuildError::ToolFailed {
            tool: "Vivado IP Catalog".to_owned(),
            status,
        });
    }
    Ok(status)
}

pub fn generate_mig_core(
    board: Board,
    cores_dir: &Path,
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    mut output: impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    ensure_vivado_board(board)?;
    let mig_project = mig_project(board).ok_or_else(|| {
        BuildError::Unsupported(vec![format!("A MIG core is not available for {board}.")])
    })?;
    let vivado = resolve_vivado_executable(vivado_path)?;
    let cores_dir = absolute_path(cores_dir)?;
    fs::create_dir_all(&cores_dir)?;
    let managed_directory = cores_dir.join("managed_ip_project");
    let mig_dir = cores_dir.join("mig_7series_0");
    let backup_dir = cores_dir.join(".mig_7series_0_backup");
    let backed_up = if mig_dir.is_dir() {
        if backup_dir.exists() {
            fs::remove_dir_all(&backup_dir)?;
        }
        fs::rename(&mig_dir, &backup_dir)?;
        true
    } else {
        false
    };

    let result = (|| {
        // Validate/rebuild managed_ip_project after backing up mig_7series_0 so
        // open_project inside mig_ip.tcl does not fail with [IP_Flow 19-993] on
        // a stale reference to the moved mig_7series_0.xci.
        ensure_valid_ip_project(board, &cores_dir, &vivado, cancelled, &mut output)?;
        fs::create_dir_all(&managed_directory)?;
        fs::write(managed_directory.join("mig.prj"), mig_project)?;
        let script_path = cores_dir.join("mig_ip.tcl");
        fs::write(&script_path, mig_core_script(board, &cores_dir))?;
        run_vivado_script(
            &vivado,
            &script_path,
            &cores_dir,
            "Vivado MIG core generation",
            cancelled,
            &mut output,
        )
    })();

    match &result {
        Ok(_) => {
            if backed_up && backup_dir.exists() {
                let _ = fs::remove_dir_all(&backup_dir);
            }
        }
        Err(_) => {
            if mig_dir.is_dir() {
                let _ = fs::remove_dir_all(&mig_dir);
            }
            if backed_up && backup_dir.exists() {
                let _ = fs::rename(&backup_dir, &mig_dir);
            }
        }
    }
    result
}

fn ensure_valid_ip_project(
    board: Board,
    cores_dir: &Path,
    vivado: &Path,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<(), BuildError> {
    let project_file = ip_project_file(cores_dir);
    if project_file.is_file() && !xpr_references_missing_xci(&project_file) {
        return Ok(());
    }
    fs::create_dir_all(cores_dir)?;
    let existing_xci = existing_core_xci_files(cores_dir)?;
    let script_path = cores_dir.join("project.tcl");
    fs::write(
        &script_path,
        create_ip_project_script_with_xci(board, cores_dir, &existing_xci),
    )?;
    run_vivado_script(
        vivado,
        &script_path,
        cores_dir,
        "Vivado IP project",
        cancelled,
        output,
    )?;
    Ok(())
}

fn xpr_references_missing_xci(project_file: &Path) -> bool {
    let Ok(text) = fs::read_to_string(project_file) else {
        return true;
    };
    let Some(project_dir) = project_file.parent() else {
        return true;
    };
    for referenced in extract_xpr_xci_paths(&text) {
        let Some(resolved) = resolve_xpr_path(project_dir, &referenced) else {
            continue;
        };
        if !resolved.is_file() {
            return true;
        }
    }
    false
}

fn extract_xpr_xci_paths(xpr_text: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut rest = xpr_text;
    while let Some(pos) = rest.find("Path=\"") {
        rest = &rest[pos + "Path=\"".len()..];
        let Some(end) = rest.find('"') else {
            break;
        };
        let value = &rest[..end];
        if value.to_ascii_lowercase().ends_with(".xci") {
            paths.push(value.to_owned());
        }
        rest = &rest[end + 1..];
    }
    paths
}

fn resolve_xpr_path(project_dir: &Path, raw: &str) -> Option<PathBuf> {
    if let Some(rel) = raw
        .strip_prefix("$PPRDIR/")
        .or_else(|| raw.strip_prefix("$PPRDIR\\"))
    {
        return Some(project_dir.join(rel));
    }
    if let Some(rel) = raw
        .strip_prefix("$PSRCDIR/")
        .or_else(|| raw.strip_prefix("$PSRCDIR\\"))
    {
        return Some(project_dir.join("managed_ip_project.srcs").join(rel));
    }
    if raw.starts_with('$') {
        return None;
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(project_dir.join(path))
    }
}

fn existing_core_xci_files(cores_dir: &Path) -> Result<Vec<PathBuf>, BuildError> {
    let mut xci_files = Vec::new();
    let entries = match fs::read_dir(cores_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(xci_files),
        Err(error) => return Err(error.into()),
    };
    let mut directories = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.')
            || matches!(name.as_str(), "managed_ip_project" | "ip_user_files")
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        directories.push(entry.path());
    }
    directories.sort();
    for directory in directories {
        collect_xci_files(&directory, &mut xci_files)?;
    }
    xci_files.sort();
    Ok(xci_files)
}

fn collect_xci_files(directory: &Path, xci_files: &mut Vec<PathBuf>) -> Result<(), BuildError> {
    let mut entries = fs::read_dir(directory)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_xci_files(&path, xci_files)?;
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("xci"))
        {
            xci_files.push(path);
        }
    }
    Ok(())
}

fn ensure_vivado_board(board: Board) -> Result<(), BuildError> {
    if board.family() != FpgaFamily::Artix7 {
        return Err(BuildError::Unsupported(vec![
            "IP cores can only be opened or generated for Xilinx boards".to_owned(),
        ]));
    }
    Ok(())
}

fn run_vivado_script(
    vivado: &Path,
    script_path: &Path,
    working_directory: &Path,
    tool: &str,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    let mut command = Command::new(vivado);
    command
        .args(["-nojournal", "-nolog", "-mode", "batch", "-source"])
        .arg(script_path)
        .current_dir(working_directory);
    let status = process::run(&mut command, cancelled, output)?;
    if !status.success() {
        return Err(BuildError::ToolFailed {
            tool: tool.to_owned(),
            status,
        });
    }
    Ok(status)
}

pub fn regenerate_ip_cores(
    board: Board,
    cores_dir: &Path,
    xci_files: &[PathBuf],
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    output: impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    regenerate_ip_cores_with_progress(
        board,
        cores_dir,
        xci_files,
        vivado_path,
        cancelled,
        |_, _| {},
        output,
    )
}

fn report_ip_progress(
    current: usize,
    total: usize,
    last_reported: &mut usize,
    on_progress: &mut impl FnMut(usize, usize),
) {
    if total == 0 {
        return;
    }
    let clamped = current.clamp(1, total);
    if clamped != *last_reported {
        *last_reported = clamped;
        on_progress(clamped, total);
    }
}

pub fn regenerate_ip_cores_with_progress(
    board: Board,
    cores_dir: &Path,
    xci_files: &[PathBuf],
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    mut on_progress: impl FnMut(usize, usize),
    mut output: impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    if board.family() != FpgaFamily::Artix7 {
        return Err(BuildError::Unsupported(vec![
            "IP cores can only be regenerated for Xilinx boards".to_owned(),
        ]));
    }

    let cores_dir = absolute_path(cores_dir)?;
    let (regenerate_mig, other_xci_files) = partition_mig_xci_files(board, &cores_dir, xci_files)?;
    let total = if xci_files.is_empty() {
        existing_core_xci_files(&cores_dir)?.len()
    } else {
        usize::from(regenerate_mig) + other_xci_files.len()
    };
    let mut last_reported = 0usize;
    let mut completed_before_script = 0usize;
    let mut last_status = None;

    if regenerate_mig {
        report_ip_progress(
            completed_before_script + 1,
            total,
            &mut last_reported,
            &mut on_progress,
        );
        last_status = Some(generate_mig_core(
            board,
            &cores_dir,
            vivado_path,
            cancelled,
            &mut output,
        )?);
        completed_before_script += 1;
    }

    if !other_xci_files.is_empty() || !regenerate_mig {
        let vivado = resolve_vivado_executable(vivado_path)?;
        fs::create_dir_all(&cores_dir)?;
        report_ip_progress(
            completed_before_script + 1,
            total,
            &mut last_reported,
            &mut on_progress,
        );
        let mut started_in_script = 0usize;
        let mut filtered_output = |line: &str| {
            if let Some(core_name) = line.trim().strip_prefix(IP_CORE_START_MARKER) {
                started_in_script += 1;
                let current = completed_before_script + started_in_script;
                report_ip_progress(current, total, &mut last_reported, &mut on_progress);
                if total > 1 {
                    output(&format!(
                        "Regenerating IP core {core_name} ({}/{total})...",
                        current.clamp(1, total)
                    ));
                } else {
                    output(&format!("Regenerating IP core {core_name}..."));
                }
            } else {
                output(line);
            }
        };
        let status = if let Some(status) = try_regenerate_in_space_free_staging(
            board,
            &cores_dir,
            &other_xci_files,
            &vivado,
            cancelled,
            &mut filtered_output,
        )? {
            status
        } else {
            ensure_valid_ip_project(board, &cores_dir, &vivado, cancelled, &mut filtered_output)?;
            let script_path = cores_dir.join("regenerate_ip.tcl");
            fs::write(
                &script_path,
                ip_regeneration_script(board, &cores_dir, &other_xci_files),
            )?;

            run_vivado_script(
                &vivado,
                &script_path,
                &cores_dir,
                "Vivado IP regeneration",
                cancelled,
                &mut filtered_output,
            )?
        };
        last_status = Some(status);
    }

    Ok(last_status.expect("at least one regeneration step runs"))
}

struct TempStagingDir(PathBuf);

impl TempStagingDir {
    fn new(root: &Path, label: &str) -> std::io::Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!("alchitry-{label}-{}-{id}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempStagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn path_has_whitespace(path: &Path) -> bool {
    path.to_string_lossy().chars().any(char::is_whitespace)
}

fn space_free_temp_root() -> Option<PathBuf> {
    let temp = std::env::temp_dir();
    if !path_has_whitespace(&temp) {
        return Some(temp);
    }
    #[cfg(unix)]
    {
        let fallback = PathBuf::from("/tmp");
        if fallback.is_dir() && !path_has_whitespace(&fallback) {
            return Some(fallback);
        }
    }
    None
}

fn strip_cores_prefix(cores_dir: &Path, xci: &Path) -> Option<PathBuf> {
    if let Ok(rel) = xci.strip_prefix(cores_dir) {
        return Some(rel.to_path_buf());
    }
    let canonical_cores = cores_dir.canonicalize().ok()?;
    let canonical_xci = xci.canonicalize().ok()?;
    canonical_xci
        .strip_prefix(&canonical_cores)
        .ok()
        .map(Path::to_path_buf)
}

/// Vivado's internal `upgrade_ip` implementation splits `.xci` paths on
/// whitespace, causing `[Vivado 12-818]` / `[Vivado 12-3447]` failures when a
/// project path contains spaces. When `cores_dir` (or any target `.xci`) has
/// whitespace, stage the target IP core directories into a space-free temporary
/// directory, run regeneration there, and sync the updated core directories
/// back into `cores_dir`.
fn try_regenerate_in_space_free_staging(
    board: Board,
    cores_dir: &Path,
    xci_files: &[PathBuf],
    vivado: &Path,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<Option<ExitStatus>, BuildError> {
    if !path_has_whitespace(cores_dir) && !xci_files.iter().any(|path| path_has_whitespace(path)) {
        return Ok(None);
    }
    let Some(temp_root) = space_free_temp_root() else {
        return Ok(None);
    };
    let effective_xci = if xci_files.is_empty() {
        existing_core_xci_files(cores_dir)?
    } else {
        xci_files.to_vec()
    };
    if effective_xci.is_empty() {
        return Ok(None);
    }

    let mut core_dir_names: Vec<OsString> = Vec::new();
    let mut relative_xci_paths: Vec<PathBuf> = Vec::with_capacity(effective_xci.len());
    for xci in &effective_xci {
        let Some(rel) = strip_cores_prefix(cores_dir, xci) else {
            return Ok(None);
        };
        if path_has_whitespace(&rel) {
            return Ok(None);
        }
        let mut components = rel.components();
        let Some(Component::Normal(dir_name)) = components.next() else {
            return Ok(None);
        };
        if components.next().is_none() {
            // Loose `.xci` directly in `cores_dir`; fall back to in-place.
            return Ok(None);
        }
        let dir_os = dir_name.to_os_string();
        if !core_dir_names.contains(&dir_os) {
            core_dir_names.push(dir_os);
        }
        relative_xci_paths.push(rel);
    }

    let staging = TempStagingDir::new(&temp_root, "ip-regen")?;
    let stage_cores_dir = staging.path().join("cores");
    fs::create_dir_all(&stage_cores_dir)?;

    // Copy any loose data files (e.g., `.coe`) directly inside `cores_dir` so
    // relative references from an IP core continue to resolve during upgrade.
    for entry in fs::read_dir(cores_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("tcl"))
        {
            continue;
        }
        fs::copy(&path, stage_cores_dir.join(entry.file_name()))?;
    }

    for dir_name in &core_dir_names {
        let src_dir = cores_dir.join(dir_name);
        if src_dir.is_dir() {
            copy_dir_recursive(&src_dir, &stage_cores_dir.join(dir_name))?;
        }
    }

    let staged_xci_files: Vec<PathBuf> = relative_xci_paths
        .iter()
        .map(|rel| stage_cores_dir.join(rel))
        .collect();
    let script_path = stage_cores_dir.join("regenerate_ip.tcl");
    fs::write(
        &script_path,
        ip_regeneration_script(board, &stage_cores_dir, &staged_xci_files),
    )?;

    let status = run_vivado_script(
        vivado,
        &script_path,
        &stage_cores_dir,
        "Vivado IP regeneration",
        cancelled,
        output,
    )?;

    for dir_name in &core_dir_names {
        let staged_core_dir = stage_cores_dir.join(dir_name);
        if staged_core_dir.is_dir() {
            replace_dir_with_copy(&staged_core_dir, &cores_dir.join(dir_name))?;
        }
    }

    Ok(Some(status))
}

fn copy_dir_recursive(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let target = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else if file_type.is_file() || path.is_file() {
            fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

fn replace_dir_with_copy(source: &Path, destination: &Path) -> std::io::Result<()> {
    let parent = destination.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "destination directory has no parent",
        )
    })?;
    let name = destination
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "core".to_owned());
    let backup = parent.join(format!(".{name}_regen_backup"));
    let backed_up = if destination.exists() {
        if backup.exists() {
            fs::remove_dir_all(&backup)?;
        }
        fs::rename(destination, &backup)?;
        true
    } else {
        false
    };
    match copy_dir_recursive(source, destination) {
        Ok(()) => {
            if backed_up && backup.exists() {
                let _ = fs::remove_dir_all(&backup);
            }
            Ok(())
        }
        Err(error) => {
            if destination.exists() {
                let _ = fs::remove_dir_all(destination);
            }
            if backed_up && backup.exists() {
                let _ = fs::rename(&backup, destination);
            }
            Err(error)
        }
    }
}

fn partition_mig_xci_files(
    board: Board,
    cores_dir: &Path,
    xci_files: &[PathBuf],
) -> Result<(bool, Vec<PathBuf>), BuildError> {
    if mig_project(board).is_none() {
        return Ok((false, xci_files.to_vec()));
    }
    let expected_mig_xci =
        absolute_path(&cores_dir.join("mig_7series_0").join("mig_7series_0.xci"))?;
    let expected_canonical = expected_mig_xci.canonicalize().ok();
    let mut regenerate_mig = false;
    let mut other_xci_files = Vec::new();
    for xci in xci_files {
        let abs_xci = absolute_path(xci)?;
        let is_mig = abs_xci == expected_mig_xci
            || expected_canonical
                .as_ref()
                .is_some_and(|expected| abs_xci.canonicalize().ok().as_ref() == Some(expected));
        if is_mig {
            regenerate_mig = true;
        } else {
            other_xci_files.push(abs_xci);
        }
    }
    Ok((regenerate_mig, other_xci_files))
}

fn absolute_path(path: &Path) -> Result<PathBuf, BuildError> {
    if path.is_absolute() {
        Ok(path.to_owned())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn tcl(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    if raw.contains(['{', '}', '\\']) {
        let mut out = String::with_capacity(raw.len() + 2);
        out.push('"');
        for ch in raw.chars() {
            match ch {
                '\\' | '"' | '$' | '[' | ']' => {
                    out.push('\\');
                    out.push(ch);
                }
                _ => out.push(ch),
            }
        }
        out.push('"');
        out
    } else {
        format!("{{{raw}}}")
    }
}

fn tcl_path_contents(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .replace('}', "\\}")
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicBool, AtomicU64, Ordering},
    };

    use alchitry_boards::Board;

    use super::{
        create_ip_project_script, create_ip_project_script_with_xci, existing_core_xci_files,
        extract_xpr_xci_paths, generate_mig_core, initialize_template_ip_cores, ip_project_file,
        ip_regeneration_script, mig_core_script, open_ip_catalog, partition_mig_xci_files,
        regenerate_ip_cores, render_initial_ip_script, resolve_xpr_path,
        xpr_references_missing_xci,
    };
    use crate::BuildError;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("alchitry-ip-{label}-{}-{id}", std::process::id()));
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
    fn create_ip_project_script_and_project_file_use_board_part_and_managed_dir() {
        let cores_dir = Path::new("/project/cores");
        let create_script = create_ip_project_script(Board::AuV2T50, cores_dir);
        assert!(create_script.contains("create_project managed_ip_project"));
        assert!(create_script.contains("/project/cores/managed_ip_project"));
        assert!(create_script.contains("xc7a50tftg256-2"));
        assert!(create_script.contains("-ip"));
        assert_eq!(
            ip_project_file(cores_dir),
            Path::new("/project/cores/managed_ip_project/managed_ip_project.xpr")
        );
    }

    #[test]
    fn mig_core_script_includes_expected_paths_and_synth_run() {
        let cores_dir = Path::new("/project/cores");
        let script = mig_core_script(Board::AuV2T50, cores_dir);
        assert!(script.contains("xc7a50tftg256-2"));
        assert!(script.contains("create_ip -name mig_7series"));
        assert!(script.contains("CONFIG.XML_INPUT_FILE {../managed_ip_project/mig.prj}"));
        assert!(script.contains("/project/cores/mig_7series_0/mig_7series_0.xci"));
        assert!(script.contains("launch_runs -jobs 16 mig_7series_0_synth_1"));
        assert!(script.contains("wait_on_run mig_7series_0_synth_1"));
        assert!(
            script.contains("managed_ip_project/managed_ip_project.cache/compile_simlib/modelsim")
        );
        assert!(!script.contains("managed_ip_project/managed_ip_project/managed_ip_project.cache"));
    }

    #[test]
    fn mig_script_quotes_xci_file_as_single_tcl_list_item_for_paths_with_spaces() {
        let cores_dir = Path::new("/home/justin/alchitry/Hello RAM Test/cores");
        let script = mig_core_script(Board::AuV2T35, cores_dir);

        assert!(script.contains("set xci_file {/home/justin/alchitry/Hello RAM Test/cores/mig_7series_0/mig_7series_0.xci}"));
        assert!(script.contains("set existing_mig [get_files -quiet -all [list $xci_file]]"));
        assert!(script.contains("catch { remove_files $existing_mig }"));
        assert!(script.contains("generate_target all [get_files [list $xci_file]]"));
        assert!(script.contains(
            "export_ip_user_files -of_objects [get_files [list $xci_file]] -no_script -sync -force -quiet"
        ));
        assert!(script.contains(
            "create_ip_run [get_files -of_objects [get_fileset sources_1] [list $xci_file]]"
        ));
        assert!(script.contains("export_simulation -of_objects [get_files [list $xci_file]]"));
        assert!(!script.contains("[get_files $xci_file]"));
        assert!(!script.contains("[get_files -of_objects [get_fileset sources_1] $xci_file]"));
        assert!(script.contains(
            "{modelsim=/home/justin/alchitry/Hello RAM Test/cores/managed_ip_project/managed_ip_project.cache/compile_simlib/modelsim}"
        ));
    }

    #[test]
    fn regeneration_script_retargets_all_ip_and_creates_managed_project_if_missing() {
        let xci_files = vec![
            PathBuf::from("/project/ip/clk_wiz_0/clk_wiz_0.xci"),
            PathBuf::from("/project/ip/mig_7series_0/mig_7series_0.xci"),
        ];
        let script = ip_regeneration_script(Board::AuV2T50, Path::new("/project/ip"), &xci_files);

        assert!(script.contains("xc7a50tftg256-2"));
        assert!(
            script.contains("open_project {/project/ip/managed_ip_project/managed_ip_project.xpr}")
        );
        assert!(script.contains("create_project -ip managed_ip_project"));
        assert!(script.contains("clk_wiz_0.xci"));
        assert!(script.contains("mig_7series_0.xci"));
        assert!(script.contains("upgrade_ip $ip"));
        assert!(script.contains("reset_target all $ip"));
        assert!(script.contains("generate_target all $ip"));
        assert!(script.contains("create_ip_run $ip"));
        assert!(script.contains("launch_runs $run_name"));
        assert!(script.contains("wait_on_run $run_name"));
        assert!(script.contains("if {![file exists $ip_file]}"));
        assert!(script.contains("lappend target_xci_files [file normalize"));
        assert!(script.contains("close_project"));
    }

    #[test]
    fn regeneration_partitions_mig_core_for_board_specific_recreation() {
        let cores_dir = std::env::temp_dir().join("Hello RAM Test").join("cores");
        let mig_xci = cores_dir.join("mig_7series_0").join("mig_7series_0.xci");
        let clk_xci = cores_dir.join("clk_wiz_0").join("clk_wiz_0.xci");
        let (has_mig, others) = partition_mig_xci_files(
            Board::PtV2T100,
            &cores_dir,
            &[clk_xci.clone(), mig_xci.clone()],
        )
        .unwrap();
        assert!(has_mig);
        assert_eq!(others, vec![clk_xci]);

        let (has_mig_only, others_empty) =
            partition_mig_xci_files(Board::AuV2T50, &cores_dir, std::slice::from_ref(&mig_xci))
                .unwrap();
        assert!(has_mig_only);
        assert!(others_empty.is_empty());

        // Boards without MIG leave all XCI files untouched.
        let (cu_has_mig, cu_others) =
            partition_mig_xci_files(Board::Cu, &cores_dir, std::slice::from_ref(&mig_xci)).unwrap();
        assert!(!cu_has_mig);
        assert_eq!(cu_others, vec![mig_xci]);
    }

    #[test]
    fn xpr_references_missing_xci_detects_missing_and_present_targets() {
        let temp = TempDir::new("xpr-missing");
        let cores = temp.path().join("Hello RAM Test").join("cores");
        let managed = cores.join("managed_ip_project");
        fs::create_dir_all(cores.join("clk_wiz_0")).unwrap();
        fs::create_dir_all(&managed).unwrap();
        let clk_xci = cores.join("clk_wiz_0").join("clk_wiz_0.xci");
        fs::write(&clk_xci, "{}").unwrap();
        let xpr = managed.join("managed_ip_project.xpr");
        fs::write(
            &xpr,
            r#"<Project><FileSet><File Path="$PPRDIR/../clk_wiz_0/clk_wiz_0.xci"/><File Path="$PPRDIR/../mig_7series_0/mig_7series_0.xci"/></FileSet></Project>"#,
        )
        .unwrap();

        assert!(xpr_references_missing_xci(&xpr));

        fs::create_dir_all(cores.join("mig_7series_0")).unwrap();
        fs::write(cores.join("mig_7series_0").join("mig_7series_0.xci"), "{}").unwrap();
        assert!(!xpr_references_missing_xci(&xpr));
    }

    #[test]
    fn create_ip_project_script_with_xci_adds_only_provided_xci_files() {
        let cores = Path::new("/project/Hello RAM Test/cores");
        let clk_xci = cores.join("clk_wiz_0").join("clk_wiz_0.xci");
        let rebuild_script = create_ip_project_script_with_xci(
            Board::AuV2T50,
            cores,
            std::slice::from_ref(&clk_xci),
        );
        assert!(rebuild_script.contains("create_project managed_ip_project"));
        assert!(rebuild_script.contains("add_files -norecurse [list {"));
        assert!(rebuild_script.contains("clk_wiz_0.xci"));
        assert!(!rebuild_script.contains("mig_7series_0.xci"));
        assert!(rebuild_script.ends_with("close_project\n"));
    }

    #[test]
    fn extract_and_resolve_xpr_xci_paths_handle_variables_and_relative_paths() {
        let xml = r#"
            <File Path="$PPRDIR/../clk_wiz_0/clk_wiz_0.xci"/>
            <File Path="$PSRCDIR/sources_1/ip/fifo.XCI"/>
            <File Path="$OTHER/ignored.xci"/>
            <File Path="plain.v"/>
            <File Path="sub/local.xci"/>
        "#;
        let extracted = extract_xpr_xci_paths(xml);
        assert_eq!(
            extracted,
            [
                "$PPRDIR/../clk_wiz_0/clk_wiz_0.xci",
                "$PSRCDIR/sources_1/ip/fifo.XCI",
                "$OTHER/ignored.xci",
                "sub/local.xci",
            ]
        );

        let project_dir = Path::new("/proj/cores/managed_ip_project");
        assert_eq!(
            resolve_xpr_path(project_dir, "$PPRDIR/../clk/clk.xci"),
            Some(project_dir.join("../clk/clk.xci"))
        );
        assert_eq!(
            resolve_xpr_path(project_dir, "$PSRCDIR/ip/fifo.xci"),
            Some(project_dir.join("managed_ip_project.srcs/ip/fifo.xci"))
        );
        assert_eq!(resolve_xpr_path(project_dir, "$UNKNOWN/foo.xci"), None);
        assert_eq!(
            resolve_xpr_path(project_dir, "/abs/core.xci"),
            Some(PathBuf::from("/abs/core.xci"))
        );
        assert_eq!(
            resolve_xpr_path(project_dir, "rel/core.xci"),
            Some(project_dir.join("rel/core.xci"))
        );
    }

    #[test]
    fn existing_core_xci_files_collects_nested_xci_and_skips_managed_and_hidden_dirs() {
        let temp = TempDir::new("collect-xci");
        let missing = temp.path().join("nope");
        assert!(existing_core_xci_files(&missing).unwrap().is_empty());

        let cores = temp.path().join("cores");
        for rel in [
            "clk_wiz_0/clk_wiz_0.xci",
            "nested/sub/fifo.XCI",
            "nested/not_xci.v",
            ".hidden/skip.xci",
            "managed_ip_project/skip.xci",
            "ip_user_files/skip.xci",
        ] {
            let path = cores.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "{}").unwrap();
        }
        fs::write(cores.join("top_level.xci"), "{}").unwrap();

        let found = existing_core_xci_files(&cores).unwrap();
        assert_eq!(
            found,
            vec![
                cores.join("clk_wiz_0/clk_wiz_0.xci"),
                cores.join("nested/sub/fifo.XCI"),
            ]
        );
    }

    #[test]
    fn non_artix7_boards_and_empty_template_init_return_unsupported() {
        let temp = TempDir::new("unsupported");
        let cancel = AtomicBool::new(false);

        assert!(matches!(
            open_ip_catalog(Board::Cu, temp.path(), None, &cancel, |_| {}),
            Err(BuildError::Unsupported(_))
        ));
        assert!(matches!(
            generate_mig_core(Board::Cu, temp.path(), None, &cancel, |_| {}),
            Err(BuildError::Unsupported(_))
        ));
        assert!(matches!(
            regenerate_ip_cores(Board::Cu, temp.path(), &[], None, &cancel, |_| {}),
            Err(BuildError::Unsupported(_))
        ));
        assert!(matches!(
            initialize_template_ip_cores(Board::Cu, temp.path(), false, None, &cancel, |_| {}),
            Err(BuildError::Unsupported(_))
        ));
        assert!(matches!(
            initialize_template_ip_cores(Board::Au, temp.path(), false, None, &cancel, |_| {}),
            Err(BuildError::Unsupported(_))
        ));
    }

    #[test]
    fn initial_ip_script_substitutes_core_dir_escapes_braces_and_avoids_duplicate_close() {
        let cores = Path::new("/tmp/Hd GPU} Demo/cores");
        let raw = "open_project {$CORE_DIR/managed_ip_project/managed_ip_project.xpr}\ngenerate_target all [get_files {$CORE_DIR_ESC/clk_wiz_0/clk_wiz_0.xci}]";
        let rendered = render_initial_ip_script(raw, cores);
        assert!(rendered.contains(
            "open_project {/tmp/Hd GPU\\} Demo/cores/managed_ip_project/managed_ip_project.xpr}"
        ));
        assert!(rendered.contains(
            "generate_target all [get_files {/tmp/Hd\\ GPU\\}\\ Demo/cores/clk_wiz_0/clk_wiz_0.xci}]"
        ));
        assert!(rendered.ends_with("close_project\n"));

        let already_closed = "open_project {$CORE_DIR/a.xpr}\nclose_project\n";
        let rendered_closed = render_initial_ip_script(already_closed, Path::new("/tmp/cores"));
        assert_eq!(rendered_closed.matches("close_project").count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn regenerate_ip_cores_stages_into_space_free_dir_when_project_path_has_spaces() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new("space-regen");
        let cores = temp.path().join("Pt V2 Testing").join("cores");
        let clk_dir = cores.join("clk_wiz_0");
        let untouched_dir = cores.join("other_core");
        let managed_dir = cores.join("managed_ip_project");
        fs::create_dir_all(&clk_dir).unwrap();
        fs::create_dir_all(&untouched_dir).unwrap();
        fs::create_dir_all(&managed_dir).unwrap();

        let clk_xci = clk_dir.join("clk_wiz_0.xci");
        fs::write(&clk_xci, "old-xci").unwrap();
        fs::write(untouched_dir.join("keep.txt"), "untouched").unwrap();
        fs::write(managed_dir.join("mig.prj"), "mig-config").unwrap();

        let vivado_dir = temp.path().join("vivado_bin");
        fs::create_dir_all(&vivado_dir).unwrap();
        let mock_vivado = vivado_dir.join("vivado");
        let recorded_script = temp.path().join("recorded_script.tcl");
        fs::write(
            &mock_vivado,
            format!(
                "#!/bin/sh\nset -e\ncwd=\"$(pwd)\"\ncase \"$cwd\" in *\" \"*) echo \"space in cwd: $cwd\" >&2; exit 2;; esac\nscript=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-source\" ]; then shift; script=\"$1\"; fi\n  shift\ndone\ncase \"$script\" in *\" \"*) echo \"space in script: $script\" >&2; exit 3;; esac\ncp \"$script\" \"{}\"\nprintf 'upgraded-xci' > \"$cwd/clk_wiz_0/clk_wiz_0.xci\"\nprintf 'new-stub' > \"$cwd/clk_wiz_0/clk_wiz_0_stub.v\"\n",
                recorded_script.display()
            ),
        )
        .unwrap();
        let mut perms = fs::metadata(&mock_vivado).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock_vivado, perms).unwrap();

        let cancel = AtomicBool::new(false);
        let status = regenerate_ip_cores(
            Board::PtV2T200,
            &cores,
            std::slice::from_ref(&clk_xci),
            Some(&mock_vivado),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert!(status.success());

        let script_text = fs::read_to_string(&recorded_script).unwrap();
        assert!(
            !script_text.contains("Pt V2 Testing"),
            "staged Tcl script should not reference spaced path:\n{script_text}"
        );
        assert_eq!(fs::read_to_string(&clk_xci).unwrap(), "upgraded-xci");
        assert_eq!(
            fs::read_to_string(clk_dir.join("clk_wiz_0_stub.v")).unwrap(),
            "new-stub"
        );
        assert_eq!(
            fs::read_to_string(untouched_dir.join("keep.txt")).unwrap(),
            "untouched"
        );
        assert_eq!(
            fs::read_to_string(managed_dir.join("mig.prj")).unwrap(),
            "mig-config"
        );
    }

    #[cfg(unix)]
    #[test]
    fn generate_mig_core_rebuilds_managed_project_after_backing_up_existing_mig() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new("mig-regen-order");
        let cores = temp.path().join("cores");
        let mig_dir = cores.join("mig_7series_0");
        let clk_dir = cores.join("clk_wiz_0");
        let managed_dir = cores.join("managed_ip_project");
        fs::create_dir_all(&mig_dir).unwrap();
        fs::create_dir_all(&clk_dir).unwrap();
        fs::create_dir_all(&managed_dir).unwrap();

        fs::write(mig_dir.join("mig_7series_0.xci"), "old-mig").unwrap();
        fs::write(clk_dir.join("clk_wiz_0.xci"), "clk").unwrap();
        fs::write(
            managed_dir.join("managed_ip_project.xpr"),
            r#"<Project><FileSet><File Path="$PPRDIR/../mig_7series_0/mig_7series_0.xci"/><File Path="$PPRDIR/../clk_wiz_0/clk_wiz_0.xci"/></FileSet></Project>"#,
        )
        .unwrap();

        let mock_vivado = temp.path().join("vivado");
        let log_file = temp.path().join("invocations.log");
        fs::write(
            &mock_vivado,
            format!(
                "#!/bin/sh\nset -e\nscript=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-source\" ]; then shift; script=\"$1\"; fi\n  shift\ndone\nbase=\"$(basename \"$script\")\"\necho \"$base\" >> \"{}\"\nif [ \"$base\" = \"project.tcl\" ]; then\n  if grep -q \"mig_7series_0.xci\" \"$script\"; then echo \"project.tcl should not add missing mig\" >&2; exit 2; fi\n  grep -q \"clk_wiz_0.xci\" \"$script\"\n  printf '<Project/>' > \"{}/managed_ip_project.xpr\"\nelif [ \"$base\" = \"mig_ip.tcl\" ]; then\n  test -f \"{}/mig.prj\"\n  mkdir -p \"{}/mig_7series_0\"\n  printf 'new-mig' > \"{}/mig_7series_0/mig_7series_0.xci\"\nfi\n",
                log_file.display(),
                managed_dir.display(),
                managed_dir.display(),
                cores.display(),
                cores.display(),
            ),
        )
        .unwrap();
        let mut perms = fs::metadata(&mock_vivado).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock_vivado, perms).unwrap();

        let cancel = AtomicBool::new(false);
        let status =
            generate_mig_core(Board::PtV2T200, &cores, Some(&mock_vivado), &cancel, |_| {})
                .unwrap();
        assert!(status.success());

        let log = fs::read_to_string(&log_file).unwrap();
        let scripts: Vec<&str> = log.lines().collect();
        assert_eq!(scripts, vec!["project.tcl", "mig_ip.tcl"]);
        assert_eq!(
            fs::read_to_string(mig_dir.join("mig_7series_0.xci")).unwrap(),
            "new-mig"
        );
        assert!(!cores.join(".mig_7series_0_backup").exists());
    }

    #[cfg(unix)]
    #[test]
    fn regenerate_ip_cores_with_progress_reports_each_core_fraction() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new("ip-progress");
        let cores = temp.path().join("cores");
        let clk_xci = cores.join("clk_wiz_0").join("clk_wiz_0.xci");
        let fifo_xci = cores.join("fifo_0").join("fifo_0.xci");
        let mig_xci = cores.join("mig_7series_0").join("mig_7series_0.xci");
        for path in [&clk_xci, &fifo_xci, &mig_xci] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "{}").unwrap();
        }
        let managed_dir = cores.join("managed_ip_project");
        fs::create_dir_all(&managed_dir).unwrap();
        fs::write(managed_dir.join("managed_ip_project.xpr"), "<Project/>").unwrap();

        let mock_vivado = temp.path().join("vivado");
        fs::write(
            &mock_vivado,
            "#!/bin/sh\nset -e\nscript=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-source\" ]; then shift; script=\"$1\"; fi\n  shift\ndone\nif [ \"$(basename \"$script\")\" = \"regenerate_ip.tcl\" ]; then\n  echo \"# puts \\\"ALCHITRY_IP_CORE_START:$ip_name\\\"\"\n  echo \"ALCHITRY_IP_CORE_START:clk_wiz_0\"\n  echo \"ALCHITRY_IP_CORE_START:fifo_0\"\nfi\n",
        )
        .unwrap();
        let mut perms = fs::metadata(&mock_vivado).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock_vivado, perms).unwrap();

        let cancel = AtomicBool::new(false);
        let mut progress = Vec::new();
        let status = super::regenerate_ip_cores_with_progress(
            Board::PtV2T200,
            &cores,
            &[mig_xci, clk_xci, fifo_xci],
            Some(&mock_vivado),
            &cancel,
            |current, total| progress.push((current, total)),
            |_| {},
        )
        .unwrap();
        assert!(status.success());
        assert_eq!(progress, vec![(1, 3), (2, 3), (3, 3)]);
    }
}
