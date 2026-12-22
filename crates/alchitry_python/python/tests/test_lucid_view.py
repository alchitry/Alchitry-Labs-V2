from __future__ import annotations

import sys
import unittest
from dataclasses import dataclass
from typing import Any
from unittest import mock

from alchitry import LucidValue, LucidView, ReadOnlyPortError
from alchitry.lucid import _PortState, _encode_value

lucid_mod = sys.modules["alchitry.lucid"]


@dataclass
class FakeHandle:
    bits: int
    value: Any = 0


class FakeDut:
    def __init__(self, **ports: FakeHandle) -> None:
        for name, handle in ports.items():
            setattr(self, name, handle)


class FakeCocotbLogic:
    def __init__(self, binstr: str, resolvable: bool = True) -> None:
        self._binstr = binstr
        self.is_resolvable = resolvable

    def __int__(self) -> int:
        return int(self._binstr, 2)

    def __str__(self) -> str:
        return self._binstr


def _basic_ports() -> list[dict[str, Any]]:
    return [
        {
            "lucid_name": "io_button",
            "sv_name": "io_button",
            "direction": "input",
            "signed": False,
            "bits": 5,
            "layout": {"kind": "bits"},
        },
        {
            "lucid_name": "io_led",
            "sv_name": "io_led",
            "direction": "input",
            "signed": False,
            "bits": 24,
            "layout": {
                "kind": "array",
                "len": 3,
                "stride": 8,
                "elem": {"kind": "bits"},
            },
        },
        {
            "lucid_name": "in",
            "sv_name": "L_in",
            "direction": "input",
            "signed": False,
            "bits": 1,
            "layout": {"kind": "bits"},
        },
        {
            "lucid_name": "out",
            "sv_name": "out",
            "direction": "output",
            "signed": False,
            "bits": 8,
            "layout": {"kind": "bits"},
        },
    ]


def _struct_and_signed_ports() -> list[dict[str, Any]]:
    return [
        {
            "lucid_name": "pkt",
            "sv_name": "pkt",
            "direction": "input",
            "signed": False,
            "bits": 16,
            "layout": {
                "kind": "struct",
                "members": [
                    ["header", 8, 8, False, {"kind": "bits"}],
                    [
                        "payload",
                        0,
                        8,
                        True,
                        {
                            "kind": "array",
                            "len": 2,
                            "stride": 4,
                            "elem": {"kind": "bits"},
                        },
                    ],
                ],
            },
        },
        {
            "lucid_name": "sval",
            "sv_name": "sval",
            "direction": "input",
            "signed": True,
            "bits": 4,
            "layout": {"kind": "bits"},
        },
    ]


