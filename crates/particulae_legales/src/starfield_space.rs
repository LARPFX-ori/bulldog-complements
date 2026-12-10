//! **Bulldog Starfield Space** — Zero-input OpenFX Media Generator (`OfxImageEffectContextGenerator`)
//! synthesizing a deterministic 3D parallax starfield with warp-speed streaks, twinkle, and
//! soft linear nebula clouds around a movable vanishing point.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreResult, DeterministicRng, EffectContext, EffectDescriptor, EffectPlugin,
    HandleShape, LinearFrame, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, hash_2d, render_rows_parallel, safe_clamp_f32, safe_div_f32,
    sanitize_f64,
};

/// OpenFX identifier for the Particulae Legales Starfield Space media generator.
pub const STARFIELD_SPACE_ID: &str =
    "br.com.bulldog.complements.particulae_legales.starfield_space";

const MAX_STARS: usize = 240;

#[derive(Clone, Copy)]
struct StarSeg {
    ax: f32,
    ay: f32,
    abx: f32,
    aby: f32,
    inv_len2: f32,
    radius: f32,
    r: f32,
    g: f32,
    b: f32,
}

#[inline]
fn value_noise(x: f32, y: f32, seed: u64) -> f32 {
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let fx = x - (xi as f32);
    let fy = y - (yi as f32);
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);
    let a = hash_2d(xi, yi, 0, seed);
    let b = hash_2d(xi.wrapping_add(1), yi, 0, seed);
    let c = hash_2d(xi, yi.wrapping_add(1), 0, seed);
    let d = hash_2d(xi.wrapping_add(1), yi.wrapping_add(1), 0, seed);
    let top = a + (b - a) * ux;
    let bot = c + (d - c) * ux;
    top + (bot - top) * uy
}

/// Zero-input 3D parallax starfield and space nebula Media Generator.
#[derive(Debug, Default)]
pub struct StarfieldSpaceGenerator;

impl EffectPlugin for StarfieldSpaceGenerator {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: STARFIELD_SPACE_ID.to_owned(),
            label: "Bulldog Starfield Space".to_owned(),
            grouping: "Bulldog Generators".to_owned(),
            description: "Zero-input 3D parallax starfield and space nebula generator with movable vanishing point, warp-speed streaks, and twinkling star temperature tints."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Generator,
            params: vec![
                ParamDescriptor::point2d(
                    "center",
                    "Vanishing Point",
                    "Normalized 2D flight vanishing center for the 3D starfield",
                    [0.5, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::int(
                    "star_count",
                    "Star Count",
                    "Number of deterministic 3D parallax stars",
                    160,
                    16,
                    MAX_STARS as i32,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Travel Speed",
                    "Forward camera travel velocity through the 3D star volume",
                    0.45,
                    -3.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "warp_streak",
                    "Warp Streak Length",
                    "Motion-streak elongation along radial travel vectors (0 = crisp points)",
                    0.22,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "star_size",
                    "Star Size",
                    "Base apparent radius of close stars normalized to frame height",
                    0.0045,
                    0.001,
                    0.018,
                ),
                ParamDescriptor::double(
                    "twinkle",
                    "Twinkle",
                    "Subtle scintillation amplitude across frames",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "nebula_amount",
                    "Nebula Cloud Amount",
                    "Soft volumetric fBm nebula backdrop intensity",
                    0.35,
                    0.0,
                    1.5,
                ),
                ParamDescriptor::rgba(
                    "nebula_color",
                    "Nebula Color",
                    "Linear RGBA tint of the soft deep-space nebula clouds",
                    [0.14, 0.28, 0.68, 1.0],
                ),
                ParamDescriptor::rgba(
                    "bg_color",
                    "Space Background",
                    "Linear RGBA deep space backdrop color (set alpha 0 for transparent star overlay)",
                    [0.006, 0.008, 0.018, 1.0],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic random seed for star positions and nebula layout",
                    707,
                    0,
                    999_999,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Master Opacity",
                    "Master output alpha multiplier",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec {
            handles: vec![
                OverlayHandle::new("center", "Vanishing Point")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.35, 0.85, 1.0, 1.0]),
            ],
            segments: Vec::new(),
            closed_loop: false,
        })
    }

