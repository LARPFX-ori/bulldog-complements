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
    CURRENT_PACKAGE_VERSION, HandleShape, OverlayDrawCmd, OverlayModifiers, ParamKind, ParamValue,
    StringParamMode, UpdateStatus, guide_ring_points, open_release_url, safe_clamp_f32,
    safe_clamp_f64, subdivide_dashed_segment,
};
use egui::{
    Color32, ColorImage, CornerRadius, CursorIcon, FontId, Key, PointerButton, Pos2, Rect,
    RichText, Sense, Stroke, TextureHandle, TextureOptions, Vec2,
};

use crate::catalog::{SUITE_FILTERS, WorkspaceTemplate};
use crate::plates::TestPlateKind;
use crate::state::{PreviewGuideMode, PreviewResolution, StudioAppState, UpdateCheckUiState};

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
                (640.0, 360.0)
            };
            let avail_arr = [avail.x.max(1.0), avail.y.max(1.0)];
            let tex_arr = [tex_w, tex_h];

            // Keyboard shortcuts for fast preview interaction when no text field has focus.
            handle_preview_shortcuts(ctx, state, avail_arr, tex_arr);

            let (outer_rect, response) = ui.allocate_exact_size(avail, Sense::click_and_drag());

            // Scroll-wheel zoom centered on pointer when hovering the video preview.
            if response.hovered() {
                let scroll_y = ctx.input(|i| i.smooth_scroll_delta.y);
                if scroll_y.abs() > 0.5 {
                    let factor = (1.0 + scroll_y * 0.0025).clamp(0.75, 1.35);
                    let cursor_offset = response
                        .hover_pos()
                        .map(|p| [p.x - outer_rect.center().x, p.y - outer_rect.center().y])
                        .unwrap_or([0.0, 0.0]);
                    state
                        .viewport
                        .zoom_around_cursor(factor, cursor_offset, avail_arr, tex_arr);
                }
            }

            let space_held = !ctx.wants_keyboard_input() && ctx.input(|i| i.key_down(Key::Space));
            let middle_drag = response.dragged_by(PointerButton::Middle);
            let right_drag = response.dragged_by(PointerButton::Secondary);
            let space_pan = space_held && response.dragged_by(PointerButton::Primary);
            let is_panning = middle_drag || right_drag || space_pan;
            if is_panning {
                let delta = response.drag_delta();
                state.viewport.pan_by(delta.x, delta.y, avail_arr, tex_arr);
            }

            let scale = state.viewport.effective_scale(avail_arr, tex_arr);
            let draw_size = Vec2::new(tex_w * scale, tex_h * scale);
            let image_center = Pos2::new(
                outer_rect.center().x + state.viewport.pan[0],
                outer_rect.center().y + state.viewport.pan[1],
            );
            let image_rect = Rect::from_center_size(image_center, draw_size);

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

            // Reference guides (Rule of Thirds / Broadcast Safe / Center + Grid).
            draw_preview_guides(&painter, image_rect, state.guide_mode);

            // Convert pointer position to OpenFX canonical normalized UV (Y-up: 0 bottom, 1 top).
            let hit_radius_uv = [
                f64::from(13.0 / image_rect.width().max(1.0)),
                f64::from(13.0 / image_rect.height().max(1.0)),
            ];
            let modifiers = ctx.input(|i| OverlayModifiers {
                shift: i.modifiers.shift,
                alt: i.modifiers.alt,
                ctrl: i.modifiers.ctrl || i.modifiers.command,
            });
            let split_x =
                image_rect.left() + safe_clamp_f32(state.split_u, 0.0, 1.0) * image_rect.width();
            state.hovering_split = false;

            if !is_panning
                && let Some(pos) = response.interact_pointer_pos().or(response.hover_pos())
            {
                let norm_u = f64::from((pos.x - image_rect.left()) / image_rect.width().max(1.0));
                let norm_v =
                    f64::from(1.0 - (pos.y - image_rect.top()) / image_rect.height().max(1.0));
                state.last_cursor_uv = Some([norm_u, norm_v]);

                let near_split = state.split_enabled
                    && pos.y >= image_rect.top() - 8.0
                    && pos.y <= image_rect.bottom() + 8.0
                    && (pos.x - split_x).abs() <= 11.0;
                state.hovering_split = near_split && state.overlay.active().is_none();

                if response.double_clicked_by(PointerButton::Primary) {
                    if near_split {
                        state.split_u = 0.5;
                        state.dirty = true;
                        state.status_message = "Centered Split A/B divider (50%).".to_owned();
                    } else if !state.reset_handle_at([norm_u, norm_v], hit_radius_uv) {
                        state.viewport.reset_fit();
                        state.status_message = "Viewport reset to Fit.".to_owned();
                    }
                } else {
                    let primary_down = response.drag_started_by(PointerButton::Primary)
                        || (response.is_pointer_button_down_on()
                            && ctx.input(|i| i.pointer.primary_down())
                            && state.overlay.active().is_none()
                            && !state.dragging_split);

                    if primary_down {
                        if state.hovering_split {
                            state.dragging_split = true;
                        } else if modifiers.alt
                            && state.reset_handle_at([norm_u, norm_v], hit_radius_uv)
                        {
                            // Alt+Click resets the handle directly.
                        } else {
                            let _ = state.pointer_down([norm_u, norm_v], hit_radius_uv);
                        }
                    }

                    if state.dragging_split {
                        let new_u = safe_clamp_f32(norm_u as f32, 0.02, 0.98);
                        if (new_u - state.split_u).abs() > 1e-4 {
                            state.split_u = new_u;
                            state.dirty = true;
                        }
                    } else if response.dragged_by(PointerButton::Primary) || response.hovered() {
                        let _ = state.pointer_motion_with_modifiers(
                            [norm_u, norm_v],
                            hit_radius_uv,
                            modifiers,
                        );
                    }
                }
            } else if !response.hovered() && !response.dragged() {
                state.last_cursor_uv = None;
            }

            if response.drag_stopped()
                || !ctx.input(|i| i.pointer.primary_down()) && state.dragging_split
            {
                state.pointer_up();
            }

            // Contextual cursor icon inside the video preview.
            if is_panning || state.overlay.active().is_some() {
                ctx.set_cursor_icon(CursorIcon::Grabbing);
            } else if state.dragging_split || state.hovering_split {
                ctx.set_cursor_icon(CursorIcon::ResizeHorizontal);
            } else if response.hovered() && (space_held || state.overlay.hovered().is_some()) {
                ctx.set_cursor_icon(CursorIcon::Grab);
            }

            // Draggable Split A/B wipe divider painted directly on top of the preview.
            if state.split_enabled {
                draw_split_divider_overlay(
                    &painter,
                    image_rect,
                    state.split_u,
                    state.hovering_split,
                    state.dragging_split,
                );
            }

            // Paint interactive Level 2 vector overlay handles, circles & segments directly over preview.
            if let Some((spec, cmds)) = state.current_overlay() {
                let uv_to_screen = |uv: [f32; 2]| -> Pos2 {
                    Pos2::new(
                        image_rect.left() + uv[0] * image_rect.width(),
                        image_rect.top() + (1.0 - uv[1]) * image_rect.height(),
                    )
                };
                let guide_ring = guide_ring_points();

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
                            let shadow =
                                Stroke::new(width_px + 2.0, Color32::from_black_alpha(150));
                            let stroke = Stroke::new(width_px, c);
                            if dashed {
                                for (sa, sb) in subdivide_dashed_segment(a, b, 18) {
                                    let p0 = uv_to_screen(sa);
                                    let p1 = uv_to_screen(sb);
                                    painter.line_segment([p0, p1], shadow);
                                    painter.line_segment([p0, p1], stroke);
                                }
                            } else {
                                let p0 = uv_to_screen(a);
                                let p1 = uv_to_screen(b);
                                painter.line_segment([p0, p1], shadow);
                                painter.line_segment([p0, p1], stroke);
                            }
                        }
                        OverlayDrawCmd::Circle {
                            center,
                            radius,
                            color,
                            dashed,
                            width_px,
                        } => {
                            let c = linear_rgba_to_color32(color);
                            let shadow =
                                Stroke::new(width_px + 2.0, Color32::from_black_alpha(150));
                            let stroke = Stroke::new(width_px, c);
                            if dashed {
                                for i in (0..guide_ring.len()).step_by(2) {
                                    if let (Some(p0), Some(p1)) = (
                                        guide_ring.get(i),
                                        guide_ring.get((i + 1) % guide_ring.len()),
                                    ) {
                                        let s0 = uv_to_screen([
                                            center[0] + p0[0] * radius[0],
                                            center[1] + p0[1] * radius[1],
                                        ]);
                                        let s1 = uv_to_screen([
                                            center[0] + p1[0] * radius[0],
                                            center[1] + p1[1] * radius[1],
                                        ]);
                                        painter.line_segment([s0, s1], shadow);
                                        painter.line_segment([s0, s1], stroke);
                                    }
                                }
                            } else {
                                let pts: Vec<Pos2> = guide_ring
                                    .iter()
                                    .map(|p| {
                                        uv_to_screen([
                                            center[0] + p[0] * radius[0],
                                            center[1] + p[1] * radius[1],
                                        ])
                                    })
                                    .collect();
                                painter.add(egui::Shape::closed_line(pts.clone(), shadow));
                                painter.add(egui::Shape::closed_line(pts, stroke));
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
                                ACCENT_AMBER
                            } else if hovered {
                                Color32::WHITE
                            } else {
                                linear_rgba_to_color32(color)
                            };
                            let outline =
                                Stroke::new(if active || hovered { 2.4_f32 } else { 1.8_f32 }, col);
                            let shadow = Stroke::new(3.8_f32, Color32::from_black_alpha(190));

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
                                HandleShape::Rotate => {
                                    let r_in = r * 0.85;
                                    let r_out = r * 1.3;
                                    painter.circle_stroke(center, r_in, shadow);
                                    painter.circle_stroke(center, r_in, outline);
                                    for [dx, dy] in
                                        [[1.0, 0.0], [-1.0, 0.0], [0.0, 1.0], [0.0, -1.0]]
                                    {
                                        let p0 =
                                            Pos2::new(center.x + dx * r_in, center.y + dy * r_in);
                                        let p1 =
                                            Pos2::new(center.x + dx * r_out, center.y + dy * r_out);
                                        painter.line_segment([p0, p1], shadow);
                                        painter.line_segment([p0, p1], outline);
                                    }
                                    painter.circle_filled(center, 2.0, col);
                                }
                                HandleShape::Move => {
                                    let d = r * 0.65;
                                    let pts = vec![
                                        Pos2::new(center.x, center.y - d),
                                        Pos2::new(center.x + d, center.y),
                                        Pos2::new(center.x, center.y + d),
                                        Pos2::new(center.x - d, center.y),
                                    ];
                                    let h0 = Pos2::new(center.x - r * 1.3, center.y);
                                    let h1 = Pos2::new(center.x + r * 1.3, center.y);
                                    let v0 = Pos2::new(center.x, center.y - r * 1.3);
                                    let v1 = Pos2::new(center.x, center.y + r * 1.3);
                                    painter.line_segment([h0, h1], shadow);
                                    painter.line_segment([v0, v1], shadow);
                                    painter.add(egui::Shape::closed_line(pts.clone(), shadow));
                                    painter.line_segment([h0, h1], outline);
                                    painter.line_segment([v0, v1], outline);
                                    painter.add(egui::Shape::closed_line(pts, outline));
                                }
                            }

                            if hovered || active {
                                let badge_text = state
                                    .handle_label_and_readout(handle_index)
                                    .map(|(label, val)| {
                                        if val.is_empty() {
                                            label
                                        } else {
                                            format!("{label}  {val}")
                                        }
                                    })
                                    .or_else(|| {
                                        spec.handles.get(handle_index).map(|h| h.label.clone())
                                    });
                                if let Some(text) = badge_text {
                                    draw_handle_value_badge(&painter, center, r, &text, active);
                                }
                            }
                            handle_index += 1;
                        }
                    }
                }
            }

            // Floating on-preview HUD controls (zoom, handles, A/B, guides, play + telemetry strip).
            draw_floating_preview_hud(ctx, state, outer_rect, scale, tex_arr);
        });
}

