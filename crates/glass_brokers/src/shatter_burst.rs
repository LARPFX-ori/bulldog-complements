//! **Bulldog 3D Shatter Filter** — Single-clip 3D Voronoi explosion & shard physics
//! filter over alpha with interactive blast-center viewport handle (`AGENTS.md` §0, §3.2).

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, hash_2d, render_rows_parallel, safe_clamp_f32,
    safe_div_f32,
};

/// OpenFX identifier for the Glass Brokers 3D Shatter Filter.
pub const SHATTER_BURST_ID: &str = "br.com.bulldog.complements.glass_brokers.shatter_burst";

#[derive(Debug, Clone, Copy)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
}

impl Vec3 {
    #[inline]
    const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    #[inline]
    fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    #[inline]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }

    #[inline]
    fn add_scaled(self, o: Self, s: f32) -> Self {
        Self::new(self.x + o.x * s, self.y + o.y * s, self.z + o.z * s)
    }

    #[inline]
    fn normalized(self) -> Self {
        let len = self.dot(self).sqrt();
        if !len.is_finite() || len <= 1e-6 {
            Self::new(0.0, 0.0, 1.0)
        } else {
            Self::new(self.x / len, self.y / len, self.z / len)
        }
    }

    #[inline]
    fn rot_axis(self, axis: Self, angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        let k_cross = axis.cross(self);
        let k_dot = axis.dot(self);
        let omc = 1.0 - c;
        Self::new(
            self.x * c + k_cross.x * s + axis.x * k_dot * omc,
            self.y * c + k_cross.y * s + axis.y * k_dot * omc,
            self.z * c + k_cross.z * s + axis.z * k_dot * omc,
        )
    }
}

#[derive(Debug, Clone, Copy)]
struct BurstShard {
    gx: i32,
    gy: i32,
    pivot_xy: (f32, f32),
    center: Vec3,
    u_axis: Vec3,
    v_axis: Vec3,
    normal: Vec3,
    local_t: f32,
    opacity: f32,
    aabb_u: (f32, f32),
    aabb_v: (f32, f32),
}

struct BurstScene {
    cols: i32,
    rows: i32,
    aspect: f32,
    focal: f32,
    extrude_rim: f32,
    lighting: f32,
    light_n: Vec3,
    sites: Vec<(f32, f32)>,
    shards: Vec<BurstShard>,
}

