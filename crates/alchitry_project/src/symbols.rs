use std::collections::{HashMap, HashSet};

use acf_syntax::{SyntaxKind as AcfKind, ast::AstNode as AcfAstNode, parse as parse_acf};
use alchitry_diagnostics::FileId;
use lucid_syntax::{SyntaxKind, ast, lex, parse};
use sv_adapter::SvSymbolKey;
use text_size::{TextRange, TextSize};

use crate::{FileRole, Language, Workspace};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SymbolKey {
    Module(String),
    Port(String, String),
    Param(String, String),
    LucidLocal(FileId, TextRange),
    SvLocal(FileId, TextRange),
    Global(String, String),
    GlobalEnumVariant(String, String, String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolOccurrence {
    pub file: FileId,
    pub range: TextRange,
    pub key: SymbolKey,
    pub decl: bool,
    pub language: Language,
}

#[derive(Clone, Debug)]
struct LocalSymbol {
    key: SymbolKey,
    kind: LocalKind,
}

#[derive(Clone, Debug)]
enum LocalKind {
    Instance(String),
    Dff,
    Enum,
    Struct,
    Other,
}

#[derive(Default)]
struct ModuleMembers {
    ports: HashSet<String>,
    params: HashSet<String>,
}

struct ModuleRecord {
    file: FileId,
    module: ast::Module,
    name: String,
    params: HashMap<String, SymbolKey>,
    ports: HashMap<String, SymbolKey>,
    locals: HashMap<String, LocalSymbol>,
    enum_variants: HashMap<String, HashMap<String, SymbolKey>>,
    repeat_vars: HashMap<TextRange, RepeatVariable>,
}

struct RepeatVariable {
    name: String,
    key: SymbolKey,
    range: TextRange,
}

struct GlobalRecord {
    file: FileId,
    global: ast::Global,
}

#[derive(Default)]
struct GlobalIndex {
    entities: HashMap<String, HashMap<String, SymbolKey>>,
    enum_variants: HashMap<(String, String), HashMap<String, SymbolKey>>,
}

impl GlobalIndex {
    fn insert(&mut self, namespace: &str, name: &str) -> SymbolKey {
        let key = SymbolKey::Global(namespace.to_owned(), name.to_owned());
        self.entities
            .entry(namespace.to_owned())
            .or_default()
            .entry(name.to_owned())
            .or_insert_with(|| key.clone());
        key
    }

    fn insert_enum_variant(
        &mut self,
        namespace: &str,
        enum_name: &str,
        variant: &str,
    ) -> SymbolKey {
        let key = SymbolKey::GlobalEnumVariant(
            namespace.to_owned(),
            enum_name.to_owned(),
            variant.to_owned(),
        );
        self.enum_variants
            .entry((namespace.to_owned(), enum_name.to_owned()))
            .or_default()
            .entry(variant.to_owned())
            .or_insert_with(|| key.clone());
        key
    }

    fn entity(&self, namespace: &str, name: &str) -> Option<&SymbolKey> {
        self.entities.get(namespace)?.get(name)
    }

    fn enum_variant(&self, namespace: &str, enum_name: &str, variant: &str) -> Option<&SymbolKey> {
        self.enum_variants
            .get(&(namespace.to_owned(), enum_name.to_owned()))?
            .get(variant)
    }

    fn has_namespace(&self, namespace: &str) -> bool {
        self.entities.contains_key(namespace)
    }
}

pub(super) fn collect(workspace: &Workspace) -> Vec<SymbolOccurrence> {
    let mut occurrences = Vec::new();
    let mut modules = Vec::new();
    let mut external_modules = Vec::new();
    let mut globals = GlobalIndex::default();
    let mut global_records = Vec::new();

    for file in workspace
        .files
        .values()
        .filter(|file| file.language == Language::Lucid)
    {
        let parsed = parse(&file.text);
        let indexed = is_indexed(file.role);
        for item in parsed.tree().items() {
            match item {
                ast::Item::Module(module) => {
                    let Some(record) = module_record(file.id, module, indexed, &mut occurrences)
                    else {
                        continue;
                    };
                    if indexed && file.role != FileRole::IpStub {
                        modules.push(record);
                    } else {
                        external_modules.push(record);
                    }
                }
                ast::Item::Global(global) => {
                    index_global(&global, file.id, indexed, &mut globals, &mut occurrences);
                    if indexed {
                        global_records.push(GlobalRecord {
                            file: file.id,
                            global,
                        });
                    }
                }
            }
        }
    }

    let mut module_members = HashMap::new();
    for record in &external_modules {
        module_members.insert(record.name.clone(), members(record));
    }
    for module in &workspace.cached_sv_analysis.modules {
        module_members.insert(
            module.name.clone(),
            ModuleMembers {
                ports: module.ports.iter().map(|port| port.name.clone()).collect(),
                params: module
                    .params
                    .iter()
                    .filter(|param| !param.local)
                    .map(|param| param.name.clone())
                    .collect(),
            },
        );
    }
    for record in &modules {
        module_members.insert(record.name.clone(), members(record));
    }

    for record in &modules {
        collect_module_references(record, &module_members, &globals, &mut occurrences);
    }
    for global in &global_records {
        collect_global_references(global, &globals, &mut occurrences);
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
            SvSymbolKey::Port(module, port) => SymbolKey::Port(module.clone(), port.clone()),
            SvSymbolKey::Param(module, param) => SymbolKey::Param(module.clone(), param.clone()),
            SvSymbolKey::Local(file, range) => SymbolKey::SvLocal(*file, *range),
        };
        occurrences.push(SymbolOccurrence {
            file: occurrence.file,
            range: occurrence.range,
            key,
            decl: occurrence.decl,
            language: file.language,
        });
    }

    if let Some(top) = workspace.effective_top() {
        for file in workspace
            .files
            .values()
            .filter(|file| file.language == Language::Acf && is_indexed(file.role))
        {
            let parsed = parse_acf(&file.text);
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
                        file: file.id,
                        range: name.text_range(),
                        key: SymbolKey::Port(top.to_owned(), name.text().to_owned()),
                        decl: false,
                        language: Language::Acf,
                    });
                }
            }
            for native in tree.native_blocks() {
                let Some(range) = native.body_range() else {
                    continue;
                };
                let start = usize::from(range.start());
                let end = usize::from(range.end());
                if let Some(body) = file.text.get(start..end) {
                    collect_acf_native_port_references(file.id, top, body, start, &mut occurrences);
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
        Language::Python | Language::NativeConstraint(_) | Language::Alp => false,
    }
}

