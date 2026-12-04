use crate::{SyntaxKind, SyntaxNode};

pub trait AstNode: Sized {
    fn can_cast(kind: SyntaxKind) -> bool;
    fn cast(syntax: SyntaxNode) -> Option<Self>;
    fn syntax(&self) -> &SyntaxNode;
}

macro_rules! ast_node {
    ($name:ident, $kind:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct $name {
            pub(crate) syntax: SyntaxNode,
        }

        impl AstNode for $name {
            fn can_cast(kind: SyntaxKind) -> bool {
                kind == SyntaxKind::$kind
            }

            fn cast(syntax: SyntaxNode) -> Option<Self> {
                Self::can_cast(syntax.kind()).then_some(Self { syntax })
            }

            fn syntax(&self) -> &SyntaxNode {
                &self.syntax
            }
        }

        impl $name {
            pub fn cast(syntax: SyntaxNode) -> Option<Self> {
                <Self as AstNode>::cast(syntax)
            }

            pub fn syntax(&self) -> &SyntaxNode {
                &self.syntax
            }
        }
    };
}

macro_rules! ast_enum {
    ($name:ident { $($variant:ident($node:ident, $kind:ident)),+ $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub enum $name {
            $($variant($node)),+
        }

        impl $name {
            pub fn can_cast(kind: SyntaxKind) -> bool {
                matches!(kind, $(SyntaxKind::$kind)|+)
            }

            pub fn cast(syntax: SyntaxNode) -> Option<Self> {
                match syntax.kind() {
                    $(SyntaxKind::$kind => Some(Self::$variant($node { syntax })),)+
                    _ => None,
                }
            }

            pub fn syntax(&self) -> &SyntaxNode {
                match self {
                    $(Self::$variant(node) => node.syntax(),)+
                }
            }
        }
    };
}

pub(crate) use ast_enum;
pub(crate) use ast_node;

pub mod nodes;
pub mod ops;

pub use nodes::*;
pub use ops::*;

pub mod support {
    use super::AstNode;
    use crate::{SyntaxKind, SyntaxNode, SyntaxToken};
    use rowan::NodeOrToken;

    pub fn child<N: AstNode>(parent: &SyntaxNode) -> Option<N> {
        parent.children().find_map(N::cast)
    }

    pub fn children<'a, N: AstNode + 'a>(parent: &'a SyntaxNode) -> impl Iterator<Item = N> + 'a {
        parent.children().filter_map(N::cast)
    }

    pub fn child_enum<N>(parent: &SyntaxNode, cast: fn(SyntaxNode) -> Option<N>) -> Option<N> {
        parent.children().find_map(cast)
    }

    pub fn children_enum<'a, N: 'a>(
        parent: &'a SyntaxNode,
        cast: fn(SyntaxNode) -> Option<N>,
    ) -> impl Iterator<Item = N> + 'a {
        parent.children().filter_map(cast)
    }

    pub fn token(parent: &SyntaxNode, kind: SyntaxKind) -> Option<SyntaxToken> {
        parent
            .children_with_tokens()
            .find_map(|element| match element {
                NodeOrToken::Token(token) if token.kind() == kind => Some(token),
                _ => None,
            })
    }

    pub fn tokens(parent: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
        parent
            .children_with_tokens()
            .filter_map(|element| match element {
                NodeOrToken::Token(token) => Some(token),
                NodeOrToken::Node(_) => None,
            })
    }
}
