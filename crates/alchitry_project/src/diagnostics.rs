use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use alchitry_boards::Board;
use alchitry_constraints::{
    ConstraintFile, ConstraintSet, NativePortType, PortDirection, PortType, TopPort, TopPorts,
    check_acf, check_coverage, not_checked_diagnostic, unsupported_format_diagnostic,
};
use alchitry_diagnostics::{Diagnostic, FileId, sort_and_dedup};
use lucid_analysis::value::{StructType, Width};
use lucid_analysis::{
    Direction, ModuleRef, TopInterface, project_diagnostics, project_index, top_interface,
};
use sv_adapter::{SvDirection, SvType};
use text_size::{TextRange, TextSize};

use crate::{FileRole, Language, Workspace};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConstraintCacheKey {
    files: Vec<(FileId, Language, FileRole, String)>,
    board: Option<Board>,
    top: Option<String>,
    top_interface: Option<TopInterface>,
    top_ports: Option<TopPorts>,
    mig_present: bool,
}

#[derive(Clone)]
pub(crate) struct ConstraintCache {
    key: ConstraintCacheKey,
    pub(crate) set: ConstraintSet,
    diagnostics: Vec<Diagnostic>,
}

impl Workspace {
    pub fn diagnostics(&mut self) -> Vec<Diagnostic> {
        self.refresh_sv_analysis();

        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);
        let lucid_diagnostics = project_diagnostics(&self.db, self.project);
        let mut diagnostics = lucid_diagnostics;
        diagnostics.extend(
            self.sv
                .analysis
                .diagnostics
                .iter()
                .filter(|diagnostic| {
                    !self
                        .file(diagnostic.file)
                        .is_some_and(|file| file.role == FileRole::Primitive)
                })
                .cloned(),
        );
        diagnostics.extend(self.project_load_diagnostics.iter().cloned());
        diagnostics.extend(self.ip_core_part_diagnostics());
        diagnostics.extend(self.constraint_diagnostics());
        diagnostics.extend(self.python_diagnostics());
        sort_and_dedup(&mut diagnostics, |file| {
            self.file(file)
                .map(|file| file.path.as_path())
                .unwrap_or_else(|| Path::new(""))
        });
        diagnostics
    }

    pub fn constraint_set(&mut self) -> ConstraintSet {
        let _ = self.diagnostics();
        self.constraint_cache
            .as_ref()
            .map(|cache| cache.set.clone())
            .unwrap_or_default()
    }

    fn constraint_diagnostics(&mut self) -> Vec<Diagnostic> {
        let constraint_files = self
            .files
            .values()
            .filter(|file| matches!(file.language, Language::Acf | Language::NativeConstraint(_)))
            .collect::<Vec<_>>();
        if constraint_files.is_empty() {
            self.constraint_cache = None;
            return Vec::new();
        }

        let top_name = self.project.top(&self.db).clone();
        let interface = top_name
            .as_ref()
            .and_then(|_| top_interface(&self.db, self.project));
        let top_ports = interface
            .as_ref()
            .map(|interface| self.constraint_top_ports(interface));
        let index = project_index(&self.db, self.project);
        let mig_present = index
            .modules
            .iter()
            .any(|(name, _)| name == "mig_7series_0")
            || self
                .project_info
                .as_ref()
                .is_some_and(|info| info.ip_cores.iter().any(|ip| ip.name == "mig_7series_0"));
        let key = ConstraintCacheKey {
            files: constraint_files
                .iter()
                .map(|file| (file.id, file.language, file.role, file.text.clone()))
                .collect(),
            board: self.board,
            top: top_name,
            top_interface: interface,
            top_ports: top_ports.clone(),
            mig_present,
        };
        if let Some(cache) = &self.constraint_cache
            && cache.key == key
        {
            return cache.diagnostics.clone();
        }

        let acf_files = constraint_files
            .iter()
            .filter(|file| file.language == Language::Acf)
            .map(|file| ConstraintFile {
                file: file.id,
                path: file.path.clone(),
                text: file.text.clone(),
                library: file.role == FileRole::Library,
            })
            .collect::<Vec<_>>();
        let (set, mut diagnostics) = check_acf(&acf_files, self.board, top_ports.as_ref());
        let mut has_native_pin_constraints = false;
        for file in &constraint_files {
            if let Language::NativeConstraint(format) = file.language {
                if let Some(board) = self.board
                    && !format.supports_family(board.family())
                {
                    diagnostics.push(unsupported_format_diagnostic(
                        file.id,
                        TextRange::empty(TextSize::from(0)),
                        format,
                        board,
                    ));
                } else {
                    if format.supports_pin_constraints() {
                        has_native_pin_constraints = true;
                    }
                    diagnostics.push(not_checked_diagnostic(
                        file.id,
                        TextRange::empty(TextSize::from(0)),
                        format,
                    ));
                }
            }
        }
        if !has_native_pin_constraints && let Some(top_ports) = &top_ports {
            diagnostics.extend(check_coverage(&set, top_ports, mig_present));
        }
        self.constraint_cache = Some(ConstraintCache {
            key,
            set,
            diagnostics: diagnostics.clone(),
        });
        diagnostics
    }

    pub(crate) fn constraint_top_ports(&self, interface: &TopInterface) -> TopPorts {
        let mut ranges = interface
            .port_ranges
            .iter()
            .map(|(name, file, range)| (name.clone(), (*file, *range)))
            .collect::<HashMap<_, _>>();
        for occurrence in &self.sv.analysis.occurrences {
            if !occurrence.decl {
                continue;
            }
            if let sv_adapter::SvSymbolKey::Port(module, port) = &occurrence.key
                && module == &interface.interface.name
            {
                ranges.insert(port.clone(), (occurrence.file, occurrence.range));
            }
        }
        let fallback_file = self
            .project_info
            .as_ref()
            .and_then(|info| info.top_file)
            .unwrap_or(FileId(0));

        // When the top module is native SystemVerilog, build `TopPorts` directly
        // from its concrete default-parameter elaborated `SvModule` so parameter-dependent
        // ports, multi-dim/unpacked arrays, non-zero/ascending bounds, and packed structs
        // retain exact geometry instead of erasing to `PortType::Unknown`.
        let index = project_index(&self.db, self.project);
        if matches!(
            index.module(&interface.interface.name),
            Some(ModuleRef::External(_))
        ) && let Some(sv_module) = self
            .sv
            .analysis
            .modules
            .iter()
            .find(|module| module.name == interface.interface.name)
        {
            let mut ports: Vec<TopPort> = sv_module
                .ports
                .iter()
                .map(|port| {
                    let (file, range) = ranges
                        .get(&port.name)
                        .copied()
                        .unwrap_or((sv_module.file, sv_module.name_range));
                    let native = sv_type_to_native_port_type(&port.ty);
                    let width = native.to_port_type();
                    TopPort {
                        name: port.name.clone(),
                        direction: match port.direction {
                            SvDirection::Input => PortDirection::Input,
                            SvDirection::Output => PortDirection::Output,
                            SvDirection::InOut | SvDirection::Ref | SvDirection::Unspecified => {
                                PortDirection::InOut
                            }
                        },
                        width,
                        sv_shape: Some(native),
                        file,
                        range,
                    }
                })
                .collect();
            for iface in &sv_module.interface_ports {
                let (file, range) = ranges
                    .get(&iface.name)
                    .copied()
                    .unwrap_or((sv_module.file, sv_module.name_range));
                ports.push(TopPort {
                    name: iface.name.clone(),
                    direction: PortDirection::InOut,
                    width: PortType::Unknown,
                    sv_shape: Some(NativePortType::Unknown),
                    file,
                    range,
                });
            }
            return TopPorts { ports };
        }

        TopPorts {
            ports: interface
                .interface
                .ports
                .iter()
                .map(|port| {
                    let (file, range) = ranges
                        .get(&port.name)
                        .copied()
                        .unwrap_or((fallback_file, TextRange::empty(TextSize::from(0))));
                    TopPort {
                        name: port.name.clone(),
                        direction: match port.direction {
                            Direction::Input => PortDirection::Input,
                            Direction::Output => PortDirection::Output,
                            Direction::InOut => PortDirection::InOut,
                        },
                        width: constraint_port_type(
                            &port.width,
                            &interface.structs,
                            &mut HashSet::new(),
                        ),
                        sv_shape: None,
                        file,
                        range,
                    }
                })
                .collect(),
        }
    }
}

