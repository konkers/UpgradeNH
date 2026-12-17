use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ops::Range;

use crate::plan::SettingValue;

/// Lossless INI / `.properties` parser & patcher for `instance.cfg`, `saves/NEI/client.cfg`,
/// and `serverutilities/server/ranks.txt`.
#[derive(Debug, Clone)]
pub struct IniPropsDoc {
    raw: String,
    line_ending: &'static str,
    entries: BTreeMap<String, (String, Range<usize>)>,
}

impl IniPropsDoc {
    pub fn parse(input: &str) -> Self {
        let line_ending = if input.contains("\r\n") { "\r\n" } else { "\n" };
        let mut entries = BTreeMap::new();
        let mut section: Option<String> = None;

        let bytes = input.as_bytes();
        let total = bytes.len();
        let mut offset = 0usize;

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
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                offset = next_offset;
                continue;
            }

            if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() >= 2 {
                section = Some(trimmed[1..trimmed.len() - 1].trim().to_string());
                offset = next_offset;
                continue;
            }

            if let Some(eq_idx) = line.find('=') {
                let raw_key = line[..eq_idx].trim();
                if !raw_key.is_empty() {
                    let full_key = match &section {
                        Some(sec) => format!("{sec}.{raw_key}"),
                        None => raw_key.to_string(),
                    };
                    let val_start = line_start + eq_idx + 1;
                    let val = input[val_start..content_end].trim().to_string();
                    entries.insert(full_key, (val, val_start..content_end));
                }
            }

            offset = next_offset;
        }

        Self {
            raw: input.to_string(),
            line_ending,
            entries,
        }
    }

    /// The scalar string value for `key`, if present.
    pub fn value_str(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(|(v, _)| v.as_str())
    }

    pub fn values(&self) -> BTreeMap<String, SettingValue> {
        self.entries
            .iter()
            .map(|(k, (v, _))| (k.clone(), SettingValue::Scalar(v.clone())))
            .collect()
    }

    pub fn patch(&self, updates: &BTreeMap<String, SettingValue>) -> String {
        let mut replacements: Vec<(Range<usize>, String)> = Vec::new();
        let mut appends: Vec<(String, String)> = Vec::new();

        for (key, val) in updates {
            let SettingValue::Scalar(s) = val else {
                continue;
            };
            if let Some((existing, span)) = self.entries.get(key) {
                if existing != s {
                    replacements.push((span.clone(), s.clone()));
                }
            } else if !key.contains('.') {
                appends.push((key.clone(), s.clone()));
            }
        }

        replacements.sort_by_key(|a| Reverse(a.0.start));
        let mut out = self.raw.clone();
        for (span, rep) in replacements {
            out.replace_range(span, &rep);
        }
        if !appends.is_empty() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str(self.line_ending);
            }
            for (k, v) in appends {
                out.push_str(&k);
                out.push('=');
                out.push_str(&v);
                out.push_str(self.line_ending);
            }
        }
        out
    }
}
