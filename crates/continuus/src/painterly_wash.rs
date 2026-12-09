//! **Bulldog Painterly Wash** — Kuwahara brush-stroke painting stylizer with paper grain.
//!
//! Uses a bounded 4-quadrant Kuwahara variance filter to flatten noisy regions into
//! crisp-edged oil/watercolor brushstrokes, paired with optional contour ink and canvas texture.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d_signed,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f32,
};

/// OpenFX identifier for the Continuus Painterly Wash stylization effect.
pub const PAINTERLY_WASH_ID: &str = "br.com.bulldog.complements.continuus.painterly_wash";

/// Hard upper bound on Kuwahara quadrant radius in pixels (§0.5 bounded work).
const MAX_BRUSH_RADIUS_PX: i32 = 8;

/// Non-linear Kuwahara oil/watercolor brushstroke stylizer.
#[derive(Debug, Default)]
pub struct PainterlyWashEffect;

#[inline]
fn eval_quadrant(
    src: &LinearFrame,
    cx: i32,
    cy: i32,
    dx0: i32,
    dx1: i32,
    dy0: i32,
    dy1: i32,
) -> (f32, f32, f32, f32) {
    let mut sum_r = 0.0_f32;
    let mut sum_g = 0.0_f32;
    let mut sum_b = 0.0_f32;
    let mut sum_y = 0.0_f32;
    let mut sum_y2 = 0.0_f32;
    let mut count = 0.0_f32;

    for dy in dy0..=dy1 {
        for dx in dx0..=dx1 {
            let p = src.get_pixel_clamped(cx + dx, cy + dy).sanitized();
            let y = p.luma_rec709().max(0.0);
            sum_r += p.r.max(0.0);
            sum_g += p.g.max(0.0);
            sum_b += p.b.max(0.0);
            sum_y += y;
            sum_y2 += y * y;
            count += 1.0;
        }
    }

    let inv_n = safe_div_f32(1.0, count, 1.0);
    let mean_r = sum_r * inv_n;
    let mean_g = sum_g * inv_n;
    let mean_b = sum_b * inv_n;
    let mean_y = sum_y * inv_n;
    let var = (sum_y2 * inv_n - mean_y * mean_y).max(0.0);
    (mean_r, mean_g, mean_b, var)
}

