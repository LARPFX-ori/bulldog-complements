//! **Bulldog 3D Surface** — True 3D plane, cylinder, sphere, and wave surface filter
//! with perspective camera projection, specular directional lighting, and interactive
//! pivot/light viewport handles (`AGENTS.md` §0, §3.2).

use core::f32::consts::PI;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Glass Brokers 3D Surface filter.
pub const SURFACE_3D_ID: &str = "br.com.bulldog.complements.glass_brokers.surface_3d";

const SHAPE_MODES: [&str; 4] = ["Flat Plane", "Cylinder", "Sphere", "3D Wave"];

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
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }

    #[inline]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }

    #[inline]
    fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    #[inline]
    fn normalized(self) -> Self {
        let len = self.dot(self).sqrt();
        if !len.is_finite() || len <= 1e-6 {
            Self::new(0.0, 0.0, 1.0)
        } else {
            self.scale(1.0 / len)
        }
    }
}

/// 3x3 orthonormal Euler rotation matrix (`R = Rz * Ry * Rx`).
#[derive(Debug, Clone, Copy)]
struct Mat3 {
    r0: Vec3,
    r1: Vec3,
    r2: Vec3,
}

impl Mat3 {
    fn from_euler_deg(rx_deg: f32, ry_deg: f32, rz_deg: f32) -> Self {
        let (sx, cx) = rx_deg.to_radians().sin_cos();
        let (sy, cy) = ry_deg.to_radians().sin_cos();
        let (sz, cz) = rz_deg.to_radians().sin_cos();

        // R = Rz * Ry * Rx
        let r0 = Vec3::new(cz * cy, cz * sy * sx - sz * cx, cz * sy * cx + sz * sx);
        let r1 = Vec3::new(sz * cy, sz * sy * sx + cz * cx, sz * sy * cx - cz * sx);
        let r2 = Vec3::new(-sy, cy * sx, cy * cx);
        Self { r0, r1, r2 }
    }

    #[inline]
    fn mul_vec(self, v: Vec3) -> Vec3 {
        Vec3::new(self.r0.dot(v), self.r1.dot(v), self.r2.dot(v))
    }

    #[inline]
    fn mul_transpose(self, v: Vec3) -> Vec3 {
        Vec3::new(
            self.r0.x * v.x + self.r1.x * v.y + self.r2.x * v.z,
            self.r0.y * v.x + self.r1.y * v.y + self.r2.y * v.z,
            self.r0.z * v.x + self.r1.z * v.y + self.r2.z * v.z,
        )
    }
}

#[derive(Debug, Clone, Copy)]
struct SurfaceHit {
    t: f32,
    u: f32,
    v: f32,
    local_normal: Vec3,
}

#[derive(Debug, Clone, Copy)]
struct SurfaceConfig {
    shape: usize,
    aspect: f32,
    curvature: f32,
    wave_phase: f32,
    double_sided: bool,
}

#[inline]
fn wave_height(lx: f32, ly: f32, amp: f32, phase: f32) -> f32 {
    let freq = 2.0 * PI;
    amp * (lx * freq + phase).sin() * (ly * freq * 0.7 - phase * 0.5).cos()
}

#[inline]
fn wave_normal(lx: f32, ly: f32, amp: f32, phase: f32) -> Vec3 {
    let freq = 2.0 * PI;
    let sx = (lx * freq + phase).sin();
    let cx = (lx * freq + phase).cos();
    let sy = (ly * freq * 0.7 - phase * 0.5).sin();
    let cy = (ly * freq * 0.7 - phase * 0.5).cos();
    let dz_dx = amp * freq * cx * cy;
    let dz_dy = -amp * freq * 0.7 * sx * sy;
    Vec3::new(-dz_dx, -dz_dy, 1.0).normalized()
}

fn intersect_plane(orig: Vec3, dir: Vec3, cfg: SurfaceConfig) -> Option<SurfaceHit> {
    if dir.z.abs() <= 1e-6 {
        return None;
    }
    let t = -orig.z / dir.z;
    if t <= 1e-4 {
        return None;
    }
    if !cfg.double_sided && dir.z > 0.0 {
        return None;
    }
    let p = orig.add(dir.scale(t));
    let u = p.x / cfg.aspect + 0.5;
    let v = p.y + 0.5;
    if !(-0.02..=1.02).contains(&u) || !(-0.02..=1.02).contains(&v) {
        return None;
    }
    Some(SurfaceHit {
        t,
        u,
        v,
        local_normal: Vec3::new(0.0, 0.0, 1.0),
    })
}

