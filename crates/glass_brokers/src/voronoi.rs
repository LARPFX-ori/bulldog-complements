//! Deterministic 3D Voronoi fracture transition for **Bulldog Glass Brokers**.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f32,
};

/// OpenFX identifier for the Glass Brokers Voronoi Fracture transition.
pub const VORONOI_FRACTURE_ID: &str = "br.com.bulldog.complements.glass_brokers.voronoi_fracture";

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
struct Shard3D {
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

struct FractureScene {
    cols: i32,
    rows: i32,
    aspect: f32,
    focal: f32,
    light_n: Vec3,
    sites: Vec<(f32, f32)>,
    shards: Vec<Shard3D>,
}

impl FractureScene {
    fn build(params: &ParamSet, width: u32, height: u32) -> Self {
        let progress = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        let pieces = params.get_int("pieces", 24, 4, 64) as f32;
        let [imp_u, imp_v] = params.get_point2d("impact", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let force = params.get_double("force", 1.2, 0.0, 3.0) as f32;
        let spin_rad = (params.get_double("spin", 240.0, 0.0, 720.0) as f32).to_radians();
        let gravity = params.get_double("gravity", 1.6, 0.0, 4.0) as f32;
        let seed = params.get_int("seed", 42, 0, 999_999) as u64;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0).clamp(0.25, 4.0);
        let cols = ((pieces * aspect).sqrt().round() as i32).clamp(2, 10);
        let rows = ((pieces / cols as f32).round() as i32).clamp(2, 8);
        let count = (cols as usize).saturating_mul(rows as usize);

        let mut sites = Vec::with_capacity(count);
        for gy in 0..rows {
            for gx in 0..cols {
                // Jitter in [0.2, 0.8] guarantees the nearest site lies inside the 3x3 cell neighborhood.
                let sx = gx as f32 + 0.2 + 0.6 * hash_2d(gx, gy, 0, seed);
                let sy = gy as f32 + 0.2 + 0.6 * hash_2d(gx, gy, 1, seed);
                sites.push((sx, sy));
            }
        }

        let focal = 1.8_f32;
        let imp_x = (imp_u * 2.0 - 1.0) * aspect;
        let imp_y = imp_v * 2.0 - 1.0;
        let max_d = (4.0 * aspect * aspect + 4.0).sqrt().max(1.0);
        let inv_cols = 1.0 / cols as f32;
        let inv_rows = 1.0 / rows as f32;

        let mut shards = Vec::with_capacity(count);
        for gy in 0..rows {
            for gx in 0..cols {
                let idx = (gy * cols + gx) as usize;
                let Some(&(sx, sy)) = sites.get(idx) else {
                    continue;
                };
                let site_u = sx * inv_cols;
                let site_v = sy * inv_rows;
                let p0_x = (site_u * 2.0 - 1.0) * aspect;
                let p0_y = site_v * 2.0 - 1.0;

                let dx_imp = p0_x - imp_x;
                let dy_imp = p0_y - imp_y;
                let d_imp = (dx_imp * dx_imp + dy_imp * dy_imp).sqrt();
                let delay = 0.28 * (d_imp / max_d);
                let local_t =
                    safe_clamp_f32((progress - delay) / (1.0 - delay).max(0.25), 0.0, 1.0);

                // Smooth fade-out at end of travel so transition meets SourceTo cleanly at 1.0.
                let fade_t = safe_clamp_f32((local_t - 0.85) / 0.15, 0.0, 1.0);
                let opacity = 1.0 - fade_t * fade_t * (3.0 - 2.0 * fade_t);
                if opacity <= 1e-4 {
                    continue;
                }

                let rand_angle = hash_2d(gx, gy, 2, seed) * TAU;
                let (bx, by) = if d_imp > 1e-4 {
                    let jitter = (hash_2d(gx, gy, 3, seed) - 0.5) * 0.35;
                    let (js, jc) = jitter.sin_cos();
                    let ux = dx_imp / d_imp;
                    let uy = dy_imp / d_imp;
                    (ux * jc - uy * js, ux * js + uy * jc)
                } else {
                    (rand_angle.cos(), rand_angle.sin())
                };

                let speed = 0.55 + 0.75 * hash_2d(gx, gy, 4, seed);
                let z_boost = 0.25 + 0.45 * hash_2d(gx, gy, 5, seed);
                let tx = bx * force * speed * local_t;
                let ty = by * force * speed * local_t - 0.5 * gravity * local_t * local_t;
                let tz = (force * z_boost * local_t * (1.0 - 0.85 * local_t)
                    - 0.35 * force * local_t * local_t)
                    .min(focal - 0.4);
                let center = Vec3::new(p0_x + tx, p0_y + ty, tz);

                let axis = Vec3::new(
                    hash_2d(gx, gy, 6, seed) * 2.0 - 1.0,
                    hash_2d(gx, gy, 7, seed) * 2.0 - 1.0,
                    (hash_2d(gx, gy, 8, seed) - 0.5) * 0.8,
                )
                .normalized();
                let spin_scale = 0.4 + 0.8 * hash_2d(gx, gy, 9, seed);
                let angle = spin_rad * spin_scale * local_t;

                let u_axis = Vec3::new(1.0, 0.0, 0.0).rot_axis(axis, angle);
                let v_axis = Vec3::new(0.0, 1.0, 0.0).rot_axis(axis, angle);
                let normal = Vec3::new(0.0, 0.0, 1.0).rot_axis(axis, angle).normalized();

                // Conservative 2D screen-space AABB projected from cell neighborhood bounds.
                let u_lo = ((gx - 1) as f32 * inv_cols).clamp(0.0, 1.0);
                let u_hi = ((gx + 2) as f32 * inv_cols).clamp(0.0, 1.0);
                let v_lo = ((gy - 1) as f32 * inv_rows).clamp(0.0, 1.0);
                let v_hi = ((gy + 2) as f32 * inv_rows).clamp(0.0, 1.0);

                let (mut min_u, mut max_u) = (f32::INFINITY, f32::NEG_INFINITY);
                let (mut min_v, mut max_v) = (f32::INFINITY, f32::NEG_INFINITY);
                let mut near_clipped = false;
                for &cu in &[u_lo, u_hi] {
                    for &cv in &[v_lo, v_hi] {
                        let ox = (cu * 2.0 - 1.0) * aspect - p0_x;
                        let oy = (cv * 2.0 - 1.0) - p0_y;
                        let world = center.add_scaled(u_axis, ox).add_scaled(v_axis, oy);
                        let depth = focal - world.z;
                        if depth <= 0.08 {
                            near_clipped = true;
                            break;
                        }
                        let su = (world.x * focal / (depth * aspect)) * 0.5 + 0.5;
                        let sv = (world.y * focal / depth) * 0.5 + 0.5;
                        min_u = min_u.min(su);
                        max_u = max_u.max(su);
                        min_v = min_v.min(sv);
                        max_v = max_v.max(sv);
                    }
                }
                let (aabb_u, aabb_v) = if near_clipped || !min_u.is_finite() || !min_v.is_finite() {
                    ((0.0, 1.0), (0.0, 1.0))
                } else {
                    ((min_u - 0.01, max_u + 0.01), (min_v - 0.01, max_v + 0.01))
                };
                if aabb_u.1 < 0.0 || aabb_u.0 > 1.0 || aabb_v.1 < 0.0 || aabb_v.0 > 1.0 {
                    continue;
                }

                shards.push(Shard3D {
                    gx,
                    gy,
                    pivot_xy: (p0_x, p0_y),
                    center,
                    u_axis,
                    v_axis,
                    normal,
                    local_t,
                    opacity,
                    aabb_u,
                    aabb_v,
                });
            }
        }

        Self {
            cols,
            rows,
            aspect,
            focal,
            light_n: Vec3::new(0.25, 0.40, 0.88).normalized(),
            sites,
            shards,
        }
    }

