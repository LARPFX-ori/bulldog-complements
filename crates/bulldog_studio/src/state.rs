//! Headless studio application state, preview renderer, interactive overlay controller,
//! and NLE `--session` IPC bridge (`AGENTS.md` §0).
//!
//! Kept completely decoupled from the OS windowing loop so every workflow can be tested
//! deterministically in headless CI without requiring a display server.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

use bulldog_core::{
    AuxFrame, BackendKind, BufferPool, ColorSpace, CoreError, CoreResult, EffectDescriptor,
    EffectPreset, LinearFrame, NeverAbort, OverlayDrawCmd, OverlayModifiers, OverlayMotionResult,
    OverlaySession, OverlaySpec, ParamSet, ParamValue, PreMultiplication, RectD, RectI,
    RenderContext, RenderInputs, StudioRenderSource, StudioSession, StudioStack, UpdateStatus,
    check_default_updates, compose_split_comparison, format_handle_readout, safe_clamp_f32,
};

use crate::catalog::{StudioCatalog, WorkspaceTemplate};
use crate::plates::{
    TestPlateKind, build_test_plate, linear_frame_to_srgb_rgba8, load_ppm_frame, save_ppm_frame,
};

/// Selectable interactive preview resolutions (16:9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewResolution {
    Low270p,
    Medium360p,
    High540p,
}

impl PreviewResolution {
    pub const ALL: &'static [Self] = &[Self::Low270p, Self::Medium360p, Self::High540p];

    #[must_use]
    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Low270p => (480, 270),
            Self::Medium360p => (640, 360),
            Self::High540p => (960, 540),
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Low270p => "480x270",
            Self::Medium360p => "640x360",
            Self::High540p => "960x540",
        }
    }
}

/// Composition and broadcast reference guides painted directly over the video preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewGuideMode {
    None,
    RuleOfThirds,
    SafeAreas,
    CrosshairGrid,
}

impl PreviewGuideMode {
    /// Cycles to the next guide mode (`Off -> Rule of Thirds -> Broadcast Safe -> Center + Grid -> Off`).
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::None => Self::RuleOfThirds,
            Self::RuleOfThirds => Self::SafeAreas,
            Self::SafeAreas => Self::CrosshairGrid,
            Self::CrosshairGrid => Self::None,
        }
    }

    /// Short HUD label for the active guide overlay.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "Guides: Off",
            Self::RuleOfThirds => "Thirds",
            Self::SafeAreas => "Safe Areas",
            Self::CrosshairGrid => "Grid",
        }
    }
}

/// Interactive camera state (zoom + pan) for the central video preview viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportViewState {
    /// When `true`, automatically scales the frame to fill the viewport with zero pan.
    pub fit_mode: bool,
    /// Explicit pixel zoom scale when `fit_mode == false` (`0.25..=8.0`).
    pub zoom: f32,
    /// Screen-space pan offset in logical pixels relative to viewport center.
    pub pan: [f32; 2],
}

impl Default for ViewportViewState {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewportViewState {
    pub const MIN_ZOOM: f32 = 0.25;
    pub const MAX_ZOOM: f32 = 8.0;

