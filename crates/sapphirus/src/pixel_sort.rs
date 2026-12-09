//! **Bulldog Pixel Sort** — Threshold-gated contiguous pixel span sorting.
//!
//! Sorts contiguous horizontal or vertical spans of pixels whose key (Luminance,
//! Saturation, or Hue) falls between `[low_threshold, high_threshold]`, creating
//! deterministic glitch/melting streaks without panics or random-access drift.

use bulldog_core::{
    AbortCheck, BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin,
    IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32,
};

/// OpenFX identifier for the Sapphirus Pixel Sort effect.
pub const PIXEL_SORT_ID: &str = "br.com.bulldog.complements.sapphirus.pixel_sort";

const DIRECTIONS: [&str; 2] = ["Horizontal", "Vertical"];
const SORT_KEYS: [&str; 3] = ["Luminance", "Saturation", "Hue"];

/// Deterministic threshold-gated pixel-span sorting effect.
#[derive(Debug, Default)]
pub struct PixelSortEffect;

#[inline]
fn sort_key_value(px: Rgba32F, key_mode: usize) -> f32 {
    let r = px.r.max(0.0);
    let g = px.g.max(0.0);
    let b = px.b.max(0.0);
    match key_mode {
        1 => {
            // Saturation in [0, 1].
            let hi = r.max(g).max(b);
            let lo = r.min(g).min(b);
            if hi > 1e-6 { (hi - lo) / hi } else { 0.0 }
        }
        2 => {
            // Hue in [0, 1].
            let hi = r.max(g).max(b);
            let lo = r.min(g).min(b);
            let delta = hi - lo;
            if delta <= 1e-6 {
                0.0
            } else {
                let h = if (hi - r).abs() <= 1e-6 {
                    ((g - b) / delta).rem_euclid(6.0)
                } else if (hi - g).abs() <= 1e-6 {
                    (b - r) / delta + 2.0
                } else {
                    (r - g) / delta + 4.0
                };
                safe_clamp_f32(h / 6.0, 0.0, 1.0)
            }
        }
        _ => {
            // Perceptual Rec.709 luminance compressed gently into [0, 1] for threshold gating.
            let y = px.luma_rec709().max(0.0);
            safe_clamp_f32(y / (1.0 + 0.15 * y), 0.0, 1.0)
        }
    }
}

#[derive(Clone, Copy)]
struct SortConfig {
    key_mode: usize,
    low_t: f32,
    high_t: f32,
    reverse: bool,
    max_span: usize,
}

fn sort_rows_pass(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    cfg: SortConfig,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    let width = src.width();
    let height = src.height();
    dst.resize_clear(width, height)?;
    let w_usize = width as usize;
    let src_pixels = src.pixels();

    render_rows_parallel(dst, abort, |y, out_row| {
        let start = (y as usize).saturating_mul(w_usize);
        let Some(s_row) = src_pixels.get(start..start + w_usize) else {
            return;
        };
        for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
            *o = s.sanitized();
        }

        let mut i = 0usize;
        while i < w_usize {
            let Some(&p0) = out_row.get(i) else {
                break;
            };
            let k0 = sort_key_value(p0, cfg.key_mode);
            if p0.a <= 1e-6 || k0 < cfg.low_t || k0 > cfg.high_t {
                i += 1;
                continue;
            }

            let span_start = i;
            let span_limit = span_start.saturating_add(cfg.max_span).min(w_usize);
            i += 1;
            while i < span_limit {
                let Some(&pi) = out_row.get(i) else {
                    break;
                };
                let ki = sort_key_value(pi, cfg.key_mode);
                if pi.a <= 1e-6 || ki < cfg.low_t || ki > cfg.high_t {
                    break;
                }
                i += 1;
            }

            if i - span_start > 1
                && let Some(slice) = out_row.get_mut(span_start..i)
            {
                slice.sort_by(|a, b| {
                    let ka = sort_key_value(*a, cfg.key_mode);
                    let kb = sort_key_value(*b, cfg.key_mode);
                    if cfg.reverse {
                        kb.total_cmp(&ka)
                    } else {
                        ka.total_cmp(&kb)
                    }
                });
            }
        }
    })
}

fn transpose_frame(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    let w = src.width();
    let h = src.height();
    dst.resize_clear(h, w)?;
    render_rows_parallel(dst, abort, |ty, out_row| {
        for (tx, o) in out_row.iter_mut().enumerate() {
            *o = src
                .get_pixel(ty, tx as u32)
                .map_or(Rgba32F::TRANSPARENT, Rgba32F::sanitized);
        }
    })
}

