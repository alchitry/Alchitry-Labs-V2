from __future__ import annotations

import json
import os
import tempfile
import unittest
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

import alchitry
from alchitry import (
    TargetSpec,
    _parse_frequency_hz,
    _period_for_frequency,
    _unwrap_signal,
    current_target,
    lucid,
    manifest,
    target,
)


class TestInitHelpers(unittest.TestCase):
    def setUp(self) -> None:
        alchitry._MANIFEST_CACHE = None

    def tearDown(self) -> None:
        alchitry._MANIFEST_CACHE = None

    def test_target_decorator_attaches_spec_directly_and_to_wrapped_func(self) -> None:
        @target("counter", simulator="verilator", WIDTH=8)
        def direct_fn() -> None:
            pass

        spec = getattr(direct_fn, "_alchitry_target")
        self.assertEqual(spec, TargetSpec(module="counter", params={"WIDTH": 8}, simulator="verilator"))

        def inner() -> None:
            pass

        wrapper = SimpleNamespace(func=inner)
        decorated = target("alu", BITS=16)(wrapper)
        self.assertIs(decorated, wrapper)
        expected = TargetSpec(module="alu", params={"BITS": 16}, simulator=None)
        self.assertEqual(getattr(wrapper, "_alchitry_target"), expected)
        self.assertEqual(getattr(inner, "_alchitry_target"), expected)

    def test_manifest_loads_caches_and_reloads_on_path_change(self) -> None:
        with mock.patch.dict(os.environ, {}, clear=True):
            with self.assertRaises(RuntimeError):
                manifest()

        with tempfile.TemporaryDirectory() as tmp:
            p1 = Path(tmp) / "m1.json"
            p2 = Path(tmp) / "m2.json"
            p1.write_text(json.dumps({"targets": [{"id": "t1"}]}), encoding="utf-8")
            p2.write_text(json.dumps({"targets": [{"id": "t2"}]}), encoding="utf-8")

            with mock.patch.dict(os.environ, {"ALCHITRY_SIM_MANIFEST": str(p1)}, clear=True):
                first = manifest()
                self.assertEqual(first, {"targets": [{"id": "t1"}]})
                # Overwriting on disk still returns cached object while path is unchanged.
                p1.write_text(json.dumps({"targets": [{"id": "changed"}]}), encoding="utf-8")
                self.assertIs(manifest(), first)

            with mock.patch.dict(os.environ, {"ALCHITRY_SIM_MANIFEST": str(p2)}, clear=True):
                second = manifest()
                self.assertEqual(second, {"targets": [{"id": "t2"}]})

    def test_current_target_lookup_single_fallback_and_missing_error(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            single_path = Path(tmp) / "single.json"
            single_path.write_text(
                json.dumps({"targets": [{"id": "only", "ports": []}]}),
                encoding="utf-8",
            )
            with mock.patch.dict(os.environ, {"ALCHITRY_SIM_MANIFEST": str(single_path)}, clear=True):
                self.assertEqual(current_target()["id"], "only")

            multi_path = Path(tmp) / "multi.json"
            multi_path.write_text(
                json.dumps(
                    {
                        "targets": [
                            {"id": "t1", "ports": []},
                            {"id": "t2", "ports": []},
                        ]
                    }
                ),
                encoding="utf-8",
            )
            with mock.patch.dict(
                os.environ,
                {"ALCHITRY_SIM_MANIFEST": str(multi_path), "ALCHITRY_SIM_TARGET": "t2"},
                clear=True,
            ):
                self.assertEqual(current_target()["id"], "t2")

            with mock.patch.dict(
                os.environ,
                {"ALCHITRY_SIM_MANIFEST": str(multi_path), "ALCHITRY_SIM_TARGET": "missing"},
                clear=True,
            ):
                with self.assertRaises(RuntimeError):
                    current_target()

    def test_lucid_uses_explicit_or_manifest_ports(self) -> None:
        dut = SimpleNamespace(clk=SimpleNamespace(value=1))
        ports = [
            {
                "lucid_name": "clk",
                "sv_name": "clk",
                "direction": "input",
                "signed": False,
                "bits": 1,
                "layout": {"kind": "bits"},
            }
        ]
        view = lucid(dut, ports=ports)
        self.assertEqual(view.clk.value, 1)

        with tempfile.TemporaryDirectory() as tmp:
            mpath = Path(tmp) / "manifest.json"
            mpath.write_text(
                json.dumps({"targets": [{"id": "t1", "ports": ports}]}),
                encoding="utf-8",
            )
            with mock.patch.dict(os.environ, {"ALCHITRY_SIM_MANIFEST": str(mpath)}, clear=True):
                from_manifest = lucid(dut)
                self.assertEqual(from_manifest.clk.value, 1)

    def test_parse_frequency_hz_units_types_and_errors(self) -> None:
        self.assertEqual(_parse_frequency_hz(100), Decimal("100"))
        self.assertEqual(_parse_frequency_hz(12.5), Decimal("12.5"))
        self.assertEqual(_parse_frequency_hz(Decimal("500")), Decimal("500"))
        self.assertEqual(_parse_frequency_hz("100"), Decimal("100"))
        self.assertEqual(_parse_frequency_hz("100 Hz"), Decimal("100"))
        self.assertEqual(_parse_frequency_hz("2.5kHz"), Decimal("2500.0"))
        self.assertEqual(_parse_frequency_hz("100 MHz"), Decimal("100000000"))
        self.assertEqual(_parse_frequency_hz("1.5GHz"), Decimal("1500000000.0"))

        for bad in ("", "abc", "-10MHz", "10THz", "0", 0, -5, Decimal("-1")):
            with self.assertRaises(ValueError, msg=f"expected ValueError for {bad!r}"):
                _parse_frequency_hz(bad)  # type: ignore[arg-type]

        with self.assertRaises(TypeError):
            _parse_frequency_hz([100])  # type: ignore[arg-type]

    def test_period_for_frequency_selects_clean_units_and_rounds_fallback(self) -> None:
        self.assertEqual(_period_for_frequency("100MHz"), (10, "ns"))
        self.assertEqual(_period_for_frequency("50MHz"), (20, "ns"))
        self.assertEqual(_period_for_frequency("1GHz"), (1000, "ps"))
        self.assertEqual(_period_for_frequency("400MHz"), (2500, "ps"))
        self.assertEqual(_period_for_frequency("33.333333MHz"), (30000, "ps"))
        self.assertEqual(_period_for_frequency("1000GHz"), (1000, "fs"))
        # Frequency too high for >= 2 fs falls back to rounded ps clamped to >= 2.
        self.assertEqual(_period_for_frequency("1000000GHz"), (2, "ps"))

    def test_unwrap_signal_returns_raw_or_original(self) -> None:
        raw = object()
        wrapped = SimpleNamespace(_raw=raw)
        self.assertIs(_unwrap_signal(wrapped), raw)
        self.assertIs(_unwrap_signal(raw), raw)


if __name__ == "__main__":
    unittest.main()
