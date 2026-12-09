//! **Bulldog Film Gate** — Organic 8mm/16mm/35mm camera gate framing, sprockets, and edge glow.
//!
//! Frames footage inside an authentic rounded celluloid aperture gate with organic edge
//! micro-imperfection, deterministic projector gate weave, optional perforated sprocket holes,
//! and warm inner-rim film halation bleed.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d_signed,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Dulcia Nitentia Film Gate framing effect.
pub const FILM_GATE_ID: &str = "br.com.bulldog.complements.dulcia_nitentia.film_gate";

const GAUGE_PRESETS: [&str; 4] = [
    "Super 8mm (Left Sprocket)",
    "Super 16mm (Dual Edge)",
    "35mm Academy (4-Perf)",
    "Anamorphic Rounded Gate",
];

/// Procedural celluloid aperture gate mask with rounded corners, sprockets, and edge halation.
#[derive(Debug, Default)]
pub struct FilmGateEffect;

#[inline]
fn rounded_box_sdf(px: f32, py: f32, half_w: f32, half_h: f32, radius: f32) -> f32 {
    let r = safe_clamp_f32(radius, 0.0, half_w.min(half_h));
    let qx = px.abs() - (half_w - r);
    let qy = py.abs() - (half_h - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    ox.hypot(oy) + qx.max(qy).min(0.0) - r
}

#[inline]
fn smooth_step(e0: f32, e1: f32, x: f32) -> f32 {
    let span = e1 - e0;
    if span.abs() <= 1e-6 {
        return if x >= e1 { 1.0 } else { 0.0 };
    }
    let t = safe_clamp_f32((x - e0) / span, 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl EffectPlugin for FilmGateEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FILM_GATE_ID.to_owned(),
            label: "Bulldog Film Gate".to_owned(),
            grouping: "Bulldog Dulcia Nitentia".to_owned(),
            description: "Authentic Super 8mm, 16mm, 35mm, and anamorphic celluloid aperture gate framing with rounded corners, sprocket perforations, gate weave, and warm rim halation."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "gauge",
                    "Film Gauge",
                    "Aperture aspect, corner curvature, and sprocket layout preset",
                    0,
                    &GAUGE_PRESETS,
                ),
                ParamDescriptor::double(
                    "border_scale",
                    "Border Margin",
                    "Width of the outer black film-border frame",
                    0.075,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::double(
                    "corner_roundness",
                    "Corner Roundness",
                    "Aperture gate corner radius normalized to frame height",
                    0.055,
                    0.0,
                    0.22,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Gate Softness",
                    "Optical edge softness of the camera gate mask",
                    0.008,
                    0.001,
                    0.04,
                ),
                ParamDescriptor::boolean(
                    "show_sprockets",
                    "Sprocket Holes",
                    "Render illuminated film perforation sprocket holes along the border",
                    true,
                ),
                ParamDescriptor::double(
                    "gate_weave",
                    "Gate Weave",
                    "Subtle deterministic projector aperture micro-vibration across frames",
                    0.22,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "edge_halation",
                    "Edge Halation",
                    "Warm amber emulsion light bleed hugging the inner gate perimeter",
                    0.28,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Master opacity of the film gate framing (0.0 = bypass)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0);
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
        let gauge = params.get_choice("gauge", 0, GAUGE_PRESETS.len());
        let border_scale = params.get_double("border_scale", 0.075, 0.0, 0.25) as f32;
        let corner_r = params.get_double("corner_roundness", 0.055, 0.0, 0.22) as f32;
        let softness = params.get_double("softness", 0.008, 0.001, 0.04) as f32;
        let show_sprockets = params.get_bool("show_sprockets", true);
        let gate_weave = params.get_double("gate_weave", 0.22, 0.0, 1.0) as f32;
        let edge_halation = params.get_double("edge_halation", 0.28, 0.0, 1.0) as f32;
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;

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

        let t = sanitize_f64(ctx.frame_time, 0.0).clamp(-1e6, 1e6) as f32;
        let weave_x = ((t * 1.13).sin() * 0.65 + (t * 2.71).cos() * 0.35) * 0.0045 * gate_weave;
        let weave_y =
            ((t * 0.87 + 1.2).cos() * 0.65 + (t * 2.19).sin() * 0.35) * 0.005 * gate_weave;
        let sprocket_scroll = (t * 0.14).rem_euclid(1.0);

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);

        // Configure aperture box center & half-extents in isotropic frame-height units.
        let (center_x, half_w, half_h) = match gauge {
            0 => {
                // Super 8mm: wider left border to accommodate the single large sprocket hole.
                let pad_x = (border_scale * 1.35 * aspect).min(aspect * 0.38);
                let pad_y = (border_scale * 0.85).min(0.38);
                (
                    pad_x * 0.22,
                    (0.5 * aspect - pad_x).max(0.1),
                    (0.5 - pad_y).max(0.1),
                )
            }
            1 => {
                // Super 16mm: balanced margins with side sprockets.
                let pad_x = (border_scale * 1.25 * aspect).min(aspect * 0.38);
                let pad_y = (border_scale * 0.75).min(0.38);
                (0.0, (0.5 * aspect - pad_x).max(0.1), (0.5 - pad_y).max(0.1))
            }
            2 => {
                // 35mm 4-perf Academy: slightly tighter vertical window + 4 perforations per side.
                let pad_x = (border_scale * 1.15 * aspect).min(aspect * 0.38);
                let pad_y = (border_scale * 1.05).min(0.38);
                (0.0, (0.5 * aspect - pad_x).max(0.1), (0.5 - pad_y).max(0.1))
            }
            _ => {
                // Anamorphic rounded cinema gate (wide letterbox + organic corners).
                let pad_x = (border_scale * 0.55 * aspect).min(aspect * 0.35);
                let pad_y = (border_scale * 1.55).min(0.38);
                (0.0, (0.5 * aspect - pad_x).max(0.1), (0.5 - pad_y).max(0.1))
            }
        };

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                let u = (x as f32 + 0.5) * inv_w;

                let px = (u - 0.5) * aspect - center_x + weave_x;
                let py = (v - 0.5) + weave_y;

                // Tiny organic edge irregularity simulating physical metal aperture hair/roughness.
                let edge_rough =
                    hash_2d_signed((px * 220.0) as i32, (py * 220.0) as i32, 31, 7) * 0.0014;
                let sdf = rounded_box_sdf(px, py, half_w, half_h, corner_r) + edge_rough;

                // Gate transmittance: 1 inside aperture, 0 in black film border.
                let inside = 1.0 - smooth_step(-softness, softness, sdf);

                // Optional illuminated perforation sprocket holes in the outer border margin.
                let mut sprocket_glow = 0.0_f32;
                if show_sprockets && gauge != 3 && border_scale > 0.025 {
                    let perfs_per_frame = match gauge {
                        0 => 1.0_f32,
                        1 => 2.0_f32,
                        _ => 4.0_f32,
                    };
                    let cell_v = ((v + sprocket_scroll) * perfs_per_frame).fract() - 0.5;
                    let perf_hh = safe_div_f32(0.18, perfs_per_frame, 0.06).min(0.11);
                    let perf_hw = (border_scale * aspect * 0.34).clamp(0.014, 0.055);
                    let perf_r = perf_hw.min(perf_hh) * 0.32;

                    let left_cx = -0.5 * aspect + border_scale * aspect * 0.52;
                    let d_left = rounded_box_sdf(
                        px - left_cx,
                        cell_v / perfs_per_frame,
                        perf_hw,
                        perf_hh,
                        perf_r,
                    );
                    let left_hit = 1.0 - smooth_step(-0.004, 0.004, d_left);

                    let right_hit = if gauge >= 1 {
                        let right_cx = 0.5 * aspect - border_scale * aspect * 0.52;
                        let d_right = rounded_box_sdf(
                            px - right_cx,
                            cell_v / perfs_per_frame,
                            perf_hw,
                            perf_hh,
                            perf_r,
                        );
                        1.0 - smooth_step(-0.004, 0.004, d_right)
                    } else {
                        0.0
                    };
                    sprocket_glow = left_hit.max(right_hit) * (1.0 - inside);
                }

                // Sample slightly woven source inside aperture.
                let base = if gate_weave > 1e-5 {
                    src.sample_bilinear(
                        safe_clamp_f32(u + weave_x * safe_div_f32(1.0, aspect, 1.0), 0.0, 1.0),
                        safe_clamp_f32(v + weave_y, 0.0, 1.0),
                        true,
                    )
                    .sanitized()
                } else {
                    clean
                };

                // Warm amber emulsion halation hugging the inside edge of the aperture gate.
                let inner_rim = if sdf < 0.0 && edge_halation > 1e-5 {
                    let dist_in = -sdf;
                    let band = (softness * 4.5).max(0.025);
                    let f = safe_clamp_f32(1.0 - dist_in / band, 0.0, 1.0);
                    f * f * edge_halation * 0.55
                } else {
                    0.0
                };

                let mut r = base.r.max(0.0) * inside + inner_rim * 1.0 + sprocket_glow * 0.82;
                let mut g = base.g.max(0.0) * inside + inner_rim * 0.38 + sprocket_glow * 0.78;
                let mut b = base.b.max(0.0) * inside + inner_rim * 0.12 + sprocket_glow * 0.70;

                // Keep outer border deep matte black (0.005) rather than digital void.
                let border_floor = 0.004 * (1.0 - inside) * (1.0 - sprocket_glow);
                r += border_floor;
                g += border_floor;
                b += border_floor;

                let gated = Rgba32F::new(r, g, b, clean.a);
                *o = if opacity >= 1.0 - 1e-6 {
                    gated
                } else {
                    clean.lerp(gated, opacity)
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
    fn film_gate_masks_corners_preserves_center_and_respects_identity() {
        let effect = FilmGateEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 32).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.8, 0.8, 0.8, 1.0));

        let ctx = RenderContext {
            frame_time: 5.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 32),
            rod: RectD::new(0.0, 0.0, 48.0, 32.0),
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

        // Center stays bright; extreme corner is masked by black film gate.
        assert!(out.get_pixel(24, 16).unwrap().r > 0.7);
        assert!(out.get_pixel(0, 0).unwrap().r < 0.05);
    }
}
