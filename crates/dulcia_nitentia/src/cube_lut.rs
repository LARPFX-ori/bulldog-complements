//! Safe `.cube` (1D / 3D) LUT parser and tetrahedral color interpolator.
//!
//! Strictly loads user-supplied `.cube` files with bounded I/O and allocation limits.
//! Zero external or commercial LUT assets are bundled.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use bulldog_core::{
    BufferPool, ColorSpace, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin,
    IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f32,
};

/// OpenFX identifier for the Dulcia Nitentia Cube LUT effect.
pub const CUBE_LUT_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.cube_lut";

/// Hard upper bound on `.cube` file size read from disk (16 MiB, §0.4).
pub const MAX_CUBE_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Hard upper bound on 1D LUT sample count (§0.5).
pub const MAX_LUT_1D_SIZE: usize = 65_536;
/// Hard upper bound on 3D LUT cube edge dimension (65³ = 274,625 entries, §0.5).
pub const MAX_LUT_3D_SIZE: usize = 65;

const LUT_SPACES: [&str; 2] = ["sRGB (Display)", "Linear"];

/// Parsed 1D or 3D `.cube` lookup table.
#[derive(Debug, Clone, PartialEq)]
pub enum CubeLut {
    /// Per-channel 1D transfer table (`entries.len() == size`).
    Lut1D {
        /// Optional title from the `TITLE` directive.
        title: String,
        /// Input domain minimum `[r, g, b]`.
        domain_min: [f32; 3],
        /// Input domain maximum `[r, g, b]`.
        domain_max: [f32; 3],
        /// Table entries `[r, g, b]` indexed by sample position `0..size`.
        entries: Vec<[f32; 3]>,
    },
    /// 3D color cube (`entries.len() == size^3`, ordered with R varying fastest, then G, then B).
    Lut3D {
        /// Optional title from the `TITLE` directive.
        title: String,
        /// Cube dimension along each axis (`2..=MAX_LUT_3D_SIZE`).
        size: usize,
        /// Input domain minimum `[r, g, b]`.
        domain_min: [f32; 3],
        /// Input domain maximum `[r, g, b]`.
        domain_max: [f32; 3],
        /// Flattened RGB lattice indexed as `r + size * (g + size * b)`.
        entries: Vec<[f32; 3]>,
    },
}

/// Errors returned while reading or parsing a `.cube` LUT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CubeLutError {
    /// File could not be opened or read.
    Io(String),
    /// File exceeded `MAX_CUBE_FILE_BYTES`.
    FileTooLarge,
    /// Missing or invalid `LUT_1D_SIZE` / `LUT_3D_SIZE`.
    InvalidSize,
    /// Conflicting 1D and 3D size directives in the same file.
    ConflictingDimensions,
    /// Invalid `DOMAIN_MIN` / `DOMAIN_MAX` range.
    InvalidDomain,
    /// Malformed numeric entry or non-finite value.
    InvalidEntry(usize),
    /// Actual RGB row count did not match the declared LUT size.
    EntryCountMismatch {
        /// Expected number of RGB triplets.
        expected: usize,
        /// Number of triplets parsed.
        found: usize,
    },
}

