use alchitry_diagnostics::{FileId, Severity};
use lucid_syntax::{SyntaxElement, SyntaxKind, SyntaxNode, ast};
use text_size::{TextRange, TextSize};

use crate::completion::symbol_key_name;
use crate::{Language, SymbolKey, SymbolOccurrence, Workspace};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverDeclaration {
    pub line: String,
    pub language: Language,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceHover {
    pub range: TextRange,
    pub text: String,
    pub declaration: Option<HoverDeclaration>,
}

impl Workspace {
    pub fn hover(&mut self, file: FileId, offset: TextSize) -> Option<WorkspaceHover> {
        let diagnostics = self.diagnostics();
        let matching_diagnostic = diagnostics
            .iter()
            .filter(|diagnostic| {
                diagnostic.file == file
                    && (diagnostic.range.contains(offset)
                        || (diagnostic.range.is_empty() && diagnostic.range.start() == offset))
            })
            .max_by_key(|diagnostic| match diagnostic.severity {
                Severity::Info => 1u8,
                Severity::Warning => 2,
                Severity::Error => 3,
            });
        if let Some(diagnostic) = matching_diagnostic {
            return Some(WorkspaceHover {
                range: diagnostic.range,
                text: format!("{}: {}", diagnostic.severity.as_str(), diagnostic.message),
                declaration: None,
            });
        }
        let file_data = self.file(file)?;
        if matches!(
            file_data.language,
            Language::Acf | Language::NativeConstraint(alchitry_constraints::ConstraintFormat::Acf)
        ) && let Some(hover) = crate::acf_hover::acf_hover(&file_data.text, offset, self.board)
        {
            return Some(hover);
        }
        if let Some((name, range)) = function_token(&file_data.text, file_data.language, offset)
            && let Some(info) = function_info(file_data.language, &name)
        {
            return Some(WorkspaceHover {
                range,
                text: format!("function {name}"),
                declaration: Some(HoverDeclaration {
                    line: info.signature.to_owned(),
                    language: file_data.language,
                    detail: Some(format!(
                        "{}\n\nArguments: {}",
                        info.description, info.arguments
                    )),
                }),
            });
        }
        if let Some((name, range)) = attribute_token(&file_data.text, file_data.language, offset)
            && let Some(info) = attribute_info(&name)
        {
            return Some(WorkspaceHover {
                range,
                text: format!("attribute #[{name}]"),
                declaration: Some(HoverDeclaration {
                    line: info.signature.to_owned(),
                    language: Language::Lucid,
                    detail: Some(format!(
                        "{}\n\nValues: {}\n\nApplies to: {}",
                        info.description, info.values, info.applies_to
                    )),
                }),
            });
        }
        if let Some(hls_hover) = self.hls_schedule_hover(file, offset) {
            return Some(hls_hover);
        }
        let occurrences = self.symbol_occurrences();
        let occurrence = occurrences
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))?
            .clone();
        if occurrence.decl {
            return None;
        }
        if let SymbolKey::Include(target_file) = occurrence.key {
            let label = self
                .file(target_file)
                .map(|file| file.path.display().to_string())
                .unwrap_or_else(|| "header".to_owned());
            return Some(WorkspaceHover {
                range: occurrence.range,
                text: format!("header {label}"),
                declaration: None,
            });
        }
        let name = symbol_key_name(&occurrence.key).or_else(|| {
            self.file(occurrence.file).and_then(|file| {
                file.text
                    .get(
                        u32::from(occurrence.range.start()) as usize
                            ..u32::from(occurrence.range.end()) as usize,
                    )
                    .map(str::to_owned)
            })
        })?;
        let kind = match occurrence.key {
            SymbolKey::Module(_) => "module",
            SymbolKey::Package(_) => "package",
            SymbolKey::Interface(_) => "interface",
            SymbolKey::Class(_, _) => "class",
            SymbolKey::Port(_, _) => "port",
            SymbolKey::Param(_, _) => "parameter",
            SymbolKey::LucidLocal(_, _) => "local symbol",
            SymbolKey::SvLocal(_, _, local_kind) => local_kind.label(),
            SymbolKey::SvField(_, _) => "struct member",
            SymbolKey::SvMacro(_, _) => "macro",
            SymbolKey::Include(_) => "header",
            SymbolKey::Global(_, _) => "global symbol",
            SymbolKey::GlobalEnumVariant(_, _, _) => "enum variant",
            SymbolKey::LocalStructMember(_, _) | SymbolKey::GlobalStructMember(_, _, _) => {
                "struct member"
            }
        };
        let decl_occurrence = occurrences
            .iter()
            .find(|candidate| candidate.key == occurrence.key && candidate.decl)
            .cloned();
        let mut declaration = decl_occurrence.and_then(|decl| {
            if matches!(
                occurrence.key,
                SymbolKey::LocalStructMember(_, _) | SymbolKey::GlobalStructMember(_, _, _)
            ) {
                return self.struct_member_hover(&decl);
            }
            let decl_file = self.file(decl.file)?;
            let mut line = match decl_file.language {
                Language::Lucid => clean_lucid_declaration(&decl_file.text, decl.range)
                    .or_else(|| line_containing_offset(&decl_file.text, decl.range.start())),
                Language::SystemVerilog | Language::SystemVerilogHeader => {
                    clean_sv_declaration(&decl_file.text, decl.range)
                        .or_else(|| line_containing_offset(&decl_file.text, decl.range.start()))
                }
                _ => line_containing_offset(&decl_file.text, decl.range.start()),
            }?;
            if let SymbolKey::Port(module, port) = &occurrence.key
                && matches!(
                    decl_file.language,
                    Language::SystemVerilog | Language::SystemVerilogHeader
                )
                && !has_sv_port_direction(&line)
                && let Some(direction) = sv_port_direction_declaration(
                    &self.cached_sv_analysis.modules,
                    decl.file,
                    &decl_file.text,
                    module,
                    port,
                )
            {
                line = direction;
            }
            Some(HoverDeclaration {
                line,
                language: decl_file.language,
                detail: None,
            })
        });
        if let SymbolKey::Module(module_name) = &occurrence.key
            && let Some(decl) = declaration.as_mut()
            && (decl.line.starts_with("hls module ") || decl.line.starts_with("hls pipeline "))
            && let Some(schedule_detail) = self.hls_schedule_detail_for_module(module_name)
        {
            decl.detail = Some(schedule_detail);
        }
        Some(WorkspaceHover {
            range: occurrence.range,
            text: format!("{kind} {name}"),
            declaration,
        })
    }

    fn struct_member_hover(&mut self, decl: &SymbolOccurrence) -> Option<HoverDeclaration> {
        let decl_file = self.file(decl.file)?;
        let decl_language = decl_file.language;
        let parsed = lucid_syntax::parse(&decl_file.text);
        let root = parsed.syntax_node();
        let token = root
            .token_at_offset(decl.range.start())
            .max_by_key(|token| token.text_range().start() == decl.range.start())?;

        let mut member_ast = None;
        let mut struct_dec = None;
        let mut global_ast = None;
        for ancestor in token.parent_ancestors() {
            if member_ast.is_none() {
                member_ast = ast::StructMember::cast(ancestor.clone());
            }
            if struct_dec.is_none() {
                struct_dec = ast::StructDec::cast(ancestor.clone());
            }
            if global_ast.is_none() {
                global_ast = ast::Global::cast(ancestor);
            }
        }
        let member_ast = member_ast?;
        let struct_dec = struct_dec?;
        let member_name = member_ast.name()?.text();
        let struct_name = struct_dec.name()?.text();
        let global_name = global_ast
            .as_ref()
            .and_then(|global| global.name())
            .map(|name| name.text());
        let qualified_struct = match &global_name {
            Some(namespace) => format!("{namespace}.{struct_name}"),
            None => struct_name.clone(),
        };

        let signed_prefix = if member_ast.is_signed() {
            "signed "
        } else {
            ""
        };
        let num_ty = member_ast
            .fixed_type()
            .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
            .or_else(|| {
                member_ast
                    .float_type()
                    .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
            })
            .unwrap_or_default();
        let ast_width = member_ast
            .width()
            .map(|width| format_lucid_width(&width))
            .unwrap_or_default();
        let member_decl = format!("{signed_prefix}{num_ty}{member_name}{ast_width}");
        let line = format!("struct {qualified_struct} {{\n    {member_decl}\n}}");

        Some(HoverDeclaration {
            line,
            language: decl_language,
            detail: None,
        })
    }
}

