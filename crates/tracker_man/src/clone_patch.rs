//! **Bulldog Clone Patch** — Parametric region clone and spot-healing filter.
//!
//! Copies a clean donor region (`source_center`) onto a target patch (`target_center`)
//! with elliptical or rounded-box soft feathering, donor rotation/scale, and automatic
//! perimeter exposure/color matching in linear light.

use core::f32::consts::{PI, TAU};

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the TrackerMan Clone Patch effect.
pub const CLONE_PATCH_ID: &str = "br.com.bulldog.complements.tracker_man.clone_patch";

/// Number of perimeter probes used to match exposure between target and donor rings.
const PERIMETER_SAMPLES: usize = 16;

/// Parametric clone stamp and spot-healing patch filter.
#[derive(Debug, Default)]
pub struct ClonePatchEffect;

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

/// Evaluates normalized patch distance `d` (`<= 1.0` inside patch, `> 1.0` outside).
#[inline]
fn patch_norm_dist(nx: f32, ny: f32, shape: usize) -> f32 {
    if shape == 1 {
        // Rounded box with 0.35 corner rounding in normalized `[-1, 1]^2` space.
        let r = 0.35_f32;
        let qx = (nx.abs() - (1.0 - r)).max(0.0);
        let qy = (ny.abs() - (1.0 - r)).max(0.0);
        let outside = qx.hypot(qy);
        let inside = (nx.abs() - (1.0 - r)).max(ny.abs() - (1.0 - r)).min(0.0);
        (outside + inside) / r.max(1e-4) * r + (1.0 - r)
    } else {
        nx.hypot(ny)
    }
}

/// Estimates bounded per-channel linear gain `(gr, gg, gb)` matching donor perimeter to target perimeter.
fn estimate_perimeter_gain(
    src: &LinearFrame,
    target_c: [f32; 2],
    source_c: [f32; 2],
    size_uv: [f32; 2],
    cos_r: f32,
    sin_r: f32,
) -> [f32; 3] {
    let mut t_sum = [0.0_f64; 3];
    let mut s_sum = [0.0_f64; 3];
    let mut count = 0u32;

    for i in 0..PERIMETER_SAMPLES {
        let ang = (i as f32) * TAU / (PERIMETER_SAMPLES as f32);
        let ux = ang.cos() * 1.12;
        let uy = ang.sin() * 1.12;
        let dx = (ux * cos_r - uy * sin_r) * size_uv[0];
        let dy = (ux * sin_r + uy * cos_r) * size_uv[1];

        let tp = src
            .sample_bilinear(target_c[0] + dx, target_c[1] + dy, true)
            .sanitized();
        let sp = src
            .sample_bilinear(source_c[0] + dx, source_c[1] + dy, true)
            .sanitized();
        if tp.a > 0.1 && sp.a > 0.1 {
            t_sum[0] += f64::from(tp.r.max(0.0));
            t_sum[1] += f64::from(tp.g.max(0.0));
            t_sum[2] += f64::from(tp.b.max(0.0));
            s_sum[0] += f64::from(sp.r.max(0.0));
            s_sum[1] += f64::from(sp.g.max(0.0));
            s_sum[2] += f64::from(sp.b.max(0.0));
            count = count.saturating_add(1);
        }
    }

    if count == 0 {
        return [1.0, 1.0, 1.0];
    }

    let mut gain = [1.0_f32; 3];
    for ((g_slot, &ts), &ss) in gain.iter_mut().zip(t_sum.iter()).zip(s_sum.iter()) {
        let t_avg = ts / f64::from(count);
        let s_avg = ss / f64::from(count);
        if s_avg > 1e-4 {
            *g_slot = safe_clamp_f32((t_avg / s_avg) as f32, 0.35, 2.8);
        }
    }
    gain
}

