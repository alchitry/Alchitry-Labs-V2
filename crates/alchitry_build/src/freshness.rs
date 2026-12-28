use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use alchitry_boards::Board;
use alchitry_project::{FileRole, IpCoreInfo, ProjectInfo};

use crate::{
    runner::{board_bitstream_path, sanitized_board_name},
    stage::{is_absolute_reference, resolve_relative_reference, xci_file_references},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitstreamStatus {
    /// No built bitstream exists for the project's currently selected board (or no board is selected).
    Missing,
    /// The built bitstream exists and is up to date with all project build inputs.
    Fresh,
    /// The built bitstream exists, but one or more project build inputs are missing or newer than the build.
    Stale,
}

pub(crate) fn build_meta_path(build_dir: impl AsRef<Path>, board: Board) -> PathBuf {
    build_dir
        .as_ref()
        .join(format!("{}.build_meta.json", sanitized_board_name(board)))
}

#[derive(Clone, Debug, PartialEq)]
pub struct BuildTimingMeta {
    pub status: crate::TimingStatus,
    pub constraints_met: bool,
    pub wns_ns: Option<f64>,
    pub whs_ns: Option<f64>,
    pub failing_endpoints: Option<u32>,
}

pub fn read_build_timing_meta(
    build_dir: impl AsRef<Path>,
    board: Board,
) -> Option<BuildTimingMeta> {
    let build_dir = build_dir.as_ref();
    let bitstream_path = board_bitstream_path(build_dir, board);
    let bitstream_meta = fs::metadata(&bitstream_path).ok()?;
    if !bitstream_meta.is_file() {
        return None;
    }
    let bitstream_mtime = bitstream_meta.modified().ok()?;
    let value = read_matching_build_meta(build_dir, board, bitstream_meta.len(), bitstream_mtime)?;
    let status_str = value.get("timing_status")?.as_str()?;
    let status = match status_str {
        "met" => crate::TimingStatus::Met,
        "met_with_warning" => crate::TimingStatus::MetWithWarning,
        "failed" => crate::TimingStatus::Failed,
        _ => crate::TimingStatus::Unknown,
    };
    let constraints_met = value
        .get("timing_met")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or_else(|| status.is_met());
    Some(BuildTimingMeta {
        status,
        constraints_met,
        wns_ns: value.get("wns_ns").and_then(serde_json::Value::as_f64),
        whs_ns: value.get("whs_ns").and_then(serde_json::Value::as_f64),
        failing_endpoints: value
            .get("failing_endpoints")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok()),
    })
}

#[cfg(test)]
pub(crate) fn write_build_meta(
    build_dir: &Path,
    board: Board,
    bitstream_path: &Path,
    started_at: SystemTime,
) {
    write_build_meta_with_timing(build_dir, board, bitstream_path, started_at, None);
}

pub(crate) fn write_build_meta_with_timing(
    build_dir: &Path,
    board: Board,
    bitstream_path: &Path,
    started_at: SystemTime,
    timing: Option<&crate::TimingSummary>,
) {
    let Ok(bitstream_meta) = fs::metadata(bitstream_path) else {
        return;
    };
    let Ok(bitstream_mtime) = bitstream_meta.modified() else {
        return;
    };
    let Ok(bitstream_since_epoch) = bitstream_mtime.duration_since(UNIX_EPOCH) else {
        return;
    };
    let Ok(started_since_epoch) = started_at.duration_since(UNIX_EPOCH) else {
        return;
    };
    let mut payload = serde_json::json!({
        "bin_len": bitstream_meta.len(),
        "bin_mtime_secs": bitstream_since_epoch.as_secs(),
        "bin_mtime_nanos": bitstream_since_epoch.subsec_nanos(),
        "started_secs": started_since_epoch.as_secs(),
        "started_nanos": started_since_epoch.subsec_nanos(),
    });
    if let Some(timing) = timing
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert(
            "timing_status".to_owned(),
            serde_json::Value::String(timing.status.as_str().to_owned()),
        );
        obj.insert(
            "timing_met".to_owned(),
            serde_json::Value::Bool(timing.constraints_met),
        );
        if let Some(wns) = timing.wns_ns {
            obj.insert("wns_ns".to_owned(), serde_json::json!(wns));
        }
        if let Some(whs) = timing.whs_ns() {
            obj.insert("whs_ns".to_owned(), serde_json::json!(whs));
        }
        obj.insert(
            "failing_endpoints".to_owned(),
            serde_json::json!(timing.total_failing_endpoints()),
        );
    }
    if let Ok(text) = serde_json::to_string(&payload) {
        let _ = fs::write(build_meta_path(build_dir, board), text);
    }
}

