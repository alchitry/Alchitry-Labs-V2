module alchitry_top (
    input  logic       clk,     // 100MHz clock
    input  logic       rst_n,   // reset button (active low)
    output logic [7:0] led,     // 8 user controllable LEDs
    input  logic       usb_rx,  // USB->Serial input
    output logic       usb_tx   // USB->Serial output
);
    logic       rst;
    logic [7:0] rx_data;
    logic       new_rx_data;
    logic [7:0] tx_data;
    logic       new_tx_data;
    logic       tx_busy;

    reset_conditioner reset_cond (
        .clk(clk),
        .in (~rst_n),
        .out(rst)
    );

    uart_rx #(
        .CLK_FREQ(100_000_000),
        .BAUD    (1_000_000)
    ) uart_rx_inst (
        .clk     (clk),
        .rst     (rst),
        .rx      (usb_rx),
        .data    (rx_data),
        .new_data(new_rx_data)
    );

    uart_tx #(
        .CLK_FREQ(100_000_000),
        .BAUD    (1_000_000)
    ) uart_tx_inst (
        .clk     (clk),
        .rst     (rst),
        .tx      (usb_tx),
        .busy    (tx_busy),
        .data    (tx_data),
        .new_data(new_tx_data)
    );

    greeter greeter_inst (
        .clk    (clk),
        .rst    (rst),
        .new_rx (new_rx_data),
        .rx_data(rx_data),
        .new_tx (new_tx_data),
        .tx_data(tx_data),
        .tx_busy(tx_busy)
    );

    assign led = 8'h00;
endmodule