impl BurstScene {
    #[allow(clippy::too_many_arguments)]
    fn build(
        width: u32,
        height: u32,
        progress: f32,
        impact: [f32; 2],
        blast_radius: f32,
        pieces: i32,
        force: f32,
        gravity: f32,
        spin: f32,
        extrude_depth: f32,
        lighting: f32,
        seed: u64,
    ) -> Self {
        let aspect = safe_div_f32(width as f32, height as f32, 16.0 / 9.0);
        let target = pieces.clamp(6, 120) as f32;
        let rows = (target / aspect).sqrt().round().clamp(2.0, 12.0) as i32;
        let cols = ((target / rows as f32).round() as i32).clamp(3, 14);
        let cell_w = aspect / cols as f32;
        let cell_h = 1.0 / rows as f32;
        let focal = 1.75_f32;

        let total = (cols * rows) as usize;
        let mut sites = Vec::with_capacity(total);
        for gy in 0..rows {
            for gx in 0..cols {
                let jx = 0.16 + 0.68 * hash_2d(gx, gy, 11, seed);
                let jy = 0.16 + 0.68 * hash_2d(gx, gy, 23, seed);
                let sx = ((gx as f32 + jx) / cols as f32 - 0.5) * aspect;
                let sy = (gy as f32 + jy) / rows as f32 - 0.5;
                sites.push((sx, sy));
            }
        }

        let imp_x = (impact[0] - 0.5) * aspect;
        let imp_y = impact[1] - 0.5;
        let max_r = blast_radius.max(0.05) * aspect.max(1.0);
        let half_w = cell_w * 0.92;
        let half_h = cell_h * 0.92;
        let mut shards = Vec::with_capacity(total);

        for gy in 0..rows {
            for gx in 0..cols {
                let idx = (gy * cols + gx) as usize;
                let Some(&(sx, sy)) = sites.get(idx) else {
                    continue;
                };

                let rx = sx - imp_x;
                let ry = sy - imp_y;
                let dist = (rx * rx + ry * ry).sqrt();
                let norm_dist = safe_clamp_f32(dist / max_r, 0.0, 1.35);

                // Radial shockwave delay: shards at impact center explode first.
                let jitter = hash_2d(gx, gy, 37, seed) * 0.12;
                let delay = norm_dist * 0.34 + jitter;
                let local_t =
                    safe_clamp_f32((progress - delay) / (1.0 - delay.min(0.82)), 0.0, 1.0);

                // Shards far outside blast radius stay calm if progress hasn't reached them.
                let falloff = safe_clamp_f32(1.15 - norm_dist * 0.72, 0.15, 1.0);
                let dir_x = if dist > 1e-4 {
                    rx / dist
                } else {
                    (hash_2d(gx, gy, 41, seed) * 2.0 - 1.0) * 0.5
                };
                let dir_y = if dist > 1e-4 {
                    ry / dist
                } else {
                    (hash_2d(gx, gy, 43, seed) * 2.0 - 1.0) * 0.5
                };

                let speed_jitter = 0.65 + 0.75 * hash_2d(gx, gy, 53, seed);
                let vx = dir_x * force * falloff * speed_jitter * 0.65;
                let vy = dir_y * force * falloff * speed_jitter * 0.65;
                let vz = force * falloff * (0.45 + 0.85 * hash_2d(gx, gy, 59, seed)) * 0.75;

                // OpenFX Y-up: positive gravity pulls shards downward (-Y).
                let cx = sx + vx * local_t;
                let cy = sy + vy * local_t - 0.5 * gravity * local_t * local_t;
                let cz = focal + vz * local_t;

                let ax = hash_2d(gx, gy, 67, seed) * 2.0 - 1.0;
                let ay = hash_2d(gx, gy, 71, seed) * 2.0 - 1.0;
                let az = hash_2d(gx, gy, 73, seed) * 2.0 - 1.0;
                let axis = Vec3::new(ax, ay, az).normalized();
                let angle = local_t * spin * TAU * 0.55 * (0.45 + 0.9 * hash_2d(gx, gy, 79, seed));

                let u_axis = Vec3::new(1.0, 0.0, 0.0).rot_axis(axis, angle);
                let v_axis = Vec3::new(0.0, 1.0, 0.0).rot_axis(axis, angle);
                let normal = u_axis.cross(v_axis).normalized();
                let center = Vec3::new(cx, cy, cz);

                let corners = [
                    center
                        .add_scaled(u_axis, -half_w)
                        .add_scaled(v_axis, -half_h),
                    center
                        .add_scaled(u_axis, half_w)
                        .add_scaled(v_axis, -half_h),
                    center.add_scaled(u_axis, half_w).add_scaled(v_axis, half_h),
                    center
                        .add_scaled(u_axis, -half_w)
                        .add_scaled(v_axis, half_h),
                ];

                let mut min_u = f32::INFINITY;
                let mut max_u = f32::NEG_INFINITY;
                let mut min_v = f32::INFINITY;
                let mut max_v = f32::NEG_INFINITY;
                let mut visible = false;
                for c in corners {
                    if c.z > 0.12 {
                        let inv_z = focal / c.z;
                        let pu = (c.x * inv_z) / aspect + 0.5;
                        let pv = c.y * inv_z + 0.5;
                        min_u = min_u.min(pu);
                        max_u = max_u.max(pu);
                        min_v = min_v.min(pv);
                        max_v = max_v.max(pv);
                        visible = true;
                    }
                }
                if !visible || max_u < 0.0 || min_u > 1.0 || max_v < 0.0 || min_v > 1.0 {
                    continue;
                }

                let opacity = safe_clamp_f32(1.0 - (local_t - 0.78).max(0.0) / 0.22, 0.0, 1.0);
                if opacity <= 0.01 {
                    continue;
                }

                shards.push(BurstShard {
                    gx,
                    gy,
                    pivot_xy: (sx, sy),
                    center,
                    u_axis,
                    v_axis,
                    normal,
                    local_t,
                    opacity,
                    aabb_u: (min_u.clamp(0.0, 1.0), max_u.clamp(0.0, 1.0)),
                    aabb_v: (min_v.clamp(0.0, 1.0), max_v.clamp(0.0, 1.0)),
                });
            }
        }

        // Front-to-back sort by shard center Z so closer shards are checked first.
        shards.sort_by(|a, b| a.center.z.total_cmp(&b.center.z));

        Self {
            cols,
            rows,
            aspect,
            focal,
            extrude_rim: extrude_depth.max(0.0),
            lighting,
            light_n: Vec3::new(-0.42, 0.65, 0.63).normalized(),
            sites,
            shards,
        }
    }

