import cocotb
from cocotb.triggers import ClockCycles, Event, FallingEdge, Timer, with_timeout
import alchitry


@alchitry.target("edge_detector", RISE=1, FALL=0)
@cocotb.test(timeout_time=10, timeout_unit="us")
async def pulses_once_per_rise(dut):
    io = alchitry.lucid(dut)
    alchitry.clock(io.clk, "100MHz")
    io.in_.value = 0
    await ClockCycles(io.clk, 2)

    seen = []
    done = Event()

    async def monitor():
        while not done.is_set():
            await FallingEdge(io.clk)
            seen.append(int(io.out.value))

    cocotb.start_soon(monitor())
    for level in [0, 1, 1, 0, 1]:
        io.in_.value = level
        await ClockCycles(io.clk, 1)
    done.set()
    await with_timeout(Timer(50, unit="ns"), 1, "us")
    assert sum(seen) == 2
