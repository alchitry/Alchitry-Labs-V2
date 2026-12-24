use std::path::Path;

use alchitry_boards::Board;

use crate::board::BoardHardwareExt;
use crate::error::{InterfaceError, Result};

const XILINX_PREAMBLE_SYNC: &[u8] = &[0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0];

/// Parsed metadata fields from a Xilinx `.bit` file TLV header.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XilinxBitHeader {
    pub design_name: Option<String>,
    pub part_name: Option<String>,
    pub build_date: Option<String>,
    pub build_time: Option<String>,
}

impl XilinxBitHeader {
    /// Formats a concise one-line summary of the populated metadata fields.
    pub fn summary(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(part) = &self.part_name {
            parts.push(format!("part={part}"));
        }
        if let Some(design) = &self.design_name {
            parts.push(format!("design={design}"));
        }
        match (&self.build_date, &self.build_time) {
            (Some(date), Some(time)) => parts.push(format!("built={date} {time}")),
            (Some(date), None) => parts.push(format!("built={date}")),
            (None, Some(time)) => parts.push(format!("built={time}")),
            (None, None) => {}
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }
}

/// A parsed Xilinx `.bit` file split into its header metadata and raw `.bin` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedBitFile<'a> {
    pub header: XilinxBitHeader,
    pub payload: &'a [u8],
}

/// Bitstream data normalized to raw FPGA configuration bytes ready to send to hardware.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedBitstream<'a> {
    pub payload: &'a [u8],
    pub header: Option<XilinxBitHeader>,
}

/// Returns `true` if `path` has a `.bit` extension (case-insensitive).
pub fn is_bit_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("bit"))
}

/// Returns `true` if `data` begins with a Xilinx `.bit` file header preamble.
pub fn is_xilinx_bit(data: &[u8]) -> bool {
    let Some(prefix_bytes) = data.get(..2) else {
        return false;
    };
    let prefix_size = u16::from_be_bytes([prefix_bytes[0], prefix_bytes[1]]) as usize;
    let Some(header_end) = 2usize.checked_add(prefix_size) else {
        return false;
    };
    let Some(preamble) = data.get(2..header_end) else {
        return false;
    };
    preamble.starts_with(XILINX_PREAMBLE_SYNC)
        && data.get(header_end..header_end + 3) == Some(b"\0\x01a")
}

