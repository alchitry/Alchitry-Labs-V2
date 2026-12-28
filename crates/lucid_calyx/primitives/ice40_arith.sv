// Area-optimized multi-cycle arithmetic SystemVerilog primitives for Lattice iCE40 (Alchitry Cu).

module std_mult_pipe #(
  parameter WIDTH = 32
) (
  input logic clk,
  input logic reset,
  input logic go,
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out,
  output logic done
);
  localparam CNT_W = (WIDTH > 1) ? $clog2(WIDTH) : 1;
  logic [WIDTH-1:0] multiplicand;
  logic [WIDTH-1:0] multiplier;
  logic [WIDTH-1:0] acc;
  logic [CNT_W-1:0] cnt;
  logic running;

  logic [WIDTH-1:0] acc_next;
  assign acc_next = acc + (multiplier[0] ? multiplicand : {WIDTH{1'b0}});

  always_ff @(posedge clk) begin
    if (reset) begin
      running <= 1'b0;
      done <= 1'b0;
      out <= {WIDTH{1'b0}};
      acc <= {WIDTH{1'b0}};
      multiplicand <= {WIDTH{1'b0}};
      multiplier <= {WIDTH{1'b0}};
      cnt <= {CNT_W{1'b0}};
    end else if (running) begin
      acc <= acc_next;
      multiplicand <= multiplicand << 1;
      multiplier <= multiplier >> 1;
      if (cnt == CNT_W'(WIDTH - 1)) begin
        out <= acc_next;
        running <= 1'b0;
        done <= 1'b1;
      end else begin
        cnt <= cnt + {{(CNT_W-1){1'b0}}, 1'b1};
        done <= 1'b0;
      end
    end else if (go && !done) begin
      multiplicand <= left;
      multiplier <= right;
      acc <= {WIDTH{1'b0}};
      cnt <= {CNT_W{1'b0}};
      running <= 1'b1;
      done <= 1'b0;
    end else begin
      done <= 1'b0;
    end
  end
endmodule

module std_smult_pipe #(
  parameter WIDTH = 32
) (
  input logic clk,
  input logic reset,
  input logic go,
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out,
  output logic done
);
  localparam CNT_W = (WIDTH > 1) ? $clog2(WIDTH) : 1;
  logic [WIDTH-1:0] multiplicand;
  logic [WIDTH-1:0] multiplier;
  logic [WIDTH-1:0] acc;
  logic [CNT_W-1:0] cnt;
  logic neg;
  logic running;

  logic [WIDTH-1:0] left_abs;
  logic [WIDTH-1:0] right_abs;
  assign left_abs = left[WIDTH-1] ? (~left + {{(WIDTH-1){1'b0}}, 1'b1}) : left;
  assign right_abs = right[WIDTH-1] ? (~right + {{(WIDTH-1){1'b0}}, 1'b1}) : right;

  logic [WIDTH-1:0] acc_next;
  assign acc_next = acc + (multiplier[0] ? multiplicand : {WIDTH{1'b0}});

  always_ff @(posedge clk) begin
    if (reset) begin
      running <= 1'b0;
      done <= 1'b0;
      out <= {WIDTH{1'b0}};
      acc <= {WIDTH{1'b0}};
      multiplicand <= {WIDTH{1'b0}};
      multiplier <= {WIDTH{1'b0}};
      cnt <= {CNT_W{1'b0}};
      neg <= 1'b0;
    end else if (running) begin
      acc <= acc_next;
      multiplicand <= multiplicand << 1;
      multiplier <= multiplier >> 1;
      if (cnt == CNT_W'(WIDTH - 1)) begin
        out <= neg ? (~acc_next + {{(WIDTH-1){1'b0}}, 1'b1}) : acc_next;
        running <= 1'b0;
        done <= 1'b1;
      end else begin
        cnt <= cnt + {{(CNT_W-1){1'b0}}, 1'b1};
        done <= 1'b0;
      end
    end else if (go && !done) begin
      multiplicand <= left_abs;
      multiplier <= right_abs;
      neg <= left[WIDTH-1] ^ right[WIDTH-1];
      acc <= {WIDTH{1'b0}};
      cnt <= {CNT_W{1'b0}};
      running <= 1'b1;
      done <= 1'b0;
    end else begin
      done <= 1'b0;
    end
  end
endmodule

module std_fp_mult_pipe #(
  parameter WIDTH = 32,
  parameter INT_WIDTH = 16,
  parameter FRAC_WIDTH = 16
) (
  input logic clk,
  input logic reset,
  input logic go,
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out,
  output logic done
);
  localparam PROD_W = 2 * WIDTH;
  localparam CNT_W = (WIDTH > 1) ? $clog2(WIDTH) : 1;
  logic [PROD_W-1:0] multiplicand;
  logic [WIDTH-1:0] multiplier;
  logic [PROD_W-1:0] acc;
  logic [CNT_W-1:0] cnt;
  logic running;

  logic [PROD_W-1:0] acc_next;
  assign acc_next = acc + (multiplier[0] ? multiplicand : {PROD_W{1'b0}});

  always_ff @(posedge clk) begin
    if (reset) begin
      running <= 1'b0;
      done <= 1'b0;
      out <= {WIDTH{1'b0}};
      acc <= {PROD_W{1'b0}};
      multiplicand <= {PROD_W{1'b0}};
      multiplier <= {WIDTH{1'b0}};
      cnt <= {CNT_W{1'b0}};
    end else if (running) begin
      acc <= acc_next;
      multiplicand <= multiplicand << 1;
      multiplier <= multiplier >> 1;
      if (cnt == CNT_W'(WIDTH - 1)) begin
        out <= acc_next[FRAC_WIDTH +: WIDTH];
        running <= 1'b0;
        done <= 1'b1;
      end else begin
        cnt <= cnt + {{(CNT_W-1){1'b0}}, 1'b1};
        done <= 1'b0;
      end
    end else if (go && !done) begin
      multiplicand <= {{WIDTH{1'b0}}, left};
      multiplier <= right;
      acc <= {PROD_W{1'b0}};
      cnt <= {CNT_W{1'b0}};
      running <= 1'b1;
      done <= 1'b0;
    end else begin
      done <= 1'b0;
    end
  end
endmodule

module std_fp_smult_pipe #(
  parameter WIDTH = 32,
  parameter INT_WIDTH = 16,
  parameter FRAC_WIDTH = 16
) (
  input logic clk,
  input logic reset,
  input logic go,
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out,
  output logic done
);
  localparam PROD_W = 2 * WIDTH;
  localparam CNT_W = (WIDTH > 1) ? $clog2(WIDTH) : 1;
  logic [PROD_W-1:0] multiplicand;
  logic [WIDTH-1:0] multiplier;
  logic [PROD_W-1:0] acc;
  logic [CNT_W-1:0] cnt;
  logic neg;
  logic running;

  logic [WIDTH-1:0] left_abs;
  logic [WIDTH-1:0] right_abs;
  assign left_abs = left[WIDTH-1] ? (~left + {{(WIDTH-1){1'b0}}, 1'b1}) : left;
  assign right_abs = right[WIDTH-1] ? (~right + {{(WIDTH-1){1'b0}}, 1'b1}) : right;

  logic [PROD_W-1:0] acc_next;
  logic [PROD_W-1:0] signed_prod;
  assign acc_next = acc + (multiplier[0] ? multiplicand : {PROD_W{1'b0}});
  assign signed_prod = neg ? (~acc_next + {{(PROD_W-1){1'b0}}, 1'b1}) : acc_next;

  always_ff @(posedge clk) begin
    if (reset) begin
      running <= 1'b0;
      done <= 1'b0;
      out <= {WIDTH{1'b0}};
      acc <= {PROD_W{1'b0}};
      multiplicand <= {PROD_W{1'b0}};
      multiplier <= {WIDTH{1'b0}};
      cnt <= {CNT_W{1'b0}};
      neg <= 1'b0;
    end else if (running) begin
      acc <= acc_next;
      multiplicand <= multiplicand << 1;
      multiplier <= multiplier >> 1;
      if (cnt == CNT_W'(WIDTH - 1)) begin
        out <= signed_prod[FRAC_WIDTH +: WIDTH];
        running <= 1'b0;
        done <= 1'b1;
      end else begin
        cnt <= cnt + {{(CNT_W-1){1'b0}}, 1'b1};
        done <= 1'b0;
      end
    end else if (go && !done) begin
      multiplicand <= {{WIDTH{1'b0}}, left_abs};
      multiplier <= right_abs;
      neg <= left[WIDTH-1] ^ right[WIDTH-1];
      acc <= {PROD_W{1'b0}};
      cnt <= {CNT_W{1'b0}};
      running <= 1'b1;
      done <= 1'b0;
    end else begin
      done <= 1'b0;
    end
  end
endmodule

module std_div_pipe #(
  parameter WIDTH = 32
) (
  input logic clk,
  input logic reset,
  input logic go,
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out_quotient,
  output logic [WIDTH-1:0] out_remainder,
  output logic done
);
  localparam CNT_W = (WIDTH > 1) ? $clog2(WIDTH) : 1;
  logic [WIDTH-1:0] divisor;
  logic [WIDTH-1:0] q_reg;
  logic [WIDTH:0] rem_reg;
  logic [CNT_W-1:0] cnt;
  logic running;

  logic [WIDTH:0] shifted_rem;
  logic [WIDTH:0] sub_rem;
  logic can_sub;
  logic [WIDTH:0] rem_next;
  logic [WIDTH-1:0] q_next;

  assign shifted_rem = {rem_reg[WIDTH-1:0], q_reg[WIDTH-1]};
  assign sub_rem = shifted_rem - {1'b0, divisor};
  assign can_sub = !sub_rem[WIDTH];
  assign rem_next = can_sub ? sub_rem : shifted_rem;
  assign q_next = {q_reg[WIDTH-2:0], can_sub};

  always_ff @(posedge clk) begin
    if (reset) begin
      running <= 1'b0;
      done <= 1'b0;
      out_quotient <= {WIDTH{1'b0}};
      out_remainder <= {WIDTH{1'b0}};
      divisor <= {WIDTH{1'b0}};
      q_reg <= {WIDTH{1'b0}};
      rem_reg <= {(WIDTH+1){1'b0}};
      cnt <= {CNT_W{1'b0}};
    end else if (running) begin
      rem_reg <= rem_next;
      q_reg <= q_next;
      if (cnt == CNT_W'(WIDTH - 1)) begin
        out_quotient <= q_next;
        out_remainder <= rem_next[WIDTH-1:0];
        running <= 1'b0;
        done <= 1'b1;
      end else begin
        cnt <= cnt + {{(CNT_W-1){1'b0}}, 1'b1};
        done <= 1'b0;
      end
    end else if (go && !done) begin
      divisor <= right;
      q_reg <= left;
      rem_reg <= {(WIDTH+1){1'b0}};
      cnt <= {CNT_W{1'b0}};
      running <= 1'b1;
      done <= 1'b0;
    end else begin
      done <= 1'b0;
    end
  end
endmodule

module std_sdiv_pipe #(
  parameter WIDTH = 32
) (
  input logic clk,
  input logic reset,
  input logic go,
  input logic [WIDTH-1:0] left,
  input logic [WIDTH-1:0] right,
  output logic [WIDTH-1:0] out_quotient,
  output logic [WIDTH-1:0] out_remainder,
  output logic done
);
  localparam CNT_W = (WIDTH > 1) ? $clog2(WIDTH) : 1;
  logic [WIDTH-1:0] divisor;
  logic [WIDTH-1:0] q_reg;
  logic [WIDTH:0] rem_reg;
  logic [CNT_W-1:0] cnt;
  logic q_neg;
  logic r_neg;
  logic running;

  logic [WIDTH-1:0] left_abs;
  logic [WIDTH-1:0] right_abs;
  assign left_abs = left[WIDTH-1] ? (~left + {{(WIDTH-1){1'b0}}, 1'b1}) : left;
  assign right_abs = right[WIDTH-1] ? (~right + {{(WIDTH-1){1'b0}}, 1'b1}) : right;

  logic [WIDTH:0] shifted_rem;
  logic [WIDTH:0] sub_rem;
  logic can_sub;
  logic [WIDTH:0] rem_next;
  logic [WIDTH-1:0] q_next;

  assign shifted_rem = {rem_reg[WIDTH-1:0], q_reg[WIDTH-1]};
  assign sub_rem = shifted_rem - {1'b0, divisor};
  assign can_sub = !sub_rem[WIDTH];
  assign rem_next = can_sub ? sub_rem : shifted_rem;
  assign q_next = {q_reg[WIDTH-2:0], can_sub};

  always_ff @(posedge clk) begin
    if (reset) begin
      running <= 1'b0;
      done <= 1'b0;
      out_quotient <= {WIDTH{1'b0}};
      out_remainder <= {WIDTH{1'b0}};
      divisor <= {WIDTH{1'b0}};
      q_reg <= {WIDTH{1'b0}};
      rem_reg <= {(WIDTH+1){1'b0}};
      cnt <= {CNT_W{1'b0}};
      q_neg <= 1'b0;
      r_neg <= 1'b0;
    end else if (running) begin
      rem_reg <= rem_next;
      q_reg <= q_next;
      if (cnt == CNT_W'(WIDTH - 1)) begin
        out_quotient <= q_neg ? (~q_next + {{(WIDTH-1){1'b0}}, 1'b1}) : q_next;
        out_remainder <= r_neg ? (~rem_next[WIDTH-1:0] + {{(WIDTH-1){1'b0}}, 1'b1}) : rem_next[WIDTH-1:0];
        running <= 1'b0;
        done <= 1'b1;
      end else begin
        cnt <= cnt + {{(CNT_W-1){1'b0}}, 1'b1};
        done <= 1'b0;
      end
    end else if (go && !done) begin
      divisor <= right_abs;
      q_reg <= left_abs;
      rem_reg <= {(WIDTH+1){1'b0}};
      cnt <= {CNT_W{1'b0}};
      q_neg <= left[WIDTH-1] ^ right[WIDTH-1];
      r_neg <= left[WIDTH-1];
      running <= 1'b1;
      done <= 1'b0;
    end else begin
      done <= 1'b0;
    end
  end
endmodule
