//! **Bulldog Kinetic Transform** — Elastic/spring motion-graphics entrance & exit transformer.
//!
//! Animates position, scale, rotation, and opacity along configurable Ease-Out, Spring Overshoot,
//! Elastic Bounce, or Quintic curves driven by `progress`, with automatic multi-tap motion blur.

use core::f32::consts::PI;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Kinetic Transform motion utility.
pub const KINETIC_TRANSFORM_ID: &str =
    "br.com.bulldog.complements.caeruleus_nebulosus.kinetic_transform";

const CURVE_MODES: [&str; 4] = [
    "Ease Out Cubic",
    "Spring Overshoot",
    "Elastic Bounce",
    "Smooth Quintic",
];

/// Motion-graphics 2D entrance/exit transformer with spring curves and directional shutter blur.
#[derive(Debug, Default)]
pub struct KineticTransformEffect;

/// Evaluates easing factor `e(t)` in `[0..1+]` where `0 = start pose` and `1 = resting pose`.
#[inline]
fn eval_curve(t: f32, mode: usize, overshoot: f32) -> f32 {
    let tc = safe_clamp_f32(t, 0.0, 1.0);
    if tc <= 1e-6 {
        return 0.0;
    }
    if tc >= 1.0 - 1e-6 {
        return 1.0;
    }
    match mode {
        1 => {
            // Back-out spring overshoot curve.
            let c1 = 1.701_58 * overshoot.max(0.0);
            let c3 = c1 + 1.0;
            let u = tc - 1.0;
            1.0 + c3 * u * u * u + c1 * u * u
        }
        2 => {
            // Damped elastic bounce approaching 1.0 smoothly.
            let decay = (-6.5 * tc).exp();
            let osc = ((tc * 3.0 * PI) - PI * 0.5).cos();
            1.0 - decay * (1.0 - tc) * (1.0 + overshoot * 0.9 * osc)
        }
        3 => {
            // Smoothstep quintic S-curve.
            tc * tc * tc * (tc * (tc * 6.0 - 15.0) + 10.0)
        }
        _ => {
            // Ease Out Cubic.
            let u = 1.0 - tc;
            1.0 - u * u * u
        }
    }
}

#[derive(Clone, Copy)]
struct Pose {
    tx: f32,
    ty: f32,
    inv_scale: f32,
    cos_r: f32,
    sin_r: f32,
    alpha: f32,
}

