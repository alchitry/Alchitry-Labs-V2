use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::PortShape;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestKind {
    #[default]
    Python,
    SystemVerilog,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    Passed,
    Failed,
    Errored,
    Skipped,
    ExpectedFailure,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestReport {
    pub file: PathBuf,
    pub name: String,
    #[serde(default)]
    pub kind: TestKind,
    pub status: TestStatus,
    pub message: Option<String>,
    pub traceback: Option<String>,
    pub location: Option<(PathBuf, u32)>,
    pub sim_time_ps: u64,
    pub wall_ms: u64,
    pub waveform: Option<PathBuf>,
    pub output: String,
    #[serde(default)]
    pub target_module: Option<String>,
    #[serde(default)]
    pub ports: Vec<PortShape>,
    #[serde(default)]
    pub name_map: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSummary {
    pub reports: Vec<TestReport>,
    pub passed: usize,
    pub failed: usize,
    pub errored: usize,
    pub skipped: usize,
}

impl RunSummary {
    pub fn from_reports(reports: Vec<TestReport>) -> Self {
        let mut summary = Self {
            reports,
            ..Self::default()
        };
        for report in &summary.reports {
            match report.status {
                TestStatus::Passed | TestStatus::ExpectedFailure => summary.passed += 1,
                TestStatus::Failed => summary.failed += 1,
                TestStatus::Errored => summary.errored += 1,
                TestStatus::Skipped => summary.skipped += 1,
            }
        }
        summary
    }

    pub fn success(&self) -> bool {
        self.failed == 0 && self.errored == 0
    }
}
