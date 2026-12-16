use std::{
    ffi::OsString,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    CxxStatus, ToolchainError,
    cxx::detect_cxx,
    platform::{Platform, PlatformSpec, Profile},
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SmokeReport {
    pub checks: Vec<SmokeResult>,
}

impl SmokeReport {
    pub fn passed(&self) -> bool {
        self.checks
            .iter()
            .all(|check| check.passed || check.skipped)
    }

    pub fn failure_summary(&self) -> String {
        self.checks
            .iter()
            .filter(|check| !check.passed && !check.skipped)
            .map(|check| format!("{}: {}", check.name, check.output))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SmokeResult {
    pub name: String,
    pub passed: bool,
    pub skipped: bool,
    pub output: String,
}

pub(crate) fn run(
    root: &Path,
    profiles: &[Profile],
    platform: &PlatformSpec,
) -> Result<SmokeReport, ToolchainError> {
    let mut report = SmokeReport::default();
    let temp = TempDir::new("toolchain-smoke")?;
    if profiles.contains(&Profile::Sim) {
        run_sim_smokes(root, platform, &temp.path, &mut report)?;
    }
    if profiles.contains(&Profile::Ice40) {
        run_ice40_smoke(root, platform, &temp.path, &mut report)?;
    }
    if profiles.contains(&Profile::Artix7) {
        run_artix7_smoke(root, platform, &temp.path, &mut report)?;
    }
    if !profiles.contains(&Profile::Sim)
        && !profiles.contains(&Profile::Ice40)
        && !profiles.contains(&Profile::Artix7)
    {
        report.checks.push(skipped(
            "no profile smoke tests",
            "no supported profiles selected",
        ));
    }
    Ok(report)
}

fn run_sim_smokes(
    root: &Path,
    platform: &PlatformSpec,
    temp: &Path,
    report: &mut SmokeReport,
) -> Result<(), ToolchainError> {
    let iverilog = tool_path(root, platform, "iverilog");
    let vvp = tool_path(root, platform, "vvp");
    let counter = temp.join("counter.sv");
    let counter_tb = temp.join("counter_tb.sv");
    let stdin_tb = temp.join("stdin_tb.sv");
    fs::write(&counter, include_str!("../smoke/counter.sv"))?;
    fs::write(&counter_tb, include_str!("../smoke/counter_tb.sv"))?;
    fs::write(&stdin_tb, include_str!("../smoke/harness_tb.sv"))?;

    report.checks.push(run_check(
        "iverilog-version",
        command(root, platform, &iverilog).arg("-V"),
        None,
    ));
    let output = temp.join("counter.vvp");
    let compile = run_check(
        "icarus-counter-compile",
        command(root, platform, &iverilog)
            .args(["-g2012", "-s", "counter_tb", "-o"])
            .arg(&output)
            .arg(&counter)
            .arg(&counter_tb),
        None,
    );
    let compiled = compile.passed;
    report.checks.push(compile);
    if compiled {
        report.checks.push(run_check(
            "icarus-counter-run",
            command(root, platform, &vvp).arg("-n").arg(&output),
            None,
        ));
    }

    let stdin_binary = temp.join("harness.vvp");
    let compile_stdin = run_check(
        "icarus-stdin-compile",
        command(root, platform, &iverilog)
            .args(["-g2012", "-s", "harness_tb", "-o"])
            .arg(&stdin_binary)
            .arg(&stdin_tb),
        None,
    );
    let stdin_compiled = compile_stdin.passed;
    report.checks.push(compile_stdin);
    if stdin_compiled {
        let run = run_check(
            "icarus-stdin-run",
            command(root, platform, &vvp).arg("-n").arg(&stdin_binary),
            Some(b"S\nX\n"),
        );
        let mut run = run;
        run.passed &= run.output.contains("READY");
        report.checks.push(run);
    }

    let python = python_path(root, platform);
    let python_import = run_check(
        "cocotb-import",
        command(root, platform, &python).args([
            "-c",
            "import cocotb, cocotb_tools.runner; print(cocotb.__version__)",
        ]),
        None,
    );
    let cocotb_available = python_import.passed;
    report.checks.push(python_import);
    if cocotb_available {
        fs::write(
            temp.join("test_counter.py"),
            include_str!("../smoke/test_counter.py"),
        )?;
        let test_dir = temp.to_string_lossy().to_string();
        let build_dir = temp.join("cocotb-build");
        let script = "import sys; from cocotb_tools.runner import get_runner; r=get_runner('icarus'); r.build(sources=[sys.argv[1]], hdl_toplevel='counter', build_dir=sys.argv[2]); r.test(hdl_toplevel='counter', test_module='test_counter', test_dir=sys.argv[3])";
        report.checks.push(run_check(
            "cocotb-icarus-counter",
            command(root, platform, &python)
                .args(["-c", script])
                .arg(&counter)
                .arg(&build_dir)
                .arg(&test_dir)
                .current_dir(temp)
                .env("PYTHONPATH", path_with_existing(temp)),
            None,
        ));
    }

    let verilator = tool_path(root, platform, "verilator");
    report.checks.push(run_check(
        "verilator-version",
        command(root, platform, &verilator).arg("--version"),
        None,
    ));
    let cxx = detect_cxx();
    if let CxxStatus::Available { cxx, make, .. } = cxx {
        let lint = run_check(
            "verilator-lint",
            command(root, platform, &verilator)
                .args(["--lint-only", "--timing", "--top-module", "counter_tb"])
                .arg(&counter)
                .arg(&counter_tb)
                .env("CXX", &cxx)
                .env("MAKE", make_for_verilator(root, platform, &make))
                .env("ALCHITRY_MAKE_REAL", &make),
            None,
        );
        let lint_passed = lint.passed;
        report.checks.push(lint);
        let binary_dir = temp.join("verilator-build");
        if lint_passed {
            let build = run_check(
                "verilator-binary-build",
                command(root, platform, &verilator)
                    .args([
                        "--binary",
                        "--timing",
                        "--assert",
                        "-j",
                        "2",
                        "--top-module",
                        "counter_tb",
                        "--Mdir",
                    ])
                    .arg(&binary_dir)
                    .arg(&counter)
                    .arg(&counter_tb)
                    .env("CXX", &cxx)
                    .env("MAKE", make_for_verilator(root, platform, &make))
                    .env("ALCHITRY_MAKE_REAL", &make),
                None,
            );
            let built = build.passed;
            report.checks.push(build);
            if built {
                let executable = binary_dir.join(if cfg!(windows) {
                    "Vcounter_tb.exe"
                } else {
                    "Vcounter_tb"
                });
                report.checks.push(run_check(
                    "verilator-binary-run",
                    &mut command(root, platform, &executable),
                    None,
                ));
            }
        }
        if cocotb_available && platform.platform != Platform::WindowsX64 {
            let script = "import sys; from cocotb_tools.runner import get_runner; r=get_runner('verilator'); r.build(sources=[sys.argv[1]], hdl_toplevel='counter', build_dir=sys.argv[2]); r.test(hdl_toplevel='counter', test_module='test_counter', test_dir=sys.argv[3])";
            report.checks.push(run_check(
                "cocotb-verilator-counter",
                command(root, platform, &python)
                    .args(["-c", script])
                    .arg(&counter)
                    .arg(temp.join("cocotb-verilator-build"))
                    .arg(temp)
                    .current_dir(temp)
                    .env("PYTHONPATH", path_with_existing(temp))
                    .env("CXX", &cxx)
                    .env("MAKE", make_for_verilator(root, platform, &make))
                    .env("ALCHITRY_MAKE_REAL", &make),
                None,
            ));
        }
    } else {
        report.checks.push(skipped(
            "verilator-build-smokes",
            "no usable C++20 compiler and make detected",
        ));
    }
    Ok(())
}

fn run_ice40_smoke(
    root: &Path,
    platform: &PlatformSpec,
    temp: &Path,
    report: &mut SmokeReport,
) -> Result<(), ToolchainError> {
    let yosys = tool_path(root, platform, "yosys");
    let nextpnr = tool_path(root, platform, "nextpnr-ice40");
    let icepack = tool_path(root, platform, "icepack");
    let icetime = tool_path(root, platform, "icetime");
    let source = temp.join("blinky.sv");
    let pcf = temp.join("blinky.pcf");
    let json = temp.join("blinky.json");
    let asc = temp.join("blinky.asc");
    let bitstream = temp.join("blinky.bin");
    fs::write(&source, include_str!("../smoke/blinky.sv"))?;
    fs::write(&pcf, include_str!("../smoke/blinky.pcf"))?;
    let script = format!(
        "read_slang -top blinky {}; synth_ice40 -top blinky -json {}",
        source.display(),
        json.display()
    );
    let yosys_check = run_check(
        "yosys-slang-synth-ice40",
        command(root, platform, &yosys)
            .arg("-m")
            .arg("slang")
            .arg("-p")
            .arg(script)
            .env("YOSYS_DATDIR", root.join("share/yosys")),
        None,
    );
    let synthesized = yosys_check.passed;
    report.checks.push(yosys_check);
    if !synthesized {
        return Ok(());
    }
    let place = run_check(
        "nextpnr-ice40-hx8k-cb132",
        command(root, platform, &nextpnr)
            .args(["--hx8k", "--package", "cb132", "--json"])
            .arg(&json)
            .arg("--pcf")
            .arg(&pcf)
            .arg("--asc")
            .arg(&asc),
        None,
    );
    let placed = place.passed;
    report.checks.push(place);
    if !placed {
        return Ok(());
    }
    let packed = run_check(
        "icepack-hx8k",
        command(root, platform, &icepack).arg(&asc).arg(&bitstream),
        None,
    );
    let packed_ok = packed.passed;
    report.checks.push(packed);
    if packed_ok {
        report.checks.push(run_check(
            "icetime-hx8k",
            command(root, platform, &icetime)
                .args(["-d", "hx8k"])
                .arg(&asc),
            None,
        ));
    }
    Ok(())
}

fn run_artix7_smoke(
    root: &Path,
    platform: &PlatformSpec,
    temp: &Path,
    report: &mut SmokeReport,
) -> Result<(), ToolchainError> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let part = "xc7a35tftg256-1";
    let source = temp.join("blinky.sv");
    let xdc = temp.join("blinky.xdc");
    let json = temp.join("blinky.json");
    let routed = temp.join("blinky_routed.json");
    let fasm = temp.join("blinky.fasm");
    let frames = temp.join("blinky.frames");
    let bitstream = temp.join("blinky.bit");
    fs::write(
        &source,
        "module blinky(input logic clk, output logic led);\n  logic [23:0] counter = '0;\n  always_ff @(posedge clk) counter <= counter + 1'b1;\n  assign led = counter[23];\nendmodule\n",
    )?;
    fs::write(
        &xdc,
        "set_property PACKAGE_PIN M16 [get_ports clk]\nset_property IOSTANDARD LVCMOS33 [get_ports clk]\nset_property PACKAGE_PIN L14 [get_ports led]\nset_property IOSTANDARD LVCMOS33 [get_ports led]\ncreate_clock -period 10 [get_ports clk]\n",
    )?;
    let script = temp.join("yosys.ys");
    fs::write(
        &script,
        "read_slang -top blinky blinky.sv\nsynth_xilinx -top blinky -flatten -arch xc7\nwrite_json blinky.json\n",
    )?;
    let yosys = tool_path(&root, platform, "yosys");
    let synth = run_check(
        "yosys-xilinx-smoke",
        command(&root, platform, &yosys)
            .args(["-m", "slang", "-s"])
            .arg(&script)
            .current_dir(temp),
        None,
    );
    let synthesized = synth.passed;
    report.checks.push(synth);
    if !synthesized {
        return Ok(());
    }

    let chipdb = root
        .join("openxc7/share/nextpnr/himbaechel/xilinx")
        .join("chipdb-xc7a50t.bin");
    let nextpnr = openxc7_tool_path(&root, platform, "nextpnr-xilinx");
    let place = run_check(
        "nextpnr-xilinx-smoke",
        openxc7_command(&root, platform, &nextpnr)
            .args(["--chipdb"])
            .arg(chipdb)
            .args(["--device", part, "--json"])
            .arg(&json)
            .args(["--write"])
            .arg(&routed)
            .args(["--report"])
            .arg(temp.join("report.json"))
            .args(["-o"])
            .arg(format!("xdc={}", xdc.display()))
            .args(["-o"])
            .arg(format!("fasm={}", fasm.display()))
            .arg("--timing-allow-fail")
            .current_dir(temp),
        None,
    );
    let placed = place.passed;
    report.checks.push(place);
    if !placed {
        return Ok(());
    }

    let db_root = root.join("openxc7/share/nextpnr/external/prjxray-db/artix7");
    let fasm2frames_path = openxc7_tool_path(&root, platform, "fasm2frames");
    let mut fasm2frames = openxc7_command(&root, platform, &fasm2frames_path);
    let fasm2frames = run_check_to_file(
        "fasm2frames-smoke",
        fasm2frames
            .args(["--part", part, "--db-root"])
            .arg(&db_root)
            .arg(&fasm)
            .current_dir(temp),
        &frames,
    );
    let framed = fasm2frames.passed;
    report.checks.push(fasm2frames);
    if !framed {
        return Ok(());
    }

    let frames2bit_path = openxc7_tool_path(&root, platform, "xc7frames2bit");
    let part_file = db_root.join(part).join("part.yaml");
    let packed = run_check(
        "xc7frames2bit-smoke",
        openxc7_command(&root, platform, &frames2bit_path)
            .args(["--part_file"])
            .arg(part_file)
            .args(["--part_name", part, "--frm_file"])
            .arg(&frames)
            .args(["--output_file"])
            .arg(&bitstream)
            .current_dir(temp),
        None,
    );
    let packed_ok = packed.passed;
    report.checks.push(packed);
    if packed_ok {
        let valid = fs::metadata(&bitstream).is_ok_and(|metadata| metadata.len() > 0);
        report.checks.push(if valid {
            passed("xilinx-bitstream-output", "generated a non-empty .bit file")
        } else {
            failed(
                "xilinx-bitstream-output",
                "no bitstream output was generated".to_owned(),
            )
        });
    }
    Ok(())
}

fn tool_path(root: &Path, platform: &PlatformSpec, tool: &str) -> PathBuf {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let directory = platform
        .tool_dirs
        .get(tool)
        .map(String::as_str)
        .unwrap_or("bin");
    let name = match tool {
        "verilator" => "verilator_bin",
        "python" => {
            if platform.platform == Platform::WindowsX64 {
                "python"
            } else {
                "python3.11"
            }
        }
        other => other,
    };
    let mut path = root
        .join(directory)
        .join(format!("{name}{}", platform.exe_suffix));
    if tool == "python" && platform.platform == Platform::WindowsX64 {
        path.set_file_name("python.exe");
    }
    path
}

fn python_path(root: &Path, platform: &PlatformSpec) -> PathBuf {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if platform.platform == Platform::WindowsX64 {
        root.join("python/python.exe")
    } else {
        root.join("libexec/python3.11")
    }
}

fn openxc7_tool_path(root: &Path, platform: &PlatformSpec, tool: &str) -> PathBuf {
    let directory = if platform.platform == Platform::WindowsX64 && tool == "fasm2frames" {
        "libexec"
    } else {
        "bin"
    };
    let suffix = if platform.platform == Platform::WindowsX64 && tool != "fasm2frames" {
        ".exe"
    } else {
        ""
    };
    root.canonicalize()
        .unwrap_or_else(|_| root.to_path_buf())
        .join("openxc7")
        .join(directory)
        .join(format!("{tool}{suffix}"))
}

fn openxc7_command(root: &Path, platform: &PlatformSpec, executable: &Path) -> Command {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let is_windows_fasm = platform.platform == Platform::WindowsX64
        && executable
            .file_name()
            .is_some_and(|name| name == "fasm2frames");
    let mut command = if is_windows_fasm {
        let mut command = Command::new(root.join("python/python.exe"));
        command
            .arg(executable)
            .env("PYTHONHOME", root.join("python"))
            .env(
                "PYTHONPATH",
                root.join("openxc7/lib/python3.12/site-packages"),
            );
        command
    } else {
        Command::new(executable)
    };
    command.env(
        "PRJXRAY_DB_DIR",
        root.join("openxc7/share/nextpnr/external/prjxray-db/artix7"),
    );
    if platform.platform == Platform::WindowsX64 {
        let mut paths = vec![root.join("openxc7/bin"), root.join("openxc7/lib")];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        if let Ok(path) = std::env::join_paths(paths) {
            command.env("PATH", path);
        }
    } else {
        command
            .env_remove("PYTHONHOME")
            .env_remove("PYTHONPATH")
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("DYLD_LIBRARY_PATH")
            .env_remove("DYLD_FALLBACK_LIBRARY_PATH");
    }
    command
}

fn make_for_verilator(root: &Path, platform: &PlatformSpec, system_make: &Path) -> PathBuf {
    if platform.platform == Platform::WindowsX64 {
        system_make.to_path_buf()
    } else {
        root.canonicalize()
            .unwrap_or_else(|_| root.to_path_buf())
            .join("bin/make")
    }
}

fn command(root: &Path, platform: &PlatformSpec, executable: &Path) -> Command {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let executable = if executable.is_absolute() {
        executable.to_path_buf()
    } else {
        root.join(executable)
    };
    let mut command = Command::new(executable);
    let mut paths = vec![root.join("bin"), root.join("libexec"), root.join("lib")];
    if platform.platform == Platform::WindowsX64 {
        paths.insert(0, root.join("python"));
    }
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    if let Ok(path) = std::env::join_paths(paths) {
        command.env("PATH", path);
    }
    let mut libs: Vec<_> = platform
        .lib_dirs
        .iter()
        .map(|directory| root.join(directory))
        .collect();
    if let Some(existing) = std::env::var_os(&platform.lib_env) {
        libs.extend(std::env::split_paths(&existing));
    }
    if let Ok(value) = std::env::join_paths(libs) {
        command.env(&platform.lib_env, value);
    }
    command
        .env("VERILATOR_ROOT", root.join("share/verilator"))
        .env("YOSYS_DATDIR", root.join("share/yosys"));
    if platform.platform == Platform::WindowsX64 {
        command.env("PYTHONHOME", root.join("python"));
        command.env("LIBPYTHON_LOC", root.join("python/python311.dll"));
    } else {
        command
            .env("PYTHONHOME", &root)
            .env("LIBPYTHON_LOC", root.join("lib/libpython3.11.so"));
    }
    command
}

fn path_with_existing(path: &Path) -> OsString {
    let mut paths = vec![path.to_path_buf()];
    if let Some(existing) = std::env::var_os("PYTHONPATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).unwrap_or_default()
}

fn run_check(name: &str, command: &mut Command, stdin: Option<&[u8]>) -> SmokeResult {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return failed(name, format!("could not start process: {error}"));
        }
    };
    if let Some(input) = stdin
        && let Some(mut pipe) = child.stdin.take()
        && let Err(error) = pipe.write_all(input)
    {
        let _ = child.kill();
        return failed(name, format!("could not write test input: {error}"));
    }
    drop(child.stdin.take());
    let stdout = child.stdout.take().map(spawn_reader);
    let stderr = child.stderr.take().map(spawn_reader);
    let deadline = Instant::now() + SMOKE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() >= deadline => {
                kill_tree(&mut child);
                break Err(format!("timed out after {} s", SMOKE_TIMEOUT.as_secs()));
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                kill_tree(&mut child);
                break Err(error.to_string());
            }
        }
    };
    let text = format!("{}{}", collect_reader(stdout), collect_reader(stderr));
    match status {
        Ok(status) if status.success() => SmokeResult {
            name: name.to_owned(),
            passed: true,
            skipped: false,
            output: text,
        },
        Ok(status) => failed(name, format!("exit status {status}; {text}")),
        Err(error) => failed(name, format!("{error}; {text}")),
    }
}