fn intersect_cylinder(orig: Vec3, dir: Vec3, cfg: SurfaceConfig) -> Option<SurfaceHit> {
    if cfg.curvature <= 0.02 {
        return intersect_plane(orig, dir, cfg);
    }
    // Wrap horizontal span up to 240 deg (4*PI/3).
    let half_arc = cfg.curvature * (PI * 0.66);
    let radius = safe_div_f32(cfg.aspect * 0.5, half_arc.max(1e-3), 4.0);
    // Cylinder centered at (0, y, -radius), so front apex lies at z = 0.
    let oz = orig.z + radius;
    let a = dir.x * dir.x + dir.z * dir.z;
    if a <= 1e-8 {
        return None;
    }
    let b = 2.0 * (orig.x * dir.x + oz * dir.z);
    let c = orig.x * orig.x + oz * oz - radius * radius;
    let disc = b * b - 4.0 * a * c;
    if disc < 0.0 {
        return None;
    }
    let sq = disc.sqrt();
    let roots = [(-b - sq) / (2.0 * a), (-b + sq) / (2.0 * a)];

    let mut best: Option<SurfaceHit> = None;
    for t in roots {
        if t <= 1e-4 {
            continue;
        }
        let p = orig.add(dir.scale(t));
        let pz = p.z + radius;
        let theta = p.x.atan2(pz);
        let u = theta / (2.0 * half_arc) + 0.5;
        let v = p.y + 0.5;
        if !(-0.02..=1.02).contains(&u) || !(-0.02..=1.02).contains(&v) {
            continue;
        }
        let n = Vec3::new(p.x / radius, 0.0, pz / radius).normalized();
        if !cfg.double_sided && dir.dot(n) > 0.0 {
            continue;
        }
        if best.is_none_or(|cur| t < cur.t) {
            best = Some(SurfaceHit {
                t,
                u,
                v,
                local_normal: n,
            });
        }
    }
    best
}

fn intersect_sphere(orig: Vec3, dir: Vec3, cfg: SurfaceConfig) -> Option<SurfaceHit> {
    if cfg.curvature <= 0.02 {
        return intersect_plane(orig, dir, cfg);
    }
    let half_arc_v = cfg.curvature * (PI * 0.42);
    let radius = safe_div_f32(0.5, half_arc_v.max(1e-3), 4.0);
    let half_arc_u = (half_arc_v * cfg.aspect).min(PI * 0.85);
    let oz = orig.z + radius;

    let a = dir.dot(dir);
    if a <= 1e-8 {
        return None;
    }
    let b = 2.0 * (orig.x * dir.x + orig.y * dir.y + oz * dir.z);
    let c = orig.x * orig.x + orig.y * orig.y + oz * oz - radius * radius;
    let disc = b * b - 4.0 * a * c;
    if disc < 0.0 {
        return None;
    }
    let sq = disc.sqrt();
    let roots = [(-b - sq) / (2.0 * a), (-b + sq) / (2.0 * a)];

    let mut best: Option<SurfaceHit> = None;
    for t in roots {
        if t <= 1e-4 {
            continue;
        }
        let p = orig.add(dir.scale(t));
        let pz = p.z + radius;
        let n = Vec3::new(p.x / radius, p.y / radius, pz / radius).normalized();
        let lat = safe_clamp_f32(n.y, -1.0, 1.0).asin();
        let lon = n.x.atan2(n.z);
        let u = lon / (2.0 * half_arc_u) + 0.5;
        let v = lat / (2.0 * half_arc_v) + 0.5;
        if !(-0.02..=1.02).contains(&u) || !(-0.02..=1.02).contains(&v) {
            continue;
        }
        if !cfg.double_sided && dir.dot(n) > 0.0 {
            continue;
        }
        if best.is_none_or(|cur| t < cur.t) {
            best = Some(SurfaceHit {
                t,
                u,
                v,
                local_normal: n,
            });
        }
    }
    best
}

