//! **Bulldog Speed Lines** — Procedural radial anime/action kinetic impact lines.
//!
//! Renders sharp tapered radial motion streaks radiating outward from a movable focal center
//! with deterministic frame-stepped pulsing, inner focus clear zone, and linear blend modes.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, hash_u64, render_rows_parallel, safe_clamp_f32,
    safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Universum Speed Lines action overlay effect.
pub const SPEED_LINES_ID: &str = "br.com.bulldog.complements.universum.speed_lines";

const BLEND_MODES: [&str; 2] = ["Normal Over", "Linear Add"];

/// Procedural radial anime/action kinetic speed lines overlay.
#[derive(Debug, Default)]
pub struct SpeedLinesEffect;

impl EffectPlugin for SpeedLinesEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SPEED_LINES_ID.to_owned(),
            label: "Bulldog Speed Lines".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Procedural radial action and comic impact speed streaks radiating around a movable focal center with deterministic stop-motion pulsing."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "center",
                    "Focal Center",
                    "Normalized 2D convergence point of the radial speed lines",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::int(
                    "density",
                    "Ray Density",
                    "Number of radial angular slots around the focal center",
                    96,
                    16,
                    240,
                ),
                ParamDescriptor::double(
                    "inner_radius",
                    "Inner Clear Zone",
                    "Central radius kept clear around the subject in frame-height units",
                    0.34,
                    0.05,
                    0.95,
                ),
                ParamDescriptor::double(
                    "thickness",
                    "Streak Width",
                    "Angular thickness of each tapered radial impact line",
                    0.35,
                    0.05,
                    0.85,
                ),
                ParamDescriptor::int(
                    "step_frames",
                    "Pulse Hold",
                    "Number of frames held before refreshing the radial line pattern",
                    2,
                    1,
                    12,
                ),
                ParamDescriptor::rgba(
                    "color",
                    "Line Color",
                    "Linear RGBA color of the kinetic speed streaks",
                    [1.0, 0.98, 0.94, 1.0],
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "Composite lines with Normal Over or additive linear glow",
                    0,
                    &BLEND_MODES,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic radial pattern seed",
                    37,
                    0,
                    10_000,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Master opacity of the speed lines overlay (0.0 = bypass)",
                    0.85,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Focal Center")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.18, 0.90, 1.0, 1.0]),
                OverlayHandle::radius(
                    "inner_radius",
                    "Clear Zone",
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
                radius_param: "inner_radius".to_owned(),
                radius_scale: 0.5,
                color: [1.0, 0.78, 0.22, 0.80],
                dashed: true,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 0.85, 0.0, 1.0);
        if opacity <= 1e-6 {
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
        let [cx, cy] = params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let density = params.get_int("density", 96, 16, 240) as f32;
        let inner_r = params.get_double("inner_radius", 0.34, 0.05, 0.95) as f32;
        let thickness = params.get_double("thickness", 0.35, 0.05, 0.85) as f32;
        let step_frames = params.get_int("step_frames", 2, 1, 12);
        let [cr, cg, cb, ca] = params.get_rgba("color", [1.0, 0.98, 0.94, 1.0]);
        let additive = params.get_choice("blend_mode", 0, BLEND_MODES.len()) == 1;
        let seed = params.get_int("seed", 37, 0, 10_000) as u64;
        let opacity = params.get_double("opacity", 0.85, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if opacity <= 1e-6 {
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
        let t_clean = sanitize_f64(ctx.frame_time, 0.0).clamp(-1e6, 1e6);
        let pulse_bucket = (t_clean / f64::from(step_frames)).floor() as i64 as u64;
        let pulse_key = seed ^ pulse_bucket.wrapping_mul(0x9E37_79B9_7F4A_7C15);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let dy = v - cy;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                let u = (x as f32 + 0.5) * inv_w;
                let dx = (u - cx) * aspect;
                let dist = dx.hypot(dy);

                let ang = dy.atan2(dx).rem_euclid(TAU);
                let slot_f = (ang / TAU) * density;
                let slot_idx = slot_f.floor() as u64;
                let local_ang = (slot_f.fract() - 0.5).abs() * 2.0; // 0 at ray center, 1 at edge

                let h = hash_u64(slot_idx.wrapping_mul(0xBF58_476D) ^ pulse_key);
                let active_prob = (h & 0xFF) as f32 / 255.0;
                if active_prob < 0.25 {
                    *o = clean;
                    continue;
                }

                // Each ray starts at a randomized inner radius so the central opening looks organic.
                let jitter_r = (((h >> 8) & 0xFF) as f32 / 255.0 - 0.5) * 0.26;
                let start_r = (inner_r + jitter_r).max(0.04);
                let radial_t = safe_clamp_f32((dist - start_r) / 0.35, 0.0, 1.0);
                if radial_t <= 1e-4 {
                    *o = clean;
                    continue;
                }

                // Tapered needle profile: razor thin near the center, thicker toward screen edges.
                let ray_w = thickness
                    * (0.15 + 0.85 * radial_t)
                    * (0.5 + 0.5 * (((h >> 16) & 0xFF) as f32 / 255.0));
                let ang_cov =
                    safe_clamp_f32((ray_w - local_ang) / (ray_w * 0.35).max(0.05), 0.0, 1.0);
                let line_a = safe_clamp_f32(ang_cov * radial_t * ca * opacity, 0.0, 1.0);

                if line_a <= 1e-5 {
                    *o = clean;
                } else if additive {
                    *o = Rgba32F::new(
                        clean.r.max(0.0) + cr.max(0.0) * line_a,
                        clean.g.max(0.0) + cg.max(0.0) * line_a,
                        clean.b.max(0.0) + cb.max(0.0) * line_a,
                        clean.a,
                    );
                } else {
                    *o = Rgba32F::new(cr.max(0.0), cg.max(0.0), cb.max(0.0), line_a).over(clean);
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

    use super::*;

    #[test]
    fn speed_lines_keeps_center_clear_draws_outer_streaks_and_respects_identity() {
        let effect = SpeedLinesEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(64, 64).unwrap();
        src.pixels_mut().fill(Rgba32F::BLACK);

        let ctx = RenderContext {
            frame_time: 4.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 64, 64),
            rod: RectD::new(0.0, 0.0, 64.0, 64.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();
        let active = ParamSet::defaults_from(&effect.descriptor().params);
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        // Center focal zone stays clear black; outer border receives bright speed streaks.
        assert!(out.get_pixel(32, 32).unwrap().r < 1e-5);
        assert!(out.pixels().iter().any(|px| px.r > 0.5));
    }
}
