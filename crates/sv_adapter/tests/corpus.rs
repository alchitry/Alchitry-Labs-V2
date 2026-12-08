use std::path::PathBuf;

use alchitry_diagnostics::{FileId, Severity};
use sv_adapter::{SvOptions, SvSource, analyze};

const CORPUS: &[(&str, &str)] = &[
    (
        "library/components/Memory/simple_dual_port_ram.v",
        include_str!("../../alchitry_library/library/components/Memory/simple_dual_port_ram.v"),
    ),
    (
        "library/components/Memory/simple_ram.v",
        include_str!("../../alchitry_library/library/components/Memory/simple_ram.v"),
    ),
    (
        "library/components/Primitives/bscane2.v",
        include_str!("../../alchitry_library/library/components/Primitives/bscane2.v"),
    ),
    (
        "library/components/Primitives/ibufds.v",
        include_str!("../../alchitry_library/library/components/Primitives/ibufds.v"),
    ),
    (
        "library/components/Primitives/idelayctrl.v",
        include_str!("../../alchitry_library/library/components/Primitives/idelayctrl.v"),
    ),
    (
        "library/components/Primitives/obufds.v",
        include_str!("../../alchitry_library/library/components/Primitives/obufds.v"),
    ),
    (
        "library/components/Primitives/startupe2.v",
        include_str!("../../alchitry_library/library/components/Primitives/startupe2.v"),
    ),
    (
        "library/components/Video/DVI/dvi_clocks.v",
        include_str!("../../alchitry_library/library/components/Video/DVI/dvi_clocks.v"),
    ),
    (
        "library/components/Video/TMDS/serdes_ddr_10_to_1.v",
        include_str!("../../alchitry_library/library/components/Video/TMDS/serdes_ddr_10_to_1.v"),
    ),
    (
        "library/components/Video/TMDS/serdes_ddr_1_to_10.v",
        include_str!("../../alchitry_library/library/components/Video/TMDS/serdes_ddr_1_to_10.v"),
    ),
    (
        "library/primitives/xilinx_7series/stubs.v",
        include_str!("../../alchitry_library/library/primitives/xilinx_7series/stubs.v"),
    ),
    (
        "library/primitives/ice40/stubs.v",
        include_str!("../../alchitry_library/library/primitives/ice40/stubs.v"),
    ),
];

#[test]
fn upstream_sv_corpus_has_no_errors() {
    let sources: Vec<_> = CORPUS
        .iter()
        .enumerate()
        .map(|(index, (path, text))| SvSource {
            file: FileId(index as u32),
            path: PathBuf::from(path),
            text: (*text).to_owned(),
        })
        .collect();
    let analysis = analyze(&sources, &[], &SvOptions::default());
    let errors: Vec<_> = analysis
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect();

    let errors: Vec<_> = errors
        .iter()
        .map(|diagnostic| {
            format!(
                "{} {} {:?} {:?}",
                diagnostic.code, diagnostic.message, diagnostic.file, diagnostic.range
            )
        })
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
}
