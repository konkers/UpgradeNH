//! Lossless configuration parsers and format dispatch.

mod dispatch;
pub mod forge_cfg;
pub mod ini_props;
pub mod json_cfg;
pub mod nbt_level;
pub mod options_txt;

pub use dispatch::{detect_config_format, parse_settings_map, patch_settings_content};
