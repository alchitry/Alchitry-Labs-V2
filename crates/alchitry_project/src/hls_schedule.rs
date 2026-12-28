use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::{FileId, Severity};
use lucid_sv::{Bottleneck, ExternalLucidInstance, ScheduleKind, ScheduleReport, TranslateOptions};
use lucid_syntax::ast;
use text_size::{TextRange, TextSize};

use crate::{HoverDeclaration, Language, Workspace, WorkspaceHover};

/// An inline editor hint (e.g., HLS pipeline `II`, stage count, latency, and bottleneck).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceInlayHint {
    pub offset: TextSize,
    pub label: String,
    pub tooltip: Option<String>,
    pub padding_left: bool,
    pub padding_right: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct CachedHlsSchedule {
    pub(crate) revision: u64,
    /// Lucid module names explicitly requested for scheduling at `revision`.
    pub(crate) requested_modules: HashSet<String>,
    /// Reports grouped by original Lucid module name (hiding monomorphization suffixes).
    pub(crate) by_lucid_module: HashMap<String, Vec<ScheduleReport>>,
}

impl Workspace {
    /// Lazily computes and caches Phase-2 HLS [`ScheduleReport`]s for the current
    /// workspace revision. Never invoked on the diagnostics hot path; returns
    /// immediately with an empty list when no HLS modules exist in the workspace.
    pub fn hls_schedule_reports(&mut self) -> Vec<ScheduleReport> {
        let extra_modules = self.all_hls_module_names();
        if extra_modules.is_empty() {
            return Vec::new();
        }
        self.ensure_hls_schedule_cache(&extra_modules);
        let Some(cache) = self.cached_hls_schedule.as_ref() else {
            return Vec::new();
        };
        let mut all: Vec<ScheduleReport> = cache
            .by_lucid_module
            .values()
            .flat_map(|reports| reports.iter().cloned())
            .collect();
        all.sort_by(|a, b| a.module_name.cmp(&b.module_name));
        all
    }

    /// Returns cached [`ScheduleReport`]s for a specific Lucid module name (across
    /// all concrete specializations), computing lazily if needed.
    pub fn hls_reports_for_module(&mut self, lucid_module: &str) -> Vec<ScheduleReport> {
        let all_hls = self.all_hls_module_names();
        if !all_hls.iter().any(|name| name == lucid_module) {
            return Vec::new();
        }
        self.ensure_hls_schedule_cache(&all_hls);
        self.cached_hls_schedule
            .as_ref()
            .and_then(|cache| cache.by_lucid_module.get(lucid_module))
            .cloned()
            .unwrap_or_default()
    }

