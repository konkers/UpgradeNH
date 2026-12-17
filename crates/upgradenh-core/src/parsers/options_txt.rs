use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ops::Range;

use crate::plan::SettingValue;

/// Lossless parser & patcher for `options.txt`, `optionsnf.txt`, `optionsof.txt`, `defaultoptions.txt`,
/// and `defaultkeys.txt` (`key:value` per line, where `value` may include modifier suffixes like `16:SHIFT`),
/// plus human-readable MC 1.7.10 LWJGL 2 keycode & option formatting.
///
/// Note: Both Java 8 (LWJGL 2) and Java 17+ (`lwjgl3ify`) GTNH builds persist LWJGL 2 keycodes in `options.txt`
/// (`lwjgl3ify` translates GLFW key events to LWJGL 2 codes in memory), so keycodes must be preserved verbatim.
#[derive(Debug, Clone)]
pub struct OptionsTxtDoc {
    raw: String,
    line_ending: &'static str,
    entries: BTreeMap<String, (String, Range<usize>)>,
}

impl OptionsTxtDoc {
    pub fn parse(input: &str) -> Self {
        let line_ending = if input.contains("\r\n") { "\r\n" } else { "\n" };
        let mut entries = BTreeMap::new();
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
            if !trimmed.is_empty()
                && !trimmed.starts_with('#')
                && let Some(colon_idx) = line.find(':')
            {
                let key = line[..colon_idx].trim().to_string();
                let val_start = line_start + colon_idx + 1;
                let val = input[val_start..content_end].to_string();
                entries.insert(key, (val, val_start..content_end));
            }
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
            } else {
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
                out.push(':');
                out.push_str(&v);
                out.push_str(self.line_ending);
            }
        }
        out
    }
}

