use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc;
use gpui::prelude::*;
use gpui::{
    Context, Div, ElementId, FocusHandle, FontWeight, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement, PathPromptOptions, Pixels, Render, Rgba,
    ScrollHandle, SharedString, Size, Stateful, StatefulInteractiveElement, Styled, Task, Window,
    div, point, px, relative,
};
use upgradenh_core::parsers::options_txt;
use upgradenh_core::release::{self, GtnhReleaseEntry};
use upgradenh_core::{
    BackupsPolicy, BaselineCheckResult, CancelToken, CleanupItem, CleanupItemKind, CoreEvent,
    DataActionKind, InstanceMetadata, JavaVariant, MergeDisposition, PlanOptions,
    PreparedBaselineInstance, PrismCaptureStatus, TargetSource, UpgradePlan, UpgradeReceipt,
    baseline, engine, launcher,
};

use crate::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WizardStep {
    SelectSourceAndTarget,
    BaselineCapture,
    MigrationOverview,
    SmartSettings,
    ExecuteAndVerify,
    Cleanup,
}

impl WizardStep {
    fn index(self) -> usize {
        match self {
            Self::SelectSourceAndTarget => 0,
            Self::BaselineCapture => 1,
            Self::MigrationOverview => 2,
            Self::SmartSettings => 3,
            Self::ExecuteAndVerify => 4,
            Self::Cleanup => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetTab {
    OnlineRelease,
    LocalZip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffFilter {
    All,
    KeybindingsOnly,
    ConflictsOnly,
    UserTweaks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveScrollbar {
    SourceInstances,
    OnlineReleases,
    WorldsList,
    DataList,
    SmartSettings,
    CleanupList,
    CacheModalList,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CleanupScope {
    WizardStep,
    Modal,
}

pub struct UpgradeWizardApp {
    theme: Palette,
    step: WizardStep,
    discovered: Vec<InstanceMetadata>,
    selected_source: Option<PathBuf>,

    target_tab: TargetTab,
    online_java_variant: JavaVariant,
    show_prereleases: bool,
    selected_target: Option<TargetSource>,
    upstream_releases: Vec<GtnhReleaseEntry>,
    loading_releases: bool,
    source_instances_scroll_handle: ScrollHandle,
    releases_scroll_handle: ScrollHandle,
    worlds_scroll_handle: ScrollHandle,
    data_scroll_handle: ScrollHandle,
    settings_scroll_handle: ScrollHandle,
    cleanup_scroll_handle: ScrollHandle,
    cache_modal_scroll_handle: ScrollHandle,
    dragging_scrollbar: Option<ActiveScrollbar>,
    last_viewport_size: Option<Size<Pixels>>,
    scroll_layout_dirty: bool,

    plan: Option<UpgradePlan>,
    name_input_focus: FocusHandle,
    diff_filter: DiffFilter,
    planning_in_progress: bool,

    baseline_check: Option<BaselineCheckResult>,
    prepared_baseline: Option<PreparedBaselineInstance>,
    baseline_capture_status: PrismCaptureStatus,
    delete_temp_baseline_instance: bool,

    busy_status: Option<String>,
    progress_ratio: Option<(u64, u64)>,
    progress_detail: Option<String>,
    exec_stage_idx: usize,
    spinner_tick: usize,
    busy_started_at: Option<Instant>,
    error_banner: Option<String>,
    receipt: Option<UpgradeReceipt>,
    cleanup_items: Vec<CleanupItem>,
    cache_bytes: Option<u64>,
    cache_modal_open: bool,
    cache_modal_items: Vec<CleanupItem>,
    cache_modal_error: Option<String>,
    cache_modal_status: Option<String>,

    cancel_token: Option<CancelToken>,
    active_task: Option<Task<()>>,
    releases_task: Option<Task<()>>,
    cache_scan_task: Option<Task<()>>,
    heartbeat_task: Option<Task<()>>,
    baseline_poll_task: Option<Task<()>>,
}

impl UpgradeWizardApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let discovered = launcher::discover_instances();
        let selected_source = discovered.first().map(|i| i.root_dir.clone());
        let mut app = Self {
            theme: Palette::dark(),
            step: WizardStep::SelectSourceAndTarget,
            discovered,
            selected_source,
            target_tab: TargetTab::OnlineRelease,
            online_java_variant: JavaVariant::Java17To25,
            show_prereleases: false,
            selected_target: None,
            upstream_releases: Vec::new(),
            loading_releases: false,
            source_instances_scroll_handle: ScrollHandle::new(),
            releases_scroll_handle: ScrollHandle::new(),
            worlds_scroll_handle: ScrollHandle::new(),
            data_scroll_handle: ScrollHandle::new(),
            settings_scroll_handle: ScrollHandle::new(),
            cleanup_scroll_handle: ScrollHandle::new(),
            cache_modal_scroll_handle: ScrollHandle::new(),
            dragging_scrollbar: None,
            last_viewport_size: None,
            scroll_layout_dirty: true,
            plan: None,
            name_input_focus: cx.focus_handle(),
            diff_filter: DiffFilter::All,
            planning_in_progress: false,
            baseline_check: None,
            prepared_baseline: None,
            baseline_capture_status: PrismCaptureStatus::WaitingForLaunch,
            delete_temp_baseline_instance: true,
            busy_status: None,
            progress_ratio: None,
            progress_detail: None,
            exec_stage_idx: 0,
            spinner_tick: 0,
            busy_started_at: None,
            error_banner: None,
            receipt: None,
            cleanup_items: Vec::new(),
            cache_bytes: None,
            cache_modal_open: false,
            cache_modal_items: Vec::new(),
            cache_modal_error: None,
            cache_modal_status: None,
            cancel_token: None,
            active_task: None,
            releases_task: None,
            cache_scan_task: None,
            heartbeat_task: None,
            baseline_poll_task: None,
        };
        app.fetch_online_versions(cx);
        app.refresh_cache_usage(cx);
        app
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.theme = if self.theme.is_dark {
            Palette::light()
        } else {
            Palette::dark()
        };
        cx.notify();
    }

    fn source_meta(&self) -> Option<&InstanceMetadata> {
        let src = self.selected_source.as_deref()?;
        self.discovered.iter().find(|i| i.root_dir == src)
    }

    fn select_online_version(&mut self, version: String, variant: JavaVariant) {
        let (j8_url, j17_url) = release::default_mmc_zip_urls(&version);
        let download_url = match variant {
            JavaVariant::Java8 => j8_url,
            _ => j17_url,
        };
        self.online_java_variant = variant;
        self.selected_target = Some(TargetSource::RemoteRelease {
            gtnh_version: version,
            java_variant: variant,
            download_url,
        });
    }

    fn set_online_java_variant(&mut self, variant: JavaVariant, cx: &mut Context<Self>) {
        self.online_java_variant = variant;
        if let Some(TargetSource::RemoteRelease { gtnh_version, .. }) = &self.selected_target {
            let ver = gtnh_version.clone();
            self.select_online_version(ver, variant);
        }
        cx.notify();
    }

    fn browse_source_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select Source GTNH Instance Folder".into()),
        });
        self.active_task = Some(cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(folder) = paths.pop()
            {
                let _ = this.update(cx, |app, cx| {
                    app.selected_source = Some(folder);
                    app.error_banner = None;
                    app.refresh_cache_usage(cx);
                    cx.notify();
                });
            }
        }));
    }

    fn browse_target_zip(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select Target GTNH MultiMC/Prism .zip".into()),
        });
        self.active_task = Some(cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(path) = paths.pop()
            {
                let inspected = cx
                    .background_spawn(async move {
                        let (_, ver, variant) = release::snapshot_local_zip(&path, false).ok()?;
                        Some(TargetSource::LocalArchive {
                            zip_path: path,
                            gtnh_version: ver,
                            java_variant: variant,
                        })
                    })
                    .await;
                let _ = this.update(cx, |app, cx| {
                    if let Some(target) = inspected {
                        app.target_tab = TargetTab::LocalZip;
                        app.selected_target = Some(target);
                        app.error_banner = None;
                    } else {
                        app.error_banner =
                            Some("Selected file is not a valid GTNH .zip archive.".into());
                    }
                    cx.notify();
                });
            }
        }));
    }

    fn fetch_online_versions(&mut self, cx: &mut Context<Self>) {
        if self.loading_releases {
            return;
        }
        self.loading_releases = true;
        self.error_banner = None;
        cx.notify();

        let job = cx.background_spawn(async move { release::fetch_gtnh_versions_catalog() });
        self.releases_task = Some(cx.spawn(async move |this, cx| {
            let res = job.await;
            let _ = this.update(cx, |app, cx| {
                app.loading_releases = false;
                match res {
                    Ok(list) => {
                        let filtered: Vec<GtnhReleaseEntry> = list
                            .into_iter()
                            .filter(|r| !r.version.to_ascii_lowercase().contains("april"))
                            .collect();
                        // Auto-select latest stable release if no target chosen yet
                        if app.selected_target.is_none()
                            && let Some(latest_stable) = filtered
                                .iter()
                                .find(|r| r.channel.to_ascii_lowercase().contains("stable"))
                                .or_else(|| filtered.first())
                        {
                            let ver = latest_stable.version.clone();
                            let variant = app.online_java_variant;
                            app.select_online_version(ver, variant);
                        }
                        app.upstream_releases = filtered;
                        app.scroll_layout_dirty = true;
                    }
                    Err(e) => {
                        app.error_banner = Some(format!("Could not load online GTNH catalog: {e}"))
                    }
                }
                cx.notify();
            });
        }));
    }

    fn start_planning(&mut self, cx: &mut Context<Self>) {
        if self.planning_in_progress {
            return;
        }
        let Some(src) = self.selected_source.clone() else {
            self.error_banner = Some("Select a source GTNH instance first.".into());
            cx.notify();
            return;
        };
        let Some(target) = self.selected_target.clone() else {
            self.error_banner =
                Some("Select a target GTNH release, .zip archive, or folder.".into());
            cx.notify();
            return;
        };

        self.error_banner = None;
        match engine::check_required_baselines(&src, &target, &PlanOptions::default()) {
            Ok(check) => {
                let has_missing = !check.missing.is_empty();
                self.baseline_check = Some(check);
                self.prepared_baseline = None;
                self.baseline_capture_status = PrismCaptureStatus::WaitingForLaunch;
                self.baseline_poll_task = None;
                self.set_step(WizardStep::BaselineCapture);
                if has_missing {
                    self.try_fetch_remote_baselines(src, target, cx);
                }
                cx.notify();
            }
            Err(e) => {
                self.error_banner = Some(format!("{e:#}"));
                cx.notify();
            }
        }
    }

    fn try_fetch_remote_baselines(
        &mut self,
        src: PathBuf,
        target: TargetSource,
        cx: &mut Context<Self>,
    ) {
        let Some(check) = self.baseline_check.clone() else {
            return;
        };
        let missing_list = check.missing;
        if missing_list.is_empty() || self.busy_status.is_some() {
            return;
        }

        let cancel = CancelToken::new();
        self.cancel_token = Some(cancel.clone());
        self.busy_started_at = Some(Instant::now());
        self.busy_status = Some("Checking upgradenh-baselines for precomputed baselines...".into());
        self.progress_ratio = None;
        self.progress_detail = None;
        self.ensure_heartbeat(cx);

        let (tx, mut rx) = mpsc::unbounded::<CoreEvent>();
        let (done_tx, mut done_rx) = mpsc::unbounded();
        std::thread::spawn(move || {
            let mut fetched_any = false;
            if let Ok(index) = baseline::fetch_remote_baseline_index(None) {
                for item in &missing_list {
                    let mut forward = |ev: CoreEvent| {
                        let _ = tx.unbounded_send(ev);
                    };
                    if let Ok(Some(_)) = baseline::fetch_from_index(
                        &index,
                        &item.gtnh_version,
                        item.java_variant,
                        &cancel,
                        &mut forward,
                    ) {
                        fetched_any = true;
                    }
                }
            }
            drop(tx);
            let refreshed = if fetched_any {
                engine::check_required_baselines(&src, &target, &PlanOptions::default()).ok()
            } else {
                None
            };
            let _ = done_tx.unbounded_send(refreshed);
        });

        self.active_task = Some(cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.next().await {
                let _ = this.update(cx, |app, cx| {
                    match ev {
                        CoreEvent::Phase { title } => {
                            app.busy_status = Some(title);
                            app.progress_ratio = None;
                            app.progress_detail = None;
                        }
                        CoreEvent::Progress {
                            current,
                            total,
                            item,
                        } => {
                            app.progress_ratio = Some((current, total));
                            app.progress_detail = Some(item);
                        }
                        _ => {}
                    }
                    cx.notify();
                });
            }
            if let Some(refreshed_opt) = done_rx.next().await {
                let _ = this.update(cx, |app, cx| {
                    app.busy_status = None;
                    app.busy_started_at = None;
                    app.progress_ratio = None;
                    app.progress_detail = None;
                    app.cancel_token = None;
                    if let Some(refreshed) = refreshed_opt {
                        app.baseline_check = Some(refreshed);
                        app.refresh_cache_usage(cx);
                    }
                    cx.notify();
                });
            }
        }));
    }

    fn continue_from_baselines(&mut self, cx: &mut Context<Self>) {
        if self.planning_in_progress {
            return;
        }
        let Some(src) = self.selected_source.clone() else {
            self.error_banner = Some("Select a source GTNH instance first.".into());
            cx.notify();
            return;
        };
        let Some(target) = self.selected_target.clone() else {
            self.error_banner =
                Some("Select a target GTNH release, .zip archive, or folder.".into());
            cx.notify();
            return;
        };
        self.run_build_plan_now(src, target, cx);
    }

    fn run_build_plan_now(&mut self, src: PathBuf, target: TargetSource, cx: &mut Context<Self>) {
        self.planning_in_progress = true;
        self.busy_started_at = Some(Instant::now());
        self.busy_status = Some("Analyzing instance and building upgrade plan...".into());
        self.progress_ratio = None;
        self.progress_detail = None;
        self.error_banner = None;
        self.ensure_heartbeat(cx);
        cx.notify();

        let (tx, mut rx) = mpsc::unbounded::<CoreEvent>();
        let (done_tx, mut done_rx) = mpsc::unbounded();
        std::thread::spawn(move || {
            let res = engine::build_upgrade_plan(&src, target, &PlanOptions::default(), |ev| {
                let _ = tx.unbounded_send(ev);
            });
            let _ = done_tx.unbounded_send(res);
        });

        self.active_task = Some(cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.next().await {
                if let CoreEvent::Phase { title } = ev {
                    let _ = this.update(cx, |app, cx| {
                        app.busy_status = Some(title);
                        cx.notify();
                    });
                }
            }
            if let Some(outcome) = done_rx.next().await {
                let _ = this.update(cx, |app, cx| {
                    app.planning_in_progress = false;
                    app.busy_status = None;
                    app.busy_started_at = None;
                    match outcome {
                        Ok(plan) => {
                            app.plan = Some(plan);
                            app.set_step(WizardStep::MigrationOverview);
                        }
                        Err(e) => {
                            app.error_banner = Some(format!("{e:#}"));
                        }
                    }
                    app.refresh_cache_usage(cx);
                    cx.notify();
                });
            }
        }));
    }

    fn start_prepare_missing_baseline(&mut self, cx: &mut Context<Self>) {
        if self.busy_status.is_some() {
            return;
        }
        let Some(check) = self.baseline_check.clone() else {
            return;
        };
        let Some(missing) = check.missing.first().cloned() else {
            self.start_planning(cx);
            return;
        };
        let prism_dir = check.prism_instances_dir.clone();
        let cancel = CancelToken::new();
        self.cancel_token = Some(cancel.clone());
        self.busy_started_at = Some(Instant::now());
        self.busy_status = Some(format!(
            "Creating clean Prism instance for GTNH {}...",
            missing.gtnh_version
        ));
        self.progress_ratio = None;
        self.progress_detail = None;
        self.error_banner = None;
        self.ensure_heartbeat(cx);
        cx.notify();

        let (tx, mut rx) = mpsc::unbounded::<CoreEvent>();
        let (done_tx, mut done_rx) = mpsc::unbounded();
        std::thread::spawn(move || {
            let res =
                engine::prepare_prism_baseline_instance(&missing, &prism_dir, &cancel, |ev| {
                    let _ = tx.unbounded_send(ev);
                });
            let _ = done_tx.unbounded_send(res);
        });

        self.active_task = Some(cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.next().await {
                let _ = this.update(cx, |app, cx| {
                    match ev {
                        CoreEvent::Phase { title } => {
                            app.busy_status = Some(title);
                            app.progress_ratio = None;
                            app.progress_detail = None;
                        }
                        CoreEvent::Progress {
                            current,
                            total,
                            item,
                        } => {
                            app.progress_ratio = Some((current, total));
                            app.progress_detail = Some(item);
                        }
                        _ => {}
                    }
                    cx.notify();
                });
            }
            if let Some(outcome) = done_rx.next().await {
                let _ = this.update(cx, |app, cx| {
                    app.busy_status = None;
                    app.busy_started_at = None;
                    app.progress_ratio = None;
                    app.progress_detail = None;
                    app.cancel_token = None;
                    match outcome {
                        Ok(prep) => {
                            app.baseline_capture_status = engine::poll_prism_baseline_status(&prep);
                            app.prepared_baseline = Some(prep);
                            app.start_baseline_poller(cx);
                        }
                        Err(e) => {
                            app.error_banner = Some(format!("{e:#}"));
                        }
                    }
                    app.refresh_cache_usage(cx);
                    cx.notify();
                });
            }
        }));
    }

    fn start_baseline_poller(&mut self, cx: &mut Context<Self>) {
        self.baseline_poll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep_going = this
                    .update(cx, |app, cx| {
                        if app.step != WizardStep::BaselineCapture {
                            app.baseline_poll_task = None;
                            return false;
                        }
                        if let Some(ref prep) = app.prepared_baseline {
                            let next_status = engine::poll_prism_baseline_status(prep);
                            if next_status != app.baseline_capture_status {
                                app.baseline_capture_status = next_status;
                                cx.notify();
                            }
                            true
                        } else {
                            app.baseline_poll_task = None;
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn capture_prepared_baseline_now(&mut self, cx: &mut Context<Self>) {
        let Some(prep) = self.prepared_baseline.clone() else {
            return;
        };
        let delete_temp = self.delete_temp_baseline_instance;
        self.busy_started_at = Some(Instant::now());
        self.busy_status = Some(format!(
            "Capturing and caching GTNH {} baseline...",
            prep.missing.gtnh_version
        ));
        self.error_banner = None;
        self.ensure_heartbeat(cx);
        cx.notify();

        let (done_tx, mut done_rx) = mpsc::unbounded();
        std::thread::spawn(move || {
            let res = engine::finalize_prism_baseline_capture(&prep, delete_temp);
            let _ = done_tx.unbounded_send(res);
        });

        self.active_task = Some(cx.spawn(async move |this, cx| {
            if let Some(outcome) = done_rx.next().await {
                let _ = this.update(cx, |app, cx| {
                    app.busy_status = None;
                    app.busy_started_at = None;
                    match outcome {
                        Ok(_) => {
                            app.prepared_baseline = None;
                            app.baseline_poll_task = None;
                            app.baseline_capture_status = PrismCaptureStatus::WaitingForLaunch;
                            app.refresh_cache_usage(cx);
                            app.start_planning(cx);
                        }
                        Err(e) => {
                            app.error_banner = Some(format!("{e:#}"));
                            cx.notify();
                        }
                    }
                });
            }
        }));
    }

    fn set_step(&mut self, next: WizardStep) {
        self.step = next;
        match next {
            WizardStep::MigrationOverview => {
                self.worlds_scroll_handle
                    .set_offset(point(px(0.0), px(0.0)));
                self.data_scroll_handle.set_offset(point(px(0.0), px(0.0)));
            }
            WizardStep::SmartSettings => {
                self.settings_scroll_handle
                    .set_offset(point(px(0.0), px(0.0)));
            }
            WizardStep::Cleanup => {
                self.cleanup_scroll_handle
                    .set_offset(point(px(0.0), px(0.0)));
            }
            _ => {}
        }
        self.scroll_layout_dirty = true;
    }

    fn scroll_handle_for(&self, kind: ActiveScrollbar) -> &ScrollHandle {
        match kind {
            ActiveScrollbar::SourceInstances => &self.source_instances_scroll_handle,
            ActiveScrollbar::OnlineReleases => &self.releases_scroll_handle,
            ActiveScrollbar::WorldsList => &self.worlds_scroll_handle,
            ActiveScrollbar::DataList => &self.data_scroll_handle,
            ActiveScrollbar::SmartSettings => &self.settings_scroll_handle,
            ActiveScrollbar::CleanupList => &self.cleanup_scroll_handle,
            ActiveScrollbar::CacheModalList => &self.cache_modal_scroll_handle,
        }
    }

    fn scrub_scrollbar_to(
        &mut self,
        kind: ActiveScrollbar,
        mouse_y: Pixels,
        fallback_est: Option<(f32, f32)>,
    ) {
        let handle = self.scroll_handle_for(kind);
        let bounds = handle.bounds();
        let measured_h = f32::from(bounds.size.height);
        let measured_max = f32::from(handle.max_offset().y);

        let (track_h, max_scroll) = if measured_h > 10.0 {
            (measured_h, measured_max)
        } else if let Some((est_vp, est_content)) = fallback_est {
            (est_vp, (est_content - est_vp).max(0.0))
        } else {
            return;
        };

        if max_scroll <= 1.0 {
            return;
        }
        let content_h = track_h + max_scroll;
        let inner_h = (track_h - 8.0).max(28.0);
        let thumb_h = ((track_h / content_h) * inner_h).clamp(28.0, inner_h);
        let usable_travel = (inner_h - thumb_h).max(1.0);
        let rel_y = f32::from(mouse_y - bounds.top());
        let frac = ((rel_y - 4.0 - thumb_h * 0.5) / usable_travel).clamp(0.0, 1.0);
        handle.set_offset(point(px(0.0), px(-frac * max_scroll)));
    }

    fn render_vertical_scrollbar(
        &self,
        id: &'static str,
        kind: ActiveScrollbar,
        fallback_est: Option<(f32, f32)>,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let p = self.theme;
        let handle = self.scroll_handle_for(kind);
        let bounds = handle.bounds();
        let measured_h = f32::from(bounds.size.height);
        let measured_max = f32::from(handle.max_offset().y);

        let (track_h, max_scroll) = if measured_h > 10.0 {
            if measured_max <= 1.0 {
                return None;
            }
            (measured_h, measured_max)
        } else if let Some((est_vp, est_content)) = fallback_est {
            if est_content <= est_vp + 1.0 {
                return None;
            }
            (est_vp, est_content - est_vp)
        } else {
            return None;
        };

        let content_h = track_h + max_scroll;
        let inner_h = (track_h - 8.0).max(28.0);
        let thumb_h = ((track_h / content_h) * inner_h).clamp(28.0, inner_h);
        let cur_scroll = (-f32::from(handle.offset().y)).clamp(0.0, max_scroll);
        let frac = (cur_scroll / max_scroll).clamp(0.0, 1.0);
        let thumb_top = 4.0 + frac * (inner_h - thumb_h).max(0.0);
        let is_dragging = self.dragging_scrollbar == Some(kind);

        Some(
            div()
                .id(id)
                .cursor_pointer()
                .flex_shrink_0()
                .w(px(14.0))
                .h_full()
                .bg(p.bg)
                .border_l_1()
                .border_color(p.border)
                .relative()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        this.dragging_scrollbar = Some(kind);
                        this.scrub_scrollbar_to(kind, ev.position.y, fallback_est);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(thumb_top))
                        .left(px(3.0))
                        .w(px(7.0))
                        .h(px(thumb_h))
                        .rounded_full()
                        .bg(if is_dragging {
                            p.primary_bg
                        } else {
                            p.border_hover
                        })
                        .hover(|s| s.bg(p.muted)),
                ),
        )
    }

    fn ensure_heartbeat(&mut self, cx: &mut Context<Self>) {
        if self.heartbeat_task.is_some() {
            return;
        }
        self.heartbeat_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(90))
                    .await;
                let keep_going = this
                    .update(cx, |app, cx| {
                        let active = app.planning_in_progress || app.busy_status.is_some();
                        if active {
                            app.spinner_tick = app.spinner_tick.wrapping_add(1);
                            cx.notify();
                        } else {
                            app.heartbeat_task = None;
                        }
                        active
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn spinner_glyph(&self) -> &'static str {
        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[self.spinner_tick % FRAMES.len()]
    }

    fn indeterminate_bar_offset(&self) -> f32 {
        // Smooth 0.0 -> 0.72 -> 0.0 shuttle every 24 ticks (~2.1s)
        let period = 24usize;
        let pos = self.spinner_tick % period;
        let half = period / 2;
        let tri = if pos <= half {
            pos as f32 / half as f32
        } else {
            (period - pos) as f32 / half as f32
        };
        tri * 0.72
    }

    fn elapsed_label(&self) -> Option<String> {
        let secs = self.busy_started_at?.elapsed().as_secs();
        Some(format!("{}:{:02}", secs / 60, secs % 60))
    }

    fn start_execution(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.plan.clone() else {
            return;
        };
        let cancel = CancelToken::new();
        self.cancel_token = Some(cancel.clone());
        self.set_step(WizardStep::ExecuteAndVerify);
        self.busy_started_at = Some(Instant::now());
        self.busy_status = Some("Preparing new GTNH instance...".into());
        self.progress_ratio = None;
        self.progress_detail = None;
        self.exec_stage_idx = 0;
        self.receipt = None;
        self.error_banner = None;
        self.ensure_heartbeat(cx);
        cx.notify();

        let (tx, mut rx) = mpsc::unbounded::<CoreEvent>();
        let (done_tx, mut done_rx) = mpsc::unbounded();
        std::thread::spawn(move || {
            let res = engine::execute_upgrade_plan(&plan, &cancel, |ev| {
                let _ = tx.unbounded_send(ev);
            });
            let _ = done_tx.unbounded_send(res);
        });

        self.active_task = Some(cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.next().await {
                let _ = this.update(cx, |app, cx| {
                    match ev {
                        CoreEvent::Phase { title } => {
                            let lower = title.to_ascii_lowercase();
                            if lower.contains("applying your settings") {
                                app.exec_stage_idx = 2;
                            } else if lower.contains("world") || lower.contains("maps, prospecting")
                            {
                                app.exec_stage_idx = 1;
                            } else {
                                app.exec_stage_idx = 0;
                            }
                            app.busy_status = Some(title);
                            app.progress_ratio = None;
                            app.progress_detail = None;
                        }
                        CoreEvent::Progress {
                            current,
                            total,
                            item,
                        } => {
                            app.progress_ratio = Some((current, total));
                            app.progress_detail = Some(item);
                        }
                        CoreEvent::Completed { .. } => {
                            app.exec_stage_idx = 4;
                        }
                        _ => {}
                    }
                    cx.notify();
                });
            }
            if let Some(outcome) = done_rx.next().await {
                let _ = this.update(cx, |app, cx| {
                    app.busy_status = None;
                    app.busy_started_at = None;
                    app.progress_ratio = None;
                    app.progress_detail = None;
                    app.cancel_token = None;
                    match outcome {
                        Ok(receipt) => {
                            app.exec_stage_idx = 4;
                            app.receipt = Some(receipt);
                        }
                        Err(e) => app.error_banner = Some(format!("{e:#}")),
                    }
                    app.refresh_cache_usage(cx);
                    cx.notify();
                });
            }
        }));
    }

    fn cleanup_instances_dir(&self) -> Option<PathBuf> {
        self.plan
            .as_ref()
            .map(|p| p.output_parent_dir.clone())
            .or_else(|| {
                self.selected_source
                    .as_deref()
                    .and_then(|p| p.parent())
                    .map(Path::to_path_buf)
            })
            .or_else(|| {
                self.discovered
                    .first()
                    .and_then(|i| i.root_dir.parent())
                    .map(Path::to_path_buf)
            })
    }

    fn cleanup_items(&self, scope: CleanupScope) -> &[CleanupItem] {
        match scope {
            CleanupScope::WizardStep => &self.cleanup_items,
            CleanupScope::Modal => &self.cache_modal_items,
        }
    }

    fn cleanup_items_mut(&mut self, scope: CleanupScope) -> &mut Vec<CleanupItem> {
        match scope {
            CleanupScope::WizardStep => &mut self.cleanup_items,
            CleanupScope::Modal => &mut self.cache_modal_items,
        }
    }

    fn cleanup_selection_summary(&self, scope: CleanupScope) -> (usize, u64) {
        let items = self.cleanup_items(scope);
        let count = items.iter().filter(|i| i.selected).count();
        let bytes = items
            .iter()
            .filter(|i| i.selected)
            .map(|i| i.size_bytes)
            .sum();
        (count, bytes)
    }

    fn is_operation_busy(&self) -> bool {
        self.busy_status.is_some() || self.planning_in_progress
    }

    fn discover_and_sync_cleanup_items(&mut self) -> Vec<CleanupItem> {
        let instances_dir = self.cleanup_instances_dir();
        let items = engine::discover_cleanup_items(instances_dir.as_deref());
        self.cache_bytes = Some(items.iter().map(|i| i.size_bytes).sum());
        items
    }

    fn refresh_cache_usage(&mut self, cx: &mut Context<Self>) {
        let instances_dir = self.cleanup_instances_dir();
        let job = cx.background_spawn(async move {
            let items = engine::discover_cleanup_items(instances_dir.as_deref());
            items.iter().map(|i| i.size_bytes).sum::<u64>()
        });
        self.cache_scan_task = Some(cx.spawn(async move |this, cx| {
            let total_bytes = job.await;
            let _ = this.update(cx, |app, cx| {
                app.cache_bytes = Some(total_bytes);
                cx.notify();
            });
        }));
    }

    fn execute_cleanup_for_scope(&mut self, scope: CleanupScope) -> Result<(usize, u64), String> {
        let outcome = engine::execute_cleanup_items(self.cleanup_items(scope))
            .map_err(|e| format!("Cleanup failed: {e:#}"));
        let refreshed = self.discover_and_sync_cleanup_items();
        if self.cache_modal_open {
            self.cache_modal_items = refreshed.clone();
        }
        if self.step == WizardStep::Cleanup {
            self.cleanup_items = refreshed;
        }
        if self.step == WizardStep::BaselineCapture
            && let (Some(src), Some(target)) = (
                self.selected_source.as_deref(),
                self.selected_target.as_ref(),
            )
            && let Ok(check) =
                engine::check_required_baselines(src, target, &PlanOptions::default())
        {
            self.baseline_check = Some(check);
        }
        self.scroll_layout_dirty = true;
        outcome
    }

    fn open_cache_modal(&mut self, cx: &mut Context<Self>) {
        self.cache_modal_items = self.discover_and_sync_cleanup_items();
        self.cache_modal_error = None;
        self.cache_modal_status = None;
        self.cache_modal_scroll_handle
            .set_offset(point(px(0.0), px(0.0)));
        self.cache_modal_open = true;
        self.scroll_layout_dirty = true;
        cx.notify();
    }

    fn close_cache_modal(&mut self, cx: &mut Context<Self>) {
        self.cache_modal_open = false;
        self.cache_modal_error = None;
        self.cache_modal_status = None;
        if self.dragging_scrollbar == Some(ActiveScrollbar::CacheModalList) {
            self.dragging_scrollbar = None;
        }
        cx.notify();
    }

    fn execute_cache_modal_cleanup(&mut self, cx: &mut Context<Self>) {
        if self.is_operation_busy() {
            return;
        }
        match self.execute_cleanup_for_scope(CleanupScope::Modal) {
            Ok((removed, freed)) => {
                self.cache_modal_error = None;
                self.cache_modal_status = Some(format!(
                    "Removed {removed} item(s), freeing {}.",
                    format_size_bytes(freed)
                ));
            }
            Err(err) => {
                self.cache_modal_status = None;
                self.cache_modal_error = Some(err);
            }
        }
        cx.notify();
    }

    fn enter_cleanup_step(&mut self, cx: &mut Context<Self>) {
        self.cleanup_items = self.discover_and_sync_cleanup_items();
        self.error_banner = None;
        self.set_step(WizardStep::Cleanup);
        cx.notify();
    }

    fn cleanup_and_close(&mut self, cx: &mut Context<Self>) {
        match self.execute_cleanup_for_scope(CleanupScope::WizardStep) {
            Ok(_) => {
                cx.quit();
            }
            Err(err) => {
                self.error_banner = Some(err);
                cx.notify();
            }
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let current_idx = self.step.index();
        let steps = [
            (WizardStep::SelectSourceAndTarget, "1. Select"),
            (WizardStep::BaselineCapture, "2. Baselines"),
            (WizardStep::MigrationOverview, "3. Worlds & Data"),
            (WizardStep::SmartSettings, "4. Smart Settings"),
            (WizardStep::ExecuteAndVerify, "5. Execute"),
            (WizardStep::Cleanup, "6. Cleanup"),
        ];

        div()
            .flex()
            .items_center()
            .justify_between()
            .px_4()
            .py_3()
            .bg(p.surface)
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .mr_1()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .child("UpgradeNH"),
                    )
                    .children(steps.into_iter().map(|(s, base_label)| {
                        let idx = s.index();
                        let active = idx == current_idx;
                        let completed = idx < current_idx;
                        let label = if completed {
                            format!("✓ {base_label}")
                        } else {
                            base_label.to_string()
                        };

                        let (border, bg, fg, weight) = if active {
                            (
                                p.accent_border,
                                p.accent_tint,
                                p.accent_fg,
                                FontWeight::SEMIBOLD,
                            )
                        } else if completed {
                            (
                                p.success_border,
                                p.success_tint,
                                p.success_fg,
                                FontWeight::MEDIUM,
                            )
                        } else {
                            (p.border, p.surface, p.muted, FontWeight::NORMAL)
                        };

                        div()
                            .flex_shrink_0()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .border_1()
                            .border_color(border)
                            .bg(bg)
                            .text_xs()
                            .font_weight(weight)
                            .text_color(fg)
                            .child(label)
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child({
                        let cache_label = match self.cache_bytes {
                            Some(bytes) => format_size_bytes(bytes),
                            None => "…".to_string(),
                        };
                        let has_cache = self.cache_bytes.unwrap_or(0) > 0;
                        div()
                            .id("cache-usage-btn")
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.card)
                            .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                            .text_xs()
                            .flex()
                            .items_center()
                            .gap_1()
                            .on_click(cx.listener(|this, _, _, cx| this.open_cache_modal(cx)))
                            .child(div().text_color(p.muted).child("Cache:"))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if has_cache { p.fg } else { p.muted })
                                    .child(cache_label),
                            )
                    })
                    .child(
                        div()
                            .id("toggle-theme-btn")
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.card)
                            .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                            .text_xs()
                            .text_color(p.fg)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx)))
                            .child(if p.is_dark {
                                "Theme: Dark"
                            } else {
                                "Theme: Light"
                            }),
                    ),
            )
    }

    fn render_step1_select(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let selected_src = self.selected_source.clone();
        let source_ver = self.source_meta().and_then(|m| m.gtnh_version.clone());

        let source_cards = self
            .discovered
            .iter()
            .enumerate()
            .map(|(idx, inst)| {
                let is_sel = selected_src.as_deref() == Some(inst.root_dir.as_path());
                let path_clone = inst.root_dir.clone();
                let ver = inst
                    .gtnh_version
                    .clone()
                    .unwrap_or_else(|| "unknown".into());

                div()
                    .id(("src-inst", idx))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2p5()
                    .rounded_md()
                    .border_1()
                    .border_color(if is_sel { p.accent_border } else { p.border })
                    .bg(if is_sel { p.accent_tint } else { p.card })
                    .hover(move |s| {
                        s.bg(if is_sel {
                            p.accent_tint_hover
                        } else {
                            p.card_hover
                        })
                        .border_color(if is_sel {
                            p.accent_border
                        } else {
                            p.border_hover
                        })
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_source = Some(path_clone.clone());
                        this.refresh_cache_usage(cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap_3()
                            .overflow_hidden()
                            .child(radio_dot(is_sel, p))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .w_full()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.fg)
                                            .child(inst.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .text_xs()
                                            .text_color(p.muted)
                                            .child(inst.root_dir.display().to_string()),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(is_sel, |el| {
                                el.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(p.primary_bg)
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.primary_fg)
                                        .child("SOURCE"),
                                )
                            })
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(if is_sel { p.accent_border } else { p.border })
                                    .text_xs()
                                    .text_color(p.fg)
                                    .child(format!(
                                        "GTNH {ver} · {}",
                                        inst.java_variant.display_name()
                                    )),
                            ),
                    )
            })
            .collect::<Vec<_>>();

        let tabs = [
            (TargetTab::OnlineRelease, "Online GTNH Release"),
            (TargetTab::LocalZip, "Local .zip Archive"),
        ];

        let tab_panel = match self.target_tab {
            TargetTab::OnlineRelease => self
                .render_online_target_panel(source_ver.as_deref(), cx)
                .into_any_element(),
            TargetTab::LocalZip => self.render_local_zip_target_panel(cx).into_any_element(),
        };

        let source_count = self.discovered.len();
        const SRC_LIST_MAX_H: f32 = 184.0;
        let src_scrollbar = if source_count > 0 {
            self.render_vertical_scrollbar(
                "source-instances-scrollbar",
                ActiveScrollbar::SourceInstances,
                Some((SRC_LIST_MAX_H, source_count as f32 * 56.0 + 16.0)),
                cx,
            )
        } else {
            None
        };
        let src_has_bar = src_scrollbar.is_some();

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .overflow_hidden()
            // Section A: Source Instance (scrollable when many instances exist)
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.fg)
                                    .child("1. Select Current GTNH Instance (Kept Untouched)"),
                            )
                            .child(
                                div()
                                    .id("browse-src-btn")
                                    .cursor_pointer()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.card)
                                    .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                                    .text_xs()
                                    .text_color(p.fg)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.browse_source_folder(cx)),
                                    )
                                    .child("Browse Other Folder..."),
                            ),
                    )
                    .child(if self.discovered.is_empty() {
                        div()
                            .px_3()
                            .py_2p5()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.surface)
                            .text_xs()
                            .text_color(p.muted)
                            .child(match &self.selected_source {
                                Some(s) => format!("Selected source: {}", s.display()),
                                None => {
                                    "No Prism/MultiMC GTNH instances auto-detected; click Browse Other Folder."
                                        .into()
                                }
                            })
                    } else {
                        div()
                            .flex()
                            .w_full()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.surface)
                            .overflow_hidden()
                            .when(src_has_bar, |el| el.h(px(SRC_LIST_MAX_H)))
                            .child(
                                div()
                                    .id("source-instances-list")
                                    .flex_1()
                                    .max_h(px(SRC_LIST_MAX_H))
                                    .overflow_y_scroll()
                                    .track_scroll(&self.source_instances_scroll_handle)
                                    .on_scroll(|_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .p_2()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .children(source_cards),
                            )
                            .when_some(src_scrollbar, |el, bar| el.child(bar))
                    }),
            )
            // Section B: Target Selector (fills remaining window height)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.fg)
                                    .child("2. Choose Target GTNH Version"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .p_0p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.surface)
                                    .gap_1()
                                    .children(tabs.into_iter().enumerate().map(
                                        |(idx, (tab, label))| {
                                            let active = self.target_tab == tab;
                                            div()
                                                .id(("target-mode-tab", idx))
                                                .cursor_pointer()
                                                .px_3()
                                                .py_1()
                                                .rounded(px(5.0))
                                                .bg(if active { p.card } else { p.surface })
                                                .border_1()
                                                .border_color(if active {
                                                    p.accent_border
                                                } else {
                                                    p.surface
                                                })
                                                .hover(move |s| {
                                                    s.bg(if active { p.card } else { p.card_hover })
                                                })
                                                .text_xs()
                                                .font_weight(if active {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(if active { p.fg } else { p.muted })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.target_tab = tab;
                                                    this.scroll_layout_dirty = true;
                                                    cx.notify();
                                                }))
                                                .child(label)
                                        },
                                    )),
                            ),
                    )
                    .child(tab_panel),
            )
    }

    fn render_online_target_panel(
        &self,
        source_ver: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.theme;
        let selected_online_ver = match &self.selected_target {
            Some(TargetSource::RemoteRelease { gtnh_version, .. }) => Some(gtnh_version.as_str()),
            _ => None,
        };

        let visible_releases: Vec<&GtnhReleaseEntry> = self
            .upstream_releases
            .iter()
            .filter(|r| self.show_prereleases || r.channel.to_ascii_lowercase().contains("stable"))
            .take(40)
            .collect();
        let row_count = visible_releases.len();

        let java_variants = [
            (JavaVariant::Java17To25, "Java 17+ (lwjgl3ify)"),
            (JavaVariant::Java8, "Java 8 (Legacy)"),
        ];

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .overflow_hidden()
            // Toolbar: Channel filter + Java variant toggle + Refresh
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .id("chan-stable-pill")
                                    .cursor_pointer()
                                    .px_2p5()
                                    .py_0p5()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(if !self.show_prereleases {
                                        p.accent_border
                                    } else {
                                        p.border
                                    })
                                    .bg(if !self.show_prereleases {
                                        p.accent_tint
                                    } else {
                                        p.card
                                    })
                                    .hover(|s| s.border_color(p.border_hover))
                                    .text_xs()
                                    .text_color(if !self.show_prereleases {
                                        p.accent_fg
                                    } else {
                                        p.muted
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_prereleases = false;
                                        this.releases_scroll_handle
                                            .set_offset(point(px(0.0), px(0.0)));
                                        this.scroll_layout_dirty = true;
                                        cx.notify();
                                    }))
                                    .child("Stable Only"),
                            )
                            .child(
                                div()
                                    .id("chan-all-pill")
                                    .cursor_pointer()
                                    .px_2p5()
                                    .py_0p5()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(if self.show_prereleases {
                                        p.accent_border
                                    } else {
                                        p.border
                                    })
                                    .bg(if self.show_prereleases {
                                        p.accent_tint
                                    } else {
                                        p.card
                                    })
                                    .hover(|s| s.border_color(p.border_hover))
                                    .text_xs()
                                    .text_color(if self.show_prereleases {
                                        p.accent_fg
                                    } else {
                                        p.muted
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_prereleases = true;
                                        this.releases_scroll_handle
                                            .set_offset(point(px(0.0), px(0.0)));
                                        this.scroll_layout_dirty = true;
                                        cx.notify();
                                    }))
                                    .child("Include Beta / RC"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .children(java_variants.into_iter().enumerate().map(
                                |(idx, (var, label))| {
                                    let active = self.online_java_variant == var;
                                    div()
                                        .id(("java-var-pill", idx))
                                        .cursor_pointer()
                                        .px_2p5()
                                        .py_0p5()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(if active {
                                            p.accent_border
                                        } else {
                                            p.border
                                        })
                                        .bg(if active { p.accent_tint } else { p.card })
                                        .hover(|s| s.border_color(p.border_hover))
                                        .text_xs()
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if active { p.accent_fg } else { p.muted })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.set_online_java_variant(var, cx);
                                        }))
                                        .child(label)
                                },
                            ))
                            .child(
                                div()
                                    .id("refresh-online-btn")
                                    .cursor_pointer()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.card)
                                    .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                                    .text_xs()
                                    .text_color(p.muted)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.fetch_online_versions(cx)
                                        }),
                                    )
                                    .child(if self.loading_releases {
                                        "Loading..."
                                    } else {
                                        "↻ Refresh"
                                    }),
                            ),
                    ),
            )
            // Scrollable release rows + explicit interactive vertical scrollbar
            .child({
                let fallback_est = Some((240.0, row_count as f32 * 44.0 + 16.0));
                let scrollbar = self.render_vertical_scrollbar(
                    "online-releases-scrollbar",
                    ActiveScrollbar::OnlineReleases,
                    fallback_est,
                    cx,
                );

                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("online-releases-list")
                            .flex_1()
                            .h_full()
                            .min_h(px(0.0))
                            .overflow_y_scroll()
                            .track_scroll(&self.releases_scroll_handle)
                            .on_scroll(|_, _, cx| {
                                cx.stop_propagation();
                            })
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .when(self.loading_releases && visible_releases.is_empty(), |el| {
                                el.child(div().px_3().py_4().text_xs().text_color(p.muted).child(
                                    "Fetching GTNH releases from downloads.gtnewhorizons.com...",
                                ))
                            })
                            .children(visible_releases.into_iter().enumerate().map(
                                |(idx, rel)| {
                                    let is_sel = selected_online_ver == Some(rel.version.as_str());
                                    let is_same_as_src = source_ver == Some(rel.version.as_str());
                                    let is_stable =
                                        rel.channel.to_ascii_lowercase().contains("stable");
                                    let date_short = rel
                                        .release_date
                                        .as_deref()
                                        .and_then(|d| d.split('T').next())
                                        .unwrap_or("");
                                    let ver_for_click = rel.version.clone();
                                    let var_for_click = self.online_java_variant;

                                    div()
                                        .id(("online-rel-row", idx))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .px_3()
                                        .py_2()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(if is_sel {
                                            p.accent_border
                                        } else {
                                            p.border
                                        })
                                        .bg(if is_sel { p.accent_tint } else { p.card })
                                        .hover(move |s| {
                                            s.bg(if is_sel {
                                                p.accent_tint_hover
                                            } else {
                                                p.card_hover
                                            })
                                            .border_color(if is_sel {
                                                p.accent_border
                                            } else {
                                                p.border_hover
                                            })
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.select_online_version(
                                                ver_for_click.clone(),
                                                var_for_click,
                                            );
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_3()
                                                .child(radio_dot(is_sel, p))
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(if is_sel {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::MEDIUM
                                                        })
                                                        .text_color(p.fg)
                                                        .child(format!("GTNH {}", rel.version)),
                                                )
                                                .when(!date_short.is_empty(), |el| {
                                                    el.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(p.muted)
                                                            .child(date_short.to_string()),
                                                    )
                                                })
                                                .when(is_same_as_src, |el| {
                                                    el.child(
                                                        div()
                                                            .px_2()
                                                            .py_0p5()
                                                            .rounded_full()
                                                            .border_1()
                                                            .border_color(p.border)
                                                            .text_xs()
                                                            .text_color(p.muted)
                                                            .child("Same as source"),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .when(is_sel, |el| {
                                                    el.child(
                                                        div()
                                                            .px_2()
                                                            .py_0p5()
                                                            .rounded_full()
                                                            .bg(p.primary_bg)
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(p.primary_fg)
                                                            .child("SELECTED"),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .px_2()
                                                        .py_0p5()
                                                        .rounded_full()
                                                        .bg(if is_stable {
                                                            p.success_tint
                                                        } else {
                                                            p.warn_tint
                                                        })
                                                        .text_xs()
                                                        .text_color(if is_stable {
                                                            p.success_fg
                                                        } else {
                                                            p.warn_fg
                                                        })
                                                        .child(if is_stable {
                                                            "Stable".to_string()
                                                        } else {
                                                            rel.channel.clone()
                                                        }),
                                                ),
                                        )
                                },
                            )),
                    )
                    .when_some(scrollbar, |el, bar| el.child(bar))
            })
    }

    fn render_local_zip_target_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let current_zip = match &self.selected_target {
            Some(TargetSource::LocalArchive {
                zip_path,
                gtnh_version,
                java_variant,
            }) => Some((
                zip_path.display().to_string(),
                gtnh_version.clone().unwrap_or_else(|| "custom".into()),
                java_variant.display_name(),
            )),
            _ => None,
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_md()
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().text_color(p.muted).child(
                        "Import directly from a downloaded GTNH MultiMC / Prism .zip archive:",
                    ))
                    .child(
                        div()
                            .id("pick-zip-btn")
                            .cursor_pointer()
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .bg(p.primary_bg)
                            .hover(|s| s.bg(p.primary_hover))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.primary_fg)
                            .on_click(cx.listener(|this, _, _, cx| this.browse_target_zip(cx)))
                            .child("Choose GTNH .zip File..."),
                    ),
            )
            .when_some(current_zip, |el, (path_s, ver, var)| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .border_1()
                        .border_color(p.accent_border)
                        .bg(p.accent_tint)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2p5()
                                .child(radio_dot(true, p))
                                .child(div().text_xs().text_color(p.fg).child(path_s)),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_full()
                                .bg(p.primary_bg)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.primary_fg)
                                .child(format!("SELECTED · GTNH {ver} ({var})")),
                        ),
                )
            })
    }

    fn render_step_baseline_capture(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let spin = self.spinner_glyph();
        let shuttle_left = self.indeterminate_bar_offset();
        let Some(check) = self.baseline_check.clone() else {
            return div().child("No baseline check state.");
        };

        let active_missing = check.missing.first().cloned();
        let prepared = self.prepared_baseline.clone();
        let capture_status = self.baseline_capture_status.clone();
        let delete_temp = self.delete_temp_baseline_instance;
        let busy_msg = self.busy_status.clone();
        let pct_opt = self.progress_ratio.and_then(|(cur, tot)| {
            if tot > 0 {
                Some((cur as f32 / tot as f32).clamp(0.0, 1.0))
            } else {
                None
            }
        });
        let detail_line = self
            .progress_detail
            .clone()
            .unwrap_or_else(|| "Working...".to_string());

        let old_ver = check
            .source
            .gtnh_version
            .clone()
            .unwrap_or_else(|| "unknown".into());
        let target_ver = self
            .selected_target
            .as_ref()
            .map(TargetSource::version_label)
            .unwrap_or_else(|| "?".into());

        let all_ready = active_missing.is_none();

        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(if all_ready {
                        p.success_border
                    } else {
                        p.accent_border
                    })
                    .bg(if all_ready {
                        p.success_tint
                    } else {
                        p.accent_tint
                    })
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if all_ready { p.success_fg } else { p.fg })
                            .child(if all_ready {
                                "✓ Clean First-Launch Baselines Ready"
                            } else {
                                "Clean First-Launch Baselines Required"
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child(if all_ready {
                                "Both your current and target GTNH clean first-launch baselines are already cached locally. Click Analyze & Build Upgrade Plan below to continue."
                            } else {
                                "UpgradeNH requires a clean first-launch baseline for both your current and target GTNH versions so it can accurately separate your custom settings from modpack defaults. Each version only needs to be captured once and is cached locally."
                            }),
                    ),
            )
            // Status summary of both baselines (Source V1 and Target V2)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.muted)
                            .child("REQUIRED BASELINES"),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap_2p5()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if check.old_ready.is_some() {
                                        p.success_border
                                    } else {
                                        p.warn_fg
                                    })
                                    .bg(p.card)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(p.fg)
                                                    .child(format!(
                                                        "Current Version: GTNH {old_ver}"
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .text_xs()
                                                    .text_color(p.muted)
                                                    .child(check.old_ready.clone().unwrap_or_else(
                                                        || "Not yet cached".into(),
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_full()
                                            .bg(if check.old_ready.is_some() {
                                                p.success_tint
                                            } else {
                                                p.warn_tint
                                            })
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if check.old_ready.is_some() {
                                                p.success_fg
                                            } else {
                                                p.warn_fg
                                            })
                                            .child(if check.old_ready.is_some() {
                                                "✓ Ready"
                                            } else {
                                                "Needs Capture"
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if check.new_ready.is_some() {
                                        p.success_border
                                    } else {
                                        p.warn_fg
                                    })
                                    .bg(p.card)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(p.fg)
                                                    .child(format!(
                                                        "Target Version: GTNH {target_ver}"
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .text_xs()
                                                    .text_color(p.muted)
                                                    .child(check.new_ready.clone().unwrap_or_else(
                                                        || "Not yet cached".into(),
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_full()
                                            .bg(if check.new_ready.is_some() {
                                                p.success_tint
                                            } else {
                                                p.warn_tint
                                            })
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if check.new_ready.is_some() {
                                                p.success_fg
                                            } else {
                                                p.warn_fg
                                            })
                                            .child(if check.new_ready.is_some() {
                                                "✓ Ready"
                                            } else {
                                                "Needs Capture"
                                            }),
                                    ),
                            ),
                    ),
            )
            // Guided Capture Card for the next missing baseline
            .when_some(active_missing, |el, missing| {
                let ver = missing.gtnh_version.clone();
                let role_lbl = missing.role.label();

                el.child(
                    div()
                        .p_3()
                        .rounded_md()
                        .border_1()
                        .border_color(p.border)
                        .bg(p.surface)
                        .flex()
                        .flex_col()
                        .gap_2p5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.fg)
                                .child(format!("Capture Baseline: GTNH {ver} ({role_lbl})")),
                        )
                        // Busy downloading / unpacking progress bar
                        .when_some(busy_msg.clone(), |card, msg| {
                            card.child(
                                div()
                                    .p_3()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(p.accent_border)
                                    .bg(p.card)
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .text_xs()
                                            .child(
                                                div()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_full()
                                                    .bg(p.accent_tint_hover)
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(p.accent_fg)
                                                    .child(format!("{spin} PREPARING")),
                                            )
                                            .child(div().text_color(p.fg).child(msg)),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(10.0))
                                            .rounded_full()
                                            .bg(p.bg)
                                            .border_1()
                                            .border_color(p.border)
                                            .overflow_hidden()
                                            .relative()
                                            .map(|bar| match pct_opt {
                                                Some(frac) => bar.child(
                                                    div()
                                                        .h_full()
                                                        .w(relative(frac.max(0.02)))
                                                        .rounded_full()
                                                        .bg(p.primary_bg),
                                                ),
                                                None => bar.child(
                                                    div()
                                                        .absolute()
                                                        .top(px(0.0))
                                                        .bottom(px(0.0))
                                                        .left(relative(shuttle_left))
                                                        .w(relative(0.28))
                                                        .rounded_full()
                                                        .bg(p.primary_bg),
                                                ),
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .text_xs()
                                            .child(div().text_color(p.muted).child(detail_line))
                                            .when_some(pct_opt, |row, frac| {
                                                row.child(
                                                    div()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(p.accent_fg)
                                                        .child(format!("{:.0}%", frac * 100.0)),
                                                )
                                            }),
                                    ),
                            )
                        })
                        // Phase A: Not yet created in Prism Launcher
                        .when(prepared.is_none() && busy_msg.is_none(), |card| {
                            card.child(
                                div()
                                    .text_xs()
                                    .text_color(p.muted)
                                    .child(format!(
                                        "UpgradeNH will create a clean Prism Launcher instance named `UpgradeNH Baseline ({ver})` in `{}`. You'll launch it once to the Main Menu and quit so we can record its clean defaults.",
                                        check.prism_instances_dir.display()
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2p5()
                                    .child(
                                        div()
                                            .id("create-prism-baseline-btn")
                                            .cursor_pointer()
                                            .px_4()
                                            .py_2()
                                            .rounded_md()
                                            .bg(p.primary_bg)
                                            .hover(|s| s.bg(p.primary_hover))
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.primary_fg)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.start_prepare_missing_baseline(cx);
                                            }))
                                            .child(format!(
                                                "Create Clean Prism Instance (`UpgradeNH Baseline ({ver})`)"
                                            )),
                                    ),
                            )
                        })
                        // Phase B: Instance created — waiting for user to launch & quit in Prism
                        .when_some(prepared, |card, prep| {
                            let (status_text, status_fg, status_bg, status_border) =
                                match &capture_status {
                                    PrismCaptureStatus::WaitingForLaunch => (
                                        format!(
                                            "⏳ Waiting for you to launch `{}` in Prism Launcher...",
                                            prep.instance_display_name
                                        ),
                                        p.warn_fg,
                                        p.warn_tint,
                                        p.warn_fg,
                                    ),
                                    PrismCaptureStatus::Running => (
                                        format!(
                                            "▶ `{}` is running — wait for the Main Menu, then click Quit Game...",
                                            prep.instance_display_name
                                        ),
                                        p.accent_fg,
                                        p.accent_tint,
                                        p.accent_border,
                                    ),
                                    PrismCaptureStatus::ReadyToCapture { config_count } => (
                                        format!(
                                            "✓ Clean first launch detected ({config_count} config files ready) — click Capture Baseline below!"
                                        ),
                                        p.success_fg,
                                        p.success_tint,
                                        p.success_border,
                                    ),
                                };

                            card.child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.card)
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .text_xs()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.fg)
                                            .child("Next Steps in Prism Launcher:"),
                                    )
                                    .child(div().text_color(p.fg).child(format!(
                                        "1. Open Prism Launcher (refresh if already open) and launch `{}`.",
                                        prep.instance_display_name
                                    )))
                                    .child(div().text_color(p.fg).child(
                                        "2. Wait until the Minecraft Main Menu finishes loading, then click Quit Game.",
                                    ))
                                    .child(
                                        div()
                                            .w_full()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .text_color(p.muted)
                                            .child(format!(
                                                "Instance folder: {}",
                                                prep.instance_dir.display()
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(status_border)
                                    .bg(status_bg)
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(status_fg)
                                    .child(status_text),
                            )
                            .child({
                                let ready_to_capture = matches!(
                                    capture_status,
                                    PrismCaptureStatus::ReadyToCapture { .. }
                                );
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .child(if prep.created_by_upgradenh {
                                        div()
                                            .id("toggle-delete-temp-baseline")
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .text_xs()
                                            .text_color(p.fg)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.delete_temp_baseline_instance =
                                                    !this.delete_temp_baseline_instance;
                                                cx.notify();
                                            }))
                                            .child(checkbox_pill(delete_temp, p))
                                            .child(format!(
                                                "Delete temporary `{}` after capturing",
                                                prep.instance_display_name
                                            ))
                                            .into_any_element()
                                    } else {
                                        div().into_any_element()
                                    })
                                    .when(busy_msg.is_none(), |row| {
                                        row.child(
                                            div()
                                                .id("card-capture-baseline-btn")
                                                .cursor_pointer()
                                                .flex_shrink_0()
                                                .px_3p5()
                                                .py_2()
                                                .rounded_md()
                                                .border_1()
                                                .border_color(if ready_to_capture {
                                                    p.primary_bg
                                                } else {
                                                    p.border
                                                })
                                                .bg(if ready_to_capture {
                                                    p.primary_bg
                                                } else {
                                                    p.card
                                                })
                                                .when(ready_to_capture, |b| {
                                                    b.hover(|s| s.bg(p.primary_hover))
                                                })
                                                .when(!ready_to_capture, |b| {
                                                    b.hover(|s| {
                                                        s.bg(p.card_hover)
                                                            .border_color(p.border_hover)
                                                    })
                                                })
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(if ready_to_capture {
                                                    p.primary_fg
                                                } else {
                                                    p.fg
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.capture_prepared_baseline_now(cx);
                                                }))
                                                .child(if ready_to_capture {
                                                    "Capture Baseline"
                                                } else {
                                                    "I've Launched & Quit — Capture Baseline"
                                                }),
                                        )
                                    })
                            })
                        }),
                )
            })
    }

    fn render_wizard_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;

        match self.step {
            WizardStep::SelectSourceAndTarget => {
                let src_label = match self.source_meta() {
                    Some(m) => format!(
                        "{} (GTNH {})",
                        m.name,
                        m.gtnh_version.as_deref().unwrap_or("?")
                    ),
                    None => self
                        .selected_source
                        .as_ref()
                        .and_then(|s| s.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "None selected".into()),
                };

                let dst_label = match &self.selected_target {
                    Some(TargetSource::RemoteRelease {
                        gtnh_version,
                        java_variant,
                        ..
                    }) => Some(format!(
                        "GTNH {} (Online · {})",
                        gtnh_version,
                        java_variant.display_name()
                    )),
                    Some(TargetSource::ExistingInstance {
                        root_dir,
                        gtnh_version,
                        ..
                    }) => Some(format!(
                        "{} (GTNH {})",
                        root_dir
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "Instance".into()),
                        gtnh_version.as_deref().unwrap_or("?")
                    )),
                    Some(TargetSource::LocalArchive {
                        gtnh_version,
                        java_variant,
                        ..
                    }) => Some(format!(
                        "GTNH {} (.zip · {})",
                        gtnh_version.as_deref().unwrap_or("custom"),
                        java_variant.display_name()
                    )),
                    None => None,
                };

                let ready = self.selected_source.is_some() && dst_label.is_some();
                let busy = self.planning_in_progress;

                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_5()
                    .py_3()
                    .bg(p.surface)
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        if let Some(status) = self.busy_status.clone().filter(|_| busy) {
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_xs()
                                .child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(p.accent_tint)
                                        .text_color(p.accent_fg)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!("{} ANALYZING", self.spinner_glyph())),
                                )
                                .child(div().text_color(p.fg).child(status))
                        } else {
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_xs()
                                .child(div().text_color(p.muted).child("Upgrade Path:"))
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.fg)
                                        .child(src_label),
                                )
                                .child(div().text_color(p.muted).child("→"))
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if dst_label.is_some() {
                                            p.accent_fg
                                        } else {
                                            p.muted
                                        })
                                        .child(dst_label.unwrap_or_else(|| {
                                            "Select a target version above".into()
                                        })),
                                )
                        },
                    )
                    .child(
                        div()
                            .id("analyze-plan-btn")
                            .cursor_pointer()
                            .px_4()
                            .py_2()
                            .rounded_md()
                            .bg(if busy {
                                p.accent_tint_hover
                            } else if ready {
                                p.primary_bg
                            } else {
                                p.card
                            })
                            .border_1()
                            .border_color(if busy {
                                p.accent_border
                            } else if ready {
                                p.primary_bg
                            } else {
                                p.border
                            })
                            .when(ready && !busy, |el| el.hover(|s| s.bg(p.primary_hover)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if busy {
                                p.accent_fg
                            } else if ready {
                                p.primary_fg
                            } else {
                                p.muted
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.start_planning(cx)))
                            .child(if busy {
                                "Checking Baselines..."
                            } else {
                                "Next: Check Baselines →"
                            }),
                    )
            }
            WizardStep::BaselineCapture => {
                let busy = self.busy_status.is_some();
                let missing_count = self
                    .baseline_check
                    .as_ref()
                    .map(|c| c.missing.len())
                    .unwrap_or(0);
                let can_advance = missing_count == 0 && !busy;

                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_5()
                    .py_3()
                    .bg(p.surface)
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .id("back-from-baseline-capture")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.card)
                                    .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(ref c) = this.cancel_token {
                                            c.cancel();
                                        }
                                        this.baseline_poll_task = None;
                                        this.prepared_baseline = None;
                                        this.busy_status = None;
                                        this.set_step(WizardStep::SelectSourceAndTarget);
                                        cx.notify();
                                    }))
                                    .child("← Back"),
                            )
                            .child(div().text_xs().text_color(p.muted).child(
                                if missing_count == 0 {
                                    "Both baselines cached and ready".to_string()
                                } else {
                                    format!("{missing_count} baseline(s) remaining before analysis")
                                },
                            )),
                    )
                    .child(if busy {
                        div()
                            .id("baseline-busy-btn")
                            .px_4()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(p.accent_border)
                            .bg(p.accent_tint_hover)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.accent_fg)
                            .child(format!("{} Working...", self.spinner_glyph()))
                    } else {
                        div()
                            .id("continue-from-baselines-btn")
                            .when(can_advance, |el| el.cursor_pointer())
                            .px_4()
                            .py_2()
                            .rounded_md()
                            .bg(if can_advance { p.primary_bg } else { p.card })
                            .border_1()
                            .border_color(if can_advance { p.primary_bg } else { p.border })
                            .when(can_advance, |el| el.hover(|s| s.bg(p.primary_hover)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if can_advance { p.primary_fg } else { p.muted })
                            .when(can_advance, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    this.continue_from_baselines(cx);
                                }))
                            })
                            .child("Analyze & Build Upgrade Plan →")
                    })
            }
            WizardStep::MigrationOverview => {
                let (sel_worlds, tot_worlds, sel_data, keeping_cnt, kb_cnt, conflict_cnt, name_ok) =
                    match &self.plan {
                        Some(pl) => (
                            pl.worlds.iter().filter(|w| w.selected).count(),
                            pl.worlds.len(),
                            pl.data_actions.iter().filter(|a| a.enabled).count(),
                            pl.applied_user_setting_count(),
                            pl.keybinding_change_count(),
                            pl.conflict_count(),
                            validate_instance_name(pl).is_none(),
                        ),
                        None => (0, 0, 0, 0, 0, 0, false),
                    };

                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_5()
                    .py_3()
                    .bg(p.surface)
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .id("back-to-step1")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.card)
                                    .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_step(WizardStep::BaselineCapture);
                                        cx.notify();
                                    }))
                                    .child("← Back"),
                            )
                            .child(div().text_xs().text_color(p.muted).child(format!(
                                "{sel_worlds} of {tot_worlds} world(s) · {sel_data} data item(s) selected"
                            ))),
                    )
                    .child(
                        div()
                            .id("to-step3")
                            .when(name_ok, |el| el.cursor_pointer())
                            .px_4()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(if name_ok { p.primary_bg } else { p.border })
                            .bg(if name_ok { p.primary_bg } else { p.card })
                            .when(name_ok, |el| el.hover(|s| s.bg(p.primary_hover)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if name_ok { p.primary_fg } else { p.muted })
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(ref mut pl) = this.plan {
                                    pl.new_instance_name = pl.new_instance_name.trim().to_string();
                                    if let Some(err) = validate_instance_name(pl) {
                                        this.error_banner = Some(err);
                                        this.name_input_focus.focus(window, cx);
                                        cx.notify();
                                        return;
                                    }
                                }
                                this.error_banner = None;
                                this.set_step(WizardStep::SmartSettings);
                                cx.notify();
                            }))
                            .child(format!(
                                "Review Smart Settings ({keeping_cnt} keeping yours, {kb_cnt} keybindings, {conflict_cnt} conflicts) →"
                            )),
                    )
            }
            WizardStep::SmartSettings => {
                let (new_name, keeping_cnt, kb_cnt, conflict_cnt) = match &self.plan {
                    Some(pl) => (
                        pl.new_instance_name.clone(),
                        pl.applied_user_setting_count(),
                        pl.keybinding_change_count(),
                        pl.conflict_count(),
                    ),
                    None => ("GTNH-Upgraded".into(), 0, 0, 0),
                };

                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_5()
                    .py_3()
                    .bg(p.surface)
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .id("back-to-step2")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.card)
                                    .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_step(WizardStep::MigrationOverview);
                                        cx.notify();
                                    }))
                                    .child("← Back"),
                            )
                            .child(div().text_xs().text_color(p.muted).child(format!(
                                "Keeping {keeping_cnt} of your settings ({kb_cnt} keybindings) · {conflict_cnt} conflicts"
                            ))),
                    )
                    .child(
                        div()
                            .id("exec-upgrade-btn")
                            .cursor_pointer()
                            .px_4()
                            .py_2()
                            .rounded_md()
                            .bg(p.primary_bg)
                            .hover(|s| s.bg(p.primary_hover))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.primary_fg)
                            .on_click(cx.listener(|this, _, _, cx| this.start_execution(cx)))
                            .child(format!("Create `{new_name}` →")),
                    )
            }
            WizardStep::ExecuteAndVerify => {
                let running = self.busy_status.is_some();
                let done = self.receipt.is_some();

                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_5()
                    .py_3()
                    .bg(p.surface)
                    .border_t_1()
                    .border_color(p.border)
                    .map(|footer| {
                        if running {
                            footer
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.muted)
                                        .child("Upgrade in progress — temporary files are cleaned up automatically if cancelled."),
                                )
                                .child(
                                    div()
                                        .id("footer-cancel-exec-btn")
                                        .cursor_pointer()
                                        .px_3()
                                        .py_2()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(p.danger_fg)
                                        .bg(p.danger_tint)
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.danger_fg)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(ref c) = this.cancel_token {
                                                c.cancel();
                                            }
                                            this.busy_status = Some(
                                                "Cancelling upgrade and cleaning up temporary files..."
                                                    .into(),
                                            );
                                            cx.notify();
                                        }))
                                        .child("Cancel Upgrade"),
                                )
                        } else if done {
                            footer
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.success_fg)
                                        .child("✓ Upgrade complete — your old instance remains untouched."),
                                )
                                .child(
                                    div()
                                        .id("next-cleanup-btn")
                                        .cursor_pointer()
                                        .px_4()
                                        .py_2()
                                        .rounded_md()
                                        .bg(p.primary_bg)
                                        .hover(|s| s.bg(p.primary_hover))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.primary_fg)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.enter_cleanup_step(cx);
                                        }))
                                        .child("Next: Cleanup →"),
                                )
                        } else {
                            footer
                                .child(
                                    div()
                                        .id("back-from-cancelled-exec")
                                        .cursor_pointer()
                                        .px_3()
                                        .py_2()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(p.border)
                                        .bg(p.card)
                                        .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.fg)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_step(WizardStep::SmartSettings);
                                            cx.notify();
                                        }))
                                        .child("← Back to Smart Settings"),
                                )
                                .child(
                                    div()
                                        .id("retry-exec-btn")
                                        .cursor_pointer()
                                        .px_4()
                                        .py_2()
                                        .rounded_md()
                                        .bg(p.primary_bg)
                                        .hover(|s| s.bg(p.primary_hover))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.primary_fg)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.start_execution(cx);
                                        }))
                                        .child("Retry Upgrade →"),
                                )
                        }
                    })
            }
            WizardStep::Cleanup => {
                let (sel_count, sel_bytes) =
                    self.cleanup_selection_summary(CleanupScope::WizardStep);

                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_5()
                    .py_3()
                    .bg(p.surface)
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .id("back-from-cleanup-btn")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.card)
                                    .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_step(WizardStep::ExecuteAndVerify);
                                        cx.notify();
                                    }))
                                    .child("← Back"),
                            )
                            .child(div().text_xs().text_color(p.muted).child(if sel_count > 0 {
                                format!(
                                    "{sel_count} item(s) selected ({} to free)",
                                    format_size_bytes(sel_bytes)
                                )
                            } else {
                                "Keeping all cached files".to_string()
                            })),
                    )
                    .child(
                        div()
                            .id("finish-close-btn")
                            .cursor_pointer()
                            .px_4()
                            .py_2()
                            .rounded_md()
                            .bg(p.primary_bg)
                            .hover(|s| s.bg(p.primary_hover))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.primary_fg)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if sel_count > 0 {
                                    this.cleanup_and_close(cx);
                                } else {
                                    cx.quit();
                                }
                            }))
                            .child(if sel_count > 0 {
                                format!(
                                    "Delete Selected ({}) & Close",
                                    format_size_bytes(sel_bytes)
                                )
                            } else {
                                "Finish & Close".to_string()
                            }),
                    )
            }
        }
    }

    fn render_cleanup_info_banner(&self, title: &str) -> impl IntoElement {
        let p = self.theme;
        div()
            .flex_shrink_0()
            .w_full()
            .p_4()
            .rounded_md()
            .border_1()
            .border_color(p.accent_border)
            .bg(p.accent_tint)
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.fg)
                    .child(title.to_string()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(p.muted)
                    .child("Downloaded GTNH release archives, temporary baseline instances, and cached baselines are selected for cleanup by default. Uncheck any item you'd like to keep for future runs."),
            )
    }

    fn render_cleanup_items_panel(
        &self,
        scope: CleanupScope,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.theme;
        let items = self.cleanup_items(scope).to_vec();
        let item_count = items.len();
        let total_bytes: u64 = items.iter().map(|i| i.size_bytes).sum();
        let (scrollbar_id, scrollbar_kind, select_all_id, keep_all_id, list_id, item_id_prefix) =
            match scope {
                CleanupScope::WizardStep => (
                    "cleanup-list-scrollbar",
                    ActiveScrollbar::CleanupList,
                    "cleanup-select-all",
                    "cleanup-keep-all",
                    "cleanup-items-list",
                    "cleanup-item",
                ),
                CleanupScope::Modal => (
                    "cache-modal-list-scrollbar",
                    ActiveScrollbar::CacheModalList,
                    "cache-modal-select-all",
                    "cache-modal-keep-all",
                    "cache-modal-items-list",
                    "cache-modal-item",
                ),
            };
        let scroll_handle = self.scroll_handle_for(scrollbar_kind);
        let cleanup_scrollbar = if item_count > 0 {
            self.render_vertical_scrollbar(
                scrollbar_id,
                scrollbar_kind,
                Some((300.0, item_count as f32 * 78.0 + 16.0)),
                cx,
            )
        } else {
            None
        };

        if items.is_empty() {
            return div()
                .flex_shrink_0()
                .p_4()
                .rounded_md()
                .border_1()
                .border_color(p.border)
                .bg(p.card)
                .text_xs()
                .text_color(p.muted)
                .child("Nothing left to clean up — no cached release archives, temporary baseline instances, or cached baselines were found.");
        }

        div()
            .flex_1()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap_2()
            .overflow_hidden()
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.muted)
                            .child(format!(
                                "CACHED ARCHIVES & TEMPORARY FILES ({} total)",
                                format_size_bytes(total_bytes)
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id(select_all_id)
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(p.accent_fg)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        for item in this.cleanup_items_mut(scope) {
                                            item.selected = true;
                                        }
                                        cx.notify();
                                    }))
                                    .child("Select All"),
                            )
                            .child(div().text_xs().text_color(p.muted).child("·"))
                            .child(
                                div()
                                    .id(keep_all_id)
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(p.accent_fg)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        for item in this.cleanup_items_mut(scope) {
                                            item.selected = false;
                                        }
                                        cx.notify();
                                    }))
                                    .child("Keep All"),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .flex()
                    .rounded_md()
                    .border_1()
                    .border_color(p.border)
                    .bg(p.surface)
                    .overflow_hidden()
                    .child(
                        div()
                            .id(list_id)
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .min_h(px(0.0))
                            .overflow_y_scroll()
                            .track_scroll(scroll_handle)
                            .on_scroll(|_, _, cx| {
                                cx.stop_propagation();
                            })
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .children(items.into_iter().enumerate().map(|(idx, item)| {
                                let kind_badge = match item.kind {
                                    CleanupItemKind::CachedReleaseZip => "Cached .zip",
                                    CleanupItemKind::TempBaselineInstance => "Temp Baseline",
                                    CleanupItemKind::CachedBaselineBundle => "Cached Baseline",
                                };
                                let is_sel = item.selected;
                                div()
                                    .id((item_id_prefix, idx))
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .w_full()
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .px_3()
                                    .py_2p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if is_sel { p.danger_fg } else { p.border })
                                    .bg(if is_sel { p.danger_tint } else { p.card })
                                    .hover(|s| s.border_color(p.border_hover))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(entry) =
                                            this.cleanup_items_mut(scope).get_mut(idx)
                                        {
                                            entry.selected = !entry.selected;
                                            cx.notify();
                                        }
                                    }))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .flex()
                                            .items_center()
                                            .gap_3()
                                            .child(
                                                div()
                                                    .w(px(16.0))
                                                    .h(px(16.0))
                                                    .flex_shrink_0()
                                                    .rounded_sm()
                                                    .border_1()
                                                    .border_color(if is_sel {
                                                        p.danger_fg
                                                    } else {
                                                        p.border_hover
                                                    })
                                                    .bg(if is_sel {
                                                        p.danger_fg
                                                    } else {
                                                        p.surface
                                                    })
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_xs()
                                                    .text_color(p.primary_fg)
                                                    .child(if is_sel { "✓" } else { "" }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .overflow_hidden()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_0p5()
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .overflow_hidden()
                                                            .flex()
                                                            .items_center()
                                                            .gap_2()
                                                            .child(
                                                                div()
                                                                    .min_w(px(0.0))
                                                                    .overflow_hidden()
                                                                    .text_ellipsis()
                                                                    .text_xs()
                                                                    .font_weight(
                                                                        FontWeight::SEMIBOLD,
                                                                    )
                                                                    .text_color(p.fg)
                                                                    .child(item.label),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .px_1p5()
                                                                    .py_0p5()
                                                                    .rounded_sm()
                                                                    .border_1()
                                                                    .border_color(p.border)
                                                                    .bg(p.surface)
                                                                    .text_xs()
                                                                    .text_color(p.muted)
                                                                    .child(kind_badge),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .text_xs()
                                                            .text_color(p.muted)
                                                            .child(item.detail),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .overflow_hidden()
                                                            .text_ellipsis()
                                                            .text_xs()
                                                            .text_color(p.muted)
                                                            .child(item.path.display().to_string()),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.fg)
                                            .child(format_size_bytes(item.size_bytes)),
                                    )
                            })),
                    )
                    .when_some(cleanup_scrollbar, |el, bar| el.child(bar)),
            )
    }

    fn render_step6_cleanup(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap_3()
            .overflow_hidden()
            .child(self.render_cleanup_info_banner("Optional Cleanup"))
            .child(self.render_cleanup_items_panel(CleanupScope::WizardStep, cx))
    }

    fn render_cache_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let item_count = self.cache_modal_items.len();
        let total_bytes: u64 = self.cache_modal_items.iter().map(|i| i.size_bytes).sum();
        let (sel_count, sel_bytes) = self.cleanup_selection_summary(CleanupScope::Modal);
        let is_busy = self.is_operation_busy();
        let can_delete = sel_count > 0 && !is_busy;

        div()
            .id("cache-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(p.backdrop)
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.close_cache_modal(cx)),
            )
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("cache-modal-card")
                    .w(px(760.0))
                    .max_w(relative(0.95))
                    .h(px(560.0))
                    .max_h(relative(0.90))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded_lg()
                    .border_1()
                    .border_color(p.border_hover)
                    .bg(p.bg)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_4()
                            .py_3()
                            .bg(p.surface)
                            .border_b_1()
                            .border_color(p.border)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.fg)
                                            .child("Cache Cleanup"),
                                    )
                                    .child(div().text_xs().text_color(p.muted).child(format!(
                                        "{} used across {} item(s)",
                                        format_size_bytes(total_bytes),
                                        item_count
                                    ))),
                            )
                            .child(
                                div()
                                    .id("cache-modal-close-x")
                                    .cursor_pointer()
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.card)
                                    .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                                    .text_xs()
                                    .text_color(p.fg)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.close_cache_modal(cx)),
                                    )
                                    .child("✕"),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .min_w(px(0.0))
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .overflow_hidden()
                            .child(self.render_cleanup_info_banner("Manage Cached Files"))
                            .when(is_busy, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_3()
                                        .py_2()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(p.warn_fg)
                                        .bg(p.warn_tint)
                                        .text_xs()
                                        .text_color(p.warn_fg)
                                        .child("An operation is currently running. Wait for it to finish before deleting cached files."),
                                )
                            })
                            .when_some(self.cache_modal_status.clone(), |el, status| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_3()
                                        .py_2()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(p.success_border)
                                        .bg(p.success_tint)
                                        .text_xs()
                                        .text_color(p.success_fg)
                                        .child(status),
                                )
                            })
                            .when_some(self.cache_modal_error.clone(), |el, err| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_3()
                                        .py_2()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(p.danger_fg)
                                        .bg(p.danger_tint)
                                        .text_xs()
                                        .text_color(p.danger_fg)
                                        .child(err),
                                )
                            })
                            .child(self.render_cleanup_items_panel(CleanupScope::Modal, cx)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_4()
                            .py_3()
                            .bg(p.surface)
                            .border_t_1()
                            .border_color(p.border)
                            .child(div().text_xs().text_color(p.muted).child(if sel_count > 0 {
                                format!(
                                    "{sel_count} item(s) selected ({} to free)",
                                    format_size_bytes(sel_bytes)
                                )
                            } else if item_count == 0 {
                                "Cache is empty".to_string()
                            } else {
                                "No items selected".to_string()
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("cache-modal-close-btn")
                                            .cursor_pointer()
                                            .px_3()
                                            .py_2()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(p.border)
                                            .bg(p.card)
                                            .hover(|s| {
                                                s.bg(p.card_hover).border_color(p.border_hover)
                                            })
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.fg)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.close_cache_modal(cx)
                                            }))
                                            .child("Close"),
                                    )
                                    .child(
                                        div()
                                            .id("cache-modal-delete-btn")
                                            .px_4()
                                            .py_2()
                                            .rounded_md()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .when(can_delete, |el| {
                                                el.cursor_pointer()
                                                    .bg(p.primary_bg)
                                                    .hover(|s| s.bg(p.primary_hover))
                                                    .text_color(p.primary_fg)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.execute_cache_modal_cleanup(cx)
                                                    }))
                                            })
                                            .when(!can_delete, |el| {
                                                el.border_1()
                                                    .border_color(p.border)
                                                    .bg(p.card)
                                                    .text_color(p.muted)
                                            })
                                            .child(if sel_count > 0 {
                                                format!(
                                                    "Delete Selected ({})",
                                                    format_size_bytes(sel_bytes)
                                                )
                                            } else {
                                                "Delete Selected".to_string()
                                            }),
                                    ),
                            ),
                    ),
            )
    }

    fn handle_instance_name_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ref mut plan) = self.plan else {
            return;
        };
        let ks = &event.keystroke;
        let cmd_or_ctrl = ks.modifiers.platform || ks.modifiers.control;

        match ks.key.as_str() {
            "backspace" => {
                if cmd_or_ctrl {
                    plan.new_instance_name.clear();
                } else {
                    plan.new_instance_name.pop();
                }
                cx.notify();
            }
            "escape" | "enter" => {
                window.blur(cx);
                cx.notify();
            }
            "v" if cmd_or_ctrl => {
                if let Some(clip) = cx.read_from_clipboard()
                    && let Some(text) = clip.text()
                {
                    for ch in text.chars() {
                        if !ch.is_control()
                            && !matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                        {
                            plan.new_instance_name.push(ch);
                        }
                    }
                    cx.notify();
                }
            }
            _ if !cmd_or_ctrl && !ks.modifiers.alt => {
                if let Some(ref ch_str) = ks.key_char {
                    let mut changed = false;
                    for ch in ch_str.chars() {
                        if !ch.is_control()
                            && !matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                        {
                            plan.new_instance_name.push(ch);
                            changed = true;
                        }
                    }
                    if changed {
                        cx.notify();
                    }
                }
            }
            _ => {}
        }
    }

    fn render_step2_overview(
        &self,
        plan: &UpgradePlan,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.theme;
        let name_focused = self.name_input_focus.is_focused(window);
        let name_error = validate_instance_name(plan);
        let suggested_name = if name_error.is_some() {
            Some(suggest_unique_instance_name(
                &plan.output_parent_dir,
                &plan.new_instance_name,
                &plan.target.version_label(),
            ))
        } else {
            None
        };
        let preview_path = plan
            .output_parent_dir
            .join(plan.new_instance_name.trim())
            .display()
            .to_string();

        let world_rows = plan.worlds.iter().enumerate().map(|(idx, w)| {
            let checked = w.selected;
            let total_mb = (w.world_size_bytes + w.companion_size_bytes) as f64 / (1024.0 * 1024.0);
            div()
                .id(("world-toggle", idx))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(if checked { p.accent_border } else { p.border })
                .bg(if checked { p.accent_tint } else { p.card })
                .hover(|s| s.border_color(p.border_hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(ref mut pl) = this.plan
                        && let Some(world) = pl.worlds.get_mut(idx)
                    {
                        world.selected = !world.selected;
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .child(checkbox_pill(checked, p))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.fg)
                                        .child(format!(
                                            "{} (saves/{})",
                                            w.display_name, w.folder_name
                                        )),
                                )
                                .child(
                                    div().text_xs().text_color(p.muted).child(
                                        "Includes coupled JourneyMap SP tiles & local NEI bookmarks",
                                    ),
                                ),
                        ),
                )
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .border_1()
                        .border_color(p.border)
                        .text_xs()
                        .text_color(p.muted)
                        .child(format!("{} · {:.1} MB", w.game_mode, total_mb)),
                )
        })
        .collect::<Vec<_>>();

        let data_rows = plan
            .data_actions
            .iter()
            .enumerate()
            .map(|(idx, act)| {
                let checked = act.enabled;
                let mb = act.size_bytes as f64 / (1024.0 * 1024.0);
                div()
                    .id(("data-toggle", idx))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(p.border)
                    .bg(p.card)
                    .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(ref mut pl) = this.plan
                            && let Some(a) = pl.data_actions.get_mut(idx)
                        {
                            a.enabled = !a.enabled;
                            if let DataActionKind::Backups(ref mut pol) = a.kind {
                                *pol = if a.enabled {
                                    BackupsPolicy::ReflinkOrCopy
                                } else {
                                    BackupsPolicy::Skip
                                };
                            }
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .child(checkbox_pill(checked, p))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.fg)
                                    .child(format!("{} — {}", act.rel_path, act.description)),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child(format!("{mb:.1} MB")),
                    )
            })
            .collect::<Vec<_>>();

        let world_count = plan.worlds.len();
        let data_count = plan.data_actions.len();
        const WORLDS_MAX_H: f32 = 152.0;
        let worlds_scrollbar = if world_count > 0 {
            self.render_vertical_scrollbar(
                "worlds-list-scrollbar",
                ActiveScrollbar::WorldsList,
                Some((WORLDS_MAX_H, world_count as f32 * 52.0 + 16.0)),
                cx,
            )
        } else {
            None
        };
        let worlds_has_bar = worlds_scrollbar.is_some();
        let data_scrollbar = if data_count > 0 {
            self.render_vertical_scrollbar(
                "data-list-scrollbar",
                ActiveScrollbar::DataList,
                Some((180.0, data_count as f32 * 38.0 + 16.0)),
                cx,
            )
        } else {
            None
        };

        div()
            .size_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap_3()
            .overflow_hidden()
            .children(plan.version_warnings.iter().map(|w| {
                div()
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(p.warn_fg)
                    .bg(p.warn_tint)
                    .text_xs()
                    .text_color(p.warn_fg)
                    .child(format!("[{}] {}", w.code, w.message))
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .child("New Instance Name"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("new-instance-name-input")
                                    .track_focus(&self.name_input_focus)
                                    .cursor_text()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if name_error.is_some() {
                                        p.danger_fg
                                    } else if name_focused {
                                        p.accent_border
                                    } else {
                                        p.border
                                    })
                                    .bg(p.card)
                                    .hover(|s| s.border_color(p.border_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, window, cx| {
                                            this.name_input_focus.focus(window, cx);
                                            cx.notify();
                                        }),
                                    )
                                    .on_key_down(
                                        cx.listener(Self::handle_instance_name_key_down),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .text_sm()
                                            .text_color(if plan.new_instance_name.is_empty() {
                                                p.muted
                                            } else {
                                                p.fg
                                            })
                                            .child(if plan.new_instance_name.is_empty() {
                                                "Click and type a name for the new instance..."
                                                    .to_string()
                                            } else {
                                                plan.new_instance_name.clone()
                                            })
                                            .when(name_focused, |el| {
                                                el.child(
                                                    div()
                                                        .w(px(1.5))
                                                        .h(px(14.0))
                                                        .ml(px(1.0))
                                                        .bg(p.accent_fg),
                                                )
                                            }),
                                    )
                                    .when(!plan.new_instance_name.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .id("clear-instance-name-btn")
                                                .cursor_pointer()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .text_xs()
                                                .text_color(p.muted)
                                                .hover(|s| s.bg(p.card_hover).text_color(p.fg))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    if let Some(ref mut pl) = this.plan {
                                                        pl.new_instance_name.clear();
                                                    }
                                                    this.name_input_focus.focus(window, cx);
                                                    cx.notify();
                                                }))
                                                .child("✕"),
                                        )
                                    }),
                            )
                            .when_some(suggested_name, |el, sug| {
                                let sug_for_click = sug.clone();
                                el.child(
                                    div()
                                        .id("use-suggested-name-btn")
                                        .cursor_pointer()
                                        .flex_shrink_0()
                                        .px_3()
                                        .py_2()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(p.accent_border)
                                        .bg(p.accent_tint)
                                        .hover(|s| s.bg(p.accent_tint_hover))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.accent_fg)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(ref mut pl) = this.plan {
                                                pl.new_instance_name = sug_for_click.clone();
                                            }
                                            this.error_banner = None;
                                            cx.notify();
                                        }))
                                        .child(format!("Use `{sug}`")),
                                )
                            }),
                    )
                    .child(if let Some(ref err) = name_error {
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.danger_fg)
                            .child(format!("⚠ {err}"))
                    } else {
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child(format!("Destination: {preview_path}"))
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .child("Single-Player Worlds (Uncheck test/abandoned saves to skip)"),
                    )
                    .child(if world_count == 0 {
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.surface)
                            .text_xs()
                            .text_color(p.muted)
                            .child("No single-player worlds found in this instance.")
                    } else {
                        div()
                            .flex()
                            .w_full()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.surface)
                            .overflow_hidden()
                            .when(worlds_has_bar, |el| el.h(px(WORLDS_MAX_H)))
                            .child(
                                div()
                                    .id("worlds-list")
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .max_h(px(WORLDS_MAX_H))
                                    .overflow_y_scroll()
                                    .track_scroll(&self.worlds_scroll_handle)
                                    .on_scroll(|_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .p_2()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .children(world_rows),
                            )
                            .when_some(worlds_scrollbar, |el, bar| el.child(bar))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .child("Maps, Prospecting Caches & Resource Packs"),
                    )
                    .child(if data_count == 0 {
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.surface)
                            .text_xs()
                            .text_color(p.muted)
                            .child("No maps, prospecting caches, or resource packs detected.")
                    } else {
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .flex()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.surface)
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("data-items-list")
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .h_full()
                                    .min_h(px(0.0))
                                    .overflow_y_scroll()
                                    .track_scroll(&self.data_scroll_handle)
                                    .on_scroll(|_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .p_2()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .children(data_rows),
                            )
                            .when_some(data_scrollbar, |el, bar| el.child(bar))
                    }),
            )
            .when_some(plan.default_server_list.clone(), |el, dsl| {
                let checked = dsl.disable_in_target;
                el.child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.fg)
                                .child("Client Mod Adjustments"),
                        )
                        .child(
                            div()
                                .id("toggle-default-server-list")
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .border_1()
                                .border_color(if checked { p.accent_border } else { p.border })
                                .bg(if checked { p.accent_tint } else { p.card })
                                .hover(|s| s.border_color(p.border_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(ref mut pl) = this.plan
                                        && let Some(ref mut d) = pl.default_server_list
                                    {
                                        d.disable_in_target = !d.disable_in_target;
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2p5()
                                        .child(checkbox_pill(checked, p))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(p.fg)
                                                        .child("Disable DefaultServerList mod in upgraded instance"),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(p.muted)
                                                        .child(format!(
                                                            "{} — prevents re-adding the public GTNH server list",
                                                            dsl.reason
                                                        )),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(if checked { p.success_tint } else { p.surface })
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if checked { p.success_fg } else { p.muted })
                                        .child(if checked { "Will Disable" } else { "Keep Enabled" }),
                                ),
                        ),
                )
            })
    }

    fn render_step3_settings(
        &self,
        plan: &UpgradePlan,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.theme;
        let filter = self.diff_filter;

        let total_detected: usize = plan.setting_diffs.iter().map(|f| f.changes.len()).sum();
        let old_ver_col = match plan.source.gtnh_version.as_deref() {
            Some(v) if !v.is_empty() => format!("{v} Default"),
            _ => "Old Default".to_string(),
        };
        let target_ver_short = plan.target.version_label();
        let new_ver_col = format!("{target_ver_short} Default (Click to Use)");

        let pills = [
            (DiffFilter::All, format!("All Changes ({total_detected})")),
            (
                DiffFilter::KeybindingsOnly,
                format!("Keybindings ({})", plan.keybinding_change_count()),
            ),
            (
                DiffFilter::UserTweaks,
                format!("Keeping Yours ({})", plan.applied_user_setting_count()),
            ),
            (
                DiffFilter::ConflictsOnly,
                format!("Pack Conflicts ({})", plan.conflict_count()),
            ),
        ];

        let mut flat_rows = Vec::new();
        for (f_idx, file_plan) in plan.setting_diffs.iter().enumerate() {
            for (c_idx, change) in file_plan.changes.iter().enumerate() {
                let is_keybind =
                    options_txt::is_keybinding_setting(&file_plan.rel_path, &change.key);
                let keep_in_filter = match filter {
                    DiffFilter::All => true,
                    DiffFilter::KeybindingsOnly => is_keybind,
                    DiffFilter::ConflictsOnly => {
                        matches!(change.disposition, MergeDisposition::Conflict(_))
                    }
                    DiffFilter::UserTweaks => change.disposition.should_apply_user(),
                };
                if keep_in_filter {
                    flat_rows.push((
                        f_idx,
                        c_idx,
                        file_plan.rel_path.clone(),
                        change.clone(),
                        is_keybind,
                    ));
                }
            }
        }

        let is_empty = flat_rows.is_empty();
        let settings_row_count = flat_rows.len();
        let settings_scrollbar = self.render_vertical_scrollbar(
            "smart-settings-scrollbar",
            ActiveScrollbar::SmartSettings,
            Some((360.0, settings_row_count as f32 * 52.0)),
            cx,
        );
        let has_settings_bar = settings_scrollbar.is_some();

        div()
            .size_full()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(p.border)
                    .bg(p.surface)
                    .text_xs()
                    .text_color(p.muted)
                    .child(format!(
                        "Each row compares your customized setting against GTNH {target_ver_short}'s clean default. The highlighted box with the ✓ checkmark is the value that will be written to your new instance—click either value box to switch."
                    )),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1p5()
                            .children(pills.into_iter().enumerate().map(|(idx, (f, label))| {
                                let active = filter == f;
                                div()
                                    .id(("filter-pill", idx))
                                    .cursor_pointer()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(if active { p.accent_border } else { p.border })
                                    .bg(if active { p.accent_tint } else { p.card })
                                    .hover(|s| s.border_color(p.border_hover))
                                    .text_xs()
                                    .font_weight(if active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if active { p.accent_fg } else { p.muted })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.diff_filter = f;
                                        this.settings_scroll_handle
                                            .set_offset(point(px(0.0), px(0.0)));
                                        this.scroll_layout_dirty = true;
                                        cx.notify();
                                    }))
                                    .child(label)
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .rounded_md()
                    .border_1()
                    .border_color(p.border)
                    .bg(p.surface)
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .pl_3()
                            .pr(if has_settings_bar {
                                px(26.0)
                            } else {
                                px(12.0)
                            })
                            .py_2()
                            .border_b_1()
                            .border_color(p.border)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.muted)
                            .child(div().flex_1().child("Setting"))
                            .child(div().w(px(110.0)).child(old_ver_col))
                            .child(div().w(px(195.0)).child("Your Value (Click to Keep)"))
                            .child(div().w(px(195.0)).child(new_ver_col)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .flex()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("smart-settings-scroll-list")
                                    .flex_1()
                                    .h_full()
                                    .min_h(px(0.0))
                                    .overflow_y_scroll()
                                    .track_scroll(&self.settings_scroll_handle)
                                    .when(is_empty, |el| {
                                        el.child(
                                            div()
                                                .px_4()
                                                .py_6()
                                                .bg(p.card)
                                                .text_xs()
                                                .text_color(p.muted)
                                                .child("No settings match the selected filter."),
                                        )
                                    })
                                    .children(flat_rows.into_iter().enumerate().map(
                                        |(row_id, (f_idx, c_idx, rel_path, ch, is_keybind))| {
                                            let apply = ch.disposition.should_apply_user();
                                            let (title, raw_key_sub) =
                                                options_txt::friendly_setting_title(&rel_path, &ch.key);
                                            let subtitle = match raw_key_sub {
                                                Some(rk) => format!("{rel_path} · {rk}"),
                                                None => rel_path.clone(),
                                            };

                                            let old_s = ch
                                                .old_baseline
                                                .as_ref()
                                                .map(|v| {
                                                    options_txt::format_setting_value_for_ui(
                                                        &rel_path, &ch.key, v,
                                                    )
                                                })
                                                .unwrap_or_else(|| "Not in .zip".into());
                                            let yours_s = options_txt::format_setting_value_for_ui(
                                                &rel_path,
                                                &ch.key,
                                                &ch.effective_user_value,
                                            );
                                            let new_s = ch
                                                .new_default
                                                .as_ref()
                                                .map(|v| {
                                                    options_txt::format_setting_value_for_ui(
                                                        &rel_path, &ch.key, v,
                                                    )
                                                })
                                                .unwrap_or_else(|| "1st-boot default".into());

                                            let inline_reason: Option<(
                                                &'static str,
                                                Rgba,
                                                Rgba,
                                            )> = match ch.disposition {
                                                MergeDisposition::Conflict(_) => Some((
                                                    "Pack Also Changed",
                                                    p.warn_fg,
                                                    p.warn_tint,
                                                )),
                                                _ if is_keybind => {
                                                    Some(("Keybind", p.accent_fg, p.accent_tint))
                                                }
                                                _ => None,
                                            };

                                            div()
                                                .id(("diff-row", row_id))
                                                .flex()
                                                .items_center()
                                                .gap_2p5()
                                                .px_3()
                                                .py_2()
                                                .bg(p.card)
                                                .border_b_1()
                                                .border_color(p.border)
                                                .text_xs()
                                                .child(
                                                    div()
                                                        .id(("diff-row-info", row_id))
                                                        .cursor_pointer()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .flex()
                                                        .items_center()
                                                        .gap_2p5()
                                                        .overflow_hidden()
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if let Some(ref mut pl) = this.plan
                                                                    && let Some(fp) = pl
                                                                        .setting_diffs
                                                                        .get_mut(f_idx)
                                                                    && let Some(item) =
                                                                        fp.changes.get_mut(c_idx)
                                                                {
                                                                    let next = !item
                                                                        .disposition
                                                                        .should_apply_user();
                                                                    item.disposition
                                                                        .set_choice(next);
                                                                }
                                                                cx.notify();
                                                            },
                                                        ))
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w(px(0.0))
                                                                .flex()
                                                                .flex_col()
                                                                .gap_0p5()
                                                                .overflow_hidden()
                                                                .child(
                                                                    div()
                                                                        .w_full()
                                                                        .overflow_hidden()
                                                                        .flex()
                                                                        .items_center()
                                                                        .gap_2()
                                                                        .child(
                                                                            div()
                                                                                .min_w(px(0.0))
                                                                                .overflow_hidden()
                                                                                .text_ellipsis()
                                                                                .text_color(p.fg)
                                                                                .font_weight(
                                                                                    FontWeight::MEDIUM,
                                                                                )
                                                                                .child(title),
                                                                        )
                                                                        .when_some(
                                                                            inline_reason,
                                                                            |el,
                                                                             (
                                                                                tag,
                                                                                tag_fg,
                                                                                tag_bg,
                                                                            )| {
                                                                                el.child(
                                                                                    div()
                                                                                        .flex_shrink_0()
                                                                                        .px_1p5()
                                                                                        .py_0p5()
                                                                                        .rounded_sm()
                                                                                        .bg(tag_bg)
                                                                                        .text_color(
                                                                                            tag_fg,
                                                                                        )
                                                                                        .child(tag),
                                                                                )
                                                                            },
                                                                        ),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .w_full()
                                                                        .overflow_hidden()
                                                                        .text_ellipsis()
                                                                        .text_color(p.muted)
                                                                        .child(subtitle),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .w(px(110.0))
                                                                .overflow_hidden()
                                                                .text_ellipsis()
                                                                .text_color(p.muted)
                                                                .child(old_s),
                                                        ),
                                                )
                                                .child(
                                                    value_choice_box(
                                                        ("pick-yours", row_id),
                                                        yours_s,
                                                        apply,
                                                        true,
                                                        p,
                                                    )
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            if let Some(ref mut pl) = this.plan
                                                                && let Some(fp) =
                                                                    pl.setting_diffs.get_mut(f_idx)
                                                                && let Some(item) =
                                                                    fp.changes.get_mut(c_idx)
                                                            {
                                                                item.disposition.set_choice(true);
                                                            }
                                                            cx.notify();
                                                        },
                                                    )),
                                                )
                                                .child(
                                                    value_choice_box(
                                                        ("pick-new", row_id),
                                                        new_s,
                                                        !apply,
                                                        false,
                                                        p,
                                                    )
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            if let Some(ref mut pl) = this.plan
                                                                && let Some(fp) =
                                                                    pl.setting_diffs.get_mut(f_idx)
                                                                && let Some(item) =
                                                                    fp.changes.get_mut(c_idx)
                                                            {
                                                                item.disposition.set_choice(false);
                                                            }
                                                            cx.notify();
                                                        },
                                                    )),
                                                )
                                        },
                                    )),
                            )
                            .when_some(settings_scrollbar, |el, bar| el.child(bar)),
                    ),
            )
    }

    fn render_step4_execute(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let spin = self.spinner_glyph();
        let elapsed = self.elapsed_label();
        let shuttle_left = self.indeterminate_bar_offset();
        let stage_idx = self.exec_stage_idx;

        let stages = [
            "Set up clean GTNH base instance",
            "Copy selected worlds, maps & resource packs",
            "Apply your settings & keybindings",
            "Verify & finalize new instance",
        ];

        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap_3()
            .when_some(self.busy_status.clone(), |el, msg| {
                let pct_opt = self.progress_ratio.and_then(|(cur, tot)| {
                    if tot > 0 {
                        Some((cur as f32 / tot as f32).clamp(0.0, 1.0))
                    } else {
                        None
                    }
                });
                let detail_line = self
                    .progress_detail
                    .clone()
                    .unwrap_or_else(|| "Working...".to_string());

                el.child(
                    div()
                        .p_4()
                        .rounded_md()
                        .border_1()
                        .border_color(p.accent_border)
                        .bg(p.card)
                        .flex()
                        .flex_col()
                        .gap_3()
                        // Top status header + elapsed timer + cancel button
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2p5()
                                        .child(
                                            div()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_full()
                                                .bg(p.accent_tint_hover)
                                                .text_xs()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(p.accent_fg)
                                                .child(format!("{spin} UPGRADING")),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.fg)
                                                .child(msg),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2p5()
                                        .when_some(elapsed, |row, t| {
                                            row.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(p.muted)
                                                    .child(format!("Elapsed {t}")),
                                            )
                                        })
                                        .child(
                                            div()
                                                .id("cancel-exec-btn")
                                                .cursor_pointer()
                                                .px_3()
                                                .py_1()
                                                .rounded_md()
                                                .border_1()
                                                .border_color(p.danger_fg)
                                                .bg(p.danger_tint)
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.danger_fg)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(ref c) = this.cancel_token {
                                                        c.cancel();
                                                    }
                                                    this.busy_status = Some(
                                                        "Cancelling upgrade and cleaning up temporary files..."
                                                            .into(),
                                                    );
                                                    cx.notify();
                                                }))
                                                .child("Cancel Upgrade"),
                                        ),
                                ),
                        )
                        // Visual progress bar (determinate fill when percentage known, animated shuttle otherwise)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(10.0))
                                        .rounded_full()
                                        .bg(p.bg)
                                        .border_1()
                                        .border_color(p.border)
                                        .overflow_hidden()
                                        .relative()
                                        .map(|bar| match pct_opt {
                                            Some(frac) => bar.child(
                                                div()
                                                    .h_full()
                                                    .w(relative(frac.max(0.02)))
                                                    .rounded_full()
                                                    .bg(p.primary_bg),
                                            ),
                                            None => bar.child(
                                                div()
                                                    .absolute()
                                                    .top(px(0.0))
                                                    .bottom(px(0.0))
                                                    .left(relative(shuttle_left))
                                                    .w(relative(0.28))
                                                    .rounded_full()
                                                    .bg(p.primary_bg),
                                            ),
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .text_xs()
                                        .child(div().text_color(p.muted).child(detail_line))
                                        .when_some(pct_opt, |row, frac| {
                                            row.child(
                                                div()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(p.accent_fg)
                                                    .child(format!("{:.0}%", frac * 100.0)),
                                            )
                                        }),
                                ),
                        )
                        // 4-Stage upgrade milestone checklist
                        .child(
                            div()
                                .pt_2()
                                .border_t_1()
                                .border_color(p.border)
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .children(stages.into_iter().enumerate().map(|(idx, label)| {
                                    let is_done = idx < stage_idx;
                                    let is_active = idx == stage_idx;
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .text_xs()
                                        .child(
                                            div()
                                                .w(px(16.0))
                                                .h(px(16.0))
                                                .rounded_full()
                                                .border_1()
                                                .border_color(if is_done {
                                                    p.success_border
                                                } else if is_active {
                                                    p.accent_border
                                                } else {
                                                    p.border_hover
                                                })
                                                .bg(if is_done {
                                                    p.success_solid
                                                } else if is_active {
                                                    p.accent_tint_hover
                                                } else {
                                                    p.surface
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(if is_done {
                                                    p.primary_fg
                                                } else if is_active {
                                                    p.accent_fg
                                                } else {
                                                    p.muted
                                                })
                                                .child(if is_done {
                                                    SharedString::from("✓")
                                                } else if is_active {
                                                    SharedString::from(spin)
                                                } else {
                                                    SharedString::from("")
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_color(if is_done {
                                                    p.fg
                                                } else if is_active {
                                                    p.accent_fg
                                                } else {
                                                    p.muted
                                                })
                                                .font_weight(if is_active {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .child(label),
                                        )
                                })),
                        ),
                )
            })
            .when_some(self.receipt.clone(), |el, r| {
                let total_files = r.used_cow_reflinks + r.copied_files;
                el.child(
                    div()
                        .px_4()
                        .py_4()
                        .rounded_md()
                        .border_1()
                        .border_color(p.success_border)
                        .bg(p.card)
                        .flex()
                        .flex_col()
                        .gap_2p5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.success_fg)
                                .child(format!("✓ New GTNH {} Instance Ready", r.target_version)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.fg)
                                .child(format!("Location: {}", r.new_instance_dir.display())),
                        )
                        .child(div().text_xs().text_color(p.muted).child(format!(
                            "Worlds migrated: {} · Settings applied: {} · Files transferred: {}{}",
                            r.migrated_worlds.len(),
                            r.applied_settings_count,
                            total_files,
                            if r.disabled_default_server_list {
                                " · DefaultServerList disabled"
                            } else {
                                ""
                            }
                        ))),
                )
            })
    }
}

