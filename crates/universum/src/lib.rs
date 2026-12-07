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

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    frame_time_to_key, hash_2d_signed, render_rows_parallel, safe_clamp_f32, safe_div_f32,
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

/// Returns static descriptors for every plugin in the Universum suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// Instantiates every plugin in the Universum suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![
        Box::new(SignalDriftEffect),
        Box::new(PatternRevealTransition),
        Box::new(PixelBlocksEffect),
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
}
