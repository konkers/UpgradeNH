//! Clean first-launch baseline bundles, local caching, and capture pipeline.

mod bundle;
pub mod pipeline;

pub use bundle::{
    BASELINE_SCHEMA_VERSION, BaselineBundle, BaselineMetadata, cached_bundle_path,
    load_cached_baseline_bundle, local_baseline_cache_dir, read_bundle_zst,
    save_cached_baseline_bundle, write_bundle_zst,
};
