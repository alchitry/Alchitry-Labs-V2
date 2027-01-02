module alchitry_top (
    input  logic       clk,     // 100MHz clock
    input  logic       rst_n,   // reset button (active low)
    output logic [7:0] led,     // 8 user controllable LEDs
    input  logic       usb_rx,  // USB->Serial input
    output logic       usb_tx   // USB->Serial output
);
    logic        rst;
    logic [7:0]  rx_data;
    logic        new_rx_data;
    logic [7:0]  tx_data;
    logic        new_tx_data;
    logic        tx_busy;

    logic        reg_new_cmd;
    logic        reg_write;
    logic [31:0] reg_address;
    logic [31:0] reg_data;
    logic [31:0] reg_read_data;
    logic        reg_drdy;

    logic [7:0]  led_reg;
    logic [31:0] scratch_reg;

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

    register_interface_sv #(
        .CLK_FREQ(100_000_000)
    ) reg_if (
        .clk          (clk),
        .rst          (rst),
        .rx_data      (rx_data),
        .new_rx_data  (new_rx_data),
        .tx_data      (tx_data),
        .new_tx_data  (new_tx_data),
        .tx_busy      (tx_busy),
        .reg_new_cmd  (reg_new_cmd),
        .reg_write    (reg_write),
        .reg_address  (reg_address),
        .reg_data     (reg_data),
        .reg_read_data(reg_read_data),
        .reg_drdy     (reg_drdy)
    );

    // Address 0: LED control register (low 8 bits)
    // Address 1: 32-bit general-purpose scratch register
    always_ff @(posedge clk) begin
        if (rst) begin
            led_reg       <= 8'h00;
            scratch_reg   <= 32'h0000_0000;
            reg_read_data <= 32'h0000_0000;
            reg_drdy      <= 1'b0;
        end else begin
            reg_drdy <= 1'b0;
            if (reg_new_cmd) begin
                if (reg_write) begin
                    case (reg_address)
                        32'h0000_0000: led_reg     <= reg_data[7:0];
                        32'h0000_0001: scratch_reg <= reg_data;
                        default: ;
                    endcase
                end else begin
                    reg_drdy <= 1'b1;
                    case (reg_address)
                        32'h0000_0000: reg_read_data <= {24'h00_0000, led_reg};
                        32'h0000_0001: reg_read_data <= scratch_reg;
                        default:       reg_read_data <= 32'h0000_0000;
                    endcase
                end
            end
        end
    end

    assign led = led_reg;
endmodule
