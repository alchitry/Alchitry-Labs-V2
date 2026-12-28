use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use calyx_ir::{self as ir, Control, FlatGuard, Guard, GuardRef, RRC};
use calyx_utils::math::bits_needed_for;

use crate::primitives::sv_primitive_modules;
use crate::{CompileError, CompiledHls, CompiledModule, TargetFamily};

/// Emits lowered Calyx IR (`ctx`) into clean, vendor-agnostic SystemVerilog.
///
/// Primitives are deduplicated into a single `primitives_sv` unit containing
/// only primitives actually instantiated by `ctx.components`, avoiding duplicate
/// module declarations when a project contains multiple `hls module`s.
pub(crate) fn emit_verilog(
    ctx: &ir::Context,
    target: TargetFamily,
) -> Result<CompiledHls, CompileError> {
    let mut used_primitives = BTreeSet::new();
    let mut modules = Vec::with_capacity(ctx.components.len());

    for comp in &ctx.components {
        validate_lowered(comp)?;
        let sv = emit_component(comp, &mut used_primitives);
        modules.push(CompiledModule {
            name: comp.name.to_string(),
            sv,
        });
    }

    let primitives_sv = emit_used_primitives(&ctx.lib, target, &used_primitives)?;

    Ok(CompiledHls {
        primitives_sv,
        modules,
    })
}

fn validate_lowered(comp: &ir::Component) -> Result<(), CompileError> {
    if !comp.groups.is_empty() || !comp.static_groups.is_empty() {
        return Err(CompileError::Emit(format!(
            "component `{}` still has unlowered groups before Verilog emission",
            comp.name
        )));
    }
    if !matches!(*comp.control.borrow(), Control::Empty(_)) {
        return Err(CompileError::Emit(format!(
            "component `{}` still has unlowered control before Verilog emission",
            comp.name
        )));
    }
    Ok(())
}

fn emit_used_primitives(
    lib: &ir::LibrarySignatures,
    target: TargetFamily,
    used: &BTreeSet<String>,
) -> Result<String, CompileError> {
    let mut out = String::new();
    writeln!(
        out,
        "// Auto-generated Alchitry Lucid HLS primitives (Calyx backend)."
    )
    .unwrap();
    writeln!(out).unwrap();

    let sv_modules = sv_primitive_modules(target);
    let mut expanded_used = used.clone();
    crate::primitives::expand_sv_primitive_deps(&sv_modules, &mut expanded_used);

    // Collect Calyx's built-in inline primitives (e.g. std_reg, std_add, std_const).
    let mut inlines: BTreeMap<String, &ir::Primitive> = BTreeMap::new();
    for (prim, _) in lib.prim_inlines() {
        let name = prim.name.to_string();
        if expanded_used.contains(&name) {
            inlines.insert(name, prim);
        }
    }

    for name in &expanded_used {
        if let Some(module_sv) = sv_modules.get(name) {
            writeln!(out, "{module_sv}\n").unwrap();
            continue;
        }
        let prim = inlines.get(name).ok_or_else(|| {
            CompileError::Emit(format!(
                "primitive `{name}` was instantiated but has no embedded Verilog implementation"
            ))
        })?;
        emit_prim_inline(prim, &mut out)?;
    }

    Ok(out)
}

fn emit_prim_inline(prim: &ir::Primitive, out: &mut String) -> Result<(), CompileError> {
    let body = prim.body.as_deref().ok_or_else(|| {
        CompileError::Emit(format!("primitive `{}` is missing Verilog body", prim.name))
    })?;

    write!(out, "module {}", prim.name).unwrap();
    if !prim.params.is_empty() {
        writeln!(out, " #(").unwrap();
        for (idx, param) in prim.params.iter().enumerate() {
            let comma = if idx + 1 < prim.params.len() { "," } else { "" };
            writeln!(out, "  parameter {param} = 32{comma}").unwrap();
        }
        write!(out, ")").unwrap();
    }
    writeln!(out, " (").unwrap();

    for (idx, port) in prim.signature.iter().enumerate() {
        let dir = match port.direction {
            ir::Direction::Input => "input",
            ir::Direction::Output => "output",
            ir::Direction::Inout => {
                return Err(CompileError::Emit(format!(
                    "unsupported inout port `{}` on primitive `{}`",
                    port.name(),
                    prim.name
                )));
            }
        };
        let comma = if idx + 1 < prim.signature.len() {
            ","
        } else {
            ""
        };
        match &port.width {
            ir::Width::Const { value: 1 } => {
                writeln!(out, "  {dir} logic {}{comma}", port.name()).unwrap();
            }
            ir::Width::Const { value } => {
                writeln!(
                    out,
                    "  {dir} logic [{}:0] {}{comma}",
                    value - 1,
                    port.name()
                )
                .unwrap();
            }
            ir::Width::Param { value } => {
                writeln!(out, "  {dir} logic [{value}-1:0] {}{comma}", port.name()).unwrap();
            }
        }
    }
    writeln!(out, ");").unwrap();
    writeln!(out, "{body}").unwrap();
    writeln!(out, "endmodule").unwrap();
    writeln!(out).unwrap();
    Ok(())
}

