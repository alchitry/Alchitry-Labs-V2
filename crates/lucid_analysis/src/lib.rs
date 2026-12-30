mod check;
pub mod codes;
mod completion;
mod db;
mod diag;
mod drivers;
#[path = "elaborate.rs"]
mod elaboration;
pub mod eval;
mod global;
mod index;
mod names;
mod scope;
mod signature;
mod symbols;
mod syntax;
mod target;
pub mod value;

pub use check::{
    AlwaysFlow, DeclarationType, ExpressionType, ModuleFacts, ModuleTypes, SignalAccess,
    SignalFact, SignalKind, check_module, module_types, module_types_in,
};
pub use completion::{
    LucidCompletion, LucidCompletionKind, completion_match_score, lucid_completions,
    lucid_completions_with_extra_modules,
};
pub use db::{
    AnalysisDatabase, Db, Direction, ExternalModule, GlobalId, ModuleId, ModuleInterface,
    ModuleRef, ParamEnv, ParamInfo, PortInfo, Project, QueryEvent, SourceFile,
};
pub use diag::{file_diagnostics, module_diagnostics_in, project_diagnostics};
pub use drivers::module_drivers;
pub use elaboration::{Elaboration, InstanceNode, elaborate};
pub use global::{EnumInfo, GlobalScope, global_scope};
pub use index::{ProjectIndex, project_index};
pub use scope::Scope;
pub use signature::{
    FixedWidthExpr, HlsAttributes, HlsPortKind, HlsScalarType, ModuleKind, ModuleSignature,
    ParamSignature, PortSignature, WidthExpr, default_env, module_interface, module_signature,
};
pub use symbols::{LucidSymbolKey, LucidSymbolOccurrence, project_lucid_symbols};
pub use syntax::parse_file;
pub use target::target_interface;
pub use top_interface::{TopInterface, top_interface};

mod top_interface;
