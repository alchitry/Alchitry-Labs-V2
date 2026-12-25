// Alchitry synthesizable common SystemVerilog primitives for Lucid HLS.

module std_slice #(
  parameter IN_WIDTH = 32,
  parameter OUT_WIDTH = 32
) (
  input logic [IN_WIDTH-1:0] in,
  output logic [OUT_WIDTH-1:0] out
);
  assign out = in[OUT_WIDTH-1:0];
endmodule

module std_pad #(
  parameter IN_WIDTH = 32,
  parameter OUT_WIDTH = 32
) (
  input logic [IN_WIDTH-1:0] in,
  output logic [OUT_WIDTH-1:0] out
);
  generate
    if (OUT_WIDTH > IN_WIDTH) begin : gen_pad
      assign out = {{(OUT_WIDTH - IN_WIDTH){1'b0}}, in};
    end else begin : gen_nopad
      assign out = in[OUT_WIDTH-1:0];
    end
  endgenerate
endmodule

module std_signext #(
  parameter IN_WIDTH = 32,
  parameter OUT_WIDTH = 32
) (
  input logic [IN_WIDTH-1:0] in,
  output logic [OUT_WIDTH-1:0] out
);
  generate
    if (OUT_WIDTH > IN_WIDTH) begin : gen_sext
      assign out = {{(OUT_WIDTH - IN_WIDTH){in[IN_WIDTH-1]}}, in};
    end else begin : gen_nosext
      assign out = in[OUT_WIDTH-1:0];
    end
  endgenerate
endmodule

module std_cat #(
  parameter LEFT_WIDTH = 32,
  parameter RIGHT_WIDTH = 32,
  parameter OUT_WIDTH = 64
) (
  input logic [LEFT_WIDTH-1:0] left,
  input logic [RIGHT_WIDTH-1:0] right,
  output logic [OUT_WIDTH-1:0] out
);
  assign out = {left, right};
endmodule

module std_bit_slice #(
  parameter IN_WIDTH = 32,
  parameter START_IDX = 0,
  parameter END_IDX = 31,
  parameter OUT_WIDTH = 32
) (
  input logic [IN_WIDTH-1:0] in,
  output logic [OUT_WIDTH-1:0] out
);
  assign out = in[END_IDX:START_IDX];
endmodule

module std_not #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] in,
  output logic [WIDTH-1:0] out
);
  assign out = ~in;
endmodule

module std_and #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = left & right;
endmodule

module std_or #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = left | right;
endmodule

module std_xor #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = left ^ right;
endmodule

module std_sub #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = left - right;
endmodule

module std_gt #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = left > right;
endmodule

module std_lt #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = left < right;
endmodule

module std_eq #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = left == right;
endmodule

module std_neq #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = left != right;
endmodule

module std_ge #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = left >= right;
endmodule

module std_le #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = left <= right;
endmodule

module std_lsh #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = left << right;
endmodule

module std_rsh #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = left >> right;
endmodule

module std_xor_reduce #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] in,
  output logic out
);
  assign out = ^in;
endmodule

module std_mux #(
  parameter WIDTH = 32
) (
  input logic cond,
  input logic [WIDTH-1:0] tru,
  input logic [WIDTH-1:0] fal,
  output logic [WIDTH-1:0] out
);
  assign out = cond ? tru : fal;
endmodule

module std_sadd #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = $signed(left) + $signed(right);
endmodule

module std_ssub #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = $signed(left) - $signed(right);
endmodule

module std_sgt #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = $signed(left) > $signed(right);
endmodule

module std_slt #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = $signed(left) < $signed(right);
endmodule

module std_seq #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = $signed(left) == $signed(right);
endmodule

module std_sneq #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = $signed(left) != $signed(right);
endmodule

module std_sge #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = $signed(left) >= $signed(right);
endmodule

module std_sle #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = $signed(left) <= $signed(right);
endmodule

module std_slsh #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = left <<< right;
endmodule

module std_srsh #(
  parameter WIDTH = 32
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = $signed(left) >>> right;
endmodule

module std_fp_add #(
  parameter WIDTH = 32,
  parameter INT_WIDTH = 16,
  parameter FRAC_WIDTH = 16
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = left + right;
endmodule

module std_fp_sub #(
  parameter WIDTH = 32,
  parameter INT_WIDTH = 16,
  parameter FRAC_WIDTH = 16
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = left - right;
endmodule

module std_fp_gt #(
  parameter WIDTH = 32,
  parameter INT_WIDTH = 16,
  parameter FRAC_WIDTH = 16
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = left > right;
endmodule

module std_fp_lt #(
  parameter WIDTH = 32,
  parameter INT_WIDTH = 16,
  parameter FRAC_WIDTH = 16
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = left < right;
endmodule

module std_fp_sadd #(
  parameter WIDTH = 32,
  parameter INT_WIDTH = 16,
  parameter FRAC_WIDTH = 16
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = $signed(left) + $signed(right);
endmodule

module std_fp_ssub #(
  parameter WIDTH = 32,
  parameter INT_WIDTH = 16,
  parameter FRAC_WIDTH = 16
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  assign out = $signed(left) - $signed(right);
endmodule

