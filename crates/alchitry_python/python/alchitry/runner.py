from __future__ import annotations

import argparse
import concurrent.futures
import contextlib
import hashlib
import importlib.util
import json
import logging
import os
import re
import shutil
import subprocess
import sys
import tempfile
import textwrap
import threading
import traceback
import xml.etree.ElementTree as ET
from collections.abc import Iterator, Mapping
from pathlib import Path
from typing import Any

_STDOUT_LOCK = threading.Lock()
_BUILD_LOCKS_GUARD = threading.Lock()
_BUILD_LOCKS: dict[str, threading.Lock] = {}

_HARMLESS_ICARUS_RE = re.compile(
    r"^.*sorry: constant selects in always_\* processes are not currently supported.*$"
)
_TB_FILE_LINE_RE = re.compile(r'File "([^"]+)", line (\d+)')


def _build_lock(target_id: str) -> threading.Lock:
    with _BUILD_LOCKS_GUARD:
        lock = _BUILD_LOCKS.get(target_id)
        if lock is None:
            lock = threading.Lock()
            _BUILD_LOCKS[target_id] = lock
        return lock


def _emit_json_line(stream: Any, payload: dict[str, Any]) -> None:
    line = json.dumps(payload, separators=(",", ":"))
    with _STDOUT_LOCK:
        stream.write(line + "\n")
        stream.flush()


def _filter_log(text: str) -> str:
    kept = [
        line
        for line in text.replace("\r\n", "\n").splitlines()
        if not _HARMLESS_ICARUS_RE.match(line)
    ]
    return "\n".join(kept)


def _cmd_collect(files: list[str]) -> int:
    real_stdout = sys.stdout
    tests: list[dict[str, Any]] = []
    errors: list[dict[str, Any]] = []

    with contextlib.redirect_stdout(sys.stderr):
        import cocotb.regression as cocotb_regression

        test_generator_cls = cocotb_regression.TestGenerator

        for index, raw_path in enumerate(files):
            path = Path(raw_path).resolve()
            parent = str(path.parent)
            if parent not in sys.path:
                sys.path.insert(0, parent)
            load_name = f"_alchitry_collect_{index}_{path.stem}"
            try:
                spec = importlib.util.spec_from_file_location(load_name, str(path))
                if spec is None or spec.loader is None:
                    raise ImportError(f"unable to create module spec for {path}")
                module = importlib.util.module_from_spec(spec)
                sys.modules[load_name] = module
                spec.loader.exec_module(module)
            except BaseException as exc:
                errors.append(
                    {
                        "file": str(path),
                        "message": f"{type(exc).__name__}: {exc}",
                        "traceback": traceback.format_exc(),
                    }
                )
                continue

            seen_ids: set[int] = set()
            for obj in vars(module).values():
                if not isinstance(obj, test_generator_cls):
                    continue
                if id(obj) in seen_ids:
                    continue
                seen_ids.add(id(obj))

                meta = getattr(obj, "_alchitry_target", None)
                if meta is None and hasattr(obj, "func"):
                    meta = getattr(obj.func, "_alchitry_target", None)

                target_module = meta.module if meta is not None else None
                target_params = dict(meta.params) if meta is not None else {}
                target_sim = meta.simulator if meta is not None else None

                try:
                    generated = [t.name for t in obj.generate_tests()]
                except Exception:
                    generated = [obj.name]
                if not generated:
                    generated = [obj.name]

                for case_name in generated:
                    tests.append(
                        {
                            "file": str(path),
                            "py_module": path.stem,
                            "name": case_name,
                            "base_name": obj.name,
                            "target_module": target_module,
                            "params": target_params,
                            "simulator": target_sim,
                        }
                    )

    real_stdout.write(json.dumps({"tests": tests, "errors": errors}) + "\n")
    real_stdout.flush()
    return 0


def _read_text_lossy(path: Path) -> str:
    if not path.is_file():
        return ""
    return _filter_log(path.read_bytes().decode("utf-8", errors="replace"))


