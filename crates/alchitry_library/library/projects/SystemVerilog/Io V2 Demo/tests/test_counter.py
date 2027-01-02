import cocotb
from cocotb.triggers import ClockCycles, ReadOnly, RisingEdge
import alchitry


@alchitry.target("decimal_counter")
@cocotb.test()
async def counts_zero_to_nine_and_wraps(dut):
    alchitry.clock(dut.clk, "100MHz")
    dut.rst.value = 1
    dut.inc.value = 0
    await ClockCycles(dut.clk, 2)
    dut.rst.value = 0
    dut.inc.value = 1
    await ClockCycles(dut.clk, 9)
    await ReadOnly()
    assert int(dut.value.value) == 9
    assert int(dut.ovf.value) == 1
    await RisingEdge(dut.clk)
    await ReadOnly()
    assert int(dut.value.value) == 0, "decimal counter should wrap from 9 to 0"
