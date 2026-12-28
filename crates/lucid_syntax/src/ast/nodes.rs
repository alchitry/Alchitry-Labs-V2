use crate::{SyntaxKind, SyntaxNode, SyntaxToken};

use super::{AstNode, support};

ast_node!(SourceFile, SOURCE_FILE);
ast_node!(Global, GLOBAL);
ast_node!(Module, MODULE);
ast_node!(HlsModule, HLS_MODULE);
ast_node!(Attribute, ATTRIBUTE);
ast_node!(AttrArg, ATTR_ARG);
ast_node!(FixedType, FIXED_TYPE);
ast_node!(FloatType, FLOAT_TYPE);
ast_node!(ParamList, PARAM_LIST);
ast_node!(ParamDec, PARAM_DEC);
ast_node!(ParamDefault, PARAM_DEFAULT);
ast_node!(ParamConstraint, PARAM_CONSTRAINT);
ast_node!(PortList, PORT_LIST);
ast_node!(PortDec, PORT_DEC);
ast_node!(PortDirection, PORT_DIRECTION);
ast_node!(SignalWidth, SIGNAL_WIDTH);
ast_node!(ArraySize, ARRAY_SIZE);
ast_node!(StructType, STRUCT_TYPE);
ast_node!(StructConst, STRUCT_CONST);
ast_node!(StructMemberConst, STRUCT_MEMBER_CONST);
ast_node!(ModuleBody, MODULE_BODY);
ast_node!(HlsBody, HLS_BODY);
ast_node!(ConstDec, CONST_DEC);
ast_node!(SigDec, SIG_DEC);
ast_node!(VarDec, VAR_DEC);
ast_node!(MemDec, MEM_DEC);
ast_node!(DffDec, DFF_DEC);
ast_node!(EnumDec, ENUM_DEC);
ast_node!(ModuleInst, MODULE_INST);
ast_node!(InstCons, INST_CONS);
ast_node!(ConList, CON_LIST);
ast_node!(SigCon, SIG_CON);
ast_node!(ParamCon, PARAM_CON);
ast_node!(AssignBlock, ASSIGN_BLOCK);
ast_node!(StructDec, STRUCT_DEC);
ast_node!(StructMember, STRUCT_MEMBER);
ast_node!(AlwaysBlock, ALWAYS_BLOCK);
ast_node!(Block, BLOCK);
ast_node!(AssignStat, ASSIGN_STAT);
ast_node!(CaseStat, CASE_STAT);
ast_node!(CaseElem, CASE_ELEM);
ast_node!(CaseBlock, CASE_BLOCK);
ast_node!(CaseJunk, CASE_JUNK);
ast_node!(IfStat, IF_STAT);
ast_node!(ElseStat, ELSE_STAT);
ast_node!(RepeatStat, REPEAT_STAT);
ast_node!(WhileStat, WHILE_STAT);
ast_node!(ForStat, FOR_STAT);
ast_node!(ParStat, PAR_STAT);
ast_node!(FunctionStat, FUNCTION_STAT);
ast_node!(CallStat, CALL_STAT);
ast_node!(Signal, SIGNAL);
ast_node!(BitSelection, BIT_SELECTION);
ast_node!(ArrayIndex, ARRAY_INDEX);
ast_node!(BitSelectorConst, BIT_SELECTOR_CONST);
ast_node!(BitSelectorFixWidth, BIT_SELECTOR_FIX_WIDTH);
ast_node!(Name, NAME);
ast_node!(FunctionCall, FUNCTION_CALL);
ast_node!(CallExpr, CALL_EXPR);
ast_node!(Literal, LITERAL);
ast_node!(GroupExpr, GROUP_EXPR);
ast_node!(ConcatExpr, CONCAT_EXPR);
ast_node!(DupExpr, DUP_EXPR);
ast_node!(ArrayExpr, ARRAY_EXPR);
ast_node!(PrefixExpr, PREFIX_EXPR);
ast_node!(BinExpr, BIN_EXPR);
ast_node!(TernaryExpr, TERNARY_EXPR);
ast_node!(ErrorNode, ERROR);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HlsKind {
    Module,
    Pipeline,
}

ast_enum!(Item {
    Global(Global, GLOBAL),
    Module(Module, MODULE),
    HlsModule(HlsModule, HLS_MODULE),
});

