pub mod ast;
pub mod error;
pub mod format;
pub mod lexer;
pub mod parser;
pub mod syntax_kind;

use std::fmt::Write;

use rowan::GreenNode;

use crate::ast::AstNode;

pub use error::SyntaxError;
pub use lexer::{Token, lex};
pub use syntax_kind::{AcfLanguage, SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parse {
    green: GreenNode,
    errors: Vec<SyntaxError>,
}

impl Parse {
    pub fn syntax_node(&self) -> SyntaxNode {
        SyntaxNode::new_root(self.green.clone())
    }

    pub fn tree(&self) -> ast::SourceFile {
        ast::SourceFile::cast(self.syntax_node()).expect("parse root is always a source file")
    }

    pub fn errors(&self) -> &[SyntaxError] {
        &self.errors
    }

    pub fn debug_tree(&self) -> String {
        let mut output = format!("{:#?}", self.syntax_node());
        for error in &self.errors {
            let _ = write!(output, "\nerror {:?}: {}", error.range, error.message);
        }
        output
    }
}

pub fn parse(text: &str) -> Parse {
    let tokens = lex(text);
    let mut parser = parser::Parser::new(&tokens);
    parser::grammar::source(&mut parser);
    let (green, errors) = parser::finish(parser.into_events(), &tokens, text);
    Parse { green, errors }
}
