//! Out-of-process companion studio session bridge and multi-effect chain evaluator
//! for **Bulldog Complements** (`AGENTS.md` §0, §3.1).
//!
//! Because OpenFX plug-ins execute inside the host NLE process, complex interactive
//! studios (Looks/FX stack builder, interactive multi-point rotoscoping/route canvas,
//! title layout, live scopes) run in a dedicated native Rust process (`bulldog_studio`)
//! rather than inside the host DLL/SO. This module provides:
//!
//! - [`StudioStack`] / [`StudioStackNode`]: bounded, deterministic multi-effect chains
//!   with enable/solo, reordering, Before/After split composition, and text serialization.
//! - [`StudioSession`]: versioned, panic-free IPC handoff document passed via
//!   `bulldog_studio --session <file>` so a host plug-in can launch the studio and read
//!   back validated parameter updates without risking host stability.
//! - [`discover_studio_binary`] / [`launch_studio_session`]: safe out-of-process binary
//!   discovery and non-blocking process spawning.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::abort::AbortCheck;
use crate::backend::BackendKind;
use crate::color::{ColorSpace, PreMultiplication};
use crate::error::{CoreError, CoreResult};
use crate::image::{BufferPool, LinearFrame};
use crate::math::{RectD, RectI, safe_clamp_f32, safe_clamp_f64};
use crate::param::{MAX_PARAM_STRING_BYTES, ParamSet, ParamValue};
use crate::plugin::{
    AuxFrame, EffectContext, EffectPlugin, RenderContext, RenderInputs, TemporalFrame,
};
use crate::preset::{EffectPreset, MAX_PRESET_PARAMS, PRESET_FORMAT_VERSION};

/// Supported Bulldog Studio IPC session format version.
pub const STUDIO_SESSION_VERSION: u32 = 1;

/// Supported Bulldog Studio multi-effect stack format version.
pub const STUDIO_STACK_VERSION: u32 = 1;

/// Hard upper bound on effect nodes in a single [`StudioStack`] (§0.5).
pub const MAX_STUDIO_NODES: usize = 32;

/// Hard upper bound on serialized session or stack document bytes (512 KiB, §0.4).
pub const MAX_STUDIO_FILE_BYTES: usize = 512 * 1024;

/// Environment variable allowing explicit override of the `bulldog_studio` binary path.
pub const STUDIO_BIN_ENV: &str = "BULLDOG_STUDIO_BIN";

/// A single effect node in a sequential [`StudioStack`] chain.
#[derive(Debug, Clone, PartialEq)]
pub struct StudioStackNode {
    /// Target OpenFX plugin identifier (`br.com.bulldog.complements.<suite>.<effect>`).
    pub plugin_id: String,
    /// Optional human-readable label for this layer/node.
    pub label: String,
    /// Whether this node participates in rendering.
    pub enabled: bool,
    /// When one or more nodes are soloed, only enabled soloed nodes are evaluated.
    pub solo: bool,
    /// Evaluated parameter values for this node.
    pub params: ParamSet,
}

impl StudioStackNode {
    /// Creates an enabled, non-solo node with the supplied parameter set.
    #[must_use]
    pub fn new(plugin_id: impl Into<String>, label: impl Into<String>, params: ParamSet) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            label: label.into(),
            enabled: true,
            solo: false,
            params,
        }
    }
}

/// Source plates available when evaluating a [`StudioStack`] on CPU.
#[derive(Debug, Clone, Copy)]
pub struct StudioRenderSource<'a> {
    /// Primary input frame (also used as `SourceFrom` for transition nodes).
    pub primary: &'a LinearFrame,
    /// Secondary plate used as `SourceTo` for transition nodes (falls back to `primary`).
    pub secondary: Option<&'a LinearFrame>,
    /// Optional auxiliary frames for `General` multi-clip nodes.
    pub aux: &'a [AuxFrame<'a>],
    /// Optional adjacent temporal frames for temporal nodes.
    pub temporal: &'a [TemporalFrame<'a>],
}

impl<'a> StudioRenderSource<'a> {
    /// Builds a single-plate source context.
    #[must_use]
    pub const fn single(primary: &'a LinearFrame) -> Self {
        Self {
            primary,
            secondary: None,
            aux: &[],
            temporal: &[],
        }
    }

    /// Builds a dual-plate source context suitable for transitions and filters.
    #[must_use]
    pub const fn dual(primary: &'a LinearFrame, secondary: &'a LinearFrame) -> Self {
        Self {
            primary,
            secondary: Some(secondary),
            aux: &[],
            temporal: &[],
        }
    }
}

/// Ordered, bounded multi-effect chain (Looks / Compositing stack).
#[derive(Debug, Clone, PartialEq)]
pub struct StudioStack {
    /// Stack format version (currently `1`).
    pub version: u32,
    /// Human-readable stack name.
    pub name: String,
    /// Ordered effect nodes evaluated top-to-bottom.
    pub nodes: Vec<StudioStackNode>,
}

