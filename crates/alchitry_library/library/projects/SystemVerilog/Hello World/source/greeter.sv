module greeter (
    input  logic       clk,      // clock
    input  logic       rst,      // reset
    input  logic       new_rx,   // new RX flag
    input  logic [7:0] rx_data,  // RX data
    output logic       new_tx,   // new TX flag
    output logic [7:0] tx_data,  // TX data
    input  logic       tx_busy   // TX is busy flag
);
    localparam int NUM_LETTERS = 14;

    typedef enum logic {
        IDLE,
        GREET
    } state_t;

    state_t     state_q, state_d;
    logic [3:0] count_q, count_d;
    logic [7:0] rom_letter;

    hello_world_rom rom (
        .address(count_q),
        .letter (rom_letter)
    );

    always_comb begin
        state_d = state_q;
        count_d = count_q;
        tx_data = rom_letter;
        new_tx  = 1'b0;

        case (state_q)
            IDLE: begin
                count_d = 4'd0;
                if (new_rx && (rx_data == 8'h68)) begin // 'h'
                    state_d = GREET;
                end
            end

            GREET: begin
                if (!tx_busy) begin
                    count_d = count_q + 4'd1;
                    new_tx  = 1'b1;
                    if (count_q == (NUM_LETTERS - 1)) begin
                        state_d = IDLE;
                    end
                end
            end

            default: begin
                state_d = IDLE;
            end
        endcase
    end

    always_ff @(posedge clk) begin
        if (rst) begin
            state_q <= IDLE;
            count_q <= 4'd0;
        end else begin
            state_q <= state_d;
            count_q <= count_d;
        end
    end
endmodule