pub(crate) fn sv_type_to_native_port_type(ty: &SvType) -> NativePortType {
    match ty {
        SvType::Bits { width, range } => NativePortType::Bits {
            width: *width,
            range: range.map(|r| (r.left, r.right)),
        },
        SvType::Array {
            range,
            packed,
            element,
            ..
        } => NativePortType::Array {
            left: range.left,
            right: range.right,
            packed: *packed,
            element: Box::new(sv_type_to_native_port_type(element)),
        },
        SvType::Struct { members, .. } => NativePortType::Struct(
            members
                .iter()
                .map(|(name, member_ty)| (name.clone(), sv_type_to_native_port_type(member_ty)))
                .collect(),
        ),
        SvType::Unknown => NativePortType::Unknown,
    }
}

fn constraint_port_type(
    width: &Width,
    structs: &[StructType],
    visiting: &mut HashSet<u32>,
) -> PortType {
    match width {
        Width::Bits(width) => PortType::Bits(*width),
        Width::Array(size, element) => PortType::Array(
            *size,
            Box::new(constraint_port_type(element, structs, visiting)),
        ),
        Width::Struct(id) => {
            if !visiting.insert(*id) {
                return PortType::Unknown;
            }
            let result = structs
                .iter()
                .find(|struct_type| struct_type.id == *id)
                .map(|struct_type| {
                    PortType::Struct(
                        struct_type
                            .members
                            .iter()
                            .map(|member| {
                                (
                                    member.name.clone(),
                                    constraint_port_type(&member.width, structs, visiting),
                                )
                            })
                            .collect(),
                    )
                })
                .unwrap_or(PortType::Unknown);
            visiting.remove(id);
            result
        }
        Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => PortType::Unknown,
    }
}
