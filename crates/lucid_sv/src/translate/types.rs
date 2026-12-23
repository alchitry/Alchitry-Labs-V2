use std::collections::{HashMap, HashSet};

use lucid_analysis::value::{StructType, Width};
use lucid_syntax::ast;
use num_bigint::BigInt;

use crate::width::WExpr;

use super::{
    Translator, expr::translate_literal, packed_dimension, resolve_struct_sv_type, spaced,
    strip_dff_suffix,
};

impl<'ctx, 'a> Translator<'ctx, 'a> {
    /// Labs only types localparams whose values are arrays or structs.
    pub(super) fn localparam_type(&self, width: &Width) -> Option<String> {
        let (Width::Array(..) | Width::Struct(_)) = width else {
            return None;
        };
        let mut leaf = width;
        while let Width::Array(_, element) | Width::UnknownArray(element) = leaf {
            leaf = element;
        }
        if let Width::Struct(struct_id) = leaf {
            let base = self
                .ctx
                .struct_layouts
                .get(struct_id)
                .and_then(|structure| {
                    self.state
                        .struct_types
                        .get(&structure.name)
                        .map(|sv_name| sv_name.as_str())
                });
            if let Some(base) = base {
                width_dimensions(width)?;
                return Some(format!(
                    "{} ",
                    self.width_type(width, false, false, Some(base))
                ));
            }
            if let Some(bits) = type_bit_count(width, &self.ctx.struct_layouts) {
                return Some(format!("logic [({bits})-1:0] "));
            }
            return None;
        }
        width_dimensions(width)?;
        Some(format!("{} ", self.width_type(width, false, false, None)))
    }

    fn width_type(
        &self,
        width: &Width,
        signed: bool,
        net: bool,
        base_type: Option<&str>,
    ) -> String {
        let mut result = if let Some(base_type) = base_type {
            base_type.to_owned()
        } else {
            format!(
                "{}{}",
                if net { "wire" } else { "logic" },
                if signed { " signed" } else { "" }
            )
        };
        if let Some(dims) = width_dimensions(width) {
            result.push_str(&spaced(&dims.concat()));
        }
        result
    }

    pub(super) fn dimension_value(&mut self, expression: &ast::Expr) -> String {
        if let Some(info) = self.expression_info(expression)
            && info.info.constness.is_known()
            && let Some(size) = info.info.value.integer()
        {
            return size.to_string();
        }
        if let Some(width) = self.enum_width(expression) {
            return width.to_string();
        }
        WExpr::from_expr(expression)
            .map(|width| {
                width
                    .to_sv_with_context(&self.state.param_map, self.state.current_global.as_deref())
            })
            .unwrap_or_else(|| self.expression(expression))
    }

    pub(super) fn packed_dimensions(&self, name: &str, width: &Width) -> Vec<String> {
        let root = strip_dff_suffix(name);
        self.state
            .symbolic_dimensions
            .get(root)
            .cloned()
            .unwrap_or_else(|| {
                let mut dimensions = Vec::new();
                let mut current = width;
                loop {
                    match current {
                        Width::Array(length, element) => {
                            dimensions.push(length.to_string());
                            current = element;
                        }
                        Width::UnknownArray(_) | Width::UnknownBits | Width::Unknown => break,
                        Width::Bits(bits) if *bits > 1 => {
                            dimensions.push(bits.to_string());
                            break;
                        }
                        Width::Bits(_) | Width::Struct(_) => break,
                    }
                }
                dimensions
            })
    }

    pub(super) fn packed_leaf_width(&self, width: &Width, dimensions: usize) -> Option<u32> {
        let mut current = width;
        for _ in 0..dimensions {
            current = match current {
                Width::Array(_, element) | Width::UnknownArray(element) => element,
                Width::Bits(_) | Width::UnknownBits | Width::Unknown => return Some(1),
                Width::Struct(_) => return None,
            };
        }
        type_bit_count(current, &self.ctx.struct_layouts)
            .or_else(|| matches!(current, Width::UnknownBits | Width::Unknown).then_some(1))
    }

    pub(super) fn enum_width(&self, expression: &ast::Expr) -> Option<u32> {
        let ast::Expr::Signal(signal) = expression else {
            return None;
        };
        let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
        let name = match names.as_slice() {
            [name] => name.clone(),
            [namespace, name] if self.ctx.global_names.contains(namespace) => {
                format!("{namespace}.{name}")
            }
            _ => return None,
        };
        self.state.enum_widths.get(&name).copied()
    }

    pub(super) fn declaration_type(
        &mut self,
        width: Option<ast::SignalWidth>,
        signed: bool,
    ) -> String {
        let (base, dims) = self.declaration_parts(width, signed);
        format!("{base}{}", spaced(&dims.concat()))
    }

