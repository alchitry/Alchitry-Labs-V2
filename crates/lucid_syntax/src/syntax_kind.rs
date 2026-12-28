use rowan::{
    Language, SyntaxElement as RowanSyntaxElement, SyntaxNode as RowanSyntaxNode,
    SyntaxToken as RowanSyntaxToken,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u16)]
#[allow(non_camel_case_types)]
pub enum SyntaxKind {
    // Tokens
    GLOBAL_KW,
    MODULE_KW,
    TESTBENCH_KW,
    INPUT_KW,
    OUTPUT_KW,
    INOUT_KW,
    SIGNED_KW,
    SIG_KW,
    DFF_KW,
    CONST_KW,
    ENUM_KW,
    STRUCT_KW,
    FUN_KW,
    TEST_KW,
    ALWAYS_KW,
    IF_KW,
    ELSE_KW,
    CASE_KW,
    DEFAULT_KW,
    REPEAT_KW,
    HLS_KW,
    PIPELINE_KW,
    VAR_KW,
    MEM_KW,
    WHILE_KW,
    FOR_KW,
    PAR_KW,
    FIXED_KW,
    FLOAT32_KW,
    FLOAT16_KW,
    BFLOAT16_KW,
    STREAM_KW,
    HASH_PAREN,
    HASH_BRACKET,
    HASH,
    ARROW,
    C_OPEN,
    X_OPEN,
    L_PAREN,
    R_PAREN,
    L_BRACKET,
    R_BRACKET,
    L_BRACE,
    R_BRACE,
    LT,
    GT,
    DOT,
    COMMA,
    SEMICOLON,
    COLON,
    EQ,
    TILDE,
    BANG,
    MINUS,
    PLUS,
    STAR,
    SLASH,
    SHR,
    SHL,
    SHR_ARITH,
    SHL_ARITH,
    AMP,
    CARET,
    PIPE,
    AND_AND,
    OR_OR,
    EQ_EQ,
    NOT_EQ,
    GE,
    LE,
    QUESTION,
    HEX,
    BIN,
    DEC,
    REAL,
    INT,
    STRING,
    FUNCTION_ID,
    TYPE_ID,
    CONST_ID,
    SPACE_ID,
    NEWLINE,
    WHITESPACE,
    COMMENT,
    BLOCK_COMMENT,
    ERROR_TOKEN,

    // Nodes
    SOURCE_FILE,
    GLOBAL,
    MODULE,
    HLS_MODULE,
    ATTRIBUTE,
    ATTR_ARG,
    FIXED_TYPE,
    FLOAT_TYPE,
    PARAM_LIST,
    PARAM_DEC,
    PARAM_DEFAULT,
    PARAM_CONSTRAINT,
    PORT_LIST,
    PORT_DEC,
    PORT_DIRECTION,
    SIGNAL_WIDTH,
    ARRAY_SIZE,
    STRUCT_TYPE,
    STRUCT_CONST,
    STRUCT_MEMBER_CONST,
    MODULE_BODY,
    HLS_BODY,
    CONST_DEC,
    SIG_DEC,
    VAR_DEC,
    MEM_DEC,
    DFF_DEC,
    ENUM_DEC,
    MODULE_INST,
    INST_CONS,
    CON_LIST,
    SIG_CON,
    PARAM_CON,
    ASSIGN_BLOCK,
    STRUCT_DEC,
    STRUCT_MEMBER,
    ALWAYS_BLOCK,
    BLOCK,
    ASSIGN_STAT,
    CASE_STAT,
    CASE_ELEM,
    CASE_BLOCK,
    CASE_JUNK,
    IF_STAT,
    ELSE_STAT,
    REPEAT_STAT,
    WHILE_STAT,
    FOR_STAT,
    PAR_STAT,
    FUNCTION_STAT,
    CALL_STAT,
    SIGNAL,
    BIT_SELECTION,
    ARRAY_INDEX,
    BIT_SELECTOR_CONST,
    BIT_SELECTOR_FIX_WIDTH,
    NAME,
    FUNCTION_CALL,
    CALL_EXPR,
    LITERAL,
    GROUP_EXPR,
    CONCAT_EXPR,
    DUP_EXPR,
    ARRAY_EXPR,
    PREFIX_EXPR,
    BIN_EXPR,
    TERNARY_EXPR,
    ERROR,
    __LAST,
}

impl SyntaxKind {
    pub const fn is_trivia(self) -> bool {
        matches!(self, Self::WHITESPACE | Self::COMMENT | Self::BLOCK_COMMENT)
    }

    pub const fn is_token(self) -> bool {
        (self as u16) < Self::SOURCE_FILE as u16
    }

