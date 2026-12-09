`timescale 1ns/1ps

module counter_tb;
    logic clk = 0;
    logic rst = 1;
    logic [3:0] value;

    counter #(.SIZE(4), .DIV(0)) dut (
        .clk(clk),
        .rst(rst),
        .value(value)
    );

    always #5 clk = ~clk;

    initial begin
        repeat (2) @(posedge clk);
        @(negedge clk);
        rst = 0;
        repeat (15) @(posedge clk);
        #1;
        assert (value == 4'd15) else $error("expected 15, got %0d", value);
        @(posedge clk);
        #1;
        assert (value == 4'd0) else $error("expected wrap to 0, got %0d", value);
        $finish;
    end
endmodule
