//! **Bulldog Polar Warp** — Polar coordinate mappings, spherical bulge/pinch, and radial swirl.
//!
//! Provides Rectangular-to-Polar (tiny planet), Polar-to-Rectangular unwrap, smooth
//! spherical magnifying/pinch lens distortion, and radial vortex swirl around a movable center.

use core::f32::consts::{PI, TAU};

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Glass Brokers Polar Warp effect.
pub const POLAR_WARP_ID: &str = "br.com.bulldog.complements.glass_brokers.polar_warp";

const WARP_MODES: [&str; 4] = [
    "Rect to Polar (Planet)",
    "Polar to Rect (Unwrap)",
    "Lens Bulge / Pinch",
    "Radial Swirl",
];

/// Multi-mode polar coordinate, spherical lens bulge/pinch, and radial swirl warp.
#[derive(Debug, Default)]
pub struct PolarWarpEffect;

#[inline]
fn mirror_unit(v: f32) -> f32 {
    let m = v.rem_euclid(2.0);
    if m <= 1.0 { m } else { 2.0 - m }
}

impl EffectPlugin for PolarWarpEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: POLAR_WARP_ID.to_owned(),
            label: "Bulldog Polar Warp".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description: "Rectangular-to-polar tiny-planet projection, polar unwrap, spherical lens bulge/pinch, and radial swirl distortion."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Warp Mode",
                    "Geometric projection or localized radial distortion mode",
                    2,
                    &WARP_MODES,
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Center",
                    "Normalized focal center of the polar mapping or distortion",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "amount",
                    "Warp Amount",
                    "Blend/strength of distortion (positive = bulge/CW swirl, negative = pinch/CCW)",
                    0.55,
                    -2.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "radius",
                    "Effect Radius",
                    "Normalized influence radius for Bulge/Pinch and Radial Swirl modes",
                    0.45,
                    0.05,
                    1.5,
                ),
                ParamDescriptor::double(
                    "angle_deg",
                    "Rotation Offset",
                    "Angular orientation offset in degrees for polar projections",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and warped output (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Warp Center")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                OverlayHandle::radius("radius", "Radius", Some("center"), [0.5, 0.5], 0.0, 0.5)
                    .with_color([1.0, 0.78, 0.22, 1.0]),
                OverlayHandle::angle(
                    "angle_deg",
                    "Rotation",
                    Some("center"),
                    [0.5, 0.5],
                    0.16,
                    0.0,
                )
                .with_color([0.45, 0.92, 1.0, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::Circle {
                center_handle: Some(0),
                center_fallback: [0.5, 0.5],
                radius_param: "radius".to_owned(),
                radius_scale: 0.5,
                color: [1.0, 0.78, 0.22, 0.75],
                dashed: true,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let mode = params.get_choice("mode", 2, WARP_MODES.len());
        let amount = params.get_double("amount", 0.55, -2.0, 2.0);
        if mix <= 1e-6 || (mode >= 2 && amount.abs() <= 1e-6) {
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
        let mode = params.get_choice("mode", 2, WARP_MODES.len());
        let [cx, cy] = params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let amount = params.get_double("amount", 0.55, -2.0, 2.0) as f32;
        let radius = params.get_double("radius", 0.45, 0.05, 1.5) as f32;
        let angle_rad = (params.get_double("angle_deg", 0.0, -180.0, 180.0) as f32).to_radians();
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if mix <= 1e-6 || (mode >= 2 && amount.abs() <= 1e-6) {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);
        let polar_mix = safe_clamp_f32(amount.abs(), 0.0, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                let u = (x as f32 + 0.5) * inv_w;

                let (su, sv) = match mode {
                    0 => {
                        // Rect to Polar (Tiny Planet): polar angle -> U, radius -> V.
                        let dx = (u - cx) * aspect;
                        let dy = v - cy;
                        let theta = (dy.atan2(dx) + angle_rad).rem_euclid(TAU);
                        let r = safe_div_f32(dx.hypot(dy), radius.max(0.05), 0.0);
                        let pu = theta / TAU;
                        let pv = mirror_unit(r);
                        (u + (pu - u) * polar_mix, v + (pv - v) * polar_mix)
                    }
                    1 => {
                        // Polar to Rect (Unwrap): U -> angle, V -> radius around center.
                        let theta = u * TAU - angle_rad;
                        let r = v * radius;
                        let pu = mirror_unit(cx + r * theta.cos() * inv_aspect);
                        let pv = mirror_unit(cy + r * theta.sin());
                        (u + (pu - u) * polar_mix, v + (pv - v) * polar_mix)
                    }
                    3 => {
                        // Radial Swirl: smooth quadratic falloff twist inside `radius`.
                        let dx = (u - cx) * aspect;
                        let dy = v - cy;
                        let dist = dx.hypot(dy);
                        if dist < radius && dist > 1e-6 {
                            let f = 1.0 - dist / radius;
                            let twist = amount * PI * f * f;
                            let (st, ct) = twist.sin_cos();
                            let rx = dx * ct - dy * st;
                            let ry = dx * st + dy * ct;
                            (mirror_unit(cx + rx * inv_aspect), mirror_unit(cy + ry))
                        } else {
                            (u, v)
                        }
                    }
                    _ => {
                        // Lens Bulge / Pinch: smooth radial magnification inside `radius`.
                        let dx = (u - cx) * aspect;
                        let dy = v - cy;
                        let dist = dx.hypot(dy);
                        if dist < radius && dist > 1e-6 {
                            let rn = dist / radius;
                            let power = if amount >= 0.0 {
                                1.0 + amount * 1.4
                            } else {
                                safe_div_f32(1.0, 1.0 - amount * 1.4, 1.0)
                            };
                            let warped_r = rn.powf(power) * radius;
                            let scale = warped_r / dist;
                            (
                                mirror_unit(cx + dx * scale * inv_aspect),
                                mirror_unit(cy + dy * scale),
                            )
                        } else {
                            (u, v)
                        }
                    }
                };

                let warped = src
                    .sample_bilinear(
                        safe_clamp_f32(su, 0.0, 1.0),
                        safe_clamp_f32(sv, 0.0, 1.0),
                        true,
                    )
                    .sanitized();
                *o = if mix >= 1.0 - 1e-6 {
                    warped
                } else {
                    clean.lerp(warped, mix)
                };
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI, Rgba32F,
    };

    use super::*;

    #[test]
    fn polar_warp_displaces_all_four_modes_and_respects_identity() {
        let effect = PolarWarpEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("amount", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        for y in 0..32u32 {
            for x in 0..32u32 {
                src.set_pixel(
                    x,
                    y,
                    Rgba32F::new(x as f32 / 31.0, y as f32 / 31.0, 0.5, 1.0),
                );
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

        for mode in 0..WARP_MODES.len() {
            let mut active = ParamSet::defaults_from(&effect.descriptor().params);
            active.insert("mode", ParamValue::Choice(mode));
            active.insert("amount", ParamValue::Double(0.75));
            effect
                .render(&inputs, &mut out, &active, &ctx, &mut pool)
                .unwrap();
            assert_ne!(out, src, "mode {mode} should visibly warp gradient");
            assert!(
                out.pixels()
                    .iter()
                    .all(|p| p.r.is_finite() && p.a.is_finite())
            );
        }
    }
}
