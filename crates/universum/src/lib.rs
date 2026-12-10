//! **Bulldog Universum** — Retro analog signal, glitch, CRT scanlines, and stylized motion FX.

#![deny(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

pub mod camcorder_vhs;
pub mod codec_corrupt;
pub mod elastic_slide;
pub mod film_burn_cut;
pub mod film_burn_overlay;
pub mod film_wear;
pub mod flash_dissolve;
pub mod halftone_dots;
pub mod holo_scan;
pub mod ink_bleed_cut;
pub mod leak_dissolve;
pub mod lens_zoom_cut;
pub mod mosaic_cut;
pub mod motion_grid;
pub mod noise_canvas;
pub mod paper_rip;
pub mod paper_texture;
pub mod pencil_hatch;
pub mod speed_lines;
pub mod strobe_cut;
pub mod tape_decay;
pub use camcorder_vhs::{CAMCORDER_VHS_ID, CamcorderVhsEffect};
pub use codec_corrupt::{CODEC_CORRUPT_ID, CodecCorruptEffect};
pub use elastic_slide::{ELASTIC_SLIDE_ID, ElasticSlideTransition};
pub use film_burn_cut::{FILM_BURN_CUT_ID, FilmBurnCutTransition};
pub use film_burn_overlay::{FILM_BURN_OVERLAY_ID, FilmBurnOverlayEffect};
pub use film_wear::{FILM_WEAR_ID, FilmWearEffect};
pub use flash_dissolve::{FLASH_DISSOLVE_ID, FlashDissolveTransition};
pub use halftone_dots::{HALFTONE_DOTS_ID, HalftoneDotsEffect};
pub use holo_scan::{HOLO_SCAN_ID, HoloScanEffect};
pub use ink_bleed_cut::{INK_BLEED_CUT_ID, InkBleedCutTransition};
pub use leak_dissolve::{LEAK_DISSOLVE_ID, LeakDissolveTransition};
pub use lens_zoom_cut::{LENS_ZOOM_CUT_ID, LensZoomCutTransition};
pub use mosaic_cut::{MOSAIC_CUT_ID, MosaicCutTransition};
pub use motion_grid::{MOTION_GRID_ID, MotionGridGenerator};
pub use noise_canvas::{NOISE_CANVAS_ID, NoiseCanvasGenerator};
pub use paper_rip::{PAPER_RIP_ID, PaperRipTransition};
pub use paper_texture::{PAPER_TEXTURE_ID, PaperTextureEffect};
pub use pencil_hatch::{PENCIL_HATCH_ID, PencilHatchEffect};
pub use speed_lines::{SPEED_LINES_ID, SpeedLinesEffect};
pub use strobe_cut::{STROBE_CUT_ID, StrobeCutTransition};
pub use tape_decay::{TAPE_DECAY_ID, TapeDecayEffect};

use core::f32::consts::{PI, TAU};

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    BufferPool, ColorSpace, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin,
    HandleShape, IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec,
    ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, frame_time_to_key,
    hash_2d_signed, hash_u64, normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32,
    safe_div_f32, sanitize_f32, sanitize_f64,
};

/// OpenFX identifier for the Universum Analog Signal Drift effect.
pub const SIGNAL_DRIFT_ID: &str = "br.com.bulldog.complements.universum.signal_drift";

/// Deterministic analog CRT/tape signal effect: horizontal chromatic separation,
/// resolution-independent scanlines, line jitter, and frame-locked static.
#[derive(Debug, Default)]
pub struct SignalDriftEffect;

impl EffectPlugin for SignalDriftEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SIGNAL_DRIFT_ID.to_owned(),
            label: "Bulldog Signal Drift".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description:
                "Deterministic analog chromatic drift, scanline modulation, and line noise."
                    .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Master wet/dry analog signal intensity",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "chroma_shift",
                    "Chroma Shift",
                    "Normalized horizontal RGB channel offset",
                    0.008,
                    0.0,
                    0.05,
                ),
                ParamDescriptor::double(
                    "scanline_depth",
                    "Scanline Depth",
                    "Contrast of horizontal CRT scanlines",
                    0.25,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "noise_amount",
                    "Signal Noise",
                    "Deterministic luminance noise amplitude",
                    0.08,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for line jitter and noise",
                    13,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 0.45, 0.0, 1.0);
        if intensity <= 1e-6 {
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
        let intensity = params.get_double("intensity", 0.45, 0.0, 1.0) as f32;
        let chroma = params.get_double("chroma_shift", 0.008, 0.0, 0.05) as f32 * intensity;
        let scanline_depth = params.get_double("scanline_depth", 0.25, 0.0, 1.0) as f32 * intensity;
        let noise_amount = params.get_double("noise_amount", 0.08, 0.0, 0.5) as f32 * intensity;
        let seed = params.get_int("seed", 13, 0, 999_999) as u64;
        let frame_key = frame_time_to_key(ctx.frame_time);

        let width = output.width();
        let height = output.height();
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        // Fixed 240 virtual scanlines across frame height for resolution independence (§3.2).
        const VIRTUAL_SCANLINES: f32 = 240.0;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let band_id = (v * VIRTUAL_SCANLINES).floor() as i32;
            let line_jitter = hash_2d_signed(band_id, 17, frame_key, seed) * chroma * 0.45;
            let scan_wave = 0.5 + 0.5 * (v * VIRTUAL_SCANLINES * TAU).sin();
            let scan_gain = 1.0 - scanline_depth * (1.0 - scan_wave);

            for (x, out_px) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base_u = u + line_jitter;

                let r_px = src.sample_bilinear(base_u + chroma, v, true);
                let g_px = src.sample_bilinear(base_u, v, true);
                let b_px = src.sample_bilinear(base_u - chroma, v, true);

                let noise = if noise_amount > 1e-6 {
                    hash_2d_signed(x as i32, y as i32, frame_key, seed ^ 0x55AA) * noise_amount
                } else {
                    0.0
                };

                let r = (r_px.r * scan_gain + noise).max(0.0);
                let g = (g_px.g * scan_gain + noise).max(0.0);
                let b = (b_px.b * scan_gain + noise).max(0.0);
                let a = safe_clamp_f32(g_px.a, 0.0, 1.0);
                *out_px = Rgba32F::new(r, g, b, a);
            }
        })
    }
}

/// OpenFX identifier for the Universum Pattern Reveal transition.
pub const PATTERN_REVEAL_ID: &str = "br.com.bulldog.complements.universum.pattern_reveal";

const REVEAL_PATTERNS: [&str; 3] = ["Line", "Rotary", "Tiles"];

/// Per-pixel reveal schedule: the transition progress (0..1) at which each pixel switches from
/// the outgoing to the incoming clip.
#[derive(Debug, Clone, Copy)]
pub struct RevealSchedule {
    pattern: usize,
    dir: (f32, f32),
    t_min: f32,
    t_span: f32,
    start: f32,
    center: (f32, f32),
    tile: f32,
}

impl RevealSchedule {
    /// `pattern` indexes `Line`, `Rotary`, `Tiles`; `angle_deg` orients the line or the rotary
    /// start; `tiles` is the number of square tiles across the width.
    #[must_use]
    pub fn new(pattern: usize, angle_deg: f32, tiles: u32, width: u32, height: u32) -> Self {
        let (w, h) = (width as f32, height as f32);
        let (sin, cos) = angle_deg.to_radians().sin_cos();
        let corners = [0.0, w * cos, h * sin, w * cos + h * sin];
        let t_min = corners.iter().copied().fold(f32::INFINITY, f32::min);
        let t_max = corners.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        Self {
            pattern,
            dir: (cos, sin),
            t_min,
            t_span: t_max - t_min,
            start: angle_deg.to_radians(),
            center: (w * 0.5, h * 0.5),
            tile: safe_div_f32(w, tiles.max(1) as f32, 1.0),
        }
    }

    /// Reveal time in `[0, 1)` for the pixel whose center is at `(x, y)`.
    #[must_use]
    pub fn reveal_time(&self, x: f32, y: f32) -> f32 {
        let at = match self.pattern {
            1 => {
                let a = (y - self.center.1).atan2(x - self.center.0) - self.start;
                a.rem_euclid(TAU) / TAU
            }
            2 => {
                let (u, v) = (x / self.tile, y / self.tile);
                let parity = (u.floor() as i64 + v.floor() as i64).rem_euclid(2) as f32;
                0.5 * parity + 0.5 * u.fract()
            }
            _ => safe_div_f32(
                x * self.dir.0 + y * self.dir.1 - self.t_min,
                self.t_span,
                0.0,
            ),
        };
        safe_clamp_f32(at, 0.0, 0.999_999)
    }
}

/// Blend weight toward the incoming clip for a pixel revealed at `at`. Progress is stretched by
/// the softness so `0` is fully outgoing and `1` fully incoming even with a soft edge.
#[inline]
#[must_use]
pub fn reveal_weight(at: f32, progress: f32, softness: f32) -> f32 {
    let p = progress * (1.0 + 2.0 * softness) - softness;
    if softness <= 1e-6 {
        return if p > at { 1.0 } else { 0.0 };
    }
    let t = safe_clamp_f32((p - at + softness) / (2.0 * softness), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Two-clip transition revealing the incoming clip along a line, a rotary sweep or a tile grid.
#[derive(Debug, Default)]
pub struct PatternRevealTransition;

impl EffectPlugin for PatternRevealTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PATTERN_REVEAL_ID.to_owned(),
            label: "Bulldog Pattern Reveal".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Reveals the incoming clip along a moving line, a rotary sweep around the center, or a two-phase tile grid, with a soft edge.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from outgoing (0.0) to incoming (1.0)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "pattern",
                    "Pattern",
                    "Shape of the reveal",
                    0,
                    &REVEAL_PATTERNS,
                ),
                ParamDescriptor::double(
                    "angle",
                    "Angle",
                    "Direction of the line, or start of the rotary sweep, in degrees",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Softness",
                    "Width of the soft edge as a fraction of the transition",
                    0.05,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::int(
                    "tiles",
                    "Tiles",
                    "Number of square tiles across the width (Tiles pattern)",
                    8,
                    2,
                    64,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let p = params.get_double("Transition", 0.0, 0.0, 1.0);
        if p <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if p >= 1.0 - 1e-6 {
            Some(IdentityClip::SourceTo)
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
        let Some(from_img) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to_img) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };
        let progress = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        let softness = params.get_double("softness", 0.05, 0.0, 0.5) as f32;
        let schedule = RevealSchedule::new(
            params.get_choice("pattern", 0, REVEAL_PATTERNS.len()),
            params.get_double("angle", 0.0, -180.0, 180.0) as f32,
            params.get_int("tiles", 8, 2, 64).unsigned_abs(),
            from_img.width(),
            from_img.height(),
        );

        let width = from_img.width();
        output.resize_clear(width, from_img.height())?;
        let (from_px, to_px) = (from_img.pixels(), to_img.pixels());
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let range = start..start + w_usize;
            if let (Some(f_row), Some(t_row)) = (from_px.get(range.clone()), to_px.get(range)) {
                let py = y as f32 + 0.5;
                for (x, ((f, t), o)) in f_row.iter().zip(t_row).zip(out_row.iter_mut()).enumerate()
                {
                    let at = schedule.reveal_time(x as f32 + 0.5, py);
                    let weight = reveal_weight(at, progress, softness);
                    *o = f
                        .sanitized()
                        .premultiply()
                        .lerp(t.sanitized().premultiply(), weight)
                        .unpremultiply();
                }
            }
        })
    }
}

/// OpenFX identifier for the Universum Pixel Blocks effect.
pub const PIXEL_BLOCKS_ID: &str = "br.com.bulldog.complements.universum.pixel_blocks";

/// Replaces the image with flat blocks, each holding the average color of the pixels it covers.
#[derive(Debug, Default)]
pub struct PixelBlocksEffect;

impl EffectPlugin for PixelBlocksEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PIXEL_BLOCKS_ID.to_owned(),
            label: "Bulldog Pixel Blocks".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Coarse pixel look: flat square blocks holding the average color of the area they cover.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![ParamDescriptor::double(
                "block_size",
                "Block Size",
                "Block width as a fraction of the frame width (0 = off)",
                0.02,
                0.0,
                0.25,
            )],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("block_size", 0.02, 0.0, 0.25) <= 1e-6).then_some(IdentityClip::Source)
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
        let (width, height) = (src.width(), src.height());
        let size = params.get_double("block_size", 0.02, 0.0, 0.25) as f32;
        let block = (size * width as f32).round().max(1.0) as u32;
        let (cols, rows) = (width.div_ceil(block), height.div_ceil(block));

        // Premultiplied block averages, so transparent pixels do not darken their neighbors.
        let mut averages = pool.acquire(cols, rows)?;
        for by in 0..rows {
            if ctx.abort.is_aborted() {
                pool.release(averages);
                return Err(CoreError::Aborted);
            }
            for bx in 0..cols {
                let (mut sum, mut count) = (Rgba32F::TRANSPARENT, 0.0_f32);
                for y in by * block..((by + 1) * block).min(height) {
                    let Some(row) = src.row(y) else { continue };
                    let x0 = (bx * block) as usize;
                    let x1 = ((bx + 1) * block).min(width) as usize;
                    for px in row.get(x0..x1).unwrap_or_default() {
                        let p = px.sanitized().premultiply();
                        sum = Rgba32F::new(sum.r + p.r, sum.g + p.g, sum.b + p.b, sum.a + p.a);
                        count += 1.0;
                    }
                }
                let inv = safe_div_f32(1.0, count, 0.0);
                let avg = Rgba32F::new(sum.r * inv, sum.g * inv, sum.b * inv, sum.a * inv);
                averages.set_pixel(bx, by, avg.unpremultiply());
            }
        }

        output.resize_clear(width, height)?;
        let res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            if let Some(avg_row) = averages.row(y / block) {
                for (x, o) in out_row.iter_mut().enumerate() {
                    if let Some(avg) = avg_row.get(x / block as usize) {
                        *o = *avg;
                    }
                }
            }
        });
        pool.release(averages);
        res
    }
}

