mod expr;
mod globals;
mod instances;
mod module;
mod stmt;
mod types;

use std::collections::{BTreeMap, HashMap, HashSet};

use alchitry_diagnostics::{Diagnostic, Origin, Severity};
use lucid_analysis::{
    Db, ModuleRef, ModuleTypes, Project, SourceFile, global_scope, module_types, parse_file,
    project_index,
    value::{StructType, Width},
};
use lucid_syntax::ast;
use text_size::TextRange;

use crate::{
    ModuleName, SvFile, TranslateOptions, Translation,
    names::{legal_name, module_name, parameter_name},
};

use self::module::{SequentialDff, instance_port_types, module_signals};

pub(super) const UNSUPPORTED: &str = "T0001";

pub fn translate(db: &dyn Db, project: Project) -> Translation {
    translate_with(db, project, &TranslateOptions::default())
}

pub fn translate_with(db: &dyn Db, project: Project, options: &TranslateOptions) -> Translation {
    let index = project_index(db, project);
    let module_names = index
        .modules
        .iter()
        .filter_map(|(name, module)| match module {
            ModuleRef::Lucid(_) => Some((name.clone(), module_name(name))),
            ModuleRef::External(_) => None,
        })
        .collect::<HashMap<_, _>>();
    let global_names = index
        .globals
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<HashSet<_>>();
    let struct_layouts = index
        .globals
        .first()
        .map(|(_, global)| global_scope(db, project, *global).structs.clone())
        .unwrap_or_default()
        .into_iter()
        .map(|structure| (structure.id, structure))
        .collect::<HashMap<_, _>>();
    let mut result = Translation::default();
    let (global_file, global_struct_types, global_enum_widths, global_diagnostics) =
        globals::translate_globals(db, project, &index.globals, &global_names, *options);
    if let Some(global_file) = global_file {
        result.files.push(global_file);
    }
    result.diagnostics.extend(global_diagnostics);

    let ctx = ProjectContext {
        db,
        project,
        modules: &index.modules,
        module_names,
        global_names,
        struct_layouts,
        global_struct_types,
        global_enum_widths,
        options: *options,
    };

    let extern_files = project.extern_files(db);
    for (name, module_ref) in ctx.modules {
        let ModuleRef::Lucid(module) = module_ref else {
            continue;
        };
        let source = module.file(db);
        // Header-only stubs describe modules implemented elsewhere (IP cores, Verilog).
        if extern_files.contains(&source) {
            continue;
        }
        let Some(ast_module) = find_ast_module(db, source, name) else {
            continue;
        };
        let facts = module_types(db, project, *module);
        let file_id = source.id(db);
        let param_names: HashSet<String> = ast_module
            .param_list()
            .map(|parameters| {
                parameters
                    .params()
                    .filter_map(|parameter| parameter.name().map(|name| name.text()))
                    .collect()
            })
            .unwrap_or_default();
        let param_map = param_names
            .iter()
            .map(|name| (name.clone(), parameter_name(name)))
            .collect();
        let mut struct_types = ctx.global_struct_types.clone();
        let mut enum_widths = ctx.global_enum_widths.clone();
        enum_widths.extend(
            ast_module
                .body()
                .map(|body| {
                    body.stats()
                        .filter_map(|stat| match stat {
                            ast::Stat::Enum(enum_dec) => {
                                let name = enum_dec.name()?.text();
                                Some((name, enum_bit_width(enum_dec.variants().count())))
                            }
                            _ => None,
                        })
                        .collect::<HashMap<_, _>>()
                })
                .unwrap_or_default(),
        );
        struct_types.extend(
            ast_module
                .body()
                .map(|body| body.stats().collect::<Vec<_>>())
                .into_iter()
                .flatten()
                .filter_map(|stat| match stat {
                    ast::Stat::Struct(structure) => {
                        let name = structure.name()?.text();
                        Some((name.clone(), format!("T_{name}")))
                    }
                    _ => None,
                })
                .collect::<HashMap<_, _>>(),
        );
        let instance_types = instance_port_types(
            db,
            &ast_module,
            ctx.modules,
            &struct_types,
            &ctx.global_names,
        );
        let sv_module = ctx
            .module_names
            .get(name)
            .cloned()
            .unwrap_or_else(|| module_name(name));
        let mut state = ModuleState::new(file_id, sv_module, facts);
        state.param_names = param_names;
        state.param_map = param_map;
        state.struct_types = struct_types;
        state.enum_widths = enum_widths;
        state.instance_types = instance_types;
        let mut translator = Translator { ctx: &ctx, state };
        let text = translator.module(&ast_module);
        result.diagnostics.extend(translator.state.diagnostics);
        let sv_name = format!("{}.sv", module_name(name));
        let file_name = source.path(db).display().to_string();
        result.name_map.modules.push(ModuleName {
            lucid_module: name.clone(),
            lucid_file: file_name,
            sv_module: module_name(
                &ast_module
                    .name()
                    .map(|name| name.text())
                    .unwrap_or_default(),
            ),
            sv_file: sv_name.clone(),
            signals: module_signals(facts),
        });
        result.files.push(SvFile {
            name: sv_name,
            text,
        });
    }
    result.files.sort_by(|left, right| {
        let left_globals = left.name == "lucid_globals.sv";
        let right_globals = right.name == "lucid_globals.sv";
        right_globals
            .cmp(&left_globals)
            .then_with(|| left.name.cmp(&right.name))
    });
    result
}