ast_enum!(GlobalStat {
    Const(ConstDec, CONST_DEC),
    Enum(EnumDec, ENUM_DEC),
    Struct(StructDec, STRUCT_DEC),
});

ast_enum!(Stat {
    Const(ConstDec, CONST_DEC),
    Sig(SigDec, SIG_DEC),
    Enum(EnumDec, ENUM_DEC),
    Dff(DffDec, DFF_DEC),
    ModuleInst(ModuleInst, MODULE_INST),
    AssignBlock(AssignBlock, ASSIGN_BLOCK),
    Always(AlwaysBlock, ALWAYS_BLOCK),
    Struct(StructDec, STRUCT_DEC),
});

ast_enum!(AlwaysStat {
    Assign(AssignStat, ASSIGN_STAT),
    Case(CaseStat, CASE_STAT),
    If(IfStat, IF_STAT),
    Repeat(RepeatStat, REPEAT_STAT),
    Function(FunctionStat, FUNCTION_STAT),
    Sig(SigDec, SIG_DEC),
});

ast_enum!(HlsStat {
    Const(ConstDec, CONST_DEC),
    Enum(EnumDec, ENUM_DEC),
    Struct(StructDec, STRUCT_DEC),
    Sig(SigDec, SIG_DEC),
    Var(VarDec, VAR_DEC),
    Mem(MemDec, MEM_DEC),
    ModuleInst(ModuleInst, MODULE_INST),
    Assign(AssignStat, ASSIGN_STAT),
    Call(CallStat, CALL_STAT),
    Function(FunctionStat, FUNCTION_STAT),
    If(IfStat, IF_STAT),
    Case(CaseStat, CASE_STAT),
    Repeat(RepeatStat, REPEAT_STAT),
    While(WhileStat, WHILE_STAT),
    For(ForStat, FOR_STAT),
    Par(ParStat, PAR_STAT),
    Block(Block, BLOCK),
});

ast_enum!(Connection {
    Sig(SigCon, SIG_CON),
    Param(ParamCon, PARAM_CON),
});

ast_enum!(Expr {
    Signal(Signal, SIGNAL),
    Literal(Literal, LITERAL),
    StructConst(StructConst, STRUCT_CONST),
    FunctionCall(FunctionCall, FUNCTION_CALL),
    Call(CallExpr, CALL_EXPR),
    Group(GroupExpr, GROUP_EXPR),
    Concat(ConcatExpr, CONCAT_EXPR),
    Dup(DupExpr, DUP_EXPR),
    Array(ArrayExpr, ARRAY_EXPR),
    Prefix(PrefixExpr, PREFIX_EXPR),
    Bin(BinExpr, BIN_EXPR),
    Ternary(TernaryExpr, TERNARY_EXPR),
});

fn name_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    support::tokens(node).find(|token| {
        matches!(
            token.kind(),
            SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID
        )
    })
}

impl Name {
    pub fn text(&self) -> String {
        name_token(self.syntax())
            .map(|token| token.text().to_owned())
            .unwrap_or_default()
    }
}

impl SourceFile {
    pub fn items(&self) -> impl Iterator<Item = Item> + '_ {
        support::children_enum(self.syntax(), Item::cast)
    }
}

impl Global {
    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn stats(&self) -> impl Iterator<Item = GlobalStat> + '_ {
        support::children_enum(self.syntax(), GlobalStat::cast)
    }
}

impl Module {
    pub fn attributes(&self) -> impl Iterator<Item = Attribute> + '_ {
        support::children(self.syntax())
    }

    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn param_list(&self) -> Option<ParamList> {
        support::child(self.syntax())
    }

    pub fn port_list(&self) -> Option<PortList> {
        support::child(self.syntax())
    }

    pub fn body(&self) -> Option<ModuleBody> {
        support::child(self.syntax())
    }
}

impl HlsModule {
    pub fn attributes(&self) -> impl Iterator<Item = Attribute> + '_ {
        support::children(self.syntax())
    }

    pub fn kind(&self) -> HlsKind {
        if self.is_pipeline() {
            HlsKind::Pipeline
        } else {
            HlsKind::Module
        }
    }

    pub fn is_pipeline(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::PIPELINE_KW).is_some()
    }

    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn param_list(&self) -> Option<ParamList> {
        support::child(self.syntax())
    }

    pub fn port_list(&self) -> Option<PortList> {
        support::child(self.syntax())
    }

    pub fn body(&self) -> Option<HlsBody> {
        support::child(self.syntax())
    }
}

