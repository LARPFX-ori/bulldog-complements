//! **Bulldog Bounce Sparks** — Deterministic ballistic sparks with analytical floor collision & bounce.
//!
//! Emits glowing hot sparks under gravity that collide elastically against a configurable
//! horizontal floor deflector plane with restitution damping, rendering velocity-aligned streaks.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, DeterministicRng, EffectContext, EffectDescriptor,
    EffectPlugin, HandleShape, IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySpec,
    ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, render_rows_parallel,
    safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Particulae Legales Bounce Sparks ballistic emitter.
pub const BOUNCE_SPARKS_ID: &str = "br.com.bulldog.complements.particulae_legales.bounce_sparks";

const MAX_SPARKS: usize = 160;

#[derive(Clone, Copy)]
struct SparkSeg {
    ax: f32,
    ay: f32,
    abx: f32,
    aby: f32,
    inv_len2: f32,
    min_y: f32,
    max_y: f32,
    inv_r2: f32,
    heat: f32,
    brightness: f32,
}

/// Deterministic ballistic spark fountain with analytical floor plane deflection and restitution.
#[derive(Debug, Default)]
pub struct BounceSparksEffect;

/// Advances a 2D ballistic spark analytically for `rem_t` seconds with up to 4 floor bounces.
#[inline]
fn eval_bouncing_ballistic(
    pos0: [f32; 2],
    vel0: [f32; 2],
    gravity: f32,
    floor_y: f32,
    restitution: f32,
    mut rem_t: f32,
) -> (f32, f32, f32, f32) {
    let mut x = pos0[0];
    let mut y = pos0[1].max(floor_y);
    let mut vx = vel0[0];
    let mut vy = vel0[1];
    let g = gravity.max(0.05);

    for _bounce in 0..4 {
        if rem_t <= 1e-5 {
            break;
        }
        // Solve y + vy*t - 0.5*g*t^2 = floor_y -> 0.5*g*t^2 - vy*t - (y - floor_y) = 0
        let h = (y - floor_y).max(0.0);
        let disc = (vy * vy + 2.0 * g * h).max(0.0);
        let t_hit = (vy + disc.sqrt()) / g;
        if t_hit <= 1e-5 || rem_t <= t_hit {
            x += vx * rem_t;
            y = (y + vy * rem_t - 0.5 * g * rem_t * rem_t).max(floor_y);
            vy -= g * rem_t;
            break;
        }
        // Advance to impact point and reflect velocity with restitution & floor friction.
        x += vx * t_hit;
        y = floor_y;
        let vy_impact = (vy - g * t_hit).abs();
        vy = vy_impact * restitution;
        vx *= 0.82;
        rem_t -= t_hit;
        if vy < 0.03 {
            // Slide along floor gently until spark cools out.
            x += vx * rem_t * 0.4;
            vy = 0.0;
            break;
        }
    }
    (x, y, vx, vy)
}

