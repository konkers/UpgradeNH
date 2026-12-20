//! Clean first-launch baseline bundle format, local caching, and remote catalog fetching.

mod bundle;
pub mod remote;

pub use bundle::{
    BASELINE_SCHEMA_VERSION, BaselineBundle, BaselineIndexRecord, BaselineMetadata,
    BaselineRepoIndex, cached_bundle_path, load_cached_baseline_bundle, local_baseline_cache_dir,
    read_bundle_zst, save_cached_baseline_bundle, write_bundle_zst,
};
pub use remote::{
    DEFAULT_BASELINES_CDN_BASE_URL, DEFAULT_BASELINES_INDEX_URL, fetch_and_cache_remote_baseline,
    fetch_from_index, fetch_remote_baseline_index,
};
