use acf_syntax::{SyntaxKind as AcfKind, ast::AstNode as AcfAstNode};
use alchitry_diagnostics::FileId;
use lucid_analysis::{LucidSymbolKey, project_lucid_symbols};
use lucid_syntax::{SyntaxKind, lex};
use sv_adapter::{SvLocalKind, SvSymbolKey};
use text_size::{TextRange, TextSize};

use crate::{FileRole, Language, Workspace};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SymbolKey {
    Module(String),
    Package(String),
    Interface(String),
    Class(FileId, TextRange),
    Port(String, String),
    Param(String, String),
    LucidLocal(FileId, TextRange),
    SvLocal(FileId, TextRange, SvLocalKind),
    SvField(FileId, TextRange),
    SvMacro(FileId, TextRange),
    Include(FileId),
    Global(String, String),
    GlobalEnumVariant(String, String, String),
    LocalStructMember(FileId, TextRange),
    GlobalStructMember(String, String, String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolOccurrence {
    pub file: FileId,
    pub range: TextRange,
    pub key: SymbolKey,
    pub decl: bool,
    pub language: Language,
}

pub(super) fn collect(workspace: &mut Workspace) -> Vec<SymbolOccurrence> {
    let mut occurrences = Vec::new();

    for occ in project_lucid_symbols(&workspace.db, workspace.project) {
        let Some(file) = workspace.file(occ.file) else {
            continue;
        };
        if !is_indexed(file.role) {
            continue;
        }
        let key = match &occ.key {
            LucidSymbolKey::Module(name) => SymbolKey::Module(name.clone()),
            LucidSymbolKey::Port(module, port) => SymbolKey::Port(module.clone(), port.clone()),
            LucidSymbolKey::Param(module, param) => SymbolKey::Param(module.clone(), param.clone()),
            LucidSymbolKey::Local(file, range) => SymbolKey::LucidLocal(*file, *range),
            LucidSymbolKey::Global(namespace, name) => {
                SymbolKey::Global(namespace.clone(), name.clone())
            }
            LucidSymbolKey::GlobalEnumVariant(namespace, enum_name, variant) => {
                SymbolKey::GlobalEnumVariant(namespace.clone(), enum_name.clone(), variant.clone())
            }
            LucidSymbolKey::LocalStructMember(file, range) => {
                SymbolKey::LocalStructMember(*file, *range)
            }
            LucidSymbolKey::GlobalStructMember(namespace, struct_name, member) => {
                SymbolKey::GlobalStructMember(
                    namespace.clone(),
                    struct_name.clone(),
                    member.clone(),
                )
            }
        };
        occurrences.push(SymbolOccurrence {
            file: occ.file,
            range: occ.range,
            key,
            decl: occ.decl,
            language: file.language,
        });
    }

    for occurrence in &workspace.cached_sv_analysis.occurrences {
        let Some(file) = workspace.file(occurrence.file) else {
            continue;
        };
        if !is_indexed(file.role) {
            continue;
        }
        let key = match &occurrence.key {
            SvSymbolKey::Module(name) => SymbolKey::Module(name.clone()),
            SvSymbolKey::Package(name) => SymbolKey::Package(name.clone()),
            SvSymbolKey::Interface(name) => SymbolKey::Interface(name.clone()),
            SvSymbolKey::Class(file, range) => SymbolKey::Class(*file, *range),
            SvSymbolKey::Port(module, port) => SymbolKey::Port(module.clone(), port.clone()),
            SvSymbolKey::Param(module, param) => SymbolKey::Param(module.clone(), param.clone()),
            SvSymbolKey::Local(file, range, kind) => SymbolKey::SvLocal(*file, *range, *kind),
            SvSymbolKey::Field(file, range) => SymbolKey::SvField(*file, *range),
            SvSymbolKey::Macro(file, range) => SymbolKey::SvMacro(*file, *range),
            SvSymbolKey::Include(target) => SymbolKey::Include(*target),
        };
        occurrences.push(SymbolOccurrence {
            file: occurrence.file,
            range: occurrence.range,
            key,
            decl: occurrence.decl,
            language: file.language,
        });
    }

    if let Some(top) = workspace.effective_top().map(str::to_owned) {
        let acf_files: Vec<FileId> = workspace
            .files
            .values()
            .filter(|file| file.language == Language::Acf && is_indexed(file.role))
            .map(|file| file.id)
            .collect();
        for file_id in acf_files {
            let Some(parsed) = workspace.acf_parse(file_id) else {
                continue;
            };
            let tree = parsed.tree();
            for pin in tree.pins() {
                let Some(port) = pin.port() else {
                    continue;
                };
                if let Some(name) = port
                    .syntax()
                    .children_with_tokens()
                    .filter_map(|element| element.into_token())
                    .find(|token| matches!(token.kind(), AcfKind::BASIC_NAME | AcfKind::FREQ_UNIT))
                {
                    occurrences.push(SymbolOccurrence {
                        file: file_id,
                        range: name.text_range(),
                        key: SymbolKey::Port(top.to_owned(), name.text().to_owned()),
                        decl: false,
                        language: Language::Acf,
                    });
                }
            }
            let Some(text) = workspace.file(file_id).map(|file| file.text.as_str()) else {
                continue;
            };
            for native in tree.native_blocks() {
                let Some(range) = native.body_range() else {
                    continue;
                };
                let start = usize::from(range.start());
                let end = usize::from(range.end());
                if let Some(body) = text.get(start..end) {
                    collect_acf_native_port_references(
                        file_id,
                        &top,
                        body,
                        start,
                        &mut occurrences,
                    );
                }
            }
        }
    }

    occurrences.sort_by(|left, right| {
        let left_path = workspace.file(left.file).map(|file| &file.path);
        let right_path = workspace.file(right.file).map(|file| &file.path);
        left_path
            .cmp(&right_path)
            .then_with(|| left.range.start().cmp(&right.range.start()))
            .then_with(|| left.range.end().cmp(&right.range.end()))
    });
    occurrences.dedup_by(|left, right| {
        left.file == right.file
            && left.range == right.range
            && left.key == right.key
            && left.decl == right.decl
    });
    occurrences
}

fn collect_acf_native_port_references(
    file: FileId,
    top: &str,
    body: &str,
    body_start: usize,
    occurrences: &mut Vec<SymbolOccurrence>,
) {
    let mut cursor = 0;
    while let Some(found) = body[cursor..].find("acf_port") {
        let start = cursor + found;
        let function_end = start + "acf_port".len();
        let previous_is_word = start > 0
            && (body.as_bytes()[start - 1].is_ascii_alphanumeric()
                || body.as_bytes()[start - 1] == b'_');
        if previous_is_word {
            cursor = function_end;
            continue;
        }
        let mut open = function_end;
        while body
            .as_bytes()
            .get(open)
            .is_some_and(u8::is_ascii_whitespace)
        {
            open += 1;
        }
        if body.as_bytes().get(open) != Some(&b'(') {
            cursor = function_end;
            continue;
        }
        let Some(close_offset) = body[open + 1..].find(')') else {
            break;
        };
        let close = open + 1 + close_offset;
        let argument = &body[open + 1..close];
        let trimmed = argument.trim();
        let leading = argument.len() - argument.trim_start().len();
        let name = trimmed.split(['[', '.']).next().unwrap_or_default();
        if !name.is_empty()
            && name
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic())
            && name
                .chars()
                .all(|character| character == '_' || character.is_ascii_alphanumeric())
        {
            let name_start = body_start + open + 1 + leading;
            occurrences.push(SymbolOccurrence {
                file,
                range: TextRange::new(
                    TextSize::from(name_start as u32),
                    TextSize::from((name_start + name.len()) as u32),
                ),
                key: SymbolKey::Port(top.to_owned(), name.to_owned()),
                decl: false,
                language: Language::Acf,
            });
        }
        cursor = close + 1;
    }
}

pub(super) fn valid_identifier(language: Language, name: &str) -> bool {
    match language {
        Language::Lucid => {
            let tokens = lex(name);
            tokens.len() == 1
                && u32::from(tokens[0].len) as usize == name.len()
                && matches!(
                    tokens[0].kind,
                    SyntaxKind::TYPE_ID | SyntaxKind::SPACE_ID | SyntaxKind::CONST_ID
                )
        }
        Language::SystemVerilog | Language::SystemVerilogHeader => {
            let mut chars = name.chars();
            let Some(first) = chars.next() else {
                return false;
            };
            (first == '_' || first.is_ascii_alphabetic())
                && chars.all(|character| {
                    character == '_' || character == '$' || character.is_ascii_alphanumeric()
                })
                && !SV_KEYWORDS
                    .split_whitespace()
                    .any(|keyword| keyword == name)
        }
        Language::Acf => {
            let mut chars = name.chars();
            let Some(first) = chars.next() else {
                return false;
            };
            (first.is_ascii_alphabetic())
                && chars.all(|character| character == '_' || character.is_ascii_alphanumeric())
                && name != "pin"
        }
        Language::Python | Language::NativeConstraint(_) | Language::Alp | Language::Xci => false,
    }
}

/// Files whose declarations and references are navigable. Library components are
/// indexed so definitions can open them, but `Workspace::rename` keeps them read-only.
fn is_indexed(role: FileRole) -> bool {
    matches!(
        role,
        FileRole::Source | FileRole::Library | FileRole::IpStub | FileRole::Test
    )
}

const SV_KEYWORDS: &str = "accept_on alias always always_comb always_ff always_latch and assert assign assume automatic before begin bind bins binsof bit break buf bufif0 bufif1 byte case casex casez cell chandle checker class clocking cmos config const constraint context continue cover covergroup coverpoint cross deassign default defparam design disable dist do edge else end endcase endchecker endclass endclocking endconfig endfunction endgenerate endgroup endinterface endmodule endpackage endprimitive endprogram endproperty endspecify endsequence endtable endtask enum event eventual expect export extends extern final first_match for force foreach forever fork forkjoin function generate genvar global if iff ifnone ignore_bins illegal_bins implements implies import incdir include initial inout input inside instance int integer interconnect interface intersect join join_any join_none large let liblist library local localparam logic longint macromodule matches medium modport module nand negedge new nexttime nmos nor noshowcancelled not notif0 notif1 null or output package packed parameter pmos posedge primitive priority program property protected pull0 pull1 pulldown pullup pulse pure rand randc randcase randsequence rcmos real realtime ref reg reject_on release repeat restrict return rnmos rpmos rtran rtranif0 rtranif1 s_always s_eventually s_nexttime s_until s_until_with scalared sequence shortint shortreal showcancelled signed small solve specify specparam static string strong strong0 strong1 struct super supply0 supply1 sync_accept_on sync_reject_on table tagged task this throughout time timeprecision timeunit tran tranif0 tranif1 tri tri0 tri1 triand trior trireg type typedef union unique unique0 unsigned use uwire var vectored virtual void wait wait_order wand weak weak0 weak1 while wildcard wire with within wor xnor xor";
