use crate::baseline::BaselineBundle;
use crate::parsers::options_txt::resolve_options_default;
use crate::parsers::{detect_config_format, parse_settings_map};
use crate::plan::{
    BaselineOrigin, Confidence, FileSettingPlan, JavaVariant, MergeDisposition, ResolutionChoice,
    SettingChange, SettingClass, SettingValue,
};
use crate::release::StateSnapshot;
use regex::RegexSet;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

const EMBEDDED_RULES_TOML: &str = include_str!("../../../rules/gtnh_rules.toml");

#[derive(Debug, Deserialize)]
struct RawRulesFile {
    #[serde(default)]
    noise: GlobSection,
    #[serde(default)]
    hardware_bound: GlobSection,
    #[serde(default)]
    user_preferences: GlobSection,
    #[serde(default)]
    gameplay_tweaks: GlobSection,
    #[serde(default)]
    pub java_migration: JavaMigrationRules,
}

#[derive(Debug, Default, Deserialize)]
struct GlobSection {
    #[serde(default)]
    file_globs: Vec<String>,
    #[serde(default)]
    key_globs: Vec<String>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct JavaMigrationRules {
    #[serde(default)]
    pub incompatible_angelica_mod_globs: Vec<String>,
    #[serde(default)]
    pub obsolete_java8_jvm_prefixes: Vec<String>,
}

pub struct RulesEngine {
    noise_files: RegexSet,
    noise_keys: RegexSet,
    hw_keys: RegexSet,
    pref_files: RegexSet,
    pref_keys: RegexSet,
    tweak_keys: RegexSet,
    incompatible_angelica_mods: RegexSet,
    pub obsolete_java8_jvm_prefixes: Vec<String>,
}

impl Default for RulesEngine {
    fn default() -> Self {
        Self::from_toml_str(EMBEDDED_RULES_TOML).expect("Embedded gtnh_rules.toml must be valid")
    }
}

impl RulesEngine {
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let parsed: RawRulesFile = toml::from_str(raw)?;
        Ok(Self {
            noise_files: compile_globs(&parsed.noise.file_globs),
            noise_keys: compile_globs(&parsed.noise.key_globs),
            hw_keys: compile_globs(&parsed.hardware_bound.key_globs),
            pref_files: compile_globs(&parsed.user_preferences.file_globs),
            pref_keys: compile_globs(&parsed.user_preferences.key_globs),
            tweak_keys: compile_globs(&parsed.gameplay_tweaks.key_globs),
            incompatible_angelica_mods: compile_globs(
                &parsed.java_migration.incompatible_angelica_mod_globs,
            ),
            obsolete_java8_jvm_prefixes: parsed.java_migration.obsolete_java8_jvm_prefixes,
        })
    }

    pub fn classify(&self, rel_path: &str, key: &str) -> SettingClass {
        let combined = format!("{rel_path}:{key}");
        if self.noise_files.is_match(rel_path)
            || self.noise_keys.is_match(key)
            || self.noise_keys.is_match(&combined)
        {
            return SettingClass::RuntimeNoise;
        }
        if self.hw_keys.is_match(key) || self.hw_keys.is_match(&combined) {
            return SettingClass::HardwareBound;
        }
        if self.pref_files.is_match(rel_path)
            || self.pref_keys.is_match(key)
            || self.pref_keys.is_match(&combined)
        {
            return SettingClass::UserPreference;
        }
        if self.tweak_keys.is_match(&combined) || self.tweak_keys.is_match(key) {
            return SettingClass::GameplayTweak;
        }
        SettingClass::GeneralConfig
    }

    pub fn is_user_preference_file(&self, rel_path: &str) -> bool {
        self.pref_files.is_match(rel_path)
    }

    pub fn is_noise_file(&self, rel_path: &str) -> bool {
        self.noise_files.is_match(rel_path)
    }

    pub fn is_incompatible_angelica_mod(&self, jar_filename: &str) -> bool {
        self.incompatible_angelica_mods.is_match(jar_filename)
    }
}

fn compile_globs(patterns: &[String]) -> RegexSet {
    let regexes: Vec<String> = patterns
        .iter()
        .map(|pat| glob_to_case_insensitive_regex(pat.trim()))
        .collect();
    RegexSet::new(regexes).unwrap_or_else(|_| RegexSet::empty())
}

