from __future__ import annotations

import unittest
from dataclasses import dataclass
from typing import Any

from alchitry import LucidView, ReadOnlyPortError


@dataclass
class FakeHandle:
    bits: int
    value: Any = 0


class FakeDut:
    def __init__(self, **ports: FakeHandle) -> None:
        for name, handle in ports.items():
            setattr(self, name, handle)


class TestLucidView(unittest.TestCase):
    def test_array_and_bit_slicing_round_trip(self) -> None:
        dut = FakeDut(
            io_button=FakeHandle(bits=5, value=0),
            io_led=FakeHandle(bits=24, value=0),
            L_in=FakeHandle(bits=1, value=0),
            out=FakeHandle(bits=8, value=0b1010_0101),
        )
        ports = [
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
        io = LucidView(dut, ports)

        io.io_button[0].value = 1
        io.io_button[3].value = 1
        self.assertEqual(dut.io_button.value, 0b01001)
        self.assertEqual(io.io_button[0].value, 1)
        self.assertEqual(io.io_button[1].value, 0)
        self.assertEqual(io.io_button[3].value, 1)
        self.assertEqual(len(io.io_button), 5)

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

        io.in_.value = 1
        self.assertEqual(dut.L_in.value, 1)
        self.assertEqual(io["in"].value, 1)

        self.assertEqual(int(io.out.value), 0xA5)
        self.assertEqual(io.out[0].value, 1)
        self.assertEqual(io.out[1].value, 0)
        with self.assertRaises(ReadOnlyPortError):
            io.out.value = 0
        with self.assertRaises(ReadOnlyPortError):
            io.out[0].value = 0

    def test_struct_and_signed_members_and_bounds_checks(self) -> None:
        dut = FakeDut(pkt=FakeHandle(bits=16, value=0), sval=FakeHandle(bits=4, value=0))
        ports = [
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
        io = LucidView(dut, ports)

        io.pkt.header.value = 0xAB
        io.pkt.payload[0].value = -3
        io.pkt.payload[1].value = 5
        self.assertEqual(dut.pkt.value, 0xAB5D)
        self.assertEqual(int(io.pkt.header.value), 0xAB)
        self.assertEqual(int(io.pkt.payload[0].value), -3)
        self.assertEqual(io.pkt.payload[0].value.to_signed(), -3)
        self.assertEqual(io.pkt.payload[0].value.to_unsigned(), 0xD)
        self.assertEqual(int(io.pkt.payload[1].value), 5)

        io.sval.value = -8
        self.assertEqual(dut.sval.value, 0b1000)
        self.assertEqual(io.sval.value, -8)
        self.assertEqual(io.sval.value.to_signed(), -8)
        self.assertEqual(io.sval.value.to_unsigned(), 8)

        with self.assertRaises(ValueError):
            io.sval.value = 8
        with self.assertRaises(ValueError):
            io.sval.value = -9
        with self.assertRaises(ValueError):
            io.pkt.header.value = 256
        with self.assertRaises(ValueError):
            io.pkt.header.value = -1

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


if __name__ == "__main__":
    unittest.main()