/// Baseline Minecraft 1.7.10 + GTNH clean first-boot `options.txt` defaults (options + non-zero keybinds).
/// Any `key_*` entry not explicitly listed here defaults to `"0"` (`Keyboard.KEY_NONE` / Unbound) in GTNH.
pub fn vanilla_1_7_10_defaults() -> BTreeMap<String, SettingValue> {
    let pairs = [
        // Core Minecraft 1.7.10 + GTNH clean first-boot options
        ("invertYMouse", "false"),
        ("mouseSensitivity", "0.5"),
        ("fov", "0.0"),
        ("gamma", "0.0"),
        ("saturation", "0.0"),
        ("renderDistance", "12"),
        ("guiScale", "3"),
        ("particles", "0"),
        ("bobView", "true"),
        ("anaglyph3d", "false"),
        ("advancedOpengl", "false"),
        ("maxFps", "120"),
        ("fboEnable", "true"),
        ("difficulty", "2"),
        ("fancyGraphics", "true"),
        ("ao", "2"),
        ("clouds", "true"),
        ("resourcePacks", "[]"),
        ("lang", "en_US"),
        ("chatVisibility", "0"),
        ("chatColors", "true"),
        ("chatLinks", "true"),
        ("chatLinksPrompt", "true"),
        ("chatOpacity", "1.0"),
        ("fullscreen", "false"),
        ("enableVsync", "true"),
        ("hideServerAddress", "false"),
        ("advancedItemTooltips", "false"),
        ("pauseOnLostFocus", "true"),
        ("showCape", "true"),
        ("touchscreen", "false"),
        ("heldItemTooltips", "true"),
        ("chatHeightFocused", "1.0"),
        ("chatHeightUnfocused", "0.44366196"),
        ("chatScale", "1.0"),
        ("chatWidth", "1.0"),
        ("showInventoryAchievementHint", "false"),
        ("mipmapLevels", "4"),
        ("anisotropicFiltering", "1"),
        ("forceUnicodeFont", "false"),
        ("soundCategory_master", "1.0"),
        ("soundCategory_music", "1.0"),
        ("soundCategory_record", "1.0"),
        ("soundCategory_weather", "1.0"),
        ("soundCategory_block", "1.0"),
        ("soundCategory_hostile", "1.0"),
        ("soundCategory_neutral", "1.0"),
        ("soundCategory_player", "1.0"),
        ("soundCategory_ambient", "1.0"),
        // Vanilla 1.7.10 keybindings (LWJGL 2 keycodes, used in both Java 8 and Java 17+ lwjgl3ify)
        ("key_key.attack", "-100"),
        ("key_key.use", "-99"),
        ("key_key.forward", "17"),
        ("key_key.left", "30"),
        ("key_key.back", "31"),
        ("key_key.right", "32"),
        ("key_key.jump", "57"),
        ("key_key.sneak", "42"),
        ("key_key.drop", "16"),
        ("key_key.inventory", "18"),
        ("key_key.chat", "20"),
        ("key_key.playerlist", "15"),
        ("key_key.pickItem", "-98"),
        ("key_key.command", "53"),
        ("key_key.screenshot", "60"),
        ("key_key.togglePerspective", "63"),
        ("key_key.smoothCamera", "0"),
        ("key_key.sprint", "29"),
        ("key_key.streamStartStop", "64"),
        ("key_key.streamPauseUnpause", "65"),
        ("key_key.streamCommercial", "0"),
        ("key_key.streamToggleMic", "0"),
        ("key_key.fullscreen", "87"),
        ("key_key.hotbar.1", "2"),
        ("key_key.hotbar.2", "3"),
        ("key_key.hotbar.3", "4"),
        ("key_key.hotbar.4", "5"),
        ("key_key.hotbar.5", "6"),
        ("key_key.hotbar.6", "7"),
        ("key_key.hotbar.7", "8"),
        ("key_key.hotbar.8", "9"),
        ("key_key.hotbar.9", "10"),
        // Standard GTNH mod keybindings that default to non-zero keys on clean first boot
        ("key_key.container_interaction.desc", "29"),
        ("key_key.wireless_extra_action.desc", "29"),
        ("key_key.wireless_mode_switch.desc", "15"),
        ("key_backhand.swap_offhand", "33"),
        ("key_nei.options.keys.gui.enchant", "45"),
        ("key_nei.options.keys.gui.potion", "25"),
        ("key_nei.options.keys.gui.prev", "201"),
        ("key_nei.options.keys.gui.next", "209"),
        ("key_nei.options.keys.gui.hide", "24"),
        ("key_nei.options.keys.gui.search", "33"),
        ("key_nei.options.keys.gui.overlay", "31"),
        ("key_nei.options.keys.gui.craft_items", "46"),
        ("key_nei.options.keys.gui.getprevioussearch", "200"),
        ("key_nei.options.keys.gui.getnextsearch", "208"),
        ("key_nei.options.keys.gui.next_tooltip", "44"),
        ("key_nei.options.keys.gui.findit.find_block", "21"),
        ("key_nei.options.keys.gui.pattern_view", "25"),
        ("key_nei.options.keys.gui.xu_ping", "20"),
        ("key_nei.options.keys.gui.botania_corporea_request", "46"),
        ("key_nei.options.keys.recipe.recipe", "19"),
        ("key_nei.options.keys.recipe.usage", "22"),
        ("key_nei.options.keys.recipe.back", "14"),
        ("key_nei.options.keys.recipe.prev_machine", "200"),
        ("key_nei.options.keys.recipe.next_machine", "208"),
        ("key_nei.options.keys.recipe.prev_recipe", "203"),
        ("key_nei.options.keys.recipe.next_recipe", "205"),
        ("key_nei.options.keys.bookmark.add", "30"),
        ("key_nei.options.keys.bookmark.favorite", "33"),
        ("key_nei.options.keys.bookmark.favorite_item", "33"),
        ("key_nei.options.keys.bookmark.remove_recipe", "30"),
        ("key_nei.options.keys.bookmark.pull_items", "47"),
        ("key_nei.options.keys.bookmark.chat_link", "38"),
        ("key_nei.options.keys.bookmark.open_crafting_tree", "20"),
        ("key_nei.options.keys.bookmark.hide", "48"),
        ("key_nei.options.keys.itemzoom.toggle", "44"),
        ("key_nei.options.keys.world.chunkoverlay", "67"),
        ("key_nei.options.keys.world.moboverlay", "65"),
        ("key_nei.options.keys.world.highlight_tips", "82"),
        ("key_nei.options.keys.copy.name", "46"),
        ("key_nei.options.keys.copy.oredict", "32"),
        ("key_nei.options.keys.copy.identifier", "45"),
        ("key_nei.options.keys.showenchant", "23"),
        ("key_nei.options.keys.nee.count", "29"),
        ("key_nei.options.keys.nee.ingredient", "42"),
        ("key_nei.options.keys.nee.preview", "29"),
        ("key_nei.options.keys.nee.nopreview", "56"),
        ("key_key.betterquesting.quests", "41"),
        ("key_key.chromatictooltips.next_page", "44"),
        ("key_HoloGlasses", "76"),
        ("key_navigator.key.action", "211"),
        ("key_waila.keybind.wailaconfig", "82"),
        ("key_waila.keybind.wailadisplay", "79"),
        ("key_waila.keybind.liquid", "80"),
        ("key_waila.keybind.recipe", "81"),
        ("key_waila.keybind.usage", "75"),
        ("key_waila.keybind.showadvanced", "42"),
        ("key_openmodslib.key.calc", "13"),
        ("key_key.freecam.toggle", "62"),
        ("key_key.guidenh.open_guide_home", "34"),
        ("key_key.guidenh.open_guide", "34"),
        ("key_key.guidenh.guide_page_back", "14"),
        ("key_key.guidenh.guide_page_forward", "28"),
        ("key_key.mm-ctrl", "29"),
        ("key_key.mm-cut", "45"),
        ("key_key.mm-copy", "46"),
        ("key_key.mm-paste", "47"),
        ("key_key.mm-reset", "44"),
        ("key_Activate item in inventory", "34"),
        ("key_salisarcana.keybind.quick_stash_focus", "33"),
        ("key_sharewhereiam.keybinding.share.name", "210"),
        ("key_key.aspectMenu", "23"),
        ("key_key.gt.tool_mode_switch", "52"),
        ("key_key.sort_gui", "-98"),
        ("key_key.ae2_terminal_search", "20"),
        ("key_key.bogosorter.pin_slot", "-98:CONTROL"),
        ("key_key.journeymap.map_toggle", "36"),
        ("key_key.journeymap.zoom_in", "13"),
        ("key_key.journeymap.zoom_out", "12"),
        ("key_key.journeymap.minimap_type", "26"),
        ("key_key.journeymap.minimap_preset", "43"),
        ("key_key.journeymap.create_waypoint", "48"),
    ];
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), SettingValue::Scalar(v.to_string())))
        .collect()
}

