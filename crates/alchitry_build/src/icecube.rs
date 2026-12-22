use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    process::{Command, ExitStatus},
    sync::atomic::AtomicBool,
};

use alchitry_toolchain::process;

use crate::{BuildError, PreparedBuild, scripts::icecube_pcf_list, tools::IceCubePaths};

struct DeviceInfo {
    prefix: &'static str,
    device_file: &'static str,
    lib_file: &'static str,
}

const DEVICE_INFO: &[DeviceInfo] = &[
    DeviceInfo {
        prefix: "ICE40HX4KA",
        device_file: "ICE40R04.dev",
        lib_file: "ice40HX4KA.lib",
    },
    DeviceInfo {
        prefix: "ICE40LP4KA",
        device_file: "ICE40R04.dev",
        lib_file: "ice40LP4KA.lib",
    },
    DeviceInfo {
        prefix: "ICE40HX8K",
        device_file: "ICE40P08.dev",
        lib_file: "ice40HX8K.lib",
    },
    DeviceInfo {
        prefix: "ICE40LP8K",
        device_file: "ICE40P08.dev",
        lib_file: "ice40LP8K.lib",
    },
    DeviceInfo {
        prefix: "ICE40HX4K",
        device_file: "ICE40P04.dev",
        lib_file: "ice40HX8K.lib",
    },
    DeviceInfo {
        prefix: "ICE40LP4K",
        device_file: "ICE40P04.dev",
        lib_file: "ice40LP8K.lib",
    },
    DeviceInfo {
        prefix: "ICE40HX1K",
        device_file: "ICE40P01.dev",
        lib_file: "ice40HX1K.lib",
    },
    DeviceInfo {
        prefix: "ICE40LP1K",
        device_file: "ICE40P01.dev",
        lib_file: "ice40LP1K.lib",
    },
    DeviceInfo {
        prefix: "ICE40UP5K",
        device_file: "ICE40T05.dev",
        lib_file: "ice40UP5K.lib",
    },
    DeviceInfo {
        prefix: "ICE40UP3K",
        device_file: "ICE40T05.dev",
        lib_file: "ice40UP5K.lib",
    },
];

