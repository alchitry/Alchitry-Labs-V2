// Synthesizable IEEE-754 (float32, float16) and bfloat16 arithmetic primitives.
// Policy: flush-to-zero (FTZ) for subnormals on inputs and underflow,
// round-to-nearest-even (RNE), signed +/-0.0, +/-Inf, and canonical qNaN propagation.

// ============================================================================
// Core 1: 3-stage II=1 pipelined FP Adder / Subtractor (stallable via `en`)
// ============================================================================
module alchitry_fp_add_pipe #(
  parameter EXP_W = 8,
  parameter MANT_W = 23,
  parameter SUB_OP = 0
) (
  input logic clk,
  input logic reset,
  input logic en,
  input logic [EXP_W+MANT_W:0] left,
  input logic [EXP_W+MANT_W:0] right,
  output logic [EXP_W+MANT_W:0] out
);
  localparam int W = 1 + EXP_W + MANT_W;
  localparam int EXP_MAX = (1 << EXP_W) - 1;
  localparam int SIG_W = MANT_W + 1;
  localparam int EXT_W = MANT_W + 4; // 1 implicit + MANT_W frac + G + R + S
  localparam int LZC_W = $clog2(EXT_W + 1);
  localparam logic [W-1:0] QNAN = {1'b0, {EXP_W{1'b1}}, 1'b1, {(MANT_W-1){1'b0}}};

  // --- Stage 1 combinational: unpack, special cases, swap & align ---
  logic a_sign, b_sign;
  logic [EXP_W-1:0] a_exp, b_exp;
  logic [MANT_W-1:0] a_frac, b_frac;
  logic a_is_zero, b_is_zero, a_is_inf, b_is_inf, a_is_nan, b_is_nan;
  logic sp_nan_c, sp_inf_c, sp_inf_sign_c, sp_zero_c, sp_zero_sign_c;

  logic [EXP_W+MANT_W-1:0] a_mag, b_mag;
  logic swap;
  logic big_sign_c;
  logic [EXP_W-1:0] big_exp_c, small_exp_c, exp_diff_c;
  logic [SIG_W-1:0] a_sig_c, b_sig_c, big_sig_c, small_sig_c;
  logic eff_sub_c;
  logic [EXT_W-1:0] small_ext_raw, small_shifted, small_aligned_c;
  logic align_sticky;

  always_comb begin
    a_sign = left[W-1];
    b_sign = right[W-1] ^ (SUB_OP != 0);
    a_exp  = left[W-2:MANT_W];
    b_exp  = right[W-2:MANT_W];
    a_frac = left[MANT_W-1:0];
    b_frac = right[MANT_W-1:0];

    a_is_zero = (a_exp == {EXP_W{1'b0}});
    b_is_zero = (b_exp == {EXP_W{1'b0}});
    a_is_inf  = (a_exp == EXP_MAX[EXP_W-1:0]) && (a_frac == {MANT_W{1'b0}});
    b_is_inf  = (b_exp == EXP_MAX[EXP_W-1:0]) && (b_frac == {MANT_W{1'b0}});
    a_is_nan  = (a_exp == EXP_MAX[EXP_W-1:0]) && (a_frac != {MANT_W{1'b0}});
    b_is_nan  = (b_exp == EXP_MAX[EXP_W-1:0]) && (b_frac != {MANT_W{1'b0}});

    sp_nan_c       = a_is_nan || b_is_nan || (a_is_inf && b_is_inf && (a_sign != b_sign));
    sp_inf_c       = !sp_nan_c && (a_is_inf || b_is_inf);
    sp_inf_sign_c  = a_is_inf ? a_sign : b_sign;
    sp_zero_c      = !sp_nan_c && !sp_inf_c && a_is_zero && b_is_zero;
    sp_zero_sign_c = a_sign && b_sign;

    a_sig_c = a_is_zero ? {SIG_W{1'b0}} : {1'b1, a_frac};
    b_sig_c = b_is_zero ? {SIG_W{1'b0}} : {1'b1, b_frac};

    a_mag = a_is_zero ? {(EXP_W+MANT_W){1'b0}} : {a_exp, a_frac};
    b_mag = b_is_zero ? {(EXP_W+MANT_W){1'b0}} : {b_exp, b_frac};
    swap  = (b_mag > a_mag);

    big_sign_c  = swap ? b_sign : a_sign;
    big_exp_c   = swap ? b_exp : a_exp;
    small_exp_c = swap ? a_exp : b_exp;
    big_sig_c   = swap ? b_sig_c : a_sig_c;
    small_sig_c = swap ? a_sig_c : b_sig_c;
    eff_sub_c   = (a_sign != b_sign);
    exp_diff_c  = big_exp_c - small_exp_c;

    small_ext_raw = {small_sig_c, 3'b000};
    align_sticky  = 1'b0;
    if (exp_diff_c == {EXP_W{1'b0}}) begin
      small_shifted   = small_ext_raw;
      small_aligned_c = small_ext_raw;
    end else if (exp_diff_c >= EXT_W[EXP_W-1:0]) begin
      small_shifted   = {EXT_W{1'b0}};
      align_sticky    = |small_sig_c;
      small_aligned_c = {{(EXT_W-1){1'b0}}, align_sticky};
    end else begin
      small_shifted = small_ext_raw >> exp_diff_c;
      for (int k = 0; k < EXT_W; k = k + 1) begin
        if (k[EXP_W-1:0] < exp_diff_c && small_ext_raw[k]) begin
          align_sticky = 1'b1;
        end
      end
      small_aligned_c = {small_shifted[EXT_W-1:1], small_shifted[0] | align_sticky};
    end
  end

  // --- Stage 1 -> Stage 2 registers ---
  logic sp_nan_s1, sp_inf_s1, sp_inf_sign_s1, sp_zero_s1, sp_zero_sign_s1;
  logic big_sign_s1, eff_sub_s1;
  logic [EXP_W-1:0] big_exp_s1;
  logic [SIG_W-1:0] big_sig_s1;
  logic [EXT_W-1:0] small_aligned_s1;

  always_ff @(posedge clk) begin
    if (reset) begin
      sp_nan_s1        <= 1'b0;
      sp_inf_s1        <= 1'b0;
      sp_inf_sign_s1   <= 1'b0;
      sp_zero_s1       <= 1'b0;
      sp_zero_sign_s1  <= 1'b0;
      big_sign_s1      <= 1'b0;
      eff_sub_s1       <= 1'b0;
      big_exp_s1       <= {EXP_W{1'b0}};
      big_sig_s1       <= {SIG_W{1'b0}};
      small_aligned_s1 <= {EXT_W{1'b0}};
    end else if (en) begin
      sp_nan_s1        <= sp_nan_c;
      sp_inf_s1        <= sp_inf_c;
      sp_inf_sign_s1   <= sp_inf_sign_c;
      sp_zero_s1       <= sp_zero_c;
      sp_zero_sign_s1  <= sp_zero_sign_c;
      big_sign_s1      <= big_sign_c;
      eff_sub_s1       <= eff_sub_c;
      big_exp_s1       <= big_exp_c;
      big_sig_s1       <= big_sig_c;
      small_aligned_s1 <= small_aligned_c;
    end
  end

  // --- Stage 2 combinational: add/sub mantissas, LZC & normalize ---
  logic [EXT_W:0] big_ext_s2, small_ext_s2, sum_ext_s2;
  logic sum_is_zero_c;
  logic [EXT_W-1:0] norm_mant_c;
  logic signed [EXP_W+1:0] norm_exp_c;
  logic [LZC_W-1:0] lzc_c;
  logic found_one;

  always_comb begin
    big_ext_s2   = {1'b0, big_sig_s1, 3'b000};
    small_ext_s2 = {1'b0, small_aligned_s1};
    sum_ext_s2   = eff_sub_s1 ? (big_ext_s2 - small_ext_s2) : (big_ext_s2 + small_ext_s2);

    sum_is_zero_c = (sum_ext_s2 == {(EXT_W+1){1'b0}});
    lzc_c         = {LZC_W{1'b0}};
    found_one     = 1'b0;

    if (sum_is_zero_c) begin
      norm_mant_c = {EXT_W{1'b0}};
      norm_exp_c  = '0;
    end else if (sum_ext_s2[EXT_W]) begin
      norm_mant_c = {sum_ext_s2[EXT_W:2], sum_ext_s2[1] | sum_ext_s2[0]};
      norm_exp_c  = $signed({2'b00, big_exp_s1}) + $signed({{(EXP_W+1){1'b0}}, 1'b1});
    end else begin
      for (int i = EXT_W - 1; i >= 0; i = i - 1) begin
        if (!found_one) begin
          if (sum_ext_s2[i]) begin
            found_one = 1'b1;
          end else begin
            lzc_c = lzc_c + {{(LZC_W-1){1'b0}}, 1'b1};
          end
        end
      end
      norm_mant_c = sum_ext_s2[EXT_W-1:0] << lzc_c;
      norm_exp_c  = $signed({2'b00, big_exp_s1}) - $signed({{(EXP_W+2-LZC_W){1'b0}}, lzc_c});
    end
  end

  // --- Stage 2 -> Stage 3 registers ---
  logic sp_nan_s2, sp_inf_s2, sp_inf_sign_s2, sp_zero_s2, sp_zero_sign_s2;
  logic big_sign_s2, sum_is_zero_s2;
  logic [EXT_W-2:0] norm_mant_s2;
  logic signed [EXP_W+1:0] norm_exp_s2;

  always_ff @(posedge clk) begin
    if (reset) begin
      sp_nan_s2       <= 1'b0;
      sp_inf_s2       <= 1'b0;
      sp_inf_sign_s2  <= 1'b0;
      sp_zero_s2      <= 1'b0;
      sp_zero_sign_s2 <= 1'b0;
      big_sign_s2     <= 1'b0;
      sum_is_zero_s2  <= 1'b0;
      norm_mant_s2    <= {(EXT_W-1){1'b0}};
      norm_exp_s2     <= '0;
    end else if (en) begin
      sp_nan_s2       <= sp_nan_s1;
      sp_inf_s2       <= sp_inf_s1;
      sp_inf_sign_s2  <= sp_inf_sign_s1;
      sp_zero_s2      <= sp_zero_s1;
      sp_zero_sign_s2 <= sp_zero_sign_s1;
      big_sign_s2     <= big_sign_s1;
      sum_is_zero_s2  <= sum_is_zero_c;
      norm_mant_s2    <= norm_mant_c[EXT_W-2:0];
      norm_exp_s2     <= norm_exp_c;
    end
  end

  // --- Stage 3 combinational: RNE rounding, overflow/underflow FTZ & pack ---
  logic [MANT_W-1:0] frac_pre, final_frac;
  logic guard_b, round_b, sticky_b, round_up;
  logic [MANT_W+1:0] mant_rounded;
  logic signed [EXP_W+1:0] final_exp;
  logic [W-1:0] packed_out;

  always_comb begin
    frac_pre     = norm_mant_s2[EXT_W-2:3];
    guard_b      = norm_mant_s2[2];
    round_b      = norm_mant_s2[1];
    sticky_b     = norm_mant_s2[0];
    round_up     = guard_b && (round_b || sticky_b || frac_pre[0]);
    mant_rounded = {1'b0, 1'b1, frac_pre} + {{(MANT_W+1){1'b0}}, round_up};

    if (mant_rounded[MANT_W+1]) begin
      final_exp  = norm_exp_s2 + $signed({{(EXP_W+1){1'b0}}, 1'b1});
      final_frac = mant_rounded[MANT_W:1];
    end else begin
      final_exp  = norm_exp_s2;
      final_frac = mant_rounded[MANT_W-1:0];
    end

    if (sp_nan_s2) begin
      packed_out = QNAN;
    end else if (sp_inf_s2) begin
      packed_out = {sp_inf_sign_s2, EXP_MAX[EXP_W-1:0], {MANT_W{1'b0}}};
    end else if (sp_zero_s2) begin
      packed_out = {sp_zero_sign_s2, {(W-1){1'b0}}};
    end else if (sum_is_zero_s2) begin
      packed_out = {W{1'b0}};
    end else if (final_exp >= $signed({2'b00, EXP_MAX[EXP_W-1:0]})) begin
      packed_out = {big_sign_s2, EXP_MAX[EXP_W-1:0], {MANT_W{1'b0}}};
    end else if (final_exp[EXP_W+1] || (final_exp == {(EXP_W+2){1'b0}})) begin
      packed_out = {big_sign_s2, {(W-1){1'b0}}};
    end else begin
      packed_out = {big_sign_s2, final_exp[EXP_W-1:0], final_frac};
    end
  end

  always_ff @(posedge clk) begin
    if (reset) begin
      out <= {W{1'b0}};
    end else if (en) begin
      out <= packed_out;
    end
  end
endmodule

// ============================================================================
// Core 2: 3-stage II=1 pipelined FP Multiplier (DSP48E1-friendly, stallable)
// ============================================================================
module alchitry_fp_mult_pipe #(
  parameter EXP_W = 8,
  parameter MANT_W = 23
) (
  input logic clk,
  input logic reset,
  input logic en,
  input logic [EXP_W+MANT_W:0] left,
  input logic [EXP_W+MANT_W:0] right,
  output logic [EXP_W+MANT_W:0] out
);
  localparam int W = 1 + EXP_W + MANT_W;
  localparam int EXP_MAX = (1 << EXP_W) - 1;
  localparam int BIAS = (1 << (EXP_W - 1)) - 1;
  localparam int SIG_W = MANT_W + 1;
  localparam int PROD_W = 2 * SIG_W;
  localparam logic [W-1:0] QNAN = {1'b0, {EXP_W{1'b1}}, 1'b1, {(MANT_W-1){1'b0}}};

  // --- Stage 1: unpack & register operands for DSP input reg ---
  logic a_sign, b_sign, res_sign_c;
  logic [EXP_W-1:0] a_exp, b_exp;
  logic [MANT_W-1:0] a_frac, b_frac;
  logic a_is_zero, b_is_zero, a_is_inf, b_is_inf, a_is_nan, b_is_nan;
  logic sp_nan_c, sp_inf_c, sp_zero_c;
  logic signed [EXP_W+1:0] exp_sum_c;

  always_comb begin
    a_sign     = left[W-1];
    b_sign     = right[W-1];
    a_exp      = left[W-2:MANT_W];
    b_exp      = right[W-2:MANT_W];
    a_frac     = left[MANT_W-1:0];
    b_frac     = right[MANT_W-1:0];
    res_sign_c = a_sign ^ b_sign;

    a_is_zero = (a_exp == {EXP_W{1'b0}});
    b_is_zero = (b_exp == {EXP_W{1'b0}});
    a_is_inf  = (a_exp == EXP_MAX[EXP_W-1:0]) && (a_frac == {MANT_W{1'b0}});
    b_is_inf  = (b_exp == EXP_MAX[EXP_W-1:0]) && (b_frac == {MANT_W{1'b0}});
    a_is_nan  = (a_exp == EXP_MAX[EXP_W-1:0]) && (a_frac != {MANT_W{1'b0}});
    b_is_nan  = (b_exp == EXP_MAX[EXP_W-1:0]) && (b_frac != {MANT_W{1'b0}});

    sp_nan_c  = a_is_nan || b_is_nan || (a_is_inf && b_is_zero) || (b_is_inf && a_is_zero);
    sp_inf_c  = !sp_nan_c && (a_is_inf || b_is_inf);
    sp_zero_c = !sp_nan_c && !sp_inf_c && (a_is_zero || b_is_zero);
    exp_sum_c = $signed({2'b00, a_exp}) + $signed({2'b00, b_exp}) - $signed(BIAS[EXP_W+1:0]);
  end

  logic sp_nan_s1, sp_inf_s1, sp_zero_s1, res_sign_s1;
  logic signed [EXP_W+1:0] exp_sum_s1;
  logic [SIG_W-1:0] a_sig_s1, b_sig_s1;

  always_ff @(posedge clk) begin
    if (reset) begin
      sp_nan_s1   <= 1'b0;
      sp_inf_s1   <= 1'b0;
      sp_zero_s1  <= 1'b0;
      res_sign_s1 <= 1'b0;
      exp_sum_s1  <= '0;
      a_sig_s1    <= {SIG_W{1'b0}};
      b_sig_s1    <= {SIG_W{1'b0}};
    end else if (en) begin
      sp_nan_s1   <= sp_nan_c;
      sp_inf_s1   <= sp_inf_c;
      sp_zero_s1  <= sp_zero_c;
      res_sign_s1 <= res_sign_c;
      exp_sum_s1  <= exp_sum_c;
      a_sig_s1    <= {1'b1, a_frac};
      b_sig_s1    <= {1'b1, b_frac};
    end
  end

  // --- Stage 2: mantissa multiply & register product (DSP M-reg) ---
  logic sp_nan_s2, sp_inf_s2, sp_zero_s2, res_sign_s2;
  logic signed [EXP_W+1:0] exp_sum_s2;
  logic [PROD_W-1:0] prod_s2;

  always_ff @(posedge clk) begin
    if (reset) begin
      sp_nan_s2   <= 1'b0;
      sp_inf_s2   <= 1'b0;
      sp_zero_s2  <= 1'b0;
      res_sign_s2 <= 1'b0;
      exp_sum_s2  <= '0;
      prod_s2     <= {PROD_W{1'b0}};
    end else if (en) begin
      sp_nan_s2   <= sp_nan_s1;
      sp_inf_s2   <= sp_inf_s1;
      sp_zero_s2  <= sp_zero_s1;
      res_sign_s2 <= res_sign_s1;
      exp_sum_s2  <= exp_sum_s1;
      prod_s2     <= a_sig_s1 * b_sig_s1;
    end
  end

  // --- Stage 3: normalize, RNE round, overflow/underflow FTZ & pack ---
  logic [MANT_W-1:0] frac_pre, final_frac;
  logic guard_b, round_b, sticky_b, round_up;
  logic [MANT_W+1:0] mant_rounded;
  logic signed [EXP_W+1:0] norm_exp, final_exp;
  logic [W-1:0] packed_out;

  always_comb begin
    if (prod_s2[PROD_W-1]) begin
      norm_exp = exp_sum_s2 + $signed({{(EXP_W+1){1'b0}}, 1'b1});
      frac_pre = prod_s2[2*MANT_W : MANT_W+1];
      guard_b  = prod_s2[MANT_W];
      round_b  = prod_s2[MANT_W-1];
      sticky_b = |prod_s2[MANT_W-2:0];
    end else begin
      norm_exp = exp_sum_s2;
      frac_pre = prod_s2[2*MANT_W-1 : MANT_W];
      guard_b  = prod_s2[MANT_W-1];
      round_b  = prod_s2[MANT_W-2];
      sticky_b = |prod_s2[MANT_W-3:0];
    end

    round_up     = guard_b && (round_b || sticky_b || frac_pre[0]);
    mant_rounded = {1'b0, 1'b1, frac_pre} + {{(MANT_W+1){1'b0}}, round_up};

    if (mant_rounded[MANT_W+1]) begin
      final_exp  = norm_exp + $signed({{(EXP_W+1){1'b0}}, 1'b1});
      final_frac = mant_rounded[MANT_W:1];
    end else begin
      final_exp  = norm_exp;
      final_frac = mant_rounded[MANT_W-1:0];
    end

    if (sp_nan_s2) begin
      packed_out = QNAN;
    end else if (sp_inf_s2) begin
      packed_out = {res_sign_s2, EXP_MAX[EXP_W-1:0], {MANT_W{1'b0}}};
    end else if (sp_zero_s2) begin
      packed_out = {res_sign_s2, {(W-1){1'b0}}};
    end else if (final_exp >= $signed({2'b00, EXP_MAX[EXP_W-1:0]})) begin
      packed_out = {res_sign_s2, EXP_MAX[EXP_W-1:0], {MANT_W{1'b0}}};
    end else if (final_exp[EXP_W+1] || (final_exp == {(EXP_W+2){1'b0}})) begin
      packed_out = {res_sign_s2, {(W-1){1'b0}}};
    end else begin
      packed_out = {res_sign_s2, final_exp[EXP_W-1:0], final_frac};
    end
  end

  always_ff @(posedge clk) begin
    if (reset) begin
      out <= {W{1'b0}};
    end else if (en) begin
      out <= packed_out;
    end
  end
endmodule

// ============================================================================
// Core 3: Calyx go/done 3-cycle wrapper for alchitry_fp_add_pipe
// ============================================================================
module alchitry_fp_add_calyx #(
  parameter EXP_W = 8,
  parameter MANT_W = 23,
  parameter SUB_OP = 0
) (
  input logic clk,
  input logic reset,
  input logic go,
  input logic [EXP_W+MANT_W:0] left,
  input logic [EXP_W+MANT_W:0] right,
  output logic [EXP_W+MANT_W:0] out,
  output logic done
);
  localparam int W = 1 + EXP_W + MANT_W;
  logic v0, v1;
  logic start;
  logic [W-1:0] pipe_out, out_hold;
  assign start = go && !v0 && !v1;
  assign out   = done ? pipe_out : out_hold;

  alchitry_fp_add_pipe #(
    .EXP_W(EXP_W),
    .MANT_W(MANT_W),
    .SUB_OP(SUB_OP)
  ) u_pipe (
    .clk(clk),
    .reset(reset),
    .en(start || v0 || v1),
    .left(left),
    .right(right),
    .out(pipe_out)
  );

  always_ff @(posedge clk) begin
    if (reset) begin
      v0       <= 1'b0;
      v1       <= 1'b0;
      done     <= 1'b0;
      out_hold <= {W{1'b0}};
    end else begin
      if (done) begin
        out_hold <= pipe_out;
      end
      v0   <= start;
      v1   <= v0;
      done <= v1;
    end
  end
endmodule

// ============================================================================
// Core 4: Calyx go/done 3-cycle wrapper for alchitry_fp_mult_pipe
// ============================================================================
module alchitry_fp_mult_calyx #(
  parameter EXP_W = 8,
  parameter MANT_W = 23
) (
  input logic clk,
  input logic reset,
  input logic go,
  input logic [EXP_W+MANT_W:0] left,
  input logic [EXP_W+MANT_W:0] right,
  output logic [EXP_W+MANT_W:0] out,
  output logic done
);
  localparam int W = 1 + EXP_W + MANT_W;
  logic v0, v1;
  logic start;
  logic [W-1:0] pipe_out, out_hold;
  assign start = go && !v0 && !v1;
  assign out   = done ? pipe_out : out_hold;

  alchitry_fp_mult_pipe #(
    .EXP_W(EXP_W),
    .MANT_W(MANT_W)
  ) u_pipe (
    .clk(clk),
    .reset(reset),
    .en(start || v0 || v1),
    .left(left),
    .right(right),
    .out(pipe_out)
  );

  always_ff @(posedge clk) begin
    if (reset) begin
      v0       <= 1'b0;
      v1       <= 1'b0;
      done     <= 1'b0;
      out_hold <= {W{1'b0}};
    end else begin
      if (done) begin
        out_hold <= pipe_out;
      end
      v0   <= start;
      v1   <= v0;
      done <= v1;
    end
  end
endmodule

// ============================================================================
// Core 5: Iterative restoring IEEE-754 Divider (exact RNE, Calyx go/done)
// ============================================================================
module alchitry_fp_div #(
  parameter EXP_W = 8,
  parameter MANT_W = 23
) (
  input logic clk,
  input logic reset,
  input logic go,
  input logic [EXP_W+MANT_W:0] left,
  input logic [EXP_W+MANT_W:0] right,
  output logic [EXP_W+MANT_W:0] out,
  output logic done
);
  localparam int W = 1 + EXP_W + MANT_W;
  localparam int EXP_MAX = (1 << EXP_W) - 1;
  localparam int BIAS = (1 << (EXP_W - 1)) - 1;
  localparam int SIG_W = MANT_W + 1;
  localparam int Q_W = MANT_W + 3; // implicit 1 + MANT_W frac + guard + round
  localparam int REM_W = SIG_W + 2;
  localparam int CNT_W = $clog2(Q_W + 2);
  localparam logic [W-1:0] QNAN = {1'b0, {EXP_W{1'b1}}, 1'b1, {(MANT_W-1){1'b0}}};

  logic [1:0] state;
  localparam logic [1:0] ST_IDLE  = 2'd0;
  localparam logic [1:0] ST_RUN   = 2'd1;
  localparam logic [1:0] ST_ROUND = 2'd2;

  logic res_sign;
  logic signed [EXP_W+1:0] res_exp;
  logic [REM_W-1:0] rem;
  logic [SIG_W-1:0] divisor;
  logic [Q_W-1:0] quot;
  logic [CNT_W-1:0] count;

  // Input decode
  logic a_sign, b_sign, a_is_zero, b_is_zero, a_is_inf, b_is_inf, a_is_nan, b_is_nan;
  logic [EXP_W-1:0] a_exp, b_exp;
  logic [MANT_W-1:0] a_frac, b_frac;
  logic [SIG_W-1:0] a_sig, b_sig;
  logic sp_nan, sp_inf, sp_zero;

  always_comb begin
    a_sign    = left[W-1];
    b_sign    = right[W-1];
    a_exp     = left[W-2:MANT_W];
    b_exp     = right[W-2:MANT_W];
    a_frac    = left[MANT_W-1:0];
    b_frac    = right[MANT_W-1:0];
    a_is_zero = (a_exp == {EXP_W{1'b0}});
    b_is_zero = (b_exp == {EXP_W{1'b0}});
    a_is_inf  = (a_exp == EXP_MAX[EXP_W-1:0]) && (a_frac == {MANT_W{1'b0}});
    b_is_inf  = (b_exp == EXP_MAX[EXP_W-1:0]) && (b_frac == {MANT_W{1'b0}});
    a_is_nan  = (a_exp == EXP_MAX[EXP_W-1:0]) && (a_frac != {MANT_W{1'b0}});
    b_is_nan  = (b_exp == EXP_MAX[EXP_W-1:0]) && (b_frac != {MANT_W{1'b0}});
    a_sig     = {1'b1, a_frac};
    b_sig     = {1'b1, b_frac};
    sp_nan    = a_is_nan || b_is_nan || (a_is_zero && b_is_zero) || (a_is_inf && b_is_inf);
    sp_inf    = !sp_nan && (a_is_inf || b_is_zero);
    sp_zero   = !sp_nan && !sp_inf && (a_is_zero || b_is_inf);
  end

  // Final rounding combinational
  logic [MANT_W-1:0] frac_pre, final_frac;
  logic guard_b, round_b, sticky_b, round_up;
  logic [MANT_W+1:0] mant_rounded;
  logic signed [EXP_W+1:0] final_exp;
  logic [W-1:0] packed_out;

  always_comb begin
    frac_pre     = quot[Q_W-2:2];
    guard_b      = quot[1];
    round_b      = quot[0];
    sticky_b     = (rem != {REM_W{1'b0}});
    round_up     = guard_b && (round_b || sticky_b || frac_pre[0]);
    mant_rounded = {1'b0, 1'b1, frac_pre} + {{(MANT_W+1){1'b0}}, round_up};

    if (mant_rounded[MANT_W+1]) begin
      final_exp  = res_exp + $signed({{(EXP_W+1){1'b0}}, 1'b1});
      final_frac = mant_rounded[MANT_W:1];
    end else begin
      final_exp  = res_exp;
      final_frac = mant_rounded[MANT_W-1:0];
    end

    if (final_exp >= $signed({2'b00, EXP_MAX[EXP_W-1:0]})) begin
      packed_out = {res_sign, EXP_MAX[EXP_W-1:0], {MANT_W{1'b0}}};
    end else if (final_exp[EXP_W+1] || (final_exp == {(EXP_W+2){1'b0}})) begin
      packed_out = {res_sign, {(W-1){1'b0}}};
    end else begin
      packed_out = {res_sign, final_exp[EXP_W-1:0], final_frac};
    end
  end

  logic [REM_W-1:0] div_ext;
  assign div_ext = {2'b00, divisor};

  always_ff @(posedge clk) begin
    if (reset) begin
      state    <= ST_IDLE;
      done     <= 1'b0;
      out      <= {W{1'b0}};
      res_sign <= 1'b0;
      res_exp  <= '0;
      rem      <= {REM_W{1'b0}};
      divisor  <= {SIG_W{1'b0}};
      quot     <= {Q_W{1'b0}};
      count    <= {CNT_W{1'b0}};
    end else begin
      done <= 1'b0;
      case (state)
        ST_IDLE: begin
          if (go && !done) begin
            if (sp_nan) begin
              out  <= QNAN;
              done <= 1'b1;
            end else if (sp_inf) begin
              out  <= {a_sign ^ b_sign, EXP_MAX[EXP_W-1:0], {MANT_W{1'b0}}};
              done <= 1'b1;
            end else if (sp_zero) begin
              out  <= {a_sign ^ b_sign, {(W-1){1'b0}}};
              done <= 1'b1;
            end else begin
              res_sign <= a_sign ^ b_sign;
              divisor  <= b_sig;
              quot     <= {Q_W{1'b0}};
              count    <= Q_W[CNT_W-1:0];
              if (a_sig < b_sig) begin
                rem     <= {1'b0, a_sig, 1'b0};
                res_exp <= $signed({2'b00, a_exp}) - $signed({2'b00, b_exp}) + $signed(BIAS[EXP_W+1:0]) - $signed({{(EXP_W+1){1'b0}}, 1'b1});
              end else begin
                rem     <= {2'b00, a_sig};
                res_exp <= $signed({2'b00, a_exp}) - $signed({2'b00, b_exp}) + $signed(BIAS[EXP_W+1:0]);
              end
              state <= ST_RUN;
            end
          end
        end
        ST_RUN: begin
          if (rem >= div_ext) begin
            rem  <= (rem - div_ext) << 1;
            quot <= {quot[Q_W-2:0], 1'b1};
          end else begin
            rem  <= rem << 1;
            quot <= {quot[Q_W-2:0], 1'b0};
          end
          if (count == {{(CNT_W-1){1'b0}}, 1'b1}) begin
            state <= ST_ROUND;
          end else begin
            count <= count - {{(CNT_W-1){1'b0}}, 1'b1};
          end
        end
        ST_ROUND: begin
          out   <= packed_out;
          done  <= 1'b1;
          state <= ST_IDLE;
        end
        default: begin
          state <= ST_IDLE;
        end
      endcase
    end
  end
endmodule

// ============================================================================
// Core 6: Iterative restoring IEEE-754 Square Root (exact RNE, Calyx go/done)
// ============================================================================
module alchitry_fp_sqrt #(
  parameter EXP_W = 8,
  parameter MANT_W = 23
) (
  input logic clk,
  input logic reset,
  input logic go,
  input logic [EXP_W+MANT_W:0] in,
  output logic [EXP_W+MANT_W:0] out,
  output logic done
);
  localparam int W = 1 + EXP_W + MANT_W;
  localparam int EXP_MAX = (1 << EXP_W) - 1;
  localparam int BIAS = (1 << (EXP_W - 1)) - 1;
  localparam int Q_W = MANT_W + 3; // implicit 1 + MANT_W frac + guard + round
  localparam int RAD_W = 2 * Q_W;
  localparam int REM_W = Q_W + 2;
  localparam int CNT_W = $clog2(Q_W + 2);
  localparam logic [W-1:0] QNAN = {1'b0, {EXP_W{1'b1}}, 1'b1, {(MANT_W-1){1'b0}}};

  logic [1:0] state;
  localparam logic [1:0] ST_IDLE  = 2'd0;
  localparam logic [1:0] ST_RUN   = 2'd1;
  localparam logic [1:0] ST_ROUND = 2'd2;

  logic [EXP_W-1:0] res_exp;
  logic [RAD_W-1:0] rad;
  logic [REM_W-1:0] rem;
  logic [Q_W-1:0] root;
  logic [CNT_W-1:0] count;

  // Input decode
  logic a_sign, a_is_zero, a_is_inf, a_is_nan;
  logic [EXP_W-1:0] a_exp;
  logic [MANT_W-1:0] a_frac;
  logic sp_zero, sp_nan, sp_inf;
  logic [EXP_W:0] exp_sum_even, exp_sum_odd;

  always_comb begin
    a_sign       = in[W-1];
    a_exp        = in[W-2:MANT_W];
    a_frac       = in[MANT_W-1:0];
    a_is_zero    = (a_exp == {EXP_W{1'b0}});
    a_is_inf     = (a_exp == EXP_MAX[EXP_W-1:0]) && (a_frac == {MANT_W{1'b0}});
    a_is_nan     = (a_exp == EXP_MAX[EXP_W-1:0]) && (a_frac != {MANT_W{1'b0}});
    sp_zero      = a_is_zero;
    sp_nan       = !sp_zero && (a_is_nan || a_sign);
    sp_inf       = !sp_zero && !sp_nan && a_is_inf;
    exp_sum_even = {1'b0, a_exp} + BIAS[EXP_W:0];
    exp_sum_odd  = {1'b0, a_exp} + BIAS[EXP_W:0] - {{EXP_W{1'b0}}, 1'b1};
  end

  logic [REM_W-1:0] rem_next, trial;
  assign rem_next = {rem[REM_W-3:0], rad[RAD_W-1:RAD_W-2]};
  assign trial    = {root, 2'b01};

  // Final rounding
  logic [MANT_W-1:0] frac_pre, final_frac;
  logic guard_b, round_b, sticky_b, round_up;
  logic [MANT_W+1:0] mant_rounded;
  logic [EXP_W-1:0] final_exp;
  logic [W-1:0] packed_out;

  always_comb begin
    frac_pre     = root[Q_W-2:2];
    guard_b      = root[1];
    round_b      = root[0];
    sticky_b     = (rem != {REM_W{1'b0}});
    round_up     = guard_b && (round_b || sticky_b || frac_pre[0]);
    mant_rounded = {1'b0, 1'b1, frac_pre} + {{(MANT_W+1){1'b0}}, round_up};

    if (mant_rounded[MANT_W+1]) begin
      final_exp  = res_exp + {{(EXP_W-1){1'b0}}, 1'b1};
      final_frac = mant_rounded[MANT_W:1];
    end else begin
      final_exp  = res_exp;
      final_frac = mant_rounded[MANT_W-1:0];
    end
    packed_out = {1'b0, final_exp, final_frac};
  end

  always_ff @(posedge clk) begin
    if (reset) begin
      state   <= ST_IDLE;
      done    <= 1'b0;
      out     <= {W{1'b0}};
      res_exp <= {EXP_W{1'b0}};
      rad     <= {RAD_W{1'b0}};
      rem     <= {REM_W{1'b0}};
      root    <= {Q_W{1'b0}};
      count   <= {CNT_W{1'b0}};
    end else begin
      done <= 1'b0;
      case (state)
        ST_IDLE: begin
          if (go && !done) begin
            if (sp_zero) begin
              out  <= {a_sign, {(W-1){1'b0}}};
              done <= 1'b1;
            end else if (sp_nan) begin
              out  <= QNAN;
              done <= 1'b1;
            end else if (sp_inf) begin
              out  <= {1'b0, EXP_MAX[EXP_W-1:0], {MANT_W{1'b0}}};
              done <= 1'b1;
            end else begin
              rem   <= {REM_W{1'b0}};
              root  <= {Q_W{1'b0}};
              count <= Q_W[CNT_W-1:0];
              // BIAS is odd (127 or 15), so unbiased exponent is even iff a_exp[0] == 1.
              if (a_exp[0]) begin
                res_exp <= exp_sum_even[EXP_W:1];
                rad     <= {2'b01, a_frac, {(RAD_W - MANT_W - 2){1'b0}}};
              end else begin
                res_exp <= exp_sum_odd[EXP_W:1];
                rad     <= {1'b1, a_frac, {(RAD_W - MANT_W - 1){1'b0}}};
              end
              state <= ST_RUN;
            end
          end
        end
        ST_RUN: begin
          if (rem_next >= trial) begin
            rem  <= rem_next - trial;
            root <= {root[Q_W-2:0], 1'b1};
          end else begin
            rem  <= rem_next;
            root <= {root[Q_W-2:0], 1'b0};
          end
          rad <= {rad[RAD_W-3:0], 2'b00};
          if (count == {{(CNT_W-1){1'b0}}, 1'b1}) begin
            state <= ST_ROUND;
          end else begin
            count <= count - {{(CNT_W-1){1'b0}}, 1'b1};
          end
        end
        ST_ROUND: begin
          out   <= packed_out;
          done  <= 1'b1;
          state <= ST_IDLE;
        end
        default: begin
          state <= ST_IDLE;
        end
      endcase
    end
  end
endmodule

// ============================================================================
// Core 7: Combinational IEEE-754 Comparator (-0.0 == +0.0, NaN unordered)
// ============================================================================
module alchitry_fp_cmp #(
  parameter EXP_W = 8,
  parameter MANT_W = 23
) (
  input logic [EXP_W+MANT_W:0] left,
  input logic [EXP_W+MANT_W:0] right,
  output logic eq,
  output logic neq,
  output logic lt,
  output logic le,
  output logic gt,
  output logic ge
);
  localparam int W = 1 + EXP_W + MANT_W;
  localparam int EXP_MAX = (1 << EXP_W) - 1;

  logic a_sign, b_sign;
  logic [EXP_W-1:0] a_exp, b_exp;
  logic [MANT_W-1:0] a_frac, b_frac;
  logic a_zero, b_zero, a_nan, b_nan, unord, both_zero;
  logic [EXP_W+MANT_W-1:0] a_mag, b_mag;

  always_comb begin
    a_sign    = left[W-1];
    b_sign    = right[W-1];
    a_exp     = left[W-2:MANT_W];
    b_exp     = right[W-2:MANT_W];
    a_frac    = left[MANT_W-1:0];
    b_frac    = right[MANT_W-1:0];
    a_zero    = (a_exp == {EXP_W{1'b0}});
    b_zero    = (b_exp == {EXP_W{1'b0}});
    a_nan     = (a_exp == EXP_MAX[EXP_W-1:0]) && (a_frac != {MANT_W{1'b0}});
    b_nan     = (b_exp == EXP_MAX[EXP_W-1:0]) && (b_frac != {MANT_W{1'b0}});
    unord     = a_nan || b_nan;
    both_zero = a_zero && b_zero;
    a_mag     = a_zero ? {(EXP_W+MANT_W){1'b0}} : {a_exp, a_frac};
    b_mag     = b_zero ? {(EXP_W+MANT_W){1'b0}} : {b_exp, b_frac};

    eq  = !unord && (both_zero || ((a_sign == b_sign) && (a_mag == b_mag)));
    lt  = !unord && !both_zero && (
            (a_sign && !b_sign)
            || (a_sign && b_sign && (a_mag > b_mag))
            || (!a_sign && !b_sign && (a_mag < b_mag))
          );
    gt  = !unord && !eq && !lt;
    neq = !eq;
    le  = eq || lt;
    ge  = eq || gt;
  end
endmodule

// ============================================================================
// Core 8: Float <-> Float Format Converter (RNE narrowing, exact widening)
// ============================================================================
module alchitry_fp_cast #(
  parameter IN_EXP = 8,
  parameter IN_MANT = 23,
  parameter OUT_EXP = 5,
  parameter OUT_MANT = 10
) (
  input logic [IN_EXP+IN_MANT:0] in,
  output logic [OUT_EXP+OUT_MANT:0] out
);
  localparam int IN_W = 1 + IN_EXP + IN_MANT;
  localparam int OUT_W = 1 + OUT_EXP + OUT_MANT;
  localparam int IN_EXP_MAX = (1 << IN_EXP) - 1;
  localparam int OUT_EXP_MAX = (1 << OUT_EXP) - 1;
  localparam int IN_BIAS = (1 << (IN_EXP - 1)) - 1;
  localparam int OUT_BIAS = (1 << (OUT_EXP - 1)) - 1;
  localparam logic [OUT_W-1:0] QNAN = {1'b0, {OUT_EXP{1'b1}}, 1'b1, {(OUT_MANT-1){1'b0}}};

  logic s;
  logic [IN_EXP-1:0] e;
  logic [IN_MANT-1:0] f;
  logic is_zero, is_inf, is_nan;
  logic signed [11:0] exp_adj;
  logic signed [11:0] final_exp;
  logic [OUT_MANT-1:0] final_frac;

  always_comb begin
    s       = in[IN_W-1];
    e       = in[IN_W-2:IN_MANT];
    f       = in[IN_MANT-1:0];
    is_zero = (e == {IN_EXP{1'b0}});
    is_inf  = (e == IN_EXP_MAX[IN_EXP-1:0]) && (f == {IN_MANT{1'b0}});
    is_nan  = (e == IN_EXP_MAX[IN_EXP-1:0]) && (f != {IN_MANT{1'b0}});
    exp_adj = $signed({{(12-IN_EXP){1'b0}}, e}) - $signed(IN_BIAS[11:0]) + $signed(OUT_BIAS[11:0]);
  end

  generate
    if (OUT_MANT > IN_MANT) begin : gen_widen
      always_comb begin
        final_exp  = exp_adj;
        final_frac = {f, {(OUT_MANT - IN_MANT){1'b0}}};
      end
    end else if (OUT_MANT == IN_MANT) begin : gen_same
      always_comb begin
        final_exp  = exp_adj;
        final_frac = f;
      end
    end else begin : gen_narrow
      localparam int DROP = IN_MANT - OUT_MANT;
      logic [OUT_MANT-1:0] frac_hi;
      logic guard_b, sticky_b, round_up;
      logic [OUT_MANT+1:0] mant_r;

      always_comb begin
        frac_hi  = f[IN_MANT-1:DROP];
        guard_b  = f[DROP-1];
        sticky_b = (DROP >= 2) ? (|f[(DROP >= 2 ? DROP-2 : 0):0]) : 1'b0;
        round_up = guard_b && (sticky_b || frac_hi[0]);
        mant_r   = {1'b0, 1'b1, frac_hi} + {{(OUT_MANT+1){1'b0}}, round_up};
        if (mant_r[OUT_MANT+1]) begin
          final_exp  = exp_adj + 12'sd1;
          final_frac = mant_r[OUT_MANT:1];
        end else begin
          final_exp  = exp_adj;
          final_frac = mant_r[OUT_MANT-1:0];
        end
      end
    end
  endgenerate

  always_comb begin
    if (is_nan) begin
      out = QNAN;
    end else if (is_inf) begin
      out = {s, OUT_EXP_MAX[OUT_EXP-1:0], {OUT_MANT{1'b0}}};
    end else if (is_zero) begin
      out = {s, {(OUT_W-1){1'b0}}};
    end else if (final_exp >= $signed(OUT_EXP_MAX[11:0])) begin
      out = {s, OUT_EXP_MAX[OUT_EXP-1:0], {OUT_MANT{1'b0}}};
    end else if (final_exp <= 12'sd0) begin
      out = {s, {(OUT_W-1){1'b0}}};
    end else begin
      out = {s, final_exp[OUT_EXP-1:0], final_frac};
    end
  end
endmodule

// ============================================================================
// Core 9: Integer / Fixed-Point -> Float Converter (exact RNE)
// ============================================================================
module alchitry_int_to_fp #(
  parameter IN_W = 32,
  parameter IS_SIGNED = 0,
  parameter FRAC_BITS = 0,
  parameter EXP_W = 8,
  parameter MANT_W = 23
) (
  input logic [IN_W-1:0] in,
  output logic [EXP_W+MANT_W:0] out
);
  localparam int IN_W_I = IN_W;
  localparam int FRAC_BITS_I = FRAC_BITS;
  localparam int OUT_W = 1 + EXP_W + MANT_W;
  localparam int EXP_MAX = (1 << EXP_W) - 1;
  localparam int BIAS = (1 << (EXP_W - 1)) - 1;
  localparam int EXT_W = MANT_W + 4; // 1 implicit + MANT_W frac + G + R + S

  logic sign_b;
  logic [IN_W-1:0] mag;
  logic is_zero;
  logic [11:0] msb_idx;
  logic [11:0] lshift_amt;
  logic found_msb;
  logic [IN_W-1:0] norm_in;
  logic [EXT_W-1:0] ext_val;
  logic [MANT_W-1:0] frac_pre, final_frac;
  logic guard_b, round_b, sticky_b, round_up;
  logic [MANT_W+1:0] mant_r;
  logic signed [11:0] exp_pre, final_exp;

  always_comb begin
    sign_b  = (IS_SIGNED != 0) ? in[IN_W-1] : 1'b0;
    mag     = sign_b ? (-in) : in;
    is_zero = (mag == {IN_W{1'b0}});

    msb_idx   = 12'd0;
    found_msb = 1'b0;
    for (int i = IN_W - 1; i >= 0; i = i - 1) begin
      if (!found_msb && mag[i]) begin
        msb_idx   = i[11:0];
        found_msb = 1'b1;
      end
    end

    lshift_amt = (IN_W_I[11:0] - 12'd1) - msb_idx;
    norm_in    = mag << lshift_amt;
    exp_pre    = $signed(msb_idx) - $signed(FRAC_BITS_I[11:0]) + $signed(BIAS[11:0]);
  end

  generate
    if (IN_W < EXT_W) begin : gen_pad
      assign ext_val = {norm_in, {(EXT_W - IN_W){1'b0}}};
    end else if (IN_W == EXT_W) begin : gen_exact
      assign ext_val = norm_in;
    end else begin : gen_trunc
      assign ext_val = {norm_in[IN_W-1 : IN_W-EXT_W+1], |norm_in[IN_W-EXT_W : 0]};
    end
  endgenerate

  always_comb begin
    frac_pre = ext_val[EXT_W-2:3];
    guard_b  = ext_val[2];
    round_b  = ext_val[1];
    sticky_b = ext_val[0];
    round_up = guard_b && (round_b || sticky_b || frac_pre[0]);
    mant_r   = {1'b0, 1'b1, frac_pre} + {{(MANT_W+1){1'b0}}, round_up};

    if (mant_r[MANT_W+1]) begin
      final_exp  = exp_pre + 12'sd1;
      final_frac = mant_r[MANT_W:1];
    end else begin
      final_exp  = exp_pre;
      final_frac = mant_r[MANT_W-1:0];
    end

    if (is_zero) begin
      out = {OUT_W{1'b0}};
    end else if (final_exp >= $signed(EXP_MAX[11:0])) begin
      out = {sign_b, EXP_MAX[EXP_W-1:0], {MANT_W{1'b0}}};
    end else if (final_exp <= 12'sd0) begin
      out = {sign_b, {(OUT_W-1){1'b0}}};
    end else begin
      out = {sign_b, final_exp[EXP_W-1:0], final_frac};
    end
  end
endmodule

// ============================================================================
// Core 10: Float -> Integer / Fixed-Point Converter (truncate toward zero)
// ============================================================================
module alchitry_fp_to_int #(
  parameter EXP_W = 8,
  parameter MANT_W = 23,
  parameter OUT_W = 32,
  parameter IS_SIGNED = 0,
  parameter FRAC_BITS = 0
) (
  input logic [EXP_W+MANT_W:0] in,
  output logic [OUT_W-1:0] out
);
  localparam int IN_W = 1 + EXP_W + MANT_W;
  localparam int OUT_W_I = OUT_W;
  localparam int MANT_W_I = MANT_W;
  localparam int FRAC_BITS_I = FRAC_BITS;
  localparam int EXP_MAX = (1 << EXP_W) - 1;
  localparam int BIAS = (1 << (EXP_W - 1)) - 1;
  localparam int WIDE_W = OUT_W + MANT_W + 1;

  logic s;
  logic [EXP_W-1:0] e;
  logic [MANT_W-1:0] f;
  logic is_zero, is_inf, is_nan;
  logic signed [11:0] e_scaled, shift_amt;
  logic [11:0] shift_pos, shift_neg;
  logic [WIDE_W-1:0] wide_sig, shifted;
  logic [OUT_W-1:0] mag_out;

  always_comb begin
    s         = in[IN_W-1];
    e         = in[IN_W-2:MANT_W];
    f         = in[MANT_W-1:0];
    is_zero   = (e == {EXP_W{1'b0}});
    is_inf    = (e == EXP_MAX[EXP_W-1:0]) && (f == {MANT_W{1'b0}});
    is_nan    = (e == EXP_MAX[EXP_W-1:0]) && (f != {MANT_W{1'b0}});
    e_scaled  = $signed({{(12-EXP_W){1'b0}}, e}) - $signed(BIAS[11:0]) + $signed(FRAC_BITS_I[11:0]);
    shift_amt = e_scaled - $signed(MANT_W_I[11:0]);
    shift_pos = shift_amt[11:0];
    shift_neg = 12'd0 - shift_amt[11:0];
    wide_sig  = {{OUT_W{1'b0}}, 1'b1, f};

    if (shift_amt >= 12'sd0) begin
      shifted = wide_sig << shift_pos;
    end else begin
      shifted = wide_sig >> shift_neg;
    end
    mag_out = shifted[OUT_W-1:0];
  end

  generate
    if (OUT_W == 1) begin : gen_out1
      always_comb begin
        if (is_zero || is_nan) begin
          out = 1'b0;
        end else if (IS_SIGNED == 0) begin
          if (s || (!is_inf && e_scaled < 12'sd0)) begin
            out = 1'b0;
          end else begin
            out = 1'b1;
          end
        end else begin
          if (s && (is_inf || e_scaled >= 12'sd0)) begin
            out = 1'b1;
          end else begin
            out = 1'b0;
          end
        end
      end
    end else begin : gen_out_wide
      always_comb begin
        if (is_zero || is_nan) begin
          out = {OUT_W{1'b0}};
        end else if (IS_SIGNED == 0) begin
          if (s || (!is_inf && e_scaled < 12'sd0)) begin
            out = {OUT_W{1'b0}};
          end else if (is_inf || e_scaled >= $signed(OUT_W_I[11:0])) begin
            out = {OUT_W{1'b1}};
          end else begin
            out = mag_out;
          end
        end else begin
          if (!is_inf && e_scaled < 12'sd0) begin
            out = {OUT_W{1'b0}};
          end else if (!s && (is_inf || e_scaled >= $signed(OUT_W_I[11:0] - 12'sd1))) begin
            out = {1'b0, {(OUT_W-1){1'b1}}};
          end else if (s && (is_inf || e_scaled >= $signed(OUT_W_I[11:0] - 12'sd1))) begin
            out = {1'b1, {(OUT_W-1){1'b0}}};
          end else if (s) begin
            out = -mag_out;
          end else begin
            out = mag_out;
          end
        end
      end
    end
  endgenerate
endmodule

// ============================================================================
// Named Format Wrappers: float32 (8, 23)
// ============================================================================
module std_f32_add (
  input logic clk, input logic reset, input logic go,
  input logic [31:0] left, input logic [31:0] right,
  output logic [31:0] out, output logic done
);
  alchitry_fp_add_calyx #(.EXP_W(8), .MANT_W(23), .SUB_OP(0)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_f32_sub (
  input logic clk, input logic reset, input logic go,
  input logic [31:0] left, input logic [31:0] right,
  output logic [31:0] out, output logic done
);
  alchitry_fp_add_calyx #(.EXP_W(8), .MANT_W(23), .SUB_OP(1)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_f32_mult (
  input logic clk, input logic reset, input logic go,
  input logic [31:0] left, input logic [31:0] right,
  output logic [31:0] out, output logic done
);
  alchitry_fp_mult_calyx #(.EXP_W(8), .MANT_W(23)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_f32_div (
  input logic clk, input logic reset, input logic go,
  input logic [31:0] left, input logic [31:0] right,
  output logic [31:0] out, output logic done
);
  alchitry_fp_div #(.EXP_W(8), .MANT_W(23)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_f32_sqrt (
  input logic clk, input logic reset, input logic go,
  input logic [31:0] in,
  output logic [31:0] out, output logic done
);
  alchitry_fp_sqrt #(.EXP_W(8), .MANT_W(23)) u (
    .clk(clk), .reset(reset), .go(go), .in(in), .out(out), .done(done)
  );
endmodule

module std_f32_neg (
  input logic [31:0] in,
  output logic [31:0] out
);
  assign out = {~in[31], in[30:0]};
endmodule

module std_f32_eq (input logic [31:0] left, input logic [31:0] right, output logic out);
  logic _neq, _lt, _le, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(23)) u (.left(left), .right(right), .eq(out), .neq(_neq), .lt(_lt), .le(_le), .gt(_gt), .ge(_ge));
endmodule

module std_f32_neq (input logic [31:0] left, input logic [31:0] right, output logic out);
  logic _eq, _lt, _le, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(23)) u (.left(left), .right(right), .eq(_eq), .neq(out), .lt(_lt), .le(_le), .gt(_gt), .ge(_ge));
endmodule

module std_f32_lt (input logic [31:0] left, input logic [31:0] right, output logic out);
  logic _eq, _neq, _le, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(23)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(out), .le(_le), .gt(_gt), .ge(_ge));
endmodule

module std_f32_le (input logic [31:0] left, input logic [31:0] right, output logic out);
  logic _eq, _neq, _lt, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(23)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(_lt), .le(out), .gt(_gt), .ge(_ge));
endmodule

module std_f32_gt (input logic [31:0] left, input logic [31:0] right, output logic out);
  logic _eq, _neq, _lt, _le, _ge;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(23)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(_lt), .le(_le), .gt(out), .ge(_ge));
endmodule

module std_f32_ge (input logic [31:0] left, input logic [31:0] right, output logic out);
  logic _eq, _neq, _lt, _le, _gt;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(23)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(_lt), .le(_le), .gt(_gt), .ge(out));
endmodule

// ============================================================================
// Named Format Wrappers: float16 (5, 10)
// ============================================================================
module std_f16_add (
  input logic clk, input logic reset, input logic go,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out, output logic done
);
  alchitry_fp_add_calyx #(.EXP_W(5), .MANT_W(10), .SUB_OP(0)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_f16_sub (
  input logic clk, input logic reset, input logic go,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out, output logic done
);
  alchitry_fp_add_calyx #(.EXP_W(5), .MANT_W(10), .SUB_OP(1)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_f16_mult (
  input logic clk, input logic reset, input logic go,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out, output logic done
);
  alchitry_fp_mult_calyx #(.EXP_W(5), .MANT_W(10)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_f16_div (
  input logic clk, input logic reset, input logic go,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out, output logic done
);
  alchitry_fp_div #(.EXP_W(5), .MANT_W(10)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_f16_sqrt (
  input logic clk, input logic reset, input logic go,
  input logic [15:0] in,
  output logic [15:0] out, output logic done
);
  alchitry_fp_sqrt #(.EXP_W(5), .MANT_W(10)) u (
    .clk(clk), .reset(reset), .go(go), .in(in), .out(out), .done(done)
  );
endmodule

module std_f16_neg (
  input logic [15:0] in,
  output logic [15:0] out
);
  assign out = {~in[15], in[14:0]};
endmodule

module std_f16_eq (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _neq, _lt, _le, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(5), .MANT_W(10)) u (.left(left), .right(right), .eq(out), .neq(_neq), .lt(_lt), .le(_le), .gt(_gt), .ge(_ge));
endmodule

module std_f16_neq (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _eq, _lt, _le, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(5), .MANT_W(10)) u (.left(left), .right(right), .eq(_eq), .neq(out), .lt(_lt), .le(_le), .gt(_gt), .ge(_ge));
endmodule

module std_f16_lt (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _eq, _neq, _le, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(5), .MANT_W(10)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(out), .le(_le), .gt(_gt), .ge(_ge));
endmodule

module std_f16_le (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _eq, _neq, _lt, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(5), .MANT_W(10)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(_lt), .le(out), .gt(_gt), .ge(_ge));
endmodule

module std_f16_gt (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _eq, _neq, _lt, _le, _ge;
  alchitry_fp_cmp #(.EXP_W(5), .MANT_W(10)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(_lt), .le(_le), .gt(out), .ge(_ge));
endmodule

module std_f16_ge (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _eq, _neq, _lt, _le, _gt;
  alchitry_fp_cmp #(.EXP_W(5), .MANT_W(10)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(_lt), .le(_le), .gt(_gt), .ge(out));
endmodule

// ============================================================================
// Named Format Wrappers: bfloat16 (8, 7)
// ============================================================================
module std_bf16_add (
  input logic clk, input logic reset, input logic go,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out, output logic done
);
  alchitry_fp_add_calyx #(.EXP_W(8), .MANT_W(7), .SUB_OP(0)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_bf16_sub (
  input logic clk, input logic reset, input logic go,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out, output logic done
);
  alchitry_fp_add_calyx #(.EXP_W(8), .MANT_W(7), .SUB_OP(1)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_bf16_mult (
  input logic clk, input logic reset, input logic go,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out, output logic done
);
  alchitry_fp_mult_calyx #(.EXP_W(8), .MANT_W(7)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_bf16_div (
  input logic clk, input logic reset, input logic go,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out, output logic done
);
  alchitry_fp_div #(.EXP_W(8), .MANT_W(7)) u (
    .clk(clk), .reset(reset), .go(go), .left(left), .right(right), .out(out), .done(done)
  );
endmodule

module std_bf16_sqrt (
  input logic clk, input logic reset, input logic go,
  input logic [15:0] in,
  output logic [15:0] out, output logic done
);
  alchitry_fp_sqrt #(.EXP_W(8), .MANT_W(7)) u (
    .clk(clk), .reset(reset), .go(go), .in(in), .out(out), .done(done)
  );
endmodule

module std_bf16_neg (
  input logic [15:0] in,
  output logic [15:0] out
);
  assign out = {~in[15], in[14:0]};
endmodule

module std_bf16_eq (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _neq, _lt, _le, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(7)) u (.left(left), .right(right), .eq(out), .neq(_neq), .lt(_lt), .le(_le), .gt(_gt), .ge(_ge));
endmodule

module std_bf16_neq (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _eq, _lt, _le, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(7)) u (.left(left), .right(right), .eq(_eq), .neq(out), .lt(_lt), .le(_le), .gt(_gt), .ge(_ge));
endmodule

module std_bf16_lt (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _eq, _neq, _le, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(7)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(out), .le(_le), .gt(_gt), .ge(_ge));
endmodule

module std_bf16_le (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _eq, _neq, _lt, _gt, _ge;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(7)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(_lt), .le(out), .gt(_gt), .ge(_ge));
endmodule

module std_bf16_gt (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _eq, _neq, _lt, _le, _ge;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(7)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(_lt), .le(_le), .gt(out), .ge(_ge));
endmodule

module std_bf16_ge (input logic [15:0] left, input logic [15:0] right, output logic out);
  logic _eq, _neq, _lt, _le, _gt;
  alchitry_fp_cmp #(.EXP_W(8), .MANT_W(7)) u (.left(left), .right(right), .eq(_eq), .neq(_neq), .lt(_lt), .le(_le), .gt(_gt), .ge(out));
endmodule

// ============================================================================
// Float <-> Float Cast Wrappers
// ============================================================================
module std_f32_to_f16 (input logic [31:0] in, output logic [15:0] out);
  alchitry_fp_cast #(.IN_EXP(8), .IN_MANT(23), .OUT_EXP(5), .OUT_MANT(10)) u (.in(in), .out(out));
endmodule

module std_f32_to_bf16 (input logic [31:0] in, output logic [15:0] out);
  alchitry_fp_cast #(.IN_EXP(8), .IN_MANT(23), .OUT_EXP(8), .OUT_MANT(7)) u (.in(in), .out(out));
endmodule

module std_f16_to_f32 (input logic [15:0] in, output logic [31:0] out);
  alchitry_fp_cast #(.IN_EXP(5), .IN_MANT(10), .OUT_EXP(8), .OUT_MANT(23)) u (.in(in), .out(out));
endmodule

module std_f16_to_bf16 (input logic [15:0] in, output logic [15:0] out);
  alchitry_fp_cast #(.IN_EXP(5), .IN_MANT(10), .OUT_EXP(8), .OUT_MANT(7)) u (.in(in), .out(out));
endmodule

module std_bf16_to_f32 (input logic [15:0] in, output logic [31:0] out);
  alchitry_fp_cast #(.IN_EXP(8), .IN_MANT(7), .OUT_EXP(8), .OUT_MANT(23)) u (.in(in), .out(out));
endmodule

module std_bf16_to_f16 (input logic [15:0] in, output logic [15:0] out);
  alchitry_fp_cast #(.IN_EXP(8), .IN_MANT(7), .OUT_EXP(5), .OUT_MANT(10)) u (.in(in), .out(out));
endmodule

// ============================================================================
// Integer / Fixed-Point <-> Float Cast Wrappers
// ============================================================================
module std_int_to_f32 #(
  parameter IN_W = 32,
  parameter IS_SIGNED = 0,
  parameter FRAC_BITS = 0
) (
  input logic [IN_W-1:0] in,
  output logic [31:0] out
);
  alchitry_int_to_fp #(
    .IN_W(IN_W), .IS_SIGNED(IS_SIGNED), .FRAC_BITS(FRAC_BITS), .EXP_W(8), .MANT_W(23)
  ) u (.in(in), .out(out));
endmodule

module std_int_to_f16 #(
  parameter IN_W = 32,
  parameter IS_SIGNED = 0,
  parameter FRAC_BITS = 0
) (
  input logic [IN_W-1:0] in,
  output logic [15:0] out
);
  alchitry_int_to_fp #(
    .IN_W(IN_W), .IS_SIGNED(IS_SIGNED), .FRAC_BITS(FRAC_BITS), .EXP_W(5), .MANT_W(10)
  ) u (.in(in), .out(out));
endmodule

module std_int_to_bf16 #(
  parameter IN_W = 32,
  parameter IS_SIGNED = 0,
  parameter FRAC_BITS = 0
) (
  input logic [IN_W-1:0] in,
  output logic [15:0] out
);
  alchitry_int_to_fp #(
    .IN_W(IN_W), .IS_SIGNED(IS_SIGNED), .FRAC_BITS(FRAC_BITS), .EXP_W(8), .MANT_W(7)
  ) u (.in(in), .out(out));
endmodule

module std_f32_to_int #(
  parameter OUT_W = 32,
  parameter IS_SIGNED = 0,
  parameter FRAC_BITS = 0
) (
  input logic [31:0] in,
  output logic [OUT_W-1:0] out
);
  alchitry_fp_to_int #(
    .EXP_W(8), .MANT_W(23), .OUT_W(OUT_W), .IS_SIGNED(IS_SIGNED), .FRAC_BITS(FRAC_BITS)
  ) u (.in(in), .out(out));
endmodule

module std_f16_to_int #(
  parameter OUT_W = 32,
  parameter IS_SIGNED = 0,
  parameter FRAC_BITS = 0
) (
  input logic [15:0] in,
  output logic [OUT_W-1:0] out
);
  alchitry_fp_to_int #(
    .EXP_W(5), .MANT_W(10), .OUT_W(OUT_W), .IS_SIGNED(IS_SIGNED), .FRAC_BITS(FRAC_BITS)
  ) u (.in(in), .out(out));
endmodule

module std_bf16_to_int #(
  parameter OUT_W = 32,
  parameter IS_SIGNED = 0,
  parameter FRAC_BITS = 0
) (
  input logic [15:0] in,
  output logic [OUT_W-1:0] out
);
  alchitry_fp_to_int #(
    .EXP_W(8), .MANT_W(7), .OUT_W(OUT_W), .IS_SIGNED(IS_SIGNED), .FRAC_BITS(FRAC_BITS)
  ) u (.in(in), .out(out));
endmodule

// ============================================================================
// Streaming II=1 Pipelined FP Wrappers (for `hls pipeline` & `pipeline for`)
// ============================================================================
module alchitry_pipe_f32_add (
  input logic clk, input logic reset, input logic en,
  input logic [31:0] left, input logic [31:0] right,
  output logic [31:0] out
);
  alchitry_fp_add_pipe #(.EXP_W(8), .MANT_W(23), .SUB_OP(0)) u (
    .clk(clk), .reset(reset), .en(en), .left(left), .right(right), .out(out)
  );
endmodule

module alchitry_pipe_f32_sub (
  input logic clk, input logic reset, input logic en,
  input logic [31:0] left, input logic [31:0] right,
  output logic [31:0] out
);
  alchitry_fp_add_pipe #(.EXP_W(8), .MANT_W(23), .SUB_OP(1)) u (
    .clk(clk), .reset(reset), .en(en), .left(left), .right(right), .out(out)
  );
endmodule

module alchitry_pipe_f32_mult (
  input logic clk, input logic reset, input logic en,
  input logic [31:0] left, input logic [31:0] right,
  output logic [31:0] out
);
  alchitry_fp_mult_pipe #(.EXP_W(8), .MANT_W(23)) u (
    .clk(clk), .reset(reset), .en(en), .left(left), .right(right), .out(out)
  );
endmodule

module alchitry_pipe_f16_add (
  input logic clk, input logic reset, input logic en,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out
);
  alchitry_fp_add_pipe #(.EXP_W(5), .MANT_W(10), .SUB_OP(0)) u (
    .clk(clk), .reset(reset), .en(en), .left(left), .right(right), .out(out)
  );
endmodule

module alchitry_pipe_f16_sub (
  input logic clk, input logic reset, input logic en,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out
);
  alchitry_fp_add_pipe #(.EXP_W(5), .MANT_W(10), .SUB_OP(1)) u (
    .clk(clk), .reset(reset), .en(en), .left(left), .right(right), .out(out)
  );
endmodule

module alchitry_pipe_f16_mult (
  input logic clk, input logic reset, input logic en,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out
);
  alchitry_fp_mult_pipe #(.EXP_W(5), .MANT_W(10)) u (
    .clk(clk), .reset(reset), .en(en), .left(left), .right(right), .out(out)
  );
endmodule

module alchitry_pipe_bf16_add (
  input logic clk, input logic reset, input logic en,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out
);
  alchitry_fp_add_pipe #(.EXP_W(8), .MANT_W(7), .SUB_OP(0)) u (
    .clk(clk), .reset(reset), .en(en), .left(left), .right(right), .out(out)
  );
endmodule

module alchitry_pipe_bf16_sub (
  input logic clk, input logic reset, input logic en,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out
);
  alchitry_fp_add_pipe #(.EXP_W(8), .MANT_W(7), .SUB_OP(1)) u (
    .clk(clk), .reset(reset), .en(en), .left(left), .right(right), .out(out)
  );
endmodule

module alchitry_pipe_bf16_mult (
  input logic clk, input logic reset, input logic en,
  input logic [15:0] left, input logic [15:0] right,
  output logic [15:0] out
);
  alchitry_fp_mult_pipe #(.EXP_W(8), .MANT_W(7)) u (
    .clk(clk), .reset(reset), .en(en), .left(left), .right(right), .out(out)
  );
endmodule
