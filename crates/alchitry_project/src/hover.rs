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
        if matches!(
            file_data.language,
            Language::SystemVerilog | Language::SystemVerilogHeader
        ) && let Some((name, range)) =
            sv_adapter::sv_attribute_at_offset(&file_data.text, usize::from(offset))
            && let Some(info) = sv_attribute_info(&name)
        {
            return Some(WorkspaceHover {
                range,
                text: format!("attribute (* {name} *)"),
                declaration: Some(HoverDeclaration {
                    line: info.signature.to_owned(),
                    language: file_data.language,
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
            let (decl_path, decl_text, decl_language) = {
                let decl_file = self.file(decl.file)?;
                (
                    decl_file.path.clone(),
                    decl_file.text.clone(),
                    decl_file.language,
                )
            };
            match decl_language {
                Language::Lucid => {
                    let line = clean_lucid_declaration(&decl_text, decl.range)
                        .or_else(|| line_containing_offset(&decl_text, decl.range.start()))?;
                    Some(HoverDeclaration {
                        line,
                        language: decl_language,
                        detail: None,
                    })
                }
                Language::SystemVerilog | Language::SystemVerilogHeader => {
                    if let Some(sv_key) = symbol_key_to_sv(&occurrence.key) {
                        let needs_elab = matches!(
                            sv_key,
                            sv_adapter::SvSymbolKey::Local(
                                _,
                                _,
                                sv_adapter::SvLocalKind::Net | sv_adapter::SvLocalKind::Variable
                            )
                        );
                        if needs_elab {
                            self.ensure_cached_sv_elab_session();
                        }
                        let session = needs_elab
                            .then(|| {
                                self.cached_sv_elab_session
                                    .as_ref()
                                    .and_then(|(_, _, sess)| sess.as_ref())
                            })
                            .flatten();
                        if let Some(sv_decl) = sv_adapter::format_sv_declaration_hover_with_session(
                            &decl_path,
                            &decl_text,
                            decl.range,
                            &sv_key,
                            &self.cached_sv_analysis.modules,
                            session,
                        ) {
                            return Some(HoverDeclaration {
                                line: sv_decl.line,
                                language: decl_language,
                                detail: sv_decl.detail,
                            });
                        }
                    }
                    let line = line_containing_offset(&decl_text, decl.range.start())?;
                    Some(HoverDeclaration {
                        line,
                        language: decl_language,
                        detail: None,
                    })
                }
                _ => {
                    let line = line_containing_offset(&decl_text, decl.range.start())?;
                    Some(HoverDeclaration {
                        line,
                        language: decl_language,
                        detail: None,
                    })
                }
            }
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
    FunctionInfo {
        name: "$cast",
        signature: "$cast(dest_var, source_exp)",
        description: "Performs a dynamic type cast from source_exp to dest_var; returns 1 on success when called as a function.",
        arguments: "dest_var — target variable; source_exp — expression to convert.",
    },
    FunctionInfo {
        name: "$error",
        signature: "$error([format, args...])",
        description: "Reports a run-time error severity message during simulation.",
        arguments: "format — optional format string; args — optional values to format.",
    },
    FunctionInfo {
        name: "$warning",
        signature: "$warning([format, args...])",
        description: "Reports a run-time warning severity message during simulation.",
        arguments: "format — optional format string; args — optional values to format.",
    },
    FunctionInfo {
        name: "$fatal",
        signature: "$fatal([finish_number [, format, args...]])",
        description: "Reports a fatal error and terminates simulation.",
        arguments: "finish_number — optional exit verbosity (0, 1, or 2); format/args — optional message.",
    },
    FunctionInfo {
        name: "$info",
        signature: "$info([format, args...])",
        description: "Reports an informational severity message during simulation.",
        arguments: "format — optional format string; args — optional values to format.",
    },
    FunctionInfo {
        name: "$readmemh",
        signature: "$readmemh(filename, memory [, start_addr [, finish_addr]])",
        description: "Initializes a memory array from a hexadecimal text file.",
        arguments: "filename — path to hex data file; memory — unpacked array; start_addr/finish_addr — optional address bounds.",
    },
    FunctionInfo {
        name: "$readmemb",
        signature: "$readmemb(filename, memory [, start_addr [, finish_addr]])",
        description: "Initializes a memory array from a binary text file.",
        arguments: "filename — path to binary data file; memory — unpacked array; start_addr/finish_addr — optional address bounds.",
    },
    FunctionInfo {
        name: "$fopen",
        signature: "$fopen(filename [, mode])",
        description: "Opens a file for simulation I/O and returns a file descriptor.",
        arguments: "filename — path to open; mode — optional access mode string (e.g. \"r\", \"w\", \"a\").",
    },
    FunctionInfo {
        name: "$fclose",
        signature: "$fclose(fd)",
        description: "Closes a file previously opened with $fopen.",
        arguments: "fd — file descriptor returned by $fopen.",
    },
    FunctionInfo {
        name: "$dumpfile",
        signature: "$dumpfile(filename)",
        description: "Specifies the VCD waveform output file name for simulation value dumps.",
        arguments: "filename — output VCD file path.",
    },
    FunctionInfo {
        name: "$dumpvars",
        signature: "$dumpvars([levels [, list_of_modules_or_variables]])",
        description: "Selects the hierarchy depth and signals recorded to the VCD dump file.",
        arguments: "levels — hierarchy depth (0 dumps all levels); list_of_modules_or_variables — optional scopes/signals.",
    },
    FunctionInfo {
        name: "$random",
        signature: "$random([seed])",
        description: "Returns a 32-bit signed pseudo-random integer.",
        arguments: "seed — optional integer variable updated on each call.",
    },
    FunctionInfo {
        name: "$urandom",
        signature: "$urandom([seed])",
        description: "Returns a 32-bit unsigned pseudo-random integer using the thread RNG.",
        arguments: "seed — optional integer seed.",
    },
    FunctionInfo {
        name: "$urandom_range",
        signature: "$urandom_range(maxval [, minval])",
        description: "Returns an unsigned pseudo-random integer uniformly distributed between minval and maxval inclusive.",
        arguments: "maxval — upper bound; minval — optional lower bound (defaults to 0).",
    },
    FunctionInfo {
        name: "$past",
        signature: "$past(expr [, ticks [, expr2 [, clocking_event]]])",
        description: "Returns the sampled value of expr from a previous clock cycle in assertions.",
        arguments: "expr — sampled expression; ticks — number of cycles back (default 1); expr2 — optional enable; clocking_event — optional clock.",
    },
    FunctionInfo {
        name: "$rose",
        signature: "$rose(expr [, clocking_event])",
        description: "Returns true when the LSB of expr transitions to 1 between the previous and current sample.",
        arguments: "expr — expression to monitor; clocking_event — optional clocking event.",
    },
    FunctionInfo {
        name: "$fell",
        signature: "$fell(expr [, clocking_event])",
        description: "Returns true when the LSB of expr transitions to 0 between the previous and current sample.",
        arguments: "expr — expression to monitor; clocking_event — optional clocking event.",
    },
    FunctionInfo {
        name: "$stable",
        signature: "$stable(expr [, clocking_event])",
        description: "Returns true when the sampled value of expr did not change since the previous clock cycle.",
        arguments: "expr — expression to monitor; clocking_event — optional clocking event.",
    },
    FunctionInfo {
        name: "$ceil",
        signature: "$ceil(x)",
        description: "Returns the smallest integer value (as a real) greater than or equal to x.",
        arguments: "x — real expression.",
    },
    FunctionInfo {
        name: "$floor",
        signature: "$floor(x)",
        description: "Returns the largest integer value (as a real) less than or equal to x.",
        arguments: "x — real expression.",
    },
    FunctionInfo {
        name: "$itor",
        signature: "$itor(int_val)",
        description: "Converts an integer value to a real value.",
        arguments: "int_val — integer expression.",
    },
    FunctionInfo {
        name: "$rtoi",
        signature: "$rtoi(real_val)",
        description: "Converts a real value to an integer by truncating toward zero.",
        arguments: "real_val — real expression.",
    },
    FunctionInfo {
        name: "$sformatf",
        signature: "$sformatf(format, args...)",
        description: "Formats arguments according to a format string and returns the resulting string.",
        arguments: "format — format specification string; args — values substituted into the format.",
    },
    FunctionInfo {
        name: "$value$plusargs",
        signature: "$value$plusargs(user_string, variable)",
        description: "Searches simulator command-line plusargs matching user_string and assigns the parsed value to variable.",
        arguments: "user_string — plusarg prefix with format specifier (e.g. \"SEED=%d\"); variable — destination variable.",
    },
    FunctionInfo {
        name: "$test$plusargs",
        signature: "$test$plusargs(string)",
        description: "Returns non-zero if a simulator command-line plusarg starting with string was supplied.",
        arguments: "string — plusarg prefix to test.",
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

const SYSTEMVERILOG_ATTRIBUTES: &[AttributeInfo] = &[
    AttributeInfo {
        name: "ASYNC_REG",
        signature: "(* ASYNC_REG = \"TRUE\" *)",
        description: "Marks synchronizer flip-flops that receive asynchronous data so place-and-route keeps stages tightly packed and prevents shift-register inference.",
        values: "\"TRUE\" or \"FALSE\" (or 1 / 0).",
        applies_to: "register (`logic` / `reg`) declarations and synchronizer module instances.",
    },
    AttributeInfo {
        name: "alchitry_cdc_max_delay",
        signature: "(* alchitry_cdc_max_delay = \"src -> dst, 5ns\" *)",
        description: "Emits a scoped Vivado `-ref` XDC `set_max_delay -datapath_only` and Synplify SDC `set_max_delay` constraint between two endpoints in the module (omitting the delay defaults to the destination/source clock period).",
        values: "\"src -> dst\" or \"src -> dst, 5ns\" (or \"from=src, to=dst, max=5ns\"; separate multiple entries with `;`).",
        applies_to: "SystemVerilog module declarations.",
    },
    AttributeInfo {
        name: "alchitry_false_path",
        signature: "(* alchitry_false_path = \"src -> dst\" *)",
        description: "Emits a scoped Vivado `-ref` XDC and Synplify SDC `set_false_path` constraint between two endpoints, or a single-endpoint false path when placed bare (`(* alchitry_false_path *)`): paths through/from/to a port, or destination (`-to`) paths arriving at a register or instance.",
        values: "none (flag on port/register/instance) or \"src -> dst\" (on module).",
        applies_to: "SystemVerilog modules, ports, registers, and instances.",
    },
    AttributeInfo {
        name: "keep",
        signature: "(* keep = \"true\" *)",
        description: "Prevents synthesis from optimizing away or merging the annotated net or signal.",
        values: "\"true\" or \"false\".",
        applies_to: "wire, logic, or reg signal declarations.",
    },
    AttributeInfo {
        name: "mark_debug",
        signature: "(* mark_debug = \"true\" *)",
        description: "Preserves a net for Vivado ILA hardware debugging and exposes it for debug core insertion.",
        values: "\"true\" or \"false\".",
        applies_to: "wire, logic, or reg signal declarations.",
    },
    AttributeInfo {
        name: "ram_style",
        signature: "(* ram_style = \"block\" *)",
        description: "Guides synthesis on which FPGA memory primitive to infer for an array.",
        values: "\"block\", \"distributed\", \"registers\", \"ultra\", or \"auto\".",
        applies_to: "memory array declarations.",
    },
    AttributeInfo {
        name: "rom_style",
        signature: "(* rom_style = \"block\" *)",
        description: "Guides synthesis on how to implement a read-only lookup table or ROM.",
        values: "\"block\", \"distributed\", or \"auto\".",
        applies_to: "ROM array declarations or lookup modules.",
    },
    AttributeInfo {
        name: "fsm_encoding",
        signature: "(* fsm_encoding = \"one_hot\" *)",
        description: "Controls the state encoding strategy used by synthesis for a finite state machine.",
        values: "\"one_hot\", \"sequential\", \"johnson\", \"gray\", \"auto\", or \"none\".",
        applies_to: "FSM state register declarations.",
    },
    AttributeInfo {
        name: "full_case",
        signature: "(* full_case *)",
        description: "Indicates to legacy synthesis tools that all reachable case branches are covered (prefer `unique case` or an explicit `default` branch in SystemVerilog).",
        values: "none (flag attribute).",
        applies_to: "`case`, `casez`, and `casex` statements.",
    },
    AttributeInfo {
        name: "parallel_case",
        signature: "(* parallel_case *)",
        description: "Indicates to legacy synthesis tools that case items are mutually exclusive (prefer `unique case` in SystemVerilog).",
        values: "none (flag attribute).",
        applies_to: "`case`, `casez`, and `casex` statements.",
    },
    AttributeInfo {
        name: "DONT_TOUCH",
        signature: "(* DONT_TOUCH = \"TRUE\" *)",
        description: "Prevents synthesis and implementation from optimizing, replicating, or removing a signal, instance, or module.",
        values: "\"TRUE\" or \"FALSE\".",
        applies_to: "signals, module instances, or module declarations.",
    },
    AttributeInfo {
        name: "SHREG_EXTRACT",
        signature: "(* SHREG_EXTRACT = \"NO\" *)",
        description: "Controls whether synthesis packs register chains into SRL shift-register primitives.",
        values: "\"YES\" or \"NO\".",
        applies_to: "register declarations or modules.",
    },
    AttributeInfo {
        name: "astli_allow",
        signature: "(* astli_allow = \"<rule>\" *)",
        description: "Suppresses the named `astli` SystemVerilog lint rule on the annotated declaration, statement, or module.",
        values: "a lint rule code string (e.g. `\"unused-signal\"`, `\"inferred-latch\"`, `\"width-trunc\"`).",
        applies_to: "SystemVerilog modules, declarations, and statements.",
    },
    AttributeInfo {
        name: "astli_fmt_skip",
        signature: "(* astli_fmt_skip *)",
        description: "Instructs the `astli` SystemVerilog formatter to preserve the existing formatting of the annotated construct.",
        values: "none (flag attribute).",
        applies_to: "SystemVerilog modules, declarations, and statements.",
    },
];

fn sv_attribute_info(name: &str) -> Option<AttributeInfo> {
    SYSTEMVERILOG_ATTRIBUTES
        .iter()
        .find(|attr| {
            if attr.name.starts_with("astli_") {
                attr.name == name
            } else {
                attr.name.eq_ignore_ascii_case(name)
            }
        })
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

fn symbol_key_to_sv(key: &SymbolKey) -> Option<sv_adapter::SvSymbolKey> {
    match key {
        SymbolKey::Module(name) => Some(sv_adapter::SvSymbolKey::Module(name.clone())),
        SymbolKey::Package(name) => Some(sv_adapter::SvSymbolKey::Package(name.clone())),
        SymbolKey::Interface(name) => Some(sv_adapter::SvSymbolKey::Interface(name.clone())),
        SymbolKey::Class(file, range) => Some(sv_adapter::SvSymbolKey::Class(*file, *range)),
        SymbolKey::Port(module, port) => {
            Some(sv_adapter::SvSymbolKey::Port(module.clone(), port.clone()))
        }
        SymbolKey::Param(module, param) => Some(sv_adapter::SvSymbolKey::Param(
            module.clone(),
            param.clone(),
        )),
        SymbolKey::SvLocal(file, range, kind) => {
            Some(sv_adapter::SvSymbolKey::Local(*file, *range, *kind))
        }
        SymbolKey::SvField(file, range) => Some(sv_adapter::SvSymbolKey::Field(*file, *range)),
        SymbolKey::SvMacro(file, range) => Some(sv_adapter::SvSymbolKey::Macro(*file, *range)),
        SymbolKey::Include(file) => Some(sv_adapter::SvSymbolKey::Include(*file)),
        SymbolKey::LucidLocal(_, _)
        | SymbolKey::Global(_, _)
        | SymbolKey::GlobalEnumVariant(_, _, _)
        | SymbolKey::LocalStructMember(_, _)
        | SymbolKey::GlobalStructMember(_, _, _) => None,
    }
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
