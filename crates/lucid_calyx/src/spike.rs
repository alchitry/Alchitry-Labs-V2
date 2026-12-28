//! Milestone 0 spike kernels constructed programmatically with `calyx-ir`.
//!
//! These kernels validate the embedded Calyx pipeline, Alchitry's synthesizable
//! primitive library (integer, fixed-point, and synchronous BRAM), simulation
//! equivalence, and FPGA synthesis/P&R quality across iCE40 (Cu) and Artix-7 (Au).

use calyx_ir::{self as ir, Assignment, Builder, Control, Guard, Nothing, structure};

use crate::compile::{new_hls_component, new_ir_context};
use crate::{CompileError, CompileOptions, CompiledHls, compile_context};

/// Builds a 16-bit Euclidean GCD component (`gcd`) programmatically in Calyx IR:
///
/// ```lucid
/// hls module gcd(input a_in[16], input b_in[16], output result[16]) {
///     var a[16], b[16]
///     par { a = a_in; b = b_in }
///     while (a != b) {
///         if (a > b) { a = a - b } else { b = b - a }
///     }
///     result = a
/// }
/// ```
pub fn build_gcd_context(options: &CompileOptions) -> Result<ir::Context, CompileError> {
    let mut ctx = new_ir_context(options.target)?;
    let sig = vec![
        ir::PortDef::new("a_in", 16, ir::Direction::Input, ir::Attributes::default()),
        ir::PortDef::new("b_in", 16, ir::Direction::Input, ir::Attributes::default()),
        ir::PortDef::new(
            "result",
            16,
            ir::Direction::Output,
            ir::Attributes::default(),
        ),
    ];

    let mut comp = new_hls_component("gcd", sig);
    {
        let mut builder = Builder::new(&mut comp, &ctx.lib);
        structure!(builder;
            let a = prim std_reg(16);
            let b = prim std_reg(16);
            let sub_a = prim std_sub(16);
            let sub_b = prim std_sub(16);
            let neq = prim std_neq(16);
            let gt = prim std_gt(16);
            let one = constant(1, 1);
        );

        let this = builder.component.signature.clone();

        // Continuous output wire: result = a.out
        let out_assign: Assignment<Nothing> = builder.build_assignment(
            this.borrow().get("result"),
            a.borrow().get("out"),
            Guard::True,
        );
        builder.component.continuous_assignments.push(out_assign);

        let load_a = builder.add_group("load_a");
        {
            let a_in = builder.build_assignment(
                a.borrow().get("in"),
                this.borrow().get("a_in"),
                Guard::True,
            );
            let a_we = builder.build_assignment(
                a.borrow().get("write_en"),
                one.borrow().get("out"),
                Guard::True,
            );
            let a_done = builder.build_assignment(
                load_a.borrow().get("done"),
                a.borrow().get("done"),
                Guard::True,
            );
            load_a.borrow_mut().assignments.extend([a_in, a_we, a_done]);
        }

        let load_b = builder.add_group("load_b");
        {
            let b_in = builder.build_assignment(
                b.borrow().get("in"),
                this.borrow().get("b_in"),
                Guard::True,
            );
            let b_we = builder.build_assignment(
                b.borrow().get("write_en"),
                one.borrow().get("out"),
                Guard::True,
            );
            let b_done = builder.build_assignment(
                load_b.borrow().get("done"),
                b.borrow().get("done"),
                Guard::True,
            );
            load_b.borrow_mut().assignments.extend([b_in, b_we, b_done]);
        }

        let cond_neq = builder.add_comb_group("cond_neq");
        {
            let l = builder.build_assignment(
                neq.borrow().get("left"),
                a.borrow().get("out"),
                Guard::True,
            );
            let r = builder.build_assignment(
                neq.borrow().get("right"),
                b.borrow().get("out"),
                Guard::True,
            );
            cond_neq.borrow_mut().assignments.extend([l, r]);
        }

        let cond_gt = builder.add_comb_group("cond_gt");
        {
            let l = builder.build_assignment(
                gt.borrow().get("left"),
                a.borrow().get("out"),
                Guard::True,
            );
            let r = builder.build_assignment(
                gt.borrow().get("right"),
                b.borrow().get("out"),
                Guard::True,
            );
            cond_gt.borrow_mut().assignments.extend([l, r]);
        }

        let do_sub_a = builder.add_group("do_sub_a");
        {
            let l = builder.build_assignment(
                sub_a.borrow().get("left"),
                a.borrow().get("out"),
                Guard::True,
            );
            let r = builder.build_assignment(
                sub_a.borrow().get("right"),
                b.borrow().get("out"),
                Guard::True,
            );
            let a_in = builder.build_assignment(
                a.borrow().get("in"),
                sub_a.borrow().get("out"),
                Guard::True,
            );
            let a_we = builder.build_assignment(
                a.borrow().get("write_en"),
                one.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                do_sub_a.borrow().get("done"),
                a.borrow().get("done"),
                Guard::True,
            );
            do_sub_a
                .borrow_mut()
                .assignments
                .extend([l, r, a_in, a_we, done]);
        }

        let do_sub_b = builder.add_group("do_sub_b");
        {
            let l = builder.build_assignment(
                sub_b.borrow().get("left"),
                b.borrow().get("out"),
                Guard::True,
            );
            let r = builder.build_assignment(
                sub_b.borrow().get("right"),
                a.borrow().get("out"),
                Guard::True,
            );
            let b_in = builder.build_assignment(
                b.borrow().get("in"),
                sub_b.borrow().get("out"),
                Guard::True,
            );
            let b_we = builder.build_assignment(
                b.borrow().get("write_en"),
                one.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                do_sub_b.borrow().get("done"),
                b.borrow().get("done"),
                Guard::True,
            );
            do_sub_b
                .borrow_mut()
                .assignments
                .extend([l, r, b_in, b_we, done]);
        }

        let branch = Control::if_(
            gt.borrow().get("out"),
            Some(cond_gt),
            Box::new(Control::enable(do_sub_a)),
            Box::new(Control::enable(do_sub_b)),
        );
        let loop_ctrl = Control::while_(neq.borrow().get("out"), Some(cond_neq), Box::new(branch));
        let init_par = Control::par(vec![Control::enable(load_a), Control::enable(load_b)]);
        *builder.component.control.borrow_mut() = Control::seq(vec![init_par, loop_ctrl]);
    }

    ctx.entrypoint = comp.name;
    ctx.components.push(comp);
    Ok(ctx)
}