/// Resolves an `options.txt` key against the synthesized baseline map, falling back to `"0"` (`Unbound`)
/// for mod `key_*` bindings not explicitly registered with a non-zero default.
pub fn resolve_options_default(
    defaults: &BTreeMap<String, SettingValue>,
    key: &str,
) -> Option<SettingValue> {
    if let Some(v) = defaults.get(key) {
        return Some(v.clone());
    }
    if key.starts_with("key_") {
        return Some(SettingValue::Scalar("0".to_string()));
    }
    None
}

/// Returns `true` if `(rel_path, key)` represents a keyboard/mouse binding.
pub fn is_keybinding_setting(rel_path: &str, key: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    ((lower == "options.txt" || lower == "config/defaultkeys.txt") && key.starts_with("key_"))
        || lower.ends_with("keybinds.json")
}

/// Formats an MC 1.7.10 LWJGL 2 keycode + optional GTNH modifier suffix (e.g. `"16:SHIFT"`, `"-98:CONTROL"`, `"0"`)
/// into a human-readable chord such as `"Shift + Q"`, `"Ctrl + Middle Click"`, or `"Unbound"`.
pub fn format_mc1710_keybind(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut parts = trimmed.split(':');
    let Some(code_part) = parts.next() else {
        return trimmed.to_string();
    };
    let Ok(code) = code_part.trim().parse::<i32>() else {
        return trimmed.to_string();
    };

    if code == 0 {
        return "Unbound".to_string();
    }

    let base_key = lwjgl2_keycode_name(code);
    let mut modifiers = Vec::new();
    for m in parts {
        let up = m.trim().to_ascii_uppercase();
        if up.is_empty() || up == "NONE" {
            continue;
        }
        let pretty = match up.as_str() {
            "CONTROL" | "CTRL" => "Ctrl",
            "SHIFT" => "Shift",
            "ALT" => "Alt",
            "SUPER" | "META" => "Super",
            _ => m.trim(),
        };
        modifiers.push(pretty.to_string());
    }

    if modifiers.is_empty() {
        base_key
    } else {
        format!("{} + {}", modifiers.join(" + "), base_key)
    }
}

