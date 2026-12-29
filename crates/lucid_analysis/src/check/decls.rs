use std::collections::HashMap;

use alchitry_diagnostics::{Label, Severity};
use lucid_syntax::ast;
use num_bigint::BigInt;
use text_size::TextRange;

use crate::codes;
use crate::names::{is_constant_name, is_lowercase_name, is_type_name};
use crate::value::{BitList, Constness, ExprInfo, StructMember, StructType, Value, Width};

use super::{
    CheckContext, DECLARATION_NAME_CASE, DUPLICATE_BODY_NAME, INVALID_CONSTANT, SignalKind,
    undefined_info,
};

impl CheckContext<'_> {
    pub(crate) fn check_stat(&mut self, stat: ast::Stat) {
        match stat {
            ast::Stat::Const(constant) => self.check_const(constant),
            ast::Stat::Sig(signal) => self.check_sig(signal),
            ast::Stat::Dff(dff) => {
                self.check_dff(dff.clone());
                self.check_dff_instance(dff, &[]);
            }
            ast::Stat::Enum(enum_dec) => self.check_enum(enum_dec),
            ast::Stat::Struct(struct_dec) => self.check_struct(struct_dec),
            ast::Stat::Always(always) => self.check_always_block(always),
            ast::Stat::ModuleInst(instance) => self.check_module_instance(instance, &[]),
            ast::Stat::AssignBlock(block) => self.check_assign_block(block, &[]),
        }
    }

    pub(crate) fn check_const(&mut self, constant: ast::ConstDec) {
        let Some(name) = constant.name() else {
            return;
        };
        let name_text = name.text();
        let range = name.syntax().text_range();
        self.check_declaration_name(&name_text, range, true);
        self.declare(&name_text, range, true);
        self.record_signal(name_text.clone(), SignalKind::Const, range, true);
        let Some(expression) = constant.value() else {
            return;
        };
        let value = self.evaluate(&expression);
        self.record_reads(&expression);
        if value.is_poisoned() {
            return;
        }
        if !value.constness.is_known() {
            let message = if value.width().is_unknown() {
                format!(
                    "Cannot determine the width of constant '{name_text}'. Use '$resize(value, WIDTH)' to specify an explicit bit width."
                )
            } else {
                format!(
                    "Value for constant '{name_text}' must be known at compile time (use literals, parameters, or other constants)."
                )
            };
            self.emit(
                expression.syntax().text_range(),
                Severity::Error,
                INVALID_CONSTANT,
                message,
                Vec::new(),
            );
            self.widths.insert(name_text.clone(), Width::Unknown);
            self.readonly.insert(name_text.clone());
            self.scope.add_local(vec![name_text], ExprInfo::poison());
            return;
        }
        self.widths.insert(name_text.clone(), value.width());
        self.signedness.insert(
            name_text.clone(),
            matches!(&value.value, Value::Bits(bits) if bits.signed),
        );
        self.readonly.insert(name_text.clone());
        self.scope.add_local(vec![name_text], value);
    }

    pub(crate) fn check_sig(&mut self, signal: ast::SigDec) {
        let Some(name) = signal.name() else {
            return;
        };
        let name_text = name.text();
        let range = name.syntax().text_range();
        self.check_declaration_name(&name_text, range, false);
        self.declare(&name_text, range, false);
        self.record_signal(
            name_text.clone(),
            if self.always_depth == 0 {
                SignalKind::Sig
            } else {
                SignalKind::Temporary
            },
            range,
            true,
        );
        let width = self.resolve_width(signal.width());
        if self.always_depth > 0 {
            self.local_sig_widths.insert(
                u32::from(signal.syntax().text_range().start()),
                width.clone(),
            );
        }
        self.signedness
            .insert(name_text.clone(), signal.is_signed());
        if let Some(initializer) = signal.init() {
            let value = self.evaluate(&initializer);
            self.record_reads(&initializer);
            self.check_width_assignment(
                &width,
                &value,
                Some(&initializer),
                initializer.syntax().text_range(),
                "Signal initializer",
            );
            if self.always_depth == 0 {
                let previous_source = self.begin_driver_source();
                self.record_write(&name_text, range);
                self.end_driver_source(previous_source);
            }
        }
        if self.always_depth > 0 {
            self.local_sigs.insert(name_text.clone());
        }
        self.widths.insert(name_text.clone(), width.clone());
        self.scope.add_local(
            vec![name_text],
            undefined_info(width, signal.is_signed(), Constness::Dynamic),
        );
    }

    pub(crate) fn check_dff(&mut self, dff: ast::DffDec) {
        let Some(name) = dff.name() else {
            return;
        };
        let name_text = name.text();
        let range = name.syntax().text_range();
        self.check_declaration_name(&name_text, range, false);
        self.declare(&name_text, range, false);
        self.scope.add_dff(name_text.clone());
        let width = self.resolve_width(dff.width());
        self.signedness.insert(name_text.clone(), dff.is_signed());
        for field in ["d", "q", "clk", "rst", "arst"] {
            let path = vec![name_text.clone(), field.to_owned()];
            let field_width = if matches!(field, "clk" | "rst" | "arst") {
                Width::Bits(1)
            } else {
                width.clone()
            };
            self.widths
                .insert(format!("{name_text}.{field}"), field_width.clone());
            self.signedness
                .insert(format!("{name_text}.{field}"), dff.is_signed());
            self.scope.add_local(
                path,
                undefined_info(field_width, dff.is_signed(), Constness::Dynamic),
            );
            match field {
                "d" => self.record_signal(format!("{name_text}.d"), SignalKind::DffD, range, true),
                "q" => self.record_signal(format!("{name_text}.q"), SignalKind::DffQ, range, true),
                _ => {}
            }
            if field == "q" || matches!(field, "clk" | "rst" | "arst") {
                self.readonly.insert(format!("{name_text}.{field}"));
            }
        }
    }

    pub(crate) fn check_enum(&mut self, enum_dec: ast::EnumDec) {
        let Some(name) = enum_dec.name() else {
            return;
        };
        let enum_name = name.text();
        let range = name.syntax().text_range();
        if !is_type_name(&enum_name) {
            self.emit(
                range,
                Severity::Error,
                DECLARATION_NAME_CASE,
                format!(
                    "Enum name '{enum_name}' must be PascalCase (start with an uppercase letter and contain at least one lowercase letter, e.g. 'State')."
                ),
                Vec::new(),
            );
        }
        self.declare(&enum_name, range, true);
        let variants: Vec<_> = enum_dec.variants().collect();
        let width = enum_width(variants.len());
        let mut seen = HashMap::new();
        for (index, variant) in variants.iter().enumerate() {
            let member = variant.text();
            let member_range = variant.syntax().text_range();
            if member == "WIDTH" {
                self.emit(
                    member_range,
                    Severity::Error,
                    codes::ENUM_WIDTH_RESERVED,
                    "'WIDTH' is a reserved built-in member on enums. Rename this enum member.",
                    Vec::new(),
                );
            }
            self.check_declaration_name(&member, member_range, true);
            if let Some(previous_range) = seen.insert(member.clone(), member_range) {
                self.emit(
                    member_range,
                    Severity::Error,
                    DUPLICATE_BODY_NAME,
                    format!(
                        "Duplicate enum member '{member}' in enum '{enum_name}'. Rename or remove the duplicate."
                    ),
                    vec![Label {
                        file: self.file.id(self.db),
                        range: previous_range,
                        message: "previously declared here".to_owned(),
                    }],
                );
            }
            let value = Value::Bits(BitList::from_bigint(&BigInt::from(index), width, false));
            let info = ExprInfo::new(value, Constness::Constant);
            self.widths
                .insert(format!("{enum_name}.{member}"), info.width());
            self.scope.add_local(vec![enum_name.clone(), member], info);
        }
        let width_value = BigInt::from(width);
        let width_info = ExprInfo::new(
            Value::Bits(BitList::from_bigint(
                &width_value,
                BitList::minimum_bits(&width_value),
                false,
            )),
            Constness::Constant,
        );
        let enum_width = width_info.width();
        self.widths.insert(enum_name.clone(), Width::Bits(width));
        self.scope.add_local(
            vec![enum_name.clone()],
            ExprInfo::undefined(Width::Bits(width), Constness::Constant),
        );
        self.scope
            .add_local(vec![enum_name.clone(), "WIDTH".to_owned()], width_info);
        self.widths.insert(format!("{enum_name}.WIDTH"), enum_width);
    }

    pub(crate) fn check_struct(&mut self, struct_dec: ast::StructDec) {
        let Some(name) = struct_dec.name() else {
            return;
        };
        let struct_name = name.text();
        let range = name.syntax().text_range();
        if !is_lowercase_name(&struct_name) {
            self.emit(
                range,
                Severity::Error,
                DECLARATION_NAME_CASE,
                format!(
                    "Struct name '{struct_name}' must start with a lowercase letter (snake_case)."
                ),
                Vec::new(),
            );
        }
        self.declare(&struct_name, range, true);
        let struct_id = u32::try_from(
            self.scope.globals().structs.len() + self.scope.local_structs().len() + 1,
        )
        .unwrap_or(u32::MAX);
        let mut members = Vec::new();
        let mut seen = HashMap::new();
        for member in struct_dec.members() {
            let Some(name) = member.name() else {
                continue;
            };
            let member_name = name.text();
            let member_range = name.syntax().text_range();
            self.check_declaration_name(&member_name, member_range, false);
            if let Some(previous_range) = seen.insert(member_name.clone(), member_range) {
                self.emit(
                    member_range,
                    Severity::Error,
                    DUPLICATE_BODY_NAME,
                    format!(
                        "Duplicate struct member '{member_name}' in struct '{struct_name}'. Rename or remove the duplicate."
                    ),
                    vec![Label {
                        file: self.file.id(self.db),
                        range: previous_range,
                        message: "previously declared here".to_owned(),
                    }],
                );
            }
            let signed = member.is_signed() || member.float_type().is_some();
            let (width, scalar) = if member.fixed_type().is_some() || member.float_type().is_some()
            {
                self.resolve_numeric_and_width(
                    member.fixed_type(),
                    member.float_type(),
                    member.width(),
                    signed,
                )
            } else {
                let w = self.resolve_width(member.width());
                let scalar = match &w {
                    Width::Bits(bits) => Some(crate::signature::HlsScalarType::Int {
                        width: *bits,
                        signed,
                    }),
                    _ => None,
                };
                (w, scalar)
            };
            members.push(StructMember {
                name: member_name,
                width,
                signed,
                scalar,
            });
        }
        self.scope.add_struct(StructType {
            id: struct_id,
            name: struct_name,
            members,
        });
    }

    pub(crate) fn check_declaration_name(&self, name: &str, range: TextRange, constant: bool) {
        let valid = if constant {
            is_constant_name(name)
        } else {
            is_lowercase_name(name)
        };
        if !valid {
            self.emit(
                range,
                Severity::Error,
                DECLARATION_NAME_CASE,
                if constant {
                    format!(
                        "Constant name '{name}' must be SCREAMING_SNAKE_CASE (uppercase letters, digits, and underscores)."
                    )
                } else {
                    format!("Name '{name}' must start with a lowercase letter (snake_case).")
                },
                Vec::new(),
            );
        }
    }

    pub(crate) fn declare(&mut self, name: &str, range: TextRange, readonly: bool) {
        if let Some(previous) = self
            .declarations
            .insert(name.to_owned(), super::Declaration { range })
        {
            self.emit(
                range,
                Severity::Error,
                DUPLICATE_BODY_NAME,
                format!(
                    "Duplicate declaration '{name}'. Rename or remove one of the declarations."
                ),
                vec![Label {
                    file: self.file.id(self.db),
                    range: previous.range,
                    message: "previously declared here".to_owned(),
                }],
            );
        }
        if readonly {
            self.readonly.insert(name.to_owned());
        }
    }
}

fn enum_width(variants: usize) -> u32 {
    let max_value = variants.saturating_sub(1);
    usize::BITS.saturating_sub(max_value.leading_zeros()).max(1)
}
