//! **Bulldog Poly Matte** — Keyframable 3-to-8-vertex polygonal garbage matte.
//!
//! Computes exact signed distance to an arbitrary simple polygon (convex or concave)
//! defined by up to 8 keyframable normalized `Point2D` vertices, supporting boundary
//! expansion/choke, smooth feathering, inversion, and matte preview overlays.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the TrackerMan Poly Matte effect.
pub const POLY_MATTE_ID: &str = "br.com.bulldog.complements.tracker_man.poly_matte";

/// Maximum number of vertices supported by the polygonal garbage matte.
const MAX_VERTICES: usize = 8;

/// Default vertices arranged cleanly in normalized frame coordinates.
const DEFAULT_VERTICES: [[f64; 2]; MAX_VERTICES] = [
    [0.20, 0.20],
    [0.80, 0.20],
    [0.80, 0.80],
    [0.20, 0.80],
    [0.12, 0.60],
    [0.12, 0.40],
    [0.30, 0.14],
    [0.70, 0.14],
];

const VERTEX_NAMES: [&str; MAX_VERTICES] = ["v1", "v2", "v3", "v4", "v5", "v6", "v7", "v8"];
const VERTEX_LABELS: [&str; MAX_VERTICES] = [
    "Vertex 1", "Vertex 2", "Vertex 3", "Vertex 4", "Vertex 5", "Vertex 6", "Vertex 7", "Vertex 8",
];