pub(super) struct ProjectContext<'a> {
    pub(super) db: &'a dyn Db,
    pub(super) project: Project,
    pub(super) modules: &'a [(String, ModuleRef<'a>)],
    pub(super) module_names: HashMap<String, String>,
    pub(super) global_names: HashSet<String>,
    pub(super) struct_layouts: HashMap<u32, StructType>,
    pub(super) global_struct_types: HashMap<String, String>,
    pub(super) global_enum_widths: HashMap<String, u32>,
    pub(super) options: TranslateOptions,
}

pub(super) struct ModuleState<'a> {
    pub(super) file_id: alchitry_diagnostics::FileId,
    pub(super) sv_module: String,
    pub(super) types: &'a ModuleTypes,
    pub(super) param_names: HashSet<String>,
    /// Lucid parameter name to the SystemVerilog name used in this context.
    pub(super) param_map: HashMap<String, String>,
    pub(super) struct_types: HashMap<String, String>,
    pub(super) enum_widths: HashMap<String, u32>,
    pub(super) signal_widths: HashMap<String, Width>,
    pub(super) instance_types: HashMap<String, String>,
    pub(super) current_global: Option<String>,
    pub(super) dffs: HashSet<String>,
    pub(super) instances: HashSet<String>,
    pub(super) local_enums: HashSet<String>,
    /// Repeat variables and always-block signals currently in scope.
    pub(super) local_names: Vec<(String, String)>,
    pub(super) always_locals: HashMap<u32, String>,
    pub(super) bound_inouts: HashSet<String>,
    pub(super) sequential: Vec<SequentialDff>,
    pub(super) diagnostics: Vec<Diagnostic>,
    pub(super) reverse_functions: BTreeMap<(String, String), String>,
    pub(super) symbolic_dimensions: HashMap<String, Vec<String>>,
    pub(super) struct_array_widths: HashMap<String, String>,
    pub(super) flattened_signals: HashSet<String>,
}

impl<'a> ModuleState<'a> {
    pub(super) fn new(
        file_id: alchitry_diagnostics::FileId,
        sv_module: String,
        types: &'a ModuleTypes,
    ) -> Self {
        Self {
            file_id,
            sv_module,
            types,
            param_names: HashSet::new(),
            param_map: HashMap::new(),
            struct_types: HashMap::new(),
            enum_widths: HashMap::new(),
            signal_widths: HashMap::new(),
            instance_types: HashMap::new(),
            current_global: None,
            dffs: HashSet::new(),
            instances: HashSet::new(),
            local_enums: HashSet::new(),
            local_names: Vec::new(),
            always_locals: HashMap::new(),
            bound_inouts: HashSet::new(),
            sequential: Vec::new(),
            diagnostics: Vec::new(),
            reverse_functions: BTreeMap::new(),
            symbolic_dimensions: HashMap::new(),
            struct_array_widths: HashMap::new(),
            flattened_signals: HashSet::new(),
        }
    }
}

