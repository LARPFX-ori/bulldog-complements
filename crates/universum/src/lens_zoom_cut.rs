//! **Bulldog Lens Zoom Cut** — Optical zoom transition with barrel warp, chromatic split, and radial blur.
//!
//! Smoothly accelerates into or out of the focal point across the cut with dynamic barrel/pincushion
//! lens curvature, peak RGB chromatic aberration, and multi-tap radial motion blur.

use core::f32::consts::PI;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Lens Zoom Cut transition.
pub const LENS_ZOOM_CUT_ID: &str = "br.com.bulldog.complements.universum.lens_zoom_cut";

const ZOOM_MODES: [&str; 2] = ["Zoom In", "Zoom Out"];

/// Seamless optical zoom transition with barrel lens warp, chromatic split, and radial motion blur.
#[derive(Debug, Default)]
pub struct LensZoomCutTransition;

#[inline]
fn mirror_unit(v: f32) -> f32 {
    let m = v.rem_euclid(2.0);
    if m <= 1.0 { m } else { 2.0 - m }
}

#[inline]
fn sample_warped_rgb(
    img: &LinearFrame,
    u: f32,
    v: f32,
    scale: f32,
    warp: f32,
    chroma: f32,
    aspect: f32,
) -> Rgba32F {
    let dx = u - 0.5;
    let dy = v - 0.5;
    let r2 = (dx * aspect) * (dx * aspect) + dy * dy;
    let dist_fac = (1.0 + warp * r2).max(0.2);

    let sample_at = |ch_scale: f32| -> Rgba32F {
        let s = (scale * dist_fac * ch_scale).max(0.05);
        let su = mirror_unit(0.5 + dx * s);
        let sv = mirror_unit(0.5 + dy * s);
        img.sample_bilinear(su, sv, true).sanitized()
    };

    if chroma.abs() <= 1e-5 {
        return sample_at(1.0);
    }
    let pr = sample_at(1.0 - chroma);
    let pg = sample_at(1.0);
    let pb = sample_at(1.0 + chroma);
    Rgba32F::new(pr.r, pg.g, pb.b, pg.a)
}