fn emit_component(comp: &ir::Component, used_primitives: &mut BTreeSet<String>) -> String {
    let mut out = String::new();

    let has_start_done = {
        let sig = comp.signature.borrow();
        let has_clk = sig
            .ports
            .iter()
            .any(|p| p.borrow().attributes.has(ir::BoolAttr::Clk));
        let has_rst = sig
            .ports
            .iter()
            .any(|p| p.borrow().attributes.has(ir::BoolAttr::Reset));
        let has_go = sig.ports.iter().any(|p| {
            let p = p.borrow();
            p.attributes.has(ir::NumAttr::Go) && p.name == "go"
        });
        let has_done = sig
            .ports
            .iter()
            .any(|p| p.borrow().attributes.has(ir::NumAttr::Done));
        has_clk && has_rst && has_go && has_done
    };

    for fsm in comp.fsms.iter() {
        emit_fsm_module(fsm, comp.name, has_start_done, &mut out);
    }
    let emit_busy_port = has_start_done
        && !comp
            .signature
            .borrow()
            .ports
            .iter()
            .any(|p| p.borrow().name == "busy");

    writeln!(out, "module {} (", comp.name).unwrap();
    {
        let sig = comp.signature.borrow();
        let total_ports = sig.ports.len() + usize::from(emit_busy_port);
        for (idx, port_ref) in sig.ports.iter().enumerate() {
            let port = port_ref.borrow();
            // Inside a Calyx component, signature port directions are reversed:
            // Input on `this` is a module output; Output on `this` is a module input.
            let dir = match port.direction {
                ir::Direction::Input => "output",
                ir::Direction::Output => "input",
                ir::Direction::Inout => "inout",
            };
            let port_name = component_port_sv_name(&port);
            let comma = if idx + 1 < total_ports { "," } else { "" };
            if port.width == 1 {
                writeln!(out, "  {dir} logic {port_name}{comma}").unwrap();
            } else {
                writeln!(
                    out,
                    "  {dir} logic [{}:0] {port_name}{comma}",
                    port.width - 1,
                )
                .unwrap();
            }
        }
        if emit_busy_port {
            writeln!(out, "  output logic busy").unwrap();
        }
    }
    writeln!(out, ");").unwrap();

    if has_start_done {
        writeln!(out, "  logic _hls_running;").unwrap();
        writeln!(out, "  logic _hls_go;").unwrap();
        writeln!(out, "  assign _hls_go = (start || _hls_running) && !done;").unwrap();
        if emit_busy_port {
            writeln!(out, "  assign busy = _hls_running;").unwrap();
        }
        writeln!(out, "  always_ff @(posedge clk) begin").unwrap();
        writeln!(out, "    if (rst) begin").unwrap();
        writeln!(out, "      _hls_running <= 1'b0;").unwrap();
        writeln!(out, "    end else if (done) begin").unwrap();
        writeln!(out, "      _hls_running <= 1'b0;").unwrap();
        writeln!(out, "    end else if (start) begin").unwrap();
        writeln!(out, "      _hls_running <= 1'b1;").unwrap();
        writeln!(out, "    end").unwrap();
        writeln!(out, "  end").unwrap();
    }

    // Collect cell names actually referenced by any continuous assignment or FSM guard
    // so dead placeholder cells left behind by Calyx lowering (e.g. `undef` from
    // static-group early-reset lowering) are not emitted into the SystemVerilog.
    let mut referenced_cells = BTreeSet::<String>::new();
    let mut record_port = |port_ref: &RRC<ir::Port>| {
        if let ir::PortParent::Cell(cell_weak) = &port_ref.borrow().parent {
            let cell_rc = cell_weak.upgrade();
            referenced_cells.insert(cell_rc.borrow().name().to_string());
        }
    };
    for asgn in &comp.continuous_assignments {
        record_port(&asgn.dst);
        record_port(&asgn.src);
        for port in asgn.guard.all_ports() {
            record_port(&port);
        }
    }
    for fsm in comp.fsms.iter() {
        let fsm_b = fsm.borrow();
        for trans in &fsm_b.transitions {
            if let ir::Transition::Conditional(conds) = trans {
                for (guard, _) in conds {
                    for port in guard.all_ports() {
                        record_port(&port);
                    }
                }
            }
        }
    }

    let should_emit_cell = |cell: &ir::Cell| -> bool {
        match &cell.prototype {
            ir::CellType::Primitive { name, .. } => {
                if name == "undef" {
                    return false;
                }
                referenced_cells.contains(cell.name().as_ref())
            }
            ir::CellType::Component { .. } => true,
            ir::CellType::Constant { .. } | ir::CellType::ThisComponent => false,
        }
    };

    // Declare cell port wires (prefixed with `_c_` so they can never collide with
    // component port names such as `a_in` vs cell `a` port `in`).
    for cell_ref in comp.cells.iter() {
        let cell = cell_ref.borrow();
        if !should_emit_cell(&cell) {
            continue;
        }
        for port_ref in &cell.ports {
            let port = port_ref.borrow();
            let wire = cell_wire(cell.name().as_ref(), port.name.as_ref());
            if port.width == 1 {
                writeln!(out, "  logic {wire};").unwrap();
            } else {
                writeln!(out, "  logic [{}:0] {wire};", port.width - 1).unwrap();
            }
        }
    }

    // Instantiate cells.
    for cell_ref in comp.cells.iter() {
        let cell = cell_ref.borrow();
        if !should_emit_cell(&cell) {
            continue;
        }
        match &cell.prototype {
            ir::CellType::Primitive {
                name,
                param_binding,
                ..
            } => {
                used_primitives.insert(name.to_string());
                write!(out, "  {name}").unwrap();
                if !param_binding.is_empty() {
                    writeln!(out, " #(").unwrap();
                    for (idx, (param_name, val)) in param_binding.iter().enumerate() {
                        let comma = if idx + 1 < param_binding.len() {
                            ","
                        } else {
                            ""
                        };
                        if name == "std_const" && idx == 1 {
                            let width = param_binding[0].1;
                            writeln!(out, "    .{param_name}({width}'d{val}){comma}").unwrap();
                        } else {
                            writeln!(out, "    .{param_name}({val}){comma}").unwrap();
                        }
                    }
                    write!(out, "  )").unwrap();
                }
                writeln!(out, " {} (", cell.name()).unwrap();
                for (idx, port_ref) in cell.ports.iter().enumerate() {
                    let port = port_ref.borrow();
                    let comma = if idx + 1 < cell.ports.len() { "," } else { "" };
                    let wire = cell_wire(cell.name().as_ref(), port.name.as_ref());
                    writeln!(out, "    .{}({wire}){comma}", port.name).unwrap();
                }
                writeln!(out, "  );").unwrap();
            }
            ir::CellType::Component { name } => {
                let child_has_busy = !cell.ports.iter().any(|p| p.borrow().name == "busy")
                    && cell.ports.iter().any(|p| {
                        p.borrow().attributes.has(ir::NumAttr::Go) && p.borrow().name == "go"
                    });
                writeln!(out, "  {name} {} (", cell.name()).unwrap();
                let total_conns = cell.ports.len() + usize::from(child_has_busy);
                for (idx, port_ref) in cell.ports.iter().enumerate() {
                    let port = port_ref.borrow();
                    let comma = if idx + 1 < total_conns { "," } else { "" };
                    let port_name = component_port_sv_name(&port);
                    let wire = cell_wire(cell.name().as_ref(), port.name.as_ref());
                    writeln!(out, "    .{port_name}({wire}){comma}").unwrap();
                }
                if child_has_busy {
                    writeln!(out, "    .busy()").unwrap();
                }
                writeln!(out, "  );").unwrap();
            }
            ir::CellType::Constant { .. } | ir::CellType::ThisComponent => {}
        }
    }

    // Instantiate any explicit Calyx FSM modules.
    for fsm in comp.fsms.iter() {
        emit_fsm_instance(fsm, comp.name, has_start_done, &mut out);
    }

    // Gather continuous assignments deterministically keyed by canonical destination.
    type GuardedSource = (RRC<ir::Port>, GuardRef);
    type GroupedAssignments = BTreeMap<String, (RRC<ir::Port>, Vec<GuardedSource>)>;
    let mut grouped: GroupedAssignments = BTreeMap::new();
    let mut pool = ir::GuardPool::new();
    for asgn in &comp.continuous_assignments {
        let key = format!("{}", asgn.dst.borrow().canonical());
        let guard_ref = pool.flatten(&asgn.guard);
        grouped
            .entry(key)
            .and_modify(|(_, list)| list.push((asgn.src.clone(), guard_ref)))
            .or_insert_with(|| (asgn.dst.clone(), vec![(asgn.src.clone(), guard_ref)]));
    }

    // Emit flattened guard wires.
    for (idx, guard) in pool.iter() {
        write!(
            out,
            "  logic {};\n  assign {} = ",
            guard_wire(idx),
            guard_wire(idx)
        )
        .unwrap();
        emit_flat_guard(guard, has_start_done, &mut out);
        writeln!(out, ";").unwrap();
    }

    // Emit destination assignments.
    for (dst, asgns) in grouped.values() {
        emit_assignment_flat(dst, asgns, has_start_done, &mut out);
    }

    writeln!(out, "endmodule").unwrap();
    out
}