fn intersect_wave(orig: Vec3, dir: Vec3, cfg: SurfaceConfig) -> Option<SurfaceHit> {
    let amp = cfg.curvature * 0.16;
    if amp <= 1e-4 {
        return intersect_plane(orig, dir, cfg);
    }
    if dir.z.abs() <= 1e-5 {
        return None;
    }
    let t_a = (amp - orig.z) / dir.z;
    let t_b = (-amp - orig.z) / dir.z;
    let t_min = t_a.min(t_b).max(1e-4);
    let t_max = t_a.max(t_b);
    if t_max <= t_min {
        return None;
    }

    const STEPS: usize = 14;
    let dt = (t_max - t_min) / (STEPS as f32);
    let mut prev_t = t_min;
    let p0 = orig.add(dir.scale(prev_t));
    let mut prev_f = p0.z - wave_height(p0.x, p0.y, amp, cfg.wave_phase);

    for step in 1..=STEPS {
        let cur_t = t_min + dt * (step as f32);
        let p = orig.add(dir.scale(cur_t));
        let cur_f = p.z - wave_height(p.x, p.y, amp, cfg.wave_phase);
        if (prev_f >= 0.0 && cur_f <= 0.0) || (prev_f <= 0.0 && cur_f >= 0.0) {
            // Bounded bisection refinement for smooth surface intersection.
            let mut lo = prev_t;
            let mut hi = cur_t;
            let mut f_lo = prev_f;
            for _ in 0..5 {
                let mid = 0.5 * (lo + hi);
                let pm = orig.add(dir.scale(mid));
                let fm = pm.z - wave_height(pm.x, pm.y, amp, cfg.wave_phase);
                if (f_lo >= 0.0 && fm <= 0.0) || (f_lo <= 0.0 && fm >= 0.0) {
                    hi = mid;
                } else {
                    lo = mid;
                    f_lo = fm;
                }
            }
            let t_hit = 0.5 * (lo + hi);
            let ph = orig.add(dir.scale(t_hit));
            let u = ph.x / cfg.aspect + 0.5;
            let v = ph.y + 0.5;
            if (-0.02..=1.02).contains(&u) && (-0.02..=1.02).contains(&v) {
                let n = wave_normal(ph.x, ph.y, amp, cfg.wave_phase);
                if cfg.double_sided || dir.dot(n) <= 0.0 {
                    return Some(SurfaceHit {
                        t: t_hit,
                        u,
                        v,
                        local_normal: n,
                    });
                }
            }
        }
        prev_t = cur_t;
        prev_f = cur_f;
    }
    None
}

/// Resolution-independent 3D plane/cylinder/sphere/wave surface transform filter.
#[derive(Debug, Default)]
pub struct Surface3dEffect;

