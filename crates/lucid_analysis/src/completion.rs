use lucid_syntax::{SyntaxKind, SyntaxNode, ast};
use text_size::{TextRange, TextSize};

use crate::{
    Db, Direction, ModuleInterface, ModuleRef, ParamEnv, Project, SourceFile, default_env,
    module_interface, parse_file, project_index,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LucidCompletionKind {
    Module,
    Global,
    Param,
    Port,
    Signal,
    Dff,
    Constant,
    Struct,
    StructMember,
    Enum,
    EnumMember,
    Instance,
    Keyword,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LucidCompletion {
    pub label: String,
    pub kind: LucidCompletionKind,
    pub detail: Option<String>,
}

pub fn completion_match_score(candidate: &str, key: &str) -> Option<u32> {
    let candidate_chars = candidate.chars().collect::<Vec<_>>();
    let key_chars = key.chars().collect::<Vec<_>>();
    let positions = completion_match_indices(&candidate_chars, &key_chars)?;
    let mut score = 0usize;
    if let Some(first) = positions.first() {
        score += (first + 1) * 100;
        if key_chars[0] != candidate_chars[*first] {
            score += 1;
        }
        for (index, position) in positions.iter().enumerate().skip(1) {
            score += (position - positions[index - 1] - 1) * 100;
            if key_chars[index] != candidate_chars[*position] {
                score += 10;
            }
        }
    }
    score += candidate_chars.len() - key_chars.len();
    u32::try_from(score).ok()
}

fn completion_match_indices(candidate: &[char], key: &[char]) -> Option<Vec<usize>> {
    let mut next = 0;
    key.iter()
        .map(|key_char| {
            let position = candidate
                .iter()
                .enumerate()
                .skip(next)
                .find(|(_, candidate_char)| chars_eq_ignore_case(**candidate_char, *key_char))
                .map(|(position, _)| position)?;
            next = position + 1;
            Some(position)
        })
        .collect()
}

fn chars_eq_ignore_case(left: char, right: char) -> bool {
    left == right
        || left.eq_ignore_ascii_case(&right)
        || left.to_lowercase().eq(right.to_lowercase())
}

#[derive(Clone, Copy, Default)]
struct Access {
    read: bool,
    write: bool,
    constant: bool,
}

impl Access {
    const READ: Self = Self {
        read: true,
        write: false,
        constant: false,
    };
    const WRITE: Self = Self {
        read: false,
        write: true,
        constant: false,
    };
    const READ_WRITE: Self = Self {
        read: true,
        write: true,
        constant: false,
    };
    const CONSTANT: Self = Self {
        read: true,
        write: false,
        constant: true,
    };

    fn allows(self, context: Context) -> bool {
        match context {
            Context::Read => self.read,
            Context::Write => self.write,
            Context::ReadWrite => self.read && self.write,
            Context::Constant => self.constant,
            Context::HlsStart => self.write,
            _ => false,
        }
    }
}

struct Candidate {
    completion: LucidCompletion,
    access: Access,
    members: Vec<MemberCandidate>,
}

struct MemberCandidate {
    completion: LucidCompletion,
    access: Access,
    members: Vec<MemberCandidate>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Context {
    Read,
    Write,
    ReadWrite,
    Constant,
    PortNames,
    ParamNames,
    Body,
    AlwaysStart,
    HlsStart,
    None,
}

struct Prefix {
    start: usize,
    value: String,
    qualifier: Option<String>,
    after_dot: bool,
}

pub fn lucid_completions(
    db: &dyn Db,
    project: Project,
    file: SourceFile,
    offset: TextSize,
) -> Vec<LucidCompletion> {
    lucid_completions_with_extra_modules(db, project, file, offset, &[])
}

pub fn lucid_completions_with_extra_modules(
    db: &dyn Db,
    project: Project,
    file: SourceFile,
    offset: TextSize,
    extra_modules: &[String],
) -> Vec<LucidCompletion> {
    let text = file.text(db);
    let cursor = (u32::from(offset) as usize).min(text.len());
    if !text.is_char_boundary(cursor) {
        return Vec::new();
    }
    let prefix = lexical_prefix(text, cursor);

    let parsed = parse_file(db, file);
    let root = parsed.syntax_node();
    let Some(node) = node_at(&root, TextSize::from(cursor as u32)) else {
        return Vec::new();
    };
    let in_width = node
        .ancestors()
        .filter_map(ast::FunctionCall::cast)
        .any(|call| {
            call.function_id()
                .is_some_and(|function| function.text().trim_start_matches('$') == "width")
        });
    let module = node.ancestors().find_map(ast::Module::cast);
    let hls_module = node.ancestors().find_map(ast::HlsModule::cast);
    if prefix.qualifier.is_none()
        && !prefix.after_dot
        && !cursor_in_comment_or_string(&root, TextSize::from(cursor as u32))
        && let Some(attr_ctx) =
            attribute_completion_context(text, &prefix, &node, hls_module.as_ref())
    {
        return attribute_completions(attr_ctx, &prefix.value);
    }
    let index = project_index(db, project);
    let context = classify_context(
        db,
        project,
        &index.modules,
        &node,
        module.as_ref(),
        hls_module.as_ref(),
        cursor,
        text,
        &prefix,
    );
    if context == Context::None {
        return Vec::new();
    }
    if prefix.value.is_empty() && prefix.qualifier.is_none() {
        let trimmed = text[..cursor].trim_end();
        if context != Context::Body
            && context != Context::AlwaysStart
            && context != Context::HlsStart
            && context != Context::PortNames
            && context != Context::ParamNames
            && !trimmed.ends_with('#')
            && !trimmed.ends_with("#(")
        {
            return Vec::new();
        }
    }

    if matches!(context, Context::PortNames | Context::ParamNames) {
        return connection_name_completions(
            db,
            project,
            &index.modules,
            &node,
            context,
            &prefix.value,
        );
    }
    let mut candidates = Vec::new();
    let mut modules = Vec::new();
    if context == Context::Body {
        let existing: std::collections::HashSet<&str> = index
            .modules
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        modules.extend(index.modules.iter().map(|(name, _)| LucidCompletion {
            label: name.clone(),
            kind: LucidCompletionKind::Module,
            detail: Some("Module".to_owned()),
        }));
        modules.extend(
            extra_modules
                .iter()
                .filter(|name| !existing.contains(name.as_str()))
                .map(|name| LucidCompletion {
                    label: name.clone(),
                    kind: LucidCompletionKind::Module,
                    detail: Some("Module".to_owned()),
                }),
        );
    } else if context == Context::HlsStart {
        for (name, module_ref) in &index.modules {
            if let ModuleRef::Lucid(module_id) = module_ref
                && crate::module_signature(db, project, *module_id)
                    .kind
                    .is_hls()
            {
                modules.push(LucidCompletion {
                    label: name.clone(),
                    kind: LucidCompletionKind::Module,
                    detail: Some("HLS module".to_owned()),
                });
            }
        }
    }

    if let Some(module) = module.as_ref() {
        collect_module_candidates(
            db,
            project,
            &index.modules,
            module,
            TextSize::from(cursor as u32),
            &mut candidates,
        );
    } else if let Some(hls_module) = hls_module.as_ref() {
        collect_hls_module_candidates(
            db,
            project,
            hls_module,
            TextSize::from(cursor as u32),
            &mut candidates,
        );
    }
    collect_global_candidates(db, &index.globals, &mut candidates);

    let mut completions = if let Some(qualifier) = prefix.qualifier.as_deref() {
        qualified_candidates(qualifier, &candidates, context, in_width)
    } else {
        candidates
            .into_iter()
            .filter(|candidate| candidate.access.allows(context))
            .flat_map(|candidate| match candidate.completion.kind {
                LucidCompletionKind::Instance if candidate.members.is_empty() => {
                    vec![candidate.completion]
                }
                LucidCompletionKind::Instance | LucidCompletionKind::Dff => candidate
                    .members
                    .into_iter()
                    .filter(|member| member.access.allows(context))
                    .map(|member| LucidCompletion {
                        label: format!(
                            "{}.{}",
                            candidate.completion.label, member.completion.label
                        ),
                        kind: member.completion.kind,
                        detail: member.completion.detail,
                    })
                    .collect::<Vec<_>>(),
                LucidCompletionKind::Enum if !in_width => candidate
                    .members
                    .into_iter()
                    .filter(|member| member.access.allows(context))
                    .map(|member| LucidCompletion {
                        label: format!(
                            "{}.{}",
                            candidate.completion.label, member.completion.label
                        ),
                        kind: member.completion.kind,
                        detail: member.completion.detail,
                    })
                    .collect::<Vec<_>>(),
                _ => vec![candidate.completion],
            })
            .collect()
    };
    completions.extend(modules);
    if context == Context::Body {
        completions.extend(keywords(&[
            "const", "dff", "enum", "sig", "struct", "always", "test", "fun",
        ]));
    } else if context == Context::AlwaysStart {
        completions.extend(keywords(&["case", "if", "repeat", "sig"]));
    } else if context == Context::HlsStart {
        completions.extend(keywords(&[
            "var", "mem", "sig", "const", "enum", "struct", "if", "else", "case", "while", "for",
            "pipeline", "par", "repeat", "fixed", "float32", "float16", "bfloat16", "signed",
        ]));
    }
    if context == Context::Write && line_is_statement_start(text, prefix.start) {
        if hls_module.is_some() {
            completions.extend(keywords(&[
                "var", "mem", "sig", "const", "enum", "struct", "if", "else", "case", "while",
                "for", "pipeline", "par", "repeat", "fixed", "float32", "float16", "bfloat16",
                "signed",
            ]));
        } else if node
            .ancestors()
            .any(|ancestor| ancestor.kind() == SyntaxKind::BLOCK)
        {
            completions.extend(keywords(&["case", "if", "repeat", "sig"]));
        }
    }
    let mut scored = completions
        .into_iter()
        .filter_map(|completion| {
            completion_match_score(&completion.label, &prefix.value)
                .map(|score| (score, completion))
        })
        .collect::<Vec<_>>();
    scored.sort_by(|left, right| left.1.label.cmp(&right.1.label));
    scored.dedup_by(|left, right| left.1.label == right.1.label);
    scored.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.label.cmp(&right.1.label))
    });
    scored
        .into_iter()
        .map(|(_, completion)| completion)
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn classify_context(
    db: &dyn Db,
    project: Project,
    modules: &[(String, ModuleRef<'_>)],
    node: &SyntaxNode,
    module: Option<&ast::Module>,
    hls_module: Option<&ast::HlsModule>,
    cursor: usize,
    text: &str,
    prefix: &Prefix,
) -> Context {
    let ancestors: Vec<_> = node.ancestors().collect();
    let cursor_offset = TextSize::from(cursor as u32);
    if ancestors
        .iter()
        .any(|ancestor| ancestor.kind() == SyntaxKind::NAME)
    {
        let is_connection_name = ancestors
            .iter()
            .any(|ancestor| matches!(ancestor.kind(), SyntaxKind::SIG_CON | SyntaxKind::PARAM_CON));
        if let Some(instance) = ancestors
            .iter()
            .find_map(|ancestor| ast::ModuleInst::cast((*ancestor).clone()))
        {
            let first = instance
                .module_name()
                .is_some_and(|name| contains_cursor(name.syntax().text_range(), cursor_offset));
            if first {
                return if hls_module.is_some() {
                    Context::HlsStart
                } else {
                    Context::Body
                };
            }
            if instance.name().is_some_and(|instance_name| {
                contains_cursor(instance_name.syntax().text_range(), cursor_offset)
            }) {
                return Context::None;
            }
        }
        if !is_connection_name && name_in_declaration(&ancestors, cursor_offset) {
            return Context::None;
        }
    }

    if ancestors.iter().any(|ancestor| {
        matches!(
            ancestor.kind(),
            SyntaxKind::PARAM_DEFAULT
                | SyntaxKind::PARAM_CONSTRAINT
                | SyntaxKind::ARRAY_SIZE
                | SyntaxKind::SIGNAL_WIDTH
                | SyntaxKind::FIXED_TYPE
                | SyntaxKind::CONST_DEC
                | SyntaxKind::ATTRIBUTE
                | SyntaxKind::ATTR_ARG
        )
    }) || case_label_position(&ancestors, cursor_offset)
    {
        return Context::Constant;
    }

    if let Some(param) = ancestors
        .iter()
        .find_map(|ancestor| ast::ParamCon::cast((*ancestor).clone()))
    {
        if param
            .name()
            .is_some_and(|name| contains_cursor(name.syntax().text_range(), cursor_offset))
        {
            return Context::ParamNames;
        }
        if param.has_parens() {
            return Context::Constant;
        }
    }

    if let Some(connection) = ancestors
        .iter()
        .find_map(|ancestor| ast::SigCon::cast((*ancestor).clone()))
    {
        if connection
            .name()
            .is_some_and(|name| contains_cursor(name.syntax().text_range(), cursor_offset))
        {
            return Context::PortNames;
        }
        if connection.has_parens() {
            if ancestors
                .iter()
                .any(|ancestor| ancestor.kind() == SyntaxKind::DFF_DEC)
            {
                return Context::Read;
            }
            return connection_access(&ancestors, &connection, db, project, modules)
                .unwrap_or(Context::None);
        }
    }

    if let Some(assign) = ancestors
        .iter()
        .find_map(|ancestor| ast::AssignStat::cast((*ancestor).clone()))
    {
        let target = assign.target();
        let in_bit_selection = target
            .as_ref()
            .and_then(ast::Signal::bit_selection)
            .is_some_and(|selection| {
                contains_cursor(selection.syntax().text_range(), cursor_offset)
            });
        let left_hand_side = assign
            .syntax()
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| token.kind() == SyntaxKind::EQ)
            .is_some_and(|equals| cursor_offset <= equals.text_range().start());
        if !in_bit_selection
            && (target
                .as_ref()
                .is_some_and(|target| contains_cursor(target.syntax().text_range(), cursor_offset))
                || left_hand_side)
        {
            return Context::Write;
        }
        return Context::Read;
    }

    if ancestors
        .iter()
        .any(|ancestor| ancestor.kind() == SyntaxKind::MODULE_BODY)
        && module.is_some()
        && !ancestors
            .iter()
            .any(|ancestor| ancestor.kind() == SyntaxKind::BLOCK)
    {
        let at_start = line_is_statement_start(text, prefix.start);
        if at_start {
            return Context::Body;
        }
    }

    if hls_module.is_some()
        && ancestors
            .iter()
            .any(|ancestor| matches!(ancestor.kind(), SyntaxKind::HLS_BODY | SyntaxKind::BLOCK))
        && line_is_statement_start(text, prefix.start)
        && !ancestors.iter().any(|ancestor| {
            matches!(
                ancestor.kind(),
                SyntaxKind::CALL_EXPR
                    | SyntaxKind::FUNCTION_CALL
                    | SyntaxKind::BIT_SELECTION
                    | SyntaxKind::ARRAY_INDEX
                    | SyntaxKind::VAR_DEC
                    | SyntaxKind::MEM_DEC
                    | SyntaxKind::SIG_DEC
            )
        })
    {
        return Context::HlsStart;
    }

    if ancestors.iter().any(|ancestor| {
        matches!(
            ancestor.kind(),
            SyntaxKind::IF_STAT
                | SyntaxKind::CASE_STAT
                | SyntaxKind::CASE_ELEM
                | SyntaxKind::REPEAT_STAT
                | SyntaxKind::WHILE_STAT
                | SyntaxKind::FOR_STAT
                | SyntaxKind::FUNCTION_STAT
                | SyntaxKind::CALL_EXPR
                | SyntaxKind::CALL_STAT
                | SyntaxKind::BIT_SELECTION
                | SyntaxKind::ARRAY_INDEX
                | SyntaxKind::BIT_SELECTOR_CONST
                | SyntaxKind::BIT_SELECTOR_FIX_WIDTH
                | SyntaxKind::SIG_DEC
                | SyntaxKind::VAR_DEC
                | SyntaxKind::MEM_DEC
        )
    }) {
        return Context::Read;
    }

    if ancestors
        .iter()
        .any(|ancestor| ancestor.kind() == SyntaxKind::BLOCK)
    {
        if line_is_statement_start(text, prefix.start) {
            return if hls_module.is_some() {
                Context::HlsStart
            } else {
                Context::AlwaysStart
            };
        }
        return Context::Read;
    }

    if prefix.after_dot && prefix.qualifier.is_some() {
        return Context::Read;
    }
    if module.is_some() || hls_module.is_some() {
        Context::Read
    } else {
        Context::None
    }
}

fn name_in_declaration(ancestors: &[SyntaxNode], cursor: TextSize) -> bool {
    ancestors.iter().any(|ancestor| {
        let is_name = |name: Option<ast::Name>| {
            name.is_some_and(|name| contains_cursor(name.syntax().text_range(), cursor))
        };
        match ancestor.kind() {
            SyntaxKind::MODULE => {
                ast::Module::cast(ancestor.clone()).is_some_and(|node| is_name(node.name()))
            }
            SyntaxKind::HLS_MODULE => {
                ast::HlsModule::cast(ancestor.clone()).is_some_and(|node| is_name(node.name()))
            }
            SyntaxKind::PARAM_DEC => {
                ast::ParamDec::cast(ancestor.clone()).is_some_and(|node| is_name(node.name()))
            }
            SyntaxKind::PORT_DEC => {
                ast::PortDec::cast(ancestor.clone()).is_some_and(|node| is_name(node.name()))
            }
            SyntaxKind::CONST_DEC => {
                ast::ConstDec::cast(ancestor.clone()).is_some_and(|node| is_name(node.name()))
            }
            SyntaxKind::SIG_DEC => {
                ast::SigDec::cast(ancestor.clone()).is_some_and(|node| is_name(node.name()))
            }
            SyntaxKind::VAR_DEC => {
                ast::VarDec::cast(ancestor.clone()).is_some_and(|node| is_name(node.name()))
            }
            SyntaxKind::MEM_DEC => {
                ast::MemDec::cast(ancestor.clone()).is_some_and(|node| is_name(node.name()))
            }
            SyntaxKind::DFF_DEC => {
                ast::DffDec::cast(ancestor.clone()).is_some_and(|node| is_name(node.name()))
            }
            SyntaxKind::ENUM_DEC => ast::EnumDec::cast(ancestor.clone()).is_some_and(|node| {
                is_name(node.name())
                    || node
                        .variants()
                        .any(|name| contains_cursor(name.syntax().text_range(), cursor))
            }),
            SyntaxKind::STRUCT_DEC => {
                ast::StructDec::cast(ancestor.clone()).is_some_and(|node| is_name(node.name()))
            }
            SyntaxKind::STRUCT_MEMBER => {
                ast::StructMember::cast(ancestor.clone()).is_some_and(|node| is_name(node.name()))
            }
            SyntaxKind::STRUCT_MEMBER_CONST => ast::StructMemberConst::cast(ancestor.clone())
                .is_some_and(|node| is_name(node.name())),
            SyntaxKind::MODULE_INST => ast::ModuleInst::cast(ancestor.clone())
                .is_some_and(|node| is_name(node.module_name()) || is_name(node.name())),
            _ => false,
        }
    })
}

fn case_label_position(ancestors: &[SyntaxNode], cursor: TextSize) -> bool {
    let Some(element) = ancestors
        .iter()
        .find_map(|ancestor| ast::CaseElem::cast(ancestor.clone()))
    else {
        return false;
    };
    let Some(colon) = element
        .syntax()
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == SyntaxKind::COLON)
    else {
        return element.expr().is_some();
    };
    cursor <= colon.text_range().start()
}

fn connection_access(
    ancestors: &[SyntaxNode],
    connection: &ast::SigCon,
    db: &dyn Db,
    project: Project,
    modules: &[(String, ModuleRef<'_>)],
) -> Option<Context> {
    let name = connection.name()?.text();
    if ancestors
        .iter()
        .any(|ancestor| ancestor.kind() == SyntaxKind::ASSIGN_BLOCK)
    {
        let block = ancestors
            .iter()
            .find_map(|ancestor| ast::AssignBlock::cast(ancestor.clone()))?;
        let mut accesses = Vec::new();
        for instance in all_instances(&block) {
            let module_name = instance.module_name()?.text();
            let interface = resolve_interface(db, project, modules, &module_name)?;
            let port = interface.ports.iter().find(|port| port.name == name)?;
            accesses.push(direction_context(port.direction));
        }
        accesses.into_iter().reduce(intersect_context)
    } else {
        let instance = ancestors
            .iter()
            .find_map(|ancestor| ast::ModuleInst::cast((*ancestor).clone()))?;
        let module_name = instance.module_name()?.text();
        let interface = resolve_interface(db, project, modules, &module_name)?;
        let port = interface.ports.iter().find(|port| port.name == name)?;
        Some(direction_context(port.direction))
    }
}

fn resolve_interface(
    db: &dyn Db,
    project: Project,
    modules: &[(String, ModuleRef<'_>)],
    module_name: &str,
) -> Option<ModuleInterface> {
    let module_ref = modules
        .iter()
        .find_map(|(name, module)| (name == module_name).then_some(*module))?;
    let env = match module_ref {
        ModuleRef::Lucid(module_id) => *default_env(db, project, module_id),
        ModuleRef::External(_) => ParamEnv::new(db, Vec::new()),
    };
    Some(module_interface(db, project, module_ref, env).clone())
}

fn intersect_context(left: Context, right: Context) -> Context {
    match (left, right) {
        (Context::Read, Context::Read) => Context::Read,
        (Context::Write, Context::Write) => Context::Write,
        (Context::ReadWrite, _) | (_, Context::ReadWrite) => Context::ReadWrite,
        (Context::Read, Context::Write) | (Context::Write, Context::Read) => Context::ReadWrite,
        _ => Context::None,
    }
}

fn direction_context(direction: Direction) -> Context {
    match direction {
        Direction::Input => Context::Read,
        Direction::Output => Context::Write,
        Direction::InOut => Context::ReadWrite,
    }
}

fn collect_module_candidates(
    db: &dyn Db,
    project: Project,
    modules: &[(String, ModuleRef<'_>)],
    module: &ast::Module,
    cursor: TextSize,
    candidates: &mut Vec<Candidate>,
) {
    if let Some(list) = module.param_list() {
        for param in list.params() {
            if let Some(name) = param.name() {
                candidates.push(candidate(
                    name.text(),
                    LucidCompletionKind::Param,
                    "Parameter",
                    Access::CONSTANT,
                ));
            }
        }
    }
    if let Some(list) = module.port_list() {
        for port in list.ports() {
            let Some(name) = port.name() else { continue };
            let access = match port
                .direction()
                .and_then(|direction| direction.token())
                .map(|token| token.kind())
            {
                Some(SyntaxKind::OUTPUT_KW) => Access::WRITE,
                Some(SyntaxKind::INOUT_KW) => Access::READ_WRITE,
                _ => Access::READ,
            };
            let mut item = candidate(name.text(), LucidCompletionKind::Port, "Port", access);
            add_struct_members_for_width(
                db,
                project,
                module,
                port.width().as_ref(),
                access,
                &mut item,
            );
            candidates.push(item);
        }
    }

    let Some(body) = module.body() else { return };
    for stat in body.stats() {
        match stat {
            ast::Stat::Const(constant) => {
                if let Some(name) = constant.name() {
                    candidates.push(candidate(
                        name.text(),
                        LucidCompletionKind::Constant,
                        "Constant",
                        Access::CONSTANT,
                    ));
                }
            }
            ast::Stat::Sig(signal) => {
                if let Some(name) = signal.name() {
                    let mut item = candidate(
                        name.text(),
                        LucidCompletionKind::Signal,
                        "Local symbol",
                        Access::READ_WRITE,
                    );
                    add_struct_members_for_width(
                        db,
                        project,
                        module,
                        signal.width().as_ref(),
                        item.access,
                        &mut item,
                    );
                    candidates.push(item);
                }
            }
            ast::Stat::Dff(dff) => {
                if let Some(name) = dff.name() {
                    candidates.push(dff_candidate(name.text()));
                }
            }
            ast::Stat::Enum(enumeration) => {
                let Some(name) = enumeration.name() else {
                    continue;
                };
                let mut item =
                    candidate(name.text(), LucidCompletionKind::Enum, "Enum", Access::READ);
                item.access.constant = true;
                item.members = enumeration
                    .variants()
                    .map(|variant| {
                        member(
                            completion(
                                &variant.text(),
                                LucidCompletionKind::EnumMember,
                                "Enum member",
                            ),
                            Access::CONSTANT,
                        )
                    })
                    .collect();
                candidates.push(item);
            }
            ast::Stat::ModuleInst(instance) => {
                add_instance_candidate(db, project, modules, &instance, candidates);
            }
            ast::Stat::AssignBlock(block) => {
                for instance in all_instances(&block) {
                    add_instance_candidate(db, project, modules, &instance, candidates);
                }
                for dff in all_dffs(&block) {
                    if let Some(name) = dff.name() {
                        candidates.push(dff_candidate(name.text()));
                    }
                }
            }
            ast::Stat::Always(always) => {
                if let Some(block) = always.block() {
                    collect_temporaries(&block, cursor, candidates);
                }
            }
            ast::Stat::Struct(_) => {}
        }
    }

    for repeat in body
        .syntax()
        .descendants()
        .filter_map(ast::RepeatStat::cast)
    {
        if !contains_cursor(repeat.syntax().text_range(), cursor) {
            continue;
        }
        if let Some(ast::Expr::Signal(signal)) = repeat.expressions().next()
            && let Some(name) = signal.name()
        {
            candidates.push(candidate(
                name.text(),
                LucidCompletionKind::Signal,
                "Repeat variable",
                Access::READ,
            ));
        }
    }
}

fn collect_hls_module_candidates(
    db: &dyn Db,
    project: Project,
    module: &ast::HlsModule,
    cursor: TextSize,
    candidates: &mut Vec<Candidate>,
) {
    if let Some(list) = module.param_list() {
        for param in list.params() {
            if let Some(name) = param.name() {
                candidates.push(candidate(
                    name.text(),
                    LucidCompletionKind::Param,
                    "Parameter",
                    Access::CONSTANT,
                ));
            }
        }
    }
    if let Some(list) = module.port_list() {
        for port in list.ports() {
            let Some(name) = port.name() else { continue };
            let access = if port.is_mem() {
                Access::READ_WRITE
            } else {
                match port
                    .direction()
                    .and_then(|direction| direction.token())
                    .map(|token| token.kind())
                {
                    Some(SyntaxKind::OUTPUT_KW) => Access::WRITE,
                    Some(SyntaxKind::INOUT_KW) => Access::READ_WRITE,
                    _ => Access::READ,
                }
            };
            let detail = if port.is_mem() { "Memory port" } else { "Port" };
            let mut item = candidate(name.text(), LucidCompletionKind::Port, detail, access);
            add_struct_members_for_hls_width(
                db,
                project,
                module,
                port.width().as_ref(),
                access,
                &mut item,
            );
            candidates.push(item);
        }
    }

    let Some(body) = module.body() else { return };
    collect_hls_statements(db, project, module, body.stats(), cursor, candidates);

    for for_stat in body.syntax().descendants().filter_map(ast::ForStat::cast) {
        if !contains_cursor(for_stat.syntax().text_range(), cursor) {
            continue;
        }
        let exprs: Vec<_> = for_stat.expressions().collect();
        if exprs.len() > 1
            && let ast::Expr::Signal(signal) = &exprs[0]
            && let Some(name) = signal.name()
        {
            candidates.push(candidate(
                name.text(),
                LucidCompletionKind::Signal,
                "For loop variable",
                Access::READ,
            ));
        }
    }
    for repeat in body
        .syntax()
        .descendants()
        .filter_map(ast::RepeatStat::cast)
    {
        if !contains_cursor(repeat.syntax().text_range(), cursor) {
            continue;
        }
        let exprs: Vec<_> = repeat.expressions().collect();
        if exprs.len() > 1
            && let ast::Expr::Signal(signal) = &exprs[0]
            && let Some(name) = signal.name()
        {
            candidates.push(candidate(
                name.text(),
                LucidCompletionKind::Signal,
                "Repeat variable",
                Access::READ,
            ));
        }
    }
}

fn collect_hls_statements(
    db: &dyn Db,
    project: Project,
    module: &ast::HlsModule,
    statements: impl Iterator<Item = ast::HlsStat>,
    cursor: TextSize,
    candidates: &mut Vec<Candidate>,
) {
    for stat in statements {
        let before_cursor = stat.syntax().text_range().end() <= cursor;
        match &stat {
            ast::HlsStat::Const(constant) if before_cursor => {
                if let Some(name) = constant.name() {
                    candidates.push(candidate(
                        name.text(),
                        LucidCompletionKind::Constant,
                        "Constant",
                        Access::CONSTANT,
                    ));
                }
            }
            ast::HlsStat::Sig(signal) if before_cursor => {
                if let Some(name) = signal.name() {
                    let mut item = candidate(
                        name.text(),
                        LucidCompletionKind::Signal,
                        "Local signal",
                        Access::READ_WRITE,
                    );
                    add_struct_members_for_hls_width(
                        db,
                        project,
                        module,
                        signal.width().as_ref(),
                        item.access,
                        &mut item,
                    );
                    candidates.push(item);
                }
            }
            ast::HlsStat::Var(var_dec) if before_cursor => {
                if let Some(name) = var_dec.name() {
                    let mut item = candidate(
                        name.text(),
                        LucidCompletionKind::Signal,
                        "HLS variable",
                        Access::READ_WRITE,
                    );
                    add_struct_members_for_hls_width(
                        db,
                        project,
                        module,
                        var_dec.width().as_ref(),
                        item.access,
                        &mut item,
                    );
                    candidates.push(item);
                }
            }
            ast::HlsStat::Mem(mem_dec) if before_cursor => {
                if let Some(name) = mem_dec.name() {
                    let mut item = candidate(
                        name.text(),
                        LucidCompletionKind::Signal,
                        "HLS memory",
                        Access::READ_WRITE,
                    );
                    add_struct_members_for_hls_width(
                        db,
                        project,
                        module,
                        mem_dec.width().as_ref(),
                        item.access,
                        &mut item,
                    );
                    candidates.push(item);
                }
            }
            ast::HlsStat::Enum(enumeration) if before_cursor => {
                if let Some(name) = enumeration.name() {
                    let mut item =
                        candidate(name.text(), LucidCompletionKind::Enum, "Enum", Access::READ);
                    item.access.constant = true;
                    item.members = enumeration
                        .variants()
                        .map(|variant| {
                            member(
                                completion(
                                    &variant.text(),
                                    LucidCompletionKind::EnumMember,
                                    "Enum member",
                                ),
                                Access::CONSTANT,
                            )
                        })
                        .collect();
                    candidates.push(item);
                }
            }
            ast::HlsStat::ModuleInst(instance) if before_cursor => {
                if let (Some(module_name), Some(instance_name)) =
                    (instance.module_name(), instance.name())
                {
                    candidates.push(candidate(
                        instance_name.text(),
                        LucidCompletionKind::Instance,
                        &format!("HLS instance of {}", module_name.text()),
                        Access::READ_WRITE,
                    ));
                }
            }
            ast::HlsStat::If(if_stat) => {
                if let Some(block) = if_stat.then_block()
                    && contains_cursor(block.syntax().text_range(), cursor)
                {
                    collect_hls_statements(
                        db,
                        project,
                        module,
                        block.hls_statements(),
                        cursor,
                        candidates,
                    );
                }
                if let Some(else_stat) = if_stat.else_stat() {
                    if let Some(block) = else_stat.block()
                        && contains_cursor(block.syntax().text_range(), cursor)
                    {
                        collect_hls_statements(
                            db,
                            project,
                            module,
                            block.hls_statements(),
                            cursor,
                            candidates,
                        );
                    }
                    if let Some(nested) = else_stat.if_stat()
                        && contains_cursor(nested.syntax().text_range(), cursor)
                    {
                        collect_hls_statements(
                            db,
                            project,
                            module,
                            std::iter::once(ast::HlsStat::If(nested)),
                            cursor,
                            candidates,
                        );
                    }
                }
            }
            ast::HlsStat::Case(case_stat) => {
                for element in case_stat.elements() {
                    if let Some(block) = element.block()
                        && contains_cursor(block.syntax().text_range(), cursor)
                    {
                        collect_hls_statements(
                            db,
                            project,
                            module,
                            block.hls_statements(),
                            cursor,
                            candidates,
                        );
                    }
                }
            }
            ast::HlsStat::While(while_stat) => {
                if let Some(block) = while_stat.block()
                    && contains_cursor(block.syntax().text_range(), cursor)
                {
                    collect_hls_statements(
                        db,
                        project,
                        module,
                        block.hls_statements(),
                        cursor,
                        candidates,
                    );
                }
            }
            ast::HlsStat::For(for_stat) => {
                if let Some(block) = for_stat.block()
                    && contains_cursor(block.syntax().text_range(), cursor)
                {
                    collect_hls_statements(
                        db,
                        project,
                        module,
                        block.hls_statements(),
                        cursor,
                        candidates,
                    );
                }
            }
            ast::HlsStat::Repeat(repeat) => {
                if let Some(block) = repeat.block()
                    && contains_cursor(block.syntax().text_range(), cursor)
                {
                    collect_hls_statements(
                        db,
                        project,
                        module,
                        block.hls_statements(),
                        cursor,
                        candidates,
                    );
                }
            }
            ast::HlsStat::Par(par_stat) => {
                if let Some(block) = par_stat.block()
                    && contains_cursor(block.syntax().text_range(), cursor)
                {
                    collect_hls_statements(
                        db,
                        project,
                        module,
                        block.hls_statements(),
                        cursor,
                        candidates,
                    );
                }
            }
            ast::HlsStat::Block(block) if contains_cursor(block.syntax().text_range(), cursor) => {
                collect_hls_statements(
                    db,
                    project,
                    module,
                    block.hls_statements(),
                    cursor,
                    candidates,
                );
            }
            _ => {}
        }
    }
}

fn add_struct_members_for_hls_width(
    db: &dyn Db,
    project: Project,
    module: &ast::HlsModule,
    width: Option<&ast::SignalWidth>,
    access: Access,
    candidate: &mut Candidate,
) {
    let Some(struct_path) = width
        .and_then(ast::SignalWidth::struct_type)
        .map(|struct_type| {
            struct_type
                .names()
                .map(|name| name.text())
                .collect::<Vec<_>>()
        })
    else {
        return;
    };
    let Some(last) = struct_path.last() else {
        return;
    };
    if struct_path.len() == 1 {
        if let Some(body) = module.body() {
            for stat in body.stats() {
                if let ast::HlsStat::Struct(structure) = stat
                    && structure.name().is_some_and(|name| name.text() == *last)
                {
                    candidate
                        .members
                        .extend(structure.members().filter_map(|struct_member| {
                            struct_member.name().map(|name| {
                                member(
                                    completion(
                                        &name.text(),
                                        LucidCompletionKind::StructMember,
                                        "Struct member",
                                    ),
                                    access,
                                )
                            })
                        }));
                }
            }
        }
    } else if let Some(global) = project_index(db, project).global(&struct_path[0]) {
        let parsed = parse_file(db, global.file(db));
        for item in parsed.tree().items() {
            if let ast::Item::Global(global) = item
                && global
                    .name()
                    .is_some_and(|name| name.text() == struct_path[0])
            {
                for stat in global.stats() {
                    if let ast::GlobalStat::Struct(structure) = stat
                        && structure.name().is_some_and(|name| name.text() == *last)
                    {
                        candidate
                            .members
                            .extend(structure.members().filter_map(|struct_member| {
                                struct_member.name().map(|name| {
                                    member(
                                        completion(
                                            &name.text(),
                                            LucidCompletionKind::StructMember,
                                            "Struct member",
                                        ),
                                        access,
                                    )
                                })
                            }));
                    }
                }
            }
        }
    }
}

fn collect_temporaries(block: &ast::Block, cursor: TextSize, candidates: &mut Vec<Candidate>) {
    if !contains_cursor(block.syntax().text_range(), cursor) {
        return;
    }
    collect_temporary_statements(block.statements(), cursor, candidates);
}

fn collect_case_temporaries(
    block: &ast::CaseBlock,
    cursor: TextSize,
    candidates: &mut Vec<Candidate>,
) {
    if contains_cursor(block.syntax().text_range(), cursor) {
        collect_temporary_statements(block.statements(), cursor, candidates);
    }
}

fn collect_temporary_statements(
    statements: impl Iterator<Item = ast::AlwaysStat>,
    cursor: TextSize,
    candidates: &mut Vec<Candidate>,
) {
    for statement in statements {
        if let ast::AlwaysStat::Sig(signal) = &statement
            && signal.syntax().text_range().end().lt(&cursor)
            && let Some(name) = signal.name()
        {
            candidates.push(candidate(
                name.text(),
                LucidCompletionKind::Signal,
                "Local symbol",
                Access::READ_WRITE,
            ));
        }
        if let ast::AlwaysStat::If(if_stat) = &statement {
            collect_if_temporaries(if_stat, cursor, candidates);
        }
        if let ast::AlwaysStat::Repeat(repeat) = &statement
            && let Some(block) = repeat.block()
        {
            collect_temporaries(&block, cursor, candidates);
        }
        if let ast::AlwaysStat::Case(case_stat) = &statement {
            for element in case_stat.elements() {
                if let Some(block) = element.block() {
                    collect_case_temporaries(&block, cursor, candidates);
                }
            }
        }
    }
}

fn collect_if_temporaries(
    if_stat: &ast::IfStat,
    cursor: TextSize,
    candidates: &mut Vec<Candidate>,
) {
    if let Some(block) = if_stat.then_block() {
        collect_temporaries(&block, cursor, candidates);
    }
    if let Some(else_stat) = if_stat.else_stat() {
        if let Some(block) = else_stat.block() {
            collect_temporaries(&block, cursor, candidates);
        }
        if let Some(if_stat) = else_stat.if_stat() {
            collect_if_temporaries(&if_stat, cursor, candidates);
        }
    }
}

fn add_instance_candidate(
    db: &dyn Db,
    project: Project,
    modules: &[(String, ModuleRef<'_>)],
    instance: &ast::ModuleInst,
    candidates: &mut Vec<Candidate>,
) {
    let (Some(module_name), Some(instance_name)) = (instance.module_name(), instance.name()) else {
        return;
    };
    let Some(module_ref) = modules
        .iter()
        .find_map(|(name, module)| (name == &module_name.text()).then_some(*module))
    else {
        return;
    };
    let env = match module_ref {
        ModuleRef::Lucid(module_id) => *default_env(db, project, module_id),
        ModuleRef::External(_) => ParamEnv::new(db, Vec::new()),
    };
    let interface = module_interface(db, project, module_ref, env).clone();
    let mut item = candidate(
        instance_name.text(),
        LucidCompletionKind::Instance,
        &format!("Instance of {}", module_name.text()),
        Access::default(),
    );
    for port in interface.ports {
        let access = match port.direction {
            Direction::Input => Access::WRITE,
            Direction::Output => Access::READ,
            Direction::InOut => Access::READ_WRITE,
        };
        item.access.read |= access.read;
        item.access.write |= access.write;
        item.members.push(member(
            completion(&port.name, LucidCompletionKind::Port, "Port"),
            access,
        ));
    }
    candidates.push(item);
}

fn collect_global_candidates(
    db: &dyn Db,
    globals: &[(String, crate::GlobalId<'_>)],
    candidates: &mut Vec<Candidate>,
) {
    for (global_name, global_id) in globals {
        let file = global_id.file(db);
        let parsed = parse_file(db, file);
        for item in parsed.tree().items() {
            let ast::Item::Global(global) = item else {
                continue;
            };
            if global.name().is_none_or(|name| name.text() != *global_name) {
                continue;
            }
            let mut namespace = candidate(
                global_name,
                LucidCompletionKind::Global,
                "Global namespace",
                Access::CONSTANT,
            );
            for stat in global.stats() {
                match stat {
                    ast::GlobalStat::Const(constant) => {
                        if let Some(name) = constant.name() {
                            namespace.members.push(member(
                                completion(
                                    &name.text(),
                                    LucidCompletionKind::Constant,
                                    "Global constant",
                                ),
                                Access::CONSTANT,
                            ));
                        }
                    }
                    ast::GlobalStat::Enum(enumeration) => {
                        let Some(enum_name) = enumeration.name() else {
                            continue;
                        };
                        let mut enum_candidate = candidate(
                            enum_name.text(),
                            LucidCompletionKind::Enum,
                            "Global enum",
                            Access::CONSTANT,
                        );
                        enum_candidate.members = enumeration
                            .variants()
                            .map(|variant| {
                                member(
                                    completion(
                                        &variant.text(),
                                        LucidCompletionKind::EnumMember,
                                        "Enum member",
                                    ),
                                    Access::CONSTANT,
                                )
                            })
                            .collect();
                        namespace.members.push(MemberCandidate {
                            completion: enum_candidate.completion,
                            access: Access::CONSTANT,
                            members: enum_candidate.members,
                        });
                    }
                    ast::GlobalStat::Struct(_) => {}
                }
            }
            if !namespace.members.is_empty() {
                candidates.push(namespace);
            }
        }
    }
}

fn add_struct_members_for_width(
    db: &dyn Db,
    project: Project,
    module: &ast::Module,
    width: Option<&ast::SignalWidth>,
    access: Access,
    candidate: &mut Candidate,
) {
    let Some(struct_path) = width
        .and_then(ast::SignalWidth::struct_type)
        .map(|struct_type| {
            struct_type
                .names()
                .map(|name| name.text())
                .collect::<Vec<_>>()
        })
    else {
        return;
    };
    let Some(last) = struct_path.last() else {
        return;
    };
    if struct_path.len() == 1 {
        if let Some(body) = module.body() {
            for stat in body.stats() {
                if let ast::Stat::Struct(structure) = stat
                    && structure.name().is_some_and(|name| name.text() == *last)
                {
                    candidate
                        .members
                        .extend(structure.members().filter_map(|struct_member| {
                            struct_member.name().map(|name| {
                                member(
                                    completion(
                                        &name.text(),
                                        LucidCompletionKind::StructMember,
                                        "Struct member",
                                    ),
                                    access,
                                )
                            })
                        }));
                }
            }
        }
    } else if let Some(global) = project_index(db, project).global(&struct_path[0]) {
        let parsed = parse_file(db, global.file(db));
        for item in parsed.tree().items() {
            if let ast::Item::Global(global) = item
                && global
                    .name()
                    .is_some_and(|name| name.text() == struct_path[0])
            {
                for stat in global.stats() {
                    if let ast::GlobalStat::Struct(structure) = stat
                        && structure.name().is_some_and(|name| name.text() == *last)
                    {
                        candidate
                            .members
                            .extend(structure.members().filter_map(|struct_member| {
                                struct_member.name().map(|name| {
                                    member(
                                        completion(
                                            &name.text(),
                                            LucidCompletionKind::StructMember,
                                            "Struct member",
                                        ),
                                        access,
                                    )
                                })
                            }));
                    }
                }
            }
        }
    }
}

fn all_instances(block: &ast::AssignBlock) -> Vec<ast::ModuleInst> {
    let mut instances = block.module_instances().collect::<Vec<_>>();
    for nested in block.nested_blocks() {
        instances.extend(all_instances(&nested));
    }
    instances
}

fn all_dffs(block: &ast::AssignBlock) -> Vec<ast::DffDec> {
    let mut dffs = block.dff_declarations().collect::<Vec<_>>();
    for nested in block.nested_blocks() {
        dffs.extend(all_dffs(&nested));
    }
    dffs
}

fn dff_candidate(name: impl Into<String>) -> Candidate {
    let mut item = candidate(
        name,
        LucidCompletionKind::Dff,
        "D Flip-Flop",
        Access::READ_WRITE,
    );
    item.members = vec![
        member(
            completion("d", LucidCompletionKind::Signal, "DFF input"),
            Access::WRITE,
        ),
        member(
            completion("q", LucidCompletionKind::Signal, "DFF output"),
            Access::READ,
        ),
    ];
    item
}

fn connection_name_completions(
    db: &dyn Db,
    project: Project,
    modules: &[(String, ModuleRef<'_>)],
    node: &SyntaxNode,
    context: Context,
    prefix: &str,
) -> Vec<LucidCompletion> {
    let ancestors: Vec<_> = node.ancestors().collect();
    let is_param = context == Context::ParamNames;
    let names = if let Some(block) = ancestors
        .iter()
        .find_map(|ancestor| ast::AssignBlock::cast(ancestor.clone()))
    {
        let instances = all_instances(&block);
        let mut common = None::<Vec<String>>;
        for instance in instances {
            let Some(module_name) = instance.module_name().map(|name| name.text()) else {
                continue;
            };
            let Some(interface) = resolve_interface(db, project, modules, &module_name) else {
                continue;
            };
            let current: Vec<String> = if is_param {
                interface
                    .params
                    .into_iter()
                    .map(|param| param.name)
                    .collect()
            } else {
                interface.ports.into_iter().map(|port| port.name).collect()
            };
            common = Some(match common {
                Some(previous) => previous
                    .into_iter()
                    .filter(|name| current.contains(name))
                    .collect(),
                None => current,
            });
        }
        common.unwrap_or_default()
    } else {
        let Some(instance) = ancestors
            .iter()
            .find_map(|ancestor| ast::ModuleInst::cast(ancestor.clone()))
        else {
            return Vec::new();
        };
        let Some(module_name) = instance.module_name().map(|name| name.text()) else {
            return Vec::new();
        };
        let Some(interface) = resolve_interface(db, project, modules, &module_name) else {
            return Vec::new();
        };
        if is_param {
            interface
                .params
                .into_iter()
                .map(|param| param.name)
                .collect()
        } else {
            interface.ports.into_iter().map(|port| port.name).collect()
        }
    };
    let mut completions = names
        .into_iter()
        .filter_map(|name| {
            let score = completion_match_score(&name, prefix)?;
            Some((
                score,
                completion(
                    &name,
                    if is_param {
                        LucidCompletionKind::Param
                    } else {
                        LucidCompletionKind::Port
                    },
                    if is_param { "Parameter" } else { "Port" },
                ),
            ))
        })
        .collect::<Vec<_>>();
    completions.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.label.cmp(&right.1.label))
    });
    completions
        .into_iter()
        .map(|(_, completion)| completion)
        .collect()
}

fn qualified_candidates(
    qualifier: &str,
    candidates: &[Candidate],
    context: Context,
    in_width: bool,
) -> Vec<LucidCompletion> {
    let mut path = qualifier.split('.').collect::<Vec<_>>();
    let Some(base) = path.first().copied() else {
        return Vec::new();
    };
    let Some(candidate) = candidates
        .iter()
        .find(|candidate| candidate.completion.label == base)
    else {
        return Vec::new();
    };
    path.remove(0);
    let mut members = candidate.members.as_slice();
    for component in path {
        let Some(next) = members
            .iter()
            .find(|member| member.completion.label == component)
        else {
            return Vec::new();
        };
        members = next.members.as_slice();
    }
    members
        .iter()
        .filter(|member| member.access.allows(context))
        .flat_map(|member| {
            if member.completion.kind == LucidCompletionKind::Enum && !in_width {
                member
                    .members
                    .iter()
                    .filter(|variant| variant.access.allows(context))
                    .map(|variant| LucidCompletion {
                        label: format!("{}.{}", member.completion.label, variant.completion.label),
                        kind: variant.completion.kind,
                        detail: variant.completion.detail.clone(),
                    })
                    .collect::<Vec<_>>()
            } else {
                vec![member.completion.clone()]
            }
        })
        .collect()
}

fn candidate(
    label: impl Into<String>,
    kind: LucidCompletionKind,
    detail: &str,
    access: Access,
) -> Candidate {
    Candidate {
        completion: completion(&label.into(), kind, detail),
        access,
        members: Vec::new(),
    }
}

fn completion(label: &str, kind: LucidCompletionKind, detail: &str) -> LucidCompletion {
    LucidCompletion {
        label: label.to_owned(),
        kind,
        detail: Some(detail.to_owned()),
    }
}

fn member(completion: LucidCompletion, access: Access) -> MemberCandidate {
    MemberCandidate {
        completion,
        access,
        members: Vec::new(),
    }
}

fn keywords(keywords: &[&str]) -> Vec<LucidCompletion> {
    keywords
        .iter()
        .map(|keyword| completion(keyword, LucidCompletionKind::Keyword, "Keyword"))
        .collect()
}

fn lexical_prefix(text: &str, cursor: usize) -> Prefix {
    let before = &text[..cursor];
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, character)| is_identifier_continue(*character))
        .last()
        .map(|(offset, _)| offset)
        .unwrap_or(before.len());
    let value = before[start..].to_owned();
    let mut remaining = before[..start].trim_end();
    let after_dot = remaining.ends_with('.');
    let mut pieces = Vec::new();
    while remaining.ends_with('.') {
        remaining = &remaining[..remaining.len() - 1];
        while remaining.ends_with(']') {
            let Some(open) = remaining.rfind('[') else {
                break;
            };
            remaining = &remaining[..open];
        }
        let end = remaining.len();
        let segment_start = remaining
            .char_indices()
            .rev()
            .take_while(|(_, character)| is_identifier_continue(*character))
            .last()
            .map(|(offset, _)| offset)
            .unwrap_or(end);
        if segment_start == end {
            break;
        }
        pieces.push(remaining[segment_start..end].to_owned());
        remaining = &remaining[..segment_start];
    }
    pieces.reverse();
    Prefix {
        start,
        value,
        qualifier: (!pieces.is_empty()).then(|| pieces.join(".")),
        after_dot,
    }
}

fn node_at(root: &SyntaxNode, offset: TextSize) -> Option<SyntaxNode> {
    root.descendants()
        .filter(|node| contains_cursor(node.text_range(), offset))
        .min_by_key(|node| u32::from(node.text_range().len()))
}

fn contains_cursor(range: TextRange, cursor: TextSize) -> bool {
    range.start() <= cursor && cursor <= range.end()
}

fn line_is_statement_start(text: &str, cursor: usize) -> bool {
    let before = text.get(..cursor.min(text.len())).unwrap_or_default();
    let start = before
        .char_indices()
        .rev()
        .find(|(_, character)| matches!(character, '\n' | '{' | '}' | ';'))
        .map_or(0, |(index, character)| index + character.len_utf8());
    before[start..].trim().is_empty()
}

fn is_identifier_continue(character: char) -> bool {
    character == '_' || character == '$' || character.is_alphanumeric()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttributeCompletion {
    Name {
        loop_only: bool,
        allow_backpressure: bool,
    },
    InstanceName,
    AllowArg,
    PipelineArg,
    ShareArg,
}

fn cursor_in_comment_or_string(root: &SyntaxNode, offset: TextSize) -> bool {
    match root.token_at_offset(offset) {
        rowan::TokenAtOffset::Single(token) => matches!(
            token.kind(),
            SyntaxKind::COMMENT | SyntaxKind::BLOCK_COMMENT | SyntaxKind::STRING
        ),
        rowan::TokenAtOffset::Between(left, right) => {
            (left.kind() == SyntaxKind::COMMENT && left.text().starts_with("//"))
                || (left.kind() == SyntaxKind::BLOCK_COMMENT && !left.text().ends_with("*/"))
                || (left.kind() == SyntaxKind::STRING
                    && (left.text().len() < 2 || !left.text().ends_with('"')))
                || (matches!(
                    right.kind(),
                    SyntaxKind::COMMENT | SyntaxKind::BLOCK_COMMENT
                ) && left.kind() == right.kind())
        }
        rowan::TokenAtOffset::None => false,
    }
}

fn attribute_completion_context(
    text: &str,
    prefix: &Prefix,
    node: &SyntaxNode,
    hls_module: Option<&ast::HlsModule>,
) -> Option<AttributeCompletion> {
    let before = text.get(..prefix.start)?;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;

    for (index, character) in before.char_indices().rev() {
        match character {
            ')' => paren_depth += 1,
            '(' => {
                if paren_depth > 0 {
                    paren_depth -= 1;
                    continue;
                }
                let inside_paren = before[index + 1..].trim();
                if inside_paren.ends_with('=') {
                    return None;
                }
                if !inside_paren.is_empty() && !inside_paren.ends_with(',') {
                    return None;
                }
                let before_paren = before[..index].trim_end();
                let name_start = before_paren
                    .char_indices()
                    .rev()
                    .take_while(|(_, ch)| is_identifier_continue(*ch))
                    .last()
                    .map(|(offset, _)| offset)
                    .unwrap_or(before_paren.len());
                let attr_name = &before_paren[name_start..];
                if !before_paren[..name_start].trim_end().ends_with("#[") {
                    return None;
                }
                return match attr_name {
                    "allow" => Some(AttributeCompletion::AllowArg),
                    "pipeline" => Some(AttributeCompletion::PipelineArg),
                    "share" => Some(AttributeCompletion::ShareArg),
                    _ => None,
                };
            }
            ']' => bracket_depth += 1,
            '[' => {
                if bracket_depth > 0 {
                    bracket_depth -= 1;
                    continue;
                }
                if !before[..index].ends_with('#') || !before[index + 1..].trim().is_empty() {
                    return None;
                }
                let in_module_body = node.ancestors().any(|ancestor| {
                    matches!(
                        ancestor.kind(),
                        SyntaxKind::MODULE_BODY | SyntaxKind::ASSIGN_BLOCK
                    )
                });
                if in_module_body {
                    return Some(AttributeCompletion::InstanceName);
                }
                let loop_only = node.ancestors().any(|ancestor| {
                    matches!(ancestor.kind(), SyntaxKind::HLS_BODY | SyntaxKind::BLOCK)
                });
                let is_explicit_hls_module = !loop_only
                    && hls_module.is_some_and(|module| {
                        module
                            .syntax()
                            .children_with_tokens()
                            .filter_map(|element| element.into_token())
                            .any(|token| token.kind() == SyntaxKind::MODULE_KW)
                    });
                return Some(AttributeCompletion::Name {
                    loop_only,
                    allow_backpressure: !loop_only && !is_explicit_hls_module,
                });
            }
            '{' | '}' | ';' => return None,
            _ => {}
        }
    }

    None
}

fn attribute_completions(context: AttributeCompletion, prefix: &str) -> Vec<LucidCompletion> {
    let mut candidates = Vec::new();
    match context {
        AttributeCompletion::Name {
            loop_only,
            allow_backpressure,
        } => {
            if allow_backpressure {
                candidates.push(completion(
                    "backpressure",
                    LucidCompletionKind::Keyword,
                    "#[backpressure] — Add in_ready/out_ready handshaking with output skid buffer (hls pipeline)",
                ));
            }
            candidates.push(completion(
                "ii",
                LucidCompletionKind::Keyword,
                "#[ii(N)] — Target initiation interval >= 1",
            ));
            candidates.push(completion(
                "pipeline",
                LucidCompletionKind::Keyword,
                "#[pipeline(ii = N, depth = M)] — Pipeline scheduling constraints",
            ));
            if !loop_only {
                candidates.push(completion(
                    "target_freq",
                    LucidCompletionKind::Keyword,
                    "#[target_freq(\"125MHz\")] — Override target clock frequency for stage cutting",
                ));
                candidates.push(completion(
                    "clock_margin",
                    LucidCompletionKind::Keyword,
                    "#[clock_margin(0.25)] — Routing delay safety margin fraction (0.0–1.0)",
                ));
            }
            candidates.push(completion(
                "share",
                LucidCompletionKind::Keyword,
                "#[share(false)] — Enable or disable resource sharing",
            ));
        }
        AttributeCompletion::InstanceName => {
            candidates.push(completion(
                "allow",
                LucidCompletionKind::Keyword,
                "#[allow(unconnected)] — Suppress unconnected instance output warnings",
            ));
        }
        AttributeCompletion::AllowArg => {
            candidates.push(completion(
                "unconnected",
                LucidCompletionKind::Keyword,
                "unconnected or unconnected(port1, ...) — Suppress unconnected output warnings (L0511)",
            ));
        }
        AttributeCompletion::PipelineArg => {
            candidates.push(completion(
                "ii",
                LucidCompletionKind::Keyword,
                "ii = N — Target initiation interval >= 1",
            ));
            candidates.push(completion(
                "depth",
                LucidCompletionKind::Keyword,
                "depth = M — Pipeline depth >= 1",
            ));
        }
        AttributeCompletion::ShareArg => {
            candidates.push(completion(
                "true",
                LucidCompletionKind::Keyword,
                "Enable resource sharing",
            ));
            candidates.push(completion(
                "false",
                LucidCompletionKind::Keyword,
                "Disable resource sharing",
            ));
        }
    }

    let mut scored = candidates
        .into_iter()
        .filter_map(|item| completion_match_score(&item.label, prefix).map(|score| (score, item)))
        .collect::<Vec<_>>();
    scored.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.label.cmp(&right.1.label))
    });
    scored.into_iter().map(|(_, item)| item).collect()
}

#[cfg(test)]
mod tests {
    use super::completion_match_score;

    #[test]
    fn completion_match_scores_rank_prefixes_and_subsequences() {
        let exact_prefix = completion_match_score("counter", "co").unwrap();
        let later_match = completion_match_score("xco", "co").unwrap();
        let skipped_letters = completion_match_score("counter", "cntr").unwrap();

        assert!(exact_prefix < later_match);
        assert_eq!(skipped_letters, 403);
        assert!(exact_prefix < skipped_letters);
    }

    #[test]
    fn completion_match_scores_penalize_case_mismatches() {
        assert_eq!(completion_match_score("counter", "co"), Some(105));
        assert_eq!(completion_match_score("Counter", "co"), Some(106));
        assert_eq!(completion_match_score("counter", "CO"), Some(116));
    }

    #[test]
    fn completion_match_rejects_non_subsequences_and_supports_empty_keys() {
        assert_eq!(completion_match_score("counter", "crt"), None);
        assert_eq!(completion_match_score("counter", ""), Some(7));
    }
}
