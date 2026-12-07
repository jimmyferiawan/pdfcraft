//! Batch Stamp & Live Preview dialog (standalone / unlocked mode only).

use std::sync::{Arc, Mutex};

use pdfcraft_engine::batch_stamp::{PageMode, StampAnchor, StampPlacementConfig, apply_stamp_to_pdf_bytes};

use crate::{PdfCraftApp, widgets};

#[derive(Clone, Debug)]
pub struct BatchStampItem {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub bytes: Vec<u8>,
    pub result_bytes: Option<Vec<u8>>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct BatchStampState {
    pub placement: StampPlacementConfig,
    pub specific_pages_input: String,
    pub items: Vec<BatchStampItem>,
    pub processing: bool,
    pub next_index: usize,
    pub error: Option<String>,
    pub pending_pick: Arc<Mutex<Option<Vec<(String, Vec<u8>)>>>>,
}

impl Default for BatchStampState {
    fn default() -> Self {
        Self {
            placement: StampPlacementConfig {
                page_mode: PageMode::First,
                x: 36.0,
                y: 36.0,
                width: 140.0,
                height: 44.0,
                anchor: StampAnchor::BottomRight,
                rotation: 0.0,
                opacity: 1.0,
                stamp_image_bytes: Vec::new(),
                stamp_text: Some("APPROVED".into()),
            },
            specific_pages_input: "1".into(),
            items: Vec::new(),
            processing: false,
            next_index: 0,
            error: None,
            pending_pick: Arc::new(Mutex::new(None)),
        }
    }
}

impl BatchStampState {
    pub fn add_files(&mut self, files: Vec<(String, Vec<u8>)>, max_files: usize, max_file_bytes: u64, max_total_bytes: u64) {
        self.error = None;
        let mut total_bytes: u64 = self.items.iter().map(|it| it.size).sum();
        for (name, bytes) in files {
            if self.items.len() >= max_files {
                self.error = Some(format!("Maximum {max_files} files per batch reached."));
                break;
            }
            let sz = bytes.len() as u64;
            if sz > max_file_bytes {
                self.error = Some(format!("{name} exceeds max file size ({} MiB).", max_file_bytes >> 20));
                continue;
            }
            if total_bytes.saturating_add(sz) > max_total_bytes {
                self.error = Some(format!("Batch total exceeds {} MiB limit.", max_total_bytes >> 20));
                break;
            }
            total_bytes += sz;
            let id = format!("doc-{}", self.items.len() + 1);
            self.items.push(BatchStampItem {
                id,
                name,
                size: sz,
                bytes,
                result_bytes: None,
                error: None,
            });
        }
    }
}

/// Process at most one batch-stamp item per frame so the UI stays responsive even on large PDFs.
pub(crate) fn tick(app: &mut PdfCraftApp, ctx: &egui::Context) {
    let picked = app
        .batch_stamp
        .pending_pick
        .lock()
        .ok()
        .and_then(|mut g| g.take());
    if let Some(files) = picked {
        app.batch_stamp.add_files(
            files,
            app.ui_config.max_batch_files,
            app.ui_config.max_file_bytes,
            app.ui_config.max_batch_total_bytes,
        );
    }
    if !app.batch_stamp.processing {
        return;
    }
    let idx = app.batch_stamp.next_index;
    if idx >= app.batch_stamp.items.len() {
        app.batch_stamp.processing = false;
        return;
    }
    let placement = app.batch_stamp.placement.clone();
    let input = std::mem::take(&mut app.batch_stamp.items[idx].bytes);
    match apply_stamp_to_pdf_bytes(&input, &placement) {
        Ok(out) => {
            app.batch_stamp.items[idx].result_bytes = Some(out);
            app.batch_stamp.items[idx].error = None;
        }
        Err(e) => {
            app.batch_stamp.items[idx].error = Some(e.to_string());
        }
    }
    app.batch_stamp.next_index += 1;
    if app.batch_stamp.next_index >= app.batch_stamp.items.len() {
        app.batch_stamp.processing = false;
    } else {
        ctx.request_repaint();
    }
}

pub(crate) fn show(app: &mut PdfCraftApp, ctx: &egui::Context) {
    if app.ui_config.lock_single_file {
        app.dialog = None;
        return;
    }
    let mut open = true;
    egui::Window::new("Batch Stamp & Preview")
        .open(&mut open)
        .resizable(true)
        .default_width(560.0)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if let Some(last) = app.last_stamp.clone()
                    && ui.button("Use Last Stamp Position").clicked()
                {
                    app.batch_stamp.placement = last;
                }
                if widgets::pill_button(ui, "Add PDFs…", false).clicked() && !app.batch_stamp.processing {
                    pick_pdfs(&app.batch_stamp.pending_pick, ui.ctx().clone());
                }
                if !app.batch_stamp.items.is_empty() && !app.batch_stamp.processing && ui.button("Clear List").clicked() {
                    app.batch_stamp.items.clear();
                    app.batch_stamp.next_index = 0;
                    app.batch_stamp.error = None;
                }
            });

            ui.separator();
            egui::Grid::new("batch-stamp-cfg").num_columns(4).spacing([8.0, 6.0]).show(ui, |ui| {
                ui.label("Pages:");
                let mut mode_idx = match app.batch_stamp.placement.page_mode {
                    PageMode::First => 0,
                    PageMode::Last => 1,
                    PageMode::All => 2,
                    PageMode::Specific(_) => 3,
                };
                egui::ComboBox::from_id_salt("bs-page-mode")
                    .selected_text(["First", "Last", "All", "Specific (1-based)"][mode_idx])
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut mode_idx, 0, "First");
                        ui.selectable_value(&mut mode_idx, 1, "Last");
                        ui.selectable_value(&mut mode_idx, 2, "All");
                        ui.selectable_value(&mut mode_idx, 3, "Specific (1-based)");
                    });
                app.batch_stamp.placement.page_mode = match mode_idx {
                    0 => PageMode::First,
                    1 => PageMode::Last,
                    2 => PageMode::All,
                    _ => {
                        let pages = app
                            .batch_stamp
                            .specific_pages_input
                            .split(',')
                            .filter_map(|s| s.trim().parse::<usize>().ok())
                            .filter(|&n| n > 0)
                            .map(|n| n - 1)
                            .collect();
                        PageMode::Specific(pages)
                    }
                };
                ui.label("Anchor:");
                egui::ComboBox::from_id_salt("bs-anchor")
                    .selected_text(format!("{:?}", app.batch_stamp.placement.anchor))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut app.batch_stamp.placement.anchor, StampAnchor::TopLeft, "TopLeft");
                        ui.selectable_value(&mut app.batch_stamp.placement.anchor, StampAnchor::BottomLeft, "BottomLeft");
                        ui.selectable_value(&mut app.batch_stamp.placement.anchor, StampAnchor::BottomRight, "BottomRight");
                    });
                ui.end_row();

                if matches!(app.batch_stamp.placement.page_mode, PageMode::Specific(_)) {
                    ui.label("Page numbers:");
                    ui.text_edit_singleline(&mut app.batch_stamp.specific_pages_input);
                    ui.label("");
                    ui.label("");
                    ui.end_row();
                }

                ui.label("X (pt):");
                ui.add(egui::DragValue::new(&mut app.batch_stamp.placement.x).speed(1.0));
                ui.label("Y (pt):");
                ui.add(egui::DragValue::new(&mut app.batch_stamp.placement.y).speed(1.0));
                ui.end_row();

                ui.label("Width (pt):");
                ui.add(egui::DragValue::new(&mut app.batch_stamp.placement.width).range(10.0..=2000.0).speed(1.0));
                ui.label("Height (pt):");
                ui.add(egui::DragValue::new(&mut app.batch_stamp.placement.height).range(10.0..=2000.0).speed(1.0));
                ui.end_row();

                ui.label("Opacity:");
                ui.add(egui::Slider::new(&mut app.batch_stamp.placement.opacity, 0.1..=1.0));
                ui.label("Text:");
                let mut text = app.batch_stamp.placement.stamp_text.clone().unwrap_or_default();
                if ui.text_edit_singleline(&mut text).changed() {
                    app.batch_stamp.placement.stamp_text = if text.trim().is_empty() { None } else { Some(text) };
                }
                ui.end_row();
            });

            if let Some(err) = &app.batch_stamp.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }

            ui.separator();
            ui.horizontal(|ui| {
                let can_run = !app.batch_stamp.items.is_empty() && !app.batch_stamp.processing;
                if ui.add_enabled(can_run, egui::Button::new("Run Batch Stamp")).clicked() {
                    app.batch_stamp.processing = true;
                    app.batch_stamp.next_index = 0;
                    ui.ctx().request_repaint();
                }
                if app.batch_stamp.processing {
                    let total = app.batch_stamp.items.len().max(1);
                    let frac = app.batch_stamp.next_index as f32 / total as f32;
                    ui.add(egui::ProgressBar::new(frac).text(format!("{}/{}", app.batch_stamp.next_index, total)));
                }
                ui.label(format!(
                    "Limits: max {} files, {} MiB/file, {} MiB total",
                    app.ui_config.max_batch_files,
                    app.ui_config.max_file_bytes >> 20,
                    app.ui_config.max_batch_total_bytes >> 20
                ));
            });

            ui.separator();
            let mut preview_target: Option<(String, Vec<u8>)> = None;
            let mut download_target: Option<(String, Vec<u8>)> = None;
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                for item in &app.batch_stamp.items {
                    ui.horizontal(|ui| {
                        ui.label(&item.name);
                        ui.label(format!("({:.1} KB)", item.size as f64 / 1024.0));
                        if let Some(err) = &item.error {
                            ui.colored_label(ui.visuals().error_fg_color, err);
                        } else if let Some(out) = &item.result_bytes {
                            ui.label("Stamped");
                            if ui.button("Preview").clicked() {
                                preview_target = Some((format!("stamped-{}", item.name), out.clone()));
                            }
                            if ui.button("Download").clicked() {
                                download_target = Some((format!("stamped-{}", item.name), out.clone()));
                            }
                        } else {
                            ui.label("Pending");
                        }
                    });
                }
            });

            if let Some((name, bytes)) = preview_target {
                let _ = app.open_bytes(&name, None, bytes);
                app.dialog = None;
            }
            if let Some((name, bytes)) = download_target {
                if let Some(save) = app.host_save.as_ref() {
                    let _ = save(&name, &bytes, false);
                } else {
                    #[cfg(target_arch = "wasm32")]
                    let _ = crate::editing::download(&name, &bytes);
                }
            }
        });
    if !open {
        app.dialog = None;
    }
}

fn pick_pdfs(pending: &Arc<Mutex<Option<Vec<(String, Vec<u8>)>>>>, ctx: egui::Context) {
    let pending = pending.clone();
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_futures::spawn_local(async move {
        let Some(files) = rfd::AsyncFileDialog::new().add_filter("PDF", &["pdf"]).pick_files().await else {
            return;
        };
        let mut loaded = Vec::with_capacity(files.len());
        for f in files {
            let name = f.file_name();
            let bytes = f.read().await;
            loaded.push((name, bytes));
        }
        if let Ok(mut g) = pending.lock() {
            *g = Some(loaded);
        }
        ctx.request_repaint();
    });
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(paths) = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).pick_files() {
            let mut loaded = Vec::with_capacity(paths.len());
            for p in paths {
                if let Ok(bytes) = std::fs::read(&p) {
                    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "document.pdf".into());
                    loaded.push((name, bytes));
                }
            }
            if let Ok(mut g) = pending.lock() {
                *g = Some(loaded);
            }
            ctx.request_repaint();
        }
    }
}
