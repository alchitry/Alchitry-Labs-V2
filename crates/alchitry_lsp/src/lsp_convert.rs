use alchitry_constraints::ConstraintFormat;
use alchitry_diagnostics::{Diagnostic, Origin, Severity};
use text_size::{TextRange, TextSize};

pub use alchitry_diagnostics::LineIndex;

use alchitry_project::{
    CompletionKind, Language, WorkspaceCompletion, WorkspaceHover, WorkspaceInlayHint,
};

pub fn to_lsp_position(index: &LineIndex, offset: TextSize) -> lsp_types::Position {
    let (line, character) = index.line_col_utf16(offset);
    lsp_types::Position::new(line as u32, character as u32)
}

pub fn from_lsp_position(index: &LineIndex, position: lsp_types::Position) -> Option<TextSize> {
    index.offset_utf16(position.line as usize, position.character as usize)
}

pub fn to_lsp_range(index: &LineIndex, range: TextRange) -> lsp_types::Range {
    lsp_types::Range::new(
        to_lsp_position(index, range.start()),
        to_lsp_position(index, range.end()),
    )
}

pub fn from_lsp_range(index: &LineIndex, range: lsp_types::Range) -> Option<TextRange> {
    let start = from_lsp_position(index, range.start)?;
    let end = from_lsp_position(index, range.end)?;
    (start <= end).then(|| TextRange::new(start, end))
}

pub fn to_lsp_completion_kind(kind: CompletionKind) -> lsp_types::CompletionItemKind {
    match kind {
        CompletionKind::Module | CompletionKind::Global | CompletionKind::Instance => {
            lsp_types::CompletionItemKind::MODULE
        }
        CompletionKind::Param => lsp_types::CompletionItemKind::TYPE_PARAMETER,
        CompletionKind::Port => lsp_types::CompletionItemKind::PROPERTY,
        CompletionKind::Signal | CompletionKind::Dff => lsp_types::CompletionItemKind::VARIABLE,
        CompletionKind::Fsm | CompletionKind::Enum => lsp_types::CompletionItemKind::ENUM,
        CompletionKind::FsmState | CompletionKind::EnumMember => {
            lsp_types::CompletionItemKind::ENUM_MEMBER
        }
        CompletionKind::Constant => lsp_types::CompletionItemKind::CONSTANT,
        CompletionKind::Struct => lsp_types::CompletionItemKind::STRUCT,
        CompletionKind::StructMember => lsp_types::CompletionItemKind::FIELD,
        CompletionKind::Keyword => lsp_types::CompletionItemKind::KEYWORD,
    }
}

pub fn to_lsp_completion(item: &WorkspaceCompletion) -> lsp_types::CompletionItem {
    lsp_types::CompletionItem {
        label: item.label.clone(),
        kind: Some(to_lsp_completion_kind(item.kind)),
        detail: item.detail.clone(),
        insert_text: item.insert_text.clone(),
        ..lsp_types::CompletionItem::default()
    }
}

pub fn to_lsp_inlay_hint(index: &LineIndex, hint: &WorkspaceInlayHint) -> lsp_types::InlayHint {
    lsp_types::InlayHint {
        position: to_lsp_position(index, hint.offset),
        label: lsp_types::InlayHintLabel::String(hint.label.clone()),
        kind: Some(lsp_types::InlayHintKind::TYPE),
        text_edits: None,
        tooltip: hint
            .tooltip
            .as_ref()
            .map(|text| lsp_types::InlayHintTooltip::String(text.clone())),
        padding_left: Some(hint.padding_left),
        padding_right: Some(hint.padding_right),
        data: None,
    }
}

