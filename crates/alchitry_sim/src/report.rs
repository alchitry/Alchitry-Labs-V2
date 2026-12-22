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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{RunSummary, TestKind, TestReport, TestStatus};

    fn report(name: &str, status: TestStatus) -> TestReport {
        TestReport {
            file: PathBuf::from("tests/demo.py"),
            name: name.to_owned(),
            kind: TestKind::Python,
            status,
            message: None,
            traceback: None,
            location: None,
            sim_time_ps: 0,
            wall_ms: 0,
            waveform: None,
            output: String::new(),
            target_module: None,
            ports: Vec::new(),
            name_map: None,
        }
    }

    #[test]
    fn run_summary_aggregates_all_test_statuses_and_computes_success() {
        let empty = RunSummary::from_reports(Vec::new());
        assert_eq!(empty.passed, 0);
        assert_eq!(empty.failed, 0);
        assert_eq!(empty.errored, 0);
        assert_eq!(empty.skipped, 0);
        assert!(empty.success());

        let passing = RunSummary::from_reports(vec![
            report("a", TestStatus::Passed),
            report("b", TestStatus::ExpectedFailure),
            report("c", TestStatus::Skipped),
        ]);
        assert_eq!(passing.passed, 2);
        assert_eq!(passing.failed, 0);
        assert_eq!(passing.errored, 0);
        assert_eq!(passing.skipped, 1);
        assert!(passing.success());

        let with_failure = RunSummary::from_reports(vec![
            report("a", TestStatus::Passed),
            report("b", TestStatus::Failed),
        ]);
        assert_eq!(with_failure.passed, 1);
        assert_eq!(with_failure.failed, 1);
        assert!(!with_failure.success());

        let with_error = RunSummary::from_reports(vec![
            report("a", TestStatus::Skipped),
            report("b", TestStatus::Errored),
        ]);
        assert_eq!(with_error.errored, 1);
        assert_eq!(with_error.skipped, 1);
        assert!(!with_error.success());

        let all_five = RunSummary::from_reports(vec![
            report("p", TestStatus::Passed),
            report("f", TestStatus::Failed),
            report("e", TestStatus::Errored),
            report("s", TestStatus::Skipped),
            report("x", TestStatus::ExpectedFailure),
        ]);
        assert_eq!(all_five.passed, 2);
        assert_eq!(all_five.failed, 1);
        assert_eq!(all_five.errored, 1);
        assert_eq!(all_five.skipped, 1);
        assert!(!all_five.success());
    }
}
