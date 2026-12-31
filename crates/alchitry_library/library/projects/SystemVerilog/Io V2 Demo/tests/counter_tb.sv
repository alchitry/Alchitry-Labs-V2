`timescale 1ns/1ps

module counter_tb;
    logic       clk = 1'b0;
    logic       rst = 1'b1;
    logic       inc = 1'b0;
    logic       ovf;
    logic [3:0] value;

    decimal_counter dut (
        .clk  (clk),
        .rst  (rst),
        .inc  (inc),
        .ovf  (ovf),
        .value(value)
    );

    always #5 clk = ~clk;

    initial begin
        repeat (2) @(posedge clk);
        @(negedge clk);
        rst = 1'b0;
        inc = 1'b1;

        repeat (9) @(posedge clk);
        #1;
        assert (value == 4'd9) else $error("expected 9, got %0d", value);
        assert (ovf == 1'b1) else $error("expected overflow at 9");

        @(posedge clk);
        #1;
        assert (value == 4'd0) else $error("expected wrap to 0, got %0d", value);
        $finish(0);
    end
endmodule