    #[inline]
    fn site(&self, gx: i32, gy: i32) -> Option<(f32, f32)> {
        if gx < 0 || gy < 0 || gx >= self.cols || gy >= self.rows {
            return None;
        }
        self.sites.get((gy * self.cols + gx) as usize).copied()
    }

    /// Returns `Some(edge_distance)` when `(px, py)` in grid space belongs to Voronoi cell `(gx, gy)`.
    #[inline]
    fn voronoi_edge_distance(&self, px: f32, py: f32, gx: i32, gy: i32) -> Option<f32> {
        if px < (gx - 1) as f32
            || px > (gx + 2) as f32
            || py < (gy - 1) as f32
            || py > (gy + 2) as f32
        {
            return None;
        }
        let (own_x, own_y) = self.site(gx, gy)?;
        let d_own = (px - own_x) * (px - own_x) + (py - own_y) * (py - own_y);

        let cx = (px.floor() as i32).clamp(0, self.cols - 1);
        let cy = (py.floor() as i32).clamp(0, self.rows - 1);
        let mut second_d2 = f32::INFINITY;

        for ny in (cy - 1).max(0)..=(cy + 1).min(self.rows - 1) {
            for nx in (cx - 1).max(0)..=(cx + 1).min(self.cols - 1) {
                if nx == gx && ny == gy {
                    continue;
                }
                if let Some((sx, sy)) = self.site(nx, ny) {
                    let d2 = (px - sx) * (px - sx) + (py - sy) * (py - sy);
                    if d2 < d_own {
                        return None;
                    }
                    if d2 < second_d2 {
                        second_d2 = d2;
                    }
                }
            }
        }

        Some((second_d2.sqrt() - d_own.sqrt()).max(0.0))
    }