impl StudioStack {
    /// Creates an empty stack with the given title.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            version: STUDIO_STACK_VERSION,
            name: name.into(),
            nodes: Vec::new(),
        }
    }

    /// Appends a node to the end of the stack while respecting [`MAX_STUDIO_NODES`].
    pub fn push_node(&mut self, node: StudioStackNode) -> CoreResult<()> {
        if self.nodes.len() >= MAX_STUDIO_NODES {
            return Err(CoreError::InvalidParameter(format!(
                "studio stack cannot exceed {MAX_STUDIO_NODES} nodes"
            )));
        }
        if node.plugin_id.trim().is_empty() {
            return Err(CoreError::InvalidParameter(
                "studio stack node plugin_id cannot be empty".to_owned(),
            ));
        }
        self.nodes.push(node);
        Ok(())
    }

    /// Removes the node at `index`, returning it if in bounds.
    pub fn remove_node(&mut self, index: usize) -> Option<StudioStackNode> {
        if index < self.nodes.len() {
            Some(self.nodes.remove(index))
        } else {
            None
        }
    }

    /// Moves the node at `index` one slot earlier in evaluation order.
    pub fn move_up(&mut self, index: usize) -> bool {
        if index == 0 || index >= self.nodes.len() {
            return false;
        }
        self.nodes.swap(index - 1, index);
        true
    }

    /// Moves the node at `index` one slot later in evaluation order.
    pub fn move_down(&mut self, index: usize) -> bool {
        if index + 1 >= self.nodes.len() {
            return false;
        }
        self.nodes.swap(index, index + 1);
        true
    }

    /// Evaluates active nodes sequentially in linear light on CPU.
    ///
    /// If any node is marked `solo`, only enabled soloed nodes are evaluated.
    /// When no active node produces output, returns a clean clone of `source.primary`.
    pub fn render_cpu<'p, F>(
        &self,
        source: StudioRenderSource<'_>,
        frame_time: f64,
        resolve_plugin: F,
        pool: &mut BufferPool,
        abort: &dyn AbortCheck,
    ) -> CoreResult<LinearFrame>
    where
        F: Fn(&str) -> Option<&'p dyn EffectPlugin>,
    {
        let width = source.primary.width();
        let height = source.primary.height();
        let mut current = source.primary.clone();

        let any_solo = self.nodes.iter().any(|n| n.enabled && n.solo);
        let safe_time = if frame_time.is_finite() {
            frame_time
        } else {
            0.0
        };

        let bounds = RectI::new(0, 0, width as i32, height as i32);
        let rod = RectD::new(0.0, 0.0, f64::from(width), f64::from(height));

        for node in &self.nodes {
            if abort.is_aborted() {
                return Err(CoreError::Aborted);
            }
            if !node.enabled || (any_solo && !node.solo) {
                continue;
            }
            let Some(plugin) = resolve_plugin(&node.plugin_id) else {
                continue;
            };

            let desc = plugin.descriptor();
            let mut next_frame = LinearFrame::try_new(width, height)?;
            let render_ctx = RenderContext {
                frame_time: safe_time,
                render_scale: [1.0, 1.0],
                bounds,
                rod,
                color_space: ColorSpace::Linear,
                premult: PreMultiplication::UnPreMultiplied,
                backend: BackendKind::Cpu,
                abort,
            };

            let inputs = match desc.context {
                EffectContext::Transition => {
                    let incoming = source.secondary.unwrap_or(&current);
                    RenderInputs {
                        source: None,
                        source_from: Some(&current),
                        source_to: Some(incoming),
                        aux: source.aux,
                        temporal: source.temporal,
                    }
                }
                EffectContext::Generator => RenderInputs {
                    source: None,
                    source_from: None,
                    source_to: None,
                    aux: source.aux,
                    temporal: source.temporal,
                },
                EffectContext::Filter | EffectContext::General => RenderInputs {
                    source: Some(&current),
                    source_from: None,
                    source_to: None,
                    aux: source.aux,
                    temporal: source.temporal,
                },
            };

            plugin.render(&inputs, &mut next_frame, &node.params, &render_ctx, pool)?;
            current = next_frame;
        }

        Ok(current)
    }

    /// Serializes this multi-effect stack into the deterministic Bulldog Studio Stack v1 text format.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str("# Bulldog Complements Studio Stack\n");
        out.push_str(&format!("bulldog_studio_stack = {}\n", self.version));
        out.push_str(&format!("name = {}\n", escape_str(&self.name)));
        for (idx, node) in self.nodes.iter().enumerate() {
            out.push_str(&format!(
                "node.{idx}.plugin_id = {}\n",
                escape_str(&node.plugin_id)
            ));
            if !node.label.is_empty() {
                out.push_str(&format!("node.{idx}.label = {}\n", escape_str(&node.label)));
            }
            out.push_str(&format!("node.{idx}.enabled = bool({})\n", node.enabled));
            out.push_str(&format!("node.{idx}.solo = bool({})\n", node.solo));
            for (k, v) in node.params.iter() {
                if let Some(encoded) = format_typed_value(v) {
                    out.push_str(&format!("node.{idx}.param.{k} = {encoded}\n"));
                }
            }
        }
        out
    }

    /// Parses and validates a Bulldog Studio Stack v1 text document safely without panicking.
    pub fn from_text(input: &str) -> CoreResult<Self> {
        if input.len() > MAX_STUDIO_FILE_BYTES {
            return Err(CoreError::InvalidParameter(format!(
                "studio stack size {} exceeds limit {MAX_STUDIO_FILE_BYTES}",
                input.len()
            )));
        }

        let mut version: Option<u32> = None;
        let mut name = String::from("Untitled Stack");
        let mut builders: BTreeMap<usize, NodeBuilder> = BTreeMap::new();

        for (line_idx, raw_line) in input.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((raw_k, raw_v)) = line.split_once('=') else {
                return Err(CoreError::InvalidParameter(format!(
                    "studio stack line {}: missing '=' separator",
                    line_idx + 1
                )));
            };
            let key = raw_k.trim();
            let val = raw_v.trim();

            if key == "bulldog_studio_stack" {
                let parsed = val.parse::<u32>().map_err(|_| {
                    CoreError::InvalidParameter(format!(
                        "studio stack line {}: invalid version '{val}'",
                        line_idx + 1
                    ))
                })?;
                if parsed != STUDIO_STACK_VERSION {
                    return Err(CoreError::InvalidParameter(format!(
                        "unsupported studio stack version {parsed} (expected {STUDIO_STACK_VERSION})"
                    )));
                }
                version = Some(parsed);
            } else if key == "name" {
                name = unescape_str(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!(
                        "studio stack line {}: {msg}",
                        line_idx + 1
                    ))
                })?;
            } else if let Some(rest) = key.strip_prefix("node.") {
                let Some((idx_str, field)) = rest.split_once('.') else {
                    return Err(CoreError::InvalidParameter(format!(
                        "studio stack line {}: malformed node key '{key}'",
                        line_idx + 1
                    )));
                };
                let node_idx = idx_str.parse::<usize>().map_err(|_| {
                    CoreError::InvalidParameter(format!(
                        "studio stack line {}: invalid node index '{idx_str}'",
                        line_idx + 1
                    ))
                })?;
                if node_idx >= MAX_STUDIO_NODES {
                    return Err(CoreError::InvalidParameter(format!(
                        "studio stack node index {node_idx} exceeds limit {MAX_STUDIO_NODES}"
                    )));
                }
                let entry = builders.entry(node_idx).or_default();
                if field == "plugin_id" {
                    entry.plugin_id = Some(unescape_str(val).map_err(|msg| {
                        CoreError::InvalidParameter(format!(
                            "studio stack line {}: {msg}",
                            line_idx + 1
                        ))
                    })?);
                } else if field == "label" {
                    entry.label = unescape_str(val).map_err(|msg| {
                        CoreError::InvalidParameter(format!(
                            "studio stack line {}: {msg}",
                            line_idx + 1
                        ))
                    })?;
                } else if field == "enabled" {
                    entry.enabled = parse_bool_wrapper(val).map_err(|msg| {
                        CoreError::InvalidParameter(format!(
                            "studio stack line {}: {msg}",
                            line_idx + 1
                        ))
                    })?;
                } else if field == "solo" {
                    entry.solo = parse_bool_wrapper(val).map_err(|msg| {
                        CoreError::InvalidParameter(format!(
                            "studio stack line {}: {msg}",
                            line_idx + 1
                        ))
                    })?;
                } else if let Some(param_name) = field.strip_prefix("param.") {
                    if param_name.is_empty() {
                        return Err(CoreError::InvalidParameter(format!(
                            "studio stack line {}: empty parameter name",
                            line_idx + 1
                        )));
                    }
                    if entry.param_count >= MAX_PRESET_PARAMS {
                        return Err(CoreError::InvalidParameter(format!(
                            "studio stack node {node_idx} exceeds {MAX_PRESET_PARAMS} parameters"
                        )));
                    }
                    let parsed = parse_typed_value(val).map_err(|msg| {
                        CoreError::InvalidParameter(format!(
                            "studio stack line {} ('{param_name}'): {msg}",
                            line_idx + 1
                        ))
                    })?;
                    entry.params.insert(param_name.to_owned(), parsed);
                    entry.param_count += 1;
                } else {
                    return Err(CoreError::InvalidParameter(format!(
                        "studio stack line {}: unknown node field '{field}'",
                        line_idx + 1
                    )));
                }
            } else {
                return Err(CoreError::InvalidParameter(format!(
                    "studio stack line {}: unknown key '{key}'",
                    line_idx + 1
                )));
            }
        }

        let Some(version) = version else {
            return Err(CoreError::InvalidParameter(
                "studio stack missing required 'bulldog_studio_stack' header".to_owned(),
            ));
        };

        let mut nodes = Vec::with_capacity(builders.len());
        for (idx, b) in builders {
            let Some(plugin_id) = b.plugin_id.filter(|s| !s.trim().is_empty()) else {
                return Err(CoreError::InvalidParameter(format!(
                    "studio stack node {idx} missing non-empty plugin_id"
                )));
            };
            nodes.push(StudioStackNode {
                plugin_id,
                label: b.label,
                enabled: b.enabled,
                solo: b.solo,
                params: b.params,
            });
        }

        Ok(Self {
            version,
            name,
            nodes,
        })
    }

    /// Saves this stack atomically to `path`.
    pub fn save_to_file(&self, path: &Path) -> CoreResult<()> {
        write_atomic_text(path, &self.to_text())
    }

    /// Loads and validates a stack document from `path` with strict byte-size bounds.
    pub fn load_from_file(path: &Path) -> CoreResult<Self> {
        let text = read_bounded_text(path, MAX_STUDIO_FILE_BYTES)?;
        Self::from_text(&text)
    }
}

