use std::path::PathBuf;

use alchitry_build::{BuildError, StageTarget, stage_sources};
use alchitry_project::Workspace;
use lucid_sv::Translation;

use crate::SimError;

#[derive(Clone, Debug)]
pub struct StagedDesign {
    pub source_directory: PathBuf,
    pub sources: Vec<PathBuf>,
    pub extra_toplevels: Vec<String>,
    pub translation: Translation,
}

pub fn stage(workspace: &mut Workspace, out: impl Into<PathBuf>) -> Result<StagedDesign, SimError> {
    let staged =
        stage_sources(workspace, out.into(), StageTarget::Simulation).map_err(build_error)?;
    Ok(StagedDesign {
        source_directory: staged.source_directory,
        sources: staged.sources,
        extra_toplevels: staged.extra_toplevels,
        translation: staged.translation,
    })
}

fn build_error(error: BuildError) -> SimError {
    SimError::Build(error.to_string())
}