pub(super) fn run_backend(
    icecube: &IceCubePaths,
    license: Option<&Path>,
    prepared: &PreparedBuild,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    let device = format!(
        "{}-{}",
        prepared.board.ice_device().unwrap_or("iCE40HX8K"),
        prepared.board.ice_package().unwrap_or("CB132")
    );
    let device_file = device_file(&device).ok_or_else(|| unsupported_device(&device))?;
    let lib_file = lib_file(&device).ok_or_else(|| unsupported_device(&device))?;
    let package = package_name(&device).ok_or_else(|| unsupported_device(&device))?;
    let market = market_name(&device).ok_or_else(|| unsupported_device(&device))?;
    let sbt_dir = alchitry_toolchain::canonicalize_path(&icecube.sbt_dir)?;
    let synplify_path = alchitry_toolchain::canonicalize_path(&icecube.synplify_path)?;
    let license = license
        .map(alchitry_toolchain::canonicalize_path)
        .transpose()?;
    let device_file = sbt_dir.join("devices").join(device_file);
    let lib_file = sbt_dir.join("devices").join(lib_file);
    let tool_dir = sbt_dir.join(if cfg!(windows) {
        "bin/win32/opt"
    } else {
        "bin/linux/opt"
    });
    let library_dir = sbt_dir.join(if cfg!(windows) {
        "lib/win32/opt"
    } else {
        "lib/linux/opt"
    });
    let tcl_library = sbt_dir.join(if cfg!(windows) {
        "bin/win32/lib/tcl8.4"
    } else {
        "bin/linux/lib/tcl8.4"
    });

    create_backend_directories(&prepared.directory)?;
    fs::write(
        prepared
            .directory
            .join("alchitry_imp/sbt/outputs/device_info.txt"),
        format!("{device}\n").as_bytes(),
    )?;

    let output_dir = "./alchitry_imp";
    let netlist_dir = format!("{output_dir}/sbt/netlist");
    let output_base = format!("{output_dir}/sbt/outputs");
    let netlist = format!("{netlist_dir}/oadb-{}", prepared.sv_top);
    let edif = format!("{output_dir}/{}.edf", prepared.sv_top);
    let scf = format!("{output_dir}/{}.scf", prepared.sv_top);
    let scf_path = prepared.directory.join(&scf);
    let pcf_list = icecube_pcf_list(&prepared.directory, &prepared.constraint_directory);

    let edif_args = edifparser_args(
        &device_file,
        &edif,
        &netlist_dir,
        package,
        market,
        pcf_list.as_deref(),
        scf_path.is_file(),
    );
    let mut status = run_backend_tool(
        "edifparser",
        &tool_dir,
        &edif_args,
        &sbt_dir,
        &synplify_path,
        license.as_deref(),
        &library_dir,
        &tcl_library,
        &prepared.directory,
        cancelled,
        output,
    )?;
    ensure_success(status, "iCEcube2 edifparser (edifparser)")?;

    let temp_sdc = format!("{output_dir}/sbt/Temp/sbt_temp.sdc");
    let placer_sdc = if prepared.directory.join(&temp_sdc).is_file() {
        Some(temp_sdc.as_str())
    } else if scf_path.is_file() {
        Some(scf.as_str())
    } else {
        None
    };
    let placer_output = format!("{output_base}/placer");
    let placer_sdc_output = format!("{placer_output}/{}_pl.sdc", prepared.sv_top);
    let placer_args = placer_args(
        &device_file,
        &netlist,
        &placer_output,
        package,
        &lib_file,
        placer_sdc,
        &placer_sdc_output,
        market,
    );
    status = run_backend_tool(
        "sbtplacer",
        &tool_dir,
        &placer_args,
        &sbt_dir,
        &synplify_path,
        license.as_deref(),
        &library_dir,
        &tcl_library,
        &prepared.directory,
        cancelled,
        output,
    )?;
    ensure_success(status, "iCEcube2 placer (sbtplacer)")?;

    let packer_output = format!("{output_base}/packer");
    let packer_sdc = format!("{output_dir}/{}_pk.sdc", prepared.sv_top);
    let placer_sdc_present = prepared.directory.join(&placer_sdc_output).is_file();
    let packer_args = packer_args(
        &device_file,
        &netlist,
        &packer_output,
        package,
        &prepared.sv_top,
        &placer_sdc_output,
        &packer_sdc,
        placer_sdc_present,
        &sbt_dir.join("bin/sdc_translator.tcl"),
        market,
    );
    status = run_backend_tool(
        "packer",
        &tool_dir,
        &packer_args,
        &sbt_dir,
        &synplify_path,
        license.as_deref(),
        &library_dir,
        &tcl_library,
        &prepared.directory,
        cancelled,
        output,
    )?;
    ensure_success(status, "iCEcube2 packer (packer)")?;

    let router_output = format!("{output_base}/router");
    let router_sdf = format!("{output_dir}/{}_sbt.sdf", prepared.sv_top);
    let packer_sdc_present = prepared.directory.join(&packer_sdc).is_file();
    let router_args = router_args(
        &device_file,
        &netlist,
        &lib_file,
        packer_sdc_present.then_some(packer_sdc.as_str()),
        &router_output,
        &router_sdf,
    );
    status = run_backend_tool(
        "sbrouter",
        &tool_dir,
        &router_args,
        &sbt_dir,
        &synplify_path,
        license.as_deref(),
        &library_dir,
        &tcl_library,
        &prepared.directory,
        cancelled,
        output,
    )?;
    ensure_success(status, "iCEcube2 router (sbrouter)")?;

    write_backend_report(&prepared.directory, &prepared.sv_top)?;

    let bitmap_output = format!("{output_base}/bitmap");
    let bitmap_args = bitmap_args(&device_file, &netlist, &bitmap_output, market, package);
    status = run_backend_tool(
        "bitmap",
        &tool_dir,
        &bitmap_args,
        &sbt_dir,
        &synplify_path,
        license.as_deref(),
        &library_dir,
        &tcl_library,
        &prepared.directory,
        cancelled,
        output,
    )?;
    ensure_success(status, "iCEcube2 bitmap (bitmap)")?;

    let netlister_output_sdc = format!("{output_dir}/{}_sbt.sdc", prepared.sv_top);
    let netlister_args = netlister_args(
        &device_file,
        &netlist,
        &format!("{output_dir}/{}_sbt.v", prepared.sv_top),
        &format!("{output_dir}/{}_sbt.vhd", prepared.sv_top),
        packer_sdc_present.then_some(packer_sdc.as_str()),
        &netlister_output_sdc,
    );
    status = run_backend_tool(
        "netlister",
        &tool_dir,
        &netlister_args,
        &sbt_dir,
        &synplify_path,
        license.as_deref(),
        &library_dir,
        &tcl_library,
        &prepared.directory,
        cancelled,
        output,
    )?;
    ensure_success(status, "iCEcube2 netlister (netlister)")?;

    if prepared.directory.join(&netlister_output_sdc).is_file() {
        let timer_args = timer_args(
            &device_file,
            &netlist,
            &lib_file,
            &netlister_output_sdc,
            &router_sdf,
            &format!("{router_output}/{}_timing.rpt", prepared.sv_top),
        );
        status = run_backend_tool(
            "sbtimer",
            &tool_dir,
            &timer_args,
            &sbt_dir,
            &synplify_path,
            license.as_deref(),
            &library_dir,
            &tcl_library,
            &prepared.directory,
            cancelled,
            output,
        )?;
        ensure_success(status, "iCEcube2 timing (sbtimer)")?;
    }

    Ok(status)
}

