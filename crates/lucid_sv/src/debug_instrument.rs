//! Hardware debugger component selection, Lucid-to-SV signal resolution,
//! external monomorphization descriptors, and Vivado CDC XDC generation.

use crate::NameMap;

/// Independently configurable flexible-buffer mode for debugger instrumentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstrumentFlexBuffer {
    None,
    PowerOfTwo,
    ByteExact,
}

/// Independently configurable compression mode for debugger instrumentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstrumentRleMode {
    Off,
    Word,
    Byte,
}

/// Transport adapter to instantiate alongside the composable debugger stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstrumentTransport {
    Jtag { chain: u8 },
    Spi,
    Ft,
}

/// One tapped signal to wire into the probe bus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TappedSignal {
    /// Hierarchical Lucid path relative to the top module (e.g. `"ctr.q"` or `"sub.rx_data"`).
    pub lucid_path: String,
    /// Bit width of this signal.
    pub width: u32,
}

/// Full specification for staging composable hardware debugger RTL components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebugInstrumentSpec {
    pub top_module: String,
    pub clock_lucid: String,
    pub reset_lucid: Option<String>,
    pub flex_buffer: InstrumentFlexBuffer,
    pub rle_mode: InstrumentRleMode,
    pub transport: InstrumentTransport,
    pub probe_width: u32,
    pub capture_width: u32,
    pub trigger_width: u32,
    pub ram_width: u32,
    pub ram_depth: u32,
    pub page_words: u32,
    pub tag_width: u32,
    pub capabilities: u32,
    pub enable_streaming: bool,
    pub enable_decimation: bool,
    pub enable_holdoff: bool,
    pub schema_hash: u64,
    pub signals: Vec<TappedSignal>,
}

/// Summary of staged hardware debugger geometry and components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstrumentedResult {
    pub probe_width: u32,
    pub capture_width: u32,
    pub required_components: Vec<&'static str>,
}

impl DebugInstrumentSpec {
    pub const fn uses_word_rle(&self) -> bool {
        matches!(self.rle_mode, InstrumentRleMode::Word)
            && !matches!(self.flex_buffer, InstrumentFlexBuffer::ByteExact)
    }

    pub const fn uses_delta_rle(&self) -> bool {
        matches!(self.rle_mode, InstrumentRleMode::Byte)
            || (matches!(self.flex_buffer, InstrumentFlexBuffer::ByteExact)
                && matches!(self.rle_mode, InstrumentRleMode::Word))
    }

    pub const fn enable_delta(&self) -> bool {
        matches!(self.rle_mode, InstrumentRleMode::Byte)
    }

    pub const fn uses_byte_packer(&self) -> bool {
        self.uses_delta_rle() || matches!(self.flex_buffer, InstrumentFlexBuffer::ByteExact)
    }

    pub const fn has_flex_buffer(&self) -> bool {
        !matches!(self.flex_buffer, InstrumentFlexBuffer::None)
    }
}