    /// Initializes the viewport fitted cleanly inside the center panel.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            fit_mode: true,
            zoom: 1.0,
            pan: [0.0, 0.0],
        }
    }

    /// Resets the viewport to Fit mode with zero pan.
    pub fn reset_fit(&mut self) {
        self.fit_mode = true;
        self.zoom = 1.0;
        self.pan = [0.0, 0.0];
    }

    /// Switches to an explicit pixel zoom scale (`0.5` = 50%, `1.0` = 100%, `2.0` = 200%).
    pub fn set_exact_zoom(&mut self, zoom: f32) {
        self.fit_mode = false;
        self.zoom = safe_clamp_f32(zoom, Self::MIN_ZOOM, Self::MAX_ZOOM);
    }

    /// Computes the active display scale factor for `tex_size` inside `avail_size`.
    #[must_use]
    pub fn effective_scale(&self, avail_size: [f32; 2], tex_size: [f32; 2]) -> f32 {
        let tw = tex_size[0].max(1.0);
        let th = tex_size[1].max(1.0);
        let aw = avail_size[0].max(1.0);
        let ah = avail_size[1].max(1.0);
        if self.fit_mode {
            (aw / tw).min(ah / th).max(0.05)
        } else {
            safe_clamp_f32(self.zoom, Self::MIN_ZOOM, Self::MAX_ZOOM)
        }
    }

    /// Zooms smoothly by `factor`, keeping the frame point under `cursor_from_center` stationary.
    pub fn zoom_around_cursor(
        &mut self,
        factor: f32,
        cursor_from_center: [f32; 2],
        avail_size: [f32; 2],
        tex_size: [f32; 2],
    ) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let old_scale = self.effective_scale(avail_size, tex_size);
        let new_scale = safe_clamp_f32(old_scale * factor, Self::MIN_ZOOM, Self::MAX_ZOOM);
        let ratio = if old_scale > 1e-6 {
            new_scale / old_scale
        } else {
            1.0
        };
        let cx = if cursor_from_center[0].is_finite() {
            cursor_from_center[0]
        } else {
            0.0
        };
        let cy = if cursor_from_center[1].is_finite() {
            cursor_from_center[1]
        } else {
            0.0
        };

        self.fit_mode = false;
        self.zoom = new_scale;
        self.pan[0] = cx - (cx - self.pan[0]) * ratio;
        self.pan[1] = cy - (cy - self.pan[1]) * ratio;
        self.clamp_pan(avail_size, tex_size);
    }

    /// Pans the preview image by screen-space delta `(dx, dy)` in logical pixels.
    pub fn pan_by(&mut self, dx: f32, dy: f32, avail_size: [f32; 2], tex_size: [f32; 2]) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        if self.fit_mode {
            self.zoom = self.effective_scale(avail_size, tex_size);
            self.fit_mode = false;
        }
        self.pan[0] += dx;
        self.pan[1] += dy;
        self.clamp_pan(avail_size, tex_size);
    }

    fn clamp_pan(&mut self, avail_size: [f32; 2], tex_size: [f32; 2]) {
        let scale = self.effective_scale(avail_size, tex_size);
        let half_w = (tex_size[0].max(1.0) * scale) * 0.5 + avail_size[0].max(1.0) * 0.35;
        let half_h = (tex_size[1].max(1.0) * scale) * 0.5 + avail_size[1].max(1.0) * 0.35;
        self.pan[0] = safe_clamp_f32(self.pan[0], -half_w, half_w);
        self.pan[1] = safe_clamp_f32(self.pan[1], -half_h, half_h);
    }
}

/// Non-blocking UI state for the opt-in GitHub Releases update checker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckUiState {
    Idle,
    Checking,
    Completed(UpdateStatus),
    Failed(String),
}

/// Complete mutable state of `bulldog_studio`.
#[derive(Debug)]
pub struct StudioAppState {
    pub catalog: StudioCatalog,
    pub stack: StudioStack,
    pub selected_node: Option<usize>,
    pub overlay: OverlaySession,
    pub frame_time: f64,
    pub playing: bool,
    pub fps: f64,
    pub plate_kind: TestPlateKind,
    pub custom_plate_path: Option<PathBuf>,
    pub preview_res: PreviewResolution,
    pub split_enabled: bool,
    pub split_u: f32,
    pub dragging_split: bool,
    pub hovering_split: bool,
    pub scopes_enabled: bool,
    pub show_overlay_handles: bool,
    pub viewport: ViewportViewState,
    pub guide_mode: PreviewGuideMode,
    pub last_cursor_uv: Option<[f64; 2]>,
    pub active_handle_readout: Option<String>,
    pub suite_filter: Option<String>,
    pub search_query: String,
    pub session_path: Option<PathBuf>,
    pub active_session: Option<StudioSession>,
    pub stack_file_path: String,
    pub preset_file_path: String,
    pub status_message: String,
    pub dirty: bool,
    pub cached_rgba: Vec<u8>,
    pub cached_size: (u32, u32),
    pub last_render_ms: f32,
    pub request_close: bool,
    pub update_state: UpdateCheckUiState,
    pub update_dialog_open: bool,
    update_rx: Option<Receiver<CoreResult<UpdateStatus>>>,
    plate_primary: Option<LinearFrame>,
    plate_secondary: Option<LinearFrame>,
    last_rendered_linear: Option<LinearFrame>,
    pool: BufferPool,
}