impl EffectPlugin for PainterlyWashEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PAINTERLY_WASH_ID.to_owned(),
            label: "Bulldog Painterly Wash".to_owned(),
            grouping: "Bulldog Continuus".to_owned(),
            description: "Oil and watercolor brushstroke stylization using a 4-quadrant Kuwahara variance filter with optional ink edge reinforcement and paper tooth."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "brush_size",
                    "Brush Size",
                    "Kuwahara stroke radius normalized to the shorter frame dimension",
                    0.008,
                    0.0,
                    0.04,
                ),
                ParamDescriptor::double(
                    "edge_ink",
                    "Contour Ink",
                    "Subtle dark contour reinforcement along strong brushstroke edges",
                    0.18,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "paper_grain",
                    "Canvas / Paper Tooth",
                    "Deterministic subtle organic paper texture modulation",
                    0.12,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::double(
                    "saturation",
                    "Pigment Richness",
                    "Color saturation multiplier applied to painted strokes",
                    1.15,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and painted result (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let brush = params.get_double("brush_size", 0.008, 0.0, 0.04);
        let ink = params.get_double("edge_ink", 0.18, 0.0, 1.0);
        let grain = params.get_double("paper_grain", 0.12, 0.0, 0.5);
        let sat = params.get_double("saturation", 1.15, 0.0, 2.0);
        if mix <= 1e-6
            || (brush <= 1e-6 && ink <= 1e-6 && grain <= 1e-6 && (sat - 1.0).abs() <= 1e-6)
        {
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
        let brush_norm = params.get_double("brush_size", 0.008, 0.0, 0.04) as f32;
        let edge_ink = params.get_double("edge_ink", 0.18, 0.0, 1.0) as f32;
        let paper_grain = params.get_double("paper_grain", 0.12, 0.0, 0.5) as f32;
        let saturation = params.get_double("saturation", 1.15, 0.0, 2.0) as f32;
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

        let min_dim = width.min(height) as f32;
        let radius = ((brush_norm * min_dim).round() as i32).clamp(0, MAX_BRUSH_RADIUS_PX);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let yi = y as i32;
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
                let xi = x as i32;

                let (mut r, mut g, mut b) = if radius > 0 {
                    let q0 = eval_quadrant(src, xi, yi, -radius, 0, -radius, 0);
                    let q1 = eval_quadrant(src, xi, yi, 0, radius, -radius, 0);
                    let q2 = eval_quadrant(src, xi, yi, -radius, 0, 0, radius);
                    let q3 = eval_quadrant(src, xi, yi, 0, radius, 0, radius);
                    let mut best = q0;
                    for q in [q1, q2, q3] {
                        if q.3 < best.3 {
                            best = q;
                        }
                    }
                    (best.0, best.1, best.2)
                } else {
                    (clean.r.max(0.0), clean.g.max(0.0), clean.b.max(0.0))
                };

                // Pigment saturation adjustment around Rec.709 luma.
                let y_luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                r = (y_luma + (r - y_luma) * saturation).max(0.0);
                g = (y_luma + (g - y_luma) * saturation).max(0.0);
                b = (y_luma + (b - y_luma) * saturation).max(0.0);

                // Optional contour ink darkening along strong luminance edges.
                if edge_ink > 1e-5 {
                    let lx = src.get_pixel_clamped(xi + 1, yi).luma_rec709()
                        - src.get_pixel_clamped(xi - 1, yi).luma_rec709();
                    let ly = src.get_pixel_clamped(xi, yi + 1).luma_rec709()
                        - src.get_pixel_clamped(xi, yi - 1).luma_rec709();
                    let grad = safe_clamp_f32(lx.hypot(ly) * 1.8, 0.0, 1.0);
                    let ink_mult = safe_clamp_f32(1.0 - grad * edge_ink * 0.85, 0.1, 1.0);
                    r *= ink_mult;
                    g *= ink_mult;
                    b *= ink_mult;
                }

                // Deterministic static canvas/paper tooth.
                if paper_grain > 1e-5 {
                    let weave_h = hash_2d_signed(xi / 2, yi, 17, 3);
                    let weave_v = hash_2d_signed(xi, yi / 2, 29, 7);
                    let tooth = 1.0 + (weave_h + weave_v) * 0.14 * paper_grain;
                    r = (r * tooth).max(0.0);
                    g = (g * tooth).max(0.0);
                    b = (b * tooth).max(0.0);
                }

                let painted = Rgba32F::new(
                    sanitize_f32(r, clean.r),
                    sanitize_f32(g, clean.g),
                    sanitize_f32(b, clean.b),
                    clean.a,
                );
                *o = if mix >= 1.0 - 1e-6 {
                    painted
                } else {
                    clean.lerp(painted, mix)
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
    fn painterly_wash_smooths_texture_preserves_edges_and_respects_identity() {
        let effect = PainterlyWashEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        // 32x32 frame: left half noisy dark, right half noisy bright, crisp step at x=16.
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        for y in 0..32u32 {
            for x in 0..32u32 {
                let jitter = if (x + y) % 2 == 0 { 0.04 } else { -0.04 };
                let v = if x < 16 { 0.2 + jitter } else { 0.8 + jitter };
                src.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        let mut active = ParamSet::defaults_from(&effect.descriptor().params);
        active.insert("brush_size", ParamValue::Double(0.04));
        active.insert("edge_ink", ParamValue::Double(0.0));
        active.insert("paper_grain", ParamValue::Double(0.0));
        active.insert("saturation", ParamValue::Double(1.0));
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        let flat_ripple = (out.get_pixel(6, 16).unwrap().r - out.get_pixel(7, 16).unwrap().r).abs();
        let edge_step = (out.get_pixel(16, 16).unwrap().r - out.get_pixel(15, 16).unwrap().r).abs();
        assert!(
            flat_ripple < 0.02,
            "expected smoothed stroke: {flat_ripple}"
        );
        assert!(
            edge_step > 0.45,
            "expected preserved step edge: {edge_step}"
        );
    }
}
