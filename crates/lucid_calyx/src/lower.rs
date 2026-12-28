//! Lowers typed, monomorphized Lucid HLS IR ([`crate::hir::HlsProgram`]) into
//! Calyx IR, runs Calyx optimization passes, and emits clean synthesizable
//! SystemVerilog modules plus a single deduplicated primitive library.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use calyx_ir::{self as ir, Assignment, Builder, Cell, Control, Guard, Nothing, Port, RRC};

use crate::compile::{
    CompileError, CompileOptions, CompiledHls, CompiledModule, TargetFamily, compile_context,
    new_hls_component, new_ir_context,
};
use crate::hir::{
    HlsBinOp, HlsExpr, HlsLValue, HlsMem, HlsModuleIr, HlsModuleKind, HlsPort, HlsProgram, HlsStmt,
    HlsUnaryOp, ScalarTy,
};
use crate::primitives::sv_primitive_modules;
use crate::schedule::dfg::extract_loop_dfg;
use crate::schedule::pipeline::{
    PipeLowerCtx, PipeVarBinding, const_u128, emit_core_pipeline_wrapper,
    emit_feedforward_pipeline, lower_pipelined_for,
};
use crate::schedule::sdc::{schedule_feedforward, schedule_modulo};
use crate::schedule::{Bottleneck, BottleneckKind, ScheduleKind, ScheduleReport};
use crate::timing::TimingModel;

/// Result of compiling an [`HlsProgram`], including waveform name-map hints for
/// user `var` registers and outputs, plus Phase-2 scheduling reports.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledHlsProgram {
    pub primitives_sv: String,
    pub modules: Vec<CompiledModule>,
    /// Per SV module name: `(lucid_name, sv_wire_name, kind_label)` entries for
    /// `NameMap` waveform transparency.
    pub signal_maps: BTreeMap<String, Vec<(String, String, String)>>,
    /// Scheduling reports for compiled `hls pipeline`s, `pipeline for` loops,
    /// and modules with timing-driven combinational stage cuts.
    pub reports: Vec<ScheduleReport>,
}

/// Compiles a single standalone [`HlsModuleIr`] into SystemVerilog.
pub fn compile_hls_module(
    module: &HlsModuleIr,
    options: &CompileOptions,
) -> Result<CompiledHlsProgram, CompileError> {
    compile_hls_program(
        &HlsProgram {
            modules: vec![module.clone()],
        },
        options,
    )
}

/// Compiles all monomorphized HLS modules in `program`, handling sub-HLS
/// hierarchies, `#[share(false)]` overrides, Phase-2 timing-driven streaming
/// `hls pipeline`s (with optional registered 2-entry `#[backpressure]` skid
/// buffers), modulo-pipelined `pipeline for` loops, and deduplicated primitive
/// emission.
pub fn compile_hls_program(
    program: &HlsProgram,
    options: &CompileOptions,
) -> Result<CompiledHlsProgram, CompileError> {
    if program.modules.is_empty() {
        return Ok(CompiledHlsProgram {
            primitives_sv: String::new(),
            modules: Vec::new(),
            signal_maps: BTreeMap::new(),
            reports: Vec::new(),
        });
    }

    let by_name: HashMap<&str, &HlsModuleIr> = program
        .modules
        .iter()
        .map(|m| (m.name.as_str(), m))
        .collect();

    // Identify root HLS modules (not called by any other HLS module in this batch).
    let mut called: HashSet<&str> = HashSet::new();
    for m in &program.modules {
        for inst in &m.instances {
            called.insert(inst.module_name.as_str());
        }
    }
    let mut roots: Vec<&str> = program
        .modules
        .iter()
        .map(|m| m.name.as_str())
        .filter(|name| !called.contains(name))
        .collect();
    if roots.is_empty() {
        roots.extend(program.modules.iter().map(|m| m.name.as_str()));
    }

    let mut emitted_modules: BTreeMap<String, CompiledModule> = BTreeMap::new();
    let mut all_primitives: BTreeMap<String, String> = BTreeMap::new();
    let mut signal_maps: BTreeMap<String, Vec<(String, String, String)>> = BTreeMap::new();
    let mut reports: Vec<ScheduleReport> = Vec::new();
    let prim_sv_lib = sv_primitive_modules(options.target);

    for root_name in roots {
        let root_mod = by_name[root_name];

        // Fast path: standalone feed-forward `hls pipeline` (no sub-instances,
        // no memory ports/locals, pure DFG body) lowers directly into a true
        // II = 1 streaming pipeline with automatic timing-driven stage cuts and
        // optional registered 2-entry `#[backpressure]` skid buffer.
        if let HlsModuleKind::Pipeline { backpressure } = root_mod.kind
            && root_mod.instances.is_empty()
            && root_mod.mems.is_empty()
            && !root_mod
                .ports
                .iter()
                .any(|p| matches!(p, HlsPort::Mem { .. }))
            && root_mod.vars.iter().all(|v| v.init.is_none())
        {
            let tm = TimingModel::for_target(options.target);
            let eff_clk = tm.effective_clock_ns(root_mod.target_freq_hz, options.clock_period_ns);
            let budget = tm.combinational_budget_ns(
                root_mod.target_freq_hz,
                options.clock_period_ns,
                root_mod.clock_margin_bps,
            );
            let mut var_types = HashMap::new();
            let mut live_inputs = HashSet::new();
            for p in &root_mod.ports {
                match p {
                    HlsPort::Input { name, ty } => {
                        var_types.insert(name.clone(), *ty);
                        live_inputs.insert(name.clone());
                    }
                    HlsPort::Output { name, ty } => {
                        var_types.insert(name.clone(), *ty);
                    }
                    HlsPort::Mem { .. } => {}
                }
            }
            for v in &root_mod.vars {
                var_types.insert(v.name.clone(), v.ty);
            }
            if let Ok(dfg) = crate::schedule::dfg::extract_feedforward_dfg_with_inputs(
                &root_mod.body,
                &var_types,
                &live_inputs,
                &tm,
                budget,
            ) {
                let sched =
                    schedule_feedforward(&root_mod.name, backpressure, &dfg, eff_clk, budget);
                let emitted = emit_feedforward_pipeline(root_mod, &dfg, &sched, backpressure);
                let mut expanded_prims = emitted.used_primitives.clone();
                crate::primitives::expand_sv_primitive_deps(&prim_sv_lib, &mut expanded_prims);
                for prim_name in &expanded_prims {
                    if let Some(sv_body) = prim_sv_lib.get(prim_name.as_str()) {
                        all_primitives
                            .entry(prim_name.clone())
                            .or_insert_with(|| (*sv_body).to_owned());
                    }
                }
                signal_maps.insert(root_mod.name.clone(), emitted.signal_map);
                emitted_modules.insert(
                    root_mod.name.clone(),
                    CompiledModule {
                        name: root_mod.name.clone(),
                        sv: emitted.sv,
                    },
                );
                reports.push(sched.report);
                continue;
            }
        }

        // Collect transitive callee order (leaves first, root last).
        let mut order: Vec<&HlsModuleIr> = Vec::new();
        let mut visiting: HashSet<&str> = HashSet::new();
        let mut visited: HashSet<&str> = HashSet::new();
        collect_postorder(root_name, &by_name, &mut visiting, &mut visited, &mut order);

        let mut root_opts = options.clone();
        if root_mod.share == Some(false) {
            root_opts.disable_sharing = true;
        }

        let compiled = compile_component_group(&order, &root_opts, &mut signal_maps, &mut reports)?;
        merge_primitive_blocks(&compiled.primitives_sv, &mut all_primitives);
        for compiled_mod in compiled.modules {
            emitted_modules
                .entry(compiled_mod.name.clone())
                .or_insert(compiled_mod);
        }

        // Emit SV pipeline wrapper (with registered 2-entry skid buffer when
        // `#[backpressure]` is enabled) for any Calyx-backed `HlsModuleKind::Pipeline`.
        for m in &order {
            if let HlsModuleKind::Pipeline { backpressure } = m.kind {
                let core_name = calyx_component_name(m);
                let wrapper_sv = emit_core_pipeline_wrapper(m, &core_name, backpressure);
                emitted_modules.insert(
                    m.name.clone(),
                    CompiledModule {
                        name: m.name.clone(),
                        sv: wrapper_sv,
                    },
                );
            }
        }
    }

    let primitives_sv = if all_primitives.is_empty() {
        String::new()
    } else {
        let mut out =
            String::from("// Auto-generated Alchitry Lucid HLS primitives (Calyx backend).\n\n");
        for body in all_primitives.values() {
            out.push_str(body);
            out.push_str("\n\n");
        }
        out
    };

    Ok(CompiledHlsProgram {
        primitives_sv,
        modules: emitted_modules.into_values().collect(),
        signal_maps,
        reports,
    })
}

fn collect_postorder<'a>(
    name: &'a str,
    by_name: &HashMap<&'a str, &'a HlsModuleIr>,
    visiting: &mut HashSet<&'a str>,
    visited: &mut HashSet<&'a str>,
    out: &mut Vec<&'a HlsModuleIr>,
) {
    if visited.contains(name) || !visiting.insert(name) {
        return;
    }
    if let Some(&module) = by_name.get(name) {
        for inst in &module.instances {
            collect_postorder(&inst.module_name, by_name, visiting, visited, out);
        }
        visiting.remove(name);
        visited.insert(name);
        out.push(module);
    }
}

fn compile_component_group(
    order: &[&HlsModuleIr],
    options: &CompileOptions,
    signal_maps: &mut BTreeMap<String, Vec<(String, String, String)>>,
    reports: &mut Vec<ScheduleReport>,
) -> Result<CompiledHls, CompileError> {
    let mut ctx = new_ir_context(options.target)?;
    let mut component_sigs: HashMap<String, (String, Vec<ir::PortDef<u64>>)> = HashMap::new();
    let mut module_latencies: HashMap<String, (u64, Option<u64>)> = HashMap::new();

    for &module in order {
        let calyx_name = calyx_component_name(module);
        let port_defs = build_component_port_defs(module);
        component_sigs.insert(
            module.name.clone(),
            (calyx_name.clone(), full_hls_port_defs(&port_defs)),
        );

        let mut comp = new_hls_component(&calyx_name, port_defs);
        {
            let mut lowerer =
                ModuleLowerer::new(&mut comp, &ctx.lib, module, &component_sigs, options);
            lowerer.lower_module()?;
            let map = lowerer.collect_signal_map();
            signal_maps.insert(module.name.clone(), map);
            let (mod_reports, mod_latency) = lowerer.collect_reports(&module_latencies);
            module_latencies.insert(module.name.clone(), mod_latency);
            reports.extend(mod_reports);
        }
        ctx.entrypoint = comp.name;
        ctx.components.push(comp);
    }

    compile_context(ctx, options)
}

fn calyx_component_name(module: &HlsModuleIr) -> String {
    match module.kind {
        HlsModuleKind::Module => module.name.clone(),
        HlsModuleKind::Pipeline { .. } => format!("{}__core", module.name),
    }
}

fn build_component_port_defs(module: &HlsModuleIr) -> Vec<ir::PortDef<u64>> {
    let mut defs = Vec::new();
    for port in &module.ports {
        let mut data_attrs = ir::Attributes::default();
        data_attrs.insert(ir::BoolAttr::Data, 1);
        match port {
            HlsPort::Input { name, ty } => {
                defs.push(ir::PortDef::new(
                    name.as_str(),
                    u64::from(ty.total_bits().max(1)),
                    ir::Direction::Input,
                    data_attrs,
                ));
            }
            HlsPort::Output { name, ty } => {
                defs.push(ir::PortDef::new(
                    name.as_str(),
                    u64::from(ty.total_bits().max(1)),
                    ir::Direction::Output,
                    data_attrs,
                ));
            }
            HlsPort::Mem {
                name,
                addr_width,
                elem_ty,
                ..
            } => {
                let elem_w = u64::from(elem_ty.total_bits().max(1));
                let addr_w = u64::from((*addr_width).max(1));
                defs.push(ir::PortDef::new(
                    format!("{name}_addr"),
                    addr_w,
                    ir::Direction::Output,
                    data_attrs.clone(),
                ));
                defs.push(ir::PortDef::new(
                    format!("{name}_rdata"),
                    elem_w,
                    ir::Direction::Input,
                    data_attrs.clone(),
                ));
                defs.push(ir::PortDef::new(
                    format!("{name}_wdata"),
                    elem_w,
                    ir::Direction::Output,
                    data_attrs,
                ));
                // Control strobes (`we`, `ce`) deliberately omit `@data` so `verilog.rs`
                // guards them and defaults them to `1'b0` whenever idle.
                defs.push(ir::PortDef::new(
                    format!("{name}_we"),
                    1,
                    ir::Direction::Output,
                    ir::Attributes::default(),
                ));
                defs.push(ir::PortDef::new(
                    format!("{name}_ce"),
                    1,
                    ir::Direction::Output,
                    ir::Attributes::default(),
                ));
            }
        }
    }
    defs
}

fn full_hls_port_defs(user_ports: &[ir::PortDef<u64>]) -> Vec<ir::PortDef<u64>> {
    let mut defs = user_ports.to_vec();
    let mut clk_attrs = ir::Attributes::default();
    clk_attrs.insert(ir::BoolAttr::Clk, 1);
    let mut rst_attrs = ir::Attributes::default();
    rst_attrs.insert(ir::BoolAttr::Reset, 1);
    let mut go_attrs = ir::Attributes::default();
    go_attrs.insert(ir::NumAttr::Go, 1);
    let mut done_attrs = ir::Attributes::default();
    done_attrs.insert(ir::NumAttr::Done, 1);

    defs.push(ir::PortDef::new("clk", 1, ir::Direction::Input, clk_attrs));
    defs.push(ir::PortDef::new(
        "reset",
        1,
        ir::Direction::Input,
        rst_attrs,
    ));
    defs.push(ir::PortDef::new("go", 1, ir::Direction::Input, go_attrs));
    defs.push(ir::PortDef::new(
        "done",
        1,
        ir::Direction::Output,
        done_attrs,
    ));
    defs
}