fn device_info(device: &str) -> Option<&'static DeviceInfo> {
    let market = market_name(device)?;
    DEVICE_INFO
        .iter()
        .find(|info| market.to_ascii_uppercase().starts_with(info.prefix))
}

fn device_file(device: &str) -> Option<&'static str> {
    Some(device_info(device)?.device_file)
}

fn lib_file(device: &str) -> Option<&'static str> {
    Some(device_info(device)?.lib_file)
}

fn package_name(device: &str) -> Option<&str> {
    let package = device.split_once('-')?.1;
    device_info(device)?;
    Some(package)
}

fn market_name(device: &str) -> Option<&str> {
    let (market, _) = device.split_once('-')?;
    Some(market)
}

fn unsupported_device(device: &str) -> BuildError {
    BuildError::MissingTool {
        tool: "iCEcube2 backend".to_owned(),
        detail: format!("Unsupported iCEcube2 device `{device}`."),
    }
}

fn create_backend_directories(directory: &Path) -> Result<(), std::io::Error> {
    for path in [
        "alchitry_imp",
        "alchitry_imp/sbt/netlist",
        "alchitry_imp/sbt/constraint",
        "alchitry_imp/sbt/outputs",
        "alchitry_imp/sbt/outputs/router",
        "alchitry_imp/sbt/outputs/packer",
        "alchitry_imp/sbt/outputs/placer",
        "alchitry_imp/sbt/outputs/bitmap",
    ] {
        fs::create_dir_all(directory.join(path))?;
    }
    Ok(())
}