fn handle_preview_shortcuts(
    ctx: &egui::Context,
    state: &mut StudioAppState,
    avail: [f32; 2],
    tex: [f32; 2],
) {
    if ctx.wants_keyboard_input() {
        return;
    }
    let mut toggle_play = false;
    let mut zoom_fit = false;
    let mut zoom_exact: Option<f32> = None;
    let mut zoom_factor: Option<f32> = None;
    let mut toggle_handles = false;
    let mut toggle_split = false;
    let mut cycle_guides = false;
    let mut reset_hovered = false;

    ctx.input(|i| {
        if i.key_pressed(Key::Space) && !i.pointer.primary_down() {
            toggle_play = true;
        }
        if i.key_pressed(Key::F) || i.key_pressed(Key::Num0) {
            zoom_fit = true;
        }
        if i.key_pressed(Key::Num1) {
            zoom_exact = Some(1.0);
        }
        if i.key_pressed(Key::Num2) {
            zoom_exact = Some(2.0);
        }
        if i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals) {
            zoom_factor = Some(1.25);
        }
        if i.key_pressed(Key::Minus) {
            zoom_factor = Some(0.8);
        }
        if i.key_pressed(Key::H) {
            toggle_handles = true;
        }
        if i.key_pressed(Key::B) {
            toggle_split = true;
        }
        if i.key_pressed(Key::G) {
            cycle_guides = true;
        }
        if i.key_pressed(Key::R) {
            reset_hovered = true;
        }
    });

    if toggle_play {
        state.playing = !state.playing;
    }
    if zoom_fit {
        state.viewport.reset_fit();
    } else if let Some(z) = zoom_exact {
        state.viewport.set_exact_zoom(z);
    } else if let Some(f) = zoom_factor {
        state.viewport.zoom_around_cursor(f, [0.0, 0.0], avail, tex);
    }
    if toggle_handles {
        state.show_overlay_handles = !state.show_overlay_handles;
    }
    if toggle_split {
        state.split_enabled = !state.split_enabled;
        state.dirty = true;
    }
    if cycle_guides {
        state.guide_mode = state.guide_mode.cycle();
    }
    if reset_hovered {
        let _ = state.reset_hovered_handle();
    }
}

