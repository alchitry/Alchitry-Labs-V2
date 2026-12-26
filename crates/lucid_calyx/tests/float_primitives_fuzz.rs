//! Bit-exact verification & fuzz tests for Alchitry's synthesizable IEEE-754
//! (`float32`, `float16`) and `bfloat16` SystemVerilog primitives in Icarus
//! Verilog (`iverilog` + `vvp`) against Rust software reference models.

use std::fmt::Write as _;
use std::process::Command;

use lucid_calyx::float_primitives_sv;

const F32_QNAN: u32 = 0x7fc0_0000;
const F16_QNAN: u16 = 0x7e00;
const BF16_QNAN: u16 = 0x7fc0;

fn tool_available(name: &str) -> bool {
    Command::new(name)
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
        || Command::new(name)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
}

// ============================================================================
// Exact Software IEEE-754 Reference Models (FTZ + RNE)
// ============================================================================

/// Flush-to-zero subnormal f32 -> signed +/-0.0.
fn ftz_f32(bits: u32) -> f32 {
    let exp = (bits >> 23) & 0xff;
    if exp == 0 {
        f32::from_bits(bits & 0x8000_0000)
    } else {
        f32::from_bits(bits)
    }
}

/// Canonicalize f32 result under FTZ + canonical qNaN.
fn canon_f32(val: f32) -> u32 {
    if val.is_nan() {
        return F32_QNAN;
    }
    let bits = val.to_bits();
    let exp = (bits >> 23) & 0xff;
    if exp == 0 { bits & 0x8000_0000 } else { bits }
}

/// Exact f32 -> bf16 conversion with FTZ + RNE.
fn f32_to_bf16(bits: u32) -> u16 {
    let sign = (bits >> 31) as u16;
    let exp = (bits >> 23) & 0xff;
    let frac = bits & 0x007f_ffff;
    if exp == 0xff {
        if frac != 0 {
            return BF16_QNAN;
        }
        return (sign << 15) | 0x7f80;
    }
    if exp == 0 {
        return sign << 15;
    }
    let frac_hi = frac >> 16;
    let guard = (frac >> 15) & 1;
    let sticky = u32::from((frac & 0x7fff) != 0);
    let round_up = u32::from(guard == 1 && (sticky == 1 || (frac_hi & 1) == 1));
    let mut mant = (1u32 << 7) | frac_hi;
    mant += round_up;
    let mut out_exp = exp;
    if (mant >> 8) != 0 {
        mant >>= 1;
        out_exp += 1;
    }
    if out_exp >= 0xff {
        return (sign << 15) | 0x7f80;
    }
    (sign << 15) | ((out_exp as u16) << 7) | ((mant & 0x7f) as u16)
}

/// Exact bf16 -> f32 conversion (FTZ subnormals).
fn bf16_to_f32(bits: u16) -> u32 {
    let sign = (bits >> 15) as u32;
    let exp = ((bits >> 7) & 0xff) as u32;
    let frac = (bits & 0x7f) as u32;
    if exp == 0xff {
        if frac != 0 {
            return F32_QNAN;
        }
        return (sign << 31) | 0x7f80_0000;
    }
    if exp == 0 {
        return sign << 31;
    }
    (sign << 31) | (exp << 23) | (frac << 16)
}

/// Exact f64 -> f16 (IEEE-754 binary16, 1/5/10, bias 15) with FTZ + RNE.
fn f64_to_f16_ftz_rne(v: f64) -> u16 {
    if v.is_nan() {
        return F16_QNAN;
    }
    let bits = v.to_bits();
    let sign = (bits >> 63) as u16;
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & 0x000f_ffff_ffff_ffff;
    if exp == 0x7ff {
        return (sign << 15) | 0x7c00;
    }
    if exp == 0 {
        return sign << 15;
    }
    let unbiased = exp - 1023;
    let mut out_exp = unbiased + 15;
    // Drop bottom 42 bits of 52-bit f64 fraction with exact RNE.
    let frac_hi = (frac >> 42) as u32;
    let guard = (frac >> 41) & 1;
    let sticky = u64::from((frac & ((1u64 << 41) - 1)) != 0);
    let round_up = u32::from(guard == 1 && (sticky == 1 || (frac_hi & 1) == 1));
    let mut mant = (1u32 << 10) | frac_hi;
    mant += round_up;
    if (mant >> 11) != 0 {
        mant >>= 1;
        out_exp += 1;
    }
    if out_exp >= 31 {
        return (sign << 15) | 0x7c00;
    }
    if out_exp <= 0 {
        return sign << 15;
    }
    (sign << 15) | ((out_exp as u16) << 10) | ((mant & 0x3ff) as u16)
}

