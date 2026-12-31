module alchitry_top (
    input  logic            clk,         // 100MHz clock
    input  logic            rst_n,       // reset button (active low)
    output logic [7:0]      led,         // 8 user controllable LEDs
    input  logic            usb_rx,      // USB->Serial input
    output logic            usb_tx,      // USB->Serial output
    output logic [2:0][7:0] io_led,      // LEDs on Io V2 element
    output logic [7:0]      io_segment,  // 7-segment LEDs on Io V2 element
    output logic [3:0]      io_select,   // Digit select on Io V2 element
    input  logic [4:0]      io_button,   // 5 buttons on Io V2 element
    input  logic [2:0][7:0] io_dip       // DIP switches on Io V2 element
);
    logic rst; // conditioned reset signal

    reset_conditioner reset_cond (
        .clk(clk),
        .in (~rst_n),
        .out(rst)
    );

    always_ff @(posedge clk) begin
        if (rst) begin
            led <= 8'h00;
        end else begin
            led <= {3'b000, io_button};
        end
    end

    assign usb_tx     = usb_rx;
    assign io_led     = io_dip;
    assign io_segment = 8'hFF;
    assign io_select  = 4'hF;
endmodule
