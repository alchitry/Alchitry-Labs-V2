use std::{fs, path::Path};

use alchitry_boards::Board;

pub(super) fn vivado_script(
    board: Board,
    top: &str,
    source_directory: &Path,
    constraint_directory: &Path,
    xci_files: &[std::path::PathBuf],
) -> String {
    let project_directory = source_directory.parent().unwrap_or(source_directory);
    let mut script = format!(
        "create_project -force alchitry {} -part {}\nset_property target_language Verilog [current_project]\n",
        tcl(project_directory),
        board.fpga_part()
    );
    script.push_str(&format!(
        "set_property include_dirs [list {}] [current_fileset]\n",
        tcl(source_directory)
    ));
    let globals = source_directory.join("lucid_globals.sv");
    script.push_str(&format!(
        "if {{[file exists {}]}} {{ read_verilog -sv {} }}\n",
        tcl(&globals),
        tcl(&globals)
    ));
    script.push_str(&format!(
        "set source_files [concat [glob -nocomplain {}/*.v] [glob -nocomplain {}/*.sv]]\n",
        tcl(source_directory),
        tcl(source_directory)
    ));
    script.push_str(&format!(
        "foreach source $source_files {{ if {{$source ne {}}} {{ read_verilog -sv $source }} }}\n",
        tcl(&globals)
    ));
    for xci in xci_files {
        script.push_str(&format!("read_ip {}\n", tcl(xci)));
    }
    let xdc = constraint_directory.join("alchitry.xdc");
    script.push_str(&format!(
        "if {{[file exists {}]}} {{ read_xdc {} }}\n",
        tcl(&xdc),
        tcl(&xdc)
    ));
    for constraint in constraint_files(constraint_directory, &["xdc", "sdc"]) {
        if constraint != xdc {
            script.push_str(&format!("read_xdc {}\n", tcl(&constraint)));
        }
    }
    script.push_str(&format!(
        "synth_design -top {} -part {}\nopt_design\nplace_design\nroute_design\nreport_timing_summary -file {} -max_paths 10\nset_property BITSTREAM.CONFIG.SPI_BUSWIDTH {} [current_design]\nwrite_bitstream -bin_file -force {}\n",
        tcl_text(top),
        board.fpga_part(),
        tcl(&project_directory.join("timing_summary_routed.rpt")),
        board.spi_bus_width(),
        tcl(&project_directory.join("alchitry.bit"))
    ));
    script
}

pub(super) fn icecube_project(
    board: Board,
    top: &str,
    source_files: &[std::path::PathBuf],
    constraint_directory: &Path,
) -> String {
    let mut project = format!(
        "set_option -technology ICE40\nset_option -part {}\nset_option -package {}\nset_option -top_module {}\n",
        board.ice_device().unwrap_or("iCE40HX8K"),
        board.ice_package().unwrap_or("CB132"),
        top
    );
    for source in source_files.iter().rev() {
        if matches!(
            source.extension().and_then(|extension| extension.to_str()),
            Some("v" | "sv")
        ) {
            project.push_str(&format!("add_file -verilog {}\n", tcl(source)));
        }
    }
    let constraint_files = constraint_files(constraint_directory, &["pcf", "sdc"]);
    for extension in ["pcf", "sdc"] {
        let constraint = constraint_directory.join(format!("alchitry.{extension}"));
        if !constraint_files.contains(&constraint) {
            project.push_str(&format!(
                "if {{[file exists {}]}} {{ add_file -constraint {} }}\n",
                tcl(&constraint),
                tcl(&constraint)
            ));
        }
    }
    for constraint in constraint_files {
        if !constraint
            .file_name()
            .is_some_and(|name| name == "alchitry.pcf" || name == "alchitry.sdc")
        {
            project.push_str(&format!("add_file -constraint {}\n", tcl(&constraint)));
        }
    }
    project
}

pub(super) fn icecube_script(
    board: Board,
    top: &str,
    directory: &Path,
    constraint_directory: &Path,
) -> String {
    format!(
        "set_option -technology ICE40\nset_option -device {}\nset_option -package {}\nset_option -top_module {}\nset_option -project_file {}\nset_option -constraint_file {}\nrun_synthesis\nrun_placer\nrun_router\n",
        board.ice_device().unwrap_or("iCE40HX8K"),
        board.ice_package().unwrap_or("CB132"),
        top,
        tcl(&directory.join("alchitry_syn.prj")),
        tcl(&constraint_directory.join("alchitry.pcf")),
    )
}

fn tcl(path: &Path) -> String {
    tcl_text(&path.display().to_string())
}

fn tcl_text(value: &str) -> String {
    format!("{{{}}}", value.replace('\\', "\\\\").replace('}', "\\}"))
}

fn constraint_files(directory: &Path, extensions: &[&str]) -> Vec<std::path::PathBuf> {
    let mut files = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        extensions.contains(&extension.to_ascii_lowercase().as_str())
                    })
        })
        .collect::<Vec<_>>();
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use alchitry_boards::Board;

    use super::{icecube_project, icecube_script, vivado_script};

    #[test]
    fn vendor_scripts_include_the_selected_part_top_sources_and_constraints() {
        let sources = vec![PathBuf::from("/build/source/M_top.sv")];
        let xci = vec![PathBuf::from("/build/source/ip/clk.xci")];
        let vivado = vivado_script(
            Board::Au,
            "M_top",
            Path::new("/build/source"),
            Path::new("/build/constraint"),
            &xci,
        );
        assert!(vivado.contains("xc7a35tftg256-1"));
        assert!(vivado.contains("M_top"));
        assert!(vivado.contains("read_ip {/build/source/ip/clk.xci}"));
        assert!(vivado.contains("alchitry.xdc"));

        let pcf = icecube_project(Board::Cu, "M_top", &sources, Path::new("/build/constraint"));
        assert!(pcf.contains("iCE40HX8K"));
        assert!(pcf.contains("M_top"));
        assert!(pcf.contains("add_file -verilog {/build/source/M_top.sv}"));
        let tcl = icecube_script(
            Board::Cu,
            "M_top",
            Path::new("/build"),
            Path::new("/build/constraint"),
        );
        assert!(tcl.contains("alchitry_syn.prj"));
        assert!(tcl.contains("alchitry.pcf"));
    }

    #[test]
    fn vendor_scripts_include_native_constraint_files() {
        use std::{
            fs,
            time::{SystemTime, UNIX_EPOCH},
        };

        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!(
                "native-constraint-script-test-{}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        fs::create_dir_all(&directory).unwrap();
        let xdc = directory.join("user.xdc");
        let pcf = directory.join("user.pcf");
        fs::write(&xdc, "set_property PACKAGE_PIN A1 [get_ports clk]\n").unwrap();
        fs::write(&pcf, "set_io clk A1\n").unwrap();

        let vivado = vivado_script(
            Board::Au,
            "M_top",
            Path::new("/build/source"),
            &directory,
            &[],
        );
        let icecube = icecube_project(Board::Cu, "M_top", &[], &directory);

        assert!(vivado.contains("read_xdc {/"));
        assert!(vivado.contains("user.xdc"));
        assert!(icecube.contains("user.pcf"));
        fs::remove_dir_all(directory).unwrap();
    }
}