enum Storage {
    /// Component input port (`this.<name>`).
    InputPort { name: String, ty: ScalarTy },
    /// Mutable `std_reg` cell (user `var`, `for` index, or `output` backing reg).
    Reg {
        cell: RRC<Cell>,
        ty: ScalarTy,
        sv_wire: String,
    },
}

struct ModuleLowerer<'a> {
    builder: Builder<'a>,
    module: &'a HlsModuleIr,
    storage: HashMap<String, Storage>,
    local_mems: HashMap<String, (RRC<Cell>, HlsMem)>,
    sub_instances: HashMap<String, RRC<Cell>>,
    target: TargetFamily,
    timing: TimingModel,
    effective_clock_ns: f64,
    budget_ns: f64,
    comb_timing_cuts: u32,
    loop_reports: Vec<ScheduleReport>,
    id_counter: usize,
}

impl<'a> ModuleLowerer<'a> {
    fn new(
        comp: &'a mut ir::Component,
        lib: &'a ir::LibrarySignatures,
        module: &'a HlsModuleIr,
        component_sigs: &HashMap<String, (String, Vec<ir::PortDef<u64>>)>,
        options: &CompileOptions,
    ) -> Self {
        let timing = TimingModel::for_target(options.target);
        let effective_clock_ns =
            timing.effective_clock_ns(module.target_freq_hz, options.clock_period_ns);
        let budget_ns = timing.combinational_budget_ns(
            module.target_freq_hz,
            options.clock_period_ns,
            module.clock_margin_bps,
        );
        let mut builder = Builder::new(comp, lib);
        let mut storage = HashMap::new();
        let mut local_mems = HashMap::new();
        let mut sub_instances = HashMap::new();
        let this = builder.component.signature.clone();

        for port in &module.ports {
            match port {
                HlsPort::Input { name, ty } => {
                    storage.insert(
                        name.clone(),
                        Storage::InputPort {
                            name: name.clone(),
                            ty: *ty,
                        },
                    );
                }
                HlsPort::Output { name, ty } => {
                    let width = u64::from(ty.total_bits().max(1));
                    let reg = builder.add_primitive(format!("O_{name}"), "std_reg", &[width]);
                    let sv_wire = format!("_c_{}_out", reg.borrow().name());
                    let assign: Assignment<Nothing> = builder.build_assignment(
                        this.borrow().get(name.as_str()),
                        reg.borrow().get("out"),
                        Guard::True,
                    );
                    builder.component.continuous_assignments.push(assign);
                    storage.insert(
                        name.clone(),
                        Storage::Reg {
                            cell: reg,
                            ty: *ty,
                            sv_wire,
                        },
                    );
                }
                HlsPort::Mem { .. } => {}
            }
        }

        for var in &module.vars {
            let width = u64::from(var.ty.total_bits().max(1));
            let reg = builder.add_primitive(format!("V_{}", var.name), "std_reg", &[width]);
            let sv_wire = format!("_c_{}_out", reg.borrow().name());
            storage.insert(
                var.name.clone(),
                Storage::Reg {
                    cell: reg,
                    ty: var.ty,
                    sv_wire,
                },
            );
        }

        for mem in &module.mems {
            let elem_w = u64::from(mem.elem_ty.total_bits().max(1));
            let size = mem.entries.max(1);
            let idx_w = u64::from(mem.addr_width.max(1));
            let cell = builder.add_primitive(
                format!("M_{}", mem.name),
                "seq_mem_d1",
                &[elem_w, size, idx_w],
            );
            local_mems.insert(mem.name.clone(), (cell, mem.clone()));
        }

        for inst in &module.instances {
            if let Some((calyx_callee, sig)) = component_sigs.get(&inst.module_name) {
                let cell = builder.add_component(
                    format!("U_{}", inst.instance_name),
                    calyx_callee.clone(),
                    sig.clone(),
                );
                sub_instances.insert(inst.instance_name.clone(), cell);
            }
        }

        Self {
            builder,
            module,
            storage,
            local_mems,
            sub_instances,
            target: options.target,
            timing,
            effective_clock_ns,
            budget_ns,
            comb_timing_cuts: 0,
            loop_reports: Vec::new(),
            id_counter: 0,
        }
    }

    fn collect_reports(
        &self,
        module_latencies: &HashMap<String, (u64, Option<u64>)>,
    ) -> (Vec<ScheduleReport>, (u64, Option<u64>)) {
        let mut out = self.loop_reports.clone();
        let (est_min, est_max) = self.estimate_module_latency(module_latencies);
        match self.module.kind {
            HlsModuleKind::Pipeline { backpressure } => {
                let min_cycles = estimate_core_min_cycles(&self.module.body)
                    .saturating_add(self.comb_timing_cuts)
                    .max(2);
                let mut bottlenecks = vec![Bottleneck {
                    kind: BottleneckKind::SequentialCore { min_cycles },
                    message: if backpressure {
                        format!(
                            "non-pipelined core executes sequentially ({min_cycles}+ cycles per sample)"
                        )
                    } else {
                        format!(
                            "non-pipelined core requires {min_cycles}+ cycles per sample; add #[backpressure] to throttle upstream"
                        )
                    },
                }];
                if self.comb_timing_cuts > 0 {
                    bottlenecks.push(Bottleneck {
                        kind: BottleneckKind::TimingCut {
                            cuts: self.comb_timing_cuts,
                        },
                        message: format!(
                            "{} timing-driven combinational cut(s) inserted for {:.1} ns budget",
                            self.comb_timing_cuts, self.budget_ns
                        ),
                    });
                }
                let lat_min = est_min.max(u64::from(min_cycles));
                let lat_max = est_max.map(|hi| hi.max(lat_min));
                out.push(ScheduleReport {
                    module_name: self.module.name.clone(),
                    kind: ScheduleKind::Pipeline { backpressure },
                    achieved_ii: min_cycles,
                    stage_count: min_cycles,
                    total_latency: (lat_max == Some(lat_min)).then_some(lat_min),
                    latency_range: Some((lat_min, lat_max)),
                    effective_clock_ns: self.effective_clock_ns,
                    combinational_budget_ns: self.budget_ns,
                    timing_cuts: self.comb_timing_cuts,
                    res_mii: min_cycles,
                    rec_mii: 1,
                    bottlenecks,
                });
                (out, (lat_min, lat_max))
            }
            HlsModuleKind::Module => {
                let mut bottlenecks = Vec::new();
                if self.comb_timing_cuts > 0 {
                    bottlenecks.push(Bottleneck {
                        kind: BottleneckKind::TimingCut {
                            cuts: self.comb_timing_cuts,
                        },
                        message: format!(
                            "{} timing-driven combinational cut(s) inserted for {:.1} ns budget",
                            self.comb_timing_cuts, self.budget_ns
                        ),
                    });
                }
                let exact_latency = (est_max == Some(est_min)).then_some(est_min);
                out.push(ScheduleReport {
                    module_name: self.module.name.clone(),
                    kind: ScheduleKind::Module,
                    achieved_ii: 1,
                    stage_count: self.comb_timing_cuts + 1,
                    total_latency: exact_latency,
                    latency_range: Some((est_min, est_max)),
                    effective_clock_ns: self.effective_clock_ns,
                    combinational_budget_ns: self.budget_ns,
                    timing_cuts: self.comb_timing_cuts,
                    res_mii: 1,
                    rec_mii: 1,
                    bottlenecks,
                });
                (out, (est_min, est_max))
            }
        }
    }

    fn estimate_module_latency(
        &self,
        module_latencies: &HashMap<String, (u64, Option<u64>)>,
    ) -> (u64, Option<u64>) {
        let mut loop_latencies: HashMap<&str, u64> = HashMap::new();
        for report in &self.loop_reports {
            if let ScheduleKind::PipelineFor { loop_var } = &report.kind
                && let Some(lat) = report.total_latency
            {
                loop_latencies.insert(loop_var.as_str(), lat);
            }
        }
        let mut sub_inst_latencies: HashMap<&str, (u64, Option<u64>)> = HashMap::new();
        for inst in &self.module.instances {
            if let Some(&lat) = module_latencies.get(&inst.module_name) {
                sub_inst_latencies.insert(inst.instance_name.as_str(), lat);
            }
        }
        let (min_c, max_c) = estimate_stmts_latency(
            &self.module.body,
            self.target,
            &loop_latencies,
            &sub_inst_latencies,
        );
        let cuts = u64::from(self.comb_timing_cuts);
        let min_total = min_c.saturating_add(cuts).max(1);
        let max_total = max_c.map(|hi| hi.saturating_add(cuts).max(min_total));
        (min_total, max_total)
    }

    fn collect_signal_map(&self) -> Vec<(String, String, String)> {
        let mut entries = vec![
            ("clk".to_owned(), "clk".to_owned(), "Input".to_owned()),
            ("rst".to_owned(), "rst".to_owned(), "Input".to_owned()),
        ];
        match self.module.kind {
            HlsModuleKind::Module => {
                entries.push(("start".to_owned(), "start".to_owned(), "Input".to_owned()));
                entries.push(("done".to_owned(), "done".to_owned(), "Output".to_owned()));
                entries.push(("busy".to_owned(), "busy".to_owned(), "Output".to_owned()));
            }
            HlsModuleKind::Pipeline { backpressure } => {
                entries.push((
                    "in_valid".to_owned(),
                    "in_valid".to_owned(),
                    "Input".to_owned(),
                ));
                entries.push((
                    "out_valid".to_owned(),
                    "out_valid".to_owned(),
                    "Output".to_owned(),
                ));
                if backpressure {
                    entries.push((
                        "in_ready".to_owned(),
                        "in_ready".to_owned(),
                        "Output".to_owned(),
                    ));
                    entries.push((
                        "out_ready".to_owned(),
                        "out_ready".to_owned(),
                        "Input".to_owned(),
                    ));
                }
            }
        }
        for port in &self.module.ports {
            match port {
                HlsPort::Input { name, .. } => {
                    entries.push((name.clone(), name.clone(), "Input".to_owned()));
                }
                HlsPort::Output { name, .. } => {
                    entries.push((name.clone(), name.clone(), "Output".to_owned()));
                }
                HlsPort::Mem { name, .. } => {
                    entries.push((
                        format!("{name}_addr"),
                        format!("{name}_addr"),
                        "Output".to_owned(),
                    ));
                    entries.push((
                        format!("{name}_rdata"),
                        format!("{name}_rdata"),
                        "Input".to_owned(),
                    ));
                    entries.push((
                        format!("{name}_wdata"),
                        format!("{name}_wdata"),
                        "Output".to_owned(),
                    ));
                    entries.push((
                        format!("{name}_we"),
                        format!("{name}_we"),
                        "Output".to_owned(),
                    ));
                    entries.push((
                        format!("{name}_ce"),
                        format!("{name}_ce"),
                        "Output".to_owned(),
                    ));
                }
            }
        }
        for var in &self.module.vars {
            if let Some(Storage::Reg { sv_wire, .. }) = self.storage.get(&var.name) {
                entries.push((var.name.clone(), sv_wire.clone(), "Var".to_owned()));
            }
        }
        entries
    }

    fn lower_module(&mut self) -> Result<(), CompileError> {
        let mut ctrls = Vec::new();
        // Run var initializers in declaration order before body statements.
        for var in &self.module.vars {
            if let Some(init) = &var.init {
                let stmt = HlsStmt::Assign {
                    target: HlsLValue::Var {
                        name: var.name.clone(),
                        ty: var.ty,
                    },
                    value: init.clone(),
                };
                ctrls.push(self.lower_stmt(&stmt)?);
            }
        }
        for stmt in &self.module.body {
            ctrls.push(self.lower_stmt(stmt)?);
        }
        let body_ctrl = flatten_seq(ctrls);
        *self.builder.component.control.borrow_mut() = body_ctrl;
        Ok(())
    }

    fn lower_stmt(&mut self, stmt: &HlsStmt) -> Result<Control, CompileError> {
        match stmt {
            HlsStmt::Seq(stmts) => {
                let mut out = Vec::with_capacity(stmts.len());
                for s in stmts {
                    out.push(self.lower_stmt(s)?);
                }
                Ok(flatten_seq(out))
            }
            HlsStmt::Par(stmts) => {
                let mut out = Vec::with_capacity(stmts.len());
                for s in stmts {
                    let c = self.lower_stmt(s)?;
                    if !matches!(c, Control::Empty(_)) {
                        out.push(c);
                    }
                }
                Ok(match out.len() {
                    0 => Control::empty(),
                    1 => out.pop().unwrap(),
                    _ => Control::par(out),
                })
            }
            HlsStmt::Assign { target, value } => self.lower_assign(target, value),
            HlsStmt::If {
                cond,
                then_body,
                else_body,
            } => self.lower_if(cond, then_body, else_body),
            HlsStmt::While { cond, body } => self.lower_while(cond, body),
            HlsStmt::For {
                var,
                var_width,
                start,
                count,
                step,
                const_count,
                pipelined,
                target_ii,
                body,
            } => {
                if *pipelined
                    && let (Some(trip_count), Some(start_c), Some(step_c)) =
                        (*const_count, const_u128(start), const_u128(step))
                    && let Some(ctrl) = self.try_lower_pipelined_for(
                        var,
                        *var_width,
                        trip_count,
                        start_c,
                        step_c,
                        target_ii.or(self.module.target_ii),
                        body,
                    )?
                {
                    return Ok(ctrl);
                }
                self.lower_for(var, *var_width, start, count, step, *const_count, body)
            }
            HlsStmt::Call {
                instance,
                args,
                dst,
            } => self.lower_call_stmt(instance, args, dst.as_ref()),
        }
    }