def _verilator_build_args(trace: str) -> list[str]:
    args: list[str] = []
    if trace == "fst":
        args.append("--trace-fst")
    args.extend(
        [
            "-Wno-TIMESCALEMOD",
            "-Wno-WIDTH",
            "-Wno-WIDTHEXPAND",
            "-Wno-WIDTHTRUNC",
            "-Wno-UNOPTFLAT",
            "-Wno-INITIALDLY",
            "-Wno-BLKANDNBLK",
            "-Wno-CASEINCOMPLETE",
            "-Wno-LATCH",
            "-Wno-PINMISSING",
            "-Wno-MULTIDRIVEN",
            "-Wno-COMBDLY",
            "-Wno-UNUSEDSIGNAL",
            "-Wno-UNUSEDPARAM",
            "-Wno-PINCONNECTEMPTY",
            "-Wno-SYNCASYNCNET",
            "-Wno-DECLFILENAME",
            "-Wno-GENUNNAMED",
            "-Wno-IMPLICIT",
            "-Wno-ASSIGNDLY",
            "-Wno-STMTDLY",
        ]
    )
    return args


def _verilator_safe_build_dir(out_dir: Path, target_id: str) -> Path:
    preferred = out_dir / "build" / target_id
    if " " not in str(preferred):
        return preferred
    temp_base = Path(tempfile.gettempdir()) / "alchitry-verilator-build"
    if " " not in str(temp_base):
        out_hash = hashlib.sha256(
            os.path.abspath(str(out_dir)).encode("utf-8")
        ).hexdigest()[:16]
        return temp_base / out_hash / target_id
    return preferred


def _ensure_built(
    manifest: dict[str, Any],
    target: dict[str, Any],
    trace: str,
) -> tuple[bool, Path, str]:
    from cocotb_tools.runner import get_runner

    out_dir = Path(manifest["out_dir"])
    sim = str(target["simulator"])
    build_dir = (
        _verilator_safe_build_dir(out_dir, target["id"])
        if sim == "verilator"
        else out_dir / "build" / target["id"]
    )
    sv_module = str(target["sv_module"])
    stamp_path = build_dir / ".alchitry_built.json"
    expected_stamp = {
        "id": target["id"],
        "trace": trace,
        "simulator": sim,
        "sv_module": sv_module,
    }
    if sim == "icarus":
        artifact = build_dir / "sim.vvp"
    else:
        exe_name = f"{sv_module}.exe" if os.name == "nt" else sv_module
        artifact = build_dir / exe_name

    with _build_lock(target["id"]):
        if stamp_path.is_file() and artifact.is_file():
            try:
                existing = json.loads(stamp_path.read_text(encoding="utf-8"))
                if existing == expected_stamp:
                    return True, build_dir, ""
            except Exception:
                pass

        build_dir.mkdir(parents=True, exist_ok=True)
        build_log = build_dir / "build.log"
        runner = get_runner(sim)
        raw_sources = [Path(s) for s in manifest.get("sources", [])]
        if sim == "verilator" and any(" " in str(s) for s in raw_sources):
            stage_src = build_dir / "_src"
            stage_src.mkdir(parents=True, exist_ok=True)
            staged_sources: list[str] = []
            for idx, src in enumerate(raw_sources):
                dst = stage_src / f"{idx:03d}_{_sanitize_slug(src.name)}"
                shutil.copy2(src, dst)
                staged_sources.append(dst.as_posix())
            sources = staged_sources
        else:
            sources = [s.as_posix() for s in raw_sources]
        includes = [Path(p).as_posix() for p in manifest.get("includes", [])]
        defines = dict(manifest.get("defines", {}))
        parameters = dict(target.get("parameters", {}))
        extra_toplevels = list(manifest.get("extra_toplevels", []))
        waves = trace != "none"

        build_args: list[str] = []
        if sim == "icarus":
            for extra in extra_toplevels:
                build_args.extend(["-s", extra])
        elif sim == "verilator":
            build_args.extend(_verilator_build_args(trace))

        runner.build(
            sources=sources,
            hdl_toplevel=sv_module,
            parameters=parameters,
            includes=includes,
            defines=defines,
            build_args=build_args,
            build_dir=build_dir,
            timescale=("1ns", "1ps"),
            waves=waves,
            always=True,
            log_file=build_log,
        )
        stamp_path.write_text(json.dumps(expected_stamp), encoding="utf-8")
        return False, build_dir, _read_text_lossy(build_log)