/// Maps Calyx's component-level `@go` and `@reset` control input ports to
/// Lucid HLS's public `start` and `rst` port names at SystemVerilog emission
/// time (keeping internal Calyx passes on `go` / `reset`).
fn component_port_sv_name(port: &ir::Port) -> &str {
    if port.attributes.has(ir::NumAttr::Go) && port.name == "go" {
        "start"
    } else if port.attributes.has(ir::BoolAttr::Reset) && port.name == "reset" {
        "rst"
    } else {
        port.name.as_ref()
    }
}

fn cell_wire(cell_name: &str, port_name: &str) -> String {
    format!("_c_{cell_name}_{port_name}")
}

fn guard_wire(idx: GuardRef) -> String {
    format!("_g{}", idx.index())
}

fn port_expr(port_ref: &RRC<ir::Port>, use_hls_go: bool) -> String {
    let port = port_ref.borrow();
    match &port.parent {
        ir::PortParent::Cell(cell_weak) => {
            let cell_rc = cell_weak.upgrade();
            let cell = cell_rc.borrow();
            match &cell.prototype {
                ir::CellType::Constant { val, width } => format!("{width}'d{val}"),
                ir::CellType::Primitive { name, .. } if name == "undef" => {
                    format!("{}'bx", port.width)
                }
                ir::CellType::ThisComponent => {
                    if use_hls_go && port.attributes.has(ir::NumAttr::Go) && port.name == "go" {
                        "_hls_go".to_owned()
                    } else {
                        component_port_sv_name(&port).to_owned()
                    }
                }
                _ => cell_wire(cell.name().as_ref(), port.name.as_ref()),
            }
        }
        ir::PortParent::FSM(fsm_weak) => {
            let fsm_rc = fsm_weak.upgrade();
            let fsm = fsm_rc.borrow();
            format!("{}_{}", fsm.name(), port.name)
        }
        ir::PortParent::Group(_) | ir::PortParent::StaticGroup(_) => {
            unreachable!("groups must be lowered before Verilog emission")
        }
    }
}

