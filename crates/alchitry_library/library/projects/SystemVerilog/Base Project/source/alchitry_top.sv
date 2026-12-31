module alchitry_top (
    input  logic       clk,     // 100MHz clock
    input  logic       rst_n,   // reset button (active low)
    output logic [7:0] led,     // 8 user controllable LEDs
    input  logic       usb_rx,  // USB->Serial input
    output logic       usb_tx   // USB->Serial output
);
    logic rst; // conditioned reset signal

    // Synchronize the asynchronous reset button to the FPGA clock.
    reset_conditioner reset_cond (
        .clk(clk),
        .in (~rst_n),
        .out(rst)
    );

    always_ff @(posedge clk) begin
        if (rst) begin
            led <= 8'h00;
        end else begin
            led <= 8'h00; // turn LEDs off
        end
    end

    assign usb_tx = usb_rx; // echo serial data
endmodule
