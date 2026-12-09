module counter(input logic clk, input logic rst, output logic [3:0] value);
    always_ff @(posedge clk) begin
        if (rst) value <= '0;
        else value <= value + 1'b1;
    end
endmodule