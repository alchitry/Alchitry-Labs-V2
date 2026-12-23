/// Lucid modules keep their names in SystemVerilog, as in Alchitry Labs.
pub(crate) fn module_name(name: &str) -> String {
    legal_name(name.to_owned())
}

/// Module parameters keep their Lucid names.
pub(crate) fn parameter_name(name: &str) -> String {
    legal_name(name.to_owned())
}

/// The parent-side localparam holding an instance's parameter value.
pub(crate) fn instance_parameter_name(instance: &str, name: &str) -> String {
    legal_name(format!("_MP_{instance}_{name}"))
}

pub(crate) fn dff_name(dff: &str, field: &str) -> String {
    legal_name(format!("D_{dff}_{field}"))
}

pub(crate) fn instance_port_name(instance: &str, port: &str) -> String {
    legal_name(format!("M_{instance}_{port}"))
}

pub(crate) fn signal_name(path: &[String]) -> String {
    match path {
        [single] => legal_name(single.clone()),
        [] => "L_missing".to_owned(),
        [base, members @ ..] => {
            let escaped_members = members
                .iter()
                .map(|member| legal_name(member.clone()))
                .collect::<Vec<_>>()
                .join(".");
            format!("{}.{escaped_members}", legal_name(base.clone()))
        }
    }
}

pub(crate) fn legal_name(name: String) -> String {
    if is_reserved(&name) {
        format!("L_{name}")
    } else {
        name
    }
}

/// The IEEE 1800-2017 SystemVerilog keywords, sorted for binary search.
const RESERVED: &[&str] = &[
    "accept_on",
    "alias",
    "always",
    "always_comb",
    "always_ff",
    "always_latch",
    "and",
    "assert",
    "assign",
    "assume",
    "automatic",
    "before",
    "begin",
    "bind",
    "bins",
    "binsof",
    "bit",
    "break",
    "buf",
    "bufif0",
    "bufif1",
    "byte",
    "case",
    "casex",
    "casez",
    "cell",
    "chandle",
    "checker",
    "class",
    "clocking",
    "cmos",
    "config",
    "const",
    "constraint",
    "context",
    "continue",
    "cover",
    "covergroup",
    "coverpoint",
    "cross",
    "deassign",
    "default",
    "defparam",
    "design",
    "disable",
    "dist",
    "do",
    "edge",
    "else",
    "end",
    "endcase",
    "endchecker",
    "endclass",
    "endclocking",
    "endconfig",
    "endfunction",
    "endgenerate",
    "endgroup",
    "endinterface",
    "endmodule",
    "endpackage",
    "endprimitive",
    "endprogram",
    "endproperty",
    "endsequence",
    "endspecify",
    "endtable",
    "endtask",
    "enum",
    "event",
    "eventually",
    "expect",
    "export",
    "extends",
    "extern",
    "final",
    "first_match",
    "for",
    "force",
    "foreach",
    "forever",
    "fork",
    "forkjoin",
    "function",
    "generate",
    "genvar",
    "global",
    "highz0",
    "highz1",
    "if",
    "iff",
    "ifnone",
    "ignore_bins",
    "illegal_bins",
    "implements",
    "implies",
    "import",
    "incdir",
    "include",
    "initial",
    "inout",
    "input",
    "inside",
    "instance",
    "int",
    "integer",
    "interconnect",
    "interface",
    "intersect",
    "join",
    "join_any",
    "join_none",
    "large",
    "let",
    "liblist",
    "library",
    "local",
    "localparam",
    "logic",
    "longint",
    "macromodule",
    "matches",
    "medium",
    "modport",
    "module",
    "nand",
    "negedge",
    "nettype",
    "new",
    "nexttime",
    "nmos",
    "nor",
    "noshowcancelled",
    "not",
    "notif0",
    "notif1",
    "null",
    "or",
    "output",
    "package",
    "packed",
    "parameter",
    "pmos",
    "posedge",
    "primitive",
    "priority",
    "program",
    "property",
    "protected",
    "pull0",
    "pull1",
    "pulldown",
    "pullup",
    "pulsestyle_ondetect",
    "pulsestyle_onevent",
    "pure",
    "rand",
    "randc",
    "randcase",
    "randsequence",
    "rcmos",
    "real",
    "realtime",
    "ref",
    "reg",
    "reject_on",
    "release",
    "repeat",
    "restrict",
    "return",
    "rnmos",
    "rpmos",
    "rtran",
    "rtranif0",
    "rtranif1",
    "s_always",
    "s_eventually",
    "s_nexttime",
    "s_until",
    "s_until_with",
    "scalared",
    "sequence",
    "shortint",
    "shortreal",
    "showcancelled",
    "signed",
    "small",
    "soft",
    "solve",
    "specify",
    "specparam",
    "static",
    "string",
    "strong",
    "strong0",
    "strong1",
    "struct",
    "super",
    "supply0",
    "supply1",
    "sync_accept_on",
    "sync_reject_on",
    "table",
    "tagged",
    "task",
    "this",
    "throughout",
    "time",
    "timeprecision",
    "timeunit",
    "tran",
    "tranif0",
    "tranif1",
    "tri",
    "tri0",
    "tri1",
    "triand",
    "trior",
    "trireg",
    "type",
    "typedef",
    "union",
    "unique",
    "unique0",
    "unsigned",
    "until",
    "until_with",
    "untyped",
    "use",
    "uwire",
    "var",
    "vectored",
    "virtual",
    "void",
    "wait",
    "wait_order",
    "wand",
    "weak",
    "weak0",
    "weak1",
    "while",
    "wildcard",
    "wire",
    "with",
    "within",
    "wor",
    "xnor",
    "xor",
];

fn is_reserved(name: &str) -> bool {
    RESERVED.binary_search(&name).is_ok()
}

#[cfg(test)]
mod tests {
    use super::{
        dff_name, instance_parameter_name, instance_port_name, module_name, parameter_name,
        signal_name,
    };

    #[test]
    fn names_are_deterministic_and_dff_fields_are_distinguished() {
        assert_eq!(module_name("counter"), "counter");
        assert_eq!(module_name("wire"), "L_wire");
        assert_eq!(signal_name(&["cross".to_owned()]), "L_cross");
        assert_eq!(signal_name(&["small".to_owned()]), "L_small");
        assert!(super::RESERVED.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(parameter_name("WIDTH"), "WIDTH");
        assert_eq!(instance_parameter_name("ctr", "WIDTH"), "_MP_ctr_WIDTH");
        assert_eq!(dff_name("count", "q"), "D_count_q");
        assert_eq!(instance_port_name("child", "out"), "M_child_out");
        assert_eq!(
            signal_name(&["packet".to_owned(), "header".to_owned()]),
            "packet.header"
        );
    }

    #[test]
    fn sv_signal_name_escapes_reserved_keywords_and_preserves_plain_names() {
        assert_eq!(crate::sv_signal_name("wire"), "L_wire");
        assert_eq!(crate::sv_signal_name("logic"), "L_logic");
        assert_eq!(crate::sv_signal_name("reg"), "L_reg");
        assert_eq!(crate::sv_signal_name("data_bus"), "data_bus");
        assert_eq!(signal_name(&[]), "L_missing");
    }
}