fn read_matching_build_meta(
    build_dir: &Path,
    board: Board,
    bitstream_len: u64,
    bitstream_mtime: SystemTime,
) -> Option<serde_json::Value> {
    let bitstream_since_epoch = bitstream_mtime.duration_since(UNIX_EPOCH).ok()?;
    let text = fs::read_to_string(build_meta_path(build_dir, board)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let recorded_len = value.get("bin_len")?.as_u64()?;
    let recorded_secs = value.get("bin_mtime_secs")?.as_u64()?;
    let recorded_nanos = u32::try_from(value.get("bin_mtime_nanos")?.as_u64()?).ok()?;
    if recorded_len != bitstream_len
        || recorded_secs != bitstream_since_epoch.as_secs()
        || recorded_nanos != bitstream_since_epoch.subsec_nanos()
    {
        return None;
    }
    Some(value)
}

fn read_matching_build_start(
    build_dir: &Path,
    board: Board,
    bitstream_len: u64,
    bitstream_mtime: SystemTime,
) -> Option<SystemTime> {
    let value = read_matching_build_meta(build_dir, board, bitstream_len, bitstream_mtime)?;
    let started_secs = value.get("started_secs")?.as_u64()?;
    let started_nanos = u32::try_from(value.get("started_nanos")?.as_u64()?).ok()?;
    UNIX_EPOCH.checked_add(Duration::new(started_secs, started_nanos))
}

/// Checks whether the built bitstream (`.bit` for Artix-7, `.bin` for iCE40) for the project's
/// board is missing, fresh, or stale.
pub fn bitstream_status(info: &ProjectInfo, build_dir: impl AsRef<Path>) -> BitstreamStatus {
    let Some(board) = info.board else {
        return BitstreamStatus::Missing;
    };
    let build_dir = build_dir.as_ref();
    let bitstream_path = board_bitstream_path(build_dir, board);
    let Ok(bitstream_meta) = fs::metadata(&bitstream_path) else {
        return BitstreamStatus::Missing;
    };
    if !bitstream_meta.is_file() {
        return BitstreamStatus::Missing;
    }
    let Ok(bitstream_mtime) = bitstream_meta.modified() else {
        return BitstreamStatus::Stale;
    };
    let reference_time =
        read_matching_build_start(build_dir, board, bitstream_meta.len(), bitstream_mtime)
            .map_or(bitstream_mtime, |started| bitstream_mtime.min(started));

    if is_input_newer_or_missing(&info.path, reference_time) {
        return BitstreamStatus::Stale;
    }

    let debug_sidecar = alchitry_project::DebugConfig::sidecar_path(&info.path);
    if debug_sidecar.is_file() {
        if is_input_newer_or_missing(&debug_sidecar, reference_time) {
            return BitstreamStatus::Stale;
        }
    } else if build_dir.join(crate::DEBUG_MANIFEST_FILE).is_file() {
        return BitstreamStatus::Stale;
    }

    for file in &info.files {
        if matches!(
            file.role,
            FileRole::Test | FileRole::Primitive | FileRole::Library
        ) {
            continue;
        }
        if is_virtual_path(&file.path) {
            continue;
        }
        if is_input_newer_or_missing(&file.path, reference_time) {
            return BitstreamStatus::Stale;
        }
    }

    for core in &info.ip_cores {
        if is_ip_core_stale(core, reference_time) {
            return BitstreamStatus::Stale;
        }
    }

    BitstreamStatus::Fresh
}

/// Returns `true` when a built bitstream exists for the project's board and is older than one or
/// more build inputs.
pub fn is_bitstream_stale(info: &ProjectInfo, build_dir: impl AsRef<Path>) -> bool {
    bitstream_status(info, build_dir) == BitstreamStatus::Stale
}

fn is_virtual_path(path: &Path) -> bool {
    path.to_string_lossy().starts_with("alchitry-component:")
}

fn is_input_newer_or_missing(path: &Path, reference_time: SystemTime) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return true;
    };
    let Ok(modified) = metadata.modified() else {
        return true;
    };
    modified > reference_time
}