/// OpenFX identifier for the Universum Frame Tremor effect.
pub const FRAME_TREMOR_ID: &str = "br.com.bulldog.complements.universum.frame_tremor";

const TREMOR_EDGE_MODES: [&str; 3] = ["Mirror", "Clamp", "Transparent"];

#[inline]
fn mirror_unit(t: f32) -> f32 {
    let clean = sanitize_f32(t, 0.5);
    let m = clean.rem_euclid(2.0);
    safe_clamp_f32(if m > 1.0 { 2.0 - m } else { m }, 0.0, 1.0)
}

#[inline]
fn tremor_lattice_signed(i: i64, seed: u64, channel: u64) -> f32 {
    let mixed = hash_u64(
        (i as u64)
            ^ hash_u64(seed.wrapping_add(0x2545_f491_4f6c_dd1d))
            ^ hash_u64(channel.wrapping_mul(0x9e37_79b9_7f4a_7c15)),
    );
    ((mixed >> 40) as f32) * (2.0 / 16_777_216.0) - 1.0
}

#[inline]
fn tremor_noise_1d(t: f64, seed: u64, channel: u64) -> f32 {
    let tc = sanitize_f64(t, 0.0).clamp(-1.0e9, 1.0e9);
    let i0 = tc.floor() as i64;
    let i1 = i0.wrapping_add(1);
    let f = safe_clamp_f32((tc - i0 as f64) as f32, 0.0, 1.0);
    let u = f * f * (3.0 - 2.0 * f);
    let v0 = tremor_lattice_signed(i0, seed, channel);
    let v1 = tremor_lattice_signed(i1, seed, channel);
    v0 + (v1 - v0) * u
}

/// Four-octave deterministic 1D fBm strictly bounded in `[-1.0, 1.0]`.
#[inline]
#[must_use]
pub fn fbm_1d(t: f64, seed: u64, channel: u64) -> f32 {
    let mut sum = 0.0_f32;
    let mut amp = 1.0_f32;
    let mut freq = 1.0_f64;
    let mut norm = 0.0_f32;
    for oct in 0..4u64 {
        let ch = channel.wrapping_mul(17).wrapping_add(oct.wrapping_mul(31));
        sum += amp * tremor_noise_1d(t * freq + oct as f64 * 13.7, seed, ch);
        norm += amp;
        amp *= 0.5;
        freq *= 2.0;
    }
    safe_clamp_f32(safe_div_f32(sum, norm, 0.0), -1.0, 1.0)
}

/// Per-frame affine tremor transform driven by multi-octave 1D fBm.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TremorTransform {
    /// Normalized horizontal displacement (fraction of shorter frame dimension).
    pub shift_x: f32,
    /// Normalized vertical displacement (fraction of shorter frame dimension).
    pub shift_y: f32,
    /// Cosine of inverse rotation angle.
    pub cos_r: f32,
    /// Sine of inverse rotation angle.
    pub sin_r: f32,
    /// Edge-fill mode (`0` = Mirror, `1` = Clamp, `2` = Transparent).
    pub edge_mode: usize,
}

impl TremorTransform {
    /// Evaluates the tremor displacement and rotation at `frame_time`.
    #[must_use]
    pub fn from_params(params: &ParamSet, frame_time: f64) -> Self {
        let amplitude = params.get_double("amplitude", 0.03, 0.0, 0.25) as f32;
        let rotation_deg = params.get_double("rotation", 1.5, 0.0, 25.0) as f32;
        let frequency = params.get_double("frequency", 1.0, 0.05, 10.0);
        let edge_mode = params.get_choice("edge_mode", 0, TREMOR_EDGE_MODES.len());
        let seed = params.get_int("seed", 31, 0, 999_999) as u64;

        let phase = sanitize_f64(frame_time, 0.0) * frequency * 0.25;
        let shift_x = amplitude * fbm_1d(phase, seed, 1);
        let shift_y = amplitude * fbm_1d(phase, seed, 2);
        let angle_rad = (rotation_deg * fbm_1d(phase, seed, 3)).to_radians();
        let (sin_r, cos_r) = (-angle_rad).sin_cos();

        Self {
            shift_x,
            shift_y,
            cos_r,
            sin_r,
            edge_mode,
        }
    }

    /// Maps an output UV `(u, v)` back to its raw source UV before edge wrapping.
    #[inline]
    #[must_use]
    pub fn map_uv(&self, u: f32, v: f32, width: u32, height: u32) -> (f32, f32) {
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        let aspect = safe_div_f32(w, h, 1.0);
        let min_dim = w.min(h);
        let scale_u = safe_div_f32(min_dim, w, 1.0);
        let scale_v = safe_div_f32(min_dim, h, 1.0);

        let dx = (sanitize_f32(u, 0.5) - 0.5) * aspect;
        let dy = sanitize_f32(v, 0.5) - 0.5;
        let rx = dx * self.cos_r - dy * self.sin_r;
        let ry = dx * self.sin_r + dy * self.cos_r;

        let su = 0.5 + safe_div_f32(rx, aspect, 0.0) - self.shift_x * scale_u;
        let sv = 0.5 + ry - self.shift_y * scale_v;
        (su, sv)
    }

    /// Samples `src` at output UV `(u, v)` applying the configured edge mode.
    #[inline]
    #[must_use]
    pub fn sample(&self, src: &LinearFrame, u: f32, v: f32) -> Rgba32F {
        let (su, sv) = self.map_uv(u, v, src.width(), src.height());
        match self.edge_mode {
            1 => src.sample_bilinear(su, sv, true),
            2 => src.sample_bilinear(su, sv, false),
            _ => src.sample_bilinear(mirror_unit(su), mirror_unit(sv), true),
        }
    }
}

/// Deterministic handheld frame vibration driven by multi-octave 1D fBm.
#[derive(Debug, Default)]
pub struct FrameTremorEffect;

impl EffectPlugin for FrameTremorEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FRAME_TREMOR_ID.to_owned(),
            label: "Bulldog Frame Tremor".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Deterministic handheld frame vibration driven by multi-octave 1D noise with mirrored, clamped, or transparent edges.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "amplitude",
                    "Amplitude",
                    "Translation displacement as a fraction of the shorter frame dimension",
                    0.03,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::double(
                    "rotation",
                    "Rotation",
                    "Maximum angular tremor around the frame center in degrees",
                    1.5,
                    0.0,
                    25.0,
                ),
                ParamDescriptor::double(
                    "frequency",
                    "Frequency",
                    "Oscillation speed across frames",
                    1.0,
                    0.05,
                    10.0,
                ),
                ParamDescriptor::choice(
                    "edge_mode",
                    "Edge Mode",
                    "How pixels exposed beyond the frame border are filled",
                    0,
                    &TREMOR_EDGE_MODES,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for tremor motion curves",
                    31,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let amp = params.get_double("amplitude", 0.03, 0.0, 0.25);
        let rot = params.get_double("rotation", 1.5, 0.0, 25.0);
        (amp <= 1e-6 && rot <= 1e-6).then_some(IdentityClip::Source)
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
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if self.is_identity(params, ctx.frame_time).is_some() {
            return output.copy_from(src);
        }

        let xform = TremorTransform::from_params(params, ctx.frame_time);
        let max_x = width.saturating_sub(1) as f32;
        let max_y = height.saturating_sub(1) as f32;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = safe_div_f32(y as f32, max_y, 0.5);
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = safe_div_f32(x as f32, max_x, 0.5);
                *o = xform.sample(src, u, v);
            }
        })
    }
}

/// OpenFX identifier for the Universum Ink Contour stylizer.
pub const INK_CONTOUR_ID: &str = "br.com.bulldog.complements.universum.ink_contour";

const INK_STYLES: [&str; 3] = ["Cel Ink", "Paper Sketch", "Neon Trace"];
const DEFAULT_INK_COLOR: [f64; 4] = [0.04, 0.04, 0.06, 1.0];
const DEFAULT_PAPER_COLOR: [f64; 4] = [0.95, 0.92, 0.85, 1.0];

#[inline]
fn perceptual_rgba(px: Rgba32F) -> Rgba32F {
    let p = px.sanitized();
    let a = safe_clamp_f32(p.a, 0.0, 1.0);
    let c = Rgba32F::new(
        safe_clamp_f32(p.r, 0.0, 1.0),
        safe_clamp_f32(p.g, 0.0, 1.0),
        safe_clamp_f32(p.b, 0.0, 1.0),
        a,
    )
    .from_linear(ColorSpace::Srgb);
    Rgba32F::new(c.r * a, c.g * a, c.b * a, a)
}

#[inline]
fn sobel_channel_sq(top: (f32, f32, f32), mid: (f32, f32), bot: (f32, f32, f32)) -> f32 {
    let gx = (-top.0 + top.2 - 2.0 * mid.0 + 2.0 * mid.1 - bot.0 + bot.2) * 0.25;
    let gy = (-top.0 - 2.0 * top.1 - top.2 + bot.0 + 2.0 * bot.1 + bot.2) * 0.25;
    gx * gx + gy * gy
}

#[inline]
fn sobel_vector_mag(
    top: (Rgba32F, Rgba32F, Rgba32F),
    mid: (Rgba32F, Rgba32F),
    bot: (Rgba32F, Rgba32F, Rgba32F),
) -> f32 {
    let gr = sobel_channel_sq(
        (top.0.r, top.1.r, top.2.r),
        (mid.0.r, mid.1.r),
        (bot.0.r, bot.1.r, bot.2.r),
    );
    let gg = sobel_channel_sq(
        (top.0.g, top.1.g, top.2.g),
        (mid.0.g, mid.1.g),
        (bot.0.g, bot.1.g, bot.2.g),
    );
    let gb = sobel_channel_sq(
        (top.0.b, top.1.b, top.2.b),
        (mid.0.b, mid.1.b),
        (bot.0.b, bot.1.b, bot.2.b),
    );
    let ga = sobel_channel_sq(
        (top.0.a, top.1.a, top.2.a),
        (mid.0.a, mid.1.a),
        (bot.0.a, bot.1.a, bot.2.a),
    );
    gr.max(gg).max(gb).max(ga).sqrt()
}

#[inline]
fn neon_vividness(px: Rgba32F) -> f32 {
    let r = px.r.max(0.0);
    let g = px.g.max(0.0);
    let b = px.b.max(0.0);
    let hi = r.max(g).max(b);
    let lo = r.min(g).min(b);
    (hi - lo) + 0.5 * hi
}

#[inline]
fn pick_neon_tint(center: Rgba32F, neighbors: [Rgba32F; 4]) -> Rgba32F {
    let mut best = center.sanitized();
    let mut best_score = neon_vividness(best);
    for cand in neighbors {
        let c = cand.sanitized();
        let score = neon_vividness(c);
        if score > best_score {
            best_score = score;
            best = c;
        }
    }
    best
}

#[inline]
fn quantize_channel(v: f32, steps: f32) -> f32 {
    let clamped = safe_clamp_f32(v, 0.0, 1.0);
    (clamped * steps).round() / steps
}

/// Resolution-independent Sobel edge contour & cel-quantization stylizer (Cel Ink, Paper Sketch,
/// and luminous Neon Trace).
#[derive(Debug, Default)]
pub struct InkContourEffect;

