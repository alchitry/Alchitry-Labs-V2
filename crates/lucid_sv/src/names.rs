pub(crate) fn module_name(name: &str) -> String {
    let name = format!("M_{name}");
    legal_name(name)
}

pub(crate) fn parameter_name(module: &str, name: &str) -> String {
    legal_name(format!("_MP_{module}_{name}"))
}

pub(crate) fn signal_name(path: &[String]) -> String {
    let name = match path {
        [dff, field] if matches!(field.as_str(), "d" | "q" | "clk" | "rst" | "arst") => {
            format!("D_{dff}_{field}")
        }
        [instance, port] => format!("M_{instance}_{port}"),
        [single] => single.clone(),
        [] => "L_missing".to_owned(),
        many => many.join("_"),
    };
    legal_name(name)
}

fn legal_name(name: String) -> String {
    if is_reserved(&name) {
        format!("L_{name}")
    } else {
        name
    }
}

fn is_reserved(name: &str) -> bool {
    matches!(
        name,
        "always"
            | "always_comb"
            | "always_ff"
            | "always_latch"
            | "and"
            | "assign"
            | "begin"
            | "case"
            | "default"
            | "else"
            | "end"
            | "endcase"
            | "endfunction"
            | "endmodule"
            | "endpackage"
            | "for"
            | "function"
            | "generate"
            | "if"
            | "inout"
            | "input"
            | "integer"
            | "interface"
            | "logic"
            | "module"
            | "or"
            | "output"
            | "package"
            | "parameter"
            | "reg"
            | "signed"
            | "struct"
            | "typedef"
            | "wire"
    )
}

#[cfg(test)]
mod tests {
    use super::{module_name, parameter_name, signal_name};

    #[test]
    fn names_are_deterministic_and_dff_fields_are_distinguished() {
        assert_eq!(module_name("counter"), "M_counter");
        assert_eq!(parameter_name("counter", "WIDTH"), "_MP_counter_WIDTH");
        assert_eq!(
            signal_name(&["count".to_owned(), "q".to_owned()]),
            "D_count_q"
        );
        assert_eq!(
            signal_name(&["child".to_owned(), "out".to_owned()]),
            "M_child_out"
        );
    }
}
