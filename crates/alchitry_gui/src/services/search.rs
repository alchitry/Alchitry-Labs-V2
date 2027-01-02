use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use alchitry_diagnostics::FileId;
use regex::{Regex, RegexBuilder};

use super::document::DocumentStore;

const MAX_SNIPPET_CHARS: usize = 120;
const SNIPPET_CONTEXT_BEFORE: usize = 28;
pub(crate) const MAX_PROJECT_SEARCH_MATCHES: usize = 2_000;
const CANCEL_CHECK_INTERVAL: usize = 64;

#[derive(Clone, Debug)]
pub(crate) struct SearchDocumentSnapshot {
    pub(crate) id: FileId,
    pub(crate) path: PathBuf,
    pub(crate) read_only: bool,
    pub(crate) text: String,
}

pub(crate) fn snapshot_documents(documents: &DocumentStore) -> Vec<SearchDocumentSnapshot> {
    documents
        .iter()
        .map(|doc| SearchDocumentSnapshot {
            id: doc.id,
            path: doc.path.clone(),
            read_only: doc.read_only,
            text: doc.text.clone(),
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct ProjectSearchOptions {
    pub(crate) case_sensitive: bool,
    pub(crate) whole_word: bool,
    pub(crate) regex: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectSearchMatch {
    pub(crate) file: FileId,
    pub(crate) byte_range: Range<usize>,
    pub(crate) line: usize,
    pub(crate) column: usize,
    pub(crate) snippet: String,
    pub(crate) highlight_range: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectFileMatches {
    pub(crate) file: FileId,
    pub(crate) file_name: String,
    pub(crate) display_path: String,
    pub(crate) read_only: bool,
    pub(crate) matches: Vec<ProjectSearchMatch>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProjectSearchResults {
    pub(crate) files: Vec<ProjectFileMatches>,
    pub(crate) total_matches: usize,
    pub(crate) writable_matches: usize,
    pub(crate) truncated: bool,
    pub(crate) error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReplaceAllOutcome {
    pub(crate) replaced_occurrences: usize,
    pub(crate) modified_files: Vec<FileId>,
    pub(crate) skipped_readonly_matches: usize,
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_whole_word_match(text: &str, range: &Range<usize>) -> bool {
    let before_ok = text[..range.start]
        .chars()
        .next_back()
        .is_none_or(|ch| !is_word_char(ch));
    let after_ok = text[range.end..]
        .chars()
        .next()
        .is_none_or(|ch| !is_word_char(ch));
    before_ok && after_ok
}

pub(crate) fn compile_search_regex(
    query: &str,
    options: ProjectSearchOptions,
) -> Result<Option<Regex>, String> {
    if query.is_empty() {
        return Ok(None);
    }
    let pattern = if options.regex {
        query.to_owned()
    } else {
        regex::escape(query)
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .multi_line(options.regex)
        .size_limit(1 << 22)
        .dfa_size_limit(1 << 22)
        .build()
        .map(Some)
        .map_err(|error| error.to_string())
}

fn replacement_for_match(
    text: &str,
    range: &Range<usize>,
    regex: &Regex,
    replacement: &str,
    regex_mode: bool,
) -> String {
    if !regex_mode {
        return replacement.to_owned();
    }
    let captures = regex
        .captures_at(text, range.start)
        .filter(|caps| {
            caps.get(0)
                .is_some_and(|matched| matched.start() == range.start && matched.end() == range.end)
        })
        .or_else(|| regex.captures(&text[range.clone()]));
    captures
        .map(|caps| {
            let mut out = String::new();
            caps.expand(replacement, &mut out);
            out
        })
        .unwrap_or_else(|| replacement.to_owned())
}

pub(crate) fn format_project_relative_path(path: &Path, project_root: Option<&Path>) -> String {
    let raw = path.to_string_lossy();
    if let Some(component_path) = raw.strip_prefix("alchitry-component:/") {
        let trimmed = component_path.trim_start_matches('/');
        return format!("Components/{trimmed}");
    }
    match project_root.and_then(|root| path.strip_prefix(root).ok()) {
        Some(relative) => relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        None => raw.replace('\\', "/"),
    }
}

pub(crate) fn file_display_name(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(component_path) = raw.strip_prefix("alchitry-component:/") {
        return component_path
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(component_path)
            .to_owned();
    }
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| raw.into_owned())
}

fn find_matching_ranges(text: &str, regex: &Regex, whole_word: bool) -> Vec<Range<usize>> {
    regex
        .find_iter(text)
        .map(|matched| matched.range())
        .filter(|range| !whole_word || is_whole_word_match(text, range))
        .collect()
}

fn build_snippet(
    line_text: &str,
    match_start_in_line: usize,
    match_end_in_line: usize,
) -> (String, Range<usize>) {
    let line_text = line_text.strip_suffix('\r').unwrap_or(line_text);
    let trimmed_start = line_text[..match_start_in_line.min(line_text.len())]
        .char_indices()
        .find(|(_, ch)| !ch.is_whitespace())
        .map_or(match_start_in_line.min(line_text.len()), |(idx, _)| idx);
    let trimmed = &line_text[trimmed_start..];
    let rel_start = match_start_in_line
        .saturating_sub(trimmed_start)
        .min(trimmed.len());
    let rel_end = match_end_in_line
        .saturating_sub(trimmed_start)
        .min(trimmed.len());

    // Stop after MAX_SNIPPET_CHARS + 1 characters so megabyte minified lines stay O(1).
    if trimmed.chars().nth(MAX_SNIPPET_CHARS).is_none() {
        return (trimmed.to_owned(), rel_start..rel_end);
    }

    let slice_start = if SNIPPET_CONTEXT_BEFORE == 0 {
        rel_start
    } else {
        trimmed[..rel_start]
            .char_indices()
            .rev()
            .nth(SNIPPET_CONTEXT_BEFORE - 1)
            .map_or(0, |(idx, _)| idx)
    };
    let (slice_end, has_suffix) = match trimmed[slice_start..].char_indices().nth(MAX_SNIPPET_CHARS)
    {
        Some((offset, _)) => (slice_start + offset, true),
        None => (trimmed.len(), false),
    };
    let has_prefix = slice_start > 0;

    let mut snippet = String::with_capacity(
        slice_end.saturating_sub(slice_start) + usize::from(has_prefix || has_suffix) * 4,
    );
    let mut prefix_len = 0usize;
    if has_prefix {
        snippet.push('…');
        prefix_len = '…'.len_utf8();
    }
    snippet.push_str(&trimmed[slice_start..slice_end]);
    if has_suffix {
        snippet.push('…');
    }

    let hl_start = prefix_len + rel_start.saturating_sub(slice_start);
    let hl_end = (prefix_len + rel_end.saturating_sub(slice_start)).min(snippet.len());
    (snippet, hl_start..hl_end.max(hl_start))
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

fn collect_document_matches(
    file: FileId,
    text: &str,
    regex: &Regex,
    whole_word: bool,
    max_matches: usize,
    cancel: Option<&AtomicBool>,
) -> Option<(Vec<ProjectSearchMatch>, bool)> {
    let bytes = text.as_bytes();
    let mut matches = Vec::new();
    let mut scan_pos = 0usize;
    let mut line_idx = 0usize;
    let mut line_start = 0usize;
    let mut cached_line_end: Option<(usize, usize)> = None;
    let mut prev_col: Option<(usize, usize, usize)> = None; // (line_idx, byte_pos, char_col_0based)
    let mut iter_count = 0usize;

    for matched in regex.find_iter(text) {
        iter_count += 1;
        if iter_count.is_multiple_of(CANCEL_CHECK_INTERVAL) && is_cancelled(cancel) {
            return None;
        }
        let byte_range = matched.range();
        if whole_word && !is_whole_word_match(text, &byte_range) {
            continue;
        }
        if matches.len() >= max_matches {
            return Some((matches, true));
        }

        // Advance line index incrementally because regex matches arrive in ascending byte order.
        if byte_range.start > scan_pos {
            let segment = &bytes[scan_pos..byte_range.start];
            for (rel, &byte) in segment.iter().enumerate() {
                if byte == b'\n' {
                    line_idx += 1;
                    line_start = scan_pos + rel + 1;
                }
            }
            scan_pos = byte_range.start;
        }

        let line_end = match cached_line_end {
            Some((cached_start, cached_end)) if cached_start == line_start => cached_end,
            _ => {
                let end = bytes[byte_range.start..]
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(text.len(), |rel| byte_range.start + rel);
                cached_line_end = Some((line_start, end));
                end
            }
        };

        let line_slice = &text[line_start..line_end];
        let match_start_in_line = byte_range.start - line_start;
        let match_end_in_line = byte_range.end.min(line_end).saturating_sub(line_start);
        let column_0 = match prev_col {
            Some((prev_line, prev_byte, prev_chars))
                if prev_line == line_idx && prev_byte <= match_start_in_line =>
            {
                prev_chars + line_slice[prev_byte..match_start_in_line].chars().count()
            }
            _ => line_slice[..match_start_in_line].chars().count(),
        };
        prev_col = Some((line_idx, match_start_in_line, column_0));
        let (snippet, highlight_range) =
            build_snippet(line_slice, match_start_in_line, match_end_in_line);
        matches.push(ProjectSearchMatch {
            file,
            byte_range,
            line: line_idx + 1,
            column: column_0 + 1,
            snippet,
            highlight_range,
        });
    }

    Some((matches, false))
}

struct SearchDocRef<'a> {
    id: FileId,
    path: &'a Path,
    read_only: bool,
    text: &'a str,
}

fn search_doc_refs(
    mut docs: Vec<(SearchDocRef<'_>, String)>,
    query: &str,
    options: ProjectSearchOptions,
    max_matches: usize,
    cancel: Option<&AtomicBool>,
) -> Option<ProjectSearchResults> {
    if is_cancelled(cancel) {
        return None;
    }
    let regex = match compile_search_regex(query, options) {
        Ok(Some(regex)) => regex,
        Ok(None) => return Some(ProjectSearchResults::default()),
        Err(error) => {
            return Some(ProjectSearchResults {
                files: Vec::new(),
                total_matches: 0,
                writable_matches: 0,
                truncated: false,
                error: Some(error),
            });
        }
    };

    // Sort editable project files ahead of read-only components/libraries, then alphabetically.
    docs.sort_by(|(left_doc, left_path), (right_doc, right_path)| {
        left_doc
            .read_only
            .cmp(&right_doc.read_only)
            .then_with(|| left_path.cmp(right_path))
    });

    let mut files = Vec::new();
    let mut total_matches = 0usize;
    let mut writable_matches = 0usize;
    let mut truncated = false;

    for (document, display_path) in docs {
        if is_cancelled(cancel) {
            return None;
        }
        let remaining = max_matches.saturating_sub(total_matches);
        let (matches, file_truncated) = collect_document_matches(
            document.id,
            document.text,
            &regex,
            options.whole_word,
            remaining,
            cancel,
        )?;
        if file_truncated {
            truncated = true;
        }
        if !matches.is_empty() {
            total_matches += matches.len();
            if !document.read_only {
                writable_matches += matches.len();
            }
            files.push(ProjectFileMatches {
                file: document.id,
                file_name: file_display_name(document.path),
                display_path,
                read_only: document.read_only,
                matches,
            });
        }
        if truncated {
            break;
        }
    }

    Some(ProjectSearchResults {
        files,
        total_matches,
        writable_matches,
        truncated,
        error: None,
    })
}

pub(crate) fn search_documents_snapshot(
    documents: &[SearchDocumentSnapshot],
    project_root: Option<&Path>,
    query: &str,
    options: ProjectSearchOptions,
    max_matches: usize,
    cancel: Option<&AtomicBool>,
) -> Option<ProjectSearchResults> {
    let docs = documents
        .iter()
        .map(|doc| {
            (
                SearchDocRef {
                    id: doc.id,
                    path: doc.path.as_path(),
                    read_only: doc.read_only,
                    text: doc.text.as_str(),
                },
                format_project_relative_path(&doc.path, project_root),
            )
        })
        .collect();
    search_doc_refs(docs, query, options, max_matches, cancel)
}

#[cfg(test)]
pub(crate) fn search_documents(
    documents: &DocumentStore,
    project_root: Option<&Path>,
    query: &str,
    options: ProjectSearchOptions,
) -> ProjectSearchResults {
    let docs = documents
        .iter()
        .map(|doc| {
            (
                SearchDocRef {
                    id: doc.id,
                    path: doc.path.as_path(),
                    read_only: doc.read_only,
                    text: doc.text.as_str(),
                },
                format_project_relative_path(&doc.path, project_root),
            )
        })
        .collect();
    search_doc_refs(docs, query, options, MAX_PROJECT_SEARCH_MATCHES, None).unwrap_or_default()
}

pub(crate) fn replace_all_in_documents(
    documents: &mut DocumentStore,
    query: &str,
    replacement: &str,
    options: ProjectSearchOptions,
) -> Result<ReplaceAllOutcome, String> {
    let Some(regex) = compile_search_regex(query, options)? else {
        return Ok(ReplaceAllOutcome::default());
    };

    let mut pending_updates: Vec<(FileId, String, usize)> = Vec::new();
    let mut skipped_readonly_matches = 0usize;

    for document in documents.iter() {
        let ranges = find_matching_ranges(&document.text, &regex, options.whole_word);
        if ranges.is_empty() {
            continue;
        }
        if document.read_only {
            skipped_readonly_matches += ranges.len();
            continue;
        }
        let count = ranges.len();
        let mut updated = document.text.clone();
        for range in ranges.iter().rev() {
            let expanded =
                replacement_for_match(&updated, range, &regex, replacement, options.regex);
            updated.replace_range(range.clone(), &expanded);
        }
        if updated != document.text {
            pending_updates.push((document.id, updated, count));
        }
    }

    let mut outcome = ReplaceAllOutcome {
        replaced_occurrences: 0,
        modified_files: Vec::new(),
        skipped_readonly_matches,
    };

    for (file, updated, count) in pending_updates {
        if documents.update_text(file, updated) {
            outcome.replaced_occurrences += count;
            outcome.modified_files.push(file);
        }
    }

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_project::{FileRole, Language, ProjectFileInfo, ProjectInfo, Workspace};

    use super::{
        ProjectSearchOptions, format_project_relative_path, replace_all_in_documents,
        search_documents,
    };
    use crate::services::document::DocumentStore;

    fn sample_store() -> (PathBuf, DocumentStore, Vec<alchitry_diagnostics::FileId>) {
        let root = PathBuf::from("/tmp/search_demo");
        let top_path = root.join("source/alchitry_top.luc");
        let sub_path = root.join("source/counter.luc");
        let comp_path = PathBuf::from("alchitry-component:/Conditioning/reset_conditioner.luc");

        let mut workspace = Workspace::new();
        let top_id = workspace
            .upsert_file(
                top_path.clone(),
                "module alchitry_top {\n    sig led_sig[8]\n    sig LED_SIG[8]\n    always {\n        led_sig = 8hAA\n        led_sig_extra = 8hFF\n    }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        let sub_id = workspace
            .upsert_file(
                sub_path.clone(),
                "module counter {\n    // 😀 led_sig comment\n    sig val_1 = led_sig\n    sig val_2 = 8h01\n}\n",
                FileRole::Source,
            )
            .unwrap();
        let comp_id = workspace
            .upsert_file(
                comp_path.clone(),
                "module reset_conditioner {\n    // led_sig in read-only library\n}\n",
                FileRole::Library,
            )
            .unwrap();

        let info = ProjectInfo {
            path: root.join("demo.alp"),
            version: None,
            name: "demo".to_owned(),
            board: None,
            top: None,
            top_file: None,
            files: vec![
                ProjectFileInfo {
                    id: top_id,
                    path: top_path,
                    language: Language::Lucid,
                    role: FileRole::Source,
                },
                ProjectFileInfo {
                    id: sub_id,
                    path: sub_path,
                    language: Language::Lucid,
                    role: FileRole::Source,
                },
                ProjectFileInfo {
                    id: comp_id,
                    path: comp_path,
                    language: Language::Lucid,
                    role: FileRole::Library,
                },
            ],
            ip_cores: Vec::new(),
            candidates: Vec::new(),
            bitstream_xdc: None,
            sv_defines: Vec::new(),
            sv_include_dirs: Vec::new(),
        };
        let store = DocumentStore::from_project(&workspace, &info);
        (root, store, vec![top_id, sub_id, comp_id])
    }

    #[test]
    fn search_supports_literal_case_sensitive_whole_word_and_unsaved_edits() {
        let (root, mut store, ids) = sample_store();

        let insensitive = search_documents(
            &store,
            Some(&root),
            "led_sig",
            ProjectSearchOptions::default(),
        );
        assert!(insensitive.error.is_none());
        assert_eq!(insensitive.files.len(), 3);
        assert_eq!(insensitive.total_matches, 7);
        assert_eq!(insensitive.writable_matches, 6);
        // Editable files sort before read-only components.
        assert!(!insensitive.files[0].read_only);
        assert!(!insensitive.files[1].read_only);
        assert!(insensitive.files[2].read_only);
        assert_eq!(insensitive.files[0].display_path, "source/alchitry_top.luc");
        assert_eq!(insensitive.files[1].display_path, "source/counter.luc");
        assert_eq!(
            insensitive.files[2].display_path,
            "Components/Conditioning/reset_conditioner.luc"
        );

        // Case-sensitive excludes `LED_SIG`.
        let sensitive = search_documents(
            &store,
            Some(&root),
            "led_sig",
            ProjectSearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex: false,
            },
        );
        assert_eq!(sensitive.total_matches, 6);

        // Whole-word excludes `led_sig_extra`.
        let whole = search_documents(
            &store,
            Some(&root),
            "led_sig",
            ProjectSearchOptions {
                case_sensitive: true,
                whole_word: true,
                regex: false,
            },
        );
        assert_eq!(whole.total_matches, 5);

        // Unsaved in-memory edits are reflected immediately.
        assert!(store.update_text(ids[0], "sig brand_new_token = 1\n".to_owned()));
        let unsaved = search_documents(
            &store,
            Some(&root),
            "brand_new_token",
            ProjectSearchOptions::default(),
        );
        assert_eq!(unsaved.total_matches, 1);
        assert_eq!(unsaved.files[0].file, ids[0]);
        assert_eq!(unsaved.files[0].matches[0].line, 1);
        assert_eq!(unsaved.files[0].matches[0].column, 5);
    }

    #[test]
    fn search_supports_regex_multibyte_snippets_and_invalid_regex_error() {
        let (root, store, ids) = sample_store();

        let regex_res = search_documents(
            &store,
            Some(&root),
            r"8h[0-9A-F]{2}",
            ProjectSearchOptions {
                case_sensitive: true,
                whole_word: true,
                regex: true,
            },
        );
        assert!(regex_res.error.is_none());
        assert_eq!(regex_res.total_matches, 3);

        // Multibyte emoji before match keeps UTF-8 highlight range exact.
        let emoji_line = search_documents(
            &store,
            Some(&root),
            "led_sig",
            ProjectSearchOptions {
                case_sensitive: true,
                whole_word: true,
                regex: false,
            },
        );
        let counter_matches = emoji_line
            .files
            .iter()
            .find(|group| group.file == ids[1])
            .unwrap();
        let comment_match = &counter_matches.matches[0];
        assert_eq!(comment_match.line, 2);
        assert_eq!(
            &comment_match.snippet[comment_match.highlight_range.clone()],
            "led_sig"
        );

        let invalid = search_documents(
            &store,
            Some(&root),
            r"[unclosed",
            ProjectSearchOptions {
                case_sensitive: false,
                whole_word: false,
                regex: true,
            },
        );
        assert!(invalid.files.is_empty());
        assert_eq!(invalid.total_matches, 0);
        assert!(invalid.error.is_some());
    }

    #[test]
    fn replace_all_updates_writable_documents_expands_captures_and_skips_readonly() {
        let (_root, mut store, ids) = sample_store();

        let outcome = replace_all_in_documents(
            &mut store,
            "led_sig",
            "status_led",
            ProjectSearchOptions {
                case_sensitive: true,
                whole_word: true,
                regex: false,
            },
        )
        .unwrap();
        assert_eq!(outcome.replaced_occurrences, 4);
        assert_eq!(outcome.modified_files.len(), 2);
        assert!(outcome.modified_files.contains(&ids[0]));
        assert!(outcome.modified_files.contains(&ids[1]));
        assert_eq!(outcome.skipped_readonly_matches, 1);

        let top_text = &store.get(ids[0]).unwrap().text;
        assert!(top_text.contains("sig status_led[8]"));
        assert!(top_text.contains("sig LED_SIG[8]"));
        assert!(top_text.contains("led_sig_extra = 8hFF"));
        assert!(store.get(ids[0]).unwrap().dirty);

        // Read-only library file remains untouched.
        assert!(store.get(ids[2]).unwrap().text.contains("led_sig"));
        assert!(!store.get(ids[2]).unwrap().dirty);

        // Regex capture group replacement works across files.
        let regex_outcome = replace_all_in_documents(
            &mut store,
            r"val_(\d+)",
            "reg_${1}_out",
            ProjectSearchOptions {
                case_sensitive: true,
                whole_word: true,
                regex: true,
            },
        )
        .unwrap();
        assert_eq!(regex_outcome.replaced_occurrences, 2);
        assert_eq!(regex_outcome.modified_files, vec![ids[1]]);
        let counter_text = &store.get(ids[1]).unwrap().text;
        assert!(counter_text.contains("sig reg_1_out = status_led"));
        assert!(counter_text.contains("sig reg_2_out = 8h01"));
    }

    #[test]
    fn relative_path_formatting_handles_project_and_component_paths() {
        let root = PathBuf::from("/workspace/proj");
        assert_eq!(
            format_project_relative_path(&root.join("source/top.luc"), Some(&root)),
            "source/top.luc"
        );
        assert_eq!(
            format_project_relative_path(
                &PathBuf::from("alchitry-component:/Math/divider.luc"),
                Some(&root)
            ),
            "Components/Math/divider.luc"
        );
    }

    #[test]
    fn snapshot_search_caps_results_prioritizes_writable_files_and_supports_cancel() {
        use std::sync::atomic::AtomicBool;

        use super::{build_snippet, search_documents_snapshot, snapshot_documents};

        let (root, store, ids) = sample_store();
        let snapshot = snapshot_documents(&store);

        let capped = search_documents_snapshot(
            &snapshot,
            Some(&root),
            "led_sig",
            ProjectSearchOptions::default(),
            3,
            None,
        )
        .unwrap();
        assert!(capped.truncated);
        assert_eq!(capped.total_matches, 3);
        assert_eq!(capped.writable_matches, 3);
        assert!(capped.files.iter().all(|group| !group.read_only));
        assert_eq!(capped.files[0].file, ids[0]);

        let exact = search_documents_snapshot(
            &snapshot,
            Some(&root),
            "led_sig",
            ProjectSearchOptions::default(),
            7,
            None,
        )
        .unwrap();
        assert!(!exact.truncated);
        assert_eq!(exact.total_matches, 7);

        let cancelled = AtomicBool::new(true);
        assert!(
            search_documents_snapshot(
                &snapshot,
                Some(&root),
                "led_sig",
                ProjectSearchOptions::default(),
                100,
                Some(&cancelled),
            )
            .is_none()
        );

        let long_line = format!("    {}😀needle{}", "a".repeat(200), "b".repeat(200));
        let start = long_line.find("needle").unwrap();
        let end = start + "needle".len();
        let (snippet, highlight) = build_snippet(&long_line, start, end);
        assert!(snippet.starts_with('…'));
        assert!(snippet.ends_with('…'));
        assert_eq!(&snippet[highlight], "needle");
    }
}