/// Exact f64 -> bf16 (1/8/7, bias 127) with FTZ + RNE.
fn f64_to_bf16_ftz_rne(v: f64) -> u16 {
    if v.is_nan() {
        return BF16_QNAN;
    }
    let bits = v.to_bits();
    let sign = (bits >> 63) as u16;
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & 0x000f_ffff_ffff_ffff;
    if exp == 0x7ff {
        return (sign << 15) | 0x7f80;
    }
    if exp == 0 {
        return sign << 15;
    }
    let unbiased = exp - 1023;
    let mut out_exp = unbiased + 127;
    let frac_hi = (frac >> 45) as u32;
    let guard = (frac >> 44) & 1;
    let sticky = u64::from((frac & ((1u64 << 44) - 1)) != 0);
    let round_up = u32::from(guard == 1 && (sticky == 1 || (frac_hi & 1) == 1));
    let mut mant = (1u32 << 7) | frac_hi;
    mant += round_up;
    if (mant >> 8) != 0 {
        mant >>= 1;
        out_exp += 1;
    }
    if out_exp >= 255 {
        return (sign << 15) | 0x7f80;
    }
    if out_exp <= 0 {
        return sign << 15;
    }
    (sign << 15) | ((out_exp as u16) << 7) | ((mant & 0x7f) as u16)
}

/// Exact f16 -> f64 (FTZ subnormals).
fn f16_to_f64(bits: u16) -> f64 {
    let sign = ((bits >> 15) as u64) << 63;
    let exp = ((bits >> 10) & 0x1f) as i32;
    let frac = (bits & 0x3ff) as u64;
    if exp == 31 {
        if frac != 0 {
            return f64::NAN;
        }
        return f64::from_bits(sign | (0x7ffu64 << 52));
    }
    if exp == 0 {
        return f64::from_bits(sign);
    }
    let exp64 = ((exp - 15 + 1023) as u64) << 52;
    f64::from_bits(sign | exp64 | (frac << 42))
}

fn f16_to_f32(bits: u16) -> u32 {
    let v = f16_to_f64(bits);
    if v.is_nan() {
        return F32_QNAN;
    }
    canon_f32(v as f32)
}

fn f32_to_f16(bits: u32) -> u16 {
    let v = ftz_f32(bits) as f64;
    f64_to_f16_ftz_rne(v)
}

fn bf16_to_f64(bits: u16) -> f64 {
    f32::from_bits(bf16_to_f32(bits)) as f64
}

fn f32_to_int_ref(bits: u32, out_w: u32, signed: bool, frac_bits: i32) -> u32 {
    let v = ftz_f32(bits) as f64;
    if v.is_nan() || v == 0.0 {
        return 0;
    }
    let scaled = v * (2.0f64).powi(frac_bits);
    let mask = if out_w == 32 {
        u32::MAX
    } else {
        (1u32 << out_w) - 1
    };
    if !signed {
        if scaled < 0.0 {
            return 0;
        }
        let max_u = if out_w == 32 {
            u32::MAX as f64
        } else {
            ((1u64 << out_w) - 1) as f64
        };
        if !scaled.is_finite() || scaled >= (1u64 << out_w) as f64 {
            return mask;
        }
        (scaled.trunc().min(max_u) as u32) & mask
    } else {
        let max_s = (1i64 << (out_w - 1)) - 1;
        let min_s = -(1i64 << (out_w - 1));
        if scaled.is_infinite() {
            return if scaled.is_sign_positive() {
                (max_s as u32) & mask
            } else {
                (min_s as u32) & mask
            };
        }
        if scaled >= (1i64 << (out_w - 1)) as f64 {
            return (max_s as u32) & mask;
        }
        if scaled <= min_s as f64 {
            return (min_s as u32) & mask;
        }
        (scaled.trunc() as i64 as u32) & mask
    }
}

/// Deterministic xorshift64 PRNG so fuzz vectors are 100% reproducible.
struct Rng(u64);
impl Rng {
    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 16) as u32
    }
}