impl CubeLut {
    /// Parses a `.cube` LUT from UTF-8 text without panicking on hostile inputs.
    pub fn parse_str(text: &str) -> Result<Self, CubeLutError> {
        let mut title = String::new();
        let mut domain_min = [0.0_f32; 3];
        let mut domain_max = [1.0_f32; 3];
        let mut size_1d: Option<usize> = None;
        let mut size_3d: Option<usize> = None;
        let mut entries: Vec<[f32; 3]> = Vec::new();
        let mut max_entries: usize = MAX_LUT_3D_SIZE * MAX_LUT_3D_SIZE * MAX_LUT_3D_SIZE;

        for (line_idx, raw_line) in text.lines().enumerate() {
            let line = raw_line
                .split('#')
                .next()
                .map(str::trim)
                .unwrap_or_default();
            if line.is_empty() {
                continue;
            }

            if let Some(rest) = line.strip_prefix("TITLE")
                && rest.starts_with(char::is_whitespace)
            {
                title = rest.trim().trim_matches('"').to_owned();
                continue;
            }

            let mut parts = line.split_whitespace();
            let Some(first) = parts.next() else {
                continue;
            };

            match first {
                "LUT_1D_SIZE" => {
                    if size_3d.is_some() {
                        return Err(CubeLutError::ConflictingDimensions);
                    }
                    let Some(val) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
                        return Err(CubeLutError::InvalidSize);
                    };
                    if !(2..=MAX_LUT_1D_SIZE).contains(&val) {
                        return Err(CubeLutError::InvalidSize);
                    }
                    size_1d = Some(val);
                    max_entries = val;
                    entries.reserve(val.min(4096));
                }
                "LUT_3D_SIZE" => {
                    if size_1d.is_some() {
                        return Err(CubeLutError::ConflictingDimensions);
                    }
                    let Some(val) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
                        return Err(CubeLutError::InvalidSize);
                    };
                    if !(2..=MAX_LUT_3D_SIZE).contains(&val) {
                        return Err(CubeLutError::InvalidSize);
                    }
                    let total = val
                        .checked_mul(val)
                        .and_then(|v| v.checked_mul(val))
                        .ok_or(CubeLutError::InvalidSize)?;
                    size_3d = Some(val);
                    max_entries = total;
                    entries.reserve(total.min(35_937));
                }
                "DOMAIN_MIN" => {
                    domain_min = parse_rgb_triplet(parts, line_idx + 1)?;
                }
                "DOMAIN_MAX" => {
                    domain_max = parse_rgb_triplet(parts, line_idx + 1)?;
                }
                "LUT_1D_INPUT_RANGE" | "LUT_3D_INPUT_RANGE" => {
                    // Optional Resolve-style 2-float range directive.
                    let Some(lo) = parts
                        .next()
                        .and_then(|s| s.parse::<f32>().ok())
                        .filter(|v| v.is_finite())
                    else {
                        return Err(CubeLutError::InvalidDomain);
                    };
                    let Some(hi) = parts
                        .next()
                        .and_then(|s| s.parse::<f32>().ok())
                        .filter(|v| v.is_finite())
                    else {
                        return Err(CubeLutError::InvalidDomain);
                    };
                    domain_min = [lo, lo, lo];
                    domain_max = [hi, hi, hi];
                }
                _ => {
                    // Data row: `r g b`
                    let Ok(r) = first.parse::<f32>() else {
                        return Err(CubeLutError::InvalidEntry(line_idx + 1));
                    };
                    let Some(g) = parts.next().and_then(|s| s.parse::<f32>().ok()) else {
                        return Err(CubeLutError::InvalidEntry(line_idx + 1));
                    };
                    let Some(b) = parts.next().and_then(|s| s.parse::<f32>().ok()) else {
                        return Err(CubeLutError::InvalidEntry(line_idx + 1));
                    };
                    if !r.is_finite() || !g.is_finite() || !b.is_finite() {
                        return Err(CubeLutError::InvalidEntry(line_idx + 1));
                    }
                    if entries.len() >= max_entries {
                        return Err(CubeLutError::EntryCountMismatch {
                            expected: max_entries,
                            found: entries.len().saturating_add(1),
                        });
                    }
                    entries.push([r, g, b]);
                }
            }
        }

        for (dmin, dmax) in domain_min.iter().zip(domain_max.iter()) {
            if !dmin.is_finite() || !dmax.is_finite() || *dmax <= *dmin + 1e-7 {
                return Err(CubeLutError::InvalidDomain);
            }
        }

        if let Some(n) = size_3d {
            let expected = n * n * n;
            if entries.len() != expected {
                return Err(CubeLutError::EntryCountMismatch {
                    expected,
                    found: entries.len(),
                });
            }
            Ok(Self::Lut3D {
                title,
                size: n,
                domain_min,
                domain_max,
                entries,
            })
        } else if let Some(n) = size_1d {
            if entries.len() != n {
                return Err(CubeLutError::EntryCountMismatch {
                    expected: n,
                    found: entries.len(),
                });
            }
            Ok(Self::Lut1D {
                title,
                domain_min,
                domain_max,
                entries,
            })
        } else {
            Err(CubeLutError::InvalidSize)
        }
    }

    /// Reads and parses a `.cube` file from disk, enforcing `MAX_CUBE_FILE_BYTES`.
    pub fn from_file(path: &Path) -> Result<Self, CubeLutError> {
        let file = File::open(path).map_err(|e| CubeLutError::Io(e.to_string()))?;
        let mut buf = Vec::new();
        let mut limited = file.take(MAX_CUBE_FILE_BYTES.saturating_add(1));
        limited
            .read_to_end(&mut buf)
            .map_err(|e| CubeLutError::Io(e.to_string()))?;
        if (buf.len() as u64) > MAX_CUBE_FILE_BYTES {
            return Err(CubeLutError::FileTooLarge);
        }
        let text = String::from_utf8(buf).map_err(|e| CubeLutError::Io(e.to_string()))?;
        Self::parse_str(&text)
    }

    /// Evaluates the LUT for an RGB triplet using linear (1D) or exact tetrahedral (3D) interpolation.
    #[inline]
    #[must_use]
    pub fn evaluate_rgb(&self, rgb: [f32; 3]) -> [f32; 3] {
        match self {
            Self::Lut1D {
                domain_min,
                domain_max,
                entries,
                ..
            } => {
                let last = entries.len().saturating_sub(1);
                if last == 0 {
                    return rgb;
                }
                let max_idx = last as f32;
                let mut out = [0.0_f32; 3];
                for (((o, &val), (&dmin, &dmax)), ch) in out
                    .iter_mut()
                    .zip(rgb.iter())
                    .zip(domain_min.iter().zip(domain_max.iter()))
                    .zip([0usize, 1, 2])
                {
                    let norm = safe_clamp_f32(
                        safe_div_f32(sanitize_f32(val, 0.0) - dmin, dmax - dmin, 0.0),
                        0.0,
                        1.0,
                    );
                    let pos = norm * max_idx;
                    let i0 = (pos.floor() as usize).min(last);
                    let i1 = i0.saturating_add(1).min(last);
                    let t = pos - i0 as f32;
                    let v0 = entries
                        .get(i0)
                        .and_then(|e| e.get(ch))
                        .copied()
                        .unwrap_or(val);
                    let v1 = entries
                        .get(i1)
                        .and_then(|e| e.get(ch))
                        .copied()
                        .unwrap_or(val);
                    *o = sanitize_f32(v0 + (v1 - v0) * t, 0.0);
                }
                out
            }
            Self::Lut3D {
                size,
                domain_min,
                domain_max,
                entries,
                ..
            } => {
                let n = *size;
                let last = n.saturating_sub(1);
                if last == 0 {
                    return rgb;
                }
                let max_idx = last as f32;
                let nr = safe_clamp_f32(
                    safe_div_f32(
                        sanitize_f32(rgb[0], 0.0) - domain_min[0],
                        domain_max[0] - domain_min[0],
                        0.0,
                    ),
                    0.0,
                    1.0,
                ) * max_idx;
                let ng = safe_clamp_f32(
                    safe_div_f32(
                        sanitize_f32(rgb[1], 0.0) - domain_min[1],
                        domain_max[1] - domain_min[1],
                        0.0,
                    ),
                    0.0,
                    1.0,
                ) * max_idx;
                let nb = safe_clamp_f32(
                    safe_div_f32(
                        sanitize_f32(rgb[2], 0.0) - domain_min[2],
                        domain_max[2] - domain_min[2],
                        0.0,
                    ),
                    0.0,
                    1.0,
                ) * max_idx;

                let r0 = (nr.floor() as usize).min(last);
                let g0 = (ng.floor() as usize).min(last);
                let b0 = (nb.floor() as usize).min(last);
                let r1 = r0.saturating_add(1).min(last);
                let g1 = g0.saturating_add(1).min(last);
                let b1 = b0.saturating_add(1).min(last);

                let fr = nr - r0 as f32;
                let fg = ng - g0 as f32;
                let fb = nb - b0 as f32;

                let sample = |ri: usize, gi: usize, bi: usize| -> [f32; 3] {
                    let idx = ri + n * (gi + n * bi);
                    entries.get(idx).copied().unwrap_or(rgb)
                };

                let c000 = sample(r0, g0, b0);
                let c111 = sample(r1, g1, b1);

                // Exact 6-tetrahedron decomposition of the unit cube.
                let (c_a, c_b, w0, wa, wb, w1) = if fr >= fg {
                    if fg >= fb {
                        (
                            sample(r1, g0, b0),
                            sample(r1, g1, b0),
                            1.0 - fr,
                            fr - fg,
                            fg - fb,
                            fb,
                        )
                    } else if fr >= fb {
                        (
                            sample(r1, g0, b0),
                            sample(r1, g0, b1),
                            1.0 - fr,
                            fr - fb,
                            fb - fg,
                            fg,
                        )
                    } else {
                        (
                            sample(r0, g0, b1),
                            sample(r1, g0, b1),
                            1.0 - fb,
                            fb - fr,
                            fr - fg,
                            fg,
                        )
                    }
                } else if fb > fg {
                    (
                        sample(r0, g0, b1),
                        sample(r0, g1, b1),
                        1.0 - fb,
                        fb - fg,
                        fg - fr,
                        fr,
                    )
                } else if fb > fr {
                    (
                        sample(r0, g1, b0),
                        sample(r0, g1, b1),
                        1.0 - fg,
                        fg - fb,
                        fb - fr,
                        fr,
                    )
                } else {
                    (
                        sample(r0, g1, b0),
                        sample(r1, g1, b0),
                        1.0 - fg,
                        fg - fr,
                        fr - fb,
                        fb,
                    )
                };

                [
                    sanitize_f32(w0 * c000[0] + wa * c_a[0] + wb * c_b[0] + w1 * c111[0], 0.0),
                    sanitize_f32(w0 * c000[1] + wa * c_a[1] + wb * c_b[1] + w1 * c111[1], 0.0),
                    sanitize_f32(w0 * c000[2] + wa * c_a[2] + wb * c_b[2] + w1 * c111[2], 0.0),
                ]
            }
        }
    }

    /// Applies the LUT to one straight-alpha linear pixel with optional sRGB display encoding.
    #[inline]
    #[must_use]
    pub fn apply_pixel(&self, px: Rgba32F, srgb_space: bool, mix: f32) -> Rgba32F {
        let p = px.sanitized();
        if p.a <= 1e-6 {
            return Rgba32F::TRANSPARENT;
        }
        let graded = if srgb_space {
            let enc = p.from_linear(ColorSpace::Srgb);
            let mapped = self.evaluate_rgb([enc.r, enc.g, enc.b]);
            Rgba32F::new(mapped[0], mapped[1], mapped[2], p.a).to_linear(ColorSpace::Srgb)
        } else {
            let mapped = self.evaluate_rgb([p.r, p.g, p.b]);
            Rgba32F::new(
                mapped[0].max(0.0),
                mapped[1].max(0.0),
                mapped[2].max(0.0),
                p.a,
            )
        };
        p.lerp(graded, mix)
    }
}