/// Checks whether `ident` appears as a standalone Verilog identifier in `sv_text`.
fn has_sv_ident(sv_text: &str, ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    let is_ident_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let bytes = sv_text.as_bytes();
    let mut start = 0;
    while let Some(rel) = sv_text[start..].find(ident) {
        let pos = start + rel;
        let end = pos + ident.len();
        let before_ok = pos == 0 || !is_ident_byte(bytes[pos - 1]);
        let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

fn format_flattened_sv_select(sv_name: &str, dims: &[u32], suffix: &str) -> String {
    if dims.len() <= 1 || suffix.is_empty() {
        return format!("{sv_name}{suffix}");
    }
    let mut indices = Vec::new();
    let mut rest = suffix.trim();
    while let Some(after_open) = rest.strip_prefix('[') {
        let Some(close) = after_open.find(']') else {
            return format!("{sv_name}{suffix}");
        };
        let inner = after_open[..close].trim();
        let Ok(idx) = inner.replace('_', "").parse::<u32>() else {
            return format!("{sv_name}{suffix}");
        };
        indices.push(idx);
        rest = after_open[close + 1..].trim_start();
    }
    if !rest.is_empty() || indices.is_empty() || indices.len() > dims.len() {
        return format!("{sv_name}{suffix}");
    }
    let mut bit_offset: u32 = 0;
    for (dim_idx, &sel) in indices.iter().enumerate() {
        if sel >= dims[dim_idx] {
            return format!("{sv_name}{suffix}");
        }
        let stride: u32 = dims[dim_idx + 1..].iter().copied().product();
        let Some(delta) = sel.checked_mul(stride) else {
            return format!("{sv_name}{suffix}");
        };
        let Some(next) = bit_offset.checked_add(delta) else {
            return format!("{sv_name}{suffix}");
        };
        bit_offset = next;
    }
    let elem_width: u32 = dims[indices.len()..].iter().copied().product();
    if elem_width <= 1 {
        format!("{sv_name}[{bit_offset}]")
    } else {
        format!("{sv_name}[{}:{bit_offset}]", bit_offset + elem_width - 1)
    }
}

/// Resolves a Lucid signal expression (such as `"ctr.q"`, `"ctr.q[3:0]"`, `"state"`,
/// `"led"`, or `"pkt.header"`) within a specific module using `NameMap` and optional SV text.
pub fn resolve_sv_signal_in_module_with_sv(
    name_map: &NameMap,
    sv_module: &str,
    sv_text: Option<&str>,
    lucid_sig: &str,
) -> String {
    let (base, suffix) = match lucid_sig.find('[') {
        Some(idx) => (&lucid_sig[..idx], &lucid_sig[idx..]),
        None => (lucid_sig, ""),
    };

    if let Some(m) = name_map.modules.iter().find(|m| m.sv_module == sv_module) {
        if let Some(s) = m.signals.iter().find(|s| s.lucid_name == base) {
            return format_flattened_sv_select(&s.sv_name, &s.dims, suffix);
        }
        let with_q = format!("{base}.q");
        if let Some(s) = m.signals.iter().find(|s| s.lucid_name == with_q) {
            return format_flattened_sv_select(&s.sv_name, &s.dims, suffix);
        }
        if let Some((dff, member)) = base.split_once(".q.") {
            let dff_q = format!("{dff}.q");
            if let Some(s) = m.signals.iter().find(|s| s.lucid_name == dff_q) {
                return format!("{}.{member}{suffix}", s.sv_name);
            }
        }
        if let Some((dff, member)) = base.split_once(".d.") {
            let dff_d = format!("{dff}.d");
            if let Some(s) = m.signals.iter().find(|s| s.lucid_name == dff_d) {
                return format!("{}.{member}{suffix}", s.sv_name);
            }
        }
        if let Some((lhs, rhs)) = base.split_once('.')
            && rhs != "q"
            && rhs != "d"
        {
            if let Some(s) = m.signals.iter().find(|s| s.lucid_name == lhs) {
                return format!("{}.{rhs}{suffix}", s.sv_name);
            }
            let lhs_q = format!("{lhs}.q");
            if let Some(s) = m.signals.iter().find(|s| s.lucid_name == lhs_q) {
                return format!("{}.{rhs}{suffix}", s.sv_name);
            }
        }
    }

    // Fallback to standard Lucid-to-SV naming conventions
    if let Some((dff, member)) = base.split_once(".q.") {
        return format!("D_{}_q.{member}{suffix}", crate::sv_signal_name(dff));
    }
    if let Some((dff, member)) = base.split_once(".d.") {
        return format!("D_{}_d.{member}{suffix}", crate::sv_signal_name(dff));
    }
    if let Some((dff, field)) = base.split_once('.') {
        if field == "q" {
            return format!("D_{}_q{suffix}", crate::sv_signal_name(dff));
        }
        if field == "d" {
            return format!("D_{}_d{suffix}", crate::sv_signal_name(dff));
        }
        return format!("{}.{field}{suffix}", crate::sv_signal_name(dff));
    }

    let sv_base = crate::sv_signal_name(base);
    if let Some(text) = sv_text {
        let dff_q = format!("D_{sv_base}_q");
        if !has_sv_ident(text, &sv_base) && has_sv_ident(text, &dff_q) {
            return format!("{dff_q}{suffix}");
        }
    }
    format!("{sv_base}{suffix}")
}

/// Returns the deduplicated list of built-in library component paths required to
/// synthesize a composable debugger pipeline for `(flex_buffer, rle_mode, transport, has_trigger)`.
pub fn required_debugger_components(
    flex_buffer: InstrumentFlexBuffer,
    rle_mode: InstrumentRleMode,
    transport: InstrumentTransport,
    has_trigger: bool,
) -> Vec<&'static str> {
    let mut comps = vec![
        "Memory/simple_dual_port_ram.v",
        "Debug/dbg_defs.luc",
        "Debug/dbg_reg_bank.luc",
        "Debug/dbg_mem_ctrl.luc",
    ];
    if has_trigger {
        comps.push("Debug/dbg_trigger_basic.luc");
    }

    match flex_buffer {
        InstrumentFlexBuffer::None => {}
        InstrumentFlexBuffer::PowerOfTwo => {
            comps.extend(["Debug/dbg_compactor.luc", "Debug/dbg_packer_pow2.luc"]);
        }
        InstrumentFlexBuffer::ByteExact => {
            comps.extend([
                "Debug/dbg_compactor.luc",
                "Debug/dbg_packer_pow2.luc",
                "Debug/dbg_sub_byte_packer.luc",
            ]);
        }
    }

    let uses_word_rle = matches!(rle_mode, InstrumentRleMode::Word)
        && !matches!(flex_buffer, InstrumentFlexBuffer::ByteExact);
    let uses_delta_rle = matches!(rle_mode, InstrumentRleMode::Byte)
        || (matches!(flex_buffer, InstrumentFlexBuffer::ByteExact)
            && matches!(rle_mode, InstrumentRleMode::Word));

    if uses_word_rle {
        comps.extend(["Debug/dbg_word_rle.luc", "Debug/dbg_rle_coalescer.luc"]);
    } else if uses_delta_rle {
        comps.extend(["Debug/dbg_delta_rle.luc", "Debug/dbg_byte_packer.luc"]);
    } else if matches!(flex_buffer, InstrumentFlexBuffer::ByteExact) {
        comps.push("Debug/dbg_byte_packer.luc");
    }

    match transport {
        InstrumentTransport::Jtag { .. } => {
            comps.extend([
                "Primitives/bscane2.v",
                "Memory/async_fifo.luc",
                "Debug/dbg_proto_slave.luc",
                "Debug/dbg_jtag_tap_bridge.luc",
                "Debug/dbg_transport_jtag.luc",
            ]);
        }
        InstrumentTransport::Spi => {
            comps.extend([
                "Interfaces/spi_peripheral.luc",
                "Debug/dbg_proto_slave.luc",
                "Debug/dbg_transport_spi.luc",
            ]);
        }
        InstrumentTransport::Ft => {
            // Reserved for future 32-bit Interfaces/ft.luc transport frontend.
        }
    }

    comps
}

fn param_min_u64(val: u64) -> lucid_analysis::value::Value {
    let int = num_bigint::BigInt::from(val);
    let width = lucid_analysis::value::BitList::minimum_bits(&int);
    lucid_analysis::value::Value::Bits(lucid_analysis::value::BitList::from_bigint(
        &int, width, false,
    ))
}

fn param_u32(val: u32) -> lucid_analysis::value::Value {
    let int = num_bigint::BigInt::from(val);
    lucid_analysis::value::Value::Bits(lucid_analysis::value::BitList::from_bigint(&int, 32, false))
}

/// Returns the concrete [`crate::ExternalLucidInstance`] descriptors for every
/// composable debugger stage and transport instantiated in `spec.top_module`, so
/// `lucid_sv` monomorphization emits matching specializations and SV dispatch wrappers.
pub fn debugger_external_instances(
    spec: &DebugInstrumentSpec,
) -> Vec<crate::ExternalLucidInstance> {
    let hash_lo = (spec.schema_hash & 0xFFFF_FFFF) as u32;
    let hash_hi = (spec.schema_hash >> 32) as u32;
    let uses_word_rle = spec.uses_word_rle();
    let uses_delta_rle = spec.uses_delta_rle();
    let uses_byte_packer = spec.uses_byte_packer();
    let hysteresis = if spec.page_words > 0 && spec.page_words < spec.ram_depth {
        spec.page_words
    } else {
        4
    };

    let mut instances = Vec::new();

    // 1. Register bank
    instances.push(crate::ExternalLucidInstance {
        module: "dbg_reg_bank".to_owned(),
        params: vec![
            (
                "PROBE_WIDTH".to_owned(),
                param_min_u64(u64::from(spec.probe_width)),
            ),
            (
                "CAPTURE_WIDTH".to_owned(),
                param_min_u64(u64::from(spec.capture_width)),
            ),
            (
                "TRIGGER_WIDTH".to_owned(),
                param_min_u64(u64::from(spec.trigger_width)),
            ),
            (
                "RAM_WIDTH".to_owned(),
                param_min_u64(u64::from(spec.ram_width)),
            ),
            (
                "RAM_DEPTH".to_owned(),
                param_min_u64(u64::from(spec.ram_depth)),
            ),
            (
                "PAGE_WORDS".to_owned(),
                param_min_u64(u64::from(spec.page_words)),
            ),
            ("SCHEMA_HASH_LO".to_owned(), param_u32(hash_lo)),
            ("SCHEMA_HASH_HI".to_owned(), param_u32(hash_hi)),
            ("CAPS".to_owned(), param_u32(spec.capabilities)),
            (
                "HAS_FLEX".to_owned(),
                param_min_u64(u64::from(spec.has_flex_buffer())),
            ),
            (
                "ENABLE_STREAMING".to_owned(),
                param_min_u64(u64::from(spec.enable_streaming)),
            ),
            (
                "ENABLE_DECIMATION".to_owned(),
                param_min_u64(u64::from(spec.enable_decimation)),
            ),
            (
                "ENABLE_HOLDOFF".to_owned(),
                param_min_u64(u64::from(spec.enable_holdoff)),
            ),
        ],
    });

    // 2. Per-bit basic trigger matcher (omitted entirely when trigger_width == 0)
    if spec.trigger_width > 0 {
        instances.push(crate::ExternalLucidInstance {
            module: "dbg_trigger_basic".to_owned(),
            params: vec![
                (
                    "WIDTH".to_owned(),
                    param_min_u64(u64::from(spec.probe_width)),
                ),
                (
                    "TRIG_WIDTH".to_owned(),
                    param_min_u64(u64::from(spec.trigger_width)),
                ),
                (
                    "ENABLE_HOLDOFF".to_owned(),
                    param_min_u64(u64::from(spec.enable_holdoff)),
                ),
            ],
        });
    }

    // 3. Optional flexible-buffer front-end stages
    match spec.flex_buffer {
        InstrumentFlexBuffer::None => {}
        InstrumentFlexBuffer::PowerOfTwo => {
            instances.push(crate::ExternalLucidInstance {
                module: "dbg_compactor".to_owned(),
                params: vec![
                    (
                        "IN_WIDTH".to_owned(),
                        param_min_u64(u64::from(spec.probe_width)),
                    ),
                    (
                        "OUT_WIDTH".to_owned(),
                        param_min_u64(u64::from(spec.capture_width)),
                    ),
                ],
            });
            instances.push(crate::ExternalLucidInstance {
                module: "dbg_packer_pow2".to_owned(),
                params: vec![(
                    "WIDTH".to_owned(),
                    param_min_u64(u64::from(spec.capture_width)),
                )],
            });
        }
        InstrumentFlexBuffer::ByteExact => {
            instances.push(crate::ExternalLucidInstance {
                module: "dbg_compactor".to_owned(),
                params: vec![
                    (
                        "IN_WIDTH".to_owned(),
                        param_min_u64(u64::from(spec.probe_width)),
                    ),
                    (
                        "OUT_WIDTH".to_owned(),
                        param_min_u64(u64::from(spec.capture_width)),
                    ),
                ],
            });
            instances.push(crate::ExternalLucidInstance {
                module: "dbg_sub_byte_packer".to_owned(),
                params: vec![(
                    "WIDTH".to_owned(),
                    param_min_u64(u64::from(spec.capture_width)),
                )],
            });
        }
    }

    // 4. Optional compression / byte-packing stages
    if uses_word_rle {
        instances.push(crate::ExternalLucidInstance {
            module: "dbg_word_rle".to_owned(),
            params: vec![
                (
                    "DATA_WIDTH".to_owned(),
                    param_min_u64(u64::from(spec.capture_width)),
                ),
                (
                    "TAG_WIDTH".to_owned(),
                    param_min_u64(u64::from(spec.tag_width)),
                ),
            ],
        });
        instances.push(crate::ExternalLucidInstance {
            module: "dbg_rle_coalescer".to_owned(),
            params: vec![
                (
                    "DATA_WIDTH".to_owned(),
                    param_min_u64(u64::from(spec.capture_width)),
                ),
                (
                    "TAG_WIDTH".to_owned(),
                    param_min_u64(u64::from(spec.tag_width)),
                ),
            ],
        });
    } else if uses_delta_rle {
        instances.push(crate::ExternalLucidInstance {
            module: "dbg_delta_rle".to_owned(),
            params: vec![
                (
                    "CAPTURE_WIDTH".to_owned(),
                    param_min_u64(u64::from(spec.capture_width)),
                ),
                (
                    "ENABLE_DELTA".to_owned(),
                    param_min_u64(u64::from(spec.enable_delta())),
                ),
            ],
        });
    }

    if uses_byte_packer {
        let num_bytes = spec.capture_width.div_ceil(8);
        let ram_bytes = spec.ram_width / 8;
        let max_tok_bytes = if uses_delta_rle {
            (num_bytes + 2).max(4)
        } else {
            num_bytes
        };
        let page_words = if uses_delta_rle { spec.page_words } else { 8 };
        instances.push(crate::ExternalLucidInstance {
            module: "dbg_byte_packer".to_owned(),
            params: vec![
                ("RAM_BYTES".to_owned(), param_min_u64(u64::from(ram_bytes))),
                ("NUM_BYTES".to_owned(), param_min_u64(u64::from(num_bytes))),
                (
                    "MAX_TOK_BYTES".to_owned(),
                    param_min_u64(u64::from(max_tok_bytes)),
                ),
                ("PAGED".to_owned(), param_min_u64(u64::from(uses_delta_rle))),
                (
                    "PAGE_WORDS".to_owned(),
                    param_min_u64(u64::from(page_words)),
                ),
            ],
        });
    }

    // 5. Unified zero-bubble memory controller
    instances.push(crate::ExternalLucidInstance {
        module: "dbg_mem_ctrl".to_owned(),
        params: vec![
            (
                "RAM_WIDTH".to_owned(),
                param_min_u64(u64::from(spec.ram_width)),
            ),
            (
                "RAM_DEPTH".to_owned(),
                param_min_u64(u64::from(spec.ram_depth)),
            ),
            (
                "HYSTERESIS".to_owned(),
                param_min_u64(u64::from(hysteresis)),
            ),
            (
                "USE_RAW_ENTRY".to_owned(),
                param_min_u64(u64::from(uses_word_rle)),
            ),
            (
                "ENABLE_STREAMING".to_owned(),
                param_min_u64(u64::from(spec.enable_streaming)),
            ),
        ],
    });

    // 6. Transport adapter
    match spec.transport {
        InstrumentTransport::Jtag { chain } => {
            instances.push(crate::ExternalLucidInstance {
                module: "dbg_transport_jtag".to_owned(),
                params: vec![("JTAG_CHAIN".to_owned(), param_min_u64(u64::from(chain)))],
            });
        }
        InstrumentTransport::Spi => {
            instances.push(crate::ExternalLucidInstance {
                module: "dbg_transport_spi".to_owned(),
                params: Vec::new(),
            });
        }
        InstrumentTransport::Ft => {}
    }

    instances
}

/// Generates Vivado XDC timing constraints for the `BSCANE2` JTAG clock domain,
/// closed-loop toggle handshakes (`flags_*` and `resp_*`), and the 2 remaining
/// `async_fifo` Gray-code CDC bridges (`h2d_fifo` and `stream_fifo`) inside
/// `dbg_jtag_tap_bridge`.
pub fn generate_vivado_debugger_xdc(tck_max_mhz: f64) -> String {
    let period_ns = 1000.0 / tck_max_mhz.max(1.0);
    format!(
        "# Alchitry In-Chip Hardware Debugger CDC & JTAG Constraints\n\
         create_clock -name alchitry_dbg_tck -period {period_ns:.3} [get_pins -hier -filter {{NAME =~ *bscan*/TCK}}]\n\
         set_property -quiet ASYNC_REG TRUE [get_cells -quiet -hier -filter {{NAME =~ *flags_req_s* || NAME =~ *flags_ack_s* || NAME =~ *resp_req_s* || NAME =~ *resp_ack_s*}}]\n\
         set_property -quiet ASYNC_REG TRUE [get_cells -quiet -hier -filter {{NAME =~ *h2d_fifo*wsync* || NAME =~ *h2d_fifo*rsync* || NAME =~ *stream_fifo*wsync* || NAME =~ *stream_fifo*rsync*}}]\n\
         set_false_path -quiet -to [get_cells -quiet -hier -filter {{NAME =~ *flags_req_s0* || NAME =~ *flags_ack_s0* || NAME =~ *resp_req_s0* || NAME =~ *resp_ack_s0*}}]\n\
         set_false_path -quiet -from [get_cells -quiet -hier -filter {{NAME =~ *flags_hold*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *flags_tck*}}]\n\
         set_false_path -quiet -from [get_cells -quiet -hier -filter {{NAME =~ *resp_hold*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *resp_tck*}}]\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *h2d_fifo*gwsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *h2d_fifo*rsync*}}] 10.0\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *h2d_fifo*grsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *h2d_fifo*wsync*}}] 10.0\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*gwsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*rsync*}}] 10.0\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*grsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*wsync*}}] 10.0\n\
         set_false_path -quiet -from [get_cells -quiet -hier -filter {{NAME =~ *h2d_fifo*ram*mem_reg*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *h2d_fifo*ram*read_data_reg*}}]\n\
         set_false_path -quiet -from [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*ram*mem_reg*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*ram*read_data_reg*}}]\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ModuleName, SignalName};

    #[test]
    fn required_components_cover_all_nine_orthogonal_combinations() {
        let flex_modes = [
            InstrumentFlexBuffer::None,
            InstrumentFlexBuffer::PowerOfTwo,
            InstrumentFlexBuffer::ByteExact,
        ];
        let rle_modes = [
            InstrumentRleMode::Off,
            InstrumentRleMode::Word,
            InstrumentRleMode::Byte,
        ];

        for flex in flex_modes {
            for rle in rle_modes {
                let jtag = required_debugger_components(
                    flex,
                    rle,
                    InstrumentTransport::Jtag { chain: 4 },
                    true,
                );
                assert!(jtag.contains(&"Debug/dbg_reg_bank.luc"));
                assert!(jtag.contains(&"Debug/dbg_trigger_basic.luc"));
                assert!(jtag.contains(&"Debug/dbg_mem_ctrl.luc"));
                assert!(jtag.contains(&"Debug/dbg_proto_slave.luc"));
                assert!(jtag.contains(&"Debug/dbg_transport_jtag.luc"));
                assert!(!jtag.iter().any(|c| c.contains("dbg_core_")));

                let spi = required_debugger_components(flex, rle, InstrumentTransport::Spi, true);
                assert!(spi.contains(&"Interfaces/spi_peripheral.luc"));
                assert!(spi.contains(&"Debug/dbg_proto_slave.luc"));
                assert!(spi.contains(&"Debug/dbg_transport_spi.luc"));
            }
        }

        // Omitting triggers drops dbg_trigger_basic.luc completely
        let no_trig = required_debugger_components(
            InstrumentFlexBuffer::None,
            InstrumentRleMode::Off,
            InstrumentTransport::Spi,
            false,
        );
        assert!(!no_trig.contains(&"Debug/dbg_trigger_basic.luc"));

        // ByteExact + Word uses delta_rle + byte_packer (not word_rle)
        let be_word = required_debugger_components(
            InstrumentFlexBuffer::ByteExact,
            InstrumentRleMode::Word,
            InstrumentTransport::Spi,
            true,
        );
        assert!(be_word.contains(&"Debug/dbg_sub_byte_packer.luc"));
        assert!(be_word.contains(&"Debug/dbg_delta_rle.luc"));
        assert!(be_word.contains(&"Debug/dbg_byte_packer.luc"));
        assert!(!be_word.contains(&"Debug/dbg_word_rle.luc"));
    }

    #[test]
    fn vivado_xdc_constrains_two_fifos_and_two_toggle_handshakes() {
        let xdc = generate_vivado_debugger_xdc(30.0);
        assert!(xdc.contains("alchitry_dbg_tck"));
        assert!(!xdc.contains("set_clock_groups"));
        assert!(xdc.contains("ASYNC_REG TRUE"));
        for fifo in ["h2d_fifo", "stream_fifo"] {
            assert!(xdc.contains(&format!("*{fifo}*gwsync*")));
            assert!(xdc.contains(&format!("*{fifo}*grsync*")));
            assert!(xdc.contains(&format!("*{fifo}*ram*mem_reg*")));
            assert!(xdc.contains(&format!("*{fifo}*ram*read_data_reg*")));
        }
        assert!(xdc.contains("*resp_req_s*"));
        assert!(xdc.contains("*resp_hold*"));
        assert!(xdc.contains("*resp_tck*"));
        assert!(!xdc.contains("*resp_data_tck*"));
        assert!(!xdc.contains("cfg_fifo"));
        assert!(!xdc.contains("cmd_fifo"));
        assert!(!xdc.contains("resp_fifo"));

        let be_off_spec = DebugInstrumentSpec {
            top_module: "alchitry_top".into(),
            clock_lucid: "clk".into(),
            reset_lucid: None,
            flex_buffer: InstrumentFlexBuffer::ByteExact,
            rle_mode: InstrumentRleMode::Off,
            transport: InstrumentTransport::Jtag { chain: 2 },
            probe_width: 12,
            capture_width: 12,
            trigger_width: 0,
            ram_width: 32,
            ram_depth: 256,
            page_words: 0,
            tag_width: 0,
            capabilities: 0x42,
            enable_streaming: false,
            enable_decimation: false,
            enable_holdoff: false,
            schema_hash: 0x1234,
            signals: vec![],
        };
        let ext = debugger_external_instances(&be_off_spec);
        assert!(
            !ext.iter().any(|i| i.module == "dbg_trigger_basic"),
            "dbg_trigger_basic must be omitted when trigger_width == 0"
        );
        let bp = ext
            .iter()
            .find(|i| i.module == "dbg_byte_packer")
            .expect("dbg_byte_packer must be instantiated for (ByteExact, Off)");
        assert!(
            bp.params
                .iter()
                .any(|(k, v)| k == "PAGE_WORDS" && *v == param_min_u64(8)),
            "non-paged dbg_byte_packer must use PAGE_WORDS == 8 matching RTL constraint and glue"
        );
    }

    #[test]
    fn resolves_dff_slices_and_flattened_array_indices() {
        let name_map = NameMap {
            sv_modules: Vec::new(),
            modules: vec![ModuleName {
                lucid_module: "alchitry_top".into(),
                lucid_file: "alchitry_top.luc".into(),
                sv_module: "alchitry_top".into(),
                sv_file: "alchitry_top.sv".into(),
                signals: vec![
                    SignalName {
                        lucid_name: "ctr.q".into(),
                        sv_name: "D_ctr_q".into(),
                        kind: "DffQ".into(),
                        start: 0,
                        end: 0,
                        shape: None,
                        dims: vec![8],
                        signed: false,
                    },
                    SignalName {
                        lucid_name: "arr.q".into(),
                        sv_name: "D_arr_q".into(),
                        kind: "DffQ".into(),
                        start: 0,
                        end: 0,
                        shape: None,
                        dims: vec![4, 8],
                        signed: false,
                    },
                ],
                instances: Vec::new(),
                timing_constraints: Vec::new(),
            }],
        };

        assert_eq!(
            resolve_sv_signal_in_module_with_sv(&name_map, "alchitry_top", None, "ctr.q[3:0]"),
            "D_ctr_q[3:0]"
        );
        assert_eq!(
            resolve_sv_signal_in_module_with_sv(&name_map, "alchitry_top", None, "arr.q[2]"),
            "D_arr_q[23:16]"
        );
    }
}