fn run_check_to_file(name: &str, command: &mut Command, stdout_path: &Path) -> SmokeResult {
    let stdout_file = match File::create(stdout_path) {
        Ok(file) => file,
        Err(error) => return failed(name, format!("could not create output file: {error}")),
    };
    command
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return failed(name, format!("could not start process: {error}")),
    };
    let stderr = child.stderr.take().map(spawn_reader);
    let deadline = Instant::now() + SMOKE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() >= deadline => {
                kill_tree(&mut child);
                break Err(format!("timed out after {} s", SMOKE_TIMEOUT.as_secs()));
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                kill_tree(&mut child);
                break Err(error.to_string());
            }
        }
    };
    let text = collect_reader(stderr);
    match status {
        Ok(status) if status.success() => SmokeResult {
            name: name.to_owned(),
            passed: true,
            skipped: false,
            output: text,
        },
        Ok(status) => failed(name, format!("exit status {status}; {text}")),
        Err(error) => failed(name, format!("{error}; {text}")),
    }
}

/// Real installs compile with Verilator and run nextpnr, so allow generous time per check.
const SMOKE_TIMEOUT: Duration = Duration::from_secs(600);

fn spawn_reader(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = pipe.read_to_end(&mut buffer);
        let _ = sender.send(buffer);
    });
    receiver
}