fn draw_preview_guides(painter: &egui::Painter, rect: Rect, mode: PreviewGuideMode) {
    let thin = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 72));
    match mode {
        PreviewGuideMode::None => {}
        PreviewGuideMode::RuleOfThirds => {
            for frac in [1.0_f32 / 3.0, 2.0_f32 / 3.0] {
                let x = rect.left() + rect.width() * frac;
                let y = rect.top() + rect.height() * frac;
                painter.line_segment(
                    [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                    thin,
                );
                painter.line_segment(
                    [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
                    thin,
                );
            }
        }
        PreviewGuideMode::SafeAreas => {
            let action_rect = Rect::from_center_size(rect.center(), rect.size() * 0.90);
            let title_rect = Rect::from_center_size(rect.center(), rect.size() * 0.80);
            painter.rect_stroke(
                action_rect,
                CornerRadius::ZERO,
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(242, 184, 46, 130)),
                egui::StrokeKind::Inside,
            );
            painter.rect_stroke(
                title_rect,
                CornerRadius::ZERO,
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(90, 210, 255, 130)),
                egui::StrokeKind::Inside,
            );
            let c = rect.center();
            painter.line_segment(
                [Pos2::new(c.x - 10.0, c.y), Pos2::new(c.x + 10.0, c.y)],
                thin,
            );
            painter.line_segment(
                [Pos2::new(c.x, c.y - 10.0), Pos2::new(c.x, c.y + 10.0)],
                thin,
            );
        }
        PreviewGuideMode::CrosshairGrid => {
            for idx in 1..4 {
                let frac = (idx as f32) * 0.25;
                let stroke = if idx == 2 {
                    Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(242, 184, 46, 110))
                } else {
                    thin
                };
                let x = rect.left() + rect.width() * frac;
                let y = rect.top() + rect.height() * frac;
                painter.line_segment(
                    [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                    stroke,
                );
                painter.line_segment(
                    [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
                    stroke,
                );
            }
        }
    }
}