impl EffectPlugin for InkContourEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: INK_CONTOUR_ID.to_owned(),
            label: "Bulldog Ink Contour".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Resolution-independent Sobel edge contour and tonal cel stylizer with Cel Ink, Paper Sketch, and Neon Trace modes.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "style",
                    "Style",
                    "Artistic contour rendering mode (Cel Ink, Paper Sketch, or Neon Trace)",
                    0,
                    &INK_STYLES,
                ),
                ParamDescriptor::double(
                    "edge_thickness",
                    "Line Scale",
                    "Contour sampling span normalized to the shorter frame dimension",
                    0.002,
                    0.0005,
                    0.015,
                ),
                ParamDescriptor::double(
                    "sensitivity",
                    "Edge Gain",
                    "Gradient multiplier controlling contour boldness",
                    1.8,
                    0.1,
                    8.0,
                ),
                ParamDescriptor::double(
                    "threshold",
                    "Threshold",
                    "Minimum edge gradient before drawing contours (suppresses flat noise)",
                    0.08,
                    0.0,
                    0.8,
                ),
                ParamDescriptor::int(
                    "levels",
                    "Tone Levels",
                    "Number of quantized tonal bands in Cel Ink mode",
                    6,
                    2,
                    16,
                ),
                ParamDescriptor::rgba(
                    "ink_color",
                    "Ink Color",
                    "Contour ink color for Cel Ink and Paper Sketch styles",
                    DEFAULT_INK_COLOR,
                ),
                ParamDescriptor::rgba(
                    "paper_color",
                    "Paper Color",
                    "Background color used in Paper Sketch style",
                    DEFAULT_PAPER_COLOR,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original image (0.0) and stylized contours (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("mix", 1.0, 0.0, 1.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let style = params.get_choice("style", 0, INK_STYLES.len());
        let thickness = params.get_double("edge_thickness", 0.002, 0.0005, 0.015) as f32;
        let sensitivity = params.get_double("sensitivity", 1.8, 0.1, 8.0) as f32;
        let threshold = params.get_double("threshold", 0.08, 0.0, 0.8) as f32;
        let levels = params.get_int("levels", 6, 2, 16) as f32;
        let [ir, ig, ib, _] = params.get_rgba("ink_color", DEFAULT_INK_COLOR);
        let [pr, pg, pb, _] = params.get_rgba("paper_color", DEFAULT_PAPER_COLOR);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        if mix <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let w_f = width as f32;
        let h_f = height as f32;
        let min_dim = w_f.min(h_f);
        let inv_w = safe_div_f32(1.0, w_f, 1.0);
        let inv_h = safe_div_f32(1.0, h_f, 1.0);
        let step_u = (thickness * safe_div_f32(min_dim, w_f, 1.0)).max(inv_w);
        let step_v = (thickness * safe_div_f32(min_dim, h_f, 1.0)).max(inv_h);
        let steps = (levels - 1.0).max(1.0);
        let ink = Rgba32F::new(ir.max(0.0), ig.max(0.0), ib.max(0.0), 1.0);
        let paper = Rgba32F::new(pr.max(0.0), pg.max(0.0), pb.max(0.0), 1.0);

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };
            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let u = (x as f32 + 0.5) * inv_w;

                let raw_tl = src.sample_bilinear(u - step_u, v + step_v, true);
                let raw_tc = src.sample_bilinear(u, v + step_v, true);
                let raw_tr = src.sample_bilinear(u + step_u, v + step_v, true);
                let raw_ml = src.sample_bilinear(u - step_u, v, true);
                let raw_mr = src.sample_bilinear(u + step_u, v, true);
                let raw_bl = src.sample_bilinear(u - step_u, v - step_v, true);
                let raw_bc = src.sample_bilinear(u, v - step_v, true);
                let raw_br = src.sample_bilinear(u + step_u, v - step_v, true);

                let mag = sobel_vector_mag(
                    (
                        perceptual_rgba(raw_tl),
                        perceptual_rgba(raw_tc),
                        perceptual_rgba(raw_tr),
                    ),
                    (perceptual_rgba(raw_ml), perceptual_rgba(raw_mr)),
                    (
                        perceptual_rgba(raw_bl),
                        perceptual_rgba(raw_bc),
                        perceptual_rgba(raw_br),
                    ),
                );
                let raw = safe_clamp_f32((mag - threshold) * sensitivity, 0.0, 1.0);
                let edge = raw * raw * (3.0 - 2.0 * raw);

                let styled = match style {
                    1 => Rgba32F::new(
                        paper.r + (ink.r - paper.r) * edge,
                        paper.g + (ink.g - paper.g) * edge,
                        paper.b + (ink.b - paper.b) * edge,
                        clean.a,
                    ),
                    2 => {
                        let tint = pick_neon_tint(clean, [raw_tc, raw_ml, raw_mr, raw_bc]);
                        let boost = 1.6 * edge;
                        Rgba32F::new(
                            sanitize_f32((tint.r.max(0.0) + 0.12) * boost, 0.0).max(0.0),
                            sanitize_f32((tint.g.max(0.0) + 0.12) * boost, 0.0).max(0.0),
                            sanitize_f32((tint.b.max(0.0) + 0.12) * boost, 0.0).max(0.0),
                            clean.a,
                        )
                    }
                    _ => {
                        let enc = Rgba32F::new(
                            safe_clamp_f32(clean.r, 0.0, 1.0),
                            safe_clamp_f32(clean.g, 0.0, 1.0),
                            safe_clamp_f32(clean.b, 0.0, 1.0),
                            clean.a,
                        )
                        .from_linear(ColorSpace::Srgb);
                        let q = Rgba32F::new(
                            quantize_channel(enc.r, steps),
                            quantize_channel(enc.g, steps),
                            quantize_channel(enc.b, steps),
                            clean.a,
                        )
                        .to_linear(ColorSpace::Srgb);
                        Rgba32F::new(
                            q.r + (ink.r - q.r) * edge,
                            q.g + (ink.g - q.g) * edge,
                            q.b + (ink.b - q.b) * edge,
                            clean.a,
                        )
                    }
                };
                *o = clean.lerp(styled, mix);
            }
        })
    }
}

/// OpenFX identifier for the Universum Whip Shift kinetic motion transition.
pub const WHIP_SHIFT_ID: &str = "br.com.bulldog.complements.universum.whip_shift";

/// Hard upper bound on per-pixel shutter samples for Whip Shift (§0.5).
pub const MAX_WHIP_SAMPLES: usize = 32;

const WHIP_MODES: [&str; 3] = ["Pan Whip", "Punch Zoom", "Vortex Spin"];

#[inline]
fn ease_in_out_cubic(t: f32) -> f32 {
    let p = safe_clamp_f32(t, 0.0, 1.0);
    if p < 0.5 {
        4.0 * p * p * p
    } else {
        let u = -2.0 * p + 2.0;
        1.0 - 0.5 * u * u * u
    }
}

#[inline]
fn smooth_crossfade(p: f32) -> f32 {
    let t = safe_clamp_f32((p - 0.35) / 0.30, 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn sample_mirrored(frame: &LinearFrame, u: f32, v: f32) -> Rgba32F {
    frame.sample_bilinear(mirror_unit(u), mirror_unit(v), true)
}

/// Kinetic motion-blur transition supporting Pan Whip, Punch Zoom, and Vortex Spin trajectories.
#[derive(Debug, Default)]
pub struct WhipShiftTransition;

impl EffectPlugin for WhipShiftTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: WHIP_SHIFT_ID.to_owned(),
            label: "Bulldog Whip Shift".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Kinetic velocity-curved motion-blur transition supporting Pan Whip, Punch Zoom, and Vortex Spin trajectories.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from outgoing (0.0) to incoming (1.0) clip",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "mode",
                    "Motion Style",
                    "Kinetic trajectory (Pan Whip, Punch Zoom, or Vortex Spin)",
                    0,
                    &WHIP_MODES,
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Whip Angle",
                    "Slide direction in degrees for Pan Whip mode (0 = left-to-right)",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Anchor Center",
                    "Normalized pivot center for Punch Zoom and Vortex Spin modes",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "blur_amount",
                    "Shutter Blur",
                    "Peak directional/radial/rotational motion blur at mid-transition",
                    0.14,
                    0.0,
                    0.4,
                ),
                ParamDescriptor::int(
                    "samples",
                    "Shutter Samples",
                    "Number of linear motion-blur taps averaged per pixel",
                    15,
                    3,
                    MAX_WHIP_SAMPLES as i32,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Anchor Center")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                OverlayHandle::angle(
                    "angle_deg",
                    "Whip Angle",
                    Some("center"),
                    [0.5, 0.5],
                    0.22,
                    0.0,
                )
                .with_color([1.0, 0.78, 0.22, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::SpanLine {
                anchor_handle: Some(0),
                anchor_fallback: [0.5, 0.5],
                angle_param: Some("angle_deg".to_owned()),
                angle_offset_deg: 0.0,
                half_length: 0.35,
                color: [1.0, 0.78, 0.22, 0.78],
                dashed: true,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let p = params.get_double("Transition", 0.0, 0.0, 1.0);
        if p <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if p >= 1.0 - 1e-6 {
            Some(IdentityClip::SourceTo)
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
        let Some(from_img) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to_img) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };
        let progress = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        if progress <= 1e-6 {
            return output.copy_from(from_img);
        }
        if progress >= 1.0 - 1e-6 {
            return output.copy_from(to_img);
        }

        let mode = params.get_choice("mode", 0, WHIP_MODES.len());
        let angle = (params.get_double("angle_deg", 0.0, -180.0, 180.0) as f32).to_radians();
        let [cx, cy] = params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let blur = params.get_double("blur_amount", 0.14, 0.0, 0.4) as f32;
        let samples = params.get_int("samples", 15, 3, MAX_WHIP_SAMPLES as i32) as usize;

        let width = from_img.width();
        let height = from_img.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);
        let (dir_y, dir_x) = angle.sin_cos();

        let eased = ease_in_out_cubic(progress);
        let vel = (progress * PI).sin();
        let shutter = blur * vel * vel;
        let blend = smooth_crossfade(progress);
        let half_proj = (0.5 * (dir_x.abs() + dir_y.abs())).max(0.5);
        let full_proj = 2.0 * half_proj;

        // Precompute tap offsets and spin sin/cos tables once per frame.
        let mut t_table = [0.0_f32; MAX_WHIP_SAMPLES];
        let mut spin_from = [(0.0_f32, 1.0_f32); MAX_WHIP_SAMPLES];
        let mut spin_to = [(0.0_f32, 1.0_f32); MAX_WHIP_SAMPLES];
        let denom = (samples.saturating_sub(1)).max(1) as f32;
        let inv_n = 1.0 / samples as f32;
        for k in 0..samples {
            let t = k as f32 / denom - 0.5;
            if let Some(slot) = t_table.get_mut(k) {
                *slot = t;
            }
            let delta = t * shutter * PI;
            if let Some(slot) = spin_from.get_mut(k) {
                *slot = (eased * PI + delta).sin_cos();
            }
            if let Some(slot) = spin_to.get_mut(k) {
                *slot = ((eased - 1.0) * PI + delta).sin_cos();
            }
        }

        // Continuous outward optical-flow zoom factors across the midpoint crossfade.
        let zoom_from = 1.0 + 2.0 * eased;
        let zoom_to = 0.4 + 0.6 * eased;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let (mut ar, mut ag, mut ab, mut aa) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);

                match mode {
                    1 => {
                        // Punch Zoom: both clips expand outward through peak radial blur.
                        let ru = u - cx;
                        let rv = v - cy;
                        for &t in t_table.iter().take(samples) {
                            let s_mod = 1.0 + t * shutter * 1.8;
                            let mut tap = Rgba32F::TRANSPARENT;
                            if blend < 1.0 - 1e-5 {
                                let sf = s_mod / zoom_from;
                                let p_from = sample_mirrored(from_img, cx + ru * sf, cy + rv * sf)
                                    .premultiply();
                                tap = p_from.scale_rgb(1.0 - blend);
                                tap.a = p_from.a * (1.0 - blend);
                            }
                            if blend > 1e-5 {
                                let st = s_mod / zoom_to;
                                let p_to = sample_mirrored(to_img, cx + ru * st, cy + rv * st)
                                    .premultiply();
                                tap.r += p_to.r * blend;
                                tap.g += p_to.g * blend;
                                tap.b += p_to.b * blend;
                                tap.a += p_to.a * blend;
                            }
                            ar += tap.r;
                            ag += tap.g;
                            ab += tap.b;
                            aa += tap.a;
                        }
                    }
                    2 => {
                        // Vortex Spin: continuous angular velocity rotation with spin shutter blur.
                        let ix = (u - cx) * aspect;
                        let iy = v - cy;
                        for k in 0..samples {
                            let mut tap = Rgba32F::TRANSPARENT;
                            if blend < 1.0 - 1e-5
                                && let Some(&(sf, cf)) = spin_from.get(k)
                            {
                                let rx = ix * cf - iy * sf;
                                let ry = ix * sf + iy * cf;
                                let p_from =
                                    sample_mirrored(from_img, cx + rx * inv_aspect, cy + ry)
                                        .premultiply();
                                tap = p_from.scale_rgb(1.0 - blend);
                                tap.a = p_from.a * (1.0 - blend);
                            }
                            if blend > 1e-5
                                && let Some(&(st, ct)) = spin_to.get(k)
                            {
                                let rx = ix * ct - iy * st;
                                let ry = ix * st + iy * ct;
                                let p_to = sample_mirrored(to_img, cx + rx * inv_aspect, cy + ry)
                                    .premultiply();
                                tap.r += p_to.r * blend;
                                tap.g += p_to.g * blend;
                                tap.b += p_to.b * blend;
                                tap.a += p_to.a * blend;
                            }
                            ar += tap.r;
                            ag += tap.g;
                            ab += tap.b;
                            aa += tap.a;
                        }
                    }
                    _ => {
                        // Pan Whip: seamless edge-to-edge slide along `angle_deg` with shutter blur.
                        let proj = (u - 0.5) * dir_x + (v - 0.5) * dir_y;
                        for &t in t_table.iter().take(samples) {
                            let s_k = eased + t * shutter;
                            let seam = -half_proj + full_proj * s_k;
                            let tap = if proj >= seam {
                                let shift = s_k * full_proj;
                                sample_mirrored(from_img, u - dir_x * shift, v - dir_y * shift)
                            } else {
                                let shift = (s_k - 1.0) * full_proj;
                                sample_mirrored(to_img, u - dir_x * shift, v - dir_y * shift)
                            }
                            .premultiply();
                            ar += tap.r;
                            ag += tap.g;
                            ab += tap.b;
                            aa += tap.a;
                        }
                    }
                }

                *o = Rgba32F::new(ar * inv_n, ag * inv_n, ab * inv_n, aa * inv_n).unpremultiply();
            }
        })
    }
}

