//! Resolution-independent multi-line title & credits generator supporting both a
//! built-in analytical SDF geometric vector typeface and user-supplied `.ttf`/`.otf` fonts via `ab_glyph`.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Text Title generator/overlay plugin.
pub const TEXT_TITLE_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.text_title";

/// Hard upper bound on user font file size read from disk (16 MiB, §0.4).
pub const MAX_FONT_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Hard cap on rendered lines per frame (§0.5).
const MAX_TEXT_LINES: usize = 32;
/// Hard cap on rendered glyphs per line (§0.5).
const MAX_CHARS_PER_LINE: usize = 128;

const ALIGNMENTS: [&str; 3] = ["Center", "Left", "Right"];
const DEFAULT_FILL_COLOR: [f64; 4] = [1.0, 1.0, 1.0, 1.0];
const DEFAULT_OUTLINE_COLOR: [f64; 4] = [0.0, 0.0, 0.0, 1.0];

type Seg = (f32, f32, f32, f32);

/// Clean-room original geometric vector segments in `[0..1] x [0..1]` cell space
/// (`y = 0` baseline, `y = 1` cap height).
pub(crate) fn vector_glyph_segments(ch: char) -> &'static [Seg] {
    match ch.to_ascii_uppercase() {
        'A' => &[
            (0.08, 0.0, 0.5, 1.0),
            (0.92, 0.0, 0.5, 1.0),
            (0.24, 0.36, 0.76, 0.36),
        ],
        'B' => &[
            (0.14, 0.0, 0.14, 1.0),
            (0.14, 1.0, 0.68, 1.0),
            (0.68, 1.0, 0.84, 0.86),
            (0.84, 0.86, 0.84, 0.64),
            (0.84, 0.64, 0.68, 0.52),
            (0.14, 0.52, 0.72, 0.52),
            (0.72, 0.52, 0.88, 0.38),
            (0.88, 0.38, 0.88, 0.14),
            (0.88, 0.14, 0.72, 0.0),
            (0.72, 0.0, 0.14, 0.0),
        ],
        'C' => &[
            (0.86, 0.84, 0.68, 1.0),
            (0.68, 1.0, 0.32, 1.0),
            (0.32, 1.0, 0.14, 0.82),
            (0.14, 0.82, 0.14, 0.18),
            (0.14, 0.18, 0.32, 0.0),
            (0.32, 0.0, 0.68, 0.0),
            (0.68, 0.0, 0.86, 0.16),
        ],
        'D' => &[
            (0.14, 0.0, 0.14, 1.0),
            (0.14, 1.0, 0.62, 1.0),
            (0.62, 1.0, 0.86, 0.76),
            (0.86, 0.76, 0.86, 0.24),
            (0.86, 0.24, 0.62, 0.0),
            (0.62, 0.0, 0.14, 0.0),
        ],
        'E' => &[
            (0.16, 0.0, 0.16, 1.0),
            (0.16, 1.0, 0.84, 1.0),
            (0.16, 0.52, 0.72, 0.52),
            (0.16, 0.0, 0.84, 0.0),
        ],
        'F' => &[
            (0.16, 0.0, 0.16, 1.0),
            (0.16, 1.0, 0.84, 1.0),
            (0.16, 0.52, 0.72, 0.52),
        ],
        'G' => &[
            (0.86, 0.84, 0.68, 1.0),
            (0.68, 1.0, 0.32, 1.0),
            (0.32, 1.0, 0.14, 0.82),
            (0.14, 0.82, 0.14, 0.18),
            (0.14, 0.18, 0.32, 0.0),
            (0.32, 0.0, 0.72, 0.0),
            (0.72, 0.0, 0.86, 0.16),
            (0.86, 0.16, 0.86, 0.48),
            (0.86, 0.48, 0.54, 0.48),
        ],
        'H' => &[
            (0.14, 0.0, 0.14, 1.0),
            (0.86, 0.0, 0.86, 1.0),
            (0.14, 0.52, 0.86, 0.52),
        ],
        'I' => &[
            (0.5, 0.0, 0.5, 1.0),
            (0.28, 1.0, 0.72, 1.0),
            (0.28, 0.0, 0.72, 0.0),
        ],
        'J' => &[
            (0.76, 1.0, 0.76, 0.22),
            (0.76, 0.22, 0.58, 0.0),
            (0.58, 0.0, 0.32, 0.0),
            (0.32, 0.0, 0.16, 0.18),
        ],
        'K' => &[
            (0.16, 0.0, 0.16, 1.0),
            (0.84, 1.0, 0.16, 0.44),
            (0.34, 0.58, 0.86, 0.0),
        ],
        'L' => &[(0.18, 1.0, 0.18, 0.0), (0.18, 0.0, 0.84, 0.0)],
        'M' => &[
            (0.1, 0.0, 0.1, 1.0),
            (0.1, 1.0, 0.5, 0.35),
            (0.5, 0.35, 0.9, 1.0),
            (0.9, 1.0, 0.9, 0.0),
        ],
        'N' => &[
            (0.14, 0.0, 0.14, 1.0),
            (0.14, 1.0, 0.86, 0.0),
            (0.86, 0.0, 0.86, 1.0),
        ],
        'O' => &[
            (0.32, 1.0, 0.68, 1.0),
            (0.68, 1.0, 0.86, 0.82),
            (0.86, 0.82, 0.86, 0.18),
            (0.86, 0.18, 0.68, 0.0),
            (0.68, 0.0, 0.32, 0.0),
            (0.32, 0.0, 0.14, 0.18),
            (0.14, 0.18, 0.14, 0.82),
            (0.14, 0.82, 0.32, 1.0),
        ],
        'P' => &[
            (0.16, 0.0, 0.16, 1.0),
            (0.16, 1.0, 0.7, 1.0),
            (0.7, 1.0, 0.86, 0.84),
            (0.86, 0.84, 0.86, 0.62),
            (0.86, 0.62, 0.7, 0.48),
            (0.7, 0.48, 0.16, 0.48),
        ],
        'Q' => &[
            (0.32, 1.0, 0.68, 1.0),
            (0.68, 1.0, 0.86, 0.82),
            (0.86, 0.82, 0.86, 0.18),
            (0.86, 0.18, 0.68, 0.0),
            (0.68, 0.0, 0.32, 0.0),
            (0.32, 0.0, 0.14, 0.18),
            (0.14, 0.18, 0.14, 0.82),
            (0.14, 0.82, 0.32, 1.0),
            (0.56, 0.24, 0.9, -0.04),
        ],
        'R' => &[
            (0.16, 0.0, 0.16, 1.0),
            (0.16, 1.0, 0.7, 1.0),
            (0.7, 1.0, 0.86, 0.84),
            (0.86, 0.84, 0.86, 0.64),
            (0.86, 0.64, 0.7, 0.5),
            (0.7, 0.5, 0.16, 0.5),
            (0.54, 0.5, 0.88, 0.0),
        ],
        'S' => &[
            (0.84, 0.86, 0.68, 1.0),
            (0.68, 1.0, 0.3, 1.0),
            (0.3, 1.0, 0.14, 0.84),
            (0.14, 0.84, 0.14, 0.66),
            (0.14, 0.66, 0.3, 0.54),
            (0.3, 0.54, 0.7, 0.46),
            (0.7, 0.46, 0.86, 0.32),
            (0.86, 0.32, 0.86, 0.14),
            (0.86, 0.14, 0.7, 0.0),
            (0.7, 0.0, 0.3, 0.0),
            (0.3, 0.0, 0.14, 0.14),
        ],
        'T' => &[(0.08, 1.0, 0.92, 1.0), (0.5, 1.0, 0.5, 0.0)],
        'U' => &[
            (0.14, 1.0, 0.14, 0.2),
            (0.14, 0.2, 0.32, 0.0),
            (0.32, 0.0, 0.68, 0.0),
            (0.68, 0.0, 0.86, 0.2),
            (0.86, 0.2, 0.86, 1.0),
        ],
        'V' => &[(0.1, 1.0, 0.5, 0.0), (0.5, 0.0, 0.9, 1.0)],
        'W' => &[
            (0.08, 1.0, 0.28, 0.0),
            (0.28, 0.0, 0.5, 0.58),
            (0.5, 0.58, 0.72, 0.0),
            (0.72, 0.0, 0.92, 1.0),
        ],
        'X' => &[(0.12, 1.0, 0.88, 0.0), (0.88, 1.0, 0.12, 0.0)],
        'Y' => &[
            (0.12, 1.0, 0.5, 0.48),
            (0.88, 1.0, 0.5, 0.48),
            (0.5, 0.48, 0.5, 0.0),
        ],
        'Z' => &[
            (0.14, 1.0, 0.86, 1.0),
            (0.86, 1.0, 0.14, 0.0),
            (0.14, 0.0, 0.86, 0.0),
        ],
        '0' => &[
            (0.32, 1.0, 0.68, 1.0),
            (0.68, 1.0, 0.84, 0.82),
            (0.84, 0.82, 0.84, 0.18),
            (0.84, 0.18, 0.68, 0.0),
            (0.68, 0.0, 0.32, 0.0),
            (0.32, 0.0, 0.16, 0.18),
            (0.16, 0.18, 0.16, 0.82),
            (0.16, 0.82, 0.32, 1.0),
            (0.24, 0.2, 0.76, 0.8),
        ],
        '1' => &[
            (0.3, 0.82, 0.52, 1.0),
            (0.52, 1.0, 0.52, 0.0),
            (0.26, 0.0, 0.76, 0.0),
        ],
        '2' => &[
            (0.16, 0.82, 0.34, 1.0),
            (0.34, 1.0, 0.68, 1.0),
            (0.68, 1.0, 0.84, 0.82),
            (0.84, 0.82, 0.84, 0.62),
            (0.84, 0.62, 0.14, 0.0),
            (0.14, 0.0, 0.86, 0.0),
        ],
        '3' => &[
            (0.18, 0.86, 0.34, 1.0),
            (0.34, 1.0, 0.68, 1.0),
            (0.68, 1.0, 0.84, 0.84),
            (0.84, 0.84, 0.84, 0.64),
            (0.84, 0.64, 0.66, 0.52),
            (0.42, 0.52, 0.66, 0.52),
            (0.66, 0.52, 0.86, 0.38),
            (0.86, 0.38, 0.86, 0.16),
            (0.86, 0.16, 0.68, 0.0),
            (0.68, 0.0, 0.32, 0.0),
            (0.32, 0.0, 0.16, 0.14),
        ],
        '4' => &[
            (0.72, 0.0, 0.72, 1.0),
            (0.72, 1.0, 0.14, 0.34),
            (0.14, 0.34, 0.88, 0.34),
        ],
        '5' => &[
            (0.82, 1.0, 0.18, 1.0),
            (0.18, 1.0, 0.18, 0.54),
            (0.18, 0.54, 0.68, 0.54),
            (0.68, 0.54, 0.86, 0.38),
            (0.86, 0.38, 0.86, 0.16),
            (0.86, 0.16, 0.68, 0.0),
            (0.68, 0.0, 0.3, 0.0),
            (0.3, 0.0, 0.16, 0.14),
        ],
        '6' => &[
            (0.78, 0.88, 0.64, 1.0),
            (0.64, 1.0, 0.34, 1.0),
            (0.34, 1.0, 0.16, 0.8),
            (0.16, 0.8, 0.16, 0.18),
            (0.16, 0.18, 0.34, 0.0),
            (0.34, 0.0, 0.68, 0.0),
            (0.68, 0.0, 0.84, 0.18),
            (0.84, 0.18, 0.84, 0.38),
            (0.84, 0.38, 0.68, 0.54),
            (0.68, 0.54, 0.16, 0.54),
        ],
        '7' => &[(0.14, 1.0, 0.86, 1.0), (0.86, 1.0, 0.34, 0.0)],
        '8' => &[
            (0.32, 1.0, 0.68, 1.0),
            (0.68, 1.0, 0.84, 0.84),
            (0.84, 0.84, 0.84, 0.66),
            (0.84, 0.66, 0.68, 0.52),
            (0.68, 0.52, 0.32, 0.52),
            (0.32, 0.52, 0.16, 0.66),
            (0.16, 0.66, 0.16, 0.84),
            (0.16, 0.84, 0.32, 1.0),
            (0.32, 0.52, 0.14, 0.36),
            (0.14, 0.36, 0.14, 0.16),
            (0.14, 0.16, 0.32, 0.0),
            (0.32, 0.0, 0.68, 0.0),
            (0.68, 0.0, 0.86, 0.16),
            (0.86, 0.16, 0.86, 0.36),
            (0.86, 0.36, 0.68, 0.52),
        ],
        '9' => &[
            (0.22, 0.12, 0.36, 0.0),
            (0.36, 0.0, 0.66, 0.0),
            (0.66, 0.0, 0.84, 0.2),
            (0.84, 0.2, 0.84, 0.82),
            (0.84, 0.82, 0.66, 1.0),
            (0.66, 1.0, 0.32, 1.0),
            (0.32, 1.0, 0.16, 0.82),
            (0.16, 0.82, 0.16, 0.62),
            (0.16, 0.62, 0.32, 0.46),
            (0.32, 0.46, 0.84, 0.46),
        ],
        '.' => &[(0.48, 0.04, 0.52, 0.04)],
        ',' => &[(0.52, 0.08, 0.42, -0.1)],
        ':' => &[(0.48, 0.66, 0.52, 0.66), (0.48, 0.16, 0.52, 0.16)],
        '!' => &[(0.5, 1.0, 0.5, 0.28), (0.5, 0.04, 0.5, 0.04)],
        '?' => &[
            (0.2, 0.82, 0.36, 1.0),
            (0.36, 1.0, 0.68, 1.0),
            (0.68, 1.0, 0.82, 0.84),
            (0.82, 0.84, 0.82, 0.66),
            (0.82, 0.66, 0.5, 0.44),
            (0.5, 0.44, 0.5, 0.28),
            (0.5, 0.04, 0.5, 0.04),
        ],
        '-' => &[(0.2, 0.5, 0.8, 0.5)],
        '+' => &[(0.2, 0.5, 0.8, 0.5), (0.5, 0.2, 0.5, 0.8)],
        '/' => &[(0.2, 0.0, 0.8, 1.0)],
        '_' => &[(0.12, 0.0, 0.88, 0.0)],
        '=' => &[(0.2, 0.64, 0.8, 0.64), (0.2, 0.36, 0.8, 0.36)],
        '(' => &[
            (0.66, 1.0, 0.42, 0.72),
            (0.42, 0.72, 0.42, 0.28),
            (0.42, 0.28, 0.66, 0.0),
        ],
        ')' => &[
            (0.34, 1.0, 0.58, 0.72),
            (0.58, 0.72, 0.58, 0.28),
            (0.58, 0.28, 0.34, 0.0),
        ],
        ' ' | '\t' => &[],
        _ => &[
            // Fallback Latin-1 accent stripping or neutral box
            (0.2, 0.0, 0.8, 0.0),
            (0.8, 0.0, 0.8, 1.0),
            (0.8, 1.0, 0.2, 1.0),
            (0.2, 1.0, 0.2, 0.0),
        ],
    }
}

