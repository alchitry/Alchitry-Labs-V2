use std::collections::BTreeMap;

use calyx_frontend as frontend;
use calyx_utils::CalyxResult;

use crate::TargetFamily;

const COMMON_FUTIL: &str = include_str!("../primitives/common.futil");
const COMMON_SV: &str = include_str!("../primitives/common.sv");
const FLOAT_FUTIL: &str = include_str!("../primitives/float.futil");
const FLOAT_SV: &str = include_str!("../primitives/float.sv");
const ICE40_ARITH_FUTIL: &str = include_str!("../primitives/ice40_arith.futil");
const ICE40_ARITH_SV: &str = include_str!("../primitives/ice40_arith.sv");
const ARTIX7_ARITH_FUTIL: &str = include_str!("../primitives/artix7_arith.futil");
const ARTIX7_ARITH_SV: &str = include_str!("../primitives/artix7_arith.sv");

/// Returns the combined embedded Calyx primitive signature definitions for `target`.
pub fn primitive_library_source(target: TargetFamily) -> String {
    let arith = match target {
        TargetFamily::Ice40 => ICE40_ARITH_FUTIL,
        TargetFamily::Artix7 | TargetFamily::Generic => ARTIX7_ARITH_FUTIL,
    };
    format!("{COMMON_FUTIL}\n{FLOAT_FUTIL}\n{arith}\n")
}

/// Builds a fresh Calyx frontend [`frontend::Workspace`] preloaded in-memory
/// with Calyx's built-in compile primitives plus Alchitry's synthesizable
/// primitive signatures for `target`.
pub(crate) fn workspace_with_primitives(target: TargetFamily) -> CalyxResult<frontend::Workspace> {
    let mut ws = frontend::Workspace::from_compile_lib()?;
    merge_primitive_signatures(&mut ws, COMMON_FUTIL)?;
    merge_primitive_signatures(&mut ws, FLOAT_FUTIL)?;
    let arith = match target {
        TargetFamily::Ice40 => ICE40_ARITH_FUTIL,
        TargetFamily::Artix7 | TargetFamily::Generic => ARTIX7_ARITH_FUTIL,
    };
    merge_primitive_signatures(&mut ws, arith)?;
    Ok(ws)
}

/// Extracts standalone `module <name> ... endmodule` blocks from the embedded
/// SystemVerilog primitive files for `target`.
pub(crate) fn sv_primitive_modules(target: TargetFamily) -> BTreeMap<String, &'static str> {
    let mut map = BTreeMap::new();
    index_sv_modules(COMMON_SV, &mut map);
    index_sv_modules(FLOAT_SV, &mut map);
    let arith = match target {
        TargetFamily::Ice40 => ICE40_ARITH_SV,
        TargetFamily::Artix7 | TargetFamily::Generic => ARTIX7_ARITH_SV,
    };
    index_sv_modules(arith, &mut map);
    map
}

/// Expands `used` with any helper SV modules in `sv_modules` transitively
/// instantiated by modules already in `used` (e.g. `std_f32_add` ->
/// `alchitry_fp_add_calyx` -> `alchitry_fp_add_pipe`).
pub(crate) fn expand_sv_primitive_deps(
    sv_modules: &BTreeMap<String, &'static str>,
    used: &mut std::collections::BTreeSet<String>,
) {
    let mut queue: Vec<String> = used.iter().cloned().collect();
    while let Some(name) = queue.pop() {
        let Some(body) = sv_modules.get(&name) else {
            continue;
        };
        for cand in sv_modules.keys() {
            if cand != &name && !used.contains(cand) && contains_ident(body, cand) {
                used.insert(cand.clone());
                queue.push(cand.clone());
            }
        }
    }
}

fn contains_ident(haystack: &str, ident: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(ident) {
        let idx = start + rel;
        let end = idx + ident.len();
        let before_ok =
            idx == 0 || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_');
        let after_ok =
            end == bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Returns the raw embedded `float.sv` source for unit/fuzz testing.
pub fn float_primitives_sv() -> &'static str {
    FLOAT_SV
}

fn merge_primitive_signatures(ws: &mut frontend::Workspace, source: &str) -> CalyxResult<()> {
    let ns = frontend::NamespaceDef::construct_from_str(source)?;
    debug_assert!(
        ns.imports.is_empty(),
        "embedded Alchitry primitive libraries must not contain imports"
    );
    for (_, prims) in ns.externs {
        for mut prim in prims {
            if prim.body.is_none() {
                prim.body = Some(String::new());
            }
            ws.lib.add_inline_primitive(prim);
        }
    }
    Ok(())
}

fn index_sv_modules(source: &'static str, out: &mut BTreeMap<String, &'static str>) {
    let mut offset = 0;
    while let Some(rel_start) = source[offset..].find("module ") {
        let start = offset + rel_start;
        // Ensure `module ` is at the start of a line.
        if start > 0 && source.as_bytes()[start - 1] != b'\n' {
            offset = start + "module ".len();
            continue;
        }
        let after_kw = &source[start + "module ".len()..];
        let name_end = after_kw
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after_kw.len());
        let name = &after_kw[..name_end];
        let Some(rel_end) = source[start..].find("endmodule") else {
            break;
        };
        let end = start + rel_end + "endmodule".len();
        out.insert(name.to_owned(), &source[start..end]);
        offset = end;
    }
}
