from __future__ import annotations

import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from alchitry import runner


class TestRunnerHelpers(unittest.TestCase):
    def test_filter_log_strips_harmless_icarus_warnings_and_normalizes_crlf(self) -> None:
        raw = (
            "line 1\r\n"
            "foo.sv:12: sorry: constant selects in always_* processes are not currently supported\r\n"
            "line 2\r\n"
        )
        self.assertEqual(runner._filter_log(raw), "line 1\nline 2")

    def test_verilator_build_args_includes_trace_fst_only_when_requested(self) -> None:
        fst_args = runner._verilator_build_args("fst")
        vcd_args = runner._verilator_build_args("vcd")
        none_args = runner._verilator_build_args("none")

        self.assertIn("--trace-fst", fst_args)
        self.assertNotIn("--trace-fst", vcd_args)
        self.assertNotIn("--trace-fst", none_args)
        self.assertEqual(fst_args[1:], vcd_args)
        self.assertIn("-Wno-WIDTH", vcd_args)

    def test_verilator_safe_build_dir_avoids_spaces_when_tempdir_is_space_free(self) -> None:
        clean = Path("/tmp/alchitry_out")
        self.assertEqual(
            runner._verilator_safe_build_dir(clean, "tgt1"),
            clean / "build" / "tgt1",
        )

        spaced_a = Path("/tmp/dir with spaces")
        spaced_b = Path("/tmp/other dir with spaces")
        with mock.patch("alchitry.runner.tempfile.gettempdir", return_value="/tmp"):
            relocated_a = runner._verilator_safe_build_dir(spaced_a, "tgt1")
            relocated_b = runner._verilator_safe_build_dir(spaced_b, "tgt1")
            self.assertNotIn(" ", str(relocated_a))
            self.assertEqual(relocated_a.parent.parent, Path("/tmp/alchitry-verilator-build"))
            self.assertEqual(relocated_a.name, "tgt1")
            self.assertEqual(relocated_a, runner._verilator_safe_build_dir(spaced_a, "tgt1"))
            self.assertNotEqual(relocated_a, relocated_b)

        with mock.patch("alchitry.runner.tempfile.gettempdir", return_value="/tmp/also spaces"):
            self.assertEqual(
                runner._verilator_safe_build_dir(spaced_a, "tgt1"),
                spaced_a / "build" / "tgt1",
            )

    def test_extract_traceback_prefers_test_file_and_falls_back_cleanly(self) -> None:
        log = "\n".join(
            [
                "0.00ns INFO     cocotb.regression   running tb.test_first (1/2)",
                "0.00ns INFO     cocotb.regression   tb.test_first passed",
                "0.00ns INFO     cocotb.regression   running tb.test_second (2/2)",
                "       Traceback (most recent call last):",
                '         File "/proj/tests/tb.py", line 42, in test_second',
                "           check()",
                '         File "/proj/helpers.py", line 9, in check',
                "           assert False, 'boom'",
                "       AssertionError: boom",
                "0.00ns INFO     cocotb.regression   tb.test_second failed",
            ]
        )
        tb, loc = runner._extract_traceback(log, "tb.test_second", "/proj/tests/tb.py")
        assert tb is not None
        self.assertTrue(tb.startswith("Traceback (most recent call last):"))
        self.assertIn("AssertionError: boom", tb)
        self.assertEqual(loc, ["/proj/tests/tb.py", 42])

        # When test_file doesn't match any frame, falls back to the last frame.
        _, fallback = runner._extract_traceback(log, "tb.test_second", "/other/file.py")
        self.assertEqual(fallback, ["/proj/helpers.py", 9])

        # No traceback in section returns (None, None).
        self.assertEqual(
            runner._extract_traceback(log, "tb.test_first", "/proj/tests/tb.py"),
            (None, None),
        )

    def test_parse_results_xml_handles_statuses_timing_waveform_and_invalid_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            self.assertEqual(
                runner._parse_results_xml(tmp_path / "missing.xml", "tb.py", "tb", "", None),
                {},
            )

            corrupt = tmp_path / "corrupt.xml"
            corrupt.write_text("<not valid xml", encoding="utf-8")
            self.assertEqual(
                runner._parse_results_xml(corrupt, "tb.py", "tb", "", None),
                {},
            )

            wave = tmp_path / "wave.fst"
            wave.write_bytes(b"fst")
            missing_wave = tmp_path / "missing.fst"

            xml_path = tmp_path / "results.xml"
            xml_path.write_text(
                """<?xml version="1.0" encoding="utf-8"?>
<testsuites>
  <testsuite name="all">
    <testcase name="t_pass" classname="tb" file="/proj/tb.py" lineno="10" time="0.125" sim_time_ns="2.5" />
    <testcase name="t_skip" classname="tb" file="/proj/tb.py" lineno="20" time="0.0" sim_time_ns="0">
      <skipped message="not supported" />
    </testcase>
    <testcase name="t_fail" classname="tb" file="/proj/tb.py" lineno="30" time="0.5" sim_time_ns="10.0">
      <failure type="AssertionError" message="bad value" />
    </testcase>
    <testcase name="t_sim_err" classname="tb" file="/proj/tb.py" lineno="40">
      <failure type="SimFailure" message="SimFailure" />
    </testcase>
    <testcase name="t_err" classname="tb" file="/proj/tb.py" lineno="50">
      <error message="unexpected crash" />
    </testcase>
  </testsuite>
</testsuites>
""",
                encoding="utf-8",
            )
            log = "\n".join(
                [
                    "0.00ns INFO cocotb.regression running tb.t_fail (1/1)",
                    "  Traceback (most recent call last):",
                    '    File "/proj/tb.py", line 35, in t_fail',
                    "      assert False",
                    "  AssertionError: bad value",
                    "0.00ns INFO cocotb.regression tb.t_fail failed",
                ]
            )
            reports = runner._parse_results_xml(xml_path, "/proj/tb.py", "tb", log, wave)

            self.assertEqual(reports["t_pass"]["status"], "passed")
            self.assertEqual(reports["t_pass"]["wall_ms"], 125)
            self.assertEqual(reports["t_pass"]["sim_time_ps"], 2500)
            self.assertEqual(reports["t_pass"]["location"], ["/proj/tb.py", 10])
            self.assertEqual(reports["t_pass"]["waveform"], str(wave))

            self.assertEqual(reports["t_skip"]["status"], "skipped")
            self.assertEqual(reports["t_skip"]["message"], "not supported")

            self.assertEqual(reports["t_fail"]["status"], "failed")
            self.assertEqual(reports["t_fail"]["message"], "AssertionError: bad value")
            self.assertEqual(reports["t_fail"]["location"], ["/proj/tb.py", 35])
            self.assertIsNotNone(reports["t_fail"]["traceback"])

            self.assertEqual(reports["t_sim_err"]["status"], "errored")
            self.assertEqual(reports["t_sim_err"]["message"], "SimFailure")

            self.assertEqual(reports["t_err"]["status"], "errored")
            self.assertEqual(reports["t_err"]["message"], "unexpected crash")

            # Non-existent waveform path is reported as None.
            reports_no_wave = runner._parse_results_xml(
                xml_path, "/proj/tb.py", "tb", log, missing_wave
            )
            self.assertIsNone(reports_no_wave["t_pass"]["waveform"])

    def test_sanitize_slug_and_read_text_lossy(self) -> None:
        self.assertEqual(runner._sanitize_slug("hello world/a:b"), "hello_world_a_b")
        self.assertEqual(runner._sanitize_slug("!!!"), "group")

        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "nope.log"
            self.assertEqual(runner._read_text_lossy(missing), "")

            log_file = Path(tmp) / "sim.log"
            log_file.write_bytes(
                b"ok\xff\r\nsorry: constant selects in always_* processes are not currently supported\r\nend\n"
            )
            self.assertEqual(runner._read_text_lossy(log_file), "ok\ufffd\nend")

    def test_copy_icarus_waveform_fst_vcd_and_missing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            build_dir = tmp_path / "build"
            build_dir.mkdir()
            wave_fst = tmp_path / "out" / "top.fst"
            manifest = {"toolchain": {"root": str(tmp_path / "tc")}}

            # Missing source returns None.
            self.assertIsNone(
                runner._copy_icarus_waveform(manifest, build_dir, "top", wave_fst, "fst")
            )

            src_fst = build_dir / "top.fst"
            src_fst.write_bytes(b"fst-data")
            copied = runner._copy_icarus_waveform(manifest, build_dir, "top", wave_fst, "fst")
            self.assertEqual(copied, wave_fst)
            self.assertEqual(wave_fst.read_bytes(), b"fst-data")

            # VCD conversion via toolchain fst2vcd fallback.
            tc_bin = tmp_path / "tc" / "bin"
            tc_bin.mkdir(parents=True)
            fake_fst2vcd = tc_bin / "fst2vcd"
            fake_fst2vcd.write_text("#!/bin/sh\n", encoding="utf-8")
            wave_vcd = tmp_path / "out" / "top.vcd"
            with (
                mock.patch("alchitry.runner.shutil.which", return_value=None),
                mock.patch("alchitry.runner.subprocess.run") as run_mock,
            ):
                converted = runner._copy_icarus_waveform(
                    manifest, build_dir, "top", wave_vcd, "vcd"
                )
                self.assertEqual(converted, wave_vcd)
                run_mock.assert_called_once_with(
                    [str(fake_fst2vcd), "-f", str(src_fst), "-o", str(wave_vcd)],
                    check=True,
                    stdout=runner.subprocess.DEVNULL,
                    stderr=runner.subprocess.DEVNULL,
                )

            # Unknown trace mode returns None.
            self.assertIsNone(
                runner._copy_icarus_waveform(manifest, build_dir, "top", wave_fst, "none")
            )


if __name__ == "__main__":
    unittest.main()
