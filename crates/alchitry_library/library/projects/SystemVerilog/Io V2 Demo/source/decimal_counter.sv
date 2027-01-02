module decimal_counter (
    input  logic       clk,    // clock
    input  logic       rst,    // reset
    input  logic       inc,    // increment the counter
    output logic       ovf,    // counter overflowed
    output logic [3:0] value   // current value
);
    logic [3:0] val;

    always_ff @(posedge clk) begin
        if (rst) begin
            val <= 4'd0;
        end else if (inc) begin
            if (val == 4'd9) begin
                val <= 4'd0;
            end else begin
                val <= val + 4'd1;
            end
        end
    end

    assign value = val;
    assign ovf   = (val == 4'd9) && inc;
endmodule