fn glob_to_case_insensitive_regex(glob: &str) -> String {
    let mut rx = String::from("(?i)^");
    let chars: Vec<char> = glob.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if chars.get(i + 1) == Some(&'*') {
                    rx.push_str(".*");
                    i += 2;
                    continue;
                }
                rx.push_str(".*");
            }
            '?' => rx.push('.'),
            '.' | '+' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|' | '\\' => {
                rx.push('\\');
                rx.push(chars[i]);
            }
            other => rx.push(other),
        }
        i += 1;
    }
    rx.push('$');
    rx
}

pub struct MergeInputs<'a> {
    pub rules: &'a RulesEngine,
    pub old_bundle: &'a BaselineBundle,
    pub old_local_snapshot: Option<&'a StateSnapshot>,
    pub user_old: &'a StateSnapshot,
    pub new_bundle: &'a BaselineBundle,
    pub source_variant: JavaVariant,
    pub target_variant: JavaVariant,
}

/// Executes the 4-way semantic merge across all config files present in `$U_1$` and `$B_2$`,
/// implementing the 9-case Truth Table from DESIGN.md Section 4.3.
pub fn compute_smart_settings_plan(inputs: &MergeInputs<'_>) -> (Vec<FileSettingPlan>, usize) {
    let _ = (inputs.source_variant, inputs.target_variant);

    // Identify mod JARs whose SHA-256 hash is identical between User Old (or Z1) and Target (Z2)
    let source_mods = if !inputs.user_old.mod_hashes.is_empty() {
        &inputs.user_old.mod_hashes
    } else {
        &inputs.old_bundle.shipped.mod_hashes
    };
    let unchanged_mod_stems: BTreeSet<String> = source_mods
        .values()
        .filter_map(|sha| {
            inputs
                .new_bundle
                .shipped
                .mod_hashes
                .iter()
                .find(|(_, new_sha)| *new_sha == sha)
                .map(|(fname, _)| normalize_mod_stem(fname))
        })
        .collect();
    let unchanged_mod_count = unchanged_mod_stems.len();

    let default_opts_old = inputs.old_bundle.synthesized_default_options();
    let default_opts_new = inputs.new_bundle.synthesized_default_options();

    let mut all_lower_paths: BTreeSet<String> = inputs.user_old.configs.keys().cloned().collect();
    for k in inputs.new_bundle.first_launch.configs.keys() {
        all_lower_paths.insert(k.clone());
    }
    for k in inputs.new_bundle.shipped.configs.keys() {
        all_lower_paths.insert(k.clone());
    }

    let mut plans = Vec::new();

    for lower_path in all_lower_paths {
        // Always output using B2's canonical casing so case-sensitive Linux filesystems never get duplicate folders
        let canonical_rel = inputs
            .new_bundle
            .first_launch
            .canonical_paths
            .get(&lower_path)
            .or_else(|| inputs.new_bundle.shipped.canonical_paths.get(&lower_path))
            .or_else(|| inputs.user_old.canonical_paths.get(&lower_path))
            .cloned()
            .unwrap_or_else(|| lower_path.clone());

        let Some(format) = detect_config_format(&canonical_rel) else {
            continue;
        };

        let Some(user_raw) = inputs.user_old.get_config(&lower_path) else {
            // File only exists in V2 -> keep V2's new file untouched
            continue;
        };
        let Some(user_map) = parse_settings_map(format, user_raw) else {
            continue;
        };

        // Effective B2 (New Baseline): L2 -> Z2 -> DefaultConfigs2
        let l2_map = inputs
            .new_bundle
            .first_launch
            .get_config(&lower_path)
            .and_then(|s| parse_settings_map(format, s));
        let z2_map = inputs
            .new_bundle
            .shipped
            .get_config(&lower_path)
            .and_then(|s| parse_settings_map(format, s));

        // Effective B1 (Old Baseline): LocalSnapshot -> L1 -> Z1 -> DefaultConfigs1
        let local_b1_map = inputs
            .old_local_snapshot
            .and_then(|s| s.get_config(&lower_path))
            .and_then(|s| parse_settings_map(format, s));
        let l1_map = inputs
            .old_bundle
            .first_launch
            .get_config(&lower_path)
            .and_then(|s| parse_settings_map(format, s));
        let z1_map = inputs
            .old_bundle
            .shipped
            .get_config(&lower_path)
            .and_then(|s| parse_settings_map(format, s));

        let is_options_txt = lower_path == "options.txt";
        if l2_map.is_none() && z2_map.is_none() && !is_options_txt {
            // Config file deprecated/removed in V2 (or first-boot file with no V2 reference)
            continue;
        }

        let mod_unchanged_for_file =
            file_belongs_to_unchanged_mod(&lower_path, &unchanged_mod_stems) && z1_map == z2_map;

        let mut file_changes = Vec::new();

        for (key, u_val) in user_map {
            let category = inputs.rules.classify(&canonical_rel, &key);
            if category == SettingClass::RuntimeNoise {
                continue;
            }

            // Priority chain for B1[k]: LocalSnapshot -> L1 -> Z1 -> DefaultConfigs1 (including key_* defaults)
            let (b1_val, b1_origin) = resolve_old_key(
                &key,
                local_b1_map.as_ref(),
                l1_map.as_ref(),
                z1_map.as_ref(),
                if is_options_txt {
                    Some(&default_opts_old)
                } else {
                    None
                },
            );

            // Priority chain for B2[k]: L2 -> Z2 -> DefaultConfigs2 (including key_* defaults)
            let b2_val = l2_map
                .as_ref()
                .and_then(|m| m.get(&key).cloned())
                .or_else(|| z2_map.as_ref().and_then(|m| m.get(&key).cloned()))
                .or_else(|| {
                    if is_options_txt {
                        resolve_options_default(&default_opts_new, &key)
                    } else {
                        None
                    }
                });

            let effective_u = u_val.clone();

            if let Some(ref old_def) = b1_val {
                if values_semantically_equal(&u_val, old_def) {
                    // Cases 1 & 2: User did NOT change this setting from V1 baseline -> keep V2 default!
                    continue;
                }

                // User DID customize `key` away from B1!
                let Some(ref new_def) = b2_val else {
                    // Case 6: Key removed in V2 (unless options.txt where unlaunched Z2 doesn't list all keys yet)
                    if !is_options_txt {
                        continue;
                    }
                    file_changes.push(SettingChange {
                        key,
                        old_baseline: b1_val,
                        old_origin: b1_origin,
                        user_value: u_val,
                        effective_user_value: effective_u,
                        new_default: None,
                        category,
                        confidence: Confidence::Exact,
                        disposition: MergeDisposition::CarryUserValue,
                        note: None,
                    });
                    continue;
                };

                if values_semantically_equal(&effective_u, new_def) {
                    // Case 4: User's tweak is already the new V2 default
                    continue;
                }

                let disposition = if values_semantically_equal(old_def, new_def) {
                    // Case 3: User customized, GTNH default unchanged -> Carry User Value!
                    if category == SettingClass::HardwareBound {
                        MergeDisposition::KeepNewDefault
                    } else {
                        MergeDisposition::CarryUserValue
                    }
                } else {
                    // Case 5: True Conflict (both user and GTNH changed this setting!)
                    let default_choice = if category == SettingClass::UserPreference {
                        ResolutionChoice::CarryUser
                    } else {
                        ResolutionChoice::KeepNew
                    };
                    MergeDisposition::Conflict(default_choice)
                };

                file_changes.push(SettingChange {
                    key,
                    old_baseline: b1_val,
                    old_origin: b1_origin,
                    user_value: u_val,
                    effective_user_value: effective_u,
                    new_default: b2_val,
                    category,
                    confidence: Confidence::Exact,
                    disposition,
                    note: None,
                });
            } else {
                // B1[k] is unknown (neither LocalSnapshot nor L1 index available, and key wasn't in Z1)
                let Some(ref new_def) = b2_val else {
                    continue;
                };
                if values_semantically_equal(&effective_u, new_def) {
                    // Case 7: Matches V2 baseline -> untouched default
                    continue;
                }

                if mod_unchanged_for_file {
                    // Case 8: Unchanged-Mod Invariant proves L1[k] == L2[k] == new_def != u_val!
                    file_changes.push(SettingChange {
                        key,
                        old_baseline: Some(new_def.clone()),
                        old_origin: BaselineOrigin::UnchangedModInvariant,
                        user_value: u_val,
                        effective_user_value: effective_u,
                        new_default: b2_val,
                        category,
                        confidence: Confidence::Exact,
                        disposition: MergeDisposition::CarryUserValue,
                        note: Some(
                            "Proven via Unchanged-Mod JAR Invariant (mod JAR identical in V1 & V2)"
                                .to_string(),
                        ),
                    });
                } else {
                    // Case 9: Ambiguous First-Launch Candidate
                    let default_choice = if category == SettingClass::UserPreference {
                        ResolutionChoice::CarryUser
                    } else {
                        ResolutionChoice::KeepNew
                    };
                    file_changes.push(SettingChange {
                        key,
                        old_baseline: None,
                        old_origin: BaselineOrigin::Unknown,
                        user_value: u_val,
                        effective_user_value: effective_u,
                        new_default: b2_val,
                        category,
                        confidence: Confidence::Heuristic,
                        disposition: MergeDisposition::UncertainFirstLaunch(default_choice),
                        note: Some(
                            "Key generated on first boot (not in shipped .zip); verify whether you customized it"
                                .to_string(),
                        ),
                    });
                }
            }
        }

        if !file_changes.is_empty() {
            plans.push(FileSettingPlan {
                rel_path: canonical_rel,
                format,
                changes: file_changes,
            });
        }
    }

    // Surface high-signal player files (`options.txt`, keybindings, JourneyMap, NEI, Angelica) first
    plans.sort_by(|a, b| {
        file_priority_rank(&a.rel_path, inputs.rules)
            .cmp(&file_priority_rank(&b.rel_path, inputs.rules))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });

    (plans, unchanged_mod_count)
}

