//! Core migration planning, baseline management, and execution engine for UpgradeNH.

pub mod baseline;
mod cow;
pub mod engine;
pub mod launcher;
mod merge;
pub mod parsers;
pub mod plan;
pub mod release;
pub mod zip_io;

pub use baseline::{
    BaselineBundle, BaselineIndexRecord, BaselineMetadata, BaselineRepoIndex,
    fetch_and_cache_remote_baseline, fetch_from_index, fetch_remote_baseline_index,
};
pub use engine::{
    CleanupItem, CleanupItemKind, PlanOptions, PreparedBaselineInstance, build_upgrade_plan,
    check_required_baselines, discover_cleanup_items, execute_cleanup_items, execute_upgrade_plan,
    finalize_prism_baseline_capture, poll_prism_baseline_status, prepare_prism_baseline_instance,
};
pub use launcher::{discover_instances, inspect_instance_dir};
pub use plan::{
    BackupsPolicy, BaselineCheckResult, BaselineRole, CancelToken, CoreEvent, DataActionKind,
    InstanceMetadata, JavaVariant, MergeDisposition, MissingBaseline, PrismCaptureStatus,
    ResolutionChoice, SettingChange, SettingClass, SettingValue, TargetSource, UpgradePlan,
    UpgradeReceipt,
};
