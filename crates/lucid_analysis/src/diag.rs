use std::path::Path;

use alchitry_diagnostics::{Diagnostic, FileId, sort_and_dedup};

use crate::{
    check::{check_module, check_module_with_sim},
    db::Db,
    db::Diagnostics,
    db::Project,
    db::SourceFile,
    drivers::module_drivers,
    elaboration,
    global::global_scope,
    index::project_index,
    signature::{default_env, module_signature_diagnostics},
    syntax::parse_file,
};

pub fn project_diagnostics(db: &dyn Db, project: Project) -> Vec<Diagnostic> {
    let mut files: Vec<SourceFile> = project.files(db).to_vec();
    files.extend(project.extern_files(db).iter().copied());

    let mut diagnostics = Vec::new();
    let mut paths = Vec::with_capacity(files.len());
    for file in files {
        paths.push((file.id(db), file.path(db).clone()));
        let _ = parse_file(db, file);
        diagnostics.extend(
            parse_file::accumulated::<Diagnostics>(db, file)
                .iter()
                .map(|diagnostic| diagnostic.0.clone()),
        );
    }

    let _ = project_index(db, project);
    diagnostics.extend(
        project_index::accumulated::<Diagnostics>(db, project)
            .iter()
            .map(|diagnostic| diagnostic.0.clone()),
    );

    let index = project_index(db, project);
    for (_, global) in &index.globals {
        let _ = global_scope(db, project, *global);
        diagnostics.extend(
            global_scope::accumulated::<Diagnostics>(db, project, *global)
                .iter()
                .map(|diagnostic| diagnostic.0.clone()),
        );
    }
    for (_, module) in &index.modules {
        if let crate::ModuleRef::Lucid(module) = module {
            let _ = module_signature_diagnostics(db, project, *module);
            diagnostics.extend(
                module_signature_diagnostics::accumulated::<Diagnostics>(db, project, *module)
                    .iter()
                    .map(|diagnostic| diagnostic.0.clone()),
            );
            let env = default_env(db, project, *module);
            let _ = check_module(db, project, *module, *env);
            diagnostics.extend(
                check_module::accumulated::<Diagnostics>(db, project, *module, *env)
                    .iter()
                    .map(|diagnostic| diagnostic.0.clone()),
            );
            let _ = module_drivers(db, project, *module);
            diagnostics.extend(
                module_drivers::accumulated::<Diagnostics>(db, project, *module)
                    .iter()
                    .map(|diagnostic| diagnostic.0.clone()),
            );
        }
    }
    if project.top(db).is_some() {
        let _ = elaboration::elaborate(db, project);
        diagnostics.extend(
            elaboration::elaborate::accumulated::<Diagnostics>(db, project)
                .iter()
                .map(|diagnostic| diagnostic.0.clone())
                .filter(|diagnostic| {
                    !diagnostic.notes.is_empty() || diagnostic.code == crate::codes::UNKNOWN_TOP
                }),
        );
    }

    sort_and_dedup(&mut diagnostics, |file: FileId| {
        paths
            .iter()
            .find(|entry| entry.0 == file)
            .map(|entry| entry.1.as_path())
            .unwrap_or_else(|| Path::new(""))
    });
    diagnostics
}

pub fn file_diagnostics(db: &dyn Db, project: Project, file: SourceFile) -> Vec<Diagnostic> {
    project_diagnostics(db, project)
        .into_iter()
        .filter(|diagnostic| diagnostic.file == file.id(db))
        .collect()
}

pub fn module_diagnostics_in(
    db: &dyn Db,
    project: Project,
    module: crate::db::ModuleId<'_>,
    env: crate::db::ParamEnv<'_>,
) -> Vec<Diagnostic> {
    module_diagnostics_in_with_sim(db, project, module, env, false)
}

pub fn module_diagnostics_in_with_sim(
    db: &dyn Db,
    project: Project,
    module: crate::db::ModuleId<'_>,
    env: crate::db::ParamEnv<'_>,
    simulation: bool,
) -> Vec<Diagnostic> {
    let _ = check_module_with_sim(db, project, module, env, simulation);
    check_module_with_sim::accumulated::<Diagnostics>(db, project, module, env, simulation)
        .iter()
        .map(|diagnostic| diagnostic.0.clone())
        .collect()
}