fn file_priority_rank(rel_path: &str, rules: &RulesEngine) -> u8 {
    let lower = rel_path.to_ascii_lowercase();
    if lower == "options.txt" || lower == "optionsnf.txt" || lower.ends_with("keybinds.json") {
        0
    } else if rules.is_user_preference_file(rel_path) {
        1
    } else {
        2
    }
}

fn values_semantically_equal(a: &SettingValue, b: &SettingValue) -> bool {
    if a == b {
        return true;
    }
    if let (SettingValue::Scalar(sa), SettingValue::Scalar(sb)) = (a, b)
        && (sa.contains('.') || sb.contains('.'))
        && let (Ok(fa), Ok(fb)) = (sa.trim().parse::<f64>(), sb.trim().parse::<f64>())
        && fa.is_finite()
        && fb.is_finite()
    {
        return (fa - fb).abs() <= 1e-6;
    }
    false
}

fn resolve_old_key(
    key: &str,
    local_b1: Option<&BTreeMap<String, SettingValue>>,
    l1: Option<&BTreeMap<String, SettingValue>>,
    z1: Option<&BTreeMap<String, SettingValue>>,
    default_configs1: Option<&BTreeMap<String, SettingValue>>,
) -> (Option<SettingValue>, BaselineOrigin) {
    if let Some(v) = local_b1.and_then(|m| m.get(key)) {
        return (Some(v.clone()), BaselineOrigin::LocalSnapshot);
    }
    if let Some(v) = l1.and_then(|m| m.get(key)) {
        return (Some(v.clone()), BaselineOrigin::FirstLaunchIndex);
    }
    if let Some(v) = z1.and_then(|m| m.get(key)) {
        return (Some(v.clone()), BaselineOrigin::ShippedArchive);
    }
    if let Some(defaults) = default_configs1
        && let Some(v) = resolve_options_default(defaults, key)
    {
        return (Some(v), BaselineOrigin::DefaultConfigsMod);
    }
    (None, BaselineOrigin::Unknown)
}