impl StudioAppState {
    /// Initializes a new standalone studio populated with the Looks & Film Chain template.
    #[must_use]
    pub fn new_default() -> Self {
        let catalog = StudioCatalog::load_all();
        let stack = catalog.build_template(WorkspaceTemplate::LooksChain);
        let selected_node = if stack.nodes.is_empty() {
            None
        } else {
            Some(0)
        };
        let count = catalog.len();

        Self {
            catalog,
            stack,
            selected_node,
            overlay: OverlaySession::new(),
            frame_time: 12.0,
            playing: false,
            fps: 24.0,
            plate_kind: TestPlateKind::TwilightSkyline,
            custom_plate_path: None,
            preview_res: PreviewResolution::Medium360p,
            split_enabled: false,
            split_u: 0.5,
            dragging_split: false,
            hovering_split: false,
            scopes_enabled: false,
            show_overlay_handles: true,
            viewport: ViewportViewState::new(),
            guide_mode: PreviewGuideMode::None,
            last_cursor_uv: None,
            active_handle_readout: None,
            suite_filter: None,
            search_query: String::new(),
            session_path: None,
            active_session: None,
            stack_file_path: "bulldog_stack.bdstack".to_owned(),
            preset_file_path: "bulldog_preset.bdpreset".to_owned(),
            status_message: format!("Ready — {count} OpenFX plugins loaded across 9 suites."),
            dirty: true,
            cached_rgba: Vec::new(),
            cached_size: (0, 0),
            last_render_ms: 0.0,
            request_close: false,
            update_state: UpdateCheckUiState::Idle,
            update_dialog_open: false,
            update_rx: None,
            plate_primary: None,
            plate_secondary: None,
            last_rendered_linear: None,
            pool: BufferPool::new(),
        }
    }

    /// Starts an asynchronous, non-blocking check against GitHub Releases.
    pub fn start_update_check(&mut self) {
        if self.update_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        self.update_state = UpdateCheckUiState::Checking;
        self.status_message = "Checking GitHub Releases for updates...".to_owned();
        if std::thread::Builder::new()
            .name("bulldog-update-check".to_owned())
            .spawn(move || {
                let res = check_default_updates();
                let _ = tx.send(res);
            })
            .is_err()
        {
            self.update_rx = None;
            let msg = "failed to spawn background update thread".to_owned();
            self.status_message = msg.clone();
            self.update_state = UpdateCheckUiState::Failed(msg);
        }
    }

    /// Returns `true` while a background update check is in flight.
    #[must_use]
    pub fn is_checking_updates(&self) -> bool {
        self.update_rx.is_some()
    }

    /// Polls the background update channel without blocking the UI thread.
    pub fn poll_update_check(&mut self) -> bool {
        let Some(rx) = self.update_rx.as_ref() else {
            return false;
        };
        match rx.try_recv() {
            Ok(Ok(status)) => {
                self.update_rx = None;
                self.status_message = status.summary_line();
                if status.is_update_available() {
                    self.update_dialog_open = true;
                }
                self.update_state = UpdateCheckUiState::Completed(status);
                true
            }
            Ok(Err(err)) => {
                self.update_rx = None;
                let msg = err.to_string();
                self.status_message = format!("Update check: {msg}");
                self.update_state = UpdateCheckUiState::Failed(msg);
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.update_rx = None;
                let msg = "update check worker disconnected".to_owned();
                self.status_message = msg.clone();
                self.update_state = UpdateCheckUiState::Failed(msg);
                true
            }
        }
    }

    /// Switches the workspace to a single plugin cleanly.
    pub fn open_single_plugin(&mut self, plugin_id: &str) -> bool {
        let Some(node) = self.catalog.default_node(plugin_id) else {
            self.status_message = format!("Plugin not found: {plugin_id}");
            return false;
        };
        let label = node.label.clone();
        let mut stack = StudioStack::new(label.clone());
        let _ = stack.push_node(node);
        self.stack = stack;
        self.selected_node = Some(0);
        self.overlay = OverlaySession::new();
        self.dirty = true;
        self.status_message = format!("Loaded {label}");
        true
    }

    /// Appends a plugin to the active multi-effect stack and selects it.
    pub fn add_plugin_to_stack(&mut self, plugin_id: &str) {
        let Some(node) = self.catalog.default_node(plugin_id) else {
            self.status_message = format!("Unknown plugin: {plugin_id}");
            return;
        };
        let label = node.label.clone();
        match self.stack.push_node(node) {
            Ok(()) => {
                self.selected_node = self.stack.nodes.len().checked_sub(1);
                self.overlay = OverlaySession::new();
                self.dirty = true;
                self.status_message = format!("Added '{label}' to stack.");
            }
            Err(err) => {
                self.status_message = format!("Cannot add node: {err}");
            }
        }
    }