fn edifparser_args(
    device_file: &Path,
    edif: &str,
    netlist_dir: &str,
    package: &str,
    market: &str,
    pcf_list: Option<&str>,
    has_scf: bool,
) -> Vec<OsString> {
    let mut args = vec![
        device_file.as_os_str().to_owned(),
        edif.into(),
        netlist_dir.into(),
        format!("-p\"{package}\"").into(),
    ];
    if let Some(pcf_list) = pcf_list {
        args.push("-y".into());
        args.push(format!("\"{pcf_list}\"").into());
    }
    if has_scf {
        args.push("-c".into());
    }
    args.extend(["--devicename".into(), market.into()]);
    args
}

#[allow(clippy::too_many_arguments)]
fn placer_args(
    device_file: &Path,
    design: &str,
    output_dir: &str,
    package: &str,
    lib_file: &Path,
    sdc_file: Option<&str>,
    output_sdc: &str,
    market: &str,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "--des-lib".into(),
        design.into(),
        "--outdir".into(),
        output_dir.into(),
        "--device-file".into(),
        device_file.as_os_str().to_owned(),
        "--package".into(),
        package.into(),
        "--lib-file".into(),
        lib_file.as_os_str().to_owned(),
    ];
    if let Some(sdc_file) = sdc_file {
        args.extend(["--sdc-file".into(), sdc_file.into()]);
    }
    args.extend([
        "--out-sdc-file".into(),
        output_sdc.into(),
        "--deviceMarketName".into(),
        market.into(),
    ]);
    args
}

#[allow(clippy::too_many_arguments)]
fn packer_args(
    device_file: &Path,
    design: &str,
    output_dir: &str,
    package: &str,
    basename: &str,
    src_sdc: &str,
    dst_sdc: &str,
    use_sdc_translation: bool,
    translator: &Path,
    market: &str,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        device_file.as_os_str().to_owned(),
        design.into(),
        "--outdir".into(),
        output_dir.into(),
        "--package".into(),
        package.into(),
        "--basename".into(),
        basename.into(),
    ];
    if use_sdc_translation {
        args.extend([
            "--src_sdc_file".into(),
            src_sdc.into(),
            "--dst_sdc_file".into(),
            dst_sdc.into(),
            "--translator".into(),
            translator.as_os_str().to_owned(),
        ]);
    }
    args.extend(["--devicename".into(), market.into()]);
    args
}

fn router_args(
    device_file: &Path,
    design: &str,
    lib_file: &Path,
    sdc_file: Option<&str>,
    output_dir: &str,
    sdf_file: &str,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        device_file.as_os_str().to_owned(),
        design.into(),
        lib_file.as_os_str().to_owned(),
    ];
    if let Some(sdc_file) = sdc_file {
        args.push(sdc_file.into());
    }
    args.extend([
        "--outdir".into(),
        output_dir.into(),
        "--sdf_file".into(),
        sdf_file.into(),
        "--pin_permutation".into(),
    ]);
    args
}

fn bitmap_args(
    device_file: &Path,
    design: &str,
    output_dir: &str,
    market: &str,
    package: &str,
) -> Vec<OsString> {
    vec![
        device_file.as_os_str().to_owned(),
        "--design".into(),
        design.into(),
        "--outdir".into(),
        output_dir.into(),
        "--device_name".into(),
        market.into(),
        "--package".into(),
        package.into(),
        "--low_power".into(),
        "on".into(),
        "--init_ram".into(),
        "on".into(),
        "--init_ram_bank".into(),
        "1111".into(),
        "--warm_boot".into(),
        "on".into(),
        "--frequency".into(),
        "low".into(),
    ]
}

fn netlister_args(
    device_file: &Path,
    design: &str,
    verilog: &str,
    vhdl: &str,
    input_sdc: Option<&str>,
    output_sdc: &str,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "--device".into(),
        device_file.as_os_str().to_owned(),
        "--view".into(),
        "rt".into(),
        "--lib".into(),
        design.into(),
        "--verilog".into(),
        verilog.into(),
        "--vhdl".into(),
        vhdl.into(),
    ];
    if let Some(input_sdc) = input_sdc {
        args.extend([
            "--in-sdc-file".into(),
            input_sdc.into(),
            "--out-sdc-file".into(),
            output_sdc.into(),
        ]);
    }
    args.push("--splitio".into());
    args
}