impl Attribute {
    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn args(&self) -> impl Iterator<Item = AttrArg> + '_ {
        support::children(self.syntax())
    }

    pub fn has_args(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::L_PAREN).is_some()
    }

    /// Raw text inside the outermost `(...)` of an attribute, if present.
    pub fn args_text(&self) -> Option<String> {
        let mut inside = false;
        let mut depth = 0usize;
        let mut out = String::new();
        for element in self.syntax().descendants_with_tokens() {
            let Some(token) = element.into_token() else {
                continue;
            };
            match token.kind() {
                SyntaxKind::L_PAREN => {
                    if inside {
                        depth += 1;
                        out.push_str(token.text());
                    } else {
                        inside = true;
                        depth = 1;
                    }
                }
                SyntaxKind::R_PAREN if inside => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(out.trim().to_owned());
                    }
                    out.push_str(token.text());
                }
                _ if inside => {
                    out.push_str(token.text());
                }
                _ => {}
            }
        }
        None
    }
}

impl AttrArg {
    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn value(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl FixedType {
    pub fn int_bits(&self) -> Option<Expr> {
        support::children_enum(self.syntax(), Expr::cast).next()
    }

    pub fn frac_bits(&self) -> Option<Expr> {
        support::children_enum(self.syntax(), Expr::cast).nth(1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatKind {
    Float32,
    Float16,
    BFloat16,
}

impl FloatKind {
    pub const fn width(self) -> u32 {
        match self {
            Self::Float32 => 32,
            Self::Float16 | Self::BFloat16 => 16,
        }
    }

    pub const fn exp_bits(self) -> u8 {
        match self {
            Self::Float32 | Self::BFloat16 => 8,
            Self::Float16 => 5,
        }
    }

    pub const fn mant_bits(self) -> u8 {
        match self {
            Self::Float32 => 23,
            Self::Float16 => 10,
            Self::BFloat16 => 7,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Float32 => "float32",
            Self::Float16 => "float16",
            Self::BFloat16 => "bfloat16",
        }
    }
}

impl FloatType {
    pub fn kind(&self) -> Option<FloatKind> {
        if support::token(self.syntax(), SyntaxKind::FLOAT32_KW).is_some() {
            Some(FloatKind::Float32)
        } else if support::token(self.syntax(), SyntaxKind::FLOAT16_KW).is_some() {
            Some(FloatKind::Float16)
        } else if support::token(self.syntax(), SyntaxKind::BFLOAT16_KW).is_some() {
            Some(FloatKind::BFloat16)
        } else {
            None
        }
    }
}

impl ParamList {
    pub fn params(&self) -> impl Iterator<Item = ParamDec> + '_ {
        support::children(self.syntax())
    }
}

impl ParamDec {
    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn default(&self) -> Option<ParamDefault> {
        support::child(self.syntax())
    }

    pub fn constraint(&self) -> Option<ParamConstraint> {
        support::child(self.syntax())
    }
}

impl ParamDefault {
    pub fn expr(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl ParamConstraint {
    pub fn expr(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl PortList {
    pub fn ports(&self) -> impl Iterator<Item = PortDec> + '_ {
        support::children(self.syntax())
    }
}

impl PortDec {
    pub fn is_signed(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::SIGNED_KW).is_some()
    }

    pub fn fixed_type(&self) -> Option<FixedType> {
        support::child(self.syntax())
    }

    pub fn float_type(&self) -> Option<FloatType> {
        support::child(self.syntax())
    }

    pub fn is_stream(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::STREAM_KW).is_some()
    }

    pub fn is_mem(&self) -> bool {
        self.direction().is_some_and(|dir| dir.is_mem())
    }

    pub fn direction(&self) -> Option<PortDirection> {
        support::child(self.syntax())
    }

    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn width(&self) -> Option<SignalWidth> {
        support::child(self.syntax())
    }
}

impl PortDirection {
    pub fn token(&self) -> Option<SyntaxToken> {
        support::tokens(self.syntax()).find(|token| {
            matches!(
                token.kind(),
                SyntaxKind::INPUT_KW
                    | SyntaxKind::OUTPUT_KW
                    | SyntaxKind::INOUT_KW
                    | SyntaxKind::MEM_KW
            )
        })
    }

    pub fn is_mem(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::MEM_KW).is_some()
    }
}

impl SignalWidth {
    pub fn array_sizes(&self) -> impl Iterator<Item = ArraySize> + '_ {
        support::children(self.syntax())
    }

    pub fn struct_type(&self) -> Option<StructType> {
        support::child(self.syntax())
    }
}

impl ArraySize {
    pub fn expr(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl StructType {
    pub fn names(&self) -> impl Iterator<Item = Name> + '_ {
        support::children(self.syntax())
    }
}

impl StructConst {
    pub fn struct_type(&self) -> Option<StructType> {
        support::child(self.syntax())
    }

    pub fn members(&self) -> impl Iterator<Item = StructMemberConst> + '_ {
        support::children(self.syntax())
    }
}

impl StructMemberConst {
    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn value(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl ModuleBody {
    pub fn stats(&self) -> impl Iterator<Item = Stat> + '_ {
        support::children_enum(self.syntax(), Stat::cast)
    }
}

impl HlsBody {
    pub fn stats(&self) -> impl Iterator<Item = HlsStat> + '_ {
        support::children_enum(self.syntax(), HlsStat::cast)
    }
}

impl ConstDec {
    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn value(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl SigDec {
    pub fn is_signed(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::SIGNED_KW).is_some()
    }

    pub fn fixed_type(&self) -> Option<FixedType> {
        support::child(self.syntax())
    }

    pub fn float_type(&self) -> Option<FloatType> {
        support::child(self.syntax())
    }

    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn width(&self) -> Option<SignalWidth> {
        support::child(self.syntax())
    }

    pub fn init(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl VarDec {
    pub fn is_signed(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::SIGNED_KW).is_some()
    }

    pub fn fixed_type(&self) -> Option<FixedType> {
        support::child(self.syntax())
    }

    pub fn float_type(&self) -> Option<FloatType> {
        support::child(self.syntax())
    }

    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn width(&self) -> Option<SignalWidth> {
        support::child(self.syntax())
    }

    pub fn init(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl MemDec {
    pub fn is_signed(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::SIGNED_KW).is_some()
    }

    pub fn fixed_type(&self) -> Option<FixedType> {
        support::child(self.syntax())
    }

    pub fn float_type(&self) -> Option<FloatType> {
        support::child(self.syntax())
    }

    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn width(&self) -> Option<SignalWidth> {
        support::child(self.syntax())
    }

    pub fn init(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl DffDec {
    pub fn attributes(&self) -> impl Iterator<Item = Attribute> + '_ {
        support::children(self.syntax())
    }

    pub fn is_signed(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::SIGNED_KW).is_some()
    }

    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn width(&self) -> Option<SignalWidth> {
        support::child(self.syntax())
    }

    pub fn inst_cons(&self) -> Option<InstCons> {
        support::child(self.syntax())
    }
}

impl EnumDec {
    pub fn name(&self) -> Option<Name> {
        support::children(self.syntax()).next()
    }

    pub fn variants(&self) -> impl Iterator<Item = Name> + '_ {
        support::children(self.syntax()).skip(1)
    }
}

impl ModuleInst {
    pub fn attributes(&self) -> impl Iterator<Item = Attribute> + '_ {
        support::children(self.syntax())
    }

    pub fn module_name(&self) -> Option<Name> {
        support::children(self.syntax()).next()
    }

    pub fn name(&self) -> Option<Name> {
        support::children(self.syntax()).nth(1)
    }

    pub fn array_sizes(&self) -> impl Iterator<Item = ArraySize> + '_ {
        support::children(self.syntax())
    }

    pub fn inst_cons(&self) -> Option<InstCons> {
        support::child(self.syntax())
    }
}

impl InstCons {
    pub fn connections(&self) -> impl Iterator<Item = Connection> + '_ {
        support::children_enum(self.syntax(), Connection::cast)
    }
}

impl ConList {
    pub fn connections(&self) -> impl Iterator<Item = Connection> + '_ {
        support::children_enum(self.syntax(), Connection::cast)
    }
}

impl SigCon {
    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    /// Whether the connection has a parenthesized value, e.g. `.clk(clk)` or `.clk()`.
    pub fn has_parens(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::L_PAREN).is_some()
    }

