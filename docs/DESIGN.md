# UpgradeNH: GTNH Instance Upgrade Tool — Architecture & Design

## 1. Overview & Goals

Upgrading a **GregTech: New Horizons (GTNH)** client instance safely requires following the official [Method 1: Migrating to a New Instance](https://wiki.gtnewhorizons.com/wiki/Installing_and_Migrating#Method_1:_Migrating_to_a_New_Instance_(Recommended)) workflow rather than mutating an instance in place. In-place mod updates frequently leave stale CraftTweaker scripts, deprecated coremods, mismatched Forge patches, or orphaned configuration keys that cause subtle progression bugs or startup crashes.

However, manual migration creates a painful dilemma for players:

1. **Tedious, high-stakes file juggling:** Forgetting `visualprospecting/`, `TCNodeTracker/`, `saves/NEI/`, or `BotaniaVars.dat` silently loses hundreds of hours of ore vein scans, aura node tracking, or NEI recipe bookmarks.
2. **The `config/` catch-22:**
   - **Copying `config/` or `serverutilities/` wholesale** overwrites critical GTNH balance updates, quest/recipe fixes, ID remappings, and new mod defaults introduced in the target release.
   - **Not copying `config/`** wipes out intentional player tweaks (e.g., `ServerUtilities` chunkloading/backups, pollution toggles, GUI overlays, JourneyMap layout presets, keybinds, Angelica/render settings).
3. **The First-Launch Discovery Problem:** Many Minecraft 1.7.10 mods generate or rewrite configuration files during first boot (`FMLPreInitializationEvent` / `Configuration.save()`). Comparing a player's instance solely against the old GTNH `.zip` distribution misclassifies hundreds of mod-generated defaults as "user customizations."
4. **Java 8 → Java 17–25 & Angelica transitions:** Blindly migrating `instance.cfg` JVM arguments or user-added performance mods (`OptiFine`, `FastCraft`) breaks modern `lwjgl3ify` + `Angelica` GTNH builds.

### Design Principles

- **Non-Destructive by Construction:** Never mutate the source instance in place. Always materialize a sibling instance (Prism Launcher / MultiMC) or clean `.minecraft` target so rollback is as simple as launching the untouched old instance.
- **Plan → Review → Execute:** Every upgrade produces an explicit, serializable `UpgradePlan` detailing every file transfer, launcher tweak, and property-level config merge before touching disk.
- **Format-Preserving Surgical Edits:** Rather than re-serializing whole `.cfg` files (destroying GTNH's comments and ordering), apply span-level patches onto the *new* release's configuration files.
- **Frontend-Agnostic Core:** All inspection, baseline resolution, semantic diffing, and transactional execution live in a pure-Rust library crate consumed identically by both CLI and GUI frontends.
- **First-Class Cross-Platform Portability (Windows, macOS, Linux):** Zero C/C++ toolchains or OpenSSL/GTK runtime bloat (`rustls` for TLS; native Metal, DirectX, and Vulkan GPU acceleration via `gpui`), native OS path/filesystem semantics (`CRLF` vs `LF`, case-sensitivity, Win32 long paths & file locks, APFS/Btrfs/XFS/ReFS reflinks), and support for cross-OS migrations (e.g., moving an instance from Windows to Linux/macOS).

---

## 2. Cargo Workspace & Crate Architecture

The repository is structured as a three-crate Cargo workspace using `resolver = "2"` and shared `[workspace.dependencies]`:

```text
UpgradeNH/
├── Cargo.toml                      # Workspace root (members = ["crates/*"])
├── prompt.md
├── DESIGN.md
├── rules/
│   └── gtnh_rules.toml             # Declarative file policies & config classification rules
└── crates/
    ├── upgradenh-core/             # Library crate: domain model, parsers, merge engine, executor
    │   ├── Cargo.toml
    │   └── src/
    │       ├── lib.rs
    │       ├── launcher/           # Prism Launcher, MultiMC, and raw .minecraft adapters
    │       │   ├── mod.rs
    │       │   ├── prism.rs        # instance.cfg + mmc-pack.json parser/patcher
    │       │   └── jvm.rs          # Java 8 vs Java 17-25 JVM arg & component validator
    │       ├── release/            # GTNH version detection & downloads.gtnewhorizons.com client
    │       │   ├── mod.rs
    │       │   ├── catalog.rs      # versions.json client & local cache
    │       │   └── range_zip.rs    # HTTP Range ZIP reader (extracts configs without full JAR download)
    │       ├── baseline/           # Baseline providers (Z_1, L_1, Z_2, L_2) & CI capture pipeline
    │       │   ├── mod.rs
    │       │   ├── index.rs        # Remote index.json client + local .upgradenh/ snapshot loader
    │       │   ├── pipeline.rs     # sync-plan, headless Xvfb first-launch capture, sanitizer, index builder
    │       │   └── default_configs.rs # GTNH Default-Configs (defaultoptions/defaultkeys/localconfig) model
    │       ├── parsers/            # Lossless / span-aware semantic configuration parsers
    │       │   ├── mod.rs
    │       │   ├── forge_cfg.rs    # Minecraft Forge 1.7.10 Configuration CST & surgical patcher
    │       │   ├── options_txt.rs  # Vanilla options.txt, optionsof.txt, defaultkeys.txt
    │       │   ├── ini_props.rs    # instance.cfg, NEI client.cfg, ranks.txt
    │       │   └── json_cfg.rs     # JourneyMap .config (JSON-with-comments) & mmc-pack.json
    │       ├── merge/              # 4-way semantic settings diff, heuristics, conflict engine
    │       │   ├── mod.rs
    │       │   ├── classifier.rs   # Rules & noise filtering (runtime state vs user preference)
    │       │   └── solver.rs       # Truth-table merge & confidence scoring
    │       ├── plan/               # Serializable UpgradePlan, ModDiff, ConflictResolution
    │       └── engine/             # Transactional executor (CoW reflinks, atomic writes, verifier)
    │
    ├── upgradenh-cli/              # Binary crate: fast scriptable & interactive terminal frontend
    │   ├── Cargo.toml
    │   └── src/
    │       ├── main.rs             # clap subcommands (plan, apply, upgrade, diff, snapshot, baseline, versions)
    │       ├── prompt.rs           # Interactive conflict resolution & summary tables
    │       └── progress.rs         # indicatif progress bars listening to CoreEvent stream
    │
    └── upgradenh-gui/              # Binary crate: modern GPU-accelerated desktop wizard & diff inspector
        ├── Cargo.toml
        └── src/
            ├── main.rs             # gpui Application bootstrap & gpui-component theme init
            ├── app.rs              # Root wizard Entity, state machine & background_executor bridge
            └── views/
                ├── select.rs       # Step 1: Source instance & target version/zip picker
                ├── overview.rs     # Step 2: Worlds, data folders, custom mods, JVM migration
                ├── settings.rs     # Step 3: Virtualized 3-way settings diff & conflict resolver
                └── execute.rs      # Step 4: Live execution log, verification & post-upgrade report
```

### Dependency Boundaries & Concurrency Model ("Sync Core + GPUI Native Async Shell")

```mermaid
flowchart TD
    GUI["upgradenh-gui\n(gpui, gpui-component, futures, rfd)"] --> CORE
    CLI["upgradenh-cli\n(clap, indicatif, console, dialoguer)"] --> CORE
    CORE["upgradenh-core\n(serde, toml, serde_json, zip, ureq + rustls/ring,\ndirectories, dunce, reflink-copy, sha2, winnow, thiserror)"]
    RULES["rules/gtnh_rules.toml\n(embedded via include_str! + user override)"] -.-> CORE
```

- **Why `upgradenh-core` and `upgradenh-cli` Are Synchronous (No `tokio`):**
  1. **No Dual-Reactor Conflict with GPUI:** `gpui` drives futures on its own OS-integrated executor (`ForegroundExecutor` + `BackgroundExecutor`) rather than `tokio`—calling Tokio-bound crates (`reqwest`, `tokio::fs`) directly inside GPUI tasks panics (`"there is no reactor running"`). Keeping `upgradenh-core` purely synchronous eliminates the need to boot and bridge a second async runtime inside the GUI app.
  2. **Workload Fit:** ~95% of `upgradenh-core` is filesystem I/O (`std::fs`, `zip`, `reflink-copy`) and CPU parsing/hashing (`winnow`, `sha2`), where OS file ops are blocking anyway (`tokio::fs` merely wraps `spawn_blocking`). Network calls (1–4 sequential `Keep-Alive` HTTP/1.1 requests for `versions.json`, `.bundle.zst`, or `Range` reads) are handled cleanly by synchronous **`ureq`** over `std::io::Read`, avoiding `reqwest::blocking`'s hidden `tokio` + `hyper` stack.
  3. **Zero Duplicate TLS Stack:** `gpui` only depends on a trait-only `http_client` interface and bundles no TLS crate of its own, so `upgradenh-core`'s `ureq` + `rustls` (`ring` provider + OS native root certs) is the single ~1.5 MB HTTP/TLS stack across both CLI and GUI binaries.
- **How `upgradenh-gui` Stays Responsive at 120 FPS:**
  - `upgradenh-core` exposes blocking entrypoints taking a `CancelToken` (`Arc<AtomicBool>`) and a lightweight `FnMut(CoreEvent)` progress callback.
  - **`upgradenh-gui`** uses GPUI's native `async/await` strictly as a thin UI coordination shell: CPU/disk bursts run on `cx.background_spawn(...)` (or a dedicated `std::thread` for multi-minute `.zip` downloads so GPUI's worker pool is never starved), streaming `CoreEvent` updates through a `futures::channel::mpsc::unbounded` channel to a foreground `cx.spawn(...)` task on the main thread that mutates `Entity` state and calls `cx.notify()`.
  - Storing the returned `gpui::Task<()>` on the view struct gives drop-based UI task cancellation paired with `CancelToken` to abort in-flight downloads or staging cleanly.

### Core Domain Pipeline & Rust API Sketch

```rust
// crates/upgradenh-core/src/plan/mod.rs

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpgradePlan {
    pub source: InstanceMetadata,       // Detected V1, launcher type, Java config
    pub target: TargetSource,           // Local V2 zip, existing V2 instance, or remote download
    pub baseline_quality: BaselineProvenance,
    pub version_warnings: Vec<UpgradeWarning>, // e.g., skipping major versions, Java 8 -> 21
    pub worlds: Vec<WorldMigrationSelection>,  // Per-save opt-in/out (+ coupled SP map/NEI data)
    pub data_actions: Vec<DataTransferAction>, // Global data: MP maps, schematics, resourcepacks, etc.
    pub custom_mods: Vec<CustomModAssessment>, // User-added JARs in V1/mods not in Z1/mods
    pub launcher_patch: LauncherConfigPatch,   // instance.cfg RAM, icon, sanitized JVM args
    pub setting_diffs: Vec<FileSettingPlan>,   // Per-file AST diffs & conflicts
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingChange {
    pub key_path: SettingKey,           // e.g., ForgeCfg { category: "world", type_tag: 'B', name: "chunk_loading" }
    pub old_baseline: Option<SettingValue>, // From L1 (if known) else Z1
    pub old_origin: BaselineOrigin,     // ShippedZip | FirstLaunchSnapshot | DefaultConfigsMod | Unknown
    pub user_value: SettingValue,       // From U1
    pub new_default: Option<SettingValue>,  // From L2 (if launched) else Z2
    pub category: SettingClass,         // UserPreference | GameplayTweak | RuntimeNoise | HardwareBound
    pub confidence: Confidence,         // Exact | High | Heuristic
    pub disposition: MergeDisposition,  // CarryUserValue | KeepNewDefault | Conflict(ResolutionChoice)
}
```

---

## 3. Lightweight Rust UI Library Selection

### Evaluation Criteria

An upgrade utility is run on Windows, macOS, and Linux and centers on inspecting structured configuration diffs. The GUI library should:
1. Deliver a **modern, high-contrast desktop aesthetic** with **crisp native OS typography** (critical for reading dense 3-way `.cfg` and keybind diffs comfortably).
2. Stay **lightweight at runtime**—fast cold startup, small standalone native binary (~10–15 MB, avoiding Electron/WebView/Qt bloat), and **~0% idle CPU**.
3. Provide **virtualized tables/lists, search/filtering, and expressive Flexbox layout** for Reviewing dozens of detected config tweaks across 300+ GTNH mods.
4. Support **Windows, macOS, and Linux** natively under a permissive license (`MIT` / `Apache-2.0`).

### Candidate Comparison

| Criterion | `gpui` (+ `gpui-component`) | `egui` + `eframe` (`glow`) | `iced` | `Slint` | `fltk-rs` |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Visual Style** | **Modern Pro-App** (Zed / `shadcn/ui`, hairline borders, Flexbox) | Utilitarian dev/debug tool (Dear ImGui heritage) | Clean custom MVU widgets | Polished declarative QML-like UI | Dated 90s native widgets |
| **Text Rendering** | **Native OS Shaping** (CoreText, DirectWrite, FreeType) | Custom grayscale glyph atlas (`epaint`) | `cosmic-text` | Custom / FemtoVG / Skia | Native OS text |
| **Graphics Backend** | **Metal** (macOS), **DirectX** (Win), **Vulkan** (Linux) | OpenGL 2.0+ (`glow`) | `wgpu` or CPU `tiny-skia` | OpenGL / Software | Native GDI / X11 / Cocoa |
| **Release Binary Size** | **~10–15 MB** | ~5–7 MB (`glow`, no `wgpu`) | ~14–22 MB (`wgpu`) | ~6–9 MB | ~2–4 MB |
| **Idle CPU Usage** | **~0%** (event-driven `cx.notify()`) | ~0% (reactive `Wait` loop) | ~0% | ~0% | ~0% |
| **Diff Table & Filter UX** | **Excellent** (`gpui-component` virtualized `Table` + `VirtualList`) | Very Good (`egui_extras::TableBuilder`) | Verbose (heavy MVU message boilerplate) | Good, requires `.slint` DSL bindings | Manual layout math |
| **License** | **Apache-2.0** | MIT / Apache-2.0 | MIT | GPLv3 / Royalty-free / Commercial | MIT (static link LGPL exception) |

### Decision: `gpui` + `gpui-component`

We select **`gpui`** (Zed's standalone GPU-accelerated UI framework) paired with **`gpui-component`** (`shadcn/ui`-inspired widget library providing virtualized tables, inputs, badges, tabs, and theme management):

```toml
# crates/upgradenh-gui/Cargo.toml
[dependencies]
upgradenh-core = { path = "../upgradenh-core" }
gpui = "0.2"           # Pinned minor version matching gpui-component release
gpui-component = "0.5" # Virtualized Table, Badge, Switch, Input, Theme, Root
rfd = "0.15"           # Fallback/filter-rich native file & zip dialogs (alongside cx.prompt_for_paths)

# Embed Windows application icon & Win32 DPI/long-path manifest without spawning a console window
[target.'cfg(target_os = "windows")'.build-dependencies]
winresource = "0.1"
```

On Windows release builds, `crates/upgradenh-gui/src/main.rs` sets `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` so launching `upgradenh-gui.exe` opens the native DirectX window directly without flashing a background `cmd.exe` console.

#### Why `gpui` + `gpui-component` Fits UpgradeNH Best
- **Modern Visual Polish & Readability:** `gpui-component` gives UpgradeNH a crisp, modern `shadcn/ui` / Zed aesthetic out of the box (semantic status pills for `Conflict` vs `User Tweak`, subtle surface elevation, dark/light theme parity), while OS-native font shaping (`CoreText` on macOS, `DirectWrite` on Windows) keeps small monospace config keys razor-sharp across both `1x` 1080p and HiDPI displays.
- **Tailwind-Style Flexbox (`Taffy`) + Virtualization:** Building responsive 4-step wizard layouts and a 1,000+ row virtualized 3-way Settings Diff Inspector (`Table` / `VirtualList`) uses expressive chained Flexbox primitives (`div().h_flex().gap_2().px_3()`) without immediate-mode layout hacks or massive Elm-style message enums.
- **Lightweight Runtime:** Despite rich styling, GPUI compiles to a single ~10–15 MB native executable with zero WebView/Electron memory overhead and **~0% idle CPU**, redrawing frames only on user input or when a background `upgradenh-core` task signals progress via `cx.notify()`.
- **Managing Upstream Velocity & Linux Deps:** To insulate against `gpui`'s fast upstream release cadence, `gpui` and `gpui-component` versions are pinned together in the workspace `Cargo.toml`. On Linux, standard X11/Wayland (`libxcb`, `libxkbcommon`) build headers and `libvulkan1` runtime loader are documented and preconfigured in CI packaging.

### GUI & CLI User Experience

#### GUI Wizard Flow (4 Screens)
1. **Source & Target Selection:** Auto-discovers Prism Launcher / MultiMC instance directories on Windows (`%APPDATA%\PrismLauncher\instances`), Linux (`~/.local/share/PrismLauncher/instances` & Flatpak path), and macOS (`~/Library/Application Support/PrismLauncher/instances`). Lists detected GTNH instances with version badges; lets user pick a target GTNH version (auto-downloadable from `versions.json`), a local `.zip`, or an already-created new instance.
2. **Migration Overview:** Individual **per-world save selection** (displaying `level.dat` world name, Survival/Creative mode, last-played timestamp, and size so creative test or abandoned worlds can be unchecked), checkboxes and size estimates for global/multiplayer JourneyMap data, VisualProspecting, TCNodeTracker, schematics, resourcepacks/shaderpacks, backups policy (`Reflink / Skip / Copy`), user-added mods audit (highlighting incompatibilities like OptiFine vs Angelica), and `instance.cfg` memory/JVM migration.
3. **Smart Settings Inspector:** Searchable, virtualized 3-column diff table (`Old Default` | `Your Setting` | `New GTNH Default`) grouped by mod/file with filter pills:
   - *Conflicts (Action Required)*
   - *Detected User Customizations (Auto-Applied)*
   - *Uncertain First-Launch Candidates (Review Recommended)*
   - *Updated GTNH Defaults (Kept from New Version)*
4. **Execute & Verify:** Progress bar, file counter, atomic rollback button on error, and final summary card ("New instance `GTNH 2.8.0` ready in Prism Launcher").

#### CLI Interface (`upgradenh-cli`)
```bash
# Inspect an instance and print detected user changes + conflicts
upgradenh plan --from ~/.local/share/PrismLauncher/instances/GTNH-2.7.4 \
               --to ./GT_New_Horizons_2.8.0_Java_17-25.zip \
               --export-plan plan.json

# Interactive upgrade (prompts on conflicts; optionally exclude test/old saves)
upgradenh upgrade --from "GTNH-2.7.4" --to-version 2.8.0 --name "GTNH-2.8.0" \
                  --exclude-save "Creative Test"

# Headless / reproducible apply from an edited plan file
upgradenh apply --plan plan.json

# Record a clean post-first-launch baseline snapshot for an instance
upgradenh snapshot ~/.local/share/PrismLauncher/instances/GTNH-2.8.0
```

---

## 4. Deep Dive: Smart Settings Update & the First-Launch Problem

### 4.1 Modeling the Lifecycle of GTNH Configuration State

To understand why naive diffing fails, consider the five distinct directory states involved in upgrading from version $V_1$ to $V_2$:

```mermaid
flowchart LR
    Z1["Z₁: Shipped V₁ ZIP\n(Static pack configs)"] -->|"First boot\n(Forge + Default-Configs)"| L1["L₁: Clean V₁ First-Launch\n(+ generated files & mod defaults)"]
    L1 -->|"Player customizes\n+ plays worlds"| U1["U₁: Active User V₁\n(L₁ + Δ_user + Δ_runtime)"]
    Z2["Z₂: Shipped V₂ ZIP\n(Updated pack configs)"] -->|"First boot\n(Step 1 of GTNH Guide)"| L2["L₂: Clean V₂ First-Launch\n(+ new mod defaults)"]
    U1 & L2 -->|"UpgradeNH\nSemantic Merge"| U2["U₂: Migrated V₂ Instance\n(L₂ + Δ_user)"]
```

Between $Z_1$ (what ships in the GTNH download `.zip`) and $L_1$ (what exists on disk the moment the main menu first renders, before the user touches anything), **four mutations occur automatically**:

1. **Unshipped file generation:** `options.txt`, `optionsof.txt`, `optionsshaders.txt`, `localconfig.cfg`, `journeymap/config/5.x/*.config`, `saves/NEI/client.cfg`, and several dynamic mod `.cfg` files do not exist in $Z_1$ at all—they are created from scratch during $V_1$'s first launch.
2. **Missing property emission inside shipped `.cfg` files:** A shipped file like `config/GregTech/GregTech.cfg` or `config/enderio/EnderIO.cfg` in $Z_1$ may omit properties added in a minor mod bump. When Forge's `Configuration` loads and saves during `preInit`, it injects those properties with hardcoded Java defaults and rewrites comments, category order, and whitespace.
3. **`GTNewHorizons/Default-Configs` execution:** On first launch (or whenever the sentinel file `config/modpack-update` is present), GTNH's `Default-Configs` mod reads `config/defaultoptions.txt`, `config/defaultoptionsof.txt`, and `config/defaultkeys.txt` to seed `options.txt`, writes `localconfig.cfg`, and deletes `config/modpack-update`.
4. **Environment & runtime noise ($\Delta_{\text{runtime}}$):** Window pixel dimensions, CPU thread counts, GPU capability flags, config schema version stamps (`S:configVersion=...`), and "last opened tab" states are written on boot and mutated continuously during gameplay.

#### The Subtle Failure Mode of Naive `U₁ vs Z₁` Diffing
Suppose mod `FooMod` v1.0 in GTNH $V_1$ has a Java-hardcoded default `B:fastChunkBake=false` that was **not** present in $Z_1$'s `foomod.cfg`.
- On $V_1$'s first launch, `FooMod` writes `B:fastChunkBake=false` into $L_1$ (and thus $U_1$). The user never touched it.
- In GTNH $V_2$, `FooMod` v2.0 fixes the feature and changes its default to `B:fastChunkBake=true`.
- A naive 3-way diff using $(Z_1, U_1, Z_2)$ sees `fastChunkBake = None` in $Z_1$ and `Some(false)` in $U_1$, **falsely concluding the user added `fastChunkBake=false`**, and overwrites $V_2$'s new `true` default with $V_1$'s obsolete `false` default!

---

### 4.2 Five Complementary Strategies Investigated

No single source of truth covers every case (offline use, custom/nightly packs, historical instances without local snapshots). `upgradenh-core` combines **five layered strategies**, ordered from highest precision to fallback heuristics:

#### Strategy 1: Semantic 3-Way Diff Against Official Release Archives ($Z_1, U_1, Z_2$) via HTTP Range ZIP Reads
- **Mechanism:** Identify $V_1$ from `mmc-pack.json`, `instance.cfg`, or config SHA-256 fingerprints matched against `https://downloads.gtnewhorizons.com/versions.json`. To avoid forcing the user to re-download a 450 MB $V_1$ archive just to diff 2 MB of config files, `range_zip.rs` issues an HTTP `Range: bytes=-65536` request to read the ZIP Central Directory at the tail of `Z_1` on `downloads.gtnewhorizons.com`, then fetches *only* byte ranges for `config/`, `serverutilities/`, `instance.cfg`, and `mmc-pack.json` (~1.5 MB total, cached locally in `~/.cache/upgradenh/zips/`).
- **Coverage:** Resolves **100% of properties explicitly present in $Z_1$** (~85–90% of `config/*.cfg` and `serverutilities.cfg`). If $U_1[k] == Z_1[k]$, the user provably did not change $k$, regardless of comment or formatting churn.
- **Limitation:** Blind to keys in $L_1 \setminus Z_1$ (first-launch-injected properties and `options.txt`).

#### Strategy 2: Post-First-Launch Baseline Snapshots ($L_1$ and $L_2$)
This directly eliminates the $L_1 \setminus Z_1$ blind spot through three tiers:
1. **Local Provenance Snapshot (`.upgradenh/baseline.json`) — Exact ($100\%$ precision):**
   Whenever `upgradenh` creates an instance (or the user runs `upgradenh snapshot`), it records normalized hashes/ASTs of all settings files right after clean first launch ($L$). On every subsequent upgrade ($V_2 \to V_3$), $L_2$ is already stored locally inside the source instance—capturing even machine-specific defaults!
2. **Curated GTNH First-Launch Baseline Repository (`upgradenh-baselines`) — Near-Exact for Historical Versions:**
   GTNH has a small, discrete set of official releases (e.g., `2.5.1`, `2.6.0`, `2.6.1`, `2.7.0`–`2.7.4`, `2.8.x`), published in `Java_8` and `Java_17-25` variants. A dedicated companion GitHub repository (**`upgradenh-baselines`**, backed by **Git LFS**) stores pre-captured `$Z_v + L_v$` baseline bundles generated by running `upgradenh baseline capture` under headless `Xvfb` + Mesa software OpenGL (detailed in [Section 4.5](#45-separate-baseline-repository-upgradenh-baselines--automated-sync-pipeline)). With $L_1$ known, $U_1[k] == L_1[k]$ immediately proves the setting was merely written on $V_1$'s first launch and **not** changed by the user!
3. **Observing $L_2$ Directly via the GTNH Guide's First-Launch Step:**
   Remember that Step 1 of the official GTNH Migration Guide *already instructs players* to install and launch the new instance once before migrating files!
   - If the user points `upgradenh` at a $V_2$ instance that has been launched once, `upgradenh` inspects **both** $Z_2$ (cached or from Prism's download cache / remote range-read) and $L_2$ (on disk).
   - If the user points `upgradenh` at a raw $V_2$ `.zip`, `upgradenh` creates the new Prism instance first and offers a **"Launch Once to Capture Clean Defaults (Recommended)"** button (or runs without $L_2$ using the precomputed $L_2$ index + $Z_2$).

#### Strategy 3: Exploiting GTNH's `Default-Configs` Metadata (`defaultoptions.txt`, `defaultkeys.txt`, `localconfig.cfg`)
GTNH already ships an internal default-seeding mechanism (`GTNewHorizons/Default-Configs`):
- Even though $Z_1$ lacks `options.txt`, $Z_1$ ships `config/defaultoptions.txt`, `config/defaultoptionsof.txt`, and `config/defaultkeys.txt`.
- `upgradenh` synthesizes the effective baseline `B1["options.txt"]` by layering right-hand overrides onto a base map:
  ```rust
  vanilla_1_7_10_defaults()
      .with_overrides(Z1["config/defaultoptions.txt"])
      .with_overrides(Z1["config/defaultkeys.txt"])
  ```
- **Keybind Smart Merge:**
  - If `key_foo` in $U_1$'s `options.txt` equals $Z_1$'s `defaultkeys.txt` (or $L_1$), the user never rebound `key_foo` $\implies$ adopt $Z_2$'s `defaultkeys.txt` (inheriting GTNH's newly resolved keybind mappings).
  - If `key_foo` in $U_1$ differs from $Z_1$'s `defaultkeys.txt`, the user intentionally rebound it $\implies$ preserve $U_1$'s keycode, **check for newly introduced key collisions** against new keys added in $Z_2$, and synchronize `localconfig.cfg` / `config/modpack-update` so `Default-Configs` does not revert the merged `options.txt` on next launch.

#### Strategy 4: The "Unchanged-Mod Invariant" & Static JAR Analysis
What if $L_1$ is unavailable (e.g., the user is upgrading from an unindexed nightly or self-modified $V_1$ build) and a key $k \notin Z_1$ appears in $U_1$?
- **The Unchanged-Mod Invariant (Zero-Cost Exact Proof):**
  Compare the SHA-256 (or Maven version metadata in `mcmod.info` / `META-INF`) of the owning mod JAR in $U_1/\texttt{mods/}$ against $Z_2/\texttt{mods/}$:
  - If `SomeMod.jar` is **byte-identical** between $V_1$ and $V_2$, and `Z_1[somemod.cfg] == Z_2[somemod.cfg]`, then the mod's first-launch output is invariant: $L_1[k] \equiv L_2[k]$!
  - Therefore, comparing $U_1[k]$ against $L_2[k]$ is mathematically equivalent to comparing $U_1[k]$ against $L_1[k]$—giving **exact user-change detection without needing $L_1$** for every mod that wasn't updated between $V_1$ and $V_2$!
- **Why We Reject General JVM Bytecode Symbolic Execution (and Where Lightweight Constant Scanning Helps):**
  We investigated scanning mod `.class` constant pools for `Configuration.get(category, key, defaultValue)` calls to reconstruct $L_1$ statically. While feasible for simple `@Config` annotations and literal constants, 1.7.10 mods frequently compute category names dynamically, wrap `Configuration` in helper abstractions (GregTech's `GT_Config`, EnderCore, DragonAPI), or compute defaults from `Runtime.availableProcessors()`. Thus, **CI-captured $L_v$ snapshots + the Unchanged-Mod Invariant** yield far higher accuracy with dramatically lower complexity than JVM bytecode interpretation.

#### Strategy 5: Domain Classification & Runtime-Noise Filtering (`gtnh_rules.toml`)
Even when $U_1[k] \neq L_1[k]$, **not every changed value is a user preference**. Mods mutate state properties during normal gameplay. `classifier.rs` applies declarative rules from `gtnh_rules.toml` to classify every `(file, category, key)` into one of four classes:

| Class | Examples | Merge Behavior |
| :--- | :--- | :--- |
| **`RuntimeNoise`** *(Never migrate)* | `*version*`, `configVersion`, `lastServer`, `overrideWidth`, `overrideHeight`, `seenChangelog`, cache hashes, world-gen internal counters | Always discard $U_1[k]$; keep $L_2/Z_2$. Hidden from default diff view. |
| **`HardwareBound`** *(Conditional)* | `angelica` / chunk-builder thread counts matching `num_cpus`, OpenGL vendor strings | Keep $L_2$ auto-detected value unless user pinned a non-default override. |
| **`UserPreference`** *(High-trust migrate)* | `options.txt` (keybinds, audio, FOV, GUI scale, render distance), `journeymap/config/*`, `saves/NEI/client.cfg`, `serverutilities.cfg` (`chunk_loading`, `chunk_claiming`, `backups`) | Auto-select `CarryUserValue` when $U_1 \neq B_1$ and no $V_2$ conflict. |
| **`GameplayTweak`** *(Visible migrate)* | `config/GregTech/*.cfg` (e.g., pollution), `Thaumcraft.cfg` (`wuss` mode), `bloodmoon.cfg`, `InfernalMobs.cfg`, `SpiceOfLife.cfg` | Highlighted prominently in review step; carried over if $Z_2 == Z_1$, flagged as `Conflict` if GTNH changed $Z_2 \neq Z_1$. |

---

### 4.3 Unified 4-Way Merge Truth Table

For each setting key $k$, define the effective old baseline $B_1[k]$ and effective new baseline $B_2[k]$ by resolution priority (first source containing $k$ wins):

- **`B1[k]`:** `L1[k]` (post-first-launch snapshot, if available) $\to$ `Z1[k]` (shipped `.zip` config) $\to$ `DefaultConfigs1[k]` (synthesized `options.txt` baseline).
- **`B2[k]`:** `L2[k]` (target post-first-launch snapshot, if available) $\to$ `Z2[k]` $\to$ `DefaultConfigs2[k]`.

After filtering out `RuntimeNoise`:

| Case | $B_1$ (Old Base) | $U_1$ (User Old) | $B_2$ (New Base) | Condition | Interpretation | Action & Confidence |
| :---: | :---: | :---: | :---: | :--- | :--- | :--- |
| **1** | $a$ | $a$ | $a$ | $U_1 = B_1 = B_2$ | Untouched, unchanged | **Keep $B_2$ ($a$)** — *Exact* |
| **2** | $a$ | $a$ | $b$ | $U_1 = B_1 \neq B_2$ | Untouched by user; GTNH updated default in $V_2$ | **Keep $B_2$ ($b$)** — *Exact* |
| **3** | $a$ | $u$ | $a$ | $U_1 \neq B_1, B_1 = B_2$ | User customized; GTNH default unchanged | **Carry $U_1$ ($u$)** — *Exact* |
| **4** | $a$ | $u$ | $u$ | $U_1 \neq B_1, U_1 = B_2$ | User's tweak is now the official GTNH $V_2$ default | **Keep $B_2$ ($u$)** — *Exact* |
| **5** | $a$ | $u$ | $b$ | $U_1 \neq B_1 \neq B_2 \neq U_1$ | **True Conflict:** User customized, *and* GTNH changed default | **Prompt Conflict ($a \to u$ vs $b$)** — *Exact* |
| **6** | $a$ | $u$ | $\varnothing$ | Key removed in $V_2$ | Mod or config key deprecated/removed in $V_2$ | **Drop key** (log info if `GameplayTweak`) |
| **7** | $\varnothing^*$ | $u$ | $u$ | $L_1$ unknown, $U_1 = L_2$ | Almost certainly a first-launch default unchanged in $V_2$ | **Keep $B_2$ ($u$)** — *High* |
| **8** | $\varnothing^*$ | $u$ | $b$ | $L_1$ unknown, same mod JAR hash | Unchanged-Mod Invariant proves $L_1 = L_2 = b \neq u$ | **Carry $U_1$ ($u$)** — *Exact* |
| **9** | $\varnothing^*$ | $u$ | $b$ | $L_1$ unknown, mod JAR updated | **Ambiguous First-Launch Candidate:** either user set $u$, or mod changed hardcoded default $u \to b$ | **Flag for Review** (default `Carry` for `UserPreference`, `KeepNew` for `GameplayTweak`) — *Heuristic* |

*\*Note: Cases 7–9 only occur when neither a local `.upgradenh/baseline.json` nor a precomputed $L_1$ baseline index entry exists for $V_1$. When $L_1$ is available, $B_1$ is populated for all first-launch keys and Cases 7–9 collapse cleanly into Cases 1–5!*

---

### 4.4 Format-Aware Lossless Parsers & Surgical Patching

Re-serializing configuration files from an abstract `HashMap` strips comments, alters indentation, reorders categories, and creates thousands of lines of noisy diffs. Instead, `upgradenh-core::parsers` implements **span-preserving Concrete Syntax Tree (CST) patchers** (analogous to `toml_edit`):

1. **Forge 1.7.10 `.cfg` Parser (`forge_cfg.rs`):**
   - Built with `winnow`, tracking exact byte spans (`Range<usize>`) in the target $B_2$ file for every category block (`general { ... }`, `"quoted.category" { ... }`, nested categories), scalar property (`B:name=true`, `I:"spaced name"=42`, `D:rate=1.5`, `S:msg=...`), and multi-line array (`S:list <\n  a\n  b\n>`).
   - **Surgical Patching & Line-Ending Preservation:** Parsers accept both `\r\n` (`CRLF`, common in Windows instances and GTNH `.zip` files) and `\n` (`LF`, Linux/macOS). When applying `CarryUserValue(u)` onto $B_2$'s file text, *only the value byte span* of that specific property in $B_2$ is spliced while matching the target file's native line-ending style. All of $V_2$'s new comments, new properties, and formatting remain byte-for-byte untouched.
   - **Array Semantics:** `gtnh_rules.toml` annotates known list keys as either `OrderedList` or `SetMerge` (e.g., user-added entries vs ordered priority lists).
2. **`options.txt` / `optionsof.txt` / `defaultkeys.txt` (`options_txt.rs`):**
   - `key:value` line parser preserving order; includes a **1.7.10 LWJGL2 vs LWJGL3 (`lwjgl3ify`) keycode translator**!
   - *Critical GTNH Detail:* Java 8 GTNH uses LWJGL 2 keycodes (e.g., `key_Inventory:18` for `E`), whereas Java 17–25 GTNH (`lwjgl3ify`) uses GLFW/LWJGL 3 keycodes (e.g., `key_Inventory:69` for `E`)! Blindly copying `options.txt` across a Java 8 $\to$ Java 17–25 migration scrambles or unbinds custom controls unless translated or handled by `lwjgl3ify`'s migration flag—`options_txt.rs` detects LWJGL2 vs LWJGL3 keycode ranges and translates custom user keybinds cleanly!
3. **JSON & Relaxed JSON (`json_cfg.rs`):**
   - JourneyMap `.config` files often include `//` header comments before a JSON object. `json_cfg.rs` preserves leading comment headers and merges JSON object trees semantically while ignoring JourneyMap's `configVersion` stamp so JourneyMap doesn't reset the file on boot.
4. **INI / Properties (`ini_props.rs`):**
   - Handles Prism/MultiMC `instance.cfg`, `saves/NEI/client.cfg`, and `serverutilities/server/ranks.txt` while preserving comments and key ordering.

---

### 4.5 Separate Baseline Repository (`upgradenh-baselines`) & Automated Sync Pipeline

Storing binary baseline archives and running scheduled headless Minecraft boots inside the main `UpgradeNH` code repository would pollute commit history with automated bot commits and bloat clones. Instead, we split **pipeline logic** from **data storage & scheduling** across two repositories:

- **`UpgradeNH` (this repository):** Owns **almost 100% of the pipeline logic** inside `upgradenh-core::baseline::pipeline` and exposes it via `upgradenh baseline {sync-plan, capture, update-index}` CLI subcommands. All version discovery, headless launch orchestration, log tailing, crash detection, config sanitization, bundle serialization, and index generation are written, unit-tested, and versioned in Rust here.
- **`upgradenh-baselines` (companion data repository):** Contains **only** the Git LFS-tracked `.bundle.zst` files, a plain-Git `index.json` catalog, and a thin GitHub Actions workflow (`sync-baselines.yml`) that downloads the prebuilt `upgradenh` CLI binary and delegates every step to it.

```mermaid
flowchart LR
    subgraph MainRepo["Repo 1: UpgradeNH (Code & Pipeline Logic)"]
        CORE_PIPE["upgradenh-core::baseline::pipeline\n+ upgradenh-cli (upgradenh baseline ...)"]
    end

    subgraph DataRepo["Repo 2: upgradenh-baselines (Git LFS + Thin Actions)"]
        GHA["sync-baselines.yml\n(cron / dispatch)"]
        IDX["index.json\n(Plain Git)"]
        LFS["baselines/{ver}/{variant}.bundle.zst\n(Git LFS + Release Asset Mirror)"]
    end

    GTNH["downloads.gtnewhorizons.com\nversions.json & MultiMC ZIPs"]

    CORE_PIPE -->|"Prebuilt CLI binary\n(+ repository_dispatch on schema bump)"| GHA
    GTNH -->|"Polled & downloaded during capture"| GHA
    GHA -->|"Commits LFS bundles\n& updates index.json"| IDX & LFS
    IDX & LFS -->|"On-demand fetch\n(cached locally)"| CLIENT["End-User UpgradeNH\n(CLI / GPUI App)"]
```

#### 1. `upgradenh-baselines` Repository Structure & Git LFS Layout

```text
upgradenh-baselines/
├── .gitattributes                      # *.bundle.zst filter=lfs diff=lfs merge=lfs -text
├── README.md
├── index.json                          # Plain Git (NOT LFS): fast ~15 KB catalog fetched by clients & CI
├── baselines/                          # Tracked via Git LFS
│   ├── 2.6.1/
│   │   ├── java8.bundle.zst
│   │   └── java17-25.bundle.zst
│   ├── 2.7.4/
│   │   ├── java8.bundle.zst
│   │   └── java17-25.bundle.zst
│   └── 2.8.0/
│       └── java17-25.bundle.zst
└── .github/
    └── workflows/
        └── sync-baselines.yml          # Thin 3-stage workflow invoking `upgradenh baseline ...`
```

- **Why Variant-Specific Bundles (`java8` vs `java17-25`)?** Java 8 and Java 17–25 distributions of the *same* GTNH version differ in coremods (`lwjgl3ify`), initial JVM patches, and `options.txt` keycode encodings (LWJGL 2 vs GLFW/LWJGL 3). Capturing each variant independently guarantees zero false-positive keybind diffs.
- **What Lives Inside `<variant>.bundle.zst` (~300–600 KB zstd-compressed):**
  1. `metadata.json`: GTNH version, Java variant, upstream `.zip` URL & SHA-256, `upgradenh` version, `schema_version`, capture timestamp.
  2. `shipped/` ($Z_v$): Raw and normalized AST snapshots of all shipped config files + `mods_sha256.json` (enabling the **Unchanged-Mod Invariant** and eliminating HTTP Range requests against `downloads.gtnewhorizons.com` whenever a version is indexed!).
  3. `first_launch/` ($L_v$): Normalized post-first-launch config files (`config/**`, `options.txt`, `localconfig.cfg`, `serverutilities/**`, `journeymap/config/**`, `saves/NEI/**`).
- **Git LFS Bandwidth Quota Protection:** GitHub enforces strict monthly bandwidth quotas on public Git LFS downloads (`media.githubusercontent.com`). While `.bundle.zst` files are committed to **Git LFS** (keeping the repo history clean, clonable in milliseconds with `GIT_LFS_SKIP_SMUDGE=1`, and auditable), the `publish` job also attaches each `.bundle.zst` to a rolling **GitHub Release** (`baselines-cdn`) in `upgradenh-baselines`. `index.json` records both the `lfs_oid` (`sha256`) and the GitHub Release asset `download_url` (which carries unlimited free CDN bandwidth), with automatic client fallback to raw LFS if needed.

#### 2. Pipeline Logic Inside `UpgradeNH` (`upgradenh-core::baseline::pipeline`)

All domain intelligence lives in `UpgradeNH` behind three deterministic subcommands:

1. **`upgradenh baseline sync-plan --index <index.json> [--max-jobs 6] [--target <ver>]`**
   - Queries `https://downloads.gtnewhorizons.com/versions.json` and resolves downloadable MultiMC/Prism client archives (`Java_8` and `Java_17-25`) for all supported releases ($\ge 2.5.0$, including Stable, RC, and Beta).
   - Diffs upstream releases against `index.json`: schedules a `(version, variant)` job if it is missing from `index.json`, if the upstream `.zip` hash changed, or if `entry.schema_version < BASELINE_SCHEMA_VERSION` (automatic backfill when `UpgradeNH`'s parser schema evolves).
   - Caps output at `--max-jobs` per run (oldest/highest-priority stable versions first) so initial backfills complete reliably within GitHub Actions limits, emitting `{ "include": [ ... ] }` for `fromJson()`.

2. **`upgradenh baseline capture --version <ver> --variant <variant> --zip-url <url> --out <path>`**
   - **Step A — Archive Snapshot ($Z_v$):** Streams and verifies the GTNH MultiMC/Prism `.zip`, records `mods_sha256.json` for every `.jar` in `minecraft/mods/`, and snapshots all pre-launch configuration files ($Z_v$).
   - **Step B — Headless Client Boot:** Launches the extracted MultiMC/Prism instance headlessly on Linux using portable `PrismLauncher --launch` (or direct `mmc-pack.json` + Forge/`lwjgl3ify` classpath execution) with the matching JDK (Temurin 8 for `java8`, Temurin 21 for `java17-25`) inside an isolated virtual framebuffer (`Xvfb :99 -screen 0 1280x720x24`) backed by Mesa `llvmpipe` software OpenGL (`LIBGL_ALWAYS_SOFTWARE=1`) and a dummy ALSA/PulseAudio sink.
   - **Step C — Log-Driven Readiness & Graceful Shutdown (No Fragile `sleep` Timers):**
     - Tails `logs/fml-client-latest.log` (and `logs/latest.log`) in real time while monitoring child PID liveness and `crash-reports/`.
     - Fails fast with full log diagnostics if any `crash-reports/crash-*.txt` appears, if FML logs a fatal exception, or if launch exceeds a hard timeout (e.g., 8 minutes)—guaranteeing half-initialized configs are never published.
     - Detects main-menu readiness once FML completes `FMLLoadCompleteEvent` (`Forge Mod Loader has successfully loaded`), audio/GL init finishes, `config/modpack-update` has been consumed by `Default-Configs`, and file mtimes under `config/` remain quiescent for 5 seconds.
     - Sends a clean X11 `WM_DELETE_WINDOW` close signal (falling back to `SIGTERM` only on timeout) so Minecraft runs `Minecraft.shutdown()` normally—flushing `options.txt` and `localconfig.cfg` cleanly to disk.
   - **Step D — Deterministic Sanitization & Bundle Packaging:**
     - Parses all captured files through `upgradenh-core::parsers` to verify syntactic validity.
     - Normalizes paths to `/`, strips runner-dependent noise (workspace paths like `/home/runner/...`, Mesa `llvmpipe` GPU strings, host `num_cpus` thread counts, timestamps, random client UUIDs), and packs `metadata.json` + `shipped/` + `first_launch/` into `<variant>.bundle.zst` with deterministic tar headers (`mtime = 0`, sorted entries, `zstd -19`).

3. **`upgradenh baseline update-index --baselines-dir ./baselines --index ./index.json --cdn-base <url>`**
   - Reads `metadata.json` (or LFS pointer OIDs + sidecar metadata when `GIT_LFS_SKIP_SMUDGE=1` is active!) to atomically merge new `(version, variant)` entries into `index.json`, sorted semantically by GTNH version.

#### 3. Thin GitHub Actions Workflow in `upgradenh-baselines`

Because all heavy logic sits in `upgradenh`, `.github/workflows/sync-baselines.yml` in the second repo stays ~60 lines of declarative YAML across three jobs:

- **Triggers & Automatic Release Detection:**
  - `schedule`: `cron: "15 */3 * * *"` (polls `downloads.gtnewhorizons.com/versions.json` every 3 hours; because third-party repos cannot receive push webhooks from GTNH's download server, frequent lightweight polling detects new Stable/RC/Beta drops automatically within ~3 hours).
  - **60-Day GitHub Cron Keepalive:** GitHub automatically disables `schedule` workflows if a repository has no activity for 60 days—and GTNH release cycles frequently span >60 days. To prevent silent cron suspension during quiet periods between major GTNH versions, `plan` re-enables/pings the workflow via the GitHub REST API (`PUT .../workflows/sync-baselines.yml/enable`) whenever the last commit is >45 days old.
  - `workflow_dispatch`: Manual trigger (with optional `target_version` / `force_resync`) for immediate 0-minute capture right after a release announcement.
  - `repository_dispatch` (`types: [upgradenh-release]`): Fired automatically by `UpgradeNH`'s release workflow whenever a new `upgradenh` binary is published, immediately backfilling any bundles if `BASELINE_SCHEMA_VERSION` changed.
- **Zero-Hour Client Fallback:** Even if a player upgrades *minutes* after a GTNH release drops (before the 3-hour poll finishes capturing $L_{\text{new}}$), `upgradenh` still has **exact $L_{\text{old}}$** from `upgradenh-baselines` (which is what actually solves the old-instance user-customization discovery problem!) and gets $Z_{\text{new}}$ directly from the user's downloaded `.zip` (or local $L_{\text{new}}$ once launched).
- **Job 1 — `plan` (Fast, ~10s, No LFS Download):**
  - Checks out `upgradenh-baselines` with `lfs: false` (fetches only `index.json`).
  - Downloads the latest prebuilt `upgradenh-x86_64-unknown-linux-gnu` binary from `UpgradeNH` Releases.
  - Runs `upgradenh baseline sync-plan --index index.json` $\to$ sets `matrix` output. If empty, downstream jobs are skipped.
- **Job 2 — `capture` (Parallel Matrix Fan-Out, `fail-fast: false`):**
  - Runs on `ubuntu-latest` per `(version, variant)` in `matrix`.
  - Installs `xvfb`, `libgl1-mesa-dri`, `wmctrl`, `git-lfs`, Portable PrismLauncher, and `actions/setup-java` (Temurin 8 or 21 per `matrix.java_major`).
  - Executes `upgradenh baseline capture ... --out out/${version}/${variant}.bundle.zst --meta-out out/${version}/${variant}.meta.json`.
  - Uploads `out/` via `actions/upload-artifact` (preventing parallel matrix runners from racing on Git pushes).
- **Job 3 — `publish` (Single-Writer Serialized Commit + LFS Push):**
  - Guarded by `concurrency: { group: baselines-publish, cancel-in-progress: false }`.
  - Checks out `upgradenh-baselines` with **`GIT_LFS_SKIP_SMUDGE=1`** so the runner **never wastes time or LFS quota downloading existing historical `.bundle.zst` blobs** just to commit new ones!
  - Downloads all artifacts from Job 2, copies `.bundle.zst` files into `baselines/<version>/<variant>.bundle.zst`, uploads them to the `baselines-cdn` GitHub Release via `gh release upload --clobber`, runs `upgradenh baseline update-index`, and executes `git add baselines index.json && git commit && git push` (pushing new objects to Git LFS and updated `index.json` to `main`).

---

## 5. Comprehensive GTNH Artifact Migration Policy

Beyond `config/`, `upgradenh` codifies every item from the GTNH Migration Guide plus real-world edge cases (resolving the instance game root dynamically across both `minecraft/` on Windows/MultiMC templates and `.minecraft/` on Linux/macOS instances):

| Path (relative to `.minecraft/`) | Content | UpgradeNH Policy |
| :--- | :--- | :--- |
| **`saves/<world>/`** | Single-player worlds | **Per-World Selective Migrate (CoW Reflink / Copy).** Enumerates each world folder (reading `level.dat` for `LevelName`, game mode, `LastPlayed`, and disk size) so users can deselect test or abandoned saves via GUI checkboxes or `--exclude-save` / `--only-save`. Never overwrites an existing target world without confirmation. |
| **`saves/NEI/`** | `global/` & `local/<world>/` bookmarks, panels, `client.cfg` | **Split & World-Filtered Policy:** Copy `global/` (`bookmarks.ini`, panels) verbatim; only copy `local/<world>/` (`world/<world>/`) subsets for **selected** worlds; run `client.cfg` through semantic 3-way INI merge. |
| **`journeymap/`** | `data/sp/<world>/`, `data/mp/` (maps & waypoints) + `config/` | **Split & World-Filtered Policy:** Only reflink/copy `data/sp/<world>/` for **selected** single-player saves (avoiding orphaned map caches for excluded worlds); copy `data/mp/` and `icon/` independently; run `journeymap/config/5.x/*.config` through JSON semantic merge (preserving $V_2$'s `configVersion`). |
| **`visualprospecting/`** | Underground ore vein & fluid scan caches | **World-Aware Migrate:** Copy `client/` & `server/` caches, filtering out world-scoped subdirectories corresponding to explicitly excluded single-player saves while preserving selected SP and all MP caches. |
| **`TCNodeTracker/`** | Scanned Thaumcraft aura node coordinates/aspects | **World-Aware Migrate:** Copy tracked node files, skipping entries scoped exclusively to deselected single-player worlds when identifiable. |
| **`schematics/`** | Saved Schematica builds | **Migrate verbatim.** |
| **`serverutilities/`** | `serverutilities.cfg`, `server/ranks.txt`, backups | **Smart Merge:** Run `serverutilities.cfg` (Forge `.cfg`) and `server/ranks.txt` through semantic 3-way merge so user's `chunk_claiming`, `chunk_loading`, `/home`, and backup cadence survive while picking up new $V_2$ SU options. |
| **`local/`** *(Legacy < 2.6.0)* | Legacy `FTBUtilities` configs/data | **Legacy Guard:** If upgrading from $\le 2.5.x$ to $\ge 2.6.0$, copy legacy data needed by `ServerUtilities`'s first-world-load auto-importer and surface a notice explaining SU chunkloading defaults. |
| **`BotaniaVars.dat`**, **`servers.dat`** | Lexica Botania state & multiplayer server list | **Migrate verbatim** (if present). |
| **`localconfig.cfg`** & **`config/modpack-update`** | `Default-Configs` state & update trigger | **Synchronized:** Reconciled with merged `options.txt` so `Default-Configs` neither errors nor overwrites merged keybinds on next boot. |
| **`resourcepacks/`**, **`shaderpacks/`** | Packs shipped by GTNH + user-added packs | **Set-Diff Migrate:** Only copy packs in $U_1 \setminus Z_1$ (user-added packs) so $Z_2$'s updated built-in GTNH resourcepacks are never downgraded by $V_1$'s older copies. |
| **`backups/`** | Historical world backup `.zip`s (often 10–50 GB) | **Configurable (`Skip` default when keeping $U_1$, `Reflink`, or `Copy`).** Defaults to `Skip` (or instant CoW reflink if supported) because $U_1$ remains intact on disk. |
| **`mods/`** | Pack JARs + optional user-added client mods | **Never copy wholesale.** Compute $U_1/\texttt{mods} \setminus Z_1/\texttt{mods}$ to detect user-added mods. Flag known incompatibilities (e.g., `OptiFine`, `FastCraft`, `BetterFPS` when target $Z_2$ uses `Angelica` / Java 17–25) and let user opt-in per compatible extra mod. |
| **`../instance.cfg`** *(Launcher root)* | Prism/MultiMC memory, Java path, JVM args, icon, notes | **Launcher Patch:** Carry user's `MinMemAlloc`/`MaxMemAlloc`, custom icon, and notes into $Z_2$'s `instance.cfg`, while **keeping $Z_2$'s `mmc-pack.json` and required Java 17–25 `--add-opens` JVM arguments** (stripping obsolete Java 8 GC flags that crash Java 17/21). |

---

## 6. Transactional Execution, CoW Performance & Verification

1. **Staging & Atomic Cutover:**
   - The new instance is built inside `<instances_dir>/.upgradenh-staging-<uuid>/`.
   - If the user cancels or an I/O error occurs mid-copy, the staging directory is cleaned up automatically; neither the old instance ($U_1$) nor Prism Launcher's instance list is left in a half-migrated state.
   - Once complete and verified, the staging directory is atomically renamed (`fs::rename`) to `<instances_dir>/<NewInstanceName>/`.
2. **Copy-on-Write (Reflink) Acceleration:**
   - Using `reflink-copy::reflink_or_copy`, multi-gigabyte directories (`saves/`, `journeymap/data/`, `visualprospecting/`, optional `backups/`) use filesystem-level CoW clones (`FICLONE` on Linux Btrfs/XFS, `clonefile` on macOS APFS, ReFS on Windows) whenever source and target sit on the same volume.
   - A 25 GB GTNH world migrates in **under 1 second** with **zero duplicate disk consumption**, while remaining completely isolated from the old instance when Minecraft writes to region files.
3. **Post-Upgrade Provenance & Future-Proofing:**
   - Writes `.upgradenh/receipt.json` (audit log of the `UpgradePlan` and applied resolutions) and `.upgradenh/baseline.json` (the $B_2$ baseline snapshot) inside the new instance.
   - When the user eventually upgrades from $V_2 \to V_3$, `upgradenh` detects `.upgradenh/baseline.json` immediately and achieves **100% exact zero-heuristic diffing** across every config file in the pack.
4. **Verification Checks:**
   - Confirms `mmc-pack.json` component integrity, validates that all patched `.cfg` / `.json` files re-parse cleanly without syntax errors, and checks that Java 17–25 instances do not contain Java 8-only JVM flags or conflicting legacy coremods.

---

## 7. Cross-Platform Architecture (Windows, macOS & Linux)

Supporting **Windows (`x86_64` / `aarch64`)**, **macOS (Apple Silicon `aarch64` & Intel `x86_64`)**, and **Linux (`x86_64` / `aarch64`)**—including **cross-OS migrations** where a player imports a Windows backup onto Linux/Steam Deck or macOS—requires handling platform differences explicitly across five layers:

### 7.1 Launcher, Instance & Cache Path Discovery

`upgradenh-core::launcher` uses `directories::ProjectDirs` for its own cache/config storage and probes standard + custom launcher roots per OS:

| Platform | Default Launcher Instance Locations Probed | UpgradeNH Cache Location |
| :--- | :--- | :--- |
| **Windows** | `%APPDATA%\PrismLauncher\instances`<br>`%USERPROFILE%\scoop\persist\prismlauncher\instances`<br>`%APPDATA%\MultiMC\instances`<br>Portable: `prismlauncher.cfg` / `multimc.cfg` (`InstanceDir=...`) next to executable | `%LOCALAPPDATA%\UpgradeNH\cache` |
| **macOS** | `~/Library/Application Support/PrismLauncher/instances`<br>`~/Library/Application Support/MultiMC/instances` | `~/Library/Caches/org.upgradenh.UpgradeNH` |
| **Linux** | `$XDG_DATA_HOME/PrismLauncher/instances` (`~/.local/share/PrismLauncher/instances`)<br>`~/.var/app/org.prismlauncher.PrismLauncher/data/PrismLauncher/instances` *(Flatpak)*<br>`~/.local/share/multimc/instances` | `$XDG_CACHE_HOME/upgradenh` (`~/.cache/upgradenh`) |

- **Custom `InstanceDir` Resolution:** Before falling back to default `instances/` folders, `upgradenh-core` parses `prismlauncher.cfg` / `multimc.cfg` to honor custom drives or mount points (e.g., `D:\Games\Prism\instances` on Windows or `/mnt/nvme/Prism` on Linux).
- **`.minecraft/` vs `minecraft/` Game Subfolder:** Prism Launcher and MultiMC use `minecraft/` (no leading dot) on Windows and inside GTNH release `.zip` archives, while some Linux/macOS setups use `.minecraft/`. `upgradenh-core` resolves whichever directory exists in $U_1$ and preserves $Z_2$'s expected subfolder name (`minecraft/` as declared in `instance.cfg` / template).

### 7.2 Filesystem & OS Semantics

1. **Case-Sensitivity Normalization (NTFS / APFS vs Linux ext4 / Btrfs / XFS):**
   - Windows NTFS and default macOS APFS are case-insensitive (case-preserving), whereas Linux filesystems are strictly case-sensitive.
   - Mod config folders occasionally shift casing across versions (e.g., `config/enderio` vs `config/EnderIO`, `TCNodeTracker` vs `tcnodetracker`).
   - All internal baseline lookups and `gtnh_rules.toml` matchers normalize path separators (`\` $\to$ `/`) and match paths case-insensitively when pairing $U_1 \leftrightarrow B_2$, while **always writing to the exact canonical casing shipped in $Z_2$** so Linux instances never end up with duplicate sibling folders (`EnderIO/` and `enderio/`).
2. **Windows Long Paths (`MAX_PATH`), File Locking & Same-Volume Staging:**
   - Nested JourneyMap multiplayer/dimension directories inside deep user profiles easily exceed Windows' legacy 260-character `MAX_PATH`. `upgradenh-core` embeds a `longPathAware` Win32 application manifest, normalizes paths via `dunce`, and falls back to `\\?\` extended-length prefixes when required.
   - Unlike Unix, Windows prevents renaming or overwriting files held open by `javaw.exe` or Prism Launcher. A pre-flight check detects active instance locks (`instance.lock` / exclusive file handle probe) and prompts the user cleanly before staging begins.
   - Staging directories (`.upgradenh-staging-<uuid>`) are always created *inside the target `instances/` parent directory* rather than OS temp (`/tmp` or `%TEMP%`), guaranteeing that `fs::rename` never fails across Windows drive letters (`C:` $\to$ `D:`) or Unix mount points (`EXDEV`).
3. **Per-OS Copy-on-Write (Reflink) Support:**
   - **macOS (APFS):** `clonefile(2)` succeeds natively on all modern Macs—instant zero-space world copies by default.
   - **Linux:** `ioctl(FICLONE)` succeeds on Btrfs, XFS (`reflink=1`), and bcachefs; falls back gracefully to buffered copy on ext4.
   - **Windows:** `FSCTL_DUPLICATE_EXTENTS_TO_FILE` succeeds on ReFS / Windows Dev Drives; falls back to native `CopyFileExW` on NTFS.

### 7.3 Cross-Platform Java & `instance.cfg` Portability

- **Host-Aware `JavaPath` Validation:** If `instance.cfg` specifies `OverrideJavaLocation=true` with an OS-specific binary path (e.g., `C:/Program Files/Eclipse Adoptium/jdk-8.../bin/javaw.exe`, `/Library/Java/JavaVirtualMachines/...`, or `/usr/lib/jvm/...`), `jvm.rs` checks:
  1. Does `JavaPath` exist and execute on the *current* host OS? (Critical when migrating an instance from Windows to Linux/macOS.)
  2. Does its Java major version (inspected via the JDK's `release` file or `java -version`) satisfy the target GTNH archive (`1.8` vs `17–25`)?
  - If either check fails, `upgradenh` resets `OverrideJavaLocation=false` (allowing Prism Launcher's built-in Java auto-detector on the host OS to select a valid JDK 21/25) and surfaces a clear notice in the Migration Overview.
- **macOS & HiDPI / Display Considerations:** Preserves macOS/Prism LWJGL3 threading compatibility (never injecting incompatible manual `-XstartOnFirstThread` flags into `JvmArgs` that Prism already manages) and leverages `gpui`'s native platform backends (Metal + CoreText on macOS Retina `2x`, DirectX + DirectWrite on Windows fractional DPI, and Vulkan + Wayland/X11 fractional scaling on Linux).

### 7.4 Cross-Platform Build Matrix, Graphics Backends & Distribution

- **Lean HTTP/TLS Without OpenSSL or `aws-lc-rs` Bloat:** `upgradenh-core` uses synchronous **`ureq` (`3.x`)** configured with `rustls` (**`ring`** crypto provider instead of default `aws-lc-rs`) and **`platform-verifier` / native OS root certs** (instead of `webpki-roots`). This cuts ~2.5–3 MB of binary overhead compared to `reqwest` + `aws-lc-rs`, avoids `aws-lc-sys`'s CMake/NASM build requirement on Windows and OpenSSL ABI issues on Linux, and brings zero `tokio`/`hyper` dependencies. On Linux CI/dev hosts, only standard display/Vulkan headers (`libxcb`, `libxkbcommon-dev`, `libvulkan1`) are required to link `gpui`.
- **Native File Dialogs:** Uses `gpui`'s built-in `cx.prompt_for_paths()` (backed by `NSOpenPanel` on macOS, `IFileDialog` on Windows, and XDG Desktop Portal on Linux), supplemented by `rfd` (`xdg-portal` on Linux, zero GTK requirement) when filtering `.zip` archives.
- **CI Build & Packaging Matrix:**
  - **Windows (`x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`):** Standalone `upgradenh.exe` (CLI) + `upgradenh-gui.exe` `.zip` and optional `.msi` installer.
  - **macOS (`aarch64-apple-darwin`, `x86_64-apple-darwin`):** Universal `.app` bundle (`UpgradeNH.app` inside `.dmg`) + standalone `upgradenh` CLI binary for Homebrew.
  - **Linux (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`):** Portable `.tar.gz` binaries + `.desktop` integration / AppImage.
- **OS-Neutral Precomputed Baselines ($L_v$):** Although the `upgradenh-baselines` pipeline captures $L_v$ first-launch bundles in Linux CI (`Xvfb` + `upgradenh baseline capture`), the sanitizer normalizes path separators to `/`, strips host-specific paths/GPU strings, and stores parsed semantic AST dictionaries—making every Git LFS `.bundle.zst` 100% portable across Windows, macOS, and Linux clients.

---

## 8. Phased Implementation Roadmap

1. **Phase 1 — Cross-Platform Workspace & Format Parsers (`upgradenh-core`):**
   - Initialize Cargo workspace (`upgradenh-core`, `upgradenh-cli`, `upgradenh-gui`) with GitHub Actions CI compiling & running tests across **Ubuntu, Windows, and macOS** from day one.
   - Implement `CRLF`/`LF`-preserving lossless `forge_cfg`, `options_txt` (including LWJGL2 $\to$ LWJGL3 keycode mapping), `ini_props`, and `json_cfg` parsers with round-trip property tests against real GTNH 2.6 / 2.7 / 2.8 config suites.
2. **Phase 2 — Baseline Resolution & Merge Engine (`upgradenh-core`):**
   - Implement Windows/macOS/Linux (including Flatpak & custom `InstanceDir`) Prism/MultiMC discovery, `minecraft/` vs `.minecraft/` resolution, case-insensitive path matching, `versions.json` + `ureq` (`rustls`/`ring`) HTTP Range ZIP extractor, `Default-Configs` synthesizer, Unchanged-Mod Invariant check, and 4-way merge solver producing `UpgradePlan`.
3. **Phase 3 — Transactional Executor & CLI (`upgradenh-core` + `upgradenh-cli`):**
   - Build same-volume staging executor with `reflink-copy` (APFS / Btrfs / XFS / ReFS + NTFS/ext4 fallback), Win32 lock & long-path guards, cross-OS `JavaPath` & Java 8 $\to$ 17–25 `instance.cfg` sanitizer, `.upgradenh/baseline.json` snapshot recorder, and `clap` CLI.
4. **Phase 4 — Cross-Platform GPUI Desktop App (`upgradenh-gui`):**
   - Build the 4-step `gpui` + `gpui-component` wizard and virtualized 3-way Settings Diff Inspector table; configure Windows DirectX GUI subsystem/manifest, macOS Metal `.app` bundle packaging, and Linux Vulkan + X11/Wayland builds.
5. **Phase 5 — `upgradenh baseline` Pipeline & Companion `upgradenh-baselines` Git LFS Repo:**
   - Implement `upgradenh-core::baseline::pipeline` (`sync-plan`, headless `Xvfb` `capture` with FML log watcher & sanitizer, `update-index`) in this repo, and stand up the separate `upgradenh-baselines` Git LFS repository with its thin 3-stage `sync-baselines.yml` workflow (`plan` $\to$ parallel `capture` $\to$ `GIT_LFS_SKIP_SMUDGE=1` `publish` + Release CDN mirror).
