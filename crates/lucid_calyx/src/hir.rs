//! Typed, monomorphized, fixed-width High-Level Synthesis IR (HIR) lowered from
//! elaborated Lucid `hls module` and `hls pipeline` definitions.
//!
//! All parameters are already resolved, `repeat` blocks unrolled, and `struct`s
//! flattened to packed bit-vectors before constructing [`HlsProgram`], allowing
//! `lucid_calyx` to compile cleanly into Calyx IR without depending on Salsa or
//! Lucid's AST.

/// Top-level compilation unit of one or more monomorphized HLS modules.
///
/// Modules must be ordered so callees appear before callers (bottom-up), or
/// [`crate::lower::compile_hls_program`] will topologically sort them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HlsProgram {
    pub modules: Vec<HlsModuleIr>,
}

/// Kind of HLS module controlling its synthesized RTL handshake wrapper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HlsModuleKind {
    /// Call-and-wait accelerator (`clk`, `rst`, `start`, `done`, `busy`).
    Module,
    /// Streaming pipeline (`clk`, `rst`, `in_valid`, `out_valid`, plus optional
    /// `in_ready` / `out_ready` when `backpressure` is true).
    Pipeline { backpressure: bool },
}

/// Fixed-width scalar numeric representation (extensible for Milestone 6 floats).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScalarTy {
    Int {
        width: u32,
        signed: bool,
    },
    Fixed {
        int_bits: u32,
        frac_bits: u32,
        signed: bool,
    },
}

impl ScalarTy {
    pub const fn uint(width: u32) -> Self {
        Self::Int {
            width,
            signed: false,
        }
    }

    pub const fn sint(width: u32) -> Self {
        Self::Int {
            width,
            signed: true,
        }
    }

    pub const fn fixed(int_bits: u32, frac_bits: u32, signed: bool) -> Self {
        Self::Fixed {
            int_bits,
            frac_bits,
            signed,
        }
    }

    pub const fn total_bits(self) -> u32 {
        match self {
            Self::Int { width, .. } => width,
            Self::Fixed {
                int_bits,
                frac_bits,
                ..
            } => int_bits.saturating_add(frac_bits),
        }
    }

    pub const fn is_signed(self) -> bool {
        match self {
            Self::Int { signed, .. } | Self::Fixed { signed, .. } => signed,
        }
    }

    pub const fn frac_bits(self) -> u32 {
        match self {
            Self::Int { .. } => 0,
            Self::Fixed { frac_bits, .. } => frac_bits,
        }
    }

    pub const fn int_bits(self) -> u32 {
        match self {
            Self::Int { width, .. } => width,
            Self::Fixed { int_bits, .. } => int_bits,
        }
    }

    pub const fn is_fixed(self) -> bool {
        matches!(self, Self::Fixed { .. })
    }
}

/// Port declaration on an HLS module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HlsPort {
    Input {
        name: String,
        ty: ScalarTy,
    },
    Output {
        name: String,
        ty: ScalarTy,
    },
    /// External synchronous 1-cycle BRAM interface expanded into
    /// `{name}_addr`, `{name}_rdata`, `{name}_wdata`, `{name}_we`, `{name}_ce`.
    Mem {
        name: String,
        entries: u64,
        addr_width: u32,
        elem_ty: ScalarTy,
    },
}

/// Local stateful variable (`var`) backed by a `std_reg(W)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HlsVar {
    pub name: String,
    pub ty: ScalarTy,
    pub init: Option<HlsExpr>,
}

/// Internal synchronous single-port block RAM (`mem`) backed by `seq_mem_d1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HlsMem {
    pub name: String,
    pub entries: u64,
    pub addr_width: u32,
    pub elem_ty: ScalarTy,
}

/// Sub-HLS module instance declared inside an HLS module body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HlsSubInstance {
    pub instance_name: String,
    /// Target monomorphized SV/Calyx module name of the callee.
    pub module_name: String,
    pub inputs: Vec<(String, ScalarTy)>,
    pub outputs: Vec<(String, ScalarTy)>,
}

/// Complete monomorphized HLS module ready for Calyx lowering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HlsModuleIr {
    /// Final monomorphized SystemVerilog module name.
    pub name: String,
    pub kind: HlsModuleKind,
    /// Optional `#[share(bool)]` override.
    pub share: Option<bool>,
    /// Optional `#[ii(N)]` / `#[pipeline(ii = N)]` target initiation interval.
    pub target_ii: Option<u32>,
    /// Optional `#[target_freq(...)]` target clock frequency in Hz.
    pub target_freq_hz: Option<u64>,
    /// Optional `#[clock_margin(...)]` safety margin in basis points (`0..10_000`).
    pub clock_margin_bps: Option<u32>,
    pub ports: Vec<HlsPort>,
    pub vars: Vec<HlsVar>,
    pub mems: Vec<HlsMem>,
    pub instances: Vec<HlsSubInstance>,
    pub body: Vec<HlsStmt>,
}

