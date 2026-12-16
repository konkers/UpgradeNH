use crate::theme::Palette;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    Context, IntoElement, MouseButton, ParentElement, PathPromptOptions, Pixels, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Task, Window, div, point,
    prelude::*, px, relative,
};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use upgradenh_core::launcher::{detect_gtnh_version, detect_java_variant, resolve_minecraft_subdir};
use upgradenh_core::parsers::options_txt::{
    format_setting_value_for_ui, friendly_setting_title, is_keybinding_setting,
};
use upgradenh_core::release::{
    GtnhReleaseEntry, default_mmc_zip_urls, fetch_gtnh_versions_catalog, snapshot_local_zip,
};
use upgradenh_core::{
    BackupsPolicy, CancelToken, CoreEvent, InstanceMetadata, JavaVariant, MergeDisposition,
    PlanOptions, TargetSource, UpgradePlan, UpgradeReceipt, build_upgrade_plan, discover_instances,
    execute_upgrade_plan,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    SelectSourceAndTarget,
    MigrationOverview,
    SmartSettings,
    ExecuteAndVerify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetTab {
    OnlineRelease,
    LocalZip,
    PreLaunchedInstance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffFilter {
    All,
    KeybindingsOnly,
    ConflictsOnly,
    UserTweaks,
    UncertainOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveScrollbar {
    WizardBody,
    OnlineReleases,
    SmartSettings,
}

pub struct UpgradeWizardApp {
    pub theme: Palette,
    pub step: WizardStep,
    pub discovered: Vec<InstanceMetadata>,
    pub selected_source: Option<PathBuf>,

    pub target_tab: TargetTab,
    pub online_java_variant: JavaVariant,
    pub show_prereleases: bool,
    pub selected_target: Option<TargetSource>,
    pub upstream_releases: Vec<GtnhReleaseEntry>,
    pub loading_releases: bool,
    pub body_scroll_handle: ScrollHandle,
    pub releases_scroll_handle: ScrollHandle,
    pub settings_scroll_handle: ScrollHandle,
    pub dragging_scrollbar: Option<ActiveScrollbar>,
    pub last_viewport_size: Option<gpui::Size<Pixels>>,
    pub scroll_layout_dirty: bool,

    pub plan: Option<UpgradePlan>,
    pub diff_filter: DiffFilter,
    pub planning_in_progress: bool,

    pub busy_status: Option<String>,
    pub progress_ratio: Option<(u64, u64)>,
    pub progress_detail: Option<String>,
    pub exec_stage_idx: usize,
    pub spinner_tick: usize,
    pub busy_started_at: Option<Instant>,
    pub error_banner: Option<String>,
    pub receipt: Option<UpgradeReceipt>,

    pub cancel_token: Option<CancelToken>,
    pub active_task: Option<Task<()>>,
    pub releases_task: Option<Task<()>>,
    pub heartbeat_task: Option<Task<()>>,
}

impl UpgradeWizardApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let discovered = discover_instances();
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
            body_scroll_handle: ScrollHandle::new(),
            releases_scroll_handle: ScrollHandle::new(),
            settings_scroll_handle: ScrollHandle::new(),
            dragging_scrollbar: None,
            last_viewport_size: None,
            scroll_layout_dirty: true,
            plan: None,
            diff_filter: DiffFilter::All,
            planning_in_progress: false,
            busy_status: None,
            progress_ratio: None,
            progress_detail: None,
            exec_stage_idx: 0,
            spinner_tick: 0,
            busy_started_at: None,
            error_banner: None,
            receipt: None,
            cancel_token: None,
            active_task: None,
            releases_task: None,
            heartbeat_task: None,
        };
        app.fetch_online_versions(cx);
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
        let (j8_url, j17_url) = default_mmc_zip_urls(&version);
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
                        let (_, ver, variant) = snapshot_local_zip(&path, false).ok()?;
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

    fn browse_target_instance(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select Pre-Created Target GTNH Instance Folder".into()),
        });
        self.active_task = Some(cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(dir) = paths.pop()
            {
                let inspected = cx
                    .background_spawn(async move {
                        let mc = resolve_minecraft_subdir(&dir);
                        let variant = detect_java_variant(&dir, &mc);
                        let name = dir.file_name()?.to_string_lossy().into_owned();
                        let ver = detect_gtnh_version(&dir, &mc, &name);
                        let has_launched =
                            mc.join("options.txt").is_file() || mc.join("logs").is_dir();
                        Some(TargetSource::ExistingInstance {
                            root_dir: dir,
                            gtnh_version: ver,
                            java_variant: variant,
                            has_launched,
                        })
                    })
                    .await;
                if let Some(target) = inspected {
                    let _ = this.update(cx, |app, cx| {
                        app.target_tab = TargetTab::PreLaunchedInstance;
                        app.selected_target = Some(target);
                        app.error_banner = None;
                        cx.notify();
                    });
                }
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

        let job = cx.background_spawn(async move { fetch_gtnh_versions_catalog() });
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

        self.planning_in_progress = true;
        self.busy_started_at = Some(Instant::now());
        self.busy_status = Some("Analyzing instance and building upgrade plan...".into());
        self.error_banner = None;
        self.ensure_heartbeat(cx);
        cx.notify();

        let (tx, mut rx) = mpsc::unbounded::<CoreEvent>();
        let (done_tx, mut done_rx) = mpsc::unbounded();
        std::thread::spawn(move || {
            let res = build_upgrade_plan(&src, target, &PlanOptions::default(), |ev| {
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
                    cx.notify();
                });
            }
        }));
    }

    fn set_step(&mut self, next: WizardStep) {
        self.step = next;
        self.body_scroll_handle
            .set_offset(point(px(0.0), px(0.0)));
        if next == WizardStep::SmartSettings {
            self.settings_scroll_handle
                .set_offset(point(px(0.0), px(0.0)));
        }
        self.scroll_layout_dirty = true;
    }

    fn scroll_handle_for(&self, kind: ActiveScrollbar) -> &ScrollHandle {
        match kind {
            ActiveScrollbar::WizardBody => &self.body_scroll_handle,
            ActiveScrollbar::OnlineReleases => &self.releases_scroll_handle,
            ActiveScrollbar::SmartSettings => &self.settings_scroll_handle,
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
    ) -> Option<gpui::Stateful<gpui::Div>> {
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
                    cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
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
            let res = execute_upgrade_plan(&plan, &cancel, |ev| {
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
                    cx.notify();
                });
            }
        }));
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let steps = [
            (WizardStep::SelectSourceAndTarget, "1. Select"),
            (WizardStep::MigrationOverview, "2. Worlds & Data"),
            (WizardStep::SmartSettings, "3. Smart Settings"),
            (WizardStep::ExecuteAndVerify, "4. Execute"),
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
                    .gap_2p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .child("UpgradeNH"),
                    )
                    .children(steps.into_iter().map(|(s, label)| {
                        let active = self.step == s;
                        div()
                            .px_2p5()
                            .py_0p5()
                            .rounded_full()
                            .border_1()
                            .border_color(if active { p.accent_border } else { p.border })
                            .bg(if active { p.accent_tint } else { p.surface })
                            .text_xs()
                            .font_weight(if active {
                                gpui::FontWeight::SEMIBOLD
                            } else {
                                gpui::FontWeight::NORMAL
                            })
                            .text_color(if active { p.accent_fg } else { p.muted })
                            .child(label)
                    })),
            )
            .child(
                div()
                    .id("toggle-theme-btn")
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
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx)))
                    .child(if p.is_dark {
                        "Theme: Dark"
                    } else {
                        "Theme: Light"
                    }),
            )
    }

    fn render_step1_select(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let selected_src = self.selected_source.clone();
        let source_ver = self
            .source_meta()
            .and_then(|m| m.gtnh_version.clone());

        let source_cards = self.discovered.iter().enumerate().map(|(idx, inst)| {
            let is_sel = selected_src.as_deref() == Some(inst.root_dir.as_path());
            let path_clone = inst.root_dir.clone();
            let ver = inst.gtnh_version.clone().unwrap_or_else(|| "unknown".into());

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
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(p.fg)
                                        .child(inst.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.muted)
                                        .child(inst.root_dir.display().to_string()),
                                ),
                        ),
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
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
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
            (TargetTab::PreLaunchedInstance, "Pre-Launched Local Instance"),
            (TargetTab::LocalZip, "Local .zip Archive"),
        ];

        let tab_panel = match self.target_tab {
            TargetTab::OnlineRelease => {
                self.render_online_target_panel(source_ver.as_deref(), cx)
                    .into_any_element()
            }
            TargetTab::PreLaunchedInstance => {
                self.render_local_instance_target_panel(cx)
                    .into_any_element()
            }
            TargetTab::LocalZip => self.render_local_zip_target_panel(cx).into_any_element(),
        };

        div()
            .flex()
            .flex_col()
            .gap_5()
            // Section A: Source Instance
            .child(
                div()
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
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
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
                    .when(self.discovered.is_empty(), |el| {
                        el.child(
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
                                }),
                        )
                    })
                    .children(source_cards),
            )
            // Section B: Target Selector with Segmented Tabs
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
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
                                                    gpui::FontWeight::SEMIBOLD
                                                } else {
                                                    gpui::FontWeight::NORMAL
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
            .filter(|r| {
                self.show_prereleases || r.channel.to_ascii_lowercase().contains("stable")
            })
            .take(40)
            .collect();
        let row_count = visible_releases.len();

        let java_variants = [
            (JavaVariant::Java17To25, "Java 17+ (lwjgl3ify)"),
            (JavaVariant::Java8, "Java 8 (Legacy)"),
        ];

        div()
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
                                        .border_color(if active { p.accent_border } else { p.border })
                                        .bg(if active { p.accent_tint } else { p.card })
                                        .hover(|s| s.border_color(p.border_hover))
                                        .text_xs()
                                        .font_weight(if active {
                                            gpui::FontWeight::SEMIBOLD
                                        } else {
                                            gpui::FontWeight::NORMAL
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
                                        cx.listener(|this, _, _, cx| this.fetch_online_versions(cx)),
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
                const LIST_VIEWPORT_H: f32 = 236.0;
                let fallback_est = Some((LIST_VIEWPORT_H, row_count as f32 * 44.0 + 16.0));
                let scrollbar = self.render_vertical_scrollbar(
                    "online-releases-scrollbar",
                    ActiveScrollbar::OnlineReleases,
                    fallback_est,
                    cx,
                );
                let has_bar = scrollbar.is_some();

                div()
                    .flex()
                    .w_full()
                    .when(has_bar, |el| el.h(px(LIST_VIEWPORT_H)))
                    .child(
                        div()
                            .id("online-releases-list")
                            .flex_1()
                            .max_h(px(LIST_VIEWPORT_H))
                            .overflow_y_scroll()
                            .track_scroll(&self.releases_scroll_handle)
                            .on_scroll(|_, _, cx| {
                                cx.stop_propagation();
                            })
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .when(
                                self.loading_releases && visible_releases.is_empty(),
                                |el| {
                                    el.child(
                                        div()
                                            .px_3()
                                            .py_4()
                                            .text_xs()
                                            .text_color(p.muted)
                                            .child("Fetching GTNH releases from downloads.gtnewhorizons.com..."),
                                    )
                                },
                            )
                            .children(visible_releases.into_iter().enumerate().map(|(idx, rel)| {
                                let is_sel = selected_online_ver == Some(rel.version.as_str());
                                let is_same_as_src = source_ver == Some(rel.version.as_str());
                                let is_stable = rel.channel.to_ascii_lowercase().contains("stable");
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
                                                        gpui::FontWeight::SEMIBOLD
                                                    } else {
                                                        gpui::FontWeight::MEDIUM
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
                                                        .font_weight(gpui::FontWeight::SEMIBOLD)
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
                            })),
                    )
                    .when_some(scrollbar, |el, bar| el.child(bar))
            })
    }

    fn render_local_instance_target_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let selected_dir = match &self.selected_target {
            Some(TargetSource::ExistingInstance { root_dir, .. }) => Some(root_dir.as_path()),
            _ => None,
        };
        let src_dir = self.selected_source.as_deref();

        // Offer any other discovered local GTNH instances as 1-click target options!
        let other_instances: Vec<&InstanceMetadata> = self
            .discovered
            .iter()
            .filter(|i| Some(i.root_dir.as_path()) != src_dir)
            .collect();

        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child("Select a freshly installed GTNH instance (recommended after booting it once in Prism Launcher):"),
                    )
                    .child(
                        div()
                            .id("pick-inst-btn")
                            .cursor_pointer()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.card)
                            .hover(|s| s.bg(p.card_hover).border_color(p.border_hover))
                            .text_xs()
                            .text_color(p.fg)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.browse_target_instance(cx)),
                            )
                            .child("Browse Instance Folder..."),
                    ),
            )
            .children(other_instances.into_iter().enumerate().map(|(idx, inst)| {
                let is_sel = selected_dir == Some(inst.root_dir.as_path());
                let dir_clone = inst.root_dir.clone();
                let ver_clone = inst.gtnh_version.clone();
                let var_clone = inst.java_variant;
                let launched = inst.minecraft_dir.join("options.txt").is_file()
                    || inst.minecraft_dir.join("logs").is_dir();

                div()
                    .id(("target-local-inst", idx))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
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
                        this.selected_target = Some(TargetSource::ExistingInstance {
                            root_dir: dir_clone.clone(),
                            gtnh_version: ver_clone.clone(),
                            java_variant: var_clone,
                            has_launched: launched,
                        });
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
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(p.fg)
                                            .child(inst.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.muted)
                                            .child(if launched {
                                                "First-launch completed (clean L₂ defaults available)"
                                            } else {
                                                "Unlaunched instance template"
                                            }),
                                    ),
                            ),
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
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(p.primary_fg)
                                        .child("SELECTED"),
                                )
                            })
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(p.border)
                                    .text_xs()
                                    .text_color(p.fg)
                                    .child(format!(
                                        "GTNH {}",
                                        inst.gtnh_version.as_deref().unwrap_or("?")
                                    )),
                            ),
                    )
            }))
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
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child("Import directly from a downloaded GTNH MultiMC / Prism .zip archive:"),
                    )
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
                            .font_weight(gpui::FontWeight::SEMIBOLD)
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
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(p.primary_fg)
                                .child(format!("SELECTED · GTNH {ver} ({var})")),
                        ),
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
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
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
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(p.fg)
                                        .child(src_label),
                                )
                                .child(div().text_color(p.muted).child("→"))
                                .child(
                                    div()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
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
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(if busy {
                                p.accent_fg
                            } else if ready {
                                p.primary_fg
                            } else {
                                p.muted
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.start_planning(cx)))
                            .child(if busy {
                                "Analyzing Plan..."
                            } else {
                                "Analyze & Build Upgrade Plan →"
                            }),
                    )
            }
            WizardStep::MigrationOverview => {
                let (sel_worlds, tot_worlds, sel_data, keeping_cnt, kb_cnt, conflict_cnt) =
                    match &self.plan {
                        Some(pl) => (
                            pl.worlds.iter().filter(|w| w.selected).count(),
                            pl.worlds.len(),
                            pl.data_actions.iter().filter(|a| a.enabled).count(),
                            pl.applied_user_setting_count(),
                            pl.keybinding_change_count(),
                            pl.conflict_count(),
                        ),
                        None => (0, 0, 0, 0, 0, 0),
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
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_step(WizardStep::SelectSourceAndTarget);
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
                            .cursor_pointer()
                            .px_4()
                            .py_2()
                            .rounded_md()
                            .bg(p.primary_bg)
                            .hover(|s| s.bg(p.primary_hover))
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.primary_fg)
                            .on_click(cx.listener(|this, _, _, cx| {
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
                                    .font_weight(gpui::FontWeight::MEDIUM)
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
                            .font_weight(gpui::FontWeight::SEMIBOLD)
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
                                        .font_weight(gpui::FontWeight::MEDIUM)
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
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(p.success_fg)
                                        .child("✓ Upgrade complete — your old instance remains untouched."),
                                )
                                .child(
                                    div()
                                        .id("restart-wizard-btn")
                                        .cursor_pointer()
                                        .px_4()
                                        .py_2()
                                        .rounded_md()
                                        .bg(p.primary_bg)
                                        .hover(|s| s.bg(p.primary_hover))
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(p.primary_fg)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.receipt = None;
                                            this.plan = None;
                                            this.discovered = discover_instances();
                                            this.set_step(WizardStep::SelectSourceAndTarget);
                                            cx.notify();
                                        }))
                                        .child("← Start Another Upgrade"),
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
                                        .font_weight(gpui::FontWeight::MEDIUM)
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
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(p.primary_fg)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.start_execution(cx);
                                        }))
                                        .child("Retry Upgrade →"),
                                )
                        }
                    })
            }
        }
    }

    fn render_step2_overview(
        &self,
        plan: &UpgradePlan,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.theme;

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
                                        .font_weight(gpui::FontWeight::MEDIUM)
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
        });

        let data_rows = plan.data_actions.iter().enumerate().map(|(idx, act)| {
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
                        if let upgradenh_core::plan::DataActionKind::Backups(ref mut pol) = a.kind {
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
                .child(div().text_xs().text_color(p.muted).child(format!("{mb:.1} MB")))
        });

        div()
            .flex()
            .flex_col()
            .gap_3()
            .children(plan.version_warnings.iter().map(|w| {
                div()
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
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(p.fg)
                    .child("Single-Player Worlds (Uncheck test/abandoned saves to skip)"),
            )
            .children(world_rows)
            .child(
                div()
                    .pt_2()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(p.fg)
                    .child("Maps, Prospecting Caches & Resource Packs"),
            )
            .children(data_rows)
            .when_some(plan.default_server_list.clone(), |el, dsl| {
                let checked = dsl.disable_in_target;
                el.child(
                    div()
                        .pt_2()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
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
                                                .font_weight(gpui::FontWeight::MEDIUM)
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
                                .px_2()
                                .py_0p5()
                                .rounded_full()
                                .bg(if checked { p.success_tint } else { p.surface })
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(if checked { p.success_fg } else { p.muted })
                                .child(if checked { "Will Disable" } else { "Keep Enabled" }),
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
            (
                DiffFilter::UncertainOnly,
                format!("1st-Boot Review ({})", plan.uncertain_count()),
            ),
        ];

        let mut flat_rows = Vec::new();
        for (f_idx, file_plan) in plan.setting_diffs.iter().enumerate() {
            for (c_idx, change) in file_plan.changes.iter().enumerate() {
                let is_keybind = is_keybinding_setting(&file_plan.rel_path, &change.key);
                let keep_in_filter = match filter {
                    DiffFilter::All => true,
                    DiffFilter::KeybindingsOnly => is_keybind,
                    DiffFilter::ConflictsOnly => {
                        matches!(change.disposition, MergeDisposition::Conflict(_))
                    }
                    DiffFilter::UserTweaks => change.disposition.should_apply_user(),
                    DiffFilter::UncertainOnly => {
                        matches!(change.disposition, MergeDisposition::UncertainFirstLaunch(_))
                    }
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
                                        gpui::FontWeight::SEMIBOLD
                                    } else {
                                        gpui::FontWeight::NORMAL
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
                            .font_weight(gpui::FontWeight::SEMIBOLD)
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
                                                friendly_setting_title(&rel_path, &ch.key);
                                            let subtitle = match raw_key_sub {
                                                Some(rk) => format!("{rel_path} · {rk}"),
                                                None => rel_path.clone(),
                                            };

                                            let old_s = ch
                                                .old_baseline
                                                .as_ref()
                                                .map(|v| {
                                                    format_setting_value_for_ui(
                                                        &rel_path, &ch.key, v,
                                                    )
                                                })
                                                .unwrap_or_else(|| "Not in .zip".into());
                                            let yours_s = format_setting_value_for_ui(
                                                &rel_path,
                                                &ch.key,
                                                &ch.effective_user_value,
                                            );
                                            let new_s = ch
                                                .new_default
                                                .as_ref()
                                                .map(|v| {
                                                    format_setting_value_for_ui(
                                                        &rel_path, &ch.key, v,
                                                    )
                                                })
                                                .unwrap_or_else(|| "1st-boot default".into());

                                            let inline_reason: Option<(
                                                &'static str,
                                                gpui::Rgba,
                                                gpui::Rgba,
                                            )> = match ch.disposition {
                                                MergeDisposition::Conflict(_) => Some((
                                                    "Pack Also Changed",
                                                    p.warn_fg,
                                                    p.warn_tint,
                                                )),
                                                MergeDisposition::UncertainFirstLaunch(_) => Some((
                                                    "1st-Boot Config",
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
                                                                .flex()
                                                                .flex_col()
                                                                .gap_0p5()
                                                                .overflow_hidden()
                                                                .child(
                                                                    div()
                                                                        .flex()
                                                                        .items_center()
                                                                        .gap_2()
                                                                        .child(
                                                                            div()
                                                                                .text_color(p.fg)
                                                                                .font_weight(
                                                                                    gpui::FontWeight::MEDIUM,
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
                                                                        .text_color(p.muted)
                                                                        .child(subtitle),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .w(px(110.0))
                                                                .overflow_hidden()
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
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .text_color(p.accent_fg)
                                                .child(format!("{spin} UPGRADING")),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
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
                                                .font_weight(gpui::FontWeight::MEDIUM)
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
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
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
                                                .font_weight(gpui::FontWeight::BOLD)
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
                                                    gpui::FontWeight::SEMIBOLD
                                                } else {
                                                    gpui::FontWeight::NORMAL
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
                                .font_weight(gpui::FontWeight::SEMIBOLD)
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
        .border_color(if selected { p.primary_bg } else { p.border_hover })
        .bg(if selected { p.primary_bg } else { p.surface })
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .font_weight(gpui::FontWeight::BOLD)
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
        .border_color(if checked { p.primary_bg } else { p.border_hover })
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
    id: impl Into<gpui::ElementId>,
    value_text: String,
    selected: bool,
    is_yours: bool,
    p: Palette,
) -> gpui::Stateful<gpui::Div> {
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
                        .font_weight(gpui::FontWeight::BOLD)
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
                            gpui::FontWeight::SEMIBOLD
                        } else {
                            gpui::FontWeight::NORMAL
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
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(active_tag),
            )
        })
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

        let is_smart_settings_pane =
            self.step == WizardStep::SmartSettings && self.plan.is_some();

        let visible_release_count = self
            .upstream_releases
            .iter()
            .filter(|r| {
                self.show_prereleases || r.channel.to_ascii_lowercase().contains("stable")
            })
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
                                is_keybinding_setting(&f.rel_path, &c.key)
                            }
                            DiffFilter::ConflictsOnly => {
                                matches!(c.disposition, MergeDisposition::Conflict(_))
                            }
                            DiffFilter::UserTweaks => c.disposition.should_apply_user(),
                            DiffFilter::UncertainOnly => {
                                matches!(c.disposition, MergeDisposition::UncertainFirstLaunch(_))
                            }
                        })
                    })
                    .count()
            })
            .unwrap_or(0);

        let middle_viewport = if is_smart_settings_pane {
            let plan = self.plan.clone().unwrap();
            div()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .p_5()
                .overflow_hidden()
                .child(self.render_step3_settings(&plan, cx))
                .into_any_element()
        } else {
            let body = match self.step {
                WizardStep::SelectSourceAndTarget => {
                    self.render_step1_select(cx).into_any_element()
                }
                WizardStep::MigrationOverview => match self.plan.clone() {
                    Some(plan) => self.render_step2_overview(&plan, cx).into_any_element(),
                    None => self.render_step1_select(cx).into_any_element(),
                },
                WizardStep::SmartSettings => self.render_step1_select(cx).into_any_element(),
                WizardStep::ExecuteAndVerify => self.render_step4_execute(cx).into_any_element(),
            };
            let body_scrollbar = self.render_vertical_scrollbar(
                "wizard-body-scrollbar",
                ActiveScrollbar::WizardBody,
                None,
                cx,
            );

            div()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .flex()
                .overflow_hidden()
                .child(
                    div()
                        .id("upgradenh-scroll-body")
                        .flex_1()
                        .h_full()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .track_scroll(&self.body_scroll_handle)
                        .p_5()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(body),
                )
                .when_some(body_scrollbar, |el, bar| el.child(bar))
                .into_any_element()
        };

        div()
            .id("upgradenh-root")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(p.bg)
            .text_color(p.fg)
            .on_mouse_move(cx.listener(move |this, ev: &gpui::MouseMoveEvent, _, cx| {
                if let Some(active_bar) = this.dragging_scrollbar {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        let fallback = match active_bar {
                            ActiveScrollbar::WizardBody => None,
                            ActiveScrollbar::OnlineReleases => {
                                Some((236.0, visible_release_count as f32 * 44.0 + 16.0))
                            }
                            ActiveScrollbar::SmartSettings => {
                                Some((360.0, settings_filtered_count as f32 * 52.0))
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
                    div()
                        .flex_shrink_0()
                        .px_5()
                        .pt_3()
                        .child(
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
    }
}