    /// Returns inlay hints for `file` (optionally filtered to `range`).
    ///
    /// Fast-paths immediately with an empty vector for non-Lucid files and Lucid
    /// files containing no `hls module` / `hls pipeline` items so regular RTL
    /// editing incurs zero Calyx/scheduler overhead.
    pub fn inlay_hints(
        &mut self,
        file: FileId,
        range: Option<TextRange>,
    ) -> Vec<WorkspaceInlayHint> {
        let Some(file_data) = self.file(file) else {
            return Vec::new();
        };
        if file_data.language != Language::Lucid {
            return Vec::new();
        }
        let text = file_data.text.clone();
        let file_source = file_data.source;
        let parsed = lucid_syntax::parse(&text);
        let tree = parsed.tree();
        let hls_modules: Vec<ast::HlsModule> = tree
            .items()
            .filter_map(|item| match item {
                ast::Item::HlsModule(module) => Some(module),
                _ => None,
            })
            .collect();
        if hls_modules.is_empty() {
            return Vec::new();
        }

        let module_names: Vec<String> = hls_modules
            .iter()
            .filter_map(|m| m.name().map(|n| n.text()))
            .collect();
        self.ensure_hls_schedule_cache(&module_names);

        let needs_detached_fallback = {
            let cache = self.cached_hls_schedule.as_ref();
            module_names.iter().any(|name| {
                cache
                    .and_then(|c| c.by_lucid_module.get(name))
                    .is_none_or(Vec::is_empty)
            })
        };
        let detached_reports = if needs_detached_fallback {
            let file_has_errors = self
                .diagnostics()
                .iter()
                .any(|diag| diag.severity == Severity::Error && diag.file == file);
            if file_has_errors {
                HashMap::new()
            } else {
                let options = TranslateOptions {
                    target_family: self.hls_target_family(),
                    clock_period_ns: self.hls_clock_period_ns(),
                    ..TranslateOptions::default()
                };
                let translation = lucid_sv::translate_file_detached(
                    &self.db,
                    self.project,
                    file_source,
                    &options,
                );
                group_reports_by_lucid_module(&translation)
            }
        } else {
            HashMap::new()
        };

        let cache = self.cached_hls_schedule.as_ref();

        let mut hints = Vec::new();
        for module in &hls_modules {
            let Some(name_node) = module.name() else {
                continue;
            };
            let lucid_name = name_node.text();
            let Some(reports) = cache
                .and_then(|c| c.by_lucid_module.get(&lucid_name))
                .filter(|reports| !reports.is_empty())
                .or_else(|| detached_reports.get(&lucid_name))
            else {
                continue;
            };

            // 1. Module / pipeline header hint
            let header_reports: Vec<&ScheduleReport> = reports
                .iter()
                .filter(|r| matches!(r.kind, ScheduleKind::Pipeline { .. } | ScheduleKind::Module))
                .collect();
            if let Some(hint) = build_module_header_hint(&text, module, &header_reports)
                && range.is_none_or(|r| r.contains_inclusive(hint.offset))
            {
                hints.push(hint);
            }

            // 2. `pipeline for` loop hints inside this module
            let loop_reports: Vec<&ScheduleReport> = reports
                .iter()
                .filter(|r| matches!(r.kind, ScheduleKind::PipelineFor { .. }))
                .collect();
            if !loop_reports.is_empty()
                && let Some(body) = module.body()
            {
                let mut used_report_indices = HashSet::new();
                for for_stat in body
                    .syntax()
                    .descendants()
                    .filter_map(ast::ForStat::cast)
                    .filter(ast::ForStat::is_pipelined)
                {
                    let loop_var = for_loop_var_name(&for_stat);
                    let matching: Vec<&ScheduleReport> = loop_reports
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, report)| {
                            let ScheduleKind::PipelineFor {
                                loop_var: report_var,
                            } = &report.kind
                            else {
                                return None;
                            };
                            if loop_var.as_deref() == Some(report_var.as_str()) {
                                used_report_indices.insert(idx);
                                Some(*report)
                            } else {
                                None
                            }
                        })
                        .collect();
                    if let Some(hint) = build_loop_header_hint(&text, &for_stat, &matching)
                        && range.is_none_or(|r| r.contains_inclusive(hint.offset))
                    {
                        hints.push(hint);
                    }
                }
            }
        }

        hints.sort_by_key(|hint| hint.offset);
        hints
    }

    /// Returns a hover tooltip with live HLS schedule details when hovering an
    /// `hls module` / `hls pipeline` header or a `pipeline for` loop header.
    pub(crate) fn hls_schedule_hover(
        &mut self,
        file: FileId,
        offset: TextSize,
    ) -> Option<WorkspaceHover> {
        let file_data = self.file(file)?;
        if file_data.language != Language::Lucid {
            return None;
        }
        let text = file_data.text.clone();
        let parsed = lucid_syntax::parse(&text);
        let root = parsed.syntax_node();
        let token = root
            .token_at_offset(offset)
            .max_by_key(|tok| tok.text_range().start() == offset)?;

        // Check if cursor is on a `pipeline for` header (before its `{` block).
        for ancestor in token.parent_ancestors() {
            if let Some(for_stat) = ast::ForStat::cast(ancestor.clone())
                && for_stat.is_pipelined()
            {
                let header_end = for_stat
                    .block()
                    .map(|b| b.syntax().text_range().start())
                    .unwrap_or_else(|| for_stat.syntax().text_range().end());
                let header_range =
                    TextRange::new(for_stat.syntax().text_range().start(), header_end);
                if header_range.contains(offset) {
                    let parent_module = ancestor.ancestors().find_map(ast::HlsModule::cast)?;
                    let lucid_name = parent_module.name()?.text();
                    let loop_var = for_loop_var_name(&for_stat);
                    let reports = self.hls_reports_for_module(&lucid_name);
                    let matching: Vec<&ScheduleReport> = reports
                        .iter()
                        .filter(|r| match &r.kind {
                            ScheduleKind::PipelineFor {
                                loop_var: report_var,
                            } => loop_var.as_deref() == Some(report_var.as_str()),
                            _ => false,
                        })
                        .collect();
                    if !matching.is_empty() {
                        let exprs: Vec<String> = for_stat
                            .expressions()
                            .map(|e| e.syntax().text().to_string().trim().to_owned())
                            .filter(|s| !s.is_empty())
                            .collect();
                        let line = format!("pipeline for ({})", exprs.join(", "));
                        let detail = format_schedule_markdown(&matching);
                        return Some(WorkspaceHover {
                            range: token.text_range(),
                            text: format!("HLS pipelined loop in {lucid_name}"),
                            declaration: Some(HoverDeclaration {
                                line,
                                language: Language::Lucid,
                                detail: Some(detail),
                            }),
                        });
                    }
                }
            }
            if let Some(hls_mod) = ast::HlsModule::cast(ancestor) {
                let name_node = hls_mod.name()?;
                let name_range = name_node.syntax().text_range();
                let header_end = hls_mod
                    .body()
                    .map(|b| b.syntax().text_range().start())
                    .unwrap_or_else(|| hls_mod.syntax().text_range().end());
                let is_on_header_kw = matches!(
                    token.kind(),
                    lucid_syntax::SyntaxKind::HLS_KW
                        | lucid_syntax::SyntaxKind::PIPELINE_KW
                        | lucid_syntax::SyntaxKind::MODULE_KW
                ) && token.text_range().start() < header_end;
                let is_on_name = name_range.contains(offset);
                if is_on_header_kw || is_on_name {
                    let lucid_name = name_node.text();
                    let reports = self.hls_reports_for_module(&lucid_name);
                    let header_reports: Vec<&ScheduleReport> = reports
                        .iter()
                        .filter(|r| {
                            matches!(r.kind, ScheduleKind::Pipeline { .. } | ScheduleKind::Module)
                        })
                        .collect();
                    let selected: Vec<&ScheduleReport> = if !header_reports.is_empty() {
                        header_reports
                    } else {
                        reports.iter().collect()
                    };
                    if !selected.is_empty() {
                        let prefix = match hls_mod.kind() {
                            ast::HlsKind::Module => "hls module",
                            ast::HlsKind::Pipeline => "hls pipeline",
                        };
                        let detail = format_schedule_markdown(&selected);
                        return Some(WorkspaceHover {
                            range: if is_on_name {
                                name_range
                            } else {
                                token.text_range()
                            },
                            text: format!("{prefix} {lucid_name}"),
                            declaration: Some(HoverDeclaration {
                                line: format!("{prefix} {lucid_name}"),
                                language: Language::Lucid,
                                detail: Some(detail),
                            }),
                        });
                    }
                }
                break;
            }
        }
        None
    }

    /// Formats a cached HLS schedule summary for a Lucid module (used to enrich
    /// hover tooltips at RTL/HLS instantiation sites).
    pub(crate) fn hls_schedule_detail_for_module(&mut self, lucid_module: &str) -> Option<String> {
        let reports = self.hls_reports_for_module(lucid_module);
        if reports.is_empty() {
            return None;
        }
        let refs: Vec<&ScheduleReport> = reports.iter().collect();
        Some(format_schedule_markdown(&refs))
    }

    fn all_hls_module_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for file in self.files.values() {
            if file.language != Language::Lucid {
                continue;
            }
            if !file.text.contains("hls") {
                continue;
            }
            let parsed = lucid_syntax::parse(&file.text);
            for item in parsed.tree().items() {
                if let ast::Item::HlsModule(module) = item
                    && let Some(name) = module.name()
                {
                    names.push(name.text());
                }
            }
        }
        names
    }

    fn ensure_hls_schedule_cache(&mut self, extra_hls_modules: &[String]) {
        let existing_same_revision = self
            .cached_hls_schedule
            .as_ref()
            .is_some_and(|cache| cache.revision == self.hls_input_revision);
        let modules_to_request: Vec<String> = if existing_same_revision {
            let cache = self
                .cached_hls_schedule
                .as_ref()
                .expect("checked same-revision cache");
            let missing: Vec<String> = extra_hls_modules
                .iter()
                .filter(|name| {
                    !cache.requested_modules.contains(name.as_str())
                        && !cache.by_lucid_module.contains_key(name.as_str())
                })
                .cloned()
                .collect();
            if missing.is_empty() {
                return;
            }
            missing
        } else {
            extra_hls_modules.to_vec()
        };

        // Run Salsa diagnostics first: this populates `constraint_cache` (so
        // `.acf` clock frequencies feed `hls_clock_period_ns()`) and tells us
        // whether any Lucid source currently has errors before invoking Calyx.
        let diagnostics = self.diagnostics();
        let has_lucid_errors = diagnostics.iter().any(|diag| {
            diag.severity == Severity::Error
                && self
                    .file(diag.file)
                    .is_some_and(|f| f.language == Language::Lucid)
        });
        if has_lucid_errors {
            // Keep any prior cached schedule rather than thrashing on mid-edit syntax errors.
            return;
        }

        // Ensure standalone/uninstantiated HLS modules in the workspace still get
        // scheduled even when `top` is set to another module.
        let mut options = TranslateOptions {
            target_family: self.hls_target_family(),
            clock_period_ns: self.hls_clock_period_ns(),
            ..TranslateOptions::default()
        };
        let mut seen = HashSet::new();
        for name in &modules_to_request {
            if seen.insert(name.as_str()) {
                options.external_instances.push(ExternalLucidInstance {
                    module: name.clone(),
                    params: Vec::new(),
                });
            }
        }

        let translation = self.translate_with(&options);
        let new_reports = group_reports_by_lucid_module(&translation);

        if existing_same_revision && let Some(cache) = self.cached_hls_schedule.as_mut() {
            for name in modules_to_request {
                cache.requested_modules.insert(name);
            }
            for (lucid_name, reports) in new_reports {
                cache.by_lucid_module.entry(lucid_name).or_insert(reports);
            }
        } else {
            let requested_modules: HashSet<String> = modules_to_request.into_iter().collect();
            self.cached_hls_schedule = Some(CachedHlsSchedule {
                revision: self.hls_input_revision,
                requested_modules,
                by_lucid_module: new_reports,
            });
        }
    }
}