    pub fn value(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl ParamCon {
    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    /// Whether the connection has a parenthesized value, e.g. `#SIZE(8)` or `#SIZE()`.
    pub fn has_parens(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::L_PAREN).is_some()
    }

    pub fn value(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl AssignBlock {
    pub fn con_list(&self) -> Option<ConList> {
        support::child(self.syntax())
    }

    pub fn module_instances(&self) -> impl Iterator<Item = ModuleInst> + '_ {
        support::children(self.syntax())
    }

    pub fn dff_declarations(&self) -> impl Iterator<Item = DffDec> + '_ {
        support::children(self.syntax())
    }

    pub fn nested_blocks(&self) -> impl Iterator<Item = AssignBlock> + '_ {
        support::children(self.syntax())
    }
}

impl StructDec {
    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn members(&self) -> impl Iterator<Item = StructMember> + '_ {
        support::children(self.syntax())
    }
}

impl StructMember {
    pub fn is_signed(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::SIGNED_KW).is_some()
    }

    pub fn fixed_type(&self) -> Option<FixedType> {
        support::child(self.syntax())
    }

    pub fn float_type(&self) -> Option<FloatType> {
        support::child(self.syntax())
    }

    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn width(&self) -> Option<SignalWidth> {
        support::child(self.syntax())
    }
}