    fn render(
        &self,
        _inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        _pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let width = ctx.bounds.width();
        let height = ctx.bounds.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let center = params.get_point2d("center", [0.5, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let star_count =
            (params.get_int("star_count", 160, 16, MAX_STARS as i32) as usize).min(MAX_STARS);
        let speed = params.get_double("speed", 0.45, -3.0, 3.0) as f32;
        let warp = params.get_double("warp_streak", 0.22, 0.0, 1.0) as f32;
        let star_size = params.get_double("star_size", 0.0045, 0.001, 0.018) as f32;
        let twinkle = params.get_double("twinkle", 0.35, 0.0, 1.0) as f32;
        let nebula = params.get_double("nebula_amount", 0.35, 0.0, 1.5) as f32;
        let neb_col = params.get_rgba("nebula_color", [0.14, 0.28, 0.68, 1.0]);
        let bg_col = params.get_rgba("bg_color", [0.006, 0.008, 0.018, 1.0]);
        let seed = params.get_int("seed", 707, 0, 999_999) as u64;
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;

        let t = (sanitize_f64(ctx.frame_time, 0.0) / 24.0) as f32;
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        let mut rng = DeterministicRng::new(0, seed, 0x57A4_F1E1_D001);
        let mut stars: Vec<StarSeg> = Vec::with_capacity(star_count);

        for i in 0..star_count {
            let sx = (rng.next_f32() * 2.0 - 1.0) * aspect * 1.15;
            let sy = (rng.next_f32() * 2.0 - 1.0) * 1.15;
            let z0 = rng.next_f32();
            let temp = rng.next_f32();
            let phase = rng.next_f32() * TAU + (i as f32) * 0.37;

            let z = (z0 - t * speed * 0.35).rem_euclid(1.0).max(0.04);
            let z_prev = (z + speed.abs() * warp * 0.08).min(1.05);

            let inv_z = 0.35 / z;
            let inv_z_prev = 0.35 / z_prev;
            let ax = sx * inv_z;
            let ay = sy * inv_z;
            let bx = sx * inv_z_prev;
            let by = sy * inv_z_prev;

            // Skip stars far outside viewport bounds.
            if ax.abs() > aspect * 1.35 && bx.abs() > aspect * 1.35 {
                continue;
            }
            if ay.abs() > 1.35 && by.abs() > 1.35 {
                continue;
            }

            let abx = bx - ax;
            let aby = by - ay;
            let len2 = abx * abx + aby * aby;
            let inv_len2 = if len2 > 1e-8 { 1.0 / len2 } else { 0.0 };

            let depth_bright = safe_clamp_f32((1.0 - z) * 1.35, 0.0, 1.0);
            let scint = 1.0 - twinkle * 0.45 * (0.5 + 0.5 * (t * 7.5 + phase).sin());
            let lum = (0.35 + 1.65 * depth_bright * depth_bright) * scint;

            // Blue-white -> pure white -> warm amber star temperature tint.
            let (tr, tg, tb) = if temp < 0.33 {
                (0.75, 0.88, 1.0)
            } else if temp < 0.72 {
                (1.0, 0.99, 0.96)
            } else {
                (1.0, 0.82, 0.58)
            };

            let radius = star_size * (0.45 + 1.15 * depth_bright);
            stars.push(StarSeg {
                ax,
                ay,
                abx,
                aby,
                inv_len2,
                radius,
                r: tr * lum,
                g: tg * lum,
                b: tb * lum,
            });
        }

        render_rows_parallel(output, ctx.abort, |y, row| {
            let v = (y as f32 + 0.5) * inv_h;
            let py = v - center[1];
            for (x, px_out) in row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let px = (u - center[0]) * aspect;

                let mut r = bg_col[0];
                let mut g = bg_col[1];
                let mut b = bg_col[2];
                let mut a = bg_col[3];

                if nebula > 1e-5 {
                    let n1 = value_noise(px * 2.2 + 3.1, py * 2.2 - 1.7, seed);
                    let n2 = value_noise(px * 4.8 - 2.3, py * 4.8 + 5.4, seed.wrapping_add(59));
                    let cloud = safe_clamp_f32((n1 * 0.65 + n2 * 0.35 - 0.38) * 1.9, 0.0, 1.0);
                    let c2 = cloud * cloud * nebula;
                    r += neb_col[0] * c2;
                    g += neb_col[1] * c2;
                    b += neb_col[2] * c2;
                    a = (a + c2 * neb_col[3] * 0.5).min(1.0);
                }

                for star in &stars {
                    let dx = px - star.ax;
                    let dy = py - star.ay;
                    let max_r = star.radius * 3.5;
                    if dx.abs() > max_r + star.abx.abs() || dy.abs() > max_r + star.aby.abs() {
                        continue;
                    }
                    let proj = if star.inv_len2 > 0.0 {
                        safe_clamp_f32((dx * star.abx + dy * star.aby) * star.inv_len2, 0.0, 1.0)
                    } else {
                        0.0
                    };
                    let cx = dx - star.abx * proj;
                    let cy = dy - star.aby * proj;
                    let d2 = cx * cx + cy * cy;
                    let r2 = (star.radius * star.radius).max(1e-8);
                    let falloff = (-d2 / (r2 * 1.4)).exp();
                    if falloff > 1e-4 {
                        r += star.r * falloff;
                        g += star.g * falloff;
                        b += star.b * falloff;
                        a = (a + falloff).min(1.0);
                    }
                }

                *px_out = Rgba32F::new(
                    r.max(0.0),
                    g.max(0.0),
                    b.max(0.0),
                    safe_clamp_f32(a * opacity, 0.0, 1.0),
                );
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bulldog_core::{BackendKind, ColorSpace, NeverAbort, PreMultiplication, RectD, RectI};

    #[test]
    fn starfield_space_renders_stars_and_moves_across_frames() {
        let plugin = StarfieldSpaceGenerator;
        let desc = plugin.descriptor();
        assert_eq!(desc.context, EffectContext::Generator);
        let params = ParamSet::defaults_from(&desc.params);
        let mut pool = BufferPool::new();
        let make_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 80, 45),
            rod: RectD::new(0.0, 0.0, 80.0, 45.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };

        let mut f0 = LinearFrame::try_new(1, 1).expect("frame");
        let mut f20 = LinearFrame::try_new(1, 1).expect("frame");
        plugin
            .render(
                &RenderInputs::generator(),
                &mut f0,
                &params,
                &make_ctx(0.0),
                &mut pool,
            )
            .expect("frame 0");
        plugin
            .render(
                &RenderInputs::generator(),
                &mut f20,
                &params,
                &make_ctx(20.0),
                &mut pool,
            )
            .expect("frame 20");
        assert_ne!(f0.pixels(), f20.pixels());
        assert!(f0.pixels().iter().any(|p| p.r > 0.25));
    }
}