fn decompose_latin_char(ch: char) -> (char, Option<&'static [Seg]>) {
    const ACUTE: &[Seg] = &[(0.44, 1.12, 0.62, 1.26)];
    const GRAVE: &[Seg] = &[(0.56, 1.12, 0.38, 1.26)];
    const CIRC: &[Seg] = &[(0.34, 1.12, 0.5, 1.26), (0.5, 1.26, 0.66, 1.12)];
    const TILDE: &[Seg] = &[(0.32, 1.16, 0.48, 1.24), (0.48, 1.24, 0.68, 1.16)];
    const CEDILLA: &[Seg] = &[(0.52, -0.02, 0.46, -0.16)];

    match ch {
        'Á' | 'á' => ('A', Some(ACUTE)),
        'À' | 'à' => ('A', Some(GRAVE)),
        'Â' | 'â' => ('A', Some(CIRC)),
        'Ã' | 'ã' => ('A', Some(TILDE)),
        'É' | 'é' => ('E', Some(ACUTE)),
        'Ê' | 'ê' => ('E', Some(CIRC)),
        'Í' | 'í' => ('I', Some(ACUTE)),
        'Ó' | 'ó' => ('O', Some(ACUTE)),
        'Ô' | 'ô' => ('O', Some(CIRC)),
        'Õ' | 'õ' => ('O', Some(TILDE)),
        'Ú' | 'ú' => ('U', Some(ACUTE)),
        'Ç' | 'ç' => ('C', Some(CEDILLA)),
        other => (other, None),
    }
}

