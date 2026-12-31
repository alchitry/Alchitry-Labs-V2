use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::{Diagnostic, Origin, Severity};
use lucid_analysis::{
    Direction, HlsPortKind, HlsScalarType, ModuleKind, ModuleRef, ModuleTypes, ParamEnv,
    default_env_with_sim, module_interface_with_sim, module_signature_with_sim,
    value::{Bit, StructType, Value, Width},
};
use lucid_calyx::hir::{
    FloatFormat, HlsBinOp, HlsExpr, HlsLValue, HlsMem, HlsModuleIr, HlsModuleKind, HlsPort,
    HlsStmt, HlsSubInstance, HlsUnaryOp, HlsVar, ScalarTy,
};
use lucid_syntax::{SyntaxKind, ast};
use num_bigint::BigInt;
use num_traits::ToPrimitive;
use text_size::TextRange;

use crate::{
    monomorphize::Specialization,
    names::{legal_name, module_name},
};

use super::{ProjectContext, UNSUPPORTED, types::type_bit_count};

/// Lowers an elaborated, monomorphized Lucid `hls module` or `hls pipeline`
/// into a typed fixed-width [`HlsModuleIr`] ready for `lucid_calyx`.
pub(super) fn lower_hls_specialization<'a>(
    ctx: &ProjectContext<'a>,
    spec: &Specialization<'a>,
    hls_module: &ast::HlsModule,
    facts: &'a ModuleTypes,
) -> (Option<HlsModuleIr>, Vec<Diagnostic>) {
    let mut lowerer = HlsLowerer::new(ctx, spec, hls_module, facts);
    let ir = lowerer.lower();
    (ir, lowerer.diagnostics)
}

#[derive(Clone, Debug)]
struct VarBinding {
    hir_name: String,
    ty: ScalarTy,
    width: Width,
    signed: bool,
    leaf_ty: Option<ScalarTy>,
}

#[derive(Clone, Debug)]
struct MemBinding {
    hir_name: String,
    is_port: bool,
    addr_width: u32,
    elem_ty: ScalarTy,
    elem_width: Width,
    elem_leaf_ty: Option<ScalarTy>,
}

#[derive(Clone, Debug)]
struct SubInstanceBinding {
    inputs: Vec<(String, ScalarTy)>,
    outputs: Vec<(String, ScalarTy)>,
}

struct HlsLowerer<'ctx, 'a> {
    ctx: &'ctx ProjectContext<'a>,
    spec: &'ctx Specialization<'a>,
    hls_module: &'ctx ast::HlsModule,
    facts: &'a ModuleTypes,
    file_id: alchitry_diagnostics::FileId,
    struct_layouts: HashMap<u32, StructType>,
    structs_by_name: HashMap<String, StructType>,
    ports: Vec<HlsPort>,
    vars: Vec<HlsVar>,
    mems: Vec<HlsMem>,
    instances: Vec<HlsSubInstance>,
    /// Lexical stack of variable / port bindings (Lucid name -> binding).
    scopes: Vec<HashMap<String, VarBinding>>,
    /// Lexical stack of unrolled `repeat` index values.
    repeat_vars: Vec<HashMap<String, i128>>,
    /// Memory bindings (ports and local `mem`s).
    mem_map: HashMap<String, MemBinding>,
    /// Sub-HLS instance signatures keyed by Lucid instance name.
    instance_map: HashMap<String, SubInstanceBinding>,
    /// Local `const` fixed-point types (Lucid name -> ScalarTy::Fixed).
    const_fixed_types: HashMap<String, ScalarTy>,
    /// All allocated HIR variable / port names to guarantee uniqueness.
    used_var_names: HashSet<String>,
    /// All allocated HIR memory names to guarantee uniqueness.
    used_mem_names: HashSet<String>,
    temp_counter: usize,
    diagnostics: Vec<Diagnostic>,
}

impl<'ctx, 'a> HlsLowerer<'ctx, 'a> {
    fn new(
        ctx: &'ctx ProjectContext<'a>,
        spec: &'ctx Specialization<'a>,
        hls_module: &'ctx ast::HlsModule,
        facts: &'a ModuleTypes,
    ) -> Self {
        let mut struct_layouts = ctx.struct_layouts.clone();
        for s in &facts.structs {
            struct_layouts.insert(s.id, s.clone());
        }
        let mut structs_by_name = HashMap::new();
        for s in struct_layouts.values() {
            structs_by_name.insert(s.name.clone(), s.clone());
        }
        let file_id = spec.module_id.file(ctx.db).id(ctx.db);
        Self {
            ctx,
            spec,
            hls_module,
            facts,
            file_id,
            struct_layouts,
            structs_by_name,
            ports: Vec::new(),
            vars: Vec::new(),
            mems: Vec::new(),
            instances: Vec::new(),
            scopes: vec![HashMap::new()],
            repeat_vars: Vec::new(),
            mem_map: HashMap::new(),
            instance_map: HashMap::new(),
            const_fixed_types: HashMap::new(),
            used_var_names: HashSet::new(),
            used_mem_names: HashSet::new(),
            temp_counter: 0,
            diagnostics: Vec::new(),
        }
    }