pub fn lwjgl2_keycode_name(code: i32) -> String {
    match code {
        0 => "Unbound".into(),
        -100 => "Left Click".into(),
        -99 => "Right Click".into(),
        -98 => "Middle Click".into(),
        -97 => "Mouse 4".into(),
        -96 => "Mouse 5".into(),
        -95..=-85 => format!("Mouse {}", code + 101),
        1 => "Esc".into(),
        2 => "1".into(),
        3 => "2".into(),
        4 => "3".into(),
        5 => "4".into(),
        6 => "5".into(),
        7 => "6".into(),
        8 => "7".into(),
        9 => "8".into(),
        10 => "9".into(),
        11 => "0".into(),
        12 => "-".into(),
        13 => "=".into(),
        14 => "Backspace".into(),
        15 => "Tab".into(),
        16 => "Q".into(),
        17 => "W".into(),
        18 => "E".into(),
        19 => "R".into(),
        20 => "T".into(),
        21 => "Y".into(),
        22 => "U".into(),
        23 => "I".into(),
        24 => "O".into(),
        25 => "P".into(),
        26 => "[".into(),
        27 => "]".into(),
        28 => "Enter".into(),
        29 => "Left Ctrl".into(),
        30 => "A".into(),
        31 => "S".into(),
        32 => "D".into(),
        33 => "F".into(),
        34 => "G".into(),
        35 => "H".into(),
        36 => "J".into(),
        37 => "K".into(),
        38 => "L".into(),
        39 => ";".into(),
        40 => "'".into(),
        41 => "`".into(),
        42 => "Left Shift".into(),
        43 => "\\".into(),
        44 => "Z".into(),
        45 => "X".into(),
        46 => "C".into(),
        47 => "V".into(),
        48 => "B".into(),
        49 => "N".into(),
        50 => "M".into(),
        51 => ",".into(),
        52 => ".".into(),
        53 => "/".into(),
        54 => "Right Shift".into(),
        55 => "Numpad *".into(),
        56 => "Left Alt".into(),
        57 => "Space".into(),
        58 => "Caps Lock".into(),
        59..=68 => format!("F{}", code - 58),
        69 => "Num Lock".into(),
        70 => "Scroll Lock".into(),
        71 => "Numpad 7".into(),
        72 => "Numpad 8".into(),
        73 => "Numpad 9".into(),
        74 => "Numpad -".into(),
        75 => "Numpad 4".into(),
        76 => "Numpad 5".into(),
        77 => "Numpad 6".into(),
        78 => "Numpad +".into(),
        79 => "Numpad 1".into(),
        80 => "Numpad 2".into(),
        81 => "Numpad 3".into(),
        82 => "Numpad 0".into(),
        83 => "Numpad .".into(),
        87 => "F11".into(),
        88 => "F12".into(),
        156 => "Numpad Enter".into(),
        157 => "Right Ctrl".into(),
        181 => "Numpad /".into(),
        184 => "Right Alt".into(),
        199 => "Home".into(),
        200 => "Up".into(),
        201 => "Page Up".into(),
        203 => "Left".into(),
        205 => "Right".into(),
        207 => "End".into(),
        208 => "Down".into(),
        209 => "Page Down".into(),
        210 => "Insert".into(),
        211 => "Delete".into(),
        other => format!("Key #{other}"),
    }
}

