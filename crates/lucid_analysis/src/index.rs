use std::{collections::HashMap, path::Path};

use alchitry_diagnostics::{Diagnostic, Label, Origin, Severity};
use lucid_syntax::ast;
use salsa::Accumulator as _;
use text_size::TextRange;

use crate::db::{Db, Diagnostics, GlobalId, ModuleId, ModuleRef, Project};
use crate::names::{is_lowercase_name, is_type_name};
use crate::syntax::parse_file;

use crate::codes::{DUPLICATE_GLOBAL, DUPLICATE_MODULE, GLOBAL_NAME_CASE, MODULE_NAME_CASE};

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct ProjectIndex<'db> {
    pub modules: Vec<(String, ModuleRef<'db>)>,
    pub globals: Vec<(String, GlobalId<'db>)>,
}

#[derive(Clone)]
struct PreviousDeclaration {
    file: alchitry_diagnostics::FileId,
    range: TextRange,
    is_component: bool,
    is_example: bool,
}

#[salsa::tracked]
pub fn project_index<'db>(db: &'db dyn Db, project: Project) -> ProjectIndex<'db> {
    let mut modules = HashMap::new();
    let mut globals = HashMap::new();
    let mut previous_modules = HashMap::<String, PreviousDeclaration>::new();
    let mut previous_globals = HashMap::<String, PreviousDeclaration>::new();
    let mut files = project.files(db).to_vec();
    files.extend(project.extern_files(db).iter().copied());

    for file in files {
        let parsed = parse_file(db, file);
        for item in parsed.tree().items() {
            match item {
                ast::Item::Module(module) => {
                    let Some(name) = module.name() else {
                        continue;
                    };
                    index_module_decl(
                        db,
                        file,
                        name.text(),
                        name.syntax().text_range(),
                        &mut modules,
                        &mut previous_modules,
                    );
                }
                ast::Item::HlsModule(module) => {
                    let Some(name) = module.name() else {
                        continue;
                    };
                    index_module_decl(
                        db,
                        file,
                        name.text(),
                        name.syntax().text_range(),
                        &mut modules,
                        &mut previous_modules,
                    );
                }
                ast::Item::Global(global) => {
                    let Some(name) = global.name() else {
                        continue;
                    };
                    let name_text = name.text();
                    let range = name.syntax().text_range();
                    if !is_type_name(&name_text) {
                        emit_name_case(
                            db,
                            file.id(db),
                            range,
                            GLOBAL_NAME_CASE,
                            format!(
                                "Global name '{name_text}' must be PascalCase (start with an uppercase letter and contain at least one lowercase letter, e.g. 'MyGlobal')."
                            ),
                        );
                    }
                    if let Some(previous) = previous_globals.get(&name_text) {
                        emit_duplicate(
                            db,
                            file.id(db),
                            range,
                            DUPLICATE_GLOBAL,
                            format!(
                                "Duplicate global '{name_text}'. Rename or remove one of the declarations."
                            ),
                            previous.clone(),
                        );
                        continue;
                    }
                    previous_globals.insert(
                        name_text.clone(),
                        PreviousDeclaration {
                            file: file.id(db),
                            range,
                            is_component: is_component_path(file.path(db)),
                            is_example: is_example_path(file.path(db)),
                        },
                    );
                    let global_id = GlobalId::new(db, file, name_text.clone());
                    globals.insert(name_text.clone(), global_id);
                }
            }
        }
    }

    for external in project.externals(db) {
        let interface = external.interface(db);
        let name = interface.name.clone();
        let (file, range) = external
            .location(db)
            .unwrap_or((alchitry_diagnostics::FileId(0), TextRange::empty(0.into())));
        if let Some(previous) = previous_modules.get(&name) {
            emit_duplicate(
                db,
                file,
                range,
                DUPLICATE_MODULE,
                format!("Duplicate module '{name}'. Rename or remove one of the definitions."),
                previous.clone(),
            );
            continue;
        }
        previous_modules.insert(
            name.clone(),
            PreviousDeclaration {
                file,
                range,
                is_component: false,
                is_example: false,
            },
        );
        modules.insert(name.clone(), ModuleRef::External(*external));
    }

    let mut modules: Vec<_> = modules.into_iter().collect();
    modules.sort_by(|left, right| left.0.cmp(&right.0));
    let mut globals: Vec<_> = globals.into_iter().collect();
    globals.sort_by(|left, right| left.0.cmp(&right.0));
    ProjectIndex { modules, globals }
}