    /// Replaces the active stack with one of the curated workspace templates.
    pub fn apply_workspace_template(&mut self, template: WorkspaceTemplate) {
        self.stack = self.catalog.build_template(template);
        self.selected_node = if self.stack.nodes.is_empty() {
            None
        } else {
            Some(0)
        };
        self.overlay = OverlaySession::new();
        self.dirty = true;
        self.status_message = format!("Loaded workspace: {}", template.label());
    }

    /// Loads an IPC [`StudioSession`] file written by a host NLE (`--session <path>`).
    pub fn load_session_file(&mut self, path: &Path) -> CoreResult<()> {
        let session = StudioSession::load_from_file(path)?;
        let Some(entry) = self.catalog.get(&session.plugin_id) else {
            return Err(CoreError::InvalidParameter(format!(
                "session references unknown plugin '{}'",
                session.plugin_id
            )));
        };
        let params = session.preset.apply_to(&entry.descriptor.params);
        let mut stack = StudioStack::new(session.preset.name.clone());
        stack.push_node(bulldog_core::StudioStackNode::new(
            entry.descriptor.identifier.clone(),
            entry.descriptor.label.clone(),
            params,
        ))?;

        self.stack = stack;
        self.selected_node = Some(0);
        self.frame_time = session.frame_time;
        self.overlay = OverlaySession::new();

        if let Some(preview_path) = &session.source_preview_path {
            let p = PathBuf::from(preview_path);
            if p.is_file() {
                if let Ok(frame) = load_ppm_frame(&p) {
                    self.plate_primary = Some(frame);
                    self.custom_plate_path = Some(p);
                }
            }
        }

        self.session_path = Some(path.to_path_buf());
        self.status_message = format!(
            "Session '{}' loaded for {} (frame {:.1})",
            session.session_id, entry.descriptor.label, session.frame_time
        );
        self.active_session = Some(session);
        self.dirty = true;
        Ok(())
    }

    /// Writes edited parameters back into the active [`StudioSession`] file with `applied = true`.
    pub fn apply_session_file(&mut self) -> CoreResult<()> {
        let Some(path) = self.session_path.clone() else {
            return Err(CoreError::InvalidParameter(
                "no active NLE session file".to_owned(),
            ));
        };
        let Some(mut session) = self.active_session.clone() else {
            return Err(CoreError::InvalidParameter(
                "no active NLE session loaded".to_owned(),
            ));
        };
        let Some(node) = self.selected_node_ref() else {
            return Err(CoreError::InvalidParameter(
                "no active node selected".to_owned(),
            ));
        };

        session.frame_time = self.frame_time;
        session.applied = true;
        session.preset = EffectPreset::from_param_set(
            node.plugin_id.clone(),
            session.preset.name.clone(),
            session.preset.category.clone(),
            &node.params,
        );
        session.save_to_file(&path)?;
        self.active_session = Some(session);
        self.status_message = format!("Applied session to '{}'", path.display());
        Ok(())
    }

    /// Loads a saved `.bdstack` multi-effect chain file safely.
    pub fn load_stack_file(&mut self, path: &Path) -> CoreResult<()> {
        let loaded = StudioStack::load_from_file(path)?;
        self.selected_node = if loaded.nodes.is_empty() {
            None
        } else {
            Some(0)
        };
        self.stack = loaded;
        self.overlay = OverlaySession::new();
        self.dirty = true;
        self.status_message = format!("Loaded stack '{}'", path.display());
        Ok(())
    }

    /// Saves the active multi-effect stack to `path`.
    pub fn save_stack_file(&mut self, path: &Path) -> CoreResult<()> {
        self.stack.save_to_file(path)?;
        self.status_message = format!("Saved stack '{}'", path.display());
        Ok(())
    }

    /// Exports the selected node's parameters as a standard [`EffectPreset`] file.
    pub fn save_selected_preset(&mut self, path: &Path) -> CoreResult<()> {
        let Some(node) = self.selected_node_ref() else {
            return Err(CoreError::InvalidParameter("no node selected".to_owned()));
        };
        let preset = EffectPreset::from_param_set(
            node.plugin_id.clone(),
            node.label.clone(),
            "Studio Export",
            &node.params,
        );
        std::fs::write(path, preset.to_text()).map_err(|err| {
            CoreError::Internal(format!("failed saving preset '{}': {err}", path.display()))
        })?;
        self.status_message = format!("Saved preset '{}'", path.display());
        Ok(())
    }