    #[inline]
    fn voronoi_owner_and_edge(&self, lx: f32, ly: f32, gx: i32, gy: i32) -> (bool, f32) {
        let Some(&(sx, sy)) = self.sites.get((gy * self.cols + gx) as usize) else {
            return (false, 1.0);
        };
        let dx0 = lx - sx;
        let dy0 = ly - sy;
        let d0 = (dx0 * dx0 + dy0 * dy0).sqrt();
        let mut second_d = f32::INFINITY;

        let y0 = (gy - 1).max(0);
        let y1 = (gy + 1).min(self.rows - 1);
        let x0 = (gx - 1).max(0);
        let x1 = (gx + 1).min(self.cols - 1);

        for ny in y0..=y1 {
            for nx in x0..=x1 {
                if nx == gx && ny == gy {
                    continue;
                }
                if let Some(&(ox, oy)) = self.sites.get((ny * self.cols + nx) as usize) {
                    let dx = lx - ox;
                    let dy = ly - oy;
                    let d = (dx * dx + dy * dy).sqrt();
                    if d < d0 {
                        return (false, 1.0);
                    }
                    if d < second_d {
                        second_d = d;
                    }
                }
            }
        }
        (true, (second_d - d0).max(0.0))
    }

    #[inline]
    fn sample_ray(&self, u: f32, v: f32, src: &LinearFrame) -> Rgba32F {
        let ray = Vec3::new((u - 0.5) * self.aspect, v - 0.5, self.focal);
        let mut best_t = f32::INFINITY;
        let mut best_px = Rgba32F::TRANSPARENT;

        for shard in &self.shards {
            if u < shard.aabb_u.0 || u > shard.aabb_u.1 || v < shard.aabb_v.0 || v > shard.aabb_v.1
            {
                continue;
            }
            let denom = ray.dot(shard.normal);
            if denom.abs() <= 1e-6 {
                continue;
            }
            let t = shard.center.dot(shard.normal) / denom;
            if t <= 0.08 || t >= best_t {
                continue;
            }
            let hit = Vec3::new(ray.x * t, ray.y * t, ray.z * t);
            let rel = hit.sub(shard.center);
            let du = rel.dot(shard.u_axis);
            let dv = rel.dot(shard.v_axis);
            let lx = shard.pivot_xy.0 + du;
            let ly = shard.pivot_xy.1 + dv;

            let su = lx / self.aspect + 0.5;
            let sv = ly + 0.5;
            if !(0.0..=1.0).contains(&su) || !(0.0..=1.0).contains(&sv) {
                continue;
            }

            let (owned, edge_gap) = self.voronoi_owner_and_edge(lx, ly, shard.gx, shard.gy);
            if !owned {
                continue;
            }

            let sample = src.sample_bilinear(su, sv, true);
            if sample.a <= 1e-4 {
                continue;
            }

            let mut n = shard.normal;
            if denom > 0.0 {
                n = Vec3::new(-n.x, -n.y, -n.z);
            }
            let ndotl = n.dot(self.light_n).max(0.0);
            let shade = (1.0 - self.lighting) + self.lighting * (0.35 + 0.85 * ndotl);
            let glint = self.lighting * 0.28 * ndotl.powi(8) * shard.local_t;

            // Beveled rim darkening/sheen along shard fracture boundaries when extrude_rim > 0.
            let rim = if self.extrude_rim > 1e-4 && shard.local_t > 1e-3 {
                let rim_t = 1.0 - safe_clamp_f32(edge_gap / self.extrude_rim, 0.0, 1.0);
                rim_t * shard.local_t.min(0.4) * 2.5
            } else {
                0.0
            };
            let rim_shade = 1.0 - 0.35 * rim;
            let rim_spec = 0.22 * rim * self.lighting;

            let alpha = safe_clamp_f32(sample.a * shard.opacity, 0.0, 1.0);
            best_t = t;
            best_px = Rgba32F::new(
                (sample.r * shade * rim_shade + glint + rim_spec).max(0.0),
                (sample.g * shade * rim_shade + glint + rim_spec).max(0.0),
                (sample.b * shade * rim_shade + glint + rim_spec).max(0.0),
                alpha,
            );
        }

        best_px
    }
}

