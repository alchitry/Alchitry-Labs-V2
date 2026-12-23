use std::{fs, path::Path};

use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct XciMetadata {
    pub vlnv: Option<String>,
    pub part: Option<String>,
}

pub(super) fn parse(text: &str) -> Result<XciMetadata, String> {
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(json_error) => {
            return parse_xml(text)
                .ok_or_else(|| format!("invalid JSON or XML XCI metadata: {json_error}"));
        }
    };
    Ok(parse_json(&value))
}

fn parse_json(value: &Value) -> XciMetadata {
    let ip_inst = value.get("ip_inst").unwrap_or(value);
    let vlnv = ip_inst
        .get("component_reference")
        .or_else(|| ip_inst.get("vlnv"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let project_parameters = ip_inst
        .get("parameters")
        .and_then(|parameters| parameters.get("project_parameters"));
    let part = project_parameters
        .and_then(|parameters| parameter(parameters, "PART"))
        .or_else(|| {
            ip_inst
                .get("part")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            let device =
                project_parameters.and_then(|parameters| parameter(parameters, "DEVICE"))?;
            let package =
                project_parameters.and_then(|parameters| parameter(parameters, "PACKAGE"))?;
            let speed_grade = project_parameters
                .and_then(|parameters| parameter(parameters, "SPEEDGRADE"))
                .unwrap_or_default();
            Some(format!("{device}{package}{speed_grade}"))
        });
    XciMetadata { vlnv, part }
}

fn parameter(parameters: &Value, name: &str) -> Option<String> {
    let value = parameters.get(name)?;
    let value = value
        .as_array()
        .and_then(|values| values.first())
        .unwrap_or(value);
    value
        .get("value")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn parse_xml(text: &str) -> Option<XciMetadata> {
    let vlnv = xml_element(text, "component_reference").or_else(|| {
        Some(format!(
            "{}:{}:{}:{}",
            xml_element(text, "vendor")?,
            xml_element(text, "library")?,
            xml_element(text, "name")?,
            xml_element(text, "version")?
        ))
    });
    let part = xml_element(text, "part")
        .or_else(|| xml_parameter(text, "PART"))
        .or_else(|| {
            let device = xml_parameter(text, "DEVICE")?;
            let package = xml_parameter(text, "PACKAGE")?;
            let speed_grade = xml_parameter(text, "SPEEDGRADE").unwrap_or_default();
            Some(format!("{device}{package}{speed_grade}"))
        });
    (vlnv.is_some() || part.is_some()).then_some(XciMetadata { vlnv, part })
}

fn xml_parameter(text: &str, name: &str) -> Option<String> {
    let mut remaining = text;
    while let Some(open_start) = remaining.find('<') {
        let after_open = &remaining[open_start..];
        let open_end = after_open.find('>')?;
        let tag = &after_open[1..open_end];
        if !tag.trim_end().ends_with('/')
            && tag.split_whitespace().next().is_some_and(|tag_name| {
                tag_name.rsplit(':').next() == Some("configurableElementValue")
            })
            && xml_attr_matches_parameter(tag, name)
        {
            let closing = format!("</{}>", tag.split_whitespace().next()?);
            let content = &after_open[open_end + 1..];
            let close = content.find(&closing)?;
            return Some(content[..close].trim().to_owned());
        }
        remaining = &after_open[open_end + 1..];
    }
    None
}

fn xml_attr_matches_parameter(tag: &str, name: &str) -> bool {
    let mut rest = tag;
    while let Some(eq) = rest.find('=') {
        let attr_name = rest[..eq]
            .split_whitespace()
            .last()
            .unwrap_or_default()
            .rsplit(':')
            .next()
            .unwrap_or_default();
        let after_eq = rest[eq + 1..].trim_start();
        let Some(quote) = after_eq.chars().next().filter(|&c| c == '"' || c == '\'') else {
            rest = after_eq;
            continue;
        };
        let value_rest = &after_eq[1..];
        let Some(end_quote) = value_rest.find(quote) else {
            break;
        };
        let value = &value_rest[..end_quote];
        if attr_name.eq_ignore_ascii_case("referenceId") {
            let suffix = format!(".{name}");
            if value.eq_ignore_ascii_case(name)
                || value
                    .len()
                    .checked_sub(suffix.len())
                    .is_some_and(|start| value[start..].eq_ignore_ascii_case(&suffix))
            {
                return true;
            }
        }
        rest = &value_rest[end_quote + 1..];
    }
    false
}

fn xml_element(text: &str, target: &str) -> Option<String> {
    let mut remaining = text;
    while let Some(open_start) = remaining.find('<') {
        let after_open = &remaining[open_start..];
        let open_end = after_open.find('>')?;
        let tag = &after_open[1..open_end];
        let Some(tag_name) = tag.split_whitespace().next() else {
            remaining = &after_open[open_end + 1..];
            continue;
        };
        if !tag.trim_end().ends_with('/')
            && !tag_name.starts_with(['/', '!', '?'])
            && tag_name.rsplit(':').next() == Some(target)
        {
            let closing = format!("</{tag_name}>");
            let content = &after_open[open_end + 1..];
            let close = content.find(&closing)?;
            return Some(content[..close].trim().to_owned());
        }
        remaining = &after_open[open_end + 1..];
    }
    None
}

pub(super) fn inspect_simulation_files(
    directory: &Path,
    core_name: &str,
) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    inspect_directory(directory, core_name, false, false, &mut files);
    files.sort();
    files.dedup();
    files
}

fn inspect_directory(
    directory: &Path,
    core_name: &str,
    in_sim_directory: bool,
    in_rtl_directory: bool,
    files: &mut Vec<std::path::PathBuf>,
) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut entries = entries.filter_map(Result::ok).collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            let dir_name = entry.file_name();
            let dir_name = dir_name.to_str().unwrap_or_default();
            if dir_name.eq_ignore_ascii_case("example_design")
                || dir_name.eq_ignore_ascii_case("synth")
            {
                continue;
            }
            let is_sim_directory = in_sim_directory || dir_name.eq_ignore_ascii_case("sim");
            let is_rtl_directory = in_rtl_directory || dir_name.eq_ignore_ascii_case("rtl");
            inspect_directory(&path, core_name, is_sim_directory, is_rtl_directory, files);
        } else if file_type.is_file() {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let extension = path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_default();
            let is_netlist = name.eq_ignore_ascii_case(&format!("{core_name}_sim_netlist.v"));
            let is_stub = name.to_ascii_lowercase().ends_with("_stub.v")
                || name.to_ascii_lowercase().ends_with("_stub.sv");
            let is_hdl = matches!(
                extension.to_ascii_lowercase().as_str(),
                "v" | "sv" | "vh" | "svh"
            );
            let is_sim_source = (in_sim_directory || in_rtl_directory) && is_hdl && !is_stub;
            let is_template = extension.eq_ignore_ascii_case("veo");
            if is_netlist || is_sim_source || is_template {
                files.push(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{XciMetadata, inspect_simulation_files, parse};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-xci-test-{prefix}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_vivado_json_metadata() {
        let metadata = parse(
            r#"{"ip_inst":{"component_reference":"xilinx.com:ip:clk_wiz:6.0","parameters":{"project_parameters":{"DEVICE":[{"value":"xc7a35t"}],"PACKAGE":[{"value":"ftg256"}],"SPEEDGRADE":[{"value":"-1"}]}}}}"#,
        )
        .unwrap();
        assert_eq!(metadata.vlnv.as_deref(), Some("xilinx.com:ip:clk_wiz:6.0"));
        assert_eq!(metadata.part.as_deref(), Some("xc7a35tftg256-1"));
    }

    #[test]
    fn parses_alternate_json_metadata_shapes() {
        let direct_part =
            parse(r#"{"vlnv":"xilinx.com:ip:mig_7series:4.2","part":"xc7a35tftg256-2"}"#).unwrap();
        assert_eq!(
            direct_part,
            XciMetadata {
                vlnv: Some("xilinx.com:ip:mig_7series:4.2".to_owned()),
                part: Some("xc7a35tftg256-2".to_owned()),
            }
        );

        let project_part = parse(
            r#"{"ip_inst":{"vlnv":"xilinx.com:ip:fifo:1.0","parameters":{"project_parameters":{"PART":{"value":"xc7a100tcsg324-1"}}}}}"#,
        )
        .unwrap();
        assert_eq!(project_part.vlnv.as_deref(), Some("xilinx.com:ip:fifo:1.0"));
        assert_eq!(project_part.part.as_deref(), Some("xc7a100tcsg324-1"));
    }

    #[test]
    fn extracts_legacy_xml_metadata() {
        let metadata = parse(
            r#"<spirit:component><spirit:vendor>xilinx.com</spirit:vendor><spirit:library>ip</spirit:library><spirit:name>clk_wiz</spirit:name><spirit:version>6.0</spirit:version><spirit:configurableElementValue spirit:referenceId="DEVICE">xc7a35t</spirit:configurableElementValue><spirit:configurableElementValue spirit:referenceId="PACKAGE">ftg256</spirit:configurableElementValue><spirit:configurableElementValue spirit:referenceId="SPEEDGRADE">-1</spirit:configurableElementValue></spirit:component>"#,
        )
        .unwrap();
        assert_eq!(
            metadata,
            XciMetadata {
                vlnv: Some("xilinx.com:ip:clk_wiz:6.0".to_owned()),
                part: Some("xc7a35tftg256-1".to_owned()),
            }
        );
    }

    #[test]
    fn parses_xml_component_reference_and_direct_part_variants() {
        let with_direct = parse(
            r#"<xci><component_reference>xilinx.com:ip:bram:8.4</component_reference><part>xc7a35tftg256-1</part></xci>"#,
        )
        .unwrap();
        assert_eq!(
            with_direct,
            XciMetadata {
                vlnv: Some("xilinx.com:ip:bram:8.4".to_owned()),
                part: Some("xc7a35tftg256-1".to_owned()),
            }
        );

        let with_part_param = parse(
            r#"<spirit:component><spirit:configurableElementValue spirit:referenceId="PROJECT_PARAM.PART">xc7a50t-1</spirit:configurableElementValue></spirit:component>"#,
        )
        .unwrap();
        assert_eq!(with_part_param.vlnv, None);
        assert_eq!(with_part_param.part.as_deref(), Some("xc7a50t-1"));
    }

    #[test]
    fn parse_errors_on_invalid_input() {
        let err = parse("not json and no recognized xml tags").unwrap_err();
        assert!(err.contains("invalid JSON or XML XCI metadata"), "{err}");
    }

    #[test]
    fn inspect_simulation_files_filters_directories_stubs_and_collects_sim_sources() {
        let dir = TempDir::new("simfiles");
        let write = |rel: &str| {
            let p = dir.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "// stub\n").unwrap();
            p
        };

        let netlist = write("clk_wiz_0_sim_netlist.v");
        let veo = write("clk_wiz_0.veo");
        let sim_sv = write("sim/clk_wiz_0.sv");
        let rtl_vh = write("rtl/defs.vh");
        let _root_other = write("other.v");
        let _sim_stub_v = write("sim/clk_wiz_0_stub.v");
        let _rtl_stub_sv = write("rtl/clk_wiz_0_stub.sv");
        let _example = write("example_design/sim/ignored.v");
        let _synth = write("synth/rtl/ignored.v");

        let found = inspect_simulation_files(&dir.0, "clk_wiz_0");
        assert!(found.contains(&netlist), "{found:#?}");
        assert!(found.contains(&veo), "{found:#?}");
        assert!(found.contains(&sim_sv), "{found:#?}");
        assert!(found.contains(&rtl_vh), "{found:#?}");
        assert_eq!(found.len(), 4, "{found:#?}");
    }
}
