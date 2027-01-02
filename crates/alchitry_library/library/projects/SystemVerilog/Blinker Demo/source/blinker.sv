module blinker (
    input  logic clk,   // clock
    input  logic rst,   // reset
    output logic blink  // output to LED
);
    logic [25:0] counter;

    always_ff @(posedge clk) begin
        if (rst) begin
            counter <= 26'd0;
        end else begin
            counter <= counter + 26'd1;
        end
    end

    assign blink = counter[25];
endmodule
