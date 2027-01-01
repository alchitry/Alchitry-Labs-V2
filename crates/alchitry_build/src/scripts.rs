use std::{fs, path::Path};

use alchitry_boards::Board;

/// Upgrades locked IP (e.g. created with another Vivado version), regenerates
/// any missing/stale output products and synthesizes each core out-of-context
/// so its checkpoint is linked into the design by `synth_design`.
const IP_CORE_FLOW: &str = "\
foreach ip [get_ips -quiet] { if {[get_property IS_LOCKED $ip]} { upgrade_ip $ip } }
set ip_cores [get_ips -quiet]
if {[llength $ip_cores] > 0} {
    generate_target all $ip_cores
    synth_ip $ip_cores
}
";

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct VivadoScriptOptions {
    pub(super) jobs: Option<usize>,
    pub(super) strategy: crate::BuildTimingStrategy,
    pub(super) always_save_checkpoint: bool,
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn vivado_script(
    board: Board,
    top: &str,
    source_directory: &Path,
    source_files: &[std::path::PathBuf],
    include_dirs: &[std::path::PathBuf],
    defines: &[(String, String)],
    constraint_directory: &Path,
    xci_files: &[std::path::PathBuf],
    jobs: Option<usize>,
) -> String {
    vivado_script_with_options(
        board,
        top,
        source_directory,
        source_files,
        include_dirs,
        defines,
        constraint_directory,
        xci_files,
        VivadoScriptOptions {
            jobs,
            ..VivadoScriptOptions::default()
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn vivado_script_with_options(
    board: Board,
    top: &str,
    source_directory: &Path,
    source_files: &[std::path::PathBuf],
    include_dirs: &[std::path::PathBuf],
    defines: &[(String, String)],
    constraint_directory: &Path,
    xci_files: &[std::path::PathBuf],
    options: VivadoScriptOptions,
) -> String {
    let project_directory = source_directory.parent().unwrap_or(source_directory);
    // Non-project (in-memory) flow: IP cores must be generated and synthesized
    // out-of-context with `synth_ip` before `synth_design` can link them.
    let mut script = String::new();
    if let Some(jobs) = options.jobs.filter(|&jobs| jobs > 0) {
        script.push_str(&format!("set_param general.maxThreads {jobs}\n"));
    }
    script.push_str(&format!(
        "create_project -in_memory -part {}\nset_property target_language Verilog [current_project]\n",
        board.fpga_part()
    ));

    let hdl_sources: Vec<std::path::PathBuf> = source_files
        .iter()
        .filter(|path| is_hdl_source(path))
        .cloned()
        .collect();
    let ordered_sources = sv_adapter::order_sv_source_paths(&hdl_sources);
    for source in &ordered_sources {
        let use_sv = should_read_as_systemverilog(source, source_directory, include_dirs);
        if use_sv {
            script.push_str(&format!("read_verilog -sv {}\n", tcl_list(source)));
        } else {
            script.push_str(&format!("read_verilog {}\n", tcl_list(source)));
        }
    }

    if !xci_files.is_empty() {
        for xci in xci_files {
            script.push_str(&format!("read_ip {}\n", tcl_list(xci)));
        }
        script.push_str(IP_CORE_FLOW);
    }
    let xdc = constraint_directory.join("alchitry.xdc");
    script.push_str(&format!(
        "if {{[file exists {}]}} {{ read_xdc {} }}\n",
        tcl(&xdc),
        tcl_list(&xdc)
    ));
    for constraint in constraint_files(constraint_directory, &["xdc", "sdc"]) {
        if constraint == xdc {
            continue;
        }
        if let Some(ref_module) = crate::cdc_constraints::vivado_ref_module_name(&constraint) {
            if ref_module == top {
                script.push_str(&format!("read_xdc {}\n", tcl_list(&constraint)));
            } else {
                script.push_str(&format!(
                    "read_xdc -ref {} {}\n",
                    tcl_text(ref_module),
                    tcl_list(&constraint)
                ));
            }
        } else {
            script.push_str(&format!("read_xdc {}\n", tcl_list(&constraint)));
        }
    }

    let (synth_extra, opt_cmd, place_cmd, post_place_phys_opt, route_cmd, post_route_phys_opt) =
        match options.strategy {
            crate::BuildTimingStrategy::Default => (
                "",
                "opt_design",
                "place_design",
                "phys_opt_design",
                "route_design",
                "phys_opt_design",
            ),
            crate::BuildTimingStrategy::HighEffort => (
                " -directive PerformanceOptimized -retiming",
                "opt_design -directive Explore",
                "place_design -directive ExtraNetDelay_high",
                "phys_opt_design -directive AggressiveExplore",
                "route_design -directive AggressiveExplore",
                "phys_opt_design -directive AggressiveExplore",
            ),
        };

    let util_rpt = tcl(&project_directory.join("utilization_routed.rpt"));
    let timing_rpt = tcl(&project_directory.join("timing_summary_routed.rpt"));
    let failing_rpt = tcl(&project_directory.join("timing_failing_paths.rpt"));
    let ci_rpt = tcl(&project_directory.join("clock_interaction_routed.rpt"));
    let fanout_rpt = tcl(&project_directory.join("high_fanout_routed.rpt"));
    let meta_file = tcl(&project_directory.join(crate::VIVADO_TIMING_META_FILE));
    let dcp_file = tcl(&project_directory.join("routed.dcp"));
    let bit_file = tcl(&project_directory.join("alchitry.bit"));

    let mut unique_include_dirs = Vec::new();
    push_unique_path(&mut unique_include_dirs, source_directory);
    for dir in include_dirs {
        push_unique_path(&mut unique_include_dirs, dir);
    }
    let include_dirs_tcl = unique_include_dirs
        .iter()
        .map(|dir| tcl(dir))
        .collect::<Vec<_>>()
        .join(" ");

    let mut define_args = String::new();
    for (key, value) in defines {
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = value.trim();
        let entry = if value.is_empty() {
            key.to_owned()
        } else {
            format!("{key}={value}")
        };
        define_args.push_str(" -verilog_define ");
        define_args.push_str(&tcl_text(&entry));
    }

    script.push_str(&format!(
        "synth_design -top {} -part {} -include_dirs [list {include_dirs_tcl}]{define_args}{synth_extra}\n\
         {opt_cmd}\n\
         {place_cmd}\n\
         {post_place_phys_opt}\n\
         {route_cmd}\n\
         report_utilization -file {util_rpt}\n\
         report_clock_interaction -delay_type min_max -file {ci_rpt}\n\
         report_timing_summary -delay_type min_max -report_unconstrained -check_timing_verbose -max_paths 25 -nworst 3 -file {timing_rpt}\n",
        tcl_text(top),
        board.fpga_part(),
    ));

    // Helper procs inside TCL for checking timing failure & formatting JSON numbers.
    script.push_str(&format!(
        "proc _alchitry_worst_slack {{delay_type}} {{\n\
             set p [get_timing_paths -quiet -max_paths 1 -delay_type $delay_type]\n\
             if {{[llength $p] > 0}} {{\n\
                 set s [get_property -quiet SLACK $p]\n\
                 if {{$s ne \"\"}} {{ return $s }}\n\
             }}\n\
             return \"\"\n\
         }}\n\
         proc _alchitry_is_finite_num {{val}} {{\n\
             if {{$val eq \"\" || ![string is double -strict $val]}} {{ return 0 }}\n\
             set lower [string tolower $val]\n\
             if {{$lower eq \"inf\" || $lower eq \"-inf\" || $lower eq \"+inf\" || $lower eq \"nan\"}} {{ return 0 }}\n\
             return 1\n\
         }}\n\
         proc _alchitry_json_num {{val}} {{\n\
             if {{![_alchitry_is_finite_num $val]}} {{ return \"null\" }}\n\
             return $val\n\
         }}\n\
         proc _alchitry_timing_failed {{rpt_path wns whs}} {{\n\
             if {{[_alchitry_is_finite_num $wns] && $wns < 0}} {{ return 1 }}\n\
             if {{[_alchitry_is_finite_num $whs] && $whs < 0}} {{ return 1 }}\n\
             if {{[file exists $rpt_path]}} {{\n\
                 set fh [open $rpt_path r]\n\
                 set txt [read $fh]\n\
                 close $fh\n\
                 if {{[string first \"Timing constraints are not met.\" $txt] >= 0}} {{ return 1 }}\n\
             }}\n\
             return 0\n\
         }}\n\
         set _pre_wns [_alchitry_worst_slack max]\n\
         set _pre_whs [_alchitry_worst_slack min]\n\
         set _timing_failed [_alchitry_timing_failed {timing_rpt} $_pre_wns $_pre_whs]\n\
         if {{$_timing_failed}} {{\n\
             puts \"Alchitry: Post-route timing failed; running post-route phys_opt_design...\"\n\
             {post_route_phys_opt}\n\
             report_timing_summary -delay_type min_max -report_unconstrained -check_timing_verbose -max_paths 25 -nworst 3 -file {timing_rpt}\n\
             report_clock_interaction -delay_type min_max -file {ci_rpt}\n\
             set _post_wns [_alchitry_worst_slack max]\n\
             set _post_whs [_alchitry_worst_slack min]\n\
             set _timing_failed [_alchitry_timing_failed {timing_rpt} $_post_wns $_post_whs]\n\
             set _closed [expr {{$_timing_failed ? \"false\" : \"true\"}}]\n\
             set _mfh [open {meta_file} w]\n\
             puts $_mfh \"{{\\\"post_route_phys_opt_ran\\\":true,\\\"pre_wns_ns\\\":[_alchitry_json_num $_pre_wns],\\\"pre_whs_ns\\\":[_alchitry_json_num $_pre_whs],\\\"post_wns_ns\\\":[_alchitry_json_num $_post_wns],\\\"post_whs_ns\\\":[_alchitry_json_num $_post_whs],\\\"closed_timing\\\":$_closed}}\"\n\
             close $_mfh\n\
         }}\n\
         if {{$_timing_failed}} {{\n\
             report_timing -slack_lesser_than 0 -delay_type min_max -max_paths 50 -nworst 3 -sort_by slack -path_type full_clock_expanded -input_pins -file {failing_rpt}\n\
             report_high_fanout_nets -timing -load_types -max_nets 20 -file {fanout_rpt}\n\
             write_checkpoint -force {dcp_file}\n\
         }}\n"
    ));

    if options.always_save_checkpoint {
        script.push_str(&format!(
            "if {{!$_timing_failed}} {{ write_checkpoint -force {dcp_file} }}\n"
        ));
    }

    script.push_str(&format!("write_bitstream -force {bit_file}\n"));
    script
}

pub(super) fn icecube_project(
    board: Board,
    top: &str,
    source_files: &[std::path::PathBuf],
    include_dirs: &[std::path::PathBuf],
    defines: &[(String, String)],
    constraint_directory: &Path,
) -> String {
    let build_directory = constraint_directory
        .parent()
        .unwrap_or(constraint_directory);
    let mut project = String::from("#project files\n");
    // Compile `lucid_globals.sv` first, followed by user SV packages in dependency order,
    // followed by the remaining Verilog/SystemVerilog modules.
    let hdl_sources: Vec<std::path::PathBuf> = source_files
        .iter()
        .filter(|path| is_hdl_source(path))
        .cloned()
        .collect();
    for source in sv_adapter::order_sv_source_paths(&hdl_sources) {
        project.push_str(&format!(
            "add_file -verilog -lib work {}\n",
            synplify_quote(&relative_or_full(&source, build_directory))
        ));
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

    let mut synplify_include_dirs = Vec::new();
    let default_source_dir = build_directory.join(alchitry_project::SOURCE_DIR);
    push_unique_path(&mut synplify_include_dirs, &default_source_dir);
    for dir in include_dirs {
        push_unique_path(&mut synplify_include_dirs, dir);
    }
    let include_path_value = synplify_include_dirs
        .iter()
        .map(|dir| sanitize_path(&relative_or_full(dir, build_directory)))
        .collect::<Vec<_>>()
        .join(";");

    let hdl_define_line = {
        let entries: Vec<String> = defines
            .iter()
            .filter_map(|(key, value)| {
                let key = key.trim();
                if key.is_empty() {
                    return None;
                }
                let value = value.trim();
                let entry = if value.is_empty() {
                    key.to_owned()
                } else {
                    format!("{key}={value}")
                };
                if entry.chars().any(char::is_whitespace) {
                    Some(format!("{{{entry}}}"))
                } else {
                    Some(entry)
                }
            })
            .collect();
        if entries.is_empty() {
            String::new()
        } else {
            format!(
                "set_option -hdl_define -set {}\n",
                tcl_double_quote(&entries.join(" "))
            )
        }
    };

    project.push_str(&format!(
        "#options\n\
         impl -add alchitry_imp -type fpga\n\
         set_option -vlog_std sysv\n\
         set_option -project_relative_includes 1\n\
         set_option -include_path {}\n\
         {hdl_define_line}\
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
        tcl_double_quote(&include_path_value),
        board.ice_device().unwrap_or("iCE40HX8K"),
        board.ice_package().unwrap_or("CB132"),
    ));
    project
}

fn is_hdl_source(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("v") || extension.eq_ignore_ascii_case("sv")
        })
}

fn should_read_as_systemverilog(
    path: &Path,
    source_directory: &Path,
    include_dirs: &[std::path::PathBuf],
) -> bool {
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sv"))
    {
        return true;
    }
    let mut visited = std::collections::HashSet::new();
    file_or_includes_use_sv(path, source_directory, include_dirs, &mut visited)
}

fn file_or_includes_use_sv(
    path: &Path,
    source_directory: &Path,
    include_dirs: &[std::path::PathBuf],
    visited: &mut std::collections::HashSet<std::path::PathBuf>,
) -> bool {
    if !visited.insert(path.to_path_buf()) {
        return false;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    if sv_adapter::verilog_file_uses_sv_constructs(&text) {
        return true;
    }
    for include_name in extract_verilog_include_paths(&text) {
        if Path::new(&include_name)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("svh") || ext.eq_ignore_ascii_case("sv"))
        {
            return true;
        }
        let mut candidates = Vec::new();
        if let Some(parent) = path.parent() {
            candidates.push(parent.join(&include_name));
        }
        candidates.push(source_directory.join(&include_name));
        for dir in include_dirs {
            candidates.push(dir.join(&include_name));
        }
        for candidate in candidates {
            if candidate.is_file()
                && file_or_includes_use_sv(&candidate, source_directory, include_dirs, visited)
            {
                return true;
            }
        }
    }
    false
}

fn extract_verilog_include_paths(text: &str) -> Vec<String> {
    let mut includes = Vec::new();
    let mut in_block_comment = false;
    for raw_line in text.lines() {
        let mut line = String::with_capacity(raw_line.len());
        let bytes = raw_line.as_bytes();
        let mut i = 0;
        let mut span_start = (!in_block_comment).then_some(0usize);
        while i < bytes.len() {
            if in_block_comment {
                if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    in_block_comment = false;
                    i += 2;
                    span_start = Some(i);
                } else {
                    i += 1;
                }
            } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                if let Some(start) = span_start.take() {
                    line.push_str(&raw_line[start..i]);
                }
                break;
            } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                if let Some(start) = span_start.take() {
                    line.push_str(&raw_line[start..i]);
                }
                in_block_comment = true;
                i += 2;
            } else {
                i += 1;
            }
        }
        if let Some(start) = span_start {
            line.push_str(&raw_line[start..]);
        }
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("`include") else {
            continue;
        };
        if !rest.chars().next().is_some_and(char::is_whitespace) {
            continue;
        }
        let rest = rest.trim_start();
        if let Some(after_quote) = rest.strip_prefix('"')
            && let Some((inc, _)) = after_quote.split_once('"')
            && !inc.is_empty()
        {
            includes.push(inc.to_owned());
        }
    }
    includes
}