    fn lower_assign(
        &mut self,
        target: &HlsLValue,
        value: &HlsExpr,
    ) -> Result<Control, CompileError> {
        match target {
            HlsLValue::Var { name, ty } => {
                let mut pre = Vec::new();
                let mut assigns = Vec::new();
                let (val_port, val_ty) = self.lower_expr(value, &mut pre, &mut assigns)?;
                let cast_port = self.emit_cast(val_port, val_ty, *ty, &mut assigns);
                let reg = self.ensure_reg(name, *ty);
                let one = self.const_port(1, 1);
                let grp_name = format!("wr_{name}_{}", next_id(&mut self.id_counter));
                let grp = self.builder.add_group(grp_name);
                let a_in =
                    self.builder
                        .build_assignment(reg.borrow().get("in"), cast_port, Guard::True);
                let a_we =
                    self.builder
                        .build_assignment(reg.borrow().get("write_en"), one, Guard::True);
                let a_done = self.builder.build_assignment(
                    grp.borrow().get("done"),
                    reg.borrow().get("done"),
                    Guard::True,
                );
                assigns.extend([a_in, a_we, a_done]);
                grp.borrow_mut().assignments.extend(assigns);
                pre.push(Control::enable(grp));
                Ok(flatten_seq(pre))
            }
            HlsLValue::VarSlice {
                name,
                var_width,
                low,
                high,
                ty,
            } => {
                let slice_w = high.saturating_sub(*low).saturating_add(1);
                let mut pre = Vec::new();
                let mut assigns = Vec::new();
                let (val_port, val_ty) = self.lower_expr(value, &mut pre, &mut assigns)?;
                let mid_port = self.emit_cast(val_port, val_ty, *ty, &mut assigns);
                let reg = self.ensure_reg(name, ScalarTy::uint(*var_width));
                let cur_out = reg.borrow().get("out");

                let mut combined = mid_port;
                let mut combined_w = slice_w;

                if *low > 0 {
                    let lo_slice = self.builder.add_primitive(
                        format!("sl_lo_{}", next_id(&mut self.id_counter)),
                        "std_bit_slice",
                        &[
                            u64::from(*var_width),
                            0,
                            u64::from(*low - 1),
                            u64::from(*low),
                        ],
                    );
                    assigns.push(self.builder.build_assignment(
                        lo_slice.borrow().get("in"),
                        cur_out.clone(),
                        Guard::True,
                    ));
                    let out_w = combined_w + *low;
                    let cat = self.builder.add_primitive(
                        format!("cat_lo_{}", next_id(&mut self.id_counter)),
                        "std_cat",
                        &[u64::from(combined_w), u64::from(*low), u64::from(out_w)],
                    );
                    assigns.push(self.builder.build_assignment(
                        cat.borrow().get("left"),
                        combined,
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        cat.borrow().get("right"),
                        lo_slice.borrow().get("out"),
                        Guard::True,
                    ));
                    combined = cat.borrow().get("out");
                    combined_w = out_w;
                }

                if *high + 1 < *var_width {
                    let hi_w = *var_width - (*high + 1);
                    let hi_slice = self.builder.add_primitive(
                        format!("sl_hi_{}", next_id(&mut self.id_counter)),
                        "std_bit_slice",
                        &[
                            u64::from(*var_width),
                            u64::from(*high + 1),
                            u64::from(*var_width - 1),
                            u64::from(hi_w),
                        ],
                    );
                    assigns.push(self.builder.build_assignment(
                        hi_slice.borrow().get("in"),
                        cur_out,
                        Guard::True,
                    ));
                    let out_w = hi_w + combined_w;
                    let cat = self.builder.add_primitive(
                        format!("cat_hi_{}", next_id(&mut self.id_counter)),
                        "std_cat",
                        &[u64::from(hi_w), u64::from(combined_w), u64::from(out_w)],
                    );
                    assigns.push(self.builder.build_assignment(
                        cat.borrow().get("left"),
                        hi_slice.borrow().get("out"),
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        cat.borrow().get("right"),
                        combined,
                        Guard::True,
                    ));
                    combined = cat.borrow().get("out");
                }

                let one = self.const_port(1, 1);
                let grp = self
                    .builder
                    .add_group(format!("wr_{name}_sl_{}", next_id(&mut self.id_counter)));
                let a_in =
                    self.builder
                        .build_assignment(reg.borrow().get("in"), combined, Guard::True);
                let a_we =
                    self.builder
                        .build_assignment(reg.borrow().get("write_en"), one, Guard::True);
                let a_done = self.builder.build_assignment(
                    grp.borrow().get("done"),
                    reg.borrow().get("done"),
                    Guard::True,
                );
                assigns.extend([a_in, a_we, a_done]);
                grp.borrow_mut().assignments.extend(assigns);
                pre.push(Control::enable(grp));
                Ok(flatten_seq(pre))
            }
            HlsLValue::Mem {
                name,
                is_port,
                addr_width,
                elem_ty,
                index,
            } => {
                let mut pre = Vec::new();
                let mut assigns = Vec::new();
                let (idx_port, idx_ty) = self.lower_expr(index, &mut pre, &mut assigns)?;
                let (val_port, val_ty) = self.lower_expr(value, &mut pre, &mut assigns)?;
                let addr_port =
                    self.emit_cast(idx_port, idx_ty, ScalarTy::uint(*addr_width), &mut assigns);
                let data_port = self.emit_cast(val_port, val_ty, *elem_ty, &mut assigns);
                let one = self.const_port(1, 1);

                if *is_port {
                    let step = self.alloc_temp_reg(1);
                    let this = self.builder.component.signature.clone();
                    let grp = self
                        .builder
                        .add_group(format!("ext_mwr_{name}_{}", next_id(&mut self.id_counter)));
                    assigns.push(self.builder.build_assignment(
                        this.borrow().get(format!("{name}_addr").as_str()),
                        addr_port,
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        this.borrow().get(format!("{name}_wdata").as_str()),
                        data_port,
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        this.borrow().get(format!("{name}_we").as_str()),
                        one.clone(),
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        this.borrow().get(format!("{name}_ce").as_str()),
                        one.clone(),
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        step.borrow().get("in"),
                        one.clone(),
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        step.borrow().get("write_en"),
                        one,
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        grp.borrow().get("done"),
                        step.borrow().get("done"),
                        Guard::True,
                    ));
                    grp.borrow_mut().assignments.extend(assigns);
                    pre.push(Control::enable(grp));
                    Ok(flatten_seq(pre))
                } else {
                    let (mem_cell, _) =
                        self.local_mems.get(name).cloned().ok_or_else(|| {
                            CompileError::Emit(format!("unknown local mem `{name}`"))
                        })?;
                    let grp = self
                        .builder
                        .add_group(format!("mwr_{name}_{}", next_id(&mut self.id_counter)));
                    assigns.push(self.builder.build_assignment(
                        mem_cell.borrow().get("addr0"),
                        addr_port,
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        mem_cell.borrow().get("write_data"),
                        data_port,
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        mem_cell.borrow().get("write_en"),
                        one.clone(),
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        mem_cell.borrow().get("content_en"),
                        one,
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        grp.borrow().get("done"),
                        mem_cell.borrow().get("done"),
                        Guard::True,
                    ));
                    grp.borrow_mut().assignments.extend(assigns);
                    pre.push(Control::enable(grp));
                    Ok(flatten_seq(pre))
                }
            }
        }
    }

    fn lower_if(
        &mut self,
        cond: &HlsExpr,
        then_body: &[HlsStmt],
        else_body: &[HlsStmt],
    ) -> Result<Control, CompileError> {
        let mut pre = Vec::new();
        let mut assigns = Vec::new();
        let (cond_port, cond_ty) = self.lower_expr(cond, &mut pre, &mut assigns)?;
        let bit_cond = self.emit_bool(cond_port, cond_ty, &mut assigns);

        let then_ctrl = self.lower_stmt(&HlsStmt::Seq(then_body.to_vec()))?;
        let else_ctrl = self.lower_stmt(&HlsStmt::Seq(else_body.to_vec()))?;

        let comb = if assigns.is_empty() {
            None
        } else {
            let cg = self
                .builder
                .add_comb_group(format!("if_cond_{}", next_id(&mut self.id_counter)));
            cg.borrow_mut().assignments.extend(assigns);
            Some(cg)
        };
        pre.push(Control::if_(
            bit_cond,
            comb,
            Box::new(then_ctrl),
            Box::new(else_ctrl),
        ));
        Ok(flatten_seq(pre))
    }