fn is_data_port(port_ref: &RRC<ir::Port>) -> bool {
    let port = port_ref.borrow();
    if !port.attributes.has(ir::BoolAttr::Data) {
        return false;
    }
    if let ir::PortParent::Cell(cell_weak) = &port.parent {
        let cell_rc = cell_weak.upgrade();
        let cell = cell_rc.borrow();
        if cell.attributes.has(ir::BoolAttr::Data) || cell.is_this() {
            return true;
        }
    }
    false
}

fn emit_flat_guard(guard: &FlatGuard, use_hls_go: bool, out: &mut String) {
    match guard {
        FlatGuard::Or(l, r) => write!(out, "{} | {}", guard_wire(*l), guard_wire(*r)).unwrap(),
        FlatGuard::And(l, r) => write!(out, "{} & {}", guard_wire(*l), guard_wire(*r)).unwrap(),
        FlatGuard::Not(inner) => write!(out, "~{}", guard_wire(*inner)).unwrap(),
        FlatGuard::CompOp(op, l, r) => {
            let op_str = match op {
                ir::PortComp::Eq => "==",
                ir::PortComp::Neq => "!=",
                ir::PortComp::Gt => ">",
                ir::PortComp::Lt => "<",
                ir::PortComp::Geq => ">=",
                ir::PortComp::Leq => "<=",
            };
            write!(
                out,
                "{} {op_str} {}",
                port_expr(l, use_hls_go),
                port_expr(r, use_hls_go)
            )
            .unwrap();
        }
        FlatGuard::Port(p) => write!(out, "{}", port_expr(p, use_hls_go)).unwrap(),
        FlatGuard::True => write!(out, "1'b1").unwrap(),
    }
}

