mod binary;
mod expr;
mod functions;
pub(crate) mod select;
mod selection;

use std::collections::HashMap;

use alchitry_diagnostics::Severity;
use lucid_syntax::SyntaxNode;
use lucid_syntax::ast::Expr;
use text_size::TextRange;

use crate::value::{ExprInfo, StructType};

pub use expr::{evaluate, evaluate_expr};

pub(crate) const MAX_EVAL_BITS: u32 = 1_048_576;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalDiagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
    pub range: TextRange,
}

pub trait DiagnosticSink {
    fn emit(&mut self, diagnostic: EvalDiagnostic);
}

impl DiagnosticSink for Vec<EvalDiagnostic> {
    fn emit(&mut self, diagnostic: EvalDiagnostic) {
        self.push(diagnostic);
    }
}

pub trait EvalScope {
    fn resolve_signal(&self, path: &[String]) -> Option<ExprInfo>;

    fn resolve_struct(&self, path: &[String]) -> Option<StructType>;

    fn unresolved_signal(&self, _path: &[String]) -> Option<(&'static str, String)> {
        None
    }

    fn has_function(&self, _name: &str) -> bool {
        false
    }

    fn struct_type(&self, _id: u32) -> Option<StructType> {
        None
    }

    fn resolve_call(&self, _name: &str) -> Option<ExprInfo> {
        None
    }

    fn is_hls(&self) -> bool {
        false
    }

    fn is_sim(&self) -> bool {
        false
    }
}

pub struct Evaluator<'a, S: DiagnosticSink> {
    pub(crate) scope: &'a dyn EvalScope,
    pub(crate) sink: &'a mut S,
    cache: HashMap<SyntaxNode, ExprInfo>,
}

impl<'a, S: DiagnosticSink> Evaluator<'a, S> {
    pub fn new(scope: &'a dyn EvalScope, sink: &'a mut S) -> Self {
        Self {
            scope,
            sink,
            cache: HashMap::new(),
        }
    }

    pub fn evaluate(&mut self, expression: &Expr) -> ExprInfo {
        let syntax = expression.syntax().clone();
        if let Some(result) = self.cache.get(&syntax) {
            return result.clone();
        }
        let result = self.evaluate_uncached(expression);
        self.cache.insert(syntax, result.clone());
        result
    }

    pub fn into_cache(self) -> HashMap<SyntaxNode, ExprInfo> {
        self.cache
    }

    pub(crate) fn emit(
        &mut self,
        range: TextRange,
        severity: Severity,
        code: &'static str,
        message: impl Into<String>,
    ) {
        self.sink.emit(EvalDiagnostic {
            severity,
            code,
            message: message.into(),
            range,
        });
    }
}
