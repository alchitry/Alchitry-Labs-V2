module multi_decimal_counter #(
    parameter int DIGITS = 4  // number of digits
) (
    input  logic                  clk,     // clock
    input  logic                  rst,     // reset
    input  logic                  inc,     // increment counter
    output logic [DIGITS-1:0][3:0] digits  // digit values
);
    logic [DIGITS-1:0] inc_chain;
    logic [DIGITS-1:0] ovf_chain;

    assign inc_chain[0] = inc;

    generate
        for (genvar i = 0; i < DIGITS; i = i + 1) begin : gen_digit
            if (i > 0) begin : gen_carry
                assign inc_chain[i] = ovf_chain[i - 1];
            end

            decimal_counter dctr (
                .clk  (clk),
                .rst  (rst),
                .inc  (inc_chain[i]),
                .ovf  (ovf_chain[i]),
                .value(digits[i])
            );
        end
    endgenerate
endmodule