#[derive(Debug)]
struct NodeBuilder {
    plugin_id: Option<String>,
    label: String,
    enabled: bool,
    solo: bool,
    params: ParamSet,
    param_count: usize,
}

impl Default for NodeBuilder {
    fn default() -> Self {
        Self {
            plugin_id: None,
            label: String::new(),
            enabled: true,
            solo: false,
            params: ParamSet::new(),
            param_count: 0,
        }
    }
}

/// Out-of-process NLE <-> `bulldog_studio` IPC handoff session document.
///
/// An OpenFX plug-in writes a [`StudioSession`] file to disk and invokes
/// `bulldog_studio --session <path>`. When the user adjusts controls/handles in
/// the companion window and clicks **Apply**, `bulldog_studio` updates `preset`
/// and sets `applied = true` atomically back to the same file.
#[derive(Debug, Clone, PartialEq)]
pub struct StudioSession {
    /// IPC format version (currently `1`).
    pub version: u32,
    /// Unique session identifier chosen by the host/launcher.
    pub session_id: String,
    /// Target OpenFX plugin identifier being edited.
    pub plugin_id: String,
    /// Timeline frame time at which the session was opened.
    pub frame_time: f64,
    /// Optional path to a host-exported preview image (e.g. P6 PPM frame).
    pub source_preview_path: Option<String>,
    /// `true` once the user confirmed changes inside `bulldog_studio`.
    pub applied: bool,
    /// Current parameter values exchanged between host and studio.
    pub preset: EffectPreset,
}

