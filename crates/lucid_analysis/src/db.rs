use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use crate::value::{Value, Width};
use alchitry_diagnostics::{Diagnostic, FileId};
use text_size::TextRange;

pub type QueryEvent = (salsa::IngredientIndex, salsa::DatabaseKeyIndex);

#[salsa::db]
pub trait Db: salsa::Database {}

#[salsa::db]
#[derive(Clone)]
pub struct AnalysisDatabase {
    storage: salsa::Storage<Self>,
    events: Arc<Mutex<Option<Vec<QueryEvent>>>>,
}

impl Default for AnalysisDatabase {
    fn default() -> Self {
        let events: Arc<Mutex<Option<Vec<QueryEvent>>>> = Arc::new(Mutex::new(None));
        let event_log = Arc::clone(&events);
        Self {
            storage: salsa::Storage::new(Some(Box::new(move |event| {
                if let salsa::EventKind::WillExecute { database_key } = event.kind
                    && let Some(events) =
                        event_log.lock().expect("event log lock poisoned").as_mut()
                {
                    events.push((database_key.ingredient_index(), database_key));
                }
            }))),
            events,
        }
    }
}

impl AnalysisDatabase {
    pub fn start_event_log(&self) {
        *self.events.lock().expect("event log lock poisoned") = Some(Vec::new());
    }

    pub fn take_event_log(&self) -> Vec<QueryEvent> {
        self.events
            .lock()
            .expect("event log lock poisoned")
            .take()
            .unwrap_or_default()
    }
}

#[salsa::db]
impl salsa::Database for AnalysisDatabase {}

#[salsa::db]
impl Db for AnalysisDatabase {}

#[salsa::input]
pub struct SourceFile {
    #[returns(copy)]
    pub id: FileId,
    #[returns(ref)]
    pub path: PathBuf,
    #[returns(ref)]
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct ModuleInterface {
    pub name: String,
    pub params: Vec<ParamInfo>,
    pub ports: Vec<PortInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct ParamInfo {
    pub name: String,
    pub default: Option<Value>,
    pub has_constraint: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub enum Direction {
    Input,
    Output,
    InOut,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct PortInfo {
    pub name: String,
    pub direction: Direction,
    pub signed: bool,
    pub width: Width,
    pub sv_dims: Option<Vec<String>>,
}

#[salsa::input]
#[derive(Debug)]
pub struct ExternalModule {
    #[returns(ref)]
    pub interface: ModuleInterface,
    #[returns(copy)]
    pub location: Option<(FileId, TextRange)>,
}

#[salsa::input]
pub struct Project {
    #[returns(ref)]
    pub files: Vec<SourceFile>,
    #[returns(ref)]
    pub extern_files: Vec<SourceFile>,
    #[returns(ref)]
    pub externals: Vec<ExternalModule>,
    #[returns(ref)]
    pub top: Option<String>,
}

#[salsa::accumulator]
pub struct Diagnostics(pub Diagnostic);

#[salsa::interned]
#[derive(Debug)]
pub struct ModuleId<'db> {
    #[returns(copy)]
    pub file: SourceFile,
    #[returns(ref)]
    pub name: String,
}

#[salsa::interned]
#[derive(Debug)]
pub struct GlobalId<'db> {
    #[returns(copy)]
    pub file: SourceFile,
    #[returns(ref)]
    pub name: String,
}

#[salsa::interned]
#[derive(Debug)]
pub struct ParamEnv<'db> {
    #[returns(ref)]
    pub values: Vec<(String, crate::value::ExprInfo)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, salsa::Supertype, salsa::SalsaValue)]
pub enum ModuleRef<'db> {
    Lucid(ModuleId<'db>),
    External(ExternalModule),
}