    fn unsupported(&mut self, range: TextRange, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic {
            origin: Origin::Translator,
            severity: Severity::Error,
            code: UNSUPPORTED,
            file: self.file_id,
            range,
            message: message.into(),
            labels: Vec::new(),
            notes: Vec::new(),
        });
    }

    fn lower(&mut self) -> Option<HlsModuleIr> {
        let sig = module_signature_with_sim(
            self.ctx.db,
            self.ctx.project,
            self.spec.module_id,
            self.ctx.options.simulation,
        );
        let kind = match sig.kind {
            ModuleKind::HlsModule => HlsModuleKind::Module,
            ModuleKind::HlsPipeline => HlsModuleKind::Pipeline {
                backpressure: sig.hls_attrs.backpressure,
            },
            ModuleKind::Rtl => return None,
        };

        self.lower_ports();

        let mut body = Vec::new();
        if let Some(hls_body) = self.hls_module.body() {
            for stat in hls_body.stats() {
                self.lower_stat(&stat, &mut body);
            }
        }

        if self
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error)
        {
            return None;
        }

        Some(HlsModuleIr {
            name: self.spec.sv_name.clone(),
            kind,
            share: sig.hls_attrs.share,
            target_ii: sig.hls_attrs.target_ii,
            target_freq_hz: sig.hls_attrs.target_freq_hz,
            clock_margin_bps: sig.hls_attrs.clock_margin_bps,
            ports: std::mem::take(&mut self.ports),
            vars: std::mem::take(&mut self.vars),
            mems: std::mem::take(&mut self.mems),
            instances: std::mem::take(&mut self.instances),
            body,
        })
    }

    fn lower_ports(&mut self) {
        let Some(port_list) = self.hls_module.port_list() else {
            return;
        };
        for port in port_list.ports() {
            let Some(name_node) = port.name() else {
                continue;
            };
            let lucid_name = name_node.text();
            let signed = port.is_signed() || port.float_type().is_some();

            if port.is_mem() {
                let (entries, addr_width, elem_ty, elem_width, elem_leaf_ty) = self
                    .resolve_mem_shape(
                        &lucid_name,
                        port.fixed_type(),
                        port.float_type(),
                        port.width(),
                        signed,
                        port.syntax().text_range(),
                    );
                let hir_name = lucid_name.clone();
                self.used_mem_names.insert(hir_name.clone());
                self.ports.push(HlsPort::Mem {
                    name: hir_name.clone(),
                    entries,
                    addr_width,
                    elem_ty,
                });
                self.mem_map.insert(
                    lucid_name,
                    MemBinding {
                        hir_name,
                        is_port: true,
                        addr_width,
                        elem_ty,
                        elem_width,
                        elem_leaf_ty,
                    },
                );
                continue;
            }

            let sv_port = legal_name(lucid_name.clone());
            let (ty, width, leaf_ty) = self.resolve_decl_type(
                &lucid_name,
                name_node.syntax().text_range(),
                port.fixed_type(),
                port.float_type(),
                port.width(),
                signed,
            );
            self.used_var_names.insert(sv_port.clone());
            let dir = match port.direction().and_then(|d| d.token()) {
                Some(tok) if tok.kind() == SyntaxKind::OUTPUT_KW => Direction::Output,
                Some(tok) if tok.kind() == SyntaxKind::INOUT_KW => Direction::InOut,
                _ => Direction::Input,
            };
            match dir {
                Direction::Input => {
                    self.ports.push(HlsPort::Input {
                        name: sv_port.clone(),
                        ty,
                    });
                }
                Direction::Output => {
                    self.ports.push(HlsPort::Output {
                        name: sv_port.clone(),
                        ty,
                    });
                }
                Direction::InOut => {
                    self.unsupported(
                        port.syntax().text_range(),
                        format!("`inout` port '{lucid_name}' is not supported in HLS modules"),
                    );
                    continue;
                }
            }
            self.bind_var(
                lucid_name,
                VarBinding {
                    hir_name: sv_port,
                    ty,
                    width,
                    signed,
                    leaf_ty,
                },
            );
        }
    }

    fn bind_var(&mut self, lucid_name: String, binding: VarBinding) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(lucid_name, binding);
        }
    }

    fn lookup_var(&self, name: &str) -> Option<&VarBinding> {
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.get(name) {
                return Some(b);
            }
        }
        None
    }

    fn lookup_repeat_var(&self, name: &str) -> Option<i128> {
        for scope in self.repeat_vars.iter().rev() {
            if let Some(&v) = scope.get(name) {
                return Some(v);
            }
        }
        None
    }

    fn alloc_var_name(&mut self, preferred: &str) -> String {
        let candidate = legal_name(preferred.to_owned());
        if self.used_var_names.insert(candidate.clone()) {
            return candidate;
        }
        loop {
            let id = self.temp_counter;
            self.temp_counter += 1;
            let name = format!("{candidate}_s{id}");
            if self.used_var_names.insert(name.clone()) {
                return name;
            }
        }
    }

    fn alloc_temp_var(&mut self, prefix: &str, ty: ScalarTy) -> String {
        loop {
            let id = self.temp_counter;
            self.temp_counter += 1;
            let name = format!("_{prefix}_{id}");
            if self.used_var_names.insert(name.clone()) {
                self.vars.push(HlsVar {
                    name: name.clone(),
                    ty,
                    init: None,
                });
                return name;
            }
        }
    }

    fn alloc_mem_name(&mut self, preferred: &str) -> String {
        let candidate = legal_name(preferred.to_owned());
        if self.used_mem_names.insert(candidate.clone()) {
            return candidate;
        }
        loop {
            let id = self.temp_counter;
            self.temp_counter += 1;
            let name = format!("{candidate}_m{id}");
            if self.used_mem_names.insert(name.clone()) {
                return name;
            }
        }
    }

    fn expr_info(&self, expr: &ast::Expr) -> Option<&lucid_analysis::value::ExprInfo> {
        let range = expr.syntax().text_range();
        let start = u32::from(range.start());
        let end = u32::from(range.end());
        self.facts
            .expressions
            .binary_search_by_key(&(start, end), |e| (e.start, e.end))
            .ok()
            .map(|idx| &self.facts.expressions[idx].info)
    }

    fn decl_width(&self, name: &str, range: TextRange) -> Option<Width> {
        let start = u32::from(range.start());
        let end = u32::from(range.end());
        self.facts
            .declarations
            .iter()
            .find(|d| d.name == name && d.start == start && d.end == end)
            .or_else(|| self.facts.declarations.iter().find(|d| d.name == name))
            .map(|d| d.width.clone())
    }

    fn resolve_fixed_ty(&self, fixed: &ast::FixedType, signed: bool) -> Option<(ScalarTy, u32)> {
        let int_bits = fixed
            .int_bits()
            .and_then(|e| self.eval_const_i128(&e))
            .and_then(|v| u32::try_from(v).ok())?;
        let frac_bits = fixed
            .frac_bits()
            .and_then(|e| self.eval_const_i128(&e))
            .and_then(|v| u32::try_from(v).ok())?;
        let total = int_bits.checked_add(frac_bits)?;
        if total == 0 {
            return None;
        }
        Some((ScalarTy::fixed(int_bits, frac_bits, signed), total))
    }

    fn resolve_decl_type(
        &mut self,
        name: &str,
        name_range: TextRange,
        fixed: Option<ast::FixedType>,
        float: Option<ast::FloatType>,
        width_ast: Option<ast::SignalWidth>,
        signed: bool,
    ) -> (ScalarTy, Width, Option<ScalarTy>) {
        if let Some(ft) = float
            && let Some(kind) = ft.kind()
        {
            let fmt = float_format_from_ast(kind);
            let leaf = ScalarTy::Float(fmt);
            let total = fmt.total_bits();
            let mut full_width = Width::Bits(total);
            if let Some(w) = width_ast {
                let dims: Vec<u32> = w
                    .array_sizes()
                    .filter_map(|s| s.expr())
                    .filter_map(|e| self.eval_const_i128(&e).and_then(|v| u32::try_from(v).ok()))
                    .collect();
                for d in dims.iter().rev() {
                    full_width = Width::Array(*d, Box::new(full_width));
                }
            }
            let bits = type_bit_count(&full_width, &self.struct_layouts).unwrap_or(total);
            let scalar = if matches!(full_width, Width::Bits(_)) {
                leaf
            } else {
                ScalarTy::Int {
                    width: bits.max(1),
                    signed: false,
                }
            };
            return (scalar, full_width, Some(leaf));
        }

        if let Some(ft) = fixed
            && let Some((ty, total)) = self.resolve_fixed_ty(&ft, signed)
        {
            let mut full_width = Width::Bits(total);
            if let Some(w) = width_ast {
                let dims: Vec<u32> = w
                    .array_sizes()
                    .filter_map(|s| s.expr())
                    .filter_map(|e| self.eval_const_i128(&e).and_then(|v| u32::try_from(v).ok()))
                    .collect();
                for d in dims.iter().rev() {
                    full_width = Width::Array(*d, Box::new(full_width));
                }
            }
            let bits = type_bit_count(&full_width, &self.struct_layouts).unwrap_or(total);
            let scalar = if matches!(full_width, Width::Bits(_)) {
                ty
            } else {
                ScalarTy::Int {
                    width: bits.max(1),
                    signed: false,
                }
            };
            return (scalar, full_width, Some(ty));
        }

        let width = self
            .decl_width(name, name_range)
            .filter(|w| !w.is_unknown())
            .or_else(|| self.resolve_ast_width(width_ast.as_ref()))
            .unwrap_or(Width::Bits(1));
        let bits = type_bit_count(&width, &self.struct_layouts)
            .unwrap_or(1)
            .max(1);
        let ty = ScalarTy::Int {
            width: bits,
            signed: signed && matches!(width, Width::Bits(_)),
        };
        (ty, width, None)
    }

    fn resolve_ast_width(&self, width_ast: Option<&ast::SignalWidth>) -> Option<Width> {
        let Some(w) = width_ast else {
            return Some(Width::Bits(1));
        };
        let mut base = if let Some(st) = w.struct_type() {
            let names: Vec<String> = st.names().map(|n| n.text()).collect();
            let struct_ty = self.resolve_struct_by_path(&names)?;
            Width::Struct(struct_ty.id)
        } else {
            Width::Bits(1)
        };
        let dims: Vec<u32> = w
            .array_sizes()
            .filter_map(|s| s.expr())
            .filter_map(|e| self.eval_const_i128(&e).and_then(|v| u32::try_from(v).ok()))
            .collect();
        if dims.is_empty() {
            return Some(base);
        }
        let mut iter = dims.into_iter().rev();
        if matches!(base, Width::Bits(1))
            && w.struct_type().is_none()
            && let Some(innermost) = iter.next()
        {
            base = Width::Bits(innermost);
        }
        for d in iter {
            base = Width::Array(d, Box::new(base));
        }
        Some(base)
    }

    fn resolve_mem_shape(
        &mut self,
        name: &str,
        fixed: Option<ast::FixedType>,
        float: Option<ast::FloatType>,
        width_ast: Option<ast::SignalWidth>,
        signed: bool,
        range: TextRange,
    ) -> (u64, u32, ScalarTy, Width, Option<ScalarTy>) {
        let dims: Vec<u32> = width_ast
            .as_ref()
            .map(|w| {
                w.array_sizes()
                    .filter_map(|s| s.expr())
                    .filter_map(|e| self.eval_const_i128(&e).and_then(|v| u32::try_from(v).ok()))
                    .collect()
            })
            .unwrap_or_default();

        let entries = dims.first().copied().map(u64::from).unwrap_or(1).max(1);
        let addr_width = if entries <= 1 {
            1
        } else {
            (entries - 1).ilog2() + 1
        };

        if let Some(ft) = float
            && let Some(kind) = ft.kind()
        {
            let fmt = float_format_from_ast(kind);
            let leaf = ScalarTy::Float(fmt);
            let total = fmt.total_bits();
            let mut elem_width = Width::Bits(total);
            for d in dims.iter().skip(1).rev() {
                elem_width = Width::Array(*d, Box::new(elem_width));
            }
            let elem_ty = if dims.len() <= 1 {
                leaf
            } else {
                let bits = type_bit_count(&elem_width, &self.struct_layouts).unwrap_or(total);
                ScalarTy::uint(bits.max(1))
            };
            return (entries, addr_width, elem_ty, elem_width, Some(leaf));
        }

        if let Some(ft) = fixed
            && let Some((ty, total)) = self.resolve_fixed_ty(&ft, signed)
        {
            let mut elem_width = Width::Bits(total);
            for d in dims.iter().skip(1).rev() {
                elem_width = Width::Array(*d, Box::new(elem_width));
            }
            let elem_ty = if dims.len() <= 1 {
                ty
            } else {
                let bits = type_bit_count(&elem_width, &self.struct_layouts).unwrap_or(total);
                ScalarTy::uint(bits.max(1))
            };
            return (entries, addr_width, elem_ty, elem_width, Some(ty));
        }

        if let Some(st) = width_ast.as_ref().and_then(|w| w.struct_type()) {
            let names: Vec<String> = st.names().map(|n| n.text()).collect();
            if let Some(struct_ty) = self.resolve_struct_by_path(&names) {
                let mut elem_width = Width::Struct(struct_ty.id);
                for d in dims.iter().skip(1).rev() {
                    elem_width = Width::Array(*d, Box::new(elem_width));
                }
                let bits = type_bit_count(&elem_width, &self.struct_layouts)
                    .unwrap_or(1)
                    .max(1);
                return (entries, addr_width, ScalarTy::uint(bits), elem_width, None);
            }
        }

        if dims.len() >= 2 {
            let mut elem_width = Width::Bits(*dims.last().unwrap());
            for d in dims[1..dims.len() - 1].iter().rev() {
                elem_width = Width::Array(*d, Box::new(elem_width));
            }
            let bits = type_bit_count(&elem_width, &self.struct_layouts)
                .unwrap_or(1)
                .max(1);
            let elem_ty = ScalarTy::Int {
                width: bits,
                signed: signed && dims.len() == 2,
            };
            (entries, addr_width, elem_ty, elem_width, None)
        } else {
            self.unsupported(range, format!("Memory '{name}' has unresolved dimensions"));
            (entries, addr_width, ScalarTy::uint(1), Width::Bits(1), None)
        }
    }

    fn resolve_struct_by_path(&self, names: &[String]) -> Option<StructType> {
        let key = match names {
            [single] => single.clone(),
            [ns, name] => format!("{ns}.{name}"),
            _ => names.join("."),
        };
        if let Some(st) = self.structs_by_name.get(&key) {
            return Some(st.clone());
        }
        if let Some(last) = names.last()
            && let Some(st) = self.structs_by_name.get(last)
        {
            return Some(st.clone());
        }
        None
    }

    fn struct_member_slice(
        &self,
        struct_id: u32,
        member_name: &str,
    ) -> Option<(u32, u32, Width, bool, Option<ScalarTy>)> {
        let st = self.struct_layouts.get(&struct_id)?;
        let mut lsb = 0u32;
        for member in st.members.iter().rev() {
            let w = type_bit_count(&member.width, &self.struct_layouts)?;
            if member.name == member_name {
                if w == 0 {
                    return None;
                }
                return Some((
                    lsb,
                    lsb + w - 1,
                    member.width.clone(),
                    member.signed,
                    member.scalar.and_then(hls_scalar_to_hir),
                ));
            }
            lsb = lsb.checked_add(w)?;
        }
        None
    }

    fn lower_stat(&mut self, stat: &ast::HlsStat, out: &mut Vec<HlsStmt>) {
        match stat {
            ast::HlsStat::Const(const_dec) => {
                if let (Some(name_node), Some(val_expr)) = (const_dec.name(), const_dec.value())
                    && let Some(fixed_ty) = self.infer_fixed_point_call_ty(&val_expr)
                {
                    self.const_fixed_types.insert(name_node.text(), fixed_ty);
                }
            }
            ast::HlsStat::Enum(_) | ast::HlsStat::Struct(_) => {}
            ast::HlsStat::Var(var_dec) => {
                self.lower_var_or_sig(
                    var_dec.name(),
                    var_dec.fixed_type(),
                    var_dec.float_type(),
                    var_dec.width(),
                    var_dec.is_signed() || var_dec.float_type().is_some(),
                    var_dec.init(),
                    out,
                );
            }
            ast::HlsStat::Sig(sig_dec) => {
                self.lower_var_or_sig(
                    sig_dec.name(),
                    sig_dec.fixed_type(),
                    sig_dec.float_type(),
                    sig_dec.width(),
                    sig_dec.is_signed() || sig_dec.float_type().is_some(),
                    sig_dec.init(),
                    out,
                );
            }
            ast::HlsStat::Mem(mem_dec) => {
                self.lower_mem_dec(mem_dec, out);
            }
            ast::HlsStat::ModuleInst(inst) => {
                self.lower_sub_instance(inst);
            }
            ast::HlsStat::Assign(assign) => {
                self.lower_assign(assign, out);
            }
            ast::HlsStat::Call(call_stat) => {
                if let Some(call) = call_stat.call() {
                    self.lower_call_stmt(&call, None, out);
                }
            }
            ast::HlsStat::Function(_) => {
                // `$assert` / `$print` are simulation-only no-ops in HLS synthesis.
            }
            ast::HlsStat::If(if_stat) => {
                self.lower_if(if_stat, out);
            }
            ast::HlsStat::Case(case_stat) => {
                self.lower_case(case_stat, out);
            }
            ast::HlsStat::While(while_stat) => {
                self.lower_while(while_stat, out);
            }
            ast::HlsStat::For(for_stat) => {
                self.lower_for(for_stat, out);
            }
            ast::HlsStat::Repeat(repeat_stat) => {
                self.lower_repeat(repeat_stat, out);
            }
            ast::HlsStat::Par(par_stat) => {
                self.lower_par(par_stat, out);
            }
            ast::HlsStat::Block(block) => {
                let mut inner = Vec::new();
                self.lower_block_into(block, &mut inner);
                if !inner.is_empty() {
                    out.push(HlsStmt::Seq(inner));
                }
            }
        }
    }

    fn lower_block_into(&mut self, block: &ast::Block, out: &mut Vec<HlsStmt>) {
        self.scopes.push(HashMap::new());
        for stat in block.hls_statements() {
            self.lower_stat(&stat, out);
        }
        self.scopes.pop();
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_var_or_sig(
        &mut self,
        name_opt: Option<ast::Name>,
        fixed: Option<ast::FixedType>,
        float: Option<ast::FloatType>,
        width_ast: Option<ast::SignalWidth>,
        signed: bool,
        init: Option<ast::Expr>,
        out: &mut Vec<HlsStmt>,
    ) {
        let Some(name_node) = name_opt else {
            return;
        };
        let lucid_name = name_node.text();
        let (ty, width, leaf_ty) = self.resolve_decl_type(
            &lucid_name,
            name_node.syntax().text_range(),
            fixed,
            float,
            width_ast,
            signed,
        );
        let hir_name = self.alloc_var_name(&lucid_name);
        self.vars.push(HlsVar {
            name: hir_name.clone(),
            ty,
            init: None,
        });
        // Lower initializer BEFORE binding the new variable name so `var x = x + 1`
        // (shadowing an outer variable) evaluates against the outer scope, while
        // still assigning to the newly declared variable in exact source order.
        let init_expr = init
            .as_ref()
            .and_then(|expr| self.lower_expr_for_width(expr, &width, leaf_ty, Some(ty)));
        self.bind_var(
            lucid_name,
            VarBinding {
                hir_name: hir_name.clone(),
                ty,
                width,
                signed,
                leaf_ty,
            },
        );
        if let Some(value) = init_expr {
            out.push(HlsStmt::Assign {
                target: HlsLValue::Var { name: hir_name, ty },
                value,
            });
        }
    }

    fn lower_mem_dec(&mut self, mem_dec: &ast::MemDec, out: &mut Vec<HlsStmt>) {
        let Some(name_node) = mem_dec.name() else {
            return;
        };
        let lucid_name = name_node.text();
        let signed = mem_dec.is_signed() || mem_dec.float_type().is_some();
        let (entries, addr_width, elem_ty, elem_width, elem_leaf_ty) = self.resolve_mem_shape(
            &lucid_name,
            mem_dec.fixed_type(),
            mem_dec.float_type(),
            mem_dec.width(),
            signed,
            mem_dec.syntax().text_range(),
        );
        let hir_name = self.alloc_mem_name(&lucid_name);
        self.mems.push(HlsMem {
            name: hir_name.clone(),
            entries,
            addr_width,
            elem_ty,
        });
        self.mem_map.insert(
            lucid_name,
            MemBinding {
                hir_name: hir_name.clone(),
                is_port: false,
                addr_width,
                elem_ty,
                elem_width: elem_width.clone(),
                elem_leaf_ty,
            },
        );

        if let Some(init_expr) = mem_dec.init() {
            if let ast::Expr::Array(arr) = &init_expr {
                // Lucid `{e_hi, ..., e_0}` places the last element at index 0.
                let elems: Vec<_> = arr.elements().collect();
                for (idx, elem) in elems.iter().rev().enumerate() {
                    if let Some(val) =
                        self.lower_expr_for_width(elem, &elem_width, elem_leaf_ty, Some(elem_ty))
                    {
                        out.push(HlsStmt::Assign {
                            target: HlsLValue::Mem {
                                name: hir_name.clone(),
                                is_port: false,
                                addr_width,
                                elem_ty,
                                index: HlsExpr::Const {
                                    value: idx as u128,
                                    ty: ScalarTy::uint(addr_width),
                                },
                            },
                            value: val,
                        });
                    }
                }
            } else if let Some(info) = self.expr_info(&init_expr)
                && info.constness.is_known()
                && let Value::Array(vals) = &info.value
            {
                for (idx, val) in vals.iter().enumerate() {
                    if let Some((bits, w, s)) = self.flatten_const_value(val) {
                        out.push(HlsStmt::Assign {
                            target: HlsLValue::Mem {
                                name: hir_name.clone(),
                                is_port: false,
                                addr_width,
                                elem_ty,
                                index: HlsExpr::Const {
                                    value: idx as u128,
                                    ty: ScalarTy::uint(addr_width),
                                },
                            },
                            value: HlsExpr::Const {
                                value: bits,
                                ty: if elem_ty.is_fixed() {
                                    elem_ty
                                } else {
                                    ScalarTy::Int {
                                        width: w.max(1),
                                        signed: s,
                                    }
                                },
                            },
                        });
                    }
                }
            }
        }
    }

    fn lower_sub_instance(&mut self, inst: &ast::ModuleInst) {
        let Some(mod_name_node) = inst.module_name() else {
            return;
        };
        let Some(inst_name_node) = inst.name() else {
            return;
        };
        let callee_lucid = mod_name_node.text();
        let instance_name = inst_name_node.text();

        let syntax_start = u32::from(inst.syntax().text_range().start());
        let name_start = u32::from(inst_name_node.syntax().text_range().start());
        let child_sv_name = self
            .spec
            .child_specs
            .get(&(syntax_start, 0))
            .or_else(|| self.spec.child_specs.get(&(name_start, 0)))
            .cloned()
            .unwrap_or_else(|| module_name(&callee_lucid));

        let Some((_, module_ref)) = self
            .ctx
            .modules
            .iter()
            .find(|(name, _)| name == &callee_lucid)
        else {
            self.unsupported(
                inst.syntax().text_range(),
                format!("Unknown sub-HLS module '{callee_lucid}'"),
            );
            return;
        };
        let ModuleRef::Lucid(child_id) = *module_ref else {
            self.unsupported(
                inst.syntax().text_range(),
                format!("External module '{callee_lucid}' cannot be instantiated inside HLS"),
            );
            return;
        };

        let child_env: ParamEnv<'a> = self
            .spec
            .child_envs
            .get(&(syntax_start, 0))
            .or_else(|| self.spec.child_envs.get(&(name_start, 0)))
            .copied()
            .unwrap_or_else(|| {
                *default_env_with_sim(
                    self.ctx.db,
                    self.ctx.project,
                    child_id,
                    self.ctx.options.simulation,
                )
            });
        let child_sig = module_signature_with_sim(
            self.ctx.db,
            self.ctx.project,
            child_id,
            self.ctx.options.simulation,
        );
        let child_iface = module_interface_with_sim(
            self.ctx.db,
            self.ctx.project,
            *module_ref,
            child_env,
            self.ctx.options.simulation,
        );

        let mut inputs = Vec::new();
        let mut outputs = Vec::new();
        for port in &child_sig.ports {
            if port.hls_kind == HlsPortKind::Mem {
                self.unsupported(
                    inst.syntax().text_range(),
                    format!(
                        "Sub-HLS module '{callee_lucid}' with `mem` port '{}' is not yet supported in Phase 1 calls",
                        port.name
                    ),
                );
                return;
            }
            let resolved_width = child_iface
                .ports
                .iter()
                .find(|p| p.name == port.name)
                .map(|p| p.width.clone())
                .unwrap_or(Width::Bits(1));
            let bits = type_bit_count(&resolved_width, &self.struct_layouts)
                .unwrap_or(1)
                .max(1);
            let ty = if matches!(resolved_width, Width::Bits(_))
                && let Some((exp_b, mant_b)) = port.width.float
                && let Some(fmt) = FloatFormat::from_exp_mant(exp_b, mant_b)
            {
                ScalarTy::Float(fmt)
            } else if matches!(resolved_width, Width::Bits(_))
                && let Some(fixed_expr) = &port.width.fixed
            {
                let int_b = self
                    .eval_param_expr_str(&fixed_expr.int_bits, child_env)
                    .unwrap_or(0);
                let frac_b = self
                    .eval_param_expr_str(&fixed_expr.frac_bits, child_env)
                    .unwrap_or(0);
                if int_b + frac_b > 0 {
                    ScalarTy::fixed(int_b, frac_b, port.signed)
                } else {
                    ScalarTy::Int {
                        width: bits,
                        signed: port.signed,
                    }
                }
            } else {
                ScalarTy::Int {
                    width: bits,
                    signed: port.signed && matches!(resolved_width, Width::Bits(_)),
                }
            };
            let sv_port = legal_name(port.name.clone());
            match port.direction {
                Direction::Input => inputs.push((sv_port, ty)),
                Direction::Output => outputs.push((sv_port, ty)),
                Direction::InOut => {}
            }
        }

        self.instances.push(HlsSubInstance {
            instance_name: instance_name.clone(),
            module_name: child_sv_name,
            inputs: inputs.clone(),
            outputs: outputs.clone(),
        });
        self.instance_map
            .insert(instance_name, SubInstanceBinding { inputs, outputs });
    }

    fn eval_param_expr_str(&self, raw: &str, env: ParamEnv<'a>) -> Option<u32> {
        let trimmed = raw.trim();
        if let Ok(v) = trimmed.parse::<u32>() {
            return Some(v);
        }
        for (name, info) in env.values(self.ctx.db) {
            if name == trimmed
                && info.constness.is_known()
                && let Some(v) = info.value.integer().and_then(|i| i.to_u32())
            {
                return Some(v);
            }
        }
        None
    }

    fn lower_assign(&mut self, assign: &ast::AssignStat, out: &mut Vec<HlsStmt>) {
        let (Some(target_sig), Some(val_expr)) = (assign.target(), assign.value()) else {
            return;
        };
        let Some((target, target_width, target_leaf_ty)) = self.lower_lvalue_typed(&target_sig)
        else {
            return;
        };

        // Direct `dst = sub_inst(args...)` lowers straight to `HlsStmt::Call`
        // without allocating an intermediate temporary register.
        if let ast::Expr::Call(call) = &val_expr
            && !matches!(target, HlsLValue::Mem { .. })
        {
            self.lower_call_stmt(call, Some(target), out);
            return;
        }

        let target_ty = match &target {
            HlsLValue::Var { ty, .. } | HlsLValue::VarSlice { ty, .. } => Some(*ty),
            HlsLValue::Mem { elem_ty, .. } => Some(*elem_ty),
        };
        let Some(value) =
            self.lower_expr_for_width(&val_expr, &target_width, target_leaf_ty, target_ty)
        else {
            return;
        };
        out.push(HlsStmt::Assign { target, value });
    }

    fn lower_call_stmt(
        &mut self,
        call: &ast::CallExpr,
        dst: Option<HlsLValue>,
        out: &mut Vec<HlsStmt>,
    ) {
        let Some(name_node) = call.name() else {
            return;
        };
        let inst_name = name_node.text();
        let Some(binding) = self.instance_map.get(&inst_name).cloned() else {
            self.unsupported(
                call.syntax().text_range(),
                format!("Unknown HLS instance '{inst_name}'"),
            );
            return;
        };
        let mut args = Vec::with_capacity(binding.inputs.len());
        for (arg_expr, (port_name, port_ty)) in call.args().zip(&binding.inputs) {
            let Some(expr) = self.lower_expr_for_ty(&arg_expr, Some(*port_ty)) else {
                return;
            };
            args.push((port_name.clone(), expr));
        }
        let dst_spec = match dst {
            Some(lval) => {
                let Some((out_port, out_ty)) = binding.outputs.first() else {
                    self.unsupported(
                        call.syntax().text_range(),
                        format!("HLS instance '{inst_name}' has no output port"),
                    );
                    return;
                };
                Some((lval, out_port.clone(), *out_ty))
            }
            None => None,
        };
        out.push(HlsStmt::Call {
            instance: inst_name,
            args,
            dst: dst_spec,
        });
    }

    fn lower_if(&mut self, if_stat: &ast::IfStat, out: &mut Vec<HlsStmt>) {
        let Some(cond_expr) = if_stat.condition() else {
            return;
        };

        // Static constant condition folding (e.g. `if (MODE == 1)`).
        if let Some(val) = self.eval_const_i128(&cond_expr) {
            if val != 0 {
                if let Some(then_blk) = if_stat.then_block() {
                    self.lower_block_into(&then_blk, out);
                }
            } else if let Some(else_stat) = if_stat.else_stat() {
                if let Some(blk) = else_stat.block() {
                    self.lower_block_into(&blk, out);
                } else if let Some(nested) = else_stat.if_stat() {
                    self.lower_if(&nested, out);
                }
            }
            return;
        }

        let Some(cond) = self.lower_expr(&cond_expr) else {
            return;
        };
        let mut then_body = Vec::new();
        if let Some(then_blk) = if_stat.then_block() {
            self.lower_block_into(&then_blk, &mut then_body);
        }
        let mut else_body = Vec::new();
        if let Some(else_stat) = if_stat.else_stat() {
            if let Some(blk) = else_stat.block() {
                self.lower_block_into(&blk, &mut else_body);
            } else if let Some(nested) = else_stat.if_stat() {
                self.lower_if(&nested, &mut else_body);
            }
        }
        out.push(HlsStmt::If {
            cond,
            then_body,
            else_body,
        });
    }

    fn lower_case(&mut self, case_stat: &ast::CaseStat, out: &mut Vec<HlsStmt>) {
        let Some(sel_expr) = case_stat.expr() else {
            return;
        };
        let Some(sel_hir) = self.lower_expr(&sel_expr) else {
            return;
        };

        // Materialize non-trivial selectors into a temporary register once so
        // each branch comparison reads a clean combinational register output.
        let sel_ref = match &sel_hir {
            HlsExpr::Var { .. } | HlsExpr::Const { .. } => sel_hir,
            _ => {
                let ty = sel_hir.ty();
                let tmp = self.alloc_temp_var("case", ty);
                out.push(HlsStmt::Assign {
                    target: HlsLValue::Var {
                        name: tmp.clone(),
                        ty,
                    },
                    value: sel_hir,
                });
                HlsExpr::Var { name: tmp, ty }
            }
        };

        let mut default_body = Vec::new();
        let mut arms: Vec<(HlsExpr, Vec<HlsStmt>)> = Vec::new();
        for elem in case_stat.elements() {
            let mut arm_body = Vec::new();
            if let Some(blk) = elem.block() {
                self.scopes.push(HashMap::new());
                for stat in blk.hls_statements() {
                    self.lower_stat(&stat, &mut arm_body);
                }
                self.scopes.pop();
            }
            if elem.is_default() {
                default_body = arm_body;
            } else if let Some(match_expr) = elem.expr()
                && let Some(match_hir) = self.lower_expr(&match_expr)
            {
                arms.push((match_hir, arm_body));
            }
        }

        let mut current_else = default_body;
        for (match_val, then_body) in arms.into_iter().rev() {
            let cond = HlsExpr::Binary {
                op: HlsBinOp::Eq,
                lhs: Box::new(sel_ref.clone()),
                rhs: Box::new(match_val),
                ty: ScalarTy::uint(1),
            };
            current_else = vec![HlsStmt::If {
                cond,
                then_body,
                else_body: current_else,
            }];
        }
        out.extend(current_else);
    }

    fn lower_while(&mut self, while_stat: &ast::WhileStat, out: &mut Vec<HlsStmt>) {
        let Some(cond_expr) = while_stat.condition() else {
            return;
        };
        let Some(cond) = self.lower_expr(&cond_expr) else {
            return;
        };
        let mut body = Vec::new();
        if let Some(blk) = while_stat.block() {
            self.lower_block_into(&blk, &mut body);
        }
        out.push(HlsStmt::While { cond, body });
    }

    fn lower_for(&mut self, for_stat: &ast::ForStat, out: &mut Vec<HlsStmt>) {
        let exprs: Vec<_> = for_stat.expressions().collect();
        if !(1..=4).contains(&exprs.len()) {
            return;
        }
        let has_var = exprs.len() > 1;
        let lucid_var = if has_var {
            match &exprs[0] {
                ast::Expr::Signal(sig) => sig.name().map(|n| n.text()),
                _ => None,
            }
        } else {
            None
        };

        let count_ast = &exprs[usize::from(has_var)];
        let const_count = self
            .eval_const_i128(count_ast)
            .and_then(|v| u64::try_from(v).ok());
        let Some(count_hir) = self.lower_expr(count_ast) else {
            return;
        };

        let start_const = exprs
            .get(2)
            .map(|e| self.eval_const_i128(e))
            .unwrap_or(Some(0));
        let start_hir = match exprs.get(2) {
            Some(e) => match self.lower_expr(e) {
                Some(h) => h,
                None => return,
            },
            None => HlsExpr::Const {
                value: 0,
                ty: ScalarTy::uint(1),
            },
        };

        let step_const = exprs
            .get(3)
            .map(|e| self.eval_const_i128(e))
            .unwrap_or(Some(1));
        let step_hir = match exprs.get(3) {
            Some(e) => match self.lower_expr(e) {
                Some(h) => h,
                None => return,
            },
            None => HlsExpr::Const {
                value: 1,
                ty: ScalarTy::uint(1),
            },
        };

        // Pick a tight counter bit width when bounds are compile-time constants
        // (avoids needless 32-bit adders/comparators on iCE40 / Artix-7).
        let var_width = match (const_count, start_const, step_const) {
            (Some(c), Some(s), Some(st)) if s >= 0 && st >= 0 => {
                let max_val = (s as u128).saturating_add((c as u128).saturating_mul(st as u128));
                let bits = if max_val == 0 {
                    1
                } else {
                    128 - max_val.leading_zeros()
                };
                bits.clamp(1, 32)
            }
            _ => count_hir
                .ty()
                .total_bits()
                .max(start_hir.ty().total_bits())
                .max(step_hir.ty().total_bits())
                .saturating_add(1)
                .clamp(1, 32),
        };

        let hir_var = match &lucid_var {
            Some(name) => self.alloc_var_name(name),
            None => self.alloc_var_name("_for_i"),
        };

        let mut body = Vec::new();
        self.scopes.push(HashMap::new());
        if let Some(name) = lucid_var {
            self.bind_var(
                name,
                VarBinding {
                    hir_name: hir_var.clone(),
                    ty: ScalarTy::uint(var_width),
                    leaf_ty: None,
                    width: Width::Bits(var_width),
                    signed: false,
                },
            );
        }
        if let Some(blk) = for_stat.block() {
            for stat in blk.hls_statements() {
                self.lower_stat(&stat, &mut body);
            }
        }
        self.scopes.pop();

        let target_ii = self.extract_loop_ii(for_stat.attributes());

        out.push(HlsStmt::For {
            var: hir_var,
            var_width,
            start: start_hir,
            count: count_hir,
            step: step_hir,
            const_count,
            pipelined: for_stat.is_pipelined(),
            target_ii,
            body,
        });
    }

    fn extract_loop_ii(&self, attrs: impl Iterator<Item = ast::Attribute>) -> Option<u32> {
        let mut target_ii = None;
        for attr in attrs {
            let Some(name_node) = attr.name() else {
                continue;
            };
            let name = name_node.text();
            match name.as_str() {
                "ii" => {
                    if let Some(arg) = attr.args().next()
                        && let Some(val) = arg.value()
                        && let Some(v) = self
                            .eval_const_i128(&val)
                            .and_then(|n| u32::try_from(n).ok())
                        && v >= 1
                    {
                        target_ii = Some(v);
                    }
                }
                "pipeline" => {
                    for arg in attr.args() {
                        if arg.name().is_some_and(|n| n.text() == "ii")
                            && let Some(val) = arg.value()
                            && let Some(v) = self
                                .eval_const_i128(&val)
                                .and_then(|n| u32::try_from(n).ok())
                            && v >= 1
                        {
                            target_ii = Some(v);
                        }
                    }
                }
                _ => {}
            }
        }
        target_ii
    }

    fn lower_repeat(&mut self, repeat_stat: &ast::RepeatStat, out: &mut Vec<HlsStmt>) {
        let exprs: Vec<_> = repeat_stat.expressions().collect();
        if exprs.is_empty() || exprs.len() > 4 {
            return;
        }
        let has_var = exprs.len() > 1;
        let var_name = if has_var {
            match &exprs[0] {
                ast::Expr::Signal(sig) => sig.name().map(|n| n.text()),
                _ => None,
            }
        } else {
            None
        };
        let count_expr = &exprs[usize::from(has_var)];
        let Some(count) = self
            .eval_const_i128(count_expr)
            .and_then(|v| usize::try_from(v).ok())
        else {
            self.unsupported(
                repeat_stat.syntax().text_range(),
                "`repeat` count must be a non-negative compile-time constant",
            );
            return;
        };
        let start = exprs
            .get(2)
            .and_then(|e| self.eval_const_i128(e))
            .unwrap_or(0);
        let step = exprs
            .get(3)
            .and_then(|e| self.eval_const_i128(e))
            .unwrap_or(1);

        let Some(blk) = repeat_stat.block() else {
            return;
        };
        for iter in 0..count {
            let val = start + (iter as i128) * step;
            let mut rep_scope = HashMap::new();
            if let Some(ref name) = var_name {
                rep_scope.insert(name.clone(), val);
            }
            self.repeat_vars.push(rep_scope);
            self.lower_block_into(&blk, out);
            self.repeat_vars.pop();
        }
    }

    fn lower_par(&mut self, par_stat: &ast::ParStat, out: &mut Vec<HlsStmt>) {
        let Some(blk) = par_stat.block() else {
            return;
        };
        let mut branches = Vec::new();
        for stat in blk.hls_statements() {
            let mut branch_stmts = Vec::new();
            self.scopes.push(HashMap::new());
            self.lower_stat(&stat, &mut branch_stmts);
            self.scopes.pop();
            match branch_stmts.len() {
                0 => {}
                1 => branches.push(branch_stmts.into_iter().next().unwrap()),
                _ => branches.push(HlsStmt::Seq(branch_stmts)),
            }
        }
        match branches.len() {
            0 => {}
            1 => out.push(branches.into_iter().next().unwrap()),
            _ => out.push(HlsStmt::Par(branches)),
        }
    }

    fn lower_lvalue_typed(
        &mut self,
        signal: &ast::Signal,
    ) -> Option<(HlsLValue, Width, Option<ScalarTy>)> {
        let parts = collect_signal_parts(signal);
        let Some(SignalPart::Name(base_name_owned)) = parts.first() else {
            return None;
        };
        let base_name = base_name_owned.as_str();

        // Memory write: `mem[idx]`
        if let Some(mem) = self.mem_map.get(base_name).cloned() {
            let Some(SignalPart::Selection(sel)) = parts.get(1) else {
                self.unsupported(
                    signal.syntax().text_range(),
                    format!("Memory '{base_name}' assignment requires an index"),
                );
                return None;
            };
            let indices: Vec<_> = sel.array_indices().collect();
            if indices.len() != 1 || parts.len() > 2 {
                self.unsupported(
                    signal.syntax().text_range(),
                    format!(
                        "Memory '{base_name}' assignment supports a single index `mem[idx] = val`"
                    ),
                );
                return None;
            }
            let idx_ast = indices[0].expr()?;
            let idx_hir = self.lower_expr(&idx_ast)?;
            return Some((
                HlsLValue::Mem {
                    name: mem.hir_name,
                    is_port: mem.is_port,
                    addr_width: mem.addr_width,
                    elem_ty: mem.elem_ty,
                    index: idx_hir,
                },
                mem.elem_width,
                mem.elem_leaf_ty,
            ));
        }

        let Some(binding) = self.lookup_var(base_name).cloned() else {
            self.unsupported(
                signal.syntax().text_range(),
                format!("Unknown assignment target '{base_name}'"),
            );
            return None;
        };

        let var_width = binding.ty.total_bits().max(1);
        if parts.len() == 1 {
            return Some((
                HlsLValue::Var {
                    name: binding.hir_name,
                    ty: binding.ty,
                },
                binding.width,
                binding.leaf_ty,
            ));
        }

        // Resolve static field / slice offset within the packed variable.
        let (low, high, slice_ty, slice_width, slice_leaf_ty) = self.resolve_static_projection(
            &binding.width,
            binding.ty,
            binding.signed,
            binding.leaf_ty,
            &parts[1..],
            signal.syntax().text_range(),
        )?;

        let lval = if low == 0 && high + 1 == var_width {
            HlsLValue::Var {
                name: binding.hir_name,
                ty: slice_ty,
            }
        } else {
            HlsLValue::VarSlice {
                name: binding.hir_name,
                var_width,
                low,
                high,
                ty: slice_ty,
            }
        };
        Some((lval, slice_width, slice_leaf_ty))
    }

    fn resolve_static_projection(
        &mut self,
        base_width: &Width,
        base_ty: ScalarTy,
        base_signed: bool,
        base_leaf_ty: Option<ScalarTy>,
        parts: &[SignalPart],
        range: TextRange,
    ) -> Option<(u32, u32, ScalarTy, Width, Option<ScalarTy>)> {
        let total = type_bit_count(base_width, &self.struct_layouts)
            .unwrap_or_else(|| base_ty.total_bits())
            .max(1);
        let mut cur_low = 0u32;
        let mut cur_width = base_width.clone();
        let mut cur_bits = total;
        let mut cur_signed = base_signed;
        let mut cur_leaf_ty = base_leaf_ty;
        let mut cur_ty = base_ty;

        for part in parts {
            match part {
                SignalPart::Name(member) => {
                    let Width::Struct(struct_id) = cur_width else {
                        self.unsupported(
                            range,
                            format!("Cannot access member '.{member}' on non-struct value"),
                        );
                        return None;
                    };
                    let Some((rel_low, rel_high, m_width, m_signed, m_leaf)) =
                        self.struct_member_slice(struct_id, member)
                    else {
                        self.unsupported(range, format!("Unknown struct member '.{member}'"));
                        return None;
                    };
                    cur_low += rel_low;
                    cur_bits = rel_high - rel_low + 1;
                    cur_width = m_width;
                    cur_signed = m_signed;
                    cur_leaf_ty = m_leaf;
                    cur_ty = ScalarTy::Int {
                        width: cur_bits,
                        signed: cur_signed && matches!(cur_width, Width::Bits(_)),
                    };
                }
                SignalPart::Selection(sel) => {
                    for idx in sel.array_indices() {
                        let idx_expr = idx.expr()?;
                        let Some(const_idx) = self.eval_const_i128(&idx_expr) else {
                            self.unsupported(
                                idx.syntax().text_range(),
                                "Dynamic bit-index assignment on a variable is not supported in Phase 1; use `mem` for dynamically indexed storage",
                            );
                            return None;
                        };
                        let Ok(idx_u32) = u32::try_from(const_idx) else {
                            self.unsupported(
                                idx.syntax().text_range(),
                                "Index must be non-negative",
                            );
                            return None;
                        };
                        match &cur_width {
                            Width::Array(_, elem) => {
                                let elem_bits =
                                    type_bit_count(elem, &self.struct_layouts).unwrap_or(1);
                                cur_low += idx_u32 * elem_bits;
                                cur_bits = elem_bits;
                                cur_width = (**elem).clone();
                                cur_ty = ScalarTy::Int {
                                    width: cur_bits,
                                    signed: cur_signed && matches!(cur_width, Width::Bits(_)),
                                };
                            }
                            Width::Bits(_) => {
                                cur_low += idx_u32;
                                cur_bits = 1;
                                cur_width = Width::Bits(1);
                                cur_leaf_ty = None;
                                cur_ty = ScalarTy::uint(1);
                            }
                            _ => {
                                self.unsupported(
                                    idx.syntax().text_range(),
                                    "Unsupported index target",
                                );
                                return None;
                            }
                        }
                    }
                    if let Some(cs) = sel.const_selectors().next() {
                        let mut exprs = cs.exprs();
                        let hi = exprs.next().and_then(|e| self.eval_const_i128(&e));
                        let lo = exprs.next().and_then(|e| self.eval_const_i128(&e));
                        if let (Some(h), Some(l)) = (hi, lo)
                            && h >= l
                            && l >= 0
                        {
                            let l_u = l as u32;
                            let h_u = h as u32;
                            let count = h_u - l_u + 1;
                            let elem_bits = match &cur_width {
                                Width::Array(_, elem) => {
                                    let eb =
                                        type_bit_count(elem, &self.struct_layouts).unwrap_or(1);
                                    cur_width = Width::Array(count, elem.clone());
                                    eb
                                }
                                _ => {
                                    cur_width = Width::Bits(count);
                                    cur_leaf_ty = None;
                                    1
                                }
                            };
                            cur_low += l_u * elem_bits;
                            cur_bits = count * elem_bits;
                            cur_ty = ScalarTy::uint(cur_bits.max(1));
                        } else {
                            self.unsupported(cs.syntax().text_range(), "Non-constant bit slice");
                            return None;
                        }
                    }
                    if let Some(fw) = sel.fixed_width_selectors().next() {
                        let mut exprs = fw.exprs();
                        let base_i = exprs.next().and_then(|e| self.eval_const_i128(&e));
                        let width_i = exprs.next().and_then(|e| self.eval_const_i128(&e));
                        let is_minus = fw
                            .direction()
                            .is_some_and(|t| t.kind() == SyntaxKind::MINUS);
                        if let (Some(b), Some(w)) = (base_i, width_i)
                            && w > 0
                        {
                            let lo = if is_minus { b - w + 1 } else { b };
                            if lo < 0 {
                                self.unsupported(
                                    fw.syntax().text_range(),
                                    "Bit slice out of range",
                                );
                                return None;
                            }
                            let count = w as u32;
                            let elem_bits = match &cur_width {
                                Width::Array(_, elem) => {
                                    let eb =
                                        type_bit_count(elem, &self.struct_layouts).unwrap_or(1);
                                    cur_width = Width::Array(count, elem.clone());
                                    eb
                                }
                                _ => {
                                    cur_width = Width::Bits(count);
                                    cur_leaf_ty = None;
                                    1
                                }
                            };
                            cur_low += (lo as u32) * elem_bits;
                            cur_bits = count * elem_bits;
                            cur_ty = ScalarTy::uint(cur_bits.max(1));
                        } else {
                            self.unsupported(
                                fw.syntax().text_range(),
                                "Dynamic slice assignment is not supported in Phase 1",
                            );
                            return None;
                        }
                    }
                }
            }
        }

        if matches!(cur_width, Width::Bits(_))
            && let Some(leaf_ty) = cur_leaf_ty
        {
            cur_ty = leaf_ty;
        }

        let cur_high = cur_low + cur_bits.saturating_sub(1);
        Some((cur_low, cur_high, cur_ty, cur_width, cur_leaf_ty))
    }

    fn expr_uses_repeat_var(&self, expr: &ast::Expr) -> bool {
        if self.repeat_vars.is_empty() {
            return false;
        }
        for node in expr.syntax().descendants() {
            if let Some(sig) = ast::Signal::cast(node)
                && let Some(first) = sig.name()
                && self.lookup_repeat_var(&first.text()).is_some()
            {
                return true;
            }
        }
        false
    }

    fn eval_const_i128(&self, expr: &ast::Expr) -> Option<i128> {
        if !self.expr_uses_repeat_var(expr)
            && let Some(info) = self.expr_info(expr)
            && info.constness.is_known()
            && let Some(int) = info.value.integer()
        {
            return int.to_i128();
        }
        match expr {
            ast::Expr::Group(g) => self.eval_const_i128(&g.expr()?),
            ast::Expr::Literal(lit) => {
                let tok = lit.token()?;
                parse_literal_value(&tok.text().replace('_', ""), tok.kind()).and_then(
                    |(v, width, signed)| {
                        if signed {
                            sign_extend_u128(v, width)
                        } else {
                            i128::try_from(v).ok()
                        }
                    },
                )
            }
            ast::Expr::Signal(sig) => {
                let names: Vec<_> = sig.names().map(|n| n.text()).collect();
                if names.len() == 1 && sig.bit_selection().is_none() {
                    if let Some(v) = self.lookup_repeat_var(&names[0]) {
                        return Some(v);
                    }
                    if let Some(val) = self
                        .spec
                        .param_values
                        .iter()
                        .find(|(k, _)| k == &names[0])
                        .and_then(|(_, v)| v.integer())
                        .and_then(|i| i.to_i128())
                    {
                        return Some(val);
                    }
                }
                None
            }
            ast::Expr::Prefix(p) => {
                let v = self.eval_const_i128(&p.operand()?)?;
                match p.op()? {
                    ast::PrefixOp::Negate => v.checked_neg(),
                    ast::PrefixOp::Not => Some(i128::from(v == 0)),
                    ast::PrefixOp::Invert => Some(!v),
                    _ => None,
                }
            }
            ast::Expr::Bin(b) => {
                let l = self.eval_const_i128(&b.lhs()?)?;
                let r = self.eval_const_i128(&b.rhs()?)?;
                match b.op()? {
                    ast::BinOp::Add => l.checked_add(r),
                    ast::BinOp::Subtract => l.checked_sub(r),
                    ast::BinOp::Multiply => l.checked_mul(r),
                    ast::BinOp::Divide => l.checked_div(r),
                    ast::BinOp::ShiftLeft | ast::BinOp::ShiftLeftArithmetic => {
                        u32::try_from(r).ok().and_then(|s| l.checked_shl(s))
                    }
                    ast::BinOp::ShiftRight | ast::BinOp::ShiftRightArithmetic => {
                        u32::try_from(r).ok().and_then(|s| l.checked_shr(s))
                    }
                    ast::BinOp::BitAnd => Some(l & r),
                    ast::BinOp::BitOr => Some(l | r),
                    ast::BinOp::BitXor => Some(l ^ r),
                    ast::BinOp::Equal => Some(i128::from(l == r)),
                    ast::BinOp::NotEqual => Some(i128::from(l != r)),
                    ast::BinOp::LessThan => Some(i128::from(l < r)),
                    ast::BinOp::LessEqual => Some(i128::from(l <= r)),
                    ast::BinOp::GreaterThan => Some(i128::from(l > r)),
                    ast::BinOp::GreaterEqual => Some(i128::from(l >= r)),
                    ast::BinOp::LogicalAnd => Some(i128::from(l != 0 && r != 0)),
                    ast::BinOp::LogicalOr => Some(i128::from(l != 0 || r != 0)),
                }
            }
            ast::Expr::Ternary(t) => {
                let c = self.eval_const_i128(&t.condition()?)?;
                if c != 0 {
                    self.eval_const_i128(&t.then_expr()?)
                } else {
                    self.eval_const_i128(&t.else_expr()?)
                }
            }
            _ => None,
        }
    }

    fn infer_fixed_point_call_ty(&self, expr: &ast::Expr) -> Option<ScalarTy> {
        let ast::Expr::FunctionCall(fc) = expr else {
            return None;
        };
        let raw_fn = fc.function_id()?.text().to_owned();
        let name = raw_fn.strip_prefix('$').unwrap_or(&raw_fn);
        if !matches!(name, "fixed_point" | "c_fixed_point" | "f_fixed_point") {
            return None;
        }
        let args: Vec<_> = fc.args().collect();
        if args.len() != 3 {
            return None;
        }
        let total = self
            .eval_const_i128(&args[1])
            .and_then(|v| u32::try_from(v).ok())?;
        let frac = self
            .eval_const_i128(&args[2])
            .and_then(|v| u32::try_from(v).ok())?;
        let int_bits = total.checked_sub(frac)?;
        let signed = self
            .expr_info(expr)
            .is_some_and(|info| matches!(&info.value, Value::Bits(b) if b.signed));
        Some(ScalarTy::fixed(int_bits, frac, signed))
    }

    fn flatten_const_value(&self, val: &Value) -> Option<(u128, u32, bool)> {
        fn collect_bits(
            val: &Value,
            structs: &HashMap<u32, StructType>,
            out: &mut Vec<Bit>,
        ) -> Option<()> {
            match val {
                Value::Bits(b) => {
                    out.extend_from_slice(&b.bits);
                    Some(())
                }
                Value::Array(elems) => {
                    for e in elems {
                        collect_bits(e, structs, out)?;
                    }
                    Some(())
                }
                Value::Struct(id, fields) => {
                    let st = structs.get(id)?;
                    for m in st.members.iter().rev() {
                        let (_, fval) = fields.iter().find(|(n, _)| n == &m.name)?;
                        collect_bits(fval, structs, out)?;
                    }
                    Some(())
                }
                Value::Undefined(_) => None,
            }
        }
        let signed = matches!(val, Value::Bits(b) if b.signed);
        let mut bits = Vec::new();
        collect_bits(val, &self.struct_layouts, &mut bits)?;
        let w = bits.len() as u32;
        if w > 128 {
            return None;
        }
        let mut acc = 0u128;
        for (i, b) in bits.iter().enumerate() {
            if matches!(b, Bit::B1) {
                acc |= 1u128 << i;
            }
        }
        Some((acc, w.max(1), signed))
    }

    fn lower_expr_for_width(
        &mut self,
        expr: &ast::Expr,
        target_width: &Width,
        leaf_ty: Option<ScalarTy>,
        expected: Option<ScalarTy>,
    ) -> Option<HlsExpr> {
        match (target_width, expr) {
            (_, ast::Expr::Group(g)) => {
                self.lower_expr_for_width(&g.expr()?, target_width, leaf_ty, expected)
            }
            (Width::Array(_, elem_w), ast::Expr::Array(arr)) => {
                let elem_bits = type_bit_count(elem_w, &self.struct_layouts)
                    .unwrap_or(1)
                    .max(1);
                let elem_expected = if matches!(elem_w.as_ref(), Width::Bits(_)) {
                    leaf_ty
                } else {
                    Some(ScalarTy::uint(elem_bits))
                };
                let mut parts = Vec::new();
                let mut total_w = 0u32;
                for elem in arr.elements() {
                    let h = self.lower_expr_for_width(&elem, elem_w, leaf_ty, elem_expected)?;
                    let h_bits = h.ty().total_bits().max(1);
                    let raw = if h.ty().is_float() || h.ty().is_fixed() {
                        HlsExpr::Bitcast {
                            expr: Box::new(h),
                            ty: ScalarTy::uint(elem_bits),
                        }
                    } else if h_bits != elem_bits {
                        HlsExpr::Cast {
                            expr: Box::new(h),
                            ty: ScalarTy::uint(elem_bits),
                        }
                    } else {
                        h
                    };
                    total_w += elem_bits;
                    parts.push(raw);
                }
                Some(HlsExpr::Concat {
                    parts,
                    ty: ScalarTy::uint(total_w.max(1)),
                })
            }
            _ => {
                let eff_expected = if matches!(target_width, Width::Bits(_)) {
                    leaf_ty.or(expected)
                } else {
                    expected
                };
                self.lower_expr_for_ty(expr, eff_expected)
            }
        }
    }

    fn lower_expr_for_ty(
        &mut self,
        expr: &ast::Expr,
        expected: Option<ScalarTy>,
    ) -> Option<HlsExpr> {
        if let Some(ty @ ScalarTy::Float(fmt)) = expected {
            if let Some(real_val) = extract_real_literal(expr) {
                return Some(HlsExpr::Const {
                    value: fmt.from_f64_bits(real_val),
                    ty,
                });
            }
            match expr {
                ast::Expr::Group(g) => return self.lower_expr_for_ty(&g.expr()?, expected),
                ast::Expr::Prefix(p) if p.op() == Some(ast::PrefixOp::Negate) => {
                    let operand = self.lower_expr_for_ty(&p.operand()?, expected)?;
                    let op_ty = operand.ty();
                    return Some(HlsExpr::Unary {
                        op: HlsUnaryOp::Neg,
                        expr: Box::new(operand),
                        ty: op_ty,
                    });
                }
                ast::Expr::Bin(bin) => return self.lower_bin_expr(bin, expr, expected),
                ast::Expr::Ternary(tern) => return self.lower_ternary_expr(tern, expected),
                ast::Expr::FunctionCall(fc) => {
                    return self.lower_function_call(fc, expr, expected);
                }
                _ => {}
            }
        }
        if let Some(
            ty @ ScalarTy::Fixed {
                int_bits,
                frac_bits,
                signed,
            },
        ) = expected
        {
            if let Some(real_val) = extract_real_literal(expr) {
                let scaled = (real_val * (2f64).powi(frac_bits as i32)).round() as i128;
                let total = int_bits.saturating_add(frac_bits).clamp(1, 128);
                let mask = if total == 128 {
                    u128::MAX
                } else {
                    (1u128 << total) - 1
                };
                let bits = (scaled as u128) & mask;
                let _ = signed;
                return Some(HlsExpr::Const { value: bits, ty });
            }
            match expr {
                ast::Expr::Group(g) => return self.lower_expr_for_ty(&g.expr()?, expected),
                ast::Expr::Ternary(tern) => return self.lower_ternary_expr(tern, expected),
                _ => {}
            }
        }
        self.lower_expr(expr)
    }

    fn infer_signal_scalar_ty(&self, sig: &ast::Signal) -> Option<ScalarTy> {
        let parts = collect_signal_parts(sig);
        let Some(SignalPart::Name(base_name_owned)) = parts.first() else {
            return None;
        };
        let base_name = base_name_owned.as_str();
        let (mut cur_width, mut cur_leaf_ty, mut idx_start) =
            if let Some(mem) = self.mem_map.get(base_name) {
                let Some(SignalPart::Selection(sel)) = parts.get(1) else {
                    return None;
                };
                sel.array_indices().next()?;
                let mut cur_w = mem.elem_width.clone();
                let mut cur_l = mem.elem_leaf_ty;
                for _ in sel.array_indices().skip(1) {
                    match cur_w {
                        Width::Array(_, elem) => cur_w = *elem,
                        Width::Bits(_) => {
                            cur_w = Width::Bits(1);
                            cur_l = None;
                        }
                        _ => return None,
                    }
                }
                if sel.const_selectors().next().is_some()
                    || sel.fixed_width_selectors().next().is_some()
                {
                    return None;
                }
                (cur_w, cur_l, 2usize)
            } else if let Some(binding) = self.lookup_var(base_name) {
                if parts.len() == 1 && (binding.ty.is_float() || binding.ty.is_fixed()) {
                    return Some(binding.ty);
                }
                (binding.width.clone(), binding.leaf_ty, 1usize)
            } else if parts.len() == 1
                && let Some(&ft) = self.const_fixed_types.get(base_name)
            {
                return Some(ft);
            } else {
                return None;
            };

        while idx_start < parts.len() {
            match &parts[idx_start] {
                SignalPart::Name(member) => {
                    let Width::Struct(struct_id) = cur_width else {
                        return None;
                    };
                    let (_, _, m_w, _, m_leaf) = self.struct_member_slice(struct_id, member)?;
                    cur_width = m_w;
                    cur_leaf_ty = m_leaf;
                }
                SignalPart::Selection(sel) => {
                    if sel.const_selectors().next().is_some()
                        || sel.fixed_width_selectors().next().is_some()
                    {
                        return None;
                    }
                    for _ in sel.array_indices() {
                        match cur_width {
                            Width::Array(_, elem) => cur_width = *elem,
                            Width::Bits(_) => {
                                cur_width = Width::Bits(1);
                                cur_leaf_ty = None;
                            }
                            _ => return None,
                        }
                    }
                }
            }
            idx_start += 1;
        }
        matches!(cur_width, Width::Bits(_))
            .then_some(cur_leaf_ty)
            .flatten()
    }

    fn infer_expr_scalar_ty(&self, expr: &ast::Expr) -> Option<ScalarTy> {
        match expr {
            ast::Expr::Group(g) => self.infer_expr_scalar_ty(&g.expr()?),
            ast::Expr::Prefix(p) if p.op() == Some(ast::PrefixOp::Negate) => {
                self.infer_expr_scalar_ty(&p.operand()?)
            }
            ast::Expr::Signal(sig) => self.infer_signal_scalar_ty(sig),
            ast::Expr::Call(call) => {
                let inst_name = call.name()?.text();
                let (_, out_ty) = self.instance_map.get(&inst_name)?.outputs.first()?;
                (out_ty.is_float() || out_ty.is_fixed()).then_some(*out_ty)
            }
            ast::Expr::FunctionCall(fc) => {
                let raw = fc.function_id()?.text().to_owned();
                match raw.strip_prefix('$').unwrap_or(&raw) {
                    "to_float" => Some(ScalarTy::float32()),
                    "to_float16" => Some(ScalarTy::float16()),
                    "to_bfloat" => Some(ScalarTy::bfloat16()),
                    "sqrt" => fc.args().next().and_then(|a| self.infer_expr_scalar_ty(&a)),
                    "fixed_point" | "c_fixed_point" | "f_fixed_point" => {
                        self.infer_fixed_point_call_ty(expr)
                    }
                    _ => None,
                }
            }
            ast::Expr::Bin(bin) => {
                let op = bin.op()?;
                if !matches!(
                    op,
                    ast::BinOp::Add
                        | ast::BinOp::Subtract
                        | ast::BinOp::Multiply
                        | ast::BinOp::Divide
                ) {
                    return None;
                }
                bin.lhs()
                    .and_then(|l| self.infer_expr_scalar_ty(&l))
                    .or_else(|| bin.rhs().and_then(|r| self.infer_expr_scalar_ty(&r)))
            }
            ast::Expr::Ternary(tern) => tern
                .then_expr()
                .and_then(|t| self.infer_expr_scalar_ty(&t))
                .or_else(|| tern.else_expr().and_then(|e| self.infer_expr_scalar_ty(&e))),
            _ => None,
        }
    }

    fn lower_expr(&mut self, expr: &ast::Expr) -> Option<HlsExpr> {
        // 1. `$fixed_point(val, total_w, frac_w)` -> preserve `ScalarTy::Fixed`!
        if let Some(fixed_ty) = self.infer_fixed_point_call_ty(expr)
            && let Some(info) = self.expr_info(expr)
            && let Some((bits, _, _)) = self.flatten_const_value(&info.value)
        {
            return Some(HlsExpr::Const {
                value: bits,
                ty: fixed_ty,
            });
        }

        // 2. Constant folding via `ModuleTypes` when no unrolled `repeat` var is involved.
        if !matches!(expr, ast::Expr::Call(_))
            && !self.expr_uses_repeat_var(expr)
            && let Some(info) = self.expr_info(expr)
            && info.constness.is_known()
            && let Some((bits, w, signed)) = self.flatten_const_value(&info.value)
        {
            // Preserve fixed-point type on local `const` references.
            let ty = if let ast::Expr::Signal(sig) = expr
                && sig.bit_selection().is_none()
                && sig.names().count() == 1
                && let Some(name) = sig.name()
                && let Some(&ft) = self.const_fixed_types.get(&name.text())
            {
                ft
            } else {
                ScalarTy::Int {
                    width: w.max(1),
                    signed,
                }
            };
            return Some(HlsExpr::Const { value: bits, ty });
        }

        match expr {
            ast::Expr::Group(g) => self.lower_expr(&g.expr()?),
            ast::Expr::Literal(lit) => {
                let tok = lit.token()?;
                if tok.kind() == SyntaxKind::REAL
                    && let Some(real_val) = extract_real_literal(expr)
                {
                    return Some(HlsExpr::Const {
                        value: FloatFormat::Float32.from_f64_bits(real_val),
                        ty: ScalarTy::float32(),
                    });
                }
                let text = tok.text().replace('_', "");
                let Some((val, width, signed)) = parse_literal_value(&text, tok.kind()) else {
                    self.unsupported(lit.syntax().text_range(), "Unsupported literal in HLS");
                    return None;
                };
                Some(HlsExpr::Const {
                    value: val,
                    ty: ScalarTy::Int {
                        width: width.max(1),
                        signed,
                    },
                })
            }
            ast::Expr::Signal(sig) => self.lower_signal_expr(sig),
            ast::Expr::Call(call) => self.lower_call_expr(call),
            ast::Expr::FunctionCall(fc) => self.lower_function_call(fc, expr, None),
            ast::Expr::Concat(concat) => {
                let mut parts = Vec::new();
                let mut total_w = 0u32;
                for elem in concat.elements() {
                    let h = self.lower_expr(&elem)?;
                    total_w += h.ty().total_bits().max(1);
                    parts.push(h);
                }
                Some(HlsExpr::Concat {
                    parts,
                    ty: ScalarTy::uint(total_w.max(1)),
                })
            }
            ast::Expr::Dup(dup) => {
                let count_ast = dup.lhs()?;
                let val_ast = dup.rhs()?;
                let Some(count) = self
                    .eval_const_i128(&count_ast)
                    .and_then(|v| usize::try_from(v).ok())
                else {
                    self.unsupported(
                        dup.syntax().text_range(),
                        "Duplication count must be a non-negative constant",
                    );
                    return None;
                };
                let inner = self.lower_expr(&val_ast)?;
                let w = inner.ty().total_bits().max(1);
                let parts = vec![inner; count];
                Some(HlsExpr::Concat {
                    parts,
                    ty: ScalarTy::uint((w * (count as u32)).max(1)),
                })
            }
            ast::Expr::Array(arr) => {
                let mut parts = Vec::new();
                let mut total_w = 0u32;
                for elem in arr.elements() {
                    let h = self.lower_expr(&elem)?;
                    let raw = if h.ty().is_float() || h.ty().is_fixed() {
                        let w = h.ty().total_bits().max(1);
                        HlsExpr::Bitcast {
                            expr: Box::new(h),
                            ty: ScalarTy::uint(w),
                        }
                    } else {
                        h
                    };
                    total_w += raw.ty().total_bits().max(1);
                    parts.push(raw);
                }
                Some(HlsExpr::Concat {
                    parts,
                    ty: ScalarTy::uint(total_w.max(1)),
                })
            }
            ast::Expr::StructConst(sc) => self.lower_struct_const(sc),
            ast::Expr::Prefix(prefix) => self.lower_prefix_expr(prefix),
            ast::Expr::Bin(bin) => self.lower_bin_expr(bin, expr, None),
            ast::Expr::Ternary(tern) => self.lower_ternary_expr(tern, None),
        }
    }

    fn lower_signal_expr(&mut self, sig: &ast::Signal) -> Option<HlsExpr> {
        let parts = collect_signal_parts(sig);
        let Some(SignalPart::Name(base_name_owned)) = parts.first() else {
            return None;
        };
        let base_name = base_name_owned.as_str();
        let names: Vec<String> = sig.names().map(|n| n.text()).collect();

        // Active unrolled `repeat` variable?
        if names.len() == 1
            && let Some(rep_val) = self.lookup_repeat_var(base_name)
        {
            let base_expr = HlsExpr::Const {
                value: rep_val as u128,
                ty: ScalarTy::uint(32),
            };
            return self.apply_signal_parts_read(
                base_expr,
                &Width::Bits(32),
                false,
                None,
                &parts[1..],
                sig.syntax().text_range(),
            );
        }

        // Memory read: `mem[idx]` (with optional trailing `.field` or bit slice)
        if let Some(mem) = self.mem_map.get(base_name).cloned() {
            let Some(SignalPart::Selection(sel)) = parts.get(1) else {
                self.unsupported(
                    sig.syntax().text_range(),
                    format!("Memory '{base_name}' read requires an index `mem[idx]`"),
                );
                return None;
            };
            let mut idx_iter = sel.array_indices();
            let first_idx = idx_iter.next()?.expr()?;
            let idx_hir = self.lower_expr(&first_idx)?;
            let mut expr = HlsExpr::MemRead {
                name: mem.hir_name,
                is_port: mem.is_port,
                addr_width: mem.addr_width,
                elem_ty: mem.elem_ty,
                index: Box::new(idx_hir),
            };
            let rest_indices: Vec<_> = idx_iter.collect();
            let const_sel = sel.const_selectors().next();
            let fw_sel = sel.fixed_width_selectors().next();
            let mut cur_width = mem.elem_width.clone();
            let cur_signed = mem.elem_ty.is_signed();
            let mut cur_leaf = mem.elem_leaf_ty;
            if !rest_indices.is_empty() || const_sel.is_some() || fw_sel.is_some() {
                (expr, cur_width, cur_leaf) = self.apply_selection_read(
                    expr,
                    cur_width,
                    cur_signed,
                    cur_leaf,
                    &rest_indices,
                    const_sel,
                    fw_sel,
                )?;
            }
            return self.apply_signal_parts_read(
                expr,
                &cur_width,
                cur_signed,
                cur_leaf,
                &parts[2..],
                sig.syntax().text_range(),
            );
        }

        // Regular variable / port read
        if let Some(binding) = self.lookup_var(base_name).cloned() {
            let base_expr = HlsExpr::Var {
                name: binding.hir_name,
                ty: binding.ty,
            };
            if parts.len() == 1 {
                return Some(base_expr);
            }
            return self.apply_signal_parts_read(
                base_expr,
                &binding.width,
                binding.signed,
                binding.leaf_ty,
                &parts[1..],
                sig.syntax().text_range(),
            );
        }

        // Parameter or dynamically-indexed constant?
        if let Some((_, val)) = self.spec.param_values.iter().find(|(k, _)| k == base_name)
            && let Some((bits, w, s)) = self.flatten_const_value(val)
        {
            let base_expr = HlsExpr::Const {
                value: bits,
                ty: ScalarTy::Int {
                    width: w.max(1),
                    signed: s,
                },
            };
            return self.apply_signal_parts_read(
                base_expr,
                &val.width(),
                s,
                None,
                &parts[1..],
                sig.syntax().text_range(),
            );
        }

        self.unsupported(
            sig.syntax().text_range(),
            format!("Unresolved signal '{}' in HLS module", names.join(".")),
        );
        None
    }

    fn apply_signal_parts_read(
        &mut self,
        mut expr: HlsExpr,
        base_width: &Width,
        base_signed: bool,
        base_leaf_ty: Option<ScalarTy>,
        parts: &[SignalPart],
        range: TextRange,
    ) -> Option<HlsExpr> {
        let mut cur_width = base_width.clone();
        let mut cur_signed = base_signed;
        let mut cur_leaf_ty = base_leaf_ty;

        for part in parts {
            match part {
                SignalPart::Name(member) => {
                    let Width::Struct(struct_id) = cur_width else {
                        self.unsupported(
                            range,
                            format!("Cannot access member '.{member}' on non-struct value"),
                        );
                        return None;
                    };
                    let Some((low, high, m_width, m_signed, m_leaf)) =
                        self.struct_member_slice(struct_id, member)
                    else {
                        self.unsupported(range, format!("Unknown struct member '.{member}'"));
                        return None;
                    };
                    let m_bits = high - low + 1;
                    let ty = ScalarTy::Int {
                        width: m_bits,
                        signed: m_signed && matches!(m_width, Width::Bits(_)),
                    };
                    expr = HlsExpr::Slice {
                        expr: Box::new(expr),
                        low,
                        high,
                        ty,
                    };
                    cur_width = m_width;
                    cur_signed = m_signed;
                    cur_leaf_ty = m_leaf;
                }
                SignalPart::Selection(sel) => {
                    let indices: Vec<_> = sel.array_indices().collect();
                    let const_sel = sel.const_selectors().next();
                    let fw_sel = sel.fixed_width_selectors().next();
                    (expr, cur_width, cur_leaf_ty) = self.apply_selection_read(
                        expr,
                        cur_width,
                        cur_signed,
                        cur_leaf_ty,
                        &indices,
                        const_sel,
                        fw_sel,
                    )?;
                }
            }
        }

        if matches!(cur_width, Width::Bits(_))
            && let Some(leaf_ty) = cur_leaf_ty
            && expr.ty() != leaf_ty
        {
            expr = HlsExpr::Bitcast {
                expr: Box::new(expr),
                ty: leaf_ty,
            };
        }
        Some(expr)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_selection_read(
        &mut self,
        mut expr: HlsExpr,
        mut cur_width: Width,
        cur_signed: bool,
        mut cur_leaf_ty: Option<ScalarTy>,
        indices: &[ast::ArrayIndex],
        const_sel: Option<ast::BitSelectorConst>,
        fw_sel: Option<ast::BitSelectorFixWidth>,
    ) -> Option<(HlsExpr, Width, Option<ScalarTy>)> {
        for idx in indices {
            let idx_ast = idx.expr()?;
            let (elem_bits, next_width) = match &cur_width {
                Width::Array(_, elem) => (
                    type_bit_count(elem, &self.struct_layouts).unwrap_or(1),
                    (**elem).clone(),
                ),
                Width::Bits(_) => {
                    cur_leaf_ty = None;
                    (1, Width::Bits(1))
                }
                _ => {
                    cur_leaf_ty = None;
                    (1, Width::Bits(1))
                }
            };
            let next_ty = ScalarTy::Int {
                width: elem_bits.max(1),
                signed: cur_signed && matches!(next_width, Width::Bits(_)) && elem_bits > 1,
            };
            if let Some(const_i) = self.eval_const_i128(&idx_ast)
                && let Ok(i_u32) = u32::try_from(const_i)
            {
                let low = i_u32 * elem_bits;
                let high = low + elem_bits.saturating_sub(1);
                expr = HlsExpr::Slice {
                    expr: Box::new(expr),
                    low,
                    high,
                    ty: next_ty,
                };
            } else {
                let idx_hir = self.lower_expr(&idx_ast)?;
                let offset = if elem_bits == 1 {
                    idx_hir
                } else {
                    let ow = idx_hir.ty().total_bits().saturating_add(16).min(32);
                    HlsExpr::Binary {
                        op: HlsBinOp::Mul,
                        lhs: Box::new(idx_hir),
                        rhs: Box::new(HlsExpr::Const {
                            value: u128::from(elem_bits),
                            ty: ScalarTy::uint(ow),
                        }),
                        ty: ScalarTy::uint(ow),
                    }
                };
                expr = HlsExpr::DynSlice {
                    expr: Box::new(expr),
                    offset: Box::new(offset),
                    width: elem_bits.max(1),
                    ty: next_ty,
                };
            }
            cur_width = next_width;
        }

        if let Some(cs) = const_sel {
            let mut exprs = cs.exprs();
            let hi = exprs.next().and_then(|e| self.eval_const_i128(&e));
            let lo = exprs.next().and_then(|e| self.eval_const_i128(&e));
            if let (Some(h), Some(l)) = (hi, lo)
                && h >= l
                && l >= 0
            {
                let count = (h - l + 1) as u32;
                let elem_bits = match &cur_width {
                    Width::Array(_, elem) => {
                        let eb = type_bit_count(elem, &self.struct_layouts).unwrap_or(1);
                        cur_width = Width::Array(count, elem.clone());
                        eb
                    }
                    _ => {
                        cur_width = Width::Bits(count);
                        cur_leaf_ty = None;
                        1
                    }
                };
                let low = (l as u32) * elem_bits;
                let width = count * elem_bits;
                let high = low + width.saturating_sub(1);
                expr = HlsExpr::Slice {
                    expr: Box::new(expr),
                    low,
                    high,
                    ty: ScalarTy::uint(width.max(1)),
                };
            } else {
                self.unsupported(cs.syntax().text_range(), "Non-constant bit slice bounds");
                return None;
            }
        }

        if let Some(fw) = fw_sel {
            let mut exprs = fw.exprs();
            let base_ast = exprs.next()?;
            let width_ast = exprs.next()?;
            let Some(width_i) = self
                .eval_const_i128(&width_ast)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&w| w > 0)
            else {
                self.unsupported(
                    fw.syntax().text_range(),
                    "Fixed-width slice length must be a positive constant",
                );
                return None;
            };
            let is_minus = fw
                .direction()
                .is_some_and(|t| t.kind() == SyntaxKind::MINUS);
            let elem_bits = match &cur_width {
                Width::Array(_, elem) => {
                    let eb = type_bit_count(elem, &self.struct_layouts).unwrap_or(1);
                    cur_width = Width::Array(width_i, elem.clone());
                    eb
                }
                _ => {
                    cur_width = Width::Bits(width_i);
                    cur_leaf_ty = None;
                    1
                }
            };
            let total_w = width_i * elem_bits;
            if let Some(b) = self.eval_const_i128(&base_ast) {
                let lo = if is_minus {
                    b - i128::from(width_i) + 1
                } else {
                    b
                };
                if lo < 0 {
                    self.unsupported(fw.syntax().text_range(), "Bit slice out of range");
                    return None;
                }
                let low = (lo as u32) * elem_bits;
                let high = low + total_w - 1;
                expr = HlsExpr::Slice {
                    expr: Box::new(expr),
                    low,
                    high,
                    ty: ScalarTy::uint(total_w.max(1)),
                };
            } else {
                let base_hir = self.lower_expr(&base_ast)?;
                let mut off = if is_minus {
                    let w = base_hir.ty().total_bits().max(1);
                    HlsExpr::Binary {
                        op: HlsBinOp::Sub,
                        lhs: Box::new(base_hir),
                        rhs: Box::new(HlsExpr::Const {
                            value: u128::from(width_i - 1),
                            ty: ScalarTy::uint(w),
                        }),
                        ty: ScalarTy::uint(w),
                    }
                } else {
                    base_hir
                };
                if elem_bits > 1 {
                    let ow = off.ty().total_bits().saturating_add(16).min(32);
                    off = HlsExpr::Binary {
                        op: HlsBinOp::Mul,
                        lhs: Box::new(off),
                        rhs: Box::new(HlsExpr::Const {
                            value: u128::from(elem_bits),
                            ty: ScalarTy::uint(ow),
                        }),
                        ty: ScalarTy::uint(ow),
                    };
                }
                expr = HlsExpr::DynSlice {
                    expr: Box::new(expr),
                    offset: Box::new(off),
                    width: total_w.max(1),
                    ty: ScalarTy::uint(total_w.max(1)),
                };
            }
        }

        Some((expr, cur_width, cur_leaf_ty))
    }

    fn lower_call_expr(&mut self, call: &ast::CallExpr) -> Option<HlsExpr> {
        let name_node = call.name()?;
        let inst_name = name_node.text();
        let Some(binding) = self.instance_map.get(&inst_name).cloned() else {
            self.unsupported(
                call.syntax().text_range(),
                format!("Unknown HLS instance '{inst_name}'"),
            );
            return None;
        };
        let Some((out_port, out_ty)) = binding.outputs.first() else {
            self.unsupported(
                call.syntax().text_range(),
                format!("HLS instance '{inst_name}' cannot be used as an expression"),
            );
            return None;
        };
        let mut args = Vec::with_capacity(binding.inputs.len());
        for (arg_expr, (port_name, port_ty)) in call.args().zip(&binding.inputs) {
            let h = self.lower_expr_for_ty(&arg_expr, Some(*port_ty))?;
            args.push((port_name.clone(), h));
        }
        Some(HlsExpr::Call {
            instance: inst_name,
            args,
            output_port: out_port.clone(),
            ty: *out_ty,
        })
    }

    fn lower_function_call(
        &mut self,
        fc: &ast::FunctionCall,
        outer_expr: &ast::Expr,
        expected: Option<ScalarTy>,
    ) -> Option<HlsExpr> {
        let raw_fn = fc.function_id()?.text().to_owned();
        let name = raw_fn.strip_prefix('$').unwrap_or(&raw_fn);
        let args: Vec<_> = fc.args().collect();

        match name {
            "signed" => {
                let inner = self.lower_expr(args.first()?)?;
                let ty = match inner.ty() {
                    ScalarTy::Int { width, .. } => ScalarTy::sint(width),
                    ScalarTy::Fixed {
                        int_bits,
                        frac_bits,
                        ..
                    } => ScalarTy::fixed(int_bits, frac_bits, true),
                    ScalarTy::Float(fmt) => ScalarTy::Float(fmt),
                };
                Some(HlsExpr::Cast {
                    expr: Box::new(inner),
                    ty,
                })
            }
            "unsigned" => {
                let inner = self.lower_expr(args.first()?)?;
                let ty = match inner.ty() {
                    ScalarTy::Int { width, .. } => ScalarTy::uint(width),
                    ScalarTy::Fixed {
                        int_bits,
                        frac_bits,
                        ..
                    } => ScalarTy::fixed(int_bits, frac_bits, false),
                    ScalarTy::Float(fmt) => ScalarTy::Float(fmt),
                };
                Some(HlsExpr::Cast {
                    expr: Box::new(inner),
                    ty,
                })
            }
            "to_float" | "to_float16" | "to_bfloat" => {
                let fmt = match name {
                    "to_float" => FloatFormat::Float32,
                    "to_float16" => FloatFormat::Float16,
                    "to_bfloat" => FloatFormat::BFloat16,
                    _ => unreachable!(),
                };
                let dst_ty = ScalarTy::Float(fmt);
                let arg0 = args.first()?;
                if let Some(real_val) = extract_real_literal(arg0) {
                    return Some(HlsExpr::Const {
                        value: fmt.from_f64_bits(real_val),
                        ty: dst_ty,
                    });
                }
                let arg_expected = self.infer_expr_scalar_ty(arg0);
                let inner = self.lower_expr_for_ty(arg0, arg_expected)?;
                if inner.ty() == dst_ty {
                    Some(inner)
                } else {
                    Some(HlsExpr::Cast {
                        expr: Box::new(inner),
                        ty: dst_ty,
                    })
                }
            }
            "to_int" | "to_signed" => {
                let signed = name == "to_signed";
                let width = if let Some(w_expr) = args.get(1) {
                    let Some(w) = self
                        .eval_const_i128(w_expr)
                        .and_then(|v| u32::try_from(v).ok())
                        .filter(|&w| w > 0)
                    else {
                        self.unsupported(
                            fc.syntax().text_range(),
                            format!("`${name}` width must be a positive constant"),
                        );
                        return None;
                    };
                    w
                } else {
                    32
                };
                let arg0 = args.first()?;
                let arg_expected = self
                    .infer_expr_scalar_ty(arg0)
                    .filter(|t| t.is_float())
                    .or(Some(ScalarTy::float32()));
                let inner = self.lower_expr_for_ty(arg0, arg_expected)?;
                Some(HlsExpr::Cast {
                    expr: Box::new(inner),
                    ty: ScalarTy::Int { width, signed },
                })
            }
            "to_fixed" => {
                let Some(int_bits) = args
                    .get(1)
                    .and_then(|e| self.eval_const_i128(e))
                    .and_then(|v| u32::try_from(v).ok())
                else {
                    self.unsupported(
                        fc.syntax().text_range(),
                        "`$to_fixed` int_bits must be a non-negative constant",
                    );
                    return None;
                };
                let Some(frac_bits) = args
                    .get(2)
                    .and_then(|e| self.eval_const_i128(e))
                    .and_then(|v| u32::try_from(v).ok())
                else {
                    self.unsupported(
                        fc.syntax().text_range(),
                        "`$to_fixed` frac_bits must be a non-negative constant",
                    );
                    return None;
                };
                if int_bits.saturating_add(frac_bits) == 0 {
                    self.unsupported(
                        fc.syntax().text_range(),
                        "`$to_fixed` total width must be greater than zero",
                    );
                    return None;
                }
                let arg0 = args.first()?;
                let arg_expected = self
                    .infer_expr_scalar_ty(arg0)
                    .filter(|t| t.is_float())
                    .or(Some(ScalarTy::float32()));
                let inner = self.lower_expr_for_ty(arg0, arg_expected)?;
                Some(HlsExpr::Cast {
                    expr: Box::new(inner),
                    ty: ScalarTy::fixed(int_bits, frac_bits, true),
                })
            }
            "sqrt" => {
                let arg0 = args.first()?;
                let arg_expected = self
                    .infer_expr_scalar_ty(arg0)
                    .filter(|t| t.is_float())
                    .or_else(|| expected.filter(|t| t.is_float()))
                    .or(Some(ScalarTy::float32()));
                let inner = self.lower_expr_for_ty(arg0, arg_expected)?;
                let ty = inner.ty();
                Some(HlsExpr::Unary {
                    op: HlsUnaryOp::Sqrt,
                    expr: Box::new(inner),
                    ty,
                })
            }
            "resize" => {
                let inner = self.lower_expr(args.first()?)?;
                let Some(new_w) = args
                    .get(1)
                    .and_then(|e| self.eval_const_i128(e))
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|&w| w > 0)
                else {
                    self.unsupported(
                        fc.syntax().text_range(),
                        "`$resize` width must be a positive constant",
                    );
                    return None;
                };
                let ty = ScalarTy::Int {
                    width: new_w,
                    signed: inner.ty().is_signed(),
                };
                Some(HlsExpr::Cast {
                    expr: Box::new(inner),
                    ty,
                })
            }
            "flatten" | "build" => {
                let inner = self.lower_expr(args.first()?)?;
                let w = inner.ty().total_bits().max(1);
                Some(HlsExpr::Bitcast {
                    expr: Box::new(inner),
                    ty: ScalarTy::uint(w),
                })
            }
            "reverse" => {
                let inner = self.lower_expr(args.first()?)?;
                let w = inner.ty().total_bits().max(1);
                if w <= 1 {
                    return Some(inner);
                }
                let mut parts = Vec::with_capacity(w as usize);
                for bit in 0..w {
                    parts.push(HlsExpr::Slice {
                        expr: Box::new(inner.clone()),
                        low: bit,
                        high: bit,
                        ty: ScalarTy::uint(1),
                    });
                }
                Some(HlsExpr::Concat {
                    parts,
                    ty: ScalarTy::uint(w),
                })
            }
            "is_sim" => Some(HlsExpr::Const {
                value: u128::from(self.ctx.options.simulation),
                ty: ScalarTy::uint(1),
            }),
            _ => {
                if let Some(info) = self.expr_info(outer_expr)
                    && let Some((bits, w, s)) = self.flatten_const_value(&info.value)
                {
                    return Some(HlsExpr::Const {
                        value: bits,
                        ty: ScalarTy::Int {
                            width: w.max(1),
                            signed: s,
                        },
                    });
                }
                self.unsupported(
                    fc.syntax().text_range(),
                    format!("Unsupported builtin function '${name}' in HLS expression"),
                );
                None
            }
        }
    }

    fn lower_struct_const(&mut self, sc: &ast::StructConst) -> Option<HlsExpr> {
        let names: Vec<String> = sc.struct_type()?.names().map(|n| n.text()).collect();
        let Some(st) = self.resolve_struct_by_path(&names) else {
            self.unsupported(
                sc.syntax().text_range(),
                format!("Unknown struct type '{}'", names.join(".")),
            );
            return None;
        };
        let mut provided: HashMap<String, ast::Expr> = HashMap::new();
        for m in sc.members() {
            if let (Some(n), Some(v)) = (m.name(), m.value()) {
                provided.insert(n.text(), v);
            }
        }
        // Struct packed MSB-first: `members[0]` is MSB, `members.last()` is LSB.
        let mut parts = Vec::with_capacity(st.members.len());
        let mut total_w = 0u32;
        for m in &st.members {
            let m_bits = type_bit_count(&m.width, &self.struct_layouts)
                .unwrap_or(1)
                .max(1);
            let m_ty = ScalarTy::Int {
                width: m_bits,
                signed: m.signed && matches!(m.width, Width::Bits(_)),
            };
            let m_leaf = m.scalar.and_then(hls_scalar_to_hir);
            let val = match provided.get(&m.name) {
                Some(e) => {
                    let h =
                        self.lower_expr_for_width(e, &m.width, m_leaf, m_leaf.or(Some(m_ty)))?;
                    if h.ty() == m_ty {
                        h
                    } else if h.ty().is_float() || h.ty().is_fixed() {
                        HlsExpr::Bitcast {
                            expr: Box::new(h),
                            ty: m_ty,
                        }
                    } else {
                        HlsExpr::Cast {
                            expr: Box::new(h),
                            ty: m_ty,
                        }
                    }
                }
                None => HlsExpr::Const { value: 0, ty: m_ty },
            };
            total_w += m_bits;
            parts.push(val);
        }
        Some(HlsExpr::Concat {
            parts,
            ty: ScalarTy::uint(total_w.max(1)),
        })
    }

    fn lower_prefix_expr(&mut self, prefix: &ast::PrefixExpr) -> Option<HlsExpr> {
        let op = prefix.op()?;
        let operand_ast = prefix.operand()?;
        let inferred = (op == ast::PrefixOp::Negate)
            .then(|| self.infer_expr_scalar_ty(&operand_ast))
            .flatten();
        let operand = self.lower_expr_for_ty(&operand_ast, inferred)?;
        let op_ty = operand.ty();
        let (hir_op, ty) = match op {
            ast::PrefixOp::Not => (HlsUnaryOp::Not, ScalarTy::uint(1)),
            ast::PrefixOp::Invert => (
                HlsUnaryOp::BitNot,
                ScalarTy::uint(op_ty.total_bits().max(1)),
            ),
            ast::PrefixOp::Negate => {
                let res_ty = match op_ty {
                    ScalarTy::Fixed {
                        int_bits,
                        frac_bits,
                        ..
                    } => ScalarTy::fixed(int_bits, frac_bits, true),
                    ScalarTy::Int { width, .. } => ScalarTy::sint(width.max(1)),
                    ScalarTy::Float(fmt) => ScalarTy::Float(fmt),
                };
                (HlsUnaryOp::Neg, res_ty)
            }
            ast::PrefixOp::ReduceAnd => (HlsUnaryOp::ReduceAnd, ScalarTy::uint(1)),
            ast::PrefixOp::ReduceOr => (HlsUnaryOp::ReduceOr, ScalarTy::uint(1)),
            ast::PrefixOp::ReduceXor => (HlsUnaryOp::ReduceXor, ScalarTy::uint(1)),
        };
        Some(HlsExpr::Unary {
            op: hir_op,
            expr: Box::new(operand),
            ty,
        })
    }

    fn lower_bin_expr(
        &mut self,
        bin: &ast::BinExpr,
        outer_expr: &ast::Expr,
        expected: Option<ScalarTy>,
    ) -> Option<HlsExpr> {
        let op = bin.op()?;
        let lhs_ast = bin.lhs()?;
        let rhs_ast = bin.rhs()?;
        let lhs_inferred = self.infer_expr_scalar_ty(&lhs_ast);
        let rhs_inferred = self.infer_expr_scalar_ty(&rhs_ast);
        let child_expected = lhs_inferred.or(rhs_inferred).or(expected).or_else(|| {
            (expr_contains_real_literal(&lhs_ast) || expr_contains_real_literal(&rhs_ast))
                .then_some(ScalarTy::float32())
        });
        let lhs = self.lower_expr_for_ty(&lhs_ast, lhs_inferred.or(child_expected))?;
        let rhs = self.lower_expr_for_ty(&rhs_ast, rhs_inferred.or(child_expected))?;
        let lt = lhs.ty();
        let rt = rhs.ty();

        let hir_op = match op {
            ast::BinOp::Add => HlsBinOp::Add,
            ast::BinOp::Subtract => HlsBinOp::Sub,
            ast::BinOp::Multiply => HlsBinOp::Mul,
            ast::BinOp::Divide => HlsBinOp::Div,
            ast::BinOp::ShiftLeft | ast::BinOp::ShiftLeftArithmetic => HlsBinOp::Shl,
            ast::BinOp::ShiftRight => HlsBinOp::Shr,
            ast::BinOp::ShiftRightArithmetic => HlsBinOp::Sar,
            ast::BinOp::BitAnd => HlsBinOp::BitAnd,
            ast::BinOp::BitOr => HlsBinOp::BitOr,
            ast::BinOp::BitXor => HlsBinOp::BitXor,
            ast::BinOp::Equal => HlsBinOp::Eq,
            ast::BinOp::NotEqual => HlsBinOp::Neq,
            ast::BinOp::LessThan => HlsBinOp::Lt,
            ast::BinOp::LessEqual => HlsBinOp::Le,
            ast::BinOp::GreaterThan => HlsBinOp::Gt,
            ast::BinOp::GreaterEqual => HlsBinOp::Ge,
            ast::BinOp::LogicalAnd => HlsBinOp::LogAnd,
            ast::BinOp::LogicalOr => HlsBinOp::LogOr,
        };

        let ty = match hir_op {
            HlsBinOp::Eq
            | HlsBinOp::Neq
            | HlsBinOp::Lt
            | HlsBinOp::Le
            | HlsBinOp::Gt
            | HlsBinOp::Ge
            | HlsBinOp::LogAnd
            | HlsBinOp::LogOr => ScalarTy::uint(1),
            HlsBinOp::Add | HlsBinOp::Sub | HlsBinOp::Mul | HlsBinOp::Div
                if lt.is_float() || rt.is_float() =>
            {
                let fmt = lt
                    .float_format()
                    .or_else(|| rt.float_format())
                    .unwrap_or(FloatFormat::Float32);
                ScalarTy::Float(fmt)
            }
            HlsBinOp::Add | HlsBinOp::Sub if lt.is_fixed() || rt.is_fixed() => {
                let int_bits = lt.int_bits().max(rt.int_bits()).saturating_add(1);
                let frac_bits = lt.frac_bits().max(rt.frac_bits());
                ScalarTy::fixed(int_bits, frac_bits, lt.is_signed() || rt.is_signed())
            }
            HlsBinOp::Mul if lt.is_fixed() || rt.is_fixed() => {
                let int_bits = lt.int_bits().saturating_add(rt.int_bits());
                let frac_bits = lt.frac_bits().max(rt.frac_bits());
                ScalarTy::fixed(int_bits, frac_bits, lt.is_signed() || rt.is_signed())
            }
            HlsBinOp::Div if lt.is_fixed() || rt.is_fixed() => {
                let int_bits = lt.int_bits().saturating_add(rt.frac_bits());
                let frac_bits = lt.frac_bits().max(rt.frac_bits());
                ScalarTy::fixed(int_bits, frac_bits, lt.is_signed() || rt.is_signed())
            }
            _ => {
                let inferred_w = self
                    .expr_info(outer_expr)
                    .and_then(|info| info.width().bit_count())
                    .and_then(|b| u32::try_from(b).ok())
                    .filter(|&w| w > 0);
                let lw = lt.total_bits().max(1);
                let rw = rt.total_bits().max(1);
                let w = inferred_w.unwrap_or(match hir_op {
                    HlsBinOp::Add | HlsBinOp::Sub => lw.max(rw).saturating_add(1),
                    HlsBinOp::Mul => lw.saturating_add(rw),
                    HlsBinOp::Div | HlsBinOp::Mod | HlsBinOp::Shr | HlsBinOp::Sar => lw,
                    HlsBinOp::Shl => lw.saturating_add(rw),
                    _ => lw.max(rw),
                });
                let signed = match hir_op {
                    HlsBinOp::Shl | HlsBinOp::Shr | HlsBinOp::Sar => lt.is_signed(),
                    HlsBinOp::BitAnd | HlsBinOp::BitOr | HlsBinOp::BitXor => false,
                    _ => lt.is_signed() && rt.is_signed(),
                };
                ScalarTy::Int {
                    width: w.max(1),
                    signed,
                }
            }
        };

        Some(HlsExpr::Binary {
            op: hir_op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
            ty,
        })
    }

    fn lower_ternary_expr(
        &mut self,
        tern: &ast::TernaryExpr,
        expected: Option<ScalarTy>,
    ) -> Option<HlsExpr> {
        let cond = self.lower_expr(&tern.condition()?)?;
        let tru_ast = tern.then_expr()?;
        let fal_ast = tern.else_expr()?;
        let tru_inferred = self.infer_expr_scalar_ty(&tru_ast);
        let fal_inferred = self.infer_expr_scalar_ty(&fal_ast);
        let branch_expected = tru_inferred.or(fal_inferred).or(expected).or_else(|| {
            (expr_contains_real_literal(&tru_ast) || expr_contains_real_literal(&fal_ast))
                .then_some(ScalarTy::float32())
        });
        let tru = self.lower_expr_for_ty(&tru_ast, tru_inferred.or(branch_expected))?;
        let fal = self.lower_expr_for_ty(&fal_ast, fal_inferred.or(branch_expected))?;
        let tt = tru.ty();
        let ft = fal.ty();
        let ty = if let Some(fmt) = tt.float_format().or_else(|| ft.float_format()) {
            ScalarTy::Float(fmt)
        } else if tt.is_fixed() || ft.is_fixed() {
            ScalarTy::fixed(
                tt.int_bits().max(ft.int_bits()),
                tt.frac_bits().max(ft.frac_bits()),
                tt.is_signed() || ft.is_signed(),
            )
        } else {
            ScalarTy::Int {
                width: tt.total_bits().max(ft.total_bits()).max(1),
                signed: tt.is_signed() && ft.is_signed(),
            }
        };
        Some(HlsExpr::Ternary {
            cond: Box::new(cond),
            tru: Box::new(tru),
            fal: Box::new(fal),
            ty,
        })
    }
}