fn emit_assignment_flat(
    dst: &RRC<ir::Port>,
    assignments: &[(RRC<ir::Port>, GuardRef)],
    use_hls_go: bool,
    out: &mut String,
) {
    let dst_name = port_expr(dst, use_hls_go);
    let data = is_data_port(dst);

    if assignments.len() == 1 {
        let (src, guard) = &assignments[0];
        if data {
            writeln!(out, "  assign {dst_name} = {};", port_expr(src, use_hls_go)).unwrap();
            return;
        }
        if guard.is_true() {
            writeln!(out, "  assign {dst_name} = {};", port_expr(src, use_hls_go)).unwrap();
            return;
        }
        if src.borrow().is_constant(1, 1) {
            writeln!(out, "  assign {dst_name} = {};", guard_wire(*guard)).unwrap();
            return;
        }
    }

    writeln!(out, "  assign {dst_name} =").unwrap();
    for (src, guard) in assignments {
        writeln!(
            out,
            "    {} ? {} :",
            guard_wire(*guard),
            port_expr(src, use_hls_go)
        )
        .unwrap();
    }
    writeln!(out, "    {}'d0;", dst.borrow().width).unwrap();
}

fn emit_unflattened_guard(guard: &Guard<ir::Nothing>, use_hls_go: bool) -> String {
    match guard {
        Guard::Or(l, r) => format!(
            "({} | {})",
            emit_unflattened_guard(l, use_hls_go),
            emit_unflattened_guard(r, use_hls_go)
        ),
        Guard::And(l, r) => format!(
            "({} & {})",
            emit_unflattened_guard(l, use_hls_go),
            emit_unflattened_guard(r, use_hls_go)
        ),
        Guard::Not(inner) => format!("(~{})", emit_unflattened_guard(inner, use_hls_go)),
        Guard::CompOp(op, l, r) => {
            let op_str = match op {
                ir::PortComp::Eq => "==",
                ir::PortComp::Neq => "!=",
                ir::PortComp::Gt => ">",
                ir::PortComp::Lt => "<",
                ir::PortComp::Geq => ">=",
                ir::PortComp::Leq => "<=",
            };
            format!(
                "({} {op_str} {})",
                port_expr(l, use_hls_go),
                port_expr(r, use_hls_go)
            )
        }
        Guard::Port(p) => port_expr(p, use_hls_go),
        Guard::True => "1'b1".to_owned(),
        Guard::Info(_) => "1'b1".to_owned(),
    }
}