    fn lower_while(&mut self, cond: &HlsExpr, body: &[HlsStmt]) -> Result<Control, CompileError> {
        let mut pre = Vec::new();
        let mut assigns = Vec::new();
        let (cond_port, cond_ty) = self.lower_expr(cond, &mut pre, &mut assigns)?;
        let bit_cond = self.emit_bool(cond_port, cond_ty, &mut assigns);
        let body_ctrl = self.lower_stmt(&HlsStmt::Seq(body.to_vec()))?;

        if pre.is_empty() {
            let comb = if assigns.is_empty() {
                None
            } else {
                let cg = self
                    .builder
                    .add_comb_group(format!("wh_cond_{}", next_id(&mut self.id_counter)));
                cg.borrow_mut().assignments.extend(assigns);
                Some(cg)
            };
            Ok(Control::while_(bit_cond, comb, Box::new(body_ctrl)))
        } else {
            // Condition contains multi-cycle ops (e.g. mem read): evaluate into a 1-bit
            // condition register before the loop and again at the end of each iteration.
            let cond_reg = self.alloc_temp_reg(1);
            let eval_first = self.write_reg_group(&cond_reg, bit_cond, assigns, "wh_c0");
            pre.push(Control::enable(eval_first));

            let mut pre_re = Vec::new();
            let mut assigns_re = Vec::new();
            let (cond_port2, cond_ty2) = self.lower_expr(cond, &mut pre_re, &mut assigns_re)?;
            let bit_cond2 = self.emit_bool(cond_port2, cond_ty2, &mut assigns_re);
            let eval_next = self.write_reg_group(&cond_reg, bit_cond2, assigns_re, "wh_cn");
            pre_re.push(Control::enable(eval_next));

            let iter_body = flatten_seq(vec![body_ctrl, flatten_seq(pre_re)]);
            pre.push(Control::while_(
                cond_reg.borrow().get("out"),
                None,
                Box::new(iter_body),
            ));
            Ok(flatten_seq(pre))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_for(
        &mut self,
        var: &str,
        var_width: u32,
        start: &HlsExpr,
        count: &HlsExpr,
        step: &HlsExpr,
        const_count: Option<u64>,
        body: &[HlsStmt],
    ) -> Result<Control, CompileError> {
        if const_count == Some(0) {
            return Ok(Control::empty());
        }

        let var_ty = ScalarTy::uint(var_width.max(1));
        let prev_storage = self.storage.remove(var);
        let var_reg = self.builder.add_primitive(
            format!("V_{var}_{}", next_id(&mut self.id_counter)),
            "std_reg",
            &[u64::from(var_ty.total_bits())],
        );
        let sv_wire = format!("_c_{}_out", var_reg.borrow().name());
        self.storage.insert(
            var.to_owned(),
            Storage::Reg {
                cell: var_reg.clone(),
                ty: var_ty,
                sv_wire,
            },
        );

        let is_simple_zero_one = matches!(start, HlsExpr::Const { value: 0, .. })
            && matches!(step, HlsExpr::Const { value: 1, .. });

        let result = if is_simple_zero_one {
            // Single loop register `var_reg` starts at 0 and increments by 1 while `< count`.
            let cnt_w = var_ty
                .total_bits()
                .max(count.ty().total_bits())
                .max(const_count.map_or(1, bits_for_count))
                .max(1);
            let cnt_ty = ScalarTy::uint(cnt_w);
            // If var_reg is narrower than cnt_w, allocate a dedicated iteration counter.
            if cnt_w <= var_ty.total_bits() {
                let mut init_ctrls = Vec::new();
                let zero = self.const_port(0, var_ty.total_bits());
                let init_v = self.write_reg_group(&var_reg, zero, Vec::new(), "for_init");
                init_ctrls.push(Control::enable(init_v));

                let bound_port = match const_count {
                    Some(c) => self.const_port(u128::from(c), var_ty.total_bits()),
                    None => {
                        let bound_reg = self.alloc_temp_reg(var_ty.total_bits());
                        let mut b_pre = Vec::new();
                        let mut b_asgn = Vec::new();
                        let (cp, ct) = self.lower_expr(count, &mut b_pre, &mut b_asgn)?;
                        let cp_cast = self.emit_cast(cp, ct, var_ty, &mut b_asgn);
                        let g = self.write_reg_group(&bound_reg, cp_cast, b_asgn, "for_bnd");
                        b_pre.push(Control::enable(g));
                        init_ctrls.push(flatten_seq(b_pre));
                        bound_reg.borrow().get("out")
                    }
                };

                let lt = self.builder.add_primitive(
                    format!("for_lt_{}", next_id(&mut self.id_counter)),
                    "std_lt",
                    &[u64::from(var_ty.total_bits())],
                );
                let cond_grp = self
                    .builder
                    .add_comb_group(format!("for_cond_{}", next_id(&mut self.id_counter)));
                let a_l = self.builder.build_assignment(
                    lt.borrow().get("left"),
                    var_reg.borrow().get("out"),
                    Guard::True,
                );
                let a_r = self.builder.build_assignment(
                    lt.borrow().get("right"),
                    bound_port,
                    Guard::True,
                );
                cond_grp.borrow_mut().assignments.extend([a_l, a_r]);

                let body_ctrl = self.lower_stmt(&HlsStmt::Seq(body.to_vec()))?;

                let add = self.builder.add_primitive(
                    format!("for_inc_{}", next_id(&mut self.id_counter)),
                    "std_add",
                    &[u64::from(var_ty.total_bits())],
                );
                let one_v = self.const_port(1, var_ty.total_bits());
                let inc_asgns = vec![
                    self.builder.build_assignment(
                        add.borrow().get("left"),
                        var_reg.borrow().get("out"),
                        Guard::True,
                    ),
                    self.builder
                        .build_assignment(add.borrow().get("right"), one_v, Guard::True),
                ];
                let inc_grp =
                    self.write_reg_group(&var_reg, add.borrow().get("out"), inc_asgns, "for_step");

                let loop_ctrl = Control::while_(
                    lt.borrow().get("out"),
                    Some(cond_grp),
                    Box::new(flatten_seq(vec![body_ctrl, Control::enable(inc_grp)])),
                );
                init_ctrls.push(loop_ctrl);
                Ok(flatten_seq(init_ctrls))
            } else {
                self.lower_general_for(
                    var_reg,
                    var_ty,
                    start,
                    count,
                    step,
                    const_count,
                    cnt_ty,
                    body,
                )
            }
        } else {
            let cnt_w = count
                .ty()
                .total_bits()
                .max(const_count.map_or(1, bits_for_count))
                .max(1);
            let cnt_ty = ScalarTy::uint(cnt_w);
            self.lower_general_for(
                var_reg,
                var_ty,
                start,
                count,
                step,
                const_count,
                cnt_ty,
                body,
            )
        };

        self.storage.remove(var);
        if let Some(prev) = prev_storage {
            self.storage.insert(var.to_owned(), prev);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_general_for(
        &mut self,
        var_reg: RRC<Cell>,
        var_ty: ScalarTy,
        start: &HlsExpr,
        count: &HlsExpr,
        step: &HlsExpr,
        const_count: Option<u64>,
        cnt_ty: ScalarTy,
        body: &[HlsStmt],
    ) -> Result<Control, CompileError> {
        let mut init_ctrls = Vec::new();
        // var_reg = start
        {
            let mut pre = Vec::new();
            let mut asgns = Vec::new();
            let (sp, st) = self.lower_expr(start, &mut pre, &mut asgns)?;
            let sp_cast = self.emit_cast(sp, st, var_ty, &mut asgns);
            let g = self.write_reg_group(&var_reg, sp_cast, asgns, "for_start");
            pre.push(Control::enable(g));
            init_ctrls.push(flatten_seq(pre));
        }

        // iter_reg = 0
        let iter_w = cnt_ty.total_bits();
        let iter_reg = self.alloc_temp_reg(iter_w);
        let zero_i = self.const_port(0, iter_w);
        let init_i = self.write_reg_group(&iter_reg, zero_i, Vec::new(), "for_i0");
        init_ctrls.push(Control::enable(init_i));

        // bound_port
        let bound_port = match const_count {
            Some(c) => self.const_port(u128::from(c), iter_w),
            None => {
                let bound_reg = self.alloc_temp_reg(iter_w);
                let mut pre = Vec::new();
                let mut asgns = Vec::new();
                let (cp, ct) = self.lower_expr(count, &mut pre, &mut asgns)?;
                let cp_cast = self.emit_cast(cp, ct, cnt_ty, &mut asgns);
                let g = self.write_reg_group(&bound_reg, cp_cast, asgns, "for_cnt");
                pre.push(Control::enable(g));
                init_ctrls.push(flatten_seq(pre));
                bound_reg.borrow().get("out")
            }
        };

        // step_port
        let step_port = match step {
            HlsExpr::Const { value, .. } => self.const_port(*value, var_ty.total_bits()),
            _ => {
                let step_reg = self.alloc_temp_reg(var_ty.total_bits());
                let mut pre = Vec::new();
                let mut asgns = Vec::new();
                let (ep, et) = self.lower_expr(step, &mut pre, &mut asgns)?;
                let ep_cast = self.emit_cast(ep, et, var_ty, &mut asgns);
                let g = self.write_reg_group(&step_reg, ep_cast, asgns, "for_stp");
                pre.push(Control::enable(g));
                init_ctrls.push(flatten_seq(pre));
                step_reg.borrow().get("out")
            }
        };

        let lt = self.builder.add_primitive(
            format!("for_lt_{}", next_id(&mut self.id_counter)),
            "std_lt",
            &[u64::from(iter_w)],
        );
        let cond_grp = self
            .builder
            .add_comb_group(format!("for_cond_{}", next_id(&mut self.id_counter)));
        let a_l = self.builder.build_assignment(
            lt.borrow().get("left"),
            iter_reg.borrow().get("out"),
            Guard::True,
        );
        let a_r = self
            .builder
            .build_assignment(lt.borrow().get("right"), bound_port, Guard::True);
        cond_grp.borrow_mut().assignments.extend([a_l, a_r]);

        let body_ctrl = self.lower_stmt(&HlsStmt::Seq(body.to_vec()))?;

        // Parallel increment of var_reg += step and iter_reg += 1
        let add_v = self.builder.add_primitive(
            format!("for_addv_{}", next_id(&mut self.id_counter)),
            "std_add",
            &[u64::from(var_ty.total_bits())],
        );
        let add_v_asgns = vec![
            self.builder.build_assignment(
                add_v.borrow().get("left"),
                var_reg.borrow().get("out"),
                Guard::True,
            ),
            self.builder
                .build_assignment(add_v.borrow().get("right"), step_port, Guard::True),
        ];
        let inc_v =
            self.write_reg_group(&var_reg, add_v.borrow().get("out"), add_v_asgns, "for_sv");

        let add_i = self.builder.add_primitive(
            format!("for_addi_{}", next_id(&mut self.id_counter)),
            "std_add",
            &[u64::from(iter_w)],
        );
        let one_i = self.const_port(1, iter_w);
        let add_i_asgns = vec![
            self.builder.build_assignment(
                add_i.borrow().get("left"),
                iter_reg.borrow().get("out"),
                Guard::True,
            ),
            self.builder
                .build_assignment(add_i.borrow().get("right"), one_i, Guard::True),
        ];
        let inc_i =
            self.write_reg_group(&iter_reg, add_i.borrow().get("out"), add_i_asgns, "for_si");

        let loop_ctrl = Control::while_(
            lt.borrow().get("out"),
            Some(cond_grp),
            Box::new(flatten_seq(vec![
                body_ctrl,
                Control::par(vec![Control::enable(inc_v), Control::enable(inc_i)]),
            ])),
        );
        init_ctrls.push(loop_ctrl);
        Ok(flatten_seq(init_ctrls))
    }

    fn lower_call_stmt(
        &mut self,
        instance: &str,
        args: &[(String, HlsExpr)],
        dst: Option<&(HlsLValue, String, ScalarTy)>,
    ) -> Result<Control, CompileError> {
        let mut pre = Vec::new();
        let sub_cell = self.lower_invoke(instance, args, &mut pre)?;
        if let Some((target, out_port, out_ty)) = dst {
            // Capture sub-component output into a temp reg immediately after invoke,
            // then assign to `target`.
            let tmp = self.alloc_temp_reg(out_ty.total_bits().max(1));
            let cap = self.write_reg_group(
                &tmp,
                sub_cell.borrow().get(out_port.as_str()),
                Vec::new(),
                "call_cap",
            );
            pre.push(Control::enable(cap));
            let tmp_name = format!("__call_tmp_{}", next_id(&mut self.id_counter));
            let sv_wire = format!("_c_{}_out", tmp.borrow().name());
            self.storage.insert(
                tmp_name.clone(),
                Storage::Reg {
                    cell: tmp,
                    ty: *out_ty,
                    sv_wire,
                },
            );
            let assign_ctrl = self.lower_assign(
                target,
                &HlsExpr::Var {
                    name: tmp_name.clone(),
                    ty: *out_ty,
                },
            )?;
            self.storage.remove(&tmp_name);
            pre.push(assign_ctrl);
        }
        Ok(flatten_seq(pre))
    }

    fn lower_invoke(
        &mut self,
        instance: &str,
        args: &[(String, HlsExpr)],
        pre: &mut Vec<Control>,
    ) -> Result<RRC<Cell>, CompileError> {
        let sub_cell =
            self.sub_instances.get(instance).cloned().ok_or_else(|| {
                CompileError::Emit(format!("unknown sub-HLS instance `{instance}`"))
            })?;
        let sub_info = self
            .module
            .instances
            .iter()
            .find(|i| i.instance_name == instance)
            .cloned()
            .ok_or_else(|| CompileError::Emit(format!("missing metadata for `{instance}`")))?;

        let mut invoke_inputs: Vec<(ir::Id, RRC<Port>)> = Vec::with_capacity(args.len());
        for (port_name, arg_expr) in args {
            let expected_ty = sub_info
                .inputs
                .iter()
                .find(|(n, _)| n == port_name)
                .map(|(_, t)| *t)
                .unwrap_or_else(|| arg_expr.ty());
            // Latch argument into a temp register so it remains stable across
            // the entire multi-cycle sub-component invocation.
            let mut arg_pre = Vec::new();
            let mut arg_asgns = Vec::new();
            let (p, t) = self.lower_expr(arg_expr, &mut arg_pre, &mut arg_asgns)?;
            let cast_p = self.emit_cast(p, t, expected_ty, &mut arg_asgns);
            let arg_reg = self.alloc_temp_reg(expected_ty.total_bits().max(1));
            let load = self.write_reg_group(&arg_reg, cast_p, arg_asgns, "call_arg");
            arg_pre.push(Control::enable(load));
            pre.push(flatten_seq(arg_pre));
            invoke_inputs.push((
                ir::Id::from(port_name.as_str()),
                arg_reg.borrow().get("out"),
            ));
        }

        pre.push(Control::invoke(sub_cell.clone(), invoke_inputs, Vec::new()));
        Ok(sub_cell)
    }

    fn lower_expr(
        &mut self,
        expr: &HlsExpr,
        pre: &mut Vec<Control>,
        assigns: &mut Vec<Assignment<Nothing>>,
    ) -> Result<(RRC<Port>, ScalarTy), CompileError> {
        match expr {
            HlsExpr::Const { value, ty } => {
                let port = self.const_port(*value, ty.total_bits().max(1));
                Ok((port, *ty))
            }
            HlsExpr::Var { name, ty } => {
                if let Some(storage) = self.storage.get(name) {
                    match storage {
                        Storage::InputPort { name, ty: sty } => {
                            let port = self.builder.component.signature.borrow().get(name.as_str());
                            Ok((port, *sty))
                        }
                        Storage::Reg { cell, ty: sty, .. } => Ok((cell.borrow().get("out"), *sty)),
                    }
                } else {
                    Err(CompileError::Emit(format!(
                        "unresolved HLS variable `{name}` (expected {ty:?})"
                    )))
                }
            }
            HlsExpr::MemRead {
                name,
                is_port,
                addr_width,
                elem_ty,
                index,
            } => {
                let mut idx_pre = Vec::new();
                let mut idx_asgns = Vec::new();
                let (idx_port, idx_ty) = self.lower_expr(index, &mut idx_pre, &mut idx_asgns)?;
                let addr_port = self.emit_cast(
                    idx_port,
                    idx_ty,
                    ScalarTy::uint(*addr_width),
                    &mut idx_asgns,
                );
                let one = self.const_port(1, 1);
                let zero = self.const_port(0, 1);
                let tmp = self.alloc_temp_reg(elem_ty.total_bits().max(1));

                if *is_port {
                    let step = self.alloc_temp_reg(1);
                    let this = self.builder.component.signature.clone();
                    let rd_grp = self
                        .builder
                        .add_group(format!("ext_mrd_{name}_{}", next_id(&mut self.id_counter)));
                    idx_asgns.push(self.builder.build_assignment(
                        this.borrow().get(format!("{name}_addr").as_str()),
                        addr_port,
                        Guard::True,
                    ));
                    idx_asgns.push(self.builder.build_assignment(
                        this.borrow().get(format!("{name}_we").as_str()),
                        zero,
                        Guard::True,
                    ));
                    idx_asgns.push(self.builder.build_assignment(
                        this.borrow().get(format!("{name}_ce").as_str()),
                        one.clone(),
                        Guard::True,
                    ));
                    idx_asgns.push(self.builder.build_assignment(
                        step.borrow().get("in"),
                        one.clone(),
                        Guard::True,
                    ));
                    idx_asgns.push(self.builder.build_assignment(
                        step.borrow().get("write_en"),
                        one,
                        Guard::True,
                    ));
                    idx_asgns.push(self.builder.build_assignment(
                        rd_grp.borrow().get("done"),
                        step.borrow().get("done"),
                        Guard::True,
                    ));
                    rd_grp.borrow_mut().assignments.extend(idx_asgns);

                    let cap_grp = self.write_reg_group(
                        &tmp,
                        this.borrow().get(format!("{name}_rdata").as_str()),
                        Vec::new(),
                        "ext_mcap",
                    );
                    idx_pre.push(Control::enable(rd_grp));
                    idx_pre.push(Control::enable(cap_grp));
                    pre.push(flatten_seq(idx_pre));
                    Ok((tmp.borrow().get("out"), *elem_ty))
                } else {
                    let (mem_cell, _) =
                        self.local_mems.get(name).cloned().ok_or_else(|| {
                            CompileError::Emit(format!("unknown local mem `{name}`"))
                        })?;
                    let rd_grp = self
                        .builder
                        .add_group(format!("mrd_{name}_{}", next_id(&mut self.id_counter)));
                    idx_asgns.push(self.builder.build_assignment(
                        mem_cell.borrow().get("addr0"),
                        addr_port,
                        Guard::True,
                    ));
                    idx_asgns.push(self.builder.build_assignment(
                        mem_cell.borrow().get("write_en"),
                        zero,
                        Guard::True,
                    ));
                    idx_asgns.push(self.builder.build_assignment(
                        mem_cell.borrow().get("content_en"),
                        one,
                        Guard::True,
                    ));
                    idx_asgns.push(self.builder.build_assignment(
                        rd_grp.borrow().get("done"),
                        mem_cell.borrow().get("done"),
                        Guard::True,
                    ));
                    rd_grp.borrow_mut().assignments.extend(idx_asgns);

                    let cap_grp = self.write_reg_group(
                        &tmp,
                        mem_cell.borrow().get("read_data"),
                        Vec::new(),
                        "mcap",
                    );
                    idx_pre.push(Control::enable(rd_grp));
                    idx_pre.push(Control::enable(cap_grp));
                    pre.push(flatten_seq(idx_pre));
                    Ok((tmp.borrow().get("out"), *elem_ty))
                }
            }
            HlsExpr::Slice {
                expr: inner,
                low,
                high,
                ty,
            } => {
                let (p, inner_ty) = self.lower_expr(inner, pre, assigns)?;
                let in_w = inner_ty.total_bits().max(1);
                let out_w = high.saturating_sub(*low).saturating_add(1).max(1);
                let clamped_high = (*high).min(in_w.saturating_sub(1));
                let clamped_low = (*low).min(clamped_high);
                let slice_w = clamped_high - clamped_low + 1;
                let sliced = if clamped_low == 0 && slice_w == in_w {
                    p
                } else {
                    let cell = self.builder.add_primitive(
                        format!("bsl_{}", next_id(&mut self.id_counter)),
                        "std_bit_slice",
                        &[
                            u64::from(in_w),
                            u64::from(clamped_low),
                            u64::from(clamped_high),
                            u64::from(slice_w),
                        ],
                    );
                    assigns.push(self.builder.build_assignment(
                        cell.borrow().get("in"),
                        p,
                        Guard::True,
                    ));
                    cell.borrow().get("out")
                };
                let res = self.emit_cast(
                    sliced,
                    ScalarTy::Int {
                        width: slice_w,
                        signed: ty.is_signed(),
                    },
                    ScalarTy::Int {
                        width: out_w,
                        signed: ty.is_signed(),
                    },
                    assigns,
                );
                Ok((res, *ty))
            }
            HlsExpr::DynSlice {
                expr: inner,
                offset,
                width,
                ty,
            } => {
                let (p, inner_ty) = self.lower_expr(inner, pre, assigns)?;
                let (off_p, off_ty) = self.lower_expr(offset, pre, assigns)?;
                let in_w = inner_ty.total_bits().max(1);
                let off_cast = self.emit_cast(off_p, off_ty, ScalarTy::uint(in_w), assigns);
                let rsh = self.builder.add_primitive(
                    format!("dsl_rsh_{}", next_id(&mut self.id_counter)),
                    "std_rsh",
                    &[u64::from(in_w)],
                );
                assigns.push(self.builder.build_assignment(
                    rsh.borrow().get("left"),
                    p,
                    Guard::True,
                ));
                assigns.push(self.builder.build_assignment(
                    rsh.borrow().get("right"),
                    off_cast,
                    Guard::True,
                ));
                let out_p = self.emit_cast(
                    rsh.borrow().get("out"),
                    ScalarTy::uint(in_w),
                    ScalarTy::uint((*width).max(1)),
                    assigns,
                );
                Ok((out_p, *ty))
            }
            HlsExpr::Concat { parts, ty } => {
                if parts.is_empty() {
                    return Ok((self.const_port(0, 1), *ty));
                }
                let mut iter = parts.iter();
                let first = iter.next().unwrap();
                let (mut acc_p, first_ty) = self.lower_expr(first, pre, assigns)?;
                let mut acc_w = first_ty.total_bits().max(1);
                for part in iter {
                    let (rp, rt) = self.lower_expr(part, pre, assigns)?;
                    let rw = rt.total_bits().max(1);
                    let out_w = acc_w + rw;
                    let cat = self.builder.add_primitive(
                        format!("cat_{}", next_id(&mut self.id_counter)),
                        "std_cat",
                        &[u64::from(acc_w), u64::from(rw), u64::from(out_w)],
                    );
                    assigns.push(self.builder.build_assignment(
                        cat.borrow().get("left"),
                        acc_p,
                        Guard::True,
                    ));
                    assigns.push(self.builder.build_assignment(
                        cat.borrow().get("right"),
                        rp,
                        Guard::True,
                    ));
                    acc_p = cat.borrow().get("out");
                    acc_w = out_w;
                }
                let final_p = self.emit_cast(acc_p, ScalarTy::uint(acc_w), *ty, assigns);
                Ok((final_p, *ty))
            }
            HlsExpr::Cast { expr: inner, ty } => {
                let (p, inner_ty) = self.lower_expr(inner, pre, assigns)?;
                let out_p = self.emit_cast(p, inner_ty, *ty, assigns);
                Ok((out_p, *ty))
            }
            HlsExpr::Bitcast { expr: inner, ty } => {
                let (p, inner_ty) = self.lower_expr(inner, pre, assigns)?;
                let out_p = self.resize_bits(
                    p,
                    inner_ty.total_bits().max(1),
                    ty.total_bits().max(1),
                    false,
                    assigns,
                );
                Ok((out_p, *ty))
            }
            HlsExpr::Unary {
                op,
                expr: inner,
                ty,
            } => {
                if *op == HlsUnaryOp::Sqrt
                    && let Some(fmt) = ty.float_format()
                {
                    let mut in_pre = Vec::new();
                    let mut in_asgns = Vec::new();
                    let (ip, it) = self.lower_expr(inner, &mut in_pre, &mut in_asgns)?;
                    let ip_cast = self.emit_cast(ip, it, *ty, &mut in_asgns);
                    let op_w = ty.total_bits().max(1);
                    let in_reg = self.alloc_temp_reg(op_w);
                    let in_grp = self.write_reg_group(&in_reg, ip_cast, in_asgns, "sqrt_in");
                    in_pre.push(Control::enable(in_grp));
                    pre.push(flatten_seq(in_pre));

                    let prim = format!("std_{}_sqrt", fmt.prim_prefix());
                    let unit = self.builder.add_primitive(
                        format!("fsqrt_{}", next_id(&mut self.id_counter)),
                        prim.as_str(),
                        &[],
                    );
                    let one = self.const_port(1, 1);
                    let run_grp = self
                        .builder
                        .add_group(format!("fsqrt_run_{}", next_id(&mut self.id_counter)));
                    let a_in = self.builder.build_assignment(
                        unit.borrow().get("in"),
                        in_reg.borrow().get("out"),
                        Guard::True,
                    );
                    let a_go = self.builder.build_assignment(
                        unit.borrow().get("go"),
                        one,
                        !Guard::port(unit.borrow().get("done")),
                    );
                    let a_done = self.builder.build_assignment(
                        run_grp.borrow().get("done"),
                        unit.borrow().get("done"),
                        Guard::True,
                    );
                    run_grp
                        .borrow_mut()
                        .assignments
                        .extend([a_in, a_go, a_done]);

                    let out_reg = self.alloc_temp_reg(op_w);
                    let cap_grp = self.write_reg_group(
                        &out_reg,
                        unit.borrow().get("out"),
                        Vec::new(),
                        "sqrt_cap",
                    );
                    pre.push(Control::enable(run_grp));
                    pre.push(Control::enable(cap_grp));
                    return Ok((out_reg.borrow().get("out"), *ty));
                }

                let (p, inner_ty) = self.lower_expr(inner, pre, assigns)?;
                let in_w = inner_ty.total_bits().max(1);
                let out_p = match op {
                    HlsUnaryOp::BitNot => {
                        let cell = self.builder.add_primitive(
                            format!("not_{}", next_id(&mut self.id_counter)),
                            "std_not",
                            &[u64::from(in_w)],
                        );
                        assigns.push(self.builder.build_assignment(
                            cell.borrow().get("in"),
                            p,
                            Guard::True,
                        ));
                        self.emit_cast(cell.borrow().get("out"), inner_ty, *ty, assigns)
                    }
                    HlsUnaryOp::Not => {
                        let eq = self.builder.add_primitive(
                            format!("lnot_{}", next_id(&mut self.id_counter)),
                            "std_eq",
                            &[u64::from(in_w)],
                        );
                        let zero = self.const_port(0, in_w);
                        assigns.push(self.builder.build_assignment(
                            eq.borrow().get("left"),
                            p,
                            Guard::True,
                        ));
                        assigns.push(self.builder.build_assignment(
                            eq.borrow().get("right"),
                            zero,
                            Guard::True,
                        ));
                        eq.borrow().get("out")
                    }
                    HlsUnaryOp::Neg => {
                        if let Some(fmt) = ty.float_format() {
                            let cast_p = self.emit_cast(p, inner_ty, *ty, assigns);
                            let prim = format!("std_{}_neg", fmt.prim_prefix());
                            let cell = self.builder.add_primitive(
                                format!("fneg_{}", next_id(&mut self.id_counter)),
                                prim.as_str(),
                                &[],
                            );
                            assigns.push(self.builder.build_assignment(
                                cell.borrow().get("in"),
                                cast_p,
                                Guard::True,
                            ));
                            cell.borrow().get("out")
                        } else {
                            let out_w = ty.total_bits().max(1);
                            let wide = self.emit_cast(p, inner_ty, *ty, assigns);
                            let sub = self.builder.add_primitive(
                                format!("neg_{}", next_id(&mut self.id_counter)),
                                "std_sub",
                                &[u64::from(out_w)],
                            );
                            let zero = self.const_port(0, out_w);
                            assigns.push(self.builder.build_assignment(
                                sub.borrow().get("left"),
                                zero,
                                Guard::True,
                            ));
                            assigns.push(self.builder.build_assignment(
                                sub.borrow().get("right"),
                                wide,
                                Guard::True,
                            ));
                            sub.borrow().get("out")
                        }
                    }
                    HlsUnaryOp::ReduceOr => self.emit_bool(p, inner_ty, assigns),
                    HlsUnaryOp::ReduceAnd => {
                        let all_ones = if in_w >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << in_w) - 1
                        };
                        let ones_p = self.const_port(all_ones, in_w);
                        let eq = self.builder.add_primitive(
                            format!("rand_{}", next_id(&mut self.id_counter)),
                            "std_eq",
                            &[u64::from(in_w)],
                        );
                        assigns.push(self.builder.build_assignment(
                            eq.borrow().get("left"),
                            p,
                            Guard::True,
                        ));
                        assigns.push(self.builder.build_assignment(
                            eq.borrow().get("right"),
                            ones_p,
                            Guard::True,
                        ));
                        eq.borrow().get("out")
                    }
                    HlsUnaryOp::ReduceXor => {
                        let cell = self.builder.add_primitive(
                            format!("rxor_{}", next_id(&mut self.id_counter)),
                            "std_xor_reduce",
                            &[u64::from(in_w)],
                        );
                        assigns.push(self.builder.build_assignment(
                            cell.borrow().get("in"),
                            p,
                            Guard::True,
                        ));
                        cell.borrow().get("out")
                    }
                    HlsUnaryOp::Sqrt => {
                        return Err(CompileError::Emit(
                            "$sqrt requires a floating-point operand".to_owned(),
                        ));
                    }
                };
                Ok((out_p, *ty))
            }
            HlsExpr::Binary { op, lhs, rhs, ty } => {
                self.lower_binary(*op, lhs, rhs, *ty, pre, assigns)
            }
            HlsExpr::Ternary { cond, tru, fal, ty } => {
                let (cp, ct) = self.lower_expr(cond, pre, assigns)?;
                let bcond = self.emit_bool(cp, ct, assigns);
                let (tp, tt) = self.lower_expr(tru, pre, assigns)?;
                let (fp, ft) = self.lower_expr(fal, pre, assigns)?;
                let t_cast = self.emit_cast(tp, tt, *ty, assigns);
                let f_cast = self.emit_cast(fp, ft, *ty, assigns);
                let w = ty.total_bits().max(1);
                let mux = self.builder.add_primitive(
                    format!("mux_{}", next_id(&mut self.id_counter)),
                    "std_mux",
                    &[u64::from(w)],
                );
                assigns.push(self.builder.build_assignment(
                    mux.borrow().get("cond"),
                    bcond,
                    Guard::True,
                ));
                assigns.push(self.builder.build_assignment(
                    mux.borrow().get("tru"),
                    t_cast,
                    Guard::True,
                ));
                assigns.push(self.builder.build_assignment(
                    mux.borrow().get("fal"),
                    f_cast,
                    Guard::True,
                ));
                Ok((mux.borrow().get("out"), *ty))
            }
            HlsExpr::Call {
                instance,
                args,
                output_port,
                ty,
            } => {
                let sub_cell = self.lower_invoke(instance, args, pre)?;
                let tmp = self.alloc_temp_reg(ty.total_bits().max(1));
                let cap = self.write_reg_group(
                    &tmp,
                    sub_cell.borrow().get(output_port.as_str()),
                    Vec::new(),
                    "call_out",
                );
                pre.push(Control::enable(cap));
                Ok((tmp.borrow().get("out"), *ty))
            }
        }
    }

    fn lower_binary(
        &mut self,
        op: HlsBinOp,
        lhs: &HlsExpr,
        rhs: &HlsExpr,
        ty: ScalarTy,
        pre: &mut Vec<Control>,
        assigns: &mut Vec<Assignment<Nothing>>,
    ) -> Result<(RRC<Port>, ScalarTy), CompileError> {
        // Multi-cycle ops (`*`, `/`, `%`, and float `+`, `-`, `*`, `/`) hoist their
        // operands and execute in a dedicated sequential group, latching the result
        // into a temp register.
        if matches!(op, HlsBinOp::Mul | HlsBinOp::Div | HlsBinOp::Mod)
            || (ty.is_float() && matches!(op, HlsBinOp::Add | HlsBinOp::Sub))
        {
            return self.lower_multicycle_binary(op, lhs, rhs, ty, pre);
        }

        // Automatic timing-driven combinational stage cutting: if either child
        // is a deep combinational chain whose delay + this op exceeds the target
        // family's per-cycle combinational budget, register-cut the child into a
        // 1-cycle temporary `std_reg` in `pre`.
        let rhs_is_const = matches!(rhs, HlsExpr::Const { .. });
        let op_delay = if lhs.ty().is_float() || rhs.ty().is_float() {
            self.timing.op_delay_ns(
                crate::timing::TimingOp::FpCmp,
                lhs.ty().total_bits().max(rhs.ty().total_bits()),
            )
        } else {
            TimingModel::bin_op_timing(op, rhs_is_const)
                .map(|top| self.timing.op_delay_ns(top, ty.total_bits().max(1)))
                .unwrap_or(0.0)
        };
        let l_delay = self.expr_comb_delay_ns(lhs);
        let r_delay = self.expr_comb_delay_ns(rhs);
        let cut_lhs = l_delay > 0.0 && l_delay + op_delay > self.budget_ns;
        let cut_rhs = r_delay > 0.0 && r_delay + op_delay > self.budget_ns;

        let mut lhs_pre = Vec::new();
        let mut rhs_pre = Vec::new();
        let (lp, lt) = if cut_lhs {
            let mut l_asgns = Vec::new();
            let (p, t) = self.lower_expr(lhs, &mut lhs_pre, &mut l_asgns)?;
            let tmp = self.alloc_temp_reg(t.total_bits().max(1));
            let grp = self.write_reg_group(&tmp, p, l_asgns, "tcut_l");
            lhs_pre.push(Control::enable(grp));
            self.comb_timing_cuts += 1;
            (tmp.borrow().get("out"), t)
        } else {
            self.lower_expr(lhs, &mut lhs_pre, assigns)?
        };
        let (rp, rt) = if cut_rhs {
            let mut r_asgns = Vec::new();
            let (p, t) = self.lower_expr(rhs, &mut rhs_pre, &mut r_asgns)?;
            let tmp = self.alloc_temp_reg(t.total_bits().max(1));
            let grp = self.write_reg_group(&tmp, p, r_asgns, "tcut_r");
            rhs_pre.push(Control::enable(grp));
            self.comb_timing_cuts += 1;
            (tmp.borrow().get("out"), t)
        } else {
            self.lower_expr(rhs, &mut rhs_pre, assigns)?
        };

        if !lhs_pre.is_empty() && !rhs_pre.is_empty() && expr_mems_disjoint(lhs, rhs) {
            pre.push(Control::par(vec![
                flatten_seq(lhs_pre),
                flatten_seq(rhs_pre),
            ]));
        } else {
            pre.extend(lhs_pre);
            pre.extend(rhs_pre);
        }

        match op {
            HlsBinOp::LogAnd | HlsBinOp::LogOr => {
                let lb = self.emit_bool(lp, lt, assigns);
                let rb = self.emit_bool(rp, rt, assigns);
                let prim = if op == HlsBinOp::LogAnd {
                    "std_and"
                } else {
                    "std_or"
                };
                let cell = self.builder.add_primitive(
                    format!("log_{}", next_id(&mut self.id_counter)),
                    prim,
                    &[1],
                );
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("left"),
                    lb,
                    Guard::True,
                ));
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("right"),
                    rb,
                    Guard::True,
                ));
                Ok((cell.borrow().get("out"), ty))
            }
            HlsBinOp::Eq
            | HlsBinOp::Neq
            | HlsBinOp::Lt
            | HlsBinOp::Le
            | HlsBinOp::Gt
            | HlsBinOp::Ge => {
                let cmp_ty = common_numeric_ty(lt, rt);
                let lc = self.emit_cast(lp, lt, cmp_ty, assigns);
                let rc = self.emit_cast(rp, rt, cmp_ty, assigns);
                let cell = if let Some(fmt) = cmp_ty.float_format() {
                    let suffix = match op {
                        HlsBinOp::Eq => "eq",
                        HlsBinOp::Neq => "neq",
                        HlsBinOp::Lt => "lt",
                        HlsBinOp::Le => "le",
                        HlsBinOp::Gt => "gt",
                        HlsBinOp::Ge => "ge",
                        _ => unreachable!(),
                    };
                    let prim = format!("std_{}_{suffix}", fmt.prim_prefix());
                    self.builder.add_primitive(
                        format!("fcmp_{}", next_id(&mut self.id_counter)),
                        prim.as_str(),
                        &[],
                    )
                } else {
                    let w = u64::from(cmp_ty.total_bits().max(1));
                    let signed = cmp_ty.is_signed();
                    let prim = match (op, signed) {
                        (HlsBinOp::Eq, true) => "std_seq",
                        (HlsBinOp::Eq, false) => "std_eq",
                        (HlsBinOp::Neq, true) => "std_sneq",
                        (HlsBinOp::Neq, false) => "std_neq",
                        (HlsBinOp::Lt, true) => "std_slt",
                        (HlsBinOp::Lt, false) => "std_lt",
                        (HlsBinOp::Le, true) => "std_sle",
                        (HlsBinOp::Le, false) => "std_le",
                        (HlsBinOp::Gt, true) => "std_sgt",
                        (HlsBinOp::Gt, false) => "std_gt",
                        (HlsBinOp::Ge, true) => "std_sge",
                        (HlsBinOp::Ge, false) => "std_ge",
                        _ => unreachable!(),
                    };
                    self.builder.add_primitive(
                        format!("cmp_{}", next_id(&mut self.id_counter)),
                        prim,
                        &[w],
                    )
                };
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("left"),
                    lc,
                    Guard::True,
                ));
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("right"),
                    rc,
                    Guard::True,
                ));
                Ok((cell.borrow().get("out"), ty))
            }
            HlsBinOp::Add | HlsBinOp::Sub => {
                let op_ty = ty;
                let lc = self.emit_cast(lp, lt, op_ty, assigns);
                let rc = self.emit_cast(rp, rt, op_ty, assigns);
                let w = u64::from(op_ty.total_bits().max(1));
                let cell = match op_ty {
                    ScalarTy::Fixed {
                        int_bits,
                        frac_bits,
                        signed,
                    } => {
                        let prim = match (op, signed) {
                            (HlsBinOp::Add, true) => "std_fp_sadd",
                            (HlsBinOp::Add, false) => "std_fp_add",
                            (HlsBinOp::Sub, true) => "std_fp_ssub",
                            (HlsBinOp::Sub, false) => "std_fp_sub",
                            _ => unreachable!(),
                        };
                        self.builder.add_primitive(
                            format!("fp_addsub_{}", next_id(&mut self.id_counter)),
                            prim,
                            &[w, u64::from(int_bits), u64::from(frac_bits)],
                        )
                    }
                    ScalarTy::Int { signed, .. } => {
                        let prim = match (op, signed) {
                            (HlsBinOp::Add, true) => "std_sadd",
                            (HlsBinOp::Add, false) => "std_add",
                            (HlsBinOp::Sub, true) => "std_ssub",
                            (HlsBinOp::Sub, false) => "std_sub",
                            _ => unreachable!(),
                        };
                        self.builder.add_primitive(
                            format!("addsub_{}", next_id(&mut self.id_counter)),
                            prim,
                            &[w],
                        )
                    }
                    ScalarTy::Float(_) => unreachable!("float add/sub handled in multicycle path"),
                };
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("left"),
                    lc,
                    Guard::True,
                ));
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("right"),
                    rc,
                    Guard::True,
                ));
                Ok((cell.borrow().get("out"), op_ty))
            }
            HlsBinOp::Shl | HlsBinOp::Shr | HlsBinOp::Sar => {
                let w = ty.total_bits().max(1);
                let lc = self.emit_cast(lp, lt, ty, assigns);
                let rc = self.emit_cast(rp, rt, ScalarTy::uint(w), assigns);
                let prim = match op {
                    HlsBinOp::Shl => "std_lsh",
                    HlsBinOp::Shr => "std_rsh",
                    HlsBinOp::Sar => {
                        if lt.is_signed() {
                            "std_srsh"
                        } else {
                            "std_rsh"
                        }
                    }
                    _ => unreachable!(),
                };
                let cell = self.builder.add_primitive(
                    format!("sh_{}", next_id(&mut self.id_counter)),
                    prim,
                    &[u64::from(w)],
                );
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("left"),
                    lc,
                    Guard::True,
                ));
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("right"),
                    rc,
                    Guard::True,
                ));
                Ok((cell.borrow().get("out"), ty))
            }
            HlsBinOp::BitAnd | HlsBinOp::BitOr | HlsBinOp::BitXor => {
                let w = ty.total_bits().max(1);
                let lc = self.emit_cast(lp, lt, ty, assigns);
                let rc = self.emit_cast(rp, rt, ty, assigns);
                let prim = match op {
                    HlsBinOp::BitAnd => "std_and",
                    HlsBinOp::BitOr => "std_or",
                    HlsBinOp::BitXor => "std_xor",
                    _ => unreachable!(),
                };
                let cell = self.builder.add_primitive(
                    format!("bit_{}", next_id(&mut self.id_counter)),
                    prim,
                    &[u64::from(w)],
                );
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("left"),
                    lc,
                    Guard::True,
                ));
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("right"),
                    rc,
                    Guard::True,
                ));
                Ok((cell.borrow().get("out"), ty))
            }
            HlsBinOp::Mul | HlsBinOp::Div | HlsBinOp::Mod => unreachable!(),
        }
    }

    fn lower_multicycle_binary(
        &mut self,
        op: HlsBinOp,
        lhs: &HlsExpr,
        rhs: &HlsExpr,
        ty: ScalarTy,
        pre: &mut Vec<Control>,
    ) -> Result<(RRC<Port>, ScalarTy), CompileError> {
        let mut lhs_pre = Vec::new();
        let mut lhs_asgns = Vec::new();
        let (lp, lt) = self.lower_expr(lhs, &mut lhs_pre, &mut lhs_asgns)?;
        let mut rhs_pre = Vec::new();
        let mut rhs_asgns = Vec::new();
        let (rp, rt) = self.lower_expr(rhs, &mut rhs_pre, &mut rhs_asgns)?;

        let op_w = ty.total_bits().max(1);
        let lp_cast = self.emit_cast(lp, lt, ty, &mut lhs_asgns);
        let rp_cast = self.emit_cast(rp, rt, ty, &mut rhs_asgns);

        // Latch operands into dedicated temp registers if they involve combinational logic
        // so the multi-cycle pipeline unit receives stable inputs for all cycles.
        let l_reg = self.alloc_temp_reg(op_w);
        let l_grp = self.write_reg_group(&l_reg, lp_cast, lhs_asgns, "mc_l");
        lhs_pre.push(Control::enable(l_grp));

        let r_reg = self.alloc_temp_reg(op_w);
        let r_grp = self.write_reg_group(&r_reg, rp_cast, rhs_asgns, "mc_r");
        rhs_pre.push(Control::enable(r_grp));

        if expr_mems_disjoint(lhs, rhs) {
            pre.push(Control::par(vec![
                flatten_seq(lhs_pre),
                flatten_seq(rhs_pre),
            ]));
        } else {
            pre.push(flatten_seq(lhs_pre));
            pre.push(flatten_seq(rhs_pre));
        }

        // Guard 1-bit divider edge case (std_div_pipe requires WIDTH >= 2).
        if matches!(op, HlsBinOp::Div | HlsBinOp::Mod) && op_w < 2 {
            let zero = self.const_port(0, 1);
            return Ok((
                if op == HlsBinOp::Div {
                    l_reg.borrow().get("out")
                } else {
                    zero
                },
                ty,
            ));
        }

        let (unit, out_port_name) = if let Some(fmt) = ty.float_format() {
            let suffix = match op {
                HlsBinOp::Add => "add",
                HlsBinOp::Sub => "sub",
                HlsBinOp::Mul => "mult",
                HlsBinOp::Div => "div",
                _ => unreachable!("unsupported multicycle float op {op:?}"),
            };
            let prim = format!("std_{}_{suffix}", fmt.prim_prefix());
            (
                self.builder.add_primitive(
                    format!("fp_{suffix}_{}", next_id(&mut self.id_counter)),
                    prim.as_str(),
                    &[],
                ),
                "out",
            )
        } else {
            match op {
                HlsBinOp::Mul => match ty {
                    ScalarTy::Fixed {
                        int_bits,
                        frac_bits,
                        signed,
                    } => {
                        let prim = if signed {
                            "std_fp_smult_pipe"
                        } else {
                            "std_fp_mult_pipe"
                        };
                        (
                            self.builder.add_primitive(
                                format!("fpmul_{}", next_id(&mut self.id_counter)),
                                prim,
                                &[u64::from(op_w), u64::from(int_bits), u64::from(frac_bits)],
                            ),
                            "out",
                        )
                    }
                    ScalarTy::Int { signed, .. } => {
                        let prim = if signed {
                            "std_smult_pipe"
                        } else {
                            "std_mult_pipe"
                        };
                        (
                            self.builder.add_primitive(
                                format!("mul_{}", next_id(&mut self.id_counter)),
                                prim,
                                &[u64::from(op_w)],
                            ),
                            "out",
                        )
                    }
                    ScalarTy::Float(_) => unreachable!(),
                },
                HlsBinOp::Div | HlsBinOp::Mod => {
                    let prim = if ty.is_signed() {
                        "std_sdiv_pipe"
                    } else {
                        "std_div_pipe"
                    };
                    let port = if op == HlsBinOp::Div {
                        "out_quotient"
                    } else {
                        "out_remainder"
                    };
                    (
                        self.builder.add_primitive(
                            format!("div_{}", next_id(&mut self.id_counter)),
                            prim,
                            &[u64::from(op_w)],
                        ),
                        port,
                    )
                }
                _ => unreachable!(),
            }
        };

        let one = self.const_port(1, 1);
        let run_grp = self
            .builder
            .add_group(format!("mc_run_{}", next_id(&mut self.id_counter)));
        let a_l = self.builder.build_assignment(
            unit.borrow().get("left"),
            l_reg.borrow().get("out"),
            Guard::True,
        );
        let a_r = self.builder.build_assignment(
            unit.borrow().get("right"),
            r_reg.borrow().get("out"),
            Guard::True,
        );
        let a_go = self.builder.build_assignment(
            unit.borrow().get("go"),
            one,
            !Guard::port(unit.borrow().get("done")),
        );
        let a_done = self.builder.build_assignment(
            run_grp.borrow().get("done"),
            unit.borrow().get("done"),
            Guard::True,
        );
        run_grp
            .borrow_mut()
            .assignments
            .extend([a_l, a_r, a_go, a_done]);

        let out_reg = self.alloc_temp_reg(op_w);
        let cap_grp = self.write_reg_group(
            &out_reg,
            unit.borrow().get(out_port_name),
            Vec::new(),
            "mc_cap",
        );

        pre.push(Control::enable(run_grp));
        pre.push(Control::enable(cap_grp));
        Ok((out_reg.borrow().get("out"), ty))
    }

    fn emit_cast(
        &mut self,
        port: RRC<Port>,
        src_ty: ScalarTy,
        dst_ty: ScalarTy,
        assigns: &mut Vec<Assignment<Nothing>>,
    ) -> RRC<Port> {
        if src_ty == dst_ty {
            return port;
        }
        match (src_ty, dst_ty) {
            (ScalarTy::Float(s), ScalarTy::Float(d)) => {
                let prim = format!("std_{}_to_{}", s.prim_prefix(), d.prim_prefix());
                let cell = self.builder.add_primitive(
                    format!("fcast_{}", next_id(&mut self.id_counter)),
                    prim.as_str(),
                    &[],
                );
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("in"),
                    port,
                    Guard::True,
                ));
                return cell.borrow().get("out");
            }
            (ScalarTy::Int { .. } | ScalarTy::Fixed { .. }, ScalarTy::Float(d)) => {
                let prim = format!("std_int_to_{}", d.prim_prefix());
                let cell = self.builder.add_primitive(
                    format!("i2f_{}", next_id(&mut self.id_counter)),
                    prim.as_str(),
                    &[
                        u64::from(src_ty.total_bits().max(1)),
                        u64::from(src_ty.is_signed()),
                        u64::from(src_ty.frac_bits()),
                    ],
                );
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("in"),
                    port,
                    Guard::True,
                ));
                return cell.borrow().get("out");
            }
            (ScalarTy::Float(s), ScalarTy::Int { .. } | ScalarTy::Fixed { .. }) => {
                let prim = format!("std_{}_to_int", s.prim_prefix());
                let cell = self.builder.add_primitive(
                    format!("f2i_{}", next_id(&mut self.id_counter)),
                    prim.as_str(),
                    &[
                        u64::from(dst_ty.total_bits().max(1)),
                        u64::from(dst_ty.is_signed()),
                        u64::from(dst_ty.frac_bits()),
                    ],
                );
                assigns.push(self.builder.build_assignment(
                    cell.borrow().get("in"),
                    port,
                    Guard::True,
                ));
                return cell.borrow().get("out");
            }
            _ => {}
        }

        let mut cur_p = port;
        let mut cur_w = src_ty.total_bits().max(1);
        let dst_w = dst_ty.total_bits().max(1);
        let src_frac = src_ty.frac_bits();
        let dst_frac = dst_ty.frac_bits();

        // Align fractional point when converting between different fixed-point formats.
        if src_frac != dst_frac {
            let work_w = cur_w.max(dst_w);
            cur_p = self.resize_bits(cur_p, cur_w, work_w, src_ty.is_signed(), assigns);
            cur_w = work_w;
            if dst_frac > src_frac {
                let shift = self.const_port(u128::from(dst_frac - src_frac), work_w);
                let sh = self.builder.add_primitive(
                    format!("fp_shl_{}", next_id(&mut self.id_counter)),
                    "std_lsh",
                    &[u64::from(work_w)],
                );
                assigns.push(self.builder.build_assignment(
                    sh.borrow().get("left"),
                    cur_p,
                    Guard::True,
                ));
                assigns.push(self.builder.build_assignment(
                    sh.borrow().get("right"),
                    shift,
                    Guard::True,
                ));
                cur_p = sh.borrow().get("out");
            } else {
                let shift = self.const_port(u128::from(src_frac - dst_frac), work_w);
                let prim = if src_ty.is_signed() {
                    "std_srsh"
                } else {
                    "std_rsh"
                };
                let sh = self.builder.add_primitive(
                    format!("fp_shr_{}", next_id(&mut self.id_counter)),
                    prim,
                    &[u64::from(work_w)],
                );
                assigns.push(self.builder.build_assignment(
                    sh.borrow().get("left"),
                    cur_p,
                    Guard::True,
                ));
                assigns.push(self.builder.build_assignment(
                    sh.borrow().get("right"),
                    shift,
                    Guard::True,
                ));
                cur_p = sh.borrow().get("out");
            }
        }

        self.resize_bits(cur_p, cur_w, dst_w, src_ty.is_signed(), assigns)
    }

    fn resize_bits(
        &mut self,
        port: RRC<Port>,
        src_w: u32,
        dst_w: u32,
        signed: bool,
        assigns: &mut Vec<Assignment<Nothing>>,
    ) -> RRC<Port> {
        if src_w == dst_w {
            return port;
        }
        let prim = if dst_w < src_w {
            "std_slice"
        } else if signed {
            "std_signext"
        } else {
            "std_pad"
        };
        let cell = self.builder.add_primitive(
            format!("cast_{}", next_id(&mut self.id_counter)),
            prim,
            &[u64::from(src_w), u64::from(dst_w)],
        );
        assigns.push(
            self.builder
                .build_assignment(cell.borrow().get("in"), port, Guard::True),
        );
        cell.borrow().get("out")
    }

    fn emit_bool(
        &mut self,
        port: RRC<Port>,
        ty: ScalarTy,
        assigns: &mut Vec<Assignment<Nothing>>,
    ) -> RRC<Port> {
        let w = ty.total_bits().max(1);
        if w == 1 {
            return port;
        }
        let neq = self.builder.add_primitive(
            format!("bool_{}", next_id(&mut self.id_counter)),
            "std_neq",
            &[u64::from(w)],
        );
        let zero = self.const_port(0, w);
        assigns.push(
            self.builder
                .build_assignment(neq.borrow().get("left"), port, Guard::True),
        );
        assigns.push(
            self.builder
                .build_assignment(neq.borrow().get("right"), zero, Guard::True),
        );
        neq.borrow().get("out")
    }

    fn ensure_reg(&mut self, name: &str, ty: ScalarTy) -> RRC<Cell> {
        if let Some(Storage::Reg { cell, .. }) = self.storage.get(name) {
            return cell.clone();
        }
        let w = u64::from(ty.total_bits().max(1));
        let reg = self.builder.add_primitive(
            format!("V_{name}_{}", next_id(&mut self.id_counter)),
            "std_reg",
            &[w],
        );
        let sv_wire = format!("_c_{}_out", reg.borrow().name());
        self.storage.insert(
            name.to_owned(),
            Storage::Reg {
                cell: reg.clone(),
                ty,
                sv_wire,
            },
        );
        reg
    }

    fn alloc_temp_reg(&mut self, width: u32) -> RRC<Cell> {
        let w = u64::from(width.max(1));
        self.builder.add_primitive(
            format!("_t{}", next_id(&mut self.id_counter)),
            "std_reg",
            &[w],
        )
    }

    fn write_reg_group(
        &mut self,
        reg: &RRC<Cell>,
        src: RRC<Port>,
        mut assigns: Vec<Assignment<Nothing>>,
        prefix: &str,
    ) -> RRC<ir::Group> {
        let one = self.const_port(1, 1);
        let grp = self
            .builder
            .add_group(format!("{prefix}_{}", next_id(&mut self.id_counter)));
        assigns.push(
            self.builder
                .build_assignment(reg.borrow().get("in"), src, Guard::True),
        );
        assigns.push(
            self.builder
                .build_assignment(reg.borrow().get("write_en"), one, Guard::True),
        );
        assigns.push(self.builder.build_assignment(
            grp.borrow().get("done"),
            reg.borrow().get("done"),
            Guard::True,
        ));
        grp.borrow_mut().assignments.extend(assigns);
        grp
    }

    fn const_port(&mut self, value: u128, width: u32) -> RRC<Port> {
        let w = width.max(1);
        let masked = if w >= 128 {
            value
        } else {
            value & ((1u128 << w) - 1)
        };
        if w <= 64 {
            let c = self.builder.add_constant(masked as u64, u64::from(w));
            return c.borrow().get("out");
        }
        // Build >64-bit constant by concatenating high and low 64-bit halves.
        let lo_w = 64u32;
        let hi_w = w - 64;
        let lo_val = masked as u64;
        let hi_val = (masked >> 64) as u64;
        let lo_c = self.builder.add_constant(lo_val, u64::from(lo_w));
        let hi_c = self.builder.add_constant(hi_val, u64::from(hi_w));
        let cat = self.builder.add_primitive(
            format!("c128_{}", next_id(&mut self.id_counter)),
            "std_cat",
            &[u64::from(hi_w), u64::from(lo_w), u64::from(w)],
        );
        let a_l: Assignment<Nothing> = self.builder.build_assignment(
            cat.borrow().get("left"),
            hi_c.borrow().get("out"),
            Guard::True,
        );
        let a_r: Assignment<Nothing> = self.builder.build_assignment(
            cat.borrow().get("right"),
            lo_c.borrow().get("out"),
            Guard::True,
        );
        self.builder
            .component
            .continuous_assignments
            .extend([a_l, a_r]);
        cat.borrow().get("out")
    }
}

