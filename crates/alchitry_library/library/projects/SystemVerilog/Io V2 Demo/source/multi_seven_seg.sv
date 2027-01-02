module multi_seven_seg #(
    parameter int DIGITS = 4,
    parameter int DIV    = 16
) (
    input  logic                   clk,     // clock
    input  logic                   rst,     // reset
    input  logic [DIGITS-1:0][3:0] values,  // values to show
    output logic [6:0]             seg,     // LED segments
    output logic [DIGITS-1:0]      sel      // Digit select
);
    localparam int DIGIT_BITS = $clog2(DIGITS);

    logic [DIGIT_BITS-1:0] active_digit;

    counter #(
        .DIV (DIV),
        .SIZE(DIGIT_BITS),
        .TOP (DIGITS - 1)
    ) ctr (
        .clk  (clk),
        .rst  (rst),
        .value(active_digit)
    );

    seven_seg seg_dec (
        .char(values[active_digit]),
        .segs(seg)
    );

    decoder #(
        .WIDTH(DIGIT_BITS)
    ) digit_dec (
        .in (active_digit),
        .out(sel)
    );
endmodule