impl StudioSession {
    /// Creates a new unapplied handoff session from a plugin ID and parameter set.
    #[must_use]
    pub fn new(
        session_id: impl Into<String>,
        plugin_id: impl Into<String>,
        preset_name: impl Into<String>,
        frame_time: f64,
        params: &ParamSet,
    ) -> Self {
        let plugin_id_str = plugin_id.into();
        let safe_time = if frame_time.is_finite() {
            frame_time
        } else {
            0.0
        };
        let preset = EffectPreset::from_param_set(
            plugin_id_str.clone(),
            preset_name,
            "Studio Session",
            params,
        );
        Self {
            version: STUDIO_SESSION_VERSION,
            session_id: session_id.into(),
            plugin_id: plugin_id_str,
            frame_time: safe_time,
            source_preview_path: None,
            applied: false,
            preset,
        }
    }

    /// Serializes this session into the deterministic Bulldog Studio Session v1 text format.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str("# Bulldog Complements Studio Session\n");
        out.push_str(&format!("bulldog_studio_session = {}\n", self.version));
        out.push_str(&format!("session_id = {}\n", escape_str(&self.session_id)));
        out.push_str(&format!("plugin_id = {}\n", escape_str(&self.plugin_id)));
        let safe_time = if self.frame_time.is_finite() {
            self.frame_time
        } else {
            0.0
        };
        out.push_str(&format!("frame_time = double({safe_time})\n"));
        if let Some(preview) = &self.source_preview_path {
            if !preview.is_empty() {
                out.push_str(&format!("source_preview_path = {}\n", escape_str(preview)));
            }
        }
        out.push_str(&format!("applied = bool({})\n", self.applied));
        out.push_str(&format!(
            "preset_name = {}\n",
            escape_str(&self.preset.name)
        ));
        if !self.preset.category.is_empty() {
            out.push_str(&format!(
                "preset_category = {}\n",
                escape_str(&self.preset.category)
            ));
        }
        for (k, v) in &self.preset.values {
            if let Some(encoded) = format_typed_value(v) {
                out.push_str(&format!("param.{k} = {encoded}\n"));
            }
        }
        out
    }

    /// Parses and validates a Bulldog Studio Session v1 document without panicking.
    pub fn from_text(input: &str) -> CoreResult<Self> {
        if input.len() > MAX_STUDIO_FILE_BYTES {
            return Err(CoreError::InvalidParameter(format!(
                "studio session size {} exceeds limit {MAX_STUDIO_FILE_BYTES}",
                input.len()
            )));
        }

        let mut version: Option<u32> = None;
        let mut session_id: Option<String> = None;
        let mut plugin_id: Option<String> = None;
        let mut frame_time = 0.0_f64;
        let mut source_preview_path: Option<String> = None;
        let mut applied = false;
        let mut preset_name = String::from("Studio Edit");
        let mut preset_category = String::from("Studio Session");
        let mut values = BTreeMap::new();

        for (line_idx, raw_line) in input.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((raw_k, raw_v)) = line.split_once('=') else {
                return Err(CoreError::InvalidParameter(format!(
                    "studio session line {}: missing '=' separator",
                    line_idx + 1
                )));
            };
            let key = raw_k.trim();
            let val = raw_v.trim();

            if key == "bulldog_studio_session" {
                let parsed = val.parse::<u32>().map_err(|_| {
                    CoreError::InvalidParameter(format!(
                        "studio session line {}: invalid version '{val}'",
                        line_idx + 1
                    ))
                })?;
                if parsed != STUDIO_SESSION_VERSION {
                    return Err(CoreError::InvalidParameter(format!(
                        "unsupported studio session version {parsed} (expected {STUDIO_SESSION_VERSION})"
                    )));
                }
                version = Some(parsed);
            } else if key == "session_id" {
                session_id = Some(unescape_str(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!(
                        "studio session line {}: {msg}",
                        line_idx + 1
                    ))
                })?);
            } else if key == "plugin_id" {
                plugin_id = Some(unescape_str(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!(
                        "studio session line {}: {msg}",
                        line_idx + 1
                    ))
                })?);
            } else if key == "frame_time" {
                let parsed = parse_typed_value(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!(
                        "studio session line {}: {msg}",
                        line_idx + 1
                    ))
                })?;
                let ParamValue::Double(t) = parsed else {
                    return Err(CoreError::InvalidParameter(format!(
                        "studio session line {}: frame_time must be double(...)",
                        line_idx + 1
                    )));
                };
                frame_time = safe_clamp_f64(t, -1e9, 1e9);
            } else if key == "source_preview_path" {
                let path = unescape_str(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!(
                        "studio session line {}: {msg}",
                        line_idx + 1
                    ))
                })?;
                if !path.is_empty() {
                    source_preview_path = Some(path);
                }
            } else if key == "applied" {
                applied = parse_bool_wrapper(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!(
                        "studio session line {}: {msg}",
                        line_idx + 1
                    ))
                })?;
            } else if key == "preset_name" {
                preset_name = unescape_str(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!(
                        "studio session line {}: {msg}",
                        line_idx + 1
                    ))
                })?;
            } else if key == "preset_category" {
                preset_category = unescape_str(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!(
                        "studio session line {}: {msg}",
                        line_idx + 1
                    ))
                })?;
            } else if let Some(param_name) = key.strip_prefix("param.") {
                if param_name.is_empty() {
                    return Err(CoreError::InvalidParameter(format!(
                        "studio session line {}: empty parameter name",
                        line_idx + 1
                    )));
                }
                if values.len() >= MAX_PRESET_PARAMS {
                    return Err(CoreError::InvalidParameter(format!(
                        "studio session exceeds maximum parameter count ({MAX_PRESET_PARAMS})"
                    )));
                }
                let parsed = parse_typed_value(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!(
                        "studio session line {} ('{param_name}'): {msg}",
                        line_idx + 1
                    ))
                })?;
                values.insert(param_name.to_owned(), parsed);
            } else {
                return Err(CoreError::InvalidParameter(format!(
                    "studio session line {}: unknown key '{key}'",
                    line_idx + 1
                )));
            }
        }

        let Some(version) = version else {
            return Err(CoreError::InvalidParameter(
                "studio session missing required 'bulldog_studio_session' header".to_owned(),
            ));
        };
        let Some(session_id) = session_id.filter(|s| !s.trim().is_empty()) else {
            return Err(CoreError::InvalidParameter(
                "studio session missing non-empty 'session_id'".to_owned(),
            ));
        };
        let Some(plugin_id) = plugin_id.filter(|s| !s.trim().is_empty()) else {
            return Err(CoreError::InvalidParameter(
                "studio session missing non-empty 'plugin_id'".to_owned(),
            ));
        };

        let preset = EffectPreset {
            version: PRESET_FORMAT_VERSION,
            plugin_id: plugin_id.clone(),
            name: preset_name,
            category: preset_category,
            values,
        };

        Ok(Self {
            version,
            session_id,
            plugin_id,
            frame_time,
            source_preview_path,
            applied,
            preset,
        })
    }

    /// Saves this session atomically to `path`.
    pub fn save_to_file(&self, path: &Path) -> CoreResult<()> {
        write_atomic_text(path, &self.to_text())
    }

    /// Loads and validates a session document from `path` with strict byte-size bounds.
    pub fn load_from_file(path: &Path) -> CoreResult<Self> {
        let text = read_bounded_text(path, MAX_STUDIO_FILE_BYTES)?;
        Self::from_text(&text)
    }
}