fn draw_split_divider_overlay(
    painter: &egui::Painter,
    image_rect: Rect,
    split_u: f32,
    hovered: bool,
    dragging: bool,
) {
    let x = image_rect.left() + safe_clamp_f32(split_u, 0.0, 1.0) * image_rect.width();
    let line_col = if dragging {
        Color32::WHITE
    } else if hovered {
        ACCENT_AMBER
    } else {
        Color32::from_rgba_unmultiplied(242, 184, 46, 220)
    };
    let top = Pos2::new(x, image_rect.top());
    let bot = Pos2::new(x, image_rect.bottom());
    painter.line_segment(
        [top, bot],
        Stroke::new(4.0_f32, Color32::from_black_alpha(150)),
    );
    painter.line_segment([top, bot], Stroke::new(2.0_f32, line_col));

    // Draggable center grip pill.
    let mid = Pos2::new(x, image_rect.center().y);
    let grip_rect = Rect::from_center_size(mid, Vec2::new(26.0, 26.0));
    painter.rect_filled(
        grip_rect,
        CornerRadius::same(13),
        Color32::from_rgba_unmultiplied(18, 20, 26, 225),
    );
    painter.rect_stroke(
        grip_rect,
        CornerRadius::same(13),
        Stroke::new(1.8_f32, line_col),
        egui::StrokeKind::Inside,
    );
    painter.text(
        mid,
        egui::Align2::CENTER_CENTER,
        "<>",
        FontId::monospace(11.0),
        line_col,
    );

    // Subtle Original / Effect corner tags inside the frame.
    let tag_bg = Color32::from_rgba_unmultiplied(14, 16, 20, 185);
    let left_tag = Rect::from_min_size(
        Pos2::new(image_rect.left() + 8.0, image_rect.top() + 8.0),
        Vec2::new(62.0, 18.0),
    );
    let right_tag = Rect::from_min_size(
        Pos2::new(image_rect.right() - 62.0, image_rect.top() + 8.0),
        Vec2::new(54.0, 18.0),
    );
    painter.rect_filled(left_tag, CornerRadius::same(4), tag_bg);
    painter.text(
        left_tag.center(),
        egui::Align2::CENTER_CENTER,
        "BEFORE",
        FontId::proportional(10.5),
        Color32::from_rgb(205, 212, 224),
    );
    painter.rect_filled(right_tag, CornerRadius::same(4), tag_bg);
    painter.text(
        right_tag.center(),
        egui::Align2::CENTER_CENTER,
        "AFTER",
        FontId::proportional(10.5),
        ACCENT_AMBER,
    );
}

