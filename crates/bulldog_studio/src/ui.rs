//! Native dark-studio `egui` interface for **Bulldog Studio** (`bulldog_studio`).
//!
//! Layout:
//! - **Top Bar:** Workspace templates, test plate selector, preview resolution, Before/After
//!   split, Live Scopes overlay, Handle toggle, and `--session` Apply button.
//! - **Left Panel:** Searchable catalog of all 152 OpenFX plugins across 9 suites + live
//!   multi-effect stack editor (Enable, Solo, Move Up/Down, Remove, Save/Load).
//! - **Center Viewport:** Aspect-preserved live render + interactive vector `OverlaySession`
//!   handles (lines, dashed guides, circles/diamonds/crosshairs/squares, hover & drag labels)
//!   + bottom timeline transport bar.
//! - **Right Panel:** Auto-generated native inspector for every `ParamKind` + Reset Defaults +
//!   `.bdpreset` Import/Export.

use std::path::Path;

use bulldog_core::{
    CURRENT_PACKAGE_VERSION, HandleShape, OverlayDrawCmd, ParamKind, ParamValue, StringParamMode,
    UpdateStatus, open_release_url, safe_clamp_f32, safe_clamp_f64, subdivide_dashed_segment,
};
use egui::{
    Color32, ColorImage, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};

use crate::catalog::{SUITE_FILTERS, WorkspaceTemplate};
use crate::plates::TestPlateKind;
use crate::state::{PreviewResolution, StudioAppState, UpdateCheckUiState};

const ACCENT_AMBER: Color32 = Color32::from_rgb(242, 184, 46);
const ACCENT_GREEN: Color32 = Color32::from_rgb(66, 196, 118);
const PANEL_BG: Color32 = Color32::from_rgb(22, 24, 29);
const VIEWPORT_BG: Color32 = Color32::from_rgb(13, 15, 19);

/// Holds GPU texture handle and draws the complete studio UI each frame.
pub struct StudioUiRenderer {
    preview_texture: Option<TextureHandle>,
    texture_version: u64,
}

impl core::fmt::Debug for StudioUiRenderer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("StudioUiRenderer")
            .field("has_texture", &self.preview_texture.is_some())
            .field("texture_version", &self.texture_version)
            .finish()
    }
}

impl Default for StudioUiRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl StudioUiRenderer {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            preview_texture: None,
            texture_version: 0,
        }
    }

    /// Applies custom dark studio theme once during context initialization.
    pub fn configure_style(ctx: &egui::Context) {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = PANEL_BG;
        visuals.window_fill = PANEL_BG;
        visuals.extreme_bg_color = VIEWPORT_BG;
        visuals.selection.bg_fill = Color32::from_rgb(66, 52, 22);
        visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_AMBER);
        ctx.set_visuals(visuals);
    }

    /// Draws the complete `bulldog_studio` workspace for one frame.
    pub fn draw(&mut self, ctx: &egui::Context, state: &mut StudioAppState) {
        let _ = state.poll_update_check();
        if state.dirty || self.preview_texture.is_none() {
            if let Err(err) = state.render_preview_if_dirty() {
                state.status_message = format!("Render error: {err}");
            } else if !state.cached_rgba.is_empty()
                && state.cached_size.0 > 0
                && state.cached_size.1 > 0
            {
                let img = ColorImage::from_rgba_unmultiplied(
                    [state.cached_size.0 as usize, state.cached_size.1 as usize],
                    &state.cached_rgba,
                );
                self.texture_version = self.texture_version.saturating_add(1);
                if let Some(tex) = &mut self.preview_texture {
                    tex.set(img, TextureOptions::LINEAR);
                } else {
                    self.preview_texture =
                        Some(ctx.load_texture("bulldog_preview", img, TextureOptions::LINEAR));
                }
            }
        }

        draw_top_bar(ctx, state);
        draw_bottom_timeline(ctx, state);
        draw_left_panel(ctx, state);
        draw_right_inspector(ctx, state);
        draw_center_viewport(ctx, state, self.preview_texture.as_ref());
        draw_update_dialog(ctx, state);
    }
}

