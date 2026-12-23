use std::{ops::Range, path::Path};

use alchitry_diagnostics::FileId;
use regex::{Regex, RegexBuilder};

use super::document::{DocumentModel, DocumentStore};

const MAX_SNIPPET_CHARS: usize = 120;
const SNIPPET_CONTEXT_BEFORE: usize = 28;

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
    let trimmed_start = line_text
        .char_indices()
        .find(|(_, ch)| !ch.is_whitespace())
        .map_or(line_text.len(), |(idx, _)| idx);
    let trim_offset = trimmed_start.min(match_start_in_line);
    let trimmed = &line_text[trim_offset..];
    let rel_start = match_start_in_line
        .saturating_sub(trim_offset)
        .min(trimmed.len());
    let rel_end = match_end_in_line
        .saturating_sub(trim_offset)
        .min(trimmed.len());

    let total_chars = trimmed.chars().count();
    if total_chars <= MAX_SNIPPET_CHARS {
        return (trimmed.to_owned(), rel_start..rel_end);
    }

    let match_start_char = trimmed[..rel_start].chars().count();
    let window_start_char = match_start_char.saturating_sub(SNIPPET_CONTEXT_BEFORE);
    let window_end_char = (window_start_char + MAX_SNIPPET_CHARS).min(total_chars);

    let byte_for_char = |target_char: usize| -> usize {
        trimmed
            .char_indices()
            .nth(target_char)
            .map_or(trimmed.len(), |(idx, _)| idx)
    };
    let slice_start = byte_for_char(window_start_char);
    let slice_end = byte_for_char(window_end_char);

    let mut snippet = String::new();
    let mut prefix_len = 0usize;
    if window_start_char > 0 {
        snippet.push('…');
        prefix_len = '…'.len_utf8();
    }
    snippet.push_str(&trimmed[slice_start..slice_end]);
    if window_end_char < total_chars {
        snippet.push('…');
    }

    let hl_start = prefix_len + rel_start.saturating_sub(slice_start);
    let hl_end = (prefix_len + rel_end.saturating_sub(slice_start)).min(snippet.len());
    (snippet, hl_start..hl_end.max(hl_start))
}

fn collect_document_matches(
    document: &DocumentModel,
    regex: &Regex,
    whole_word: bool,
) -> Vec<ProjectSearchMatch> {
    let text = &document.text;
    let ranges = find_matching_ranges(text, regex, whole_word);
    if ranges.is_empty() {
        return Vec::new();
    }

    let mut line_starts = vec![0usize];
    for (idx, ch) in text.char_indices() {
        if ch == '\n' {
            line_starts.push(idx + 1);
        }
    }

    let mut matches = Vec::with_capacity(ranges.len());
    for byte_range in ranges {
        let line_idx = match line_starts.binary_search(&byte_range.start) {
            Ok(idx) => idx,
            Err(idx) => idx.saturating_sub(1),
        };
        let line_start = line_starts[line_idx];
        let line_end = line_starts
            .get(line_idx + 1)
            .map_or(text.len(), |next| next.saturating_sub(1));
        let line_slice = &text[line_start..line_end];
        let match_start_in_line = byte_range.start - line_start;
        let match_end_in_line = byte_range.end.min(line_end).saturating_sub(line_start);
        let column = line_slice[..match_start_in_line].chars().count() + 1;
        let (snippet, highlight_range) =
            build_snippet(line_slice, match_start_in_line, match_end_in_line);
        matches.push(ProjectSearchMatch {
            file: document.id,
            byte_range,
            line: line_idx + 1,
            column,
            snippet,
            highlight_range,
        });
    }
    matches
}

pub(crate) fn search_documents(
    documents: &DocumentStore,
    project_root: Option<&Path>,
    query: &str,
    options: ProjectSearchOptions,
) -> ProjectSearchResults {
    let regex = match compile_search_regex(query, options) {
        Ok(Some(regex)) => regex,
        Ok(None) => return ProjectSearchResults::default(),
        Err(error) => {
            return ProjectSearchResults {
                files: Vec::new(),
                total_matches: 0,
                writable_matches: 0,
                error: Some(error),
            };
        }
    };

    let mut docs: Vec<(&DocumentModel, String)> = documents
        .iter()
        .map(|doc| (doc, format_project_relative_path(&doc.path, project_root)))
        .collect();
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

    for (document, display_path) in docs {
        let matches = collect_document_matches(document, &regex, options.whole_word);
        if matches.is_empty() {
            continue;
        }
        total_matches += matches.len();
        if !document.read_only {
            writable_matches += matches.len();
        }
        files.push(ProjectFileMatches {
            file: document.id,
            file_name: file_display_name(&document.path),
            display_path,
            read_only: document.read_only,
            matches,
        });
    }

    ProjectSearchResults {
        files,
        total_matches,
        writable_matches,
        error: None,
    }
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
}
