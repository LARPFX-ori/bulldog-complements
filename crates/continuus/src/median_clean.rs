//! **Bulldog Median Clean** — Edge-preserving 3×3 / 5×5 non-linear median filter.
//!
//! Removes impulsive salt-and-pepper noise, hot pixels, and dust specks while keeping
//! crisp edges intact via exact branch-free 9-element sorting networks and stack-local
//! 25-element medians.

use bulldog_core::{
    AbortCheck, BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin,
    IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f32,
};

/// OpenFX identifier for the Continuus Median Clean effect.
pub const MEDIAN_CLEAN_ID: &str = "br.com.bulldog.complements.continuus.median_clean";

const KERNEL_MODES: [&str; 3] = ["3x3 Exact", "5x5 Strong", "3x3 Two-Pass"];
const CHANNEL_MODES: [&str; 3] = ["RGB (Keep Alpha)", "RGBA", "Luminance Only"];

/// Edge-preserving non-linear median noise and dust cleaner.
#[derive(Debug, Default)]
pub struct MedianCleanEffect;

#[inline]
fn sort_pair(a: f32, b: f32) -> (f32, f32) {
    if a <= b { (a, b) } else { (b, a) }
}

/// Exact branch-free 9-element median network (zero heap allocation, zero indexing).
#[inline]
#[allow(clippy::too_many_arguments)]
fn median9(
    mut p0: f32,
    mut p1: f32,
    mut p2: f32,
    mut p3: f32,
    mut p4: f32,
    mut p5: f32,
    mut p6: f32,
    mut p7: f32,
    mut p8: f32,
) -> f32 {
    (p1, p2) = sort_pair(p1, p2);
    (p4, p5) = sort_pair(p4, p5);
    (p7, p8) = sort_pair(p7, p8);
    (p0, p1) = sort_pair(p0, p1);
    (p3, p4) = sort_pair(p3, p4);
    (p6, p7) = sort_pair(p6, p7);
    (p1, p2) = sort_pair(p1, p2);
    (p4, p5) = sort_pair(p4, p5);
    (p7, p8) = sort_pair(p7, p8);
    let (_, p3) = sort_pair(p0, p3);
    let (p5, _) = sort_pair(p5, p8);
    (p4, p7) = sort_pair(p4, p7);
    let (_, p6) = sort_pair(p3, p6);
    let (_, p4) = sort_pair(p1, p4);
    let (p2, _) = sort_pair(p2, p5);
    let (p4, _) = sort_pair(p4, p7);
    let (p4, p2) = sort_pair(p4, p2);
    let (_, p4) = sort_pair(p6, p4);
    let (p4, _) = sort_pair(p4, p2);
    p4
}

#[inline]
fn median25(mut vals: [f32; 25]) -> f32 {
    vals.sort_by(f32::total_cmp);
    vals.get(12).copied().unwrap_or(0.0)
}

#[inline]
fn apply_threshold(orig: f32, med: f32, threshold: f32) -> f32 {
    if threshold <= 1e-6 {
        return med;
    }
    let diff = (orig - med).abs();
    if diff <= threshold {
        orig
    } else {
        let band = (threshold * 0.35).max(1e-4);
        let t = safe_clamp_f32((diff - threshold) / band, 0.0, 1.0);
        orig + (med - orig) * (t * t * (3.0 - 2.0 * t))
    }
}

