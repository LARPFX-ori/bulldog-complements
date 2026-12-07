//! Shared pinhole-camera 3D quad projection and shading engine for **Bulldog 3D Transitions**.

use core::ops::Sub;

use bulldog_core::{
    AbortCheck, CoreResult, LinearFrame, Rgba32F, render_rows_parallel, safe_clamp_f32,
    safe_div_f32,
};

/// 3D vector in camera-relative right-handed coordinates (`+X` right, `+Y` up, `+Z` toward viewer).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    /// Constructs a 3D vector.
    #[inline]
    #[must_use]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    /// Dot product `self · other`.
    #[inline]
    #[must_use]
    pub fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    /// Cross product `self × other`.
    #[inline]
    #[must_use]
    pub fn cross(self, other: Self) -> Self {
        Self::new(
            self.y * other.z - self.z * other.y,
            self.z * other.x - self.x * other.z,
            self.x * other.y - self.y * other.x,
        )
    }

    /// Returns `self + other * s`.
    #[inline]
    #[must_use]
    pub fn add_scaled(self, other: Self, s: f32) -> Self {
        Self::new(
            self.x + other.x * s,
            self.y + other.y * s,
            self.z + other.z * s,
        )
    }

    /// Unit-length direction, falling back to `+Z` for degenerate zero vectors.
    #[inline]
    #[must_use]
    pub fn normalized(self) -> Self {
        let len = self.dot(self).sqrt();
        if !len.is_finite() || len <= 1e-6 {
            Self::new(0.0, 0.0, 1.0)
        } else {
            Self::new(self.x / len, self.y / len, self.z / len)
        }
    }

    /// Rotates around the camera-relative `+Y` axis by `angle` radians.
    #[inline]
    #[must_use]
    pub fn rot_y(self, angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::new(self.x * c + self.z * s, self.y, -self.x * s + self.z * c)
    }

    /// Rotates around the camera-relative `+X` axis by `angle` radians.
    #[inline]
    #[must_use]
    pub fn rot_x(self, angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::new(self.x, self.y * c - self.z * s, self.y * s + self.z * c)
    }

    /// Rotates around an arbitrary unit axis using Rodrigues' rotation formula.
    #[inline]
    #[must_use]
    pub fn rot_axis(self, unit_axis: Self, angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        let k_cross_v = unit_axis.cross(self);
        let k_dot_v = unit_axis.dot(self);
        let one_minus_c = 1.0 - c;
        Self::new(
            self.x * c + k_cross_v.x * s + unit_axis.x * k_dot_v * one_minus_c,
            self.y * c + k_cross_v.y * s + unit_axis.y * k_dot_v * one_minus_c,
            self.z * c + k_cross_v.z * s + unit_axis.z * k_dot_v * one_minus_c,
        )
    }
}

impl Sub for Vec3 {
    type Output = Self;

    #[inline]
    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }
}

/// Pinhole camera positioned along `+Z` looking toward `-Z`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PinholeCamera {
    pub origin: Vec3,
    pub focal: f32,
}

impl PinholeCamera {
    /// Creates a pinhole camera where a unit quad `[-1, 1]^2` at `z = plane_z` fills the viewport.
    #[inline]
    #[must_use]
    pub fn from_perspective(perspective: f32, plane_z: f32) -> Self {
        let focal = safe_div_f32(1.0, perspective, 1.8);
        Self {
            origin: Vec3::new(0.0, 0.0, focal + plane_z),
            focal,
        }
    }

    /// Unnormalized primary ray direction for normalized screen coordinates `sx, sy in [-1, 1]`.
    #[inline]
    #[must_use]
    pub const fn ray_dir(self, sx: f32, sy: f32) -> Vec3 {
        Vec3::new(sx, sy, -self.focal)
    }
}

/// Which clip supplies texture samples for a [`Quad3D`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipSource {
    From,
    To,
}

/// Textured 3D planar quad defined by its center, half-extent basis vectors, outward normal,
/// and source UV sub-rectangle `[u0, v0, u1, v1]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quad3D {
    pub center: Vec3,
    pub u_axis: Vec3,
    pub v_axis: Vec3,
    pub normal: Vec3,
    pub uv_rect: [f32; 4],
    pub source: ClipSource,
    pub shade: f32,
}

