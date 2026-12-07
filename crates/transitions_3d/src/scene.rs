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

/// Textured 3D planar quad defined by its center, half-extent basis vectors, and outward normal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quad3D {
    pub center: Vec3,
    pub u_axis: Vec3,
    pub v_axis: Vec3,
    pub normal: Vec3,
    pub source: ClipSource,
    pub shade: f32,
}

impl Quad3D {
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
        let u = safe_div_f32(rel.dot(self.u_axis), u_len2, 2.0) * 0.5 + 0.5;
        let v = safe_div_f32(rel.dot(self.v_axis), v_len2, 2.0) * 0.5 + 0.5;
        if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
            Some((t, u, v))
        } else {
            None
        }
    }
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

    render_rows_parallel(output, abort, |y, out_row| {
        let sy = ((y as f32 + 0.5) * inv_h) * 2.0 - 1.0;
        for (x, out_px) in out_row.iter_mut().enumerate() {
            let sx = ((x as f32 + 0.5) * inv_w) * 2.0 - 1.0;
            let ray_dir = cam.ray_dir(sx, sy);

            let mut best: Option<(f32, f32, f32, ClipSource, f32)> = None;
            for quad in quads {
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
