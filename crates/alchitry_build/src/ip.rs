use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::atomic::AtomicBool,
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_library::mig_project;

use crate::{BuildError, process, resolve_vivado_executable};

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
    let project_directory = cores_dir.join("managed_ip_project");
    format!(
        "create_project managed_ip_project {} -part {{{}}} -ip -force\nclose_project\n",
        tcl(&project_directory),
        board.fpga_part(),
    )
}

pub fn mig_core_script(board: Board, cores_dir: &Path) -> String {
    let xci_file = cores_dir.join("mig_7series_0").join("mig_7series_0.xci");
    let ip_user_files_directory = cores_dir.join("ip_user_files");
    let simulation_directory = cores_dir.join("ip_user_files").join("sim_scripts");
    let ip_static_directory = cores_dir.join("ip_user_files").join("ipstatic");
    let managed_directory = cores_dir.join("managed_ip_project");
    format!(
        "open_project {}\nset_property PART {{{}}} [current_project]\nset xci_file {}\nset existing_mig [get_files -quiet -all [list $xci_file]]\nif {{[llength $existing_mig] > 0}} {{\n    catch {{ remove_files $existing_mig }}\n}}\ncreate_ip -name mig_7series -vendor xilinx.com -library ip -module_name mig_7series_0 -dir {}\nset_property -dict [list CONFIG.XML_INPUT_FILE {{../managed_ip_project/mig.prj}} CONFIG.RESET_BOARD_INTERFACE {{Custom}} CONFIG.MIG_DONT_TOUCH_PARAM {{Custom}} CONFIG.BOARD_MIG_PARAM {{Custom}}] [get_ips mig_7series_0]\ngenerate_target all [get_files [list $xci_file]]\ncatch {{ config_ip_cache -export [get_ips -all mig_7series_0] }}\nexport_ip_user_files -of_objects [get_files [list $xci_file]] -no_script -sync -force -quiet\ncreate_ip_run [get_files -of_objects [get_fileset sources_1] [list $xci_file]]\nlaunch_runs -jobs 16 mig_7series_0_synth_1\nwait_on_run mig_7series_0_synth_1\nif {{![string equal [get_property PROGRESS [get_runs mig_7series_0_synth_1]] \"100%\"]}} {{ error \"Out-of-context synthesis failed for mig_7series_0\" }}\nexport_simulation -of_objects [get_files [list $xci_file]] -directory {} -ip_user_files_dir {} -ipstatic_source_dir {} -lib_map_path [list {{modelsim={}/managed_ip_project.cache/compile_simlib/modelsim}} {{questa={}/managed_ip_project.cache/compile_simlib/questa}} {{ies={}/managed_ip_project.cache/compile_simlib/ies}} {{xcelium={}/managed_ip_project.cache/compile_simlib/xcelium}} {{vcs={}/managed_ip_project.cache/compile_simlib/vcs}} {{riviera={}/managed_ip_project.cache/compile_simlib/riviera}}] -use_ip_compiled_libs -force -quiet\nclose_project\n",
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
    let project_file = ip_project_file(&cores_dir);
    if !project_file.is_file() {
        let script_path = cores_dir.join("project.tcl");
        fs::write(&script_path, create_ip_project_script(board, &cores_dir))?;
        run_vivado_script(
            &vivado,
            &script_path,
            &cores_dir,
            "Vivado IP project",
            cancelled,
            &mut output,
        )?;
    }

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
    let managed_directory = cores_dir.join("managed_ip_project");
    fs::create_dir_all(&managed_directory)?;
    fs::write(managed_directory.join("mig.prj"), mig_project)?;
    let project_file = ip_project_file(&cores_dir);
    if !project_file.is_file() {
        fs::create_dir_all(&cores_dir)?;
        let create_script = cores_dir.join("project.tcl");
        fs::write(&create_script, create_ip_project_script(board, &cores_dir))?;
        run_vivado_script(
            &vivado,
            &create_script,
            &cores_dir,
            "Vivado IP project",
            cancelled,
            &mut output,
        )?;
    }

    let mig_dir = cores_dir.join("mig_7series_0");
    let mig_dir_existed = mig_dir.exists();
    let script_path = cores_dir.join("mig_ip.tcl");
    fs::write(&script_path, mig_core_script(board, &cores_dir))?;
    let result = run_vivado_script(
        &vivado,
        &script_path,
        &cores_dir,
        "Vivado MIG core generation",
        cancelled,
        &mut output,
    );
    if result.is_err() && !mig_dir_existed && mig_dir.is_dir() {
        let _ = fs::remove_dir_all(&mig_dir);
    }
    result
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

    let vivado = resolve_vivado_executable(vivado_path)?;
    let cores_dir = absolute_path(cores_dir)?;
    fs::create_dir_all(&cores_dir)?;
    let script_path = cores_dir.join("regenerate_ip.tcl");
    fs::write(
        &script_path,
        ip_regeneration_script(board, &cores_dir, xci_files),
    )?;

    let mut command = Command::new(&vivado);
    command
        .args(["-nojournal", "-nolog", "-mode", "batch", "-source"])
        .arg(&script_path)
        .current_dir(&cores_dir);
    let status = process::run(&mut command, cancelled, &mut output)?;
    if !status.success() {
        return Err(BuildError::ToolFailed {
            tool: "Vivado IP regeneration".to_owned(),
            status,
        });
    }
    Ok(status)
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
    path.display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('}', "\\}")
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use alchitry_boards::Board;

    use super::{
        create_ip_project_script, ip_project_file, ip_regeneration_script, mig_core_script,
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
}
