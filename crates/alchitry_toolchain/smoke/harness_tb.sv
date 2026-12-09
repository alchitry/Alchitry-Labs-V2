module harness_tb;
    reg [1023:0] line;
    integer count;
    initial begin
        $display("READY");
        count = $fgets(line, 32'h8000_0000);
        if (count == 0) $fatal(1, "stdin did not reach simulator");
        $display("COMMAND %0d", count);
        $fflush;
        $finish;
    end
endmodule