    #[inline]
    fn shade_pixel(&self, u: f32, v: f32, from_img: &LinearFrame, to_img: &LinearFrame) -> Rgba32F {
        let cam_origin = Vec3::new(0.0, 0.0, self.focal);
        let ray_dir = Vec3::new((u * 2.0 - 1.0) * self.aspect, v * 2.0 - 1.0, -self.focal);
        let inv_aspect = safe_div_f32(1.0, self.aspect, 1.0);

        let mut best_t = f32::INFINITY;
        let mut best_hit: Option<(f32, f32, f32, f32, f32)> = None;

        for shard in &self.shards {
            if u < shard.aabb_u.0 || u > shard.aabb_u.1 || v < shard.aabb_v.0 || v > shard.aabb_v.1
            {
                continue;
            }
            let denom = shard.normal.dot(ray_dir);
            if !denom.is_finite() || denom.abs() < 1e-5 {
                continue;
            }
            let t = shard.center.sub(cam_origin).dot(shard.normal) / denom;
            if t <= 0.0 || t >= best_t || !t.is_finite() {
                continue;
            }
            let hit = cam_origin.add_scaled(ray_dir, t);
            let rel = hit.sub(shard.center);
            let ox = shard.pivot_xy.0 + rel.dot(shard.u_axis);
            let oy = shard.pivot_xy.1 + rel.dot(shard.v_axis);
            let orig_u = (ox * inv_aspect) * 0.5 + 0.5;
            let orig_v = oy * 0.5 + 0.5;
            if !(0.0..=1.0).contains(&orig_u) || !(0.0..=1.0).contains(&orig_v) {
                continue;
            }

            let px = orig_u * self.cols as f32;
            let py = orig_v * self.rows as f32;
            let Some(edge_dist) = self.voronoi_edge_distance(px, py, shard.gx, shard.gy) else {
                continue;
            };

            let facing = if denom < 0.0 {
                shard.normal
            } else {
                Vec3::new(-shard.normal.x, -shard.normal.y, -shard.normal.z)
            };
            let back_dim = if denom < 0.0 { 1.0 } else { 0.82 };
            let ndl = safe_clamp_f32(facing.dot(self.light_n), 0.25, 1.0);
            let shade = (0.65 + 0.35 * ndl) * back_dim;
            let bevel = if edge_dist < 0.06 {
                (1.0 - edge_dist / 0.06) * 0.35 * shard.local_t
            } else {
                0.0
            };

            best_t = t;
            best_hit = Some((orig_u, orig_v, shade, bevel, shard.opacity));
        }

        let bg = to_img.sample_bilinear(u, v, true);
        let Some((ou, ov, shade, bevel, opacity)) = best_hit else {
            return bg;
        };

        let sample = from_img.sample_bilinear(ou, ov, true);
        let fg = Rgba32F::new(
            sanitize_f32(sample.r * shade + bevel, 0.0).max(0.0),
            sanitize_f32(sample.g * shade + bevel, 0.0).max(0.0),
            sanitize_f32(sample.b * shade + bevel, 0.0).max(0.0),
            safe_clamp_f32(sample.a * opacity, 0.0, 1.0),
        );
        // Porter-Duff source-over compositing in premultiplied linear light.
        let fg_p = fg.premultiply();
        let bg_p = bg.premultiply();
        let inv_a = 1.0 - fg_p.a;
        Rgba32F::new(
            fg_p.r + bg_p.r * inv_a,
            fg_p.g + bg_p.g * inv_a,
            fg_p.b + bg_p.b * inv_a,
            fg_p.a + bg_p.a * inv_a,
        )
        .unpremultiply()
    }
}

/// Deterministic 3D Voronoi shard explosion transition revealing `SourceTo` behind flying pieces.
#[derive(Debug, Default)]
pub struct VoronoiFractureTransition;

impl EffectPlugin for VoronoiFractureTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: VORONOI_FRACTURE_ID.to_owned(),
            label: "Bulldog Voronoi Fracture".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description: "Breaks the outgoing frame into deterministic 3D Voronoi shards that tumble outward under gravity to reveal the incoming clip.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress from outgoing (0.0) to incoming (1.0)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "pieces",
                    "Pieces",
                    "Approximate number of Voronoi fracture shards",
                    24,
                    4,
                    64,
                ),
                ParamDescriptor::point2d(
                    "impact",
                    "Impact Point",
                    "Normalized point where the fracture shockwave originates",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "force",
                    "Blast Force",
                    "Outward radial velocity of the shards",
                    1.2,
                    0.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "spin",
                    "Spin",
                    "Maximum 3D tumble rotation of shards in degrees",
                    240.0,
                    0.0,
                    720.0,
                ),
                ParamDescriptor::double(
                    "gravity",
                    "Gravity",
                    "Downward gravitational acceleration applied to flying shards",
                    1.6,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed selecting shard geometry and tumble axes",
                    42,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let p = params.get_double("Transition", 0.0, 0.0, 1.0);
        if p <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if p >= 1.0 - 1e-6 {
            Some(IdentityClip::SourceTo)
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
        let Some(from_img) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to_img) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };
        let progress = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        if progress <= 1e-6 {
            return output.copy_from(from_img);
        }
        if progress >= 1.0 - 1e-6 {
            return output.copy_from(to_img);
        }

        let width = from_img.width();
        let height = from_img.height();
        output.resize_clear(width, height)?;

        let scene = FractureScene::build(params, width, height);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                *o = scene.shade_pixel(u, v, from_img, to_img);
            }
        })
    }
}
