import cocotb
from cocotb.triggers import ClockCycles, ReadOnly, RisingEdge
import alchitry


@alchitry.target("counter", SIZE=4, DIV=0)
@cocotb.test()
async def counts_and_wraps(dut):
    alchitry.clock(dut.clk, "100MHz")
    dut.rst.value = 1
    await ClockCycles(dut.clk, 2)
    dut.rst.value = 0
    await ClockCycles(dut.clk, 15)
    await ReadOnly()
    assert int(dut.value.value) == 15
    await RisingEdge(dut.clk)
    await ReadOnly()
    assert int(dut.value.value) == 0, "4-bit counter should wrap"