fn timer_args(
    device_file: &Path,
    design: &str,
    lib_file: &Path,
    sdc_file: &str,
    sdf_file: &str,
    report_file: &str,
) -> Vec<OsString> {
    vec![
        "--des-lib".into(),
        design.into(),
        "--lib-file".into(),
        lib_file.as_os_str().to_owned(),
        "--sdc-file".into(),
        sdc_file.into(),
        "--sdf-file".into(),
        sdf_file.into(),
        "--report-file".into(),
        report_file.into(),
        "--device-file".into(),
        device_file.as_os_str().to_owned(),
        "--timing-summary".into(),
    ]
}

#[allow(clippy::too_many_arguments)]
fn run_backend_tool(
    tool: &str,
    tool_dir: &Path,
    args: &[OsString],
    sbt_dir: &Path,
    synplify_path: &Path,
    license: Option<&Path>,
    library_dir: &Path,
    tcl_library: &Path,
    build_dir: &Path,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    let executable = tool_dir.join(if cfg!(windows) {
        format!("{tool}.exe")
    } else {
        tool.to_owned()
    });
    output("");
    output(&format!("Run {tool} ..."));
    output(&display_command(&executable, args));

    let mut command = Command::new(&executable);
    command
        .args(args)
        .current_dir(build_dir)
        .env("SBT_DIR", sbt_dir)
        .env("SYNPLIFY_PATH", synplify_path)
        .env("LD_LIBRARY_PATH", library_dir)
        .env("TCL_LIBRARY", tcl_library);
    if let Some(license) = license {
        command.env("LM_LICENSE_FILE", license);
    }
    #[cfg(windows)]
    {
        let mut paths = vec![tool_dir.to_path_buf(), library_dir.to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        command.env(
            "PATH",
            std::env::join_paths(paths)
                .map_err(|error| BuildError::Io(std::io::Error::other(error.to_string())))?,
        );
    }
    process::run(&mut command, cancelled, output).map_err(|error| match error {
        process::ProcessError::Io(io_error) if io_error.kind() == std::io::ErrorKind::NotFound => {
            BuildError::MissingTool {
                tool: format!("iCEcube2 {tool}"),
                detail: format!(
                    "Could not start iCEcube2 {tool} at `{}`: {io_error}",
                    executable.display()
                ),
            }
        }
        other => BuildError::from(other),
    })
}

fn display_command(executable: &Path, args: &[OsString]) -> String {
    let mut command = executable.display().to_string();
    for arg in args {
        command.push(' ');
        let arg = arg.to_string_lossy();
        if arg.chars().any(char::is_whitespace) {
            command.push('{');
            command.push_str(&arg);
            command.push('}');
        } else {
            command.push_str(&arg);
        }
    }
    command
}

fn ensure_success(status: ExitStatus, tool: &str) -> Result<(), BuildError> {
    if status.success() {
        Ok(())
    } else {
        Err(BuildError::ToolFailed {
            tool: tool.to_owned(),
            status,
        })
    }
}

fn write_backend_report(directory: &Path, top: &str) -> Result<(), std::io::Error> {
    let output_dir = directory.join("alchitry_imp/sbt/outputs");
    let packer_report = output_dir.join("packer").join(format!("{top}_pack.rpt"));
    let report = output_dir.join(format!("{top}_sbt.rpt"));
    if packer_report.is_file() {
        fs::copy(packer_report, &report)?;
    }
    let mut output = OpenOptions::new().create(true).append(true).open(report)?;
    output.write_all(b"\n\n")?;
    let router_report = output_dir.join("router").join(format!("{top}_router.rpt"));
    output.write_all(&fs::read(router_report)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{
        bitmap_args, create_backend_directories, device_file, display_command, edifparser_args,
        lib_file, market_name, netlister_args, package_name, packer_args, placer_args, router_args,
        timer_args, write_backend_report,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-icecube-{label}-{}-{id}",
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

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn looks_up_ice40_device_files_libraries_and_packages() {
        assert_eq!(device_file("iCE40HX8K-CB132"), Some("ICE40P08.dev"));
        assert_eq!(lib_file("iCE40HX8K-CB132"), Some("ice40HX8K.lib"));
        assert_eq!(package_name("iCE40HX8K-CB132"), Some("CB132"));
        assert_eq!(device_file("iCE40HX1K-TQ144"), Some("ICE40P01.dev"));
        assert_eq!(lib_file("iCE40HX1K-TQ144"), Some("ice40HX1K.lib"));
        assert_eq!(device_file("iCE40UP5K-SG48"), Some("ICE40T05.dev"));
        assert_eq!(lib_file("iCE40UP5K-SG48"), Some("ice40UP5K.lib"));
        assert_eq!(market_name("iCE40HX8K-CB132"), Some("iCE40HX8K"));
    }

    #[test]
    fn device_lookup_respects_prefix_ordering_case_insensitivity_and_unknown_devices() {
        // Longer prefix iCE40HX4KA must match before iCE40HX4K.
        assert_eq!(device_file("iCE40HX4KA-TQ144"), Some("ICE40R04.dev"));
        assert_eq!(lib_file("iCE40HX4KA-TQ144"), Some("ice40HX4KA.lib"));
        assert_eq!(device_file("iCE40HX4K-TQ144"), Some("ICE40P04.dev"));
        assert_eq!(lib_file("iCE40HX4K-TQ144"), Some("ice40HX8K.lib"));

        // Case-insensitive matching.
        assert_eq!(device_file("ice40hx8k-cb132"), Some("ICE40P08.dev"));
        assert_eq!(package_name("ice40hx8k-cb132"), Some("cb132"));

        // Unknown device or missing package separator returns None.
        assert_eq!(device_file("xc7a35t-ftg256"), None);
        assert_eq!(lib_file("xc7a35t-ftg256"), None);
        assert_eq!(package_name("xc7a35t-ftg256"), None);
        assert_eq!(device_file("iCE40HX8K"), None);
        assert_eq!(package_name("iCE40HX8K"), None);
    }

    #[test]
    fn builds_edifparser_arguments_with_literal_option_quotes() {
        let args = edifparser_args(
            Path::new("/sbt/devices/ICE40P08.dev"),
            "./alchitry_imp/top.edf",
            "./alchitry_imp/sbt/netlist",
            "CB132",
            "iCE40HX8K",
            Some("constraint/alchitry.pcf"),
            true,
        );
        assert_eq!(
            strings(args),
            [
                "/sbt/devices/ICE40P08.dev",
                "./alchitry_imp/top.edf",
                "./alchitry_imp/sbt/netlist",
                "-p\"CB132\"",
                "-y",
                "\"constraint/alchitry.pcf\"",
                "-c",
                "--devicename",
                "iCE40HX8K",
            ]
        );

        assert_eq!(
            strings(edifparser_args(
                Path::new("/sbt/devices/ICE40P08.dev"),
                "./alchitry_imp/top.edf",
                "./alchitry_imp/sbt/netlist",
                "CB132",
                "iCE40HX8K",
                None,
                false,
            )),
            [
                "/sbt/devices/ICE40P08.dev",
                "./alchitry_imp/top.edf",
                "./alchitry_imp/sbt/netlist",
                "-p\"CB132\"",
                "--devicename",
                "iCE40HX8K",
            ]
        );
    }

    #[test]
    fn builds_placer_args_with_and_without_sdc() {
        let with_sdc = strings(placer_args(
            Path::new("device.dev"),
            "design.oadb",
            "placer",
            "CB132",
            Path::new("device.lib"),
            Some("input.sdc"),
            "output.sdc",
            "iCE40HX8K",
        ));
        assert_eq!(
            with_sdc,
            [
                "--des-lib",
                "design.oadb",
                "--outdir",
                "placer",
                "--device-file",
                "device.dev",
                "--package",
                "CB132",
                "--lib-file",
                "device.lib",
                "--sdc-file",
                "input.sdc",
                "--out-sdc-file",
                "output.sdc",
                "--deviceMarketName",
                "iCE40HX8K",
            ]
        );

        let without_sdc = strings(placer_args(
            Path::new("device.dev"),
            "design.oadb",
            "placer",
            "CB132",
            Path::new("device.lib"),
            None,
            "output.sdc",
            "iCE40HX8K",
        ));
        assert!(!without_sdc.iter().any(|arg| arg == "--sdc-file"));
        assert!(without_sdc.ends_with(&[
            "--out-sdc-file".to_owned(),
            "output.sdc".to_owned(),
            "--deviceMarketName".to_owned(),
            "iCE40HX8K".to_owned(),
        ]));
    }

    #[test]
    fn builds_packer_args_with_and_without_sdc_translation() {
        let with_sdc = strings(packer_args(
            Path::new("device.dev"),
            "design.oadb",
            "packer",
            "CB132",
            "top",
            "placer.sdc",
            "packer.sdc",
            true,
            Path::new("translator.tcl"),
            "iCE40HX8K",
        ));
        assert_eq!(
            with_sdc,
            [
                "device.dev",
                "design.oadb",
                "--outdir",
                "packer",
                "--package",
                "CB132",
                "--basename",
                "top",
                "--src_sdc_file",
                "placer.sdc",
                "--dst_sdc_file",
                "packer.sdc",
                "--translator",
                "translator.tcl",
                "--devicename",
                "iCE40HX8K",
            ]
        );

        let without_sdc = strings(packer_args(
            Path::new("device.dev"),
            "design.oadb",
            "packer",
            "CB132",
            "top",
            "placer.sdc",
            "packer.sdc",
            false,
            Path::new("translator.tcl"),
            "iCE40HX8K",
        ));
        assert!(!without_sdc.iter().any(|arg| arg == "--src_sdc_file"));
        assert!(!without_sdc.iter().any(|arg| arg == "--translator"));
    }

    #[test]
    fn builds_router_args_with_and_without_sdc() {
        assert_eq!(
            strings(router_args(
                Path::new("device.dev"),
                "design.oadb",
                Path::new("device.lib"),
                Some("packer.sdc"),
                "router",
                "top.sdf",
            )),
            [
                "device.dev",
                "design.oadb",
                "device.lib",
                "packer.sdc",
                "--outdir",
                "router",
                "--sdf_file",
                "top.sdf",
                "--pin_permutation",
            ]
        );
        assert_eq!(
            strings(router_args(
                Path::new("device.dev"),
                "design.oadb",
                Path::new("device.lib"),
                None,
                "router",
                "top.sdf",
            )),
            [
                "device.dev",
                "design.oadb",
                "device.lib",
                "--outdir",
                "router",
                "--sdf_file",
                "top.sdf",
                "--pin_permutation",
            ]
        );
    }

    #[test]
    fn builds_bitmap_args() {
        let args = strings(bitmap_args(
            Path::new("device.dev"),
            "design.oadb",
            "bitmap",
            "iCE40HX8K",
            "CB132",
        ));
        assert_eq!(
            args,
            [
                "device.dev",
                "--design",
                "design.oadb",
                "--outdir",
                "bitmap",
                "--device_name",
                "iCE40HX8K",
                "--package",
                "CB132",
                "--low_power",
                "on",
                "--init_ram",
                "on",
                "--init_ram_bank",
                "1111",
                "--warm_boot",
                "on",
                "--frequency",
                "low",
            ]
        );
    }

    #[test]
    fn builds_netlister_args_with_and_without_sdc() {
        let with_sdc = strings(netlister_args(
            Path::new("device.dev"),
            "design.oadb",
            "top.v",
            "top.vhd",
            Some("packer.sdc"),
            "netlister.sdc",
        ));
        assert_eq!(
            with_sdc,
            [
                "--device",
                "device.dev",
                "--view",
                "rt",
                "--lib",
                "design.oadb",
                "--verilog",
                "top.v",
                "--vhdl",
                "top.vhd",
                "--in-sdc-file",
                "packer.sdc",
                "--out-sdc-file",
                "netlister.sdc",
                "--splitio",
            ]
        );

        let without_sdc = strings(netlister_args(
            Path::new("device.dev"),
            "design.oadb",
            "top.v",
            "top.vhd",
            None,
            "netlister.sdc",
        ));
        assert_eq!(
            without_sdc,
            [
                "--device",
                "device.dev",
                "--view",
                "rt",
                "--lib",
                "design.oadb",
                "--verilog",
                "top.v",
                "--vhdl",
                "top.vhd",
                "--splitio",
            ]
        );
    }

    #[test]
    fn builds_timer_args() {
        assert_eq!(
            strings(timer_args(
                Path::new("device.dev"),
                "design.oadb",
                Path::new("device.lib"),
                "timing.sdc",
                "top.sdf",
                "timing.rpt",
            )),
            [
                "--des-lib",
                "design.oadb",
                "--lib-file",
                "device.lib",
                "--sdc-file",
                "timing.sdc",
                "--sdf-file",
                "top.sdf",
                "--report-file",
                "timing.rpt",
                "--device-file",
                "device.dev",
                "--timing-summary",
            ]
        );
    }

    #[test]
    fn display_command_braces_arguments_containing_whitespace() {
        let displayed = display_command(
            Path::new("/opt/sbt/edifparser"),
            &[
                OsString::from("--flag"),
                OsString::from("path with spaces/file.edf"),
            ],
        );
        assert_eq!(
            displayed,
            "/opt/sbt/edifparser --flag {path with spaces/file.edf}"
        );
    }

    #[test]
    fn create_backend_directories_creates_expected_sbt_layout() {
        let temp = TempDir::new("dirs");
        create_backend_directories(temp.path()).unwrap();
        for rel in [
            "alchitry_imp",
            "alchitry_imp/sbt/netlist",
            "alchitry_imp/sbt/constraint",
            "alchitry_imp/sbt/outputs/router",
            "alchitry_imp/sbt/outputs/packer",
            "alchitry_imp/sbt/outputs/placer",
            "alchitry_imp/sbt/outputs/bitmap",
        ] {
            assert!(temp.path().join(rel).is_dir(), "missing {rel}");
        }
    }

    #[test]
    fn write_backend_report_combines_packer_and_router_and_requires_router() {
        let temp = TempDir::new("report");
        create_backend_directories(temp.path()).unwrap();
        let outputs = temp.path().join("alchitry_imp/sbt/outputs");
        let packer = outputs.join("packer/top_pack.rpt");
        let router = outputs.join("router/top_router.rpt");
        let combined = outputs.join("top_sbt.rpt");

        // Missing router report returns Err.
        assert!(write_backend_report(temp.path(), "top").is_err());

        // Missing packer report still succeeds with router report alone.
        let _ = fs::remove_file(&combined);
        fs::write(&router, "ROUTER").unwrap();
        write_backend_report(temp.path(), "top").unwrap();
        assert_eq!(fs::read_to_string(&combined).unwrap(), "\n\nROUTER");

        // Both present concatenates packer + "\n\n" + router.
        fs::write(&packer, "PACKER").unwrap();
        write_backend_report(temp.path(), "top").unwrap();
        assert_eq!(fs::read_to_string(&combined).unwrap(), "PACKER\n\nROUTER");
    }
}
