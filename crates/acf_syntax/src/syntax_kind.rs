use rowan::{
    Language, SyntaxElement as RowanSyntaxElement, SyntaxNode as RowanSyntaxNode,
    SyntaxToken as RowanSyntaxToken,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u16)]
#[allow(non_camel_case_types)]
pub enum SyntaxKind {
    PIN_KW,
    CLOCK_GROUP_KW,
    UNTIMED_KW,
    NATIVE_BLOCK,
    BASIC_NAME,
    FREQ_UNIT,
    INT,
    REAL,
    STRING,
    NEWLINE,
    SEMICOLON,
    COMMA,
    L_PAREN,
    R_PAREN,
    L_BRACE,
    R_BRACE,
    L_BRACKET,
    R_BRACKET,
    DOT,
    EQ,
    MINUS,
    PLUS,
    WHITESPACE,
    COMMENT,
    BLOCK_COMMENT,
    ERROR_TOKEN,
    SOURCE_FILE,
    PIN,
    ATTRIBUTE_BLOCK,
    CLOCK_GROUP,
    CLOCK_GROUP_ITEM,
    NATIVE,
    ATTRIBUTE,
    ATTRIBUTE_VALUE,
    PORT_NAME,
    ARRAY_INDEX,
    PIN_NAME,
    FREQUENCY,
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
            Self::PIN_KW => "'pin'",
            Self::CLOCK_GROUP_KW => "'clock_group'",
            Self::UNTIMED_KW => "'UNTIMED'",
            Self::NATIVE_BLOCK => "native block",
            Self::BASIC_NAME => "name",
            Self::FREQ_UNIT => "frequency unit",
            Self::INT => "integer",
            Self::REAL => "real number",
            Self::STRING => "string literal",
            Self::NEWLINE => "newline",
            Self::SEMICOLON => "';'",
            Self::COMMA => "','",
            Self::L_PAREN => "'('",
            Self::R_PAREN => "')'",
            Self::L_BRACE => "'{'",
            Self::R_BRACE => "'}'",
            Self::L_BRACKET => "'['",
            Self::R_BRACKET => "']'",
            Self::DOT => "'.'",
            Self::EQ => "'='",
            Self::MINUS => "'-'",
            Self::PLUS => "'+'",
            Self::WHITESPACE => "whitespace",
            Self::COMMENT | Self::BLOCK_COMMENT => "comment",
            Self::ERROR_TOKEN => "unknown character",
            _ => "syntax element",
        }
    }

    pub(crate) fn from_raw(raw: u16) -> Self {
        assert!(raw < Self::__LAST as u16, "invalid ACF syntax kind: {raw}");
        // Rowan only supplies values produced by this contiguous repr(u16) enum.
        unsafe { std::mem::transmute(raw) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AcfLanguage {}

impl Language for AcfLanguage {
    type Kind = SyntaxKind;

    fn kind_from_raw(raw: rowan::SyntaxKind) -> Self::Kind {
        SyntaxKind::from_raw(raw.0)
    }

    fn kind_to_raw(kind: Self::Kind) -> rowan::SyntaxKind {
        rowan::SyntaxKind(kind as u16)
    }
}

pub type SyntaxNode = RowanSyntaxNode<AcfLanguage>;
pub type SyntaxToken = RowanSyntaxToken<AcfLanguage>;
pub type SyntaxElement = RowanSyntaxElement<AcfLanguage>;
