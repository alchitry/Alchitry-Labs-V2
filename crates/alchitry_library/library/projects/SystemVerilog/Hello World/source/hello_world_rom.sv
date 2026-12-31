module hello_world_rom (
    input  logic [3:0] address,  // ROM address
    output logic [7:0] letter    // ROM output
);
    always_comb begin
        case (address)
            4'd0:    letter = "H";
            4'd1:    letter = "e";
            4'd2:    letter = "l";
            4'd3:    letter = "l";
            4'd4:    letter = "o";
            4'd5:    letter = " ";
            4'd6:    letter = "W";
            4'd7:    letter = "o";
            4'd8:    letter = "r";
            4'd9:    letter = "l";
            4'd10:   letter = "d";
            4'd11:   letter = "!";
            4'd12:   letter = 8'h0D; // '\r'
            4'd13:   letter = 8'h0A; // '\n'
            default: letter = 8'h00;
        endcase
    end
endmodule