module std_fp_sgt #(
  parameter WIDTH = 32,
  parameter INT_WIDTH = 16,
  parameter FRAC_WIDTH = 16
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = $signed(left) > $signed(right);
endmodule

module std_fp_slt #(
  parameter WIDTH = 32,
  parameter INT_WIDTH = 16,
  parameter FRAC_WIDTH = 16
) (
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic out
);
  assign out = $signed(left) < $signed(right);
endmodule

module seq_mem_d1 #(
  parameter WIDTH = 32,
  parameter SIZE = 64,
  parameter IDX_SIZE = 6
) (
  input logic clk,
  input logic reset,
  input logic [IDX_SIZE-1:0] addr0,
  input logic content_en,
  input logic write_en,
  input logic [WIDTH-1:0] write_data,
  output logic [WIDTH-1:0] read_data,
  output logic done
);
  (* ram_style = "block" *) logic [WIDTH-1:0] mem [0:SIZE-1];

  always_ff @(posedge clk) begin
    if (content_en) begin
      if (write_en) begin
        mem[addr0] <= write_data;
      end else begin
        read_data <= mem[addr0];
      end
    end
  end

  always_ff @(posedge clk) begin
    if (reset) begin
      done <= 1'b0;
    end else begin
      done <= content_en;
    end
  end
endmodule

module alchitry_pipe_mult #(
  parameter WIDTH = 32,
  parameter STAGES = 3
) (
  input logic clk,
  input logic reset,
  input logic en,
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  generate
    if (STAGES <= 1) begin : gen_s1
      always_ff @(posedge clk) begin
        if (reset) begin
          out <= {WIDTH{1'b0}};
        end else if (en) begin
          out <= left * right;
        end
      end
    end else if (STAGES == 2) begin : gen_s2
      logic [WIDTH-1:0] a_reg;
      logic [WIDTH-1:0] b_reg;
      always_ff @(posedge clk) begin
        if (reset) begin
          a_reg <= {WIDTH{1'b0}};
          b_reg <= {WIDTH{1'b0}};
          out <= {WIDTH{1'b0}};
        end else if (en) begin
          a_reg <= left;
          b_reg <= right;
          out <= a_reg * b_reg;
        end
      end
    end else begin : gen_sn
      logic [WIDTH-1:0] a_reg;
      logic [WIDTH-1:0] b_reg;
      logic [WIDTH-1:0] pipe [0:STAGES-3];
      integer k;
      always_ff @(posedge clk) begin
        if (reset) begin
          a_reg <= {WIDTH{1'b0}};
          b_reg <= {WIDTH{1'b0}};
          for (k = 0; k <= STAGES - 3; k = k + 1) begin
            pipe[k] <= {WIDTH{1'b0}};
          end
          out <= {WIDTH{1'b0}};
        end else if (en) begin
          a_reg <= left;
          b_reg <= right;
          pipe[0] <= a_reg * b_reg;
          for (k = 1; k <= STAGES - 3; k = k + 1) begin
            pipe[k] <= pipe[k - 1];
          end
          out <= pipe[STAGES - 3];
        end
      end
    end
  endgenerate
endmodule

module alchitry_pipe_smult #(
  parameter WIDTH = 32,
  parameter STAGES = 3
) (
  input logic clk,
  input logic reset,
  input logic en,
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out
);
  generate
    if (STAGES <= 1) begin : gen_s1
      always_ff @(posedge clk) begin
        if (reset) begin
          out <= {WIDTH{1'b0}};
        end else if (en) begin
          out <= $signed(left) * $signed(right);
        end
      end
    end else if (STAGES == 2) begin : gen_s2
      logic signed [WIDTH-1:0] a_reg;
      logic signed [WIDTH-1:0] b_reg;
      always_ff @(posedge clk) begin
        if (reset) begin
          a_reg <= {WIDTH{1'b0}};
          b_reg <= {WIDTH{1'b0}};
          out <= {WIDTH{1'b0}};
        end else if (en) begin
          a_reg <= $signed(left);
          b_reg <= $signed(right);
          out <= a_reg * b_reg;
        end
      end
    end else begin : gen_sn
      logic signed [WIDTH-1:0] a_reg;
      logic signed [WIDTH-1:0] b_reg;
      logic signed [WIDTH-1:0] pipe [0:STAGES-3];
      integer k;
      always_ff @(posedge clk) begin
        if (reset) begin
          a_reg <= {WIDTH{1'b0}};
          b_reg <= {WIDTH{1'b0}};
          for (k = 0; k <= STAGES - 3; k = k + 1) begin
            pipe[k] <= {WIDTH{1'b0}};
          end
          out <= {WIDTH{1'b0}};
        end else if (en) begin
          a_reg <= $signed(left);
          b_reg <= $signed(right);
          pipe[0] <= a_reg * b_reg;
          for (k = 1; k <= STAGES - 3; k = k + 1) begin
            pipe[k] <= pipe[k - 1];
          end
          out <= pipe[STAGES - 3];
        end
      end
    end
  endgenerate
endmodule