/// Formats a `SettingValue` cleanly for human presentation in the UI & CLI summary.
pub fn format_setting_value_for_ui(rel_path: &str, key: &str, val: &SettingValue) -> String {
    let lower = rel_path.to_ascii_lowercase();
    if (lower == "options.txt" || lower == "config/defaultkeys.txt")
        && key.starts_with("key_")
        && let SettingValue::Scalar(s) = val
    {
        return format_mc1710_keybind(s);
    }

    if lower.ends_with("keybinds.json")
        && let SettingValue::List(items) = val
    {
        if items.is_empty() {
            return "Unbound".into();
        }
        let mapped: Vec<String> = items.iter().map(|i| format_mc1710_keybind(i)).collect();
        return mapped.join(" + ");
    }

    if lower == "options.txt"
        && let SettingValue::Scalar(s) = val
    {
        match key {
            "fov" => {
                if let Ok(f) = s.parse::<f32>() {
                    let deg = (70.0 + f * 40.0).round() as i32;
                    if deg >= 110 {
                        return format!("Quake Pro ({deg}°)");
                    }
                    return format!("{deg}°");
                }
            }
            "guiScale" => {
                return match s.as_str() {
                    "0" => "Auto".into(),
                    "1" => "Small (1x)".into(),
                    "2" => "Normal (2x)".into(),
                    "3" => "Large (3x)".into(),
                    "4" => "Extra Large (4x)".into(),
                    other => format!("Scale {other}"),
                };
            }
            "renderDistance" => return format!("{s} chunks"),
            "maxFps" => {
                return if s == "260" {
                    "Unlimited".into()
                } else {
                    format!("{s} FPS")
                };
            }
            k if k.starts_with("soundCategory_") => {
                if let Ok(v) = s.parse::<f32>() {
                    let pct = (v * 100.0).round() as i32;
                    return if pct == 0 {
                        "Muted (0%)".into()
                    } else {
                        format!("{pct}%")
                    };
                }
            }
            _ => {}
        }
    }

    let raw = val.short_display();
    if raw.chars().count() > 64 {
        let prefix: String = raw.chars().take(61).collect();
        format!("{prefix}...")
    } else {
        raw
    }
}

