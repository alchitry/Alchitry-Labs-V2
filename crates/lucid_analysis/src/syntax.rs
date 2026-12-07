use alchitry_diagnostics::{Diagnostic, Origin, Severity};
use lucid_syntax::Parse;
use salsa::Accumulator as _;

use crate::{codes::syntax_error_code, db::Db, db::Diagnostics, db::SourceFile};

#[salsa::tracked]
pub fn parse_file(db: &dyn Db, file: SourceFile) -> Parse {
    let parsed = lucid_syntax::parse(file.text(db));
    for error in parsed.errors() {
        Diagnostics(Diagnostic {
            severity: Severity::Error,
            code: syntax_error_code(&error.message),
            message: error.message.clone(),
            file: file.id(db),
            range: error.range,
            labels: Vec::new(),
            notes: Vec::new(),
            origin: Origin::LucidSyntax,
        })
        .accumulate(db);
    }
    parsed
}
