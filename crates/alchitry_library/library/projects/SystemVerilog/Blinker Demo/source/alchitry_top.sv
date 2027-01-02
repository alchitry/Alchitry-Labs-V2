module alchitry_top (
    input  logic       clk,     // 100MHz clock
    input  logic       rst_n,   // reset button (active low)
    output logic [7:0] led,     // 8 user controllable LEDs
    input  logic       usb_rx,  // USB->Serial input
    output logic       usb_tx   // USB->Serial output
);
    logic rst;
    logic blink;

    reset_conditioner reset_cond (
        .clk(clk),
        .in (~rst_n),
        .out(rst)
    );

    blinker my_blinker (
        .clk  (clk),
        .rst  (rst),
        .blink(blink)
    );

    assign led    = {8{blink}};
    assign usb_tx = usb_rx;
endmodule