fn group_reports_by_lucid_module(
    translation: &lucid_sv::Translation,
) -> HashMap<String, Vec<ScheduleReport>> {
    let sv_to_lucid: HashMap<&str, &str> = translation
        .name_map
        .modules
        .iter()
        .map(|m| (m.sv_module.as_str(), m.lucid_module.as_str()))
        .collect();

    let mut by_lucid_module: HashMap<String, Vec<ScheduleReport>> = HashMap::new();
    for report in &translation.hls_reports {
        let lucid_name = sv_to_lucid
            .get(report.module_name.as_str())
            .copied()
            .unwrap_or(report.module_name.as_str())
            .to_owned();
        by_lucid_module
            .entry(lucid_name)
            .or_default()
            .push(report.clone());
    }
    by_lucid_module
}

fn for_loop_var_name(for_stat: &ast::ForStat) -> Option<String> {
    let first = for_stat.expressions().next()?;
    let raw = first.syntax().text().to_string();
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn line_end_offset(text: &str, offset: TextSize) -> TextSize {
    let start = usize::from(offset).min(text.len());
    let bytes = text.as_bytes();
    let mut pos = start;
    while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
        pos += 1;
    }
    TextSize::from(pos.min(u32::MAX as usize) as u32)
}

fn build_module_header_hint(
    text: &str,
    module: &ast::HlsModule,
    reports: &[&ScheduleReport],
) -> Option<WorkspaceInlayHint> {
    let primary = select_primary_report(reports)?;
    let label = match primary.kind {
        ScheduleKind::Pipeline { backpressure } => {
            format_pipeline_inlay_label(primary, backpressure, reports.len())
        }
        ScheduleKind::Module => format_module_inlay_label(primary, reports.len()),
        ScheduleKind::PipelineFor { .. } => return None,
    };

    let anchor = module
        .syntax()
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| {
            matches!(
                token.kind(),
                lucid_syntax::SyntaxKind::HLS_KW
                    | lucid_syntax::SyntaxKind::MODULE_KW
                    | lucid_syntax::SyntaxKind::PIPELINE_KW
            )
        })
        .map(|token| token.text_range().end())
        .or_else(|| module.name().map(|n| n.syntax().text_range().end()))?;
    let offset = line_end_offset(text, anchor);

    Some(WorkspaceInlayHint {
        offset,
        label,
        tooltip: Some(format_schedule_markdown(reports)),
        padding_left: true,
        padding_right: false,
    })
}

