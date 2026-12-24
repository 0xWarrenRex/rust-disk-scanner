use crate::cache::{
    cleanup_expired_caches, format_relative_age, load_last_opened, load_meta, load_tree,
    save_last_opened, save_tree, CacheMeta,
};
use crate::disks::{list_disks, DiskInfo};
use crate::format::{color_for_item, format_bytes, format_count, format_duration};
use crate::scanner::{scan_directory, scan_directory_with_cache, ScanProgress, ScanTree};
use crate::treemap::{layout_treemap, TreemapItem};
use egui::{
    Align, Align2, Color32, FontId, Layout, RichText, Rounding, ScrollArea, Sense, Stroke, Ui,
    Vec2,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Explorer,
    Search,
    Treemap,
    Insights,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortColumn {
    Size,
    Name,
    Files,
}

struct ActiveScan {
    target: PathBuf,
    progress: Arc<ScanProgress>,
    receiver: Receiver<ScanTree>,
}

struct PendingCacheLoad {
    target: PathBuf,
    receiver: Receiver<Option<ScanTree>>,
}

pub struct DiskScannerApp {
    disks: Vec<DiskInfo>,
    cache_metas: HashMap<PathBuf, CacheMeta>,
    active_scan: Option<ActiveScan>,
    pending_cache: Option<PendingCacheLoad>,
    tree: Option<Arc<ScanTree>>,
    current_dir_id: u32,
    active_tab: ActiveTab,
    sort_col: SortColumn,
    sort_desc: bool,
    search_query: String,
    global_search_query: String,
    global_include_files: bool,
    global_include_dirs: bool,
    global_min_size_mb: u64,
    global_search_results: Vec<u32>,
    global_search_total: usize,
    global_search_elapsed_ms: f64,
    dark_mode: bool,
    status_toast: Option<String>,
}

impl DiskScannerApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        // Purge any cached scan snapshots older than 3 days on startup
        cleanup_expired_caches();
        let disks = list_disks();
        let mut app = Self {
            disks,
            cache_metas: HashMap::new(),
            active_scan: None,
            pending_cache: None,
            tree: None,
            current_dir_id: 0,
            active_tab: ActiveTab::Explorer,
            sort_col: SortColumn::Size,
            sort_desc: true,
            search_query: String::new(),
            global_search_query: String::new(),
            global_include_files: true,
            global_include_dirs: true,
            global_min_size_mb: 0,
            global_search_results: Vec::new(),
            global_search_total: 0,
            global_search_elapsed_ms: 0.0,
            dark_mode: true,
            status_toast: None,
        };
        app.refresh_cache_metas();

        // Auto-restore the last opened cached disk on startup for instant launch
        if let Some(last_path) = load_last_opened() {
            if load_meta(&last_path).is_some() {
                app.load_cached_tree(last_path);
            }
        }
        app
    }

    fn refresh_cache_metas(&mut self) {
        self.cache_metas.clear();
        for disk in &self.disks {
            if let Some(meta) = load_meta(&disk.mount_point) {
                self.cache_metas.insert(disk.mount_point.clone(), meta);
            }
        }
    }

    fn load_cached_tree(&mut self, path: PathBuf) {
        if let Some(scan) = &self.active_scan {
            scan.progress.request_cancel();
            self.active_scan = None;
        }
        let target_worker = path.clone();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let loaded = load_tree(&target_worker);
            let _ = tx.send(loaded);
        });
        self.pending_cache = Some(PendingCacheLoad {
            target: path,
            receiver: rx,
        });
        self.status_toast = Some("正在加载本地缓存...".to_string());
    }

    fn start_scan(&mut self, path: PathBuf, incremental: bool) {
        if let Some(scan) = &self.active_scan {
            scan.progress.request_cancel();
        }
        self.pending_cache = None;

        // Reuse in-memory tree if it matches `path`, otherwise load cached tree on worker thread
        let in_mem_prev = if incremental {
            self.tree
                .as_ref()
                .filter(|t| t.root_path == path)
                .cloned()
        } else {
            None
        };

        let progress = ScanProgress::new(incremental);
        let progress_worker = Arc::clone(&progress);
        let target_worker = path.clone();
        let (tx, rx) = mpsc::channel();

        thread::spawn(move || {
            let result = if incremental {
                let prev = in_mem_prev.or_else(|| load_tree(&target_worker).map(Arc::new));
                scan_directory_with_cache(target_worker, prev, progress_worker)
            } else {
                scan_directory(target_worker, progress_worker)
            };
            // Save snapshot to disk cache asynchronously if not cancelled
            if !result.cancelled {
                let _ = save_tree(&result);
            }
            let _ = tx.send(result);
        });

        self.active_scan = Some(ActiveScan {
            target: path,
            progress,
            receiver: rx,
        });
        self.status_toast = None;
    }

    fn poll_scan(&mut self, ctx: &egui::Context) {
        if let Some(pending) = &self.pending_cache {
            if let Ok(loaded_opt) = pending.receiver.try_recv() {
                let target = pending.target.clone();
                self.pending_cache = None;
                if let Some(tree) = loaded_opt {
                    save_last_opened(&tree.root_path);
                    self.current_dir_id = tree.root_id;
                    self.tree = Some(Arc::new(tree));
                    self.search_query.clear();
                    self.global_search_results.clear();
                    self.global_search_total = 0;
                    self.status_toast = Some(format!("已秒开缓存: {}", target.display()));
                } else {
                    self.status_toast = Some("缓存不可用，正在重新扫描...".to_string());
                    self.start_scan(target, false);
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }

        if let Some(scan) = &self.active_scan {
            if let Ok(result) = scan.receiver.try_recv() {
                let was_inc = scan.progress.is_incremental;
                let reused = result.reused_dirs;
                let rescanned = result.rescanned_dirs;
                self.current_dir_id = result.root_id;
                self.tree = Some(Arc::new(result));
                self.active_scan = None;
                self.search_query.clear();
                self.global_search_results.clear();
                self.global_search_total = 0;
                self.refresh_cache_metas();
                if was_inc && reused > 0 {
                    self.status_toast = Some(format!(
                        "增量更新完成：复用 {} 个未变目录，重扫 {} 个目录",
                        format_count(reused),
                        format_count(rescanned)
                    ));
                } else {
                    self.status_toast = Some("扫描完成，已自动保存到本地缓存".to_string());
                }
                if !self.global_search_query.trim().is_empty() || self.global_min_size_mb > 0 {
                    self.run_global_search();
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(80));
            }
        }
    }

    fn toggle_sort(&mut self, col: SortColumn) {
        if self.sort_col == col {
            self.sort_desc = !self.sort_desc;
        } else {
            self.sort_col = col;
            self.sort_desc = matches!(col, SortColumn::Size | SortColumn::Files);
        }
    }

    fn run_global_search(&mut self) {
        let Some(tree) = &self.tree else {
            self.global_search_results.clear();
            self.global_search_total = 0;
            return;
        };
        let t0 = std::time::Instant::now();
        let min_bytes = self.global_min_size_mb.saturating_mul(1024 * 1024);
        let (results, total) = tree.global_search(
            &self.global_search_query,
            self.global_include_files,
            self.global_include_dirs,
            min_bytes,
            5_000,
        );
        self.global_search_results = results;
        self.global_search_total = total;
        self.global_search_elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    }

    fn render_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar")
            .exact_height(46.0)
            .show(ctx, |ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("RustDisk 超高速磁盘空间分析器")
                            .strong()
                            .size(16.0),
                    );
                    ui.separator();

                    if ui.button("📂 扫描任意文件夹...").clicked() {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            self.start_scan(folder, true);
                        }
                    }

                    if ui.button("🔄 刷新磁盘").clicked() {
                        self.disks = list_disks();
                        self.refresh_cache_metas();
                    }

                    if self.tree.is_some() {
                        ui.separator();
                        let top_search = ui.add(
                            egui::TextEdit::singleline(&mut self.global_search_query)
                                .hint_text("🔎 全局搜索全盘文件/文件夹...")
                                .desired_width(220.0),
                        );
                        if top_search.changed()
                            || (top_search.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        {
                            self.active_tab = ActiveTab::Search;
                            self.run_global_search();
                        }
                        if ui.button("搜索").clicked() {
                            self.active_tab = ActiveTab::Search;
                            self.run_global_search();
                        }
                    }

                    if let Some(toast) = &self.status_toast {
                        ui.separator();
                        ui.label(RichText::new(toast).color(Color32::from_rgb(100, 210, 140)));
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(6.0);
                        let theme_label = if self.dark_mode { "☀ 浅色" } else { "🌙 深色" };
                        if ui.button(theme_label).clicked() {
                            self.dark_mode = !self.dark_mode;
                            if self.dark_mode {
                                ctx.set_visuals(egui::Visuals::dark());
                            } else {
                                ctx.set_visuals(egui::Visuals::light());
                            }
                        }
                    });
                });
            });
    }

    fn render_disk_sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("disk_panel")
            .default_width(275.0)
            .min_width(230.0)
            .max_width(360.0)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.heading("磁盘列表");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("共 {} 个", self.disks.len()))
                                .weak()
                                .size(12.0),
                        );
                    });
                });
                ui.separator();

                let mut scan_action: Option<(PathBuf, bool)> = None;
                let mut load_cache_target: Option<PathBuf> = None;
                let scanning_path = self.active_scan.as_ref().map(|s| s.target.clone());
                let current_root = self.tree.as_ref().map(|t| t.root_path.clone());

                ScrollArea::vertical().show(ui, |ui| {
                    for disk in &self.disks {
                        let is_scanning = scanning_path.as_ref() == Some(&disk.mount_point);
                        let is_loaded = current_root.as_ref() == Some(&disk.mount_point);
                        let cache_meta = self.cache_metas.get(&disk.mount_point);

                        let border_color = if is_scanning {
                            Color32::from_rgb(240, 175, 60)
                        } else if is_loaded {
                            Color32::from_rgb(70, 150, 240)
                        } else {
                            ui.visuals().widgets.noninteractive.bg_stroke.color
                        };

                        egui::Frame::none()
                            .fill(ui.visuals().faint_bg_color)
                            .stroke(Stroke::new(1.2_f32, border_color))
                            .rounding(Rounding::same(8.0))
                            .inner_margin(10.0)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let icon = if disk.is_removable { "🔌" } else { "💾" };
                                    ui.label(
                                        RichText::new(format!("{} {}", icon, disk.display_label()))
                                            .strong()
                                            .size(13.5),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} · {}",
                                                disk.file_system, disk.kind
                                            ))
                                            .weak()
                                            .size(11.0),
                                        );
                                    });
                                });

                                ui.add_space(6.0);
                                let ratio = disk.usage_ratio();
                                let bar_color = if ratio > 0.90 {
                                    Color32::from_rgb(220, 75, 75)
                                } else if ratio > 0.75 {
                                    Color32::from_rgb(230, 165, 55)
                                } else {
                                    Color32::from_rgb(64, 156, 235)
                                };

                                draw_progress_bar(
                                    ui,
                                    ratio,
                                    bar_color,
                                    &format!("{:.1}% 已用", ratio * 100.0),
                                );

                                ui.add_space(5.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} / {}",
                                            format_bytes(disk.used_space),
                                            format_bytes(disk.total_space)
                                        ))
                                        .size(11.5)
                                        .weak(),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "可用 {}",
                                                format_bytes(disk.available_space)
                                            ))
                                            .size(11.5)
                                            .weak(),
                                        );
                                    });
                                });

                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    if let Some(meta) = cache_meta {
                                        ui.label(
                                            RichText::new(format!(
                                                "📦 {}",
                                                format_relative_age(meta.saved_at_unix)
                                            ))
                                            .size(11.0)
                                            .color(Color32::from_rgb(100, 195, 130)),
                                        );
                                    }
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if is_scanning {
                                            ui.add_enabled(
                                                false,
                                                egui::Button::new(RichText::new("⏳ 扫描中...").strong())
                                                    .min_size(Vec2::new(88.0, 26.0)),
                                            );
                                        } else if cache_meta.is_some() {
                                            if ui
                                                .add(
                                                    egui::Button::new(RichText::new("⚡ 增量").strong())
                                                        .min_size(Vec2::new(62.0, 26.0)),
                                                )
                                                .on_hover_text("对比目录修改时间，跳过未变更目录极速更新")
                                                .clicked()
                                            {
                                                scan_action = Some((disk.mount_point.clone(), true));
                                            }
                                            if !is_loaded {
                                                if ui
                                                    .add(
                                                        egui::Button::new("📦 秒开")
                                                            .min_size(Vec2::new(58.0, 26.0)),
                                                    )
                                                    .on_hover_text("直接加载上次扫描缓存，无需等待")
                                                    .clicked()
                                                {
                                                    load_cache_target = Some(disk.mount_point.clone());
                                                }
                                            }
                                        } else if ui
                                            .add(
                                                egui::Button::new(RichText::new("⚡ 点击分析").strong())
                                                    .min_size(Vec2::new(96.0, 26.0)),
                                            )
                                            .clicked()
                                        {
                                            scan_action = Some((disk.mount_point.clone(), false));
                                        }
                                    });
                                });
                            });
                        ui.add_space(8.0);
                    }
                });

                if let Some(target) = load_cache_target {
                    self.load_cached_tree(target);
                } else if let Some((target, incremental)) = scan_action {
                    self.start_scan(target, incremental);
                }
            });
    }

    fn render_scan_progress_banner(&mut self, ui: &mut Ui) {
        let Some(scan) = &self.active_scan else {
            return;
        };

        let files = scan.progress.scanned_files.load(Ordering::Relaxed);
        let dirs = scan.progress.scanned_dirs.load(Ordering::Relaxed);
        let bytes = scan.progress.scanned_bytes.load(Ordering::Relaxed);
        let errors = scan.progress.errors.load(Ordering::Relaxed);
        let elapsed = scan.progress.started_at.elapsed();
        let secs = elapsed.as_secs_f64().max(0.001);
        let files_per_sec = (files as f64 / secs) as u64;

        egui::Frame::none()
            .fill(Color32::from_rgba_unmultiplied(45, 110, 210, 35))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(70, 145, 235)))
            .rounding(Rounding::same(8.0))
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    let mode_title = if scan.progress.is_incremental {
                        "正在智能增量更新（跳过未变更目录）"
                    } else {
                        "正在高速全盘扫描"
                    };
                    ui.label(
                        RichText::new(format!("{}: {}", mode_title, scan.target.display()))
                            .strong()
                            .size(14.0),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .button(RichText::new("⏹ 停止扫描").color(Color32::from_rgb(235, 95, 95)))
                            .clicked()
                        {
                            scan.progress.request_cancel();
                        }
                    });
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("已扫描大小: {}", format_bytes(bytes)));
                    ui.separator();
                    ui.label(format!("文件: {}", format_count(files)));
                    ui.separator();
                    ui.label(format!("文件夹: {}", format_count(dirs)));
                    ui.separator();
                    ui.label(format!("速率: {} 文件/秒", format_count(files_per_sec)));
                    ui.separator();
                    ui.label(format!("耗时: {}", format_duration(elapsed)));
                    if errors > 0 {
                        ui.separator();
                        ui.label(
                            RichText::new(format!("跳过无权限项: {}", format_count(errors))).weak(),
                        );
                    }
                });
            });
        ui.add_space(8.0);
    }

    fn render_main_area(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            self.render_scan_progress_banner(ui);

            if self.tree.is_none() {
                if self.active_scan.is_none() {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(80.0);
                            ui.label(RichText::new("⚡ RustDisk 磁盘空间分析器").size(24.0).strong());
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new("在左侧选择任意磁盘点击「点击分析」，或点击顶部「扫描任意文件夹」开始多线程极速扫描。")
                                    .size(14.0)
                                    .weak(),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("采用 Rayon 工作窃取线程池 + 零锁子树归并 + 扁平化 Arena 内存布局")
                                    .size(12.5)
                                    .weak(),
                            );
                        });
                    });
                }
                return;
            }

            // Summary header + View switcher tabs
            self.render_summary_and_tabs(ui);
            ui.separator();

            match self.active_tab {
                ActiveTab::Explorer => self.render_explorer_tab(ui),
                ActiveTab::Search => self.render_search_tab(ui),
                ActiveTab::Treemap => self.render_treemap_tab(ui),
                ActiveTab::Insights => self.render_insights_tab(ui),
            }
        });
    }

    fn render_summary_and_tabs(&mut self, ui: &mut Ui) {
        let Some(tree) = &self.tree else { return };
        let root = tree.root();
        let root_path = tree.root_path.clone();
        let is_scanning = self.active_scan.is_some();
        let mut rescan_action: Option<bool> = None;

        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("分析路径: {}", root_path.display()))
                    .strong()
                    .size(14.0),
            );
            ui.separator();
            ui.label(
                RichText::new(format!("总大小: {}", format_bytes(root.size)))
                    .strong()
                    .color(Color32::from_rgb(85, 175, 250)),
            );
            ui.separator();
            ui.label(format!("文件: {}", format_count(root.file_count)));
            ui.separator();
            ui.label(format!("文件夹: {}", format_count(root.dir_count)));
            ui.separator();
            if tree.from_cache {
                ui.label(
                    RichText::new(format!(
                        "📦 缓存于 {}",
                        format_relative_age(tree.scanned_at_unix)
                    ))
                    .color(Color32::from_rgb(100, 195, 130)),
                );
            } else if tree.reused_dirs > 0 {
                ui.label(
                    RichText::new(format!(
                        "⚡ 耗时 {} (复用 {} 目录)",
                        format_duration(tree.elapsed),
                        format_count(tree.reused_dirs)
                    ))
                    .color(Color32::from_rgb(100, 195, 130)),
                );
            } else {
                ui.label(
                    RichText::new(format!("耗时: {}", format_duration(tree.elapsed))).weak(),
                );
            }
            if tree.error_count > 0 {
                ui.separator();
                ui.label(
                    RichText::new(format!("跳过: {}", format_count(tree.error_count)))
                        .weak()
                        .size(12.0),
                );
            }
            if tree.cancelled {
                ui.separator();
                ui.label(RichText::new("(已提前停止，显示部分结果)").color(Color32::YELLOW));
            }
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.active_tab, ActiveTab::Explorer, "📁 目录与文件列表");
            ui.selectable_value(&mut self.active_tab, ActiveTab::Search, "🔎 全局搜索");
            ui.selectable_value(&mut self.active_tab, ActiveTab::Treemap, "🧱 空间矩形图 (Treemap)");
            ui.selectable_value(&mut self.active_tab, ActiveTab::Insights, "🔥 大文件排行 & 类型统计");

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(!is_scanning, egui::Button::new("🔄 全盘重扫"))
                    .on_hover_text("忽略缓存，重新扫描所有文件与文件夹")
                    .clicked()
                {
                    rescan_action = Some(false);
                }
                if ui
                    .add_enabled(!is_scanning, egui::Button::new("⚡ 智能增量更新"))
                    .on_hover_text("对比每个目录修改日期，未变化的目录直接复用缓存")
                    .clicked()
                {
                    rescan_action = Some(true);
                }
            });
        });

        if let Some(incremental) = rescan_action {
            self.start_scan(root_path, incremental);
        }
    }

    fn render_breadcrumbs(&mut self, ui: &mut Ui) {
        let Some(tree) = &self.tree else { return };
        let ancestors = tree.ancestors(self.current_dir_id);
        let cur_node = tree.node(self.current_dir_id);
        let parent_id = cur_node.parent;

        let mut next_dir: Option<u32> = None;

        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(parent_id.is_some(), egui::Button::new("⬆ 上一级"))
                .clicked()
            {
                next_dir = parent_id;
            }
            ui.separator();

            for (i, &nid) in ancestors.iter().enumerate() {
                if i > 0 {
                    ui.label(RichText::new("›").weak());
                }
                let name = &*tree.node(nid).name;
                let is_last = i + 1 == ancestors.len();
                let label = if is_last {
                    RichText::new(name).strong()
                } else {
                    RichText::new(name)
                };
                if ui.selectable_label(is_last, label).clicked() {
                    next_dir = Some(nid);
                }
            }
        });

        if let Some(id) = next_dir {
            self.current_dir_id = id;
        }
    }

    fn render_explorer_tab(&mut self, ui: &mut Ui) {
        self.render_breadcrumbs(ui);
        ui.add_space(4.0);

        // Search & current directory info bar
        let (cur_size, cur_files, cur_dirs) = {
            let tree = self.tree.as_ref().unwrap();
            let node = tree.node(self.current_dir_id);
            (node.size, node.file_count, node.dir_count)
        };

        ui.horizontal(|ui| {
            ui.label("🔍 过滤:");
            ui.add(
                egui::TextEdit::singleline(&mut self.search_query)
                    .hint_text("输入文件或文件夹名称关键字...")
                    .desired_width(240.0),
            );
            if !self.search_query.is_empty() && ui.button("✕").clicked() {
                self.search_query.clear();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!(
                        "当前目录: {} · {} 个文件 · {} 个子文件夹",
                        format_bytes(cur_size),
                        format_count(cur_files),
                        format_count(cur_dirs)
                    ))
                    .weak()
                    .size(12.0),
                );
            });
        });

        ui.add_space(4.0);

        // Table Header
        ui.horizontal(|ui| {
            let arrow = if self.sort_desc { " ▼" } else { " ▲" };
            let name_title = if self.sort_col == SortColumn::Name {
                format!("名称{}", arrow)
            } else {
                "名称".to_string()
            };
            let size_title = if self.sort_col == SortColumn::Size {
                format!("大小{}", arrow)
            } else {
                "大小".to_string()
            };
            let files_title = if self.sort_col == SortColumn::Files {
                format!("文件数{}", arrow)
            } else {
                "文件数".to_string()
            };

            if ui
                .add_sized([280.0, 22.0], egui::Button::new(RichText::new(name_title).strong()))
                .clicked()
            {
                self.toggle_sort(SortColumn::Name);
            }
            if ui
                .add_sized([110.0, 22.0], egui::Button::new(RichText::new(size_title).strong()))
                .clicked()
            {
                self.toggle_sort(SortColumn::Size);
            }
            ui.add_sized([140.0, 22.0], egui::Label::new(RichText::new("占比").strong()));
            if ui
                .add_sized([90.0, 22.0], egui::Button::new(RichText::new(files_title).strong()))
                .clicked()
            {
                self.toggle_sort(SortColumn::Files);
            }
            ui.label(RichText::new("操作").strong());
        });
        ui.separator();

        // Build filtered + sorted child ID list
        let query_lower = self.search_query.trim().to_ascii_lowercase();
        let mut child_ids: Vec<u32> = {
            let tree = self.tree.as_ref().unwrap();
            let node = tree.node(self.current_dir_id);
            if query_lower.is_empty() {
                node.children.clone()
            } else {
                node.children
                    .iter()
                    .copied()
                    .filter(|&cid| {
                        tree.node(cid)
                            .name
                            .to_ascii_lowercase()
                            .contains(&query_lower)
                    })
                    .collect()
            }
        };

        // Sort children (children are already pre-sorted by Size desc, so skip sorting in default case!)
        if !(self.sort_col == SortColumn::Size && self.sort_desc) {
            let tree = self.tree.as_ref().unwrap();
            child_ids.sort_unstable_by(|&a, &b| {
                let na = tree.node(a);
                let nb = tree.node(b);
                let ord = match self.sort_col {
                    SortColumn::Size => na.size.cmp(&nb.size),
                    SortColumn::Name => na
                        .name
                        .to_ascii_lowercase()
                        .cmp(&nb.name.to_ascii_lowercase()),
                    SortColumn::Files => na.file_count.cmp(&nb.file_count),
                };
                if self.sort_desc {
                    ord.reverse()
                } else {
                    ord
                }
            });
        }

        let row_height = 26.0;
        let mut navigate_to: Option<u32> = None;
        let mut open_path: Option<PathBuf> = None;
        let mut copy_path: Option<PathBuf> = None;

        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, row_height, child_ids.len(), |ui, row_range| {
                let tree = self.tree.as_ref().unwrap();
                let parent_size = cur_size.max(1) as f64;

                for idx in row_range {
                    let cid = child_ids[idx];
                    let node = tree.node(cid);
                    let ratio = (node.size as f64 / parent_size).clamp(0.0, 1.0) as f32;

                    ui.horizontal(|ui| {
                        ui.set_height(row_height);

                        let icon = if node.is_dir { "📁" } else { "📄" };
                        let display_name = format!("{} {}", icon, &*node.name);
                        let resp = ui.add_sized(
                            [280.0, row_height],
                            egui::SelectableLabel::new(
                                false,
                                RichText::new(display_name)
                                    .color(if node.is_dir {
                                        Color32::from_rgb(130, 195, 255)
                                    } else {
                                        ui.visuals().text_color()
                                    }),
                            ),
                        );
                        if node.is_dir && (resp.double_clicked() || resp.clicked()) {
                            navigate_to = Some(cid);
                        }
                        if resp.hovered() {
                            resp.on_hover_text(format!("{}", tree.full_path(cid).display()));
                        }

                        ui.add_sized(
                            [110.0, row_height],
                            egui::Label::new(RichText::new(format_bytes(node.size)).monospace()),
                        );

                        // Percentage bar
                        ui.allocate_ui(Vec2::new(140.0, 18.0), |ui| {
                            let bar_col = color_for_item(&node.name, node.is_dir);
                            draw_progress_bar(ui, ratio, bar_col, &format!("{:.1}%", ratio * 100.0));
                        });

                        let files_str = if node.is_dir {
                            format_count(node.file_count)
                        } else {
                            "1".to_string()
                        };
                        ui.add_sized(
                            [90.0, row_height],
                            egui::Label::new(RichText::new(files_str).weak()),
                        );

                        if ui
                            .small_button("打开")
                            .on_hover_text("在系统文件管理器中定位")
                            .clicked()
                        {
                            open_path = Some(tree.full_path(cid));
                        }
                        if ui
                            .small_button("复制")
                            .on_hover_text("复制完整路径")
                            .clicked()
                        {
                            copy_path = Some(tree.full_path(cid));
                        }
                    });
                }
            });

        if let Some(id) = navigate_to {
            self.current_dir_id = id;
            self.search_query.clear();
        }
        if let Some(p) = open_path {
            reveal_in_explorer(&p);
        }
        if let Some(p) = copy_path {
            let s = p.to_string_lossy().to_string();
            ui.ctx().copy_text(s.clone());
            self.status_toast = Some(format!("已复制路径: {}", s));
        }
    }

    fn render_search_tab(&mut self, ui: &mut Ui) {
        let mut trigger_search = false;

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("🔎 关键字:").strong());
            let edit_resp = ui.add(
                egui::TextEdit::singleline(&mut self.global_search_query)
                    .hint_text("实时搜索全盘文件/文件夹，支持多关键字空格分隔（如: .mp4 或 cache log）")
                    .desired_width(380.0),
            );
            if edit_resp.changed()
                || (edit_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
            {
                trigger_search = true;
            }
            if ui.button("🔍 搜索").clicked() {
                trigger_search = true;
            }
            if !self.global_search_query.is_empty() && ui.button("清空").clicked() {
                self.global_search_query.clear();
                trigger_search = true;
            }
        });

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui.checkbox(&mut self.global_include_files, "文件").changed() {
                trigger_search = true;
            }
            if ui.checkbox(&mut self.global_include_dirs, "文件夹").changed() {
                trigger_search = true;
            }
            ui.separator();
            ui.label("最小体积:");
            for &(label, mb) in &[
                ("不限", 0u64),
                ("> 10 MB", 10),
                ("> 100 MB", 100),
                ("> 500 MB", 500),
                ("> 1 GB", 1024),
            ] {
                if ui
                    .selectable_label(self.global_min_size_mb == mb, label)
                    .clicked()
                {
                    self.global_min_size_mb = mb;
                    trigger_search = true;
                }
            }
            ui.separator();
            ui.label("常用后缀:");
            for &ext in &[".mp4", ".zip", ".exe", ".iso", ".log", ".dmp", ".pdf"] {
                if ui.small_button(ext).clicked() {
                    self.global_search_query = ext.to_string();
                    trigger_search = true;
                }
            }
        });

        if trigger_search {
            self.run_global_search();
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if self.global_search_query.trim().is_empty() && self.global_min_size_mb == 0 {
                ui.label(
                    RichText::new("输入文件名/路径关键字或选择最小体积筛选条件，即可在全盘结果中毫秒级检索。")
                        .weak(),
                );
            } else {
                let shown = self.global_search_results.len();
                let extra = if self.global_search_total > shown {
                    format!("（已按大小显示前 {} 条）", format_count(shown as u64))
                } else {
                    String::new()
                };
                ui.label(
                    RichText::new(format!(
                        "共匹配 {} 项{} · 用时 {:.1} ms",
                        format_count(self.global_search_total as u64),
                        extra,
                        self.global_search_elapsed_ms
                    ))
                    .strong()
                    .color(Color32::from_rgb(100, 195, 250)),
                );
            }
        });

        ui.separator();

        // Column headers
        ui.horizontal(|ui| {
            ui.add_sized([220.0, 20.0], egui::Label::new(RichText::new("名称").strong()));
            ui.add_sized([105.0, 20.0], egui::Label::new(RichText::new("大小 ▼").strong()));
            ui.add_sized([340.0, 20.0], egui::Label::new(RichText::new("完整路径").strong()));
            ui.label(RichText::new("操作").strong());
        });
        ui.separator();

        let row_height = 26.0;
        let total_rows = self.global_search_results.len();
        let mut jump_to_dir: Option<u32> = None;
        let mut open_path: Option<PathBuf> = None;
        let mut copy_path: Option<PathBuf> = None;

        ScrollArea::vertical()
            .id_salt("global_search_scroll")
            .auto_shrink([false, false])
            .show_rows(ui, row_height, total_rows, |ui, range| {
                let tree = self.tree.as_ref().unwrap();
                for idx in range {
                    let nid = self.global_search_results[idx];
                    let node = tree.node(nid);
                    let full_path = tree.full_path(nid);
                    let path_str = full_path.to_string_lossy().to_string();

                    ui.horizontal(|ui| {
                        ui.set_height(row_height);
                        let icon = if node.is_dir { "📁" } else { "📄" };
                        let name_resp = ui.add_sized(
                            [220.0, row_height],
                            egui::SelectableLabel::new(
                                false,
                                RichText::new(format!("{} {}", icon, &*node.name)).color(
                                    if node.is_dir {
                                        Color32::from_rgb(130, 195, 255)
                                    } else {
                                        ui.visuals().text_color()
                                    },
                                ),
                            ),
                        );
                        if name_resp.clicked() {
                            jump_to_dir = if node.is_dir {
                                Some(nid)
                            } else {
                                node.parent
                            };
                        }
                        if name_resp.hovered() {
                            name_resp.on_hover_text(&path_str);
                        }

                        ui.add_sized(
                            [105.0, row_height],
                            egui::Label::new(
                                RichText::new(format_bytes(node.size))
                                    .monospace()
                                    .color(Color32::from_rgb(240, 165, 95)),
                            ),
                        );

                        let path_resp = ui.add_sized(
                            [340.0, row_height],
                            egui::Label::new(RichText::new(&path_str).weak().size(12.0)).truncate(),
                        );
                        path_resp.on_hover_text(&path_str);

                        if ui
                            .small_button("定位")
                            .on_hover_text("在目录浏览器中查看所在文件夹")
                            .clicked()
                        {
                            jump_to_dir = if node.is_dir {
                                Some(nid)
                            } else {
                                node.parent
                            };
                        }
                        if ui
                            .small_button("打开")
                            .on_hover_text("在系统文件管理器中打开")
                            .clicked()
                        {
                            open_path = Some(full_path.clone());
                        }
                        if ui.small_button("复制").on_hover_text("复制完整路径").clicked() {
                            copy_path = Some(full_path);
                        }
                    });
                }
            });

        if let Some(dir_id) = jump_to_dir {
            self.current_dir_id = dir_id;
            self.active_tab = ActiveTab::Explorer;
            self.search_query.clear();
        }
        if let Some(p) = open_path {
            reveal_in_explorer(&p);
        }
        if let Some(p) = copy_path {
            let s = p.to_string_lossy().to_string();
            ui.ctx().copy_text(s.clone());
            self.status_toast = Some(format!("已复制路径: {}", s));
        }
    }

    fn render_treemap_tab(&mut self, ui: &mut Ui) {
        self.render_breadcrumbs(ui);
        ui.add_space(6.0);

        let avail = ui.available_size();
        let (response, painter) = ui.allocate_painter(avail, Sense::click());
        let bounds = response.rect;

        let (items, parent_size) = {
            let tree = self.tree.as_ref().unwrap();
            let node = tree.node(self.current_dir_id);
            let items: Vec<TreemapItem> = node
                .children
                .iter()
                .copied()
                .map(|cid| TreemapItem {
                    node_id: cid,
                    size: tree.node(cid).size,
                })
                .collect();
            (items, node.size.max(1) as f64)
        };

        let rects = layout_treemap(&items, bounds, 250);
        let pointer_pos = ui.ctx().pointer_hover_pos();
        let clicked = response.clicked();
        let mut hovered_info: Option<(String, u64, f64, bool)> = None;
        let mut navigate_to: Option<u32> = None;

        {
            let tree = self.tree.as_ref().unwrap();
            for tr in &rects {
                let node = tree.node(tr.node_id);
                let inner = tr.rect.shrink(1.0);
                if inner.width() <= 0.5 || inner.height() <= 0.5 {
                    continue;
                }

                let is_hovered = pointer_pos.map_or(false, |p| tr.rect.contains(p));
                let mut base_color = color_for_item(&node.name, node.is_dir);
                if is_hovered {
                    base_color = brighten(base_color, 30);
                    let pct = (node.size as f64 / parent_size) * 100.0;
                    hovered_info = Some((
                        tree.full_path(tr.node_id).to_string_lossy().to_string(),
                        node.size,
                        pct,
                        node.is_dir,
                    ));
                    if clicked && node.is_dir {
                        navigate_to = Some(tr.node_id);
                    }
                }

                painter.rect(
                    inner,
                    Rounding::same(3.0),
                    base_color,
                    Stroke::new(
                        if is_hovered { 1.8_f32 } else { 0.8_f32 },
                        if is_hovered {
                            Color32::WHITE
                        } else {
                            Color32::from_black_alpha(120)
                        },
                    ),
                );

                // Draw label if rectangle is large enough
                if inner.width() > 54.0 && inner.height() > 26.0 {
                    let clip = painter.with_clip_rect(inner.shrink(3.0));
                    let label = format!(
                        "{}{}",
                        if node.is_dir { "📁 " } else { "" },
                        &*node.name
                    );
                    clip.text(
                        inner.left_top() + Vec2::new(5.0, 4.0),
                        Align2::LEFT_TOP,
                        label,
                        FontId::proportional(12.0),
                        Color32::WHITE,
                    );
                    if inner.height() > 42.0 {
                        clip.text(
                            inner.left_top() + Vec2::new(5.0, 20.0),
                            Align2::LEFT_TOP,
                            format_bytes(node.size),
                            FontId::monospace(11.0),
                            Color32::from_white_alpha(220),
                        );
                    }
                }
            }
        }

        if let Some((path, size, pct, is_dir)) = hovered_info {
            egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), egui::Id::new("tm_tip"), |ui| {
                ui.label(RichText::new(path).strong());
                ui.label(format!("大小: {} ({:.2}%)", format_bytes(size), pct));
                if is_dir {
                    ui.label(RichText::new("点击进入该文件夹").weak().size(11.5));
                }
            });
        }

        if let Some(id) = navigate_to {
            self.current_dir_id = id;
        }
    }

    fn render_insights_tab(&mut self, ui: &mut Ui) {
        let mut open_path: Option<PathBuf> = None;

        ui.columns(2, |cols| {
            // Left column: Top 200 largest files
            cols[0].heading("🔥 Top 200 最大文件");
            cols[0].separator();

            let top_len = self.tree.as_ref().unwrap().top_files.len();
            ScrollArea::vertical()
                .id_salt("top_files_scroll")
                .show_rows(&mut cols[0], 28.0, top_len, |ui, range| {
                    let tree = self.tree.as_ref().unwrap();
                    let total = tree.root().size.max(1) as f64;
                    for i in range {
                        let tf = &tree.top_files[i];
                        let pct = (tf.size as f64 / total) * 100.0;
                        ui.horizontal(|ui| {
                            ui.set_height(26.0);
                            ui.label(RichText::new(format!("#{:>3}", i + 1)).weak().monospace());
                            ui.label(
                                RichText::new(format!("{:>10}", format_bytes(tf.size)))
                                    .strong()
                                    .monospace()
                                    .color(Color32::from_rgb(240, 145, 95)),
                            );
                            ui.label(RichText::new(format!("({:.1}%)", pct)).weak().size(11.5));
                            let resp = ui.label(&tf.name);
                            resp.on_hover_text(tf.path.to_string_lossy().to_string());

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("定位").clicked() {
                                    open_path = Some(tf.path.clone());
                                }
                            });
                        });
                    }
                });

            // Right column: File extension breakdown
            cols[1].heading("📊 文件类型空间占用");
            cols[1].separator();

            let ext_len = self.tree.as_ref().unwrap().ext_stats.len().min(100);
            ScrollArea::vertical()
                .id_salt("ext_stats_scroll")
                .show_rows(&mut cols[1], 28.0, ext_len, |ui, range| {
                    let tree = self.tree.as_ref().unwrap();
                    let total = tree.root().size.max(1) as f64;
                    for i in range {
                        let st = &tree.ext_stats[i];
                        let ratio = (st.total_size as f64 / total).clamp(0.0, 1.0) as f32;
                        ui.horizontal(|ui| {
                            ui.set_height(26.0);
                            ui.add_sized(
                                [85.0, 22.0],
                                egui::Label::new(RichText::new(&st.ext).strong().monospace()),
                            );
                            ui.add_sized(
                                [95.0, 22.0],
                                egui::Label::new(
                                    RichText::new(format_bytes(st.total_size)).monospace(),
                                ),
                            );
                            ui.allocate_ui(Vec2::new(130.0, 18.0), |ui| {
                                let col = color_for_item(&st.ext, false);
                                draw_progress_bar(ui, ratio, col, &format!("{:.1}%", ratio * 100.0));
                            });
                            ui.label(
                                RichText::new(format!("{} 个", format_count(st.file_count)))
                                    .weak()
                                    .size(11.5),
                            );
                        });
                    }
                });
        });

        if let Some(p) = open_path {
            reveal_in_explorer(&p);
        }
    }
}

