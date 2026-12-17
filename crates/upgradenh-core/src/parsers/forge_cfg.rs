use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ops::Range;

use crate::plan::SettingValue;

/// Lossless Minecraft Forge 1.7.10 `.cfg` parser and span-preserving surgical patcher.
///
/// Key format stored in canonical map: `<dot.joined.categories>.<TypeTag>:<PropertyName>`
/// e.g., `world.B:chunk_loading` or `general.client.I:maxParticles`.
#[derive(Debug, Clone)]
pub struct ForgeCfgDoc {
    raw: String,
    line_ending: &'static str,
    entries: BTreeMap<String, ForgeEntry>,
}

#[derive(Debug, Clone)]
pub struct ForgeEntry {
    pub value: SettingValue,
    pub value_span: Range<usize>,
    pub indent: String,
}

impl ForgeCfgDoc {
    pub fn parse(input: &str) -> Self {
        let line_ending = if input.contains("\r\n") { "\r\n" } else { "\n" };
        let mut entries = BTreeMap::new();
        let mut category_stack: Vec<String> = Vec::new();
        let mut pending_category: Option<String> = None;

        // Iterate line-by-line while tracking exact byte offsets in `input`.
        let mut offset = 0usize;
        let bytes = input.as_bytes();
        let total = bytes.len();

        let mut active_list: Option<(String, usize, String, Vec<String>)> = None;

        while offset < total {
            let line_start = offset;
            let mut line_end = offset;
            while line_end < total && bytes[line_end] != b'\n' {
                line_end += 1;
            }
            let content_end = if line_end > line_start && bytes[line_end - 1] == b'\r' {
                line_end - 1
            } else {
                line_end
            };
            let next_offset = if line_end < total {
                line_end + 1
            } else {
                total
            };

            let line = &input[line_start..content_end];
            let trimmed = line.trim();

            if let Some((ref key, list_body_start, ref indent, ref mut items)) = active_list {
                if trimmed == ">" || trimmed.starts_with('>') {
                    let close_pos = line_start + line.find('>').unwrap_or(0);
                    let key_owned = key.clone();
                    let indent_owned = indent.clone();
                    let items_owned = items.clone();
                    entries.insert(
                        key_owned,
                        ForgeEntry {
                            value: SettingValue::List(items_owned),
                            value_span: list_body_start..close_pos,
                            indent: indent_owned,
                        },
                    );
                    active_list = None;
                } else if !trimmed.is_empty() && !trimmed.starts_with('#') {
                    items.push(trimmed.to_string());
                }
                offset = next_offset;
                continue;
            }

            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
                offset = next_offset;
                continue;
            }

            if trimmed == "{" {
                if let Some(cat) = pending_category.take() {
                    category_stack.push(cat);
                }
                offset = next_offset;
                continue;
            }

            if trimmed == "}" || trimmed.starts_with('}') {
                category_stack.pop();
                pending_category = None;
                offset = next_offset;
                continue;
            }

            if let Some(before_brace) = trimmed.strip_suffix('{') {
                let cat = unquote_category(before_brace.trim());
                if !cat.is_empty() {
                    category_stack.push(cat);
                }
                pending_category = None;
                offset = next_offset;
                continue;
            }

            // Check for Forge typed property: `<T>:<name>=<val>` or `<T>:<name> <`
            if let Some((type_tag, rest)) = parse_type_prefix(trimmed) {
                pending_category = None;
                let leading_ws_len = line.len() - line.trim_start().len();
                let indent = line[..leading_ws_len].to_string();

                if let Some(lt_idx_in_rest) = find_list_open(rest) {
                    let prop_name = unquote_prop(rest[..lt_idx_in_rest].trim());
                    let canonical_key = build_canonical_key(&category_stack, type_tag, &prop_name);
                    // Everything between the end of this line (after `<`) and the closing `>` line
                    let lt_byte_in_line = line_start + leading_ws_len + 2 + lt_idx_in_rest + 1;
                    let after_lt = rest[lt_idx_in_rest + 1..].trim();
                    if let Some(inline_gt) = after_lt.strip_suffix('>') {
                        let items: Vec<String> = inline_gt
                            .split_whitespace()
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .collect();
                        let close_byte = content_end - (line.len() - line.rfind('>').unwrap());
                        entries.insert(
                            canonical_key,
                            ForgeEntry {
                                value: SettingValue::List(items),
                                value_span: lt_byte_in_line..close_byte,
                                indent,
                            },
                        );
                    } else {
                        active_list = Some((canonical_key, next_offset, indent, Vec::new()));
                    }
                    offset = next_offset;
                    continue;
                }

                if let Some(eq_idx_in_rest) = find_unquoted_eq(rest) {
                    let prop_name = unquote_prop(rest[..eq_idx_in_rest].trim());
                    let canonical_key = build_canonical_key(&category_stack, type_tag, &prop_name);
                    let val_start_in_rest = eq_idx_in_rest + 1;
                    // Compute exact byte offset of `=` inside `line`
                    let trimmed_start_byte = line_start + leading_ws_len;
                    let val_byte_start = trimmed_start_byte + 2 + val_start_in_rest;
                    let val_str = &input[val_byte_start..content_end];
                    entries.insert(
                        canonical_key,
                        ForgeEntry {
                            value: SettingValue::Scalar(val_str.trim().to_string()),
                            value_span: val_byte_start..content_end,
                            indent,
                        },
                    );
                    offset = next_offset;
                    continue;
                }
            }

            // Potential multi-line category header (`category_name \n {`)
            pending_category = Some(unquote_category(trimmed));
            offset = next_offset;
        }