#[inline]
fn segment_dist(px: f32, py: f32, seg: Seg) -> f32 {
    let (ax, ay, bx, by) = seg;
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 1e-8 {
        safe_clamp_f32(((px - ax) * abx + (py - ay) * aby) / len2, 0.0, 1.0)
    } else {
        0.0
    };
    let cx = ax + t * abx;
    let cy = ay + t * aby;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

#[inline]
fn glyph_sdf(ch: char, lx: f32, ly: f32, half_stroke: f32) -> f32 {
    let (base, diacritic) = decompose_latin_char(ch);
    let mut best = f32::INFINITY;
    for &seg in vector_glyph_segments(base) {
        best = best.min(segment_dist(lx, ly, seg));
    }
    if let Some(marks) = diacritic {
        for &seg in marks {
            best = best.min(segment_dist(lx, ly, seg));
        }
    }
    best - half_stroke
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let span = edge1 - edge0;
    if span.abs() <= 1e-7 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = safe_clamp_f32((x - edge0) / span, 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[derive(Debug, Clone)]
struct CachedFontEntry {
    path: String,
    file_len: u64,
    modified: Option<SystemTime>,
    font: Option<Arc<FontVec>>,
}

/// Resolution-independent multi-line title & credits generator with built-in SDF
/// vector font and optional user-supplied TrueType/OpenType font loading via `ab_glyph`.
#[derive(Debug, Default)]
pub struct TextTitleEffect {
    font_cache: Mutex<Option<CachedFontEntry>>,
}

impl TextTitleEffect {
    fn load_font_cached(&self, path_str: &str) -> Option<Arc<FontVec>> {
        let trimmed = path_str.trim();
        if trimmed.is_empty() {
            return None;
        }
        let path = Path::new(trimmed);
        let Ok(meta) = std::fs::metadata(path) else {
            return None;
        };
        if !meta.is_file() || meta.len() > MAX_FONT_FILE_BYTES {
            return None;
        }
        let file_len = meta.len();
        let modified = meta.modified().ok();

        {
            let guard = self
                .font_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = guard.as_ref()
                && entry.path == trimmed
                && entry.file_len == file_len
                && entry.modified == modified
            {
                return entry.font.clone();
            }
        }

        let loaded = (|| -> Option<Arc<FontVec>> {
            let file = File::open(path).ok()?;
            let mut bytes = Vec::new();
            let mut limited = file.take(MAX_FONT_FILE_BYTES.saturating_add(1));
            limited.read_to_end(&mut bytes).ok()?;
            if (bytes.len() as u64) > MAX_FONT_FILE_BYTES {
                return None;
            }
            FontVec::try_from_vec(bytes).ok().map(Arc::new)
        })();

        let mut guard = self
            .font_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = Some(CachedFontEntry {
            path: trimmed.to_owned(),
            file_len,
            modified,
            font: loaded.clone(),
        });
        loaded
    }

    #[allow(clippy::too_many_arguments)]
    fn render_ttf_coverage(
        font: &FontVec,
        lines: &[Vec<char>],
        width: u32,
        height: u32,
        font_size_norm: f32,
        pos: [f32; 2],
        alignment: usize,
        tracking: f32,
        line_spacing: f32,
        target: &mut LinearFrame,
    ) {
        let h_f = height as f32;
        let w_f = width as f32;
        let px_scale = PxScale::from((font_size_norm * h_f).max(4.0));
        let scaled = font.as_scaled(px_scale);
        let line_h = scaled.height().max(4.0) * line_spacing;
        let total_h = line_h * lines.len().max(1) as f32;

        // OpenFX `y = 0` is bottom; compute block top in top-down raster coords (`ty = 0` top).
        let anchor_x = pos[0] * w_f;
        let anchor_ty = (1.0 - pos[1]) * h_f;
        let start_ty = anchor_ty - total_h * 0.5 + scaled.ascent();
        let extra_track_px = tracking * px_scale.x;

        target.pixels_mut().fill(Rgba32F::TRANSPARENT);
        let w_i = width as i32;
        let h_i = height as i32;

        for (li, chars) in lines.iter().enumerate() {
            // Measure line width for alignment.
            let mut line_w = 0.0_f32;
            let mut prev_id = None;
            for &ch in chars {
                let gid = scaled.glyph_id(ch);
                if let Some(prev) = prev_id {
                    line_w += scaled.kern(prev, gid);
                }
                line_w += scaled.h_advance(gid) + extra_track_px;
                prev_id = Some(gid);
            }
            if !chars.is_empty() {
                line_w -= extra_track_px;
            }

            let mut cursor_x = match alignment {
                1 => anchor_x,
                2 => anchor_x - line_w,
                _ => anchor_x - line_w * 0.5,
            };
            let baseline_ty = start_ty + li as f32 * line_h;
            let mut prev = None;

            for &ch in chars {
                let gid = scaled.glyph_id(ch);
                if let Some(p) = prev {
                    cursor_x += scaled.kern(p, gid);
                }
                let glyph = gid.with_scale_and_position(px_scale, point(cursor_x, baseline_ty));
                if let Some(outlined) = font.outline_glyph(glyph) {
                    let bb = outlined.px_bounds();
                    let min_x = bb.min.x.floor() as i32;
                    let min_ty = bb.min.y.floor() as i32;
                    outlined.draw(|gx, gy, cov| {
                        let px = min_x + gx as i32;
                        let ty = min_ty + gy as i32;
                        // Convert top-down raster Y back to OpenFX bottom-up Y.
                        let fy = h_i - 1 - ty;
                        if px >= 0 && px < w_i && fy >= 0 && fy < h_i {
                            let cov = safe_clamp_f32(cov, 0.0, 1.0);
                            if let Some(existing) = target.get_pixel(px as u32, fy as u32) {
                                let merged = existing.a.max(cov);
                                target.set_pixel(
                                    px as u32,
                                    fy as u32,
                                    Rgba32F::new(1.0, 1.0, 1.0, merged),
                                );
                            }
                        }
                    });
                }
                cursor_x += scaled.h_advance(gid) + extra_track_px;
                prev = Some(gid);
            }
        }
    }
}

impl EffectPlugin for TextTitleEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: TEXT_TITLE_ID.to_owned(),
            label: "Bulldog Text Title".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Resolution-independent multi-line title and credits generator with built-in analytical SDF vector typeface and optional user TrueType/OpenType font loading.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::multiline_string(
                    "text",
                    "Title Text",
                    "Multi-line title or credits text to render",
                    "BULLDOG\nCOMPLEMENTS",
                ),
                ParamDescriptor::file_path(
                    "font_path",
                    "Font File (.ttf / .otf)",
                    "Optional user TrueType or OpenType font file (leave blank for built-in SDF typeface)",
                    "",
                ),
                ParamDescriptor::double(
                    "font_size",
                    "Font Size",
                    "Character cap height normalized to frame height",
                    0.09,
                    0.01,
                    0.4,
                ),
                ParamDescriptor::point2d(
                    "position",
                    "Position",
                    "Normalized anchor position of the text block",
                    [0.5, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::choice(
                    "alignment",
                    "Alignment",
                    "Horizontal text alignment relative to Position",
                    0,
                    &ALIGNMENTS,
                ),
                ParamDescriptor::double(
                    "tracking",
                    "Tracking",
                    "Additional horizontal spacing between glyphs relative to font size",
                    0.12,
                    -0.2,
                    1.0,
                ),
                ParamDescriptor::double(
                    "line_spacing",
                    "Line Spacing",
                    "Vertical line advance multiplier relative to font size",
                    1.35,
                    0.8,
                    2.5,
                ),
                ParamDescriptor::double(
                    "stroke_weight",
                    "Stroke Weight",
                    "Glyph stroke thickness for the built-in analytical vector typeface",
                    0.09,
                    0.04,
                    0.22,
                ),
                ParamDescriptor::rgba(
                    "fill_color",
                    "Fill Color",
                    "Linear RGBA fill color of the rendered text",
                    DEFAULT_FILL_COLOR,
                ),
                ParamDescriptor::double(
                    "outline_width",
                    "Outline Width",
                    "Optional outline thickness normalized to frame height (built-in SDF mode)",
                    0.0,
                    0.0,
                    0.04,
                ),
                ParamDescriptor::rgba(
                    "outline_color",
                    "Outline Color",
                    "Linear RGBA color of the text outline",
                    DEFAULT_OUTLINE_COLOR,
                ),
                ParamDescriptor::double(
                    "shadow_opacity",
                    "Drop Shadow Opacity",
                    "Opacity of the directional drop shadow behind the title",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::point2d(
                    "shadow_offset",
                    "Drop Shadow Offset",
                    "Normalized drop shadow offset (X, Y)",
                    [0.008, -0.008],
                    [-0.1, -0.1],
                    [0.1, 0.1],
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Overall title opacity (0 = off)",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::boolean(
                    "composite_over_source",
                    "Composite Over Source",
                    "Composite title over Source clip (disable to output isolated title with alpha)",
                    true,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let over_src = params.get_bool("composite_over_source", true);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0);
        let text = params.get_string("text", "BULLDOG\nCOMPLEMENTS");
        if over_src && (opacity <= 1e-6 || text.trim().is_empty()) {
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
        pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let over_src = params.get_bool("composite_over_source", true);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;
        let text = params.get_string("text", "BULLDOG\nCOMPLEMENTS");

        if opacity <= 1e-6 || text.trim().is_empty() {
            return if over_src {
                output.copy_from(src)
            } else {
                Ok(())
            };
        }

        let font_path = params.get_string("font_path", "");
        let font_size = params.get_double("font_size", 0.09, 0.01, 0.4) as f32;
        let pos = params.get_point2d("position", [0.5, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let alignment = params.get_choice("alignment", 0, ALIGNMENTS.len());
        let tracking = params.get_double("tracking", 0.12, -0.2, 1.0) as f32;
        let line_spacing = params.get_double("line_spacing", 1.35, 0.8, 2.5) as f32;
        let stroke_weight = params.get_double("stroke_weight", 0.09, 0.04, 0.22) as f32;
        let [fr, fg, fb, fa] = params.get_rgba("fill_color", DEFAULT_FILL_COLOR);
        let outline_w = params.get_double("outline_width", 0.0, 0.0, 0.04) as f32;
        let [or, og, ob, oa] = params.get_rgba("outline_color", DEFAULT_OUTLINE_COLOR);
        let shadow_op = params.get_double("shadow_opacity", 0.55, 0.0, 1.0) as f32;
        let shadow_off =
            params.get_point2d("shadow_offset", [0.008, -0.008], [-0.1, -0.1], [0.1, 0.1]);

        let lines: Vec<Vec<char>> = text
            .lines()
            .take(MAX_TEXT_LINES)
            .map(|l| l.chars().take(MAX_CHARS_PER_LINE).collect())
            .collect();
        if lines.is_empty() {
            return if over_src {
                output.copy_from(src)
            } else {
                Ok(())
            };
        }

        let fill_color = Rgba32F::new(fr.max(0.0), fg.max(0.0), fb.max(0.0), fa);
        let outline_color = Rgba32F::new(or.max(0.0), og.max(0.0), ob.max(0.0), oa);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        // Path A: User-supplied TrueType/OpenType font rasterized by `ab_glyph`.
        if let Some(font) = self.load_font_cached(font_path) {
            let mut mask = pool.acquire(width, height)?;
            Self::render_ttf_coverage(
                &font,
                &lines,
                width,
                height,
                font_size,
                pos,
                alignment,
                tracking,
                line_spacing,
                &mut mask,
            );
            let inv_w = safe_div_f32(1.0, width as f32, 1.0);
            let inv_h = safe_div_f32(1.0, height as f32, 1.0);
            let res = render_rows_parallel(output, ctx.abort, |y, out_row| {
                let v = (y as f32 + 0.5) * inv_h;
                let start = (y as usize).saturating_mul(w_usize);
                let s_row = src_pixels.get(start..start + w_usize);
                for (x, o) in out_row.iter_mut().enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    let fill_cov = mask.get_pixel(x as u32, y).map_or(0.0, |p| p.a);
                    let shad_cov = if shadow_op > 1e-6 {
                        mask.sample_bilinear(u - shadow_off[0], v - shadow_off[1], false)
                            .a
                            * shadow_op
                    } else {
                        0.0
                    };
                    let shadow_px =
                        Rgba32F::new(0.0, 0.0, 0.0, safe_clamp_f32(shad_cov * opacity, 0.0, 1.0));
                    let fill_px = Rgba32F::new(
                        fill_color.r,
                        fill_color.g,
                        fill_color.b,
                        safe_clamp_f32(fill_cov * fill_color.a * opacity, 0.0, 1.0),
                    );
                    let title_px = fill_px.over(shadow_px);
                    *o = if over_src {
                        let base = s_row
                            .and_then(|r| r.get(x))
                            .copied()
                            .unwrap_or(Rgba32F::TRANSPARENT)
                            .sanitized();
                        title_px.over(base)
                    } else {
                        title_px
                    };
                }
            });
            pool.release(mask);
            return res;
        }

        // Path B: Built-in 100% original clean-room analytical SDF geometric vector typeface.
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aa = (inv_h / font_size.max(1e-4)).max(0.01);

        let glyph_w = 0.68_f32;
        let advance = (glyph_w + tracking).max(0.15);
        let line_step = font_size * line_spacing;
        let num_lines = lines.len() as f32;
        let block_h = font_size + (num_lines - 1.0).max(0.0) * line_step;
        let top_baseline = pos[1] + block_h * 0.5 - font_size;

        let anchor_iso_x = pos[0] * aspect;
        let outline_local = safe_div_f32(outline_w, font_size, 0.0);
        let shadow_iso_dx = shadow_off[0] * aspect;
        let shadow_iso_dy = shadow_off[1];

        let eval_text_sdf = |iso_x: f32, v_y: f32| -> f32 {
            // Locate nearest candidate line directly in O(1) without scanning all lines.
            let rel_line = (top_baseline - v_y) / line_step;
            let center_li = rel_line.round() as isize;
            let mut min_d = f32::INFINITY;

            for li_i in (center_li - 1)..=(center_li + 1) {
                if li_i < 0 || (li_i as usize) >= lines.len() {
                    continue;
                }
                let Some(chars) = lines.get(li_i as usize) else {
                    continue;
                };
                if chars.is_empty() {
                    continue;
                }
                let baseline_y = top_baseline - (li_i as f32) * line_step;
                let ly = (v_y - baseline_y) / font_size;
                if ly < -0.45 || ly > 1.55 {
                    continue;
                }

                let line_units = ((chars.len().saturating_sub(1)) as f32) * advance + glyph_w;
                let line_iso_w = line_units * font_size;
                let start_x = match alignment {
                    1 => anchor_iso_x,
                    2 => anchor_iso_x - line_iso_w,
                    _ => anchor_iso_x - line_iso_w * 0.5,
                };

                let rel_glyph = ((iso_x - start_x) / font_size) / advance;
                let center_gi = rel_glyph.round() as isize;
                for gi_i in (center_gi - 1)..=(center_gi + 1) {
                    if gi_i < 0 || (gi_i as usize) >= chars.len() {
                        continue;
                    }
                    let Some(&ch) = chars.get(gi_i as usize) else {
                        continue;
                    };
                    if ch.is_whitespace() {
                        continue;
                    }
                    let gx_origin = start_x + (gi_i as f32) * advance * font_size;
                    let lx = (iso_x - gx_origin) / (font_size * glyph_w);
                    if (-0.5..=1.5).contains(&lx) {
                        let d = glyph_sdf(ch, lx, ly, stroke_weight);
                        if d < min_d {
                            min_d = d;
                        }
                    }
                }
            }
            min_d
        };

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let s_row = src_pixels.get(start..start + w_usize);

            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let iso_x = u * aspect;

                let d = eval_text_sdf(iso_x, v);
                let fill_cov = smoothstep(aa, -aa, d);
                let out_cov = if outline_local > 1e-5 {
                    smoothstep(outline_local + aa, outline_local - aa, d)
                } else {
                    0.0
                };
                let shad_cov = if shadow_op > 1e-6 {
                    let ds = eval_text_sdf(iso_x - shadow_iso_dx, v - shadow_iso_dy);
                    let edge = outline_local;
                    smoothstep(edge + aa * 2.5, edge - aa * 1.5, ds) * shadow_op
                } else {
                    0.0
                };

                let mut title = Rgba32F::TRANSPARENT;
                if shad_cov > 1e-6 {
                    title =
                        Rgba32F::new(0.0, 0.0, 0.0, safe_clamp_f32(shad_cov * opacity, 0.0, 1.0));
                }
                if out_cov > 1e-6 && outline_color.a > 1e-6 {
                    let outline_px = Rgba32F::new(
                        outline_color.r,
                        outline_color.g,
                        outline_color.b,
                        safe_clamp_f32(out_cov * outline_color.a * opacity, 0.0, 1.0),
                    );
                    title = outline_px.over(title);
                }
                if fill_cov > 1e-6 && fill_color.a > 1e-6 {
                    let fill_px = Rgba32F::new(
                        fill_color.r,
                        fill_color.g,
                        fill_color.b,
                        safe_clamp_f32(fill_cov * fill_color.a * opacity, 0.0, 1.0),
                    );
                    title = fill_px.over(title);
                }

                *o = if over_src {
                    let base = s_row
                        .and_then(|r| r.get(x))
                        .copied()
                        .unwrap_or(Rgba32F::TRANSPARENT)
                        .sanitized();
                    title.over(base)
                } else {
                    title
                };
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    #[test]
    fn text_title_renders_crisp_multiline_vector_glyphs_and_respects_identity() {
        let effect = TextTitleEffect::default();
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("opacity", ParamValue::Double(1.0));
        params.insert("text", ParamValue::String("HI\nOK".to_owned()));
        params.insert("font_size", ParamValue::Double(0.22));
        params.insert("composite_over_source", ParamValue::Bool(false));
        params.insert("shadow_opacity", ParamValue::Double(0.0));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(64, 64).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.1, 0.1, 0.1, 1.0));
        let inputs = RenderInputs::single(&src);
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 64, 64),
            rod: RectD::new(0.0, 0.0, 64.0, 64.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        // Corners stay transparent; both upper and lower text lines contain bright white pixels.
        assert_eq!(out.get_pixel(0, 0).unwrap(), Rgba32F::TRANSPARENT);
        let upper_lit = (34..60u32)
            .flat_map(|y| (8..56u32).map(move |x| (x, y)))
            .filter(|&(x, y)| out.get_pixel(x, y).unwrap().a > 0.7)
            .count();
        let lower_lit = (4..30u32)
            .flat_map(|y| (8..56u32).map(move |x| (x, y)))
            .filter(|&(x, y)| out.get_pixel(x, y).unwrap().a > 0.7)
            .count();
        assert!(
            upper_lit > 20 && lower_lit > 20,
            "expected lit pixels on both title lines: upper={upper_lit} lower={lower_lit}"
        );
    }
}