fn flatten_seq(items: Vec<Control>) -> Control {
    let mut flat = Vec::new();
    for item in items {
        match item {
            Control::Empty(_) => {}
            Control::Seq(seq) => flat.extend(seq.stmts),
            other => flat.push(other),
        }
    }
    match flat.len() {
        0 => Control::empty(),
        1 => flat.pop().unwrap(),
        _ => Control::seq(flat),
    }
}

fn common_numeric_ty(a: ScalarTy, b: ScalarTy) -> ScalarTy {
    if let Some(fmt) = a.float_format().or_else(|| b.float_format()) {
        return ScalarTy::Float(fmt);
    }
    let signed = a.is_signed() && b.is_signed();
    if a.is_fixed() || b.is_fixed() {
        let int_bits = a.int_bits().max(b.int_bits());
        let frac_bits = a.frac_bits().max(b.frac_bits());
        ScalarTy::Fixed {
            int_bits,
            frac_bits,
            signed,
        }
    } else {
        ScalarTy::Int {
            width: a.total_bits().max(b.total_bits()).max(1),
            signed,
        }
    }
}

fn bits_for_count(count: u64) -> u32 {
    if count == 0 {
        1
    } else {
        (64 - count.leading_zeros()).max(1)
    }
}

fn collect_expr_mems_and_calls(
    expr: &HlsExpr,
    mems: &mut BTreeSet<String>,
    calls: &mut BTreeSet<String>,
) {
    match expr {
        HlsExpr::Const { .. } | HlsExpr::Var { .. } => {}
        HlsExpr::MemRead { name, index, .. } => {
            mems.insert(name.clone());
            collect_expr_mems_and_calls(index, mems, calls);
        }
        HlsExpr::Slice { expr, .. }
        | HlsExpr::Cast { expr, .. }
        | HlsExpr::Bitcast { expr, .. }
        | HlsExpr::Unary { expr, .. } => {
            collect_expr_mems_and_calls(expr, mems, calls);
        }
        HlsExpr::DynSlice { expr, offset, .. } => {
            collect_expr_mems_and_calls(expr, mems, calls);
            collect_expr_mems_and_calls(offset, mems, calls);
        }
        HlsExpr::Concat { parts, .. } => {
            for p in parts {
                collect_expr_mems_and_calls(p, mems, calls);
            }
        }
        HlsExpr::Binary { lhs, rhs, .. } => {
            collect_expr_mems_and_calls(lhs, mems, calls);
            collect_expr_mems_and_calls(rhs, mems, calls);
        }
        HlsExpr::Ternary { cond, tru, fal, .. } => {
            collect_expr_mems_and_calls(cond, mems, calls);
            collect_expr_mems_and_calls(tru, mems, calls);
            collect_expr_mems_and_calls(fal, mems, calls);
        }
        HlsExpr::Call { instance, args, .. } => {
            calls.insert(instance.clone());
            for (_, a) in args {
                collect_expr_mems_and_calls(a, mems, calls);
            }
        }
    }
}

