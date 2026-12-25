use alchitry_diagnostics::FileId;
use lucid_syntax::ast;
use text_size::TextRange;

use crate::db::{Db, ModuleInterface, ModuleRef, Project};
use crate::global::global_scope;
use crate::index::project_index;
use crate::signature::module_interface;
use crate::value::StructType;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopInterface {
    pub interface: ModuleInterface,
    pub structs: Vec<StructType>,
    pub port_ranges: Vec<(String, FileId, TextRange)>,
}

pub fn top_interface(db: &dyn Db, project: Project) -> Option<TopInterface> {
    let elaboration = crate::elaborate(db, project).as_ref()?.clone();
    let module = elaboration.root.module;
    let interface = module_interface(db, project, module, elaboration.root.env).clone();
    let index = project_index(db, project);
    let mut structs = index
        .globals
        .iter()
        .flat_map(|(_, global)| global_scope(db, project, *global).structs.clone())
        .collect::<Vec<_>>();
    structs.sort_by_key(|struct_type| struct_type.id);
    structs.dedup_by_key(|struct_type| struct_type.id);
    let port_ranges = lucid_port_ranges(db, module);
    Some(TopInterface {
        interface,
        structs,
        port_ranges,
    })
}

fn lucid_port_ranges(db: &dyn Db, module: ModuleRef<'_>) -> Vec<(String, FileId, TextRange)> {
    let ModuleRef::Lucid(module_id) = module else {
        return Vec::new();
    };
    let file = module_id.file(db);
    let parsed = crate::parse_file(db, file);
    let Some(ports) = parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(module)
            if module
                .name()
                .is_some_and(|name| name.text() == module_id.name(db).as_str()) =>
        {
            module.port_list()
        }
        ast::Item::HlsModule(module)
            if module
                .name()
                .is_some_and(|name| name.text() == module_id.name(db).as_str()) =>
        {
            module.port_list()
        }
        _ => None,
    }) else {
        return Vec::new();
    };
    ports
        .ports()
        .filter_map(|port| {
            let name = port.name()?;
            Some((name.text(), file.id(db), name.syntax().text_range()))
        })
        .collect()
}