/// Composes a horizontal Before/After split frame (`split_u` in `0.0..=1.0`).
///
/// Pixels strictly to the left of `split_u` come from `before`; pixels to the right
/// come from `after`, with a crisp 2-pixel neutral divider line.
pub fn compose_split_comparison(
    before: &LinearFrame,
    after: &LinearFrame,
    split_u: f32,
) -> CoreResult<LinearFrame> {
    if before.width() != after.width() || before.height() != after.height() {
        return Err(CoreError::InvalidDimensions {
            width: after.width(),
            height: after.height(),
        });
    }
    let width = before.width();
    let height = before.height();
    let split = safe_clamp_f32(split_u, 0.0, 1.0);
    let split_x = ((split * width as f32).round() as i64).clamp(0, i64::from(width)) as u32;

    let mut out = LinearFrame::try_new(width, height)?;
    let before_px = before.pixels();
    let after_px = after.pixels();
    let out_px = out.pixels_mut();

    for y in 0..height {
        let row_start = (y as usize).saturating_mul(width as usize);
        let row_end = row_start.saturating_add(width as usize);
        let (Some(b_row), Some(a_row), Some(o_row)) = (
            before_px.get(row_start..row_end),
            after_px.get(row_start..row_end),
            out_px.get_mut(row_start..row_end),
        ) else {
            break;
        };
        for (x, ((bp, ap), op)) in b_row
            .iter()
            .zip(a_row.iter())
            .zip(o_row.iter_mut())
            .enumerate()
        {
            let xu = x as u32;
            if split > 0.001 && split < 0.999 && xu.abs_diff(split_x) <= 1 {
                *op = crate::color::Rgba32F::new(0.95, 0.72, 0.18, 1.0);
            } else if xu < split_x {
                *op = *bp;
            } else {
                *op = *ap;
            }
        }
    }

    Ok(out)
}