fn draw_top_bar(ctx: &egui::Context, state: &mut StudioAppState) {
    egui::TopBottomPanel::top("bulldog_top_bar")
        .exact_height(42.0)
        .show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(
                    RichText::new("BULLDOG STUDIO")
                        .strong()
                        .color(ACCENT_AMBER)
                        .size(15.0),
                );
                ui.separator();

                egui::ComboBox::from_id_salt("workspace_templates")
                    .selected_text("Workspaces")
                    .width(135.0)
                    .show_ui(ui, |ui| {
                        for &tpl in WorkspaceTemplate::ALL {
                            if ui.selectable_label(false, tpl.label()).clicked() {
                                state.apply_workspace_template(tpl);
                            }
                        }
                    });

                egui::ComboBox::from_id_salt("test_plate_combo")
                    .selected_text(state.plate_kind.label())
                    .width(155.0)
                    .show_ui(ui, |ui| {
                        for &kind in TestPlateKind::ALL {
                            if ui
                                .selectable_label(state.plate_kind == kind, kind.label())
                                .clicked()
                            {
                                state.set_plate_kind(kind);
                            }
                        }
                    });

                egui::ComboBox::from_id_salt("preview_res_combo")
                    .selected_text(state.preview_res.label())
                    .width(82.0)
                    .show_ui(ui, |ui| {
                        for &res in PreviewResolution::ALL {
                            if ui
                                .selectable_label(state.preview_res == res, res.label())
                                .clicked()
                            {
                                state.set_preview_resolution(res);
                            }
                        }
                    });

                ui.separator();

                if ui.checkbox(&mut state.split_enabled, "Split A/B").changed() {
                    state.dirty = true;
                }
                if state.split_enabled {
                    let slider =
                        egui::Slider::new(&mut state.split_u, 0.05..=0.95).show_value(false);
                    if ui.add_sized([80.0, 18.0], slider).changed() {
                        state.dirty = true;
                    }
                }

                if ui.checkbox(&mut state.scopes_enabled, "Scopes").changed() {
                    state.dirty = true;
                }

                ui.checkbox(&mut state.show_overlay_handles, "Handles");

                if state.active_session.is_some() {
                    ui.separator();
                    let btn = egui::Button::new(
                        RichText::new("Apply & Return to Host")
                            .strong()
                            .color(Color32::BLACK),
                    )
                    .fill(ACCENT_GREEN);
                    if ui.add(btn).clicked() {
                        match state.apply_session_file() {
                            Ok(()) => state.request_close = true,
                            Err(err) => {
                                state.status_message = format!("Session apply failed: {err}")
                            }
                        }
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let checking = state.is_checking_updates();
                    let label = if checking {
                        "Checking..."
                    } else {
                        "Check Updates"
                    };
                    if ui
                        .add_enabled(!checking, egui::Button::new(label))
                        .on_hover_text(format!(
                            "Current version v{CURRENT_PACKAGE_VERSION} — check GitHub Releases"
                        ))
                        .clicked()
                    {
                        state.start_update_check();
                    }

                    match &state.update_state {
                        UpdateCheckUiState::Completed(UpdateStatus::UpdateAvailable {
                            latest,
                            ..
                        }) => {
                            let badge = egui::Button::new(
                                RichText::new(format!("Update {}", latest.tag_name))
                                    .strong()
                                    .color(Color32::BLACK),
                            )
                            .fill(ACCENT_AMBER);
                            if ui.add(badge).clicked() {
                                state.update_dialog_open = true;
                            }
                        }
                        UpdateCheckUiState::Completed(UpdateStatus::UpToDate {
                            current, ..
                        }) => {
                            ui.label(
                                RichText::new(format!("v{current} OK"))
                                    .small()
                                    .color(ACCENT_GREEN),
                            );
                        }
                        UpdateCheckUiState::Completed(UpdateStatus::AheadOfLatest {
                            current,
                            ..
                        }) => {
                            ui.label(
                                RichText::new(format!("v{current} dev"))
                                    .small()
                                    .color(Color32::from_rgb(130, 195, 255)),
                            );
                        }
                        UpdateCheckUiState::Failed(err) => {
                            ui.label(
                                RichText::new("Update check failed")
                                    .small()
                                    .color(Color32::from_rgb(235, 130, 110)),
                            )
                            .on_hover_text(err);
                        }
                        UpdateCheckUiState::Idle | UpdateCheckUiState::Checking => {}
                    }
                });
            });
        });
}