/// Assignment destination in HLS IR.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HlsLValue {
    /// Full write to a `var`, `sig` register, or `output` port backing register.
    Var { name: String, ty: ScalarTy },
    /// Static bit-slice or struct-field read-modify-write on a variable/output.
    VarSlice {
        name: String,
        var_width: u32,
        low: u32,
        high: u32,
        ty: ScalarTy,
    },
    /// Write to an internal `mem` (`is_port = false`) or external `mem` port (`is_port = true`).
    Mem {
        name: String,
        is_port: bool,
        addr_width: u32,
        elem_ty: ScalarTy,
        index: HlsExpr,
    },
}

/// Structured imperative statement in HLS IR.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HlsStmt {
    Assign {
        target: HlsLValue,
        value: HlsExpr,
    },
    Seq(Vec<HlsStmt>),
    Par(Vec<HlsStmt>),
    If {
        cond: HlsExpr,
        then_body: Vec<HlsStmt>,
        else_body: Vec<HlsStmt>,
    },
    While {
        cond: HlsExpr,
        body: Vec<HlsStmt>,
    },
    For {
        var: String,
        var_width: u32,
        start: HlsExpr,
        count: HlsExpr,
        step: HlsExpr,
        const_count: Option<u64>,
        /// True for `pipeline for (...)` loops targeting Phase-2 modulo pipelining.
        pipelined: bool,
        /// Optional `#[ii(N)]` / `#[pipeline(ii = N)]` loop attribute.
        target_ii: Option<u32>,
        body: Vec<HlsStmt>,
    },
    /// Statement-level sub-HLS invocation (optionally storing single return value).
    Call {
        instance: String,
        args: Vec<(String, HlsExpr)>,
        dst: Option<(HlsLValue, String, ScalarTy)>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HlsUnaryOp {
    Not,
    BitNot,
    Neg,
    ReduceAnd,
    ReduceOr,
    ReduceXor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HlsBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Shl,
    Shr,
    Sar,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Neq,
    Lt,
    Le,
    Gt,
    Ge,
    LogAnd,
    LogOr,
}

/// Typed HLS expression tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HlsExpr {
    Const {
        value: u128,
        ty: ScalarTy,
    },
    Var {
        name: String,
        ty: ScalarTy,
    },
    MemRead {
        name: String,
        is_port: bool,
        addr_width: u32,
        elem_ty: ScalarTy,
        index: Box<HlsExpr>,
    },
    Slice {
        expr: Box<HlsExpr>,
        low: u32,
        high: u32,
        ty: ScalarTy,
    },
    DynSlice {
        expr: Box<HlsExpr>,
        offset: Box<HlsExpr>,
        width: u32,
        ty: ScalarTy,
    },
    Concat {
        parts: Vec<HlsExpr>,
        ty: ScalarTy,
    },
    Cast {
        expr: Box<HlsExpr>,
        ty: ScalarTy,
    },
    Unary {
        op: HlsUnaryOp,
        expr: Box<HlsExpr>,
        ty: ScalarTy,
    },
    Binary {
        op: HlsBinOp,
        lhs: Box<HlsExpr>,
        rhs: Box<HlsExpr>,
        ty: ScalarTy,
    },
    Ternary {
        cond: Box<HlsExpr>,
        tru: Box<HlsExpr>,
        fal: Box<HlsExpr>,
        ty: ScalarTy,
    },
    Call {
        instance: String,
        args: Vec<(String, HlsExpr)>,
        output_port: String,
        ty: ScalarTy,
    },
}

impl HlsExpr {
    pub fn ty(&self) -> ScalarTy {
        match self {
            Self::Const { ty, .. }
            | Self::Var { ty, .. }
            | Self::Slice { ty, .. }
            | Self::DynSlice { ty, .. }
            | Self::Concat { ty, .. }
            | Self::Cast { ty, .. }
            | Self::Unary { ty, .. }
            | Self::Binary { ty, .. }
            | Self::Ternary { ty, .. }
            | Self::Call { ty, .. } => *ty,
            Self::MemRead { elem_ty, .. } => *elem_ty,
        }
    }
}
