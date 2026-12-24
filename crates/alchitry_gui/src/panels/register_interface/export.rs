//! CSV export formatting and file writing for captured Register Interface graph samples.

use std::{fmt::Write as _, fs, path::Path};

use super::{
    graph::GraphPoint,
    number::{Radix, format_value},
};

pub(crate) const ROW_CSV_HEADER: &str = "time_s,raw_u32,hex,formatted_value";
pub(crate) const ALL_GRAPHS_CSV_HEADER: &str = "address,label,time_s,raw_u32,hex,formatted_value";

pub(crate) struct CsvExportSeries<'a> {
    pub(crate) address: u32,
    pub(crate) label: &'a str,
    pub(crate) points: &'a [GraphPoint],
    pub(crate) fractional_bits: u32,
    pub(crate) signed: bool,
    pub(crate) radix: Radix,
}

pub(crate) fn default_csv_filename(address: u32, label: &str) -> String {
    let sanitized: String = label
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('_');
    if sanitized.is_empty() {
        format!("register_0x{address:08X}.csv")
    } else {
        format!("register_0x{address:08X}_{sanitized}.csv")
    }
}

fn push_csv_field(out: &mut String, field: &str) {
    if field.contains([',', '"', '\n', '\r']) {
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push_str(field);
    }
}

pub(crate) fn format_row_samples_csv(
    points: &[GraphPoint],
    fractional_bits: u32,
    signed: bool,
    radix: Radix,
) -> String {
    let mut out = String::with_capacity(ROW_CSV_HEADER.len() + 1 + points.len() * 48);
    out.push_str(ROW_CSV_HEADER);
    out.push('\n');
    for point in points {
        let raw_u32 = point.raw_value as u32;
        let formatted = format_value(point.raw_value, fractional_bits, signed, radix, false);
        let _ = write!(out, "{:.6},{raw_u32},0x{raw_u32:08X},", point.time_s);
        push_csv_field(&mut out, &formatted);
        out.push('\n');
    }
    out
}

pub(crate) fn write_row_samples_csv(
    path: &Path,
    points: &[GraphPoint],
    fractional_bits: u32,
    signed: bool,
    radix: Radix,
) -> Result<usize, String> {
    if points.is_empty() {
        return Err("No captured samples to export for this register".to_owned());
    }
    let csv = format_row_samples_csv(points, fractional_bits, signed, radix);
    write_csv_file(path, &csv)?;
    Ok(points.len())
}

pub(crate) fn format_all_graphs_csv(series: &[CsvExportSeries<'_>]) -> String {
    let total_points: usize = series.iter().map(|s| s.points.len()).sum();
    let mut out = String::with_capacity(ALL_GRAPHS_CSV_HEADER.len() + 1 + total_points * 64);
    out.push_str(ALL_GRAPHS_CSV_HEADER);
    out.push('\n');
    for entry in series {
        for point in entry.points {
            let raw_u32 = point.raw_value as u32;
            let formatted = format_value(
                point.raw_value,
                entry.fractional_bits,
                entry.signed,
                entry.radix,
                false,
            );
            let _ = write!(out, "{},", entry.address);
            push_csv_field(&mut out, entry.label);
            let _ = write!(out, ",{:.6},{raw_u32},0x{raw_u32:08X},", point.time_s);
            push_csv_field(&mut out, &formatted);
            out.push('\n');
        }
    }
    out
}

pub(crate) fn write_all_graphs_csv(
    path: &Path,
    series: &[CsvExportSeries<'_>],
) -> Result<usize, String> {
    let total_points: usize = series.iter().map(|s| s.points.len()).sum();
    if total_points == 0 {
        return Err("No captured graph samples to export".to_owned());
    }
    let csv = format_all_graphs_csv(series);
    write_csv_file(path, &csv)?;
    Ok(total_points)
}

fn write_csv_file(path: &Path, csv: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create directory {}: {error}", parent.display()))?;
    }
    fs::write(path, csv).map_err(|error| format!("Failed to write {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;

    fn temp_csv_path(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "alchitry-regcsv-{label}-{}-{}.csv",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn formats_single_row_csv_across_signed_fixed_point_and_radices() {
        let points = [
            GraphPoint {
                time_s: 0.0,
                raw_value: 0,
            },
            GraphPoint {
                time_s: 0.125,
                raw_value: 56, // 3.5 with 4 fractional bits
            },
            GraphPoint {
                time_s: 1.5,
                raw_value: -20, // -1.25 with 4 fractional bits; raw_u32 = 0xFFFFFFEC
            },
        ];

        let csv = format_row_samples_csv(&points, 4, true, Radix::Decimal);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "time_s,raw_u32,hex,formatted_value");
        assert_eq!(lines[1], "0.000000,0,0x00000000,0.0");
        assert_eq!(lines[2], "0.125000,56,0x00000038,3.5");
        assert_eq!(lines[3], "1.500000,4294967276,0xFFFFFFEC,-1.25");

        let hex_csv = format_row_samples_csv(&[points[1]], 0, false, Radix::Hex);
        assert_eq!(
            hex_csv,
            "time_s,raw_u32,hex,formatted_value\n0.125000,56,0x00000038,38\n"
        );
    }

    #[test]
    fn formats_all_graphs_csv_and_escapes_labels() {
        let p0 = [GraphPoint {
            time_s: 0.5,
            raw_value: 0x0A,
        }];
        let p1 = [
            GraphPoint {
                time_s: 0.5,
                raw_value: -1,
            },
            GraphPoint {
                time_s: 1.0,
                raw_value: 255,
            },
        ];
        let series = [
            CsvExportSeries {
                address: 0,
                label: "Sensor, \"A\"",
                points: &p0,
                fractional_bits: 0,
                signed: false,
                radix: Radix::Binary,
            },
            CsvExportSeries {
                address: 4,
                label: "Empty",
                points: &[],
                fractional_bits: 0,
                signed: false,
                radix: Radix::Decimal,
            },
            CsvExportSeries {
                address: 8,
                label: "Error",
                points: &p1,
                fractional_bits: 0,
                signed: true,
                radix: Radix::Decimal,
            },
        ];

        let csv = format_all_graphs_csv(&series);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "address,label,time_s,raw_u32,hex,formatted_value");
        assert_eq!(
            lines[1],
            "0,\"Sensor, \"\"A\"\"\",0.500000,10,0x0000000A,1010"
        );
        assert_eq!(lines[2], "8,Error,0.500000,4294967295,0xFFFFFFFF,-1");
        assert_eq!(lines[3], "8,Error,1.000000,255,0x000000FF,255");
    }

    #[test]
    fn write_helpers_reject_empty_and_write_non_empty_files() {
        let path = temp_csv_path("write");
        assert!(write_row_samples_csv(&path, &[], 0, false, Radix::Decimal).is_err());
        assert!(write_all_graphs_csv(&path, &[]).is_err());

        let points = [GraphPoint {
            time_s: 0.25,
            raw_value: 42,
        }];
        let count = write_row_samples_csv(&path, &points, 0, false, Radix::Decimal).unwrap();
        assert_eq!(count, 1);
        let contents = fs::read_to_string(&path).unwrap();
        assert_eq!(
            contents,
            "time_s,raw_u32,hex,formatted_value\n0.250000,42,0x0000002A,42\n"
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn default_csv_filename_sanitizes_labels() {
        assert_eq!(default_csv_filename(0, ""), "register_0x00000000.csv");
        assert_eq!(
            default_csv_filename(0x10, "Motor PWM / Ch 1"),
            "register_0x00000010_Motor_PWM___Ch_1.csv"
        );
    }
}
