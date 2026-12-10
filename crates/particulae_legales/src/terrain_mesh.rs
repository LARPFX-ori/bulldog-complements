//! **Bulldog Terrain Mesh** — Procedural 3D perspective wireframe and shaded topography.
//!
//! Raymarches a deterministic multi-octave fBm 3D terrain heightfield in bounded steps,
//! rendering glowing anti-aliased wireframe grid lines, Lambertian ridge shading, and
//! exponential horizon depth fog in linear HDR light.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Particulae Legales Terrain Mesh generator.
pub const TERRAIN_MESH_ID: &str = "br.com.bulldog.complements.particulae_legales.terrain_mesh";

/// Hard upper bound on raymarch steps per pixel (§0.5).
const MAX_MARCH_STEPS: usize = 42;
/// Maximum terrain ray distance before horizon fog cutoff.
const MAX_RAY_DIST: f32 = 16.0;

/// Procedural 3D perspective heightfield wireframe and shaded terrain generator.
#[derive(Debug, Default)]
pub struct TerrainMeshEffect;

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = safe_clamp_f32(safe_div_f32(x - edge0, edge1 - edge0, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn value_noise_2d(u: f32, v: f32, seed: u64) -> f32 {
    let fx = u.floor();
    let fy = v.floor();
    let ix = safe_clamp_f32(fx, -1_000_000.0, 1_000_000.0) as i32;
    let iy = safe_clamp_f32(fy, -1_000_000.0, 1_000_000.0) as i32;
    let tx = smoothstep(0.0, 1.0, u - fx);
    let ty = smoothstep(0.0, 1.0, v - fy);

    let h00 = hash_2d(ix, iy, 0, seed);
    let h10 = hash_2d(ix.wrapping_add(1), iy, 0, seed);
    let h01 = hash_2d(ix, iy.wrapping_add(1), 0, seed);
    let h11 = hash_2d(ix.wrapping_add(1), iy.wrapping_add(1), 0, seed);

    let top = h00 + (h10 - h00) * tx;
    let bot = h01 + (h11 - h01) * tx;
    top + (bot - top) * ty
}

#[inline]
fn terrain_height(wx: f32, wz: f32, freq: f32, amp: f32, seed: u64) -> f32 {
    let sx = wx * freq;
    let sz = wz * freq;
    let n0 = value_noise_2d(sx, sz, seed);
    let n1 = value_noise_2d(sx * 2.04 + 5.7, sz * 2.04 - 8.3, seed.wrapping_add(37));
    let n2 = value_noise_2d(sx * 4.11 - 3.1, sz * 4.11 + 11.9, seed.wrapping_add(101));
    // Ridged + smooth blend gives crisp mountain crests and rolling valleys.
    let fbm = n0 * 0.58 + n1 * 0.28 + n2 * 0.14;
    let ridge = 1.0 - (fbm * 2.0 - 1.0).abs();
    (fbm * 0.65 + ridge * ridge * 0.35 - 0.35) * amp * 2.2
}

#[inline]
fn grid_line_coverage(coord: f32, density: f32, width_world: f32) -> f32 {
    let scaled = coord * density;
    let f = (scaled - scaled.floor() - 0.5).abs();
    let dist_to_line = (0.5 - f).max(0.0);
    let half_w = safe_clamp_f32(width_world * density, 0.025, 0.28);
    1.0 - smoothstep(half_w * 0.35, half_w, dist_to_line)
}

impl EffectPlugin for TerrainMeshEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: TERRAIN_MESH_ID.to_owned(),
            label: "Bulldog Terrain Mesh".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description: "Procedural 3D perspective heightfield wireframe and shaded topography with deterministic flyover motion, ridge lighting, and horizon depth fog."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "style",
                    "Render Style",
                    "Surface visualization style for the 3D heightfield",
                    2,
                    &["Neon Wireframe", "Shaded Topography", "Wire + Shaded"],
                ),
                ParamDescriptor::double(
                    "amplitude",
                    "Relief Amplitude",
                    "Vertical elevation height of procedural terrain ridges",
                    0.42,
                    0.0,
                    1.2,
                ),
                ParamDescriptor::double(
                    "frequency",
                    "Terrain Frequency",
                    "Spatial scale of procedural peaks and valleys",
                    0.85,
                    0.2,
                    4.0,
                ),
                ParamDescriptor::double(
                    "grid_density",
                    "Wireframe Density",
                    "Grid subdivisions per world unit for wireframe lines",
                    4.0,
                    1.0,
                    16.0,
                ),
                ParamDescriptor::double(
                    "camera_height",
                    "Camera Elevation",
                    "Camera height above the terrain plane",
                    0.95,
                    0.35,
                    2.4,
                ),
                ParamDescriptor::double(
                    "horizon",
                    "Horizon Level",
                    "Normalized vertical position of the horizon line",
                    0.64,
                    0.2,
                    0.92,
                ),
                ParamDescriptor::double(
                    "scroll_speed",
                    "Flyover Speed",
                    "Forward camera travel speed across frame time",
                    1.2,
                    -6.0,
                    6.0,
                ),
                ParamDescriptor::rgba(
                    "wire_color",
                    "Wireframe Color",
                    "Luminous color of the glowing 3D topography grid",
                    [0.16, 0.86, 1.0, 1.0],
                ),
                ParamDescriptor::rgba(
                    "surface_color",
                    "Surface Color",
                    "Shaded terrain polygon base tint",
                    [0.09, 0.16, 0.36, 1.0],
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Opacity",
                    "Master opacity of the terrain overlay (0.0 = bypass)",
                    0.92,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "blend_mode",
                    "Blend Mode",
                    "How the 3D terrain composites over the source image",
                    0,
                    &["Add", "Over Source", "Replace"],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Random Seed",
                    "Deterministic terrain seed",
                    42,
                    0,
                    9999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 0.92, 0.0, 1.0);
        let blend_mode = params.get_choice("blend_mode", 0, 3);
        if opacity <= 1e-6 && blend_mode != 2 {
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

        let opacity = params.get_double("opacity", 0.92, 0.0, 1.0) as f32;
        let blend_mode = params.get_choice("blend_mode", 0, 3);
        if opacity <= 1e-6 && blend_mode != 2 {
            return output.copy_from(src);
        }

        let style = params.get_choice("style", 2, 3);
        let amplitude = params.get_double("amplitude", 0.42, 0.0, 1.2) as f32;
        let frequency = params.get_double("frequency", 0.85, 0.2, 4.0) as f32;
        let grid_density = params.get_double("grid_density", 4.0, 1.0, 16.0) as f32;
        let cam_h = params.get_double("camera_height", 0.95, 0.35, 2.4) as f32;
        let horizon = params.get_double("horizon", 0.64, 0.2, 0.92) as f32;
        let scroll_speed = params.get_double("scroll_speed", 1.2, -6.0, 6.0) as f32;
        let wire_col = params.get_rgba("wire_color", [0.16, 0.86, 1.0, 1.0]);
        let surf_col = params.get_rgba("surface_color", [0.09, 0.16, 0.36, 1.0]);
        let seed = params.get_int("seed", 42, 0, 9999) as u64;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let wf = width as f32;
        let hf = height as f32;
        let aspect = safe_div_f32(wf, hf, 1.0);
        let inv_w = safe_div_f32(1.0, wf, 0.0);
        let inv_h = safe_div_f32(1.0, hf, 0.0);

        let t_sec = (sanitize_f64(ctx.frame_time, 0.0) / 24.0) as f32;
        let cam_z = t_sec * scroll_speed;
        let cam_y = cam_h + terrain_height(0.0, cam_z, frequency, amplitude, seed).max(0.0) * 0.35;

        // Directional key light illuminating mountain slopes.
        let lx = 0.45_f32;
        let ly = 0.78_f32;
        let lz = -0.43_f32;
        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            // Ray vertical pitch relative to horizon (downward below horizon).
            let ray_y = (v - horizon) * 1.15;

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let base = sp.sanitized();

                let ray_x = (u - 0.5) * aspect * 1.25;
                let ray_z = 1.0_f32;
                let inv_len = safe_div_f32(
                    1.0,
                    (ray_x * ray_x + ray_y * ray_y + ray_z * ray_z).sqrt(),
                    1.0,
                );
                let dx = ray_x * inv_len;
                let dy = ray_y * inv_len;
                let dz = ray_z * inv_len;

                let mut hit = false;
                let mut t_hit = 0.0_f32;
                let mut prev_t = 0.25_f32;
                let mut prev_diff = 1.0_f32;

                // Skip rays aimed steeply above the maximum possible ridge height.
                if dy < 0.28 {
                    let mut dist = 0.25_f32;
                    for _ in 0..MAX_MARCH_STEPS {
                        let px = dx * dist;
                        let py = cam_y + dy * dist;
                        let pz = cam_z + dz * dist;
                        let h = terrain_height(px, pz, frequency, amplitude, seed);
                        let diff = py - h;
                        if diff <= 0.0 {
                            // 3-step binary refinement for crisp ridge silhouettes.
                            let mut lo = prev_t;
                            let mut hi = dist;
                            if prev_diff > 0.0 {
                                for _ in 0..3 {
                                    let mid = 0.5 * (lo + hi);
                                    let mh = terrain_height(
                                        dx * mid,
                                        cam_z + dz * mid,
                                        frequency,
                                        amplitude,
                                        seed,
                                    );
                                    if cam_y + dy * mid - mh > 0.0 {
                                        lo = mid;
                                    } else {
                                        hi = mid;
                                    }
                                }
                            }
                            t_hit = 0.5 * (lo + hi);
                            hit = true;
                            break;
                        }
                        prev_t = dist;
                        prev_diff = diff;
                        dist += (diff * 0.42).max(0.08 + dist * 0.045);
                        if dist > MAX_RAY_DIST {
                            break;
                        }
                    }
                }

                let (tr, tg, tb, ta) = if hit {
                    let hx = dx * t_hit;
                    let hz = cam_z + dz * t_hit;
                    let eps = 0.04_f32;
                    let h_l = terrain_height(hx - eps, hz, frequency, amplitude, seed);
                    let h_r = terrain_height(hx + eps, hz, frequency, amplitude, seed);
                    let h_d = terrain_height(hx, hz - eps, frequency, amplitude, seed);
                    let h_u = terrain_height(hx, hz + eps, frequency, amplitude, seed);

                    let nx = h_l - h_r;
                    let ny = 2.0 * eps;
                    let nz = h_d - h_u;
                    let inv_n = safe_div_f32(1.0, (nx * nx + ny * ny + nz * nz).sqrt(), 1.0);
                    let lambert =
                        (nx * inv_n * lx + ny * inv_n * ly + nz * inv_n * lz).clamp(0.08, 1.0);
                    let h_norm = safe_clamp_f32(
                        safe_div_f32(h_l + amplitude * 0.6, amplitude.max(0.1) * 1.6, 0.5),
                        0.0,
                        1.2,
                    );

                    // Distance-adaptive anti-aliased grid line thickness.
                    let line_w = (0.014 + t_hit * 0.0055).min(0.08);
                    let gx = grid_line_coverage(hx, grid_density, line_w);
                    let gz = grid_line_coverage(hz, grid_density, line_w);
                    let wire = gx.max(gz);

                    // Exponential horizon depth fade so ridges dissolve cleanly into the distance.
                    let fog = (-t_hit * 0.16).exp();
                    let peak_boost = 0.75 + 0.65 * h_norm;

                    let wr = wire_col[0].max(0.0) * peak_boost;
                    let wg = wire_col[1].max(0.0) * peak_boost;
                    let wb = wire_col[2].max(0.0) * peak_boost;

                    let sr = surf_col[0].max(0.0) * (0.28 + 0.95 * lambert) + wr * 0.08 * h_norm;
                    let sg = surf_col[1].max(0.0) * (0.28 + 0.95 * lambert) + wg * 0.08 * h_norm;
                    let sb = surf_col[2].max(0.0) * (0.28 + 0.95 * lambert) + wb * 0.08 * h_norm;

                    match style {
                        // Neon Wireframe only.
                        0 => {
                            let w_energy = wire * fog * 1.35;
                            (
                                wr * w_energy,
                                wg * w_energy,
                                wb * w_energy,
                                safe_clamp_f32(wire * fog, 0.0, 1.0),
                            )
                        }
                        // Shaded Topography only.
                        1 => (sr * fog, sg * fog, sb * fog, fog),
                        // Wire + Shaded combined.
                        _ => {
                            let w_energy = wire * 1.25;
                            (
                                (sr * (1.0 - wire * 0.5) + wr * w_energy) * fog,
                                (sg * (1.0 - wire * 0.5) + wg * w_energy) * fog,
                                (sb * (1.0 - wire * 0.5) + wb * w_energy) * fog,
                                fog,
                            )
                        }
                    }
                } else {
                    // Subtle horizon glow band right along the skyline.
                    let sky_d = (v - horizon).abs();
                    let glow = (-sky_d * 26.0).exp() * 0.28;
                    (
                        wire_col[0].max(0.0) * glow,
                        wire_col[1].max(0.0) * glow,
                        wire_col[2].max(0.0) * glow,
                        glow,
                    )
                };

                let eff_a = safe_clamp_f32(ta * opacity, 0.0, 1.0);
                *dst = match blend_mode {
                    2 => Rgba32F::new(tr * opacity, tg * opacity, tb * opacity, 1.0),
                    1 => {
                        let inv_a = 1.0 - eff_a;
                        let out_a = safe_clamp_f32(eff_a + base.a * inv_a, 0.0, 1.0);
                        if out_a <= 1e-6 {
                            Rgba32F::TRANSPARENT
                        } else {
                            Rgba32F::new(
                                base.r * inv_a + tr * opacity,
                                base.g * inv_a + tg * opacity,
                                base.b * inv_a + tb * opacity,
                                out_a,
                            )
                        }
                    }
                    _ => {
                        let out_a = safe_clamp_f32(base.a.max(eff_a), 0.0, 1.0);
                        if out_a <= 1e-6 {
                            Rgba32F::TRANSPARENT
                        } else {
                            Rgba32F::new(
                                base.r.max(0.0) + tr * opacity,
                                base.g.max(0.0) + tg * opacity,
                                base.b.max(0.0) + tb * opacity,
                                out_a,
                            )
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

    fn mk_ctx(w: u32, h: u32, t: f64) -> RenderContext<'static> {
        RenderContext {
            frame_time: t,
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
    fn terrain_mesh_renders_3d_topography_deterministically_and_respects_identity() {
        let effect = TerrainMeshEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (64u32, 40u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.02, 0.02, 0.03, 1.0));
        let inputs = RenderInputs {
            source: Some(&src),
            ..Default::default()
        };

        let active = ParamSet::defaults_from(&effect.descriptor().params);
        let mut f0_a = pool.acquire(1, 1).unwrap();
        let mut f0_b = pool.acquire(1, 1).unwrap();
        let mut f20 = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut f0_a, &active, &mk_ctx(w, h, 0.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f0_b, &active, &mk_ctx(w, h, 0.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f20, &active, &mk_ctx(w, h, 20.0), &mut pool)
            .unwrap();

        assert_eq!(
            f0_a, f0_b,
            "terrain mesh must be deterministic per frame_time"
        );
        assert_ne!(
            f0_a, f20,
            "flyover camera must scroll terrain across frame_time"
        );

        // Lower foreground terrain region should carry bright wireframe/topography energy.
        let mut fg_energy = 0.0_f32;
        for y in 0..(h / 2) {
            for x in 0..w {
                let p = f0_a.get_pixel(x, y).unwrap();
                fg_energy += p.b;
            }
        }
        assert!(
            fg_energy > 40.0,
            "foreground 3D terrain mesh should illuminate lower half: energy={fg_energy}"
        );
    }
}
