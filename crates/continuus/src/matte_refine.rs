//! **Bulldog Matte Refine** — Morphological alpha choke, despeckle, level clipping,
//! and linear-light matte feathering for clean compositing.

use std::collections::VecDeque;

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    AbortCheck, BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin,
    IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs,
    Rgba32F, normalized_radius_to_pixels, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Continuus Matte Refine effect.
pub const MATTE_REFINE_ID: &str = "br.com.bulldog.complements.continuus.matte_refine";

/// Maximum morphological choke radius in pixels (§0.5 bounded work).
pub const MAX_CHOKE_RADIUS_PX: u32 = 48;

/// Alpha matte cleanup and morphological refinement processor.
#[derive(Debug, Default)]
pub struct MatteRefineEffect;

impl MatteRefineEffect {
    fn expansion_padding(rect: RectD, params: &ParamSet) -> f64 {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let view_mode = params.get_choice("view_mode", 0, 2);
        if mix <= 1e-6 && view_mode == 0 {
            return 0.0;
        }
        let choke = params.get_double("choke", 0.0, -0.05, 0.05);
        let feather = params.get_double("feather", 0.0, 0.0, 0.08);
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        let dilate_pad = if choke > 1e-6 {
            (choke * ref_dim).min(f64::from(MAX_CHOKE_RADIUS_PX))
        } else {
            0.0
        };
        let feather_pad = if feather > 1e-6 {
            (feather * ref_dim * 3.0).min(f64::from(MAX_BLUR_RADIUS_PX) * 3.0)
        } else {
            0.0
        };
        dilate_pad + feather_pad
    }
}

#[inline]
fn sort_pair(a: f32, b: f32) -> (f32, f32) {
    if a <= b { (a, b) } else { (b, a) }
}

/// Exact branch-free 9-element median network (zero indexing, zero heap allocation).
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

/// Separable horizontal morphological min (erode) or max (dilate) filter on the `.r` channel
/// using an `O(W)` monotonic deque (independent of radius).
fn morph_horizontal(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    radius: u32,
    dilate: bool,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    let width = src.width() as usize;
    let r = (radius as usize).min(MAX_CHOKE_RADIUS_PX as usize);
    if width == 0 || r == 0 {
        return dst.copy_from(src);
    }

    render_rows_parallel(dst, abort, |y, dst_row| {
        let Some(src_row) = src.row(y) else {
            return;
        };
        let mut deque: VecDeque<(usize, f32)> = VecDeque::with_capacity(r.saturating_mul(2) + 2);
        let mut next_push = 0usize;

        for (x, out_px) in dst_row.iter_mut().enumerate() {
            let win_end = x.saturating_add(r).min(width.saturating_sub(1));
            while next_push <= win_end {
                let val = src_row.get(next_push).map_or(0.0, |p| p.r);
                while let Some(&(_, back_val)) = deque.back() {
                    let dominated = if dilate {
                        back_val <= val
                    } else {
                        back_val >= val
                    };
                    if dominated {
                        deque.pop_back();
                    } else {
                        break;
                    }
                }
                deque.push_back((next_push, val));
                next_push = next_push.saturating_add(1);
            }

            let win_start = x.saturating_sub(r);
            while let Some(&(front_idx, _)) = deque.front() {
                if front_idx < win_start {
                    deque.pop_front();
                } else {
                    break;
                }
            }

            let best = deque.front().map_or(0.0, |&(_, v)| v);
            *out_px = Rgba32F::new(best, best, best, 1.0);
        }
    })
}

/// Row-parallel vertical morphological min (erode) or max (dilate) filter on the `.r` channel.
fn morph_vertical(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    radius: u32,
    dilate: bool,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    let width = src.width() as usize;
    let height = src.height() as usize;
    let r = (radius as usize).min(MAX_CHOKE_RADIUS_PX as usize);
    if width == 0 || height == 0 || r == 0 {
        return dst.copy_from(src);
    }
    let max_y = height.saturating_sub(1) as isize;
    let ri = r as isize;
    let src_pixels = src.pixels();

    render_rows_parallel(dst, abort, |y, dst_row| {
        let yi = y as isize;
        let init_val = if dilate { 0.0_f32 } else { 1.0_f32 };
        for px in dst_row.iter_mut() {
            px.r = init_val;
        }
        for dy in -ri..=ri {
            let sy = (yi + dy).clamp(0, max_y) as usize;
            let start = sy.saturating_mul(width);
            if let Some(s_row) = src_pixels.get(start..start + width) {
                for (d, s) in dst_row.iter_mut().zip(s_row.iter()) {
                    d.r = if dilate { d.r.max(s.r) } else { d.r.min(s.r) };
                }
            }
        }
        for px in dst_row.iter_mut() {
            let v = safe_clamp_f32(px.r, 0.0, 1.0);
            *px = Rgba32F::new(v, v, v, 1.0);
        }
    })
}

