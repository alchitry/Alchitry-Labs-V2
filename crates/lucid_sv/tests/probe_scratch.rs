use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use lucid_analysis::{AnalysisDatabase, Project, SourceFile};

#[test]
fn scratch_probe() {
    let db = AnalysisDatabase::default();
    let text = "module probe #(A = 4b1011, B = 8hF0, C = 3, N = 2) (input x[4], output y[4]) {\n    const C0 = A + B\n    const C1 = A * B\n    const C2 = A - B\n    const C3 = -A\n    const C4 = A << N\n    const C5 = c{A, B}\n    const C6 = N x{A}\n    const C7 = A > B ? A : B\n    const C8 = |A\n    const C9 = $clog2(B)\n    const C10 = $resize(A, 6)\n    const C11 = A[1:0]\n    const C12 = $signed(A) >>> 1\n    const C13 = A == 4b1011\n    const C14 = ~A\n    const C15 = B / C\n    const C16 = $width(B)\n    sig s[A] = x\n    always { y = x }\n}\n";
    let source = SourceFile::new(&db, FileId(1), PathBuf::from("probe.luc"), text.to_owned());
    let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);
    let translated = lucid_sv::translate(&db, project);
    println!("{:#?}", translated.diagnostics);
    for file in &translated.files {
        println!("{}", file.text);
    }
    let analysis = sv_adapter::analyze(
        &translated
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| sv_adapter::SvSource {
                file: FileId(100 + i as u32),
                path: PathBuf::from(&f.name),
                text: f.text.clone(),
            })
            .collect::<Vec<_>>(),
        &[],
        &sv_adapter::SvOptions::default(),
    );
    println!("{:#?}", analysis.diagnostics);
    for module in &analysis.modules {
        for p in &module.params {
            let bits = p.default.as_ref().map(|b| {
                (
                    b.bits.len(),
                    b.bits.iter().rev().map(|x| if *x { '1' } else { '0' }).collect::<String>(),
                    b.signed,
                )
            });
            println!("{} local={} {:?}", p.name, p.local, bits);
        }
    }
}