pub fn to_lsp_hover(index: &LineIndex, hover: &WorkspaceHover) -> lsp_types::Hover {
    let contents = if let Some(declaration) = &hover.declaration {
        let fence = match declaration.language {
            Language::Lucid => "lucid",
            Language::SystemVerilog | Language::SystemVerilogHeader => "systemverilog",
            Language::Acf | Language::NativeConstraint(ConstraintFormat::Acf) => "acf",
            Language::NativeConstraint(ConstraintFormat::Xdc) => "xdc",
            Language::NativeConstraint(ConstraintFormat::Pcf) => "pcf",
            Language::NativeConstraint(ConstraintFormat::Sdc) => "sdc",
            Language::Python => "python",
            Language::Alp | Language::Xci => "text",
        };
        let mut value = format!("```{fence}\n{}\n```", declaration.line);
        if let Some(detail) = &declaration.detail {
            value.push_str("\n\n");
            value.push_str(&escape_markdown(detail));
        }
        lsp_types::HoverContents::Markup(lsp_types::MarkupContent {
            kind: lsp_types::MarkupKind::Markdown,
            value,
        })
    } else {
        lsp_types::HoverContents::Markup(lsp_types::MarkupContent {
            kind: lsp_types::MarkupKind::Markdown,
            value: format_hover_markdown(&hover.text),
        })
    };
    lsp_types::Hover {
        contents,
        range: Some(to_lsp_range(index, hover.range)),
    }
}

fn format_hover_markdown(text: &str) -> String {
    for (prefix, label) in [
        ("error: ", "Error"),
        ("warning: ", "Warning"),
        ("info: ", "Info"),
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return format!("**{label}:** {}", escape_markdown(rest));
        }
    }
    escape_markdown(text)
}

fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\\' | '*' | '_' | '`' | '[' | ']' | '<' | '>') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub fn to_lsp_diagnostic(index: &LineIndex, diagnostic: &Diagnostic) -> lsp_types::Diagnostic {
    to_lsp_diagnostic_with_related(index, diagnostic, Vec::new())
}

pub fn to_lsp_diagnostic_with_related(
    index: &LineIndex,
    diagnostic: &Diagnostic,
    related_information: Vec<lsp_types::DiagnosticRelatedInformation>,
) -> lsp_types::Diagnostic {
    let mut message = diagnostic.message.clone();
    if !diagnostic.notes.is_empty() {
        message.push_str("\n\n");
        message.push_str(&diagnostic.notes.join("\n"));
    }
    lsp_types::Diagnostic {
        range: to_lsp_range(index, diagnostic.range),
        severity: Some(match diagnostic.severity {
            Severity::Error => lsp_types::DiagnosticSeverity::ERROR,
            Severity::Warning => lsp_types::DiagnosticSeverity::WARNING,
            Severity::Info => lsp_types::DiagnosticSeverity::INFORMATION,
        }),
        code: Some(lsp_types::NumberOrString::String(
            diagnostic.code.to_owned(),
        )),
        code_description: None,
        source: Some(match diagnostic.origin {
            Origin::LucidSyntax => "Lucid syntax".to_owned(),
            Origin::LucidSemantic => "Lucid semantic".to_owned(),
            Origin::SystemVerilog => "SystemVerilog".to_owned(),
            Origin::Constraint => "Constraint".to_owned(),
            Origin::Project => "Alchitry Project".to_owned(),
            Origin::Translator => "Lucid translator".to_owned(),
        }),
        message,
        related_information: (!related_information.is_empty()).then_some(related_information),
        tags: None,
        data: None,
    }
}

#[cfg(test)]
mod tests {
    use alchitry_diagnostics::{Diagnostic, FileId, Origin, Severity};
    use text_size::{TextRange, TextSize};

    use alchitry_project::{
        CompletionKind, HoverDeclaration, Language, WorkspaceCompletion, WorkspaceHover,
    };

    use super::{
        LineIndex, from_lsp_position, from_lsp_range, to_lsp_completion, to_lsp_completion_kind,
        to_lsp_diagnostic, to_lsp_diagnostic_with_related, to_lsp_hover, to_lsp_position,
        to_lsp_range,
    };

    #[test]
    fn converts_ascii_and_utf16_surrogate_pair_positions() {
        let text = "abc\na😀é\nend";
        let index = LineIndex::new(text);

        assert_eq!(
            to_lsp_position(&index, TextSize::from(2)),
            lsp_types::Position::new(0, 2)
        );
        assert_eq!(
            from_lsp_position(&index, lsp_types::Position::new(0, 2)),
            Some(TextSize::from(2))
        );

        let after_emoji = TextSize::from("abc\na😀".len() as u32);
        assert_eq!(
            to_lsp_position(&index, after_emoji),
            lsp_types::Position::new(1, 3)
        );
        assert_eq!(
            from_lsp_position(&index, lsp_types::Position::new(1, 3)),
            Some(after_emoji)
        );
        // Middle of surrogate pair clamps back to the start of the emoji.
        assert_eq!(
            from_lsp_position(&index, lsp_types::Position::new(1, 2)),
            Some(TextSize::from("abc\na".len() as u32))
        );
    }

    #[test]
    fn round_trips_crlf_ranges() {
        let text = "first line\r\na😀é\r\nlast";
        let index = LineIndex::new(text);
        let start = TextSize::from(text.find("😀").unwrap() as u32);
        let end = TextSize::from((text.find("é").unwrap() + "é".len()) as u32);
        let range = TextRange::new(start, end);

        let lsp_range = to_lsp_range(&index, range);
        assert_eq!(
            lsp_range,
            lsp_types::Range::new(
                lsp_types::Position::new(1, 1),
                lsp_types::Position::new(1, 4),
            )
        );
        assert_eq!(from_lsp_range(&index, lsp_range), Some(range));
    }

    #[test]
    fn maps_completion_kinds_and_items() {
        let cases = [
            (
                CompletionKind::Module,
                lsp_types::CompletionItemKind::MODULE,
            ),
            (
                CompletionKind::Global,
                lsp_types::CompletionItemKind::MODULE,
            ),
            (
                CompletionKind::Param,
                lsp_types::CompletionItemKind::TYPE_PARAMETER,
            ),
            (
                CompletionKind::Port,
                lsp_types::CompletionItemKind::PROPERTY,
            ),
            (
                CompletionKind::Signal,
                lsp_types::CompletionItemKind::VARIABLE,
            ),
            (CompletionKind::Dff, lsp_types::CompletionItemKind::VARIABLE),
            (CompletionKind::Fsm, lsp_types::CompletionItemKind::ENUM),
            (
                CompletionKind::FsmState,
                lsp_types::CompletionItemKind::ENUM_MEMBER,
            ),
            (
                CompletionKind::Constant,
                lsp_types::CompletionItemKind::CONSTANT,
            ),
            (
                CompletionKind::Struct,
                lsp_types::CompletionItemKind::STRUCT,
            ),
            (
                CompletionKind::StructMember,
                lsp_types::CompletionItemKind::FIELD,
            ),
            (CompletionKind::Enum, lsp_types::CompletionItemKind::ENUM),
            (
                CompletionKind::Instance,
                lsp_types::CompletionItemKind::MODULE,
            ),
            (
                CompletionKind::EnumMember,
                lsp_types::CompletionItemKind::ENUM_MEMBER,
            ),
            (
                CompletionKind::Keyword,
                lsp_types::CompletionItemKind::KEYWORD,
            ),
        ];
        for (kind, expected) in cases {
            assert_eq!(to_lsp_completion_kind(kind), expected);
        }

        let item = WorkspaceCompletion {
            label: "ready".to_owned(),
            kind: CompletionKind::Signal,
            detail: Some("Local symbol".to_owned()),
            insert_text: None,
        };
        let converted = to_lsp_completion(&item);
        assert_eq!(converted.label, "ready");
        assert_eq!(
            converted.kind,
            Some(lsp_types::CompletionItemKind::VARIABLE)
        );
        assert_eq!(converted.detail.as_deref(), Some("Local symbol"));
        assert_eq!(converted.insert_text, None);
    }

    #[test]
    fn from_lsp_range_rejects_inverted_and_out_of_bounds_positions() {
        let index = LineIndex::new("hello\nworld");
        let inverted = lsp_types::Range::new(
            lsp_types::Position::new(1, 2),
            lsp_types::Position::new(0, 1),
        );
        assert_eq!(from_lsp_range(&index, inverted), None);

        let oob = lsp_types::Range::new(
            lsp_types::Position::new(5, 0),
            lsp_types::Position::new(5, 1),
        );
        assert_eq!(from_lsp_range(&index, oob), None);
    }

    #[test]
    fn converts_diagnostics_with_notes_and_related_information() {
        let text = "module top () {\r\n    sig count\r\n}\r\n";
        let index = LineIndex::new(text);
        let start = TextSize::from(text.find("count").unwrap() as u32);
        let range = TextRange::new(start, start + TextSize::from("count".len() as u32));

        let diagnostic = Diagnostic {
            severity: Severity::Warning,
            code: "L0001",
            message: "unused signal".to_owned(),
            file: FileId(0),
            range,
            labels: Vec::new(),
            notes: vec!["consider removing".to_owned()],
            origin: Origin::LucidSemantic,
        };

        let lsp_diag = to_lsp_diagnostic(&index, &diagnostic);
        assert_eq!(
            lsp_diag.range,
            lsp_types::Range::new(
                lsp_types::Position::new(1, 8),
                lsp_types::Position::new(1, 13),
            )
        );
        assert_eq!(
            lsp_diag.severity,
            Some(lsp_types::DiagnosticSeverity::WARNING)
        );
        assert_eq!(
            lsp_diag.code,
            Some(lsp_types::NumberOrString::String("L0001".to_owned()))
        );
        assert_eq!(lsp_diag.source.as_deref(), Some("Lucid semantic"));
        assert_eq!(lsp_diag.message, "unused signal\n\nconsider removing");
        assert!(lsp_diag.related_information.is_none());

        let related = vec![lsp_types::DiagnosticRelatedInformation {
            location: lsp_types::Location::new(
                "file:///tmp/top.luc".parse().unwrap(),
                lsp_diag.range,
            ),
            message: "declared here".to_owned(),
        }];
        let with_related = to_lsp_diagnostic_with_related(&index, &diagnostic, related.clone());
        assert_eq!(with_related.related_information, Some(related));
    }

    #[test]
    fn converts_diagnostics_across_all_severities_origins_and_empty_notes() {
        let index = LineIndex::new("sig x");
        let range = TextRange::new(TextSize::from(0), TextSize::from(3));

        let severities = [
            (Severity::Error, lsp_types::DiagnosticSeverity::ERROR),
            (Severity::Warning, lsp_types::DiagnosticSeverity::WARNING),
            (Severity::Info, lsp_types::DiagnosticSeverity::INFORMATION),
        ];
        for (severity, expected) in severities {
            let diag = Diagnostic {
                severity,
                code: "E0001",
                message: "plain message".to_owned(),
                file: FileId(0),
                range,
                labels: Vec::new(),
                notes: Vec::new(),
                origin: Origin::Project,
            };
            let converted = to_lsp_diagnostic(&index, &diag);
            assert_eq!(converted.severity, Some(expected));
            assert_eq!(converted.message, "plain message");
        }

        let origins = [
            (Origin::LucidSyntax, "Lucid syntax"),
            (Origin::LucidSemantic, "Lucid semantic"),
            (Origin::SystemVerilog, "SystemVerilog"),
            (Origin::Constraint, "Constraint"),
            (Origin::Project, "Alchitry Project"),
            (Origin::Translator, "Lucid translator"),
        ];
        for (origin, expected_source) in origins {
            let diag = Diagnostic {
                severity: Severity::Error,
                code: "X",
                message: "m".to_owned(),
                file: FileId(0),
                range,
                labels: Vec::new(),
                notes: Vec::new(),
                origin,
            };
            assert_eq!(
                to_lsp_diagnostic(&index, &diag).source.as_deref(),
                Some(expected_source)
            );
        }
    }

    #[test]
    fn converts_declaration_hover_to_markdown_code_fence() {
        let text = "module top () {\r\n    sig count\r\n}\r\n";
        let index = LineIndex::new(text);
        let start = TextSize::from(text.find("count").unwrap() as u32);
        let range = TextRange::new(start, start + TextSize::from("count".len() as u32));

        let hover = WorkspaceHover {
            range,
            text: "local symbol count".to_owned(),
            declaration: Some(HoverDeclaration {
                line: "sig count".to_owned(),
                language: Language::Lucid,
                detail: Some("detail with _underscores_ & <tags>".to_owned()),
            }),
        };
        let lsp_hover = to_lsp_hover(&index, &hover);
        assert_eq!(
            lsp_hover.range,
            Some(lsp_types::Range::new(
                lsp_types::Position::new(1, 8),
                lsp_types::Position::new(1, 13),
            ))
        );
        assert_eq!(
            lsp_hover.contents,
            lsp_types::HoverContents::Markup(lsp_types::MarkupContent {
                kind: lsp_types::MarkupKind::Markdown,
                value: "```lucid\nsig count\n```\n\ndetail with \\_underscores\\_ & \\<tags\\>"
                    .to_owned(),
            })
        );
    }

    #[test]
    fn to_lsp_hover_selects_fence_for_all_languages() {
        use alchitry_constraints::ConstraintFormat;

        let index = LineIndex::new("x");
        let range = TextRange::new(TextSize::from(0), TextSize::from(1));
        let cases = [
            (Language::Lucid, "lucid"),
            (Language::SystemVerilog, "systemverilog"),
            (Language::SystemVerilogHeader, "systemverilog"),
            (Language::Acf, "acf"),
            (Language::NativeConstraint(ConstraintFormat::Acf), "acf"),
            (Language::NativeConstraint(ConstraintFormat::Xdc), "xdc"),
            (Language::NativeConstraint(ConstraintFormat::Pcf), "pcf"),
            (Language::NativeConstraint(ConstraintFormat::Sdc), "sdc"),
            (Language::Python, "python"),
            (Language::Alp, "text"),
            (Language::Xci, "text"),
        ];
        for (language, expected_fence) in cases {
            let hover = WorkspaceHover {
                range,
                text: String::new(),
                declaration: Some(HoverDeclaration {
                    line: "item".to_owned(),
                    language,
                    detail: None,
                }),
            };
            let lsp_hover = to_lsp_hover(&index, &hover);
            assert_eq!(
                lsp_hover.contents,
                lsp_types::HoverContents::Markup(lsp_types::MarkupContent {
                    kind: lsp_types::MarkupKind::Markdown,
                    value: format!("```{expected_fence}\nitem\n```"),
                }),
                "language={language:?}"
            );
        }
    }

    #[test]
    fn formats_diagnostic_and_plain_hover_markdown_with_escaping() {
        use lsp_types::{HoverContents, MarkupContent, MarkupKind};

        let index = LineIndex::new("err_sig");
        let range = TextRange::new(TextSize::from(0), TextSize::from(7));
        let cases = [
            (
                "error: signal `err_sig` driven twice",
                "**Error:** signal \\`err\\_sig\\` driven twice",
            ),
            (
                "warning: unused *sig* [0]",
                "**Warning:** unused \\*sig\\* \\[0\\]",
            ),
            ("info: inferred <8> bits", "**Info:** inferred \\<8\\> bits"),
            ("plain text with a_b\\c", "plain text with a\\_b\\\\c"),
        ];
        for (raw, expected) in cases {
            let hover = WorkspaceHover {
                range,
                text: raw.to_owned(),
                declaration: None,
            };
            assert_eq!(
                to_lsp_hover(&index, &hover).contents,
                HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: expected.to_owned(),
                }),
                "raw={raw:?}"
            );
        }
    }
}
