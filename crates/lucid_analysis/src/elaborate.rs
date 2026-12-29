use alchitry_diagnostics::{Diagnostic, Origin, Severity};
use salsa::Accumulator as _;
use text_size::{TextRange, TextSize};

use crate::check::check_module;
use crate::db::{Db, Diagnostics, ModuleRef, ParamEnv, Project};
use crate::index::project_index;
use crate::signature::default_env;
use crate::value::{Constness, ExprInfo, Width};

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct Elaboration<'db> {
    pub root: InstanceNode<'db>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct InstanceNode<'db> {
    pub path: String,
    pub module: ModuleRef<'db>,
    pub env: ParamEnv<'db>,
    pub children: Vec<InstanceNode<'db>>,
}

#[salsa::tracked]
pub fn elaborate<'db>(db: &'db dyn Db, project: Project) -> Option<Elaboration<'db>> {
    let top = project.top(db).as_ref()?.clone();
    let index = project_index(db, project);
    let Some(module) = index.module(&top) else {
        let file = project.files(db).first().copied()?;
        Diagnostics(Diagnostic {
            severity: Severity::Error,
            code: crate::codes::UNKNOWN_TOP,
            message: format!(
                "Top module '{top}' was not found in the project. Check the project's top module setting or declare 'module {top}'."
            ),
            file: file.id(db),
            range: TextRange::empty(TextSize::from(0)),
            labels: Vec::new(),
            notes: Vec::new(),
            origin: Origin::LucidSemantic,
        })
        .accumulate(db);
        return None;
    };
    let env = match module {
        ModuleRef::Lucid(module) => *default_env(db, project, module),
        ModuleRef::External(external) => {
            let values: Vec<(String, ExprInfo)> = external
                .interface(db)
                .params
                .iter()
                .map(|param| {
                    (
                        param.name.clone(),
                        param
                            .default
                            .clone()
                            .map(|value| ExprInfo::new(value, Constness::Constant))
                            .unwrap_or_else(|| {
                                ExprInfo::undefined(Width::Unknown, Constness::Fixed)
                            }),
                    )
                })
                .collect();
            ParamEnv::new(db, values)
        }
    };
    let top_path = top.clone();
    let mut stack = vec![top];
    let root = elaborate_node(db, project, module, env, top_path, &mut stack);
    Some(Elaboration { root })
}

fn elaborate_node<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleRef<'db>,
    env: ParamEnv<'db>,
    path: String,
    stack: &mut Vec<String>,
) -> InstanceNode<'db> {
    let mut children = Vec::new();
    if let ModuleRef::Lucid(module_id) = module
        && !project.extern_files(db).contains(&module_id.file(db))
    {
        let facts = check_module(db, project, module_id, env);
        let generic_env = *default_env(db, project, module_id);
        let generic_keys: Vec<_> =
            check_module::accumulated::<Diagnostics>(db, project, module_id, generic_env)
                .iter()
                .map(|diagnostic| diagnostic_key(&diagnostic.0))
                .collect();
        if env != generic_env {
            let note = instance_note(&path, env.values(db));
            for accumulated in check_module::accumulated::<Diagnostics>(db, project, module_id, env)
            {
                let mut diagnostic = accumulated.0.clone();
                if generic_keys.contains(&diagnostic_key(&diagnostic)) {
                    continue;
                }
                diagnostic.notes.push(note.clone());
                Diagnostics(diagnostic).accumulate(db);
            }
        }

        let index = project_index(db, project);
        for instance in &facts.instances {
            let Some(child_module) = index.module(&instance.module_name) else {
                continue;
            };
            let child_module_name = module_name(db, child_module);
            let instance_envs = if instance.instance_params.is_empty() {
                vec![instance.params.clone()]
            } else {
                instance.instance_params.clone()
            };
            let indexed_instance_paths = instance_envs.len() > 1;
            for (index, values) in instance_envs.into_iter().enumerate() {
                let suffix = if indexed_instance_paths {
                    format!("[{index}]")
                } else {
                    String::new()
                };
                let child_path = format!("{path}.{}{suffix}", instance.instance_name);
                let child_env = ParamEnv::new(db, values);
                if stack.contains(&child_module_name) {
                    let start = TextSize::from(instance.start);
                    let end = TextSize::from(instance.end);
                    Diagnostics(Diagnostic {
                        severity: Severity::Error,
                        code: crate::codes::INSTANTIATION_LOOP,
                        message: format!(
                            "Instantiation loop detected involving module '{child_module_name}'. Hardware modules cannot instantiate themselves directly or indirectly."
                        ),
                        file: module_id.file(db).id(db),
                        range: TextRange::new(start, end),
                        labels: Vec::new(),
                        notes: vec![format!("in instance `{child_path}`")],
                        origin: Origin::LucidSemantic,
                    })
                    .accumulate(db);
                    children.push(InstanceNode {
                        path: child_path,
                        module: child_module,
                        env: child_env,
                        children: Vec::new(),
                    });
                    continue;
                }
                stack.push(child_module_name.clone());
                let child = elaborate_node(db, project, child_module, child_env, child_path, stack);
                stack.pop();
                children.push(child);
            }
        }
    }
    InstanceNode {
        path,
        module,
        env,
        children,
    }
}

fn module_name(db: &dyn Db, module: ModuleRef<'_>) -> String {
    match module {
        ModuleRef::Lucid(module) => module.name(db).clone(),
        ModuleRef::External(module) => module.interface(db).name.clone(),
    }
}

fn instance_note(path: &str, values: &[(String, ExprInfo)]) -> String {
    let parameters = values
        .iter()
        .map(|(name, value)| {
            let value = value
                .value
                .integer()
                .map(|value| value.to_string())
                .unwrap_or_else(|| format!("{:?}", value.value));
            format!("{name} = {value}")
        })
        .collect::<Vec<_>>();
    if parameters.is_empty() {
        format!("in instance `{path}`")
    } else {
        format!("in instance `{path}` ({})", parameters.join(", "))
    }
}

fn diagnostic_key(
    diagnostic: &Diagnostic,
) -> (
    alchitry_diagnostics::FileId,
    TextRange,
    Severity,
    &'static str,
    String,
) {
    (
        diagnostic.file,
        diagnostic.range,
        diagnostic.severity,
        diagnostic.code,
        diagnostic.message.clone(),
    )
}