_COCOTB_LOG_LINE_RE = re.compile(
    r"^\s*[\d.-]+\s*[a-zA-Z]*\s+(?:INFO|WARNING|ERROR|CRITICAL|DEBUG)\b"
)


def _extract_traceback(log_text: str, fullname: str, test_file: str) -> tuple[str | None, list[Any] | None]:
    lines = log_text.splitlines()
    start_idx = 0
    for i, line in enumerate(lines):
        if f"running {fullname}" in line:
            start_idx = i
    end_idx = len(lines)
    seen_failed = False
    for i in range(start_idx + 1, len(lines)):
        line = lines[i]
        if "running " in line and "INFO" in line:
            end_idx = i
            break
        if f"{fullname} passed" in line:
            end_idx = i + 1
            break
        if f"{fullname} failed" in line:
            seen_failed = True
            continue
        if seen_failed and _COCOTB_LOG_LINE_RE.match(line):
            end_idx = i
            break

    section = lines[start_idx:end_idx]
    tb_start = None
    for i, line in enumerate(section):
        if "Traceback (most recent call last):" in line:
            tb_start = i
    if tb_start is None:
        return None, None

    tb_lines: list[str] = []
    for line in section[tb_start:]:
        if f"{fullname} failed" in line or _COCOTB_LOG_LINE_RE.match(line):
            break
        tb_lines.append(line)
    # Strip cocotb's fixed-width log column padding so tracebacks render cleanly.
    if len(tb_lines) > 1:
        head = tb_lines[0].strip()
        tail = textwrap.dedent("\n".join(tb_lines[1:]))
        tb_text = (head + "\n" + tail).strip()
    else:
        tb_text = "\n".join(tb_lines).strip()
    if not tb_text:
        return None, None

    norm_test_file = os.path.normcase(os.path.abspath(test_file))
    best_loc: list[Any] | None = None
    fallback_loc: list[Any] | None = None
    for match in _TB_FILE_LINE_RE.finditer(tb_text):
        found_path = match.group(1)
        found_line = int(match.group(2))
        fallback_loc = [found_path, found_line]
        if os.path.normcase(os.path.abspath(found_path)) == norm_test_file:
            best_loc = [found_path, found_line]
    return tb_text, best_loc or fallback_loc


def _is_windows() -> bool:
    return os.name == "nt"


@contextlib.contextmanager
def _isolated_fst_temp_dir(enabled: bool) -> Iterator[Path | None]:
    """Create a short, per-invocation temp directory on Windows.

    Icarus Verilog and GTKWave's `fstapi.c` (compiled under MinGW) open scratch
    files via `GetTempPath()` -> `GetTempFileName(..., "FSTW", 0, ...)` ->
    `unlink()` -> `fopen(..., "w+b")`. When multiple `vvp`/`fst2vcd` processes
    share `%TMP%`/`%TEMP%` within the same 15.6ms Windows tick, two processes
    can collide on the same `FSTxxxx.tmp` path, making `fstWriterCreate()` fail
    with `Unable to open ... .fst for output.`.
    """
    if not enabled:
        yield None
        return
    tmp_dir = tempfile.mkdtemp(prefix="alch-fst-")
    try:
        yield Path(tmp_dir)
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)


def _temp_dir_env(temp_dir: Path) -> dict[str, str]:
    temp_str = str(temp_dir)
    return {"TMP": temp_str, "TEMP": temp_str}


def _env_with_overrides(
    base: Mapping[str, str], overrides: Mapping[str, str]
) -> dict[str, str]:
    env = dict(base)
    upper_keys = {k.upper() for k in overrides}
    for key in list(env):
        if key.upper() in upper_keys and key not in overrides:
            del env[key]
    env.update(overrides)
    return env


def _override_runner_env(runner: Any, overrides: Mapping[str, str]) -> None:
    """Apply `overrides` after cocotb's `_set_env_test()` merges `os.environ`.

    In cocotb 2.x, `Runner._set_env_common()` executes `self.env.update(os.environ)`,
    which overwrites any keys from `extra_env` that already exist in the parent
    environment (such as `TMP` and `TEMP`).
    """
    if not overrides:
        return
    orig_set_env_test = getattr(runner, "_set_env_test", None)
    if not callable(orig_set_env_test):
        return

    def _wrapped_set_env_test() -> None:
        orig_set_env_test()
        env = getattr(runner, "env", None)
        if isinstance(env, dict):
            merged = _env_with_overrides(env, overrides)
            env.clear()
            env.update(merged)

    runner._set_env_test = _wrapped_set_env_test