fn build_loop_header_hint(
    text: &str,
    for_stat: &ast::ForStat,
    reports: &[&ScheduleReport],
) -> Option<WorkspaceInlayHint> {
    let primary = select_primary_report(reports)?;
    let label = format_loop_inlay_label(primary, reports.len());
    let anchor = for_stat
        .block()
        .map(|b| b.syntax().text_range().start())
        .unwrap_or_else(|| for_stat.syntax().text_range().end());
    let offset = line_end_offset(text, anchor);

    Some(WorkspaceInlayHint {
        offset,
        label,
        tooltip: Some(format_schedule_markdown(reports)),
        padding_left: true,
        padding_right: false,
    })
}

fn select_primary_report<'a>(reports: &[&'a ScheduleReport]) -> Option<&'a ScheduleReport> {
    // Prefer the highest-II (worst-case) or deepest-stage/latency specialization so
    // bottlenecks are never hidden when multiple parameterizations exist.
    reports.iter().copied().max_by_key(|r| {
        let (min_lat, max_lat) = r
            .latency_range
            .map(|(lo, hi)| (lo, hi.unwrap_or(u64::MAX)))
            .unwrap_or_else(|| {
                let lat = r.total_latency.unwrap_or(0);
                (lat, lat)
            });
        (
            r.achieved_ii,
            r.stage_count,
            r.timing_cuts,
            max_lat,
            min_lat,
        )
    })
}

