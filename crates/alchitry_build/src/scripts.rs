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
        "set source_files [concat [glob -nocomplain -directory {} *.v] [glob -nocomplain -directory {} *.sv]]\n",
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
    let build_directory = constraint_directory
        .parent()
        .unwrap_or(constraint_directory);
    let mut project = String::from("#project files\n");
    for source in source_files.iter().rev() {
        if matches!(
            source.extension().and_then(|extension| extension.to_str()),
            Some("v" | "sv")
        ) {
            project.push_str(&format!(
                "add_file -verilog -lib work {}\n",
                synplify_quote(&relative_or_full(source, build_directory))
            ));
        }
    }
    let constraint_files = constraint_files(constraint_directory, &["sdc"]);
    let alchitry_sdc = constraint_directory.join("alchitry.sdc");
    if alchitry_sdc.is_file() {
        project.push_str(&format!(
            "add_file -constraint -lib work {}\n",
            synplify_quote(&relative_or_full(&alchitry_sdc, build_directory))
        ));
    }
    for constraint in constraint_files {
        if constraint != alchitry_sdc {
            project.push_str(&format!(
                "add_file -constraint -lib work {}\n",
                synplify_quote(&relative_or_full(&constraint, build_directory))
            ));
        }
    }
    project.push_str(&format!(
        "#options\n\
         impl -add alchitry_imp -type fpga\n\
         set_option -vlog_std v2001\n\
         set_option -project_relative_includes 1\n\
         set_option -technology SBTiCE40\n\
         set_option -part {}\n\
         set_option -package {}\n\
         set_option -speed_grade\n\
         set_option -part_companion \"\"\n\
         set_option -frequency auto\n\
         set_option -write_verilog 0\n\
         set_option -write_vhdl 0\n\
         set_option -maxfan 10000\n\
         set_option -disable_io_insertion 0\n\
         set_option -pipe 1\n\
         set_option -retiming 0\n\
         set_option -update_models_cp 0\n\
         set_option -fixgatedclocks 2\n\
         set_option -fixgeneratedclocks 0\n\
         set_option -popfeed 0\n\
         set_option -constprop 0\n\
         set_option -createhierarchy 0\n\
         set_option -symbolic_fsm_compiler 1\n\
         set_option -compiler_compatible 0\n\
         set_option -resource_sharing 1\n\
         set_option -write_apr_constraint 1\n\
         set_option -top_module {top}\n\
         project -result_format \"edif\"\n\
         project -result_file ./alchitry_imp/{top}.edf\n\
         project -log_file ./alchitry_imp/{top}.srr\n\
         impl -active alchitry_imp\n\
         project -run synthesis -clean\n",
        board.ice_device().unwrap_or("iCE40HX8K"),
        board.ice_package().unwrap_or("CB132"),
    ));
    project
}

pub(super) fn icecube_script(
    board: Board,
    top: &str,
    directory: &Path,
    constraint_directory: &Path,
) -> String {
    let device = format!(
        "{}-{}",
        board.ice_device().unwrap_or("iCE40HX8K"),
        board.ice_package().unwrap_or("CB132")
    );
    let mut pcf_files = constraint_files(constraint_directory, &["pcf"]);
    let alchitry_pcf = constraint_directory.join("alchitry.pcf");
    if alchitry_pcf.is_file() && !pcf_files.contains(&alchitry_pcf) {
        pcf_files.insert(0, alchitry_pcf);
    }
    let pcf_args = pcf_files
        .iter()
        .map(|path| sanitize_path(&relative_or_full(path, directory)))
        .collect::<Vec<_>>()
        .join(" ");
    let tool_options = if pcf_args.is_empty() {
        String::new()
    } else {
        format!(":edifparser -y \\\"{pcf_args}\\\"")
    };
    format!(
        "set device {device}\n\
         set top_module {}\n\
         set proj_dir \".\"\n\
         set output_dir \"alchitry_imp\"\n\
         set edif_file {}\n\
         set tool_options \"{tool_options}\"\n\
         set sbt_root $::env(SBT_DIR)\n\
         append sbt_tcl $sbt_root \"/tcl/sbt_backend_synpl.tcl\"\n\
         source $sbt_tcl\n\
         if {{![run_sbt_backend_auto $device $top_module $proj_dir $output_dir $tool_options $edif_file]}} {{\n\
             error \"iCEcube2 backend flow failed\"\n\
         }}\n\
         exit\n",
        tcl_text(top),
        tcl_text(top),
    )
}

fn relative_or_full(path: &Path, base: &Path) -> std::path::PathBuf {
    path.strip_prefix(base)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| path.to_path_buf())
}

fn sanitize_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn synplify_quote(path: &Path) -> String {
    format!("\"{}\"", sanitize_path(path).replace('"', "\\\""))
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
        assert!(vivado.contains("glob -nocomplain -directory {/build/source} *.v"));
        assert!(vivado.contains("read_ip {/build/source/ip/clk.xci}"));
        assert!(vivado.contains("alchitry.xdc"));

        let prj = icecube_project(Board::Cu, "M_top", &sources, Path::new("/build/constraint"));
        assert!(prj.contains("iCE40HX8K"));
        assert!(prj.contains("M_top"));
        assert!(prj.contains("set_option -technology SBTiCE40"));
        assert!(prj.contains("add_file -verilog -lib work \"source/M_top.sv\""));
        assert!(prj.contains("project -result_file ./alchitry_imp/M_top.edf"));
        let tcl = icecube_script(
            Board::Cu,
            "M_top",
            Path::new("/build"),
            Path::new("/build/constraint"),
        );
        assert!(tcl.contains("sbt_backend_synpl.tcl"));
        assert!(tcl.contains("run_sbt_backend_auto"));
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
        let constraint_directory = directory.join("constraint");
        fs::create_dir_all(&constraint_directory).unwrap();
        let xdc = constraint_directory.join("user.xdc");
        let pcf = constraint_directory.join("user.pcf");
        let sdc = constraint_directory.join("user.sdc");
        fs::write(&xdc, "set_property PACKAGE_PIN A1 [get_ports clk]\n").unwrap();
        fs::write(&pcf, "set_io clk A1\n").unwrap();
        fs::write(&sdc, "create_clock -name clk -period 10 [get_ports clk]\n").unwrap();

        let vivado = vivado_script(
            Board::Au,
            "M_top",
            Path::new("/build/source"),
            &constraint_directory,
            &[],
        );
        let icecube_prj = icecube_project(Board::Cu, "M_top", &[], &constraint_directory);
        let icecube_tcl = icecube_script(Board::Cu, "M_top", &directory, &constraint_directory);

        assert!(vivado.contains("read_xdc {/"));
        assert!(vivado.contains("user.xdc"));
        assert!(icecube_prj.contains("constraint/user.sdc"));
        assert!(icecube_tcl.contains("constraint/user.pcf"));
        fs::remove_dir_all(directory).unwrap();
    }
}
