use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone)]
pub enum CoreEvent {
    Phase {
        title: String,
    },
    Progress {
        current: u64,
        total: u64,
        item: String,
    },
    Warning(String),
    Completed {
        output_instance: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JavaVariant {
    Java8,
    Java17To25,
    Unknown,
}

impl JavaVariant {
    pub fn as_slug(self) -> &'static str {
        match self {
            Self::Java8 => "java8",
            Self::Java17To25 => "java17-25",
            Self::Unknown => "unknown",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Java8 => "Java 8 (LWJGL 2)",
            Self::Java17To25 => "Java 17+ (lwjgl3ify)",
            Self::Unknown => "Unknown Java Variant",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LauncherKind {
    PrismLauncher,
    MultiMc,
    RawMinecraft,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceMetadata {
    pub name: String,
    pub root_dir: PathBuf,
    pub minecraft_dir: PathBuf,
    pub gtnh_version: Option<String>,
    pub java_variant: JavaVariant,
    pub launcher: LauncherKind,
    pub has_local_baseline: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TargetSource {
    ExistingInstance {
        root_dir: PathBuf,
        gtnh_version: Option<String>,
        java_variant: JavaVariant,
        has_launched: bool,
    },
    LocalArchive {
        zip_path: PathBuf,
        gtnh_version: Option<String>,
        java_variant: JavaVariant,
    },
    RemoteRelease {
        gtnh_version: String,
        java_variant: JavaVariant,
        download_url: String,
    },
}

impl TargetSource {
    pub fn version_label(&self) -> String {
        match self {
            Self::ExistingInstance { gtnh_version, .. }
            | Self::LocalArchive { gtnh_version, .. } => {
                gtnh_version.clone().unwrap_or_else(|| "custom".to_string())
            }
            Self::RemoteRelease { gtnh_version, .. } => gtnh_version.clone(),
        }
    }

    pub fn java_variant(&self) -> JavaVariant {
        match self {
            Self::ExistingInstance { java_variant, .. }
            | Self::LocalArchive { java_variant, .. }
            | Self::RemoteRelease { java_variant, .. } => *java_variant,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldMigrationSelection {
    pub folder_name: String,
    pub display_name: String,
    pub game_mode: String,
    pub last_played_ms: Option<i64>,
    pub world_size_bytes: u64,
    pub companion_size_bytes: u64,
    pub selected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackupsPolicy {
    Skip,
    ReflinkOrCopy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DataActionKind {
    DirectoryVerbatim,
    FileVerbatim,
    SetDiffDirectory,
    Backups(BackupsPolicy),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DataTransferAction {
    pub rel_path: String,
    pub description: String,
    pub size_bytes: u64,
    pub enabled: bool,
    pub kind: DataActionKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomModAssessment {
    pub file_name: String,
    pub sha256: String,
    pub compatible: bool,
    pub reason: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefaultServerListAction {
    pub reason: String,
    pub disable_in_target: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LauncherConfigPatch {
    pub min_mem_mb: Option<u32>,
    pub max_mem_mb: Option<u32>,
    pub carried_jvm_args: Option<String>,
    pub stripped_java8_flags: Vec<String>,
    pub reset_invalid_java_path: Option<String>,
    pub icon_key: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SettingValue {
    Scalar(String),
    List(Vec<String>),
}

impl SettingValue {
    pub fn short_display(&self) -> String {
        match self {
            Self::Scalar(s) => s.clone(),
            Self::List(items) => format!("[{} items: {}]", items.len(), items.join(", ")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfigFormat {
    ForgeCfg,
    OptionsTxt,
    IniProps,
    JsonConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SettingClass {
    UserPreference,
    GameplayTweak,
    HardwareBound,
    RuntimeNoise,
    GeneralConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BaselineOrigin {
    LocalSnapshot,
    FirstLaunchIndex,
    ShippedArchive,
    DefaultConfigsMod,
    UnchangedModInvariant,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Confidence {
    Exact,
    High,
    Heuristic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionChoice {
    CarryUser,
    KeepNew,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeDisposition {
    CarryUserValue,
    KeepNewDefault,
    Conflict(ResolutionChoice),
    UncertainFirstLaunch(ResolutionChoice),
}

impl MergeDisposition {
    pub fn should_apply_user(&self) -> bool {
        matches!(
            self,
            Self::CarryUserValue
                | Self::Conflict(ResolutionChoice::CarryUser)
                | Self::UncertainFirstLaunch(ResolutionChoice::CarryUser)
        )
    }

    pub fn set_choice(&mut self, carry_user: bool) {
        let choice = if carry_user {
            ResolutionChoice::CarryUser
        } else {
            ResolutionChoice::KeepNew
        };
        *self = match *self {
            Self::Conflict(_) => Self::Conflict(choice),
            Self::UncertainFirstLaunch(_) => Self::UncertainFirstLaunch(choice),
            Self::CarryUserValue if !carry_user => Self::KeepNewDefault,
            Self::KeepNewDefault if carry_user => Self::CarryUserValue,
            other => other,
        };
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingChange {
    pub key: String,
    pub old_baseline: Option<SettingValue>,
    pub old_origin: BaselineOrigin,
    pub user_value: SettingValue,
    pub effective_user_value: SettingValue,
    pub new_default: Option<SettingValue>,
    pub category: SettingClass,
    pub confidence: Confidence,
    pub disposition: MergeDisposition,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSettingPlan {
    pub rel_path: String,
    pub format: ConfigFormat,
    pub changes: Vec<SettingChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineProvenance {
    pub old_source_description: String,
    pub new_source_description: String,
    pub unchanged_mod_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpgradeWarning {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpgradePlan {
    pub new_instance_name: String,
    pub output_parent_dir: PathBuf,
    pub source: InstanceMetadata,
    pub target: TargetSource,
    pub baseline_quality: BaselineProvenance,
    pub version_warnings: Vec<UpgradeWarning>,
    pub worlds: Vec<WorldMigrationSelection>,
    pub data_actions: Vec<DataTransferAction>,
    pub custom_mods: Vec<CustomModAssessment>,
    #[serde(default)]
    pub default_server_list: Option<DefaultServerListAction>,
    pub launcher_patch: LauncherConfigPatch,
    pub setting_diffs: Vec<FileSettingPlan>,
}

impl UpgradePlan {
    pub fn conflict_count(&self) -> usize {
        self.setting_diffs
            .iter()
            .flat_map(|f| &f.changes)
            .filter(|c| matches!(c.disposition, MergeDisposition::Conflict(_)))
            .count()
    }

    pub fn uncertain_count(&self) -> usize {
        self.setting_diffs
            .iter()
            .flat_map(|f| &f.changes)
            .filter(|c| matches!(c.disposition, MergeDisposition::UncertainFirstLaunch(_)))
            .count()
    }

    pub fn applied_user_setting_count(&self) -> usize {
        self.setting_diffs
            .iter()
            .flat_map(|f| &f.changes)
            .filter(|c| c.disposition.should_apply_user())
            .count()
    }

    pub fn keybinding_change_count(&self) -> usize {
        self.setting_diffs
            .iter()
            .flat_map(|f| {
                f.changes.iter().filter(move |c| {
                    crate::parsers::options_txt::is_keybinding_setting(&f.rel_path, &c.key)
                })
            })
            .count()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpgradeReceipt {
    pub upgraded_at_utc: String,
    pub new_instance_dir: PathBuf,
    pub source_name: String,
    pub target_version: String,
    pub migrated_worlds: Vec<String>,
    pub applied_settings_count: usize,
    #[serde(default)]
    pub disabled_default_server_list: bool,
    pub used_cow_reflinks: usize,
    pub copied_files: usize,
}