impl eframe::App for DiskScannerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_scan(ctx);
        self.render_top_bar(ctx);
        self.render_disk_sidebar(ctx);
        self.render_main_area(ctx);
    }
}

fn draw_progress_bar(ui: &mut Ui, ratio: f32, color: Color32, text: &str) {
    let desired = Vec2::new(ui.available_width().max(60.0), 16.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter();

    painter.rect_filled(rect, Rounding::same(4.0), Color32::from_gray(45));

    let fill_w = (rect.width() * ratio.clamp(0.0, 1.0)).max(if ratio > 0.0 { 2.0 } else { 0.0 });
    let fill_rect = egui::Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
    painter.rect_filled(fill_rect, Rounding::same(4.0), color);

    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(11.0),
        Color32::WHITE,
    );
}

fn brighten(c: Color32, delta: u8) -> Color32 {
    Color32::from_rgb(
        c.r().saturating_add(delta),
        c.g().saturating_add(delta),
        c.b().saturating_add(delta),
    )
}

fn reveal_in_explorer(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        if path.is_dir() {
            let _ = Command::new("explorer").arg(path).spawn();
        } else {
            let _ = Command::new("explorer")
                .arg(format!("/select,{}", path.display()))
                .spawn();
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg("-R").arg(path).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let target = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        let _ = Command::new("xdg-open").arg(target).spawn();
    }
}