/// Discovers the standalone `bulldog_studio` native binary without panicking.
///
/// Search order:
/// 1. Explicit `BULLDOG_STUDIO_BIN` environment variable (if it points to an existing file).
/// 2. Sibling binary beside the currently executing binary.
/// 3. Standard `PATH` entries.
#[must_use]
pub fn discover_studio_binary() -> Option<PathBuf> {
    if let Some(override_path) = env::var_os(STUDIO_BIN_ENV) {
        let candidate = PathBuf::from(override_path);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let bin_name = if cfg!(windows) {
        "bulldog_studio.exe"
    } else {
        "bulldog_studio"
    };

    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }

    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// Spawns `bulldog_studio --session <session_path>` in an isolated OS process so that
/// interactive editing never risks crashing or blocking the host NLE (`AGENTS.md` §0).
///
/// Returns the spawned child process ID on success.
pub fn launch_studio_session(session_path: &Path) -> CoreResult<u32> {
    let Some(binary) = discover_studio_binary() else {
        return Err(CoreError::Internal(format!(
            "bulldog_studio executable not found (set {STUDIO_BIN_ENV} or install beside the host)"
        )));
    };
    let child = Command::new(&binary)
        .arg("--session")
        .arg(session_path)
        .spawn()
        .map_err(|err| {
            CoreError::Internal(format!(
                "failed to launch bulldog_studio ({}): {err}",
                binary.display()
            ))
        })?;
    Ok(child.id())
}

fn read_bounded_text(path: &Path, max_bytes: usize) -> CoreResult<String> {
    let meta = fs::metadata(path).map_err(|err| {
        CoreError::InvalidParameter(format!("cannot stat '{}': {err}", path.display()))
    })?;
    if meta.len() > max_bytes as u64 {
        return Err(CoreError::InvalidParameter(format!(
            "file '{}' size {} exceeds safety limit {max_bytes}",
            path.display(),
            meta.len()
        )));
    }
    fs::read_to_string(path).map_err(|err| {
        CoreError::InvalidParameter(format!("cannot read '{}': {err}", path.display()))
    })
}

fn write_atomic_text(path: &Path, contents: &str) -> CoreResult<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| {
                CoreError::Internal(format!(
                    "cannot create directory '{}': {err}",
                    parent.display()
                ))
            })?;
        }
    }
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("bulldog_studio"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, contents).map_err(|err| {
        CoreError::Internal(format!(
            "failed writing temporary file '{}': {err}",
            tmp_path.display()
        ))
    })?;
    if let Err(rename_err) = fs::rename(&tmp_path, path) {
        // On Windows, fs::rename may fail if the destination already exists; fallback to direct write.
        let _ = fs::remove_file(&tmp_path);
        fs::write(path, contents).map_err(|write_err| {
            CoreError::Internal(format!(
                "failed saving '{}' (rename: {rename_err}; write: {write_err})",
                path.display()
            ))
        })?;
    }
    Ok(())
}