class TestLucidView(unittest.TestCase):
    def _make_basic_io(self) -> tuple[FakeDut, LucidView]:
        dut = FakeDut(
            io_button=FakeHandle(bits=5, value=0),
            io_led=FakeHandle(bits=24, value=0),
            L_in=FakeHandle(bits=1, value=0),
            out=FakeHandle(bits=8, value=0b1010_0101),
        )
        return dut, LucidView(dut, _basic_ports())

    def _make_struct_io(self) -> tuple[FakeDut, LucidView]:
        dut = FakeDut(pkt=FakeHandle(bits=16, value=0), sval=FakeHandle(bits=4, value=0))
        return dut, LucidView(dut, _struct_and_signed_ports())

    # --- Split from test_array_and_bit_slicing_round_trip ---

    def test_bit_slicing_round_trip(self) -> None:
        dut, io = self._make_basic_io()
        io.io_button[0].value = 1
        io.io_button[3].value = 1
        self.assertEqual(dut.io_button.value, 0b01001)
        self.assertEqual(io.io_button[0].value, 1)
        self.assertEqual(io.io_button[1].value, 0)
        self.assertEqual(io.io_button[3].value, 1)
        self.assertEqual(len(io.io_button), 5)

    def test_array_slicing_round_trip(self) -> None:
        dut, io = self._make_basic_io()
        self.assertEqual(len(io.io_led), 3)
        io.io_led[0].value = 0xAA
        io.io_led[1].value = 0x55
        io.io_led[2].value = 0xF0
        self.assertEqual(dut.io_led.value, 0xF055AA)
        self.assertEqual(int(io.io_led[0].value), 0xAA)
        self.assertEqual(int(io.io_led[1].value), 0x55)
        self.assertEqual(int(io.io_led[2].value), 0xF0)
        self.assertEqual(io.io_led[2][7].value, 1)
        self.assertEqual(io.io_led[2][0].value, 0)

    def test_keyword_port_alias_and_subscript_access(self) -> None:
        dut, io = self._make_basic_io()
        io.in_.value = 1
        self.assertEqual(dut.L_in.value, 1)
        self.assertEqual(io["in"].value, 1)

    def test_output_port_is_readable_and_rejects_writes(self) -> None:
        _, io = self._make_basic_io()
        self.assertEqual(int(io.out.value), 0xA5)
        self.assertEqual(io.out[0].value, 1)
        self.assertEqual(io.out[1].value, 0)
        with self.assertRaises(ReadOnlyPortError):
            io.out.value = 0
        with self.assertRaises(ReadOnlyPortError):
            io.out[0].value = 0

    # --- Split from test_struct_and_signed_members_and_bounds_checks ---

    def test_struct_members_and_nested_signed_arrays(self) -> None:
        dut, io = self._make_struct_io()
        io.pkt.header.value = 0xAB
        io.pkt.payload[0].value = -3
        io.pkt.payload[1].value = 5
        self.assertEqual(dut.pkt.value, 0xAB5D)
        self.assertEqual(int(io.pkt.header.value), 0xAB)
        self.assertEqual(int(io.pkt.payload[0].value), -3)
        self.assertEqual(io.pkt.payload[0].value.to_signed(), -3)
        self.assertEqual(io.pkt.payload[0].value.to_unsigned(), 0xD)
        self.assertEqual(int(io.pkt.payload[1].value), 5)

    def test_signed_port_two_complement_round_trip(self) -> None:
        dut, io = self._make_struct_io()
        io.sval.value = -8
        self.assertEqual(dut.sval.value, 0b1000)
        self.assertEqual(io.sval.value, -8)
        self.assertEqual(io.sval.value.to_signed(), -8)
        self.assertEqual(io.sval.value.to_unsigned(), 8)

    def test_value_assignment_enforces_signed_and_unsigned_bounds(self) -> None:
        _, io = self._make_struct_io()
        with self.assertRaises(ValueError):
            io.sval.value = 8
        with self.assertRaises(ValueError):
            io.sval.value = -9
        with self.assertRaises(ValueError):
            io.pkt.header.value = 256
        with self.assertRaises(ValueError):
            io.pkt.header.value = -1

    def test_array_and_bit_indexing_enforces_bounds(self) -> None:
        _, io = self._make_struct_io()
        with self.assertRaises(IndexError):
            _ = io.pkt.payload[2]
        with self.assertRaises(IndexError):
            _ = io.sval[4]

    def test_four_state_values(self) -> None:
        dut = FakeDut(bus=FakeHandle(bits=4, value="10xz"))
        ports = [
            {
                "lucid_name": "bus",
                "sv_name": "bus",
                "direction": "input",
                "signed": False,
                "bits": 4,
                "layout": {"kind": "bits"},
            }
        ]
        io = LucidView(dut, ports)
        self.assertFalse(io.bus.value.is_resolvable)
        self.assertEqual(io.bus[3].value, 1)
        self.assertEqual(io.bus[2].value, 0)
        self.assertFalse(io.bus[1].value.is_resolvable)
        io.bus[1].value = 1
        self.assertEqual(dut.bus.value, "101z")

    # --- Additional LucidHandle & LucidView coverage ---

    def test_handle_negative_indexing_and_type_errors(self) -> None:
        dut, io = self._make_basic_io()
        io.io_button[-1].value = 1
        self.assertEqual(dut.io_button.value, 0b10000)
        self.assertEqual(io.io_button[-1].value, 1)

        io.io_led[-1].value = 0xCD
        self.assertEqual(int(io.io_led[2].value), 0xCD)

        with self.assertRaises(IndexError):
            _ = io.io_button[-6]
        with self.assertRaises(IndexError):
            _ = io.io_led[-4]
        with self.assertRaises(TypeError):
            _ = io.io_button[True]  # type: ignore[index]
        with self.assertRaises(TypeError):
            _ = io.io_button["0"]  # type: ignore[index]

    def test_struct_handle_errors_keyword_aliasing_and_metadata(self) -> None:
        dut = FakeDut(
            s=FakeHandle(bits=10, value=0),
            s_collide=FakeHandle(bits=4, value=0),
        )
        ports = [
            {
                "lucid_name": "s",
                "sv_name": "s",
                "direction": "input",
                "signed": False,
                "bits": 10,
                "layout": {
                    "kind": "struct",
                    "members": [
                        ["from", 0, 8, False, {"kind": "bits"}],
                        ["class", 8, 2, False, {"kind": "bits"}],
                    ],
                },
            },
            {
                "lucid_name": "s_collide",
                "sv_name": "s_collide",
                "direction": "input",
                "signed": False,
                "bits": 4,
                "layout": {
                    "kind": "struct",
                    "members": [
                        ["in", 0, 2, False, {"kind": "bits"}],
                        ["in_", 2, 2, False, {"kind": "bits"}],
                    ],
                },
            },
        ]
        io = LucidView(dut, ports)
        self.assertEqual(io.s.direction, "input")
        self.assertEqual(io.s.bits, 10)
        self.assertFalse(io.s.signed)
        self.assertIn("from_", dir(io.s))
        self.assertIn("LucidHandle('s'", repr(io.s))

        io.s.from_.value = 0x5A
        io.s.class_.value = 0b11
        self.assertEqual(dut.s.value, (0b11 << 8) | 0x5A)

        # When `in_` is explicitly declared, it keeps its own member rather than aliasing `in`.
        io.s_collide.in_.value = 0b10
        self.assertEqual(dut.s_collide.value, 0b1000)

        with self.assertRaises(TypeError):
            _ = len(io.s)
        with self.assertRaises(TypeError):
            _ = io.s[0]
        with self.assertRaises(AttributeError):
            _ = io.s.missing

    def test_port_state_pending_cache_across_same_and_next_sim_phase(self) -> None:
        # Simulate cocotb's read-modify-write behavior where raw.value lags until the next delta.
        class LaggingHandle:
            def __init__(self) -> None:
                self._value = 0
                self.written: list[Any] = []

            @property
            def value(self) -> int:
                return self._value

            @value.setter
            def value(self, v: Any) -> None:
                self.written.append(v)

        raw = LaggingHandle()
        state = _PortState(raw, "bus", "input", 8)

        with mock.patch.object(lucid_mod, "_sim_phase_key", return_value=(10, 1)):
            state.write_slice(0, 4, "1010")
            state.write_slice(4, 4, "0101")
            self.assertEqual(state.read_bits(), "01011010")
            self.assertEqual(raw.written, [0b00001010, 0b01011010])

        # Once phase changes, cache invalidates and reads fresh raw.value.
        raw._value = 0b11110000
        with mock.patch.object(lucid_mod, "_sim_phase_key", return_value=(20, 2)):
            self.assertEqual(state.read_bits(), "11110000")

    def test_lucid_view_collision_avoidance_dut_property_and_errors(self) -> None:
        dut = FakeDut(
            L_in=FakeHandle(bits=1, value=0),
            in_=FakeHandle(bits=1, value=1),
        )
        ports = [
            {
                "lucid_name": "in",
                "sv_name": "L_in",
                "direction": "input",
                "signed": False,
                "bits": 1,
                "layout": {"kind": "bits"},
            },
            {
                "lucid_name": "in_",
                "sv_name": "in_",
                "direction": "input",
                "signed": False,
                "bits": 1,
                "layout": {"kind": "bits"},
            },
        ]
        io = LucidView(dut, ports)
        self.assertIs(io.dut, dut)
        # Explicit `in_` port is not overwritten by keyword alias for `in`.
        self.assertEqual(io.in_.value, 1)
        self.assertEqual(io["in"].value, 0)
        self.assertIn("in_", dir(io))

        with self.assertRaises(AttributeError):
            _ = io.nonexistent
        with self.assertRaises(KeyError):
            _ = io["nonexistent"]
        with self.assertRaises(AttributeError):
            io.in_ = 0  # type: ignore[misc]