#[derive(Clone, Copy)]
struct FunctionInfo {
    name: &'static str,
    signature: &'static str,
    description: &'static str,
    arguments: &'static str,
}

const LUCID_FUNCTIONS: &[FunctionInfo] = &[
    FunctionInfo {
        name: "$width",
        signature: "$width(expr[, dim])",
        description: "Returns the width of an array or bit value. The optional dim argument is deprecated.",
        arguments: "expr — an array or bit value; dim — a constant dimension index.",
    },
    FunctionInfo {
        name: "$signed",
        signature: "$signed(expr)",
        description: "Interprets the value as signed without changing its bits.",
        arguments: "expr — a value.",
    },
    FunctionInfo {
        name: "$unsigned",
        signature: "$unsigned(expr)",
        description: "Interprets the value as unsigned without changing its bits.",
        arguments: "expr — a value.",
    },
    FunctionInfo {
        name: "$clog2",
        signature: "$clog2(expr)",
        description: "Calculates ceiling log base 2 of expr.",
        arguments: "expr — a constant value.",
    },
    FunctionInfo {
        name: "$cdiv",
        signature: "$cdiv(numer, denom)",
        description: "Calculates the ceiling of numer divided by denom. The result is signed only when both arguments are signed.",
        arguments: "numer and denom — constant values; both operands are interpreted as signed only when both are signed.",
    },
    FunctionInfo {
        name: "$pow",
        signature: "$pow(expr, expo)",
        description: "Calculates expr raised to the power expo.",
        arguments: "expr and expo — constant values.",
    },
    FunctionInfo {
        name: "$reverse",
        signature: "$reverse(expr)",
        description: "Reverses the indices of the outermost dimension.",
        arguments: "expr — a constant array.",
    },
    FunctionInfo {
        name: "$flatten",
        signature: "$flatten(expr)",
        description: "Returns a one-dimensional value containing all bits in expr. The first declared struct member occupies the most-significant bits.",
        arguments: "expr — an array or struct; array index 0 occupies the least-significant bits.",
    },
    FunctionInfo {
        name: "$build",
        signature: "$build(expr, dims...)",
        description: "Converts a one-dimensional array to a multidimensional array.",
        arguments: "expr — a value; dims — one or more constant dimensions.",
    },
    FunctionInfo {
        name: "$resize",
        signature: "$resize(expr, size)",
        description: "Resizes a value; signed values are sign-extended when widened.",
        arguments: "expr — a value; size — a constant width.",
    },
    FunctionInfo {
        name: "$fixed_point",
        signature: "$fixed_point(real, width, fractional)",
        description: "Converts a real value to its nearest fixed-point representation.",
        arguments: "real — a real number; width and fractional — constant values.",
    },
    FunctionInfo {
        name: "$c_fixed_point",
        signature: "$c_fixed_point(real, width, fractional)",
        description: "Returns the smallest fixed-point representation greater than real.",
        arguments: "real — a real number; width and fractional — constant values.",
    },
    FunctionInfo {
        name: "$f_fixed_point",
        signature: "$f_fixed_point(real, width, fractional)",
        description: "Returns the largest fixed-point representation less than real.",
        arguments: "real — a real number; width and fractional — constant values.",
    },
    FunctionInfo {
        name: "$to_float",
        signature: "$to_float(expr)",
        description: "Converts an integer, fixed-point, float16, or bfloat16 value to IEEE-754 float32 inside an HLS module.",
        arguments: "expr — an integer, fixed-point, or floating-point value.",
    },
    FunctionInfo {
        name: "$to_float16",
        signature: "$to_float16(expr)",
        description: "Converts an integer, fixed-point, float32, or bfloat16 value to IEEE-754 float16 (binary16) inside an HLS module.",
        arguments: "expr — an integer, fixed-point, or floating-point value.",
    },
    FunctionInfo {
        name: "$to_bfloat",
        signature: "$to_bfloat(expr)",
        description: "Converts an integer, fixed-point, float32, or float16 value to bfloat16 inside an HLS module.",
        arguments: "expr — an integer, fixed-point, or floating-point value.",
    },
    FunctionInfo {
        name: "$to_int",
        signature: "$to_int(expr[, width])",
        description: "Converts a floating-point value (float32, float16, or bfloat16) to an unsigned integer of `width` bits (default 32) by truncation toward zero.",
        arguments: "expr — a floating-point value; width — optional constant bit width.",
    },
    FunctionInfo {
        name: "$to_signed",
        signature: "$to_signed(expr[, width])",
        description: "Converts a floating-point value (float32, float16, or bfloat16) to a signed integer of `width` bits (default 32) by truncation toward zero.",
        arguments: "expr — a floating-point value; width — optional constant bit width.",
    },
    FunctionInfo {
        name: "$to_fixed",
        signature: "$to_fixed(expr, int_bits, frac_bits)",
        description: "Converts a floating-point value (float32, float16, or bfloat16) to a signed fixed<int_bits, frac_bits> value.",
        arguments: "expr — a floating-point value; int_bits and frac_bits — constant bit widths.",
    },
    FunctionInfo {
        name: "$sqrt",
        signature: "$sqrt(expr)",
        description: "Computes the IEEE-754 square root of a float32, float16, or bfloat16 value inside an HLS module.",
        arguments: "expr — a floating-point value.",
    },
    FunctionInfo {
        name: "$is_sim",
        signature: "$is_sim()",
        description: "Returns 1 during interactive simulation and 0 otherwise.",
        arguments: "none.",
    },
    FunctionInfo {
        name: "$tick",
        signature: "$tick()",
        description: "Propagates signal changes and captures the simulation state.",
        arguments: "none; simulation only.",
    },
    FunctionInfo {
        name: "$silent_tick",
        signature: "$silent_tick()",
        description: "Propagates signal changes without capturing the state.",
        arguments: "none; simulation only.",
    },
    FunctionInfo {
        name: "$assert",
        signature: "$assert(expr)",
        description: "Checks that expr is non-zero and halts simulation if it is false.",
        arguments: "expr — an expression; simulation only.",
    },
    FunctionInfo {
        name: "$print",
        signature: "$print(expr) or $print(format, exprs...)",
        description: "Prints an expression or a formatted string to simulation output.",
        arguments: "expr — any expression; or format — a string with format flags, followed by values.",
    },
];