    /// Imports an [`EffectPreset`] file onto the selected node (or loads its target plugin).
    pub fn load_preset_file(&mut self, path: &Path) -> CoreResult<()> {
        let text = std::fs::read_to_string(path).map_err(|err| {
            CoreError::InvalidParameter(format!("cannot read preset '{}': {err}", path.display()))
        })?;
        let preset = EffectPreset::from_text(&text)?;
        let (plugin_id, plugin_label, applied) = {
            let Some(entry) = self.catalog.get(&preset.plugin_id) else {
                return Err(CoreError::InvalidParameter(format!(
                    "preset targets unknown plugin '{}'",
                    preset.plugin_id
                )));
            };
            (
                entry.descriptor.identifier.clone(),
                entry.descriptor.label.clone(),
                preset.apply_to(&entry.descriptor.params),
            )
        };
        if let Some(node) = self.selected_node_mut() {
            if node.plugin_id == preset.plugin_id {
                node.params = applied;
                self.dirty = true;
                self.status_message = format!("Applied preset '{}'", preset.name);
                return Ok(());
            }
        }
        let mut stack = StudioStack::new(preset.name.clone());
        stack.push_node(bulldog_core::StudioStackNode::new(
            plugin_id,
            plugin_label,
            applied,
        ))?;
        self.stack = stack;
        self.selected_node = Some(0);
        self.overlay = OverlaySession::new();
        self.dirty = true;
        self.status_message = format!("Loaded preset '{}'", preset.name);
        Ok(())
    }

    /// Saves the currently rendered preview frame as a binary `P6` PPM image.
    pub fn export_current_frame_ppm(&mut self, path: &Path) -> CoreResult<()> {
        if self.dirty || self.last_rendered_linear.is_none() {
            self.render_preview_if_dirty()?;
        }
        let Some(frame) = &self.last_rendered_linear else {
            return Err(CoreError::Internal(
                "no rendered frame available".to_owned(),
            ));
        };
        save_ppm_frame(path, frame)?;
        self.status_message = format!("Exported frame to '{}'", path.display());
        Ok(())
    }

    /// Returns an immutable reference to the currently selected stack node.
    #[must_use]
    pub fn selected_node_ref(&self) -> Option<&bulldog_core::StudioStackNode> {
        let idx = self.selected_node?;
        self.stack.nodes.get(idx)
    }

    /// Returns a mutable reference to the currently selected stack node.
    pub fn selected_node_mut(&mut self) -> Option<&mut bulldog_core::StudioStackNode> {
        let idx = self.selected_node?;
        self.stack.nodes.get_mut(idx)
    }

    /// Returns the descriptor of the currently selected stack node, if any.
    #[must_use]
    pub fn selected_descriptor(&self) -> Option<&EffectDescriptor> {
        let node = self.selected_node_ref()?;
        self.catalog.get(&node.plugin_id).map(|e| &e.descriptor)
    }

    /// Resets the selected node's parameters back to factory defaults.
    pub fn reset_selected_node_defaults(&mut self) {
        let Some(idx) = self.selected_node else {
            return;
        };
        let Some(plugin_id) = self.stack.nodes.get(idx).map(|n| n.plugin_id.clone()) else {
            return;
        };
        let Some(entry) = self.catalog.get(&plugin_id) else {
            return;
        };
        let defaults = ParamSet::defaults_from(&entry.descriptor.params);
        if let Some(node) = self.stack.nodes.get_mut(idx) {
            node.params = defaults;
            self.dirty = true;
            self.status_message = format!("Reset '{}' to defaults.", entry.descriptor.label);
        }
    }

    /// Returns the active [`OverlaySpec`] and draw commands for the selected node.
    #[must_use]
    pub fn current_overlay(&self) -> Option<(OverlaySpec, Vec<OverlayDrawCmd>)> {
        if !self.show_overlay_handles {
            return None;
        }
        let node = self.selected_node_ref()?;
        let entry = self.catalog.get(&node.plugin_id)?;
        let spec = entry.plugin.overlay_spec(&node.params)?;
        let cmds = self
            .overlay
            .build_draw_commands(&spec, &node.params, &entry.descriptor.params);
        Some((spec, cmds))
    }

