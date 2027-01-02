//! SystemVerilog module, parameter, port, and type extraction from `astli` elaboration.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use alchitry_diagnostics::FileId;
use astli::{
    sema::{
        Bit, Design, Dim, Elaboration, ExprId, Hierarchy, Hir, Member, Packed, ParameterValue,
        PortEntry, ScopeKind, Shape, SymbolKind, SymbolRef, Ty, Type, TypeKind, Value,
    },
    text::Origins,
};
use text_size::{TextRange, TextSize};

use crate::{source_location, syntax_util};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvInterfacePort {
    pub name: String,
    pub interface_name: String,
    pub modport: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvModule {
    pub name: String,
    pub file: FileId,
    pub name_range: TextRange,
    pub params: Vec<SvParam>,
    pub ports: Vec<SvPort>,
    pub interface_ports: Vec<SvInterfacePort>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvParam {
    pub name: String,
    pub local: bool,
    pub is_type: bool,
    pub has_default: bool,
    pub default: Option<SvBits>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvBits {
    pub bits: Vec<bool>,
    pub signed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvPort {
    pub name: String,
    pub direction: SvDirection,
    pub signed: bool,
    pub ty: SvType,
    pub dims: Vec<String>,
    pub packed_ranges: Vec<String>,
    pub unpacked_ranges: Vec<String>,
    pub param_dependent: bool,
    pub dims_depend_on_local: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvDirection {
    Input,
    Output,
    InOut,
    Ref,
    Unspecified,
}

/// Exact SystemVerilog `[left:right]` dimension bounds (ascending or descending).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvRange {
    pub left: i64,
    pub right: i64,
}

impl SvRange {
    pub fn len(&self) -> Option<u32> {
        self.left
            .abs_diff(self.right)
            .checked_add(1)
            .and_then(|length| u32::try_from(length).ok())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SvType {
    /// Scalar (`range: None`) or packed bit-vector (`range: Some([left:right])`).
    Bits {
        width: u32,
        range: Option<SvRange>,
    },
    /// Packed or unpacked array dimension preserving its declared `[left:right]` bounds.
    Array {
        size: u32,
        range: SvRange,
        packed: bool,
        element: Box<SvType>,
    },
    /// Packed struct whose members are listed MSB-first (matching SV and Lucid layout).
    Struct {
        name: Option<String>,
        width: u32,
        members: Vec<(String, SvType)>,
    },
    Unknown,
}

impl SvType {
    pub fn bit_count(&self) -> Option<u32> {
        match self {
            Self::Bits { width, .. } | Self::Struct { width, .. } => Some(*width),
            Self::Array { size, element, .. } => size.checked_mul(element.bit_count()?),
            Self::Unknown => None,
        }
    }

    pub fn has_unpacked(&self) -> bool {
        match self {
            Self::Array {
                packed, element, ..
            } => !*packed || element.has_unpacked(),
            Self::Bits { .. } | Self::Struct { .. } | Self::Unknown => false,
        }
    }
}

struct SyntacticPortInfo {
    unpacked_sizes: Option<Vec<String>>,
    packed_sizes: Option<Vec<String>>,
    packed_ranges: Vec<String>,
    unpacked_ranges: Vec<String>,
    packed_complete: bool,
    unpacked_complete: bool,
    param_dependent: bool,
    base_type_dependent: bool,
    dims_depend_on_local: bool,
}

pub(crate) fn extract_modules(
    design: &Design,
    elaboration: &Elaboration,
    origins: &Origins,
    source_files: &[FileId],
    source_by_path: &HashMap<PathBuf, FileId>,
) -> Vec<SvModule> {
    let mut bodies = Vec::new();
    let mut param_has_default = HashMap::new();
    let mut port_hir_symbols = HashMap::new();
    let mut syntactic_ports = HashMap::new();
    for (file, hir) in design.files() {
        for (_, scope) in hir.scopes() {
            if scope.kind != ScopeKind::Definition {
                continue;
            }
            let Some(owner) = scope.owner else {
                continue;
            };
            let symbol_ref = SymbolRef {
                file,
                symbol: owner,
            };
            let SymbolKind::Definition {
                scope: def_scope,
                parameters,
                ports,
                ..
            } = &design.symbol(symbol_ref).kind
            else {
                continue;
            };
            if let Some(body) = elaboration.body(symbol_ref) {
                bodies.push(body);
            }

            let definition_name = design.symbol(symbol_ref).name.text.to_string();
            let module_param_names: HashSet<String> = parameters
                .iter()
                .filter(|&&parameter| {
                    !matches!(
                        &hir[parameter].kind,
                        SymbolKind::Parameter(param) if param.is_local()
                    )
                })
                .map(|&parameter| hir[parameter].name.text.to_string())
                .collect();
            let mut dependent_names = module_param_names.clone();
            let mut localparam_names = HashSet::new();

            // Record syntactic default presence for every parameter (both header and body)
            // and collect localparams/typedefs so transitive parameter dependencies
            // (e.g. `localparam W2 = W * 2; typedef logic [W-1:0] word_t;`) propagate
            // into `port.param_dependent` and `port.dims_depend_on_local`.
            let mut local_deps: Vec<(String, Vec<&str>)> = Vec::new();
            let mut seen_decls = HashSet::new();
            let body_decls = hir[*def_scope].members.iter().filter_map(|member| {
                let Member::Declare(sym_id) = member else {
                    return None;
                };
                Some(*sym_id)
            });
            for sym_id in parameters.iter().copied().chain(body_decls) {
                if !seen_decls.insert(sym_id) {
                    continue;
                }
                match &hir[sym_id].kind {
                    SymbolKind::Parameter(param) => {
                        let name = hir[sym_id].name.text.to_string();
                        param_has_default.insert(
                            (file.index(), definition_name.clone(), name.clone()),
                            param.value.is_some(),
                        );
                        if param.is_local() {
                            localparam_names.insert(name.clone());
                            let mut texts = Vec::new();
                            collect_type_texts(hir, &param.ty, origins, &mut texts);
                            if let Some(expr) = param.value {
                                texts.push(origins.slice(hir[expr].span));
                            }
                            local_deps.push((name, texts));
                        }
                    }
                    SymbolKind::Typedef(ty) => {
                        let name = hir[sym_id].name.text.to_string();
                        let mut texts = Vec::new();
                        collect_type_texts(hir, ty, origins, &mut texts);
                        local_deps.push((name, texts));
                    }
                    _ => {}
                }
            }
            loop {
                let mut changed = false;
                for (name, texts) in &local_deps {
                    if dependent_names.contains(name) {
                        continue;
                    }
                    if texts.iter().any(|text| {
                        syntax_util::contains_any_unqualified_identifier(text, &dependent_names)
                    }) {
                        dependent_names.insert(name.clone());
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }

            let mut local_or_derived_names = localparam_names;
            for name in &dependent_names {
                if !module_param_names.contains(name) {
                    local_or_derived_names.insert(name.clone());
                }
            }

            for &port_id in ports {
                let SymbolKind::Port(port) = &hir[port_id].kind else {
                    continue;
                };
                let key = (
                    file.index(),
                    definition_name.clone(),
                    hir[port_id].name.text.to_string(),
                );
                port_hir_symbols.insert(
                    key.clone(),
                    SymbolRef {
                        file,
                        symbol: port_id,
                    },
                );
                let (unpacked_sizes, packed_sizes) =
                    sv_port_dimension_parts(hir, &port.ty, origins);
                let (packed_ranges, unpacked_ranges, packed_complete, unpacked_complete) =
                    sv_port_ranges(hir, &port.ty, origins);
                let param_dependent =
                    port_type_is_parameter_dependent(hir, &port.ty, origins, &dependent_names);
                let base_type_dependent =
                    port_base_type_is_parameter_dependent(hir, &port.ty, origins, &dependent_names);
                let dims_depend_on_local = param_dependent
                    && (base_type_dependent
                        || port_dims_use_any_identifier(
                            hir,
                            &port.ty,
                            origins,
                            &local_or_derived_names,
                        )
                        || unpacked_sizes.is_none()
                        || packed_sizes.is_none()
                        || !packed_complete
                        || !unpacked_complete);
                syntactic_ports.insert(
                    key,
                    SyntacticPortInfo {
                        unpacked_sizes,
                        packed_sizes,
                        packed_ranges,
                        unpacked_ranges,
                        packed_complete,
                        unpacked_complete,
                        param_dependent,
                        base_type_dependent,
                        dims_depend_on_local,
                    },
                );
            }
        }
    }

    let hierarchy = Hierarchy::new(elaboration, &bodies);
    hierarchy
        .bodies
        .into_iter()
        .filter_map(|body| {
            let definition = body.definition?;
            if definition.keyword != "module" {
                return None;
            }
            let (ast_file, name_span) = definition.at;
            let source_file = *source_files.get(ast_file.index())?;
            let (name_file, name_range) =
                source_location(name_span, origins, source_by_path, source_file);
            let name_range = if name_file == source_file {
                name_range
            } else {
                TextRange::empty(TextSize::from(0))
            };
            let params =
                definition
                    .parameters
                    .into_iter()
                    .map(|parameter| {
                        let is_type = matches!(parameter.value, ParameterValue::Type(_));
                        let pkey = (
                            ast_file.index(),
                            definition.name.to_string(),
                            parameter.name.to_string(),
                        );
                        let default = match &parameter.value {
                            ParameterValue::Value { value, .. } => sv_bits(value),
                            ParameterValue::Type(_) => None,
                        };
                        let has_default = param_has_default.get(&pkey).copied().unwrap_or(
                            match &parameter.value {
                                ParameterValue::Value { value, .. } => {
                                    parameter.default && !matches!(value, Value::Unknown)
                                }
                                ParameterValue::Type(ty) => !matches!(ty, Ty::Unknown),
                            },
                        );
                        SvParam {
                            name: parameter.name.into(),
                            local: parameter.local,
                            is_type,
                            has_default,
                            default,
                        }
                    })
                    .collect();
            let mut ports = Vec::new();
            let mut interface_ports = Vec::new();
            for port in definition.ports {
                match port {
                    PortEntry::Interface {
                        name,
                        ty: (_, span),
                    } => {
                        let key = (
                            ast_file.index(),
                            definition.name.to_string(),
                            name.to_string(),
                        );
                        let (interface_name, modport) = port_hir_symbols
                            .get(&key)
                            .and_then(|&sym| {
                                let hir = &design[sym.file];
                                let SymbolKind::Port(hir_port) = &hir[sym.symbol].kind else {
                                    return None;
                                };
                                extract_interface_port_type(hir, &hir_port.ty, origins)
                            })
                            .unwrap_or_else(|| parse_interface_port_type(origins.slice(span)));
                        interface_ports.push(SvInterfacePort {
                            name: name.into(),
                            interface_name,
                            modport,
                        });
                    }
                    PortEntry::Data {
                        name,
                        direction,
                        ty,
                    } => {
                        let key = (
                            ast_file.index(),
                            definition.name.to_string(),
                            name.to_string(),
                        );
                        let info = syntactic_ports.get(&key);
                        let param_dependent = info.is_some_and(|info| info.param_dependent);
                        let base_type_dependent = info.is_some_and(|info| info.base_type_dependent);
                        let dims_depend_on_local =
                            info.is_some_and(|info| info.dims_depend_on_local);
                        let (elab_packed, elab_unpacked) = elaborated_ty_ranges(&ty);
                        let (elab_packed_sizes, elab_unpacked_sizes) = elaborated_ty_dim_sizes(&ty);
                        let (packed_ranges, unpacked_ranges) = if !param_dependent
                            && (!elab_packed.is_empty() || !elab_unpacked.is_empty())
                        {
                            (elab_packed, elab_unpacked)
                        } else {
                            let (mut packed, mut unpacked, packed_complete, unpacked_complete) =
                                info.map_or((Vec::new(), Vec::new(), true, true), |info| {
                                    (
                                        info.packed_ranges.clone(),
                                        info.unpacked_ranges.clone(),
                                        info.packed_complete,
                                        info.unpacked_complete,
                                    )
                                });
                            if packed_complete && packed.len() < elab_packed.len() {
                                packed.extend_from_slice(&elab_packed[packed.len()..]);
                            }
                            if unpacked_complete && unpacked.len() < elab_unpacked.len() {
                                unpacked.extend_from_slice(&elab_unpacked[unpacked.len()..]);
                            }
                            (packed, unpacked)
                        };
                        let dims = match info.and_then(|info| {
                            Some((info.unpacked_sizes.clone()?, info.packed_sizes.clone()?))
                        }) {
                            Some((mut unpacked_sizes, mut packed_sizes)) => {
                                if !base_type_dependent {
                                    if unpacked_sizes.len() < elab_unpacked_sizes.len() {
                                        unpacked_sizes.extend_from_slice(
                                            &elab_unpacked_sizes[unpacked_sizes.len()..],
                                        );
                                    }
                                    if packed_sizes.len() < elab_packed_sizes.len() {
                                        packed_sizes.extend_from_slice(
                                            &elab_packed_sizes[packed_sizes.len()..],
                                        );
                                    }
                                }
                                unpacked_sizes.extend(packed_sizes);
                                unpacked_sizes
                            }
                            None => Vec::new(),
                        };
                        ports.push(SvPort {
                            param_dependent,
                            dims_depend_on_local,
                            name: name.into(),
                            direction: sv_direction(direction),
                            signed: ty_is_signed(&ty),
                            ty: sv_type(&ty),
                            dims,
                            packed_ranges,
                            unpacked_ranges,
                        });
                    }
                }
            }
            Some(SvModule {
                name: definition.name.into(),
                file: source_file,
                name_range,
                params,
                ports,
                interface_ports,
            })
        })
        .collect()
}

pub(crate) fn sv_direction(direction: Option<&str>) -> SvDirection {
    match direction {
        Some("input") => SvDirection::Input,
        Some("output") => SvDirection::Output,
        Some("inout") => SvDirection::InOut,
        Some("ref") => SvDirection::Ref,
        _ => SvDirection::Unspecified,
    }
}

pub(crate) fn extract_interface_port_type(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
) -> Option<(String, Option<String>)> {
    let TypeKind::Named(named) = ty.kind else {
        return None;
    };
    match &hir[named].kind {
        astli::sema::ExprKind::Member { base, name } => Some((
            origins.slice(hir[*base].span).trim().to_owned(),
            Some(name.text.to_string()),
        )),
        _ => Some(parse_interface_port_type(origins.slice(hir[named].span))),
    }
}

pub(crate) fn parse_interface_port_type(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if let Some((iface, modport)) = trimmed.split_once('.') {
        let iface = iface.trim();
        let modport = modport.trim();
        (
            iface.to_owned(),
            (!modport.is_empty()).then(|| modport.to_owned()),
        )
    } else {
        (trimmed.to_owned(), None)
    }
}

fn sv_dim_size_expr(hir: &Hir, dimension: &Dim, origins: &Origins) -> Option<String> {
    match dimension {
        Dim::Range(msb, lsb) => {
            let msb = origins.slice(hir[*msb].span);
            let lsb = origins.slice(hir[*lsb].span);
            Some(format!(
                "(({msb}) >= ({lsb}) ? ({msb}) - ({lsb}) + 1 : ({lsb}) - ({msb}) + 1)"
            ))
        }
        Dim::Single(size) => {
            let text = origins.slice(hir[*size].span).trim();
            (!text.is_empty() && text != "$").then(|| format!("({text})"))
        }
        Dim::Empty | Dim::Wildcard => None,
    }
}

fn sv_port_dimension_parts(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
) -> (Option<Vec<String>>, Option<Vec<String>>) {
    let packed = ty.packed.min(ty.dims.len());
    let unpacked_sizes = ty.dims[packed..]
        .iter()
        .map(|dimension| sv_dim_size_expr(hir, dimension, origins))
        .collect();
    let packed_sizes = ty.dims[..packed]
        .iter()
        .map(|dimension| sv_dim_size_expr(hir, dimension, origins))
        .collect();
    (unpacked_sizes, packed_sizes)
}

fn sv_port_ranges(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
) -> (Vec<String>, Vec<String>, bool, bool) {
    let format_dim = |dimension: &Dim| -> Option<String> {
        match dimension {
            Dim::Range(msb, lsb) => {
                let msb = origins.slice(origins.reported_at(hir[*msb].span)).trim();
                let lsb = origins.slice(origins.reported_at(hir[*lsb].span)).trim();
                (!msb.is_empty() && !lsb.is_empty()).then(|| format!("[{msb}:{lsb}]"))
            }
            Dim::Single(size) => {
                let text = origins.slice(origins.reported_at(hir[*size].span)).trim();
                (!text.is_empty() && text != "$").then(|| format!("[{text}]"))
            }
            Dim::Empty | Dim::Wildcard => None,
        }
    };
    let packed = ty.packed.min(ty.dims.len());
    let packed_slice = &ty.dims[..packed];
    let unpacked_slice = &ty.dims[packed..];
    let packed_ranges: Vec<String> = packed_slice.iter().filter_map(format_dim).collect();
    let unpacked_ranges: Vec<String> = unpacked_slice.iter().filter_map(format_dim).collect();
    let packed_complete = packed_ranges.len() == packed_slice.len();
    let unpacked_complete = unpacked_ranges.len() == unpacked_slice.len();
    (
        packed_ranges,
        unpacked_ranges,
        packed_complete,
        unpacked_complete,
    )
}

pub(crate) fn elaborated_ty_ranges(ty: &Ty) -> (Vec<String>, Vec<String>) {
    let mut unpacked = Vec::new();
    let mut current = ty;
    while let Ty::Array(array) = current {
        unpacked.push(format!("[{}:{}]", array.left, array.right));
        current = &array.element;
    }
    let mut packed = Vec::new();
    if let Ty::Packed(p) = current {
        collect_packed_ranges(p, &mut packed);
    }
    (packed, unpacked)
}

fn elaborated_ty_dim_sizes(ty: &Ty) -> (Vec<String>, Vec<String>) {
    let mut unpacked = Vec::new();
    let mut current = ty;
    while let Ty::Array(array) = current {
        if let Some(len) = (SvRange {
            left: array.left,
            right: array.right,
        })
        .len()
        {
            unpacked.push(len.to_string());
        }
        current = &array.element;
    }
    let mut packed = Vec::new();
    if let Ty::Packed(p) = current {
        collect_packed_dim_sizes(p, &mut packed);
    }
    (packed, unpacked)
}

fn collect_packed_dim_sizes(packed: &Packed, out: &mut Vec<String>) {
    match &packed.shape {
        Shape::Scalar => {}
        Shape::Vector { .. } => {
            if packed.width > 0 {
                out.push(packed.width.to_string());
            }
        }
        Shape::Array {
            left,
            right,
            element,
        } => {
            if let Some(len) = (SvRange {
                left: *left,
                right: *right,
            })
            .len()
            {
                out.push(len.to_string());
            }
            collect_packed_dim_sizes(element, out);
        }
        Shape::Struct(_) | Shape::Enum(_) => {
            if packed.width > 1 {
                out.push(packed.width.to_string());
            }
        }
    }
}

fn collect_packed_ranges(packed: &Packed, out: &mut Vec<String>) {
    match &packed.shape {
        Shape::Scalar => {}
        Shape::Vector { left, right } => {
            out.push(format!("[{left}:{right}]"));
        }
        Shape::Array {
            left,
            right,
            element,
        } => {
            out.push(format!("[{left}:{right}]"));
            collect_packed_ranges(element, out);
        }
        Shape::Struct(_) | Shape::Enum(_) => {
            if packed.width > 1 {
                out.push(format!("[{}:0]", packed.width - 1));
            }
        }
    }
}

fn collect_base_type_texts<'a>(hir: &Hir, ty: &Type, origins: &'a Origins, out: &mut Vec<&'a str>) {
    match &ty.kind {
        TypeKind::Named(expr) | TypeKind::TypeOf(expr) => {
            out.push(origins.slice(hir[*expr].span));
        }
        TypeKind::Struct { fields, .. } => {
            for field in fields {
                collect_type_texts(hir, &field.ty, origins, out);
            }
        }
        TypeKind::Enum(enum_id) => {
            collect_type_texts(hir, &hir[*enum_id].base, origins, out);
        }
        TypeKind::Implicit { .. }
        | TypeKind::Builtin { .. }
        | TypeKind::Matched { .. }
        | TypeKind::Opaque(_) => {}
    }
}

fn collect_type_texts<'a>(hir: &Hir, ty: &Type, origins: &'a Origins, out: &mut Vec<&'a str>) {
    for dimension in &ty.dims {
        for expression in dimension_expressions(dimension) {
            out.push(origins.slice(hir[expression].span));
        }
    }
    collect_base_type_texts(hir, ty, origins, out);
}

fn port_base_type_is_parameter_dependent(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
    dependent_names: &HashSet<String>,
) -> bool {
    if dependent_names.is_empty() {
        return false;
    }
    let mut texts = Vec::new();
    collect_base_type_texts(hir, ty, origins, &mut texts);
    texts
        .into_iter()
        .any(|text| syntax_util::contains_any_unqualified_identifier(text, dependent_names))
}

fn port_dims_use_any_identifier(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
    names: &HashSet<String>,
) -> bool {
    if names.is_empty() {
        return false;
    }
    ty.dims.iter().any(|dimension| {
        dimension_expressions(dimension).into_iter().any(|expr| {
            let text = origins.slice(hir[expr].span);
            syntax_util::contains_any_unqualified_identifier(text, names)
        })
    })
}

fn port_type_is_parameter_dependent(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
    dependent_names: &HashSet<String>,
) -> bool {
    if dependent_names.is_empty() {
        return false;
    }
    let mut texts = Vec::new();
    collect_type_texts(hir, ty, origins, &mut texts);
    texts
        .into_iter()
        .any(|text| syntax_util::contains_any_unqualified_identifier(text, dependent_names))
}

fn dimension_expressions(dimension: &Dim) -> Vec<ExprId> {
    match dimension {
        Dim::Range(left, right) => vec![*left, *right],
        Dim::Single(index) => vec![*index],
        Dim::Empty | Dim::Wildcard => Vec::new(),
    }
}

pub(crate) fn sv_type(ty: &Ty) -> SvType {
    match ty {
        Ty::Packed(packed) => packed_sv_type(packed),
        Ty::Array(array) => {
            let range = SvRange {
                left: array.left,
                right: array.right,
            };
            let Some(size) = range.len() else {
                return SvType::Unknown;
            };
            SvType::Array {
                size,
                range,
                packed: false,
                element: Box::new(sv_type(&array.element)),
            }
        }
        _ => SvType::Unknown,
    }
}

fn packed_sv_type(packed: &Packed) -> SvType {
    match &packed.shape {
        Shape::Scalar => SvType::Bits {
            width: packed.width,
            range: None,
        },
        Shape::Vector { left, right } => SvType::Bits {
            width: packed.width,
            range: Some(SvRange {
                left: *left,
                right: *right,
            }),
        },
        Shape::Array {
            left,
            right,
            element,
        } => {
            let range = SvRange {
                left: *left,
                right: *right,
            };
            let Some(size) = range.len() else {
                return SvType::Unknown;
            };
            SvType::Array {
                size,
                range,
                packed: true,
                element: Box::new(packed_sv_type(element)),
            }
        }
        Shape::Struct(struct_ty) if !struct_ty.union && !struct_ty.members.is_empty() => {
            SvType::Struct {
                name: struct_ty.name.as_deref().map(str::to_owned),
                width: packed.width,
                members: struct_ty
                    .members
                    .iter()
                    .map(|member| (member.name.to_string(), sv_type(&member.ty)))
                    .collect(),
            }
        }
        Shape::Enum(enum_ty) => packed_sv_type(&enum_ty.base),
        Shape::Struct(_) => SvType::Bits {
            width: packed.width,
            range: (packed.width > 1).then(|| SvRange {
                left: i64::from(packed.width) - 1,
                right: 0,
            }),
        },
    }
}

pub(crate) fn ty_is_signed(ty: &Ty) -> bool {
    match ty {
        Ty::Packed(packed) => packed.signed,
        Ty::Array(array) => ty_is_signed(&array.element),
        _ => false,
    }
}

pub(crate) fn sv_bits(value: &Value) -> Option<SvBits> {
    let value = value.bits()?;
    if value.has_unknown() {
        return None;
    }
    Some(SvBits {
        bits: (0..value.width())
            .map(|index| value.bit(index) == Bit::One)
            .collect(),
        signed: value.is_signed(),
    })
}
