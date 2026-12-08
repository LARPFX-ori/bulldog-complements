//! Safe, zero-dependency declarative preset serialization and deserialization for
//! **Bulldog Complements** original factory and user presets (`AGENTS.md` §0.4, §1.1).

use std::collections::BTreeMap;

use crate::error::{CoreError, CoreResult};
use crate::math::safe_clamp_f64;
use crate::param::{MAX_PARAM_STRING_BYTES, ParamDescriptor, ParamKind, ParamSet, ParamValue};

/// Supported Bulldog Preset format version.
pub const PRESET_FORMAT_VERSION: u32 = 1;

/// Maximum serialized preset text size accepted by the parser (256 KiB, §0.4).
pub const MAX_PRESET_BYTES: usize = 256 * 1024;

/// Maximum number of parameter entries permitted in a single preset (§0.5).
pub const MAX_PRESET_PARAMS: usize = 256;

/// Declarative, versioned, panic-free preset targeting a specific Bulldog OpenFX plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectPreset {
    /// Format version (currently `1`).
    pub version: u32,
    /// Target OpenFX plugin identifier (`br.com.bulldog.complements.<suite>.<effect>`).
    pub plugin_id: String,
    /// Human-readable preset title.
    pub name: String,
    /// Optional author or category note.
    pub category: String,
    /// Parameter values stored in deterministic key order.
    pub values: BTreeMap<String, ParamValue>,
}

impl EffectPreset {
    /// Builds a preset from a plugin identifier, title, and evaluated [`ParamSet`].
    #[must_use]
    pub fn from_param_set(
        plugin_id: impl Into<String>,
        name: impl Into<String>,
        category: impl Into<String>,
        params: &ParamSet,
    ) -> Self {
        let mut values = BTreeMap::new();
        for (k, v) in params.iter() {
            if !matches!(v, ParamValue::Button) {
                values.insert(k.to_owned(), v.clone());
            }
        }
        Self {
            version: PRESET_FORMAT_VERSION,
            plugin_id: plugin_id.into(),
            name: name.into(),
            category: category.into(),
            values,
        }
    }