impl AlwaysBlock {
    pub fn block(&self) -> Option<Block> {
        support::child(self.syntax())
    }
}

impl Block {
    pub fn statements(&self) -> impl Iterator<Item = AlwaysStat> + '_ {
        support::children_enum(self.syntax(), AlwaysStat::cast)
    }

    pub fn hls_statements(&self) -> impl Iterator<Item = HlsStat> + '_ {
        support::children_enum(self.syntax(), HlsStat::cast)
    }
}

impl AssignStat {
    pub fn target(&self) -> Option<Signal> {
        support::child(self.syntax())
    }

    pub fn value(&self) -> Option<Expr> {
        support::children_enum(self.syntax(), Expr::cast).nth(1)
    }
}

impl CaseStat {
    pub fn expr(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }

    pub fn elements(&self) -> impl Iterator<Item = CaseElem> + '_ {
        support::children(self.syntax())
    }
}

impl CaseElem {
    pub fn is_default(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::DEFAULT_KW).is_some()
    }

    pub fn expr(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }

    pub fn block(&self) -> Option<CaseBlock> {
        support::child(self.syntax())
    }
}

impl CaseBlock {
    pub fn statements(&self) -> impl Iterator<Item = AlwaysStat> + '_ {
        support::children_enum(self.syntax(), AlwaysStat::cast)
    }

    pub fn hls_statements(&self) -> impl Iterator<Item = HlsStat> + '_ {
        support::children_enum(self.syntax(), HlsStat::cast)
    }

    pub fn junk(&self) -> Option<CaseJunk> {
        support::child(self.syntax())
    }
}

impl IfStat {
    pub fn condition(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }

    pub fn then_block(&self) -> Option<Block> {
        support::child(self.syntax())
    }

    pub fn else_stat(&self) -> Option<ElseStat> {
        support::child(self.syntax())
    }
}

impl ElseStat {
    pub fn block(&self) -> Option<Block> {
        support::child(self.syntax())
    }

    pub fn if_stat(&self) -> Option<IfStat> {
        support::child(self.syntax())
    }
}

impl RepeatStat {
    pub fn expressions(&self) -> impl Iterator<Item = Expr> + '_ {
        support::children_enum(self.syntax(), Expr::cast)
    }

    pub fn block(&self) -> Option<Block> {
        support::child(self.syntax())
    }
}

impl WhileStat {
    pub fn attributes(&self) -> impl Iterator<Item = Attribute> + '_ {
        support::children(self.syntax())
    }

    pub fn condition(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }

    pub fn block(&self) -> Option<Block> {
        support::child(self.syntax())
    }
}

impl ForStat {
    pub fn attributes(&self) -> impl Iterator<Item = Attribute> + '_ {
        support::children(self.syntax())
    }

    pub fn is_pipelined(&self) -> bool {
        support::token(self.syntax(), SyntaxKind::PIPELINE_KW).is_some()
    }

    pub fn expressions(&self) -> impl Iterator<Item = Expr> + '_ {
        support::children_enum(self.syntax(), Expr::cast)
    }

    pub fn block(&self) -> Option<Block> {
        support::child(self.syntax())
    }
}

