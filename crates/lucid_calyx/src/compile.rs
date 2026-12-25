use std::fmt;

use calyx_frontend as frontend;
use calyx_ir as ir;
use calyx_opt::pass_manager::PassManager;

use crate::primitives::workspace_with_primitives;
use crate::verilog::emit_verilog;

/// Target FPGA family used to select synthesizable arithmetic primitives
/// and (in Milestone 4) timing/delay models.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TargetFamily {
    #[default]
    Generic,
    /// Lattice iCE40 (Alchitry Cu / Cu V2): area-optimized multi-cycle shift-add multipliers.
    Ice40,
    /// Xilinx Artix-7 (Alchitry Au / Au+ / Au V2 / Pt V2): DSP48E1-friendly pipelined multipliers.
    Artix7,
}

/// Configuration for compiling Calyx components into SystemVerilog.
#[derive(Clone, Debug, Default)]
pub struct CompileOptions {
    pub target: TargetFamily,
    /// Optional target clock period in nanoseconds (populated from `.acf` clock
    /// constraints or `#[target_freq(...)]`, used by Milestone 4's timing-driven scheduler).
    pub clock_period_ns: Option<f64>,
    /// When true, runs Calyx's full `"all"` optimization + static-promotion pipeline.
    /// When false, runs `"no-opt"` (useful for debugging lowering passes).
    pub optimize: bool,
    /// When true (for example from `#[share(false)]`), disables Calyx's `cell-share` pass.
    pub disable_sharing: bool,
}

impl CompileOptions {
    pub fn for_target(target: TargetFamily) -> Self {
        Self {
            target,
            clock_period_ns: None,
            optimize: true,
            disable_sharing: false,
        }
    }
}

/// A single compiled SystemVerilog module produced from a Calyx component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledModule {
    pub name: String,
    pub sv: String,
}

/// Complete compilation output for a batch of Calyx components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledHls {
    /// Shared synthesizable primitive definitions (emitted once per compilation unit).
    pub primitives_sv: String,
    /// One compiled SystemVerilog module per Calyx component.
    pub modules: Vec<CompiledModule>,
}

impl CompiledHls {
    /// Concatenates the shared primitives and all compiled modules into one standalone
    /// SystemVerilog string (handy for simulation and synthesis benchmarks).
    pub fn combined_sv(&self) -> String {
        let mut out = String::new();
        out.push_str(&self.primitives_sv);
        for module in &self.modules {
            out.push('\n');
            out.push_str(&module.sv);
        }
        out
    }
}

#[derive(Debug)]
pub enum CompileError {
    Calyx(String),
    Emit(String),
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Calyx(msg) => write!(f, "Calyx compiler error: {msg}"),
            Self::Emit(msg) => write!(f, "HLS Verilog emit error: {msg}"),
        }
    }
}

impl std::error::Error for CompileError {}

/// Parses Calyx source (without requiring any `import` statements for Alchitry
/// primitives), runs Calyx optimization & lowering passes, and emits clean
/// synthesizable SystemVerilog.
pub fn compile_calyx_source(
    source: &str,
    options: &CompileOptions,
) -> Result<CompiledHls, CompileError> {
    let mut ws = workspace_with_primitives(options.target)
        .map_err(|err| CompileError::Calyx(format!("{err:?}")))?;
    let ns = frontend::NamespaceDef::construct_from_str(source)
        .map_err(|err| CompileError::Calyx(format!("{err:?}")))?;
    ws.components.extend(ns.components);

    let ctx = ir::from_ast::ast_to_ir(ws, ir::from_ast::AstConversionConfig::default())
        .map_err(|err| CompileError::Calyx(format!("{err:?}")))?;

    compile_context(ctx, options)
}

/// Runs Calyx optimization & lowering passes on an already-constructed
/// [`ir::Context`] and emits clean synthesizable SystemVerilog.
pub fn compile_context(
    mut ctx: ir::Context,
    options: &CompileOptions,
) -> Result<CompiledHls, CompileError> {
    ctx.bc = ir::BackendConf {
        synthesis_mode: true,
        enable_verification: false,
        flat_assign: true,
        emit_primitive_extmodules: false,
    };

    let pm =
        PassManager::default_passes().map_err(|err| CompileError::Calyx(format!("{err:?}")))?;
    let plan = if options.optimize {
        vec!["all".to_owned()]
    } else {
        vec!["no-opt".to_owned()]
    };
    let disabled: Vec<String> = if options.disable_sharing {
        vec!["cell-share".to_owned()]
    } else {
        Vec::new()
    };
    pm.execute_plan(&mut ctx, &plan, &disabled, &[], false)
        .map_err(|err| CompileError::Calyx(format!("{err:?}")))?;

    emit_verilog(&ctx, options.target)
}

/// Creates a fresh [`ir::Context`] preloaded with Alchitry's embedded primitive
/// signatures for `target`, ready for programmatic IR construction.
pub fn new_ir_context(target: TargetFamily) -> Result<ir::Context, CompileError> {
    let ws =
        workspace_with_primitives(target).map_err(|err| CompileError::Calyx(format!("{err:?}")))?;
    Ok(ir::Context {
        components: Vec::new(),
        lib: ws.lib,
        entrypoint: ir::Id::from("main"),
        bc: ir::BackendConf::default(),
        extra_opts: Vec::new(),
        metadata: None,
        source_info_table: None,
    })
}

/// Creates a new Calyx [`ir::Component`] with standard HLS control ports
/// (`clk`, `reset`, `go`, `done`) automatically appended to `user_ports`.
pub fn new_hls_component(name: &str, mut user_ports: Vec<ir::PortDef<u64>>) -> ir::Component {
    let mut clk_attrs = ir::Attributes::default();
    clk_attrs.insert(ir::BoolAttr::Clk, 1);
    let mut rst_attrs = ir::Attributes::default();
    rst_attrs.insert(ir::BoolAttr::Reset, 1);
    let mut go_attrs = ir::Attributes::default();
    go_attrs.insert(ir::NumAttr::Go, 1);
    let mut done_attrs = ir::Attributes::default();
    done_attrs.insert(ir::NumAttr::Done, 1);

    user_ports.push(ir::PortDef::new("clk", 1, ir::Direction::Input, clk_attrs));
    user_ports.push(ir::PortDef::new(
        "reset",
        1,
        ir::Direction::Input,
        rst_attrs,
    ));
    user_ports.push(ir::PortDef::new("go", 1, ir::Direction::Input, go_attrs));
    user_ports.push(ir::PortDef::new(
        "done",
        1,
        ir::Direction::Output,
        done_attrs,
    ));

    ir::Component::new(name, user_ports, false, false, None)
}
