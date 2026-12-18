use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::atomic::AtomicBool,
};

use alchitry_boards::{Board, FpgaFamily};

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

    for xci in xci_files {
        let xci = tcl(xci);
        script.push_str(&format!(
            "if {{[llength [get_files -quiet -all [list {xci}]]] == 0}} {{\n    add_files -norecurse [list {xci}]\n}}\n"
        ));
    }

    script.push_str(
        "set ip_cores [get_ips -quiet -all]\nforeach ip $ip_cores {\n    if {[get_property IS_LOCKED $ip]} { upgrade_ip $ip }\n    reset_target all $ip\n    generate_target all $ip\n}\nforeach ip $ip_cores {\n    set ip_name [get_property NAME $ip]\n    set run_name [format \"%s_synth_1\" $ip_name]\n    if {[llength [get_runs -quiet $run_name]] == 0} { create_ip_run $ip }\n    reset_run $run_name\n    launch_runs $run_name\n    wait_on_run $run_name\n    if {![string equal [get_property PROGRESS [get_runs $run_name]] \"100%\"]} { error \"Out-of-context synthesis failed for $ip_name\" }\n}\nclose_project\n",
    );
    script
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
    format!(
        "{{{}}}",
        path.display()
            .to_string()
            .replace('\\', "\\\\")
            .replace('}', "\\}")
    )
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use alchitry_boards::Board;

    use super::ip_regeneration_script;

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
        assert!(script.contains("close_project"));
    }
}