fn draw_update_dialog(ctx: &egui::Context, state: &mut StudioAppState) {
    if !state.update_dialog_open {
        return;
    }
    let UpdateCheckUiState::Completed(UpdateStatus::UpdateAvailable { current, latest }) =
        &state.update_state
    else {
        state.update_dialog_open = false;
        return;
    };

    let current_ver = current.to_string();
    let tag_name = latest.tag_name.clone();
    let release_title = latest.name.clone();
    let published_at = latest.published_at.clone();
    let notes_summary = latest.notes_summary.clone();
    let html_url = latest.html_url.clone();

    let mut keep_open = true;
    egui::Window::new("Bulldog Complements — Update Available")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .open(&mut keep_open)
        .show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.label(
                RichText::new(format!("{release_title} ({tag_name})"))
                    .strong()
                    .color(ACCENT_AMBER)
                    .size(15.0),
            );
            ui.label(format!("Installed version: v{current_ver}"));
            if !published_at.is_empty() {
                ui.label(
                    RichText::new(format!("Published: {published_at}"))
                        .small()
                        .color(Color32::from_rgb(165, 175, 190)),
                );
            }
            if !notes_summary.is_empty() {
                ui.add_space(6.0);
                ui.label(notes_summary);
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new(&html_url)
                    .monospace()
                    .small()
                    .color(Color32::from_rgb(130, 195, 255)),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let open_btn = egui::Button::new(
                    RichText::new("Open Release Page")
                        .strong()
                        .color(Color32::BLACK),
                )
                .fill(ACCENT_GREEN);
                if ui.add(open_btn).clicked() {
                    if let Err(err) = open_release_url(&html_url) {
                        state.status_message = format!("Could not open browser: {err}");
                    }
                }
                if ui.button("Close").clicked() {
                    state.update_dialog_open = false;
                }
            });
        });

    if !keep_open {
        state.update_dialog_open = false;
    }
}

fn draw_bottom_timeline(ctx: &egui::Context, state: &mut StudioAppState) {
    egui::TopBottomPanel::bottom("bulldog_timeline")
        .exact_height(44.0)
        .show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                let play_label = if state.playing { "Pause" } else { "Play" };
                if ui.button(play_label).clicked() {
                    state.playing = !state.playing;
                }

                ui.label("Frame:");
                let frame_slider =
                    egui::Slider::new(&mut state.frame_time, 0.0..=240.0).fixed_decimals(1);
                if ui.add_sized([220.0, 20.0], frame_slider).changed() {
                    state.dirty = true;
                }

                // Quick Transition progress slider if active node exposes a Transition parameter.
                let mut transition_val: Option<f64> = None;
                if let Some(node) = state.selected_node_ref() {
                    if let Some(ParamValue::Double(t)) = node.params.get("Transition") {
                        transition_val = Some(*t);
                    }
                }
                if let Some(mut t) = transition_val {
                    ui.separator();
                    ui.label("Transition:");
                    if ui
                        .add_sized([130.0, 20.0], egui::Slider::new(&mut t, 0.0..=1.0))
                        .changed()
                    {
                        if let Some(node) = state.selected_node_mut() {
                            node.params
                                .insert("Transition".to_owned(), ParamValue::Double(t));
                            state.dirty = true;
                        }
                    }
                }

                ui.separator();
                ui.label(
                    RichText::new(format!(
                        "{}x{} | {:.1} ms",
                        state.cached_size.0, state.cached_size.1, state.last_render_ms
                    ))
                    .monospace()
                    .color(Color32::from_rgb(170, 180, 195)),
                );
                ui.separator();
                ui.label(
                    RichText::new(&state.status_message).color(Color32::from_rgb(195, 202, 212)),
                );
            });
        });
}

