pub mod forge_cfg;
pub mod ini_props;
pub mod json_cfg;
pub mod nbt_level;
pub mod options_txt;

use crate::plan::{ConfigFormat, SettingValue};
use forge_cfg::ForgeCfgDoc;
use ini_props::IniPropsDoc;
use json_cfg::JsonCfgDoc;
use options_txt::OptionsTxtDoc;
use std::collections::BTreeMap;

/// Classifies normalized relative paths (from `.minecraft/`) into their semantic config format.
pub fn detect_config_format(rel_path: &str) -> Option<ConfigFormat> {
    let lower = rel_path.to_ascii_lowercase();
    if lower == "options.txt"
        || lower == "optionsnf.txt"
        || lower == "optionsof.txt"
        || lower == "optionsshaders.txt"
        || lower == "config/defaultoptions.txt"
        || lower == "config/defaultoptionsof.txt"
        || lower == "config/defaultkeys.txt"
    {
        return Some(ConfigFormat::OptionsTxt);
    }

    if lower == "saves/nei/client.cfg"
        || lower == "config/nei/client.cfg"
        || lower == "serverutilities/server/ranks.txt"
    {
        return Some(ConfigFormat::IniProps);
    }

    if (lower.starts_with("journeymap/config/") && lower.ends_with(".config"))
        || (lower.starts_with("config/") && lower.ends_with(".json"))
    {
        return Some(ConfigFormat::JsonConfig);
    }

    if (lower.starts_with("config/") || lower.starts_with("serverutilities/"))
        && lower.ends_with(".cfg")
    {
        return Some(ConfigFormat::ForgeCfg);
    }

    None
}

pub fn parse_settings_map(
    format: ConfigFormat,
    content: &str,
) -> Option<BTreeMap<String, SettingValue>> {
    match format {
        ConfigFormat::ForgeCfg => Some(ForgeCfgDoc::parse(content).values()),
        ConfigFormat::OptionsTxt => Some(OptionsTxtDoc::parse(content).values()),
        ConfigFormat::IniProps => Some(IniPropsDoc::parse(content).values()),
        ConfigFormat::JsonConfig => Some(JsonCfgDoc::parse(content).ok()?.values()),
    }
}

pub fn patch_settings_content(
    format: ConfigFormat,
    target_content: &str,
    updates: &BTreeMap<String, SettingValue>,
) -> Option<String> {
    match format {
        ConfigFormat::ForgeCfg => Some(ForgeCfgDoc::parse(target_content).patch(updates)),
        ConfigFormat::OptionsTxt => Some(OptionsTxtDoc::parse(target_content).patch(updates)),
        ConfigFormat::IniProps => Some(IniPropsDoc::parse(target_content).patch(updates)),
        ConfigFormat::JsonConfig => Some(JsonCfgDoc::parse(target_content).ok()?.patch(updates)),
    }
}
