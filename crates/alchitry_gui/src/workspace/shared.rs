use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use crate::{document::DocumentStore, project::ProjectSession};
use alchitry_diagnostics::{Diagnostic, FileId};

#[derive(Clone)]
pub(crate) struct SharedWorkspace {
    pub(crate) session: Rc<RefCell<Option<ProjectSession>>>,
    pub(crate) documents: Rc<RefCell<DocumentStore>>,
    pub(crate) active_file: Rc<RefCell<Option<FileId>>>,
    pub(crate) generation: Rc<Cell<u64>>,
    pub(crate) diagnostics: Rc<RefCell<Vec<Diagnostic>>>,
    pub(crate) status: Rc<RefCell<String>>,
    pub(crate) job_output: Rc<RefCell<Vec<String>>>,
    pub(crate) editor_line_wrap: Rc<Cell<bool>>,
    pub(crate) build_log_line_wrap: Rc<Cell<bool>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SplitOrientation {
    Horizontal,
    Vertical,
}