/// Parses a Xilinx `.bit` bitstream, returning its header metadata and raw configuration payload.
pub fn parse_xilinx_bit(bitstream: &[u8]) -> Result<ParsedBitFile<'_>> {
    let invalid = |msg: &str| InterfaceError::InvalidBitstream(msg.to_owned());

    let prefix_size = bitstream
        .get(..2)
        .map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]) as usize)
        .ok_or_else(|| invalid("truncated Xilinx .bit header"))?;
    let mut offset = 2usize
        .checked_add(prefix_size)
        .ok_or_else(|| invalid("invalid Xilinx .bit header length"))?;
    let preamble = bitstream
        .get(2..offset)
        .ok_or_else(|| invalid("truncated Xilinx .bit preamble"))?;
    if !preamble.starts_with(XILINX_PREAMBLE_SYNC) {
        return Err(invalid(
            "invalid Xilinx .bit preamble (missing 0x0FF0 sync pattern)",
        ));
    }

    let mut header = XilinxBitHeader::default();
    let header_end = offset;
    loop {
        let tag = if offset == header_end && bitstream.get(offset..offset + 3) == Some(b"\0\x01a") {
            offset += 3;
            b'a'
        } else {
            let tag = *bitstream
                .get(offset)
                .ok_or_else(|| invalid("missing Xilinx .bit payload tag"))?;
            offset += 1;
            tag
        };

        if tag == b'e' {
            let length_bytes = bitstream
                .get(offset..offset + 4)
                .ok_or_else(|| invalid("truncated Xilinx .bit payload length"))?;
            let length = u32::from_be_bytes(length_bytes.try_into().unwrap()) as usize;
            if length == 0 {
                return Err(invalid("empty Xilinx .bit payload"));
            }
            offset += 4;
            let end = offset
                .checked_add(length)
                .ok_or_else(|| invalid("invalid Xilinx .bit payload length"))?;
            let payload = bitstream
                .get(offset..end)
                .ok_or_else(|| invalid("truncated Xilinx .bit payload"))?;
            return Ok(ParsedBitFile { header, payload });
        }

        if !matches!(tag, b'a'..=b'd') {
            return Err(invalid("invalid Xilinx .bit header field tag"));
        }

        let length_bytes = bitstream
            .get(offset..offset + 2)
            .ok_or_else(|| invalid("truncated Xilinx .bit header field length"))?;
        let length = u16::from_be_bytes(length_bytes.try_into().unwrap()) as usize;
        offset += 2;
        let end = offset
            .checked_add(length)
            .ok_or_else(|| invalid("invalid Xilinx .bit header field length"))?;
        let raw_value = bitstream
            .get(offset..end)
            .ok_or_else(|| invalid("truncated Xilinx .bit header field value"))?;
        offset = end;

        let trimmed = raw_value.split(|&b| b == 0).next().unwrap_or(raw_value);
        let text = String::from_utf8_lossy(trimmed).trim().to_owned();
        if !text.is_empty() {
            match tag {
                b'a' => header.design_name = Some(text),
                b'b' => header.part_name = Some(text),
                b'c' => header.build_date = Some(text),
                b'd' => header.build_time = Some(text),
                _ => unreachable!(),
            }
        }
    }
}

/// Normalizes a Xilinx 7-series part identifier by lowercasing, stripping an optional
/// `xc` prefix, stripping an optional speed-grade suffix (e.g. `-1`, `-2`, `-2L`), and
/// removing hyphens so Vivado (`7a35tftg256`) and openXC7 (`xc7a35tftg256-2`) forms match.
pub fn normalize_xilinx_part(part: &str) -> String {
    let lower = part.trim().to_ascii_lowercase();
    let without_xc = lower.strip_prefix("xc").unwrap_or(&lower);
    let without_speed = match without_xc.rsplit_once('-') {
        Some((head, tail)) if tail.as_bytes().first().is_some_and(u8::is_ascii_digit) => head,
        _ => without_xc,
    };
    without_speed.replace('-', "")
}

/// Returns `true` if `header_part` from a `.bit` header matches `board`'s Xilinx FPGA part.
/// Always returns `false` for non-Xilinx (Lattice iCE40) boards.
pub fn bit_part_matches_board(header_part: &str, board: Board) -> bool {
    if !board.is_xilinx() {
        return false;
    }
    let normalized_header = normalize_xilinx_part(header_part);
    if normalized_header.is_empty() {
        return false;
    }
    normalized_header == normalize_xilinx_part(board.fpga_part())
}