/// Interactive single-clip 3D Voronoi shatter explosion filter over alpha.
#[derive(Debug, Default)]
pub struct ShatterBurstEffect;

impl EffectPlugin for ShatterBurstEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SHATTER_BURST_ID.to_owned(),
            label: "Bulldog 3D Shatter Filter".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description: "Shatters a single clip or title layer into tumbling 3D Voronoi shards over alpha with draggable impact center and gravity.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "progress",
                    "Shatter Progress",
                    "Explosion progress (0.0 = intact image, 1.0 = fully shattered)",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::point2d(
                    "impact_point",
                    "Impact Center",
                    "Normalized blast origin where the shockwave begins",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "blast_radius",
                    "Blast Radius",
                    "Normalized radius controlling radial shockwave spread",
                    0.85,
                    0.05,
                    1.5,
                ),
                ParamDescriptor::int(
                    "pieces",
                    "Shard Count",
                    "Approximate number of deterministic Voronoi shards",
                    36,
                    6,
                    120,
                ),
                ParamDescriptor::double(
                    "force",
                    "Blast Force",
                    "Outward radial and depth impulse strength",
                    1.1,
                    0.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "gravity",
                    "Gravity",
                    "Vertical gravitational acceleration (positive falls downward)",
                    0.65,
                    -2.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "spin",
                    "Tumble Spin",
                    "3D rotational velocity of flying shards",
                    1.4,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "extrude_depth",
                    "Bevel Rim",
                    "Visible beveled fracture rim width along broken edges",
                    0.03,
                    0.0,
                    0.12,
                ),
                ParamDescriptor::double(
                    "lighting",
                    "Shard Lighting",
                    "Directional diffuse and specular glint intensity on tumbling shards",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic Voronoi fracture layout seed",
                    42,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("impact_point", "Impact")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([1.0, 0.38, 0.18, 1.0]),
                OverlayHandle::radius(
                    "blast_radius",
                    "Blast Radius",
                    Some("impact_point"),
                    [0.5, 0.5],
                    35.0,
                    0.45,
                )
                .with_color([1.0, 0.66, 0.20, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::Circle {
                center_handle: Some(0),
                center_fallback: [0.5, 0.5],
                radius_param: "blast_radius".to_owned(),
                radius_scale: 0.45,
                color: [1.0, 0.52, 0.18, 0.78],
                dashed: true,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let progress = params.get_double("progress", 0.35, 0.0, 1.0);
        if progress <= 1e-6 {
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
        let progress = params.get_double("progress", 0.35, 0.0, 1.0) as f32;
        if progress <= 1e-6 {
            return output.copy_from(src);
        }

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let impact = params.get_point2d("impact_point", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let blast_radius = params.get_double("blast_radius", 0.85, 0.05, 1.5) as f32;
        let pieces = params.get_int("pieces", 36, 6, 120);
        let force = params.get_double("force", 1.1, 0.0, 3.0) as f32;
        let gravity = params.get_double("gravity", 0.65, -2.0, 2.0) as f32;
        let spin = params.get_double("spin", 1.4, 0.0, 4.0) as f32;
        let extrude_depth = params.get_double("extrude_depth", 0.03, 0.0, 0.12) as f32;
        let lighting = params.get_double("lighting", 0.55, 0.0, 1.0) as f32;
        let seed = params.get_int("seed", 42, 0, 999_999) as u64;

        let scene = BurstScene::build(
            width,
            height,
            progress,
            impact,
            blast_radius,
            pieces,
            force,
            gravity,
            spin,
            extrude_depth,
            lighting,
            seed,
        );

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, out_px) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                *out_px = scene.sample_ray(u, v, src);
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
    fn shatter_burst_identity_determinism_and_alpha_gaps() {
        let effect = ShatterBurstEffect;
        let desc = effect.descriptor();
        let mut p0 = ParamSet::defaults_from(&desc.params);
        p0.insert("progress", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p0, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(64, 36).expect("src");
        for y in 0..36u32 {
            for x in 0..64u32 {
                src.set_pixel(
                    x,
                    y,
                    Rgba32F::new(0.2 + 0.7 * (x as f32 / 63.0), 0.5, 0.8, 1.0),
                );
            }
        }

        let mut p = ParamSet::defaults_from(&desc.params);
        p.insert("progress", ParamValue::Double(0.45));
        p.insert("pieces", ParamValue::Int(24));

        let mut out_a = pool.acquire(1, 1).expect("a");
        let mut out_b = pool.acquire(1, 1).expect("b");
        let ctx = mk_ctx(64, 36);
        let inputs = RenderInputs::single(&src);
        effect
            .render(&inputs, &mut out_a, &p, &ctx, &mut pool)
            .expect("render a");
        effect
            .render(&inputs, &mut out_b, &p, &ctx, &mut pool)
            .expect("render b");

        assert_eq!(out_a, out_b);
        assert_ne!(out_a, src);
        assert!(
            out_a.pixels().iter().any(|px| px.a > 0.5),
            "exploded shards should still be visible"
        );
        assert!(
            out_a.pixels().iter().any(|px| px.a < 0.05),
            "exploding shards should leave transparent gaps between pieces"
        );
        assert!(out_a.pixels().iter().all(|px| px.r.is_finite()
            && px.g.is_finite()
            && px.b.is_finite()
            && px.a.is_finite()));
    }

    #[test]
    fn shatter_burst_impact_point_changes_result() {
        let effect = ShatterBurstEffect;
        let desc = effect.descriptor();
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 32).expect("src");
        src.pixels_mut().fill(Rgba32F::new(0.8, 0.5, 0.2, 1.0));

        let mut p_left = ParamSet::defaults_from(&desc.params);
        p_left.insert("progress", ParamValue::Double(0.35));
        p_left.insert("impact_point", ParamValue::Point2D([0.15, 0.5]));

        let mut p_right = p_left.clone();
        p_right.insert("impact_point", ParamValue::Point2D([0.85, 0.5]));

        let mut out_l = pool.acquire(1, 1).expect("l");
        let mut out_r = pool.acquire(1, 1).expect("r");
        let ctx = mk_ctx(48, 32);
        let inputs = RenderInputs::single(&src);
        effect
            .render(&inputs, &mut out_l, &p_left, &ctx, &mut pool)
            .expect("l");
        effect
            .render(&inputs, &mut out_r, &p_right, &ctx, &mut pool)
            .expect("r");

        assert_ne!(out_l, out_r);
    }
}
