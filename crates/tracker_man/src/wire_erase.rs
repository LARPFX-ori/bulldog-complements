//! **Bulldog Wire Erase** — Parametric wire, cable, and rig removal filter.
//!
//! Removes linear wires or rigs between two keyframable normalized endpoints by sampling
//! clean neighboring pixels perpendicularly across the wire, blending smoothly across the
//! strip with optional tangent smoothing and deterministic grain synthesis.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, frame_time_to_key, hash_2d_signed, render_rows_parallel,
    safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the TrackerMan Wire Erase effect.
pub const WIRE_ERASE_ID: &str = "br.com.bulldog.complements.tracker_man.wire_erase";

/// Parametric linear wire, cable, and rig removal filter.
#[derive(Debug, Default)]
pub struct WireEraseEffect;

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = safe_clamp_f32(safe_div_f32(x - edge0, edge1 - edge0, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn lerp_rgba(a: Rgba32F, b: Rgba32F, t: f32) -> Rgba32F {
    let f = safe_clamp_f32(t, 0.0, 1.0);
    Rgba32F::new(
        a.r + (b.r - a.r) * f,
        a.g + (b.g - a.g) * f,
        a.b + (b.b - a.b) * f,
        a.a + (b.a - a.a) * f,
    )
}

#[inline]
fn sample_tangent_tri(src: &LinearFrame, u: f32, v: f32, tx_uv: f32, ty_uv: f32) -> Rgba32F {
    let c = src.sample_bilinear(u, v, true).sanitized();
    let p = src.sample_bilinear(u + tx_uv, v + ty_uv, true).sanitized();
    let m = src.sample_bilinear(u - tx_uv, v - ty_uv, true).sanitized();
    Rgba32F::new(
        c.r * 0.5 + (p.r + m.r) * 0.25,
        c.g * 0.5 + (p.g + m.g) * 0.25,
        c.b * 0.5 + (p.b + m.b) * 0.25,
        c.a * 0.5 + (p.a + m.a) * 0.25,
    )
}

impl EffectPlugin for WireEraseEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: WIRE_ERASE_ID.to_owned(),
            label: "Bulldog Wire Erase".to_owned(),
            grouping: "Bulldog TrackerMan".to_owned(),
            description: "Removes wires, cables, and rigging lines between two keyframable endpoints via perpendicular directional interpolation and grain matching."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "start",
                    "Point A",
                    "Normalized starting endpoint of the wire segment",
                    [0.25, 0.25],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::point2d(
                    "end",
                    "Point B",
                    "Normalized ending endpoint of the wire segment",
                    [0.75, 0.75],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::double(
                    "thickness",
                    "Wire Thickness",
                    "Half-width of the erased wire strip normalized to shorter frame dimension",
                    0.012,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "feather",
                    "Edge Feather",
                    "Soft falloff around the erased wire mask",
                    0.008,
                    0.0,
                    0.08,
                ),
                ParamDescriptor::choice(
                    "fill_mode",
                    "Fill Method",
                    "How clean neighboring pixels are reconstructed across the wire",
                    0,
                    &[
                        "Two-Sided Interpolate",
                        "Left Side Clone",
                        "Right Side Clone",
                    ],
                ),
                ParamDescriptor::double(
                    "sample_gap",
                    "Clean Sample Gap",
                    "Extra perpendicular margin outside the wire before sampling clean background",
                    0.012,
                    0.002,
                    0.12,
                ),
                ParamDescriptor::double(
                    "grain_match",
                    "Grain Match",
                    "Subtle deterministic grain added to the repaired strip",
                    0.0,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::boolean(
                    "show_mask",
                    "Show Mask Overlay",
                    "Highlight the targeted wire strip in magenta for precise alignment",
                    false,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and wire-erased frame (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(
            OverlaySpec::segment(
                OverlayHandle::new("start", "Point A")
                    .with_color([1.0, 0.25, 0.78, 1.0])
                    .with_shape(HandleShape::Crosshair),
                OverlayHandle::new("end", "Point B")
                    .with_color([1.0, 0.25, 0.78, 1.0])
                    .with_shape(HandleShape::Crosshair),
                [1.0, 0.25, 0.78, 0.95],
                false,
            )
            .with_group_move("Move Wire"),
        )
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let thickness = params.get_double("thickness", 0.012, 0.0, 0.15);
        let show_mask = params.get_bool("show_mask", false);
        if !show_mask && (mix <= 1e-6 || thickness <= 1e-6) {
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

        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        let thickness = params.get_double("thickness", 0.012, 0.0, 0.15) as f32;
        let show_mask = params.get_bool("show_mask", false);
        if !show_mask && (mix <= 1e-6 || thickness <= 1e-6) {
            return output.copy_from(src);
        }

        let start = params.get_point2d("start", [0.25, 0.25], [-0.5, -0.5], [1.5, 1.5]);
        let end = params.get_point2d("end", [0.75, 0.75], [-0.5, -0.5], [1.5, 1.5]);
        let feather = params.get_double("feather", 0.008, 0.0, 0.08) as f32;
        let fill_mode = params.get_choice("fill_mode", 0, 3);
        let sample_gap = params.get_double("sample_gap", 0.012, 0.002, 0.12) as f32;
        let grain_match = params.get_double("grain_match", 0.0, 0.0, 0.15) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let wf = width as f32;
        let hf = height as f32;
        let ref_dim = wf.min(hf).max(1.0);
        let inv_ref = safe_div_f32(1.0, ref_dim, 0.0);
        let inv_w = safe_div_f32(1.0, wf, 0.0);
        let inv_h = safe_div_f32(1.0, hf, 0.0);

        // Work in isotropic aspect-corrected space (units of `min(w, h)`).
        let ax = start[0] * wf * inv_ref;
        let ay = start[1] * hf * inv_ref;
        let bx = end[0] * wf * inv_ref;
        let by = end[1] * hf * inv_ref;

        let abx = bx - ax;
        let aby = by - ay;
        let seg_len = abx.hypot(aby);
        if seg_len <= 1e-6 {
            return output.copy_from(src);
        }

        let tx = abx / seg_len;
        let ty = aby / seg_len;
        // Unit perpendicular normal to the wire in isotropic coordinates.
        let nx = -ty;
        let ny = tx;

        let outer_r = thickness + feather.max(inv_ref * 0.75);
        let sample_offset = thickness + sample_gap;
        let nx_uv = nx * ref_dim * inv_w;
        let ny_uv = ny * ref_dim * inv_h;
        let tx_uv = tx * ref_dim * inv_w * (thickness * 0.65).max(inv_ref);
        let ty_uv = ty * ref_dim * inv_h * (thickness * 0.65).max(inv_ref);

        let frame_key = frame_time_to_key(ctx.frame_time);
        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_ref;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let base = sp.sanitized();
                let px = (x as f32 + 0.5) * inv_ref;

                let apx = px - ax;
                let apy = py - ay;
                let proj = apx * tx + apy * ty;
                let clamped_proj = safe_clamp_f32(proj, 0.0, seg_len);
                let cx = ax + tx * clamped_proj;
                let cy = ay + ty * clamped_proj;
                let dist = (px - cx).hypot(py - cy);

                if dist >= outer_r {
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                    continue;
                }

                let mask = 1.0 - smoothstep(thickness, outer_r, dist);
                if show_mask {
                    let preview = Rgba32F::new(1.0, 0.12, 0.78, 1.0);
                    let blended = lerp_rgba(base, preview, mask * 0.65);
                    *dst = if blended.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        blended
                    };
                    continue;
                }

                let eff_w = mask * mix;
                if eff_w <= 1e-6 {
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                    continue;
                }

                // Signed perpendicular distance from wire centerline.
                let signed_perp = apx * nx + apy * ny;
                let u = (x as f32 + 0.5) * inv_w;
                let v = (y as f32 + 0.5) * inv_h;

                // Clean sampling points on left (+N) and right (-N) sides outside the wire.
                let left_dist = (sample_offset - signed_perp).max(sample_gap);
                let right_dist = (sample_offset + signed_perp).max(sample_gap);
                let lu = u + nx_uv * left_dist;
                let lv = v + ny_uv * left_dist;
                let ru = u - nx_uv * right_dist;
                let rv = v - ny_uv * right_dist;

                let mut healed = match fill_mode {
                    1 => sample_tangent_tri(src, lu, lv, tx_uv, ty_uv),
                    2 => sample_tangent_tri(src, ru, rv, tx_uv, ty_uv),
                    _ => {
                        let left_px = sample_tangent_tri(src, lu, lv, tx_uv, ty_uv);
                        let right_px = sample_tangent_tri(src, ru, rv, tx_uv, ty_uv);
                        // Smooth cross-wire weight: 1.0 on +N edge -> 0.0 on -N edge.
                        let side_t = safe_clamp_f32(
                            0.5 + safe_div_f32(signed_perp, outer_r * 2.0, 0.0),
                            0.0,
                            1.0,
                        );
                        lerp_rgba(right_px, left_px, side_t)
                    }
                };

                if grain_match > 1e-6 {
                    let g =
                        hash_2d_signed(x as i32, y as i32, frame_key, 0x5749_5245) * grain_match;
                    healed.r = (healed.r + g).max(0.0);
                    healed.g = (healed.g + g).max(0.0);
                    healed.b = (healed.b + g).max(0.0);
                }

                let res = lerp_rgba(base, healed, eff_w);
                *dst = if res.a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    res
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

    fn mk_ctx(w: u32, h: u32) -> RenderContext<'static> {
        RenderContext {
            frame_time: 12.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        }
    }

    #[test]
    fn wire_erase_removes_dark_wire_over_bright_sky_and_respects_identity() {
        let effect = WireEraseEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (64u32, 64u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        // Smooth bright sky background with a dark horizontal wire across y = 32.
        for y in 0..h {
            for x in 0..w {
                let sky = Rgba32F::new(0.45, 0.65, 0.92, 1.0);
                let px = if y == 31 || y == 32 {
                    Rgba32F::new(0.02, 0.02, 0.02, 1.0)
                } else {
                    sky
                };
                src.set_pixel(x, y, px);
            }
        }

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("start", ParamValue::Point2D([0.1, 0.5]));
        params.insert("end", ParamValue::Point2D([0.9, 0.5]));
        params.insert("thickness", ParamValue::Double(0.04));
        params.insert("feather", ParamValue::Double(0.015));
        params.insert("sample_gap", ParamValue::Double(0.04));

        let mut out = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&src),
                    ..Default::default()
                },
                &mut out,
                &params,
                &mk_ctx(w, h),
                &mut pool,
            )
            .unwrap();

        let healed = out.get_pixel(32, 32).unwrap();
        let untouched = out.get_pixel(32, 8).unwrap();
        assert!(
            healed.b > 0.85 && (healed.b - untouched.b).abs() < 0.05,
            "wire at center should be replaced by surrounding sky: healed={healed:?} sky={untouched:?}"
        );
    }
}