/// Validates and extracts raw configuration bytes for `board` from either a `.bit` or `.bin` input.
///
/// - When `path` has a `.bit` extension, the input is strictly parsed as a Xilinx `.bit` file and
///   rejected on non-Xilinx boards.
/// - Otherwise, Xilinx `.bit` headers are auto-detected and parsed (or rejected on non-Xilinx
///   boards), while raw `.bin` inputs pass through unchanged.
/// - For parsed `.bit` files, the header's target part (`'b'` field) must be present and match
///   `board`'s FPGA part or an [`InterfaceError::InvalidBitstream`] error is returned.
pub fn prepare_bitstream<'a>(
    board: Board,
    data: &'a [u8],
    path: Option<&Path>,
) -> Result<PreparedBitstream<'a>> {
    let explicit_bit = path.is_some_and(is_bit_path);
    let detected_bit = is_xilinx_bit(data);

    if !explicit_bit && !detected_bit {
        return Ok(PreparedBitstream {
            payload: data,
            header: None,
        });
    }

    if !board.is_xilinx() {
        return Err(InterfaceError::Unsupported(format!(
            "Xilinx .bit files are not supported on {} (Lattice iCE40); provide a raw .bin file",
            board.name()
        )));
    }

    let parsed = parse_xilinx_bit(data)?;
    match parsed.header.part_name.as_deref() {
        Some(part) if bit_part_matches_board(part, board) => Ok(PreparedBitstream {
            payload: parsed.payload,
            header: Some(parsed.header),
        }),
        Some(part) => Err(InterfaceError::InvalidBitstream(format!(
            ".bit file targets part '{part}', which does not match {} ({})",
            board.name(),
            board.fpga_part()
        ))),
        None => Err(InterfaceError::InvalidBitstream(format!(
            ".bit file is missing target part metadata (expected {} / {})",
            board.name(),
            board.fpga_part()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use alchitry_boards::{BOARDS, Board};

    use super::{
        bit_part_matches_board, is_bit_path, is_xilinx_bit, normalize_xilinx_part,
        parse_xilinx_bit, prepare_bitstream,
    };
    use crate::error::InterfaceError;

    fn make_bit_file(
        pad_byte: u8,
        design: Option<&str>,
        part: Option<&str>,
        date: Option<&str>,
        time: Option<&str>,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut out = vec![
            0x00, 0x09, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, pad_byte, 0x00, 0x01,
        ];
        if let Some(d) = design {
            let mut bytes = d.as_bytes().to_vec();
            bytes.push(0);
            out.push(b'a');
            out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
            out.extend_from_slice(&bytes);
        } else {
            out.extend_from_slice(b"a\0\x01\0");
        }
        if let Some(p) = part {
            let mut bytes = p.as_bytes().to_vec();
            bytes.push(0);
            out.push(b'b');
            out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
            out.extend_from_slice(&bytes);
        }
        if let Some(dt) = date {
            let mut bytes = dt.as_bytes().to_vec();
            bytes.push(0);
            out.push(b'c');
            out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
            out.extend_from_slice(&bytes);
        }
        if let Some(tm) = time {
            let mut bytes = tm.as_bytes().to_vec();
            bytes.push(0);
            out.push(b'd');
            out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
            out.extend_from_slice(&bytes);
        }
        out.push(b'e');
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn parses_vivado_and_openxc7_style_bit_headers_and_payloads() {
        let payload = [0xFF, 0xFF, 0xAA, 0x99, 0x55, 0x66];
        let vivado_bit = make_bit_file(
            0x00,
            Some("alchitry_top;UserID=0XFFFFFFFF"),
            Some("7a35tftg256"),
            Some("2026/05/01"),
            Some("12:34:56"),
            &payload,
        );
        assert!(is_xilinx_bit(&vivado_bit));
        let parsed = parse_xilinx_bit(&vivado_bit).unwrap();
        assert_eq!(parsed.payload, &payload);
        assert_eq!(
            parsed.header.design_name.as_deref(),
            Some("alchitry_top;UserID=0XFFFFFFFF")
        );
        assert_eq!(parsed.header.part_name.as_deref(), Some("7a35tftg256"));
        assert_eq!(parsed.header.build_date.as_deref(), Some("2026/05/01"));
        assert_eq!(parsed.header.build_time.as_deref(), Some("12:34:56"));
        assert_eq!(
            parsed.header.summary().as_deref(),
            Some(
                "part=7a35tftg256, design=alchitry_top;UserID=0XFFFFFFFF, built=2026/05/01 12:34:56"
            )
        );

        let openxc7_bit = make_bit_file(
            0x0F,
            Some("top"),
            Some("xc7a50tftg256-2"),
            None,
            None,
            &payload,
        );
        assert!(is_xilinx_bit(&openxc7_bit));
        let parsed_oss = parse_xilinx_bit(&openxc7_bit).unwrap();
        assert_eq!(parsed_oss.payload, &payload);
        assert_eq!(
            parsed_oss.header.part_name.as_deref(),
            Some("xc7a50tftg256-2")
        );
    }

    #[test]
    fn is_xilinx_bit_ignores_raw_xilinx_and_ice40_bins() {
        let raw_xilinx_bin = [
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0xBB, 0x11, 0x22,
            0x00, 0x44, 0xAA, 0x99, 0x55, 0x66,
        ];
        assert!(!is_xilinx_bit(&raw_xilinx_bin));

        let raw_ice40_bin = [
            0xFF, 0x00, 0x00, 0xFF, 0x7E, 0xAA, 0x99, 0x7E, 0x51, 0x00, 0x01, 0x05, 0x92, 0x00,
        ];
        assert!(!is_xilinx_bit(&raw_ice40_bin));
        assert!(!is_xilinx_bit(&[]));
        assert!(!is_xilinx_bit(&[0x00, 0x09, 0x0F]));
    }

    #[test]
    fn parse_xilinx_bit_rejects_malformed_truncated_and_empty_inputs() {
        let valid = make_bit_file(
            0x00,
            Some("top"),
            Some("7a35tftg256"),
            None,
            None,
            &[1, 2, 3],
        );
        // Truncated payload
        assert!(parse_xilinx_bit(&valid[..valid.len() - 1]).is_err());
        // Empty payload
        let empty = make_bit_file(0x00, Some("top"), Some("7a35tftg256"), None, None, &[]);
        assert!(parse_xilinx_bit(&empty).is_err());
        // Too short
        assert!(parse_xilinx_bit(&[]).is_err());
        assert!(parse_xilinx_bit(&[0]).is_err());
        // Truncated preamble
        assert!(parse_xilinx_bit(&[0, 10, 0x0F, 0xF0]).is_err());
        // Bad preamble bytes
        assert!(parse_xilinx_bit(&[0, 2, 0xDE, 0xAD, b'e', 0, 0, 0, 1, 0xFF]).is_err());
        // Bad tag
        let mut bad_tag = vec![0, 9, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x00];
        bad_tag.extend_from_slice(b"z\0\x01\0");
        assert!(parse_xilinx_bit(&bad_tag).is_err());
        // Truncated TLV field length/value
        let mut trunc_tlv = vec![0, 9, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x00];
        trunc_tlv.extend_from_slice(b"\0\x01a\0");
        assert!(parse_xilinx_bit(&trunc_tlv).is_err());
        let mut trunc_val = vec![0, 9, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x00];
        trunc_val.extend_from_slice(b"\0\x01a\0\x05ab");
        assert!(parse_xilinx_bit(&trunc_val).is_err());
        // Truncated payload length
        let mut trunc_e = vec![0, 9, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x00];
        trunc_e.extend_from_slice(b"e\0\0");
        assert!(parse_xilinx_bit(&trunc_e).is_err());
    }

    #[test]
    fn part_normalization_and_board_matching_cover_all_boards() {
        assert_eq!(normalize_xilinx_part("7a35tftg256"), "7a35tftg256");
        assert_eq!(normalize_xilinx_part("XC7A35TFTG256-1"), "7a35tftg256");
        assert_eq!(normalize_xilinx_part("xc7a35t-ftg256-2L"), "7a35tftg256");

        for board in BOARDS {
            if board.family() == alchitry_boards::FpgaFamily::Artix7 {
                assert!(bit_part_matches_board(board.fpga_part(), board));
                let vivado_style = normalize_xilinx_part(board.fpga_part());
                assert!(bit_part_matches_board(&vivado_style, board));
            } else {
                assert!(!bit_part_matches_board(board.fpga_part(), board));
                assert!(!bit_part_matches_board("7a35tftg256", board));
            }
        }

        // Au and Au V2 35T share the exact same die and package.
        assert!(bit_part_matches_board("7a35tftg256", Board::Au));
        assert!(bit_part_matches_board("7a35tftg256", Board::AuV2T35));
        assert!(bit_part_matches_board("xc7a35tftg256-1", Board::AuV2T35));

        // Cross-board / cross-package mismatches must fail.
        assert!(!bit_part_matches_board("7a50tftg256", Board::Au));
        assert!(!bit_part_matches_board("7a100tftg256", Board::PtV2T100));
        assert!(!bit_part_matches_board("7a100tfgg484", Board::AuPlus));
        assert!(!bit_part_matches_board("7a200tfbg484", Board::PtV2T100));
        assert!(!bit_part_matches_board("", Board::Au));
    }

    #[test]
    fn prepare_bitstream_validates_extension_headers_parts_and_board_family() {
        assert!(is_bit_path(Path::new("alchitry_au.bit")));
        assert!(is_bit_path(Path::new("ALCHITRY.BIT")));
        assert!(!is_bit_path(Path::new("alchitry_au.bin")));

        let payload = [0x11, 0x22, 0x33, 0x44];
        let au_bit = make_bit_file(0x00, Some("top"), Some("7a35tftg256"), None, None, &payload);

        // Valid .bit file for matching Xilinx board extracts raw payload.
        let prepared =
            prepare_bitstream(Board::AuV2T35, &au_bit, Some(Path::new("top.bit"))).unwrap();
        assert_eq!(prepared.payload, &payload);
        assert_eq!(
            prepared
                .header
                .as_ref()
                .and_then(|h| h.part_name.as_deref()),
            Some("7a35tftg256")
        );

        // Auto-detected .bit bytes without .bit extension also extract payload.
        let auto = prepare_bitstream(Board::Au, &au_bit, None).unwrap();
        assert_eq!(auto.payload, &payload);
        assert!(auto.header.is_some());

        // Mismatched part errors out.
        let err =
            prepare_bitstream(Board::PtV2T100, &au_bit, Some(Path::new("top.bit"))).unwrap_err();
        assert!(
            matches!(err, InterfaceError::InvalidBitstream(ref m) if m.contains("7a35tftg256"))
        );

        // Missing part metadata errors out.
        let no_part = make_bit_file(0x00, Some("top"), None, None, None, &payload);
        let err = prepare_bitstream(Board::Au, &no_part, Some(Path::new("top.bit"))).unwrap_err();
        assert!(
            matches!(err, InterfaceError::InvalidBitstream(ref m) if m.contains("missing target part"))
        );

        // Corrupt file with .bit extension fails strictly instead of falling back to raw .bin.
        let err = prepare_bitstream(Board::Au, &payload, Some(Path::new("bad.bit"))).unwrap_err();
        assert!(matches!(err, InterfaceError::InvalidBitstream(_)));

        // .bit on Lattice iCE40 fails with Unsupported (both by extension and by header).
        let err = prepare_bitstream(Board::Cu, &au_bit, Some(Path::new("top.bit"))).unwrap_err();
        assert!(matches!(err, InterfaceError::Unsupported(_)));
        let err = prepare_bitstream(Board::CuV2, &au_bit, None).unwrap_err();
        assert!(matches!(err, InterfaceError::Unsupported(_)));

        // Raw .bin passes through unchanged on both Xilinx and Lattice boards.
        let raw_au = prepare_bitstream(Board::Au, &payload, Some(Path::new("top.bin"))).unwrap();
        assert_eq!(raw_au.payload, &payload);
        assert!(raw_au.header.is_none());
        let raw_cu = prepare_bitstream(Board::Cu, &payload, Some(Path::new("top.bin"))).unwrap();
        assert_eq!(raw_cu.payload, &payload);
        assert!(raw_cu.header.is_none());
    }
}
