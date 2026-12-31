module alchitry_top #(
    parameter int CTR_DIV = 24,
    parameter int SEG_DIV = 16
) (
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
    logic            rst;
    logic            ctr_val;
    logic            inc_pulse;
    logic [3:0][3:0] digits;
    logic [6:0]      seg_out;
    logic [3:0]      sel_out;

    reset_conditioner reset_cond (
        .clk(clk),
        .in (~rst_n),
        .out(rst)
    );

    counter #(
        .SIZE(1),
        .DIV (CTR_DIV)
    ) ctr (
        .clk  (clk),
        .rst  (rst),
        .value(ctr_val)
    );

    edge_detector #(
        .RISE(1),
        .FALL(0)
    ) ed (
        .clk(clk),
        .in (ctr_val),
        .out(inc_pulse)
    );

    multi_decimal_counter #(
        .DIGITS(4)
    ) dec_ctr (
        .clk   (clk),
        .rst   (rst),
        .inc   (inc_pulse),
        .digits(digits)
    );

    multi_seven_seg #(
        .DIGITS(4),
        .DIV   (SEG_DIV)
    ) seg (
        .clk   (clk),
        .rst   (rst),
        .values(digits),
        .seg   (seg_out),
        .sel   (sel_out)
    );

    assign led        = {3'b000, io_button};
    assign usb_tx     = usb_rx;
    assign io_segment = {1'b1, ~seg_out};
    assign io_select  = ~sel_out;
    assign io_led     = io_dip;
endmodule