/// Files whose declarations and references are navigable. Library components are
/// indexed so definitions can open them, but `Workspace::rename` keeps them read-only.
fn is_indexed(role: FileRole) -> bool {
    matches!(
        role,
        FileRole::Source | FileRole::Library | FileRole::IpStub
    )
}

fn module_record(
    file: FileId,
    module: ast::Module,
    emit_declarations: bool,
    occurrences: &mut Vec<SymbolOccurrence>,
) -> Option<ModuleRecord> {
    let (name, range) = name_info(&module.name()?)?;
    if emit_declarations {
        push_occurrence(
            occurrences,
            file,
            Language::Lucid,
            range,
            SymbolKey::Module(name.clone()),
            true,
        );
    }
    let mut record = ModuleRecord {
        file,
        module,
        name,
        params: HashMap::new(),
        ports: HashMap::new(),
        locals: HashMap::new(),
        enum_variants: HashMap::new(),
        repeat_vars: HashMap::new(),
    };

    if let Some(params) = record.module.param_list() {
        for param in params.params() {
            if let Some(name) = param.name()
                && let Some((text, range)) = name_info(&name)
            {
                let key = SymbolKey::Param(record.name.clone(), text.clone());
                record.params.entry(text).or_insert_with(|| key.clone());
                if emit_declarations {
                    push_occurrence(occurrences, file, Language::Lucid, range, key, true);
                }
            }
        }
    }
    if let Some(ports) = record.module.port_list() {
        for port in ports.ports() {
            if let Some(name) = port.name()
                && let Some((text, range)) = name_info(&name)
            {
                let key = SymbolKey::Port(record.name.clone(), text.clone());
                record.ports.entry(text).or_insert_with(|| key.clone());
                if emit_declarations {
                    push_occurrence(occurrences, file, Language::Lucid, range, key, true);
                }
            }
        }
    }

    let nodes: Vec<_> = record.module.syntax().descendants().collect();
    for node in &nodes {
        match node.kind() {
            SyntaxKind::SIG_DEC => {
                if let Some(dec) = ast::SigDec::cast(node.clone()) {
                    add_local(
                        file,
                        dec.name(),
                        LocalKind::Other,
                        &mut record,
                        emit_declarations,
                        occurrences,
                    );
                }
            }
            SyntaxKind::DFF_DEC => {
                if let Some(dec) = ast::DffDec::cast(node.clone()) {
                    add_local(
                        file,
                        dec.name(),
                        LocalKind::Dff,
                        &mut record,
                        emit_declarations,
                        occurrences,
                    );
                }
            }
            SyntaxKind::CONST_DEC => {
                if let Some(dec) = ast::ConstDec::cast(node.clone()) {
                    add_local(
                        file,
                        dec.name(),
                        LocalKind::Other,
                        &mut record,
                        emit_declarations,
                        occurrences,
                    );
                }
            }
            SyntaxKind::ENUM_DEC => {
                if let Some(dec) = ast::EnumDec::cast(node.clone()) {
                    add_local(
                        file,
                        dec.name(),
                        LocalKind::Enum,
                        &mut record,
                        emit_declarations,
                        occurrences,
                    );
                    if let Some(enum_name) = dec
                        .name()
                        .and_then(|name| name_info(&name))
                        .map(|(text, _)| text)
                    {
                        let mut variants = HashMap::new();
                        for variant in dec.variants() {
                            if let Some((variant_text, variant_range)) = name_info(&variant) {
                                let key = SymbolKey::LucidLocal(file, variant_range);
                                variants.entry(variant_text).or_insert_with(|| key.clone());
                                if emit_declarations {
                                    push_occurrence(
                                        occurrences,
                                        file,
                                        Language::Lucid,
                                        variant_range,
                                        key,
                                        true,
                                    );
                                }
                            }
                        }
                        record.enum_variants.entry(enum_name).or_insert(variants);
                    }
                }
            }
            SyntaxKind::STRUCT_DEC => {
                if let Some(dec) = ast::StructDec::cast(node.clone()) {
                    add_local(
                        file,
                        dec.name(),
                        LocalKind::Struct,
                        &mut record,
                        emit_declarations,
                        occurrences,
                    );
                }
            }
            SyntaxKind::MODULE_INST => {
                if let Some(inst) = ast::ModuleInst::cast(node.clone()) {
                    let module_name = inst
                        .module_name()
                        .map(|name| name.text())
                        .unwrap_or_default();
                    add_local(
                        file,
                        inst.name(),
                        LocalKind::Instance(module_name),
                        &mut record,
                        emit_declarations,
                        occurrences,
                    );
                }
            }
            SyntaxKind::REPEAT_STAT => {
                if let Some(repeat) = ast::RepeatStat::cast(node.clone()) {
                    add_repeat_variable(file, &repeat, &mut record, emit_declarations, occurrences);
                }
            }
            _ => {}
        }
    }
    Some(record)
}

