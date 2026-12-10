//! **Bulldog Route Trace** — Procedural animated travel-route and map-path overlay.
//!
//! Connects 2 to 6 keyframable normalized waypoints along a smooth Catmull-Rom spline,
//! revealing a solid or dashed route line at constant arc-length speed (`progress`),
//! complete with visited stop pins and an animated head beacon marker.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Route Trace overlay.
pub const ROUTE_TRACE_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.route_trace";

const MAX_WAYPOINTS: usize = 6;
const MAX_POLY_SEGS: usize = 64;

const WP_NAMES: [&str; MAX_WAYPOINTS] = ["p1", "p2", "p3", "p4", "p5", "p6"];
const WP_LABELS: [&str; MAX_WAYPOINTS] = [
    "Waypoint 1",
    "Waypoint 2",
    "Waypoint 3",
    "Waypoint 4",
    "Waypoint 5",
    "Waypoint 6",
];
const WP_DEFAULTS: [[f64; 2]; MAX_WAYPOINTS] = [
    [0.14, 0.25],
    [0.36, 0.58],
    [0.64, 0.42],
    [0.86, 0.75],
    [0.72, 0.22],
    [0.24, 0.78],
];

/// Procedural animated map-route and travel-path overlay.
#[derive(Debug, Default)]
pub struct RouteTraceEffect;