const SYSTEMVERILOG_FUNCTIONS: &[FunctionInfo] = &[
    FunctionInfo {
        name: "$clog2",
        signature: "$clog2(expr)",
        description: "Returns the ceiling of the base-2 logarithm of expr.",
        arguments: "expr — an integer expression.",
    },
    FunctionInfo {
        name: "$bits",
        signature: "$bits(expr)",
        description: "Returns the number of bits required to store expr.",
        arguments: "expr — a type or expression.",
    },
    FunctionInfo {
        name: "$size",
        signature: "$size(array, dimension)",
        description: "Returns the number of elements in an array dimension.",
        arguments: "array — an array; dimension — the dimension to query (default 1).",
    },
    FunctionInfo {
        name: "$signed",
        signature: "$signed(expr)",
        description: "Returns expr interpreted as a signed value.",
        arguments: "expr — a packed value.",
    },
    FunctionInfo {
        name: "$unsigned",
        signature: "$unsigned(expr)",
        description: "Returns expr interpreted as an unsigned value.",
        arguments: "expr — a packed value.",
    },
    FunctionInfo {
        name: "$isunknown",
        signature: "$isunknown(expr)",
        description: "Returns true if any bit of expr is X or Z.",
        arguments: "expr — a packed expression.",
    },
    FunctionInfo {
        name: "$countones",
        signature: "$countones(expr)",
        description: "Returns the number of bits set to 1 in expr.",
        arguments: "expr — a packed expression.",
    },
    FunctionInfo {
        name: "$onehot",
        signature: "$onehot(expr)",
        description: "Returns true if exactly one bit of expr is set to 1.",
        arguments: "expr — a packed expression.",
    },
    FunctionInfo {
        name: "$onehot0",
        signature: "$onehot0(expr)",
        description: "Returns true if at most one bit of expr is set to 1.",
        arguments: "expr — a packed expression.",
    },
    FunctionInfo {
        name: "$left",
        signature: "$left(array, dimension)",
        description: "Returns the left bound of an array dimension.",
        arguments: "array — an array; dimension — the dimension to query (default 1).",
    },
    FunctionInfo {
        name: "$right",
        signature: "$right(array, dimension)",
        description: "Returns the right bound of an array dimension.",
        arguments: "array — an array; dimension — the dimension to query (default 1).",
    },
    FunctionInfo {
        name: "$high",
        signature: "$high(array, dimension)",
        description: "Returns the highest index of an array dimension.",
        arguments: "array — an array; dimension — the dimension to query (default 1).",
    },
    FunctionInfo {
        name: "$low",
        signature: "$low(array, dimension)",
        description: "Returns the lowest index of an array dimension.",
        arguments: "array — an array; dimension — the dimension to query (default 1).",
    },
    FunctionInfo {
        name: "$dimensions",
        signature: "$dimensions(array)",
        description: "Returns the number of dimensions in an array.",
        arguments: "array — an array.",
    },
    FunctionInfo {
        name: "$unpacked_dimensions",
        signature: "$unpacked_dimensions(array)",
        description: "Returns the number of unpacked dimensions in an array.",
        arguments: "array — an array.",
    },
    FunctionInfo {
        name: "$typename",
        signature: "$typename(expr)",
        description: "Returns a string describing the type of expr.",
        arguments: "expr — a type or expression.",
    },
    FunctionInfo {
        name: "$display",
        signature: "$display(format, args...)",
        description: "Writes formatted text to the simulator output and appends a newline.",
        arguments: "format — a format string; args — values substituted into the format.",
    },
    FunctionInfo {
        name: "$write",
        signature: "$write(format, args...)",
        description: "Writes formatted text to the simulator output without a newline.",
        arguments: "format — a format string; args — values substituted into the format.",
    },
    FunctionInfo {
        name: "$strobe",
        signature: "$strobe(format, args...)",
        description: "Schedules formatted output for the end of the current time step.",
        arguments: "format — a format string; args — values substituted into the format.",
    },
    FunctionInfo {
        name: "$monitor",
        signature: "$monitor(format, args...)",
        description: "Prints formatted output whenever one of its arguments changes.",
        arguments: "format — a format string; args — values to monitor.",
    },
    FunctionInfo {
        name: "$finish",
        signature: "$finish([level])",
        description: "Terminates the simulation.",
        arguments: "level — optional amount of simulator information to print.",
    },
    FunctionInfo {
        name: "$stop",
        signature: "$stop([level])",
        description: "Suspends the simulation and enters the interactive mode.",
        arguments: "level — optional amount of simulator information to print.",
    },
    FunctionInfo {
        name: "$time",
        signature: "$time",
        description: "Returns the current simulation time as an integer.",
        arguments: "none.",
    },
    FunctionInfo {
        name: "$realtime",
        signature: "$realtime",
        description: "Returns the current simulation time as a real value.",
        arguments: "none.",
    },
];