fn run_iverilog_tb(name: &str, tb_sv: &str) -> String {
    let dir = std::env::temp_dir().join(format!("alchitry_fp_fuzz_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let prim_path = dir.join("float.sv");
    let tb_path = dir.join("tb.sv");
    let vvp_path = dir.join("sim.vvp");
    std::fs::write(&prim_path, float_primitives_sv()).unwrap();
    std::fs::write(&tb_path, tb_sv).unwrap();

    let compile = Command::new("iverilog")
        .args(["-g2012", "-o"])
        .arg(&vvp_path)
        .arg(&prim_path)
        .arg(&tb_path)
        .output()
        .expect("iverilog must run");
    assert!(
        compile.status.success(),
        "iverilog failed for {name}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr)
    );

    let run = Command::new("vvp")
        .arg(&vvp_path)
        .output()
        .expect("vvp must run");
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "vvp failed for {name}:\nstdout: {stdout}\nstderr: {stderr}"
    );
    stdout
}

#[test]
fn fuzz_float32_primitives_bit_exact_against_rust_f32() {
    if !tool_available("iverilog") || !tool_available("vvp") {
        eprintln!("skipping float32 fuzz test: iverilog/vvp not installed");
        return;
    }

    let mut rng = Rng(0x5eed_f320_1234_5678);
    let corner_f32: &[u32] = &[
        0x0000_0000, // +0.0
        0x8000_0000, // -0.0
        0x0000_0001, // +subnormal (FTZ -> +0.0)
        0x807f_ffff, // -subnormal (FTZ -> -0.0)
        0x0080_0000, // min normal
        0x3f80_0000, // +1.0
        0xbf80_0000, // -1.0
        0x3fc0_0000, // +1.5
        0x4000_0000, // +2.0
        0x4049_0fdb, // +pi
        0xc2c8_0000, // -100.0
        0x4b00_0000, // 2^23 (exact RNE tie generator)
        0x7f7f_ffff, // max finite
        0x7f80_0000, // +Inf
        0xff80_0000, // -Inf
        0x7fc0_0000, // qNaN
        0x7f80_0001, // sNaN
    ];

    let mut pairs: Vec<(u32, u32)> = Vec::new();
    // All corner-case combinations
    for &a in corner_f32 {
        for &b in corner_f32 {
            pairs.push((a, b));
        }
    }
    // 250 deterministic random normal pairs covering wide exponents & RNE ties
    for _ in 0..250 {
        let sa = rng.next_u32() & 1;
        let sb = rng.next_u32() & 1;
        let ea = 1 + (rng.next_u32() % 253);
        // Keep half of pairs near each other in exponent to stress alignment & cancellation
        let eb = if (rng.next_u32() & 1) == 0 {
            (ea as i32 + (rng.next_u32() % 31) as i32 - 15).clamp(1, 254) as u32
        } else {
            1 + (rng.next_u32() % 253)
        };
        let fa = rng.next_u32() & 0x007f_ffff;
        let fb = rng.next_u32() & 0x007f_ffff;
        pairs.push(((sa << 31) | (ea << 23) | fa, (sb << 31) | (eb << 23) | fb));
    }

    let mut tb = String::new();
    writeln!(
        tb,
        r#"module tb;
  logic clk = 0;
  always #5 clk = ~clk;
  logic reset = 1;
  logic go_add = 0, go_sub = 0, go_mul = 0, go_div = 0, go_sqrt = 0;
  logic [31:0] a = 0, b = 0;
  logic [31:0] out_add, out_sub, out_mul, out_div, out_sqrt, out_neg;
  logic done_add, done_sub, done_mul, done_div, done_sqrt;
  logic eq_o, neq_o, lt_o, le_o, gt_o, ge_o;
  logic [15:0] out_f16, out_bf16;
  logic [31:0] out_u32, out_s32;
  logic [15:0] out_fx88;
  logic [31:0] from_u32, from_s16, from_fx88;
  logic [31:0] in_u32 = 0;
  logic [15:0] in_s16 = 0, in_fx88 = 0;

  std_f32_add  u_add  (.clk(clk), .reset(reset), .go(go_add),  .left(a), .right(b), .out(out_add),  .done(done_add));
  std_f32_sub  u_sub  (.clk(clk), .reset(reset), .go(go_sub),  .left(a), .right(b), .out(out_sub),  .done(done_sub));
  std_f32_mult u_mul  (.clk(clk), .reset(reset), .go(go_mul),  .left(a), .right(b), .out(out_mul),  .done(done_mul));
  std_f32_div  u_div  (.clk(clk), .reset(reset), .go(go_div),  .left(a), .right(b), .out(out_div),  .done(done_div));
  std_f32_sqrt u_sqrt (.clk(clk), .reset(reset), .go(go_sqrt), .in(a),              .out(out_sqrt), .done(done_sqrt));
  std_f32_neg  u_neg  (.in(a), .out(out_neg));
  std_f32_eq   u_eq   (.left(a), .right(b), .out(eq_o));
  std_f32_neq  u_neq  (.left(a), .right(b), .out(neq_o));
  std_f32_lt   u_lt   (.left(a), .right(b), .out(lt_o));
  std_f32_le   u_le   (.left(a), .right(b), .out(le_o));
  std_f32_gt   u_gt   (.left(a), .right(b), .out(gt_o));
  std_f32_ge   u_ge   (.left(a), .right(b), .out(ge_o));
  std_f32_to_f16  u_to_f16  (.in(a), .out(out_f16));
  std_f32_to_bf16 u_to_bf16 (.in(a), .out(out_bf16));
  std_f32_to_int #(.OUT_W(32), .IS_SIGNED(0), .FRAC_BITS(0)) u_to_u32  (.in(a), .out(out_u32));
  std_f32_to_int #(.OUT_W(32), .IS_SIGNED(1), .FRAC_BITS(0)) u_to_s32  (.in(a), .out(out_s32));
  std_f32_to_int #(.OUT_W(16), .IS_SIGNED(1), .FRAC_BITS(8)) u_to_fx88 (.in(a), .out(out_fx88));
  std_int_to_f32 #(.IN_W(32),  .IS_SIGNED(0), .FRAC_BITS(0)) u_fm_u32  (.in(in_u32),  .out(from_u32));
  std_int_to_f32 #(.IN_W(16),  .IS_SIGNED(1), .FRAC_BITS(0)) u_fm_s16  (.in(in_s16),  .out(from_s16));
  std_int_to_f32 #(.IN_W(16),  .IS_SIGNED(1), .FRAC_BITS(8)) u_fm_fx88 (.in(in_fx88), .out(from_fx88));

  integer errors = 0;

  task automatic check_pair(
    input [31:0] va, input [31:0] vb,
    input [31:0] exp_add, input [31:0] exp_sub, input [31:0] exp_mul,
    input [31:0] exp_div, input [31:0] exp_sqrt, input [31:0] exp_neg,
    input [5:0] exp_cmp,
    input [15:0] exp_f16, input [15:0] exp_bf16,
    input [31:0] exp_u32, input [31:0] exp_s32, input [15:0] exp_fx88
  );
    logic [5:0] got_cmp;
    begin
      a = va;
      b = vb;
      #1;
      got_cmp = {{ge_o, gt_o, le_o, lt_o, neq_o, eq_o}};
      if (out_neg !== exp_neg) begin
        $display("FAIL f32_neg a=%h got=%h exp=%h", va, out_neg, exp_neg);
        errors = errors + 1;
      end
      if (got_cmp !== exp_cmp) begin
        $display("FAIL f32_cmp a=%h b=%h got=%b exp=%b", va, vb, got_cmp, exp_cmp);
        errors = errors + 1;
      end
      if (out_f16 !== exp_f16) begin
        $display("FAIL f32_to_f16 a=%h got=%h exp=%h", va, out_f16, exp_f16);
        errors = errors + 1;
      end
      if (out_bf16 !== exp_bf16) begin
        $display("FAIL f32_to_bf16 a=%h got=%h exp=%h", va, out_bf16, exp_bf16);
        errors = errors + 1;
      end
      if (out_u32 !== exp_u32) begin
        $display("FAIL f32_to_u32 a=%h got=%h exp=%h", va, out_u32, exp_u32);
        errors = errors + 1;
      end
      if (out_s32 !== exp_s32) begin
        $display("FAIL f32_to_s32 a=%h got=%h exp=%h", va, out_s32, exp_s32);
        errors = errors + 1;
      end
      if (out_fx88 !== exp_fx88) begin
        $display("FAIL f32_to_fx88 a=%h got=%h exp=%h", va, out_fx88, exp_fx88);
        errors = errors + 1;
      end

      @(negedge clk);
      go_add = 1; go_sub = 1; go_mul = 1; go_div = 1; go_sqrt = 1;
      @(posedge clk);
      #1;
      go_add = 0; go_sub = 0; go_mul = 0; go_div = 0; go_sqrt = 0;

      // Capture early 1-cycle done pulses from div/sqrt while waiting for 3-cycle add/sub/mul
      begin : wait_all
        logic saw_div, saw_sqrt;
        logic [31:0] cap_div, cap_sqrt;
        saw_div = done_div;
        saw_sqrt = done_sqrt;
        if (done_div) cap_div = out_div;
        if (done_sqrt) cap_sqrt = out_sqrt;
        while (!done_add) begin
          @(posedge clk);
          #1;
          if (done_div) begin saw_div = 1; cap_div = out_div; end
          if (done_sqrt) begin saw_sqrt = 1; cap_sqrt = out_sqrt; end
        end
        if (out_add !== exp_add) begin
          $display("FAIL f32_add a=%h b=%h got=%h exp=%h", va, vb, out_add, exp_add);
          errors = errors + 1;
        end
        if (out_sub !== exp_sub) begin
          $display("FAIL f32_sub a=%h b=%h got=%h exp=%h", va, vb, out_sub, exp_sub);
          errors = errors + 1;
        end
        if (out_mul !== exp_mul) begin
          $display("FAIL f32_mul a=%h b=%h got=%h exp=%h", va, vb, out_mul, exp_mul);
          errors = errors + 1;
        end
        while (!saw_div || !saw_sqrt) begin
          @(posedge clk);
          #1;
          if (done_div) begin saw_div = 1; cap_div = out_div; end
          if (done_sqrt) begin saw_sqrt = 1; cap_sqrt = out_sqrt; end
        end
        if (cap_div !== exp_div) begin
          $display("FAIL f32_div a=%h b=%h got=%h exp=%h", va, vb, cap_div, exp_div);
          errors = errors + 1;
        end
        if (cap_sqrt !== exp_sqrt) begin
          $display("FAIL f32_sqrt a=%h got=%h exp=%h", va, cap_sqrt, exp_sqrt);
          errors = errors + 1;
        end
      end
      @(posedge clk);
    end
  endtask

  initial begin
    repeat (3) @(posedge clk);
    reset = 0;
    @(posedge clk);
"#
    )
    .unwrap();

    for &(va, vb) in &pairs {
        let fa = ftz_f32(va);
        let fb = ftz_f32(vb);
        let exp_add = canon_f32(fa + fb);
        let exp_sub = canon_f32(fa - fb);
        let exp_mul = canon_f32(fa * fb);
        let exp_div = canon_f32(fa / fb);
        let exp_sqrt = canon_f32(fa.sqrt());
        let exp_neg = va ^ 0x8000_0000;
        let eq = u8::from(fa == fb);
        let neq = u8::from(fa != fb);
        let lt = u8::from(fa < fb);
        let le = u8::from(fa <= fb);
        let gt = u8::from(fa > fb);
        let ge = u8::from(fa >= fb);
        let exp_cmp = eq | (neq << 1) | (lt << 2) | (le << 3) | (gt << 4) | (ge << 5);
        let exp_f16 = f32_to_f16(va);
        let exp_bf16 = f32_to_bf16(va);
        let exp_u32 = f32_to_int_ref(va, 32, false, 0);
        let exp_s32 = f32_to_int_ref(va, 32, true, 0);
        let exp_fx88 = f32_to_int_ref(va, 16, true, 8) as u16;
        writeln!(
            tb,
            "    check_pair(32'h{va:08x}, 32'h{vb:08x}, 32'h{exp_add:08x}, 32'h{exp_sub:08x}, 32'h{exp_mul:08x}, 32'h{exp_div:08x}, 32'h{exp_sqrt:08x}, 32'h{exp_neg:08x}, 6'b{exp_cmp:06b}, 16'h{exp_f16:04x}, 16'h{exp_bf16:04x}, 32'h{exp_u32:08x}, 32'h{exp_s32:08x}, 16'h{exp_fx88:04x});"
        )
        .unwrap();
    }

    // Also fuzz int_to_f32 (u32, i16, signed fixed<8,8>)
    let int_samples_u32: &[u32] = &[
        0,
        1,
        2,
        3,
        42,
        255,
        65535,
        0x00ff_ffff,
        0x0100_0001, // RNE tie-to-even (LSB=0 -> round down)
        0x0100_0003, // RNE tie-to-even (LSB=1 -> round up)
        0x7fff_ffff,
        0xffff_ffff,
    ];
    for &u in int_samples_u32 {
        let exp = (u as f32).to_bits();
        writeln!(
            tb,
            "    in_u32 = 32'h{u:08x}; #1; if (from_u32 !== 32'h{exp:08x}) begin $display(\"FAIL u32_to_f32 in=%h got=%h exp=%h\", in_u32, from_u32, 32'h{exp:08x}); errors = errors + 1; end"
        )
        .unwrap();
    }
    let int_samples_i16: &[i16] = &[0, 1, -1, 42, -42, 12345, -12345, 32767, -32768];
    for &s in int_samples_i16 {
        let raw = s as u16;
        let exp_s = (s as f32).to_bits();
        let exp_fx = ((s as f32) / 256.0).to_bits();
        writeln!(
            tb,
            "    in_s16 = 16'h{raw:04x}; in_fx88 = 16'h{raw:04x}; #1; if (from_s16 !== 32'h{exp_s:08x}) begin $display(\"FAIL s16_to_f32 in=%h got=%h exp=%h\", in_s16, from_s16, 32'h{exp_s:08x}); errors = errors + 1; end if (from_fx88 !== 32'h{exp_fx:08x}) begin $display(\"FAIL fx88_to_f32 in=%h got=%h exp=%h\", in_fx88, from_fx88, 32'h{exp_fx:08x}); errors = errors + 1; end"
        )
        .unwrap();
    }

    writeln!(
        tb,
        r#"    if (errors == 0) $display("PASS_F32");
    else $display("FAIL_F32 errors=%0d", errors);
    $finish;
  end
endmodule
"#
    )
    .unwrap();

    let out = run_iverilog_tb("f32", &tb);
    assert!(out.contains("PASS_F32"), "float32 fuzz failed:\n{out}");
}

#[test]
fn fuzz_float16_and_bfloat16_primitives_bit_exact() {
    if !tool_available("iverilog") || !tool_available("vvp") {
        eprintln!("skipping float16/bfloat16 fuzz test: iverilog/vvp not installed");
        return;
    }

    let mut rng = Rng(0xb00f_1616_abcd_ef01);

    let corner_f16: &[u16] = &[
        0x0000, // +0.0
        0x8000, // -0.0
        0x0001, // +subnormal (FTZ)
        0x83ff, // -subnormal (FTZ)
        0x0400, // min normal (2^-14)
        0x3c00, // +1.0
        0xbc00, // -1.0
        0x3e00, // +1.5
        0x4000, // +2.0
        0x4248, // ~pi
        0x7bff, // max finite (65504)
        0x7c00, // +Inf
        0xfc00, // -Inf
        0x7e00, // qNaN
    ];

    let corner_bf16: &[u16] = &[
        0x0000, // +0.0
        0x8000, // -0.0
        0x0001, // +subnormal (FTZ)
        0x807f, // -subnormal (FTZ)
        0x0080, // min normal
        0x3f80, // +1.0
        0xbf80, // -1.0
        0x3fc0, // +1.5
        0x4000, // +2.0
        0x4049, // ~pi
        0x7f7f, // max finite
        0x7f80, // +Inf
        0xff80, // -Inf
        0x7fc0, // qNaN
    ];

    let mut f16_pairs = Vec::new();
    for &a in corner_f16 {
        for &b in corner_f16 {
            f16_pairs.push((a, b));
        }
    }
    for _ in 0..200 {
        let sa = (rng.next_u32() & 1) as u16;
        let sb = (rng.next_u32() & 1) as u16;
        let ea = (1 + (rng.next_u32() % 29)) as u16;
        let eb = (1 + (rng.next_u32() % 29)) as u16;
        let fa = (rng.next_u32() & 0x3ff) as u16;
        let fb = (rng.next_u32() & 0x3ff) as u16;
        f16_pairs.push(((sa << 15) | (ea << 10) | fa, (sb << 15) | (eb << 10) | fb));
    }

    let mut bf16_pairs = Vec::new();
    for &a in corner_bf16 {
        for &b in corner_bf16 {
            bf16_pairs.push((a, b));
        }
    }
    for _ in 0..200 {
        let sa = (rng.next_u32() & 1) as u16;
        let sb = (rng.next_u32() & 1) as u16;
        let ea = (1 + (rng.next_u32() % 253)) as u16;
        let eb = if (rng.next_u32() & 1) == 0 {
            (ea as i32 + (rng.next_u32() % 19) as i32 - 9).clamp(1, 254) as u16
        } else {
            (1 + (rng.next_u32() % 253)) as u16
        };
        let fa = (rng.next_u32() & 0x7f) as u16;
        let fb = (rng.next_u32() & 0x7f) as u16;
        bf16_pairs.push(((sa << 15) | (ea << 7) | fa, (sb << 15) | (eb << 7) | fb));
    }

    let mut tb = String::new();
    writeln!(
        tb,
        r#"module tb;
  logic clk = 0;
  always #5 clk = ~clk;
  logic reset = 1;

  // float16 DUTs
  logic go_f16 = 0;
  logic [15:0] ha = 0, hb = 0;
  logic [15:0] h_add, h_sub, h_mul, h_div, h_sqrt;
  logic hd_add, hd_sub, hd_mul, hd_div, hd_sqrt;
  logic [31:0] h_to_f32;
  logic [15:0] h_to_bf16;
  logic h_eq, h_lt;

  std_f16_add  u_h_add  (.clk(clk), .reset(reset), .go(go_f16), .left(ha), .right(hb), .out(h_add),  .done(hd_add));
  std_f16_sub  u_h_sub  (.clk(clk), .reset(reset), .go(go_f16), .left(ha), .right(hb), .out(h_sub),  .done(hd_sub));
  std_f16_mult u_h_mul  (.clk(clk), .reset(reset), .go(go_f16), .left(ha), .right(hb), .out(h_mul),  .done(hd_mul));
  std_f16_div  u_h_div  (.clk(clk), .reset(reset), .go(go_f16), .left(ha), .right(hb), .out(h_div),  .done(hd_div));
  std_f16_sqrt u_h_sqrt (.clk(clk), .reset(reset), .go(go_f16), .in(ha),               .out(h_sqrt), .done(hd_sqrt));
  std_f16_to_f32  u_h_f32  (.in(ha), .out(h_to_f32));
  std_f16_to_bf16 u_h_bf16 (.in(ha), .out(h_to_bf16));
  std_f16_eq u_h_eq (.left(ha), .right(hb), .out(h_eq));
  std_f16_lt u_h_lt (.left(ha), .right(hb), .out(h_lt));

  // bfloat16 DUTs
  logic go_bf = 0;
  logic [15:0] ba = 0, bb = 0;
  logic [15:0] b_add, b_sub, b_mul, b_div, b_sqrt;
  logic bd_add, bd_sub, bd_mul, bd_div, bd_sqrt;
  logic [31:0] b_to_f32;
  logic [15:0] b_to_f16;
  logic b_eq, b_lt;

  std_bf16_add  u_b_add  (.clk(clk), .reset(reset), .go(go_bf), .left(ba), .right(bb), .out(b_add),  .done(bd_add));
  std_bf16_sub  u_b_sub  (.clk(clk), .reset(reset), .go(go_bf), .left(ba), .right(bb), .out(b_sub),  .done(bd_sub));
  std_bf16_mult u_b_mul  (.clk(clk), .reset(reset), .go(go_bf), .left(ba), .right(bb), .out(b_mul),  .done(bd_mul));
  std_bf16_div  u_b_div  (.clk(clk), .reset(reset), .go(go_bf), .left(ba), .right(bb), .out(b_div),  .done(bd_div));
  std_bf16_sqrt u_b_sqrt (.clk(clk), .reset(reset), .go(go_bf), .in(ba),              .out(b_sqrt), .done(bd_sqrt));
  std_bf16_to_f32 u_b_f32 (.in(ba), .out(b_to_f32));
  std_bf16_to_f16 u_b_f16 (.in(ba), .out(b_to_f16));
  std_bf16_eq u_b_eq (.left(ba), .right(bb), .out(b_eq));
  std_bf16_lt u_b_lt (.left(ba), .right(bb), .out(b_lt));

  integer errors = 0;

  task automatic check_f16(
    input [15:0] va, input [15:0] vb,
    input [15:0] e_add, input [15:0] e_sub, input [15:0] e_mul,
    input [15:0] e_div, input [15:0] e_sqrt,
    input [31:0] e_f32, input [15:0] e_bf16,
    input e_eq, input e_lt
  );
    logic saw_d, saw_s;
    logic [15:0] cap_d, cap_s;
    begin
      ha = va; hb = vb;
      #1;
      if (h_to_f32 !== e_f32) begin $display("FAIL f16_to_f32 a=%h got=%h exp=%h", va, h_to_f32, e_f32); errors = errors + 1; end
      if (h_to_bf16 !== e_bf16) begin $display("FAIL f16_to_bf16 a=%h got=%h exp=%h", va, h_to_bf16, e_bf16); errors = errors + 1; end
      if (h_eq !== e_eq || h_lt !== e_lt) begin $display("FAIL f16_cmp a=%h b=%h", va, vb); errors = errors + 1; end
      @(negedge clk); go_f16 = 1;
      @(posedge clk); #1; go_f16 = 0;
      saw_d = hd_div; saw_s = hd_sqrt;
      if (hd_div) cap_d = h_div;
      if (hd_sqrt) cap_s = h_sqrt;
      while (!hd_add) begin
        @(posedge clk); #1;
        if (hd_div) begin saw_d = 1; cap_d = h_div; end
        if (hd_sqrt) begin saw_s = 1; cap_s = h_sqrt; end
      end
      if (h_add !== e_add) begin $display("FAIL f16_add a=%h b=%h got=%h exp=%h", va, vb, h_add, e_add); errors = errors + 1; end
      if (h_sub !== e_sub) begin $display("FAIL f16_sub a=%h b=%h got=%h exp=%h", va, vb, h_sub, e_sub); errors = errors + 1; end
      if (h_mul !== e_mul) begin $display("FAIL f16_mul a=%h b=%h got=%h exp=%h", va, vb, h_mul, e_mul); errors = errors + 1; end
      while (!saw_d || !saw_s) begin
        @(posedge clk); #1;
        if (hd_div) begin saw_d = 1; cap_d = h_div; end
        if (hd_sqrt) begin saw_s = 1; cap_s = h_sqrt; end
      end
      if (cap_d !== e_div) begin $display("FAIL f16_div a=%h b=%h got=%h exp=%h", va, vb, cap_d, e_div); errors = errors + 1; end
      if (cap_s !== e_sqrt) begin $display("FAIL f16_sqrt a=%h got=%h exp=%h", va, cap_s, e_sqrt); errors = errors + 1; end
      @(posedge clk);
    end
  endtask

  task automatic check_bf16(
    input [15:0] va, input [15:0] vb,
    input [15:0] e_add, input [15:0] e_sub, input [15:0] e_mul,
    input [15:0] e_div, input [15:0] e_sqrt,
    input [31:0] e_f32, input [15:0] e_f16,
    input e_eq, input e_lt
  );
    logic saw_d, saw_s;
    logic [15:0] cap_d, cap_s;
    begin
      ba = va; bb = vb;
      #1;
      if (b_to_f32 !== e_f32) begin $display("FAIL bf16_to_f32 a=%h got=%h exp=%h", va, b_to_f32, e_f32); errors = errors + 1; end
      if (b_to_f16 !== e_f16) begin $display("FAIL bf16_to_f16 a=%h got=%h exp=%h", va, b_to_f16, e_f16); errors = errors + 1; end
      if (b_eq !== e_eq || b_lt !== e_lt) begin $display("FAIL bf16_cmp a=%h b=%h", va, vb); errors = errors + 1; end
      @(negedge clk); go_bf = 1;
      @(posedge clk); #1; go_bf = 0;
      saw_d = bd_div; saw_s = bd_sqrt;
      if (bd_div) cap_d = b_div;
      if (bd_sqrt) cap_s = b_sqrt;
      while (!bd_add) begin
        @(posedge clk); #1;
        if (bd_div) begin saw_d = 1; cap_d = b_div; end
        if (bd_sqrt) begin saw_s = 1; cap_s = b_sqrt; end
      end
      if (b_add !== e_add) begin $display("FAIL bf16_add a=%h b=%h got=%h exp=%h", va, vb, b_add, e_add); errors = errors + 1; end
      if (b_sub !== e_sub) begin $display("FAIL bf16_sub a=%h b=%h got=%h exp=%h", va, vb, b_sub, e_sub); errors = errors + 1; end
      if (b_mul !== e_mul) begin $display("FAIL bf16_mul a=%h b=%h got=%h exp=%h", va, vb, b_mul, e_mul); errors = errors + 1; end
      while (!saw_d || !saw_s) begin
        @(posedge clk); #1;
        if (bd_div) begin saw_d = 1; cap_d = b_div; end
        if (bd_sqrt) begin saw_s = 1; cap_s = b_sqrt; end
      end
      if (cap_d !== e_div) begin $display("FAIL bf16_div a=%h b=%h got=%h exp=%h", va, vb, cap_d, e_div); errors = errors + 1; end
      if (cap_s !== e_sqrt) begin $display("FAIL bf16_sqrt a=%h got=%h exp=%h", va, cap_s, e_sqrt); errors = errors + 1; end
      @(posedge clk);
    end
  endtask

  initial begin
    repeat (3) @(posedge clk);
    reset = 0;
    @(posedge clk);
"#
    )
    .unwrap();

    for &(va, vb) in &f16_pairs {
        let da = f16_to_f64(va);
        let db = f16_to_f64(vb);
        let e_add = f64_to_f16_ftz_rne(da + db);
        let e_sub = f64_to_f16_ftz_rne(da - db);
        let e_mul = f64_to_f16_ftz_rne(da * db);
        let e_div = f64_to_f16_ftz_rne(da / db);
        let e_sqrt = f64_to_f16_ftz_rne(da.sqrt());
        let e_f32 = f16_to_f32(va);
        let e_bf16 = f64_to_bf16_ftz_rne(da);
        let e_eq = u8::from(da == db);
        let e_lt = u8::from(da < db);
        writeln!(
            tb,
            "    check_f16(16'h{va:04x}, 16'h{vb:04x}, 16'h{e_add:04x}, 16'h{e_sub:04x}, 16'h{e_mul:04x}, 16'h{e_div:04x}, 16'h{e_sqrt:04x}, 32'h{e_f32:08x}, 16'h{e_bf16:04x}, 1'b{e_eq}, 1'b{e_lt});"
        )
        .unwrap();
    }

    for &(va, vb) in &bf16_pairs {
        let da = bf16_to_f64(va);
        let db = bf16_to_f64(vb);
        let e_add = f64_to_bf16_ftz_rne(da + db);
        let e_sub = f64_to_bf16_ftz_rne(da - db);
        let e_mul = f64_to_bf16_ftz_rne(da * db);
        let e_div = f64_to_bf16_ftz_rne(da / db);
        let e_sqrt = f64_to_bf16_ftz_rne(da.sqrt());
        let e_f32 = bf16_to_f32(va);
        let e_f16 = f64_to_f16_ftz_rne(da);
        let e_eq = u8::from(da == db);
        let e_lt = u8::from(da < db);
        writeln!(
            tb,
            "    check_bf16(16'h{va:04x}, 16'h{vb:04x}, 16'h{e_add:04x}, 16'h{e_sub:04x}, 16'h{e_mul:04x}, 16'h{e_div:04x}, 16'h{e_sqrt:04x}, 32'h{e_f32:08x}, 16'h{e_f16:04x}, 1'b{e_eq}, 1'b{e_lt});"
        )
        .unwrap();
    }

    writeln!(
        tb,
        r#"    if (errors == 0) $display("PASS_F16_BF16");
    else $display("FAIL_F16_BF16 errors=%0d", errors);
    $finish;
  end
endmodule
"#
    )
    .unwrap();

    let out = run_iverilog_tb("f16_bf16", &tb);
    assert!(
        out.contains("PASS_F16_BF16"),
        "float16/bfloat16 fuzz failed:\n{out}"
    );
}
