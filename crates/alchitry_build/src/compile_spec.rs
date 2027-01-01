use std::{
    fs,
    path::{Path, PathBuf},
};

use alchitry_project::SOURCE_DIR;

use crate::PreparedBuild;

/// Canonical, once-ordered HDL compilation specification shared across Vivado, iCEcube2,
/// IceStorm (Yosys/slang), and Project X-Ray (Yosys/slang) script generators.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HdlCompileSpec {
    pub(crate) top: String,
    pub(crate) source_directory: PathBuf,
    pub(crate) hdl_sources: Vec<PathBuf>,
    pub(crate) include_dirs: Vec<PathBuf>,
    pub(crate) defines: Vec<(String, String)>,
}

impl HdlCompileSpec {
    /// Filters `.v`/`.sv` inputs, orders SystemVerilog sources once in package/dependency order,
    /// deduplicates include directories (ensuring `source_directory` comes first), and trims
    /// preprocessor defines (skipping blank keys).
    pub(crate) fn new(
        top: impl Into<String>,
        source_directory: impl Into<PathBuf>,
        raw_sources: &[PathBuf],
        include_dirs: &[PathBuf],
        defines: &[(String, String)],
    ) -> Self {
        let source_directory = source_directory.into();
        let filtered: Vec<PathBuf> = raw_sources
            .iter()
            .filter(|path| is_hdl_source(path))
            .cloned()
            .collect();
        let hdl_sources = sv_adapter::order_sv_source_paths(&filtered);
        Self::from_ordered(top, source_directory, hdl_sources, include_dirs, defines)
    }

    /// Builds a spec from already-ordered HDL sources without re-running dependency ordering.
    pub(crate) fn from_ordered(
        top: impl Into<String>,
        source_directory: impl Into<PathBuf>,
        hdl_sources: Vec<PathBuf>,
        include_dirs: &[PathBuf],
        defines: &[(String, String)],
    ) -> Self {
        let source_directory = source_directory.into();
        let mut unique_includes = Vec::new();
        push_unique_path(&mut unique_includes, &source_directory);
        for dir in include_dirs {
            push_unique_path(&mut unique_includes, dir);
        }
        let normalized_defines = normalize_defines(defines);
        Self {
            top: top.into(),
            source_directory,
            hdl_sources,
            include_dirs: unique_includes,
            defines: normalized_defines,
        }
    }

    /// Builds a spec from a [`PreparedBuild`], reusing its already-ordered `sources` list when
    /// populated and falling back to scanning `source_directory` only if `sources` is empty.
    pub(crate) fn from_prepared(prepared: &PreparedBuild) -> Result<Self, std::io::Error> {
        let existing: Vec<PathBuf> = prepared
            .sources
            .iter()
            .filter(|path| is_hdl_source(path))
            .cloned()
            .collect();
        if !existing.is_empty() {
            return Ok(Self::from_ordered(
                &prepared.sv_top,
                &prepared.source_directory,
                existing,
                &prepared.include_dirs,
                &prepared.defines,
            ));
        }

        let discovered = discover_hdl_sources(&prepared.source_directory)?;
        Ok(Self::from_ordered(
            &prepared.sv_top,
            &prepared.source_directory,
            discovered,
            &prepared.include_dirs,
            &prepared.defines,
        ))
    }