fn draw_left_panel(ctx: &egui::Context, state: &mut StudioAppState) {
    egui::SidePanel::left("bulldog_left_panel")
        .default_width(290.0)
        .min_width(240.0)
        .show(ctx, |ui| {
            // --- Multi-Effect Stack Section ---
            ui.heading(RichText::new("Effect Stack").color(ACCENT_AMBER));
            ui.horizontal(|ui| {
                ui.label("Name:");
                ui.text_edit_singleline(&mut state.stack.name);
            });

            let mut action_select: Option<usize> = None;
            let mut action_move_up: Option<usize> = None;
            let mut action_move_down: Option<usize> = None;
            let mut action_remove: Option<usize> = None;
            let mut stack_changed = false;

            egui::ScrollArea::vertical()
                .id_salt("stack_scroll")
                .max_height(190.0)
                .show(ui, |ui| {
                    let count = state.stack.nodes.len();
                    for idx in 0..count {
                        let is_selected = state.selected_node == Some(idx);
                        if let Some(node) = state.stack.nodes.get_mut(idx) {
                            ui.horizontal(|ui| {
                                if ui.checkbox(&mut node.enabled, "").changed() {
                                    stack_changed = true;
                                }
                                let solo_btn = egui::Button::new(
                                    RichText::new("S").size(11.0).color(if node.solo {
                                        Color32::BLACK
                                    } else {
                                        Color32::LIGHT_GRAY
                                    }),
                                )
                                .fill(if node.solo {
                                    ACCENT_AMBER
                                } else {
                                    Color32::from_rgb(42, 46, 54)
                                });
                                if ui.add_sized([20.0, 20.0], solo_btn).clicked() {
                                    node.solo = !node.solo;
                                    stack_changed = true;
                                }

                                let title = if node.label.is_empty() {
                                    node.plugin_id.as_str()
                                } else {
                                    node.label.as_str()
                                };
                                if ui.selectable_label(is_selected, title).clicked() {
                                    action_select = Some(idx);
                                }

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("x").clicked() {
                                            action_remove = Some(idx);
                                        }
                                        if idx + 1 < count && ui.small_button("v").clicked() {
                                            action_move_down = Some(idx);
                                        }
                                        if idx > 0 && ui.small_button("^").clicked() {
                                            action_move_up = Some(idx);
                                        }
                                    },
                                );
                            });
                        }
                    }
                });

            if let Some(idx) = action_select {
                state.selected_node = Some(idx);
                state.overlay = bulldog_core::OverlaySession::new();
            }
            if let Some(idx) = action_move_up {
                if state.stack.move_up(idx) {
                    state.selected_node = Some(idx.saturating_sub(1));
                    stack_changed = true;
                }
            }
            if let Some(idx) = action_move_down {
                if state.stack.move_down(idx) {
                    state.selected_node = Some(idx + 1);
                    stack_changed = true;
                }
            }
            if let Some(idx) = action_remove {
                state.stack.remove_node(idx);
                state.selected_node = if state.stack.nodes.is_empty() {
                    None
                } else {
                    Some(idx.min(state.stack.nodes.len() - 1))
                };
                state.overlay = bulldog_core::OverlaySession::new();
                stack_changed = true;
            }
            if stack_changed {
                state.dirty = true;
            }

            ui.horizontal(|ui| {
                ui.add_sized(
                    [150.0, 20.0],
                    egui::TextEdit::singleline(&mut state.stack_file_path),
                );
                if ui.small_button("Save").clicked() {
                    let path = state.stack_file_path.clone();
                    if let Err(err) = state.save_stack_file(Path::new(&path)) {
                        state.status_message = format!("Save stack error: {err}");
                    }
                }
                if ui.small_button("Load").clicked() {
                    let path = state.stack_file_path.clone();
                    if let Err(err) = state.load_stack_file(Path::new(&path)) {
                        state.status_message = format!("Load stack error: {err}");
                    }
                }
            });

            ui.separator();

            // --- Full 152-Plugin Catalog Browser ---
            ui.heading(
                RichText::new(format!("Plugin Catalog ({})", state.catalog.len()))
                    .color(ACCENT_AMBER),
            );

            let current_suite_label = state
                .suite_filter
                .as_deref()
                .and_then(|id| {
                    SUITE_FILTERS
                        .iter()
                        .find(|(sid, _)| *sid == id)
                        .map(|(_, label)| *label)
                })
                .unwrap_or("All 9 Suites");

            egui::ComboBox::from_id_salt("suite_filter_combo")
                .selected_text(current_suite_label)
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(state.suite_filter.is_none(), "All 9 Suites")
                        .clicked()
                    {
                        state.suite_filter = None;
                    }
                    for &(sid, label) in SUITE_FILTERS {
                        if ui
                            .selectable_label(state.suite_filter.as_deref() == Some(sid), label)
                            .clicked()
                        {
                            state.suite_filter = Some(sid.to_owned());
                        }
                    }
                });

            ui.horizontal(|ui| {
                ui.label("Search:");
                ui.text_edit_singleline(&mut state.search_query);
            });

            let filtered = state
                .catalog
                .filtered_indices(state.suite_filter.as_deref(), &state.search_query);

            let mut open_id: Option<String> = None;
            let mut add_id: Option<String> = None;

            egui::ScrollArea::vertical()
                .id_salt("catalog_scroll")
                .show(ui, |ui| {
                    for idx in filtered {
                        if let Some(entry) = state.catalog.entries().get(idx) {
                            ui.horizontal(|ui| {
                                if ui
                                    .small_button("+")
                                    .on_hover_text("Append to stack")
                                    .clicked()
                                {
                                    add_id = Some(entry.descriptor.identifier.clone());
                                }
                                let resp = ui.selectable_label(false, &entry.descriptor.label);
                                if resp.clicked() {
                                    open_id = Some(entry.descriptor.identifier.clone());
                                }
                                resp.on_hover_text(format!(
                                    "{} — {}",
                                    entry.suite_name, entry.descriptor.description
                                ));
                            });
                        }
                    }
                });

            if let Some(id) = add_id {
                state.add_plugin_to_stack(&id);
            } else if let Some(id) = open_id {
                state.open_single_plugin(&id);
            }
        });
}