class TestLucidValueAndEncoding(unittest.TestCase):
    def test_lucid_value_rejects_empty_and_handles_underscores_and_case(self) -> None:
        with self.assertRaises(ValueError):
            LucidValue("")
        with self.assertRaises(ValueError):
            LucidValue("___")

        v = LucidValue("10_10")
        self.assertEqual(v.binstr, "1010")
        self.assertEqual(v.bits, 4)
        self.assertTrue(v.is_resolvable)
        self.assertEqual(int(v), 10)
        self.assertEqual(v.__index__(), 10)
        self.assertTrue(bool(v))
        self.assertFalse(bool(LucidValue("0000")))

    def test_lucid_value_arithmetic_bitwise_and_comparisons(self) -> None:
        a = LucidValue("0101")  # 5
        b = LucidValue("0011")  # 3
        neg = LucidValue("1101", signed=True)  # -3

        self.assertEqual(a + b, 8)
        self.assertEqual(a + 2, 7)
        self.assertEqual(2 + a, 7)
        self.assertEqual(a - b, 2)
        self.assertEqual(10 - a, 5)
        self.assertEqual(a & b, 1)
        self.assertEqual(a | b, 7)
        self.assertEqual(a ^ b, 6)
        self.assertEqual(a << 1, 10)
        self.assertEqual(a >> 1, 2)
        self.assertEqual(~a, -6)

        self.assertTrue(a == 5)
        self.assertTrue(a != 4)
        self.assertTrue(a == LucidValue("0101"))
        self.assertTrue(a == "0101")
        self.assertTrue(LucidValue("1") == True)  # noqa: E712
        self.assertTrue(a == FakeCocotbLogic("0101", True))
        self.assertFalse(a == object())
        self.assertTrue(a != object())

        self.assertTrue(neg < b <= a)
        self.assertTrue(a > b >= neg)
        self.assertTrue(neg < 0 < a)

        with self.assertRaises(TypeError):
            _ = a + "1"
        with self.assertRaises(TypeError):
            _ = a < "0101"

    def test_lucid_value_four_state_formatting_and_repr(self) -> None:
        x = LucidValue("10XZ")
        self.assertFalse(x.is_resolvable)
        with self.assertRaises(ValueError):
            x.to_unsigned()
        with self.assertRaises(ValueError):
            x.to_signed()

        self.assertTrue(x == "10_xz")
        self.assertTrue(x == LucidValue("10xz"))
        self.assertTrue(x == FakeCocotbLogic("10XZ", False))
        self.assertFalse(x == 10)
        self.assertEqual(str(x), "10xz")
        self.assertEqual(format(x, ""), "10xz")
        self.assertEqual(format(x, ">6"), "  10xz")
        self.assertEqual(repr(x), "LucidValue('10xz', bits=4, signed=False)")

        r = LucidValue("1010")
        self.assertEqual(format(r, "02x"), "0a")
        self.assertEqual(repr(r), "LucidValue(10, bits=4, signed=False)")

    def test_encode_value_edge_cases(self) -> None:
        # Booleans and ints
        self.assertEqual(_encode_value(True, 4, False, "p"), "0001")
        self.assertEqual(_encode_value(False, 4, False, "p"), "0000")
        self.assertEqual(_encode_value(-1, 4, True, "p"), "1111")

        # LucidValue: resolvable, 4-state, and width overflow
        self.assertEqual(_encode_value(LucidValue("11"), 4, False, "p"), "0011")
        self.assertEqual(_encode_value(LucidValue("xz"), 4, False, "p"), "00xz")
        with self.assertRaises(ValueError):
            _encode_value(LucidValue("10101"), 4, False, "p")

        # Bit strings: valid, padded, invalid chars, empty, too wide
        self.assertEqual(_encode_value("1_xZ", 4, False, "p"), "01xz")
        with self.assertRaises(ValueError):
            _encode_value("", 4, False, "p")
        with self.assertRaises(ValueError):
            _encode_value("102", 4, False, "p")
        with self.assertRaises(ValueError):
            _encode_value("10101", 4, False, "p")

        # Cocotb-like Logic objects and unsupported types
        self.assertEqual(_encode_value(FakeCocotbLogic("1x"), 4, False, "p"), "001x")
        with self.assertRaises(ValueError):
            _encode_value(FakeCocotbLogic("10101"), 4, False, "p")
        with self.assertRaises(TypeError):
            _encode_value(3.14, 4, False, "p")


if __name__ == "__main__":
    unittest.main()