#[derive(Clone, Copy, Default)]
struct RouteSeg {
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    s0: f32,
    s1: f32,
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = safe_clamp_f32(safe_div_f32(x - edge0, edge1 - edge0, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Evaluates a Catmull-Rom spline blended with linear segments by `curvature`.
#[inline]
fn catmull_rom_pt(
    p0: [f32; 2],
    p1: [f32; 2],
    p2: [f32; 2],
    p3: [f32; 2],
    t: f32,
    curvature: f32,
) -> [f32; 2] {
    let t2 = t * t;
    let t3 = t2 * t;
    let cr_x = 0.5
        * ((2.0 * p1[0])
            + (-p0[0] + p2[0]) * t
            + (2.0 * p0[0] - 5.0 * p1[0] + 4.0 * p2[0] - p3[0]) * t2
            + (-p0[0] + 3.0 * p1[0] - 3.0 * p2[0] + p3[0]) * t3);
    let cr_y = 0.5
        * ((2.0 * p1[1])
            + (-p0[1] + p2[1]) * t
            + (2.0 * p0[1] - 5.0 * p1[1] + 4.0 * p2[1] - p3[1]) * t2
            + (-p0[1] + 3.0 * p1[1] - 3.0 * p2[1] + p3[1]) * t3);
    let lin_x = p1[0] + (p2[0] - p1[0]) * t;
    let lin_y = p1[1] + (p2[1] - p1[1]) * t;
    [
        lin_x + (cr_x - lin_x) * curvature,
        lin_y + (cr_y - lin_y) * curvature,
    ]
}

#[inline]
fn dist_to_route_seg(px: f32, py: f32, seg: &RouteSeg) -> (f32, f32) {
    let abx = seg.bx - seg.ax;
    let aby = seg.by - seg.ay;
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 1e-10 {
        safe_clamp_f32(((px - seg.ax) * abx + (py - seg.ay) * aby) / len2, 0.0, 1.0)
    } else {
        0.0
    };
    let dx = px - (seg.ax + abx * t);
    let dy = py - (seg.ay + aby * t);
    (dx.hypot(dy), seg.s0 + (seg.s1 - seg.s0) * t)
}

impl EffectPlugin for RouteTraceEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        let mut params = Vec::with_capacity(17);
        params.push(ParamDescriptor::int(
            "waypoint_count",
            "Waypoints",
            "Number of route stops connected along the path (2 to 6)",
            4,
            2,
            MAX_WAYPOINTS as i32,
        ));
        for ((&name, &label), &def_pt) in WP_NAMES
            .iter()
            .zip(WP_LABELS.iter())
            .zip(WP_DEFAULTS.iter())
        {
            params.push(ParamDescriptor::point2d(
                name,
                label,
                "Normalized waypoint location on screen",
                def_pt,
                [-0.5, -0.5],
                [1.5, 1.5],
            ));
        }
        params.push(ParamDescriptor::double(
            "progress",
            "Route Progress",
            "Normalized travel progress revealing the route from start (0.0) to finish (1.0)",
            0.75,
            0.0,
            1.0,
        ));
        params.push(ParamDescriptor::double(
            "curvature",
            "Curve Smoothness",
            "0.0 = crisp straight legs, 1.0 = smooth Catmull-Rom spline",
            0.85,
            0.0,
            1.0,
        ));
        params.push(ParamDescriptor::double(
            "line_width",
            "Line Width",
            "Route stroke thickness normalized to shorter frame dimension",
            0.012,
            0.002,
            0.06,
        ));
        params.push(ParamDescriptor::choice(
            "line_style",
            "Line Style",
            "Continuous ribbon or travel-map dashed trail",
            1,
            &["Solid Line", "Dashed Trail"],
        ));
        params.push(ParamDescriptor::double(
            "dash_density",
            "Dash Frequency",
            "Number of dashes per unit of route length (Dashed Trail mode)",
            18.0,
            4.0,
            48.0,
        ));
        params.push(ParamDescriptor::double(
            "pin_size",
            "Marker Size",
            "Radius of stop pins and animated head beacon",
            0.022,
            0.0,
            0.08,
        ));
        params.push(ParamDescriptor::rgba(
            "line_color",
            "Route Color",
            "Color of the animated travel path",
            [1.0, 0.32, 0.14, 1.0],
        ));
        params.push(ParamDescriptor::rgba(
            "marker_color",
            "Beacon Color",
            "Color of the leading travel marker and stop pins",
            [1.0, 0.96, 0.85, 1.0],
        ));
        params.push(ParamDescriptor::double(
            "opacity",
            "Opacity",
            "Master overlay opacity (0.0 = bypass)",
            1.0,
            0.0,
            1.0,
        ));

        EffectDescriptor {
            identifier: ROUTE_TRACE_ID.to_owned(),
            label: "Bulldog Route Trace".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Procedural animated travel route connecting 2 to 6 waypoints along a smooth Catmull-Rom curve with solid or dashed strokes, stop pins, and moving head beacon."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params,
        }
    }

    fn overlay_spec(&self, params: &ParamSet) -> Option<OverlaySpec> {
        let wp_count = params.get_int("waypoint_count", 4, 2, MAX_WAYPOINTS as i32) as usize;
        let col = [1.0, 0.42, 0.16, 1.0];
        let handles = WP_NAMES
            .iter()
            .zip(WP_LABELS.iter())
            .take(wp_count)
            .map(|(&name, &label)| {
                OverlayHandle::new(name, label)
                    .with_color(col)
                    .with_shape(HandleShape::Circle)
            })
            .collect();
        Some(OverlaySpec::polyline(handles, col, true).with_group_move("Move Route"))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0);
        let progress = params.get_double("progress", 0.75, 0.0, 1.0);
        if opacity <= 1e-6 || progress <= 1e-6 {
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

        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;
        let progress = params.get_double("progress", 0.75, 0.0, 1.0) as f32;
        if opacity <= 1e-6 || progress <= 1e-6 {
            return output.copy_from(src);
        }

        let wp_count = params.get_int("waypoint_count", 4, 2, MAX_WAYPOINTS as i32) as usize;
        let curvature = params.get_double("curvature", 0.85, 0.0, 1.0) as f32;
        let line_width = params.get_double("line_width", 0.012, 0.002, 0.06) as f32;
        let line_style = params.get_choice("line_style", 1, 2);
        let dash_density = params.get_double("dash_density", 18.0, 4.0, 48.0) as f32;
        let pin_size = params.get_double("pin_size", 0.022, 0.0, 0.08) as f32;
        let line_col = params.get_rgba("line_color", [1.0, 0.32, 0.14, 1.0]);
        let marker_col = params.get_rgba("marker_color", [1.0, 0.96, 0.85, 1.0]);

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

        let mut waypoints = [[0.0_f32; 2]; MAX_WAYPOINTS];
        for ((slot, &name), &def_pt) in waypoints
            .iter_mut()
            .zip(WP_NAMES.iter())
            .zip(WP_DEFAULTS.iter())
            .take(wp_count)
        {
            let pt = params.get_point2d(name, def_pt, [-0.5, -0.5], [1.5, 1.5]);
            *slot = [pt[0] * wf * inv_ref, pt[1] * hf * inv_ref];
        }

        // Sample spline into fixed-size stack polyline with cumulative arc length.
        let mut segs = [RouteSeg::default(); MAX_POLY_SEGS];
        let mut wp_arc = [0.0_f32; MAX_WAYPOINTS];
        let mut total_len = 0.0_f32;
        let leg_count = (wp_count - 1).max(1);
        let eval_spline_at = |u_global: f32| -> [f32; 2] {
            let scaled = safe_clamp_f32(u_global, 0.0, 1.0) * (leg_count as f32);
            let leg = (scaled.floor() as usize).min(leg_count - 1);
            let local_t = safe_clamp_f32(scaled - (leg as f32), 0.0, 1.0);
            let i0 = leg.saturating_sub(1);
            let i1 = leg;
            let i2 = (leg + 1).min(wp_count - 1);
            let i3 = (leg + 2).min(wp_count - 1);
            let p0 = waypoints.get(i0).copied().unwrap_or([0.0, 0.0]);
            let p1 = waypoints.get(i1).copied().unwrap_or([0.0, 0.0]);
            let p2 = waypoints.get(i2).copied().unwrap_or([0.0, 0.0]);
            let p3 = waypoints.get(i3).copied().unwrap_or([0.0, 0.0]);
            catmull_rom_pt(p0, p1, p2, p3, local_t, curvature)
        };

        let mut prev_pt = eval_spline_at(0.0);
        for (i, slot) in segs.iter_mut().enumerate() {
            let u1 = ((i + 1) as f32) / (MAX_POLY_SEGS as f32);
            let next_pt = eval_spline_at(u1);
            let seg_len = (next_pt[0] - prev_pt[0]).hypot(next_pt[1] - prev_pt[1]);
            *slot = RouteSeg {
                ax: prev_pt[0],
                ay: prev_pt[1],
                bx: next_pt[0],
                by: next_pt[1],
                s0: total_len,
                s1: total_len + seg_len,
            };
            total_len += seg_len;
            prev_pt = next_pt;
        }
        for (idx, slot) in wp_arc.iter_mut().enumerate().take(wp_count) {
            *slot = total_len * (idx as f32) / (leg_count as f32);
        }

        let reveal_len = total_len * progress;
        // Locate exact moving head beacon position at `reveal_len`.
        let mut head_pt = waypoints.first().copied().unwrap_or([0.0, 0.0]);
        for seg in &segs {
            if reveal_len >= seg.s0 && reveal_len <= seg.s1 + 1e-6 {
                let frac = safe_div_f32(reveal_len - seg.s0, seg.s1 - seg.s0, 1.0).clamp(0.0, 1.0);
                head_pt = [
                    seg.ax + (seg.bx - seg.ax) * frac,
                    seg.ay + (seg.by - seg.ay) * frac,
                ];
                break;
            }
            if reveal_len > seg.s1 {
                head_pt = [seg.bx, seg.by];
            }
        }

        let aa = (inv_ref * 1.15).max(1e-4);
        let half_w = (line_width * 0.5).max(aa * 1.2);
        let shadow_r = half_w + line_width * 0.65;
        let pin_r = pin_size.max(0.0);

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

                let mut min_dist = f32::INFINITY;
                let mut best_s = 0.0_f32;
                for seg in &segs {
                    if seg.s0 > reveal_len {
                        break;
                    }
                    let mut clamped_seg = *seg;
                    if clamped_seg.s1 > reveal_len {
                        let frac = safe_div_f32(
                            reveal_len - clamped_seg.s0,
                            clamped_seg.s1 - clamped_seg.s0,
                            0.0,
                        )
                        .clamp(0.0, 1.0);
                        clamped_seg.bx = clamped_seg.ax + (clamped_seg.bx - clamped_seg.ax) * frac;
                        clamped_seg.by = clamped_seg.ay + (clamped_seg.by - clamped_seg.ay) * frac;
                        clamped_seg.s1 = reveal_len;
                    }
                    let (d, s_at) = dist_to_route_seg(px, py, &clamped_seg);
                    if d < min_dist {
                        min_dist = d;
                        best_s = s_at;
                    }
                }

                let dash_mask = if line_style == 1 {
                    let cyc = best_s * dash_density;
                    let f = cyc - cyc.floor();
                    1.0 - smoothstep(0.58, 0.66, f)
                } else {
                    1.0
                };

                let shadow_cov = (1.0 - smoothstep(half_w, shadow_r, min_dist)) * 0.45 * dash_mask;
                let line_cov = (1.0 - smoothstep(half_w - aa, half_w + aa, min_dist)) * dash_mask;

                // Stop pins for visited waypoints + prominent glowing head beacon.
                let mut pin_cov = 0.0_f32;
                let mut pin_ring = 0.0_f32;
                if pin_r > 1e-4 {
                    for (wp, &s_wp) in waypoints.iter().zip(wp_arc.iter()).take(wp_count) {
                        if s_wp <= reveal_len + 1e-4 {
                            let dp = (px - wp[0]).hypot(py - wp[1]);
                            let r_stop = pin_r * 0.65;
                            let fill = 1.0 - smoothstep(r_stop * 0.55 - aa, r_stop * 0.55 + aa, dp);
                            let rim = 1.0 - smoothstep(r_stop - aa, r_stop + aa, dp);
                            pin_cov = pin_cov.max(fill);
                            pin_ring = pin_ring.max(rim);
                        }
                    }
                    let dh = (px - head_pt[0]).hypot(py - head_pt[1]);
                    let head_fill = 1.0 - smoothstep(pin_r * 0.68 - aa, pin_r * 0.68 + aa, dh);
                    let head_ring = 1.0 - smoothstep(pin_r * 1.15 - aa, pin_r * 1.15 + aa, dh);
                    pin_cov = pin_cov.max(head_fill);
                    pin_ring = pin_ring.max(head_ring);
                }

                if shadow_cov <= 1e-5 && line_cov <= 1e-5 && pin_ring <= 1e-5 {
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                    continue;
                }

                // Composite soft dark shadow -> colored route & marker rim -> bright inner marker dot.
                let mut ov_r = 0.02_f32;
                let mut ov_g = 0.02_f32;
                let mut ov_b = 0.03_f32;
                let mut ov_a = shadow_cov;

                let col_w = line_cov.max(pin_ring);
                if col_w > 1e-5 {
                    ov_r = ov_r * (1.0 - col_w) + line_col[0].max(0.0) * col_w;
                    ov_g = ov_g * (1.0 - col_w) + line_col[1].max(0.0) * col_w;
                    ov_b = ov_b * (1.0 - col_w) + line_col[2].max(0.0) * col_w;
                    ov_a = ov_a.max(col_w);
                }
                if pin_cov > 1e-5 {
                    ov_r = ov_r * (1.0 - pin_cov) + marker_col[0].max(0.0) * pin_cov;
                    ov_g = ov_g * (1.0 - pin_cov) + marker_col[1].max(0.0) * pin_cov;
                    ov_b = ov_b * (1.0 - pin_cov) + marker_col[2].max(0.0) * pin_cov;
                    ov_a = ov_a.max(pin_cov);
                }

                let eff_a = safe_clamp_f32(ov_a * opacity, 0.0, 1.0);
                let inv_a = 1.0 - eff_a;
                let out_a = safe_clamp_f32(eff_a + base.a * inv_a, 0.0, 1.0);
                *dst = if out_a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    Rgba32F::new(
                        base.r * inv_a + ov_r * eff_a,
                        base.g * inv_a + ov_g * eff_a,
                        base.b * inv_a + ov_b * eff_a,
                        out_a,
                    )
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
    fn route_trace_reveals_path_progressively_and_respects_identity() {
        let effect = RouteTraceEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("progress", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (96u32, 64u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.06, 0.08, 0.1, 1.0));
        let inputs = RenderInputs {
            source: Some(&src),
            ..Default::default()
        };

        let mut p_half = ParamSet::defaults_from(&effect.descriptor().params);
        p_half.insert("waypoint_count", ParamValue::Int(2));
        p_half.insert("p1", ParamValue::Point2D([0.1, 0.5]));
        p_half.insert("p2", ParamValue::Point2D([0.9, 0.5]));
        p_half.insert("line_style", ParamValue::Choice(0)); // Solid
        p_half.insert("progress", ParamValue::Double(0.5));

        let mut out_half = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out_half, &p_half, &mk_ctx(w, h), &mut pool)
            .unwrap();

        // Midpoint head beacon at (48, 32) is bright; unreached end at (84, 32) stays background.
        assert!(out_half.get_pixel(48, 32).unwrap().r > 0.85);
        assert!(out_half.get_pixel(84, 32).unwrap().r < 0.15);
    }
}