enum SignalPart {
    Name(String),
    Selection(ast::BitSelection),
}

fn collect_signal_parts(signal: &ast::Signal) -> Vec<SignalPart> {
    signal
        .syntax()
        .children()
        .filter_map(|child| {
            if let Some(name) = ast::Name::cast(child.clone()) {
                Some(SignalPart::Name(name.text()))
            } else {
                ast::BitSelection::cast(child).map(SignalPart::Selection)
            }
        })
        .collect()
}

fn hls_scalar_to_hir(scalar: HlsScalarType) -> Option<ScalarTy> {
    match scalar {
        HlsScalarType::Float {
            exp_bits,
            mant_bits,
        } => FloatFormat::from_exp_mant(exp_bits, mant_bits).map(ScalarTy::Float),
        HlsScalarType::Fixed {
            int_bits,
            frac_bits,
            signed,
        } => Some(ScalarTy::fixed(int_bits, frac_bits, signed)),
        HlsScalarType::Int { .. } => None,
    }
}

const fn float_format_from_ast(kind: ast::FloatKind) -> FloatFormat {
    match kind {
        ast::FloatKind::Float32 => FloatFormat::Float32,
        ast::FloatKind::Float16 => FloatFormat::Float16,
        ast::FloatKind::BFloat16 => FloatFormat::BFloat16,
    }
}