fn pass_median_3x3(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    channel_mode: usize,
    threshold: f32,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    let width = src.width();
    let height = src.height();
    dst.resize_clear(width, height)?;

    render_rows_parallel(dst, abort, |y, out_row| {
        let yi = y as i32;
        for (x, o) in out_row.iter_mut().enumerate() {
            let xi = x as i32;
            let p0 = src.get_pixel_clamped(xi - 1, yi - 1).sanitized();
            let p1 = src.get_pixel_clamped(xi, yi - 1).sanitized();
            let p2 = src.get_pixel_clamped(xi + 1, yi - 1).sanitized();
            let p3 = src.get_pixel_clamped(xi - 1, yi).sanitized();
            let p4 = src.get_pixel_clamped(xi, yi).sanitized();
            let p5 = src.get_pixel_clamped(xi + 1, yi).sanitized();
            let p6 = src.get_pixel_clamped(xi - 1, yi + 1).sanitized();
            let p7 = src.get_pixel_clamped(xi, yi + 1).sanitized();
            let p8 = src.get_pixel_clamped(xi + 1, yi + 1).sanitized();

            *o = if channel_mode == 2 {
                let l4 = p4.luma_rec709().max(0.0);
                let med_l = median9(
                    p0.luma_rec709().max(0.0),
                    p1.luma_rec709().max(0.0),
                    p2.luma_rec709().max(0.0),
                    p3.luma_rec709().max(0.0),
                    l4,
                    p5.luma_rec709().max(0.0),
                    p6.luma_rec709().max(0.0),
                    p7.luma_rec709().max(0.0),
                    p8.luma_rec709().max(0.0),
                );
                let target_l = apply_threshold(l4, med_l, threshold);
                if l4 > 1e-5 {
                    let gain = safe_clamp_f32(safe_div_f32(target_l, l4, 1.0), 0.0, 16.0);
                    Rgba32F::new(p4.r * gain, p4.g * gain, p4.b * gain, p4.a)
                } else {
                    Rgba32F::new(target_l, target_l, target_l, p4.a)
                }
            } else {
                let mr = median9(p0.r, p1.r, p2.r, p3.r, p4.r, p5.r, p6.r, p7.r, p8.r);
                let mg = median9(p0.g, p1.g, p2.g, p3.g, p4.g, p5.g, p6.g, p7.g, p8.g);
                let mb = median9(p0.b, p1.b, p2.b, p3.b, p4.b, p5.b, p6.b, p7.b, p8.b);
                let a = if channel_mode == 1 {
                    let ma = median9(p0.a, p1.a, p2.a, p3.a, p4.a, p5.a, p6.a, p7.a, p8.a);
                    safe_clamp_f32(apply_threshold(p4.a, ma, threshold), 0.0, 1.0)
                } else {
                    p4.a
                };
                Rgba32F::new(
                    sanitize_f32(apply_threshold(p4.r, mr, threshold), p4.r),
                    sanitize_f32(apply_threshold(p4.g, mg, threshold), p4.g),
                    sanitize_f32(apply_threshold(p4.b, mb, threshold), p4.b),
                    a,
                )
            };
        }
    })
}

fn pass_median_5x5(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    channel_mode: usize,
    threshold: f32,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    let width = src.width();
    let height = src.height();
    dst.resize_clear(width, height)?;

    render_rows_parallel(dst, abort, |y, out_row| {
        let yi = y as i32;
        for (x, o) in out_row.iter_mut().enumerate() {
            let xi = x as i32;
            let center = src.get_pixel_clamped(xi, yi).sanitized();

            if channel_mode == 2 {
                let mut lumas = [0.0_f32; 25];
                let mut idx = 0usize;
                for dy in -2..=2 {
                    for dx in -2..=2 {
                        let sample = src.get_pixel_clamped(xi + dx, yi + dy).sanitized();
                        if let Some(slot) = lumas.get_mut(idx) {
                            *slot = sample.luma_rec709().max(0.0);
                        }
                        idx += 1;
                    }
                }
                let l0 = center.luma_rec709().max(0.0);
                let target_l = apply_threshold(l0, median25(lumas), threshold);
                *o = if l0 > 1e-5 {
                    let gain = safe_clamp_f32(safe_div_f32(target_l, l0, 1.0), 0.0, 16.0);
                    Rgba32F::new(center.r * gain, center.g * gain, center.b * gain, center.a)
                } else {
                    Rgba32F::new(target_l, target_l, target_l, center.a)
                };
            } else {
                let mut rs = [0.0_f32; 25];
                let mut gs = [0.0_f32; 25];
                let mut bs = [0.0_f32; 25];
                let mut als = [0.0_f32; 25];
                let mut idx = 0usize;
                for dy in -2..=2 {
                    for dx in -2..=2 {
                        let sample = src.get_pixel_clamped(xi + dx, yi + dy).sanitized();
                        if let Some(slot) = rs.get_mut(idx) {
                            *slot = sample.r;
                        }
                        if let Some(slot) = gs.get_mut(idx) {
                            *slot = sample.g;
                        }
                        if let Some(slot) = bs.get_mut(idx) {
                            *slot = sample.b;
                        }
                        if let Some(slot) = als.get_mut(idx) {
                            *slot = sample.a;
                        }
                        idx += 1;
                    }
                }
                let mr = median25(rs);
                let mg = median25(gs);
                let mb = median25(bs);
                let a = if channel_mode == 1 {
                    safe_clamp_f32(
                        apply_threshold(center.a, median25(als), threshold),
                        0.0,
                        1.0,
                    )
                } else {
                    center.a
                };
                *o = Rgba32F::new(
                    sanitize_f32(apply_threshold(center.r, mr, threshold), center.r),
                    sanitize_f32(apply_threshold(center.g, mg, threshold), center.g),
                    sanitize_f32(apply_threshold(center.b, mb, threshold), center.b),
                    a,
                );
            }
        }
    })
}

