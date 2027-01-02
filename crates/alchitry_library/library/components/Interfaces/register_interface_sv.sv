/**
    "name" : "Register Interface (SystemVerilog)",
    "description" : "SystemVerilog register (address) interface over serial with flat ports for direct use in SystemVerilog projects without Lucid packed structs."
**/
/******************************************************************************

    The MIT License (MIT)

    Copyright (c) 2026 Alchitry

    Permission is hereby granted, free of charge, to any person obtaining a copy
    of this software and associated documentation files (the "Software"), to deal
    in the Software without restriction, including without limitation the rights
    to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
    copies of the Software, and to permit persons to whom the Software is
    furnished to do so, subject to the following conditions:

    The above copyright notice and this permission notice shall be included in
    all copies or substantial portions of the Software.

    THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
    IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
    FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
    AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
    LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
    OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
    THE SOFTWARE.

******************************************************************************/

module register_interface_sv #(
    parameter int CLK_FREQ = 100_000_000
) (
    input  logic        clk,            // clock
    input  logic        rst,            // reset

    // Serial RX interface
    input  logic [7:0]  rx_data,        // received byte
    input  logic        new_rx_data,    // new received byte strobe

    // Serial TX interface
    output logic [7:0]  tx_data,        // byte to transmit
    output logic        new_tx_data,    // transmit strobe
    input  logic        tx_busy,        // transmitter busy flag

    // Flat register interface
    output logic        reg_new_cmd,    // 1 = new read/write command
    output logic        reg_write,      // 1 = write, 0 = read
    output logic [31:0] reg_address,    // 32-bit register address
    output logic [31:0] reg_data,       // 32-bit write data
    input  logic [31:0] reg_read_data,  // 32-bit read response data
    input  logic        reg_drdy        // 1 = read response valid
);
    localparam int TIMEOUT_BITS = (CLK_FREQ >= 16) ? $clog2(CLK_FREQ / 4) : 2;

    typedef enum logic [2:0] {
        IDLE,
        GET_ADDR,
        WRITE,
        REQUEST_WRITE,
        REQUEST_READ,
        WAIT_READ,
        READ_RESULT
    } state_t;

    state_t state_q, state_d;
    logic [5:0] addr_ct_q, addr_ct_d;
    logic [1:0] byte_ct_q, byte_ct_d;
    logic inc_q, inc_d;
    logic wr_q, wr_d;
    logic [TIMEOUT_BITS-1:0] timeout_q, timeout_d;
    logic [31:0] addr_q, addr_d;
    logic [31:0] data_q, data_d;

    always_comb begin
        state_d     = state_q;
        addr_ct_d   = addr_ct_q;
        byte_ct_d   = byte_ct_q;
        inc_d       = inc_q;
        wr_d        = wr_q;
        addr_d      = addr_q;
        data_d      = data_q;
        timeout_d   = new_rx_data ? '0 : (timeout_q + {{(TIMEOUT_BITS - 1){1'b0}}, 1'b1});

        reg_new_cmd = 1'b0;
        reg_write   = 1'b0;
        reg_address = addr_q;
        reg_data    = data_q;
        tx_data     = 8'h00;
        new_tx_data = 1'b0;

        case (state_q)
            IDLE: begin
                timeout_d = '0;
                byte_ct_d = 2'd0;
                if (new_rx_data) begin
                    wr_d      = rx_data[7];
                    inc_d     = rx_data[6];
                    addr_ct_d = rx_data[5:0];
                    state_d   = GET_ADDR;
                end
            end

            GET_ADDR: begin
                if (new_rx_data) begin
                    addr_d    = {rx_data, addr_q[31:8]};
                    byte_ct_d = byte_ct_q + 2'd1;
                    if (byte_ct_q == 2'd3) begin
                        state_d = wr_q ? WRITE : REQUEST_READ;
                    end
                end
            end

            WRITE: begin
                if (new_rx_data) begin
                    data_d    = {rx_data, data_q[31:8]};
                    byte_ct_d = byte_ct_q + 2'd1;
                    if (byte_ct_q == 2'd3) begin
                        state_d = REQUEST_WRITE;
                    end
                end
            end

            REQUEST_WRITE: begin
                reg_new_cmd = 1'b1;
                reg_write   = 1'b1;
                addr_ct_d   = addr_ct_q - 6'd1;
                if (addr_ct_q == 6'd0) begin
                    state_d = IDLE;
                end else begin
                    state_d = WRITE;
                    if (inc_q) begin
                        addr_d = addr_q + 32'd1;
                    end
                end
            end

            REQUEST_READ: begin
                reg_new_cmd = 1'b1;
                reg_write   = 1'b0;
                if (reg_drdy) begin
                    data_d  = reg_read_data;
                    state_d = READ_RESULT;
                end else begin
                    state_d = WAIT_READ;
                end
            end

            WAIT_READ: begin
                if (reg_drdy) begin
                    data_d  = reg_read_data;
                    state_d = READ_RESULT;
                end
            end

            READ_RESULT: begin
                timeout_d = '0;
                if (!tx_busy) begin
                    tx_data     = data_q[7:0];
                    data_d      = {8'h00, data_q[31:8]};
                    new_tx_data = 1'b1;
                    byte_ct_d   = byte_ct_q + 2'd1;
                    if (byte_ct_q == 2'd3) begin
                        addr_ct_d = addr_ct_q - 6'd1;
                        if (addr_ct_q == 6'd0) begin
                            state_d = IDLE;
                        end else begin
                            state_d = REQUEST_READ;
                            if (inc_q) begin
                                addr_d = addr_q + 32'd1;
                            end
                        end
                    end
                end
            end

            default: begin
                state_d = IDLE;
            end
        endcase

        if (&timeout_q) begin
            state_d = IDLE;
        end
    end

    always_ff @(posedge clk) begin
        if (rst) begin
            state_q   <= IDLE;
            addr_ct_q <= 6'd0;
            byte_ct_q <= 2'd0;
            inc_q     <= 1'b0;
            wr_q      <= 1'b0;
            timeout_q <= '0;
            addr_q    <= 32'd0;
            data_q    <= 32'd0;
        end else begin
            state_q   <= state_d;
            addr_ct_q <= addr_ct_d;
            byte_ct_q <= byte_ct_d;
            inc_q     <= inc_d;
            wr_q      <= wr_d;
            timeout_q <= timeout_d;
            addr_q    <= addr_d;
            data_q    <= data_d;
        end
    end
endmodule