pub(super) struct Translator<'ctx, 'a> {
    pub(super) ctx: &'ctx ProjectContext<'a>,
    pub(super) state: ModuleState<'a>,
}

impl<'ctx, 'a> Translator<'ctx, 'a> {
    /// A translator for expressions of a child module, with its parameters renamed.
    pub(super) fn derived(
        &self,
        types: &'a ModuleTypes,
        lucid_module: &str,
        param_map: HashMap<String, String>,
    ) -> Translator<'ctx, 'a> {
        let mut state = ModuleState::new(self.state.file_id, module_name(lucid_module), types);
        state.param_names = param_map.keys().cloned().collect();
        state.param_map = param_map;
        state.struct_types = self.state.struct_types.clone();
        state.enum_widths = self.state.enum_widths.clone();
        Translator {
            ctx: self.ctx,
            state,
        }
    }

    pub(super) fn param_sv(&self, name: &str) -> String {
        self.state
            .param_map
            .get(name)
            .cloned()
            .unwrap_or_else(|| parameter_name(name))
    }

    pub(super) fn unsupported(&mut self, range: TextRange, message: &str) {
        self.state.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: UNSUPPORTED,
            message: message.to_owned(),
            file: self.state.file_id,
            range,
            labels: Vec::new(),
            notes: Vec::new(),
            origin: Origin::Translator,
        });
    }
}

pub(super) fn find_ast_module(db: &dyn Db, file: SourceFile, name: &str) -> Option<ast::Module> {
    let parsed = parse_file(db, file);
    parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(ast_module)
            if ast_module
                .name()
                .is_some_and(|module_name| module_name.text() == name) =>
        {
            Some(ast_module)
        }
        _ => None,
    })
}

pub(super) fn resolve_struct_sv_type(
    struct_type: &ast::StructType,
    global_names: &HashSet<String>,
    struct_types: &HashMap<String, String>,
) -> Option<String> {
    let names = struct_type
        .names()
        .map(|name| name.text())
        .collect::<Vec<_>>();
    let name = names.last()?;
    let key = if names.len() > 1 && global_names.contains(&names[0]) {
        format!("{}.{}", names[0], name)
    } else {
        name.clone()
    };
    Some(
        struct_types
            .get(&key)
            .cloned()
            .unwrap_or_else(|| format!("T_{key}")),
    )
}

pub(super) fn strip_dff_suffix(name: &str) -> &str {
    name.strip_suffix(".d")
        .or_else(|| name.strip_suffix(".q"))
        .unwrap_or(name)
}

/// A packed `[msb:0]` range for a dimension size, folding numeric sizes as Labs does.
pub(super) fn packed_dimension(size: &str) -> String {
    match size.trim().parse::<u64>() {
        Ok(size) if size > 0 => format!("[{}:0]", size - 1),
        _ => format!("[({size})-1:0]"),
    }
}

pub(super) fn spaced(dims: &str) -> String {
    if dims.is_empty() {
        String::new()
    } else {
        format!(" {dims}")
    }
}

pub(super) fn comma_suffix(index: usize, len: usize) -> &'static str {
    if index + 1 == len { "" } else { "," }
}

pub(super) fn push_localparam(output: &mut String, ty: &str, name: &str, value: &str) {
    output.push_str(&format!("    localparam {ty}{name} = {value};\n"));
}

pub(super) fn enum_member_name(enum_name: &str, member: &str) -> String {
    legal_name(format!("E_{enum_name}_{member}"))
}