impl EffectPlugin for BounceSparksEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: BOUNCE_SPARKS_ID.to_owned(),
            label: "Bulldog Bounce Sparks".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description: "Deterministic glowing spark fountain with gravity, analytical floor deflector collision, restitution bouncing, and velocity motion streaks."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "emitter",
                    "Emitter Position",
                    "Normalized 2D emission source of hot sparks",
                    [0.5, 0.72],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "floor_y",
                    "Floor Plane Height",
                    "Normalized height of the horizontal deflector floor (0 = bottom)",
                    0.14,
                    0.0,
                    0.85,
                ),
                ParamDescriptor::double(
                    "bounciness",
                    "Restitution",
                    "Elastic bounce energy retained on each floor impact (0 = stick, 0.9 = high bounce)",
                    0.62,
                    0.0,
                    0.92,
                ),
                ParamDescriptor::double(
                    "gravity",
                    "Gravity",
                    "Downward ballistic acceleration strength",
                    1.35,
                    0.1,
                    4.0,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Launch Velocity",
                    "Initial spark ejection speed",
                    0.75,
                    0.1,
                    2.5,
                ),
                ParamDescriptor::int(
                    "count",
                    "Spark Count",
                    "Number of simultaneous glowing sparks in the fountain",
                    90,
                    0,
                    MAX_SPARKS as i32,
                ),
                ParamDescriptor::double(
                    "streak_length",
                    "Streak Length",
                    "Velocity-aligned shutter motion trail duration",
                    0.045,
                    0.005,
                    0.15,
                ),
                ParamDescriptor::rgba(
                    "hot_color",
                    "Core Spark Color",
                    "Linear emission color of freshly launched sparks",
                    [1.0, 0.90, 0.55, 1.0],
                ),
                ParamDescriptor::rgba(
                    "cool_color",
                    "Cooling Ember Color",
                    "Linear color of older cooling sparks after bouncing",
                    [1.0, 0.28, 0.04, 1.0],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic ballistic sequence seed",
                    67,
                    0,
                    10_000,
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Master additive spark brightness (0.0 = off)",
                    1.35,
                    0.0,
                    4.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("emitter", "Spark Emitter")
                    .with_shape(HandleShape::Circle)
                    .with_color([1.0, 0.82, 0.20, 1.0]),
                OverlayHandle::horizontal_line("floor_y", "Floor Height", 0.5)
                    .with_color([1.0, 0.45, 0.18, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::HorizontalRule {
                y_param: "floor_y".to_owned(),
                color: [1.0, 0.48, 0.18, 0.85],
                dashed: true,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 1.35, 0.0, 4.0);
        let count = params.get_int("count", 90, 0, MAX_SPARKS as i32);
        if intensity <= 1e-6 || count <= 0 {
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
        let [eu, ev] = params.get_point2d("emitter", [0.5, 0.72], [0.0, 0.0], [1.0, 1.0]);
        let floor_y = params.get_double("floor_y", 0.14, 0.0, 0.85) as f32;
        let bounciness = params.get_double("bounciness", 0.62, 0.0, 0.92) as f32;
        let gravity = params.get_double("gravity", 1.35, 0.1, 4.0) as f32;
        let speed = params.get_double("speed", 0.75, 0.1, 2.5) as f32;
        let count = params.get_int("count", 90, 0, MAX_SPARKS as i32) as usize;
        let streak_dt = params.get_double("streak_length", 0.045, 0.005, 0.15) as f32;
        let [hr, hg, hb, _] = params.get_rgba("hot_color", [1.0, 0.90, 0.55, 1.0]);
        let [cr, cg, cb, _] = params.get_rgba("cool_color", [1.0, 0.28, 0.04, 1.0]);
        let seed = params.get_int("seed", 67, 0, 10_000) as u64;
        let intensity = params.get_double("intensity", 1.35, 0.0, 4.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if intensity <= 1e-6 || count == 0 {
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
        let t_sec = sanitize_f64(ctx.frame_time, 0.0).clamp(-1e6, 1e6) as f32 / 24.0;
        let ex = eu * aspect;

        let mut segs = [SparkSeg {
            ax: 0.0,
            ay: 0.0,
            abx: 0.0,
            aby: 0.0,
            inv_len2: 0.0,
            min_y: 0.0,
            max_y: 0.0,
            inv_r2: 1.0,
            heat: 1.0,
            brightness: 0.0,
        }; MAX_SPARKS];

        let mut seg_count = 0usize;
        for i in 0..count {
            let mut rng = DeterministicRng::new(i as u64 + 1, seed, 0x9E37_79B9);
            let life = rng.range_f32(1.1, 2.6);
            let phase = rng.next_f32() * life;
            let cycle_t = (t_sec + phase).rem_euclid(life);
            let cycle_idx = ((t_sec + phase) / life).floor() as i64 as u64;

            let mut s_rng =
                DeterministicRng::new(cycle_idx, seed, (i as u64 + 17).wrapping_mul(0x517C));
            let ang = s_rng.range_f32(-0.15 * TAU, 0.65 * TAU);
            let spd = speed * s_rng.range_f32(0.45, 1.25);
            let vx0 = ang.cos() * spd;
            let vy0 = ang.sin() * spd;

            let (x1, y1, vx1, vy1) = eval_bouncing_ballistic(
                [ex, ev],
                [vx0, vy0],
                gravity,
                floor_y,
                bounciness,
                cycle_t,
            );
            let tail_x = x1 - vx1 * streak_dt;
            let tail_y = (y1 - vy1 * streak_dt).max(floor_y);

            let life_frac = safe_clamp_f32(cycle_t / life, 0.0, 1.0);
            let fade =
                (1.0 - life_frac) * (1.0 - life_frac) * safe_clamp_f32(life_frac * 18.0, 0.0, 1.0);
            if fade <= 1e-4 {
                continue;
            }

            let radius = s_rng.range_f32(0.0028, 0.0062);
            let abx = x1 - tail_x;
            let aby = y1 - tail_y;
            let len2 = abx * abx + aby * aby;
            if let Some(slot) = segs.get_mut(seg_count) {
                *slot = SparkSeg {
                    ax: tail_x,
                    ay: tail_y,
                    abx,
                    aby,
                    inv_len2: if len2 > 1e-10 { 1.0 / len2 } else { 0.0 },
                    min_y: tail_y.min(y1) - radius * 2.5,
                    max_y: tail_y.max(y1) + radius * 2.5,
                    inv_r2: safe_div_f32(1.0, radius * radius, 1.0),
                    heat: 1.0 - life_frac,
                    brightness: fade * intensity,
                };
                seg_count += 1;
            }
        }

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            let mut active = [0usize; MAX_SPARKS];
            let mut active_len = 0usize;
            for (idx, seg) in segs.iter().take(seg_count).enumerate() {
                if py >= seg.min_y
                    && py <= seg.max_y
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
                    if let Some(seg) = segs.get(idx) {
                        let apx = px - seg.ax;
                        let apy = py - seg.ay;
                        let proj = if seg.inv_len2 > 0.0 {
                            safe_clamp_f32((apx * seg.abx + apy * seg.aby) * seg.inv_len2, 0.0, 1.0)
                        } else {
                            0.0
                        };
                        let dx = apx - seg.abx * proj;
                        let dy = apy - seg.aby * proj;
                        let n2 = (dx * dx + dy * dy) * seg.inv_r2;
                        if n2 < 6.0 {
                            let head_boost = 0.45 + 0.55 * proj;
                            let glow = (-n2 * 1.4).exp() * head_boost * seg.brightness;
                            let col_r = cr.max(0.0) + (hr.max(0.0) - cr.max(0.0)) * seg.heat;
                            let col_g = cg.max(0.0) + (hg.max(0.0) - cg.max(0.0)) * seg.heat;
                            let col_b = cb.max(0.0) + (hb.max(0.0) - cb.max(0.0)) * seg.heat;
                            er += col_r * glow;
                            eg += col_g * glow;
                            eb += col_b * glow;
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
    fn bounce_sparks_rebounds_off_floor_is_deterministic_and_respects_identity() {
        // Verify ballistic floor bounce never falls below floor_y.
        let (_, y, _, vy) = eval_bouncing_ballistic([0.5, 0.6], [0.2, 0.0], 2.0, 0.2, 0.7, 0.75);
        assert!(y >= 0.2 - 1e-5, "spark penetrated floor: y={y}");
        assert!(vy.is_finite());

        let effect = BounceSparksEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 32).unwrap();
        src.pixels_mut().fill(Rgba32F::BLACK);

        let ctx = RenderContext {
            frame_time: 18.0,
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
        let mut a = pool.acquire(1, 1).unwrap();
        let mut b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut a, &active, &ctx, &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut b, &active, &ctx, &mut pool)
            .unwrap();
        assert_eq!(a, b);
        assert!(a.pixels().iter().any(|px| px.r > 0.3));
    }
}
