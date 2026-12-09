module counter_tb;
    logic clk = 0;
    logic rst = 1;
    logic [3:0] value;
    counter dut (.clk(clk), .rst(rst), .value(value));
    always #5 clk = ~clk;
    initial begin
        repeat (2) @(posedge clk);
        @(negedge clk);
        rst = 0;
        repeat (4) @(posedge clk);
        #1;
        if (value !== 4) $fatal(1, "counter value was %0d", value);
        $display("counter smoke passed");
        $finish;
    end
endmodule