import cocotb
from cocotb.clock import Clock
from cocotb.triggers import ClockCycles


@cocotb.test()
async def increments_after_reset(dut):
    dut.clk.value = 0
    dut.rst.value = 1
    clock = Clock(dut.clk, 10, unit="ns")
    cocotb.start_soon(clock.start())
    await ClockCycles(dut.clk, 2)
    dut.rst.value = 0
    await ClockCycles(dut.clk, 4)
    assert int(dut.value.value) == 4