    /// Returns `(handle_label, formatted_value_readout)` for `handle_idx` on the selected node.
    #[must_use]
    pub fn handle_label_and_readout(&self, handle_idx: usize) -> Option<(String, String)> {
        let node = self.selected_node_ref()?;
        let entry = self.catalog.get(&node.plugin_id)?;
        let spec = entry.plugin.overlay_spec(&node.params)?;
        let handle = spec.handles.get(handle_idx)?;
        let readout = format_handle_readout(handle, &node.params, &entry.descriptor.params)
            .unwrap_or_default();
        Some((handle.label.clone(), readout))
    }

    /// Handles pointer press on the preview canvas in canonical normalized OpenFX UV (`[0..1]`, Y-up).
    pub fn pointer_down(&mut self, norm_pos: [f64; 2], hit_radius_uv: [f64; 2]) -> bool {
        if !self.show_overlay_handles {
            return false;
        }
        let Some(idx) = self.selected_node else {
            return false;
        };
        let Some(node) = self.stack.nodes.get(idx) else {
            return false;
        };
        let Some(entry) = self.catalog.get(&node.plugin_id) else {
            return false;
        };
        let Some(spec) = entry.plugin.overlay_spec(&node.params) else {
            return false;
        };
        let captured = self.overlay.pen_down(
            norm_pos,
            &spec,
            &node.params,
            &entry.descriptor.params,
            hit_radius_uv,
        );
        if captured
            && let Some(active_idx) = self.overlay.active()
            && let Some((label, val)) = self.handle_label_and_readout(active_idx)
        {
            self.active_handle_readout = Some(if val.is_empty() {
                label
            } else {
                format!("{label}: {val}")
            });
        }
        captured
    }

    /// Handles pointer movement/drag on the preview canvas with default (no) modifiers.
    pub fn pointer_motion(&mut self, norm_pos: [f64; 2], hit_radius_uv: [f64; 2]) -> bool {
        self.pointer_motion_with_modifiers(norm_pos, hit_radius_uv, OverlayModifiers::default())
    }

    /// Handles pointer movement/drag on the preview canvas with keyboard modifiers (`Shift`/`Alt`/`Ctrl`).
    pub fn pointer_motion_with_modifiers(
        &mut self,
        norm_pos: [f64; 2],
        hit_radius_uv: [f64; 2],
        modifiers: OverlayModifiers,
    ) -> bool {
        if !self.show_overlay_handles {
            self.active_handle_readout = None;
            return false;
        }
        let Some(idx) = self.selected_node else {
            self.active_handle_readout = None;
            return false;
        };
        let Some(plugin_id) = self.stack.nodes.get(idx).map(|n| n.plugin_id.clone()) else {
            return false;
        };
        let Some(entry) = self.catalog.get(&plugin_id) else {
            return false;
        };
        let Some(node_params) = self.stack.nodes.get(idx).map(|n| n.params.clone()) else {
            return false;
        };
        let Some(spec) = entry.plugin.overlay_spec(&node_params) else {
            self.active_handle_readout = None;
            return false;
        };

        match self.overlay.pen_motion_with_modifiers(
            norm_pos,
            &spec,
            &node_params,
            &entry.descriptor.params,
            hit_radius_uv,
            modifiers,
        ) {
            OverlayMotionResult::Updated { updates, readout } => {
                if let Some(node) = self.stack.nodes.get_mut(idx) {
                    for u in updates {
                        node.params.insert(u.param_name, u.value);
                    }
                    self.dirty = true;
                }
                let label = self
                    .overlay
                    .active()
                    .and_then(|h_idx| spec.handles.get(h_idx))
                    .map(|h| h.label.as_str())
                    .unwrap_or("Handle");
                self.active_handle_readout = Some(format!("{label}: {readout}"));
                true
            }
            OverlayMotionResult::HoverChanged => {
                self.active_handle_readout = self
                    .overlay
                    .hovered()
                    .and_then(|h_idx| self.handle_label_and_readout(h_idx))
                    .map(|(label, val)| {
                        if val.is_empty() {
                            label
                        } else {
                            format!("{label}: {val}")
                        }
                    });
                true
            }
            OverlayMotionResult::NoChange => false,
        }
    }