def _copy_icarus_waveform(
    manifest: dict[str, Any],
    build_dir: Path,
    sv_module: str,
    wave_path: Path,
    trace: str,
) -> Path | None:
    src_fst = build_dir / f"{sv_module}.fst"
    if not src_fst.is_file():
        return None
    wave_path.parent.mkdir(parents=True, exist_ok=True)
    if trace == "fst":
        shutil.copy2(src_fst, wave_path)
        return wave_path
    if trace == "vcd":
        fst2vcd = shutil.which("fst2vcd")
        if fst2vcd is None:
            tc_root = Path(manifest["toolchain"]["root"])
            for candidate in (
                tc_root / "bin" / "fst2vcd",
                tc_root / "bin" / "fst2vcd.exe",
                tc_root / "libexec" / "fst2vcd",
            ):
                if candidate.is_file():
                    fst2vcd = str(candidate)
                    break
        if fst2vcd is not None:
            with _isolated_fst_temp_dir(_is_windows()) as fst_tmp:
                run_kwargs: dict[str, Any] = {
                    "check": True,
                    "stdout": subprocess.DEVNULL,
                    "stderr": subprocess.DEVNULL,
                }
                if fst_tmp is not None:
                    run_kwargs["env"] = _env_with_overrides(
                        os.environ, _temp_dir_env(fst_tmp)
                    )
                subprocess.run(
                    [fst2vcd, "-f", str(src_fst), "-o", str(wave_path)],
                    **run_kwargs,
                )
            return wave_path
    return None


def _parse_results_xml(
    xml_path: Path,
    file_path: str,
    py_module: str,
    log_text: str,
    waveform: Path | None,
) -> dict[str, dict[str, Any]]:
    reports: dict[str, dict[str, Any]] = {}
    if not xml_path.is_file():
        return reports
    try:
        tree = ET.parse(xml_path)
    except ET.ParseError:
        return reports

    root = tree.getroot()
    for tc in root.iter("testcase"):
        name = tc.attrib.get("name", "")
        classname = tc.attrib.get("classname", py_module)
        tc_file = tc.attrib.get("file", file_path)
        lineno = 0
        try:
            lineno = int(tc.attrib.get("lineno", "0"))
        except ValueError:
            pass
        wall_ms = 0
        try:
            wall_ms = int(round(float(tc.attrib.get("time", "0")) * 1000.0))
        except ValueError:
            pass
        sim_time_ps = 0
        try:
            sim_time_ps = int(round(float(tc.attrib.get("sim_time_ns", "0")) * 1000.0))
        except ValueError:
            pass

        failure = tc.find("failure")
        error = tc.find("error")
        skipped = tc.find("skipped")

        status = "passed"
        message: str | None = None
        tb_text: str | None = None
        location: list[Any] | None = [tc_file, lineno] if lineno > 0 else None

        if skipped is not None:
            status = "skipped"
            message = skipped.attrib.get("message") or skipped.text
        elif failure is not None or error is not None:
            elem = failure if failure is not None else error
            assert elem is not None
            err_type = elem.attrib.get("type", "").strip()
            raw_msg = (elem.attrib.get("message") or (elem.text or "")).strip()
            fullname = f"{classname}.{name}"
            extracted_tb, extracted_loc = _extract_traceback(log_text, fullname, tc_file)
            if extracted_tb:
                tb_text = extracted_tb
            if extracted_loc:
                location = extracted_loc
            if not raw_msg and tb_text:
                last_line = [ln.strip() for ln in tb_text.splitlines() if ln.strip()]
                if last_line:
                    raw_msg = last_line[-1]
            err_msg = raw_msg or "test failed"
            if err_type:
                message = f"{err_type}: {err_msg}" if err_msg != err_type else err_type
            else:
                message = err_msg
            status = "errored" if error is not None or err_type == "SimFailure" else "failed"

        reports[name] = {
            "file": file_path,
            "name": name,
            "status": status,
            "message": message,
            "traceback": tb_text,
            "location": location,
            "sim_time_ps": sim_time_ps,
            "wall_ms": wall_ms,
            "waveform": str(waveform) if (waveform is not None and waveform.is_file()) else None,
            "output": log_text,
        }
    return reports