impl EffectPlugin for LensZoomCutTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: LENS_ZOOM_CUT_ID.to_owned(),
            label: "Bulldog Lens Zoom Cut".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Seamless optical zoom transition with dynamic barrel/pincushion lens curvature, chromatic dispersion, and radial motion blur."
                .to_owned(),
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
                ParamDescriptor::choice(
                    "direction",
                    "Zoom Direction",
                    "Zoom forward into the incoming clip or pull backward out of the outgoing clip",
                    0,
                    &ZOOM_MODES,
                ),
                ParamDescriptor::double(
                    "zoom_strength",
                    "Zoom Depth",
                    "Peak optical magnification factor at the cut point",
                    0.75,
                    0.1,
                    2.0,
                ),
                ParamDescriptor::double(
                    "lens_warp",
                    "Lens Curvature",
                    "Dynamic barrel/pincushion optical distortion peaking at midpoint",
                    0.35,
                    -0.8,
                    0.8,
                ),
                ParamDescriptor::double(
                    "chroma_split",
                    "Chromatic Fringe",
                    "Peak radial RGB dispersion at midpoint",
                    0.04,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "motion_blur",
                    "Radial Motion Blur",
                    "Multi-tap radial shutter blur strength during peak zoom velocity",
                    0.65,
                    0.0,
                    1.0,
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
        let width = from_img.width().max(to_img.width());
        let height = from_img.height().max(to_img.height());
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        if progress <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, row| {
                let v = (y as f32 + 0.5) * inv_h;
                for (x, o) in row.iter_mut().enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    *o = from_img.sample_bilinear(u, v, true).sanitized();
                }
            });
        }
        if progress >= 1.0 - 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, row| {
                let v = (y as f32 + 0.5) * inv_h;
                for (x, o) in row.iter_mut().enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    *o = to_img.sample_bilinear(u, v, true).sanitized();
                }
            });
        }

        let zoom_out = params.get_choice("direction", 0, ZOOM_MODES.len()) == 1;
        let zoom_strength = params.get_double("zoom_strength", 0.75, 0.1, 2.0) as f32;
        let lens_warp = params.get_double("lens_warp", 0.35, -0.8, 0.8) as f32;
        let chroma_split = params.get_double("chroma_split", 0.04, 0.0, 0.15) as f32;
        let motion_blur = params.get_double("motion_blur", 0.65, 0.0, 1.0) as f32;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let peak = (progress * PI).sin().max(0.0);
        let ease = 0.5 - 0.5 * (progress * PI).cos();

        // Outgoing clip zooms dramatically across the first half; incoming clip settles from opposite zoom.
        let sign = if zoom_out { 1.0_f32 } else { -1.0_f32 };
        let from_scale = (2.0_f32).powf(sign * ease * zoom_strength * 1.4);
        let to_scale = (2.0_f32).powf(-sign * (1.0 - ease) * zoom_strength * 1.4);

        let cur_warp = lens_warp * peak;
        let cur_chroma = chroma_split * peak;
        let blur_span = motion_blur * peak * 0.22 * zoom_strength;
        let blend_t = safe_clamp_f32((progress - 0.34) / 0.32, 0.0, 1.0);
        let smooth_blend = blend_t * blend_t * (3.0 - 2.0 * blend_t);

        const TAPS: usize = 7;
        let inv_taps = 1.0 / TAPS as f32;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;

                let mut ar = 0.0_f32;
                let mut ag = 0.0_f32;
                let mut ab = 0.0_f32;
                let mut aa = 0.0_f32;

                for tap in 0..TAPS {
                    let frac = (tap as f32 / (TAPS - 1) as f32) - 0.5;
                    let tap_mul = (1.0 + frac * blur_span).max(0.2);

                    let px = if smooth_blend <= 1e-5 {
                        sample_warped_rgb(
                            from_img,
                            u,
                            v,
                            from_scale * tap_mul,
                            cur_warp,
                            cur_chroma,
                            aspect,
                        )
                    } else if smooth_blend >= 1.0 - 1e-5 {
                        sample_warped_rgb(
                            to_img,
                            u,
                            v,
                            to_scale * tap_mul,
                            cur_warp,
                            cur_chroma,
                            aspect,
                        )
                    } else {
                        let a = sample_warped_rgb(
                            from_img,
                            u,
                            v,
                            from_scale * tap_mul,
                            cur_warp,
                            cur_chroma,
                            aspect,
                        )
                        .premultiply();
                        let b = sample_warped_rgb(
                            to_img,
                            u,
                            v,
                            to_scale * tap_mul,
                            cur_warp,
                            cur_chroma,
                            aspect,
                        )
                        .premultiply();
                        a.lerp(b, smooth_blend).unpremultiply()
                    };

                    let p = px.premultiply();
                    ar += p.r;
                    ag += p.g;
                    ab += p.b;
                    aa += p.a;
                }

                *o = Rgba32F::new(ar * inv_taps, ag * inv_taps, ab * inv_taps, aa * inv_taps)
                    .unpremultiply();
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
    fn lens_zoom_cut_endpoints_identity_and_midpoint_chroma_blur() {
        let effect = LensZoomCutTransition;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceFrom));
        p.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceTo));

        let mut pool = BufferPool::new();
        let mut from = pool.acquire(32, 24).unwrap();
        let mut to = pool.acquire(32, 24).unwrap();
        from.pixels_mut().fill(Rgba32F::new(0.9, 0.1, 0.1, 1.0));
        to.pixels_mut().fill(Rgba32F::new(0.1, 0.2, 0.9, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 24),
            rod: RectD::new(0.0, 0.0, 32.0, 24.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();

        p.insert("Transition", ParamValue::Double(0.5));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();
        let mid = out.get_pixel(16, 12).unwrap();
        assert!(
            mid.r > 0.3 && mid.b > 0.3,
            "expected smooth cross-zoom blend: {mid:?}"
        );
    }
}