    /// Formats the Yosys `read_slang` frontend command line shared by IceStorm and Project X-Ray.
    pub(crate) fn yosys_read_slang_line(
        &self,
        build_directory: &Path,
        extra_flags: &[&str],
    ) -> String {
        let mut line = String::from("read_slang");
        for flag in extra_flags {
            line.push(' ');
            line.push_str(flag);
        }
        line.push_str(" -top ");
        line.push_str(&self.top);
        line.push_str(" -I ");
        line.push_str(SOURCE_DIR);

        let mut seen_includes = vec![SOURCE_DIR.to_owned()];
        for dir in &self.include_dirs {
            let rel = dir.strip_prefix(build_directory).unwrap_or(dir);
            let formatted = rel.to_string_lossy().replace('\\', "/");
            if !formatted.is_empty() && !seen_includes.iter().any(|existing| existing == &formatted)
            {
                seen_includes.push(formatted.clone());
                line.push_str(" -I ");
                line.push_str(&yosys_arg(&formatted));
            }
        }
        for (key, value) in &self.defines {
            line.push_str(" -D ");
            line.push_str(&yosys_arg(&format_define(key, value)));
        }
        for input in &self.hdl_sources {
            let rel = format!(
                "{SOURCE_DIR}/{}",
                input.file_name().unwrap_or_default().to_string_lossy()
            );
            line.push(' ');
            line.push_str(&yosys_arg(&rel));
        }
        line
    }

    /// Emits the Yosys synthesis script for Lattice iCE40 (IceStorm).
    pub(crate) fn yosys_ice40_script(&self, build_directory: &Path) -> String {
        let mut script = self.yosys_read_slang_line(build_directory, &[]);
        script.push_str("\nsynth_ice40 -top ");
        script.push_str(&self.top);
        script.push_str(" -json alchitry.json\n");
        script
    }

    /// Emits the Yosys synthesis script for Xilinx Artix-7 (Project X-Ray / openXC7).
    ///
    /// Passes `--target xilinx` so `read_slang` loads Yosys's Xilinx 7-series primitive
    /// libraries (`+/xilinx/cells_sim.v` and `+/xilinx/cells_xtra.v`) directly into Slang's
    /// blackbox library with parameter declarations intact (e.g. `BSCANE2`'s `JTAG_CHAIN`).
    pub(crate) fn yosys_xilinx_script(&self, build_directory: &Path) -> String {
        let mut script = self.yosys_read_slang_line(build_directory, &["--target", "xilinx"]);
        script.push_str("\nsynth_xilinx -top ");
        script.push_str(&self.top);
        script.push_str(" -flatten -arch xc7\nwrite_json alchitry.json\n");
        script
    }
}

pub(crate) fn discover_hdl_sources(directory: &Path) -> Result<Vec<PathBuf>, std::io::Error> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if is_hdl_source(&path) {
            files.push(path);
        }
    }
    Ok(sv_adapter::order_sv_source_paths(&files))
}

pub(crate) fn is_hdl_source(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("v") || extension.eq_ignore_ascii_case("sv")
        })
}

pub(crate) fn normalize_defines(defines: &[(String, String)]) -> Vec<(String, String)> {
    defines
        .iter()
        .filter_map(|(key, value)| {
            let key = key.trim();
            if key.is_empty() {
                None
            } else {
                Some((key.to_owned(), value.trim().to_owned()))
            }
        })
        .collect()
}

pub(crate) fn format_define(key: &str, value: &str) -> String {
    if value.is_empty() {
        key.to_owned()
    } else {
        format!("{key}={value}")
    }
}

pub(crate) fn push_unique_path(list: &mut Vec<PathBuf>, path: &Path) {
    let key = path.to_string_lossy().replace('\\', "/");
    if !list
        .iter()
        .any(|existing| existing.to_string_lossy().replace('\\', "/") == key)
    {
        list.push(path.to_path_buf());
    }
}

/// Quotes a single Yosys command argument safely when it contains whitespace or Yosys
/// metacharacters (`'`, `"`, `;`, `#`, `\`).
pub(crate) fn yosys_arg(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| if matches!(ch, '\r' | '\n') { ' ' } else { ch })
        .collect();
    let needs_quotes = sanitized.is_empty()
        || sanitized
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '\'' | '"' | ';' | '#' | '\\'));
    if !needs_quotes {
        return sanitized;
    }
    let mut out = String::with_capacity(sanitized.len() + 2);
    out.push('"');
    for ch in sanitized.chars() {
        match ch {
            '\\' | '"' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}