fn format_typed_value(val: &ParamValue) -> Option<String> {
    match val {
        ParamValue::Double(v) if v.is_finite() => Some(format!("double({v})")),
        ParamValue::Int(v) => Some(format!("int({v})")),
        ParamValue::Bool(v) => Some(format!("bool({v})")),
        ParamValue::Choice(v) => Some(format!("choice({v})")),
        ParamValue::Rgba([r, g, b, a])
            if r.is_finite() && g.is_finite() && b.is_finite() && a.is_finite() =>
        {
            Some(format!("rgba({r}, {g}, {b}, {a})"))
        }
        ParamValue::Point2D([x, y]) if x.is_finite() && y.is_finite() => {
            Some(format!("point2d({x}, {y})"))
        }
        ParamValue::String(s) => Some(format!("string({})", escape_str(s))),
        _ => None,
    }
}

fn parse_bool_wrapper(raw: &str) -> Result<bool, &'static str> {
    let Some(arg) = raw.strip_prefix("bool(").and_then(|s| s.strip_suffix(')')) else {
        return Err("expected bool(true|false)");
    };
    arg.trim()
        .parse::<bool>()
        .map_err(|_| "invalid boolean literal")
}

fn escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn unescape_str(raw: &str) -> Result<String, &'static str> {
    let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Err("expected quoted string literal");
    };
    if inner.len() > MAX_PARAM_STRING_BYTES * 2 {
        return Err("string literal exceeds safety limit");
    }
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let Some(esc) = chars.next() else {
                return Err("dangling escape sequence");
            };
            match esc {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                _ => return Err("unsupported escape sequence"),
            }
        } else {
            out.push(ch);
        }
        if out.len() > MAX_PARAM_STRING_BYTES {
            return Err("decoded string exceeds maximum byte limit");
        }
    }
    Ok(out)
}

fn parse_finite_f64(s: &str) -> Result<f64, &'static str> {
    let v = s.trim().parse::<f64>().map_err(|_| "invalid float")?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err("non-finite float not permitted")
    }
}