impl Quad3D {
    /// Creates a full-frame quad mapping `[0, 1]^2` of `source`.
    #[inline]
    #[must_use]
    pub const fn full_frame(
        center: Vec3,
        u_axis: Vec3,
        v_axis: Vec3,
        normal: Vec3,
        source: ClipSource,
        shade: f32,
    ) -> Self {
        Self {
            center,
            u_axis,
            v_axis,
            normal,
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            source,
            shade,
        }
    }

    /// Creates a quad mapping a sub-rectangle `[u0, v0, u1, v1]` of `source`.
    #[inline]
    #[must_use]
    pub const fn sub_rect(
        center: Vec3,
        u_axis: Vec3,
        v_axis: Vec3,
        normal: Vec3,
        uv_rect: [f32; 4],
        source: ClipSource,
        shade: f32,
    ) -> Self {
        Self {
            center,
            u_axis,
            v_axis,
            normal,
            uv_rect,
            source,
            shade,
        }
    }

    /// Intersects a camera ray with the front side of this quad, returning `(depth_t, u, v)`.
    #[inline]
    #[must_use]
    pub fn intersect_ray(&self, origin: Vec3, dir: Vec3) -> Option<(f32, f32, f32)> {
        let denom = self.normal.dot(dir);
        // Backface cull & grazing-angle guard
        if !denom.is_finite() || denom >= -1e-5 {
            return None;
        }
        let t = (self.center - origin).dot(self.normal) / denom;
        if t <= 0.0 || !t.is_finite() {
            return None;
        }
        let hit = origin.add_scaled(dir, t);
        let rel = hit - self.center;
        let u_len2 = self.u_axis.dot(self.u_axis);
        let v_len2 = self.v_axis.dot(self.v_axis);
        let lu = safe_div_f32(rel.dot(self.u_axis), u_len2, 2.0) * 0.5 + 0.5;
        let lv = safe_div_f32(rel.dot(self.v_axis), v_len2, 2.0) * 0.5 + 0.5;
        if (0.0..=1.0).contains(&lu) && (0.0..=1.0).contains(&lv) {
            let [u0, v0, u1, v1] = self.uv_rect;
            Some((t, u0 + lu * (u1 - u0), v0 + lv * (v1 - v0)))
        } else {
            None
        }
    }

    /// Conservative projected 2D NDC bounding box `[min_x, min_y, max_x, max_y]` for culling.
    #[inline]
    #[must_use]
    pub fn projected_ndc_bounds(&self, cam: PinholeCamera) -> [f32; 4] {
        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
        for &su in &[-1.0_f32, 1.0] {
            for &sv in &[-1.0_f32, 1.0] {
                let corner = self
                    .center
                    .add_scaled(self.u_axis, su)
                    .add_scaled(self.v_axis, sv);
                let depth = cam.origin.z - corner.z;
                if !depth.is_finite() || depth <= 0.05 {
                    return [-1.0, -1.0, 1.0, 1.0];
                }
                let px = (corner.x - cam.origin.x) * cam.focal / depth;
                let py = (corner.y - cam.origin.y) * cam.focal / depth;
                min_x = min_x.min(px);
                max_x = max_x.max(px);
                min_y = min_y.min(py);
                max_y = max_y.max(py);
            }
        }
        if !min_x.is_finite() || !min_y.is_finite() {
            [-1.0, -1.0, 1.0, 1.0]
        } else {
            [min_x - 0.005, min_y - 0.005, max_x + 0.005, max_y + 0.005]
        }
    }
}