fn expr_contains_real_literal(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::Literal(lit) => lit.token().is_some_and(|t| t.kind() == SyntaxKind::REAL),
        ast::Expr::Group(g) => g.expr().is_some_and(|e| expr_contains_real_literal(&e)),
        ast::Expr::Prefix(p) => p.operand().is_some_and(|e| expr_contains_real_literal(&e)),
        ast::Expr::Bin(b) => {
            b.lhs().is_some_and(|e| expr_contains_real_literal(&e))
                || b.rhs().is_some_and(|e| expr_contains_real_literal(&e))
        }
        ast::Expr::Ternary(t) => {
            t.then_expr()
                .is_some_and(|e| expr_contains_real_literal(&e))
                || t.else_expr()
                    .is_some_and(|e| expr_contains_real_literal(&e))
        }
        ast::Expr::FunctionCall(fc) => {
            let raw = fc
                .function_id()
                .map(|t| t.text().to_owned())
                .unwrap_or_default();
            raw.strip_prefix('$').unwrap_or(&raw) == "sqrt"
                && fc
                    .args()
                    .next()
                    .is_some_and(|a| expr_contains_real_literal(&a))
        }
        _ => false,
    }
}

/// Extracts and folds a constant real expression (`0.5`, `-1.25`, `1.0 + 3.0`, `1e-5`).
fn extract_real_literal(expr: &ast::Expr) -> Option<f64> {
    fn eval_real(expr: &ast::Expr) -> Option<(f64, bool)> {
        match expr {
            ast::Expr::Group(g) => eval_real(&g.expr()?),
            ast::Expr::Prefix(p) if p.op() == Some(ast::PrefixOp::Negate) => {
                let (v, saw_real) = eval_real(&p.operand()?)?;
                Some((-v, saw_real))
            }
            ast::Expr::Literal(lit) => {
                let tok = lit.token()?;
                match tok.kind() {
                    SyntaxKind::REAL => {
                        Some((tok.text().replace('_', "").parse::<f64>().ok()?, true))
                    }
                    SyntaxKind::INT => {
                        Some((tok.text().replace('_', "").parse::<f64>().ok()?, false))
                    }
                    _ => None,
                }
            }
            ast::Expr::Bin(bin) => {
                let (l, l_real) = eval_real(&bin.lhs()?)?;
                let (r, r_real) = eval_real(&bin.rhs()?)?;
                let v = match bin.op()? {
                    ast::BinOp::Add => l + r,
                    ast::BinOp::Subtract => l - r,
                    ast::BinOp::Multiply => l * r,
                    ast::BinOp::Divide => l / r,
                    _ => return None,
                };
                Some((v, l_real || r_real))
            }
            _ => None,
        }
    }

    eval_real(expr).and_then(|(v, saw_real)| (saw_real && v.is_finite()).then_some(v))
}