fn estimate_expr_core_cycles(expr: &HlsExpr) -> u32 {
    match expr {
        HlsExpr::Const { .. } | HlsExpr::Var { .. } => 0,
        HlsExpr::MemRead { index, .. } => estimate_expr_core_cycles(index) + 2,
        HlsExpr::Slice { expr, .. }
        | HlsExpr::Cast { expr, .. }
        | HlsExpr::Bitcast { expr, .. } => estimate_expr_core_cycles(expr),
        HlsExpr::DynSlice { expr, offset, .. } => {
            estimate_expr_core_cycles(expr) + estimate_expr_core_cycles(offset)
        }
        HlsExpr::Concat { parts, .. } => parts.iter().map(estimate_expr_core_cycles).sum(),
        HlsExpr::Unary { op, expr, ty } => {
            let self_c = if *op == HlsUnaryOp::Sqrt {
                ty.float_format()
                    .map_or(29, |fmt| u32::from(fmt.mant_bits()) + 6)
            } else {
                0
            };
            estimate_expr_core_cycles(expr) + self_c
        }
        HlsExpr::Binary { op, lhs, rhs, ty } => {
            let self_c = match op {
                HlsBinOp::Div | HlsBinOp::Mod => {
                    if let Some(fmt) = ty.float_format() {
                        u32::from(fmt.mant_bits()) + 6
                    } else {
                        ty.total_bits().max(4) + 2
                    }
                }
                HlsBinOp::Mul => 4,
                HlsBinOp::Add | HlsBinOp::Sub if ty.is_float() => 4,
                _ => 0,
            };
            estimate_expr_core_cycles(lhs) + estimate_expr_core_cycles(rhs) + self_c
        }
        HlsExpr::Ternary { cond, tru, fal, .. } => {
            estimate_expr_core_cycles(cond)
                + estimate_expr_core_cycles(tru).max(estimate_expr_core_cycles(fal))
        }
        HlsExpr::Call { args, .. } => {
            args.iter()
                .map(|(_, a)| estimate_expr_core_cycles(a))
                .sum::<u32>()
                + 2
        }
    }
}