fn add_local(
    file: FileId,
    name: Option<ast::Name>,
    kind: LocalKind,
    record: &mut ModuleRecord,
    emit_declarations: bool,
    occurrences: &mut Vec<SymbolOccurrence>,
) {
    let Some(name) = name else {
        return;
    };
    let Some((text, range)) = name_info(&name) else {
        return;
    };
    let key = SymbolKey::LucidLocal(file, range);
    record.locals.entry(text).or_insert_with(|| LocalSymbol {
        key: key.clone(),
        kind,
    });
    if emit_declarations {
        push_occurrence(occurrences, file, Language::Lucid, range, key, true);
    }
}

fn add_repeat_variable(
    file: FileId,
    repeat: &ast::RepeatStat,
    record: &mut ModuleRecord,
    emit_declarations: bool,
    occurrences: &mut Vec<SymbolOccurrence>,
) {
    let expressions: Vec<_> = repeat.expressions().collect();
    if expressions.len() < 2 {
        return;
    }
    let Some(ast::Expr::Signal(signal)) = expressions.first() else {
        return;
    };
    if signal.bit_selection().is_some() || signal.names().count() != 1 {
        return;
    }
    let Some(name) = signal.name() else {
        return;
    };
    let Some((text, range)) = name_info(&name) else {
        return;
    };
    let variable = RepeatVariable {
        name: text,
        key: SymbolKey::LucidLocal(file, range),
        range,
    };
    if emit_declarations {
        push_occurrence(
            occurrences,
            file,
            Language::Lucid,
            range,
            variable.key.clone(),
            true,
        );
    }
    record
        .repeat_vars
        .insert(repeat.syntax().text_range(), variable);
}