pub(super) fn sign_extend_u128(val: u128, width: u32) -> Option<i128> {
    if width == 0 {
        Some(0)
    } else if width > 128 {
        i128::try_from(val).ok()
    } else if width == 128 {
        Some(val as i128)
    } else {
        let shift = 128 - width;
        Some(((val << shift) as i128) >> shift)
    }
}

/// Parses a Lucid numeric literal (`8hFF`, `8shFF`, `16d10`, `sd8`, `4sb0010`, `42`) into
/// `(raw_bits, width, signed)`.
fn parse_literal_value(text: &str, kind: SyntaxKind) -> Option<(u128, u32, bool)> {
    match kind {
        SyntaxKind::INT => {
            let big = BigInt::parse_bytes(text.as_bytes(), 10)?;
            let val = big.to_u128()?;
            let w = (big.bits() as u32).max(1);
            Some((val, w, false))
        }
        SyntaxKind::HEX | SyntaxKind::BIN | SyntaxKind::DEC => {
            let (sep, radix) = match kind {
                SyntaxKind::HEX => ('h', 16),
                SyntaxKind::BIN => ('b', 2),
                SyntaxKind::DEC => ('d', 10),
                _ => unreachable!(),
            };
            let idx = text.find(|c: char| c.eq_ignore_ascii_case(&sep))?;
            let (prefix, signed) = match text[..idx].strip_suffix('s') {
                Some(prefix) => (prefix, true),
                None => (&text[..idx], false),
            };
            let digits = &text[idx + 1..];
            let clean_digits: String = digits
                .chars()
                .map(|c| match c {
                    'x' | 'X' | 'z' | 'Z' => '0',
                    other => other,
                })
                .collect();
            let raw_val = u128::from_str_radix(&clean_digits, radix).ok()?;
            let width = if !prefix.is_empty() {
                prefix.parse::<u32>().ok()?
            } else {
                match radix {
                    2 => clean_digits.len() as u32,
                    16 => (clean_digits.len() as u32).saturating_mul(4),
                    _ => {
                        if raw_val == 0 {
                            1
                        } else {
                            let min_unsigned = 128 - raw_val.leading_zeros();
                            if signed {
                                min_unsigned.saturating_add(1)
                            } else {
                                min_unsigned
                            }
                        }
                    }
                }
            };
            let width = width.max(1);
            let val = if width < 128 {
                raw_val & ((1u128 << width) - 1)
            } else {
                raw_val
            };
            Some((val, width, signed))
        }
        _ => None,
    }
}