/// OpenFX identifier for the Universum Fractal Field procedural noise generator.
pub const FRACTAL_FIELD_ID: &str = "br.com.bulldog.complements.universum.fractal_field";

const MAX_FRACTAL_OCTAVES: u32 = 6;
const FRACTAL_MODES: [&str; 3] = ["Smooth Cloud", "Ridged Silk", "Domain Warp"];
const FRACTAL_BLEND_MODES: [&str; 4] = ["Replace", "Screen", "Overlay", "Multiply"];
const DEFAULT_FRACTAL_COLOR_A: [f64; 4] = [0.03, 0.06, 0.16, 1.0];
const DEFAULT_FRACTAL_COLOR_B: [f64; 4] = [0.25, 0.72, 0.96, 1.0];

#[inline]
fn lattice_val_3d(ix: i32, iy: i32, iz: i32, seed: u64) -> f32 {
    let h = hash_u64(
        (ix as i64 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ (iy as i64 as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
            ^ (iz as i64 as u64).wrapping_mul(0x94D0_49BB_1331_11EB)
            ^ seed,
    );
    ((h >> 40) as f32) * (1.0 / 16_777_215.0)
}

#[inline]
fn quintic_fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn noise_3d(x: f32, y: f32, z: f32, seed: u64) -> f32 {
    let fx = x.floor();
    let fy = y.floor();
    let fz = z.floor();
    let ix = fx as i32;
    let iy = fy as i32;
    let iz = fz as i32;
    let ux = quintic_fade(x - fx);
    let uy = quintic_fade(y - fy);
    let uz = quintic_fade(z - fz);

    let c000 = lattice_val_3d(ix, iy, iz, seed);
    let c100 = lattice_val_3d(ix.wrapping_add(1), iy, iz, seed);
    let c010 = lattice_val_3d(ix, iy.wrapping_add(1), iz, seed);
    let c110 = lattice_val_3d(ix.wrapping_add(1), iy.wrapping_add(1), iz, seed);
    let c001 = lattice_val_3d(ix, iy, iz.wrapping_add(1), seed);
    let c101 = lattice_val_3d(ix.wrapping_add(1), iy, iz.wrapping_add(1), seed);
    let c011 = lattice_val_3d(ix, iy.wrapping_add(1), iz.wrapping_add(1), seed);
    let c111 = lattice_val_3d(
        ix.wrapping_add(1),
        iy.wrapping_add(1),
        iz.wrapping_add(1),
        seed,
    );

    let x00 = c000 + (c100 - c000) * ux;
    let x10 = c010 + (c110 - c010) * ux;
    let x01 = c001 + (c101 - c001) * ux;
    let x11 = c011 + (c111 - c011) * ux;
    let y0 = x00 + (x10 - x00) * uy;
    let y1 = x01 + (x11 - x01) * uy;
    y0 + (y1 - y0) * uz
}

#[inline]
fn fbm_3d(mut x: f32, mut y: f32, mut z: f32, octaves: u32, ridged: bool, seed: u64) -> f32 {
    let mut sum = 0.0_f32;
    let mut amp = 0.5_f32;
    let mut norm = 0.0_f32;
    let octs = octaves.clamp(1, MAX_FRACTAL_OCTAVES);
    for oct in 0..octs {
        let n = noise_3d(x, y, z, seed.wrapping_add(u64::from(oct) * 0x517C_C1B7));
        let v = if ridged {
            let r = 1.0 - (2.0 * n - 1.0).abs();
            r * r
        } else {
            n
        };
        sum += v * amp;
        norm += amp;
        // Orthonormal rotation + lacunarity 2.02 eliminates axis-aligned grid artifacts.
        let nx = (0.8 * x - 0.6 * y) * 2.02 + 13.7;
        let ny = (0.6 * x + 0.8 * y) * 2.02 + 7.3;
        x = nx;
        y = ny;
        z = z * 1.45 + 3.1;
        amp *= 0.5;
    }
    safe_div_f32(sum, norm, 0.5)
}

#[inline]
fn blend_channel(base: f32, layer: f32, mode: usize) -> f32 {
    match mode {
        1 => {
            let sa = safe_clamp_f32(base, 0.0, 1.0);
            let sb = safe_clamp_f32(layer, 0.0, 1.0);
            let hdr = (base - 1.0).max(0.0) + (layer - 1.0).max(0.0);
            1.0 - (1.0 - sa) * (1.0 - sb) + hdr
        }
        2 => {
            let sa = safe_clamp_f32(base, 0.0, 1.0);
            let sb = safe_clamp_f32(layer, 0.0, 1.0);
            let hdr = (base - 1.0).max(0.0);
            let blended = if sa < 0.5 {
                2.0 * sa * sb
            } else {
                1.0 - 2.0 * (1.0 - sa) * (1.0 - sb)
            };
            blended + hdr
        }
        _ => base * layer.max(0.0),
    }
}

/// Deterministic procedural multi-octave 3D-evolved fractal noise backdrop and texture overlay.
#[derive(Debug, Default)]
pub struct FractalFieldEffect;

impl EffectPlugin for FractalFieldEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FRACTAL_FIELD_ID.to_owned(),
            label: "Bulldog Fractal Field".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Deterministic procedural fractal noise generator and overlay with Smooth Cloud, Ridged Silk, and Domain Warp modes.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Pattern",
                    "Procedural fractal synthesis algorithm (Smooth Cloud, Ridged Silk, or Domain Warp)",
                    0,
                    &FRACTAL_MODES,
                ),
                ParamDescriptor::double(
                    "scale",
                    "Scale",
                    "Spatial pattern frequency normalized to the shorter frame dimension",
                    4.0,
                    0.5,
                    24.0,
                ),
                ParamDescriptor::int(
                    "octaves",
                    "Octaves",
                    "Number of fractal detail octaves",
                    5,
                    1,
                    MAX_FRACTAL_OCTAVES as i32,
                ),
                ParamDescriptor::double(
                    "contrast",
                    "Contrast",
                    "Contrast shaping around mid-density",
                    1.2,
                    0.2,
                    4.0,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Evolution Speed",
                    "Deterministic temporal evolution rate across frames",
                    0.35,
                    0.0,
                    5.0,
                ),
                ParamDescriptor::rgba(
                    "color_a",
                    "Shadow Color",
                    "Linear color at low field density",
                    DEFAULT_FRACTAL_COLOR_A,
                ),
                ParamDescriptor::rgba(
                    "color_b",
                    "Highlight Color",
                    "Linear color at high field density",
                    DEFAULT_FRACTAL_COLOR_B,
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How the generated fractal field combines with the source clip",
                    0,
                    &FRACTAL_BLEND_MODES,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Master blend strength (0.0 = bypass)",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic lattice seed",
                    11,
                    0,
                    10_000,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("opacity", 1.0, 0.0, 1.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let mode = params.get_choice("mode", 0, FRACTAL_MODES.len());
        let scale = params.get_double("scale", 4.0, 0.5, 24.0) as f32;
        let octaves = params.get_int("octaves", 5, 1, MAX_FRACTAL_OCTAVES as i32) as u32;
        let contrast = params.get_double("contrast", 1.2, 0.2, 4.0) as f32;
        let speed = params.get_double("speed", 0.35, 0.0, 5.0);
        let [ar, ag, ab, _] = params.get_rgba("color_a", DEFAULT_FRACTAL_COLOR_A);
        let [br, bg, bb, _] = params.get_rgba("color_b", DEFAULT_FRACTAL_COLOR_B);
        let blend_mode = params.get_choice("blend_mode", 0, FRACTAL_BLEND_MODES.len());
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;
        let seed = params.get_int("seed", 11, 0, 10_000) as u64;

        if opacity <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let w_f = width as f32;
        let h_f = height as f32;
        let min_dim = w_f.min(h_f).max(1.0);
        let inv_w = safe_div_f32(1.0, w_f, 1.0);
        let inv_h = safe_div_f32(1.0, h_f, 1.0);
        let aspect_x = safe_div_f32(w_f, min_dim, 1.0);
        let aspect_y = safe_div_f32(h_f, min_dim, 1.0);
        let z_time = (sanitize_f64(ctx.frame_time, 0.0).clamp(-1e6, 1e6) * speed * 0.04) as f32;
        let ca = (ar.max(0.0), ag.max(0.0), ab.max(0.0));
        let cb = (br.max(0.0), bg.max(0.0), bb.max(0.0));

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let py = (v - 0.5) * scale * aspect_y;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };
            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let px = (u - 0.5) * scale * aspect_x;

                let raw = match mode {
                    1 => fbm_3d(px, py, z_time, octaves, true, seed),
                    2 => {
                        let warp_octs = octaves.min(3);
                        let wx = fbm_3d(px, py, z_time, warp_octs, false, seed ^ 0xA1B2_C3D4);
                        let wy = fbm_3d(
                            px + 5.2,
                            py + 1.3,
                            z_time + 2.7,
                            warp_octs,
                            false,
                            seed ^ 0xD4C3_B2A1,
                        );
                        fbm_3d(
                            px + (wx - 0.5) * 2.4,
                            py + (wy - 0.5) * 2.4,
                            z_time,
                            octaves,
                            false,
                            seed,
                        )
                    }
                    _ => fbm_3d(px, py, z_time, octaves, false, seed),
                };

                let shaped = safe_clamp_f32((raw - 0.5) * contrast + 0.5, 0.0, 1.0);
                let t = shaped * shaped * (3.0 - 2.0 * shaped);
                let fr = ca.0 + (cb.0 - ca.0) * t;
                let fg = ca.1 + (cb.1 - ca.1) * t;
                let fb = ca.2 + (cb.2 - ca.2) * t;

                let clean = s.sanitized();
                if blend_mode == 0 {
                    if opacity >= 1.0 - 1e-6 {
                        *o = Rgba32F::new(fr, fg, fb, 1.0);
                    } else {
                        let out_a = safe_clamp_f32(opacity + clean.a * (1.0 - opacity), 0.0, 1.0);
                        let pre_r = fr * opacity + clean.r.max(0.0) * clean.a * (1.0 - opacity);
                        let pre_g = fg * opacity + clean.g.max(0.0) * clean.a * (1.0 - opacity);
                        let pre_b = fb * opacity + clean.b.max(0.0) * clean.a * (1.0 - opacity);
                        let inv_a = safe_div_f32(1.0, out_a, 0.0);
                        *o = Rgba32F::new(
                            sanitize_f32(pre_r * inv_a, 0.0).max(0.0),
                            sanitize_f32(pre_g * inv_a, 0.0).max(0.0),
                            sanitize_f32(pre_b * inv_a, 0.0).max(0.0),
                            out_a,
                        );
                    }
                } else if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                } else {
                    let br_c = blend_channel(clean.r.max(0.0), fr, blend_mode);
                    let bg_c = blend_channel(clean.g.max(0.0), fg, blend_mode);
                    let bb_c = blend_channel(clean.b.max(0.0), fb, blend_mode);
                    let blended = Rgba32F::new(
                        sanitize_f32(br_c, 0.0).max(0.0),
                        sanitize_f32(bg_c, 0.0).max(0.0),
                        sanitize_f32(bb_c, 0.0).max(0.0),
                        clean.a,
                    );
                    *o = clean.lerp(blended, opacity);
                }
            }
        })
    }
}

/// OpenFX identifier for the Universum Signal Cut glitch transition.
pub const SIGNAL_CUT_ID: &str = "br.com.bulldog.complements.universum.signal_cut";

#[inline]
fn sample_chroma_split(img: &LinearFrame, u: f32, v: f32, chroma_du: f32) -> Rgba32F {
    let center = sample_mirrored(img, u, v);
    if chroma_du.abs() <= 1e-6 {
        return center;
    }
    let left = sample_mirrored(img, u - chroma_du, v);
    let right = sample_mirrored(img, u + chroma_du, v);
    Rgba32F::new(right.r, center.g, left.b, center.a)
}

/// Deterministic analog/digital signal-tear transition with horizontal slice displacement,
/// chromatic RGB channel split, and scanline static surge.
#[derive(Debug, Default)]
pub struct SignalCutTransition;