fn emit_fsm_module(fsm: &RRC<ir::FSM>, comp_name: ir::Id, use_hls_go: bool, out: &mut String) {
    let fsm_b = fsm.borrow();
    let num_states = fsm_b.assignments.len();
    let reg_w = bits_needed_for(num_states as u64).max(1);

    writeln!(out, "module {}_{comp_name}_def (", fsm_b.name()).unwrap();
    writeln!(out, "  input logic clk,").unwrap();
    writeln!(out, "  input logic reset,").unwrap();

    let mut used_ports: BTreeMap<String, u64> = BTreeMap::new();
    for trans in &fsm_b.transitions {
        if let ir::Transition::Conditional(conds) = trans {
            for (guard, _) in conds {
                for p in guard.all_ports() {
                    used_ports.insert(port_expr(&p, use_hls_go), p.borrow().width);
                }
            }
        }
    }
    for (name, width) in &used_ports {
        if *width == 1 {
            writeln!(out, "  input logic {name},").unwrap();
        } else {
            writeln!(out, "  input logic [{}:0] {name},", width - 1).unwrap();
        }
    }
    for st in 0..num_states {
        let comma = if st + 1 < num_states { "," } else { "" };
        writeln!(out, "  output logic s{st}_out{comma}").unwrap();
    }
    writeln!(out, ");").unwrap();

    for st in 0..num_states {
        writeln!(out, "  localparam [{}:0] S{st} = {reg_w}'d{st};", reg_w - 1).unwrap();
    }
    writeln!(out, "  logic [{}:0] state_reg;", reg_w - 1).unwrap();
    writeln!(out, "  logic [{}:0] state_next;", reg_w - 1).unwrap();
    writeln!(out, "  always_ff @(posedge clk) begin").unwrap();
    writeln!(out, "    if (reset) state_reg <= S0;").unwrap();
    writeln!(out, "    else state_reg <= state_next;").unwrap();
    writeln!(out, "  end").unwrap();

    writeln!(out, "  always_comb begin").unwrap();
    writeln!(out, "    state_next = S0;").unwrap();
    for st in 0..num_states {
        writeln!(out, "    s{st}_out = 1'b0;").unwrap();
    }
    writeln!(out, "    case (state_reg)").unwrap();
    for (case_idx, trans) in fsm_b.transitions.iter().enumerate() {
        writeln!(out, "      S{case_idx}: begin").unwrap();
        writeln!(out, "        s{case_idx}_out = 1'b1;").unwrap();
        match trans {
            ir::Transition::Unconditional(ns) => {
                writeln!(out, "        state_next = S{ns};").unwrap();
            }
            ir::Transition::Conditional(conds) => {
                for (i, (g, ns)) in conds.iter().enumerate() {
                    if i == 0 {
                        writeln!(
                            out,
                            "        if ({}) state_next = S{ns};",
                            emit_unflattened_guard(g, use_hls_go)
                        )
                        .unwrap();
                    } else if i + 1 == conds.len() {
                        writeln!(out, "        else state_next = S{ns};").unwrap();
                    } else {
                        writeln!(
                            out,
                            "        else if ({}) state_next = S{ns};",
                            emit_unflattened_guard(g, use_hls_go)
                        )
                        .unwrap();
                    }
                }
            }
        }
        writeln!(out, "      end").unwrap();
    }
    writeln!(out, "      default: state_next = S0;").unwrap();
    writeln!(out, "    endcase").unwrap();
    writeln!(out, "  end").unwrap();
    writeln!(out, "endmodule\n").unwrap();
}

fn emit_fsm_instance(fsm: &RRC<ir::FSM>, comp_name: ir::Id, use_hls_go: bool, out: &mut String) {
    let fsm_b = fsm.borrow();
    let num_states = fsm_b.assignments.len();
    let fsm_name = fsm_b.name();

    for st in 0..num_states {
        writeln!(out, "  logic {fsm_name}_s{st}_out;").unwrap();
    }

    let mut used_ports: BTreeSet<String> = BTreeSet::new();
    for trans in &fsm_b.transitions {
        if let ir::Transition::Conditional(conds) = trans {
            for (guard, _) in conds {
                for p in guard.all_ports() {
                    used_ports.insert(port_expr(&p, use_hls_go));
                }
            }
        }
    }

    writeln!(out, "  {fsm_name}_{comp_name}_def {fsm_name} (").unwrap();
    writeln!(out, "    .clk(clk),").unwrap();
    writeln!(out, "    .reset(rst),").unwrap();
    for port in &used_ports {
        writeln!(out, "    .{port}({port}),").unwrap();
    }
    for st in 0..num_states {
        let comma = if st + 1 < num_states { "," } else { "" };
        writeln!(out, "    .s{st}_out({fsm_name}_s{st}_out){comma}").unwrap();
    }
    writeln!(out, "  );").unwrap();
}
