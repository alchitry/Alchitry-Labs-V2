use rowan::TextRange;

use crate::{SyntaxKind as K, SyntaxNode, SyntaxToken};

pub trait AstNode: Sized {
    fn can_cast(kind: K) -> bool;
    fn cast(syntax: SyntaxNode) -> Option<Self>;
    fn syntax(&self) -> &SyntaxNode;
}

macro_rules! ast_node {
    ($name:ident, $kind:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct $name(SyntaxNode);

        impl AstNode for $name {
            fn can_cast(kind: K) -> bool {
                kind == K::$kind
            }

            fn cast(syntax: SyntaxNode) -> Option<Self> {
                Self::can_cast(syntax.kind()).then_some(Self(syntax))
            }

            fn syntax(&self) -> &SyntaxNode {
                &self.0
            }
        }
    };
}

ast_node!(SourceFile, SOURCE_FILE);
ast_node!(Pin, PIN);
ast_node!(AttributeBlock, ATTRIBUTE_BLOCK);
ast_node!(ClockGroup, CLOCK_GROUP);
ast_node!(ClockGroupItem, CLOCK_GROUP_ITEM);
ast_node!(NativeBlock, NATIVE);
ast_node!(Attribute, ATTRIBUTE);
ast_node!(PortName, PORT_NAME);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortSegment {
    pub name: String,
    pub indices: Vec<u32>,
}

impl SourceFile {
    pub fn pins(&self) -> impl Iterator<Item = Pin> + '_ {
        self.0.descendants().filter_map(Pin::cast)
    }

    pub fn clock_groups(&self) -> impl Iterator<Item = ClockGroup> + '_ {
        self.0.descendants().filter_map(ClockGroup::cast)
    }

    pub fn native_blocks(&self) -> impl Iterator<Item = NativeBlock> + '_ {
        self.0.descendants().filter_map(NativeBlock::cast)
    }
}

impl ClockGroup {
    pub fn kind_token(&self) -> Option<SyntaxToken> {
        self.0
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| matches!(token.kind(), K::BASIC_NAME | K::FREQ_UNIT | K::UNTIMED_KW))
    }

    pub fn items(&self) -> impl Iterator<Item = ClockGroupItem> + '_ {
        self.0.children().filter_map(ClockGroupItem::cast)
    }
}

impl ClockGroupItem {
    pub fn clocks(&self) -> Vec<(String, TextRange)> {
        let mut clocks = Vec::new();
        for child in self.0.children_with_tokens() {
            match child {
                rowan::NodeOrToken::Node(node) if node.kind() == K::PORT_NAME => {
                    clocks.push((node.text().to_string().trim().to_owned(), node.text_range()));
                }
                rowan::NodeOrToken::Token(token) if token.kind() == K::STRING => {
                    let raw = token.text();
                    let unquoted = raw
                        .strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                        .unwrap_or(raw)
                        .to_owned();
                    clocks.push((unquoted, token.text_range()));
                }
                _ => {}
            }
        }
        clocks
    }
}

impl Pin {
    pub fn port(&self) -> Option<PortName> {
        self.0.children().find_map(PortName::cast)
    }

    pub fn pin_range(&self) -> Option<TextRange> {
        self.0
            .children()
            .find(|node| node.kind() == K::PIN_NAME)
            .map(|node| node.text_range())
    }

    pub fn pin(&self) -> Option<String> {
        let node = self.0.children().find(|node| node.kind() == K::PIN_NAME)?;
        node.children_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| matches!(token.kind(), K::BASIC_NAME | K::FREQ_UNIT | K::UNTIMED_KW))
            .map(|token| token.text().to_owned())
    }

    pub fn attributes(&self) -> impl Iterator<Item = Attribute> + '_ {
        self.0.children().filter_map(Attribute::cast)
    }
}

impl PortName {
    pub fn segments(&self) -> Vec<PortSegment> {
        let mut segments: Vec<PortSegment> = Vec::new();
        for element in self.0.children_with_tokens() {
            match element {
                rowan::NodeOrToken::Node(node) if node.kind() == K::ARRAY_INDEX => {
                    let Some(index) = node
                        .descendants_with_tokens()
                        .filter_map(|element| element.into_token())
                        .find(|token| token.kind() == K::INT)
                        .and_then(|token| token.text().parse().ok())
                    else {
                        continue;
                    };
                    if let Some(segment) = segments.last_mut() {
                        segment.indices.push(index);
                    }
                }
                rowan::NodeOrToken::Token(token)
                    if matches!(token.kind(), K::BASIC_NAME | K::FREQ_UNIT | K::UNTIMED_KW) =>
                {
                    segments.push(PortSegment {
                        name: token.text().to_owned(),
                        indices: Vec::new(),
                    });
                }
                _ => {}
            }
        }
        segments
    }
}

impl NativeBlock {
    pub fn body_range(&self) -> Option<TextRange> {
        let token = self
            .0
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| token.kind() == K::NATIVE_BLOCK)?;
        let open = token.text().find('{')?;
        let start = token.text_range().start() + rowan::TextSize::from((open + 1) as u32);
        Some(TextRange::new(start, token.text_range().end()))
    }
}

impl Attribute {
    pub fn name(&self) -> Option<SyntaxToken> {
        self.0
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| matches!(token.kind(), K::BASIC_NAME | K::FREQ_UNIT | K::UNTIMED_KW))
    }
}