    /// Resets the handle under `norm_pos` back to its descriptor default value(s).
    pub fn reset_handle_at(&mut self, norm_pos: [f64; 2], hit_radius_uv: [f64; 2]) -> bool {
        if !self.show_overlay_handles {
            return false;
        }
        let Some(idx) = self.selected_node else {
            return false;
        };
        let Some(plugin_id) = self.stack.nodes.get(idx).map(|n| n.plugin_id.clone()) else {
            return false;
        };
        let Some(entry) = self.catalog.get(&plugin_id) else {
            return false;
        };
        let Some(node_params) = self.stack.nodes.get(idx).map(|n| n.params.clone()) else {
            return false;
        };
        let Some(spec) = entry.plugin.overlay_spec(&node_params) else {
            return false;
        };

        let Some((label, updates)) = self.overlay.reset_handle_at(
            norm_pos,
            &spec,
            &node_params,
            &entry.descriptor.params,
            hit_radius_uv,
        ) else {
            return false;
        };

        if let Some(node) = self.stack.nodes.get_mut(idx) {
            for u in updates {
                node.params.insert(u.param_name, u.value);
            }
            self.dirty = true;
            self.status_message = format!("Reset '{label}' to default.");
            self.active_handle_readout = None;
            return true;
        }
        false
    }

    /// Resets the currently hovered (or active) handle back to its descriptor default value(s).
    pub fn reset_hovered_handle(&mut self) -> bool {
        if !self.show_overlay_handles {
            return false;
        }
        let Some(idx) = self.selected_node else {
            return false;
        };
        let Some(plugin_id) = self.stack.nodes.get(idx).map(|n| n.plugin_id.clone()) else {
            return false;
        };
        let Some(entry) = self.catalog.get(&plugin_id) else {
            return false;
        };
        let Some(node_params) = self.stack.nodes.get(idx).map(|n| n.params.clone()) else {
            return false;
        };
        let Some(spec) = entry.plugin.overlay_spec(&node_params) else {
            return false;
        };

        let Some((label, updates)) = self
            .overlay
            .reset_hovered_handle(&spec, &entry.descriptor.params)
        else {
            return false;
        };

        if let Some(node) = self.stack.nodes.get_mut(idx) {
            for u in updates {
                node.params.insert(u.param_name, u.value);
            }
            self.dirty = true;
            self.status_message = format!("Reset '{label}' to default.");
            self.active_handle_readout = None;
            return true;
        }
        false
    }

    /// Ends any active handle or split-divider drag on pointer release.
    pub fn pointer_up(&mut self) -> bool {
        let was_split = self.dragging_split;
        self.dragging_split = false;
        self.overlay.pen_up() || was_split
    }

    /// Updates preview resolution and invalidates cached procedural plates.
    pub fn set_preview_resolution(&mut self, res: PreviewResolution) {
        if self.preview_res != res {
            self.preview_res = res;
            if self.custom_plate_path.is_none() {
                self.plate_primary = None;
            }
            self.plate_secondary = None;
            self.dirty = true;
        }
    }

    /// Switches the active procedural test plate.
    pub fn set_plate_kind(&mut self, kind: TestPlateKind) {
        self.plate_kind = kind;
        self.custom_plate_path = None;
        self.plate_primary = None;
        self.dirty = true;
    }

    /// Advances timeline playback by `dt_secs` when `playing == true`.
    pub fn advance_playback(&mut self, dt_secs: f64) {
        if !self.playing || !dt_secs.is_finite() || dt_secs <= 0.0 {
            return;
        }
        let step = (dt_secs * self.fps).min(4.0);
        self.frame_time = (self.frame_time + step) % 240.0;
        self.dirty = true;
    }