impl EffectPlugin for MedianCleanEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: MEDIAN_CLEAN_ID.to_owned(),
            label: "Bulldog Median Clean".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Edge-preserving non-linear 3x3 and 5x5 median filter for removing impulsive salt-and-pepper noise, hot pixels, and dust specks."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "kernel",
                    "Kernel Size",
                    "Spatial window used to compute the non-linear median",
                    0,
                    &KERNEL_MODES,
                ),
                ParamDescriptor::choice(
                    "channel_mode",
                    "Target Channels",
                    "Filter RGB, RGBA, or luminance only while preserving color ratios",
                    0,
                    &CHANNEL_MODES,
                ),
                ParamDescriptor::double(
                    "threshold",
                    "Impulse Threshold",
                    "Minimum deviation from local median before filtering (0.0 = filter all pixels)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and median-cleaned output (1.0)",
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
        let kernel = params.get_choice("kernel", 0, KERNEL_MODES.len());
        let channel_mode = params.get_choice("channel_mode", 0, CHANNEL_MODES.len());
        let threshold = params.get_double("threshold", 0.0, 0.0, 1.0) as f32;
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

        let mut filtered = pool.acquire(width, height)?;
        let res = match kernel {
            1 => pass_median_5x5(src, &mut filtered, channel_mode, threshold, ctx.abort),
            2 => {
                let mut mid = pool.acquire(width, height)?;
                let r1 = pass_median_3x3(src, &mut mid, channel_mode, threshold, ctx.abort);
                let r2 = match r1 {
                    Ok(()) => {
                        pass_median_3x3(&mid, &mut filtered, channel_mode, threshold, ctx.abort)
                    }
                    Err(e) => Err(e),
                };
                pool.release(mid);
                r2
            }
            _ => pass_median_3x3(src, &mut filtered, channel_mode, threshold, ctx.abort),
        };
        if let Err(err) = res {
            pool.release(filtered);
            return Err(err);
        }

        let filt_pixels = filtered.pixels();
        let blend_res = render_rows_parallel(output, ctx.abort, |y, out_row| {
            let start = (y as usize).saturating_mul(w_usize);
            let range = start..start + w_usize;
            if let (Some(s_row), Some(f_row)) =
                (src_pixels.get(range.clone()), filt_pixels.get(range))
            {
                for ((s, f), o) in s_row.iter().zip(f_row.iter()).zip(out_row.iter_mut()) {
                    let clean = s.sanitized();
                    *o = if mix >= 1.0 - 1e-6 {
                        *f
                    } else {
                        clean.lerp(*f, mix)
                    };
                }
            }
        });
        pool.release(filtered);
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
    fn median_clean_eliminates_hot_pixel_preserves_step_edge_and_respects_identity() {
        let effect = MedianCleanEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        // 24x24 image: sharp step edge at x=12 (0.2 left, 0.8 right), plus a white hot pixel at (6, 12).
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(24, 24).unwrap();
        for y in 0..24u32 {
            for x in 0..24u32 {
                let v = if x < 12 { 0.2 } else { 0.8 };
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }
        src.set_pixel(6, 12, Rgba32F::new(4.0, 4.0, 4.0, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 24, 24),
            rod: RectD::new(0.0, 0.0, 24.0, 24.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        for kernel in [0, 1, 2] {
            let mut active = ParamSet::defaults_from(&effect.descriptor().params);
            active.insert("kernel", ParamValue::Choice(kernel));
            effect
                .render(&inputs, &mut out, &active, &ctx, &mut pool)
                .unwrap();

            // Hot pixel at (6, 12) is completely removed back to 0.2.
            let cleaned = out.get_pixel(6, 12).unwrap();
            assert!(
                (cleaned.r - 0.2).abs() < 1e-4,
                "kernel {kernel} failed to remove hot pixel: {cleaned:?}"
            );
            // Step edge at x=11 -> 12 stays razor sharp (0.6 jump).
            let edge = (out.get_pixel(12, 12).unwrap().r - out.get_pixel(11, 12).unwrap().r).abs();
            assert!(
                edge > 0.58,
                "kernel {kernel} blurred step edge: edge={edge}"
            );
        }
    }
}