impl EffectPlugin for Surface3dEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SURFACE_3D_ID.to_owned(),
            label: "Bulldog 3D Surface".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description: "Transforms and bends video into 3D planes, cylinders, spheres, and animated waves with directional specular lighting.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "shape",
                    "Surface Shape",
                    "3D geometric surface mapped by the video clip",
                    0,
                    &SHAPE_MODES,
                ),
                ParamDescriptor::point2d(
                    "pos_xy",
                    "Position XY",
                    "Normalized 3D surface center position",
                    [0.5, 0.5],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::double(
                    "pos_z",
                    "Depth Z",
                    "Camera-space depth offset (negative pushes away, positive brings closer)",
                    0.0,
                    -2.5,
                    1.2,
                ),
                ParamDescriptor::double(
                    "rot_x",
                    "Rotate X (Pitch)",
                    "3D pitch rotation in degrees",
                    0.0,
                    -360.0,
                    360.0,
                ),
                ParamDescriptor::double(
                    "rot_y",
                    "Rotate Y (Yaw)",
                    "3D yaw rotation in degrees",
                    0.0,
                    -360.0,
                    360.0,
                ),
                ParamDescriptor::double(
                    "rot_z",
                    "Rotate Z (Roll)",
                    "3D roll rotation in degrees",
                    0.0,
                    -360.0,
                    360.0,
                ),
                ParamDescriptor::double(
                    "scale",
                    "Scale",
                    "Uniform 3D surface scale",
                    1.0,
                    0.1,
                    4.0,
                ),
                ParamDescriptor::double(
                    "curvature",
                    "Curvature / Wave",
                    "Bend intensity for Cylinder/Sphere or amplitude for 3D Wave",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "fov_deg",
                    "Camera FOV",
                    "Vertical perspective field of view in degrees",
                    45.0,
                    20.0,
                    110.0,
                ),
                ParamDescriptor::point2d(
                    "light_dir",
                    "Light Position",
                    "Normalized position of the directional 3D studio light",
                    [0.25, 0.80],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "lighting",
                    "Diffuse Lighting",
                    "Directional diffuse shading strength across the 3D surface",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "specular",
                    "Specular Gloss",
                    "Blinn-Phong specular highlight intensity",
                    0.25,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::boolean(
                    "double_sided",
                    "Double-Sided",
                    "Render the back face when rotated past 90 degrees",
                    true,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::segment(
            OverlayHandle::new("pos_xy", "3D Pivot")
                .with_shape(HandleShape::Crosshair)
                .with_color([0.95, 0.72, 0.18, 1.0]),
            OverlayHandle::new("light_dir", "Light")
                .with_shape(HandleShape::Circle)
                .with_color([1.0, 0.92, 0.45, 1.0]),
            [1.0, 0.85, 0.35, 0.65],
            true,
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let shape = params.get_choice("shape", 0, SHAPE_MODES.len() - 1);
        let pos = params.get_point2d("pos_xy", [0.5, 0.5], [-1.0, -1.0], [2.0, 2.0]);
        let pos_z = params.get_double("pos_z", 0.0, -2.5, 1.2);
        let rx = params.get_double("rot_x", 0.0, -360.0, 360.0);
        let ry = params.get_double("rot_y", 0.0, -360.0, 360.0);
        let rz = params.get_double("rot_z", 0.0, -360.0, 360.0);
        let scale = params.get_double("scale", 1.0, 0.1, 4.0);
        let lighting = params.get_double("lighting", 0.35, 0.0, 1.0);
        let specular = params.get_double("specular", 0.25, 0.0, 1.0);

        if shape == 0
            && (pos[0] - 0.5).abs() <= 1e-5
            && (pos[1] - 0.5).abs() <= 1e-5
            && pos_z.abs() <= 1e-5
            && rx.abs() <= 1e-5
            && ry.abs() <= 1e-5
            && rz.abs() <= 1e-5
            && (scale - 1.0).abs() <= 1e-5
            && lighting <= 1e-5
            && specular <= 1e-5
        {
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
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let shape = params.get_choice("shape", 0, SHAPE_MODES.len() - 1);
        let pos_xy = params.get_point2d("pos_xy", [0.5, 0.5], [-1.0, -1.0], [2.0, 2.0]);
        let pos_z = params.get_double("pos_z", 0.0, -2.5, 1.2) as f32;
        let rx = params.get_double("rot_x", 0.0, -360.0, 360.0) as f32;
        let ry = params.get_double("rot_y", 0.0, -360.0, 360.0) as f32;
        let rz = params.get_double("rot_z", 0.0, -360.0, 360.0) as f32;
        let scale = params.get_double("scale", 1.0, 0.1, 4.0) as f32;
        let curvature = params.get_double("curvature", 0.45, 0.0, 1.0) as f32;
        let fov_deg = params.get_double("fov_deg", 45.0, 20.0, 110.0) as f32;
        let light_xy = params.get_point2d("light_dir", [0.25, 0.80], [0.0, 0.0], [1.0, 1.0]);
        let lighting = params.get_double("lighting", 0.35, 0.0, 1.0) as f32;
        let specular = params.get_double("specular", 0.25, 0.0, 1.0) as f32;
        let double_sided = params.get_bool("double_sided", true);

        let aspect = safe_div_f32(width as f32, height as f32, 16.0 / 9.0);
        let half_tan = (fov_deg.to_radians() * 0.5).tan().max(0.1);
        let cam_dist = 0.5 / half_tan;

        let rot = Mat3::from_euler_deg(rx, ry, rz);
        let center_world = Vec3::new((pos_xy[0] - 0.5) * aspect, pos_xy[1] - 0.5, pos_z);
        let inv_scale = safe_div_f32(1.0, scale, 1.0);
        let light_world = Vec3::new(
            (light_xy[0] - 0.5) * 2.4 * aspect,
            (light_xy[1] - 0.5) * 2.4,
            1.4,
        )
        .normalized();

        let wave_phase = (ctx.frame_time as f32) * 0.14;
        let cfg = SurfaceConfig {
            shape,
            aspect,
            curvature,
            wave_phase,
            double_sided,
        };

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aa_u = 1.5 * inv_w;
        let aa_v = 1.5 * inv_h;

        let cam_origin = Vec3::new(0.0, 0.0, cam_dist);
        let local_orig = rot
            .mul_transpose(cam_origin.sub(center_world))
            .scale(inv_scale);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let sy = ((y as f32 + 0.5) * inv_h - 0.5) * 2.0 * half_tan;
            for (x, out_px) in out_row.iter_mut().enumerate() {
                let sx = ((x as f32 + 0.5) * inv_w - 0.5) * 2.0 * half_tan * aspect;
                let ray_world = Vec3::new(sx, sy, -1.0).normalized();
                let local_dir = rot.mul_transpose(ray_world).scale(inv_scale);

                let hit = match cfg.shape {
                    1 => intersect_cylinder(local_orig, local_dir, cfg),
                    2 => intersect_sphere(local_orig, local_dir, cfg),
                    3 => intersect_wave(local_orig, local_dir, cfg),
                    _ => intersect_plane(local_orig, local_dir, cfg),
                };

                let Some(hit) = hit else {
                    *out_px = Rgba32F::TRANSPARENT;
                    continue;
                };

                // Smooth edge alpha falloff on normalized UV bounds [0..1].
                let edge_u = safe_clamp_f32(hit.u.min(1.0 - hit.u) / aa_u, 0.0, 1.0);
                let edge_v = safe_clamp_f32(hit.v.min(1.0 - hit.v) / aa_v, 0.0, 1.0);
                let edge_alpha = edge_u * edge_v;
                if edge_alpha <= 1e-4 {
                    *out_px = Rgba32F::TRANSPARENT;
                    continue;
                }

                let sample = src.sample_bilinear(
                    safe_clamp_f32(hit.u, 0.0, 1.0),
                    safe_clamp_f32(hit.v, 0.0, 1.0),
                    true,
                );

                let mut world_n = rot.mul_vec(hit.local_normal).normalized();
                if world_n.dot(ray_world) > 0.0 {
                    world_n = world_n.scale(-1.0);
                }

                let view_dir = ray_world.scale(-1.0);
                let ndotl = world_n.dot(light_world).max(0.0);
                let shade = (1.0 - lighting) + lighting * (0.28 + 0.92 * ndotl);

                let half_vec = light_world.add(view_dir).normalized();
                let spec_term = world_n.dot(half_vec).max(0.0).powf(28.0) * specular * 0.85;

                let out_a = safe_clamp_f32(sample.a * edge_alpha, 0.0, 1.0);
                *out_px = Rgba32F::new(
                    (sample.r * shade + spec_term).max(0.0),
                    (sample.g * shade + spec_term).max(0.0),
                    (sample.b * shade + spec_term).max(0.0),
                    out_a,
                );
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

    fn mk_ctx(w: u32, h: u32, time: f64) -> RenderContext<'static> {
        RenderContext {
            frame_time: time,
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
    fn surface_3d_identity_and_all_four_shapes_render_deterministically() {
        let effect = Surface3dEffect;
        let desc = effect.descriptor();
        let mut id_params = ParamSet::defaults_from(&desc.params);
        id_params.insert("lighting", ParamValue::Double(0.0));
        id_params.insert("specular", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&id_params, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(64, 36).expect("alloc src");
        for y in 0..36u32 {
            for x in 0..64u32 {
                src.set_pixel(
                    x,
                    y,
                    Rgba32F::new(x as f32 / 63.0, y as f32 / 35.0, 0.5, 1.0),
                );
            }
        }
        let inputs = RenderInputs::single(&src);
        let ctx = mk_ctx(64, 36, 10.0);

        for shape in 0..SHAPE_MODES.len() {
            let mut p = ParamSet::defaults_from(&desc.params);
            p.insert("shape", ParamValue::Choice(shape));
            p.insert("rot_y", ParamValue::Double(28.0));
            p.insert("rot_x", ParamValue::Double(-14.0));
            p.insert("curvature", ParamValue::Double(0.65));

            let mut out_a = pool.acquire(1, 1).expect("alloc a");
            let mut out_b = pool.acquire(1, 1).expect("alloc b");
            effect
                .render(&inputs, &mut out_a, &p, &ctx, &mut pool)
                .expect("render a");
            effect
                .render(&inputs, &mut out_b, &p, &ctx, &mut pool)
                .expect("render b");

            assert_eq!(out_a, out_b, "shape {shape} must be deterministic");
            assert_ne!(out_a, src, "shape {shape} must transform source");
            assert!(
                out_a.pixels().iter().any(|px| px.a > 0.5),
                "shape {shape} should hit visible surface"
            );
            assert!(
                out_a.pixels().iter().any(|px| px.a < 0.05),
                "shape {shape} rotated 3D surface should expose alpha margin"
            );
            assert!(out_a.pixels().iter().all(|px| px.r.is_finite()
                && px.g.is_finite()
                && px.b.is_finite()
                && px.a.is_finite()));
        }
    }

    #[test]
    fn surface_3d_backface_culling_hides_rotated_plane_when_single_sided() {
        let effect = Surface3dEffect;
        let desc = effect.descriptor();
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).expect("alloc");
        src.pixels_mut().fill(Rgba32F::new(0.8, 0.4, 0.2, 1.0));

        let mut p = ParamSet::defaults_from(&desc.params);
        p.insert("rot_y", ParamValue::Double(180.0));
        p.insert("double_sided", ParamValue::Bool(false));

        let mut out = pool.acquire(1, 1).expect("out");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out,
                &p,
                &mk_ctx(32, 32, 0.0),
                &mut pool,
            )
            .expect("render");
        assert!(out.pixels().iter().all(|px| px.a <= 1e-5));
    }
}