impl EffectPlugin for KineticTransformEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: KINETIC_TRANSFORM_ID.to_owned(),
            label: "Bulldog Kinetic Transform".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Motion-graphics 2D entrance/exit transformer with Ease Out, Spring Overshoot, and Elastic Bounce curves plus multi-tap shutter motion blur."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "progress",
                    "Animation Progress",
                    "Normalized animation state (0.0 = off-screen/start pose, 1.0 = final resting pose)",
                    1.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "curve",
                    "Easing Curve",
                    "Motion timing profile applied to position, scale, and rotation",
                    1,
                    &CURVE_MODES,
                ),
                ParamDescriptor::point2d(
                    "start_offset",
                    "Start Offset",
                    "Normalized X/Y displacement at progress = 0.0",
                    [0.0, -0.35],
                    [-2.0, -2.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::double(
                    "start_scale",
                    "Start Scale",
                    "Uniform scale multiplier at progress = 0.0 (1.0 = resting size)",
                    0.75,
                    0.05,
                    3.0,
                ),
                ParamDescriptor::double(
                    "start_rotation",
                    "Start Rotation",
                    "Rotation angle in degrees at progress = 0.0",
                    -12.0,
                    -360.0,
                    360.0,
                ),
                ParamDescriptor::double(
                    "overshoot",
                    "Spring Strength",
                    "Overshoot and bounce amplitude for Spring / Elastic curves",
                    0.85,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::boolean(
                    "fade_in",
                    "Fade Opacity",
                    "Smoothly fades layer alpha from 0.0 to 1.0 during entrance",
                    true,
                ),
                ParamDescriptor::double(
                    "motion_blur",
                    "Shutter Motion Blur",
                    "Automatic velocity-driven multi-tap shutter blur during motion",
                    0.55,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::offset2d("start_offset", "Start Offset", None, [0.5, 0.5], 1.0)
                    .with_color([0.25, 0.95, 0.65, 1.0]),
                OverlayHandle::angle(
                    "start_rotation",
                    "Start Rotation",
                    None,
                    [0.5, 0.5],
                    0.18,
                    0.0,
                )
                .with_color([0.45, 0.92, 1.0, 1.0]),
                OverlayHandle::radius("start_scale", "Start Scale", None, [0.5, 0.5], 90.0, 0.25)
                    .with_color([1.0, 0.78, 0.22, 1.0]),
            ],
            Vec::new(),
            Vec::new(),
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let p = params.get_double("progress", 1.0, 0.0, 1.0);
        if p >= 1.0 - 1e-6 {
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
        let progress = params.get_double("progress", 1.0, 0.0, 1.0) as f32;
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if progress >= 1.0 - 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let curve = params.get_choice("curve", 1, CURVE_MODES.len());
        let [off_x, off_y] =
            params.get_point2d("start_offset", [0.0, -0.35], [-2.0, -2.0], [2.0, 2.0]);
        let start_scale = params.get_double("start_scale", 0.75, 0.05, 3.0) as f32;
        let start_rot =
            (params.get_double("start_rotation", -12.0, -360.0, 360.0) as f32).to_radians();
        let overshoot = params.get_double("overshoot", 0.85, 0.0, 2.0) as f32;
        let fade_in = params.get_bool("fade_in", true);
        let motion_blur = params.get_double("motion_blur", 0.55, 0.0, 1.0) as f32;

        const TAPS: usize = 7;
        let tap_count = if motion_blur <= 1e-4 { 1usize } else { TAPS };
        let inv_taps = 1.0 / tap_count as f32;
        let shutter = motion_blur * 0.045;

        let mut poses = [Pose {
            tx: 0.0,
            ty: 0.0,
            inv_scale: 1.0,
            cos_r: 1.0,
            sin_r: 0.0,
            alpha: 1.0,
        }; TAPS];
        for (i, slot) in poses.iter_mut().take(tap_count).enumerate() {
            let frac = if tap_count == 1 {
                0.0
            } else {
                (i as f32 / (tap_count - 1) as f32) - 0.5
            };
            let tp = safe_clamp_f32(progress + frac * shutter, 0.0, 1.0);
            let e = eval_curve(tp, curve, overshoot);
            let rem = 1.0 - e;
            let scale = (start_scale + (1.0 - start_scale) * e).max(0.02);
            let rot = start_rot * rem;
            let (sin_r, cos_r) = (-rot).sin_cos();
            let alpha = if fade_in {
                safe_clamp_f32(tp * 2.2, 0.0, 1.0)
            } else {
                1.0
            };
            *slot = Pose {
                tx: off_x * rem,
                ty: off_y * rem,
                inv_scale: 1.0 / scale,
                cos_r,
                sin_r,
                alpha,
            };
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;

                let mut ar = 0.0_f32;
                let mut ag = 0.0_f32;
                let mut ab = 0.0_f32;
                let mut aa = 0.0_f32;

                for pose in poses.iter().take(tap_count) {
                    let dx = (u - 0.5 - pose.tx) * aspect * pose.inv_scale;
                    let dy = (v - 0.5 - pose.ty) * pose.inv_scale;
                    let rx = dx * pose.cos_r - dy * pose.sin_r;
                    let ry = dx * pose.sin_r + dy * pose.cos_r;
                    let su = 0.5 + rx * inv_aspect;
                    let sv = 0.5 + ry;

                    if (0.0..=1.0).contains(&su) && (0.0..=1.0).contains(&sv) {
                        let s = src.sample_bilinear(su, sv, false).sanitized();
                        let a = s.a * pose.alpha;
                        ar += s.r * a;
                        ag += s.g * a;
                        ab += s.b * a;
                        aa += a;
                    }
                }

                *o = Rgba32F::new(
                    ar * inv_taps,
                    ag * inv_taps,
                    ab * inv_taps,
                    safe_clamp_f32(aa * inv_taps, 0.0, 1.0),
                )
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
    fn kinetic_transform_is_identity_at_one_and_animates_pose_at_midpoint() {
        let effect = KineticTransformEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));
        p.insert("progress", ParamValue::Double(0.5));
        assert_eq!(effect.is_identity(&p, 0.0), None);

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.8, 0.3, 0.1, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        p.insert("start_offset", ParamValue::Point2D([0.0, -0.5]));
        p.insert("start_scale", ParamValue::Double(1.0));
        p.insert("start_rotation", ParamValue::Double(0.0));
        p.insert("fade_in", ParamValue::Bool(false));
        p.insert("motion_blur", ParamValue::Double(0.0));
        p.insert("progress", ParamValue::Double(0.0));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();

        // At progress=0 with start_offset y=-0.5, top edge shifted down into lower half.
        assert!(out.get_pixel(16, 4).unwrap().a > 0.9);
        assert_eq!(out.get_pixel(16, 30).unwrap(), Rgba32F::TRANSPARENT);
    }
}
