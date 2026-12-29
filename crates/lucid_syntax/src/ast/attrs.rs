use super::Attribute;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttrEndpoint {
    pub name: String,
    pub indices: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimingAttribute {
    AsyncReg,
    CdcMaxDelay {
        from: AttrEndpoint,
        to: AttrEndpoint,
        max_ps: Option<u64>,
    },
    FalsePath {
        from: AttrEndpoint,
        to: AttrEndpoint,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimingAttributeError {
    UnknownAttribute(String),
    InvalidSyntax(String),
}

impl Attribute {
    /// Parses a timing/CDC attribute (`#[async_reg]`, `#[cdc_max_delay(a -> b[, 5ns])]`,
    /// `#[false_path(a -> b)]`).
    pub fn parse_timing(&self) -> Result<TimingAttribute, TimingAttributeError> {
        let name = self
            .name()
            .map(|name| name.text())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                TimingAttributeError::InvalidSyntax(
                    "Missing attribute name inside '#[...]'. Specify an attribute such as '#[async_reg]' or '#[allow(unconnected)]'."
                        .into(),
                )
            })?;
        match name.as_str() {
            "async_reg" => {
                if self.has_args() {
                    return Err(TimingAttributeError::InvalidSyntax(
                        "'#[async_reg]' does not take arguments. Write '#[async_reg]' without parentheses."
                            .into(),
                    ));
                }
                Ok(TimingAttribute::AsyncReg)
            }
            "cdc_max_delay" => {
                let raw = self.args_text().ok_or_else(|| {
                    TimingAttributeError::InvalidSyntax(
                        "'#[cdc_max_delay(...)]' requires '(src -> dst)' or '(src -> dst, 5ns)'."
                            .into(),
                    )
                })?;
                let (path_part, delay_part) = match raw.split_once(',') {
                    Some((left, right)) => (left.trim(), Some(right.trim())),
                    None => (raw.trim(), None),
                };
                let (from, to) = parse_arrow_endpoints(path_part, "cdc_max_delay")?;
                let max_ps = match delay_part {
                    Some(text) if !text.is_empty() => Some(parse_positive_time_ps(text)?),
                    Some(_) => {
                        return Err(TimingAttributeError::InvalidSyntax(
                            "Expected a delay duration after ',' (for example '5ns').".into(),
                        ));
                    }
                    None => None,
                };
                Ok(TimingAttribute::CdcMaxDelay { from, to, max_ps })
            }
            "false_path" => {
                let raw = self.args_text().ok_or_else(|| {
                    TimingAttributeError::InvalidSyntax(
                        "'#[false_path(...)]' requires '(src -> dst)'.".into(),
                    )
                })?;
                let (from, to) = parse_arrow_endpoints(raw.trim(), "false_path")?;
                Ok(TimingAttribute::FalsePath { from, to })
            }
            _ => Err(TimingAttributeError::UnknownAttribute(name)),
        }
    }
}

fn parse_arrow_endpoints(
    text: &str,
    attr_name: &str,
) -> Result<(AttrEndpoint, AttrEndpoint), TimingAttributeError> {
    let Some((lhs, rhs)) = text.split_once("->") else {
        return Err(TimingAttributeError::InvalidSyntax(format!(
            "'#[{attr_name}(...)]' expects 'src -> dst' (with '->' separating source and destination)."
        )));
    };
    if rhs.contains("->") {
        return Err(TimingAttributeError::InvalidSyntax(format!(
            "'#[{attr_name}(...)]' expects only a single '->' between source and destination."
        )));
    }
    let from = parse_endpoint(lhs.trim())?;
    let to = parse_endpoint(rhs.trim())?;
    Ok((from, to))
}

fn parse_endpoint(text: &str) -> Result<AttrEndpoint, TimingAttributeError> {
    if text.is_empty() {
        return Err(TimingAttributeError::InvalidSyntax(
            "Expected a port, 'dff', or module instance name.".into(),
        ));
    }
    let (name_part, mut rest) = match text.find('[') {
        Some(pos) => (&text[..pos], &text[pos..]),
        None => (text, ""),
    };
    let name = name_part.trim();
    if name.is_empty()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || name.as_bytes()[0].is_ascii_digit()
    {
        return Err(TimingAttributeError::InvalidSyntax(format!(
            "invalid endpoint identifier `{text}`"
        )));
    }
    let mut indices = Vec::new();
    while !rest.is_empty() {
        rest = rest.trim_start();
        let Some(after_open) = rest.strip_prefix('[') else {
            return Err(TimingAttributeError::InvalidSyntax(format!(
                "unexpected trailing tokens in endpoint `{text}`"
            )));
        };
        let Some(close) = after_open.find(']') else {
            return Err(TimingAttributeError::InvalidSyntax(format!(
                "unclosed `[` in endpoint `{text}`"
            )));
        };
        let idx_text = after_open[..close].trim();
        let idx = idx_text.parse::<u32>().map_err(|_| {
            TimingAttributeError::InvalidSyntax(format!(
                "endpoint index `{idx_text}` must be a non-negative integer"
            ))
        })?;
        indices.push(idx);
        rest = after_open[close + 1..].trim_start();
    }
    Ok(AttrEndpoint {
        name: name.to_owned(),
        indices,
    })
}

fn parse_positive_time_ps(raw: &str) -> Result<u64, TimingAttributeError> {
    let trimmed = raw
        .trim()
        .strip_prefix("max")
        .map(|s| s.trim_start())
        .and_then(|s| s.strip_prefix('='))
        .map(str::trim)
        .unwrap_or_else(|| raw.trim());
    let (num_str, multiplier) = if let Some(s) = trimmed.strip_suffix("ps") {
        (s.trim(), 1.0_f64)
    } else if let Some(s) = trimmed.strip_suffix("ns") {
        (s.trim(), 1_000.0_f64)
    } else if let Some(s) = trimmed.strip_suffix("us") {
        (s.trim(), 1_000_000.0_f64)
    } else {
        return Err(TimingAttributeError::InvalidSyntax(format!(
            "Invalid delay '{raw}': expected a positive duration with a 'ps', 'ns', or 'us' unit (for example '5ns')."
        )));
    };
    let val: f64 = num_str.parse().map_err(|_| {
        TimingAttributeError::InvalidSyntax(format!(
            "Invalid delay value '{raw}': expected a number followed by 'ps', 'ns', or 'us'."
        ))
    })?;
    if !val.is_finite() || val <= 0.0 {
        return Err(TimingAttributeError::InvalidSyntax(format!(
            "Delay '{raw}' must be a positive duration greater than zero."
        )));
    }
    Ok((val * multiplier).round() as u64)
}