fn format_cycle_count(cycles: u64) -> String {
    if cycles == 1 {
        "1 cycle".to_owned()
    } else {
        format!("{cycles} cycles")
    }
}

fn format_latency_value(report: &ScheduleReport) -> Option<String> {
    if let Some((min, max)) = report.latency_range {
        return Some(match max {
            Some(hi) if hi == min => format_cycle_count(min),
            Some(hi) => format!("{min}–{hi} cycles"),
            None if min > 0 => format!("dynamic (min {})", format_cycle_count(min)),
            None => "dynamic".to_owned(),
        });
    }
    report.total_latency.map(format_cycle_count)
}

fn format_pipeline_inlay_label(
    report: &ScheduleReport,
    backpressure: bool,
    spec_count: usize,
) -> String {
    let mut parts = vec![
        format!("II = {}", report.achieved_ii),
        format!(
            "{} stage{}",
            report.stage_count,
            if report.stage_count == 1 { "" } else { "s" }
        ),
    ];
    if let Some(lat) = format_latency_value(report) {
        parts.push(format!("latency = {lat}"));
    }
    if backpressure {
        parts.push("skid buffer".to_owned());
    }
    let mut out = format!("pipeline: {}", parts.join(", "));
    append_bottleneck_suffix(&mut out, &report.bottlenecks);
    if spec_count > 1 {
        out.push_str(&format!(" [{spec_count} specializations]"));
    }
    out
}

fn format_loop_inlay_label(report: &ScheduleReport, spec_count: usize) -> String {
    let mut parts = vec![format!("II = {}", report.achieved_ii)];
    if let Some(lat) = format_latency_value(report) {
        parts.push(format!("latency = {lat}"));
    } else {
        parts.push(format!(
            "{} stage{}",
            report.stage_count,
            if report.stage_count == 1 { "" } else { "s" }
        ));
    }
    let mut out = format!("pipelined: {}", parts.join(", "));
    append_bottleneck_suffix(&mut out, &report.bottlenecks);
    if spec_count > 1 {
        out.push_str(&format!(" [{spec_count} specializations]"));
    }
    out
}