impl EffectPlugin for PixelSortEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PIXEL_SORT_ID.to_owned(),
            label: "Bulldog Pixel Sort".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Deterministic threshold-gated pixel sorting along horizontal or vertical spans ordered by luminance, saturation, or hue."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "direction",
                    "Sort Direction",
                    "Sort pixels horizontally along rows or vertically along columns",
                    0,
                    &DIRECTIONS,
                ),
                ParamDescriptor::choice(
                    "sort_key",
                    "Sort Key",
                    "Pixel metric used for threshold gating and ordering",
                    0,
                    &SORT_KEYS,
                ),
                ParamDescriptor::double(
                    "low_threshold",
                    "Low Threshold",
                    "Lower key bound for sortable pixel spans",
                    0.20,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "high_threshold",
                    "High Threshold",
                    "Upper key bound for sortable pixel spans",
                    0.82,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "max_span",
                    "Max Streak Length",
                    "Maximum span length normalized to axis length",
                    0.35,
                    0.02,
                    1.0,
                ),
                ParamDescriptor::boolean(
                    "reverse",
                    "Reverse Order",
                    "Sort spans from high to low instead of low to high",
                    false,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and sorted output (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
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
        let vertical = params.get_choice("direction", 0, DIRECTIONS.len()) == 1;
        let key_mode = params.get_choice("sort_key", 0, SORT_KEYS.len());
        let raw_lo = params.get_double("low_threshold", 0.20, 0.0, 1.0) as f32;
        let raw_hi = params.get_double("high_threshold", 0.82, 0.0, 1.0) as f32;
        let (low_t, high_t) = if raw_lo <= raw_hi {
            (raw_lo, raw_hi)
        } else {
            (raw_hi, raw_lo)
        };
        let max_span_norm = params.get_double("max_span", 0.35, 0.02, 1.0) as f32;
        let reverse = params.get_bool("reverse", false);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if mix <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let axis_len = if vertical { height } else { width };
        let max_span =
            ((axis_len as f32 * max_span_norm).round() as usize).clamp(2, axis_len.max(2) as usize);

        let cfg = SortConfig {
            key_mode,
            low_t,
            high_t,
            reverse,
            max_span,
        };
        let mut sorted = pool.acquire(width, height)?;
        let sort_res = if vertical {
            let mut trans_in = pool.acquire(height, width)?;
            let mut trans_out = pool.acquire(height, width)?;
            let r = transpose_frame(src, &mut trans_in, ctx.abort)
                .and_then(|()| sort_rows_pass(&trans_in, &mut trans_out, cfg, ctx.abort))
                .and_then(|()| transpose_frame(&trans_out, &mut sorted, ctx.abort));
            pool.release(trans_in);
            pool.release(trans_out);
            r
        } else {
            sort_rows_pass(src, &mut sorted, cfg, ctx.abort)
        };
        if let Err(err) = sort_res {
            pool.release(sorted);
            return Err(err);
        }

        let sorted_pixels = sorted.pixels();
        let blend_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let range = start..start + w_usize;
            if let (Some(s_row), Some(b_row)) =
                (src_pixels.get(range.clone()), sorted_pixels.get(range))
            {
                for ((s, b), o) in s_row.iter().zip(b_row.iter()).zip(out_row.iter_mut()) {
                    let clean = s.sanitized();
                    *o = if mix >= 1.0 - 1e-6 {
                        *b
                    } else {
                        clean.lerp(*b, mix)
                    };
                }
            }
        });
        pool.release(sorted);
        blend_res
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    #[test]
    fn pixel_sort_orders_thresholded_spans_horizontally_and_vertically() {
        let effect = PixelSortEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        // 12x12 image with descending ramp inside [0.3, 0.8] bordered by black (0.0) fences.
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(12, 12).unwrap();
        for y in 0..12u32 {
            for x in 0..12u32 {
                let v = if x == 0 || x == 11 {
                    0.0
                } else {
                    0.8 - (x as f32) * 0.045
                };
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 12, 12),
            rod: RectD::new(0.0, 0.0, 12.0, 12.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("low_threshold", ParamValue::Double(0.15));
        active.insert("high_threshold", ParamValue::Double(0.95));
        active.insert("max_span", ParamValue::Double(1.0));
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        // Span x=1..=10 was descending and must now be non-decreasing!
        for x in 1..10u32 {
            let a = out.get_pixel(x, 6).unwrap().r;
            let b = out.get_pixel(x + 1, 6).unwrap().r;
            assert!(a <= b + 1e-5, "expected sorted span at x={x}: {a} > {b}");
        }

        // Vertical direction runs cleanly without panicking.
        active.insert("direction", ParamValue::Choice(1));
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();
        assert_eq!((out.width(), out.height()), (12, 12));
    }
}
