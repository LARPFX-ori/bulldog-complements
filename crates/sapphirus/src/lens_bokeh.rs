//! **Bulldog Lens Bokeh** — Optical polygonal diaphragm defocus with HDR specular bloom.
//!
//! Models an N-blade camera aperture with adjustable blade curvature, rotation, spherical
//! rim emphasis, and exposure-preserving HDR highlight weighting in premultiplied linear light.

use core::f32::consts::{PI, TAU};

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RectD, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Sapphirus Lens Bokeh effect.
pub const LENS_BOKEH_ID: &str = "br.com.bulldog.complements.sapphirus.lens_bokeh";

/// Maximum bokeh aperture radius in pixels (§0.5 bounded work).
pub const MAX_BOKEH_RADIUS_PX: u32 = 48;

/// Maximum number of stratified kernel taps evaluated per pixel (§0.5).
const MAX_KERNEL_TAPS: usize = 225;

/// Optical diaphragm polygonal bokeh blur effect.
#[derive(Debug, Default)]
pub struct LensBokehEffect;

#[derive(Debug, Clone, Copy)]
struct BokehTap {
    dx: f32,
    dy: f32,
    weight: f32,
}

impl LensBokehEffect {
    fn radius_padding(rect: RectD, params: &ParamSet) -> f64 {
        let radius = params.get_double("radius", 0.018, 0.0, 0.08);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if radius <= 1e-6 || mix <= 1e-6 {
            return 0.0;
        }
        let ref_dim = rect.width().min(rect.height()).max(1.0);
        (radius * ref_dim).min(f64::from(MAX_BOKEH_RADIUS_PX))
    }
}

/// Evaluates the normalized radial boundary `r(theta)` of a regular `blades`-sided
/// aperture polygon smoothly rounded by `curvature in [0, 1]`.
#[inline]
fn aperture_boundary_radius(theta: f32, blades: u32, curvature: f32, rot_rad: f32) -> f32 {
    let n = (blades.clamp(3, 12)) as f32;
    let sector = TAU / n;
    let half_sector = PI / n;
    let local = (theta - rot_rad).rem_euclid(sector) - half_sector;
    let cos_local = local.cos().max(0.2);
    let r_poly = half_sector.cos() / cos_local;
    let curv = safe_clamp_f32(curvature, 0.0, 1.0);
    r_poly + (1.0 - r_poly) * curv
}

/// Precomputes a bounded, normalized polygonal bokeh tap kernel once per frame.
fn build_bokeh_kernel(
    radius_px: f32,
    blades: u32,
    curvature: f32,
    rot_deg: f32,
    ring_emphasis: f32,
) -> Vec<BokehTap> {
    let r_max = safe_clamp_f32(radius_px, 0.0, MAX_BOKEH_RADIUS_PX as f32);
    if r_max < 0.35 {
        return vec![BokehTap {
            dx: 0.0,
            dy: 0.0,
            weight: 1.0,
        }];
    }

    let rot_rad = rot_deg.to_radians();
    let ring_em = safe_clamp_f32(ring_emphasis, 0.0, 1.0);
    let mut taps = Vec::with_capacity(MAX_KERNEL_TAPS);

    if r_max <= 7.5 {
        // Exact anti-aliased pixel-grid aperture for crisp small bokeh discs.
        let bound = r_max.ceil() as i32;
        for dy in -bound..=bound {
            for dx in -bound..=bound {
                let fx = dx as f32;
                let fy = dy as f32;
                let dist = (fx * fx + fy * fy).sqrt();
                let theta = fy.atan2(fx);
                let shape_r = aperture_boundary_radius(theta, blades, curvature, rot_rad) * r_max;
                let edge = safe_clamp_f32(shape_r + 0.5 - dist, 0.0, 1.0);
                if edge > 1e-4 {
                    let r_frac =
                        safe_clamp_f32(safe_div_f32(dist, shape_r.max(1e-4), 0.0), 0.0, 1.0);
                    let rim = 1.0 + ring_em * 1.6 * (r_frac * r_frac);
                    taps.push(BokehTap {
                        dx: fx,
                        dy: fy,
                        weight: edge * rim,
                    });
                    if taps.len() >= MAX_KERNEL_TAPS {
                        break;
                    }
                }
            }
            if taps.len() >= MAX_KERNEL_TAPS {
                break;
            }
        }
    } else {
        // Concentric polygonal-ring stratification: keeps exact N-gon silhouette with bounded taps.
        let rings = ((r_max * 0.4).round() as u32).clamp(4, 8);
        taps.push(BokehTap {
            dx: 0.0,
            dy: 0.0,
            weight: 1.0,
        });
        for ring in 1..=rings {
            let r_frac = (ring as f32) / (rings as f32);
            let samples = (ring.saturating_mul(6)).min(48);
            let rim = 1.0 + ring_em * 1.6 * (r_frac * r_frac);
            // Weight ring samples proportionally to ring circumference for uniform disc density.
            let ring_area_w = (r_frac / (samples as f32)) * rim;
            let phase = (ring as f32) * 0.5 * (TAU / (samples as f32));
            for s in 0..samples {
                if taps.len() >= MAX_KERNEL_TAPS {
                    break;
                }
                let theta = ((s as f32) / (samples as f32)) * TAU + phase;
                let shape_r =
                    aperture_boundary_radius(theta, blades, curvature, rot_rad) * r_max * r_frac;
                taps.push(BokehTap {
                    dx: shape_r * theta.cos(),
                    dy: shape_r * theta.sin(),
                    weight: ring_area_w,
                });
            }
        }
    }

    if taps.is_empty() {
        return vec![BokehTap {
            dx: 0.0,
            dy: 0.0,
            weight: 1.0,
        }];
    }

    let total_w: f32 = taps.iter().map(|t| t.weight).sum();
    let inv_w = safe_div_f32(1.0, total_w, 1.0);
    for tap in &mut taps {
        tap.weight *= inv_w;
    }
    taps
}