fn format_module_inlay_label(report: &ScheduleReport, spec_count: usize) -> String {
    let mut parts = Vec::new();
    if let Some(lat) = format_latency_value(report) {
        parts.push(format!("latency = {lat}"));
    }
    if report.timing_cuts > 0 {
        parts.push(format!(
            "{} timing cut{}",
            report.timing_cuts,
            if report.timing_cuts == 1 { "" } else { "s" }
        ));
    }
    if parts.is_empty() {
        let freq_mhz = if report.effective_clock_ns > 0.0 {
            1000.0 / report.effective_clock_ns
        } else {
            0.0
        };
        parts.push(format!("{freq_mhz:.0} MHz budget"));
    }
    let mut out = format!("HLS: {}", parts.join(", "));
    append_bottleneck_suffix(&mut out, &report.bottlenecks);
    if spec_count > 1 {
        out.push_str(&format!(" [{spec_count} specializations]"));
    }
    out
}

fn append_bottleneck_suffix(out: &mut String, bottlenecks: &[Bottleneck]) {
    if let Some(first) = bottlenecks.first() {
        out.push_str(&format!(" (bottleneck: {})", first.message));
    }
}

/// Formats one or more [`ScheduleReport`]s as readable multi-line text for hover tooltips.
pub fn format_schedule_markdown(reports: &[&ScheduleReport]) -> String {
    let mut unique: Vec<&ScheduleReport> = Vec::new();
    for &report in reports {
        if !unique.iter().any(|existing| {
            existing.kind == report.kind
                && existing.achieved_ii == report.achieved_ii
                && existing.stage_count == report.stage_count
                && existing.total_latency == report.total_latency
                && existing.latency_range == report.latency_range
                && existing.timing_cuts == report.timing_cuts
                && existing.bottlenecks == report.bottlenecks
        }) {
            unique.push(report);
        }
    }

    let mut sections = Vec::with_capacity(unique.len());
    for report in unique {
        let heading = match &report.kind {
            ScheduleKind::Pipeline { backpressure: true } => {
                "HLS Pipeline Schedule (backpressure skid buffer)".to_owned()
            }
            ScheduleKind::Pipeline {
                backpressure: false,
            } => "HLS Pipeline Schedule".to_owned(),
            ScheduleKind::PipelineFor { loop_var } => {
                format!("HLS Modulo Loop Schedule (pipeline for {loop_var})")
            }
            ScheduleKind::Module => "HLS Module Schedule".to_owned(),
        };

        let freq_mhz = if report.effective_clock_ns > 0.0 {
            1000.0 / report.effective_clock_ns
        } else {
            0.0
        };
        let mut lines = vec![heading];
        if !matches!(report.kind, ScheduleKind::Module) {
            lines.push(format!(
                "Initiation Interval (II): {} cycle{} (ResMII = {}, RecMII = {})",
                report.achieved_ii,
                if report.achieved_ii == 1 { "" } else { "s" },
                report.res_mii,
                report.rec_mii
            ));
            if let Some(lat) = format_latency_value(report) {
                lines.push(format!("Total Latency: {lat}"));
            }
            lines.push(format!(
                "Pipeline Depth: {} stage{}",
                report.stage_count,
                if report.stage_count == 1 { "" } else { "s" }
            ));
        } else if let Some(lat) = format_latency_value(report) {
            lines.push(format!("Latency: {lat}"));
        }
        lines.push(format!(
            "Clock Budget: {:.1} MHz ({:.2} ns period, {:.2} ns comb budget)",
            freq_mhz, report.effective_clock_ns, report.combinational_budget_ns
        ));
        if report.timing_cuts > 0 {
            lines.push(format!(
                "Timing Cuts: {} automatic register stage{} inserted",
                report.timing_cuts,
                if report.timing_cuts == 1 { "" } else { "s" }
            ));
        }
        if !report.bottlenecks.is_empty() {
            lines.push("Bottlenecks:".to_owned());
            for bottleneck in &report.bottlenecks {
                lines.push(format!("- {}", bottleneck.message));
            }
        }
        sections.push(lines.join("\n"));
    }

    sections.join("\n\n")
}