/// Keyframable 3-to-8-point polygonal garbage matte.
#[derive(Debug, Default)]
pub struct PolyMatteEffect;

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = safe_clamp_f32(safe_div_f32(x - edge0, edge1 - edge0, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Returns signed Euclidean distance to polygon `verts[..count]` (`< 0` inside, `> 0` outside).
#[inline]
fn signed_polygon_distance(
    px: f32,
    py: f32,
    verts: &[[f32; 2]; MAX_VERTICES],
    count: usize,
) -> f32 {
    let mut min_dist2 = f32::INFINITY;
    let mut inside = false;
    let mut j = count - 1;

    for i in 0..count {
        let Some(&vi) = verts.get(i) else {
            break;
        };
        let Some(&vj) = verts.get(j) else {
            break;
        };

        // Exact point-to-segment distance squared.
        let ex = vj[0] - vi[0];
        let ey = vj[1] - vi[1];
        let wx = px - vi[0];
        let wy = py - vi[1];
        let len2 = ex * ex + ey * ey;
        let t = if len2 > 1e-10 {
            safe_clamp_f32((wx * ex + wy * ey) / len2, 0.0, 1.0)
        } else {
            0.0
        };
        let dx = wx - ex * t;
        let dy = wy - ey * t;
        let d2 = dx * dx + dy * dy;
        if d2 < min_dist2 {
            min_dist2 = d2;
        }

        // Standard even-odd ray casting handles arbitrary convex or concave simple polygons.
        let cond_y = (vi[1] > py) != (vj[1] > py);
        if cond_y {
            let denom = vj[1] - vi[1];
            if denom.abs() > 1e-10 {
                let x_intersect = vi[0] + (py - vi[1]) * (vj[0] - vi[0]) / denom;
                if px < x_intersect {
                    inside = !inside;
                }
            }
        }
        j = i;
    }

    let dist = min_dist2.max(0.0).sqrt();
    if inside { -dist } else { dist }
}

impl EffectPlugin for PolyMatteEffect {
    fn descriptor(&self) -> EffectDescriptor {
        let mut params = Vec::with_capacity(14);
        params.push(ParamDescriptor::int(
            "vertex_count",
            "Vertex Count",
            "Number of active polygon vertices (3 to 8)",
            4,
            3,
            MAX_VERTICES as i32,
        ));
        for ((&name, &label), &default_pos) in VERTEX_NAMES
            .iter()
            .zip(VERTEX_LABELS.iter())
            .zip(DEFAULT_VERTICES.iter())
        {
            params.push(ParamDescriptor::point2d(
                name,
                label,
                "Normalized polygon control vertex position",
                default_pos,
                [-0.5, -0.5],
                [1.5, 1.5],
            ));
        }
        params.push(ParamDescriptor::double(
            "expand",
            "Expand / Choke",
            "Dilate (> 0) or erode (< 0) the polygon boundary",
            0.0,
            -0.25,
            0.25,
        ));
        params.push(ParamDescriptor::double(
            "feather",
            "Feather",
            "Smooth edge softness normalized to shorter frame dimension",
            0.02,
            0.0,
            0.25,
        ));
        params.push(ParamDescriptor::boolean(
            "invert",
            "Invert Matte",
            "Invert selection to cut out the interior as a garbage matte",
            false,
        ));
        params.push(ParamDescriptor::choice(
            "output_mode",
            "Output Mode",
            "Apply matte to source alpha, export matte only, or preview overlay",
            0,
            &["Apply to Alpha", "Matte Only", "Overlay Preview"],
        ));
        params.push(ParamDescriptor::double(
            "mix",
            "Mix",
            "Blend between original frame (0.0) and matted output (1.0)",
            1.0,
            0.0,
            1.0,
        ));

        EffectDescriptor {
            identifier: POLY_MATTE_ID.to_owned(),
            label: "Bulldog Poly Matte".to_owned(),
            grouping: "Bulldog TrackerMan".to_owned(),
            description: "Keyframable 3-to-8-vertex polygonal garbage matte with exact signed distance, boundary expand/choke, smooth feathering, and invert."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params,
        }
    }

    fn overlay_spec(&self, params: &ParamSet) -> Option<OverlaySpec> {
        let count = params.get_int("vertex_count", 4, 3, MAX_VERTICES as i32) as usize;
        let handles = VERTEX_NAMES
            .iter()
            .zip(VERTEX_LABELS.iter())
            .take(count)
            .map(|(&name, &label)| {
                OverlayHandle::new(name, label)
                    .with_color([0.12, 0.92, 1.0, 1.0])
                    .with_shape(HandleShape::Square)
            })
            .collect();
        Some(OverlaySpec::polygon(handles, [0.12, 0.92, 1.0, 0.95]).with_group_move("Move Polygon"))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let output_mode = params.get_choice("output_mode", 0, 3);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if output_mode == 0 && mix <= 1e-6 {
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

        let output_mode = params.get_choice("output_mode", 0, 3);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;
        if output_mode == 0 && mix <= 1e-6 {
            return output.copy_from(src);
        }

        let count = params.get_int("vertex_count", 4, 3, MAX_VERTICES as i32) as usize;
        let expand = params.get_double("expand", 0.0, -0.25, 0.25) as f32;
        let feather = params.get_double("feather", 0.02, 0.0, 0.25) as f32;
        let invert = params.get_bool("invert", false);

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

        // Convert vertices to isotropic aspect-corrected space for uniform feather width.
        let mut verts = [[0.0_f32; 2]; MAX_VERTICES];
        for ((slot, &name), &default_pos) in verts
            .iter_mut()
            .zip(VERTEX_NAMES.iter())
            .zip(DEFAULT_VERTICES.iter())
            .take(count)
        {
            let v = params.get_point2d(name, default_pos, [-0.5, -0.5], [1.5, 1.5]);
            *slot = [v[0] * wf * inv_ref, v[1] * hf * inv_ref];
        }

        let half_f = (feather * 0.5).max(inv_ref * 0.6);
        let outline_w = (inv_ref * 1.6).max(0.0025);
        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_ref;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let px = (x as f32 + 0.5) * inv_ref;
                let base = sp.sanitized();

                let sd = signed_polygon_distance(px, py, &verts, count) - expand;
                let mut matte = 1.0 - smoothstep(-half_f, half_f, sd);
                if invert {
                    matte = 1.0 - matte;
                }

                *dst = match output_mode {
                    1 => Rgba32F::new(matte, matte, matte, 1.0),
                    2 => {
                        let dim = 0.28 + 0.72 * matte;
                        let edge = 1.0 - smoothstep(0.0, outline_w, sd.abs());
                        let r = base.r * dim * (1.0 - edge) + 0.1 * edge;
                        let g = base.g * dim * (1.0 - edge) + 0.92 * edge;
                        let b = base.b * dim * (1.0 - edge) + 1.0 * edge;
                        let a = base.a.max(edge);
                        if a <= 1e-6 {
                            Rgba32F::TRANSPARENT
                        } else {
                            Rgba32F::new(r, g, b, a)
                        }
                    }
                    _ => {
                        let out_a = safe_clamp_f32(base.a * (1.0 - mix + matte * mix), 0.0, 1.0);
                        if out_a <= 1e-6 {
                            Rgba32F::TRANSPARENT
                        } else {
                            Rgba32F::new(base.r, base.g, base.b, out_a)
                        }
                    }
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
            frame_time: 0.0,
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
    fn poly_matte_masks_concave_polygon_supports_invert_and_respects_identity() {
        let effect = PolyMatteEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (64u32, 64u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.8, 0.5, 0.3, 1.0));

        // Concave L-shaped 6-vertex polygon: excludes top-right quadrant (x > 0.5, y > 0.5).
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("vertex_count", ParamValue::Int(6));
        params.insert("v1", ParamValue::Point2D([0.1, 0.1]));
        params.insert("v2", ParamValue::Point2D([0.9, 0.1]));
        params.insert("v3", ParamValue::Point2D([0.9, 0.5]));
        params.insert("v4", ParamValue::Point2D([0.5, 0.5]));
        params.insert("v5", ParamValue::Point2D([0.5, 0.9]));
        params.insert("v6", ParamValue::Point2D([0.1, 0.9]));
        params.insert("feather", ParamValue::Double(0.01));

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

        // Bottom-left inside L is opaque; top-right notch & outer corner are transparent.
        assert!((out.get_pixel(16, 16).unwrap().a - 1.0).abs() < 1e-4);
        assert_eq!(out.get_pixel(48, 48).unwrap(), Rgba32F::TRANSPARENT);
        assert_eq!(out.get_pixel(2, 2).unwrap(), Rgba32F::TRANSPARENT);

        // Invert turns the interior transparent and keeps the outer corner opaque.
        params.insert("invert", ParamValue::Bool(true));
        let mut inv = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&src),
                    ..Default::default()
                },
                &mut inv,
                &params,
                &mk_ctx(w, h),
                &mut pool,
            )
            .unwrap();
        assert_eq!(inv.get_pixel(16, 16).unwrap(), Rgba32F::TRANSPARENT);
        assert!((inv.get_pixel(48, 48).unwrap().a - 1.0).abs() < 1e-4);
    }
}