impl EffectPlugin for LensBokehEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: LENS_BOKEH_ID.to_owned(),
            label: "Bulldog Lens Bokeh".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "Optical polygonal diaphragm blur with adjustable iris blades, curvature, rim emphasis, and HDR specular highlight bokeh bloom.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "radius",
                    "Defocus Radius",
                    "Bokeh aperture radius normalized to the shorter frame dimension",
                    0.018,
                    0.0,
                    0.08,
                ),
                ParamDescriptor::int(
                    "blades",
                    "Aperture Blades",
                    "Number of polygonal iris diaphragm blades (3 to 12)",
                    6,
                    3,
                    12,
                ),
                ParamDescriptor::double(
                    "blade_curvature",
                    "Blade Curvature",
                    "Rounds polygonal blades smoothly from crisp edges (0.0) to a circular iris (1.0)",
                    0.25,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "rotation",
                    "Iris Rotation",
                    "Aperture orientation angle in degrees",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "highlight_threshold",
                    "Highlight Threshold",
                    "Linear luminance threshold above which specular highlights bloom",
                    0.85,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "highlight_boost",
                    "Highlight Bloom",
                    "Weighting boost applied to HDR specular highlights above threshold",
                    1.2,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "ring_emphasis",
                    "Rim Emphasis",
                    "Spherical-aberration bright rim weighting along the outer bokeh border",
                    0.2,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original source (0.0) and bokeh defocus (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let radius = params.get_double("radius", 0.018, 0.0, 0.08);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if radius <= 1e-6 || mix <= 1e-6 {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn region_of_definition(&self, src_rod: RectD, params: &ParamSet, _frame_time: f64) -> RectD {
        let pad = Self::radius_padding(src_rod, params);
        src_rod.expand(pad, pad)
    }

    fn regions_of_interest(
        &self,
        render_window: RectD,
        params: &ParamSet,
        _frame_time: f64,
    ) -> RectD {
        let pad = Self::radius_padding(render_window, params);
        render_window.expand(pad, pad)
    }

    fn render(
        &self,
        inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };

        let radius_norm = params.get_double("radius", 0.018, 0.0, 0.08);
        let blades = params.get_int("blades", 6, 3, 12) as u32;
        let curvature = params.get_double("blade_curvature", 0.25, 0.0, 1.0) as f32;
        let rotation = params.get_double("rotation", 0.0, -180.0, 180.0) as f32;
        let hi_thresh = params.get_double("highlight_threshold", 0.85, 0.0, 4.0) as f32;
        let hi_boost = params.get_double("highlight_boost", 1.2, 0.0, 4.0) as f32;
        let ring_em = params.get_double("ring_emphasis", 0.2, 0.0, 1.0) as f32;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        let min_dim = width.min(height).max(1) as f32;
        let radius_px = safe_clamp_f32(
            (radius_norm as f32) * min_dim,
            0.0,
            MAX_BOKEH_RADIUS_PX as f32,
        );

        if radius_px < 0.35 || mix <= 1e-6 {
            output.resize_clear(width, height)?;
            let src_pixels = src.pixels();
            let w_usize = width as usize;
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, d) in s_row.iter().zip(out_row.iter_mut()) {
                        *d = s.sanitized();
                    }
                }
            });
        }

        output.resize_clear(width, height)?;
        let kernel = build_bokeh_kernel(radius_px, blades, curvature, rotation, ring_em);

        // Precompute premultiplied linear RGB and per-pixel specular boost weight into pooled buffers.
        let mut premult_buf = pool.acquire(width, height)?;
        let mut weight_buf = pool.acquire(width, height)?;

        let result = (|| -> CoreResult<()> {
            let src_pixels = src.pixels();
            let w_usize = width as usize;

            render_rows_parallel(&mut premult_buf, ctx.abort, |y, row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, d) in s_row.iter().zip(row.iter_mut()) {
                        *d = s.sanitized().premultiply();
                    }
                }
            })?;

            render_rows_parallel(&mut weight_buf, ctx.abort, |y, row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, d) in s_row.iter().zip(row.iter_mut()) {
                        let p = s.sanitized();
                        let luma = p.luma_rec709().max(0.0);
                        let excess = safe_clamp_f32(luma - hi_thresh, 0.0, 8.0);
                        let w = 1.0 + hi_boost * excess * p.a;
                        *d = Rgba32F::new(w, 0.0, 0.0, 1.0);
                    }
                }
            })?;

            let max_x = (width.saturating_sub(1)) as i32;
            let max_y = (height.saturating_sub(1)) as i32;
            let pre_pixels = premult_buf.pixels();
            let wt_pixels = weight_buf.pixels();

            render_rows_parallel(output, ctx.abort, |y, out_row| {
                let row_start = (y as usize).saturating_mul(w_usize);
                let orig_row = src_pixels.get(row_start..row_start + w_usize);

                for (x, dst_px) in out_row.iter_mut().enumerate() {
                    let fx = x as f32;
                    let fy = y as f32;
                    let mut acc_r = 0.0_f32;
                    let mut acc_g = 0.0_f32;
                    let mut acc_b = 0.0_f32;
                    let mut acc_a = 0.0_f32;
                    let mut acc_norm = 0.0_f32;

                    for tap in &kernel {
                        let sx = ((fx + tap.dx).round() as i32).clamp(0, max_x) as usize;
                        let sy = ((fy + tap.dy).round() as i32).clamp(0, max_y) as usize;
                        let idx = sy.saturating_mul(w_usize).saturating_add(sx);
                        let Some(&sp) = pre_pixels.get(idx) else {
                            continue;
                        };
                        let sw = wt_pixels.get(idx).map_or(1.0, |p| p.r);
                        let eff_w = tap.weight * sw;

                        acc_r += sp.r * eff_w;
                        acc_g += sp.g * eff_w;
                        acc_b += sp.b * eff_w;
                        acc_a += sp.a * eff_w;
                        acc_norm += eff_w;
                    }

                    let inv_norm = safe_div_f32(1.0, acc_norm, 1.0);
                    let bokeh_straight = Rgba32F::new(
                        acc_r * inv_norm,
                        acc_g * inv_norm,
                        acc_b * inv_norm,
                        safe_clamp_f32(acc_a * inv_norm, 0.0, 1.0),
                    )
                    .unpremultiply();

                    let orig = orig_row
                        .and_then(|r| r.get(x))
                        .copied()
                        .unwrap_or(Rgba32F::TRANSPARENT)
                        .sanitized();

                    *dst_px = if mix >= 1.0 - 1e-6 {
                        bokeh_straight
                    } else {
                        orig.lerp(bokeh_straight, mix)
                    };
                }
            })
        })();

        pool.release(premult_buf);
        pool.release(weight_buf);
        result
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectI};
    use bulldog_ofx::validate_plugin;

    use super::*;

    fn test_ctx(width: u32, height: u32) -> RenderContext<'static> {
        static ABORT: NeverAbort = NeverAbort;
        RenderContext {
            frame_time: 0.0,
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
    fn lens_bokeh_descriptor_identity_and_rod_expansion() {
        let effect = LensBokehEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        let rod = effect.region_of_definition(RectD::new(0.0, 0.0, 200.0, 100.0), &params, 0.0);
        assert!(rod.width() > 200.0 && rod.height() > 100.0);

        params.insert("radius", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));
    }

    #[test]
    fn lens_bokeh_preserves_uniform_exposure_and_blooms_hdr_specular_point() {
        let effect = LensBokehEffect;
        let (w, h) = (48u32, 48u32);
        let mut pool = BufferPool::new();
        let params = ParamSet::defaults_from(&effect.descriptor().params);

        // Uniform HDR image must keep identical exposure after bokeh convolution.
        let mut uniform = LinearFrame::try_new(w, h).expect("uniform");
        for px in uniform.pixels_mut() {
            *px = Rgba32F::new(1.5, 0.8, 0.4, 1.0);
        }
        let mut out_uni = LinearFrame::try_new(w, h).expect("out_uni");
        effect
            .render(
                &RenderInputs::single(&uniform),
                &mut out_uni,
                &params,
                &test_ctx(w, h),
                &mut pool,
            )
            .expect("uniform render");
        let center = out_uni.get_pixel(w / 2, h / 2).expect("center");
        assert!((center.r - 1.5).abs() < 1e-4 && (center.g - 0.8).abs() < 1e-4);

        // Bright HDR point over dark field blooms into a bokeh disc extending outward.
        let mut point_src = LinearFrame::try_new(w, h).expect("point");
        for px in point_src.pixels_mut() {
            *px = Rgba32F::new(0.02, 0.02, 0.02, 1.0);
        }
        point_src.set_pixel(w / 2, h / 2, Rgba32F::new(4.0, 3.0, 2.0, 1.0));

        let mut bokeh_params = ParamSet::defaults_from(&effect.descriptor().params);
        bokeh_params.insert("radius", ParamValue::Double(0.08));
        bokeh_params.insert("blades", ParamValue::Int(6));
        bokeh_params.insert("highlight_boost", ParamValue::Double(3.0));
        let mut out_pt = LinearFrame::try_new(w, h).expect("out_pt");
        effect
            .render(
                &RenderInputs::single(&point_src),
                &mut out_pt,
                &bokeh_params,
                &test_ctx(w, h),
                &mut pool,
            )
            .expect("point render");

        let nearby = out_pt.get_pixel(w / 2 + 2, h / 2).expect("nearby");
        let far = out_pt.get_pixel(2, 2).expect("far");
        assert!(
            nearby.r > far.r * 2.0,
            "expected specular bokeh bloom near center: nearby={nearby:?} far={far:?}"
        );
    }

    #[test]
    fn lens_bokeh_handles_hostile_params_and_1x1() {
        let effect = LensBokehEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("radius", ParamValue::Double(f64::INFINITY));
        params.insert("blades", ParamValue::Int(0));
        params.insert("blade_curvature", ParamValue::Double(f64::NAN));
        params.insert("highlight_boost", ParamValue::Double(f64::INFINITY));

        let mut tiny = LinearFrame::try_new(1, 1).expect("1x1");
        tiny.set_pixel(0, 0, Rgba32F::new(f32::NAN, f32::INFINITY, -2.0, 1.0));
        let mut out = LinearFrame::try_new(1, 1).expect("out");
        let mut pool = BufferPool::new();

        effect
            .render(
                &RenderInputs::single(&tiny),
                &mut out,
                &params,
                &test_ctx(1, 1),
                &mut pool,
            )
            .expect("hostile 1x1 render");
        let p = out.get_pixel(0, 0).expect("px");
        assert!(p.r.is_finite() && p.g.is_finite() && p.b.is_finite() && p.a.is_finite());
    }
}
