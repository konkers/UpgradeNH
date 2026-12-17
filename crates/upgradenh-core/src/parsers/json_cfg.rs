use std::collections::BTreeMap;

use serde_json::Value;

use crate::plan::SettingValue;

/// Parser & merger for JSON and JourneyMap comment-prefixed `.config` JSON files.
#[derive(Debug, Clone)]
pub struct JsonCfgDoc {
    header_comments: String,
    line_ending: &'static str,
    root: Value,
}

impl JsonCfgDoc {
    pub fn parse(input: &str) -> Result<Self, serde_json::Error> {
        let line_ending = if input.contains("\r\n") { "\r\n" } else { "\n" };
        let mut json_offset = 0usize;
        for line in input.split_inclusive('\n') {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
                json_offset += line.len();
            } else {
                break;
            }
        }
        let header_comments = input[..json_offset].to_string();
        let body = &input[json_offset..];
        let root: Value = serde_json::from_str(body)?;
        Ok(Self {
            header_comments,
            line_ending,
            root,
        })
    }

    pub fn values(&self) -> BTreeMap<String, SettingValue> {
        let mut out = BTreeMap::new();
        flatten_json("", &self.root, &mut out);
        out
    }

    pub fn patch(&self, updates: &BTreeMap<String, SettingValue>) -> String {
        let mut new_root = self.root.clone();
        for (path, val) in updates {
            apply_json_path(&mut new_root, path, val);
        }
        let mut rendered =
            serde_json::to_string_pretty(&new_root).unwrap_or_else(|_| "{}".to_string());
        if self.line_ending == "\r\n" {
            rendered = rendered.replace('\n', "\r\n");
        }
        let mut full = self.header_comments.clone();
        full.push_str(&rendered);
        full.push_str(self.line_ending);
        full
    }
}

fn flatten_json(prefix: &str, value: &Value, out: &mut BTreeMap<String, SettingValue>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let next = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten_json(&next, v, out);
            }
        }
        Value::Array(arr) => {
            if arr
                .iter()
                .all(|v| v.is_string() || v.is_number() || v.is_boolean())
            {
                let items = arr.iter().map(scalar_json_to_string).collect();
                out.insert(prefix.to_string(), SettingValue::List(items));
            } else {
                out.insert(
                    prefix.to_string(),
                    SettingValue::Scalar(serde_json::to_string(arr).unwrap_or_default()),
                );
            }
        }
        other => {
            out.insert(
                prefix.to_string(),
                SettingValue::Scalar(scalar_json_to_string(other)),
            );
        }
    }
}

fn scalar_json_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => "null".to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn apply_json_path(root: &mut Value, path: &str, val: &SettingValue) {
    let parts: Vec<&str> = path.split('.').collect();
    let mut cur = root;
    for (idx, seg) in parts.iter().enumerate() {
        let is_last = idx + 1 == parts.len();
        if is_last {
            if let Value::Object(map) = cur {
                let existing = map.get(*seg);
                let new_v = coerce_setting_to_json(val, existing);
                map.insert((*seg).to_string(), new_v);
            }
        } else if let Value::Object(map) = cur {
            cur = map
                .entry((*seg).to_string())
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
        } else {
            return;
        }
    }
}

fn coerce_setting_to_json(val: &SettingValue, existing: Option<&Value>) -> Value {
    match val {
        SettingValue::List(items) => {
            Value::Array(items.iter().map(|s| Value::String(s.clone())).collect())
        }
        SettingValue::Scalar(s) => match existing {
            Some(Value::Bool(_)) => Value::Bool(s.eq_ignore_ascii_case("true")),
            Some(Value::Number(_)) => {
                if let Ok(i) = s.parse::<i64>() {
                    Value::Number(i.into())
                } else if let Ok(f) = s.parse::<f64>() {
                    serde_json::Number::from_f64(f)
                        .map(Value::Number)
                        .unwrap_or_else(|| Value::String(s.clone()))
                } else {
                    Value::String(s.clone())
                }
            }
            _ => {
                if s == "true" || s == "false" {
                    Value::Bool(s == "true")
                } else if let Ok(i) = s.parse::<i64>() {
                    Value::Number(i.into())
                } else {
                    Value::String(s.clone())
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journeymap_comment_header_preserved() {
        let raw = "// JourneyMap 5.1.4 config\n{\n  \"showGrid\": true,\n  \"configVersion\": \"5.1.4\"\n}\n";
        let doc = JsonCfgDoc::parse(raw).unwrap();
        assert_eq!(
            doc.values().get("showGrid"),
            Some(&SettingValue::Scalar("true".into()))
        );
        let mut patch = BTreeMap::new();
        patch.insert("showGrid".into(), SettingValue::Scalar("false".into()));
        let rendered = doc.patch(&patch);
        assert!(rendered.starts_with("// JourneyMap 5.1.4 config\n"));
        assert!(rendered.contains("\"showGrid\": false"));
        assert!(rendered.contains("\"configVersion\": \"5.1.4\""));
    }
}
