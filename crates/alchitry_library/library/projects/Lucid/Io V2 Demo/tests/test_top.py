import cocotb
from cocotb.triggers import ClockCycles, ReadOnly
import alchitry


@cocotb.test()
@cocotb.parametrize(button=[0, 2, 4])
async def button_lights_led(dut, button):
    io = alchitry.lucid(dut)
    alchitry.clock(io.clk, "100MHz")
    io.usb_rx.value = 0
    io.io_button.value = 0
    io.io_dip.value = 0
    await alchitry.reset(io.rst_n, cycles=4, active_low=True, clock=io.clk)

    io.io_button[button].value = 1
    io.io_dip[0].value = 0x5A
    await ClockCycles(io.clk, 2)
    await ReadOnly()

    # Io V2 Demo connects `led = c{3b0, io_button}` and `io_led = io_dip`
    assert io.led[button].value == 1
    assert len(io.io_led) == 3
    assert int(io.io_led[0].value) == 0x5A
    dut._log.info(f"io_led[0] = {int(io.io_led[0].value):#x}")