fn is_ip_core_stale(core: &IpCoreInfo, reference_time: SystemTime) -> bool {
    if let Some(xci) = &core.xci {
        if is_input_newer_or_missing(xci, reference_time) {
            return true;
        }
        if let Some(source_directory) = xci.parent().filter(|parent| {
            parent.file_name() == xci.file_stem() || parent.file_name() == Some(core.name.as_ref())
        }) && directory_has_newer_file(source_directory, reference_time)
        {
            return true;
        }
        if let (Some(source_directory), Ok(xci_text)) = (xci.parent(), fs::read_to_string(xci)) {
            for reference in xci_file_references(&xci_text) {
                if is_absolute_reference(&reference) {
                    continue;
                }
                let referenced = resolve_relative_reference(source_directory, &reference);
                if referenced.is_file() && is_input_newer_or_missing(&referenced, reference_time) {
                    return true;
                }
            }
        }
    }

    for file in &core.files {
        if is_virtual_path(file) {
            continue;
        }
        if is_input_newer_or_missing(file, reference_time) {
            return true;
        }
    }

    false
}

fn directory_has_newer_file(directory: &Path, reference_time: SystemTime) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if matches!(
            name.to_str(),
            Some(".Xil" | "managed_ip_project" | "ip_user_files")
        ) {
            continue;
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if directory_has_newer_file(&path, reference_time) {
                return true;
            }
        } else if path.is_file() && is_input_newer_or_missing(&path, reference_time) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use alchitry_boards::Board;
    use alchitry_diagnostics::FileId;
    use alchitry_library::ComponentLibrary;
    use alchitry_project::{FileRole, IpCoreInfo, Language, ProjectFileInfo, Workspace};

    use super::{
        BitstreamStatus, bitstream_status, build_meta_path, is_bitstream_stale, is_ip_core_stale,
        write_build_meta,
    };
    use crate::board_bitstream_path;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-build-freshness-test-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn time_at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn set_mtime(path: &Path, time: SystemTime) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    fn setup_project(root: &Path) -> (alchitry_project::ProjectInfo, PathBuf) {
        fs::create_dir_all(root.join("source")).unwrap();
        fs::create_dir_all(root.join("constraint")).unwrap();
        fs::create_dir_all(root.join("tests")).unwrap();
        let top = root.join("source/top.luc");
        let acf = root.join("constraint/alchitry.acf");
        let test = root.join("tests/test_top.py");
        let alp = root.join("project.alp");
        fs::write(&top, "module top (input clk) {}\n").unwrap();
        fs::write(&acf, "pin clk CLOCK;\n").unwrap();
        fs::write(&test, "def test_smoke(): pass\n").unwrap();
        fs::write(
            &alp,
            r#"{"project":{"type":"V1.3","projectName":"Freshness","board":"Alchitry Au","sourceFiles":[{"file":{"type":"DiskFile","path":"source/top.luc"},"top":true}],"constraintFiles":[{"file":{"type":"DiskFile","path":"constraint/alchitry.acf"}}],"testFiles":[{"file":{"type":"DiskFile","path":"tests/test_top.py"}}]}}"#,
        )
        .unwrap();
        for file in [&top, &acf, &test, &alp] {
            set_mtime(file, time_at(1_700_000_000));
        }
        let mut workspace = Workspace::new();
        let info = workspace.load_project(
            &alp,
            fs::read_to_string(&alp).unwrap(),
            &ComponentLibrary::default(),
        );
        (info, root.join("build"))
    }

    fn write_bin(build_dir: &Path, board: Board, mtime: SystemTime) -> PathBuf {
        let bitstream = board_bitstream_path(build_dir, board);
        fs::create_dir_all(bitstream.parent().unwrap()).unwrap();
        fs::write(&bitstream, b"bitstream").unwrap();
        set_mtime(&bitstream, mtime);
        bitstream
    }

    #[test]
    fn missing_and_fresh_bitstream_statuses_are_detected() {
        let dir = TestDir::new();
        let (mut info, build_dir) = setup_project(&dir.0);

        assert_eq!(
            bitstream_status(&info, &build_dir),
            BitstreamStatus::Missing
        );
        assert!(!is_bitstream_stale(&info, &build_dir));

        let au_bit = write_bin(&build_dir, Board::Au, time_at(1_700_000_100));
        assert_eq!(au_bit.extension().and_then(|e| e.to_str()), Some("bit"));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Fresh);
        assert!(!is_bitstream_stale(&info, &build_dir));

        // iCE40 boards track .bin bitstreams.
        info.board = Some(Board::Cu);
        assert_eq!(
            bitstream_status(&info, &build_dir),
            BitstreamStatus::Missing
        );
        let cu_bin = write_bin(&build_dir, Board::Cu, time_at(1_700_000_100));
        assert_eq!(cu_bin.extension().and_then(|e| e.to_str()), Some("bin"));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Fresh);
    }

    #[test]
    fn missing_board_or_directory_at_bitstream_path_reports_missing() {
        let dir = TestDir::new();
        let (mut info, build_dir) = setup_project(&dir.0);

        let bitstream_as_dir = board_bitstream_path(&build_dir, Board::Au);
        fs::create_dir_all(&bitstream_as_dir).unwrap();
        assert_eq!(
            bitstream_status(&info, &build_dir),
            BitstreamStatus::Missing
        );

        info.board = None;
        assert_eq!(
            bitstream_status(&info, &build_dir),
            BitstreamStatus::Missing
        );
    }

    #[test]
    fn modified_source_file_marks_bitstream_stale() {
        let dir = TestDir::new();
        let (info, build_dir) = setup_project(&dir.0);
        write_bin(&build_dir, Board::Au, time_at(1_700_000_100));

        set_mtime(&dir.0.join("source/top.luc"), time_at(1_700_000_200));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Stale);
    }

    #[test]
    fn modified_constraint_file_marks_bitstream_stale() {
        let dir = TestDir::new();
        let (info, build_dir) = setup_project(&dir.0);
        write_bin(&build_dir, Board::Au, time_at(1_700_000_100));

        set_mtime(
            &dir.0.join("constraint/alchitry.acf"),
            time_at(1_700_000_200),
        );
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Stale);
    }

    #[test]
    fn modified_project_manifest_marks_bitstream_stale() {
        let dir = TestDir::new();
        let (info, build_dir) = setup_project(&dir.0);
        write_bin(&build_dir, Board::Au, time_at(1_700_000_100));

        set_mtime(&dir.0.join("project.alp"), time_at(1_700_000_200));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Stale);
    }

    #[test]
    fn modifying_python_testbench_does_not_mark_bitstream_stale() {
        let dir = TestDir::new();
        let (info, build_dir) = setup_project(&dir.0);
        write_bin(&build_dir, Board::Au, time_at(1_700_000_100));

        set_mtime(&dir.0.join("tests/test_top.py"), time_at(1_700_000_500));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Fresh);
    }

    #[test]
    fn primitive_library_and_virtual_paths_are_skipped_by_freshness_check() {
        let dir = TestDir::new();
        let (mut info, build_dir) = setup_project(&dir.0);
        write_bin(&build_dir, Board::Au, time_at(1_700_000_100));

        info.files.push(ProjectFileInfo {
            id: FileId(100),
            path: dir.0.join("missing_primitive.v"),
            language: Language::SystemVerilog,
            role: FileRole::Primitive,
        });
        info.files.push(ProjectFileInfo {
            id: FileId(101),
            path: dir.0.join("missing_library.luc"),
            language: Language::Lucid,
            role: FileRole::Library,
        });
        info.files.push(ProjectFileInfo {
            id: FileId(102),
            path: PathBuf::from("alchitry-component:reset_conditioner.luc"),
            language: Language::Lucid,
            role: FileRole::Source,
        });

        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Fresh);
    }

    #[test]
    fn deleted_source_file_marks_bitstream_stale() {
        let dir = TestDir::new();
        let (info, build_dir) = setup_project(&dir.0);
        write_bin(&build_dir, Board::Au, time_at(1_700_000_100));

        fs::remove_file(dir.0.join("source/top.luc")).unwrap();
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Stale);
    }

    #[test]
    fn in_flight_source_edit_after_build_start_marks_bitstream_stale() {
        let dir = TestDir::new();
        let (info, build_dir) = setup_project(&dir.0);
        let bin = write_bin(&build_dir, Board::Au, time_at(1_700_000_200));
        write_build_meta(&build_dir, Board::Au, &bin, time_at(1_700_000_100));

        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Fresh);

        set_mtime(&dir.0.join("source/top.luc"), time_at(1_700_000_150));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Stale);
    }

    #[test]
    fn mismatched_build_meta_falls_back_to_bin_mtime() {
        let dir = TestDir::new();
        let (info, build_dir) = setup_project(&dir.0);
        let bin = write_bin(&build_dir, Board::Au, time_at(1_700_000_200));
        write_build_meta(&build_dir, Board::Au, &bin, time_at(1_700_000_100));
        set_mtime(&dir.0.join("source/top.luc"), time_at(1_700_000_150));

        fs::write(&bin, b"replaced bitstream").unwrap();
        set_mtime(&bin, time_at(1_700_000_300));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Fresh);
    }

    #[test]
    fn malformed_build_meta_and_clock_skew_fall_back_safely() {
        let dir = TestDir::new();
        let (info, build_dir) = setup_project(&dir.0);
        let bin = write_bin(&build_dir, Board::Au, time_at(1_700_000_200));

        // Malformed JSON is ignored and falls back to bin mtime.
        fs::write(build_meta_path(&build_dir, Board::Au), "{broken json").unwrap();
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Fresh);
        set_mtime(&dir.0.join("source/top.luc"), time_at(1_700_000_250));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Stale);

        // Clock skew: started_at > bin_mtime clamps reference time to bin_mtime.
        write_build_meta(&build_dir, Board::Au, &bin, time_at(1_700_000_500));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Stale);
        set_mtime(&dir.0.join("source/top.luc"), time_at(1_700_000_150));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Fresh);
    }

    #[test]
    fn modified_ip_core_files_and_references_mark_bitstream_stale() {
        let dir = TestDir::new();
        let root = &dir.0;
        let core_dir = root.join("cores/mig_7series_0");
        let managed_dir = root.join("cores/managed_ip_project");
        fs::create_dir_all(root.join("source")).unwrap();
        fs::create_dir_all(&core_dir).unwrap();
        fs::create_dir_all(&managed_dir).unwrap();
        let top = root.join("source/top.luc");
        let stub = core_dir.join("mig_7series_0_stub.v");
        let xci = core_dir.join("mig_7series_0.xci");
        let prj = managed_dir.join("mig.prj");
        let alp = root.join("project.alp");
        fs::write(&top, "module top () {}\n").unwrap();
        fs::write(&stub, "module mig_7series_0(); endmodule\n").unwrap();
        fs::write(
            &xci,
            r#"{"parameters":{"XML_INPUT_FILE":[{"value":"../managed_ip_project/mig.prj"}]}}"#,
        )
        .unwrap();
        fs::write(&prj, "<Project/>").unwrap();
        fs::write(
            &alp,
            r#"{"project":{"type":"V1.3","projectName":"IpFresh","board":"Alchitry Au","sourceFiles":[{"file":{"type":"DiskFile","path":"source/top.luc"},"top":true}],"ipCores":[{"name":"mig_7series_0","stub":{"type":"DiskFile","path":"cores/mig_7series_0/mig_7series_0_stub.v"},"files":[{"type":"DiskFile","path":"cores/mig_7series_0/mig_7series_0.xci"}]}]}}"#,
        )
        .unwrap();
        for file in [&top, &stub, &xci, &prj, &alp] {
            set_mtime(file, time_at(1_700_000_000));
        }

        let mut workspace = Workspace::new();
        let info = workspace.load_project(
            &alp,
            fs::read_to_string(&alp).unwrap(),
            &ComponentLibrary::default(),
        );
        let build_dir = root.join("build");
        write_bin(&build_dir, Board::Au, time_at(1_700_000_100));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Fresh);

        set_mtime(&prj, time_at(1_700_000_200));
        assert_eq!(bitstream_status(&info, &build_dir), BitstreamStatus::Stale);
    }

    #[test]
    fn is_ip_core_stale_tracks_xci_siblings_and_files_while_ignoring_scratch_and_abs_refs() {
        let dir = TestDir::new();
        let root = &dir.0;
        let core_dir = root.join("cores/clk_wiz_0");
        let nested_dir = core_dir.join("hdl");
        let extra_file = root.join("extra.v");
        let abs_ref = root.join("outside.prj");
        fs::create_dir_all(&nested_dir).unwrap();
        fs::create_dir_all(core_dir.join(".Xil")).unwrap();
        fs::create_dir_all(core_dir.join("managed_ip_project")).unwrap();
        fs::create_dir_all(core_dir.join("ip_user_files")).unwrap();

        let xci = core_dir.join("clk_wiz_0.xci");
        let nested = nested_dir.join("clk.v");
        fs::write(&abs_ref, "outside").unwrap();
        fs::write(
            &xci,
            format!(
                r#"{{"parameters":{{"XML_INPUT_FILE":[{{"value":"{}"}}]}}}}"#,
                abs_ref.display().to_string().replace('\\', "/")
            ),
        )
        .unwrap();
        fs::write(&nested, "module clk; endmodule\n").unwrap();
        fs::write(&extra_file, "module extra; endmodule\n").unwrap();

        let base_time = time_at(1_700_000_000);
        let ref_time = time_at(1_700_000_100);
        let newer_time = time_at(1_700_000_200);
        for file in [&xci, &nested, &extra_file] {
            set_mtime(file, base_time);
        }
        // Absolute reference and Vivado scratch directories are ignored even when newer.
        set_mtime(&abs_ref, newer_time);
        for ignored in [
            core_dir.join(".Xil/tmp.txt"),
            core_dir.join("managed_ip_project/tmp.txt"),
            core_dir.join("ip_user_files/tmp.txt"),
        ] {
            fs::write(&ignored, "ignored").unwrap();
            set_mtime(&ignored, newer_time);
        }

        let core = IpCoreInfo {
            name: "clk_wiz_0".to_owned(),
            stub: None,
            xci: Some(xci.clone()),
            xci_file: None,
            files: vec![
                extra_file.clone(),
                PathBuf::from("alchitry-component:virtual.v"),
            ],
            vlnv: None,
            part: None,
            sim_sources: Vec::new(),
            generated: true,
        };
        assert!(!is_ip_core_stale(&core, ref_time));

        // Modifying a nested sibling marks stale.
        set_mtime(&nested, newer_time);
        assert!(is_ip_core_stale(&core, ref_time));
        set_mtime(&nested, base_time);
        assert!(!is_ip_core_stale(&core, ref_time));

        // Modifying the .xci itself marks stale.
        set_mtime(&xci, newer_time);
        assert!(is_ip_core_stale(&core, ref_time));
        set_mtime(&xci, base_time);
        assert!(!is_ip_core_stale(&core, ref_time));

        // Modifying a file in core.files marks stale.
        set_mtime(&extra_file, newer_time);
        assert!(is_ip_core_stale(&core, ref_time));
    }

    #[test]
    fn read_build_timing_meta_rejects_metadata_when_bitstream_is_replaced() {
        use super::{read_build_timing_meta, write_build_meta_with_timing};
        use crate::{TimingStatus, TimingSummary};

        let dir = TestDir::new();
        let build_dir = dir.0.join("build");
        let bin = write_bin(&build_dir, Board::Au, time_at(1_700_000_200));
        let failed = TimingSummary {
            status: TimingStatus::Failed,
            constraints_met: false,
            wns_ns: Some(-1.2),
            failing_endpoints: Some(3),
            ..TimingSummary::default()
        };
        write_build_meta_with_timing(
            &build_dir,
            Board::Au,
            &bin,
            time_at(1_700_000_100),
            Some(&failed),
        );
        let meta = read_build_timing_meta(&build_dir, Board::Au).expect("matching meta");
        assert_eq!(meta.status, TimingStatus::Failed);
        assert!(!meta.constraints_met);

        // Replacing the bitstream externally invalidates the recorded timing metadata.
        fs::write(&bin, b"externally rebuilt passing bitstream").unwrap();
        set_mtime(&bin, time_at(1_700_000_300));
        assert_eq!(read_build_timing_meta(&build_dir, Board::Au), None);
    }
}