fn estimate_core_min_cycles(stmts: &[HlsStmt]) -> u32 {
    let mut total = 0u32;
    for stmt in stmts {
        total = total.saturating_add(match stmt {
            HlsStmt::Assign { target, value } => {
                let target_c = match target {
                    HlsLValue::Mem { index, .. } => estimate_expr_core_cycles(index) + 2,
                    _ => 1,
                };
                estimate_expr_core_cycles(value) + target_c
            }
            HlsStmt::Seq(s) => estimate_core_min_cycles(s),
            HlsStmt::Par(s) => s
                .iter()
                .map(|b| estimate_core_min_cycles(std::slice::from_ref(b)))
                .max()
                .unwrap_or(0),
            HlsStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                estimate_expr_core_cycles(cond)
                    + estimate_core_min_cycles(then_body)
                        .max(estimate_core_min_cycles(else_body))
                        .max(1)
            }
            HlsStmt::While { cond, body } => {
                estimate_expr_core_cycles(cond) + estimate_core_min_cycles(body).max(1) + 1
            }
            HlsStmt::For {
                const_count,
                pipelined,
                body,
                ..
            } => {
                let trips = const_count.unwrap_or(2).clamp(1, 1024) as u32;
                let body_c = estimate_core_min_cycles(body).max(1);
                if *pipelined {
                    trips + body_c
                } else {
                    trips.saturating_mul(body_c + 1)
                }
            }
            HlsStmt::Call { args, .. } => {
                args.iter()
                    .map(|(_, a)| estimate_expr_core_cycles(a))
                    .sum::<u32>()
                    + 2
            }
        });
    }
    total.max(2)
}