fn radio_dot(selected: bool, p: Palette) -> impl IntoElement {
    div()
        .w(px(16.0))
        .h(px(16.0))
        .rounded_full()
        .border_1()
        .border_color(if selected {
            p.primary_bg
        } else {
            p.border_hover
        })
        .bg(if selected { p.primary_bg } else { p.surface })
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(p.primary_fg)
        .child(if selected {
            SharedString::from("✓")
        } else {
            SharedString::from("")
        })
}

fn checkbox_pill(checked: bool, p: Palette) -> impl IntoElement {
    div()
        .w(px(16.0))
        .h(px(16.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(if checked {
            p.primary_bg
        } else {
            p.border_hover
        })
        .bg(if checked { p.primary_bg } else { p.surface })
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .text_color(p.primary_fg)
        .child(if checked {
            SharedString::from("✓")
        } else {
            SharedString::from("")
        })
}

fn value_choice_box(
    id: impl Into<ElementId>,
    value_text: String,
    selected: bool,
    is_yours: bool,
    p: Palette,
) -> Stateful<Div> {
    let solid = if is_yours {
        p.success_solid
    } else {
        p.primary_bg
    };
    let active_border = if is_yours {
        p.success_border
    } else {
        p.accent_border
    };
    let active_bg = if is_yours {
        p.success_tint
    } else {
        p.accent_tint_hover
    };
    let active_bg_hover = if is_yours {
        p.success_tint_hover
    } else {
        p.accent_tint_hover
    };
    let active_tag = if is_yours { "KEEP" } else { "USE" };

    let base = div()
        .id(id)
        .cursor_pointer()
        .w(px(195.0))
        .px_2p5()
        .py_1p5()
        .rounded_md()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .overflow_hidden();

    let styled = if selected {
        base.border_2()
            .border_color(active_border)
            .bg(active_bg)
            .hover(move |s| s.bg(active_bg_hover))
    } else {
        base.border_1()
            .border_color(p.border)
            .bg(p.surface)
            .opacity(0.62)
            .hover(move |s| s.opacity(1.0).bg(p.card_hover).border_color(p.border_hover))
    };

    styled
        .child(
            div()
                .flex_1()
                .flex()
                .items_center()
                .gap_2()
                .overflow_hidden()
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(16.0))
                        .h(px(16.0))
                        .rounded_full()
                        .border_1()
                        .border_color(if selected { solid } else { p.border_hover })
                        .bg(if selected { solid } else { p.bg })
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.primary_fg)
                        .child(if selected {
                            SharedString::from("✓")
                        } else {
                            SharedString::from("")
                        }),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .text_color(if selected { p.fg } else { p.muted })
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .child(value_text),
                ),
        )
        .when(selected, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(solid)
                    .text_color(p.primary_fg)
                    .font_weight(FontWeight::BOLD)
                    .child(active_tag),
            )
        })
}

