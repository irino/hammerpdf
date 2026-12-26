//! Modern Document Shelf view: browse a local or hot-watched folder as a responsive thumbnail
//! grid, reorder items by drag-and-drop, preview selected documents, and run background
//! stack/unstack operations without blocking the UI thread.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use crate::PdfCraftApp;
use crate::panels::human_size;

#[cfg(not(target_arch = "wasm32"))]
mod thumbs;

#[cfg(not(target_arch = "wasm32"))]
use pdfcraft_engine::shelf::{
    HotFolderConfig, HotFolderWatcher, ShelfEntry, ShelfFilter, ShelfItemKind, ShelfJob, ShelfJobEvent, ShelfJobQueue, StackOptions, UnstackOptions,
    WatchEvent, scan_folder,
};
#[cfg(not(target_arch = "wasm32"))]
use thumbs::{ThumbEvent, ThumbWorker};

/// Kind filter pill in the shelf toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShelfKindFilter {
    #[default]
    All,
    Pdf,
    Image,
}

/// Persistent UI state for the Document Shelf view.
pub struct ShelfTab {
    pub open: bool,
    pub focused: bool,
    pub folder: Option<PathBuf>,
    pub search: String,
    pub kind_filter: ShelfKindFilter,
    pub card_width: f32,
    pub watch_enabled: bool,
    pub status_message: Option<(String, bool)>,
    #[cfg(not(target_arch = "wasm32"))]
    entries: Vec<ShelfEntry>,
    #[cfg(not(target_arch = "wasm32"))]
    selected: BTreeSet<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    anchor: Option<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    textures: HashMap<String, Option<egui::TextureHandle>>,
    #[cfg(not(target_arch = "wasm32"))]
    thumb_worker: Option<ThumbWorker>,
    #[cfg(not(target_arch = "wasm32"))]
    watcher: Option<HotFolderWatcher>,
    #[cfg(not(target_arch = "wasm32"))]
    job_queue: Option<ShelfJobQueue>,
    #[cfg(not(target_arch = "wasm32"))]
    running_jobs: usize,
    #[cfg(not(target_arch = "wasm32"))]
    drag_source: Option<PathBuf>,
}

impl Default for ShelfTab {
    fn default() -> Self {
        Self {
            open: false,
            focused: false,
            folder: None,
            search: String::new(),
            kind_filter: ShelfKindFilter::All,
            card_width: 176.0,
            watch_enabled: true,
            status_message: None,
            #[cfg(not(target_arch = "wasm32"))]
            entries: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            selected: BTreeSet::new(),
            #[cfg(not(target_arch = "wasm32"))]
            anchor: None,
            #[cfg(not(target_arch = "wasm32"))]
            textures: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            thumb_worker: None,
            #[cfg(not(target_arch = "wasm32"))]
            watcher: None,
            #[cfg(not(target_arch = "wasm32"))]
            job_queue: None,
            #[cfg(not(target_arch = "wasm32"))]
            running_jobs: 0,
            #[cfg(not(target_arch = "wasm32"))]
            drag_source: None,
        }
    }
}

impl PdfCraftApp {
    /// Whether the Document Shelf is currently occupying the main pane.
    pub fn shelf_showing(&self) -> bool {
        self.shelf_tab.open && self.shelf_tab.focused
    }

    /// Brings the Document Shelf into view in the main pane.
    pub fn open_shelf(&mut self) {
        self.shelf_tab.open = true;
        self.shelf_tab.focused = true;
        self.combine_tab.focused = false;
        self.active = None;
    }

    /// Leaves the Document Shelf view and returns to Home.
    pub fn close_shelf(&mut self) {
        self.shelf_tab.focused = false;
    }
}