fn draw_right_inspector(ctx: &egui::Context, state: &mut StudioAppState) {
    egui::SidePanel::right("bulldog_right_inspector")
        .default_width(310.0)
        .min_width(260.0)
        .show(ctx, |ui| {
            ui.heading(RichText::new("Parameter Inspector").color(ACCENT_AMBER));

            let Some(node_idx) = state.selected_node else {
                ui.label("Select an effect from the stack or catalog.");
                return;
            };
            let Some(plugin_id) = state.stack.nodes.get(node_idx).map(|n| n.plugin_id.clone())
            else {
                return;
            };
            let Some(desc) = state.catalog.get(&plugin_id).map(|e| e.descriptor.clone()) else {
                ui.label(format!("Unknown plugin: {plugin_id}"));
                return;
            };

            ui.label(RichText::new(&desc.label).strong().size(14.0));
            ui.label(
                RichText::new(format!("{} • {:?}", desc.grouping, desc.context))
                    .small()
                    .color(Color32::from_rgb(160, 170, 185)),
            );
            ui.label(
                RichText::new(&desc.description)
                    .small()
                    .color(Color32::from_rgb(185, 192, 205)),
            );

            ui.horizontal(|ui| {
                if ui.button("Reset Defaults").clicked() {
                    state.reset_selected_node_defaults();
                }
            });

            ui.horizontal(|ui| {
                ui.add_sized(
                    [155.0, 20.0],
                    egui::TextEdit::singleline(&mut state.preset_file_path),
                );
                if ui.small_button("Export").clicked() {
                    let path = state.preset_file_path.clone();
                    if let Err(err) = state.save_selected_preset(Path::new(&path)) {
                        state.status_message = format!("Export preset error: {err}");
                    }
                }
                if ui.small_button("Import").clicked() {
                    let path = state.preset_file_path.clone();
                    if let Err(err) = state.load_preset_file(Path::new(&path)) {
                        state.status_message = format!("Import preset error: {err}");
                    }
                }
            });

            ui.separator();

            let mut changed = false;
            let mut pushed_button: Option<String> = None;

            egui::ScrollArea::vertical()
                .id_salt("params_scroll")
                .show(ui, |ui| {
                    let Some(node) = state.stack.nodes.get_mut(node_idx) else {
                        return;
                    };

                    for pdesc in &desc.params {
                        ui.push_id(&pdesc.name, |ui| match &pdesc.kind {
                            ParamKind::Double {
                                default,
                                min,
                                max,
                                display_min: _,
                                display_max: _,
                            } => {
                                let mut val =
                                    node.params.get_double(&pdesc.name, *default, *min, *max);
                                ui.label(&pdesc.label);
                                if ui
                                    .add(egui::Slider::new(&mut val, *min..=*max).max_decimals(3))
                                    .on_hover_text(&pdesc.hint)
                                    .changed()
                                {
                                    node.params
                                        .insert(pdesc.name.clone(), ParamValue::Double(val));
                                    changed = true;
                                }
                            }
                            ParamKind::Int { default, min, max } => {
                                let mut val =
                                    node.params.get_int(&pdesc.name, *default, *min, *max);
                                ui.label(&pdesc.label);
                                if ui
                                    .add(egui::Slider::new(&mut val, *min..=*max))
                                    .on_hover_text(&pdesc.hint)
                                    .changed()
                                {
                                    node.params.insert(pdesc.name.clone(), ParamValue::Int(val));
                                    changed = true;
                                }
                            }
                            ParamKind::Bool { default } => {
                                let mut val = node.params.get_bool(&pdesc.name, *default);
                                if ui
                                    .checkbox(&mut val, &pdesc.label)
                                    .on_hover_text(&pdesc.hint)
                                    .changed()
                                {
                                    node.params
                                        .insert(pdesc.name.clone(), ParamValue::Bool(val));
                                    changed = true;
                                }
                            }
                            ParamKind::Choice { default, options } => {
                                let max_idx = options.len().saturating_sub(1);
                                let mut val =
                                    node.params.get_choice(&pdesc.name, *default, max_idx);
                                let current_text =
                                    options.get(val).map(String::as_str).unwrap_or("Option");
                                ui.label(&pdesc.label);
                                egui::ComboBox::from_id_salt(&pdesc.name)
                                    .selected_text(current_text)
                                    .width(ui.available_width())
                                    .show_ui(ui, |ui| {
                                        for (i, opt) in options.iter().enumerate() {
                                            if ui.selectable_label(val == i, opt).clicked() {
                                                val = i;
                                                node.params.insert(
                                                    pdesc.name.clone(),
                                                    ParamValue::Choice(val),
                                                );
                                                changed = true;
                                            }
                                        }
                                    });
                            }
                            ParamKind::Rgba { default } => {
                                let mut rgba = node.params.get_rgba(&pdesc.name, *default);
                                ui.horizontal(|ui| {
                                    ui.label(&pdesc.label);
                                    if ui.color_edit_button_rgba_unmultiplied(&mut rgba).changed() {
                                        node.params.insert(
                                            pdesc.name.clone(),
                                            ParamValue::Rgba([
                                                f64::from(rgba[0]),
                                                f64::from(rgba[1]),
                                                f64::from(rgba[2]),
                                                f64::from(rgba[3]),
                                            ]),
                                        );
                                        changed = true;
                                    }
                                });
                            }
                            ParamKind::Point2D { default, min, max } => {
                                let cur =
                                    node.params.get_point2d(&pdesc.name, *default, *min, *max);
                                let mut x = f64::from(cur[0]);
                                let mut y = f64::from(cur[1]);
                                ui.horizontal(|ui| {
                                    ui.label(&pdesc.label);
                                    let rx = ui
                                        .add(
                                            egui::DragValue::new(&mut x)
                                                .speed(0.005)
                                                .range(min[0]..=max[0])
                                                .prefix("X: "),
                                        )
                                        .changed();
                                    let ry = ui
                                        .add(
                                            egui::DragValue::new(&mut y)
                                                .speed(0.005)
                                                .range(min[1]..=max[1])
                                                .prefix("Y: "),
                                        )
                                        .changed();
                                    if rx || ry {
                                        node.params.insert(
                                            pdesc.name.clone(),
                                            ParamValue::Point2D([
                                                safe_clamp_f64(x, min[0], max[0]),
                                                safe_clamp_f64(y, min[1], max[1]),
                                            ]),
                                        );
                                        changed = true;
                                    }
                                });
                            }
                            ParamKind::String { default, mode } => {
                                let mut text =
                                    node.params.get_string(&pdesc.name, default).to_owned();
                                ui.label(&pdesc.label);
                                let resp = match mode {
                                    StringParamMode::MultiLine => ui.text_edit_multiline(&mut text),
                                    StringParamMode::SingleLine
                                    | StringParamMode::FilePath
                                    | StringParamMode::Label => ui.text_edit_singleline(&mut text),
                                };
                                if resp.changed() {
                                    node.params
                                        .insert(pdesc.name.clone(), ParamValue::String(text));
                                    changed = true;
                                }
                            }
                            ParamKind::PushButton => {
                                if ui.button(&pdesc.label).on_hover_text(&pdesc.hint).clicked() {
                                    pushed_button = Some(pdesc.name.clone());
                                }
                            }
                            ParamKind::Group { .. } => {
                                ui.add_space(4.0);
                                ui.separator();
                                ui.label(RichText::new(&pdesc.label).strong().color(ACCENT_AMBER));
                            }
                        });
                        ui.add_space(4.0);
                    }
                });

            if let Some(btn_name) = pushed_button {
                if let (Some(node), Some(entry)) = (
                    state.stack.nodes.get(node_idx),
                    state.catalog.get(&plugin_id),
                ) {
                    entry
                        .plugin
                        .on_param_changed(&btn_name, &node.params, state.frame_time);
                    state.status_message = format!("Triggered action '{btn_name}'.");
                    changed = true;
                }
            }

            if changed {
                state.dirty = true;
            }
        });
}