    /// Human-readable description used in diagnostics, e.g. `')'` or `newline`.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::GLOBAL_KW => "'global'",
            Self::MODULE_KW => "'module'",
            Self::TESTBENCH_KW => "'testbench'",
            Self::INPUT_KW => "'input'",
            Self::OUTPUT_KW => "'output'",
            Self::INOUT_KW => "'inout'",
            Self::SIGNED_KW => "'signed'",
            Self::SIG_KW => "'sig'",
            Self::DFF_KW => "'dff'",
            Self::CONST_KW => "'const'",
            Self::ENUM_KW => "'enum'",
            Self::STRUCT_KW => "'struct'",
            Self::FUN_KW => "'fun'",
            Self::TEST_KW => "'test'",
            Self::ALWAYS_KW => "'always'",
            Self::IF_KW => "'if'",
            Self::ELSE_KW => "'else'",
            Self::CASE_KW => "'case'",
            Self::DEFAULT_KW => "'default'",
            Self::REPEAT_KW => "'repeat'",
            Self::HLS_KW => "'hls'",
            Self::PIPELINE_KW => "'pipeline'",
            Self::VAR_KW => "'var'",
            Self::MEM_KW => "'mem'",
            Self::WHILE_KW => "'while'",
            Self::FOR_KW => "'for'",
            Self::PAR_KW => "'par'",
            Self::FIXED_KW => "'fixed'",
            Self::FLOAT32_KW => "'float32'",
            Self::FLOAT16_KW => "'float16'",
            Self::BFLOAT16_KW => "'bfloat16'",
            Self::STREAM_KW => "'stream'",
            Self::HASH_PAREN => "'#('",
            Self::HASH_BRACKET => "'#['",
            Self::HASH => "'#'",
            Self::ARROW => "'->'",
            Self::C_OPEN => "'c{'",
            Self::X_OPEN => "'x{'",
            Self::L_PAREN => "'('",
            Self::R_PAREN => "')'",
            Self::L_BRACKET => "'['",
            Self::R_BRACKET => "']'",
            Self::L_BRACE => "'{'",
            Self::R_BRACE => "'}'",
            Self::LT => "'<'",
            Self::GT => "'>'",
            Self::DOT => "'.'",
            Self::COMMA => "','",
            Self::SEMICOLON => "';'",
            Self::COLON => "':'",
            Self::EQ => "'='",
            Self::TILDE => "'~'",
            Self::BANG => "'!'",
            Self::MINUS => "'-'",
            Self::PLUS => "'+'",
            Self::STAR => "'*'",
            Self::SLASH => "'/'",
            Self::SHR => "'>>'",
            Self::SHL => "'<<'",
            Self::SHR_ARITH => "'>>>'",
            Self::SHL_ARITH => "'<<<'",
            Self::AMP => "'&'",
            Self::CARET => "'^'",
            Self::PIPE => "'|'",
            Self::AND_AND => "'&&'",
            Self::OR_OR => "'||'",
            Self::EQ_EQ => "'=='",
            Self::NOT_EQ => "'!='",
            Self::GE => "'>='",
            Self::LE => "'<='",
            Self::QUESTION => "'?'",
            Self::HEX => "hexadecimal number",
            Self::BIN => "binary number",
            Self::DEC => "decimal number",
            Self::REAL => "real number",
            Self::INT => "integer",
            Self::STRING => "string",
            Self::FUNCTION_ID => "function name",
            Self::TYPE_ID => "name",
            Self::CONST_ID => "constant name",
            Self::SPACE_ID => "global name",
            Self::NEWLINE => "newline",
            Self::WHITESPACE => "whitespace",
            Self::COMMENT | Self::BLOCK_COMMENT => "comment",
            Self::ERROR_TOKEN => "unknown character",
            _ => "syntax element",
        }
    }

    pub(crate) fn from_raw(raw: u16) -> Self {
        assert!(
            raw < Self::__LAST as u16,
            "invalid Lucid syntax kind: {raw}"
        );
        // `SyntaxKind` is contiguous and repr(u16); Rowan only supplies values produced here.
        unsafe { std::mem::transmute(raw) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LucidLanguage {}

impl Language for LucidLanguage {
    type Kind = SyntaxKind;

    fn kind_from_raw(raw: rowan::SyntaxKind) -> Self::Kind {
        SyntaxKind::from_raw(raw.0)
    }

    fn kind_to_raw(kind: Self::Kind) -> rowan::SyntaxKind {
        rowan::SyntaxKind(kind as u16)
    }
}

pub type SyntaxNode = RowanSyntaxNode<LucidLanguage>;
pub type SyntaxToken = RowanSyntaxToken<LucidLanguage>;
pub type SyntaxElement = RowanSyntaxElement<LucidLanguage>;

#[macro_export]
macro_rules! T {
    [global] => { $crate::syntax_kind::SyntaxKind::GLOBAL_KW };
    [module] => { $crate::syntax_kind::SyntaxKind::MODULE_KW };
    [testbench] => { $crate::syntax_kind::SyntaxKind::TESTBENCH_KW };
    [input] => { $crate::syntax_kind::SyntaxKind::INPUT_KW };
    [output] => { $crate::syntax_kind::SyntaxKind::OUTPUT_KW };
    [inout] => { $crate::syntax_kind::SyntaxKind::INOUT_KW };
    [signed] => { $crate::syntax_kind::SyntaxKind::SIGNED_KW };
    [sig] => { $crate::syntax_kind::SyntaxKind::SIG_KW };
    [dff] => { $crate::syntax_kind::SyntaxKind::DFF_KW };
    [const] => { $crate::syntax_kind::SyntaxKind::CONST_KW };
    [enum] => { $crate::syntax_kind::SyntaxKind::ENUM_KW };
    [struct] => { $crate::syntax_kind::SyntaxKind::STRUCT_KW };
    [fun] => { $crate::syntax_kind::SyntaxKind::FUN_KW };
    [test] => { $crate::syntax_kind::SyntaxKind::TEST_KW };
    [always] => { $crate::syntax_kind::SyntaxKind::ALWAYS_KW };
    [if] => { $crate::syntax_kind::SyntaxKind::IF_KW };
    [else] => { $crate::syntax_kind::SyntaxKind::ELSE_KW };
    [case] => { $crate::syntax_kind::SyntaxKind::CASE_KW };
    [default] => { $crate::syntax_kind::SyntaxKind::DEFAULT_KW };
    [repeat] => { $crate::syntax_kind::SyntaxKind::REPEAT_KW };
    [hls] => { $crate::syntax_kind::SyntaxKind::HLS_KW };
    [pipeline] => { $crate::syntax_kind::SyntaxKind::PIPELINE_KW };
    [var] => { $crate::syntax_kind::SyntaxKind::VAR_KW };
    [mem] => { $crate::syntax_kind::SyntaxKind::MEM_KW };
    [while] => { $crate::syntax_kind::SyntaxKind::WHILE_KW };
    [for] => { $crate::syntax_kind::SyntaxKind::FOR_KW };
    [par] => { $crate::syntax_kind::SyntaxKind::PAR_KW };
    [fixed] => { $crate::syntax_kind::SyntaxKind::FIXED_KW };
    [stream] => { $crate::syntax_kind::SyntaxKind::STREAM_KW };
    [hash_paren] => { $crate::syntax_kind::SyntaxKind::HASH_PAREN };
    [#] => { $crate::syntax_kind::SyntaxKind::HASH };
    [c_open] => { $crate::syntax_kind::SyntaxKind::C_OPEN };
    [x_open] => { $crate::syntax_kind::SyntaxKind::X_OPEN };
    [l_paren] => { $crate::syntax_kind::SyntaxKind::L_PAREN };
    [r_paren] => { $crate::syntax_kind::SyntaxKind::R_PAREN };
    [l_bracket] => { $crate::syntax_kind::SyntaxKind::L_BRACKET };
    [r_bracket] => { $crate::syntax_kind::SyntaxKind::R_BRACKET };
    [l_brace] => { $crate::syntax_kind::SyntaxKind::L_BRACE };
    [r_brace] => { $crate::syntax_kind::SyntaxKind::R_BRACE };
    [<] => { $crate::syntax_kind::SyntaxKind::LT };
    [>] => { $crate::syntax_kind::SyntaxKind::GT };
    [.] => { $crate::syntax_kind::SyntaxKind::DOT };
    [,] => { $crate::syntax_kind::SyntaxKind::COMMA };
    [;] => { $crate::syntax_kind::SyntaxKind::SEMICOLON };
    [:] => { $crate::syntax_kind::SyntaxKind::COLON };
    [=] => { $crate::syntax_kind::SyntaxKind::EQ };
    [~] => { $crate::syntax_kind::SyntaxKind::TILDE };
    [!] => { $crate::syntax_kind::SyntaxKind::BANG };
    [-] => { $crate::syntax_kind::SyntaxKind::MINUS };
    [+] => { $crate::syntax_kind::SyntaxKind::PLUS };
    [*] => { $crate::syntax_kind::SyntaxKind::STAR };
    [/] => { $crate::syntax_kind::SyntaxKind::SLASH };
    [>>] => { $crate::syntax_kind::SyntaxKind::SHR };
    [<<] => { $crate::syntax_kind::SyntaxKind::SHL };
    [>>>] => { $crate::syntax_kind::SyntaxKind::SHR_ARITH };
    [<<<] => { $crate::syntax_kind::SyntaxKind::SHL_ARITH };
    [&] => { $crate::syntax_kind::SyntaxKind::AMP };
    [^] => { $crate::syntax_kind::SyntaxKind::CARET };
    [|] => { $crate::syntax_kind::SyntaxKind::PIPE };
    [&&] => { $crate::syntax_kind::SyntaxKind::AND_AND };
    [||] => { $crate::syntax_kind::SyntaxKind::OR_OR };
    [==] => { $crate::syntax_kind::SyntaxKind::EQ_EQ };
    [!=] => { $crate::syntax_kind::SyntaxKind::NOT_EQ };
    [>=] => { $crate::syntax_kind::SyntaxKind::GE };
    [<=] => { $crate::syntax_kind::SyntaxKind::LE };
    [?] => { $crate::syntax_kind::SyntaxKind::QUESTION };
}