fn validate_instance_name(plan: &UpgradePlan) -> Option<String> {
    let trimmed = plan.new_instance_name.trim();
    if trimmed.is_empty() {
        return Some("Instance name cannot be empty.".into());
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains('/') || trimmed.contains('\\') {
        return Some("Instance name cannot contain path separators.".into());
    }
    let dest = plan.output_parent_dir.join(trimmed);
    if dest.exists() {
        return Some(format!(
            "A folder named `{trimmed}` already exists at {}. Choose a different name.",
            dest.display()
        ));
    }
    None
}

fn suggest_unique_instance_name(parent: &Path, current: &str, target_ver: &str) -> String {
    let trimmed = current.trim();
    let base = if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        format!("GTNH-{target_ver}")
    } else {
        trimmed.to_string()
    };
    if !parent.join(&base).exists() {
        return base;
    }
    for n in 2..=999 {
        let cand = format!("{base}-{n}");
        if !parent.join(&cand).exists() {
            return cand;
        }
    }
    format!("{base}-new")
}

fn format_size_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

impl Render for UpgradeWizardApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let vp = window.viewport_size();
        if self.last_viewport_size != Some(vp) {
            self.last_viewport_size = Some(vp);
            self.scroll_layout_dirty = true;
        }
        if self.scroll_layout_dirty {
            self.scroll_layout_dirty = false;
            window.on_next_frame(|win, _cx| win.refresh());
        }

        let source_instance_count = self.discovered.len();
        let worlds_count = self.plan.as_ref().map(|p| p.worlds.len()).unwrap_or(0);
        let data_items_count = self
            .plan
            .as_ref()
            .map(|p| p.data_actions.len())
            .unwrap_or(0);
        let cleanup_items_count = self.cleanup_items.len();
        let cache_modal_items_count = self.cache_modal_items.len();

        let visible_release_count = self
            .upstream_releases
            .iter()
            .filter(|r| self.show_prereleases || r.channel.to_ascii_lowercase().contains("stable"))
            .take(40)
            .count();
        let settings_filtered_count = self
            .plan
            .as_ref()
            .map(|pl| {
                pl.setting_diffs
                    .iter()
                    .flat_map(|f| {
                        f.changes.iter().filter(|c| match self.diff_filter {
                            DiffFilter::All => true,
                            DiffFilter::KeybindingsOnly => {
                                options_txt::is_keybinding_setting(&f.rel_path, &c.key)
                            }
                            DiffFilter::ConflictsOnly => {
                                matches!(c.disposition, MergeDisposition::Conflict(_))
                            }
                            DiffFilter::UserTweaks => c.disposition.should_apply_user(),
                        })
                    })
                    .count()
            })
            .unwrap_or(0);

        let body = match self.step {
            WizardStep::SelectSourceAndTarget => self.render_step1_select(cx).into_any_element(),
            WizardStep::BaselineCapture => self.render_step_baseline_capture(cx).into_any_element(),
            WizardStep::MigrationOverview => match self.plan.clone() {
                Some(plan) => self
                    .render_step2_overview(&plan, window, cx)
                    .into_any_element(),
                None => self.render_step1_select(cx).into_any_element(),
            },
            WizardStep::SmartSettings => match self.plan.clone() {
                Some(plan) => self.render_step3_settings(&plan, cx).into_any_element(),
                None => self.render_step1_select(cx).into_any_element(),
            },
            WizardStep::ExecuteAndVerify => self.render_step4_execute(cx).into_any_element(),
            WizardStep::Cleanup => self.render_step6_cleanup(cx).into_any_element(),
        };

        let middle_viewport = div()
            .flex_1()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .w_full()
            .p_5()
            .overflow_hidden()
            .child(body);

        div()
            .id("upgradenh-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(p.bg)
            .text_color(p.fg)
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                if let Some(active_bar) = this.dragging_scrollbar {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        let fallback = match active_bar {
                            ActiveScrollbar::SourceInstances => {
                                Some((184.0, source_instance_count as f32 * 56.0 + 16.0))
                            }
                            ActiveScrollbar::OnlineReleases => {
                                Some((240.0, visible_release_count as f32 * 44.0 + 16.0))
                            }
                            ActiveScrollbar::WorldsList => {
                                Some((152.0, worlds_count as f32 * 52.0 + 16.0))
                            }
                            ActiveScrollbar::DataList => {
                                Some((180.0, data_items_count as f32 * 38.0 + 16.0))
                            }
                            ActiveScrollbar::SmartSettings => {
                                Some((360.0, settings_filtered_count as f32 * 52.0))
                            }
                            ActiveScrollbar::CleanupList => {
                                Some((300.0, cleanup_items_count as f32 * 78.0 + 16.0))
                            }
                            ActiveScrollbar::CacheModalList => {
                                Some((300.0, cache_modal_items_count as f32 * 78.0 + 16.0))
                            }
                        };
                        this.scrub_scrollbar_to(active_bar, ev.position.y, fallback);
                        cx.notify();
                    } else {
                        this.dragging_scrollbar = None;
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.dragging_scrollbar.is_some() {
                        this.dragging_scrollbar = None;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.dragging_scrollbar.is_some() {
                        this.dragging_scrollbar = None;
                        cx.notify();
                    }
                }),
            )
            .child(div().flex_shrink_0().child(self.render_header(cx)))
            .when_some(self.error_banner.clone(), |el, err| {
                el.child(
                    div().flex_shrink_0().px_5().pt_3().child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(p.danger_fg)
                            .bg(p.danger_tint)
                            .text_xs()
                            .text_color(p.danger_fg)
                            .child(err),
                    ),
                )
            })
            .child(middle_viewport)
            .child(self.render_wizard_footer(cx))
            .when(self.cache_modal_open, |el| {
                el.child(self.render_cache_modal(cx))
            })
    }
}
