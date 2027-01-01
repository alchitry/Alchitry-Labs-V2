//! Per-file content-hash cache for `astli` CST waiver parsing and tree-layer linting.

use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::PathBuf,
    sync::Arc,
};

use alchitry_diagnostics::{Diagnostic, FileId, Label, Origin, Severity};
use astli::{
    lint::{Config, Waivers, lint},
    parse::SyntaxTree,
    text::{Diagnostic as AstDiagnostic, Origins},
};
use text_size::TextRange;

use crate::{
    SvDiagnosticFix, SvOptions, SvSource, SvTextEdit, convert_diagnostic, extract_diagnostic_fix,
};

/// Content-hash-keyed cache of per-file CST waivers and tree-layer lint results
/// so single-file edits avoid reparsing unchanged files during linting.
#[derive(Clone, Debug, Default)]
pub struct SvLintCache {
    entries: HashMap<PathBuf, CachedSvTreeLint>,
    hits: usize,
    misses: usize,
}

impl SvLintCache {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn stats(&self) -> (usize, usize) {
        (self.hits, self.misses)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.hits = 0;
        self.misses = 0;
    }
}

#[derive(Clone, Debug)]
struct CachedSvTreeLint {
    content_hash: u64,
    text_len: usize,
    text: Arc<str>,
    is_testbench: bool,
    waivers: Waivers,
    diagnostics: Vec<CachedFileDiagnostic>,
    fixes: Vec<CachedFileFix>,
}

#[derive(Clone, Debug)]
struct CachedFileDiagnostic {
    severity: Severity,
    code: &'static str,
    message: String,
    range: TextRange,
    labels: Vec<(TextRange, String)>,
    notes: Vec<String>,
}

#[derive(Clone, Debug)]
struct CachedFileFix {
    code: &'static str,
    range: TextRange,
    message: String,
    edits: Vec<(TextRange, String)>,
}

fn hash_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Runs CST waiver parsing and tree-layer linting across `sources`, reusing cached
/// results for files whose content and testbench classification have not changed.
///
/// Returns per-source `Waivers` indexed by position in `sources` so the design-level
/// `astli::lint::Linter` pass can reuse them without reparsing the CST.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_cached_tree_lints(
    sources: &[SvSource],
    options: &SvOptions,
    source_by_path: &HashMap<PathBuf, FileId>,
    config: &Config,
    testbench_config: &Config,
    mut lint_cache: Option<&mut SvLintCache>,
    diagnostics: &mut Vec<Diagnostic>,
    diagnostic_fixes: &mut Vec<SvDiagnosticFix>,
) -> Vec<Option<Waivers>> {
    let mut waivers_by_index: Vec<Option<Waivers>> = vec![None; sources.len()];
    let mut live_paths = HashSet::new();

    for (index, source) in sources.iter().enumerate() {
        if options.skip_diagnostics_files.contains(&source.file) {
            continue;
        }
        live_paths.insert(source.path.clone());
        let is_testbench = options.testbench_files.contains(&source.file);
        let active_config = if is_testbench {
            testbench_config
        } else {
            config
        };
        let content_hash = hash_text(&source.text);
        let text_len = source.text.len();

        let cached_hit = lint_cache.as_deref().and_then(|cache| {
            let entry = cache.entries.get(&source.path)?;
            (entry.content_hash == content_hash
                && entry.text_len == text_len
                && entry.is_testbench == is_testbench
                && entry.text.as_ref() == source.text.as_str())
            .then(|| entry.clone())
        });

        if let Some(entry) = cached_hit {
            if let Some(cache) = lint_cache.as_deref_mut() {
                cache.hits += 1;
            }
            emit_cached_tree_lint(&entry, source.file, diagnostics, diagnostic_fixes);
            waivers_by_index[index] = Some(entry.waivers);
        } else {
            if let Some(cache) = lint_cache.as_deref_mut() {
                cache.misses += 1;
            }
            let tree = SyntaxTree::parse(source.path.clone(), source.text.clone());
            let origins = tree.origins();
            let (waivers, invalid_waivers) = Waivers::read(&tree);
            let mut cached_diags = Vec::new();
            let mut cached_fixes = Vec::new();

            for diagnostic in invalid_waivers {
                collect_tree_diagnostic(
                    diagnostic,
                    origins,
                    source_by_path,
                    source.file,
                    &mut cached_diags,
                    &mut cached_fixes,
                );
            }
            for diagnostic in lint(&tree, &waivers, active_config) {
                collect_tree_diagnostic(
                    diagnostic,
                    origins,
                    source_by_path,
                    source.file,
                    &mut cached_diags,
                    &mut cached_fixes,
                );
            }
            let entry = CachedSvTreeLint {
                content_hash,
                text_len,
                text: Arc::from(source.text.as_str()),
                is_testbench,
                waivers: waivers.clone(),
                diagnostics: cached_diags,
                fixes: cached_fixes,
            };
            emit_cached_tree_lint(&entry, source.file, diagnostics, diagnostic_fixes);
            if let Some(cache) = lint_cache.as_deref_mut() {
                cache.entries.insert(source.path.clone(), entry);
            }
            waivers_by_index[index] = Some(waivers);
        }
    }

    if let Some(cache) = lint_cache {
        cache.entries.retain(|path, _| live_paths.contains(path));
    }

    waivers_by_index
}

fn collect_tree_diagnostic(
    diagnostic: AstDiagnostic,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
    fallback: FileId,
    cached_diags: &mut Vec<CachedFileDiagnostic>,
    cached_fixes: &mut Vec<CachedFileFix>,
) {
    let converted = convert_diagnostic(&diagnostic, origins, source_by_path, fallback);
    if let Some(fix) = extract_diagnostic_fix(&diagnostic, &converted, origins, source_by_path)
        && fix.edits.iter().all(|edit| edit.file == fallback)
    {
        cached_fixes.push(CachedFileFix {
            code: fix.code,
            range: fix.range,
            message: fix.message,
            edits: fix
                .edits
                .into_iter()
                .map(|edit| (edit.range, edit.replacement))
                .collect(),
        });
    }
    cached_diags.push(CachedFileDiagnostic {
        severity: converted.severity,
        code: converted.code,
        message: converted.message,
        range: converted.range,
        labels: converted
            .labels
            .into_iter()
            .map(|label| (label.range, label.message))
            .collect(),
        notes: converted.notes,
    });
}

fn emit_cached_tree_lint(
    entry: &CachedSvTreeLint,
    file: FileId,
    diagnostics: &mut Vec<Diagnostic>,
    diagnostic_fixes: &mut Vec<SvDiagnosticFix>,
) {
    for diag in &entry.diagnostics {
        diagnostics.push(Diagnostic {
            severity: diag.severity,
            code: diag.code,
            message: diag.message.clone(),
            file,
            range: diag.range,
            labels: diag
                .labels
                .iter()
                .map(|(range, message)| Label {
                    file,
                    range: *range,
                    message: message.clone(),
                })
                .collect(),
            notes: diag.notes.clone(),
            origin: Origin::SystemVerilog,
        });
    }
    for fix in &entry.fixes {
        diagnostic_fixes.push(SvDiagnosticFix {
            code: fix.code,
            file,
            range: fix.range,
            message: fix.message.clone(),
            edits: fix
                .edits
                .iter()
                .map(|(range, replacement)| SvTextEdit {
                    file,
                    range: *range,
                    replacement: replacement.clone(),
                })
                .collect(),
        });
    }
}