pub(super) fn enum_bit_width(variants: usize) -> u32 {
    variants.max(2).next_power_of_two().trailing_zeros()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_diagnostics::FileId;
    use lucid_analysis::{AnalysisDatabase, Project, SourceFile};

    use crate::{TranslateOptions, translate, translate_with};

    #[test]
    fn translates_parameterized_module_and_round_trips_names() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(4),
            PathBuf::from("src/counter.luc"),
            "module counter #(WIDTH = 8, DEPTH = WIDTH + 1) (input clk, input data[WIDTH], output out[WIDTH]) {\n    sig next[WIDTH] = data\n    always {\n        out = next + DEPTH\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        assert_eq!(translated.files.len(), 1);
        assert!(translated.files[0].text.contains("module counter #("));
        assert!(translated.files[0].text.contains("parameter WIDTH = "));
        assert!(translated.files[0].text.contains("parameter DEPTH = "));
        assert!(
            translated.files[0].text.contains("$bits(WIDTH)"),
            "{}",
            translated.files[0].text
        );
        assert!(translated.files[0].text.contains("WIDTH + 1'd1"));
        assert!(translated.files[0].text.contains("always_comb"));
        assert!(translated.files[0].text.contains("(next + DEPTH)"));
        let analysis = sv_adapter::analyze(
            &[sv_adapter::SvSource {
                file: FileId(12),
                path: PathBuf::from("M_counter.sv"),
                text: translated.files[0].text.clone(),
            }],
            &[],
            &sv_adapter::SvOptions::default(),
        );
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
        let names = translated.name_map_json().unwrap();
        assert!(names.contains("\"sv_module\": \"counter\""));
        assert!(names.contains("next"));
        assert_eq!(
            serde_json::from_str::<crate::NameMap>(&names).unwrap(),
            translated.name_map
        );
    }

    #[test]
    fn translates_nested_connection_blocks_and_instance_arrays() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(7),
            PathBuf::from("src/hierarchy.luc"),
            "module child (input clk, input a[4], output out[4]) {\n    always {\n        out = a\n    }\n}\nmodule top #(COUNT = 4) (input clk, input a[4], output out[4], input many[COUNT][4], output outs[COUNT][4]) {\n    .clk(clk) {\n        child connected(.a(a), .out(out))\n        child arrayed[COUNT](.a(many), .out(outs))\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let top = translated
            .files
            .iter()
            .find(|file| file.name == "top.sv")
            .unwrap();
        for expected in [
            ".clk(clk)",
            ".a(a)",
            ".out(out)",
            "genvar idx_0_arrayed;",
            "for (idx_0_arrayed = 0; idx_0_arrayed < COUNT; idx_0_arrayed = idx_0_arrayed + 1)",
            "logic [(COUNT * 4)-1:0] M_arrayed_a;",
            "assign M_arrayed_a = many;",
            ".a(M_arrayed_a[(idx_0_arrayed) * (4) +: (4)])",
            "assign outs = M_arrayed_out;",
            ".out(M_arrayed_out[(idx_0_arrayed) * (4) +: (4)])",
        ] {
            assert!(
                top.text.contains(expected),
                "missing {expected}:\n{}",
                top.text
            );
        }
        let analysis = sv_adapter::analyze(
            &[
                sv_adapter::SvSource {
                    file: FileId(17),
                    path: PathBuf::from("M_child.sv"),
                    text: translated.files[0].text.clone(),
                },
                sv_adapter::SvSource {
                    file: FileId(18),
                    path: PathBuf::from("M_top.sv"),
                    text: top.text.clone(),
                },
            ],
            &[],
            &sv_adapter::SvOptions::default(),
        );
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
    }

    #[test]
    fn translates_packed_struct_declarations_members_and_constants() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(8),
            PathBuf::from("src/packet.luc"),
            "module packet (input input_data<Packet>, output result<Packet>) {\n    struct Packet { signed header[8], payload[16], }\n    always {\n        result = <Packet>(.header(input_data.header), .payload(input_data.payload))\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("typedef struct packed"));
        assert!(text.contains("logic signed [7:0] header"));
        assert!(text.contains("input T_Packet input_data"), "{text}");
        assert!(text.contains("input_data.header"));
        assert!(
            text.contains("'{header: input_data.header, payload: input_data.payload}"),
            "{text}"
        );
        let analysis = sv_adapter::analyze(
            &[sv_adapter::SvSource {
                file: FileId(28),
                path: PathBuf::from("M_packet.sv"),
                text: text.clone(),
            }],
            &[],
            &sv_adapter::SvOptions::default(),
        );
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
    }

    #[test]
    fn translates_flattened_module_constant_arrays() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(81),
            PathBuf::from("src/bus.luc"),
            "global Bus {\n    struct word { x[8], y[8] }\n}\n".to_owned(),
        );
        let source = SourceFile::new(
            &db,
            FileId(82),
            PathBuf::from("src/constants.luc"),
            "module text_rom (input address[2], output letter[8]) {\n    const TEXT = $reverse(\"ABCD\")\n    always {\n        letter = TEXT[address]\n    }\n}\nmodule point_rom (input address[1], output value<Bus.word>) {\n    const POINTS = {<Bus.word>(.x(8h12), .y(8h34)), <Bus.word>(.x(8h56), .y(8h78))}\n    always {\n        value = POINTS[address]\n    }\n}\n"
                .to_owned(),
        );
        let project = Project::new(&db, vec![global, source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text_rom = translated
            .files
            .iter()
            .find(|file| file.name == "text_rom.sv")
            .unwrap();
        assert!(
            text_rom.text.contains("localparam logic [(32)-1:0] TEXT ="),
            "{}",
            text_rom.text
        );
        assert!(
            text_rom.text.contains("TEXT[(address) * (8) +: (8)]"),
            "{}",
            text_rom.text
        );

        let point_rom = translated
            .files
            .iter()
            .find(|file| file.name == "point_rom.sv")
            .unwrap();
        assert!(
            point_rom
                .text
                .contains("localparam logic [(32)-1:0] POINTS ="),
            "{}",
            point_rom.text
        );
        assert!(
            point_rom.text.contains("POINTS[(address) * (16) +: (16)]"),
            "{}",
            point_rom.text
        );
    }

    #[test]
    fn emits_shared_global_package_and_qualified_global_constants() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(31),
            PathBuf::from("src/globals.luc"),
            "global Config {\n    const WIDTH = 8\n    enum State { IDLE, RUN }\n}\n".to_owned(),
        );
        let module = SourceFile::new(
            &db,
            FileId(32),
            PathBuf::from("src/app.luc"),
            "module app (input data[Config.WIDTH], output result[Config.WIDTH]) {\n    always {\n        result = data + Config.WIDTH\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![global, module], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let package = translated
            .files
            .iter()
            .find(|file| file.name == "lucid_globals.sv")
            .unwrap();
        assert!(package.text.contains("package lucid_globals"));
        assert!(package.text.contains("localparam G_Config_WIDTH ="));
        assert!(package.text.contains("G_Config_State_IDLE"));
        let module = translated
            .files
            .iter()
            .find(|file| file.name == "app.sv")
            .unwrap();
        // Constant global values fold to sized literals, as Labs does for constant expressions.
        assert!(
            module.text.contains("input logic [(8)-1:0] data"),
            "{}",
            module.text
        );
        let sources = translated
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| sv_adapter::SvSource {
                file: FileId(41 + index as u32),
                path: PathBuf::from(&file.name),
                text: file.text.clone(),
            })
            .collect::<Vec<_>>();
        let analysis = sv_adapter::analyze(&sources, &[], &sv_adapter::SvOptions::default());
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
    }

    #[test]
    fn emits_signed_cast_for_reads_but_not_assignment_targets() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(51),
            PathBuf::from("src/signed.luc"),
            "module signed_math (signed input value[8], signed output result[8]) {\n    always {\n        result = value >> 1\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("($signed(value) >> 1'b1)"), "{text}");
        assert!(text.contains("result ="));
        assert!(!text.contains("$signed(result) ="));
    }

    #[test]
    fn lowers_reverse_width_and_resize_builtins() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(61),
            PathBuf::from("src/builtins.luc"),
            "module builtins (input data[8], output reversed[8], output size[32], output resized[4]) {\n    always {\n        reversed = $reverse(data)\n        size = $width(data)\n        resized = $resize(data, 4)\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("reversed = _R_reverse_0(data)"), "{text}");
        assert!(text.contains("for (i = 0; i < (8); i = i + 1)"), "{text}");
        assert!(!text.contains("{<<"), "{text}");
        assert!(text.contains("size = 4'b1000"), "{text}");
        assert!(text.contains("resized = 4'(data)"));
        let analysis = sv_adapter::analyze(
            &[sv_adapter::SvSource {
                file: FileId(62),
                path: PathBuf::from("M_builtins.sv"),
                text: text.clone(),
            }],
            &[],
            &sv_adapter::SvOptions::default(),
        );
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
    }

    #[test]
    fn translation_options_control_is_sim() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(63),
            PathBuf::from("src/simulation.luc"),
            "module simulation (output sim) {\n    always {\n        sim = $is_sim()\n    }\n}\n"
                .to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let build = translate(&db, project);
        let simulation = translate_with(&db, project, &TranslateOptions { simulation: true });

        assert!(build.files[0].text.contains("sim = 1'b0"));
        assert!(simulation.files[0].text.contains("sim = 1'b1"));
    }

    #[test]
    fn reverse_uses_packed_array_shape_and_symbolic_dimensions() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(64),
            PathBuf::from("src/reverse_array.luc"),
            "module reverse_array #(COUNT = 3, WIDTH = 8) (input data[COUNT][WIDTH], output reversed[COUNT][WIDTH]) {\n    always {\n        reversed = $reverse(data)\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("reversed = _R_reverse_0(data)"), "{text}");
        assert!(text.contains("(COUNT) * (WIDTH)"), "{text}");
        assert!(text.contains("i < (COUNT)"), "{text}");
        assert!(!text.contains("{<<"), "{text}");
    }

    #[test]
    fn known_array_dimensions_are_used_for_widths_and_negative_selections() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(65),
            PathBuf::from("src/dimensions.luc"),
            "module dimensions #(COUNT = 3, WIDTH = 8) (input data[COUNT][WIDTH], signed input index[4], output size[4], output selected[WIDTH]) {\n    always {\n        size = $width(data, 0)\n        selected = data[index]\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("size = $unsigned("), "{text}");
        assert!(text.contains("(COUNT) + ($signed(index))"), "{text}");
        assert!(!text.contains("$size(data"), "{text}");
    }

    #[test]
    fn packed_struct_member_after_dynamic_array_index_is_flattened() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(66),
            PathBuf::from("src/structs.luc"),
            "global Bus {\n    struct word {\n        high[4],\n        low[2]\n    }\n}\n"
                .to_owned(),
        );
        let source = SourceFile::new(
            &db,
            FileId(67),
            PathBuf::from("src/struct_array.luc"),
            "module struct_array #(COUNT = 3) (input data[COUNT]<Bus.word>, signed input index[4], output value[4]) {\n    always {\n        value = data[index].high\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![global, source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = translated
            .files
            .iter()
            .find(|file| file.name == "struct_array.sv")
            .unwrap()
            .text
            .as_str();
        assert!(text.contains("$signed(index)"), "{text}");
        assert!(text.contains("(6) + 2) +: (4)]"), "{text}");
        assert!(text.contains("logic [(COUNT * 6)-1:0] data"), "{text}");
    }

    #[test]
    fn scalar_struct_ports_are_flattened_and_member_accesses_use_bit_offsets() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(68),
            PathBuf::from("src/scalar_struct.luc"),
            "global Bus {\n    struct word {\n        high[4],\n        low[2]\n    }\n}\n"
                .to_owned(),
        );
        let source = SourceFile::new(
            &db,
            FileId(69),
            PathBuf::from("src/scalar_struct_top.luc"),
            "module scalar_struct_top (input data<Bus.word>, output high[4]) {\n    always { high = data.high }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![global, source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = translated
            .files
            .iter()
            .find(|file| file.name == "scalar_struct_top.sv")
            .unwrap()
            .text
            .as_str();
        assert!(text.contains("logic [(6)-1:0] data"), "{text}");
        assert!(text.contains("high = data[(2) +: (4)]"), "{text}");
    }

    #[test]
    fn symbolic_port_width_matches_the_analysis_interface() {
        use std::collections::HashMap;

        use crate::width::WExpr;
        use lucid_analysis::{
            ModuleRef, ParamEnv, module_interface, project_index,
            value::{BitList, Constness, ExprInfo, Value, Width},
        };
        use lucid_syntax::ast;
        use num_bigint::BigInt;

        let db = AnalysisDatabase::default();
        let text = "module sized #(WIDTH = 8) (input data[WIDTH + 1]) {}\n";
        let source = SourceFile::new(
            &db,
            FileId(71),
            PathBuf::from("src/sized.luc"),
            text.to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);
        let module = project_index(&db, project)
            .modules
            .iter()
            .find(|(name, _)| name == "sized")
            .and_then(|(_, module)| match module {
                ModuleRef::Lucid(module) => Some(*module),
                ModuleRef::External(_) => None,
            })
            .unwrap();
        let parsed = lucid_syntax::parse(text);
        let ast_module = parsed
            .tree()
            .items()
            .find_map(|item| match item {
                ast::Item::Module(module) => Some(module),
                _ => None,
            })
            .unwrap();
        let port = ast_module.port_list().unwrap().ports().next().unwrap();
        let dimension = port
            .width()
            .unwrap()
            .array_sizes()
            .last()
            .unwrap()
            .expr()
            .unwrap();
        let symbolic = WExpr::from_expr(&dimension).unwrap();
        let params = HashMap::from([("WIDTH".to_owned(), 8)]);
        assert_eq!(symbolic.eval(&params), Some(9));

        let parameter = ExprInfo {
            value: Value::Bits(BitList::from_bigint(&BigInt::from(8), 4, false)),
            constness: Constness::Constant,
        };
        let environment = ParamEnv::new(&db, vec![("WIDTH".to_owned(), parameter)]);
        let interface = module_interface(&db, project, ModuleRef::Lucid(module), environment);
        assert_eq!(interface.ports[0].width, Width::Bits(9));
    }

    #[test]
    fn translates_dff_clock_sync_async_reset_and_init() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(81),
            PathBuf::from("src/dff.luc"),
            "module dff_test (input clk, input rst, input arst, input data[8], output value[8]) {\n    dff sync[8](.clk(clk), .rst(rst), #INIT(8h03))\n    dff async[8](.clk(clk), .arst(arst))\n    always {\n        sync.d = data\n        async.d = data\n        value = sync.q + async.q\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("always_ff @(posedge clk)"));
        assert!(
            text.contains("logic [7:0] D_sync_d, D_sync_q = 8'b00000011;"),
            "{text}"
        );
        assert!(text.contains("D_sync_d = D_sync_q;"));
        assert!(text.contains("if (rst) begin\n            D_sync_q <= 8'b00000011;"));
        assert!(text.contains("D_sync_q <= D_sync_d"));
        assert!(text.contains("always_ff @(posedge clk or posedge arst)"));
        assert!(text.contains("D_async_q <= D_async_d"));
        let analysis = sv_adapter::analyze(
            &[sv_adapter::SvSource {
                file: FileId(82),
                path: PathBuf::from("M_dff_test.sv"),
                text: text.clone(),
            }],
            &[],
            &sv_adapter::SvOptions::default(),
        );
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
    }
}
