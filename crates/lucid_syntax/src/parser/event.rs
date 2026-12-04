use crate::{SyntaxError, SyntaxKind};

pub(crate) enum Event {
    Start {
        kind: Option<SyntaxKind>,
        forward_parent: Option<usize>,
    },
    Finish,
    Token(usize),
    Error(SyntaxError),
    Tombstone,
}
