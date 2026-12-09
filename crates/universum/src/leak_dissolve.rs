//! **Bulldog Leak Dissolve** — Organic additive stray-light sweep transition in linear light.
//!
//! Sweeps layered, soft elliptical optical light lobes across the cut while transitioning
//! smoothly from `SourceFrom` to `SourceTo`, delivering an authentic analog light-leak cut.

use core::f32::consts::PI;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Leak Dissolve transition.
pub const LEAK_DISSOLVE_ID: &str = "br.com.bulldog.complements.universum.leak_dissolve";

/// Organic additive optical light-leak sweep transition.
#[derive(Debug, Default)]
pub struct LeakDissolveTransition;

impl EffectPlugin for LeakDissolveTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: LEAK_DISSOLVE_ID.to_owned(),
            label: "Bulldog Leak Dissolve".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Organic optical light-leak sweep transition with multi-lobe additive linear glow washing smoothly across the cut."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from SourceFrom (0.0) to SourceTo (1.0)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Leak Intensity",
                    "Peak linear HDR emission brightness of the light leak wash",
                    1.35,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Sweep Angle",
                    "Direction of the light-leak sweep across the frame in degrees",
                    20.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::rgba(
                    "primary_color",
                    "Primary Color",
                    "Warm primary light-leak lobe color",
                    [1.0, 0.42, 0.08, 1.0],
                ),
                ParamDescriptor::rgba(
                    "secondary_color",
                    "Secondary Color",
                    "Secondary trailing optical flare lobe color",
                    [0.95, 0.14, 0.32, 1.0],
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How optical light leaks combine over the crossfaded clips",
                    0,
                    &["Add (Linear)", "Screen"],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed shaping the elliptical light lobes",
                    77,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let t = params.get_double("Transition", 0.0, 0.0, 1.0);
        if t <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if t >= 1.0 - 1e-6 {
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
        let Some(from) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };

        let t = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        if t <= 1e-6 {
            return output.copy_from(from);
        }
        if t >= 1.0 - 1e-6 {
            return output.copy_from(to);
        }

        let intensity = params.get_double("intensity", 1.35, 0.0, 4.0) as f32;
        let angle_rad = (params.get_double("angle_deg", 20.0, -180.0, 180.0) as f32).to_radians();
        let col_a = params.get_rgba("primary_color", [1.0, 0.42, 0.08, 1.0]);
        let col_b = params.get_rgba("secondary_color", [0.95, 0.14, 0.32, 1.0]);
        let blend_mode = params.get_choice("blend_mode", 0, 2);
        let seed = params.get_int("seed", 77, 0, 999_999) as u64;

        let width = from.width();
        let height = from.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let same_dims = from.width() == to.width() && from.height() == to.height();

        let (sin_a, cos_a) = angle_rad.sin_cos();
        let bell = safe_clamp_f32((t * PI).sin(), 0.0, 1.0);
        let eff_intensity = intensity * bell.powf(0.85);

        // Precompute 4 deterministic sweeping elliptical optical lobes.
        let lobes: [(f32, f32, f32, f32, f32, f32); 4] = [
            (
                -0.45 + t * 1.9 + (hash_2d(1, 0, 0, seed) - 0.5) * 0.25,
                0.25 + hash_2d(2, 0, 0, seed) * 0.5,
                0.38,
                0.72,
                1.0,
                0.0,
            ),
            (
                -0.25 + t * 1.65 + (hash_2d(3, 1, 0, seed) - 0.5) * 0.3,
                0.15 + hash_2d(4, 1, 0, seed) * 0.7,
                0.28,
                0.55,
                0.85,
                0.75,
            ),
            (
                -0.65 + t * 2.15 + (hash_2d(5, 2, 0, seed) - 0.5) * 0.2,
                0.20 + hash_2d(6, 2, 0, seed) * 0.6,
                0.22,
                0.85,
                0.75,
                0.35,
            ),
            (
                -0.35 + t * 1.80 + (hash_2d(7, 3, 0, seed) - 0.5) * 0.25,
                0.30 + hash_2d(8, 3, 0, seed) * 0.4,
                0.52,
                0.45,
                0.65,
                1.0,
            ),
        ];

        let ca = [col_a[0], col_a[1], col_a[2]];
        let cb = [col_b[0], col_b[1], col_b[2]];

        let from_pixels = from.pixels();
        let to_pixels = to.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);

            for (x, dst_px) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;

                // Rotate coordinates into sweep space so the dissolve follows the leak front.
                let cu = u - 0.5;
                let cv = v - 0.5;
                let su = cu * cos_a + cv * sin_a + 0.5;
                let sv = -cu * sin_a + cv * cos_a + 0.5;

                // Directional soft wipe synchronized with the peak of the light leak.
                let wipe_pos = t * 1.5 - 0.25;
                let local_t = safe_clamp_f32((wipe_pos - su + 0.35) / 0.7, 0.0, 1.0);
                let mix_t = local_t * local_t * (3.0 - 2.0 * local_t);

                let a = from_pixels
                    .get(row_start.saturating_add(x))
                    .copied()
                    .unwrap_or(Rgba32F::TRANSPARENT)
                    .sanitized();
                let b = if same_dims {
                    to_pixels
                        .get(row_start.saturating_add(x))
                        .copied()
                        .unwrap_or(Rgba32F::TRANSPARENT)
                        .sanitized()
                } else {
                    to.sample_bilinear(u, v, true).sanitized()
                };

                let base = a.premultiply().lerp(b.premultiply(), mix_t).unpremultiply();

                // Accumulate organic elliptical stray-light lobes.
                let mut lr = 0.0_f32;
                let mut lg = 0.0_f32;
                let mut lb = 0.0_f32;
                for &(cx, cy, rx, ry, gain, color_mix) in &lobes {
                    let dx = safe_div_f32(su - cx, rx, 0.0);
                    let dy = safe_div_f32(sv - cy, ry, 0.0);
                    let d2 = dx * dx + dy * dy;
                    let w = (-d2 * 1.8).exp() * gain;
                    // Subtle warm core boost inside intense lobe centers.
                    let core = (-d2 * 5.0).exp() * 0.35 * gain;
                    let r_col = ca[0] + (cb[0] - ca[0]) * color_mix;
                    let g_col = ca[1] + (cb[1] - ca[1]) * color_mix;
                    let b_col = ca[2] + (cb[2] - ca[2]) * color_mix;
                    lr += w * r_col + core * 1.1;
                    lg += w * g_col + core * 0.95;
                    lb += w * b_col + core * 0.7;
                }

                lr *= eff_intensity;
                lg *= eff_intensity;
                lb *= eff_intensity;

                let (out_r, out_g, out_b) = if blend_mode == 1 {
                    // Screen composite (gentle highlight roll-off).
                    let scr = |s: f32, l: f32| {
                        let sc = s.max(0.0);
                        let lc = safe_clamp_f32(l, 0.0, 1.0);
                        sc + lc - sc.min(1.0) * lc
                    };
                    (scr(base.r, lr), scr(base.g, lg), scr(base.b, lb))
                } else {
                    (
                        (base.r + lr).max(0.0),
                        (base.g + lg).max(0.0),
                        (base.b + lb).max(0.0),
                    )
                };

                let leak_luma = (0.2126 * lr + 0.7152 * lg + 0.0722 * lb).min(1.0);
                let out_a = safe_clamp_f32(base.a.max(leak_luma * bell), 0.0, 1.0);
                if out_a <= 1e-6 {
                    *dst_px = Rgba32F::TRANSPARENT;
                } else {
                    *dst_px = Rgba32F::new(out_r, out_g, out_b, out_a);
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };
    use bulldog_ofx::validate_plugin;

    use super::*;

    fn test_ctx(width: u32, height: u32) -> RenderContext<'static> {
        static ABORT: NeverAbort = NeverAbort;
        RenderContext {
            frame_time: 3.0,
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
    fn leak_dissolve_identity_determinism_and_warm_wash() {
        let effect = LeakDissolveTransition;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("Transition", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&params, 0.0),
            Some(IdentityClip::SourceFrom)
        );
        params.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(
            effect.is_identity(&params, 0.0),
            Some(IdentityClip::SourceTo)
        );

        let mut from = LinearFrame::try_new(32, 32).expect("from");
        let mut to = LinearFrame::try_new(32, 32).expect("to");
        for px in from.pixels_mut() {
            *px = Rgba32F::new(0.05, 0.08, 0.15, 1.0);
        }
        for px in to.pixels_mut() {
            *px = Rgba32F::new(0.06, 0.10, 0.12, 1.0);
        }

        params.insert("Transition", ParamValue::Double(0.5));
        let mut out_a = LinearFrame::try_new(32, 32).expect("out_a");
        let mut out_b = LinearFrame::try_new(32, 32).expect("out_b");
        let mut pool = BufferPool::new();
        effect
            .render(
                &RenderInputs::transition(&from, &to),
                &mut out_a,
                &params,
                &test_ctx(32, 32),
                &mut pool,
            )
            .expect("render a");
        effect
            .render(
                &RenderInputs::transition(&from, &to),
                &mut out_b,
                &params,
                &test_ctx(32, 32),
                &mut pool,
            )
            .expect("render b");

        assert_eq!(out_a.pixels(), out_b.pixels());
        let max_r = out_a.pixels().iter().map(|p| p.r).fold(0.0_f32, f32::max);
        assert!(
            max_r > 0.6,
            "expected warm optical light leak wash: max_r={max_r}"
        );
    }

    #[test]
    fn leak_dissolve_handles_hostile_1x1() {
        let effect = LeakDissolveTransition;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("Transition", ParamValue::Double(0.5));
        params.insert("intensity", ParamValue::Double(f64::INFINITY));
        params.insert("angle_deg", ParamValue::Double(f64::NAN));
        params.insert("blend_mode", ParamValue::Choice(1));

        let mut from = LinearFrame::try_new(1, 1).expect("from");
        let mut to = LinearFrame::try_new(1, 1).expect("to");
        from.set_pixel(0, 0, Rgba32F::new(f32::NAN, 0.2, 0.1, 1.0));
        to.set_pixel(0, 0, Rgba32F::new(0.2, f32::INFINITY, 0.1, 1.0));
        let mut out = LinearFrame::try_new(1, 1).expect("out");
        let mut pool = BufferPool::new();

        effect
            .render(
                &RenderInputs::transition(&from, &to),
                &mut out,
                &params,
                &test_ctx(1, 1),
                &mut pool,
            )
            .expect("hostile 1x1");
        let p = out.get_pixel(0, 0).expect("px");
        assert!(p.r.is_finite() && p.g.is_finite() && p.b.is_finite() && p.a.is_finite());
    }
}