/// Appends the front (`From`) and back (`To`) quads for one sub-rectangle flipping 180 degrees
/// around its own center along `unit_axis`.
pub fn push_flip_tile(
    out: &mut Vec<Quad3D>,
    uv_rect: [f32; 4],
    unit_axis: Vec3,
    sign: f32,
    local_progress: f32,
    pull_back: f32,
    lighting: f32,
) {
    let [u0, v0, u1, v1] = uv_rect;
    let cx = (u0 + u1) - 1.0;
    let cy = (v0 + v1) - 1.0;
    let hw = u1 - u0;
    let hh = v1 - v0;

    let eased = smoothstep_cubic(local_progress);
    let front_angle = eased * core::f32::consts::PI * sign;
    let back_angle = (eased - 1.0) * core::f32::consts::PI * sign;
    let center = Vec3::new(cx, cy, -pull_back * (eased * core::f32::consts::PI).sin());

    let ex = Vec3::new(hw, 0.0, 0.0);
    let ey = Vec3::new(0.0, hh, 0.0);
    let ez = Vec3::new(0.0, 0.0, 1.0);

    let front_n = ez.rot_axis(unit_axis, front_angle);
    out.push(Quad3D::sub_rect(
        center,
        ex.rot_axis(unit_axis, front_angle),
        ey.rot_axis(unit_axis, front_angle),
        front_n,
        uv_rect,
        ClipSource::From,
        directional_shade(front_n, lighting),
    ));

    let back_n = ez.rot_axis(unit_axis, back_angle);
    out.push(Quad3D::sub_rect(
        center,
        ex.rot_axis(unit_axis, back_angle),
        ey.rot_axis(unit_axis, back_angle),
        back_n,
        uv_rect,
        ClipSource::To,
        directional_shade(back_n, lighting),
    ));
}

/// Cubic Hermite smoothstep easing in `[0.0, 1.0]`.
#[inline]
#[must_use]
pub fn smoothstep_cubic(t: f32) -> f32 {
    let c = safe_clamp_f32(t, 0.0, 1.0);
    c * c * (3.0 - 2.0 * c)
}

/// Directional Lambert shading factor for an angled 3D face normal.
#[inline]
#[must_use]
pub fn directional_shade(normal: Vec3, lighting: f32) -> f32 {
    let light_n = Vec3::new(0.25, 0.35, 0.90).normalized();
    let ndl = safe_clamp_f32(normal.normalized().dot(light_n), 0.15, 1.0);
    1.0 - safe_clamp_f32(lighting, 0.0, 1.0) * (1.0 - ndl)
}

/// Renders a set of 3D textured quads sorted per pixel by nearest positive ray depth.
pub fn render_quads(
    quads: &[Quad3D],
    cam: PinholeCamera,
    from_img: &LinearFrame,
    to_img: &LinearFrame,
    output: &mut LinearFrame,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    let width = output.width();
    let height = output.height();
    let inv_w = safe_div_f32(1.0, width as f32, 1.0);
    let inv_h = safe_div_f32(1.0, height as f32, 1.0);

    // Precompute projected 2D NDC bounding boxes once per frame to accelerate multi-tile scenes.
    let culled: Vec<(Quad3D, [f32; 4])> = quads
        .iter()
        .filter_map(|&q| {
            let b = q.projected_ndc_bounds(cam);
            if b[2] < -1.0 || b[0] > 1.0 || b[3] < -1.0 || b[1] > 1.0 {
                None
            } else {
                Some((q, b))
            }
        })
        .collect();

    render_rows_parallel(output, abort, |y, out_row| {
        let sy = ((y as f32 + 0.5) * inv_h) * 2.0 - 1.0;
        for (x, out_px) in out_row.iter_mut().enumerate() {
            let sx = ((x as f32 + 0.5) * inv_w) * 2.0 - 1.0;
            let ray_dir = cam.ray_dir(sx, sy);

            let mut best: Option<(f32, f32, f32, ClipSource, f32)> = None;
            for &(quad, bounds) in &culled {
                if sx < bounds[0] || sx > bounds[2] || sy < bounds[1] || sy > bounds[3] {
                    continue;
                }
                if let Some((t, u, v)) = quad.intersect_ray(cam.origin, ray_dir)
                    && best.is_none_or(|(best_t, ..)| t < best_t)
                {
                    best = Some((t, u, v, quad.source, quad.shade));
                }
            }

            *out_px = match best {
                Some((_, u, v, ClipSource::From, shade)) => {
                    from_img.sample_bilinear(u, v, true).scale_rgb(shade)
                }
                Some((_, u, v, ClipSource::To, shade)) => {
                    to_img.sample_bilinear(u, v, true).scale_rgb(shade)
                }
                None => Rgba32F::TRANSPARENT,
            };
        }
    })
}