    /// Re-renders the active multi-effect stack (plus optional Before/After split and live scopes)
    /// whenever `dirty` is set.
    pub fn render_preview_if_dirty(&mut self) -> CoreResult<()> {
        if !self.dirty && !self.cached_rgba.is_empty() {
            return Ok(());
        }

        let start = Instant::now();
        let (target_w, target_h) = self.preview_res.dimensions();

        let primary_needs_build = match &self.plate_primary {
            Some(frame) => {
                self.custom_plate_path.is_none()
                    && (frame.width() != target_w || frame.height() != target_h)
            }
            None => true,
        };
        if primary_needs_build {
            self.plate_primary = Some(build_test_plate(self.plate_kind, target_w, target_h)?);
        }

        let (render_w, render_h) = match &self.plate_primary {
            Some(f) => (f.width(), f.height()),
            None => (target_w, target_h),
        };

        let secondary_needs_build = match &self.plate_secondary {
            Some(f) => f.width() != render_w || f.height() != render_h,
            None => true,
        };
        if secondary_needs_build {
            let alt = match self.plate_kind {
                TestPlateKind::WarmDesert => TestPlateKind::TwilightSkyline,
                _ => TestPlateKind::WarmDesert,
            };
            self.plate_secondary = Some(build_test_plate(alt, render_w, render_h)?);
        }

        let Some(primary) = self.plate_primary.as_ref() else {
            return Err(CoreError::Internal("primary plate unavailable".to_owned()));
        };
        let Some(secondary) = self.plate_secondary.as_ref() else {
            return Err(CoreError::Internal(
                "secondary plate unavailable".to_owned(),
            ));
        };

        let aux_clips = [
            AuxFrame {
                name: "Background",
                frame: secondary,
            },
            AuxFrame {
                name: "Insert",
                frame: secondary,
            },
            AuxFrame {
                name: "Map",
                frame: secondary,
            },
        ];

        let source = StudioRenderSource {
            primary,
            secondary: Some(secondary),
            aux: &aux_clips,
            temporal: &[],
        };

        let rendered = self.stack.render_cpu(
            source,
            self.frame_time,
            |id| self.catalog.plugin(id),
            &mut self.pool,
            &NeverAbort,
        )?;

        let compared = if self.split_enabled {
            compose_split_comparison(primary, &rendered, safe_clamp_f32(self.split_u, 0.0, 1.0))?
        } else {
            rendered
        };

        let final_frame = if self.scopes_enabled {
            if let Some(scopes_entry) = self.catalog.get(caeruleus_nebulosus::VIDEO_SCOPES_ID) {
                let mut scopes_out = LinearFrame::try_new(render_w, render_h)?;
                let mut scopes_params = ParamSet::defaults_from(&scopes_entry.descriptor.params);
                scopes_params.insert("opacity".to_owned(), ParamValue::Double(0.82));
                let ctx = RenderContext {
                    frame_time: self.frame_time,
                    render_scale: [1.0, 1.0],
                    bounds: RectI::new(0, 0, render_w as i32, render_h as i32),
                    rod: RectD::new(0.0, 0.0, f64::from(render_w), f64::from(render_h)),
                    color_space: ColorSpace::Linear,
                    premult: PreMultiplication::UnPreMultiplied,
                    backend: BackendKind::Cpu,
                    abort: &NeverAbort,
                };
                let inputs = RenderInputs::single(&compared);
                scopes_entry.plugin.render(
                    &inputs,
                    &mut scopes_out,
                    &scopes_params,
                    &ctx,
                    &mut self.pool,
                )?;
                scopes_out
            } else {
                compared
            }
        } else {
            compared
        };

        self.cached_rgba = linear_frame_to_srgb_rgba8(&final_frame);
        self.cached_size = (final_frame.width(), final_frame.height());
        self.last_rendered_linear = Some(final_frame);
        self.last_render_ms = start.elapsed().as_secs_f32() * 1000.0;
        self.dirty = false;
        Ok(())
    }

    /// Executes an end-to-end headless verification pass covering:
    /// 1. Multi-effect Looks stack rendering + Before/After split + Live Scopes;
    /// 2. Interactive `OverlaySession` handle drag on `poly_matte` mutating `p0` cleanly.
    pub fn run_headless_smoke() -> Result<String, String> {
        let mut state = Self::new_default();
        state.set_preview_resolution(PreviewResolution::Low270p);
        state.split_enabled = true;
        state.scopes_enabled = true;
        state
            .render_preview_if_dirty()
            .map_err(|e| format!("looks stack render failed: {e}"))?;
        let looks_ms = state.last_render_ms;

        state.apply_workspace_template(WorkspaceTemplate::RotoMatte);
        state.split_enabled = false;
        state.scopes_enabled = false;
        let hit_r = [0.05, 0.05];
        let captured = state.pointer_down([0.20, 0.20], hit_r);
        if !captured {
            return Err("expected poly_matte handle v1 at (0.20, 0.20) to be captured".to_owned());
        }
        let moved = state.pointer_motion([0.35, 0.30], hit_r);
        let released = state.pointer_up();
        if !moved || !released {
            return Err("expected poly_matte handle drag to mutate parameter cleanly".to_owned());
        }
        state
            .render_preview_if_dirty()
            .map_err(|e| format!("roto matte render failed: {e}"))?;

        Ok(format!(
            "bulldog_studio headless smoke OK: {} plugins loaded, Looks+Scopes rendered in {:.1}ms, PolyMatte interactive drag verified.",
            state.catalog.len(),
            looks_ms
        ))
    }
}