/// Waits briefly for a reader: a leftover grandchild may still hold the pipe open.
fn collect_reader(reader: Option<mpsc::Receiver<Vec<u8>>>) -> String {
    reader
        .and_then(|reader| reader.recv_timeout(Duration::from_secs(2)).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn failed(name: &str, output: String) -> SmokeResult {
    SmokeResult {
        name: name.to_owned(),
        passed: false,
        skipped: false,
        output,
    }
}

fn passed(name: &str, output: &str) -> SmokeResult {
    SmokeResult {
        name: name.to_owned(),
        passed: true,
        skipped: false,
        output: output.to_owned(),
    }
}

fn skipped(name: &str, reason: &str) -> SmokeResult {
    SmokeResult {
        name: name.to_owned(),
        passed: false,
        skipped: true,
        output: reason.to_owned(),
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self, ToolchainError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos());
        let path =
            std::env::temp_dir().join(format!("alchitry-{prefix}-{}-{now}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::{SmokeReport, SmokeResult, run_check};

    #[test]
    fn skipped_checks_do_not_fail_a_smoke_report() {
        let report = SmokeReport {
            checks: vec![SmokeResult {
                name: "verilator".to_owned(),
                passed: false,
                skipped: true,
                output: "no compiler".to_owned(),
            }],
        };
        assert!(report.passed());
    }

    #[cfg(unix)]
    #[test]
    fn process_output_is_captured() {
        let result = run_check(
            "stdout",
            std::process::Command::new("printf").arg("ok"),
            None,
        );
        assert!(result.passed);
        assert_eq!(result.output, "ok");
    }
}
