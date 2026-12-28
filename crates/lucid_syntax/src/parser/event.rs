use crate::{SyntaxError, SyntaxKind};

pub(crate) enum Event {
    Start {
        kind: Option<SyntaxKind>,
        forward_parent: Option<usize>,
    },
    Finish,
    Token(usize),
    TokenRemap(usize, SyntaxKind),
    Error(SyntaxError),
    Tombstone,
}