fn function_info(language: Language, name: &str) -> Option<FunctionInfo> {
    let functions = match language {
        Language::Lucid => LUCID_FUNCTIONS,
        Language::SystemVerilog | Language::SystemVerilogHeader => SYSTEMVERILOG_FUNCTIONS,
        _ => return None,
    };
    functions
        .iter()
        .find(|function| function.name == name)
        .copied()
}

fn function_token(text: &str, language: Language, offset: TextSize) -> Option<(String, TextRange)> {
    match language {
        Language::Lucid => {
            let root = lucid_syntax::parse(text).syntax_node();
            let token = root
                .token_at_offset(offset)
                .max_by_key(|token| token.text_range().start() == offset)?;
            (token.kind() == SyntaxKind::FUNCTION_ID)
                .then(|| (token.text().to_owned(), token.text_range()))
        }
        Language::SystemVerilog | Language::SystemVerilogHeader => sv_function_token(text, offset),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct AttributeInfo {
    name: &'static str,
    signature: &'static str,
    description: &'static str,
    values: &'static str,
    applies_to: &'static str,
}

const LUCID_ATTRIBUTES: &[AttributeInfo] = &[
    AttributeInfo {
        name: "backpressure",
        signature: "#[backpressure]",
        description: "Synthesizes `output in_ready` and `input out_ready` flow-control handshaking on an `hls pipeline`, inserting a 2-entry output skid buffer to break combinational ready chains.",
        values: "none (takes no arguments).",
        applies_to: "`hls pipeline` modules.",
    },
    AttributeInfo {
        name: "ii",
        signature: "#[ii(N)]",
        description: "Requests a target initiation interval (cycles between successive pipeline launches or loop iterations). Defaults to `max(ResMII, RecMII)` when omitted.",
        values: "`N` — a positive integer constant >= 1 (e.g. `#[ii(1)]`, `#[ii(2)]`).",
        applies_to: "`hls module`, `hls pipeline`, and HLS loops (`for`, `pipeline for`).",
    },
    AttributeInfo {
        name: "pipeline",
        signature: "#[pipeline(ii = N, depth = M)]",
        description: "Configures pipeline scheduling constraints for an HLS module, pipeline, or loop.",
        values: "named arguments `ii = N` (positive integer >= 1, target initiation interval) and/or `depth = M` (positive integer >= 1, target pipeline depth).",
        applies_to: "`hls module`, `hls pipeline`, and HLS loops (`for`, `pipeline for`).",
    },
    AttributeInfo {
        name: "target_freq",
        signature: "#[target_freq(freq)]",
        description: "Overrides the project `.acf` clock period for this module's timing-driven SDC stage-cutting budget (useful for PLL-derived clocks or tightening timing slack).",
        values: "a positive integer in Hz (e.g. `125_000_000`) or a frequency string with `Hz`, `kHz`, `MHz`, or `GHz` suffix (e.g. `\"125MHz\"`).",
        applies_to: "`hls module` and `hls pipeline`.",
    },
    AttributeInfo {
        name: "clock_margin",
        signature: "#[clock_margin(fraction)]",
        description: "Overrides the default routing-delay safety margin subtracted from the clock period before inserting pipeline stage registers.",
        values: "a real number strictly between `0.0` and `1.0` (e.g. `0.25` for a 25% routing margin).",
        applies_to: "`hls module` and `hls pipeline`.",
    },
    AttributeInfo {
        name: "allow",
        signature: "#[allow(unconnected)] / #[allow(unconnected(port1, ...))]",
        description: "Suppresses unconnected instance output warnings (`L0511`) on a module instance. Use `unconnected` to silence all unconnected outputs on the instance, or `unconnected(port1, port2)` to silence specific output ports.",
        values: "`unconnected` or `unconnected(port1, port2, ...)` naming output ports of the instantiated module.",
        applies_to: "module instance declarations.",
    },
    AttributeInfo {
        name: "share",
        signature: "#[share(enabled)]",
        description: "Enables or disables Calyx hardware resource sharing (`cell-share`). Disabling sharing can improve Fmax on timing-critical paths by reducing state-mux fan-in.",
        values: "`true`, `false`, `1`, or `0` (e.g. `#[share(false)]`).",
        applies_to: "`hls module`, `hls pipeline`, and HLS loops (`for`, `pipeline for`).",
    },
];

fn attribute_info(name: &str) -> Option<AttributeInfo> {
    LUCID_ATTRIBUTES
        .iter()
        .find(|attr| attr.name == name)
        .copied()
}

fn attribute_token(
    text: &str,
    language: Language,
    offset: TextSize,
) -> Option<(String, TextRange)> {
    if language != Language::Lucid {
        return None;
    }
    let root = lucid_syntax::parse(text).syntax_node();
    let token = root
        .token_at_offset(offset)
        .max_by_key(|token| token.text_range().start() == offset)?;
    if matches!(
        token.kind(),
        SyntaxKind::COMMENT | SyntaxKind::BLOCK_COMMENT
    ) {
        return None;
    }
    let attr = token.parent_ancestors().find_map(ast::Attribute::cast)?;
    let name = attr.name()?.text();

    // If hovering a symbol reference inside an attribute argument value expression
    // (such as a constant `MY_II` in `#[ii(MY_II)]`), let normal symbol hover win.
    let in_attr_arg_value = token.parent_ancestors().any(|ancestor| {
        if let Some(arg) = ast::AttrArg::cast(ancestor) {
            arg.value()
                .is_some_and(|val| val.syntax().text_range().contains_range(token.text_range()))
        } else {
            false
        }
    });
    if in_attr_arg_value
        && name != "allow"
        && matches!(
            token.kind(),
            SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID
        )
        && !matches!(token.text(), "true" | "false")
    {
        return None;
    }

    Some((name, attr.syntax().text_range()))
}

fn sv_function_token(text: &str, offset: TextSize) -> Option<(String, TextRange)> {
    let bytes = text.as_bytes();
    let cursor = usize::from(offset).min(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"//") {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            index += 2;
            while index < bytes.len() && !bytes[index..].starts_with(b"*/") {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        if bytes[index] == b'"' {
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                } else if bytes[index] == b'"' {
                    index += 1;
                    break;
                } else {
                    index += 1;
                }
            }
            continue;
        }
        if bytes[index] == b'$'
            && bytes
                .get(index + 1)
                .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
        {
            let start = index;
            index += 2;
            while bytes
                .get(index)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$'))
            {
                index += 1;
            }
            if (start..=index).contains(&cursor) {
                let range =
                    TextRange::new(TextSize::from(start as u32), TextSize::from(index as u32));
                return Some((text.get(start..index)?.to_owned(), range));
            }
            continue;
        }
        index += 1;
    }
    None
}

fn has_sv_port_direction(declaration: &str) -> bool {
    matches!(
        declaration.split_whitespace().next(),
        Some("input" | "output" | "inout" | "ref")
    )
}

fn sv_port_direction_declaration(
    modules: &[sv_adapter::SvModule],
    file: FileId,
    text: &str,
    module_name: &str,
    port_name: &str,
) -> Option<String> {
    let module = modules
        .iter()
        .find(|module| module.file == file && module.name == module_name)?;
    let start = usize::from(module.name_range.end());
    let remainder = strip_c_comments(text.get(start..)?);
    let header_end = remainder.find(';')?;
    let body = &remainder[header_end + 1..];
    let end = body.find("endmodule")?;

    body[..end]
        .split(';')
        .map(str::trim)
        .find(|statement| {
            has_sv_port_direction(statement)
                && statement
                    .split(|character: char| {
                        !character.is_ascii_alphanumeric() && !matches!(character, '_' | '$')
                    })
                    .any(|identifier| identifier == port_name)
        })
        .map(|statement| statement.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn clean_lucid_declaration(text: &str, decl_range: TextRange) -> Option<String> {
    let parsed = lucid_syntax::parse(text);
    let root = parsed.syntax_node();
    let token = root
        .token_at_offset(decl_range.start())
        .max_by_key(|token| token.text_range().start() == decl_range.start())?;
    for ancestor in token.parent_ancestors() {
        if let Some(port) = ast::PortDec::cast(ancestor.clone()) {
            let signed = if port.is_signed() { "signed " } else { "" };
            let num_ty = port
                .fixed_type()
                .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                .or_else(|| {
                    port.float_type()
                        .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                })
                .unwrap_or_default();
            let stream = if port.is_stream() { "stream " } else { "" };
            let dir = port
                .direction()
                .and_then(|direction| direction.token())
                .map(|tok| tok.text().to_owned())?;
            let name = port.name()?.text();
            let width = port
                .width()
                .map(|width| format_lucid_width(&width))
                .unwrap_or_default();
            return Some(format!("{signed}{num_ty}{stream}{dir} {name}{width}"));
        }
        if let Some(param) = ast::ParamDec::cast(ancestor.clone()) {
            let name = param.name()?.text();
            let default = param
                .default()
                .map(|default| format!(" {}", clean_lucid_node(default.syntax())))
                .unwrap_or_default();
            let constraint = param
                .constraint()
                .map(|constraint| format!(" : {}", clean_lucid_node(constraint.syntax())))
                .unwrap_or_default();
            return Some(format!("#{name}{default}{constraint}"));
        }
        if let Some(sig) = ast::SigDec::cast(ancestor.clone()) {
            let signed = if sig.is_signed() { "signed " } else { "" };
            let num_ty = sig
                .fixed_type()
                .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                .or_else(|| {
                    sig.float_type()
                        .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                })
                .unwrap_or_default();
            let name = sig.name()?.text();
            let width = sig
                .width()
                .map(|width| format_lucid_width(&width))
                .unwrap_or_default();
            return Some(format!("{signed}{num_ty}sig {name}{width}"));
        }
        if let Some(var_dec) = ast::VarDec::cast(ancestor.clone()) {
            let signed = if var_dec.is_signed() { "signed " } else { "" };
            let num_ty = var_dec
                .fixed_type()
                .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                .or_else(|| {
                    var_dec
                        .float_type()
                        .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                })
                .unwrap_or_default();
            let name = var_dec.name()?.text();
            let width = var_dec
                .width()
                .map(|width| format_lucid_width(&width))
                .unwrap_or_default();
            return Some(format!("{signed}{num_ty}var {name}{width}"));
        }
        if let Some(mem_dec) = ast::MemDec::cast(ancestor.clone()) {
            let signed = if mem_dec.is_signed() { "signed " } else { "" };
            let num_ty = mem_dec
                .fixed_type()
                .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                .or_else(|| {
                    mem_dec
                        .float_type()
                        .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                })
                .unwrap_or_default();
            let name = mem_dec.name()?.text();
            let width = mem_dec
                .width()
                .map(|width| format_lucid_width(&width))
                .unwrap_or_default();
            return Some(format!("{signed}{num_ty}mem {name}{width}"));
        }
        if let Some(dff) = ast::DffDec::cast(ancestor.clone()) {
            let signed = if dff.is_signed() { "signed " } else { "" };
            let name = dff.name()?.text();
            let width = dff
                .width()
                .map(|width| format_lucid_width(&width))
                .unwrap_or_default();
            return Some(format!("{signed}dff {name}{width}"));
        }
        if let Some(const_dec) = ast::ConstDec::cast(ancestor.clone()) {
            let name = const_dec.name()?.text();
            let value = const_dec
                .value()
                .map(|expr| format!(" = {}", clean_lucid_node(expr.syntax())))
                .unwrap_or_default();
            return Some(format!("const {name}{value}"));
        }
        if let Some(inst) = ast::ModuleInst::cast(ancestor.clone()) {
            let module_name = inst.module_name()?.text();
            let name = inst.name()?.text();
            let arrays = inst
                .array_sizes()
                .map(|array| clean_lucid_node(array.syntax()))
                .collect::<Vec<_>>()
                .join("");
            return Some(format!("{module_name} {name}{arrays}"));
        }
        if let Some(enum_dec) = ast::EnumDec::cast(ancestor.clone()) {
            let name = enum_dec.name()?.text();
            let variants = enum_dec
                .variants()
                .map(|variant| variant.text())
                .filter(|variant| !variant.is_empty())
                .collect::<Vec<_>>();
            return if variants.is_empty() {
                Some(format!("enum {name}"))
            } else {
                Some(format!("enum {name} {{ {} }}", variants.join(", ")))
            };
        }
        if let Some(member) = ast::StructMember::cast(ancestor.clone()) {
            let signed = if member.is_signed() { "signed " } else { "" };
            let num_ty = member
                .fixed_type()
                .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                .or_else(|| {
                    member
                        .float_type()
                        .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                })
                .unwrap_or_default();
            let name = member.name()?.text();
            let width = member
                .width()
                .map(|width| format_lucid_width(&width))
                .unwrap_or_default();
            return Some(format!("{signed}{num_ty}{name}{width}"));
        }
        if let Some(struct_dec) = ast::StructDec::cast(ancestor.clone()) {
            let name = struct_dec.name()?.text();
            let members = struct_dec
                .members()
                .filter_map(|member| {
                    let signed = if member.is_signed() { "signed " } else { "" };
                    let num_ty = member
                        .fixed_type()
                        .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                        .or_else(|| {
                            member
                                .float_type()
                                .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                        })
                        .unwrap_or_default();
                    let member_name = member.name()?.text();
                    let width = member
                        .width()
                        .map(|width| format_lucid_width(&width))
                        .unwrap_or_default();
                    Some(format!("{signed}{num_ty}{member_name}{width}"))
                })
                .collect::<Vec<_>>();
            return if members.is_empty() {
                Some(format!("struct {name}"))
            } else {
                Some(format!("struct {name} {{ {} }}", members.join(", ")))
            };
        }
        if let Some(module) = ast::Module::cast(ancestor.clone()) {
            return format_lucid_module_header(
                "module",
                module.name(),
                module.param_list(),
                module.port_list(),
            );
        }
        if let Some(module) = ast::HlsModule::cast(ancestor.clone()) {
            let prefix = match module.kind() {
                ast::HlsKind::Module => "hls module",
                ast::HlsKind::Pipeline => "hls pipeline",
            };
            return format_lucid_module_header(
                prefix,
                module.name(),
                module.param_list(),
                module.port_list(),
            );
        }
        if let Some(repeat) = ast::RepeatStat::cast(ancestor.clone()) {
            let exprs = repeat
                .expressions()
                .map(|expr| clean_lucid_node(expr.syntax()))
                .filter(|expr| !expr.is_empty())
                .collect::<Vec<_>>();
            return Some(format!("repeat ({})", exprs.join(", ")));
        }
        if let Some(for_stat) = ast::ForStat::cast(ancestor) {
            let exprs = for_stat
                .expressions()
                .map(|expr| clean_lucid_node(expr.syntax()))
                .filter(|expr| !expr.is_empty())
                .collect::<Vec<_>>();
            let prefix = if for_stat.is_pipelined() {
                "pipeline for"
            } else {
                "for"
            };
            return Some(format!("{prefix} ({})", exprs.join(", ")));
        }
    }
    None
}

fn format_lucid_module_header(
    prefix: &str,
    name: Option<ast::Name>,
    param_list: Option<ast::ParamList>,
    port_list: Option<ast::PortList>,
) -> Option<String> {
    let name = name?.text();
    let params = param_list
        .map(|list| {
            let items = list
                .params()
                .filter_map(|param| {
                    let param_name = param.name()?.text();
                    let default = param
                        .default()
                        .map(|default| format!(" {}", clean_lucid_node(default.syntax())))
                        .unwrap_or_default();
                    Some(format!("{param_name}{default}"))
                })
                .collect::<Vec<_>>();
            if items.is_empty() {
                String::new()
            } else {
                format!(" #({})", items.join(", "))
            }
        })
        .unwrap_or_default();
    let ports = port_list
        .map(|list| {
            let items = list
                .ports()
                .filter_map(|port| {
                    let signed = if port.is_signed() { "signed " } else { "" };
                    let num_ty = port
                        .fixed_type()
                        .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                        .or_else(|| {
                            port.float_type()
                                .map(|ft| format!("{} ", clean_lucid_node(ft.syntax())))
                        })
                        .unwrap_or_default();
                    let stream = if port.is_stream() { "stream " } else { "" };
                    let dir = port
                        .direction()
                        .and_then(|direction| direction.token())
                        .map(|tok| tok.text().to_owned())?;
                    let port_name = port.name()?.text();
                    let width = port
                        .width()
                        .map(|width| format_lucid_width(&width))
                        .unwrap_or_default();
                    Some(format!("{signed}{num_ty}{stream}{dir} {port_name}{width}"))
                })
                .collect::<Vec<_>>();
            if items.is_empty() {
                " ()".to_owned()
            } else {
                format!(" ({})", items.join(", "))
            }
        })
        .unwrap_or_default();
    Some(format!("{prefix} {name}{params}{ports}"))
}

fn format_lucid_width(width: &ast::SignalWidth) -> String {
    let mut out = String::new();
    for array in width.array_sizes() {
        out.push_str(&clean_lucid_node(array.syntax()));
    }
    if let Some(struct_type) = width.struct_type() {
        let names = struct_type
            .names()
            .map(|name| name.text())
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>();
        if !names.is_empty() {
            out.push('<');
            out.push_str(&names.join("."));
            out.push('>');
        }
    }
    out
}

fn clean_lucid_node(node: &SyntaxNode) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    let mut prev_kind: Option<SyntaxKind> = None;

    for element in node.descendants_with_tokens() {
        let SyntaxElement::Token(token) = element else {
            continue;
        };
        let kind = token.kind();
        if matches!(
            kind,
            SyntaxKind::WHITESPACE
                | SyntaxKind::NEWLINE
                | SyntaxKind::COMMENT
                | SyntaxKind::BLOCK_COMMENT
        ) {
            if prev_kind.is_some() {
                pending_space = true;
            }
            continue;
        }
        let no_space_before = matches!(
            kind,
            SyntaxKind::R_PAREN
                | SyntaxKind::R_BRACKET
                | SyntaxKind::COMMA
                | SyntaxKind::SEMICOLON
                | SyntaxKind::DOT
        );
        let no_space_after = prev_kind.is_some_and(|prev| {
            matches!(
                prev,
                SyntaxKind::L_PAREN
                    | SyntaxKind::HASH_PAREN
                    | SyntaxKind::HASH_BRACKET
                    | SyntaxKind::L_BRACKET
                    | SyntaxKind::DOT
                    | SyntaxKind::HASH
                    | SyntaxKind::C_OPEN
                    | SyntaxKind::X_OPEN
            )
        });
        if pending_space && !no_space_before && !no_space_after && !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token.text());
        pending_space = false;
        prev_kind = Some(kind);
    }

    out
}

fn clean_sv_declaration(text: &str, decl_range: TextRange) -> Option<String> {
    let offset = (u32::from(decl_range.start()) as usize).min(text.len());
    let mut start = offset;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let bytes = text.as_bytes();

    while start > 0 {
        let prev = bytes[start - 1];
        match prev {
            b')' => paren_depth += 1,
            b'(' => {
                if paren_depth == 0 {
                    break;
                }
                paren_depth -= 1;
            }
            b']' => bracket_depth += 1,
            b'[' => bracket_depth = bracket_depth.saturating_sub(1),
            b'}' => brace_depth += 1,
            b'{' => {
                if brace_depth == 0 {
                    break;
                }
                brace_depth -= 1;
            }
            b';' | b',' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => break,
            _ => {}
        }
        start -= 1;
    }

    let mut end = (u32::from(decl_range.end()) as usize).min(text.len());
    paren_depth = 0;
    bracket_depth = 0;
    brace_depth = 0;
    while end < bytes.len() {
        let ch = bytes[end];
        match ch {
            b'(' => paren_depth += 1,
            b')' => {
                if paren_depth == 0 {
                    break;
                }
                paren_depth -= 1;
            }
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b'{' => brace_depth += 1,
            b'}' => {
                if brace_depth == 0 {
                    break;
                }
                brace_depth -= 1;
            }
            b';' | b',' | b'\n' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                break;
            }
            _ => {}
        }
        end += 1;
    }

    let slice = text.get(start..end)?;
    let stripped = strip_c_comments(slice);
    let cleaned = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

fn strip_c_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    let bytes = text.as_bytes();
    while index < bytes.len() {
        if bytes[index..].starts_with(b"//") {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            index += 2;
            while index < bytes.len() && !bytes[index..].starts_with(b"*/") {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            out.push(' ');
            continue;
        }
        let ch = text[index..]
            .chars()
            .next()
            .expect("index is on a UTF-8 boundary");
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn line_containing_offset(text: &str, offset: TextSize) -> Option<String> {
    let offset = (u32::from(offset) as usize).min(text.len());
    let start = text[..offset].rfind('\n').map_or(0, |index| index + 1);
    let end = text[offset..]
        .find('\n')
        .map_or(text.len(), |index| offset + index);
    let line = text[start..end].trim_end_matches('\r').trim();
    (!line.is_empty()).then(|| line.to_owned())
}