fn draw_center_viewport(
    ctx: &egui::Context,
    state: &mut StudioAppState,
    texture: Option<&TextureHandle>,
) {
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(VIEWPORT_BG).inner_margin(10.0))
        .show(ctx, |ui| {
            let avail = ui.available_size();
            let (tex_w, tex_h) = if state.cached_size.0 > 0 && state.cached_size.1 > 0 {
                (state.cached_size.0 as f32, state.cached_size.1 as f32)
            } else {
                (16.0, 9.0)
            };

            let scale = (avail.x / tex_w).min(avail.y / tex_h).max(0.05);
            let draw_size = Vec2::new(tex_w * scale, tex_h * scale);

            let (outer_rect, response) = ui.allocate_exact_size(avail, Sense::click_and_drag());
            let image_rect = Rect::from_center_size(outer_rect.center(), draw_size);

            let painter = ui.painter_at(outer_rect);
            painter.rect_stroke(
                image_rect.expand(1.0),
                CornerRadius::ZERO,
                Stroke::new(1.0_f32, Color32::from_rgb(56, 62, 74)),
                egui::StrokeKind::Outside,
            );

            if let Some(tex) = texture {
                painter.image(
                    tex.id(),
                    image_rect,
                    Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }

            // Convert pointer position to OpenFX canonical normalized UV (Y-up: 0 bottom, 1 top).
            let hit_radius_uv = [
                f64::from(12.0 / image_rect.width().max(1.0)),
                f64::from(12.0 / image_rect.height().max(1.0)),
            ];

            if let Some(pos) = response.interact_pointer_pos().or(response.hover_pos()) {
                let norm_u = f64::from((pos.x - image_rect.left()) / image_rect.width().max(1.0));
                let norm_v =
                    f64::from(1.0 - (pos.y - image_rect.top()) / image_rect.height().max(1.0));

                if response.drag_started()
                    || response.is_pointer_button_down_on() && state.overlay.active().is_none()
                {
                    let _ = state.pointer_down([norm_u, norm_v], hit_radius_uv);
                }
                if response.dragged() || response.hovered() {
                    let _ = state.pointer_motion([norm_u, norm_v], hit_radius_uv);
                }
            }
            if response.drag_stopped() {
                state.pointer_up();
            }

            // Paint interactive Level 2 vector overlay handles & segments directly over preview.
            if let Some((spec, cmds)) = state.current_overlay() {
                let uv_to_screen = |uv: [f32; 2]| -> Pos2 {
                    Pos2::new(
                        image_rect.left() + uv[0] * image_rect.width(),
                        image_rect.top() + (1.0 - uv[1]) * image_rect.height(),
                    )
                };

                let mut handle_index = 0usize;
                for cmd in cmds {
                    match cmd {
                        OverlayDrawCmd::Line {
                            a,
                            b,
                            color,
                            dashed,
                            width_px,
                        } => {
                            let c = linear_rgba_to_color32(color);
                            let stroke = Stroke::new(width_px, c);
                            if dashed {
                                for (sa, sb) in subdivide_dashed_segment(a, b, 18) {
                                    painter
                                        .line_segment([uv_to_screen(sa), uv_to_screen(sb)], stroke);
                                }
                            } else {
                                painter.line_segment([uv_to_screen(a), uv_to_screen(b)], stroke);
                            }
                        }
                        OverlayDrawCmd::Handle {
                            pos,
                            radius_px,
                            color,
                            shape,
                            hovered,
                            active,
                        } => {
                            let center = uv_to_screen(pos);
                            let r = if active {
                                radius_px * 1.35
                            } else if hovered {
                                radius_px * 1.18
                            } else {
                                radius_px
                            };
                            let col = if active {
                                Color32::WHITE
                            } else {
                                linear_rgba_to_color32(color)
                            };
                            let outline =
                                Stroke::new(if active || hovered { 2.4_f32 } else { 1.8_f32 }, col);
                            let shadow = Stroke::new(3.8_f32, Color32::from_black_alpha(180));

                            match shape {
                                HandleShape::Circle => {
                                    painter.circle_stroke(center, r, shadow);
                                    painter.circle_stroke(center, r, outline);
                                    painter.circle_filled(center, 2.2, col);
                                }
                                HandleShape::Diamond => {
                                    let pts = vec![
                                        Pos2::new(center.x, center.y - r),
                                        Pos2::new(center.x + r, center.y),
                                        Pos2::new(center.x, center.y + r),
                                        Pos2::new(center.x - r, center.y),
                                    ];
                                    painter.add(egui::Shape::closed_line(pts.clone(), shadow));
                                    painter.add(egui::Shape::closed_line(pts, outline));
                                }
                                HandleShape::Square => {
                                    let sq = Rect::from_center_size(center, Vec2::splat(r * 2.0));
                                    painter.rect_stroke(
                                        sq,
                                        CornerRadius::ZERO,
                                        shadow,
                                        egui::StrokeKind::Middle,
                                    );
                                    painter.rect_stroke(
                                        sq,
                                        CornerRadius::ZERO,
                                        outline,
                                        egui::StrokeKind::Middle,
                                    );
                                }
                                HandleShape::Crosshair => {
                                    let h0 = Pos2::new(center.x - r, center.y);
                                    let h1 = Pos2::new(center.x + r, center.y);
                                    let v0 = Pos2::new(center.x, center.y - r);
                                    let v1 = Pos2::new(center.x, center.y + r);
                                    painter.line_segment([h0, h1], shadow);
                                    painter.line_segment([v0, v1], shadow);
                                    painter.line_segment([h0, h1], outline);
                                    painter.line_segment([v0, v1], outline);
                                }
                            }

                            if hovered || active {
                                if let Some(h) = spec.handles.get(handle_index) {
                                    let label_pos =
                                        Pos2::new(center.x + r + 5.0, center.y - r - 4.0);
                                    painter.text(
                                        label_pos,
                                        egui::Align2::LEFT_BOTTOM,
                                        &h.label,
                                        FontId::proportional(12.0),
                                        Color32::WHITE,
                                    );
                                }
                            }
                            handle_index += 1;
                        }
                    }
                }
            }
        });
}

fn linear_rgba_to_color32(rgba: [f32; 4]) -> Color32 {
    let r = (safe_clamp_f32(rgba[0], 0.0, 1.0) * 255.0).round() as u8;
    let g = (safe_clamp_f32(rgba[1], 0.0, 1.0) * 255.0).round() as u8;
    let b = (safe_clamp_f32(rgba[2], 0.0, 1.0) * 255.0).round() as u8;
    let a = (safe_clamp_f32(rgba[3], 0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(r, g, b, a)
}