impl ParStat {
    pub fn block(&self) -> Option<Block> {
        support::child(self.syntax())
    }
}

impl FunctionStat {
    pub fn call(&self) -> Option<FunctionCall> {
        support::child(self.syntax())
    }
}

impl CallStat {
    pub fn call(&self) -> Option<CallExpr> {
        support::child(self.syntax())
    }
}

impl Signal {
    pub fn name(&self) -> Option<Name> {
        support::children(self.syntax()).next()
    }

    pub fn names(&self) -> impl Iterator<Item = Name> + '_ {
        support::children(self.syntax())
    }

    pub fn bit_selection(&self) -> Option<BitSelection> {
        support::child(self.syntax())
    }
}

impl BitSelection {
    pub fn array_indices(&self) -> impl Iterator<Item = ArrayIndex> + '_ {
        support::children(self.syntax())
    }

    pub fn const_selectors(&self) -> impl Iterator<Item = BitSelectorConst> + '_ {
        support::children(self.syntax())
    }

    pub fn fixed_width_selectors(&self) -> impl Iterator<Item = BitSelectorFixWidth> + '_ {
        support::children(self.syntax())
    }
}

impl ArrayIndex {
    pub fn expr(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl BitSelectorConst {
    pub fn exprs(&self) -> impl Iterator<Item = Expr> + '_ {
        support::children_enum(self.syntax(), Expr::cast)
    }
}

impl BitSelectorFixWidth {
    pub fn exprs(&self) -> impl Iterator<Item = Expr> + '_ {
        support::children_enum(self.syntax(), Expr::cast)
    }

    pub fn direction(&self) -> Option<SyntaxToken> {
        self.syntax()
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| matches!(token.kind(), SyntaxKind::PLUS | SyntaxKind::MINUS))
    }
}

impl FunctionCall {
    pub fn function_id(&self) -> Option<SyntaxToken> {
        support::token(self.syntax(), SyntaxKind::FUNCTION_ID)
    }

    pub fn args(&self) -> impl Iterator<Item = Expr> + '_ {
        support::children_enum(self.syntax(), Expr::cast)
    }
}

impl CallExpr {
    pub fn name(&self) -> Option<Name> {
        support::child(self.syntax())
    }

    pub fn args(&self) -> impl Iterator<Item = Expr> + '_ {
        support::children_enum(self.syntax(), Expr::cast)
    }
}

impl Literal {
    pub fn token(&self) -> Option<SyntaxToken> {
        support::tokens(self.syntax()).find(|token| {
            matches!(
                token.kind(),
                SyntaxKind::HEX
                    | SyntaxKind::BIN
                    | SyntaxKind::DEC
                    | SyntaxKind::REAL
                    | SyntaxKind::INT
                    | SyntaxKind::STRING
            )
        })
    }
}

impl GroupExpr {
    pub fn expr(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl ConcatExpr {
    pub fn elements(&self) -> impl Iterator<Item = Expr> + '_ {
        support::children_enum(self.syntax(), Expr::cast)
    }
}

impl DupExpr {
    pub fn exprs(&self) -> impl Iterator<Item = Expr> + '_ {
        support::children_enum(self.syntax(), Expr::cast)
    }

    pub fn lhs(&self) -> Option<Expr> {
        self.exprs().next()
    }

    pub fn rhs(&self) -> Option<Expr> {
        self.exprs().nth(1)
    }
}

impl ArrayExpr {
    pub fn elements(&self) -> impl Iterator<Item = Expr> + '_ {
        support::children_enum(self.syntax(), Expr::cast)
    }
}

impl PrefixExpr {
    pub fn expr(&self) -> Option<Expr> {
        support::child_enum(self.syntax(), Expr::cast)
    }
}

impl BinExpr {
    pub fn exprs(&self) -> impl Iterator<Item = Expr> + '_ {
        support::children_enum(self.syntax(), Expr::cast)
    }
}

impl TernaryExpr {
    pub fn exprs(&self) -> impl Iterator<Item = Expr> + '_ {
        support::children_enum(self.syntax(), Expr::cast)
    }

    pub fn condition(&self) -> Option<Expr> {
        self.exprs().next()
    }

    pub fn then_expr(&self) -> Option<Expr> {
        self.exprs().nth(1)
    }

    pub fn else_expr(&self) -> Option<Expr> {
        self.exprs().nth(2)
    }
}