fn index_global(
    global: &ast::Global,
    file: FileId,
    emit_declarations: bool,
    globals: &mut GlobalIndex,
    occurrences: &mut Vec<SymbolOccurrence>,
) {
    let Some((namespace, _)) = global.name().and_then(|name| name_info(&name)) else {
        return;
    };
    for stat in global.stats() {
        match stat {
            ast::GlobalStat::Const(dec) => {
                if let Some(name) = dec.name()
                    && let Some((text, range)) = name_info(&name)
                {
                    let key = globals.insert(&namespace, &text);
                    if emit_declarations {
                        push_occurrence(occurrences, file, Language::Lucid, range, key, true);
                    }
                }
            }
            ast::GlobalStat::Struct(dec) => {
                if let Some(name) = dec.name()
                    && let Some((text, range)) = name_info(&name)
                {
                    let key = globals.insert(&namespace, &text);
                    if emit_declarations {
                        push_occurrence(occurrences, file, Language::Lucid, range, key, true);
                    }
                }
            }
            ast::GlobalStat::Enum(dec) => {
                if let Some(name) = dec.name()
                    && let Some((enum_text, range)) = name_info(&name)
                {
                    let key = globals.insert(&namespace, &enum_text);
                    if emit_declarations {
                        push_occurrence(occurrences, file, Language::Lucid, range, key, true);
                    }
                    for variant in dec.variants() {
                        if let Some((variant_text, variant_range)) = name_info(&variant) {
                            let variant_key =
                                globals.insert_enum_variant(&namespace, &enum_text, &variant_text);
                            if emit_declarations {
                                push_occurrence(
                                    occurrences,
                                    file,
                                    Language::Lucid,
                                    variant_range,
                                    variant_key,
                                    true,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn collect_module_references(
    record: &ModuleRecord,
    module_members: &HashMap<String, ModuleMembers>,
    globals: &GlobalIndex,
    occurrences: &mut Vec<SymbolOccurrence>,
) {
    let repeat_declarations: HashSet<_> = record
        .repeat_vars
        .values()
        .map(|variable| variable.range)
        .collect();
    for node in record.module.syntax().descendants() {
        if let Some(signal) = ast::Signal::cast(node.clone()) {
            collect_signal_reference(
                record,
                &signal,
                &repeat_declarations,
                module_members,
                globals,
                occurrences,
            );
        }
        if let Some(struct_type) = ast::StructType::cast(node.clone()) {
            collect_struct_type_reference(record, &struct_type, globals, occurrences);
        }
        if let Some(inst) = ast::ModuleInst::cast(node.clone()) {
            if let Some(name) = inst.module_name()
                && let Some((text, range)) = name_info(&name)
                && module_members.contains_key(&text)
            {
                push_occurrence(
                    occurrences,
                    record.file,
                    Language::Lucid,
                    range,
                    SymbolKey::Module(text.clone()),
                    false,
                );
            }
            if let Some(module_name) = inst.module_name().map(|name| name.text())
                && let Some(members) = module_members.get(&module_name)
                && let Some(connections) = inst.inst_cons()
            {
                for connection in connections.connections() {
                    push_connection_reference(
                        record.file,
                        &module_name,
                        members,
                        connection,
                        occurrences,
                    );
                }
            }
        }
        if let Some(block) = ast::AssignBlock::cast(node) {
            collect_assign_block_references(record.file, &block, module_members, occurrences);
        }
    }
}

fn collect_signal_reference(
    record: &ModuleRecord,
    signal: &ast::Signal,
    repeat_declarations: &HashSet<TextRange>,
    module_members: &HashMap<String, ModuleMembers>,
    globals: &GlobalIndex,
    occurrences: &mut Vec<SymbolOccurrence>,
) {
    let names: Vec<_> = signal.names().collect();
    let Some(first) = names.first() else {
        return;
    };
    let Some((first_text, first_range)) = name_info(first) else {
        return;
    };
    if repeat_declarations.contains(&first_range) {
        return;
    }
    if let Some(variable) = repeat_binding(signal, record)
        && variable.name == first_text
    {
        push_occurrence(
            occurrences,
            record.file,
            Language::Lucid,
            first_range,
            variable.key.clone(),
            false,
        );
        return;
    }

    if let Some(local) = record.locals.get(&first_text) {
        push_occurrence(
            occurrences,
            record.file,
            Language::Lucid,
            first_range,
            local.key.clone(),
            false,
        );
        match &local.kind {
            LocalKind::Instance(module) => {
                if let Some(port) = names.get(1)
                    && let Some((port_name, range)) = name_info(port)
                    && module_members
                        .get(module)
                        .is_some_and(|members| members.ports.contains(&port_name))
                {
                    push_occurrence(
                        occurrences,
                        record.file,
                        Language::Lucid,
                        range,
                        SymbolKey::Port(module.clone(), port_name),
                        false,
                    );
                }
            }
            LocalKind::Enum => {
                if let Some(variant) = names.get(1)
                    && let Some((variant_name, range)) = name_info(variant)
                    && let Some(variant_key) = record
                        .enum_variants
                        .get(&first_text)
                        .and_then(|variants| variants.get(&variant_name))
                {
                    push_occurrence(
                        occurrences,
                        record.file,
                        Language::Lucid,
                        range,
                        variant_key.clone(),
                        false,
                    );
                }
            }
            LocalKind::Dff | LocalKind::Struct | LocalKind::Other => {}
        }
        return;
    }
    if let Some(key) = record.params.get(&first_text) {
        push_occurrence(
            occurrences,
            record.file,
            Language::Lucid,
            first_range,
            key.clone(),
            false,
        );
        return;
    }
    if let Some(key) = record.ports.get(&first_text) {
        push_occurrence(
            occurrences,
            record.file,
            Language::Lucid,
            first_range,
            key.clone(),
            false,
        );
        return;
    }
    if globals.has_namespace(&first_text)
        && let Some(second) = names.get(1)
        && let Some((second_text, range)) = name_info(second)
        && let Some(key) = globals.entity(&first_text, &second_text)
    {
        push_occurrence(
            occurrences,
            record.file,
            Language::Lucid,
            range,
            key.clone(),
            false,
        );
        if let Some(third) = names.get(2)
            && let Some((third_text, variant_range)) = name_info(third)
            && let Some(variant_key) = globals.enum_variant(&first_text, &second_text, &third_text)
        {
            push_occurrence(
                occurrences,
                record.file,
                Language::Lucid,
                variant_range,
                variant_key.clone(),
                false,
            );
        }
    }
}

fn repeat_binding<'a>(
    signal: &ast::Signal,
    record: &'a ModuleRecord,
) -> Option<&'a RepeatVariable> {
    let signal_range = signal.syntax().text_range();
    for ancestor in signal.syntax().ancestors() {
        let Some(variable) = record.repeat_vars.get(&ancestor.text_range()) else {
            continue;
        };
        let Some(repeat) = ast::RepeatStat::cast(ancestor) else {
            continue;
        };
        let Some(block) = repeat.block() else {
            continue;
        };
        if contains_range(block.syntax().text_range(), signal_range) {
            return Some(variable);
        }
    }
    None
}

fn contains_range(outer: TextRange, inner: TextRange) -> bool {
    outer.start() <= inner.start() && inner.end() <= outer.end()
}

fn collect_struct_type_reference(
    record: &ModuleRecord,
    struct_type: &ast::StructType,
    globals: &GlobalIndex,
    occurrences: &mut Vec<SymbolOccurrence>,
) {
    let names: Vec<_> = struct_type.names().collect();
    match names.as_slice() {
        [name] => {
            let Some((text, range)) = name_info(name) else {
                return;
            };
            let Some(local) = record.locals.get(&text) else {
                return;
            };
            if matches!(local.kind, LocalKind::Struct) {
                push_occurrence(
                    occurrences,
                    record.file,
                    Language::Lucid,
                    range,
                    local.key.clone(),
                    false,
                );
            }
        }
        [namespace, entity] => {
            let Some((namespace, _)) = name_info(namespace) else {
                return;
            };
            let Some((entity, range)) = name_info(entity) else {
                return;
            };
            if let Some(key) = globals.entity(&namespace, &entity) {
                push_occurrence(
                    occurrences,
                    record.file,
                    Language::Lucid,
                    range,
                    key.clone(),
                    false,
                );
            }
        }
        _ => {}
    }
}

fn collect_assign_block_references(
    file: FileId,
    block: &ast::AssignBlock,
    module_members: &HashMap<String, ModuleMembers>,
    occurrences: &mut Vec<SymbolOccurrence>,
) {
    let module_names: Vec<_> = block
        .syntax()
        .descendants()
        .filter_map(ast::ModuleInst::cast)
        .filter_map(|inst| inst.module_name().map(|name| name.text()))
        .collect();
    let Some(module_name) = module_names.first() else {
        return;
    };
    if module_names.iter().any(|name| name != module_name) {
        return;
    }
    let Some(members) = module_members.get(module_name) else {
        return;
    };
    let Some(con_list) = block.con_list() else {
        return;
    };
    for connection in con_list.connections() {
        push_connection_reference(file, module_name, members, connection, occurrences);
    }
}

fn push_connection_reference(
    file: FileId,
    module: &str,
    members: &ModuleMembers,
    connection: ast::Connection,
    occurrences: &mut Vec<SymbolOccurrence>,
) {
    let (name, is_param) = match connection {
        ast::Connection::Sig(connection) => (connection.name(), false),
        ast::Connection::Param(connection) => (connection.name(), true),
    };
    let Some((name, range)) = name.and_then(|name| name_info(&name)) else {
        return;
    };
    let known = if is_param {
        members.params.contains(&name)
    } else {
        members.ports.contains(&name)
    };
    if !known {
        return;
    }
    let key = if is_param {
        SymbolKey::Param(module.to_owned(), name)
    } else {
        SymbolKey::Port(module.to_owned(), name)
    };
    push_occurrence(occurrences, file, Language::Lucid, range, key, false);
}

fn collect_global_references(
    record: &GlobalRecord,
    globals: &GlobalIndex,
    occurrences: &mut Vec<SymbolOccurrence>,
) {
    for node in record.global.syntax().descendants() {
        if let Some(signal) = ast::Signal::cast(node.clone()) {
            let names: Vec<_> = signal.names().collect();
            if let [namespace, entity, rest @ ..] = names.as_slice()
                && let Some((namespace, _)) = name_info(namespace)
                && let Some((entity, range)) = name_info(entity)
                && let Some(key) = globals.entity(&namespace, &entity)
            {
                push_occurrence(
                    occurrences,
                    record.file,
                    Language::Lucid,
                    range,
                    key.clone(),
                    false,
                );
                if let Some(variant) = rest.first()
                    && let Some((variant_text, variant_range)) = name_info(variant)
                    && let Some(variant_key) =
                        globals.enum_variant(&namespace, &entity, &variant_text)
                {
                    push_occurrence(
                        occurrences,
                        record.file,
                        Language::Lucid,
                        variant_range,
                        variant_key.clone(),
                        false,
                    );
                }
            }
        }
        if let Some(struct_type) = ast::StructType::cast(node) {
            let names: Vec<_> = struct_type.names().collect();
            if let [namespace, entity] = names.as_slice()
                && let Some((namespace, _)) = name_info(namespace)
                && let Some((entity, range)) = name_info(entity)
                && let Some(key) = globals.entity(&namespace, &entity)
            {
                push_occurrence(
                    occurrences,
                    record.file,
                    Language::Lucid,
                    range,
                    key.clone(),
                    false,
                );
            }
        }
    }
}

fn members(record: &ModuleRecord) -> ModuleMembers {
    ModuleMembers {
        ports: record.ports.keys().cloned().collect(),
        params: record.params.keys().cloned().collect(),
    }
}

fn name_info(name: &ast::Name) -> Option<(String, TextRange)> {
    let token = name
        .syntax()
        .descendants_with_tokens()
        .find_map(|element| {
            let token = element.into_token()?;
            matches!(
                token.kind(),
                SyntaxKind::TYPE_ID | SyntaxKind::SPACE_ID | SyntaxKind::CONST_ID
            )
            .then_some(token)
        })?;
    Some((token.text().to_owned(), token.text_range()))
}

fn push_occurrence(
    occurrences: &mut Vec<SymbolOccurrence>,
    file: FileId,
    language: Language,
    range: TextRange,
    key: SymbolKey,
    decl: bool,
) {
    occurrences.push(SymbolOccurrence {
        file,
        range,
        key,
        decl,
        language,
    });
}

const SV_KEYWORDS: &str = "accept_on alias always always_comb always_ff always_latch and assert assign assume automatic before begin bind bins binsof bit break buf bufif0 bufif1 byte case casex casez cell chandle checker class clocking cmos config const constraint context continue cover covergroup coverpoint cross deassign default defparam design disable dist do edge else end endcase endchecker endclass endclocking endconfig endfunction endgenerate endgroup endinterface endmodule endpackage endprimitive endprogram endproperty endspecify endsequence endtable endtask enum event eventual expect export extends extern final first_match for force foreach forever fork forkjoin function generate genvar global if iff ifnone ignore_bins illegal_bins implements implies import incdir include initial inout input inside instance int integer interconnect interface intersect join join_any join_none large let liblist library local localparam logic longint macromodule matches medium modport module nand negedge new nexttime nmos nor noshowcancelled not notif0 notif1 null or output package packed parameter pmos posedge primitive priority program property protected pull0 pull1 pulldown pullup pulse pure rand randc randcase randsequence rcmos real realtime ref reg reject_on release repeat restrict return rnmos rpmos rtran rtranif0 rtranif1 s_always s_eventually s_nexttime s_until s_until_with scalared sequence shortint shortreal showcancelled signed small solve specify specparam static string strong strong0 strong1 struct super supply0 supply1 sync_accept_on sync_reject_on table tagged task this throughout time timeprecision timeunit tran tranif0 tranif1 tri tri0 tri1 triand trior trireg type typedef union unique unique0 unsigned use uwire var vectored virtual void wait wait_order wand weak weak0 weak1 while wildcard wire with within wor xnor xor";