        Self {
            raw: input.to_string(),
            line_ending,
            entries,
        }
    }

    pub fn values(&self) -> BTreeMap<String, SettingValue> {
        self.entries
            .iter()
            .map(|(k, v)| (k.clone(), v.value.clone()))
            .collect()
    }

    pub fn get(&self, key: &str) -> Option<&SettingValue> {
        self.entries.get(key).map(|e| &e.value)
    }

    /// Surgically patches only the updated property value spans in reverse byte order,
    /// leaving 100% of surrounding GTNH comments, ordering, and CRLF/LF formatting intact.
    pub fn patch(&self, updates: &BTreeMap<String, SettingValue>) -> String {
        let mut replacements: Vec<(Range<usize>, String)> = Vec::new();
        for (key, new_val) in updates {
            if let Some(entry) = self.entries.get(key) {
                if &entry.value == new_val {
                    continue;
                }
                let formatted = match new_val {
                    SettingValue::Scalar(s) => s.clone(),
                    SettingValue::List(items) => {
                        let item_indent = format!("{}    ", entry.indent);
                        let mut buf = String::new();
                        for item in items {
                            buf.push_str(&item_indent);
                            buf.push_str(item);
                            buf.push_str(self.line_ending);
                        }
                        buf.push_str(&entry.indent);
                        buf
                    }
                };
                replacements.push((entry.value_span.clone(), formatted));
            }
        }

        replacements.sort_by_key(|a| Reverse(a.0.start));
        let mut out = self.raw.clone();
        for (span, replacement) in replacements {
            out.replace_range(span, &replacement);
        }
        out
    }
}

fn parse_type_prefix(trimmed: &str) -> Option<(char, &str)> {
    let mut chars = trimmed.chars();
    let first = chars.next()?;
    let second = chars.next()?;
    if matches!(first, 'B' | 'I' | 'D' | 'S') && second == ':' {
        Some((first, &trimmed[2..]))
    } else {
        None
    }
}

fn find_unquoted_eq(s: &str) -> Option<usize> {
    let mut in_quotes = false;
    for (idx, b) in s.bytes().enumerate() {
        if b == b'"' {
            in_quotes = !in_quotes;
        } else if b == b'=' && !in_quotes {
            return Some(idx);
        }
    }
    None
}

fn find_list_open(s: &str) -> Option<usize> {
    let mut in_quotes = false;
    for (idx, b) in s.bytes().enumerate() {
        if b == b'"' {
            in_quotes = !in_quotes;
        } else if b == b'=' && !in_quotes {
            return None;
        } else if b == b'<' && !in_quotes {
            return Some(idx);
        }
    }
    None
}

fn unquote_category(raw: &str) -> String {
    raw.trim().trim_matches('"').trim().to_string()
}

fn unquote_prop(raw: &str) -> String {
    raw.trim().trim_matches('"').to_string()
}

fn build_canonical_key(cats: &[String], type_tag: char, prop: &str) -> String {
    if cats.is_empty() {
        format!("{type_tag}:{prop}")
    } else {
        format!("{}.{type_tag}:{prop}", cats.join("."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_patch_preserves_comments_and_crlf() {
        let sample = "# Configuration file\r\n\r\nworld {\r\n    # Enable chunk claiming\r\n    B:chunk_claiming=false\r\n    B:chunk_loading=false\r\n}\r\n\r\n\"pollution settings\" {\r\n    B:\"Enable Pollution\"=true\r\n    S:exemptDimensions <\r\n        0\r\n        -1\r\n     >\r\n}\r\n";
        let doc = ForgeCfgDoc::parse(sample);
        assert_eq!(
            doc.get("world.B:chunk_loading"),
            Some(&SettingValue::Scalar("false".into()))
        );
        assert_eq!(
            doc.get("pollution settings.B:Enable Pollution"),
            Some(&SettingValue::Scalar("true".into()))
        );
        assert_eq!(
            doc.get("pollution settings.S:exemptDimensions"),
            Some(&SettingValue::List(vec!["0".into(), "-1".into()]))
        );

        let mut updates = BTreeMap::new();
        updates.insert(
            "world.B:chunk_loading".to_string(),
            SettingValue::Scalar("true".to_string()),
        );
        updates.insert(
            "pollution settings.S:exemptDimensions".to_string(),
            SettingValue::List(vec!["0".into(), "-1".into(), "7".into()]),
        );

        let patched = doc.patch(&updates);
        assert!(patched.contains("# Enable chunk claiming\r\n"));
        assert!(patched.contains("B:chunk_claiming=false\r\n"));
        assert!(patched.contains("B:chunk_loading=true\r\n"));
        let reparsed = ForgeCfgDoc::parse(&patched);
        assert_eq!(
            reparsed.get("pollution settings.S:exemptDimensions"),
            Some(&SettingValue::List(vec![
                "0".into(),
                "-1".into(),
                "7".into()
            ]))
        );
    }
}