/// Builds a 16-bit integer dot-product accelerator (`dot_product`) with two
/// internal 64-entry synchronous BRAMs (`seq_mem_d1`), external load ports so
/// tests/hosts can initialize memory, and target-appropriate `std_mult_pipe`.
///
/// When `load_en == 1` during `go`, writes `load_a`/`load_b` at `load_addr`.
/// When `load_en == 0` during `go`, computes `sum_{i=0}^{len-1} a[i] * b[i]`.
pub fn build_dot_product_context(options: &CompileOptions) -> Result<ir::Context, CompileError> {
    let mut ctx = new_ir_context(options.target)?;
    let sig = vec![
        ir::PortDef::new(
            "load_en",
            1,
            ir::Direction::Input,
            ir::Attributes::default(),
        ),
        ir::PortDef::new(
            "load_addr",
            6,
            ir::Direction::Input,
            ir::Attributes::default(),
        ),
        ir::PortDef::new(
            "load_a",
            16,
            ir::Direction::Input,
            ir::Attributes::default(),
        ),
        ir::PortDef::new(
            "load_b",
            16,
            ir::Direction::Input,
            ir::Attributes::default(),
        ),
        ir::PortDef::new("len", 7, ir::Direction::Input, ir::Attributes::default()),
        ir::PortDef::new(
            "result",
            32,
            ir::Direction::Output,
            ir::Attributes::default(),
        ),
    ];

    let mut comp = new_hls_component("dot_product", sig);
    {
        let mut builder = Builder::new(&mut comp, &ctx.lib);
        structure!(builder;
            let mem_a = prim seq_mem_d1(16, 64, 6);
            let mem_b = prim seq_mem_d1(16, 64, 6);
            let idx = prim std_reg(7);
            let acc = prim std_reg(32);
            let a_val = prim std_reg(16);
            let b_val = prim std_reg(16);
            let mul = prim std_mult_pipe(16);
            let prod_pad = prim std_pad(16, 32);
            let idx_slice = prim std_slice(7, 6);
            let add_idx = prim std_add(7);
            let add_acc = prim std_add(32);
            let lt_len = prim std_lt(7);
            let one1 = constant(1, 1);
            let zero1 = constant(0, 1);
            let one7 = constant(1, 7);
            let zero7 = constant(0, 7);
            let zero32 = constant(0, 32);
        );

        let this = builder.component.signature.clone();

        let out_assign: Assignment<Nothing> = builder.build_assignment(
            this.borrow().get("result"),
            acc.borrow().get("out"),
            Guard::True,
        );
        builder.component.continuous_assignments.push(out_assign);

        // Write load_a -> mem_a[load_addr]
        let wr_a = builder.add_group("wr_a");
        {
            let addr = builder.build_assignment(
                mem_a.borrow().get("addr0"),
                this.borrow().get("load_addr"),
                Guard::True,
            );
            let data = builder.build_assignment(
                mem_a.borrow().get("write_data"),
                this.borrow().get("load_a"),
                Guard::True,
            );
            let we = builder.build_assignment(
                mem_a.borrow().get("write_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let ce = builder.build_assignment(
                mem_a.borrow().get("content_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                wr_a.borrow().get("done"),
                mem_a.borrow().get("done"),
                Guard::True,
            );
            wr_a.borrow_mut()
                .assignments
                .extend([addr, data, we, ce, done]);
        }

        // Write load_b -> mem_b[load_addr]
        let wr_b = builder.add_group("wr_b");
        {
            let addr = builder.build_assignment(
                mem_b.borrow().get("addr0"),
                this.borrow().get("load_addr"),
                Guard::True,
            );
            let data = builder.build_assignment(
                mem_b.borrow().get("write_data"),
                this.borrow().get("load_b"),
                Guard::True,
            );
            let we = builder.build_assignment(
                mem_b.borrow().get("write_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let ce = builder.build_assignment(
                mem_b.borrow().get("content_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                wr_b.borrow().get("done"),
                mem_b.borrow().get("done"),
                Guard::True,
            );
            wr_b.borrow_mut()
                .assignments
                .extend([addr, data, we, ce, done]);
        }

        // Init idx = 0, acc = 0
        let init_idx = builder.add_group("init_idx");
        {
            let i = builder.build_assignment(
                idx.borrow().get("in"),
                zero7.borrow().get("out"),
                Guard::True,
            );
            let we = builder.build_assignment(
                idx.borrow().get("write_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                init_idx.borrow().get("done"),
                idx.borrow().get("done"),
                Guard::True,
            );
            init_idx.borrow_mut().assignments.extend([i, we, done]);
        }

        let init_acc = builder.add_group("init_acc");
        {
            let i = builder.build_assignment(
                acc.borrow().get("in"),
                zero32.borrow().get("out"),
                Guard::True,
            );
            let we = builder.build_assignment(
                acc.borrow().get("write_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                init_acc.borrow().get("done"),
                acc.borrow().get("done"),
                Guard::True,
            );
            init_acc.borrow_mut().assignments.extend([i, we, done]);
        }

        // Loop condition: idx < len
        let cond_lt = builder.add_comb_group("cond_lt");
        {
            let l = builder.build_assignment(
                lt_len.borrow().get("left"),
                idx.borrow().get("out"),
                Guard::True,
            );
            let r = builder.build_assignment(
                lt_len.borrow().get("right"),
                this.borrow().get("len"),
                Guard::True,
            );
            cond_lt.borrow_mut().assignments.extend([l, r]);
        }

        // Read mem_a[idx] & mem_b[idx] in parallel (1 cycle)
        let rd_both = builder.add_group("rd_both");
        {
            let slice_in = builder.build_assignment(
                idx_slice.borrow().get("in"),
                idx.borrow().get("out"),
                Guard::True,
            );
            let addr_a = builder.build_assignment(
                mem_a.borrow().get("addr0"),
                idx_slice.borrow().get("out"),
                Guard::True,
            );
            let we_a = builder.build_assignment(
                mem_a.borrow().get("write_en"),
                zero1.borrow().get("out"),
                Guard::True,
            );
            let ce_a = builder.build_assignment(
                mem_a.borrow().get("content_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let addr_b = builder.build_assignment(
                mem_b.borrow().get("addr0"),
                idx_slice.borrow().get("out"),
                Guard::True,
            );
            let we_b = builder.build_assignment(
                mem_b.borrow().get("write_en"),
                zero1.borrow().get("out"),
                Guard::True,
            );
            let ce_b = builder.build_assignment(
                mem_b.borrow().get("content_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                rd_both.borrow().get("done"),
                mem_a.borrow().get("done"),
                Guard::True,
            );
            rd_both
                .borrow_mut()
                .assignments
                .extend([slice_in, addr_a, we_a, ce_a, addr_b, we_b, ce_b, done]);
        }

        // Latch read_data into a_val and b_val
        let latch_a = builder.add_group("latch_a");
        {
            let i = builder.build_assignment(
                a_val.borrow().get("in"),
                mem_a.borrow().get("read_data"),
                Guard::True,
            );
            let we = builder.build_assignment(
                a_val.borrow().get("write_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                latch_a.borrow().get("done"),
                a_val.borrow().get("done"),
                Guard::True,
            );
            latch_a.borrow_mut().assignments.extend([i, we, done]);
        }

        let latch_b = builder.add_group("latch_b");
        {
            let i = builder.build_assignment(
                b_val.borrow().get("in"),
                mem_b.borrow().get("read_data"),
                Guard::True,
            );
            let we = builder.build_assignment(
                b_val.borrow().get("write_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                latch_b.borrow().get("done"),
                b_val.borrow().get("done"),
                Guard::True,
            );
            latch_b.borrow_mut().assignments.extend([i, we, done]);
        }

        // Multiply a_val * b_val
        let do_mul = builder.add_group("do_mul");
        {
            let l = builder.build_assignment(
                mul.borrow().get("left"),
                a_val.borrow().get("out"),
                Guard::True,
            );
            let r = builder.build_assignment(
                mul.borrow().get("right"),
                b_val.borrow().get("out"),
                Guard::True,
            );
            let go = builder.build_assignment(
                mul.borrow().get("go"),
                one1.borrow().get("out"),
                !Guard::port(mul.borrow().get("done")),
            );
            let done = builder.build_assignment(
                do_mul.borrow().get("done"),
                mul.borrow().get("done"),
                Guard::True,
            );
            do_mul.borrow_mut().assignments.extend([l, r, go, done]);
        }

        // Accumulate acc = acc + zext(mul.out)
        let do_acc = builder.add_group("do_acc");
        {
            let pad_in = builder.build_assignment(
                prod_pad.borrow().get("in"),
                mul.borrow().get("out"),
                Guard::True,
            );
            let l = builder.build_assignment(
                add_acc.borrow().get("left"),
                acc.borrow().get("out"),
                Guard::True,
            );
            let r = builder.build_assignment(
                add_acc.borrow().get("right"),
                prod_pad.borrow().get("out"),
                Guard::True,
            );
            let i = builder.build_assignment(
                acc.borrow().get("in"),
                add_acc.borrow().get("out"),
                Guard::True,
            );
            let we = builder.build_assignment(
                acc.borrow().get("write_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                do_acc.borrow().get("done"),
                acc.borrow().get("done"),
                Guard::True,
            );
            do_acc
                .borrow_mut()
                .assignments
                .extend([pad_in, l, r, i, we, done]);
        }

        // Increment idx = idx + 1
        let inc_idx = builder.add_group("inc_idx");
        {
            let l = builder.build_assignment(
                add_idx.borrow().get("left"),
                idx.borrow().get("out"),
                Guard::True,
            );
            let r = builder.build_assignment(
                add_idx.borrow().get("right"),
                one7.borrow().get("out"),
                Guard::True,
            );
            let i = builder.build_assignment(
                idx.borrow().get("in"),
                add_idx.borrow().get("out"),
                Guard::True,
            );
            let we = builder.build_assignment(
                idx.borrow().get("write_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                inc_idx.borrow().get("done"),
                idx.borrow().get("done"),
                Guard::True,
            );
            inc_idx.borrow_mut().assignments.extend([l, r, i, we, done]);
        }

        let compute_ctrl = Control::seq(vec![
            Control::par(vec![Control::enable(init_idx), Control::enable(init_acc)]),
            Control::while_(
                lt_len.borrow().get("out"),
                Some(cond_lt),
                Box::new(Control::seq(vec![
                    Control::enable(rd_both),
                    Control::par(vec![Control::enable(latch_a), Control::enable(latch_b)]),
                    Control::enable(do_mul),
                    Control::par(vec![Control::enable(do_acc), Control::enable(inc_idx)]),
                ])),
            ),
        ]);

        let load_ctrl = Control::par(vec![Control::enable(wr_a), Control::enable(wr_b)]);

        let load_cond = this.borrow().get("load_en");
        *builder.component.control.borrow_mut() =
            Control::if_(load_cond, None, Box::new(load_ctrl), Box::new(compute_ctrl));
    }

    ctx.entrypoint = comp.name;
    ctx.components.push(comp);
    Ok(ctx)
}

/// Builds a signed Q8.8 fixed-point 4-tap FIR / MAC kernel (`fixed_mac`)
/// computing `y = x0 * c0 + x1 * c1` in signed Q8.8 fixed-point (`WIDTH=16`,
/// `INT_WIDTH=8`, `FRAC_WIDTH=8`) using `std_fp_smult_pipe` and `std_fp_sadd`.
pub fn build_fixed_mac_context(options: &CompileOptions) -> Result<ir::Context, CompileError> {
    let mut ctx = new_ir_context(options.target)?;
    let sig = vec![
        ir::PortDef::new("x0", 16, ir::Direction::Input, ir::Attributes::default()),
        ir::PortDef::new("c0", 16, ir::Direction::Input, ir::Attributes::default()),
        ir::PortDef::new("x1", 16, ir::Direction::Input, ir::Attributes::default()),
        ir::PortDef::new("c1", 16, ir::Direction::Input, ir::Attributes::default()),
        ir::PortDef::new("y", 16, ir::Direction::Output, ir::Attributes::default()),
    ];

    let mut comp = new_hls_component("fixed_mac", sig);
    {
        let mut builder = Builder::new(&mut comp, &ctx.lib);
        structure!(builder;
            let fmul = prim std_fp_smult_pipe(16, 8, 8);
            let fadd = prim std_fp_sadd(16, 8, 8);
            let p0 = prim std_reg(16);
            let acc = prim std_reg(16);
            let one1 = constant(1, 1);
        );

        let this = builder.component.signature.clone();

        let out_assign: Assignment<Nothing> =
            builder.build_assignment(this.borrow().get("y"), acc.borrow().get("out"), Guard::True);
        builder.component.continuous_assignments.push(out_assign);

        // First product: fmul(x0, c0) -> p0
        let mul0 = builder.add_group("mul0");
        {
            let l = builder.build_assignment(
                fmul.borrow().get("left"),
                this.borrow().get("x0"),
                Guard::True,
            );
            let r = builder.build_assignment(
                fmul.borrow().get("right"),
                this.borrow().get("c0"),
                Guard::True,
            );
            let go = builder.build_assignment(
                fmul.borrow().get("go"),
                one1.borrow().get("out"),
                !Guard::port(fmul.borrow().get("done")),
            );
            let done = builder.build_assignment(
                mul0.borrow().get("done"),
                fmul.borrow().get("done"),
                Guard::True,
            );
            mul0.borrow_mut().assignments.extend([l, r, go, done]);
        }

        let save_p0 = builder.add_group("save_p0");
        {
            let i = builder.build_assignment(
                p0.borrow().get("in"),
                fmul.borrow().get("out"),
                Guard::True,
            );
            let we = builder.build_assignment(
                p0.borrow().get("write_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                save_p0.borrow().get("done"),
                p0.borrow().get("done"),
                Guard::True,
            );
            save_p0.borrow_mut().assignments.extend([i, we, done]);
        }

        // Second product: reuses the SAME `fmul` hardware cell!
        let mul1 = builder.add_group("mul1");
        {
            let l = builder.build_assignment(
                fmul.borrow().get("left"),
                this.borrow().get("x1"),
                Guard::True,
            );
            let r = builder.build_assignment(
                fmul.borrow().get("right"),
                this.borrow().get("c1"),
                Guard::True,
            );
            let go = builder.build_assignment(
                fmul.borrow().get("go"),
                one1.borrow().get("out"),
                !Guard::port(fmul.borrow().get("done")),
            );
            let done = builder.build_assignment(
                mul1.borrow().get("done"),
                fmul.borrow().get("done"),
                Guard::True,
            );
            mul1.borrow_mut().assignments.extend([l, r, go, done]);
        }

        // Fixed-point accumulate: acc = p0 + fmul.out
        let sum = builder.add_group("sum");
        {
            let l = builder.build_assignment(
                fadd.borrow().get("left"),
                p0.borrow().get("out"),
                Guard::True,
            );
            let r = builder.build_assignment(
                fadd.borrow().get("right"),
                fmul.borrow().get("out"),
                Guard::True,
            );
            let i = builder.build_assignment(
                acc.borrow().get("in"),
                fadd.borrow().get("out"),
                Guard::True,
            );
            let we = builder.build_assignment(
                acc.borrow().get("write_en"),
                one1.borrow().get("out"),
                Guard::True,
            );
            let done = builder.build_assignment(
                sum.borrow().get("done"),
                acc.borrow().get("done"),
                Guard::True,
            );
            sum.borrow_mut().assignments.extend([l, r, i, we, done]);
        }

        *builder.component.control.borrow_mut() = Control::seq(vec![
            Control::enable(mul0),
            Control::enable(save_p0),
            Control::enable(mul1),
            Control::enable(sum),
        ]);
    }

    ctx.entrypoint = comp.name;
    ctx.components.push(comp);
    Ok(ctx)
}

/// Convenience helpers to compile each Milestone 0 spike kernel end-to-end.
pub fn compile_gcd(options: &CompileOptions) -> Result<CompiledHls, CompileError> {
    compile_context(build_gcd_context(options)?, options)
}

pub fn compile_dot_product(options: &CompileOptions) -> Result<CompiledHls, CompileError> {
    compile_context(build_dot_product_context(options)?, options)
}

pub fn compile_fixed_mac(options: &CompileOptions) -> Result<CompiledHls, CompileError> {
    compile_context(build_fixed_mac_context(options)?, options)
}