impl EffectPlugin for MatteRefineEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: MATTE_REFINE_ID.to_owned(),
            label: "Bulldog Matte Refine".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Alpha matte morphological choke/dilate, 3x3 despeckle, level clipping, and linear-light feathering for clean compositing.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "choke",
                    "Choke / Expand",
                    "Negative values shrink (erode) the alpha matte; positive values expand (dilate) it",
                    0.0,
                    -0.05,
                    0.05,
                ),
                ParamDescriptor::double(
                    "feather",
                    "Feather",
                    "Soft Gaussian-approximation blur applied to the alpha matte",
                    0.0,
                    0.0,
                    0.08,
                ),
                ParamDescriptor::double(
                    "clip_black",
                    "Clip Black",
                    "Alpha values below this floor are pushed cleanly to transparent",
                    0.0,
                    0.0,
                    0.95,
                ),
                ParamDescriptor::double(
                    "clip_white",
                    "Clip White",
                    "Alpha values above this ceiling are solidified to opaque",
                    1.0,
                    0.05,
                    1.0,
                ),
                ParamDescriptor::double(
                    "despeckle",
                    "Despeckle",
                    "3x3 median blend removing isolated alpha pinholes and stray noise",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::boolean(
                    "invert_alpha",
                    "Invert Matte",
                    "Inverts the refined alpha channel",
                    false,
                ),
                ParamDescriptor::choice(
                    "view_mode",
                    "View Mode",
                    "Inspect either the composited image with refined alpha or the grayscale matte",
                    0,
                    &["Final Composite", "Matte Overlay"],
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original alpha (0.0) and refined alpha (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let view_mode = params.get_choice("view_mode", 0, 2);
        if view_mode != 0 {
            return None;
        }
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
            return Some(IdentityClip::Source);
        }
        let choke = params.get_double("choke", 0.0, -0.05, 0.05);
        let feather = params.get_double("feather", 0.0, 0.0, 0.08);
        let clip_black = params.get_double("clip_black", 0.0, 0.0, 0.95);
        let clip_white = params.get_double("clip_white", 1.0, 0.05, 1.0);
        let despeckle = params.get_double("despeckle", 0.0, 0.0, 1.0);
        let invert = params.get_bool("invert_alpha", false);

        if choke.abs() <= 1e-6
            && feather <= 1e-6
            && clip_black <= 1e-6
            && clip_white >= 1.0 - 1e-6
            && despeckle <= 1e-6
            && !invert
        {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::expansion_padding(src_rod, params);
        src_rod.expand(pad, pad)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::expansion_padding(render_window, params);
        render_window.expand(pad, pad)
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

        let choke = params.get_double("choke", 0.0, -0.05, 0.05);
        let feather = params.get_double("feather", 0.0, 0.0, 0.08);
        let clip_black = params.get_double("clip_black", 0.0, 0.0, 0.95) as f32;
        let clip_white = params.get_double("clip_white", 1.0, 0.05, 1.0) as f32;
        let despeckle = params.get_double("despeckle", 0.0, 0.0, 1.0) as f32;
        let invert = params.get_bool("invert_alpha", false);
        let view_mode = params.get_choice("view_mode", 0, 2);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        // Stage 1: Extract sanitized alpha (with optional 3x3 median despeckle) into pooled matte buffer.
        let mut matte_a = pool.acquire(width, height)?;
        let mut matte_b = pool.acquire(width, height)?;

        let result = (|| -> CoreResult<()> {
            let src_pixels = src.pixels();
            let w_usize = width as usize;

            render_rows_parallel(&mut matte_a, ctx.abort, |y, out_row| {
                let row_start = (y as usize).saturating_mul(w_usize);
                if despeckle <= 1e-4 {
                    if let Some(s_row) = src_pixels.get(row_start..row_start + w_usize) {
                        for (s, d) in s_row.iter().zip(out_row.iter_mut()) {
                            let a = safe_clamp_f32(s.sanitized().a, 0.0, 1.0);
                            *d = Rgba32F::new(a, a, a, 1.0);
                        }
                    }
                } else {
                    let yi = y as i32;
                    for (x, d) in out_row.iter_mut().enumerate() {
                        let xi = x as i32;
                        let a4 = src.get_pixel_clamped(xi, yi).sanitized().a;
                        let med = median9(
                            src.get_pixel_clamped(xi - 1, yi - 1).sanitized().a,
                            src.get_pixel_clamped(xi, yi - 1).sanitized().a,
                            src.get_pixel_clamped(xi + 1, yi - 1).sanitized().a,
                            src.get_pixel_clamped(xi - 1, yi).sanitized().a,
                            a4,
                            src.get_pixel_clamped(xi + 1, yi).sanitized().a,
                            src.get_pixel_clamped(xi - 1, yi + 1).sanitized().a,
                            src.get_pixel_clamped(xi, yi + 1).sanitized().a,
                            src.get_pixel_clamped(xi + 1, yi + 1).sanitized().a,
                        );
                        let a = safe_clamp_f32(a4 + (med - a4) * despeckle, 0.0, 1.0);
                        *d = Rgba32F::new(a, a, a, 1.0);
                    }
                }
            })?;

            // Stage 2: Morphological choke (erode) or expand (dilate) with fractional smoothing.
            let min_dim = f64::from(width.min(height).max(1));
            let choke_px_f = (choke.abs() * min_dim).min(f64::from(MAX_CHOKE_RADIUS_PX));
            if choke_px_f > 1e-4 {
                let dilate = choke > 0.0;
                let r_ceil = (choke_px_f.ceil() as u32).clamp(1, MAX_CHOKE_RADIUS_PX);
                morph_horizontal(&matte_a, &mut matte_b, r_ceil, dilate, ctx.abort)?;
                morph_vertical(&matte_b, &mut matte_a, r_ceil, dilate, ctx.abort)?;

                // Blend smoothly when choke_px_f < 1.0 to avoid sub-pixel stepping.
                if choke_px_f < 1.0 {
                    let frac = choke_px_f as f32;
                    render_rows_parallel(&mut matte_a, ctx.abort, |y, row| {
                        let start = (y as usize).saturating_mul(w_usize);
                        if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                            for (s, m) in s_row.iter().zip(row.iter_mut()) {
                                let orig = safe_clamp_f32(s.sanitized().a, 0.0, 1.0);
                                let blended = orig + (m.r - orig) * frac;
                                *m = Rgba32F::new(blended, blended, blended, 1.0);
                            }
                        }
                    })?;
                }
            }

            // Stage 3: Level clipping (Black/White crush) before feathering so edges remain crisp.
            if clip_black > 1e-6 || clip_white < 1.0 - 1e-6 {
                let lo = clip_black.min(clip_white - 1e-4).max(0.0);
                let hi = clip_white.max(lo + 1e-4).min(1.0);
                let inv_span = safe_div_f32(1.0, hi - lo, 1.0);
                render_rows_parallel(&mut matte_a, ctx.abort, |_y, row| {
                    for px in row.iter_mut() {
                        let v = safe_clamp_f32((px.r - lo) * inv_span, 0.0, 1.0);
                        *px = Rgba32F::new(v, v, v, 1.0);
                    }
                })?;
            }

            // Stage 4: Linear-light Gaussian feathering on alpha matte.
            let feather_px =
                normalized_radius_to_pixels(feather, width, height, MAX_BLUR_RADIUS_PX);
            if feather_px > 0 {
                let mut scratch = pool.acquire(width, height)?;
                let blur_res = gaussian_approx_blur(
                    &matte_a,
                    &mut matte_b,
                    &mut scratch,
                    feather_px,
                    ctx.abort,
                );
                pool.release(scratch);
                blur_res?;
                std::mem::swap(&mut matte_a, &mut matte_b);
            }

            // Stage 5: Final composite or grayscale matte overlay.
            let matte_pixels = matte_a.pixels();
            render_rows_parallel(output, ctx.abort, |y, out_row| {
                let row_start = (y as usize).saturating_mul(w_usize);
                let Some(s_row) = src_pixels.get(row_start..row_start + w_usize) else {
                    return;
                };
                let Some(m_row) = matte_pixels.get(row_start..row_start + w_usize) else {
                    return;
                };
                for ((src_px, m_px), dst_px) in
                    s_row.iter().zip(m_row.iter()).zip(out_row.iter_mut())
                {
                    let p = src_px.sanitized();
                    let mut refined_a = safe_clamp_f32(m_px.r, 0.0, 1.0);
                    if invert {
                        refined_a = 1.0 - refined_a;
                    }
                    let final_a = safe_clamp_f32(p.a + (refined_a - p.a) * mix, 0.0, 1.0);

                    if view_mode == 1 {
                        *dst_px = Rgba32F::new(final_a, final_a, final_a, 1.0);
                    } else if final_a <= 1e-6 {
                        *dst_px = Rgba32F::TRANSPARENT;
                    } else {
                        *dst_px = Rgba32F::new(p.r, p.g, p.b, final_a);
                    }
                }
            })
        })();

        pool.release(matte_a);
        pool.release(matte_b);
        result
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectI};
    use bulldog_ofx::validate_plugin;

    use super::*;

    fn test_ctx(width: u32, height: u32) -> RenderContext<'static> {
        static ABORT: NeverAbort = NeverAbort;
        RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, width as i32, height as i32),
            rod: RectD::new(0.0, 0.0, f64::from(width), f64::from(height)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            abort: &ABORT,
            backend: BackendKind::Cpu,
        }
    }

    #[test]
    fn matte_refine_descriptor_and_identity() {
        let effect = MatteRefineEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("choke", ParamValue::Double(-0.02));
        assert_eq!(effect.is_identity(&params, 0.0), None);

        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));
    }

    #[test]
    fn matte_refine_erodes_dilates_and_despeckles_alpha() {
        let effect = MatteRefineEffect;
        let (w, h) = (32u32, 32u32);
        let mut src = LinearFrame::try_new(w, h).expect("src");
        for y in 0..h {
            for x in 0..w {
                let inside = (10..22).contains(&x) && (10..22).contains(&y);
                let a = if inside { 1.0 } else { 0.0 };
                src.set_pixel(x, y, Rgba32F::new(0.8, 0.4, 0.2, a));
            }
        }
        // Add an isolated stray white alpha pixel outside the square.
        src.set_pixel(3, 3, Rgba32F::new(0.8, 0.4, 0.2, 1.0));

        let mut pool = BufferPool::new();

        // Despeckle kills the isolated pinhole/stray pixel at (3, 3) while keeping core (16, 16).
        let mut desp_params = ParamSet::defaults_from(&effect.descriptor().params);
        desp_params.insert("despeckle", ParamValue::Double(1.0));
        let mut out_desp = LinearFrame::try_new(w, h).expect("out_desp");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_desp,
                &desp_params,
                &test_ctx(w, h),
                &mut pool,
            )
            .expect("despeckle render");
        assert_eq!(out_desp.get_pixel(3, 3).expect("stray").a, 0.0);
        assert_eq!(out_desp.get_pixel(16, 16).expect("core").a, 1.0);

        // Negative choke erodes the square boundary pixel (10, 16) to transparent.
        let mut erode_params = ParamSet::defaults_from(&effect.descriptor().params);
        erode_params.insert("choke", ParamValue::Double(-0.05));
        let mut out_erode = LinearFrame::try_new(w, h).expect("out_erode");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_erode,
                &erode_params,
                &test_ctx(w, h),
                &mut pool,
            )
            .expect("erode render");
        assert_eq!(out_erode.get_pixel(10, 16).expect("eroded edge").a, 0.0);
        assert_eq!(out_erode.get_pixel(16, 16).expect("eroded core").a, 1.0);

        // Positive choke expands outside boundary pixel (9, 16) to opaque and expands RoD.
        let mut dilate_params = ParamSet::defaults_from(&effect.descriptor().params);
        dilate_params.insert("choke", ParamValue::Double(0.05));
        let rod =
            effect.region_of_definition(RectD::new(0.0, 0.0, 32.0, 32.0), &dilate_params, 0.0);
        assert!(rod.width() > 32.0);
        let mut out_dilate = LinearFrame::try_new(w, h).expect("out_dilate");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_dilate,
                &dilate_params,
                &test_ctx(w, h),
                &mut pool,
            )
            .expect("dilate render");
        assert_eq!(out_dilate.get_pixel(9, 16).expect("dilated edge").a, 1.0);
    }

    #[test]
    fn matte_refine_handles_hostile_params_and_inverted_clips() {
        let effect = MatteRefineEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("clip_black", ParamValue::Double(0.9));
        params.insert("clip_white", ParamValue::Double(0.1)); // crossed thresholds
        params.insert("choke", ParamValue::Double(f64::NAN));
        params.insert("feather", ParamValue::Double(f64::INFINITY));
        params.insert("view_mode", ParamValue::Choice(1));

        let mut tiny = LinearFrame::try_new(1, 1).expect("1x1");
        tiny.set_pixel(0, 0, Rgba32F::new(0.5, 0.5, 0.5, f32::NAN));
        let mut out = LinearFrame::try_new(1, 1).expect("out");
        let mut pool = BufferPool::new();

        effect
            .render(
                &RenderInputs::single(&tiny),
                &mut out,
                &params,
                &test_ctx(1, 1),
                &mut pool,
            )
            .expect("hostile render");
        let p = out.get_pixel(0, 0).expect("px");
        assert!(p.r.is_finite() && p.g.is_finite() && p.b.is_finite() && p.a.is_finite());
    }
}
