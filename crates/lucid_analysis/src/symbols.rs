use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::FileId;
use lucid_syntax::{SyntaxKind, ast};
use text_size::TextRange;

use crate::db::{Db, ModuleRef, Project};
use crate::index::project_index;
use crate::syntax::parse_file;

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub enum LucidSymbolKey {
    Module(String),
    Port(String, String),
    Param(String, String),
    Local(FileId, TextRange),
    Global(String, String),
    GlobalEnumVariant(String, String, String),
    LocalStructMember(FileId, TextRange),
    GlobalStructMember(String, String, String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct LucidSymbolOccurrence {
    pub file: FileId,
    pub range: TextRange,
    pub key: LucidSymbolKey,
    pub decl: bool,
}

#[derive(Clone, Debug)]
struct LocalSymbol {
    key: LucidSymbolKey,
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum StructRef {
    Local(String),
    Global(String, String),
}

type StructMemberMap = HashMap<String, (LucidSymbolKey, Option<StructRef>)>;

#[derive(Default)]
struct ModuleMembers {
    ports: HashSet<String>,
    params: HashSet<String>,
    port_structs: HashMap<String, StructRef>,
}

struct ModuleRecord {
    file: FileId,
    syntax: lucid_syntax::SyntaxNode,
    name: String,
    hls_kind: Option<ast::HlsKind>,
    hls_backpressure: bool,
    mem_ports: Vec<String>,
    params: HashMap<String, LucidSymbolKey>,
    ports: HashMap<String, LucidSymbolKey>,
    port_structs: HashMap<String, StructRef>,
    locals: HashMap<String, LocalSymbol>,
    local_structs: HashMap<String, StructRef>,
    struct_members: HashMap<String, StructMemberMap>,
    enum_variants: HashMap<String, HashMap<String, LucidSymbolKey>>,
    loop_vars: HashMap<TextRange, LoopVariable>,
}

struct LoopVariable {
    name: String,
    key: LucidSymbolKey,
    range: TextRange,
}

struct GlobalRecord {
    file: FileId,
    global: ast::Global,
}

#[derive(Default)]
struct GlobalIndex {
    entities: HashMap<String, HashMap<String, LucidSymbolKey>>,
    enum_variants: HashMap<(String, String), HashMap<String, LucidSymbolKey>>,
    struct_members: HashMap<(String, String), StructMemberMap>,
    const_structs: HashMap<(String, String), StructRef>,
}

impl GlobalIndex {
    fn insert(&mut self, namespace: &str, name: &str) -> LucidSymbolKey {
        let key = LucidSymbolKey::Global(namespace.to_owned(), name.to_owned());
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
    ) -> LucidSymbolKey {
        let key = LucidSymbolKey::GlobalEnumVariant(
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

    fn insert_struct_member(
        &mut self,
        namespace: &str,
        struct_name: &str,
        member_name: &str,
        nested_struct: Option<StructRef>,
    ) -> LucidSymbolKey {
        let key = LucidSymbolKey::GlobalStructMember(
            namespace.to_owned(),
            struct_name.to_owned(),
            member_name.to_owned(),
        );
        self.struct_members
            .entry((namespace.to_owned(), struct_name.to_owned()))
            .or_default()
            .entry(member_name.to_owned())
            .or_insert_with(|| (key.clone(), nested_struct));
        key
    }

    fn insert_const_struct(&mut self, namespace: &str, name: &str, struct_ref: StructRef) {
        self.const_structs
            .insert((namespace.to_owned(), name.to_owned()), struct_ref);
    }

    fn entity(&self, namespace: &str, name: &str) -> Option<&LucidSymbolKey> {
        self.entities.get(namespace)?.get(name)
    }

    fn enum_variant(
        &self,
        namespace: &str,
        enum_name: &str,
        variant: &str,
    ) -> Option<&LucidSymbolKey> {
        self.enum_variants
            .get(&(namespace.to_owned(), enum_name.to_owned()))?
            .get(variant)
    }

    fn struct_member(
        &self,
        namespace: &str,
        struct_name: &str,
        member_name: &str,
    ) -> Option<&(LucidSymbolKey, Option<StructRef>)> {
        self.struct_members
            .get(&(namespace.to_owned(), struct_name.to_owned()))?
            .get(member_name)
    }

    fn const_struct(&self, namespace: &str, name: &str) -> Option<&StructRef> {
        self.const_structs
            .get(&(namespace.to_owned(), name.to_owned()))
    }

    fn has_namespace(&self, namespace: &str) -> bool {
        self.entities.contains_key(namespace)
    }
}

#[salsa::tracked(returns(ref))]
pub fn project_lucid_symbols(db: &dyn Db, project: Project) -> Vec<LucidSymbolOccurrence> {
    let mut occurrences = Vec::new();
    let mut modules = Vec::new();
    let mut external_modules = Vec::new();
    let mut globals = GlobalIndex::default();
    let mut global_records = Vec::new();

    for &file in project.files(db) {
        let parsed = parse_file(db, file);
        let file_id = file.id(db);
        for item in parsed.tree().items() {
            match item {
                ast::Item::Module(module) => {
                    if let Some(record) = module_record(file_id, module, true, &mut occurrences) {
                        modules.push(record);
                    }
                }
                ast::Item::Global(global) => {
                    index_global(&global, file_id, true, &mut globals, &mut occurrences);
                    global_records.push(GlobalRecord {
                        file: file_id,
                        global,
                    });
                }
                ast::Item::HlsModule(module) => {
                    if let Some(record) = hls_module_record(file_id, module, true, &mut occurrences)
                    {
                        modules.push(record);
                    }
                }
            }
        }
    }

    for &file in project.extern_files(db) {
        let parsed = parse_file(db, file);
        let file_id = file.id(db);
        for item in parsed.tree().items() {
            match item {
                ast::Item::Module(module) => {
                    if let Some(record) = module_record(file_id, module, true, &mut occurrences) {
                        external_modules.push(record);
                    }
                }
                ast::Item::Global(global) => {
                    index_global(&global, file_id, true, &mut globals, &mut occurrences);
                }
                ast::Item::HlsModule(module) => {
                    if let Some(record) = hls_module_record(file_id, module, true, &mut occurrences)
                    {
                        external_modules.push(record);
                    }
                }
            }
        }
    }

    let mut module_members = HashMap::new();
    for record in &external_modules {
        module_members.insert(record.name.clone(), members(record));
    }
    let index = project_index(db, project);
    for (name, module_ref) in &index.modules {
        if let ModuleRef::External(external) = module_ref {
            let interface = external.interface(db);
            module_members.insert(
                name.clone(),
                ModuleMembers {
                    ports: interface
                        .ports
                        .iter()
                        .map(|port| port.name.clone())
                        .collect(),
                    params: interface
                        .params
                        .iter()
                        .map(|param| param.name.clone())
                        .collect(),
                    port_structs: HashMap::new(),
                },
            );
        }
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

    occurrences
}

fn module_record(
    file: FileId,
    module: ast::Module,
    emit_declarations: bool,
    occurrences: &mut Vec<LucidSymbolOccurrence>,
) -> Option<ModuleRecord> {
    let name_node = module.name()?;
    let param_list = module.param_list();
    let port_list = module.port_list();
    build_module_record(
        file,
        module.syntax().clone(),
        name_node,
        None,
        false,
        param_list,
        port_list,
        emit_declarations,
        occurrences,
    )
}

fn hls_module_record(
    file: FileId,
    module: ast::HlsModule,
    emit_declarations: bool,
    occurrences: &mut Vec<LucidSymbolOccurrence>,
) -> Option<ModuleRecord> {
    let name_node = module.name()?;
    let hls_kind = module.kind();
    let backpressure = module
        .attributes()
        .any(|attr| attr.name().is_some_and(|n| n.text() == "backpressure"));
    let param_list = module.param_list();
    let port_list = module.port_list();
    build_module_record(
        file,
        module.syntax().clone(),
        name_node,
        Some(hls_kind),
        backpressure,
        param_list,
        port_list,
        emit_declarations,
        occurrences,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_module_record(
    file: FileId,
    syntax: lucid_syntax::SyntaxNode,
    name_node: ast::Name,
    hls_kind: Option<ast::HlsKind>,
    hls_backpressure: bool,
    param_list: Option<ast::ParamList>,
    port_list: Option<ast::PortList>,
    emit_declarations: bool,
    occurrences: &mut Vec<LucidSymbolOccurrence>,
) -> Option<ModuleRecord> {
    let (name, range) = name_info(&name_node)?;
    if emit_declarations {
        push_occurrence(
            occurrences,
            file,
            range,
            LucidSymbolKey::Module(name.clone()),
            true,
        );
    }
    let mut record = ModuleRecord {
        file,
        syntax,
        name,
        hls_kind,
        hls_backpressure,
        mem_ports: Vec::new(),
        params: HashMap::new(),
        ports: HashMap::new(),
        port_structs: HashMap::new(),
        locals: HashMap::new(),
        local_structs: HashMap::new(),
        struct_members: HashMap::new(),
        enum_variants: HashMap::new(),
        loop_vars: HashMap::new(),
    };

    if let Some(params) = param_list {
        for param in params.params() {
            if let Some(name) = param.name()
                && let Some((text, range)) = name_info(&name)
            {
                let key = LucidSymbolKey::Param(record.name.clone(), text.clone());
                record.params.entry(text).or_insert_with(|| key.clone());
                if emit_declarations {
                    push_occurrence(occurrences, file, range, key, true);
                }
            }
        }
    }
    if let Some(ports) = port_list {
        for port in ports.ports() {
            if let Some(name) = port.name()
                && let Some((text, range)) = name_info(&name)
            {
                if port.is_mem() {
                    record.mem_ports.push(text.clone());
                }
                let key = LucidSymbolKey::Port(record.name.clone(), text.clone());
                record
                    .ports
                    .entry(text.clone())
                    .or_insert_with(|| key.clone());
                if let Some(struct_ref) = port
                    .width()
                    .and_then(|width| width.struct_type())
                    .and_then(|struct_type| parse_struct_type_ref(&struct_type, None))
                {
                    record.port_structs.entry(text).or_insert(struct_ref);
                }
                if emit_declarations {
                    push_occurrence(occurrences, file, range, key, true);
                }
            }
        }
    }

    let nodes: Vec<_> = record.syntax.descendants().collect();
    for node in &nodes {
        match node.kind() {
            SyntaxKind::SIG_DEC => {
                if let Some(dec) = ast::SigDec::cast(node.clone()) {
                    if let Some(name) = dec.name()
                        && let Some((text, _)) = name_info(&name)
                        && let Some(struct_ref) = dec
                            .width()
                            .and_then(|width| width.struct_type())
                            .and_then(|struct_type| parse_struct_type_ref(&struct_type, None))
                    {
                        record.local_structs.entry(text).or_insert(struct_ref);
                    }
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
            SyntaxKind::VAR_DEC => {
                if let Some(dec) = ast::VarDec::cast(node.clone()) {
                    if let Some(name) = dec.name()
                        && let Some((text, _)) = name_info(&name)
                        && let Some(struct_ref) = dec
                            .width()
                            .and_then(|width| width.struct_type())
                            .and_then(|struct_type| parse_struct_type_ref(&struct_type, None))
                    {
                        record.local_structs.entry(text).or_insert(struct_ref);
                    }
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
            SyntaxKind::MEM_DEC => {
                if let Some(dec) = ast::MemDec::cast(node.clone()) {
                    if let Some(name) = dec.name()
                        && let Some((text, _)) = name_info(&name)
                        && let Some(struct_ref) = dec
                            .width()
                            .and_then(|width| width.struct_type())
                            .and_then(|struct_type| parse_struct_type_ref(&struct_type, None))
                    {
                        record.local_structs.entry(text).or_insert(struct_ref);
                    }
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
                    if let Some(name) = dec.name()
                        && let Some((text, _)) = name_info(&name)
                        && let Some(struct_ref) = dec
                            .width()
                            .and_then(|width| width.struct_type())
                            .and_then(|struct_type| parse_struct_type_ref(&struct_type, None))
                    {
                        record.local_structs.entry(text).or_insert(struct_ref);
                    }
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
                    if let Some(name) = dec.name()
                        && let Some((text, _)) = name_info(&name)
                        && let Some(ast::Expr::StructConst(struct_const)) = dec.value()
                        && let Some(struct_type) = struct_const.struct_type()
                        && let Some(struct_ref) = parse_struct_type_ref(&struct_type, None)
                    {
                        record.local_structs.entry(text).or_insert(struct_ref);
                    }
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
                                let key = LucidSymbolKey::Local(file, variant_range);
                                variants.entry(variant_text).or_insert_with(|| key.clone());
                                if emit_declarations {
                                    push_occurrence(occurrences, file, variant_range, key, true);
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
                    if let Some(struct_name) = dec
                        .name()
                        .and_then(|name| name_info(&name))
                        .map(|(text, _)| text)
                    {
                        let mut members = HashMap::new();
                        for member in dec.members() {
                            if let Some(name) = member.name()
                                && let Some((member_text, member_range)) = name_info(&name)
                            {
                                let nested = member
                                    .width()
                                    .and_then(|width| width.struct_type())
                                    .and_then(|struct_type| {
                                        parse_struct_type_ref(&struct_type, None)
                                    });
                                let key = LucidSymbolKey::LocalStructMember(file, member_range);
                                members
                                    .entry(member_text)
                                    .or_insert_with(|| (key.clone(), nested));
                                if emit_declarations {
                                    push_occurrence(occurrences, file, member_range, key, true);
                                }
                            }
                        }
                        record.struct_members.entry(struct_name).or_insert(members);
                    }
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
                    add_loop_variable(
                        file,
                        repeat.syntax().text_range(),
                        repeat.expressions().collect(),
                        &mut record,
                        emit_declarations,
                        occurrences,
                    );
                }
            }
            SyntaxKind::FOR_STAT => {
                if let Some(for_stat) = ast::ForStat::cast(node.clone()) {
                    add_loop_variable(
                        file,
                        for_stat.syntax().text_range(),
                        for_stat.expressions().collect(),
                        &mut record,
                        emit_declarations,
                        occurrences,
                    );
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
    occurrences: &mut Vec<LucidSymbolOccurrence>,
) {
    let Some(name) = name else {
        return;
    };
    let Some((text, range)) = name_info(&name) else {
        return;
    };
    let key = LucidSymbolKey::Local(file, range);
    record.locals.entry(text).or_insert_with(|| LocalSymbol {
        key: key.clone(),
        kind,
    });
    if emit_declarations {
        push_occurrence(occurrences, file, range, key, true);
    }
}

fn add_loop_variable(
    file: FileId,
    stmt_range: TextRange,
    expressions: Vec<ast::Expr>,
    record: &mut ModuleRecord,
    emit_declarations: bool,
    occurrences: &mut Vec<LucidSymbolOccurrence>,
) {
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
    let variable = LoopVariable {
        name: text,
        key: LucidSymbolKey::Local(file, range),
        range,
    };
    if emit_declarations {
        push_occurrence(occurrences, file, range, variable.key.clone(), true);
    }
    record.loop_vars.insert(stmt_range, variable);
}

fn index_global(
    global: &ast::Global,
    file: FileId,
    emit_declarations: bool,
    globals: &mut GlobalIndex,
    occurrences: &mut Vec<LucidSymbolOccurrence>,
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
                    if let Some(ast::Expr::StructConst(struct_const)) = dec.value()
                        && let Some(struct_type) = struct_const.struct_type()
                        && let Some(struct_ref) =
                            parse_struct_type_ref(&struct_type, Some(&namespace))
                    {
                        globals.insert_const_struct(&namespace, &text, struct_ref);
                    }
                    if emit_declarations {
                        push_occurrence(occurrences, file, range, key, true);
                    }
                }
            }
            ast::GlobalStat::Struct(dec) => {
                if let Some(name) = dec.name()
                    && let Some((text, range)) = name_info(&name)
                {
                    let key = globals.insert(&namespace, &text);
                    if emit_declarations {
                        push_occurrence(occurrences, file, range, key, true);
                    }
                    for member in dec.members() {
                        if let Some(member_name) = member.name()
                            && let Some((member_text, member_range)) = name_info(&member_name)
                        {
                            let nested = member
                                .width()
                                .and_then(|width| width.struct_type())
                                .and_then(|struct_type| {
                                    parse_struct_type_ref(&struct_type, Some(&namespace))
                                });
                            let member_key = globals.insert_struct_member(
                                &namespace,
                                &text,
                                &member_text,
                                nested,
                            );
                            if emit_declarations {
                                push_occurrence(occurrences, file, member_range, member_key, true);
                            }
                        }
                    }
                }
            }
            ast::GlobalStat::Enum(dec) => {
                if let Some(name) = dec.name()
                    && let Some((enum_text, range)) = name_info(&name)
                {
                    let key = globals.insert(&namespace, &enum_text);
                    if emit_declarations {
                        push_occurrence(occurrences, file, range, key, true);
                    }
                    for variant in dec.variants() {
                        if let Some((variant_text, variant_range)) = name_info(&variant) {
                            let variant_key =
                                globals.insert_enum_variant(&namespace, &enum_text, &variant_text);
                            if emit_declarations {
                                push_occurrence(
                                    occurrences,
                                    file,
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
    occurrences: &mut Vec<LucidSymbolOccurrence>,
) {
    let loop_declarations: HashSet<_> = record
        .loop_vars
        .values()
        .map(|variable| variable.range)
        .collect();
    for node in record.syntax.descendants() {
        if let Some(signal) = ast::Signal::cast(node.clone()) {
            collect_signal_reference(
                record,
                &signal,
                &loop_declarations,
                module_members,
                globals,
                occurrences,
            );
        }
        if let Some(call) = ast::CallExpr::cast(node.clone())
            && let Some(name) = call.name()
            && let Some((callee_text, callee_range)) = name_info(&name)
            && let Some(local) = record.locals.get(&callee_text)
        {
            push_occurrence(
                occurrences,
                record.file,
                callee_range,
                local.key.clone(),
                false,
            );
        }
        if let Some(struct_type) = ast::StructType::cast(node.clone()) {
            collect_struct_type_reference(record, &struct_type, globals, occurrences);
        }
        if let Some(struct_const) = ast::StructConst::cast(node.clone()) {
            collect_struct_const_member_references(
                record.file,
                Some(record),
                None,
                &struct_const,
                globals,
                occurrences,
            );
        }
        if let Some(inst) = ast::ModuleInst::cast(node.clone()) {
            if let Some(name) = inst.module_name()
                && let Some((text, range)) = name_info(&name)
                && module_members.contains_key(&text)
            {
                push_occurrence(
                    occurrences,
                    record.file,
                    range,
                    LucidSymbolKey::Module(text.clone()),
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
    loop_declarations: &HashSet<TextRange>,
    module_members: &HashMap<String, ModuleMembers>,
    globals: &GlobalIndex,
    occurrences: &mut Vec<LucidSymbolOccurrence>,
) {
    let names: Vec<_> = signal.names().collect();
    let Some(first) = names.first() else {
        return;
    };
    let Some((first_text, first_range)) = name_info(first) else {
        return;
    };
    if loop_declarations.contains(&first_range) {
        return;
    }
    if let Some(variable) = loop_var_binding(signal, record)
        && variable.name == first_text
    {
        push_occurrence(
            occurrences,
            record.file,
            first_range,
            variable.key.clone(),
            false,
        );
        return;
    }

    let mut current_struct: Option<StructRef> = None;
    let mut next_idx = 1usize;

    if let Some(local) = record.locals.get(&first_text) {
        push_occurrence(
            occurrences,
            record.file,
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
                        range,
                        LucidSymbolKey::Port(module.clone(), port_name.clone()),
                        false,
                    );
                    if let Some(struct_ref) = module_members
                        .get(module)
                        .and_then(|members| members.port_structs.get(&port_name))
                    {
                        current_struct = Some(struct_ref.clone());
                        next_idx = 2;
                    }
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
                    push_occurrence(occurrences, record.file, range, variant_key.clone(), false);
                }
            }
            LocalKind::Dff => {
                if let Some(struct_ref) = record.local_structs.get(&first_text)
                    && names
                        .get(1)
                        .and_then(name_info)
                        .is_some_and(|(name, _)| matches!(name.as_str(), "q" | "d"))
                {
                    current_struct = Some(struct_ref.clone());
                    next_idx = 2;
                }
            }
            LocalKind::Other => {
                if let Some(struct_ref) = record.local_structs.get(&first_text) {
                    current_struct = Some(struct_ref.clone());
                    next_idx = 1;
                }
            }
            LocalKind::Struct => {}
        }
    } else if let Some(key) = record.params.get(&first_text) {
        push_occurrence(occurrences, record.file, first_range, key.clone(), false);
    } else if let Some(key) = record.ports.get(&first_text) {
        push_occurrence(occurrences, record.file, first_range, key.clone(), false);
        if let Some(struct_ref) = record.port_structs.get(&first_text) {
            current_struct = Some(struct_ref.clone());
            next_idx = 1;
        }
    } else if globals.has_namespace(&first_text)
        && let Some(second) = names.get(1)
        && let Some((second_text, range)) = name_info(second)
        && let Some(key) = globals.entity(&first_text, &second_text)
    {
        push_occurrence(occurrences, record.file, range, key.clone(), false);
        if let Some(third) = names.get(2)
            && let Some((third_text, variant_range)) = name_info(third)
            && let Some(variant_key) = globals.enum_variant(&first_text, &second_text, &third_text)
        {
            push_occurrence(
                occurrences,
                record.file,
                variant_range,
                variant_key.clone(),
                false,
            );
        } else if let Some(struct_ref) = globals.const_struct(&first_text, &second_text) {
            current_struct = Some(struct_ref.clone());
            next_idx = 2;
        }
    }

    while let Some(struct_ref) = current_struct
        && let Some(member_ast) = names.get(next_idx)
        && let Some((member_name, member_range)) = name_info(member_ast)
        && let Some((member_key, nested_struct)) =
            resolve_struct_member(Some(record), globals, &struct_ref, &member_name)
    {
        push_occurrence(
            occurrences,
            record.file,
            member_range,
            member_key.clone(),
            false,
        );
        current_struct = nested_struct.clone();
        next_idx += 1;
    }
}

fn loop_var_binding<'a>(
    signal: &ast::Signal,
    record: &'a ModuleRecord,
) -> Option<&'a LoopVariable> {
    let signal_range = signal.syntax().text_range();
    for ancestor in signal.syntax().ancestors() {
        let Some(variable) = record.loop_vars.get(&ancestor.text_range()) else {
            continue;
        };
        let block = ast::RepeatStat::cast(ancestor.clone())
            .and_then(|repeat| repeat.block())
            .or_else(|| ast::ForStat::cast(ancestor).and_then(|for_stat| for_stat.block()));
        let Some(block) = block else {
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
    occurrences: &mut Vec<LucidSymbolOccurrence>,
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
                push_occurrence(occurrences, record.file, range, local.key.clone(), false);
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
                push_occurrence(occurrences, record.file, range, key.clone(), false);
            }
        }
        _ => {}
    }
}

fn collect_assign_block_references(
    file: FileId,
    block: &ast::AssignBlock,
    module_members: &HashMap<String, ModuleMembers>,
    occurrences: &mut Vec<LucidSymbolOccurrence>,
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
    occurrences: &mut Vec<LucidSymbolOccurrence>,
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
        LucidSymbolKey::Param(module.to_owned(), name)
    } else {
        LucidSymbolKey::Port(module.to_owned(), name)
    };
    push_occurrence(occurrences, file, range, key, false);
}

fn collect_global_references(
    record: &GlobalRecord,
    globals: &GlobalIndex,
    occurrences: &mut Vec<LucidSymbolOccurrence>,
) {
    let global_namespace = record
        .global
        .name()
        .and_then(|name| name_info(&name))
        .map(|(text, _)| text);
    for node in record.global.syntax().descendants() {
        if let Some(signal) = ast::Signal::cast(node.clone()) {
            let names: Vec<_> = signal.names().collect();
            if let [namespace, entity, rest @ ..] = names.as_slice()
                && let Some((namespace, _)) = name_info(namespace)
                && let Some((entity, range)) = name_info(entity)
                && let Some(key) = globals.entity(&namespace, &entity)
            {
                push_occurrence(occurrences, record.file, range, key.clone(), false);
                if let Some(variant) = rest.first()
                    && let Some((variant_text, variant_range)) = name_info(variant)
                    && let Some(variant_key) =
                        globals.enum_variant(&namespace, &entity, &variant_text)
                {
                    push_occurrence(
                        occurrences,
                        record.file,
                        variant_range,
                        variant_key.clone(),
                        false,
                    );
                } else if let Some(mut current_struct) = globals.const_struct(&namespace, &entity) {
                    for member_ast in rest {
                        let Some((member_name, member_range)) = name_info(member_ast) else {
                            break;
                        };
                        let Some((member_key, nested)) =
                            resolve_struct_member(None, globals, current_struct, &member_name)
                        else {
                            break;
                        };
                        push_occurrence(
                            occurrences,
                            record.file,
                            member_range,
                            member_key.clone(),
                            false,
                        );
                        let Some(nested) = nested.as_ref() else {
                            break;
                        };
                        current_struct = nested;
                    }
                }
            }
        }
        if let Some(struct_const) = ast::StructConst::cast(node.clone()) {
            collect_struct_const_member_references(
                record.file,
                None,
                global_namespace.as_deref(),
                &struct_const,
                globals,
                occurrences,
            );
        }
        if let Some(struct_type) = ast::StructType::cast(node) {
            let names: Vec<_> = struct_type.names().collect();
            match names.as_slice() {
                [entity] if global_namespace.is_some() => {
                    let ns = global_namespace.as_deref().unwrap_or_default();
                    if let Some((entity, range)) = name_info(entity)
                        && let Some(key) = globals.entity(ns, &entity)
                    {
                        push_occurrence(occurrences, record.file, range, key.clone(), false);
                    }
                }
                [namespace, entity] => {
                    if let Some((namespace, _)) = name_info(namespace)
                        && let Some((entity, range)) = name_info(entity)
                        && let Some(key) = globals.entity(&namespace, &entity)
                    {
                        push_occurrence(occurrences, record.file, range, key.clone(), false);
                    }
                }
                _ => {}
            }
        }
    }
}

fn parse_struct_type_ref(
    struct_type: &ast::StructType,
    current_global: Option<&str>,
) -> Option<StructRef> {
    let names: Vec<_> = struct_type.names().collect();
    match names.as_slice() {
        [name] => {
            let (name, _) = name_info(name)?;
            if let Some(global) = current_global {
                Some(StructRef::Global(global.to_owned(), name))
            } else {
                Some(StructRef::Local(name))
            }
        }
        [namespace, name] => {
            let (namespace, _) = name_info(namespace)?;
            let (name, _) = name_info(name)?;
            Some(StructRef::Global(namespace, name))
        }
        _ => None,
    }
}

fn resolve_struct_member<'a>(
    record: Option<&'a ModuleRecord>,
    globals: &'a GlobalIndex,
    struct_ref: &StructRef,
    member_name: &str,
) -> Option<&'a (LucidSymbolKey, Option<StructRef>)> {
    match struct_ref {
        StructRef::Local(struct_name) => record?.struct_members.get(struct_name)?.get(member_name),
        StructRef::Global(namespace, struct_name) => {
            globals.struct_member(namespace, struct_name, member_name)
        }
    }
}

fn collect_struct_const_member_references(
    file: FileId,
    record: Option<&ModuleRecord>,
    current_global: Option<&str>,
    struct_const: &ast::StructConst,
    globals: &GlobalIndex,
    occurrences: &mut Vec<LucidSymbolOccurrence>,
) {
    let Some(struct_type) = struct_const.struct_type() else {
        return;
    };
    let Some(struct_ref) = parse_struct_type_ref(&struct_type, current_global) else {
        return;
    };
    for member_const in struct_const.members() {
        let Some(name) = member_const.name() else {
            continue;
        };
        let Some((member_text, member_range)) = name_info(&name) else {
            continue;
        };
        if let Some((member_key, _)) =
            resolve_struct_member(record, globals, &struct_ref, &member_text)
        {
            push_occurrence(occurrences, file, member_range, member_key.clone(), false);
        }
    }
}

fn members(record: &ModuleRecord) -> ModuleMembers {
    let mut ports: HashSet<String> = record.ports.keys().cloned().collect();
    if let Some(kind) = record.hls_kind {
        ports.insert("clk".to_owned());
        ports.insert("rst".to_owned());
        match kind {
            ast::HlsKind::Module => {
                ports.insert("start".to_owned());
                ports.insert("done".to_owned());
                ports.insert("busy".to_owned());
            }
            ast::HlsKind::Pipeline => {
                ports.insert("in_valid".to_owned());
                ports.insert("out_valid".to_owned());
                if record.hls_backpressure {
                    ports.insert("in_ready".to_owned());
                    ports.insert("out_ready".to_owned());
                }
            }
        }
        for mem in &record.mem_ports {
            ports.insert(format!("{mem}_addr"));
            ports.insert(format!("{mem}_rdata"));
            ports.insert(format!("{mem}_wdata"));
            ports.insert(format!("{mem}_we"));
            ports.insert(format!("{mem}_ce"));
        }
    }
    ModuleMembers {
        ports,
        params: record.params.keys().cloned().collect(),
        port_structs: record.port_structs.clone(),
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
    occurrences: &mut Vec<LucidSymbolOccurrence>,
    file: FileId,
    range: TextRange,
    key: LucidSymbolKey,
    decl: bool,
) {
    occurrences.push(LucidSymbolOccurrence {
        file,
        range,
        key,
        decl,
    });
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_diagnostics::FileId;
    use salsa::Setter as _;

    use crate::db::{
        AnalysisDatabase, Direction, ExternalModule, ModuleInterface, ParamInfo, PortInfo, Project,
        SourceFile,
    };
    use crate::value::Width;

    use super::{LucidSymbolKey, project_lucid_symbols};

    #[test]
    fn collects_declarations_references_globals_and_externals() {
        let db = AnalysisDatabase::default();
        let globals = SourceFile::new(
            &db,
            FileId(0),
            PathBuf::from("globals.luc"),
            "global States {\n    enum Mode { IDLE, ACTIVE }\n}\n".to_owned(),
        );
        let child = SourceFile::new(
            &db,
            FileId(1),
            PathBuf::from("child.luc"),
            "module child #(WIDTH = 8) (input data[WIDTH]) {}\n".to_owned(),
        );
        let top = SourceFile::new(
            &db,
            FileId(2),
            PathBuf::from("top.luc"),
            "module top () {\n    sig count[8]\n    child u (#WIDTH(8), .data(count))\n    ext_mod e (.pin(count))\n    always {\n        count = States.Mode.ACTIVE\n        repeat (i, 2) { count = i }\n    }\n}\n"
                .to_owned(),
        );
        let ext = ExternalModule::new(
            &db,
            ModuleInterface {
                name: "ext_mod".to_owned(),
                params: Vec::<ParamInfo>::new(),
                ports: vec![PortInfo {
                    name: "pin".to_owned(),
                    direction: Direction::Input,
                    signed: false,
                    width: Width::Bits(1),
                    sv_dims: None,
                    sv_unpacked_dims: Vec::new(),
                    sv_dims_default_only: false,
                }],
            },
            Some((FileId(3), Default::default())),
        );
        let project = Project::new(&db, vec![globals, child, top], Vec::new(), vec![ext], None);

        let symbols = project_lucid_symbols(&db, project);
        assert!(symbols.iter().any(|occ| {
            occ.key
                == LucidSymbolKey::GlobalEnumVariant(
                    "States".into(),
                    "Mode".into(),
                    "ACTIVE".into(),
                )
                && !occ.decl
                && occ.file == FileId(2)
        }));
        assert!(symbols.iter().any(|occ| {
            occ.key == LucidSymbolKey::Param("child".into(), "WIDTH".into())
                && !occ.decl
                && occ.file == FileId(2)
        }));
        assert!(symbols.iter().any(|occ| {
            occ.key == LucidSymbolKey::Port("ext_mod".into(), "pin".into())
                && !occ.decl
                && occ.file == FileId(2)
        }));
    }

    #[test]
    fn updates_symbols_incrementally_on_file_edit() {
        let mut db = AnalysisDatabase::default();
        let top = SourceFile::new(
            &db,
            FileId(0),
            PathBuf::from("top.luc"),
            "module top () { sig old_sig }\n".to_owned(),
        );
        let project = Project::new(&db, vec![top], Vec::new(), Vec::new(), None);
        let initial = project_lucid_symbols(&db, project);
        assert_eq!(initial.len(), 2);

        top.set_text(&mut db)
            .to("module top () {\n    sig new_sig\n    sig extra_sig\n}\n".to_owned());
        let updated = project_lucid_symbols(&db, project);
        assert_eq!(updated.len(), 3);
    }
}
