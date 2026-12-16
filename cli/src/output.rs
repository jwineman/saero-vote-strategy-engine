use clap::Args;
use serde::Serialize;
use serde_json::Value;
use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Text,
    Json,
    Xml,
}

#[derive(Args, Debug, Clone, Copy, Default)]
pub struct OutputFormatArgs {
    /// Emit machine-readable JSON instead of human-readable text
    #[arg(long, default_value_t = false, conflicts_with = "xml")]
    pub json: bool,
    /// Emit machine-readable XML instead of human-readable text
    #[arg(long, default_value_t = false, conflicts_with = "json")]
    pub xml: bool,
}

impl OutputFormatArgs {
    #[must_use]
    pub const fn format(self) -> OutputFormat {
        if self.json {
            OutputFormat::Json
        } else if self.xml {
            OutputFormat::Xml
        } else {
            OutputFormat::Text
        }
    }
}

/// Format a serializable payload as pretty JSON or well-formed UTF-8 XML.
///
/// # Panics
/// Panics if called with `OutputFormat::Text` (callers should handle text output separately).
pub fn format_structured<T: Serialize>(
    value: &T,
    root_tag: &str,
    format: OutputFormat,
) -> Result<String, serde_json::Error> {
    match format {
        OutputFormat::Json => serde_json::to_string_pretty(value),
        OutputFormat::Xml => {
            let json_val = serde_json::to_value(value)?;
            Ok(to_xml_document(&json_val, root_tag))
        }
        OutputFormat::Text => unreachable!("format_structured only handles Json and Xml"),
    }
}

#[must_use]
pub fn to_xml_document(value: &Value, root_tag: &str) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    write_xml_node(&mut out, root_tag, None, value, 0);
    if out.ends_with('\n') {
        out.pop();
    }
    out
}

fn write_xml_node(
    out: &mut String,
    tag: &str,
    key_attr: Option<&str>,
    value: &Value,
    indent: usize,
) {
    let pad = "  ".repeat(indent);
    let attr_suffix = key_attr
        .map(|k| format!(" key=\"{}\"", escape_xml_attr(k)))
        .unwrap_or_default();

    match value {
        Value::Null => {
            let _ = writeln!(out, "{pad}<{tag}{attr_suffix} nil=\"true\"/>");
        }
        Value::Bool(b) => {
            let _ = writeln!(out, "{pad}<{tag}{attr_suffix}>{b}</{tag}>");
        }
        Value::Number(n) => {
            let _ = writeln!(out, "{pad}<{tag}{attr_suffix}>{n}</{tag}>");
        }
        Value::String(s) => {
            let escaped = escape_xml_text(s);
            let _ = writeln!(out, "{pad}<{tag}{attr_suffix}>{escaped}</{tag}>");
        }
        Value::Array(items) => {
            if items.is_empty() {
                let _ = writeln!(out, "{pad}<{tag}{attr_suffix}/>");
                return;
            }
            let _ = writeln!(out, "{pad}<{tag}{attr_suffix}>");
            let child_tag = array_item_tag(tag);
            for item in items {
                write_xml_node(out, child_tag, None, item, indent + 1);
            }
            let _ = writeln!(out, "{pad}</{tag}>");
        }
        Value::Object(map) => {
            if map.is_empty() {
                let _ = writeln!(out, "{pad}<{tag}{attr_suffix}/>");
                return;
            }
            let _ = writeln!(out, "{pad}<{tag}{attr_suffix}>");
            for (k, v) in map {
                if is_valid_xml_name(k) {
                    write_xml_node(out, k, None, v, indent + 1);
                } else {
                    write_xml_node(out, "entry", Some(k), v, indent + 1);
                }
            }
            let _ = writeln!(out, "{pad}</{tag}>");
        }
    }
}

fn array_item_tag(parent_tag: &str) -> &'static str {
    match parent_tag {
        "competitors" => "competitor",
        "series" => "day",
        "allocations" => "allocation",
        "per_nft_allocations" => "nft_allocation",
        "nft_ids" => "nft_id",
        "weeks" => "week",
        "findings" => "finding",
        "pools" => "pool",
        _ => "item",
    }
}

fn is_valid_xml_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn escape_xml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_xml_attr(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{OutputFormat, OutputFormatArgs, format_structured, to_xml_document};
    use serde_json::json;

    #[test]
    fn output_format_args_maps_flags() {
        assert_eq!(OutputFormatArgs::default().format(), OutputFormat::Text);
        assert_eq!(
            OutputFormatArgs {
                json: true,
                xml: false,
            }
            .format(),
            OutputFormat::Json
        );
        assert_eq!(
            OutputFormatArgs {
                json: false,
                xml: true,
            }
            .format(),
            OutputFormat::Xml
        );
    }

    #[test]
    fn xml_escapes_special_chars_and_handles_address_keys() {
        let payload = json!({
            "label": "A & B <Top 4> \"quoted\"",
            "wallet": null,
            "empty_list": [],
            "competitors": [
                {
                    "id": "wingman",
                    "series": [
                        {
                            "iso_date": "2026-03-01",
                            "allocations": {
                                "0x1111111111111111111111111111111111111111": 5000.0
                            }
                        }
                    ]
                }
            ]
        });

        let xml = to_xml_document(&payload, "backtest");
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<backtest>\n"));
        assert!(xml.contains("<label>A &amp; B &lt;Top 4&gt; \"quoted\"</label>"));
        assert!(xml.contains("<wallet nil=\"true\"/>"));
        assert!(xml.contains("<empty_list/>"));
        assert!(xml.contains("<competitor>"));
        assert!(xml.contains("<day>"));
        assert!(
            xml.contains(
                "<entry key=\"0x1111111111111111111111111111111111111111\">5000.0</entry>"
            )
        );
        assert!(xml.ends_with("</backtest>"));
    }

    #[test]
    fn format_structured_emits_valid_json_and_xml() {
        let payload = json!({"initial_aero": 10000.0, "gross": false});
        let json_out = format_structured(&payload, "backtest", OutputFormat::Json).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(parsed["initial_aero"], 10000.0);
        assert_eq!(parsed["gross"], false);

        let xml_out = format_structured(&payload, "backtest", OutputFormat::Xml).unwrap();
        assert!(xml_out.contains("<initial_aero>10000.0</initial_aero>"));
        assert!(xml_out.contains("<gross>false</gross>"));
    }
}