    /// Serializes this preset into the canonical human-readable Bulldog Preset v1 text format.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str("# Bulldog Complements Preset\n");
        out.push_str(&format!("bulldog_preset = {}\n", self.version));
        out.push_str(&format!("plugin_id = {}\n", escape_str(&self.plugin_id)));
        out.push_str(&format!("name = {}\n", escape_str(&self.name)));
        if !self.category.is_empty() {
            out.push_str(&format!("category = {}\n", escape_str(&self.category)));
        }
        for (key, val) in &self.values {
            match val {
                ParamValue::Double(v) if v.is_finite() => {
                    out.push_str(&format!("param.{key} = double({v})\n"));
                }
                ParamValue::Int(v) => {
                    out.push_str(&format!("param.{key} = int({v})\n"));
                }
                ParamValue::Bool(v) => {
                    out.push_str(&format!("param.{key} = bool({v})\n"));
                }
                ParamValue::Choice(v) => {
                    out.push_str(&format!("param.{key} = choice({v})\n"));
                }
                ParamValue::Rgba([r, g, b, a])
                    if r.is_finite() && g.is_finite() && b.is_finite() && a.is_finite() =>
                {
                    out.push_str(&format!("param.{key} = rgba({r}, {g}, {b}, {a})\n"));
                }
                ParamValue::Point2D([x, y]) if x.is_finite() && y.is_finite() => {
                    out.push_str(&format!("param.{key} = point2d({x}, {y})\n"));
                }
                ParamValue::String(s) => {
                    out.push_str(&format!("param.{key} = string({})\n", escape_str(s)));
                }
                _ => {}
            }
        }
        out
    }

    /// Parses and validates a Bulldog Preset v1 text document safely without panicking.
    pub fn from_text(input: &str) -> CoreResult<Self> {
        if input.len() > MAX_PRESET_BYTES {
            return Err(CoreError::InvalidParameter(format!(
                "preset size {} exceeds limit {MAX_PRESET_BYTES}",
                input.len()
            )));
        }

        let mut version: Option<u32> = None;
        let mut plugin_id: Option<String> = None;
        let mut name: Option<String> = None;
        let mut category = String::new();
        let mut values = BTreeMap::new();

        for (line_idx, raw_line) in input.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((raw_k, raw_v)) = line.split_once('=') else {
                return Err(CoreError::InvalidParameter(format!(
                    "preset line {}: missing '=' separator",
                    line_idx + 1
                )));
            };
            let key = raw_k.trim();
            let val = raw_v.trim();

            if key == "bulldog_preset" {
                let parsed = val.parse::<u32>().map_err(|_| {
                    CoreError::InvalidParameter(format!(
                        "preset line {}: invalid version '{val}'",
                        line_idx + 1
                    ))
                })?;
                if parsed != PRESET_FORMAT_VERSION {
                    return Err(CoreError::InvalidParameter(format!(
                        "unsupported preset version {parsed} (expected {PRESET_FORMAT_VERSION})"
                    )));
                }
                version = Some(parsed);
            } else if key == "plugin_id" {
                let s = unescape_str(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!("preset line {}: {msg}", line_idx + 1))
                })?;
                plugin_id = Some(s);
            } else if key == "name" {
                let s = unescape_str(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!("preset line {}: {msg}", line_idx + 1))
                })?;
                name = Some(s);
            } else if key == "category" {
                category = unescape_str(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!("preset line {}: {msg}", line_idx + 1))
                })?;
            } else if let Some(param_name) = key.strip_prefix("param.") {
                if param_name.is_empty() {
                    return Err(CoreError::InvalidParameter(format!(
                        "preset line {}: empty parameter name",
                        line_idx + 1
                    )));
                }
                if values.len() >= MAX_PRESET_PARAMS {
                    return Err(CoreError::InvalidParameter(format!(
                        "preset exceeds maximum parameter count ({MAX_PRESET_PARAMS})"
                    )));
                }
                let parsed_val = parse_typed_value(val).map_err(|msg| {
                    CoreError::InvalidParameter(format!(
                        "preset line {} ('{param_name}'): {msg}",
                        line_idx + 1
                    ))
                })?;
                values.insert(param_name.to_owned(), parsed_val);
            } else {
                return Err(CoreError::InvalidParameter(format!(
                    "preset line {}: unknown key '{key}'",
                    line_idx + 1
                )));
            }
        }

        let Some(version) = version else {
            return Err(CoreError::InvalidParameter(
                "preset missing required 'bulldog_preset' header".to_owned(),
            ));
        };
        let Some(plugin_id) = plugin_id.filter(|s| !s.trim().is_empty()) else {
            return Err(CoreError::InvalidParameter(
                "preset missing required non-empty 'plugin_id'".to_owned(),
            ));
        };
        let Some(name) = name.filter(|s| !s.trim().is_empty()) else {
            return Err(CoreError::InvalidParameter(
                "preset missing required non-empty 'name'".to_owned(),
            ));
        };

        Ok(Self {
            version,
            plugin_id,
            name,
            category,
            values,
        })
    }

    /// Applies this preset safely onto `descriptors`, filling omitted parameters with defaults
    /// and clamping every loaded value within its declared bounds.
    #[must_use]
    pub fn apply_to(&self, descriptors: &[ParamDescriptor]) -> ParamSet {
        let mut set = ParamSet::defaults_from(descriptors);
        for desc in descriptors {
            let Some(raw) = self.values.get(&desc.name) else {
                continue;
            };
            match (&desc.kind, raw) {
                (ParamKind::Double { min, max, .. }, ParamValue::Double(v)) if v.is_finite() => {
                    set.insert(
                        desc.name.clone(),
                        ParamValue::Double(safe_clamp_f64(*v, *min, *max)),
                    );
                }
                (ParamKind::Int { min, max, .. }, ParamValue::Int(v)) => {
                    let (lo, hi) = if min <= max {
                        (*min, *max)
                    } else {
                        (*max, *min)
                    };
                    set.insert(desc.name.clone(), ParamValue::Int((*v).clamp(lo, hi)));
                }
                (ParamKind::Bool { .. }, ParamValue::Bool(v)) => {
                    set.insert(desc.name.clone(), ParamValue::Bool(*v));
                }
                (ParamKind::Choice { options, .. }, ParamValue::Choice(v))
                    if !options.is_empty() =>
                {
                    let idx = (*v).min(options.len() - 1);
                    set.insert(desc.name.clone(), ParamValue::Choice(idx));
                }
                (ParamKind::Rgba { .. }, ParamValue::Rgba([r, g, b, a])) => {
                    set.insert(
                        desc.name.clone(),
                        ParamValue::Rgba([
                            safe_clamp_f64(*r, 0.0, 1.0),
                            safe_clamp_f64(*g, 0.0, 1.0),
                            safe_clamp_f64(*b, 0.0, 1.0),
                            safe_clamp_f64(*a, 0.0, 1.0),
                        ]),
                    );
                }
                (ParamKind::Point2D { min, max, .. }, ParamValue::Point2D([x, y])) => {
                    set.insert(
                        desc.name.clone(),
                        ParamValue::Point2D([
                            safe_clamp_f64(*x, min[0], max[0]),
                            safe_clamp_f64(*y, min[1], max[1]),
                        ]),
                    );
                }
                (ParamKind::String { .. }, ParamValue::String(s))
                    if s.len() <= MAX_PARAM_STRING_BYTES =>
                {
                    set.insert(desc.name.clone(), ParamValue::String(s.clone()));
                }
                _ => {}
            }
        }
        set
    }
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
