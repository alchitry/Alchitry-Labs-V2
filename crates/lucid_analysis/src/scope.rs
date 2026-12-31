use std::collections::{HashMap, HashSet};

use crate::codes;
use crate::eval::EvalScope;
use crate::global::GlobalScope;
use crate::value::{ExprInfo, StructType, Width};

#[derive(Clone, Debug, Default)]
pub struct Scope {
    locals: HashMap<Vec<String>, ExprInfo>,
    dffs: HashSet<String>,
    params: HashMap<String, ExprInfo>,
    ports: HashMap<String, ExprInfo>,
    globals: GlobalScope,
    local_structs: Vec<StructType>,
    simulation: bool,
}

impl Scope {
    pub fn new(globals: GlobalScope) -> Self {
        let simulation = globals.simulation;
        Self {
            globals,
            simulation,
            ..Self::default()
        }
    }

    pub fn with_simulation(mut self, simulation: bool) -> Self {
        self.simulation = simulation;
        self.globals.simulation = simulation;
        self
    }

    pub fn set_simulation(&mut self, simulation: bool) {
        self.simulation = simulation;
        self.globals.simulation = simulation;
    }

    pub fn add_local(&mut self, path: Vec<String>, value: ExprInfo) {
        self.locals.insert(path, value);
    }

    pub fn add_dff(&mut self, name: impl Into<String>) {
        self.dffs.insert(name.into());
    }

    pub fn is_dff(&self, name: &str) -> bool {
        self.dffs.contains(name)
    }

    pub fn dff_has_struct_member(&self, dff_name: &str, member: &str) -> bool {
        let Some(info) = self.locals.get(&vec![dff_name.to_owned(), "q".to_owned()]) else {
            return false;
        };
        let mut width = info.width();
        loop {
            match width {
                Width::Array(_, element) | Width::UnknownArray(element) => width = *element,
                Width::Struct(id) => {
                    return self
                        .struct_type(id)
                        .is_some_and(|st| st.members.iter().any(|m| m.name == member));
                }
                _ => return false,
            }
        }
    }

    pub fn remove_local(&mut self, path: &[String]) -> Option<ExprInfo> {
        self.locals.remove(path)
    }

    pub fn add_param(&mut self, name: impl Into<String>, value: ExprInfo) {
        self.params.insert(name.into(), value);
    }

    pub fn add_port(&mut self, name: impl Into<String>, value: ExprInfo) {
        self.ports.insert(name.into(), value);
    }

    pub fn add_struct(&mut self, struct_type: StructType) {
        self.local_structs.push(struct_type);
    }

    pub fn globals(&self) -> &GlobalScope {
        &self.globals
    }

    pub fn local_structs(&self) -> &[StructType] {
        &self.local_structs
    }
}

impl EvalScope for Scope {
    fn resolve_signal(&self, path: &[String]) -> Option<ExprInfo> {
        self.locals
            .get(path)
            .cloned()
            .or_else(|| {
                if path.len() == 1 {
                    self.params
                        .get(&path[0])
                        .or_else(|| self.ports.get(&path[0]))
                        .cloned()
                } else {
                    None
                }
            })
            .or_else(|| self.globals.resolve_signal(path))
    }

    fn resolve_struct(&self, path: &[String]) -> Option<StructType> {
        if path.len() == 1
            && let Some(struct_type) = self
                .local_structs
                .iter()
                .find(|struct_type| struct_type.name == path[0])
        {
            return Some(struct_type.clone());
        }
        self.globals.resolve_struct(path)
    }

    fn is_sim(&self) -> bool {
        self.simulation
    }

    fn unresolved_signal(&self, path: &[String]) -> Option<(&'static str, String)> {
        let name = path.first()?;
        if path.len() > 1
            && (self.locals.contains_key(std::slice::from_ref(name))
                || self.params.contains_key(name)
                || self.ports.contains_key(name))
        {
            return None;
        }
        if self.dffs.contains(name) {
            if path.len() == 1 || self.dff_has_struct_member(name, &path[1]) {
                return Some((
                    codes::MISSING_DFF_SUFFIX,
                    format!(
                        "DFF '{name}' requires a '.d' or '.q' suffix. Use '{name}.q' to read the DFF's value."
                    ),
                ));
            }
            return Some((
                codes::UNKNOWN_SIGNAL,
                format!(
                    "Unknown member '{}' on DFF '{name}'. Use '{name}.q' to read or '{name}.d' to write a DFF.",
                    path[1]
                ),
            ));
        }
        if path.len() > 1 {
            if self
                .globals
                .global_names
                .iter()
                .any(|global| global == name)
            {
                return Some((
                    codes::UNKNOWN_GLOBAL,
                    format!(
                        "Unknown member '{}' in global '{name}'. Check the spelling or declare it inside 'global {name}'.",
                        path[1]
                    ),
                ));
            }
            if name
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_uppercase())
            {
                return Some((
                    codes::UNKNOWN_GLOBAL,
                    format!(
                        "Unknown global namespace '{name}'. Check the spelling or declare 'global {name}' in a source file."
                    ),
                ));
            }
        }
        Some((
            codes::UNKNOWN_SIGNAL,
            format!(
                "Unknown signal '{name}'. Check the spelling or declare '{name}' as a port, sig, dff, const, or parameter."
            ),
        ))
    }

    fn struct_type(&self, id: u32) -> Option<StructType> {
        self.local_structs
            .iter()
            .find(|struct_type| struct_type.id == id)
            .cloned()
            .or_else(|| self.globals.struct_type(id))
    }
}