/// Produces a friendly primary setting title plus an optional secondary raw-key label for UI inspection.
pub fn friendly_setting_title(rel_path: &str, key: &str) -> (String, Option<String>) {
    let lower = rel_path.to_ascii_lowercase();
    if (lower == "options.txt" || lower == "config/defaultkeys.txt") && key.starts_with("key_") {
        let stripped = key
            .strip_prefix("key_key.")
            .or_else(|| key.strip_prefix("key_keys."))
            .or_else(|| key.strip_prefix("key_"))
            .unwrap_or(key);
        let stripped = stripped
            .strip_suffix(".desc")
            .or_else(|| stripped.strip_suffix(".name"))
            .unwrap_or(stripped);

        let pretty = humanize_dotted_key(stripped);
        return (format!("Keybind: {pretty}"), Some(key.to_string()));
    }

    if lower == "options.txt" {
        let friendly = match key {
            "fov" => Some("Field of View"),
            "renderDistance" => Some("Render Distance"),
            "guiScale" => Some("GUI Scale"),
            "maxFps" => Some("Max Framerate"),
            "enableVsync" => Some("VSync"),
            "fullscreen" => Some("Fullscreen"),
            "clouds" => Some("Clouds"),
            "gamma" => Some("Brightness (Gamma)"),
            "mouseSensitivity" => Some("Mouse Sensitivity"),
            "invertYMouse" => Some("Invert Mouse Y-Axis"),
            "bobView" => Some("View Bobbing"),
            "soundCategory_master" => Some("Sound: Master Volume"),
            "soundCategory_music" => Some("Sound: Music Volume"),
            "soundCategory_record" => Some("Sound: Jukebox / Note Blocks"),
            "soundCategory_weather" => Some("Sound: Weather"),
            "soundCategory_block" => Some("Sound: Blocks"),
            "soundCategory_hostile" => Some("Sound: Hostile Creatures"),
            "soundCategory_neutral" => Some("Sound: Friendly Creatures"),
            "soundCategory_player" => Some("Sound: Players"),
            "soundCategory_ambient" => Some("Sound: Ambient / Environment"),
            _ => None,
        };
        if let Some(title) = friendly {
            return (title.to_string(), Some(key.to_string()));
        }
    }

    (key.to_string(), None)
}

fn humanize_dotted_key(s: &str) -> String {
    if !s.contains('.') && !s.contains('_') {
        return split_camel_words(s);
    }
    let clean = s
        .replace("nei.options.keys.", "NEI / ")
        .replace("angelica.keybind.", "Angelica / ")
        .replace("iris.keybind.", "Shaders / ")
        .replace("journeymap.", "JourneyMap / ")
        .replace("adventureBackpack.", "Adventure Backpack / ")
        .replace("betterquesting.", "BetterQuesting / ")
        .replace("bogosorter.", "BogoSorter / ")
        .replace("waila.keybind.", "WAILA / ")
        .replace("guidenh.", "GuideNH / ")
        .replace("gt.", "GregTech / ");

    clean
        .split(['/', '.'])
        .map(|seg| split_camel_words(&seg.replace('_', " ")))
        .filter(|seg| !seg.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" › ")
}

fn split_camel_words(seg: &str) -> String {
    let trimmed = seg.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains(' ') {
        return trimmed.to_string();
    }
    let mut out = String::new();
    let chars: Vec<char> = trimmed.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        if idx == 0 {
            out.extend(ch.to_uppercase());
            continue;
        }
        let prev = chars[idx - 1];
        if ch.is_uppercase() && prev.is_lowercase() {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keybind_formatting_and_surgical_patch_preserve_modifiers() {
        assert_eq!(format_mc1710_keybind("0"), "Unbound");
        assert_eq!(format_mc1710_keybind("18"), "E");
        assert_eq!(format_mc1710_keybind("16:SHIFT"), "Shift + Q");
        assert_eq!(format_mc1710_keybind("-98:CONTROL"), "Ctrl + Middle Click");

        let raw = "fov:0.0\ngamma:1.0\nkey_key.drop:16\n";
        let doc = OptionsTxtDoc::parse(raw);
        let mut updates = BTreeMap::new();
        updates.insert("fov".into(), SettingValue::Scalar("0.375".into()));
        updates.insert(
            "key_key.drop".into(),
            SettingValue::Scalar("16:SHIFT".into()),
        );
        updates.insert(
            "key_Gravi Fly Key".into(),
            SettingValue::Scalar("34:SHIFT".into()),
        );
        let out = doc.patch(&updates);
        assert_eq!(
            out,
            "fov:0.375\ngamma:1.0\nkey_key.drop:16:SHIFT\nkey_Gravi Fly Key:34:SHIFT\n"
        );
    }
}
