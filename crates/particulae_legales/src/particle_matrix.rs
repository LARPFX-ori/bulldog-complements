//! **Bulldog Particle Matrix** — Perspective 3D undulating particle lattice with depth bokeh.
//!
//! Generates a deterministic 3D grid of luminous particles deformed by harmonic waves and
//! smooth 3D turbulence, projected with depth-of-field bokeh sizing and valley-to-crest color ramp.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, hash_2d_signed,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Particulae Legales Particle Matrix 3D lattice effect.
pub const PARTICLE_MATRIX_ID: &str =
    "br.com.bulldog.complements.particulae_legales.particle_matrix";

const MAX_COLS: usize = 24;
const MAX_ROWS: usize = 16;
const MAX_PARTICLES: usize = MAX_COLS * MAX_ROWS;

#[derive(Clone, Copy)]
struct MatrixDot {
    cx: f32,
    cy: f32,
    radius: f32,
    inv_r2: f32,
    brightness: f32,
    height_t: f32,
}

/// Deterministic 3D perspective-projected undulating particle lattice.
#[derive(Debug, Default)]
pub struct ParticleMatrixEffect;

impl EffectPlugin for ParticleMatrixEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PARTICLE_MATRIX_ID.to_owned(),
            label: "Bulldog Particle Matrix".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description: "Deterministic 3D perspective particle lattice undulating under harmonic wave fields with depth-of-field bokeh and valley-to-crest gradient coloring."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::int(
                    "columns",
                    "Grid Columns",
                    "Number of particle columns along the 3D X axis",
                    18,
                    4,
                    MAX_COLS as i32,
                ),
                ParamDescriptor::int(
                    "rows",
                    "Grid Depth Rows",
                    "Number of particle rows receding into 3D Z depth",
                    12,
                    4,
                    MAX_ROWS as i32,
                ),
                ParamDescriptor::double(
                    "wave_height",
                    "Wave Amplitude",
                    "Vertical 3D wave displacement amplitude of the lattice",
                    0.28,
                    0.0,
                    0.8,
                ),
                ParamDescriptor::double(
                    "wave_freq",
                    "Wave Frequency",
                    "Spatial frequency of undulating 3D lattice ripples",
                    2.2,
                    0.4,
                    6.0,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Flow Speed",
                    "Deterministic temporal wave flow rate",
                    0.8,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "camera_tilt",
                    "Camera Pitch",
                    "3D camera viewing pitch angle in degrees",
                    26.0,
                    5.0,
                    65.0,
                ),
                ParamDescriptor::double(
                    "dot_size",
                    "Particle Size",
                    "Base luminous dot radius normalized to frame height",
                    0.012,
                    0.002,
                    0.045,
                ),
                ParamDescriptor::rgba(
                    "color_low",
                    "Valley Color",
                    "Linear color of particles in wave troughs",
                    [0.10, 0.42, 0.95, 1.0],
                ),
                ParamDescriptor::rgba(
                    "color_high",
                    "Crest Color",
                    "Linear color of particles on wave crests",
                    [0.95, 0.45, 0.92, 1.0],
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Intensity",
                    "Master emission intensity of the particle matrix (0.0 = off)",
                    0.85,
                    0.0,
                    2.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 0.85, 0.0, 2.0);
        if opacity <= 1e-6 {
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
        let cols = params.get_int("columns", 18, 4, MAX_COLS as i32) as usize;
        let rows = params.get_int("rows", 12, 4, MAX_ROWS as i32) as usize;
        let wave_height = params.get_double("wave_height", 0.28, 0.0, 0.8) as f32;
        let wave_freq = params.get_double("wave_freq", 2.2, 0.4, 6.0) as f32;
        let speed = params.get_double("speed", 0.8, 0.0, 4.0) as f32;
        let tilt_rad = (params.get_double("camera_tilt", 26.0, 5.0, 65.0) as f32).to_radians();
        let dot_size = params.get_double("dot_size", 0.012, 0.002, 0.045) as f32;
        let [lr, lg, lb, _] = params.get_rgba("color_low", [0.10, 0.42, 0.95, 1.0]);
        let [hr, hg, hb, _] = params.get_rgba("color_high", [0.95, 0.45, 0.92, 1.0]);
        let opacity = params.get_double("opacity", 0.85, 0.0, 2.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if opacity <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let t = sanitize_f64(ctx.frame_time, 0.0).clamp(-1e6, 1e6) as f32 * speed * 0.08;
        let (sin_p, cos_p) = tilt_rad.sin_cos();

        let mut dots = [MatrixDot {
            cx: 0.0,
            cy: 0.0,
            radius: 0.0,
            inv_r2: 1.0,
            brightness: 0.0,
            height_t: 0.5,
        }; MAX_PARTICLES];
        let mut count = 0usize;

        let focal = 1.65_f32;
        let cam_z = 2.45_f32;

        for rz in 0..rows {
            let vz = (rz as f32 / (rows - 1).max(1) as f32) * 2.0 - 1.0;
            for cx_i in 0..cols {
                let vx = ((cx_i as f32 / (cols - 1).max(1) as f32) * 2.0 - 1.0) * aspect * 0.85;
                let jitter = hash_2d_signed(cx_i as i32, rz as i32, 91, 13) * 0.18;
                let phase1 = (vx * wave_freq + t) * TAU * 0.35;
                let phase2 = (vz * wave_freq * 0.85 - t * 1.2) * TAU * 0.35;
                let wave = 0.55 * phase1.sin() * phase2.cos()
                    + 0.35 * ((vx - vz) * wave_freq * 0.7 + t * 1.6).sin()
                    + 0.10 * jitter;
                let wy = wave * wave_height;

                // Pitch camera down onto the undulating 3D sheet.
                let ry = wy * cos_p - vz * sin_p;
                let rz_cam = wy * sin_p + vz * cos_p + cam_z;
                if rz_cam <= 0.35 {
                    continue;
                }
                let persp = focal / rz_cam;
                let sx = 0.5 * aspect + vx * persp * 0.52;
                let sy = 0.46 + ry * persp * 0.52;

                // Subtle depth-of-field bokeh expansion away from focal plane `rz_cam ~= 2.4`.
                let dof = (rz_cam - 2.35).abs() * 0.55;
                let radius = (dot_size * persp * (1.0 + dof * 1.15)).clamp(0.002, 0.09);
                let depth_fade = safe_clamp_f32(1.25 / (rz_cam * rz_cam * 0.22 + 0.55), 0.18, 1.3);
                let bokeh_atten = safe_div_f32(1.0, 1.0 + dof * 1.6, 1.0);

                if let Some(slot) = dots.get_mut(count) {
                    *slot = MatrixDot {
                        cx: sx,
                        cy: sy,
                        radius,
                        inv_r2: safe_div_f32(1.0, radius * radius, 1.0),
                        brightness: depth_fade * bokeh_atten * opacity,
                        height_t: safe_clamp_f32(wave * 0.5 + 0.5, 0.0, 1.0),
                    };
                    count += 1;
                }
            }
        }

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            let mut active = [0usize; MAX_PARTICLES];
            let mut active_len = 0usize;
            for (idx, dot) in dots.iter().take(count).enumerate() {
                if (py - dot.cy).abs() <= dot.radius * 1.6
                    && let Some(slot) = active.get_mut(active_len)
                {
                    *slot = idx;
                    active_len += 1;
                }
            }

            if active_len == 0 {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    *o = s.sanitized();
                }
                return;
            }

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                let px = (x as f32 + 0.5) * inv_w * aspect;
                let (mut er, mut eg, mut eb) = (0.0_f32, 0.0_f32, 0.0_f32);

                for &idx in active.iter().take(active_len) {
                    if let Some(dot) = dots.get(idx) {
                        let dx = px - dot.cx;
                        if dx.abs() > dot.radius * 1.6 {
                            continue;
                        }
                        let dy = py - dot.cy;
                        let n2 = (dx * dx + dy * dy) * dot.inv_r2;
                        if n2 < 2.56 {
                            let falloff = (-n2 * 2.2).exp() * dot.brightness;
                            let cr = lr.max(0.0) + (hr.max(0.0) - lr.max(0.0)) * dot.height_t;
                            let cg = lg.max(0.0) + (hg.max(0.0) - lg.max(0.0)) * dot.height_t;
                            let cb = lb.max(0.0) + (hb.max(0.0) - lb.max(0.0)) * dot.height_t;
                            er += cr * falloff;
                            eg += cg * falloff;
                            eb += cb * falloff;
                        }
                    }
                }

                if er <= 1e-6 && eg <= 1e-6 && eb <= 1e-6 {
                    *o = clean;
                } else {
                    let pre_r = clean.r.max(0.0) * clean.a + er;
                    let pre_g = clean.g.max(0.0) * clean.a + eg;
                    let pre_b = clean.b.max(0.0) * clean.a + eb;
                    let emit_a = safe_clamp_f32(er.max(eg).max(eb), 0.0, 1.0);
                    let out_a = safe_clamp_f32(clean.a + emit_a * (1.0 - clean.a), 0.0, 1.0);
                    let inv_a = safe_div_f32(1.0, out_a, 0.0);
                    *o = Rgba32F::new(pre_r * inv_a, pre_g * inv_a, pre_b * inv_a, out_a);
                }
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

    #[test]
    fn particle_matrix_renders_deterministic_3d_dots_and_respects_identity() {
        let effect = ParticleMatrixEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 32).unwrap();
        src.pixels_mut().fill(Rgba32F::BLACK);

        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 32),
            rod: RectD::new(0.0, 0.0, 48.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let active = ParamSet::defaults_from(&effect.descriptor().params);

        let mut f10_a = pool.acquire(1, 1).unwrap();
        let mut f25 = pool.acquire(1, 1).unwrap();
        let mut f10_b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut f10_a, &active, &mk_ctx(10.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f25, &active, &mk_ctx(25.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f10_b, &active, &mk_ctx(10.0), &mut pool)
            .unwrap();

        assert_eq!(f10_a, f10_b);
        assert_ne!(f10_a, f25);
        assert!(f10_a.pixels().iter().any(|px| px.b > 0.25));
    }
}