fn parse_typed_value(raw: &str) -> Result<ParamValue, &'static str> {
    if let Some(arg) = raw
        .strip_prefix("double(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return Ok(ParamValue::Double(parse_finite_f64(arg)?));
    }
    if let Some(arg) = raw.strip_prefix("int(").and_then(|s| s.strip_suffix(')')) {
        let v = arg.trim().parse::<i32>().map_err(|_| "invalid integer")?;
        return Ok(ParamValue::Int(v));
    }
    if let Some(arg) = raw.strip_prefix("bool(").and_then(|s| s.strip_suffix(')')) {
        let v = arg.trim().parse::<bool>().map_err(|_| "invalid boolean")?;
        return Ok(ParamValue::Bool(v));
    }
    if let Some(arg) = raw
        .strip_prefix("choice(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let v = arg
            .trim()
            .parse::<usize>()
            .map_err(|_| "invalid choice index")?;
        return Ok(ParamValue::Choice(v));
    }
    if let Some(arg) = raw.strip_prefix("rgba(").and_then(|s| s.strip_suffix(')')) {
        let mut parts = arg.split(',');
        let r = parse_finite_f64(parts.next().ok_or("rgba requires 4 channels")?)?;
        let g = parse_finite_f64(parts.next().ok_or("rgba requires 4 channels")?)?;
        let b = parse_finite_f64(parts.next().ok_or("rgba requires 4 channels")?)?;
        let a = parse_finite_f64(parts.next().ok_or("rgba requires 4 channels")?)?;
        if parts.next().is_some() {
            return Err("rgba accepts exactly 4 channels");
        }
        return Ok(ParamValue::Rgba([r, g, b, a]));
    }
    if let Some(arg) = raw
        .strip_prefix("point2d(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let mut parts = arg.split(',');
        let x = parse_finite_f64(parts.next().ok_or("point2d requires 2 components")?)?;
        let y = parse_finite_f64(parts.next().ok_or("point2d requires 2 components")?)?;
        if parts.next().is_some() {
            return Err("point2d accepts exactly 2 components");
        }
        return Ok(ParamValue::Point2D([x, y]));
    }
    if let Some(arg) = raw
        .strip_prefix("string(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return Ok(ParamValue::String(unescape_str(arg.trim())?));
    }
    Err("unrecognized typed parameter value")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort::NeverAbort;
    use crate::color::Rgba32F;
    use crate::param::ParamDescriptor;
    use crate::plugin::EffectDescriptor;

    #[derive(Debug)]
    struct GainPlugin;

    impl EffectPlugin for GainPlugin {
        fn descriptor(&self) -> EffectDescriptor {
            EffectDescriptor {
                identifier: "br.com.bulldog.complements.test.gain".to_owned(),
                label: "Test Gain".to_owned(),
                grouping: "Test".to_owned(),
                description: "Multiplies RGB by gain.".to_owned(),
                version_major: 1,
                version_minor: 0,
                context: EffectContext::Filter,
                params: vec![ParamDescriptor::double(
                    "gain",
                    "Gain",
                    "RGB multiplier",
                    1.0,
                    0.0,
                    4.0,
                )],
            }
        }

        fn render(
            &self,
            inputs: &RenderInputs<'_>,
            output: &mut LinearFrame,
            params: &ParamSet,
            _ctx: &RenderContext<'_>,
            _pool: &mut BufferPool,
        ) -> CoreResult<()> {
            let src = inputs.source.ok_or(CoreError::MissingInputClip("Source"))?;
            let gain = params.get_double("gain", 1.0, 0.0, 4.0) as f32;
            for (sp, dp) in src.pixels().iter().zip(output.pixels_mut().iter_mut()) {
                *dp = Rgba32F::new(sp.r * gain, sp.g * gain, sp.b * gain, sp.a);
            }
            Ok(())
        }
    }

    #[test]
    fn studio_stack_roundtrip_and_sequential_render() {
        let plugin = GainPlugin;
        let mut p1 = ParamSet::new();
        p1.insert("gain".to_owned(), ParamValue::Double(2.0));
        let mut p2 = ParamSet::new();
        p2.insert("gain".to_owned(), ParamValue::Double(1.5));

        let mut stack = StudioStack::new("Cinema Grade");
        stack
            .push_node(StudioStackNode::new(
                "br.com.bulldog.complements.test.gain",
                "Base Gain",
                p1,
            ))
            .expect("push node 1");
        stack
            .push_node(StudioStackNode::new(
                "br.com.bulldog.complements.test.gain",
                "Boost",
                p2,
            ))
            .expect("push node 2");

        let serialized = stack.to_text();
        let parsed = StudioStack::from_text(&serialized).expect("parse stack");
        assert_eq!(parsed, stack);

        let mut src = LinearFrame::try_new(8, 8).expect("alloc");
        src.pixels_mut().fill(Rgba32F::new(0.2, 0.3, 0.4, 1.0));
        let mut pool = BufferPool::new();
        let out = parsed
            .render_cpu(
                StudioRenderSource::single(&src),
                12.0,
                |id| {
                    if id == "br.com.bulldog.complements.test.gain" {
                        Some(&plugin as &dyn EffectPlugin)
                    } else {
                        None
                    }
                },
                &mut pool,
                &NeverAbort,
            )
            .expect("render stack");

        let px = out.get_pixel(4, 4).expect("pixel");
        assert!(
            (px.r - 0.6).abs() < 1e-4,
            "expected 0.2*2*1.5=0.6, got {}",
            px.r
        );
        assert!((px.b - 1.2).abs() < 1e-4);

        // Solo mode should only evaluate node 0 (gain 2.0).
        let mut solo_stack = parsed;
        if let Some(first) = solo_stack.nodes.first_mut() {
            first.solo = true;
        }
        let solo_out = solo_stack
            .render_cpu(
                StudioRenderSource::single(&src),
                12.0,
                |_| Some(&plugin as &dyn EffectPlugin),
                &mut pool,
                &NeverAbort,
            )
            .expect("render solo");
        let spx = solo_out.get_pixel(4, 4).expect("solo pixel");
        assert!((spx.r - 0.4).abs() < 1e-4);
    }

    #[test]
    fn studio_session_roundtrip_and_hostile_rejection() {
        let mut params = ParamSet::new();
        params.insert("center".to_owned(), ParamValue::Point2D([0.25, 0.75]));
        params.insert(
            "title".to_owned(),
            ParamValue::String("Line 1\nLine 2".to_owned()),
        );
        params.insert("tint".to_owned(), ParamValue::Rgba([0.9, 0.4, 0.2, 1.0]));

        let mut session = StudioSession::new(
            "sess-001",
            "br.com.bulldog.complements.tracker_man.poly_matte",
            "Hero Roto",
            42.5,
            &params,
        );
        session.source_preview_path = Some("plate_0042.ppm".to_owned());
        session.applied = true;

        let encoded = session.to_text();
        let decoded = StudioSession::from_text(&encoded).expect("decode session");
        assert_eq!(decoded, session);

        // Reject hostile / oversized / NaN payloads cleanly without panicking.
        assert!(StudioSession::from_text("bulldog_studio_session = 999\n").is_err());
        assert!(
            StudioSession::from_text(
                "bulldog_studio_session = 1\nsession_id = \"a\"\nplugin_id = \"b\"\nparam.x = double(NaN)\n"
            )
            .is_err()
        );
        let huge = "a".repeat(MAX_STUDIO_FILE_BYTES + 16);
        assert!(StudioSession::from_text(&huge).is_err());
    }

    #[test]
    fn split_comparison_blends_left_before_and_right_after() {
        let mut before = LinearFrame::try_new(20, 10).expect("before");
        before.pixels_mut().fill(Rgba32F::new(0.1, 0.1, 0.1, 1.0));
        let mut after = LinearFrame::try_new(20, 10).expect("after");
        after.pixels_mut().fill(Rgba32F::new(0.9, 0.9, 0.9, 1.0));

        let split = compose_split_comparison(&before, &after, 0.5).expect("split");
        assert!((split.get_pixel(2, 5).expect("left").r - 0.1).abs() < 1e-5);
        assert!((split.get_pixel(17, 5).expect("right").r - 0.9).abs() < 1e-5);
    }
}
