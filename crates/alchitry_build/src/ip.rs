use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::atomic::AtomicBool,
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_library::mig_project;
use alchitry_toolchain::process;

use crate::{BuildError, resolve_vivado_executable};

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
        "set ip_cores [list]\nforeach ip [get_ips -quiet -all] {\n    if {[llength $target_xci_files] == 0 || [lsearch -exact $target_xci_files [file normalize [get_property IP_FILE $ip]]] >= 0} {\n        lappend ip_cores $ip\n    }\n}\nforeach ip $ip_cores {\n    if {[get_property IS_LOCKED $ip]} { upgrade_ip $ip }\n    reset_target all $ip\n    generate_target all $ip\n}\nforeach ip $ip_cores {\n    set ip_name [get_property NAME $ip]\n    set run_name [format \"%s_synth_1\" $ip_name]\n    if {[llength [get_runs -quiet $run_name]] == 0} { create_ip_run $ip }\n    reset_run $run_name\n    launch_runs $run_name\n    wait_on_run $run_name\n    if {![string equal [get_property PROGRESS [get_runs $run_name]] \"100%\"]} { error \"Out-of-context synthesis failed for $ip_name\" }\n}\nclose_project\n",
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
    mut output: impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    if board.family() != FpgaFamily::Artix7 {
        return Err(BuildError::Unsupported(vec![
            "IP cores can only be regenerated for Xilinx boards".to_owned(),
        ]));
    }

    let cores_dir = absolute_path(cores_dir)?;
    let (regenerate_mig, other_xci_files) = partition_mig_xci_files(board, &cores_dir, xci_files)?;
    let mut last_status = None;

    if regenerate_mig {
        last_status = Some(generate_mig_core(
            board,
            &cores_dir,
            vivado_path,
            cancelled,
            &mut output,
        )?);
    }

    if !other_xci_files.is_empty() || !regenerate_mig {
        let vivado = resolve_vivado_executable(vivado_path)?;
        fs::create_dir_all(&cores_dir)?;
        ensure_valid_ip_project(board, &cores_dir, &vivado, cancelled, &mut output)?;
        let script_path = cores_dir.join("regenerate_ip.tcl");
        fs::write(
            &script_path,
            ip_regeneration_script(board, &cores_dir, &other_xci_files),
        )?;

        let status = run_vivado_script(
            &vivado,
            &script_path,
            &cores_dir,
            "Vivado IP regeneration",
            cancelled,
            &mut output,
        )?;
        last_status = Some(status);
    }

    Ok(last_status.expect("at least one regeneration step runs"))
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
    format!("{{{}}}", tcl_path_contents(path))
}

fn tcl_path_contents(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .replace('}', "\\}")
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use alchitry_boards::Board;

    use super::{
        create_ip_project_script, create_ip_project_script_with_xci, ip_project_file,
        ip_regeneration_script, mig_core_script, partition_mig_xci_files, render_initial_ip_script,
        xpr_references_missing_xci,
    };

    #[test]
    fn managed_ip_project_creation_and_mig_scripts_include_expected_paths_and_runs() {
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
            partition_mig_xci_files(Board::AuV2T50, &cores_dir, &[mig_xci]).unwrap();
        assert!(has_mig_only);
        assert!(others_empty.is_empty());
    }

    #[test]
    fn xpr_missing_xci_detection_triggers_clean_project_rebuild() {
        let dir = std::env::temp_dir().join(format!(
            "alchitry-xpr-missing-xci-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cores = dir.join("Hello RAM Test").join("cores");
        let managed = cores.join("managed_ip_project");
        std::fs::create_dir_all(cores.join("clk_wiz_0")).unwrap();
        std::fs::create_dir_all(&managed).unwrap();
        let clk_xci = cores.join("clk_wiz_0").join("clk_wiz_0.xci");
        std::fs::write(&clk_xci, "{}").unwrap();
        let xpr = managed.join("managed_ip_project.xpr");
        std::fs::write(
            &xpr,
            r#"<Project><FileSet><File Path="$PPRDIR/../clk_wiz_0/clk_wiz_0.xci"/><File Path="$PPRDIR/../mig_7series_0/mig_7series_0.xci"/></FileSet></Project>"#,
        )
        .unwrap();

        assert!(xpr_references_missing_xci(&xpr));

        let rebuild_script = create_ip_project_script_with_xci(
            Board::AuV2T50,
            &cores,
            std::slice::from_ref(&clk_xci),
        );
        assert!(rebuild_script.contains("create_project managed_ip_project"));
        assert!(rebuild_script.contains("add_files -norecurse [list {"));
        assert!(rebuild_script.contains("clk_wiz_0.xci"));
        assert!(!rebuild_script.contains("mig_7series_0.xci"));

        std::fs::create_dir_all(cores.join("mig_7series_0")).unwrap();
        std::fs::write(cores.join("mig_7series_0").join("mig_7series_0.xci"), "{}").unwrap();
        assert!(!xpr_references_missing_xci(&xpr));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn initial_ip_script_substitutes_core_dir_and_escaped_spaces_and_closes_project() {
        let cores = Path::new("/tmp/Hd GPU Demo/cores");
        let raw = "open_project {$CORE_DIR/managed_ip_project/managed_ip_project.xpr}\ngenerate_target all [get_files {$CORE_DIR_ESC/clk_wiz_0/clk_wiz_0.xci}]";
        let rendered = render_initial_ip_script(raw, cores);
        assert!(rendered.contains(
            "open_project {/tmp/Hd GPU Demo/cores/managed_ip_project/managed_ip_project.xpr}"
        ));
        assert!(rendered.contains(
            "generate_target all [get_files {/tmp/Hd\\ GPU\\ Demo/cores/clk_wiz_0/clk_wiz_0.xci}]"
        ));
        assert!(rendered.ends_with("close_project\n"));
    }
}