def _sanitize_slug(text: str) -> str:
    return re.sub(r"[^A-Za-z0-9_.-]+", "_", text).strip("_") or "group"


def _run_target(
    manifest_path: Path,
    manifest: dict[str, Any],
    target: dict[str, Any],
    target_index: int,
    trace: str,
    out_stream: Any,
) -> None:
    from cocotb_tools.runner import get_runner

    tests: list[dict[str, Any]] = list(target.get("tests", []))
    if not tests:
        return

    try:
        cache_hit, build_dir, build_log = _ensure_built(manifest, target, trace)
    except BaseException as exc:
        out_dir = Path(manifest["out_dir"])
        build_log = _read_text_lossy(out_dir / "build" / target["id"] / "build.log")
        msg = f"build failed for target '{target['module']}': {exc}"
        tb = traceback.format_exc()
        for t in tests:
            _emit_json_line(
                out_stream,
                {
                    "event": "test_result",
                    "report": {
                        "file": t["file"],
                        "name": t["name"],
                        "status": "errored",
                        "message": msg,
                        "traceback": tb,
                        "location": None,
                        "sim_time_ps": 0,
                        "wall_ms": 0,
                        "waveform": None,
                        "output": build_log,
                    },
                },
            )
        return

    if cache_hit:
        _emit_json_line(out_stream, {"event": "cache_hit", "target_id": target["id"]})

    # Group tests in this target by their Python file so each file gets its own waveform & run dir.
    by_file: dict[str, list[dict[str, Any]]] = {}
    for t in tests:
        by_file.setdefault(str(t["file"]), []).append(t)

    out_dir = Path(manifest["out_dir"])
    sim = str(target["simulator"])
    sv_module = str(target["sv_module"])
    package_root = str(Path(__file__).resolve().parent.parent)

    for file_idx, (file_path, file_tests) in enumerate(by_file.items()):
        py_module = str(file_tests[0]["module"])
        file_stem = _sanitize_slug(Path(file_path).stem)
        group_slug = _sanitize_slug(f"{target['module']}_{target['id'][:8]}")

        py_paths = [str(Path(file_path).parent), package_root]
        existing_py = os.environ.get("PYTHONPATH")
        if existing_py:
            py_paths.append(existing_py)
        extra_env = {
            "ALCHITRY_SIM_MANIFEST": str(manifest_path.resolve()),
            "ALCHITRY_SIM_TARGET": str(target["id"]),
            "PYTHONPATH": os.pathsep.join(py_paths),
            "COCOTB_ANSI_OUTPUT": "0",
            "PYTHONUNBUFFERED": "1",
        }

        # Run each test case individually against the cached compiled target so
        # every test starts cleanly at 0 ns with its own waveform and console log.
        for case_idx, t in enumerate(file_tests):
            name = str(t["name"])
            case_slug = _sanitize_slug(name)
            run_dir = (
                out_dir
                / "run"
                / f"{target['id'][:12]}_{target_index}_{file_idx}_{case_idx}_{file_stem}"
            )
            run_dir.mkdir(parents=True, exist_ok=True)
            results_xml = run_dir / "results.xml"
            if results_xml.is_file():
                results_xml.unlink()
            sim_log_path = run_dir / "sim.log"

            wave_path: Path | None = None
            if trace != "none":
                ext = "fst" if trace == "fst" else "vcd"
                wave_name = f"{case_idx:03d}_{case_slug}_{group_slug}.{ext}"
                wave_path = out_dir / "waves" / file_stem / wave_name
                wave_path.parent.mkdir(parents=True, exist_ok=True)
                if wave_path.is_file():
                    wave_path.unlink()

            test_filter = f"^{re.escape(f'{py_module}.{name}')}$"
            test_args: list[str] = []
            if sim == "verilator" and wave_path is not None:
                test_args.extend(["--trace-file", wave_path.as_posix()])

            runner = get_runner(sim)
            crash_error: str | None = None
            actual_wave: Path | None = None

            def _invoke() -> None:
                nonlocal actual_wave
                with _isolated_fst_temp_dir(_is_windows() and trace != "none") as fst_tmp:
                    case_env = dict(extra_env)
                    if fst_tmp is not None:
                        tmp_overrides = _temp_dir_env(fst_tmp)
                        case_env.update(tmp_overrides)
                        _override_runner_env(runner, tmp_overrides)
                    runner.test(
                        test_module=py_module,
                        hdl_toplevel=sv_module,
                        hdl_toplevel_lang="verilog",
                        build_dir=build_dir,
                        test_dir=run_dir,
                        results_xml=str(results_xml),
                        test_filter=test_filter,
                        waves=(trace != "none"),
                        extra_env=case_env,
                        test_args=test_args,
                        log_file=sim_log_path,
                    )
                if sim == "icarus" and wave_path is not None:
                    actual_wave = _copy_icarus_waveform(
                        manifest, build_dir, sv_module, wave_path, trace
                    )
                elif wave_path is not None and wave_path.is_file():
                    actual_wave = wave_path

            try:
                # Icarus writes <build_dir>/<sv_module>.fst, so serialize Icarus runs sharing a build_dir.
                if sim == "icarus" and trace != "none":
                    with _build_lock(target["id"]):
                        _invoke()
                else:
                    _invoke()
            except BaseException as exc:
                crash_error = f"simulator process failed: {exc}"
                if sim == "icarus" and wave_path is not None:
                    with _build_lock(target["id"]):
                        actual_wave = _copy_icarus_waveform(
                            manifest, build_dir, sv_module, wave_path, trace
                        )
                elif wave_path is not None and wave_path.is_file():
                    actual_wave = wave_path

            sim_log = _read_text_lossy(sim_log_path)
            combined_log = (build_log + "\n" + sim_log).strip() if build_log else sim_log
            parsed = _parse_results_xml(results_xml, file_path, py_module, sim_log, actual_wave)

            if name in parsed:
                _emit_json_line(out_stream, {"event": "test_result", "report": parsed[name]})
            else:
                _emit_json_line(
                    out_stream,
                    {
                        "event": "test_result",
                        "report": {
                            "file": file_path,
                            "name": name,
                            "status": "errored",
                            "message": crash_error or "test did not produce a result (simulator crashed or exited early)",
                            "traceback": None,
                            "location": None,
                            "sim_time_ps": 0,
                            "wall_ms": 0,
                            "waveform": str(actual_wave)
                            if (actual_wave is not None and actual_wave.is_file())
                            else None,
                            "output": combined_log,
                        },
                    },
                )