fn push_unique_path(list: &mut Vec<std::path::PathBuf>, candidate: &Path) {
    let candidate_key = sanitize_path(candidate);
    if !list
        .iter()
        .any(|existing| sanitize_path(existing) == candidate_key)
    {
        list.push(candidate.to_path_buf());
    }
}

pub(super) fn icecube_pcf_list(directory: &Path, constraint_directory: &Path) -> Option<String> {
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
    (!pcf_args.is_empty()).then_some(pcf_args)
}

fn relative_or_full(path: &Path, base: &Path) -> std::path::PathBuf {
    path.strip_prefix(base)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| path.to_path_buf())
}

fn sanitize_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn tcl_double_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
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
}

fn synplify_quote(path: &Path) -> String {
    tcl_double_quote(&sanitize_path(path))
}

fn tcl(path: &Path) -> String {
    tcl_text(&sanitize_path(path))
}

fn tcl_list(path: &Path) -> String {
    format!("[list {}]", tcl(path))
}

fn tcl_text(value: &str) -> String {
    if value.contains(['{', '}', '\\']) {
        tcl_double_quote(value)
    } else {
        format!("{{{value}}}")
    }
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
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_boards::Board;

    use super::{icecube_pcf_list, icecube_project, synplify_quote, tcl_text, vivado_script};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-scripts-{label}-{}-{id}",
                std::process::id()
            ));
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
    fn vivado_script_includes_part_top_sources_ip_and_constraints() {
        let xci = vec![PathBuf::from("/build/cores/clk/clk.xci")];
        let sources = vec![
            PathBuf::from("/build/source/M_top.sv"),
            PathBuf::from("/build/source/lucid_globals.sv"),
        ];
        let vivado = vivado_script(
            Board::Au,
            "M_top",
            Path::new("/build/source"),
            &sources,
            &[],
            &[],
            Path::new("/build/constraint"),
            &xci,
            None,
        );
        assert!(vivado.contains("xc7a35tftg256-1"));
        assert!(vivado.contains("M_top"));
        assert!(!vivado.contains("glob -nocomplain"));
        let globals_pos = vivado
            .find("read_verilog -sv [list {/build/source/lucid_globals.sv}]")
            .expect("lucid_globals.sv read");
        let top_pos = vivado
            .find("read_verilog -sv [list {/build/source/M_top.sv}]")
            .expect("M_top.sv read");
        assert!(globals_pos < top_pos);
        assert!(vivado.contains("read_ip [list {/build/cores/clk/clk.xci}]"));
        assert!(vivado.contains("alchitry.xdc"));
        assert!(vivado.contains("-include_dirs [list {/build/source}]"));
        assert!(vivado.contains("report_utilization -file {/build/utilization_routed.rpt}"));
    }

    #[test]
    fn vivado_script_orders_packages_and_preserves_verilog_2001_v_files() {
        let temp = TempDir::new("vivado-pkg-order");
        let source_dir = temp.path().join("source");
        let inc_dir = source_dir.join("inc");
        let constraint_dir = temp.path().join("constraint");
        fs::create_dir_all(&inc_dir).unwrap();
        fs::create_dir_all(&constraint_dir).unwrap();

        let top_sv = source_dir.join("01_top.sv");
        let mid_pkg = source_dir.join("02_mid_pkg.sv");
        let base_pkg = source_dir.join("03_base_pkg.sv");
        let legacy_v = source_dir.join("04_legacy.v");
        let sv_in_v = source_dir.join("05_sv_in_v.v");
        let globals = source_dir.join("lucid_globals.sv");

        fs::write(&globals, "package lucid_globals; endpackage\n").unwrap();
        fs::write(
            &top_sv,
            "import mid_pkg::*;\nmodule top(input logic a, output logic y); assign y = a; endmodule\n",
        )
        .unwrap();
        fs::write(
            &mid_pkg,
            "package mid_pkg; import base_pkg::*; localparam int X = BASE; endpackage\n",
        )
        .unwrap();
        fs::write(
            &base_pkg,
            "package base_pkg; localparam int BASE = 1; endpackage\n",
        )
        .unwrap();
        fs::write(
            &legacy_v,
            "module legacy(input wire logic, output wire bit); assign bit = logic; endmodule\n",
        )
        .unwrap();
        fs::write(
            &sv_in_v,
            "module modern_v(input logic a, output logic y); always_comb y = a; endmodule\n",
        )
        .unwrap();

        let sources = vec![
            top_sv.clone(),
            mid_pkg.clone(),
            base_pkg.clone(),
            legacy_v.clone(),
            sv_in_v.clone(),
            globals.clone(),
        ];
        let vivado = vivado_script(
            Board::Au,
            "top",
            &source_dir,
            &sources,
            std::slice::from_ref(&inc_dir),
            &[
                ("SYNTH".to_owned(), "1".to_owned()),
                ("FAST".to_owned(), String::new()),
            ],
            &constraint_dir,
            &[],
            None,
        );

        let pos = |path: &Path| {
            let norm = path.to_string_lossy().replace('\\', "/");
            vivado
                .find(&norm)
                .unwrap_or_else(|| panic!("missing {norm} in:\n{vivado}"))
        };
        assert!(pos(&globals) < pos(&base_pkg));
        assert!(pos(&base_pkg) < pos(&mid_pkg));
        assert!(pos(&mid_pkg) < pos(&top_sv));

        let legacy_norm = legacy_v.to_string_lossy().replace('\\', "/");
        assert!(
            vivado.contains(&format!("read_verilog [list {{{legacy_norm}}}]\n")),
            "pure Verilog-2001 .v should omit -sv:\n{vivado}"
        );
        let sv_in_v_norm = sv_in_v.to_string_lossy().replace('\\', "/");
        assert!(
            vivado.contains(&format!("read_verilog -sv [list {{{sv_in_v_norm}}}]\n")),
            ".v using SV constructs should pass -sv:\n{vivado}"
        );
        let src_norm = source_dir.to_string_lossy().replace('\\', "/");
        let inc_norm = inc_dir.to_string_lossy().replace('\\', "/");
        assert!(
            vivado.contains(&format!(
                "-include_dirs [list {{{src_norm}}} {{{inc_norm}}}]"
            )),
            "{vivado}"
        );
        assert!(
            vivado.contains("-verilog_define {SYNTH=1} -verilog_define {FAST}"),
            "{vivado}"
        );
    }

    #[test]
    fn icecube_project_includes_device_top_sources_and_result_paths() {
        let sources = vec![PathBuf::from("/build/source/M_top.sv")];
        let prj = icecube_project(
            Board::Cu,
            "M_top",
            &sources,
            &[],
            &[],
            Path::new("/build/constraint"),
        );
        assert!(prj.contains("iCE40HX8K"));
        assert!(prj.contains("M_top"));
        assert!(prj.contains("set_option -technology SBTiCE40"));
        assert!(prj.contains("set_option -include_path \"source\""));
        assert!(prj.contains("add_file -verilog -lib work \"source/M_top.sv\""));
        assert!(prj.contains("project -result_file ./alchitry_imp/M_top.edf"));
    }

    #[test]
    fn icecube_pcf_list_returns_none_when_no_pcf_files_exist() {
        let pcf = icecube_pcf_list(Path::new("/build"), Path::new("/build/constraint"));
        assert_eq!(pcf, None);
    }

    #[test]
    fn icecube_project_adds_lucid_globals_and_packages_before_modules_and_filters_non_hdl_files() {
        let temp = TempDir::new("icecube-pkg-order");
        let source_dir = temp.path().join("source");
        let inc_dir = source_dir.join("common");
        let constraint_dir = temp.path().join("constraint");
        fs::create_dir_all(&inc_dir).unwrap();
        fs::create_dir_all(&constraint_dir).unwrap();

        let top = source_dir.join("alchitry_top.sv");
        let globals = source_dir.join("lucid_globals.sv");
        let pkg_a = source_dir.join("z_pkg_a.sv");
        let pkg_b = source_dir.join("a_pkg_b.sv");
        let legacy = source_dir.join("legacy.v");
        let name_map = source_dir.join("name_map.json");
        fs::write(&globals, "package lucid_globals; endpackage\n").unwrap();
        fs::write(&pkg_a, "package pkg_a; localparam int W = 8; endpackage\n").unwrap();
        fs::write(
            &pkg_b,
            "package pkg_b; import pkg_a::*; localparam int W2 = W; endpackage\n",
        )
        .unwrap();
        fs::write(&top, "import pkg_b::*;\nmodule alchitry_top(); endmodule\n").unwrap();
        fs::write(&legacy, "module legacy(); endmodule\n").unwrap();
        fs::write(&name_map, "{}").unwrap();

        let sources = vec![top, globals, pkg_b, pkg_a, name_map, legacy];
        let prj = icecube_project(
            Board::Cu,
            "alchitry_top",
            &sources,
            &[source_dir, inc_dir],
            &[("BOARD_CU".to_owned(), "1".to_owned())],
            &constraint_dir,
        );
        let files = prj
            .lines()
            .filter(|line| line.starts_with("add_file -verilog"))
            .collect::<Vec<_>>();
        assert_eq!(
            files,
            [
                "add_file -verilog -lib work \"source/lucid_globals.sv\"",
                "add_file -verilog -lib work \"source/z_pkg_a.sv\"",
                "add_file -verilog -lib work \"source/a_pkg_b.sv\"",
                "add_file -verilog -lib work \"source/alchitry_top.sv\"",
                "add_file -verilog -lib work \"source/legacy.v\"",
            ]
        );
        assert!(
            prj.contains("set_option -include_path \"source;source/common\""),
            "{prj}"
        );
        assert!(
            prj.contains("set_option -hdl_define -set \"BOARD_CU=1\""),
            "{prj}"
        );
    }

    #[test]
    fn icecube_project_places_alchitry_sdc_before_other_sdc_files() {
        let temp = TempDir::new("sdc-order");
        let constraint_dir = temp.path().join("constraint");
        fs::create_dir_all(&constraint_dir).unwrap();
        fs::write(constraint_dir.join("00_first.sdc"), "").unwrap();
        fs::write(constraint_dir.join("alchitry.sdc"), "").unwrap();
        fs::write(constraint_dir.join("zz_last.sdc"), "").unwrap();

        let prj = icecube_project(Board::Cu, "top", &[], &[], &[], &constraint_dir);
        let constraints: Vec<_> = prj
            .lines()
            .filter(|line| line.starts_with("add_file -constraint"))
            .collect();
        assert_eq!(
            constraints,
            [
                "add_file -constraint -lib work \"constraint/alchitry.sdc\"",
                "add_file -constraint -lib work \"constraint/00_first.sdc\"",
                "add_file -constraint -lib work \"constraint/zz_last.sdc\"",
            ]
        );
    }

    #[test]
    fn vivado_script_generates_and_synthesizes_ip_cores_before_synth_design() {
        let xci = vec![
            PathBuf::from("/build/cores/clk_wiz_0/clk_wiz_0.xci"),
            PathBuf::from("/build/cores/mig_7series_0/mig_7series_0.xci"),
        ];
        let vivado = vivado_script(
            Board::AuV2T35,
            "alchitry_top",
            Path::new("/build/source"),
            &[],
            &[],
            &[],
            Path::new("/build/constraint"),
            &xci,
            None,
        );
        let position = |needle: &str| {
            vivado
                .find(needle)
                .unwrap_or_else(|| panic!("missing `{needle}` in:\n{vivado}"))
        };

        assert!(vivado.starts_with("create_project -in_memory -part "));
        assert!(!vivado.contains("create_project -force"));
        let clk = position("read_ip [list {/build/cores/clk_wiz_0/clk_wiz_0.xci}]");
        let mig = position("read_ip [list {/build/cores/mig_7series_0/mig_7series_0.xci}]");
        let upgrade = position("upgrade_ip $ip");
        let generate = position("generate_target all $ip_cores");
        let synth_ip = position("synth_ip $ip_cores");
        let synth = position("synth_design -top {alchitry_top}");
        assert!(clk < upgrade && mig < upgrade);
        assert!(upgrade < generate && generate < synth_ip && synth_ip < synth);
        assert!(vivado.contains("IS_LOCKED"));
        assert!(vivado.contains("write_bitstream -force {/build/alchitry.bit}"));
        assert!(!vivado.contains("-bin_file"));
    }

    #[test]
    fn vivado_script_without_ip_cores_skips_the_ip_flow() {
        let vivado = vivado_script(
            Board::Au,
            "alchitry_top",
            Path::new("/build/source"),
            &[],
            &[],
            &[],
            Path::new("/build/constraint"),
            &[],
            None,
        );
        assert!(!vivado.contains("read_ip"));
        assert!(!vivado.contains("synth_ip"));
        assert!(!vivado.contains("generate_target"));
        assert!(vivado.contains("synth_design -top {alchitry_top}"));
    }

    #[test]
    fn vivado_script_quotes_paths_with_spaces_as_single_tcl_list_items() {
        let source_directory = Path::new("/tmp/space test/My Project/source");
        let constraint_directory = Path::new("/tmp/space test/My Project/constraints");
        let sources = vec![source_directory.join("alchitry_top.sv")];
        let xci = vec![PathBuf::from(
            "/tmp/space test/My Project/cores/clock wizard/clock wizard.xci",
        )];
        let vivado = vivado_script(
            Board::Au,
            "alchitry_top",
            source_directory,
            &sources,
            &[],
            &[],
            constraint_directory,
            &xci,
            None,
        );

        assert!(vivado.contains(
            "read_verilog -sv [list {/tmp/space test/My Project/source/alchitry_top.sv}]"
        ));
        assert!(vivado.contains(
            "read_ip [list {/tmp/space test/My Project/cores/clock wizard/clock wizard.xci}]"
        ));
        assert!(
            vivado
                .contains("read_xdc [list {/tmp/space test/My Project/constraints/alchitry.xdc}]")
        );
        assert!(vivado.contains("-include_dirs [list {/tmp/space test/My Project/source}]"));
        assert!(vivado.contains("-file {/tmp/space test/My Project/timing_summary_routed.rpt}"));
        assert!(
            vivado.contains("write_bitstream -force {/tmp/space test/My Project/alchitry.bit}")
        );
    }

    #[test]
    fn vivado_script_includes_native_xdc_files_and_deduplicates_alchitry_xdc() {
        let temp = TempDir::new("native-xdc");
        let constraint_directory = temp.path().join("constraint");
        fs::create_dir_all(&constraint_directory).unwrap();
        let generated = constraint_directory.join("alchitry.xdc");
        let xdc = constraint_directory.join("user.xdc");
        let top_ref = constraint_directory.join("alchitry_ref_M_top.xdc");
        let sub_ref = constraint_directory.join("alchitry_ref_cdc_sync.xdc");
        fs::write(&generated, "# generated\n").unwrap();
        fs::write(&xdc, "set_property PACKAGE_PIN A1 [get_ports clk]\n").unwrap();
        fs::write(&top_ref, "# top cdc\n").unwrap();
        fs::write(&sub_ref, "# sub cdc\n").unwrap();

        let vivado = vivado_script(
            Board::Au,
            "M_top",
            Path::new("/build/source"),
            &[],
            &[],
            &[],
            &constraint_directory,
            &[],
            None,
        );

        let expected_xdc = xdc.to_string_lossy().replace('\\', "/");
        let expected_top_ref = top_ref.to_string_lossy().replace('\\', "/");
        let expected_sub_ref = sub_ref.to_string_lossy().replace('\\', "/");
        assert!(vivado.contains(&format!("read_xdc [list {{{expected_xdc}}}]")));
        assert!(
            vivado.contains(&format!("read_xdc [list {{{expected_top_ref}}}]\n")),
            "top-level CDC XDC must omit -ref:\n{vivado}"
        );
        assert!(
            vivado.contains(&format!(
                "read_xdc -ref {{cdc_sync}} [list {{{expected_sub_ref}}}]\n"
            )),
            "submodule CDC XDC must pass -ref:\n{vivado}"
        );
        assert_eq!(vivado.matches("alchitry.xdc").count(), 2);
        assert_eq!(vivado.matches("read_xdc").count(), 4);
    }

    #[test]
    fn icecube_project_and_pcf_list_include_native_sdc_and_pcf_files() {
        let temp = TempDir::new("native-lattice");
        let constraint_directory = temp.path().join("constraint");
        fs::create_dir_all(&constraint_directory).unwrap();
        fs::write(constraint_directory.join("alchitry.pcf"), "set_io clk A1\n").unwrap();
        fs::write(constraint_directory.join("user.pcf"), "set_io led B2\n").unwrap();
        fs::write(
            constraint_directory.join("user.sdc"),
            "create_clock -name clk -period 10 [get_ports clk]\n",
        )
        .unwrap();

        let icecube_prj = icecube_project(Board::Cu, "M_top", &[], &[], &[], &constraint_directory);
        let icecube_pcf = icecube_pcf_list(temp.path(), &constraint_directory);

        assert!(icecube_prj.contains("constraint/user.sdc"));
        assert_eq!(
            icecube_pcf.as_deref(),
            Some("constraint/alchitry.pcf constraint/user.pcf")
        );
    }

    #[test]
    fn tcl_text_and_synplify_quote_escape_special_characters() {
        assert_eq!(tcl_text(r"a\b}c"), r#""a\\b}c""#);
        assert_eq!(
            synplify_quote(Path::new(r#"dir/"quoted"/top.sv"#)),
            r#""dir/\"quoted\"/top.sv""#
        );
    }

    #[test]
    fn vivado_script_with_options_runs_phys_opt_and_conditional_checkpoint() {
        use super::{VivadoScriptOptions, vivado_script_with_options};
        use crate::BuildTimingStrategy;

        let default_tcl = vivado_script_with_options(
            Board::Au,
            "M_top",
            Path::new("/build/source"),
            &[],
            &[],
            &[],
            Path::new("/build/constraint"),
            &[],
            VivadoScriptOptions::default(),
        );
        // Post-place phys_opt_design runs on every build.
        let place_pos = default_tcl.find("place_design").unwrap();
        let post_place_phys_pos = default_tcl.find("phys_opt_design").unwrap();
        let route_pos = default_tcl.find("route_design").unwrap();
        assert!(place_pos < post_place_phys_pos && post_place_phys_pos < route_pos);

        // Conditional post-route phys_opt_design + metadata JSON + failure-only routed.dcp.
        assert!(default_tcl.contains("alchitry_timing_meta.json"));
        assert!(default_tcl.contains("clock_interaction_routed.rpt"));
        assert!(default_tcl.contains("timing_failing_paths.rpt"));
        assert!(default_tcl.contains("high_fanout_routed.rpt"));
        assert_eq!(
            default_tcl
                .matches("write_checkpoint -force {/build/routed.dcp}")
                .count(),
            1
        );
        assert!(default_tcl.contains("write_bitstream -force {/build/alchitry.bit}"));

        // Always-save checkpoint + HighEffort.
        let high_effort_tcl = vivado_script_with_options(
            Board::Au,
            "M_top",
            Path::new("/build/source"),
            &[],
            &[],
            &[],
            Path::new("/build/constraint"),
            &[],
            VivadoScriptOptions {
                jobs: Some(4),
                strategy: BuildTimingStrategy::HighEffort,
                always_save_checkpoint: true,
            },
        );
        assert!(high_effort_tcl.contains("set_param general.maxThreads 4"));
        assert!(high_effort_tcl.contains("opt_design -directive Explore"));
        assert!(high_effort_tcl.contains("place_design -directive ExtraNetDelay_high"));
        assert!(high_effort_tcl.contains("phys_opt_design -directive AggressiveExplore"));
        assert!(high_effort_tcl.contains("route_design -directive AggressiveExplore"));
        assert_eq!(
            high_effort_tcl
                .matches("write_checkpoint -force {/build/routed.dcp}")
                .count(),
            2
        );
        assert!(high_effort_tcl.contains("write_bitstream -force {/build/alchitry.bit}"));

        // Non-finite Vivado SLACK values such as `inf` on unconstrained paths must be serialized as `null`.
        assert!(
            default_tcl.contains("string is double -strict") && default_tcl.contains("inf"),
            "TCL JSON helper must guard against non-finite Vivado SLACK values (`inf`)"
        );
    }

    #[test]
    fn vivado_script_reads_dot_v_as_sv_when_included_header_uses_sv() {
        let temp = TempDir::new("dot_v_inc");
        let src_dir = temp.path().join("source");
        let inc_dir = temp.path().join("inc");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&inc_dir).unwrap();

        fs::write(inc_dir.join("café.vh"), "typedef logic [7:0] byte_t;\n").unwrap();
        let dot_v_sv = src_dir.join("uses_sv_inc.v");
        fs::write(
            &dot_v_sv,
            "/* comment with résumé */ `include \"café.vh\" // trailing\nmodule uses_sv_inc(input a, output b);\n    assign b = a;\nendmodule\n",
        )
        .unwrap();
        let dot_v_pure = src_dir.join("pure_v2k.v");
        fs::write(
            &dot_v_pure,
            "module pure_v2k(input a, output b);\n    assign b = a;\nendmodule\n",
        )
        .unwrap();

        let tcl = vivado_script(
            Board::Au,
            "uses_sv_inc",
            &src_dir,
            &[dot_v_sv.clone(), dot_v_pure.clone()],
            &[inc_dir],
            &[],
            &temp.path().join("constraint"),
            &[],
            None,
        );
        let sv_line = tcl
            .lines()
            .find(|line| line.contains("uses_sv_inc.v"))
            .expect("uses_sv_inc line");
        assert!(sv_line.starts_with("read_verilog -sv [list"), "{sv_line}");
        assert!(!sv_line.contains("pure_v2k.v"), "{sv_line}");
        let pure_line = tcl
            .lines()
            .find(|line| line.contains("pure_v2k.v"))
            .expect("pure_v2k line");
        assert!(pure_line.starts_with("read_verilog [list"), "{pure_line}");
        assert!(!pure_line.contains("uses_sv_inc.v"), "{pure_line}");
    }
}