fn parse_rgb_triplet<'a>(
    mut parts: impl Iterator<Item = &'a str>,
    line_num: usize,
) -> Result<[f32; 3], CubeLutError> {
    let Some(r) = parts.next().and_then(|s| s.parse::<f32>().ok()) else {
        return Err(CubeLutError::InvalidEntry(line_num));
    };
    let Some(g) = parts.next().and_then(|s| s.parse::<f32>().ok()) else {
        return Err(CubeLutError::InvalidEntry(line_num));
    };
    let Some(b) = parts.next().and_then(|s| s.parse::<f32>().ok()) else {
        return Err(CubeLutError::InvalidEntry(line_num));
    };
    if !r.is_finite() || !g.is_finite() || !b.is_finite() {
        return Err(CubeLutError::InvalidEntry(line_num));
    }
    Ok([r, g, b])
}

#[derive(Debug, Clone)]
struct CachedLutEntry {
    path: String,
    file_len: u64,
    modified: Option<SystemTime>,
    lut: Option<Arc<CubeLut>>,
}

/// Safe `.cube` 1D/3D LUT color grading effect with tetrahedral interpolation and file caching.
#[derive(Debug, Default)]
pub struct CubeLutEffect {
    cache: Mutex<Option<CachedLutEntry>>,
}