    pub(super) fn declaration_type_named(
        &mut self,
        name: &str,
        width: Option<ast::SignalWidth>,
        signed: bool,
    ) -> String {
        let base = if signed { "logic signed" } else { "logic" };
        let declaration_name = strip_dff_suffix(name);
        if let Some(width) = self
            .state
            .struct_array_widths
            .get(name)
            .or_else(|| self.state.struct_array_widths.get(declaration_name))
            .or_else(|| self.state.struct_array_widths.get(&format!("{name}.d")))
            .or_else(|| self.state.struct_array_widths.get(&format!("{name}.q")))
            .cloned()
        {
            format!("{base} [({width})-1:0]")
        } else if let Some((_, width, _)) =
            self.struct_array_info_for_ast(name, width.clone(), false)
        {
            format!("{base} [({width})-1:0]")
        } else {
            self.declaration_type(width, signed)
        }
    }

    pub(super) fn struct_array_info_for_ast(
        &mut self,
        name: &str,
        syntax_width: Option<ast::SignalWidth>,
        allow_scalar: bool,
    ) -> Option<(Width, String, Vec<String>)> {
        let typed_width = self
            .state
            .types
            .declarations
            .iter()
            .find(|declaration| declaration.name == name)
            .map(|declaration| declaration.width.clone())?;
        let dimensions = syntax_width?
            .array_sizes()
            .filter_map(|dimension| dimension.expr())
            .map(|expression| self.dimension_value(&expression))
            .collect::<Vec<_>>();
        let mut element = &typed_width;
        while let Width::Array(_, next) | Width::UnknownArray(next) = element {
            element = next;
        }
        let is_struct = matches!(element, Width::Struct(_));
        if dimensions.is_empty() && !is_struct && !allow_scalar {
            return None;
        }
        let leaf_width = if is_struct {
            type_bit_count(element, &self.ctx.struct_layouts)?
        } else {
            self.packed_leaf_width(&typed_width, dimensions.len())?
        };
        let total_width = type_bit_count(&typed_width, &self.ctx.struct_layouts)
            .map(|width| width.to_string())
            .unwrap_or_else(|| product_width(&dimensions, leaf_width));
        Some((typed_width, total_width, dimensions))
    }

    pub(super) fn struct_array_size(&self, name: &str, width: &Width) -> Option<String> {
        let dimensions = self.packed_dimensions(name, width);
        let mut element = width;
        while let Width::Array(_, next) | Width::UnknownArray(next) = element {
            element = next;
        }
        let is_struct = matches!(element, Width::Struct(_));
        if dimensions.is_empty() && !is_struct {
            return None;
        }
        if dimensions.len() <= 1 && !is_struct {
            return None;
        }
        let leaf_width = if is_struct {
            type_bit_count(element, &self.ctx.struct_layouts)?
        } else {
            self.packed_leaf_width(width, dimensions.len())?
        };
        type_bit_count(width, &self.ctx.struct_layouts)
            .map(|width| width.to_string())
            .or_else(|| Some(product_width(&dimensions, leaf_width)))
    }

    /// The element type and packed dimensions (outermost first) of a declaration.
    pub(super) fn declaration_parts(
        &mut self,
        width: Option<ast::SignalWidth>,
        signed: bool,
    ) -> (String, Vec<String>) {
        let logic = format!("logic{}", if signed { " signed" } else { "" });
        let Some(width) = width else {
            return (logic, Vec::new());
        };
        let base_type = width
            .struct_type()
            .and_then(|struct_type| {
                resolve_struct_sv_type(
                    &struct_type,
                    &self.ctx.global_names,
                    &self.state.struct_types,
                    self.state.current_global.as_deref(),
                )
            })
            .unwrap_or(logic);
        let dims = width
            .array_sizes()
            .filter_map(|dimension| dimension.expr())
            .map(|expression| packed_dimension(&self.dimension_value(&expression)))
            .collect();
        (base_type, dims)
    }
}

pub(super) fn width_dimension_size(width: &Width, dimension: usize) -> Option<u32> {
    if dimension == 0 {
        return None;
    }
    match (width, dimension) {
        (Width::Bits(bits), 1) => Some(*bits),
        (Width::Array(length, _), 1) => Some(*length),
        (Width::Array(_, element), dimension) => width_dimension_size(element, dimension - 1),
        _ => None,
    }
}

pub(super) fn type_bit_count(width: &Width, structs: &HashMap<u32, StructType>) -> Option<u32> {
    fn count(
        width: &Width,
        structs: &HashMap<u32, StructType>,
        visiting: &mut HashSet<u32>,
    ) -> Option<u32> {
        match width {
            Width::Bits(bits) => Some(*bits),
            Width::Array(length, element) => {
                count(element, structs, visiting)?.checked_mul(*length)
            }
            Width::Struct(id) => {
                if !visiting.insert(*id) {
                    return None;
                }
                let structure = structs.get(id)?;
                let bits = structure.members.iter().try_fold(0u32, |total, member| {
                    total.checked_add(count(&member.width, structs, visiting)?)
                });
                visiting.remove(id);
                bits
            }
            Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => None,
        }
    }

    count(width, structs, &mut HashSet::new())
}

