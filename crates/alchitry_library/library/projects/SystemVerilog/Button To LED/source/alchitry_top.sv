module alchitry_top (
    input  logic       clk,     // 100MHz clock
    input  logic       rst_n,   // reset button (active low)
    output logic [7:0] led,     // 8 user controllable LEDs
    input  logic       usb_rx,  // USB->Serial input
    output logic       usb_tx   // USB->Serial output
);
    logic rst; // conditioned reset signal

    reset_conditioner reset_cond (
        .clk(clk),
        .in (~rst_n),
        .out(rst)
    );

    assign led    = {7'b0, rst}; // light LED[0] while reset is pressed
    assign usb_tx = usb_rx;      // echo serial data
endmodule
