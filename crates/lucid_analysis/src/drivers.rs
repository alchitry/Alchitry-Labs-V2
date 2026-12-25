use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::{Diagnostic, Label, Origin, Severity};
use salsa::Accumulator as _;
use text_size::{TextRange, TextSize};

use crate::check::{ModuleFacts, SignalAccess, SignalFact, SignalKind, check_module};
use crate::db::{Db, Diagnostics, ModuleId, Project};
use crate::signature::default_env;

#[salsa::tracked]
pub fn module_drivers<'db>(db: &'db dyn Db, project: Project, module: ModuleId<'db>) {
    let file = module.file(db);
    if project.extern_files(db).contains(&file) {
        return;
    }
    let env = *default_env(db, project, module);
    let facts = check_module(db, project, module, env);
    analyze_facts(db, file.id(db), facts);
}

fn analyze_facts(db: &dyn Db, file: alchitry_diagnostics::FileId, facts: &ModuleFacts) {
    let mut reads = HashMap::<&str, Vec<&SignalAccess>>::new();
    let mut writes = HashMap::<&str, Vec<&SignalAccess>>::new();
    for read in &facts.reads {
        reads.entry(&read.name).or_default().push(read);
    }
    for write in &facts.writes {
        writes.entry(&write.name).or_default().push(write);
    }

    check_multiple_drivers(db, file, &writes);
    for signal in &facts.signals {
        let signal_reads = reads
            .get(signal.name.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let signal_writes = writes
            .get(signal.name.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        match signal.kind {
            SignalKind::Input if signal_reads.is_empty() => emit(
                db,
                file,
                range_of(signal),
                Severity::Warning,
                crate::codes::INPUT_NEVER_READ,
                format!("Input '{}' is never read", signal.name),
                Vec::new(),
            ),
            SignalKind::Output if signal_writes.is_empty() => emit(
                db,
                file,
                range_of(signal),
                Severity::Error,
                crate::codes::OUTPUT_NEVER_DRIVEN,
                format!("Output '{}' is never driven", signal.name),
                Vec::new(),
            ),
            SignalKind::InOut | SignalKind::InstanceInOut => {
                if !signal.connected {
                    emit(
                        db,
                        file,
                        range_of(signal),
                        Severity::Warning,
                        crate::codes::INOUT_NOT_CONNECTED,
                        format!("Inout '{}' is not connected", signal.name),
                        Vec::new(),
                    );
                }
                if signal_reads.is_empty() {
                    emit(
                        db,
                        file,
                        range_of(signal),
                        Severity::Warning,
                        crate::codes::INOUT_NEVER_READ,
                        format!("Inout '{}' is never read", signal.name),
                        Vec::new(),
                    );
                }
                if signal_writes.is_empty() {
                    emit(
                        db,
                        file,
                        range_of(signal),
                        Severity::Error,
                        crate::codes::INOUT_NEVER_DRIVEN,
                        format!("Inout '{}' is never driven", signal.name),
                        Vec::new(),
                    );
                }
            }
            SignalKind::Sig => {
                if !signal_reads.is_empty() && signal_writes.is_empty() {
                    emit(
                        db,
                        file,
                        range_of(signal),
                        Severity::Error,
                        crate::codes::SIGNAL_NO_DRIVER,
                        format!("Signal '{}' is read but has no driver", signal.name),
                        Vec::new(),
                    );
                }
                if signal_reads.is_empty() {
                    emit(
                        db,
                        file,
                        range_of(signal),
                        Severity::Warning,
                        crate::codes::SIGNAL_NEVER_READ,
                        format!("Signal '{}' is never read", signal.name),
                        Vec::new(),
                    );
                }
            }
            SignalKind::Var => {
                if signal_reads.is_empty() && signal_writes.is_empty() {
                    emit(
                        db,
                        file,
                        range_of(signal),
                        Severity::Warning,
                        crate::codes::SIGNAL_NEVER_READ,
                        format!("Variable '{}' is never used", signal.name),
                        Vec::new(),
                    );
                } else if signal_reads.is_empty() {
                    emit(
                        db,
                        file,
                        range_of(signal),
                        Severity::Warning,
                        crate::codes::SIGNAL_NEVER_READ,
                        format!("Variable '{}' is never read", signal.name),
                        Vec::new(),
                    );
                }
            }
            SignalKind::Mem => {
                if signal_reads.is_empty() && signal_writes.is_empty() {
                    emit(
                        db,
                        file,
                        range_of(signal),
                        Severity::Warning,
                        crate::codes::SIGNAL_NEVER_READ,
                        format!("Memory '{}' is never accessed", signal.name),
                        Vec::new(),
                    );
                }
            }
            SignalKind::Const if signal_reads.is_empty() => emit(
                db,
                file,
                range_of(signal),
                Severity::Warning,
                crate::codes::CONST_NEVER_USED,
                format!("Const '{}' is never used", signal.name),
                Vec::new(),
            ),
            SignalKind::DffD if signal_writes.is_empty() => emit(
                db,
                file,
                range_of(signal),
                Severity::Error,
                crate::codes::DFF_D_NEVER_DRIVEN,
                format!("DFF d signal '{}' is never driven", signal.name),
                Vec::new(),
            ),
            SignalKind::DffQ if signal_reads.is_empty() => emit(
                db,
                file,
                range_of(signal),
                Severity::Warning,
                crate::codes::DFF_Q_NEVER_READ,
                format!("DFF q signal '{}' is never read", signal.name),
                Vec::new(),
            ),
            SignalKind::InstanceOutput if !signal.connected => emit(
                db,
                file,
                range_of(signal),
                Severity::Warning,
                crate::codes::INSTANCE_OUTPUT_UNCONNECTED,
                format!("Instance output '{}' is not connected", signal.name),
                Vec::new(),
            ),
            _ => {}
        }
    }

    for flow in &facts.always {
        for latch in &flow.latches {
            emit(
                db,
                file,
                range_of_access(latch),
                Severity::Error,
                crate::codes::LATCH_IN_ALWAYS,
                format!(
                    "Signal '{}' is not driven on every path of its always block",
                    latch.name
                ),
                Vec::new(),
            );
        }
        for partial in &flow.partial_driving {
            emit(
                db,
                file,
                range_of_access(&partial.access),
                Severity::Error,
                crate::codes::PARTIAL_DRIVER,
                format!(
                    "Signal '{}' is only partially driven (mask: {})",
                    partial.access.name, partial.mask
                ),
                Vec::new(),
            );
        }
        for read in &flow.read_before_write {
            emit(
                db,
                file,
                range_of_access(read),
                Severity::Error,
                crate::codes::READ_BEFORE_WRITE,
                format!(
                    "Signal '{}' is read before it is written in its always block",
                    read.name
                ),
                Vec::new(),
            );
        }
    }
}

fn check_multiple_drivers(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    writes: &HashMap<&str, Vec<&SignalAccess>>,
) {
    for (name, writes) in writes {
        let mut sources = HashSet::new();
        let mut first = None;
        for write in writes {
            if write.source == 0 {
                continue;
            }
            if sources.insert(write.source) {
                if let Some(first) = first {
                    emit(
                        db,
                        file,
                        range_of_access(write),
                        Severity::Error,
                        crate::codes::MULTIPLE_DRIVERS,
                        format!("Signal '{name}' has multiple drivers"),
                        vec![Label {
                            file,
                            range: range_of_access(first),
                            message: "previously driven here".to_owned(),
                        }],
                    );
                } else {
                    first = Some(*write);
                }
            }
        }
    }
}

fn range_of(signal: &SignalFact) -> TextRange {
    TextRange::new(TextSize::from(signal.start), TextSize::from(signal.end))
}

fn range_of_access(access: &SignalAccess) -> TextRange {
    TextRange::new(TextSize::from(access.start), TextSize::from(access.end))
}

fn emit(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    range: TextRange,
    severity: Severity,
    code: &'static str,
    message: String,
    labels: Vec<Label>,
) {
    Diagnostics(Diagnostic {
        severity,
        code,
        message,
        file,
        range,
        labels,
        notes: Vec::new(),
        origin: Origin::LucidSemantic,
    })
    .accumulate(db);
}