impl EffectPlugin for SignalCutTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SIGNAL_CUT_ID.to_owned(),
            label: "Bulldog Signal Cut".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Deterministic signal-tear transition with horizontal band displacement, RGB chromatic split, and analog static surge.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress (0.0 = SourceFrom, 1.0 = SourceTo)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "slices",
                    "Horizontal Bands",
                    "Number of horizontal glitch bands across frame height",
                    18,
                    4,
                    64,
                ),
                ParamDescriptor::double(
                    "displacement",
                    "Tear Offset",
                    "Peak horizontal band displacement normalized to frame width",
                    0.16,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::double(
                    "chroma_split",
                    "Chroma Split",
                    "Peak horizontal RGB channel separation normalized to frame width",
                    0.035,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "static_burst",
                    "Static Burst",
                    "Peak analog snow and scanline interference at midpoint",
                    0.25,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic glitch sequence seed",
                    7,
                    0,
                    10_000,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let p = params.get_double("Transition", 0.0, 0.0, 1.0);
        if p <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if p >= 1.0 - 1e-6 {
            Some(IdentityClip::SourceTo)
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
        let Some(from_img) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to_img) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };

        let progress = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        if progress <= 1e-6 {
            return output.copy_from(from_img);
        }
        if progress >= 1.0 - 1e-6 {
            return output.copy_from(to_img);
        }

        let slices = params.get_int("slices", 18, 4, 64);
        let displacement = params.get_double("displacement", 0.16, 0.0, 0.5) as f32;
        let chroma_split = params.get_double("chroma_split", 0.035, 0.0, 0.15) as f32;
        let static_burst = params.get_double("static_burst", 0.25, 0.0, 1.0) as f32;
        let seed = params.get_int("seed", 7, 0, 10_000) as u64;

        let width = from_img.width().max(to_img.width());
        let height = from_img.height().max(to_img.height());
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let slices_f = slices as f32;
        let peak = (4.0 * progress * (1.0 - progress)).powf(1.25);
        let step_bucket = (progress * 16.0).floor() as u64;
        let step_key = step_bucket.wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ frame_time_to_key(ctx.frame_time)
            ^ seed.wrapping_mul(0xBF58_476D_1CE4_E5B9);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let band = ((v * slices_f).floor() as i32).clamp(0, slices.saturating_sub(1)) as u64;
            let h_band = hash_u64(band.wrapping_mul(0x94D0_49BB_1331_11EB) ^ step_key);
            let jitter = ((h_band & 0xFFFF) as f32 / 32_767.5) - 1.0;
            let tear_prob = ((h_band >> 32) & 0xFF) as f32 / 255.0;
            let tear_weight = if tear_prob > 0.62 { 1.0 } else { 0.25 };
            let du = jitter * displacement * peak * tear_weight;
            let chroma_du = chroma_split * peak * (0.4 + 0.6 * tear_weight);
            let band_cut = 0.20 + 0.60 * (((h_band >> 16) & 0xFFFF) as f32 / 65_535.0);
            let scan_mod = 1.0 - 0.16 * peak * ((y % 2) as f32);

            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let sub_tile = ((u * 4.0).floor() as u64).min(3);
                let h_tile = hash_u64(h_band ^ sub_tile.wrapping_mul(0x517C_C1B7));
                let tile_jitter = (((h_tile & 0xFF) as f32 / 255.0) - 0.5) * 0.16;
                let local_cut = safe_clamp_f32(band_cut + tile_jitter, 0.12, 0.88);
                let raw_mix = safe_clamp_f32((progress - local_cut + 0.06) / 0.12, 0.0, 1.0);
                let to_weight = raw_mix * raw_mix * (3.0 - 2.0 * raw_mix);

                let su = u + du;
                let px = if to_weight <= 1e-5 {
                    sample_chroma_split(from_img, su, v, chroma_du)
                } else if to_weight >= 1.0 - 1e-5 {
                    sample_chroma_split(to_img, su, v, chroma_du)
                } else {
                    let a = sample_chroma_split(from_img, su, v, chroma_du).premultiply();
                    let b = sample_chroma_split(to_img, su, v, chroma_du).premultiply();
                    a.lerp(b, to_weight).unpremultiply()
                };

                if px.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let snow =
                    hash_2d_signed(x as i32, y as i32, step_key, seed) * static_burst * peak * 0.42;
                *o = Rgba32F::new(
                    sanitize_f32(px.r * scan_mod + snow, 0.0).max(0.0),
                    sanitize_f32(px.g * scan_mod + snow, 0.0).max(0.0),
                    sanitize_f32(px.b * scan_mod + snow, 0.0).max(0.0),
                    px.a,
                );
            }
        })
    }
}

/// Returns static descriptors for every plugin in the Universum suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// OpenFX identifier for the Universum CRT Display emulation effect.
pub const CRT_DISPLAY_ID: &str = "br.com.bulldog.complements.universum.crt_display";

/// Full cathode-ray tube display emulation with barrel glass curvature, RGB phosphor
/// aperture grille, resolution-independent scanlines, convergence shift, tube vignette,
/// and linear phosphor bloom.
#[derive(Debug, Default)]
pub struct CrtDisplayEffect;

impl EffectPlugin for CrtDisplayEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CRT_DISPLAY_ID.to_owned(),
            label: "Bulldog CRT Display".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Cathode-ray tube display emulation with barrel curvature, RGB phosphor mask, normalized scanlines, convergence misregistration, vignette, and bloom.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "curvature",
                    "Tube Curvature",
                    "Spherical barrel distortion and rounded glass bezel masking",
                    0.18,
                    0.0,
                    0.8,
                ),
                ParamDescriptor::double(
                    "scanline_strength",
                    "Scanline Depth",
                    "Intensity of horizontal electron-beam scanline modulation",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "scanline_count",
                    "Scanline Count",
                    "Resolution-independent number of virtual TV scanlines across frame height",
                    240,
                    40,
                    720,
                ),
                ParamDescriptor::double(
                    "phosphor_mask",
                    "Phosphor Mask",
                    "Visibility of RGB aperture-grille subpixel phosphor triads",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "mask_density",
                    "Phosphor Triads",
                    "Resolution-independent number of RGB phosphor triads across frame width",
                    320,
                    60,
                    960,
                ),
                ParamDescriptor::double(
                    "convergence",
                    "RGB Convergence",
                    "Normalized horizontal R/B electron-gun misregistration toward tube corners",
                    0.0025,
                    0.0,
                    0.025,
                ),
                ParamDescriptor::double(
                    "bloom",
                    "Phosphor Bloom",
                    "Soft linear phosphor halation bleed over adjacent scanlines",
                    0.35,
                    0.0,
                    1.5,
                ),
                ParamDescriptor::double(
                    "vignette",
                    "Tube Vignette",
                    "Edge light falloff across the curved CRT faceplate",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "flicker",
                    "Refresh Flicker",
                    "Subtle deterministic CRT vertical-refresh luminance flicker",
                    0.05,
                    0.0,
                    0.4,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and CRT display emulation (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("mix", 1.0, 0.0, 1.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        if mix <= 1e-6 {
            return output.copy_from(src);
        }

        let curvature = params.get_double("curvature", 0.18, 0.0, 0.8) as f32;
        let scanline_strength = params.get_double("scanline_strength", 0.45, 0.0, 1.0) as f32;
        let scanline_count = params.get_int("scanline_count", 240, 40, 720) as f32;
        let phosphor_mask = params.get_double("phosphor_mask", 0.35, 0.0, 1.0) as f32;
        let mask_density = params.get_int("mask_density", 320, 60, 960) as f32;
        let convergence = params.get_double("convergence", 0.0025, 0.0, 0.025) as f32;
        let bloom = params.get_double("bloom", 0.35, 0.0, 1.5) as f32;
        let vignette = params.get_double("vignette", 0.35, 0.0, 1.0) as f32;
        let flicker = params.get_double("flicker", 0.05, 0.0, 0.4) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        // Optional pooled phosphor bloom buffer computed once per frame.
        let mut bloom_buf = if bloom > 1e-5 {
            let radius_px = normalized_radius_to_pixels(0.012, width, height, MAX_BLUR_RADIUS_PX);
            if radius_px > 0 {
                let mut tmp = pool.acquire(width, height)?;
                let mut scratch = match pool.acquire(width, height) {
                    Ok(buf) => buf,
                    Err(err) => {
                        pool.release(tmp);
                        return Err(err);
                    }
                };
                let blur_res =
                    gaussian_approx_blur(src, &mut tmp, &mut scratch, radius_px, ctx.abort);
                pool.release(scratch);
                if let Err(err) = blur_res {
                    pool.release(tmp);
                    return Err(err);
                }
                Some(tmp)
            } else {
                None
            }
        } else {
            None
        };

        let t = sanitize_f64(ctx.frame_time, 0.0) as f32;
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let bezel_corner = (curvature * 0.16).min(0.14);
        let bezel_inner = (1.0 - bezel_corner).max(0.5);
        let src_pixels = src.pixels();
        let w_usize = width as usize;
        let bloom_ref = bloom_buf.as_ref();

        let render_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let cy = v * 2.0 - 1.0;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (orig, out_px)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let cx = u * 2.0 - 1.0;
                let r2 = cx * cx + cy * cy;

                let warp = 1.0 + curvature * 0.42 * r2;
                let wx = cx * warp;
                let wy = cy * warp;
                let wu = 0.5 * (wx + 1.0);
                let wv = 0.5 * (wy + 1.0);

                // Anti-aliased rounded glass bezel mask for curved tubes.
                let bezel_mask = if curvature > 1e-4 {
                    let qx = (wx.abs() - bezel_inner).max(0.0);
                    let qy = (wy.abs() - bezel_inner).max(0.0);
                    let sdf = (qx * qx + qy * qy).sqrt() - bezel_corner;
                    1.0 - safe_clamp_f32((sdf + 0.008) / 0.016, 0.0, 1.0)
                } else if (0.0..=1.0).contains(&wu) && (0.0..=1.0).contains(&wv) {
                    1.0
                } else {
                    0.0
                };

                let crt_px = if bezel_mask <= 1e-5 {
                    Rgba32F::new(0.0, 0.0, 0.0, orig.sanitized().a)
                } else {
                    let conv = convergence * (0.35 + 0.65 * r2.min(2.0));
                    let sample_r = src.sample_bilinear(wu + conv, wv, false);
                    let sample_g = src.sample_bilinear(wu, wv, false);
                    let sample_b = src.sample_bilinear(wu - conv, wv, false);
                    let mut r = sample_r.r.max(0.0);
                    let mut g = sample_g.g.max(0.0);
                    let mut b = sample_b.b.max(0.0);
                    let alpha = sample_g.a;

                    // Phosphor halation bloom added before scanline/mask attenuation.
                    if let Some(b_frame) = bloom_ref {
                        let bp = b_frame.sample_bilinear(wu, wv, false);
                        let gain = bloom * 0.55;
                        r += bp.r.max(0.0) * gain;
                        g += bp.g.max(0.0) * gain;
                        b += bp.b.max(0.0) * gain;
                    }

                    // Resolution-independent scanlines (bright beams widen slightly).
                    if scanline_strength > 1e-5 {
                        let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).min(1.0);
                        let wave = 0.5 + 0.5 * (wv * scanline_count * TAU).cos();
                        let eff_depth = scanline_strength * (1.0 - 0.35 * luma);
                        let scan_gain = (1.0 - eff_depth) + eff_depth * (0.15 + 1.15 * wave);
                        r *= scan_gain;
                        g *= scan_gain;
                        b *= scan_gain;
                    }

                    // Resolution-independent RGB aperture-grille phosphor triads.
                    if phosphor_mask > 1e-5 {
                        let phase = wu * mask_density * TAU;
                        let mr = 1.0 + phosphor_mask * 0.45 * phase.cos();
                        let mg = 1.0 + phosphor_mask * 0.45 * (phase - TAU / 3.0).cos();
                        let mb = 1.0 + phosphor_mask * 0.45 * (phase - 2.0 * TAU / 3.0).cos();
                        r *= mr.max(0.2);
                        g *= mg.max(0.2);
                        b *= mb.max(0.2);
                    }

                    // Tube edge vignette + deterministic vertical refresh flicker.
                    let vig = (1.0 - vignette * 0.52 * r2.min(1.8)).max(0.05);
                    let flk = 1.0 + flicker * 0.14 * (t * 1.9 + wv * 5.0).sin();
                    let gain = vig * flk * bezel_mask;

                    Rgba32F::new(
                        sanitize_f32(r * gain, 0.0).max(0.0),
                        sanitize_f32(g * gain, 0.0).max(0.0),
                        sanitize_f32(b * gain, 0.0).max(0.0),
                        alpha,
                    )
                };

                *out_px = if mix >= 1.0 - 1e-6 {
                    crt_px
                } else {
                    orig.sanitized().lerp(crt_px, mix)
                };
            }
        });

        if let Some(tmp) = bloom_buf.take() {
            pool.release(tmp);
        }
        render_res
    }
}

/// OpenFX identifier for the Universum HUD Rings procedural vector overlay.
pub const HUD_RINGS_ID: &str = "br.com.bulldog.complements.universum.hud_rings";

const HUD_BLEND_MODES: [&str; 2] = ["Add (Glow)", "Normal Over"];
const DEFAULT_HUD_PRIMARY: [f64; 4] = [0.15, 0.88, 1.0, 1.0];
const DEFAULT_HUD_ACCENT: [f64; 4] = [1.0, 0.45, 0.12, 1.0];
const MAX_HUD_RINGS: usize = 8;