fn index_module_decl<'db>(
    db: &'db dyn Db,
    file: crate::db::SourceFile,
    name_text: String,
    range: TextRange,
    modules: &mut HashMap<String, ModuleRef<'db>>,
    previous_modules: &mut HashMap<String, PreviousDeclaration>,
) {
    let is_component = is_component_path(file.path(db));
    let is_example = is_example_path(file.path(db));
    if !is_lowercase_name(&name_text) {
        emit_name_case(
            db,
            file.id(db),
            range,
            MODULE_NAME_CASE,
            format!(
                "Module name '{name_text}' must start with a lowercase letter (snake_case, e.g. 'my_module')."
            ),
        );
    }
    if let Some(previous) = previous_modules.get(&name_text) {
        if previous.is_component && is_example {
            let module_id = ModuleId::new(db, file, name_text.clone());
            modules.insert(name_text.clone(), ModuleRef::Lucid(module_id));
            previous_modules.insert(
                name_text,
                PreviousDeclaration {
                    file: file.id(db),
                    range,
                    is_component,
                    is_example,
                },
            );
            return;
        }
        if previous.is_example && is_component {
            return;
        }
        emit_duplicate(
            db,
            file.id(db),
            range,
            DUPLICATE_MODULE,
            format!("Duplicate module '{name_text}'. Rename or remove one of the definitions."),
            previous.clone(),
        );
        return;
    }
    previous_modules.insert(
        name_text.clone(),
        PreviousDeclaration {
            file: file.id(db),
            range,
            is_component,
            is_example,
        },
    );
    let module_id = ModuleId::new(db, file, name_text.clone());
    modules.insert(name_text, ModuleRef::Lucid(module_id));
}

impl<'db> ProjectIndex<'db> {
    pub fn module(&self, name: &str) -> Option<ModuleRef<'_>> {
        self.modules
            .iter()
            .find_map(|(candidate, module)| (candidate == name).then_some(*module))
    }

    pub fn global(&self, name: &str) -> Option<GlobalId<'_>> {
        self.globals
            .iter()
            .find_map(|(candidate, global)| (candidate == name).then_some(*global))
    }
}

fn emit_duplicate(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    range: TextRange,
    code: &'static str,
    message: String,
    previous: PreviousDeclaration,
) {
    Diagnostics(Diagnostic {
        severity: Severity::Error,
        code,
        message,
        file,
        range,
        labels: vec![Label {
            file: previous.file,
            range: previous.range,
            message: "previously declared here".to_owned(),
        }],
        notes: Vec::new(),
        origin: Origin::LucidSemantic,
    })
    .accumulate(db);
}

fn emit_name_case(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    range: TextRange,
    code: &'static str,
    message: String,
) {
    Diagnostics(Diagnostic {
        severity: Severity::Error,
        code,
        message,
        file,
        range,
        labels: Vec::new(),
        notes: Vec::new(),
        origin: Origin::LucidSemantic,
    })
    .accumulate(db);
}

fn is_component_path(path: &Path) -> bool {
    path.to_string_lossy()
        .replace('\\', "/")
        .contains("/components/")
}

fn is_example_path(path: &Path) -> bool {
    path.to_string_lossy()
        .replace('\\', "/")
        .contains("/projects/Lucid/")
}