fn normalize_mod_stem(jar_filename: &str) -> String {
    let lower = jar_filename.to_ascii_lowercase();
    let no_ext = lower.strip_suffix(".jar").unwrap_or(&lower);
    no_ext
        .split(['-', '_'])
        .next()
        .unwrap_or(no_ext)
        .replace(|c: char| !c.is_ascii_alphanumeric(), "")
}

fn file_belongs_to_unchanged_mod(lower_rel_path: &str, unchanged_stems: &BTreeSet<String>) -> bool {
    let Some(after_cfg) = lower_rel_path.strip_prefix("config/") else {
        return false;
    };
    let first_seg = after_cfg.split('/').next().unwrap_or(after_cfg);
    let stem = first_seg
        .strip_suffix(".cfg")
        .or_else(|| first_seg.strip_suffix(".json"))
        .unwrap_or(first_seg)
        .replace(|c: char| !c.is_ascii_alphanumeric(), "");
    !stem.is_empty() && unchanged_stems.contains(&stem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_way_merge_handles_first_launch_noise_conflicts_and_keybinds() {
        let rules = RulesEngine::default();

        // Z1 (shipped 2.9.2): has chunk_loading=false and EnablePollution=true, but NO options.txt in zip!
        let mut old_bundle = BaselineBundle::default();
        old_bundle.shipped.insert_config(
            "serverutilities/serverutilities.cfg",
            "world {\n    B:chunk_loading=false\n}\n".into(),
        );
        old_bundle.shipped.insert_config(
            "config/GregTech/GregTech.cfg",
            "pollution {\n    B:EnablePollution=true\n}\n".into(),
        );
        // L1 (post-first-launch): FooMod injected `B:fastChunkBake=false` on first boot!
        old_bundle.first_launch.insert_config(
            "config/foomod.cfg",
            "general {\n    B:fastChunkBake=false\n    S:configVersion=1.0\n}\n".into(),
        );

        // User's active U1:
        // - turned ON chunk_loading=true (Case 3: CarryUserValue)
        // - turned OFF EnablePollution=false
        // - NEVER touched foomod's `B:fastChunkBake=false`
        // - bound `key_Gravi Fly Key:34:SHIFT` (mod keybind defaulting to 0)
        // - changed `key_key.drop:16:SHIFT` (vanilla keybind defaulting to 16)
        // - unbound `key_key.journeymap.create_waypoint:0` (GTNH keybind defaulting to 48)
        // - left `key_key.inventory:18` untouched!
        let mut user_old = StateSnapshot::default();
        user_old.insert_config(
            "serverutilities/serverutilities.cfg",
            "world {\n    B:chunk_loading=true\n}\n".into(),
        );
        user_old.insert_config(
            "config/GregTech/GregTech.cfg",
            "pollution {\n    B:EnablePollution=false\n}\n".into(),
        );
        user_old.insert_config(
            "config/foomod.cfg",
            "general {\n    B:fastChunkBake=false\n    S:configVersion=1.0.1\n}\n".into(),
        );
        user_old.insert_config(
            "options.txt",
            "fov:0.0\nkey_key.inventory:18\nkey_key.drop:16:SHIFT\nkey_Gravi Fly Key:34:SHIFT\nkey_key.journeymap.create_waypoint:0\n".into(),
        );

        // V2 (unlaunched 2.9.3 zip — note NO options.txt in Z2 or L2!):
        let mut new_bundle = BaselineBundle::default();
        new_bundle.shipped.insert_config(
            "serverutilities/serverutilities.cfg",
            "world {\n    B:chunk_loading=false\n}\n".into(),
        );
        new_bundle.shipped.insert_config(
            "config/GregTech/GregTech.cfg",
            "pollution {\n    B:EnablePollution=true\n}\n".into(),
        );
        new_bundle.first_launch.insert_config(
            "config/foomod.cfg",
            "general {\n    B:fastChunkBake=true\n    S:configVersion=2.0\n}\n".into(),
        );

        let (plans, _) = compute_smart_settings_plan(&MergeInputs {
            rules: &rules,
            old_bundle: &old_bundle,
            old_local_snapshot: None,
            user_old: &user_old,
            new_bundle: &new_bundle,
            source_variant: JavaVariant::Java8,
            target_variant: JavaVariant::Java17To25,
        });

        // 1. `foomod.cfg` must have ZERO user diffs
        assert!(
            !plans.iter().any(|p| p.rel_path.contains("foomod")),
            "First-launch default in foomod.cfg must not be misclassified as user change"
        );

        // 2. `serverutilities.cfg` carries `chunk_loading=true`
        let su = plans
            .iter()
            .find(|p| p.rel_path == "serverutilities/serverutilities.cfg")
            .unwrap();
        assert_eq!(su.changes[0].disposition, MergeDisposition::CarryUserValue);

        // 3. `options.txt` surfaces all 3 customized keybinds verbatim (LWJGL 2 codes + modifiers) & omits untouched `inventory:18`
        let opts = plans.iter().find(|p| p.rel_path == "options.txt").unwrap();
        assert!(!opts.changes.iter().any(|c| c.key == "key_key.inventory"));

        let gravi = opts
            .changes
            .iter()
            .find(|c| c.key == "key_Gravi Fly Key")
            .unwrap();
        assert_eq!(
            gravi.effective_user_value,
            SettingValue::Scalar("34:SHIFT".into())
        );
        assert_eq!(gravi.disposition, MergeDisposition::CarryUserValue);

        let drop = opts
            .changes
            .iter()
            .find(|c| c.key == "key_key.drop")
            .unwrap();
        assert_eq!(
            drop.effective_user_value,
            SettingValue::Scalar("16:SHIFT".into())
        );
        assert_eq!(drop.old_baseline, Some(SettingValue::Scalar("16".into())));

        let jm_wp = opts
            .changes
            .iter()
            .find(|c| c.key == "key_key.journeymap.create_waypoint")
            .unwrap();
        assert_eq!(jm_wp.effective_user_value, SettingValue::Scalar("0".into()));
        assert_eq!(jm_wp.old_baseline, Some(SettingValue::Scalar("48".into())));
    }
}