#[derive(Clone, Copy)]
struct HudRingSpec {
    r: f32,
    half_w: f32,
    segments: f32,
    duty: f32,
    angle_offset: f32,
    use_accent: bool,
}

#[inline]
fn aa_coverage(dist: f32, aa: f32) -> f32 {
    let t = safe_clamp_f32(0.5 - safe_div_f32(dist, aa, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Deterministic analytical SDF vector HUD overlay generating concentric segmented arcs,
/// counter-rotating radial tick scales, crosshair reticles, and holographic glow.
#[derive(Debug, Default)]
pub struct HudRingsEffect;

impl EffectPlugin for HudRingsEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: HUD_RINGS_ID.to_owned(),
            label: "Bulldog HUD Rings".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Deterministic analytical SDF vector HUD overlay with concentric segmented arcs, radial dial ticks, and crosshair reticle in linear light.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "center",
                    "Center",
                    "Normalized center position of the HUD reticle",
                    [0.5, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::double(
                    "radius",
                    "Outer Radius",
                    "Normalized outer HUD radius relative to frame height",
                    0.36,
                    0.05,
                    0.95,
                ),
                ParamDescriptor::int(
                    "rings",
                    "Ring Count",
                    "Number of concentric segmented vector rings",
                    4,
                    1,
                    MAX_HUD_RINGS as i32,
                ),
                ParamDescriptor::double(
                    "stroke_width",
                    "Stroke Width",
                    "Normalized line thickness relative to frame height",
                    0.004,
                    0.001,
                    0.025,
                ),
                ParamDescriptor::int(
                    "tick_count",
                    "Dial Ticks",
                    "Number of graduated radial tick marks around the measurement ring",
                    36,
                    0,
                    120,
                ),
                ParamDescriptor::double(
                    "rotation_speed",
                    "Rotation Speed",
                    "Counter-rotating angular velocity over timeline time",
                    0.45,
                    -3.0,
                    3.0,
                ),
                ParamDescriptor::boolean(
                    "reticle",
                    "Center Reticle",
                    "Draws inner precision crosshair reticle and center marker",
                    true,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Master visibility of the HUD overlay (0 = off)",
                    0.85,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "primary_color",
                    "Primary Color",
                    "Linear color of primary rings and dial scales",
                    DEFAULT_HUD_PRIMARY,
                ),
                ParamDescriptor::rgba(
                    "accent_color",
                    "Accent Color",
                    "Linear color of accent arcs, major ticks, and center dot",
                    DEFAULT_HUD_ACCENT,
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "Additive holographic glow or standard alpha-over graphic composite",
                    0,
                    &HUD_BLEND_MODES,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed selecting arc dash counts, duty cycles, and phases",
                    404,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "HUD Center")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                OverlayHandle::radius(
                    "radius",
                    "Outer Radius",
                    Some("center"),
                    [0.5, 0.5],
                    0.0,
                    0.5,
                )
                .with_color([1.0, 0.78, 0.22, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::Circle {
                center_handle: Some(0),
                center_fallback: [0.5, 0.5],
                radius_param: "radius".to_owned(),
                radius_scale: 0.5,
                color: [0.18, 0.90, 1.0, 0.80],
                dashed: false,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("opacity", 0.85, 0.0, 1.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let opacity = params.get_double("opacity", 0.85, 0.0, 1.0) as f32;
        if opacity <= 1e-6 {
            return output.copy_from(src);
        }

        let [cu, cv] = params.get_point2d("center", [0.5, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let outer_r = params.get_double("radius", 0.36, 0.05, 0.95) as f32;
        let ring_count = params.get_int("rings", 4, 1, MAX_HUD_RINGS as i32) as usize;
        let stroke_w = params.get_double("stroke_width", 0.004, 0.001, 0.025) as f32;
        let tick_count = params.get_int("tick_count", 36, 0, 120) as u32;
        let rot_speed = params.get_double("rotation_speed", 0.45, -3.0, 3.0) as f32;
        let show_reticle = params.get_bool("reticle", true);
        let [pr, pg, pb, _] = params.get_rgba("primary_color", DEFAULT_HUD_PRIMARY);
        let [ar, ag, ab, _] = params.get_rgba("accent_color", DEFAULT_HUD_ACCENT);
        let additive = params.get_choice("blend_mode", 0, HUD_BLEND_MODES.len()) == 0;
        let seed = params.get_int("seed", 404, 0, 999_999) as u64;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aa = safe_div_f32(1.35, height.max(1) as f32, 0.002);
        let t = (sanitize_f64(ctx.frame_time, 0.0) * 0.04) as f32;

        let cx = cu * aspect;
        let cy = cv;

        // Precompute bounded concentric ring specifications on stack (zero heap allocation).
        let mut specs = [HudRingSpec {
            r: 0.1,
            half_w: 0.002,
            segments: 1.0,
            duty: 1.0,
            angle_offset: 0.0,
            use_accent: false,
        }; MAX_HUD_RINGS];

        let hash_unit = |salt: u64| -> f32 {
            let h = hash_u64(seed.wrapping_mul(0x9e37_79b9).wrapping_add(salt));
            ((h >> 40) as f32) * (1.0 / 16_777_216.0)
        };

        for (i, slot) in specs.iter_mut().take(ring_count).enumerate() {
            let frac = (i as f32 + 1.0) / ring_count as f32;
            let r = outer_r * (0.28 + 0.72 * frac);
            let h0 = hash_unit((i as u64 + 1) * 19);
            let h1 = hash_unit((i as u64 + 1) * 43);
            let h2 = hash_unit((i as u64 + 1) * 71);
            let segs = if i == ring_count - 1 {
                2.0 + (h0 * 4.0).floor()
            } else if i % 2 == 0 {
                3.0 + (h0 * 5.0).floor()
            } else {
                1.0
            };
            let duty = if segs <= 1.5 { 1.0 } else { 0.42 + 0.34 * h1 };
            let dir = if i % 2 == 0 { 1.0 } else { -1.0 };
            let rate = dir * rot_speed * (0.65 + 0.75 * h2);
            *slot = HudRingSpec {
                r,
                half_w: stroke_w * if i % 3 == 0 { 0.85 } else { 0.5 },
                segments: segs,
                duty,
                angle_offset: h2 * TAU + t * rate,
                use_accent: i == ring_count / 2 && ring_count >= 3,
            };
        }

        let tick_r_base = outer_r * 0.76;
        let tick_minor_len = (outer_r * 0.045).max(stroke_w * 2.5);
        let tick_major_len = tick_minor_len * 1.9;
        let tick_spin = -t * rot_speed * 0.35;
        let tick_step = if tick_count > 0 {
            TAU / tick_count as f32
        } else {
            TAU
        };
        let half_stroke = stroke_w * 0.5;
        let reticle_inner = outer_r * 0.06;
        let reticle_outer = outer_r * 0.22;
        let glow_inv = safe_div_f32(1.0, stroke_w * 3.8, 50.0);

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let dy = py - cy;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let px = (x as f32 + 0.5) * inv_w * aspect;
                let dx = px - cx;
                let r = (dx * dx + dy * dy).sqrt();
                let theta = dy.atan2(dx).rem_euclid(TAU);

                let mut prim_cov = 0.0_f32;
                let mut acc_cov = 0.0_f32;
                let mut min_sdf = f32::INFINITY;

                // 1. Concentric segmented vector rings.
                for ring in specs.iter().take(ring_count) {
                    let dr = (r - ring.r).abs() - ring.half_w;
                    let mut d = dr;
                    if ring.segments > 1.5 && r > 1e-4 {
                        let sector = TAU / ring.segments;
                        let a = (theta + ring.angle_offset).rem_euclid(sector);
                        let half_arc = 0.5 * sector * ring.duty;
                        let ang_dist = (a - 0.5 * sector).abs() - half_arc;
                        let arc_len_dist = ang_dist * r;
                        d = d.max(arc_len_dist);
                    }
                    min_sdf = min_sdf.min(d);
                    let cov = aa_coverage(d, aa);
                    if ring.use_accent {
                        acc_cov = acc_cov.max(cov);
                    } else {
                        prim_cov = prim_cov.max(cov);
                    }
                }

                // 2. Graduated radial dial ticks.
                if tick_count > 0
                    && r > tick_r_base - aa * 2.0
                    && r < tick_r_base + tick_major_len + aa * 2.0
                {
                    let a_rot = (theta + tick_spin).rem_euclid(TAU);
                    let tick_idx = (a_rot / tick_step).round() as u32 % tick_count;
                    let local_a =
                        ((a_rot + 0.5 * tick_step).rem_euclid(tick_step)) - 0.5 * tick_step;
                    let is_major = tick_idx % 6 == 0;
                    let t_len = if is_major {
                        tick_major_len
                    } else {
                        tick_minor_len
                    };
                    let d_ang =
                        local_a.abs() * r - half_stroke * if is_major { 0.85 } else { 0.55 };
                    let d_rad = (r - (tick_r_base + 0.5 * t_len)).abs() - 0.5 * t_len;
                    let d_tick = d_ang.max(d_rad);
                    min_sdf = min_sdf.min(d_tick);
                    let cov = aa_coverage(d_tick, aa);
                    if is_major {
                        acc_cov = acc_cov.max(cov);
                    } else {
                        prim_cov = prim_cov.max(cov * 0.85);
                    }
                }

                // 3. Center crosshair reticle + precision dot.
                if show_reticle && r < reticle_outer + aa * 2.0 {
                    let ax = dx.abs();
                    let ay = dy.abs();
                    let h_bar = (ay - half_stroke * 0.65).max(
                        (ax - 0.5 * (reticle_inner + reticle_outer)).abs()
                            - 0.5 * (reticle_outer - reticle_inner),
                    );
                    let v_bar = (ax - half_stroke * 0.65).max(
                        (ay - 0.5 * (reticle_inner + reticle_outer)).abs()
                            - 0.5 * (reticle_outer - reticle_inner),
                    );
                    let d_cross = h_bar.min(v_bar);
                    let d_dot = r - stroke_w * 1.1;
                    min_sdf = min_sdf.min(d_cross).min(d_dot);
                    prim_cov = prim_cov.max(aa_coverage(d_cross, aa));
                    acc_cov = acc_cov.max(aa_coverage(d_dot, aa));
                }

                let glow = if additive && min_sdf.is_finite() && min_sdf > 0.0 {
                    (-min_sdf * glow_inv).exp() * 0.28
                } else {
                    0.0
                };

                let total_cov = (prim_cov.max(acc_cov) + glow).min(1.5);
                if total_cov <= 1e-5 {
                    *o = *s;
                    continue;
                }

                let acc_mix = if acc_cov + prim_cov > 1e-5 {
                    safe_clamp_f32(acc_cov / (acc_cov + prim_cov), 0.0, 1.0)
                } else {
                    0.0
                };
                let hr = pr + (ar - pr) * acc_mix;
                let hg = pg + (ag - pg) * acc_mix;
                let hb = pb + (ab - pb) * acc_mix;

                let clean = s.sanitized();
                if additive {
                    let e = total_cov * opacity;
                    let base_r = if clean.a > 1e-6 { clean.r } else { 0.0 };
                    let base_g = if clean.a > 1e-6 { clean.g } else { 0.0 };
                    let base_b = if clean.a > 1e-6 { clean.b } else { 0.0 };
                    let er = hr * e;
                    let eg = hg * e;
                    let eb = hb * e;
                    let emit_a = safe_clamp_f32(er.max(eg).max(eb), 0.0, 1.0);
                    let out_a = safe_clamp_f32(clean.a + emit_a * (1.0 - clean.a), 0.0, 1.0);
                    *o = Rgba32F::new(base_r + er, base_g + eg, base_b + eb, out_a);
                } else {
                    let cov_a = safe_clamp_f32(prim_cov.max(acc_cov) * opacity, 0.0, 1.0);
                    *o = Rgba32F::new(hr, hg, hb, cov_a).over(clean);
                }
            }
        })
    }
}

/// Instantiates every plugin in the Universum suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![
        Box::new(SignalDriftEffect),
        Box::new(PatternRevealTransition),
        Box::new(PixelBlocksEffect),
        Box::new(FrameTremorEffect),
        Box::new(InkContourEffect),
        Box::new(WhipShiftTransition),
        Box::new(FractalFieldEffect),
        Box::new(SignalCutTransition),
        Box::new(CrtDisplayEffect),
        Box::new(HudRingsEffect),
        Box::new(TapeDecayEffect),
        Box::new(FlashDissolveTransition),
        Box::new(FilmBurnCutTransition),
        Box::new(MosaicCutTransition),
        Box::new(LeakDissolveTransition),
        Box::new(HalftoneDotsEffect),
        Box::new(HoloScanEffect),
        Box::new(FilmWearEffect),
        Box::new(LensZoomCutTransition),
        Box::new(ElasticSlideTransition),
        Box::new(PaperRipTransition),
        Box::new(InkBleedCutTransition),
        Box::new(PaperTextureEffect),
        Box::new(StrobeCutTransition),
        Box::new(CodecCorruptEffect),
        Box::new(SpeedLinesEffect),
        Box::new(FilmBurnOverlayEffect),
        Box::new(PencilHatchEffect),
        Box::new(NoiseCanvasGenerator),
        Box::new(MotionGridGenerator),
        Box::new(CamcorderVhsEffect),
    ]
}

bulldog_ofx::register_ofx_suite!(
    (
        UNIVERSUM_SIGNAL_DRIFT,
        c"br.com.bulldog.complements.universum.signal_drift",
        1,
        0,
        || Box::new(SignalDriftEffect)
    ),
    (
        UNIVERSUM_PATTERN_REVEAL,
        c"br.com.bulldog.complements.universum.pattern_reveal",
        1,
        0,
        || Box::new(PatternRevealTransition)
    ),
    (
        UNIVERSUM_PIXEL_BLOCKS,
        c"br.com.bulldog.complements.universum.pixel_blocks",
        1,
        0,
        || Box::new(PixelBlocksEffect)
    ),
    (
        UNIVERSUM_FRAME_TREMOR,
        c"br.com.bulldog.complements.universum.frame_tremor",
        1,
        0,
        || Box::new(FrameTremorEffect)
    ),
    (
        UNIVERSUM_INK_CONTOUR,
        c"br.com.bulldog.complements.universum.ink_contour",
        1,
        0,
        || Box::new(InkContourEffect)
    ),
    (
        UNIVERSUM_WHIP_SHIFT,
        c"br.com.bulldog.complements.universum.whip_shift",
        1,
        0,
        || Box::new(WhipShiftTransition)
    ),
    (
        UNIVERSUM_FRACTAL_FIELD,
        c"br.com.bulldog.complements.universum.fractal_field",
        1,
        0,
        || Box::new(FractalFieldEffect)
    ),
    (
        UNIVERSUM_SIGNAL_CUT,
        c"br.com.bulldog.complements.universum.signal_cut",
        1,
        0,
        || Box::new(SignalCutTransition)
    ),
    (
        UNIVERSUM_CRT_DISPLAY,
        c"br.com.bulldog.complements.universum.crt_display",
        1,
        0,
        || Box::new(CrtDisplayEffect)
    ),
    (
        UNIVERSUM_HUD_RINGS,
        c"br.com.bulldog.complements.universum.hud_rings",
        1,
        0,
        || Box::new(HudRingsEffect)
    ),
    (
        UNIVERSUM_TAPE_DECAY,
        c"br.com.bulldog.complements.universum.tape_decay",
        1,
        0,
        || Box::new(TapeDecayEffect)
    ),
    (
        UNIVERSUM_FLASH_DISSOLVE,
        c"br.com.bulldog.complements.universum.flash_dissolve",
        1,
        0,
        || Box::new(FlashDissolveTransition)
    ),
    (
        UNIVERSUM_FILM_BURN_CUT,
        c"br.com.bulldog.complements.universum.film_burn_cut",
        1,
        0,
        || Box::new(FilmBurnCutTransition)
    ),
    (
        UNIVERSUM_MOSAIC_CUT,
        c"br.com.bulldog.complements.universum.mosaic_cut",
        1,
        0,
        || Box::new(MosaicCutTransition)
    ),
    (
        UNIVERSUM_LEAK_DISSOLVE,
        c"br.com.bulldog.complements.universum.leak_dissolve",
        1,
        0,
        || Box::new(LeakDissolveTransition)
    ),
    (
        UNIVERSUM_HALFTONE_DOTS,
        c"br.com.bulldog.complements.universum.halftone_dots",
        1,
        0,
        || Box::new(HalftoneDotsEffect)
    ),
    (
        UNIVERSUM_HOLO_SCAN,
        c"br.com.bulldog.complements.universum.holo_scan",
        1,
        0,
        || Box::new(HoloScanEffect)
    ),
    (
        UNIVERSUM_FILM_WEAR,
        c"br.com.bulldog.complements.universum.film_wear",
        1,
        0,
        || Box::new(FilmWearEffect)
    ),
    (
        UNIVERSUM_LENS_ZOOM_CUT,
        c"br.com.bulldog.complements.universum.lens_zoom_cut",
        1,
        0,
        || Box::new(LensZoomCutTransition)
    ),
    (
        UNIVERSUM_ELASTIC_SLIDE,
        c"br.com.bulldog.complements.universum.elastic_slide",
        1,
        0,
        || Box::new(ElasticSlideTransition)
    ),
    (
        UNIVERSUM_PAPER_RIP,
        c"br.com.bulldog.complements.universum.paper_rip",
        1,
        0,
        || Box::new(PaperRipTransition)
    ),
    (
        UNIVERSUM_INK_BLEED_CUT,
        c"br.com.bulldog.complements.universum.ink_bleed_cut",
        1,
        0,
        || Box::new(InkBleedCutTransition)
    ),
    (
        UNIVERSUM_PAPER_TEXTURE,
        c"br.com.bulldog.complements.universum.paper_texture",
        1,
        0,
        || Box::new(PaperTextureEffect)
    ),
    (
        UNIVERSUM_STROBE_CUT,
        c"br.com.bulldog.complements.universum.strobe_cut",
        1,
        0,
        || Box::new(StrobeCutTransition)
    ),
    (
        UNIVERSUM_CODEC_CORRUPT,
        c"br.com.bulldog.complements.universum.codec_corrupt",
        1,
        0,
        || Box::new(CodecCorruptEffect)
    ),
    (
        UNIVERSUM_SPEED_LINES,
        c"br.com.bulldog.complements.universum.speed_lines",
        1,
        0,
        || Box::new(SpeedLinesEffect)
    ),
    (
        UNIVERSUM_FILM_BURN_OVERLAY,
        c"br.com.bulldog.complements.universum.film_burn_overlay",
        1,
        0,
        || Box::new(FilmBurnOverlayEffect)
    ),
    (
        UNIVERSUM_PENCIL_HATCH,
        c"br.com.bulldog.complements.universum.pencil_hatch",
        1,
        0,
        || Box::new(PencilHatchEffect)
    ),
    (
        UNIVERSUM_NOISE_CANVAS,
        c"br.com.bulldog.complements.universum.noise_canvas",
        1,
        0,
        || Box::new(NoiseCanvasGenerator)
    ),
    (
        UNIVERSUM_MOTION_GRID,
        c"br.com.bulldog.complements.universum.motion_grid",
        1,
        0,
        || Box::new(MotionGridGenerator)
    ),
    (
        UNIVERSUM_CAMCORDER_VHS,
        c"br.com.bulldog.complements.universum.camcorder_vhs",
        1,
        0,
        || Box::new(CamcorderVhsEffect)
    ),
);

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, NeverAbort, ParamValue, RectD, RectI};
    use bulldog_ofx::validate_suite;

    use super::*;

    #[test]
    fn signal_drift_valid_and_random_access_deterministic() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = SignalDriftEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 5.0), Some(IdentityClip::Source));

        params.insert("intensity", ParamValue::Double(0.8));
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(24, 24).unwrap();
        for px in src.pixels_mut() {
            *px = Rgba32F::new(0.4, 0.4, 0.4, 1.0);
        }
        let ctx = RenderContext {
            frame_time: 24.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 24, 24),
            rod: RectD::new(0.0, 0.0, 24.0, 24.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut a = pool.acquire(24, 24).unwrap();
        let mut b = pool.acquire(24, 24).unwrap();
        effect
            .render(&inputs, &mut a, &params, &ctx, &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut b, &params, &ctx, &mut pool)
            .unwrap();
        assert_eq!(a, b);
    }

    fn reveal_frame(pattern: usize, progress: f64, softness: f64) -> LinearFrame {
        let (w, h) = (16u32, 8u32);
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(w, h).unwrap();
        let mut to = pool.acquire(w, h).unwrap();
        from.pixels_mut().fill(Rgba32F::new(1.0, 0.0, 0.0, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.0, 0.0, 1.0, 1.0));
        let mut params = ParamSet::defaults_from(&PatternRevealTransition.descriptor().params);
        params.insert("pattern", ParamValue::Choice(pattern));
        params.insert("Transition", ParamValue::Double(progress));
        params.insert("softness", ParamValue::Double(softness));
        params.insert("tiles", ParamValue::Int(2));
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: None,
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };
        let mut out = pool.acquire(w, h).unwrap();
        PatternRevealTransition
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        out
    }

    fn is_to(out: &LinearFrame, x: u32, y: u32) -> bool {
        out.get_pixel(x, y).unwrap().b > 0.99
    }

    #[test]
    fn pattern_reveal_line_rotary_and_tiles_at_mid_progress() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        // Line at 0 deg sweeps left to right: left half incoming, right half outgoing.
        let line = reveal_frame(0, 0.5, 0.0);
        assert!(is_to(&line, 2, 4) && !is_to(&line, 13, 4));

        // Rotary from 0 deg (pointing right, clockwise with y down): first quarter is bottom-right.
        let rotary = reveal_frame(1, 0.3, 0.0);
        assert!(is_to(&rotary, 13, 6) && !is_to(&rotary, 2, 6) && !is_to(&rotary, 2, 1));

        // Tiles (2 across, 8 px each): even tiles fill during the first half, odd ones after.
        let tiles = reveal_frame(2, 0.45, 0.0);
        assert!(is_to(&tiles, 1, 1) && is_to(&tiles, 6, 1) && !is_to(&tiles, 9, 1));
    }

    #[test]
    fn pattern_reveal_endpoints_identity_and_hostile_inputs() {
        let mut params = ParamSet::defaults_from(&PatternRevealTransition.descriptor().params);
        assert_eq!(
            PatternRevealTransition.is_identity(&params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            PatternRevealTransition.is_identity(&params, 0.0),
            Some(IdentityClip::SourceTo)
        );
        params.insert("Transition", ParamValue::Double(0.5));
        assert_eq!(PatternRevealTransition.is_identity(&params, 0.0), None);

        // Softness never leaks the other clip at the ends of the transition.
        for at in [0.0, 0.3, 0.999_999] {
            for soft in [0.0, 0.05, 0.5] {
                assert_eq!(reveal_weight(at, 0.0, soft), 0.0);
                assert_eq!(reveal_weight(at, 1.0, soft), 1.0);
            }
        }

        // 1x1 frames and non-finite angles stay finite and in range.
        let sched = RevealSchedule::new(1, f32::NAN, 2, 1, 1);
        assert!((0.0..1.0).contains(&sched.reveal_time(0.5, 0.5)));
        for pattern in 0..3 {
            let out = reveal_frame(pattern, 0.5, 0.1);
            assert!(
                out.pixels()
                    .iter()
                    .all(|p| p.r.is_finite() && p.b.is_finite())
            );
        }
    }

    fn blocks(src: &LinearFrame, size: f64) -> LinearFrame {
        let mut params = ParamSet::defaults_from(&PixelBlocksEffect.descriptor().params);
        params.insert("block_size", ParamValue::Double(size));
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, src.width() as i32, src.height() as i32),
            rod: RectD::new(0.0, 0.0, f64::from(src.width()), f64::from(src.height())),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut pool = BufferPool::new();
        let mut out = pool.acquire(1, 1).unwrap();
        PixelBlocksEffect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();
        out
    }

    #[test]
    fn pixel_blocks_average_each_block() {
        assert!(validate_suite(&suite_descriptors()).is_ok());
        let mut pool = BufferPool::new();
        // 7x4 frame, 2 px blocks (0.25 * 7 rounds to 2): last column is a narrower edge block.
        let mut src = pool.acquire(7, 4).unwrap();
        for (i, px) in src.pixels_mut().iter_mut().enumerate() {
            *px = Rgba32F::new(i as f32, 0.0, 0.0, 1.0);
        }
        let out = blocks(&src, 0.25);
        // Block (0,0) covers indices 0,1,7,8 -> mean 4.
        for (x, y) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            assert!((out.get_pixel(x, y).unwrap().r - 4.0).abs() < 1e-5);
        }
        // Edge block (3,0) covers indices 6 and 13 -> mean 9.5.
        assert!((out.get_pixel(6, 1).unwrap().r - 9.5).abs() < 1e-5);

        // Transparent pixels do not pull color toward black.
        // 8 px wide at 0.25 -> 2 px blocks: an opaque pixel next to a transparent one.
        let mut half = pool.acquire(8, 1).unwrap();
        half.pixels_mut()[0] = Rgba32F::new(0.8, 0.4, 0.2, 1.0);
        half.pixels_mut()[1] = Rgba32F::TRANSPARENT;
        let avg = blocks(&half, 0.25).get_pixel(1, 0).unwrap();
        assert!(
            (avg.r - 0.8).abs() < 1e-5 && (avg.a - 0.5).abs() < 1e-5,
            "{avg:?}"
        );
    }

    #[test]
    fn pixel_blocks_identity_and_hostile_frames() {
        let mut params = ParamSet::defaults_from(&PixelBlocksEffect.descriptor().params);
        assert_eq!(PixelBlocksEffect.is_identity(&params, 0.0), None);
        params.insert("block_size", ParamValue::Double(0.0));
        assert_eq!(
            PixelBlocksEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut tiny = pool.acquire(1, 1).unwrap();
        tiny.pixels_mut()[0] = Rgba32F::new(f32::NAN, f32::INFINITY, 0.3, 1.0);
        let px = blocks(&tiny, 0.25).get_pixel(0, 0).unwrap();
        for c in [px.r, px.g, px.b, px.a] {
            assert!(c.is_finite(), "{px:?}");
        }
    }

    fn render_tremor(src: &LinearFrame, params: &ParamSet, frame_time: f64) -> LinearFrame {
        let mut pool = BufferPool::new();
        let mut out = pool.acquire(1, 1).unwrap();
        let ctx = RenderContext {
            frame_time,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, src.width() as i32, src.height() as i32),
            rod: RectD::new(0.0, 0.0, f64::from(src.width()), f64::from(src.height())),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        FrameTremorEffect
            .render(&inputs, &mut out, params, &ctx, &mut pool)
            .unwrap();
        out
    }

    #[test]
    fn frame_tremor_determinism_edge_modes_and_bounds() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        for t in [-100.0, -0.5, 0.0, 1.25, 42.0, 1e6] {
            let n = fbm_1d(t, 31, 1);
            assert!((-1.0..=1.0).contains(&n), "fbm out of range: {n}");
        }

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(20, 12).unwrap();
        for y in 0..12u32 {
            for x in 0..20u32 {
                src.set_pixel(
                    x,
                    y,
                    Rgba32F::new(x as f32 / 19.0, y as f32 / 11.0, 0.5, 1.0),
                );
            }
        }

        let mut params = ParamSet::defaults_from(&FrameTremorEffect.descriptor().params);
        params.insert("amplitude", ParamValue::Double(0.15));
        params.insert("rotation", ParamValue::Double(5.0));

        let f10_a = render_tremor(&src, &params, 10.0);
        let f25 = render_tremor(&src, &params, 25.0);
        let f10_b = render_tremor(&src, &params, 10.0);
        assert_eq!(f10_a, f10_b);
        assert_ne!(f10_a, f25);
        // Mirror mode keeps every pixel opaque when source is opaque.
        assert!(f10_a.pixels().iter().all(|p| (p.a - 1.0).abs() < 1e-4));

        // Transparent edge mode exposes transparent borders under strong shift.
        let mut trans_p = params.clone();
        trans_p.insert("edge_mode", ParamValue::Choice(2));
        let trans = render_tremor(&src, &trans_p, 10.0);
        assert!(trans.pixels().iter().any(|p| p.a < 0.01));
    }

    #[test]
    fn frame_tremor_identity_and_hostile_inputs() {
        let mut params = ParamSet::defaults_from(&FrameTremorEffect.descriptor().params);
        assert_eq!(FrameTremorEffect.is_identity(&params, 0.0), None);
        params.insert("amplitude", ParamValue::Double(0.0));
        assert_eq!(FrameTremorEffect.is_identity(&params, 0.0), None);
        params.insert("rotation", ParamValue::Double(0.0));
        assert_eq!(
            FrameTremorEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut tiny = pool.acquire(1, 1).unwrap();
        tiny.pixels_mut()[0] = Rgba32F::new(f32::NAN, f32::INFINITY, 0.2, 1.0);
        let active = ParamSet::defaults_from(&FrameTremorEffect.descriptor().params);
        let px = render_tremor(&tiny, &active, f64::NAN)
            .get_pixel(0, 0)
            .unwrap();
        for c in [px.r, px.g, px.b, px.a] {
            assert!(c.is_finite(), "{px:?}");
        }
    }

    #[test]
    fn ink_contour_traces_edges_across_all_three_styles_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = InkContourEffect;
        let mut id_params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_params, 0.0), None);
        id_params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&id_params, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        for y in 0..32u32 {
            for x in 0..32u32 {
                let px = if x < 16 {
                    Rgba32F::new(0.05, 0.05, 0.08, 1.0)
                } else {
                    Rgba32F::new(0.1, 0.85, 0.9, 1.0)
                };
                src.set_pixel(x, y, px);
            }
        }
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();

        // Cel Ink: bright right interior stays bright, edge at x=16 darkens into ink.
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        p.insert("sensitivity", ParamValue::Double(3.0));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(26, 16).unwrap().g > 0.6);
        assert!(out.get_pixel(16, 16).unwrap().g < 0.25);

        // Paper Sketch: flat interior is warm paper, edge is dark ink.
        p.insert("style", ParamValue::Choice(1));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(4, 16).unwrap().r > 0.85);
        assert!(out.get_pixel(16, 16).unwrap().r < 0.2);

        // Neon Trace: flat interior is dark black, edge glows brightly.
        p.insert("style", ParamValue::Choice(2));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(4, 16).unwrap().luma_rec709() < 0.02);
        assert!(out.get_pixel(16, 16).unwrap().luma_rec709() > 0.3);
    }

    #[test]
    fn ink_contour_detects_isoluminant_chromatic_edges() {
        let effect = InkContourEffect;
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        // Both colors share nearly identical perceptual Rec.709 sRGB luma (~0.45),
        // so scalar luminance Sobel misses the seam completely while vector RGBA Sobel catches it.
        for y in 0..32u32 {
            for x in 0..32u32 {
                let px = if x < 16 {
                    Rgba32F::new(0.17, 0.17, 0.17, 1.0)
                } else {
                    Rgba32F::new(0.88, 0.08, 0.08, 1.0)
                };
                src.set_pixel(x, y, px);
            }
        }
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();

        // Paper Sketch draws bold dark ink along the isoluminant chromatic boundary.
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        p.insert("style", ParamValue::Choice(1));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();
        assert!(out.get_pixel(4, 16).unwrap().r > 0.85);
        assert!(out.get_pixel(16, 16).unwrap().r < 0.3);

        // Neon Trace outlines both sides of the seam with vivid crimson glow.
        p.insert("style", ParamValue::Choice(2));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();
        let seam_grey_side = out.get_pixel(15, 16).unwrap();
        let seam_red_side = out.get_pixel(16, 16).unwrap();
        assert!(seam_grey_side.r > 0.8 && seam_grey_side.r > seam_grey_side.g * 2.0);
        assert!(seam_red_side.r > 0.8 && seam_red_side.r > seam_red_side.g * 2.0);
    }

    #[test]
    fn whip_shift_handles_all_three_modes_and_respects_identity_endpoints() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = WhipShiftTransition;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(
            effect.is_identity(&id_p, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        id_p.insert("Transition", ParamValue::Double(0.5));
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::SourceTo));

        let (w, h) = (24u32, 16u32);
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(w, h).unwrap();
        let mut to = pool.acquire(w, h).unwrap();
        from.pixels_mut().fill(Rgba32F::new(0.95, 0.1, 0.1, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 0.95, 1.0));

        let ctx = RenderContext {
            frame_time: 10.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: None,
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();

        for mode in 0..WHIP_MODES.len() {
            let mut p = ParamSet::defaults_from(&effect.descriptor().params);
            p.insert("mode", ParamValue::Choice(mode));
            p.insert("Transition", ParamValue::Double(0.5));
            effect
                .render(&inputs, &mut out, &p, &ctx, &mut pool)
                .unwrap();
            assert!(
                out.pixels()
                    .iter()
                    .all(|px| px.r.is_finite() && px.b.is_finite() && (px.a - 1.0).abs() < 1e-4)
            );
            // At midpoint, both red outgoing and blue incoming energy contribute.
            if mode == 0 {
                // Pan Whip left-to-right: left edge is incoming blue, right edge is outgoing red.
                assert!(out.get_pixel(1, h / 2).unwrap().b > 0.7);
                assert!(out.get_pixel(w - 2, h / 2).unwrap().r > 0.7);
            } else {
                let mid = out.get_pixel(w / 2, h / 2).unwrap();
                assert!(mid.r > 0.3 && mid.b > 0.3, "mode {mode} mid={mid:?}");
            }
        }
    }

    #[test]
    fn fractal_field_is_deterministic_across_modes_evolves_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = FractalFieldEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(24, 16).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.2, 0.2, 0.2, 1.0));
        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 24, 16),
            rod: RectD::new(0.0, 0.0, 24.0, 16.0),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut a = pool.acquire(1, 1).unwrap();
        let mut b = pool.acquire(1, 1).unwrap();
        let mut later = pool.acquire(1, 1).unwrap();

        for mode in 0..FRACTAL_MODES.len() {
            let mut p = ParamSet::defaults_from(&effect.descriptor().params);
            p.insert("mode", ParamValue::Choice(mode));
            p.insert("speed", ParamValue::Double(1.0));
            effect
                .render(&inputs, &mut a, &p, &mk_ctx(12.0), &mut pool)
                .unwrap();
            effect
                .render(&inputs, &mut later, &p, &mk_ctx(48.0), &mut pool)
                .unwrap();
            effect
                .render(&inputs, &mut b, &p, &mk_ctx(12.0), &mut pool)
                .unwrap();

            assert_eq!(a, b, "mode {mode} must be random-access deterministic");
            assert_ne!(a, later, "mode {mode} must evolve smoothly across frames");
            let min_b = a
                .pixels()
                .iter()
                .map(|px| px.b)
                .fold(f32::INFINITY, f32::min);
            let max_b = a
                .pixels()
                .iter()
                .map(|px| px.b)
                .fold(f32::NEG_INFINITY, f32::max);
            assert!(
                max_b - min_b > 0.15,
                "mode {mode} should produce spatial variation: min={min_b} max={max_b}"
            );
        }
    }

    #[test]
    fn signal_cut_blends_both_clips_deterministically_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = SignalCutTransition;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(
            effect.is_identity(&id_p, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        id_p.insert("Transition", ParamValue::Double(0.5));
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::SourceTo));

        let (w, h) = (32u32, 32u32);
        let mut pool = BufferPool::new();
        let mut from = pool.acquire(w, h).unwrap();
        let mut to = pool.acquire(w, h).unwrap();
        from.pixels_mut().fill(Rgba32F::new(0.9, 0.1, 0.1, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 0.9, 1.0));

        let ctx = RenderContext {
            frame_time: 12.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: None,
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };
        let mut mid_a = pool.acquire(1, 1).unwrap();
        let mut mid_b = pool.acquire(1, 1).unwrap();
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        p.insert("Transition", ParamValue::Double(0.5));
        effect
            .render(&inputs, &mut mid_a, &p, &ctx, &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut mid_b, &p, &ctx, &mut pool)
            .unwrap();

        assert_eq!(mid_a, mid_b);
        assert!(mid_a.pixels().iter().any(|px| px.r > 0.55 && px.b < 0.45));
        assert!(mid_a.pixels().iter().any(|px| px.b > 0.55 && px.r < 0.45));
    }

    #[test]
    fn crt_display_curves_bezel_modulates_scanlines_phosphors_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = CrtDisplayEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 48).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.6, 0.6, 0.6, 1.0));

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("curvature", ParamValue::Double(0.45));
        params.insert("scanline_strength", ParamValue::Double(0.8));
        params.insert("scanline_count", ParamValue::Int(48));
        params.insert("phosphor_mask", ParamValue::Double(0.8));
        params.insert("mask_density", ParamValue::Int(60));
        params.insert("vignette", ParamValue::Double(0.5));

        let ctx = RenderContext {
            frame_time: 10.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 48),
            rod: RectD::new(0.0, 0.0, 48.0, 48.0),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut out_a = pool.acquire(1, 1).unwrap();
        let mut out_b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out_a, &params, &ctx, &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut out_b, &params, &ctx, &mut pool)
            .unwrap();
        assert_eq!(out_a, out_b);

        // Curved tube corner is darkened into bezel while center stays bright.
        let center = out_a.get_pixel(24, 24).unwrap();
        let corner = out_a.get_pixel(0, 0).unwrap();
        assert!(
            center.luma_rec709() > 0.3 && corner.luma_rec709() < 0.05,
            "center={center:?} corner={corner:?}"
        );
        // Phosphor mask breaks neutral grey into distinct R/G/B subpixel modulation across X.
        assert!(
            (18..30u32).any(|x| {
                let p = out_a.get_pixel(x, 24).unwrap();
                (p.r - p.b).abs() > 0.05
            }),
            "expected RGB phosphor triad modulation across horizontal center row"
        );
    }

    #[test]
    fn hud_rings_draws_reticle_rotates_deterministically_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = HudRingsEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(64, 64).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);

        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        p.insert("stroke_width", ParamValue::Double(0.012));
        p.insert("opacity", ParamValue::Double(1.0));

        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 64, 64),
            rod: RectD::new(0.0, 0.0, 64.0, 64.0),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut f10_a = pool.acquire(1, 1).unwrap();
        let mut f30 = pool.acquire(1, 1).unwrap();
        let mut f10_b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut f10_a, &p, &mk_ctx(10.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f30, &p, &mk_ctx(30.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f10_b, &p, &mk_ctx(10.0), &mut pool)
            .unwrap();

        assert_eq!(f10_a, f10_b);
        assert_ne!(f10_a, f30);
        // Center reticle dot lights up in warm accent color while outer corner stays clear.
        let center_dot = f10_a.get_pixel(32, 32).unwrap();
        assert!(
            center_dot.r > 0.6 && center_dot.a > 0.5,
            "expected center reticle dot: {center_dot:?}"
        );
        assert!(f10_a.get_pixel(1, 1).unwrap().a < 0.05);
    }
}