impl CubeLutEffect {
    fn load_cached(&self, path_str: &str) -> Option<Arc<CubeLut>> {
        let trimmed = path_str.trim();
        if trimmed.is_empty() {
            return None;
        }
        let path = Path::new(trimmed);
        let Ok(meta) = std::fs::metadata(path) else {
            return None;
        };
        if !meta.is_file() || meta.len() > MAX_CUBE_FILE_BYTES {
            return None;
        }
        let file_len = meta.len();
        let modified = meta.modified().ok();

        {
            let guard = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = guard.as_ref()
                && entry.path == trimmed
                && entry.file_len == file_len
                && entry.modified == modified
            {
                return entry.lut.clone();
            }
        }

        let parsed = CubeLut::from_file(path).ok().map(Arc::new);
        let mut guard = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some(CachedLutEntry {
            path: trimmed.to_owned(),
            file_len,
            modified,
            lut: parsed.clone(),
        });
        parsed
    }
}

impl EffectPlugin for CubeLutEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CUBE_LUT_ID.to_owned(),
            label: "Bulldog Cube LUT".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Applies user-supplied 1D or 3D .cube LUT files using exact tetrahedral interpolation in linear or sRGB space.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::file_path(
                    "lut_path",
                    "LUT File (.cube)",
                    "Path to a user-supplied 1D or 3D .cube lookup table file",
                    "",
                ),
                ParamDescriptor::choice(
                    "input_space",
                    "LUT Color Space",
                    "Encoding expected by the .cube LUT (sRGB for display LUTs, Linear for scene-referred LUTs)",
                    0,
                    &LUT_SPACES,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original image (0.0) and LUT output (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let path = params.get_string("lut_path", "");
        if mix <= 1e-6 || path.trim().is_empty() {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn render(
        &self,
        inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        _pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        let path = params.get_string("lut_path", "");
        let srgb_space = params.get_choice("input_space", 0, LUT_SPACES.len()) == 0;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        if mix <= 1e-6 {
            return output.copy_from(src);
        }
        let Some(lut) = self.load_cached(path) else {
            // Safe pass-through on missing, unreadable, or malformed LUT files (§0.1).
            return output.copy_from(src);
        };

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    *o = lut.apply_pixel(*s, srgb_space, mix);
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, NeverAbort, ParamValue, PreMultiplication, RectD, RectI};

    use super::*;

    fn sample_3d_swap_rb_cube() -> String {
        // 2x2x2 cube that swaps Red and Blue channels (R fastest, then G, then B).
        let mut s = String::from(
            "# Synthetic test LUT\nTITLE \"Swap RB\"\nDOMAIN_MIN 0.0 0.0 0.0\nDOMAIN_MAX 1.0 1.0 1.0\nLUT_3D_SIZE 2\n",
        );
        for bi in 0..2 {
            for gi in 0..2 {
                for ri in 0..2 {
                    let r = ri as f32;
                    let g = gi as f32;
                    let b = bi as f32;
                    s.push_str(&format!("{b:.4} {g:.4} {r:.4}\n"));
                }
            }
        }
        s
    }

    #[test]
    fn cube_lut_3d_tetrahedral_1d_and_hostile_inputs() {
        let lut3d = CubeLut::parse_str(&sample_3d_swap_rb_cube()).unwrap();
        let out = lut3d.evaluate_rgb([0.8, 0.3, 0.1]);
        assert!((out[0] - 0.1).abs() < 1e-5, "{out:?}");
        assert!((out[1] - 0.3).abs() < 1e-5, "{out:?}");
        assert!((out[2] - 0.8).abs() < 1e-5, "{out:?}");

        let lut1d =
            CubeLut::parse_str("LUT_1D_SIZE 3\n0.0 0.0 0.0\n0.25 0.5 0.75\n1.0 1.0 1.0\n").unwrap();
        let mid = lut1d.evaluate_rgb([0.5, 0.5, 0.5]);
        assert!((mid[0] - 0.25).abs() < 1e-5);
        assert!((mid[1] - 0.5).abs() < 1e-5);
        assert!((mid[2] - 0.75).abs() < 1e-5);

        // Hostile inputs never panic.
        assert!(CubeLut::parse_str("").is_err());
        assert!(CubeLut::parse_str("LUT_3D_SIZE 999999\n").is_err());
        assert!(CubeLut::parse_str("LUT_1D_SIZE 2\nNaN 0 0\n1 1 1\n").is_err());
        assert!(
            CubeLut::parse_str("DOMAIN_MIN 1 1 1\nDOMAIN_MAX 0 0 0\nLUT_1D_SIZE 2\n0 0 0\n1 1 1\n")
                .is_err()
        );
    }

    #[test]
    fn cube_lut_effect_loads_file_and_passes_through_when_missing() {
        let effect = CubeLutEffect::default();
        let defaults = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(
            effect.is_identity(&defaults, 0.0),
            Some(IdentityClip::Source)
        );

        let temp_path = std::env::temp_dir().join("bulldog_test_swap_rb.cube");
        std::fs::write(&temp_path, sample_3d_swap_rb_cube()).unwrap();

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(4, 4).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.8, 0.2, 0.1, 1.0));
        src.set_pixel(0, 0, Rgba32F::TRANSPARENT);

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 4, 4),
            rod: RectD::new(0.0, 0.0, 4.0, 4.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        let mut params = defaults.clone();
        params.insert(
            "lut_path",
            ParamValue::String(temp_path.to_string_lossy().into_owned()),
        );
        params.insert("input_space", ParamValue::Choice(1)); // Linear
        assert_eq!(effect.is_identity(&params, 0.0), None);
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        let graded = out.get_pixel(2, 2).unwrap();
        assert!((graded.r - 0.1).abs() < 1e-4, "{graded:?}");
        assert!((graded.g - 0.2).abs() < 1e-4, "{graded:?}");
        assert!((graded.b - 0.8).abs() < 1e-4, "{graded:?}");
        assert_eq!(out.get_pixel(0, 0).unwrap(), Rgba32F::TRANSPARENT);

        // Missing path falls back cleanly to pass-through.
        params.insert(
            "lut_path",
            ParamValue::String("Z:/nonexistent/bulldog_missing.cube".to_owned()),
        );
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        assert_eq!(
            out.get_pixel(2, 2).unwrap(),
            Rgba32F::new(0.8, 0.2, 0.1, 1.0)
        );

        let _ = std::fs::remove_file(&temp_path);
    }
}