#[cfg(test)]
mod tests {
    use crate::eval::EvalScope;
    use crate::global::GlobalScope;
    use crate::value::{Constness, ExprInfo, Value, Width};

    use super::Scope;

    #[test]
    fn lookup_prefers_local_then_parameter_then_port_then_global() {
        let mut globals = GlobalScope::default();
        let global_value = ExprInfo::undefined(Width::Bits(4), Constness::Constant);
        globals.constants.push((
            vec!["Pins".to_owned(), "DATA".to_owned()],
            global_value.clone(),
        ));
        let mut scope = Scope::new(globals);
        scope.add_port(
            "DATA",
            ExprInfo::undefined(Width::Bits(3), Constness::Dynamic),
        );
        scope.add_param(
            "DATA",
            ExprInfo::undefined(Width::Bits(2), Constness::Constant),
        );
        scope.add_local(
            vec!["DATA".to_owned()],
            ExprInfo::new(Value::Undefined(Width::Bits(1)), Constness::Dynamic),
        );

        assert_eq!(
            scope.resolve_signal(&["DATA".to_owned()]).unwrap().width(),
            Width::Bits(1)
        );
        assert_eq!(
            scope.resolve_signal(&["Pins".to_owned(), "DATA".to_owned()]),
            Some(global_value)
        );
    }

    #[test]
    fn unresolved_signal_distinguishes_global_namespaces_members_and_locals() {
        let mut globals = GlobalScope::default();
        globals.global_names.push("Pins".to_owned());
        let mut scope = Scope::new(globals);
        scope.add_local(
            vec!["inst".to_owned()],
            ExprInfo::undefined(Width::Bits(1), Constness::Dynamic),
        );

        assert_eq!(
            scope.unresolved_signal(&["inst".to_owned(), "port".to_owned()]),
            None
        );
        assert_eq!(
            scope.unresolved_signal(&["Pins".to_owned(), "MISSING".to_owned()]),
            Some((
                crate::codes::UNKNOWN_GLOBAL,
                "Unknown member 'MISSING' in global 'Pins'. Check the spelling or declare it inside 'global Pins'.".to_owned()
            ))
        );
        assert_eq!(
            scope.unresolved_signal(&["Ghost".to_owned(), "VAL".to_owned()]),
            Some((
                crate::codes::UNKNOWN_GLOBAL,
                "Unknown global namespace 'Ghost'. Check the spelling or declare 'global Ghost' in a source file.".to_owned()
            ))
        );
        assert_eq!(
            scope.unresolved_signal(&["missing".to_owned()]),
            Some((
                crate::codes::UNKNOWN_SIGNAL,
                "Unknown signal 'missing'. Check the spelling or declare 'missing' as a port, sig, dff, const, or parameter.".to_owned()
            ))
        );
    }

    #[test]
    fn struct_lookup_resolves_local_before_global_and_by_id() {
        use crate::value::{StructMember, StructType};

        let mut globals = GlobalScope::default();
        let global_struct = StructType {
            id: 10,
            name: "Bus.packet".to_owned(),
            members: vec![StructMember {
                name: "data".to_owned(),
                width: Width::Bits(8),
                signed: false,
                scalar: None,
            }],
        };
        globals.structs.push(global_struct.clone());
        let mut scope = Scope::new(globals);
        let local_struct = StructType {
            id: 20,
            name: "packet".to_owned(),
            members: vec![StructMember {
                name: "flag".to_owned(),
                width: Width::Bits(1),
                signed: false,
                scalar: None,
            }],
        };
        scope.add_struct(local_struct.clone());

        assert_eq!(
            scope.resolve_struct(&["packet".to_owned()]),
            Some(local_struct.clone())
        );
        assert_eq!(scope.struct_type(20), Some(local_struct));
        assert_eq!(scope.struct_type(10), Some(global_struct));
        assert_eq!(scope.struct_type(99), None);
    }
}