impl EffectPlugin for ClonePatchEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CLONE_PATCH_ID.to_owned(),
            label: "Bulldog Clone Patch".to_owned(),
            grouping: "Bulldog TrackerMan".to_owned(),
            description: "Parametric spot-healing and region clone patch with soft feathering, donor rotation/scale, and automatic perimeter exposure matching."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "target_center",
                    "Target Position",
                    "Normalized center of the destination patch to heal",
                    [0.5, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::point2d(
                    "source_center",
                    "Donor Position",
                    "Normalized center of the clean source region to clone from",
                    [0.35, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::point2d(
                    "size",
                    "Patch Radius (W, H)",
                    "Normalized half-width and half-height of the patch",
                    [0.08, 0.08],
                    [0.0, 0.0],
                    [0.6, 0.6],
                ),
                ParamDescriptor::choice(
                    "shape",
                    "Patch Shape",
                    "Contour geometry of the healing patch",
                    0,
                    &["Ellipse", "Rounded Box"],
                ),
                ParamDescriptor::double(
                    "feather",
                    "Edge Feather",
                    "Relative softness from patch interior to border",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "rotation_deg",
                    "Donor Rotation",
                    "Rotation applied to the donor region in degrees",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "source_scale",
                    "Donor Scale",
                    "Zoom factor applied to the sampled donor region",
                    1.0,
                    0.25,
                    4.0,
                ),
                ParamDescriptor::double(
                    "match_exposure",
                    "Match Exposure",
                    "Automatic lighting/color matching between donor and target perimeters",
                    0.6,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::boolean(
                    "show_guides",
                    "Show Guides",
                    "Display target (cyan) and donor (amber) alignment rings",
                    false,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and healed output (1.0)",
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
                OverlayHandle::new("target_center", "Target")
                    .with_color([0.12, 0.92, 1.0, 1.0])
                    .with_shape(HandleShape::Circle),
                OverlayHandle::new("source_center", "Donor")
                    .with_color([1.0, 0.68, 0.12, 1.0])
                    .with_shape(HandleShape::Diamond),
                [1.0, 0.85, 0.35, 0.85],
                true,
            )
            .with_handle(OverlayHandle::box_corner(
                "size",
                "Patch Size",
                "target_center",
                true,
                [1.0, 1.0],
            ))
            .with_guide(OverlayGuide::Box {
                center_handle: 0,
                size_param: "size".to_owned(),
                size_scale: [1.0, 1.0],
                ellipse: true,
                color: [0.12, 0.92, 1.0, 0.85],
                dashed: false,
            })
            .with_guide(OverlayGuide::Box {
                center_handle: 1,
                size_param: "size".to_owned(),
                size_scale: [1.0, 1.0],
                ellipse: true,
                color: [1.0, 0.68, 0.12, 0.70],
                dashed: true,
            }),
        )
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let size = params.get_point2d("size", [0.08, 0.08], [0.0, 0.0], [0.6, 0.6]);
        let show_guides = params.get_bool("show_guides", false);
        if !show_guides && (mix <= 1e-6 || size[0] <= 1e-6 || size[1] <= 1e-6) {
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
        let size = params.get_point2d("size", [0.08, 0.08], [0.0, 0.0], [0.6, 0.6]);
        let show_guides = params.get_bool("show_guides", false);
        if !show_guides && (mix <= 1e-6 || size[0] <= 1e-6 || size[1] <= 1e-6) {
            return output.copy_from(src);
        }

        let target_c = params.get_point2d("target_center", [0.5, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let source_c = params.get_point2d("source_center", [0.35, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let shape = params.get_choice("shape", 0, 2);
        let feather = params.get_double("feather", 0.35, 0.0, 1.0) as f32;
        let rot_rad = (params.get_double("rotation_deg", 0.0, -180.0, 180.0) as f32) * (PI / 180.0);
        let source_scale = params.get_double("source_scale", 1.0, 0.25, 4.0) as f32;
        let match_exposure = params.get_double("match_exposure", 0.6, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let wf = width as f32;
        let hf = height as f32;
        let ref_dim = wf.min(hf).max(1.0);
        let inv_w = safe_div_f32(1.0, wf, 0.0);
        let inv_h = safe_div_f32(1.0, hf, 0.0);

        // Convert resolution-independent radii (relative to shorter side) into UV radii.
        let rx_uv = (size[0] * ref_dim * inv_w).max(1e-5);
        let ry_uv = (size[1] * ref_dim * inv_h).max(1e-5);
        let inv_rx = safe_div_f32(1.0, rx_uv, 1.0);
        let inv_ry = safe_div_f32(1.0, ry_uv, 1.0);

        let cos_r = rot_rad.cos();
        let sin_r = rot_rad.sin();
        let inv_scale = safe_div_f32(1.0, source_scale, 1.0);

        let raw_gain = if match_exposure > 1e-6 {
            estimate_perimeter_gain(src, target_c, source_c, [rx_uv, ry_uv], cos_r, sin_r)
        } else {
            [1.0, 1.0, 1.0]
        };
        let gain_r = 1.0 + (raw_gain[0] - 1.0) * match_exposure;
        let gain_g = 1.0 + (raw_gain[1] - 1.0) * match_exposure;
        let gain_b = 1.0 + (raw_gain[2] - 1.0) * match_exposure;

        let inner_edge = (1.0 - feather).clamp(0.0, 0.99);
        let guide_band = (inv_w.max(inv_h) * 2.5 / rx_uv.min(ry_uv).max(1e-4)).clamp(0.03, 0.18);

        let aspect = safe_div_f32(wf, hf, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);
        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base = sp.sanitized();

                let du = u - target_c[0];
                let dv = v - target_c[1];
                let nx = du * inv_rx;
                let ny = dv * inv_ry;
                let d_target = patch_norm_dist(nx, ny, shape);

                let mut pixel = base;
                if d_target < 1.0 && mix > 1e-6 && size[0] > 1e-6 && size[1] > 1e-6 {
                    let mask = 1.0 - smoothstep(inner_edge, 1.0, d_target);
                    let eff_w = mask * mix;
                    if eff_w > 1e-6 {
                        // Apply inverse donor rotation/scale in isotropic space.
                        let iso_x = du * aspect * inv_scale;
                        let iso_y = dv * inv_scale;
                        let rot_x = (iso_x * cos_r + iso_y * sin_r) * inv_aspect;
                        let rot_y = -iso_x * sin_r + iso_y * cos_r;
                        let su = source_c[0] + rot_x;
                        let sv = source_c[1] + rot_y;

                        let mut donor = src.sample_bilinear(su, sv, true).sanitized();
                        donor.r = (donor.r * gain_r).max(0.0);
                        donor.g = (donor.g * gain_g).max(0.0);
                        donor.b = (donor.b * gain_b).max(0.0);
                        pixel = lerp_rgba(base, donor, eff_w);
                    }
                }

                if show_guides {
                    let t_ring = (d_target - 1.0).abs();
                    if t_ring < guide_band {
                        let a = 1.0 - smoothstep(0.0, guide_band, t_ring);
                        pixel = lerp_rgba(pixel, Rgba32F::new(0.1, 0.92, 1.0, 1.0), a * 0.85);
                    }
                    let d_source = patch_norm_dist(
                        (u - source_c[0]) * inv_rx,
                        (v - source_c[1]) * inv_ry,
                        shape,
                    );
                    let s_ring = (d_source - 1.0).abs();
                    if s_ring < guide_band {
                        let a = 1.0 - smoothstep(0.0, guide_band, s_ring);
                        pixel = lerp_rgba(pixel, Rgba32F::new(1.0, 0.65, 0.1, 1.0), a * 0.85);
                    }
                }

                *dst = if pixel.a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    pixel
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
    fn clone_patch_heals_blemish_with_exposure_match_and_respects_identity() {
        let effect = ClonePatchEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (64u32, 64u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        // Left half clean medium wall (0.3), right half brighter clean wall (0.6), with a bright red blemish at (48, 32).
        for y in 0..h {
            for x in 0..w {
                let v = if x < 32 { 0.3 } else { 0.6 };
                let mut px = Rgba32F::new(v, v, v, 1.0);
                let dx = (x as i32) - 48;
                let dy = (y as i32) - 32;
                if dx * dx + dy * dy <= 9 {
                    px = Rgba32F::new(1.0, 0.05, 0.05, 1.0);
                }
                src.set_pixel(x, y, px);
            }
        }

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("target_center", ParamValue::Point2D([0.75, 0.5]));
        params.insert("source_center", ParamValue::Point2D([0.25, 0.5]));
        params.insert("size", ParamValue::Point2D([0.12, 0.12]));
        params.insert("match_exposure", ParamValue::Double(1.0));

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

        let healed = out.get_pixel(48, 32).unwrap();
        // Red blemish is gone, and exposure matching lifted donor (0.3) up near target perimeter (0.6).
        assert!(
            (healed.r - 0.6).abs() < 0.08 && (healed.g - 0.6).abs() < 0.08,
            "patch should replace blemish and match target exposure: {healed:?}"
        );
    }
}