def _cmd_run(manifest_arg: str, trace_override: str | None, jobs: int) -> int:
    real_stdout = sys.stdout
    logging.basicConfig(stream=sys.stderr, level=logging.WARNING, force=True)

    manifest_path = Path(manifest_arg)
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    trace = trace_override or str(manifest.get("trace", "fst"))
    targets = list(manifest.get("targets", []))

    package_root = str(Path(__file__).resolve().parent.parent)
    if package_root not in sys.path:
        sys.path.insert(0, package_root)
    for target in targets:
        for t in target.get("tests", []):
            parent = str(Path(t["file"]).resolve().parent)
            if parent not in sys.path:
                sys.path.insert(0, parent)

    with contextlib.redirect_stdout(sys.stderr):
        workers = max(1, min(jobs, len(targets) or 1))
        if workers == 1:
            for idx, target in enumerate(targets):
                _run_target(manifest_path, manifest, target, idx, trace, real_stdout)
        else:
            with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as executor:
                futures = [
                    executor.submit(
                        _run_target, manifest_path, manifest, target, idx, trace, real_stdout
                    )
                    for idx, target in enumerate(targets)
                ]
                for future in concurrent.futures.as_completed(futures):
                    future.result()

    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="python -m alchitry.runner")
    subparsers = parser.add_subparsers(dest="command", required=True)

    collect_parser = subparsers.add_parser("collect")
    collect_parser.add_argument("files", nargs="+")

    run_parser = subparsers.add_parser("run")
    run_parser.add_argument("--manifest", required=True)
    run_parser.add_argument("--trace", choices=["fst", "vcd", "none"], default=None)
    run_parser.add_argument("--jobs", type=int, default=1)

    args = parser.parse_args(argv)
    if args.command == "collect":
        return _cmd_collect(args.files)
    if args.command == "run":
        return _cmd_run(args.manifest, args.trace, args.jobs)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