fn draw_handle_value_badge(
    painter: &egui::Painter,
    center: Pos2,
    radius_px: f32,
    text: &str,
    active: bool,
) {
    let font = FontId::proportional(11.5);
    let galley = painter.layout_no_wrap(
        text.to_owned(),
        font,
        if active { ACCENT_AMBER } else { Color32::WHITE },
    );
    let pad = Vec2::new(6.0, 3.0);
    let anchor = Pos2::new(center.x + radius_px + 7.0, center.y - radius_px - 4.0);
    let bg_rect = Rect::from_min_size(
        Pos2::new(anchor.x, anchor.y - galley.size().y - pad.y * 2.0),
        galley.size() + pad * 2.0,
    );
    painter.rect_filled(
        bg_rect,
        CornerRadius::same(4),
        Color32::from_rgba_unmultiplied(16, 18, 24, 220),
    );
    painter.rect_stroke(
        bg_rect,
        CornerRadius::same(4),
        Stroke::new(
            1.0_f32,
            if active {
                ACCENT_AMBER
            } else {
                Color32::from_rgba_unmultiplied(120, 132, 152, 180)
            },
        ),
        egui::StrokeKind::Inside,
    );
    painter.galley(bg_rect.min + pad, galley, Color32::WHITE);
}

fn draw_floating_preview_hud(
    ctx: &egui::Context,
    state: &mut StudioAppState,
    outer_rect: Rect,
    effective_scale: f32,
    tex_size: [f32; 2],
) {
    let hud_frame = egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(18, 21, 28, 215))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(56, 63, 78)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 4));

    // Top-left floating interaction toolbar inside the video preview.
    egui::Area::new(egui::Id::new("bulldog_preview_hud_top"))
        .order(egui::Order::Foreground)
        .fixed_pos(Pos2::new(outer_rect.left() + 8.0, outer_rect.top() + 8.0))
        .show(ctx, |ui| {
            hud_frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;

                    let fit_active = state.viewport.fit_mode;
                    if hud_toggle_btn(ui, "Fit", fit_active)
                        .on_hover_text("Fit video to preview (F / 0)")
                        .clicked()
                    {
                        state.viewport.reset_fit();
                    }
                    for (label, z) in [("50%", 0.5_f32), ("100%", 1.0_f32), ("200%", 2.0_f32)] {
                        let active =
                            !state.viewport.fit_mode && (state.viewport.zoom - z).abs() < 0.03;
                        if hud_toggle_btn(ui, label, active).clicked() {
                            state.viewport.set_exact_zoom(z);
                        }
                    }
                    ui.label(
                        RichText::new(format!("{:.0}%", effective_scale * 100.0))
                            .monospace()
                            .small()
                            .color(Color32::from_rgb(175, 185, 200)),
                    );

                    ui.separator();

                    if hud_toggle_btn(ui, "Handles", state.show_overlay_handles)
                        .on_hover_text("Toggle on-screen handles (H)")
                        .clicked()
                    {
                        state.show_overlay_handles = !state.show_overlay_handles;
                    }
                    if hud_toggle_btn(ui, "A/B", state.split_enabled)
                        .on_hover_text("Toggle draggable Before/After wipe (B)")
                        .clicked()
                    {
                        state.split_enabled = !state.split_enabled;
                        state.dirty = true;
                    }
                    if hud_toggle_btn(
                        ui,
                        state.guide_mode.label(),
                        state.guide_mode != PreviewGuideMode::None,
                    )
                    .on_hover_text("Cycle composition & broadcast safe guides (G)")
                    .clicked()
                    {
                        state.guide_mode = state.guide_mode.cycle();
                    }
                    if hud_toggle_btn(
                        ui,
                        if state.playing { "Pause" } else { "Play" },
                        state.playing,
                    )
                    .on_hover_text("Play / Pause preview (Space)")
                    .clicked()
                    {
                        state.playing = !state.playing;
                    }
                });
            });
        });

    // Bottom-left telemetry & modifier hint strip inside the video preview.
    let bottom_y = (outer_rect.bottom() - 32.0).max(outer_rect.top() + 44.0);
    egui::Area::new(egui::Id::new("bulldog_preview_hud_bottom"))
        .order(egui::Order::Foreground)
        .fixed_pos(Pos2::new(outer_rect.left() + 8.0, bottom_y))
        .show(ctx, |ui| {
            hud_frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    if let Some(uv) = state.last_cursor_uv {
                        let px = (uv[0] * f64::from(tex_size[0])).round() as i32;
                        let py = (uv[1] * f64::from(tex_size[1])).round() as i32;
                        ui.label(
                            RichText::new(format!(
                                "UV {:.2}, {:.2}  |  PX {}, {}",
                                uv[0], uv[1], px, py
                            ))
                            .monospace()
                            .small()
                            .color(Color32::from_rgb(190, 200, 215)),
                        );
                    }

                    if let Some(readout) = &state.active_handle_readout {
                        ui.label(RichText::new(readout).strong().small().color(ACCENT_AMBER));
                    } else {
                        ui.label(
                            RichText::new(
                                "Shift: Snap/Axis  •  Alt: Fine/Reset  •  Scroll: Zoom  •  Mid-Drag: Pan",
                            )
                            .small()
                            .color(Color32::from_rgb(142, 152, 168)),
                        );
                    }
                });
            });
        });
}

fn hud_toggle_btn(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let text = RichText::new(label).small().color(if active {
        Color32::BLACK
    } else {
        Color32::from_rgb(215, 222, 232)
    });
    let fill = if active {
        ACCENT_AMBER
    } else {
        Color32::from_rgb(36, 40, 50)
    };
    ui.add(
        egui::Button::new(text)
            .fill(fill)
            .corner_radius(CornerRadius::same(4)),
    )
}

fn linear_rgba_to_color32(rgba: [f32; 4]) -> Color32 {
    let r = (safe_clamp_f32(rgba[0], 0.0, 1.0) * 255.0).round() as u8;
    let g = (safe_clamp_f32(rgba[1], 0.0, 1.0) * 255.0).round() as u8;
    let b = (safe_clamp_f32(rgba[2], 0.0, 1.0) * 255.0).round() as u8;
    let a = (safe_clamp_f32(rgba[3], 0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(r, g, b, a)
}