/// Renders the Document Shelf inside the main pane.
pub(crate) fn page(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        ui.centered_and_justified(|ui| {
            ui.label(tl!("Document Shelf is available in the desktop app."));
        });
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        desktop::page(app, ui);
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod desktop {
    use super::{
        HotFolderConfig, HotFolderWatcher, PathBuf, PdfCraftApp, ShelfEntry, ShelfFilter, ShelfItemKind, ShelfJob, ShelfJobEvent, ShelfJobQueue,
        ShelfKindFilter, StackOptions, ThumbEvent, ThumbWorker, UnstackOptions, WatchEvent, human_size, scan_folder, thumbs,
    };

    enum PendingAction {
        None,
        GoHome,
        PickFolder,
        Refresh,
        ToggleWatch,
        OpenFile(PathBuf),
        StackSelected,
        UnstackSelected(PathBuf),
        ClearSelection,
        Reorder { from: PathBuf, to: PathBuf },
    }

    pub(super) fn page(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
        poll_background(app, ui.ctx());

        let mut action = PendingAction::None;
        let visuals = ui.visuals().clone();

        egui::Frame::NONE.fill(visuals.panel_fill).inner_margin(egui::Margin::same(16)).show(ui, |ui| {
            toolbar(app, ui, &mut action);
            ui.add_space(10.0);
            status_and_actions(app, ui, &mut action);
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(10.0);

            if app.shelf_tab.folder.is_none() {
                empty_folder_state(ui, &mut action);
                return;
            }

            let show_preview = ui.available_width() >= 860.0 && app.shelf_tab.selected.len() == 1;
            let preview_width = 280.0;
            let gap = 16.0;
            let grid_width = if show_preview { (ui.available_width() - preview_width - gap).max(240.0) } else { ui.available_width() };

            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(egui::vec2(grid_width, ui.available_height()), egui::Layout::top_down(egui::Align::Min), |ui| {
                    thumbnail_grid(app, ui, grid_width, &mut action);
                });
                if show_preview {
                    ui.add_space(gap);
                    ui.allocate_ui_with_layout(egui::vec2(preview_width, ui.available_height()), egui::Layout::top_down(egui::Align::Min), |ui| {
                        preview_panel(app, ui, &mut action);
                    });
                }
            });
        });

        apply_action(app, action);
    }

    fn poll_background(app: &mut PdfCraftApp, ctx: &egui::Context) {
        let mut changed = false;
        if let Some(worker) = app.shelf_tab.thumb_worker.as_mut() {
            for event in worker.drain() {
                match event {
                    ThumbEvent::Ready(px) => {
                        let image = egui::ColorImage::from_rgba_unmultiplied([px.width as usize, px.height as usize], &px.rgba);
                        let tex = ctx.load_texture(format!("shelf-thumb-{}", px.key), image, egui::TextureOptions::LINEAR);
                        app.shelf_tab.textures.insert(px.key, Some(tex));
                        changed = true;
                    }
                    ThumbEvent::Failed { key } => {
                        app.shelf_tab.textures.insert(key, None);
                    }
                }
            }
        }
        let mut needs_rescan = false;
        if let Some(watcher) = app.shelf_tab.watcher.as_ref() {
            while let Ok(evt) = watcher.receiver().try_recv() {
                match evt {
                    WatchEvent::Ready(_) | WatchEvent::Modified(_) | WatchEvent::Removed(_) => needs_rescan = true,
                    WatchEvent::Error(msg) => {
                        app.shelf_tab.status_message = Some((msg, true));
                    }
                }
            }
        }
        if needs_rescan {
            reload_entries(app);
            changed = true;
        }
        if let Some(queue) = app.shelf_tab.job_queue.as_ref() {
            let mut finished_any = false;
            while let Ok(evt) = queue.events().try_recv() {
                match evt {
                    ShelfJobEvent::Started { .. } => {}
                    ShelfJobEvent::StackDone { result, .. } => {
                        app.shelf_tab.running_jobs = app.shelf_tab.running_jobs.saturating_sub(1);
                        let name = result.output_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        app.shelf_tab.status_message =
                            Some((format!("Stacked {} files into {name} ({} pages).", result.source_count, result.total_pages), false));
                        finished_any = true;
                    }
                    ShelfJobEvent::UnstackDone { result, .. } => {
                        app.shelf_tab.running_jobs = app.shelf_tab.running_jobs.saturating_sub(1);
                        app.shelf_tab.status_message = Some((format!("Unstacked into {} single-page PDFs.", result.outputs.len()), false));
                        finished_any = true;
                    }
                    ShelfJobEvent::Failed { error, .. } => {
                        app.shelf_tab.running_jobs = app.shelf_tab.running_jobs.saturating_sub(1);
                        app.shelf_tab.status_message = Some((error, true));
                        changed = true;
                    }
                    ShelfJobEvent::Cancelled { .. } => {
                        app.shelf_tab.running_jobs = app.shelf_tab.running_jobs.saturating_sub(1);
                        app.shelf_tab.status_message = Some(("Operation cancelled.".into(), false));
                        changed = true;
                    }
                }
            }
            if finished_any {
                reload_entries(app);
                changed = true;
            }
        }
        if changed || app.shelf_tab.running_jobs > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }

    fn toolbar(app: &mut PdfCraftApp, ui: &mut egui::Ui, action: &mut PendingAction) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("← Home").clicked() {
                *action = PendingAction::GoHome;
            }
            ui.add_space(6.0);
            ui.heading(tl!("Document Shelf"));
            ui.add_space(10.0);
            if ui.button("Open folder…").clicked() {
                *action = PendingAction::PickFolder;
            }
            if let Some(folder) = &app.shelf_tab.folder {
                let display = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| folder.to_string_lossy().into_owned());
                ui.label(egui::RichText::new(display).weak()).on_hover_text(folder.to_string_lossy());
                if ui.button("Refresh").clicked() {
                    *action = PendingAction::Refresh;
                }
                let watch_label = if app.shelf_tab.watch_enabled { "● Watching" } else { "○ Watch off" };
                let watch_btn = if app.shelf_tab.watch_enabled {
                    egui::Button::new(egui::RichText::new(watch_label).color(ui.visuals().selection.stroke.color))
                } else {
                    egui::Button::new(watch_label)
                };
                if ui.add(watch_btn).on_hover_text("Automatically detect new or changed files in this folder").clicked() {
                    *action = PendingAction::ToggleWatch;
                }
            }
        });
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut app.shelf_tab.kind_filter, ShelfKindFilter::All, "All");
            ui.selectable_value(&mut app.shelf_tab.kind_filter, ShelfKindFilter::Pdf, "PDF");
            ui.selectable_value(&mut app.shelf_tab.kind_filter, ShelfKindFilter::Image, "Images");
            ui.add_space(12.0);
            ui.add(egui::TextEdit::singleline(&mut app.shelf_tab.search).hint_text("Filter by file name…").desired_width(220.0));
            ui.add_space(12.0);
            ui.label(egui::RichText::new("Size").weak());
            ui.add(egui::Slider::new(&mut app.shelf_tab.card_width, 120.0..=240.0).show_value(false));
        });
    }

    fn status_and_actions(app: &mut PdfCraftApp, ui: &mut egui::Ui, action: &mut PendingAction) {
        let selected_count = app.shelf_tab.selected.len();
        let single_pdf = (selected_count == 1)
            .then(|| app.shelf_tab.selected.iter().next().cloned())
            .flatten()
            .filter(|p| app.shelf_tab.entries.iter().any(|e| &e.path == p && e.kind == ShelfItemKind::Pdf));

        ui.horizontal_wrapped(|ui| {
            if selected_count > 0 {
                ui.label(egui::RichText::new(format!("{selected_count} selected")).strong());
                let stack_enabled = selected_count >= 2 && app.shelf_tab.running_jobs == 0;
                if ui.add_enabled(stack_enabled, egui::Button::new("Stack into PDF…")).clicked() {
                    *action = PendingAction::StackSelected;
                }
                if let Some(pdf_path) = single_pdf {
                    if ui.button("Open").clicked() {
                        *action = PendingAction::OpenFile(pdf_path.clone());
                    }
                    if ui.add_enabled(app.shelf_tab.running_jobs == 0, egui::Button::new("Unstack PDF…")).clicked() {
                        *action = PendingAction::UnstackSelected(pdf_path);
                    }
                }
                if ui.button("Clear").clicked() {
                    *action = PendingAction::ClearSelection;
                }
            } else {
                ui.label(
                    egui::RichText::new(format!("{} items · Drag cards to reorder · Double-click PDF to open", app.shelf_tab.entries.len())).weak(),
                );
            }

            if app.shelf_tab.running_jobs > 0 {
                ui.add_space(10.0);
                ui.spinner();
                ui.label("Processing in background…");
            }
        });

        if let Some((msg, is_err)) = app.shelf_tab.status_message.clone() {
            ui.add_space(6.0);
            let tone = if is_err { ui.visuals().error_fg_color } else { ui.visuals().selection.stroke.color };
            egui::Frame::NONE
                .fill(ui.visuals().widgets.inactive.bg_fill)
                .stroke(egui::Stroke::new(1.0, tone))
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(msg).color(tone));
                        if ui.small_button("✕").clicked() {
                            app.shelf_tab.status_message = None;
                        }
                    });
                });
        }
    }

    fn empty_folder_state(ui: &mut egui::Ui, action: &mut PendingAction) {
        ui.vertical_centered(|ui| {
            ui.add_space(80.0);
            ui.heading("Browse a folder of PDFs and images");
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(
                    "Pick a local folder or scanner hot folder to view thumbnails, reorder files, stack them into a PDF, or split multi-page PDFs.",
                )
                .weak(),
            );
            ui.add_space(16.0);
            if ui.button("Open folder…").clicked() {
                *action = PendingAction::PickFolder;
            }
        });
    }

    fn filtered_entries(app: &PdfCraftApp) -> Vec<ShelfEntry> {
        let needle = app.shelf_tab.search.trim().to_lowercase();
        app.shelf_tab
            .entries
            .iter()
            .filter(|e| match app.shelf_tab.kind_filter {
                ShelfKindFilter::All => true,
                ShelfKindFilter::Pdf => e.kind == ShelfItemKind::Pdf,
                ShelfKindFilter::Image => e.kind == ShelfItemKind::Image,
            })
            .filter(|e| needle.is_empty() || e.file_name.to_lowercase().contains(&needle))
            .cloned()
            .collect()
    }

    fn thumbnail_grid(app: &mut PdfCraftApp, ui: &mut egui::Ui, avail_width: f32, action: &mut PendingAction) {
        let visible = filtered_entries(app);
        if visible.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(60.0);
                ui.label(egui::RichText::new("No matching PDF or image files in this folder.").weak());
            });
            return;
        }
        ensure_thumb_worker(app);
        let spacing = 12.0;
        let card_w = app.shelf_tab.card_width;
        let card_h = (card_w * 1.28).round();
        let cols = (((avail_width + spacing) / (card_w + spacing)).floor() as usize).max(1);
        let order: Vec<PathBuf> = visible.iter().map(|e| e.path.clone()).collect();

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for row in visible.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = spacing;
                    for entry in row {
                        draw_card(app, ui, entry, &order, egui::vec2(card_w, card_h), action);
                    }
                });
                ui.add_space(spacing);
            }
        });
    }

    fn draw_card(app: &mut PdfCraftApp, ui: &mut egui::Ui, entry: &ShelfEntry, order: &[PathBuf], size: egui::Vec2, action: &mut PendingAction) {
        let key = thumbs::key_for(entry);
        let texture = match app.shelf_tab.textures.get(&key) {
            Some(tex) => tex.clone(),
            None => {
                if let Some(worker) = app.shelf_tab.thumb_worker.as_mut() {
                    worker.request(entry);
                }
                None
            }
        };

        let is_selected = app.shelf_tab.selected.contains(&entry.path);
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
        let visuals = ui.visuals();
        let bg = if is_selected {
            visuals.selection.bg_fill.linear_multiply(0.35)
        } else if response.hovered() {
            visuals.widgets.hovered.bg_fill
        } else {
            visuals.widgets.inactive.bg_fill
        };
        let border = if is_selected {
            egui::Stroke::new(2.0, visuals.selection.stroke.color)
        } else if response.hovered() {
            visuals.widgets.hovered.bg_stroke
        } else {
            visuals.widgets.noninteractive.bg_stroke
        };

        let painter = ui.painter();
        painter.rect(rect, egui::CornerRadius::same(8), bg, border, egui::StrokeKind::Inside);

        let thumb_rect = egui::Rect::from_min_max(rect.min + egui::vec2(10.0, 10.0), egui::pos2(rect.max.x - 10.0, rect.max.y - 48.0));
        painter.rect_filled(thumb_rect, egui::CornerRadius::same(4), visuals.window_fill);
        if let Some(tex) = texture {
            let img_size = tex.size_vec2();
            let scale = (thumb_rect.width() / img_size.x.max(1.0)).min(thumb_rect.height() / img_size.y.max(1.0));
            let drawn = img_size * scale;
            let dst = egui::Rect::from_center_size(thumb_rect.center(), drawn);
            painter.image(tex.id(), dst, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
        } else {
            painter.text(
                thumb_rect.center(),
                egui::Align2::CENTER_CENTER,
                entry.kind.label(),
                egui::FontId::proportional(14.0),
                visuals.weak_text_color(),
            );
        }

        let badge_pos = thumb_rect.min + egui::vec2(6.0, 6.0);
        let badge_rect = egui::Rect::from_min_size(badge_pos, egui::vec2(42.0, 18.0));
        painter.rect_filled(badge_rect, egui::CornerRadius::same(4), bg.linear_multiply(0.9));
        painter.text(badge_rect.center(), egui::Align2::CENTER_CENTER, entry.kind.label(), egui::FontId::proportional(10.0), visuals.text_color());

        let name_rect = egui::Rect::from_min_max(egui::pos2(rect.min.x + 10.0, rect.max.y - 42.0), egui::pos2(rect.max.x - 10.0, rect.max.y - 22.0));
        let clipped_name = truncate_label(&entry.file_name, (size.x / 8.5) as usize);
        painter.text(name_rect.left_center(), egui::Align2::LEFT_CENTER, clipped_name, egui::FontId::proportional(12.0), visuals.text_color());
        let meta_text = human_size(usize::try_from(entry.size_bytes).unwrap_or(usize::MAX));
        let meta_pos = egui::pos2(rect.min.x + 10.0, rect.max.y - 14.0);
        painter.text(meta_pos, egui::Align2::LEFT_CENTER, meta_text, egui::FontId::proportional(10.5), visuals.weak_text_color());

        if response.drag_started() {
            app.shelf_tab.drag_source = Some(entry.path.clone());
        }
        if response.hovered() && app.shelf_tab.drag_source.as_ref().is_some_and(|src| src != &entry.path) {
            let x = rect.min.x + 1.0;
            painter.line_segment(
                [egui::pos2(x, rect.min.y + 6.0), egui::pos2(x, rect.max.y - 6.0)],
                egui::Stroke::new(3.0, visuals.selection.stroke.color),
            );
        }
        if response.drag_stopped() {
            app.shelf_tab.drag_source = None;
        }
        if ui.input(|i| i.pointer.any_released())
            && response.hovered()
            && let Some(from) = app.shelf_tab.drag_source.take()
            && from != entry.path
        {
            *action = PendingAction::Reorder { from, to: entry.path.clone() };
        }

        if response.double_clicked() && entry.kind == ShelfItemKind::Pdf {
            *action = PendingAction::OpenFile(entry.path.clone());
        } else if response.clicked() {
            let mods = ui.input(|i| i.modifiers);
            handle_selection(app, &entry.path, order, mods);
        }
        response.on_hover_text(&entry.file_name);
    }

    fn handle_selection(app: &mut PdfCraftApp, path: &PathBuf, order: &[PathBuf], mods: egui::Modifiers) {
        if mods.shift
            && let Some(anchor) = app.shelf_tab.anchor.clone()
            && let (Some(a), Some(b)) = (order.iter().position(|p| p == &anchor), order.iter().position(|p| p == path))
        {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            app.shelf_tab.selected.clear();
            for p in &order[lo..=hi] {
                app.shelf_tab.selected.insert(p.clone());
            }
            return;
        }
        if mods.command || mods.ctrl {
            if !app.shelf_tab.selected.remove(path) {
                app.shelf_tab.selected.insert(path.clone());
            }
            app.shelf_tab.anchor = Some(path.clone());
            return;
        }
        app.shelf_tab.selected.clear();
        app.shelf_tab.selected.insert(path.clone());
        app.shelf_tab.anchor = Some(path.clone());
    }

    fn preview_panel(app: &mut PdfCraftApp, ui: &mut egui::Ui, action: &mut PendingAction) {
        let Some(selected_path) = app.shelf_tab.selected.iter().next().cloned() else {
            return;
        };
        let Some(entry) = app.shelf_tab.entries.iter().find(|e| e.path == selected_path).cloned() else {
            return;
        };
        let visuals = ui.visuals().clone();
        egui::Frame::NONE
            .fill(visuals.widgets.inactive.bg_fill)
            .stroke(visuals.widgets.noninteractive.bg_stroke)
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.label(egui::RichText::new("Preview").strong());
                ui.add_space(8.0);
                let key = thumbs::key_for(&entry);
                let box_size = egui::vec2(ui.available_width(), 240.0);
                let (rect, _) = ui.allocate_exact_size(box_size, egui::Sense::hover());
                ui.painter().rect_filled(rect, egui::CornerRadius::same(6), visuals.window_fill);
                if let Some(Some(tex)) = app.shelf_tab.textures.get(&key) {
                    let img_size = tex.size_vec2();
                    let scale = (rect.width() / img_size.x.max(1.0)).min(rect.height() / img_size.y.max(1.0));
                    let dst = egui::Rect::from_center_size(rect.center(), img_size * scale);
                    ui.painter().image(tex.id(), dst, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                }
                ui.add_space(10.0);
                ui.label(egui::RichText::new(&entry.file_name).strong());
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(format!("{} · {}", entry.kind.label(), human_size(usize::try_from(entry.size_bytes).unwrap_or(usize::MAX))))
                        .weak(),
                );
                if let Some(dt) = entry.modified {
                    ui.label(egui::RichText::new(dt.format("%Y-%m-%d %H:%M").to_string()).weak());
                }
                ui.add_space(10.0);
                if entry.kind == ShelfItemKind::Pdf {
                    if ui.button("Open in viewer").clicked() {
                        *action = PendingAction::OpenFile(entry.path.clone());
                    }
                    if ui.add_enabled(app.shelf_tab.running_jobs == 0, egui::Button::new("Unstack PDF…")).clicked() {
                        *action = PendingAction::UnstackSelected(entry.path);
                    }
                }
            });
    }

    fn apply_action(app: &mut PdfCraftApp, action: PendingAction) {
        match action {
            PendingAction::None => {}
            PendingAction::GoHome => app.close_shelf(),
            PendingAction::PickFolder => {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    set_folder(app, dir);
                }
            }
            PendingAction::Refresh => reload_entries(app),
            PendingAction::ToggleWatch => {
                app.shelf_tab.watch_enabled = !app.shelf_tab.watch_enabled;
                restart_watcher(app);
            }
            PendingAction::OpenFile(path) => {
                if let crate::state::OpenOutcome::Failed(err) = app.open_path(&path.to_string_lossy()) {
                    app.shelf_tab.status_message = Some((err, true));
                }
            }
            PendingAction::StackSelected => start_stack(app),
            PendingAction::UnstackSelected(pdf_path) => start_unstack(app, pdf_path),
            PendingAction::ClearSelection => {
                app.shelf_tab.selected.clear();
                app.shelf_tab.anchor = None;
            }
            PendingAction::Reorder { from, to } => {
                if let (Some(fi), Some(ti)) =
                    (app.shelf_tab.entries.iter().position(|e| e.path == from), app.shelf_tab.entries.iter().position(|e| e.path == to))
                {
                    let item = app.shelf_tab.entries.remove(fi);
                    app.shelf_tab.entries.insert(ti, item);
                }
            }
        }
    }

    fn set_folder(app: &mut PdfCraftApp, dir: PathBuf) {
        app.shelf_tab.folder = Some(dir);
        app.shelf_tab.selected.clear();
        app.shelf_tab.anchor = None;
        app.shelf_tab.textures.clear();
        app.shelf_tab.status_message = None;
        reload_entries(app);
        restart_watcher(app);
    }

    fn reload_entries(app: &mut PdfCraftApp) {
        let Some(folder) = app.shelf_tab.folder.clone() else {
            return;
        };
        match scan_folder(&folder, &ShelfFilter::default()) {
            Ok(list) => {
                app.shelf_tab.entries = list;
                app.shelf_tab.selected.retain(|p| app.shelf_tab.entries.iter().any(|e| &e.path == p));
            }
            Err(err) => {
                app.shelf_tab.status_message = Some((err.to_string(), true));
            }
        }
    }

    fn restart_watcher(app: &mut PdfCraftApp) {
        app.shelf_tab.watcher = None;
        if !app.shelf_tab.watch_enabled {
            return;
        }
        let Some(folder) = app.shelf_tab.folder.clone() else {
            return;
        };
        let mut cfg = HotFolderConfig::new(folder);
        cfg.emit_initial = false;
        if let Ok(watcher) = HotFolderWatcher::start(cfg) {
            app.shelf_tab.watcher = Some(watcher);
        }
    }

    fn ensure_thumb_worker(app: &mut PdfCraftApp) {
        if app.shelf_tab.thumb_worker.is_none() {
            let cache_dir = app.shelf_tab.folder.as_ref().map(|_| std::env::temp_dir().join("hammerpdf-shelf-thumbs"));
            app.shelf_tab.thumb_worker = ThumbWorker::start(cache_dir);
        }
    }

    fn ensure_job_queue(app: &mut PdfCraftApp) -> bool {
        if app.shelf_tab.job_queue.is_none() {
            match ShelfJobQueue::start() {
                Ok(queue) => app.shelf_tab.job_queue = Some(queue),
                Err(err) => {
                    app.shelf_tab.status_message = Some((err.to_string(), true));
                    return false;
                }
            }
        }
        true
    }

    fn start_stack(app: &mut PdfCraftApp) {
        let sources: Vec<PathBuf> =
            app.shelf_tab.entries.iter().filter(|e| app.shelf_tab.selected.contains(&e.path)).map(|e| e.path.clone()).collect();
        if sources.len() < 2 {
            return;
        }
        let mut dialog = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).set_file_name("stacked.pdf");
        if let Some(folder) = &app.shelf_tab.folder {
            dialog = dialog.set_directory(folder);
        }
        let Some(output_path) = dialog.save_file() else {
            return;
        };
        if !ensure_job_queue(app) {
            return;
        }
        if let Some(queue) = app.shelf_tab.job_queue.as_ref() {
            match queue.submit(ShelfJob::Stack { sources, output_path, options: StackOptions::default() }) {
                Ok(_) => app.shelf_tab.running_jobs += 1,
                Err(err) => app.shelf_tab.status_message = Some((err.to_string(), true)),
            }
        }
    }

    fn start_unstack(app: &mut PdfCraftApp, source_pdf: PathBuf) {
        let mut dialog = rfd::FileDialog::new();
        if let Some(folder) = &app.shelf_tab.folder {
            dialog = dialog.set_directory(folder);
        }
        let Some(output_dir) = dialog.pick_folder() else {
            return;
        };
        if !ensure_job_queue(app) {
            return;
        }
        if let Some(queue) = app.shelf_tab.job_queue.as_ref() {
            match queue.submit(ShelfJob::Unstack { source_pdf, output_dir, options: UnstackOptions::default() }) {
                Ok(_) => app.shelf_tab.running_jobs += 1,
                Err(err) => app.shelf_tab.status_message = Some((err.to_string(), true)),
            }
        }
    }

    fn truncate_label(text: &str, max_chars: usize) -> String {
        let count = text.chars().count();
        if max_chars <= 3 || count <= max_chars {
            return text.to_owned();
        }
        let head: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}
