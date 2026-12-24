//! Versioned JSON persistence for Register Interface settings and shareable maps.

use std::{collections::HashSet, fs, path::Path};

use serde::{Deserialize, Serialize};

use super::number::{MAX_FRACTIONAL_BITS, Radix};

pub(crate) const REGISTER_MAP_VERSION: u32 = 1;

const fn default_version() -> u32 {
    REGISTER_MAP_VERSION
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedRegisterEntry {
    pub(crate) address: u32,
    #[serde(default)]
    pub(crate) label: String,
    #[serde(default)]
    pub(crate) radix: Radix,
    #[serde(default)]
    pub(crate) signed: bool,
    #[serde(default)]
    pub(crate) frac_bits: u32,
    #[serde(default)]
    pub(crate) watching: bool,
    #[serde(default)]
    pub(crate) show_graph: bool,
    #[serde(default)]
    pub(crate) show_bits: bool,
}

impl SavedRegisterEntry {
    pub(crate) fn new(address: u32) -> Self {
        Self {
            address,
            label: String::new(),
            radix: Radix::Decimal,
            signed: false,
            frac_bits: 0,
            watching: false,
            show_graph: false,
            show_bits: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RegisterMapFile {
    #[serde(default = "default_version")]
    pub(crate) version: u32,
    #[serde(default)]
    pub(crate) show_labels: bool,
    #[serde(default = "default_true")]
    pub(crate) show_config: bool,
    #[serde(default)]
    pub(crate) address_radix: Radix,
    #[serde(default)]
    pub(crate) registers: Vec<SavedRegisterEntry>,
}

impl Default for RegisterMapFile {
    fn default() -> Self {
        Self {
            version: REGISTER_MAP_VERSION,
            show_labels: false,
            show_config: true,
            address_radix: Radix::Decimal,
            registers: Vec::new(),
        }
    }
}

pub(crate) fn normalize_register_map(map: &mut RegisterMapFile) -> Result<(), String> {
    if map.version == 0 || map.version > REGISTER_MAP_VERSION {
        return Err(format!(
            "Unsupported register map version {} (expected 1..={REGISTER_MAP_VERSION})",
            map.version
        ));
    }
    let mut seen = HashSet::new();
    map.registers.retain(|entry| seen.insert(entry.address));
    for entry in &mut map.registers {
        entry.frac_bits = entry.frac_bits.min(MAX_FRACTIONAL_BITS);
    }
    Ok(())
}

pub(crate) fn serialize_register_map(map: &RegisterMapFile) -> Result<String, String> {
    let mut normalized = map.clone();
    normalized.version = REGISTER_MAP_VERSION;
    let _ = normalize_register_map(&mut normalized);
    let mut json = serde_json::to_string_pretty(&normalized)
        .map_err(|error| format!("Failed to serialize register map: {error}"))?;
    json.push('\n');
    Ok(json)
}

pub(crate) fn deserialize_register_map(json: &str) -> Result<RegisterMapFile, String> {
    let raw_value: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| format!("Failed to parse register map JSON: {error}"))?;
    let map_value = match raw_value.as_object().and_then(|obj| {
        if obj.contains_key("register_interface") && !obj.contains_key("registers") {
            obj.get("register_interface")
        } else {
            None
        }
    }) {
        Some(embedded) => embedded.clone(),
        None => raw_value,
    };
    let mut map: RegisterMapFile = serde_json::from_value(map_value)
        .map_err(|error| format!("Failed to parse register map JSON: {error}"))?;
    normalize_register_map(&mut map)?;
    Ok(map)
}

pub(crate) fn save_register_map_to_path(path: &Path, map: &RegisterMapFile) -> Result<(), String> {
    let json = serialize_register_map(map)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create directory {}: {error}", parent.display()))?;
    }
    fs::write(path, json).map_err(|error| format!("Failed to write {}: {error}", path.display()))
}

pub(crate) fn load_register_map_from_path(path: &Path) -> Result<RegisterMapFile, String> {
    let contents = fs::read_to_string(path)
        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    deserialize_register_map(&contents)
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "alchitry-regmap-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn json_round_trip_preserves_all_fields() {
        let original = RegisterMapFile {
            version: REGISTER_MAP_VERSION,
            show_labels: true,
            show_config: false,
            address_radix: Radix::Hex,
            registers: vec![
                SavedRegisterEntry {
                    address: 0x00,
                    label: "Control".to_owned(),
                    radix: Radix::Hex,
                    signed: false,
                    frac_bits: 0,
                    watching: true,
                    show_graph: false,
                    show_bits: true,
                },
                SavedRegisterEntry {
                    address: 0x10,
                    label: "PID Output".to_owned(),
                    radix: Radix::Decimal,
                    signed: true,
                    frac_bits: 12,
                    watching: true,
                    show_graph: true,
                    show_bits: false,
                },
                SavedRegisterEntry {
                    address: 0x20,
                    label: "GPIO Mask".to_owned(),
                    radix: Radix::Binary,
                    signed: false,
                    frac_bits: 0,
                    watching: false,
                    show_graph: false,
                    show_bits: true,
                },
            ],
        };

        let json = serialize_register_map(&original).unwrap();
        let decoded = deserialize_register_map(&json).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn backwards_compatibility_defaults_missing_fields_and_ignores_unknown_keys() {
        // Minimal legacy / hand-authored JSON missing version, panel flags, and optional row keys,
        // plus extra forward-compatible fields.
        let minimal_json = r#"{
            "future_panel_flag": 123,
            "registers": [
                {
                    "address": 4,
                    "future_row_note": "ignored"
                },
                {
                    "address": 8,
                    "label": "ADC",
                    "frac_bits": 99,
                    "watching": true
                },
                {
                    "address": 4,
                    "label": "Duplicate address ignored"
                }
            ]
        }"#;

        let map = deserialize_register_map(minimal_json).unwrap();
        assert_eq!(map.version, REGISTER_MAP_VERSION);
        assert!(!map.show_labels);
        assert!(map.show_config);
        assert_eq!(map.address_radix, Radix::Decimal);
        assert_eq!(map.registers.len(), 2);
        assert_eq!(map.registers[0], SavedRegisterEntry::new(4));
        assert_eq!(map.registers[1].address, 8);
        assert_eq!(map.registers[1].label, "ADC");
        assert_eq!(map.registers[1].frac_bits, MAX_FRACTIONAL_BITS);
        assert!(map.registers[1].watching);
        assert!(!map.registers[1].show_graph);
        assert!(!map.registers[1].show_bits);
    }

    #[test]
    fn rejects_unsupported_schema_versions() {
        let zero = r#"{"version": 0, "registers": []}"#;
        assert!(deserialize_register_map(zero).is_err());

        let future = r#"{"version": 99, "registers": []}"#;
        let err = deserialize_register_map(future).unwrap_err();
        assert!(err.contains("Unsupported register map version 99"), "{err}");
    }

    #[test]
    fn deserialize_extracts_embedded_register_interface_from_workspace_json() {
        let workspace_json = r#"{
            "version": 1,
            "register_interface": {
                "version": 1,
                "show_labels": true,
                "registers": [
                    { "address": 12, "label": "PWM", "radix": "hex" }
                ]
            }
        }"#;
        let map = deserialize_register_map(workspace_json).unwrap();
        assert!(map.show_labels);
        assert_eq!(map.registers.len(), 1);
        assert_eq!(map.registers[0].address, 12);
        assert_eq!(map.registers[0].label, "PWM");
        assert_eq!(map.registers[0].radix, Radix::Hex);
    }

    #[test]
    fn save_and_load_creates_parent_directory_and_round_trips() {
        let root = temp_dir("save-load");
        let path = root.join("exports").join("registers.json");
        assert!(!path.exists());

        let map = RegisterMapFile {
            show_labels: true,
            registers: vec![SavedRegisterEntry {
                address: 0x100,
                label: "Status".to_owned(),
                radix: Radix::Hex,
                signed: false,
                frac_bits: 0,
                watching: false,
                show_graph: true,
                show_bits: true,
            }],
            ..RegisterMapFile::default()
        };

        save_register_map_to_path(&path, &map).unwrap();
        assert!(path.is_file());
        let loaded = load_register_map_from_path(&path).unwrap();
        assert_eq!(loaded, map);

        let _ = fs::remove_dir_all(&root);
    }
}