fn add_latency(a: (u64, Option<u64>), b: (u64, Option<u64>)) -> (u64, Option<u64>) {
    (
        a.0.saturating_add(b.0),
        a.1.zip(b.1).map(|(x, y)| x.saturating_add(y)),
    )
}

fn max_latency(a: (u64, Option<u64>), b: (u64, Option<u64>)) -> (u64, Option<u64>) {
    (a.0.max(b.0), a.1.zip(b.1).map(|(x, y)| x.max(y)))
}

fn branch_latency(a: (u64, Option<u64>), b: (u64, Option<u64>)) -> (u64, Option<u64>) {
    (a.0.min(b.0), a.1.zip(b.1).map(|(x, y)| x.max(y)))
}

fn estimate_expr_latency(
    expr: &HlsExpr,
    target: TargetFamily,
    sub_inst_latencies: &HashMap<&str, (u64, Option<u64>)>,
) -> (u64, Option<u64>) {
    match expr {
        HlsExpr::Const { .. } | HlsExpr::Var { .. } => (0, Some(0)),
        HlsExpr::MemRead { index, .. } => add_latency(
            estimate_expr_latency(index, target, sub_inst_latencies),
            (2, Some(2)),
        ),
        HlsExpr::Slice { expr, .. }
        | HlsExpr::Cast { expr, .. }
        | HlsExpr::Bitcast { expr, .. } => estimate_expr_latency(expr, target, sub_inst_latencies),
        HlsExpr::DynSlice { expr, offset, .. } => add_latency(
            estimate_expr_latency(expr, target, sub_inst_latencies),
            estimate_expr_latency(offset, target, sub_inst_latencies),
        ),
        HlsExpr::Concat { parts, .. } => parts.iter().fold((0, Some(0)), |acc, part| {
            add_latency(acc, estimate_expr_latency(part, target, sub_inst_latencies))
        }),
        HlsExpr::Unary { op, expr, ty } => {
            let self_c = if *op == HlsUnaryOp::Sqrt {
                ty.float_format()
                    .map_or(27, |fmt| u64::from(fmt.mant_bits()) + 4)
            } else {
                0
            };
            add_latency(
                estimate_expr_latency(expr, target, sub_inst_latencies),
                (self_c, Some(self_c)),
            )
        }
        HlsExpr::Binary { op, lhs, rhs, ty } => {
            let self_c: u64 = match op {
                HlsBinOp::Div | HlsBinOp::Mod => {
                    if let Some(fmt) = ty.float_format() {
                        u64::from(fmt.mant_bits()) + 4
                    } else {
                        u64::from(ty.total_bits().max(1)) + 1
                    }
                }
                HlsBinOp::Mul => {
                    if ty.is_float() || target != TargetFamily::Ice40 {
                        3
                    } else {
                        u64::from(ty.total_bits().max(1)) + 1
                    }
                }
                HlsBinOp::Add | HlsBinOp::Sub if ty.is_float() => 3,
                _ => 0,
            };
            let operands = add_latency(
                estimate_expr_latency(lhs, target, sub_inst_latencies),
                estimate_expr_latency(rhs, target, sub_inst_latencies),
            );
            add_latency(operands, (self_c, Some(self_c)))
        }
        HlsExpr::Ternary { cond, tru, fal, .. } => {
            let c = estimate_expr_latency(cond, target, sub_inst_latencies);
            let t = estimate_expr_latency(tru, target, sub_inst_latencies);
            let f = estimate_expr_latency(fal, target, sub_inst_latencies);
            add_latency(c, add_latency(t, f))
        }
        HlsExpr::Call { instance, args, .. } => {
            let args_lat = args.iter().fold((0, Some(0)), |acc, (_, arg)| {
                add_latency(acc, estimate_expr_latency(arg, target, sub_inst_latencies))
            });
            let callee = sub_inst_latencies
                .get(instance.as_str())
                .copied()
                .unwrap_or((1, None));
            add_latency(args_lat, callee)
        }
    }
}

fn estimate_stmts_latency(
    stmts: &[HlsStmt],
    target: TargetFamily,
    loop_latencies: &HashMap<&str, u64>,
    sub_inst_latencies: &HashMap<&str, (u64, Option<u64>)>,
) -> (u64, Option<u64>) {
    let mut total = (0u64, Some(0u64));
    for stmt in stmts {
        let step = match stmt {
            HlsStmt::Assign { target: lhs, value } => {
                let target_lat = match lhs {
                    HlsLValue::Mem { index, .. } => add_latency(
                        estimate_expr_latency(index, target, sub_inst_latencies),
                        (1, Some(1)),
                    ),
                    _ => (1, Some(1)),
                };
                add_latency(
                    estimate_expr_latency(value, target, sub_inst_latencies),
                    target_lat,
                )
            }
            HlsStmt::Seq(seq) => {
                estimate_stmts_latency(seq, target, loop_latencies, sub_inst_latencies)
            }
            HlsStmt::Par(branches) => branches.iter().fold((0u64, Some(0u64)), |acc, branch| {
                max_latency(
                    acc,
                    estimate_stmts_latency(
                        std::slice::from_ref(branch),
                        target,
                        loop_latencies,
                        sub_inst_latencies,
                    ),
                )
            }),
            HlsStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let cond_lat = estimate_expr_latency(cond, target, sub_inst_latencies);
                let then_lat =
                    estimate_stmts_latency(then_body, target, loop_latencies, sub_inst_latencies);
                let else_lat =
                    estimate_stmts_latency(else_body, target, loop_latencies, sub_inst_latencies);
                add_latency(cond_lat, branch_latency(then_lat, else_lat))
            }
            HlsStmt::While { cond, .. } => {
                let cond_lat = estimate_expr_latency(cond, target, sub_inst_latencies);
                (cond_lat.0, None)
            }
            HlsStmt::For {
                var,
                const_count,
                pipelined,
                body,
                ..
            } => {
                if *const_count == Some(0) {
                    (0, Some(0))
                } else if *pipelined && let Some(&lat) = loop_latencies.get(var.as_str()) {
                    (lat, Some(lat))
                } else if let Some(trips) = *const_count {
                    let body_lat =
                        estimate_stmts_latency(body, target, loop_latencies, sub_inst_latencies);
                    let iter_lat = add_latency(body_lat, (1, Some(1)));
                    let init_lat = (1u64, Some(1u64));
                    add_latency(
                        init_lat,
                        (
                            iter_lat.0.saturating_mul(trips),
                            iter_lat.1.map(|hi| hi.saturating_mul(trips)),
                        ),
                    )
                } else {
                    (1, None)
                }
            }
            HlsStmt::Call { instance, args, .. } => {
                let args_lat = args.iter().fold((0, Some(0)), |acc, (_, arg)| {
                    add_latency(acc, estimate_expr_latency(arg, target, sub_inst_latencies))
                });
                let callee = sub_inst_latencies
                    .get(instance.as_str())
                    .copied()
                    .unwrap_or((1, None));
                add_latency(args_lat, callee)
            }
        };
        total = add_latency(total, step);
    }
    total
}

fn expr_mems_disjoint(a: &HlsExpr, b: &HlsExpr) -> bool {
    let (mut ma, mut ca) = (BTreeSet::new(), BTreeSet::new());
    let (mut mb, mut cb) = (BTreeSet::new(), BTreeSet::new());
    collect_expr_mems_and_calls(a, &mut ma, &mut ca);
    collect_expr_mems_and_calls(b, &mut mb, &mut cb);
    ma.is_disjoint(&mb) && ca.is_disjoint(&cb)
}

impl<'a> ModuleLowerer<'a> {
    #[allow(clippy::too_many_arguments)]
    fn try_lower_pipelined_for(
        &mut self,
        var: &str,
        var_width: u32,
        trip_count: u64,
        start_const: u128,
        step_const: u128,
        requested_ii: Option<u32>,
        body: &[HlsStmt],
    ) -> Result<Option<Control>, CompileError> {
        let mut var_types = HashMap::new();
        let mut pipe_vars = HashMap::new();
        for (name, st) in &self.storage {
            match st {
                Storage::InputPort { name: pn, ty } => {
                    var_types.insert(name.clone(), *ty);
                    pipe_vars.insert(name.clone(), PipeVarBinding::InputPort { name: pn.clone() });
                }
                Storage::Reg { cell, ty, .. } => {
                    var_types.insert(name.clone(), *ty);
                    pipe_vars.insert(
                        name.clone(),
                        PipeVarBinding::Reg {
                            cell: cell.clone(),
                            ty: *ty,
                        },
                    );
                }
            }
        }
        let Ok(dfg) = extract_loop_dfg(
            var,
            var_width,
            body,
            &var_types,
            &self.timing,
            self.budget_ns,
        ) else {
            return Ok(None);
        };
        let Some(sched) = schedule_modulo(
            &self.module.name,
            var,
            &dfg,
            Some(trip_count),
            requested_ii,
            self.effective_clock_ns,
            self.budget_ns,
        ) else {
            return Ok(None);
        };

        let local_mem_cells: HashMap<String, RRC<Cell>> = self
            .local_mems
            .iter()
            .map(|(k, (c, _))| (k.clone(), c.clone()))
            .collect();
        let mut pctx = PipeLowerCtx {
            builder: &mut self.builder,
            id_counter: &mut self.id_counter,
            vars: &pipe_vars,
            local_mems: &local_mem_cells,
        };
        let ctrl = lower_pipelined_for(
            &mut pctx,
            &dfg,
            &sched,
            var_width,
            trip_count,
            start_const,
            step_const,
        )?;
        self.loop_reports.push(sched.report);
        Ok(Some(ctrl))
    }

    /// Estimates residual combinational delay (ns) of `expr` after any internal
    /// timing cuts, used to decide whether a parent combinational op needs a
    /// register cut to meet `self.budget_ns`.
    fn expr_comb_delay_ns(&self, expr: &HlsExpr) -> f64 {
        match expr {
            // Constants, registers, and multi-cycle hoisted ops start a fresh cycle.
            HlsExpr::Const { .. }
            | HlsExpr::Var { .. }
            | HlsExpr::MemRead { .. }
            | HlsExpr::Call { .. } => 0.0,
            HlsExpr::Slice { expr, .. } | HlsExpr::Bitcast { expr, .. } => {
                self.expr_comb_delay_ns(expr)
            }
            HlsExpr::Cast { expr, ty } => {
                let d_in = self.expr_comb_delay_ns(expr);
                if expr.ty().is_float() || ty.is_float() {
                    d_in + self.timing.op_delay_ns(
                        crate::timing::TimingOp::FpCast,
                        expr.ty().total_bits().max(ty.total_bits()),
                    )
                } else {
                    d_in
                }
            }
            HlsExpr::DynSlice { expr, offset, .. } => {
                let d_in = self
                    .expr_comb_delay_ns(expr)
                    .max(self.expr_comb_delay_ns(offset));
                d_in + self
                    .timing
                    .op_delay_ns(crate::timing::TimingOp::DynShift, expr.ty().total_bits())
            }
            HlsExpr::Concat { parts, .. } => parts
                .iter()
                .map(|p| self.expr_comb_delay_ns(p))
                .fold(0.0f64, f64::max),
            HlsExpr::Unary { op, expr, ty } => {
                if *op == HlsUnaryOp::Sqrt {
                    return 0.0;
                }
                let d_in = self.expr_comb_delay_ns(expr);
                let top = if *op == HlsUnaryOp::Neg && ty.is_float() {
                    crate::timing::TimingOp::Bitwise
                } else {
                    TimingModel::unary_op_timing(*op)
                };
                d_in + self.timing.op_delay_ns(top, ty.total_bits())
            }
            HlsExpr::Binary { op, lhs, rhs, ty } => {
                if matches!(op, HlsBinOp::Mul | HlsBinOp::Div | HlsBinOp::Mod)
                    || (ty.is_float() && matches!(op, HlsBinOp::Add | HlsBinOp::Sub))
                {
                    return 0.0;
                }
                let rhs_is_const = matches!(rhs.as_ref(), HlsExpr::Const { .. });
                let op_d = if lhs.ty().is_float() || rhs.ty().is_float() {
                    self.timing.op_delay_ns(
                        crate::timing::TimingOp::FpCmp,
                        lhs.ty().total_bits().max(rhs.ty().total_bits()),
                    )
                } else {
                    TimingModel::bin_op_timing(*op, rhs_is_const)
                        .map(|top| self.timing.op_delay_ns(top, ty.total_bits().max(1)))
                        .unwrap_or(0.0)
                };
                let ld = self.expr_comb_delay_ns(lhs);
                let rd = self.expr_comb_delay_ns(rhs);
                let eff_l = if ld > 0.0 && ld + op_d > self.budget_ns {
                    0.0
                } else {
                    ld
                };
                let eff_r = if rd > 0.0 && rd + op_d > self.budget_ns {
                    0.0
                } else {
                    rd
                };
                eff_l.max(eff_r) + op_d
            }
            HlsExpr::Ternary {
                cond, tru, fal, ty, ..
            } => {
                let d_in = self
                    .expr_comb_delay_ns(cond)
                    .max(self.expr_comb_delay_ns(tru))
                    .max(self.expr_comb_delay_ns(fal));
                d_in + self
                    .timing
                    .op_delay_ns(crate::timing::TimingOp::Mux, ty.total_bits())
            }
        }
    }
}

fn merge_primitive_blocks(primitives_sv: &str, out: &mut BTreeMap<String, String>) {
    let mut offset = 0;
    while let Some(rel_start) = primitives_sv[offset..].find("module ") {
        let start = offset + rel_start;
        if start > 0 && primitives_sv.as_bytes()[start - 1] != b'\n' {
            offset = start + "module ".len();
            continue;
        }
        let after_kw = &primitives_sv[start + "module ".len()..];
        let name_end = after_kw
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after_kw.len());
        let name = &after_kw[..name_end];
        let Some(rel_end) = primitives_sv[start..].find("endmodule") else {
            break;
        };
        let end = start + rel_end + "endmodule".len();
        out.entry(name.to_owned())
            .or_insert_with(|| primitives_sv[start..end].to_owned());
        offset = end;
    }
}

fn next_id(counter: &mut usize) -> usize {
    let id = *counter;
    *counter += 1;
    id
}