pub(super) fn product_width(dimensions: &[String], leaf_width: u32) -> String {
    let mut factors = dimensions.to_vec();
    if leaf_width != 1 || factors.is_empty() {
        factors.push(leaf_width.to_string());
    }
    factors.join(" * ")
}

pub(super) fn product_expression(factors: &[String]) -> String {
    factors.join(" * ")
}

/// Every Lucid dimension is packed, outermost first, matching Labs' `verilogArrayWidths`.
pub(super) fn width_dimensions(width: &Width) -> Option<Vec<String>> {
    match width {
        Width::Bits(1) | Width::Struct(_) => Some(Vec::new()),
        Width::Bits(bits) => Some(vec![packed_dimension(&bits.to_string())]),
        Width::Array(size, element) => {
            let mut dims = vec![packed_dimension(&size.to_string())];
            dims.extend(width_dimensions(element)?);
            Some(dims)
        }
        Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => None,
    }
}

/// Replaces whole identifiers, used for parameter names inside SystemVerilog width text.
pub(super) fn replace_words(text: &str, replacements: &HashMap<String, String>) -> String {
    let mut output = String::new();
    let mut word = String::new();
    let flush = |word: &mut String, output: &mut String| {
        if !word.is_empty() {
            output.push_str(replacements.get(word.as_str()).unwrap_or(word));
            word.clear();
        }
    };
    for character in text.chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '$' {
            word.push(character);
        } else {
            flush(&mut word, &mut output);
            output.push(character);
        }
    }
    flush(&mut word, &mut output);
    output
}

pub(super) fn symbolic_max(left: &str, right: &str) -> String {
    format!("((({left}) > ({right})) ? ({left}) : ({right}))")
}

/// Formats a SystemVerilog size cast. Widths that are not a plain number or identifier are
/// parenthesized because some tools, such as Synplify, reject casts like `$unsigned(w)'(x)`.
pub(super) fn sized_cast(width: &str, value: &str) -> String {
    if width
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '_')
        || is_parenthesized(width)
    {
        format!("{width}'({value})")
    } else {
        format!("({width})'({value})")
    }
}

/// Returns true when the whole text is enclosed by one matching pair of parentheses.
fn is_parenthesized(text: &str) -> bool {
    if !text.starts_with('(') {
        return false;
    }
    let mut depth = 0usize;
    for (index, character) in text.char_indices() {
        match character {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return index + 1 == text.len();
                }
            }
            _ => {}
        }
    }
    false
}

pub(super) fn minimum_unsigned_width(value: &str) -> String {
    format!("(({value}) == 0 ? 1 : $clog2(({value}) + 1))")
}

pub(super) fn literal_width(text: &str, kind: lucid_syntax::SyntaxKind) -> Option<String> {
    if kind == lucid_syntax::SyntaxKind::INT {
        return BigInt::parse_bytes(text.replace('_', "").as_bytes(), 10)
            .map(|value| value.bits().max(1).to_string());
    }
    translate_literal(text, kind)
        .split_once('\'')
        .map(|(width, _)| width.to_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{is_parenthesized, replace_words, sized_cast};

    #[test]
    fn sized_cast_and_is_parenthesized_handle_split_parentheses() {
        assert!(is_parenthesized("(a + b)"));
        assert!(!is_parenthesized("(a) + (b)"));
        assert!(!is_parenthesized("a + b"));

        assert_eq!(sized_cast("8", "x"), "8'(x)");
        assert_eq!(sized_cast("WIDTH", "x"), "WIDTH'(x)");
        assert_eq!(sized_cast("(a + b)", "x"), "(a + b)'(x)");
        assert_eq!(sized_cast("(a) + (b)", "x"), "((a) + (b))'(x)");
        assert_eq!(sized_cast("$unsigned(w)", "x"), "($unsigned(w))'(x)");
    }

    #[test]
    fn replace_words_respects_identifier_boundaries() {
        let map = HashMap::from([
            ("W".to_owned(), "_MP_u_W".to_owned()),
            ("WIDTH".to_owned(), "_MP_u_WIDTH".to_owned()),
        ]);
        assert_eq!(
            replace_words("W + WIDTH + W_EXTRA + MY_W + $clog2(W)", &map),
            "_MP_u_W + _MP_u_WIDTH + W_EXTRA + MY_W + $clog2(_MP_u_W)"
        );
    }
}
