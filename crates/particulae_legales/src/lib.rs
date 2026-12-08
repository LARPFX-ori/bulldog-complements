//! **Bulldog Particulae Legales** — Stateless deterministic procedural particle systems.

#![deny(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, DeterministicRng, EffectContext, EffectDescriptor,
    EffectPlugin, IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Particulae Legales Ambient Embers effect.
pub const AMBIENT_EMBERS_ID: &str = "br.com.bulldog.complements.particulae_legales.ambient_embers";

/// Hard upper bound on simulated particles per frame to guarantee bounded render cost (§0.5).
pub const MAX_EMBERS_COUNT: i32 = 256;

#[derive(Clone, Copy)]
struct Ember {
    cx: f32,
    cy: f32,
    inv_radius: f32,
    brightness: f32,
}

/// Stateless deterministic glowing particle field evaluated analytically from
/// `(frame_time, seed)` for exact random-access scrubbing on any NLE timeline (§3.5 / Rule 5).
#[derive(Debug, Default)]
pub struct AmbientEmbersEffect;

impl EffectPlugin for AmbientEmbersEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: AMBIENT_EMBERS_ID.to_owned(),
            label: "Bulldog Ambient Embers".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description:
                "Deterministic stateless drifting glowing embers composited in linear light."
                    .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "density",
                    "Density",
                    "Particle opacity and emission strength",
                    0.4,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "max_particles",
                    "Particle Count",
                    "Maximum active procedural particles (bounded for safety)",
                    48,
                    1,
                    MAX_EMBERS_COUNT,
                ),
                ParamDescriptor::double(
                    "size",
                    "Particle Size",
                    "Normalized radius of particles relative to frame height",
                    0.012,
                    0.002,
                    0.05,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Drift Speed",
                    "Upward drift velocity per timeline second/unit",
                    0.35,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::rgba(
                    "color",
                    "Ember Color",
                    "Linear emission tint of particles",
                    [1.0, 0.55, 0.18, 1.0],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for particle birth positions and phases",
                    101,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let density = params.get_double("density", 0.4, 0.0, 1.0);
        if density <= 1e-6 {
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
        let density = params.get_double("density", 0.4, 0.0, 1.0) as f32;
        if density <= 1e-6 {
            return output.copy_from(src);
        }

        let count = params.get_int("max_particles", 48, 1, MAX_EMBERS_COUNT) as usize;
        let size = params.get_double("size", 0.012, 0.002, 0.05) as f32;
        let speed = params.get_double("speed", 0.35, 0.0, 2.0) as f32;
        let [cr, cg, cb, _ca] = params.get_rgba("color", [1.0, 0.55, 0.18, 1.0]);
        let seed = params.get_int("seed", 101, 0, 999_999) as u64;

        let t = (sanitize_f64(ctx.frame_time, 0.0) * 0.04) as f32;
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        // Generate bounded deterministic particle array once per frame (<= 256 entries).
        let mut embers = Vec::with_capacity(count);
        for idx in 0..count {
            let mut rng = DeterministicRng::new(0, seed, idx as u64 + 1);
            let x0 = rng.next_f32() * aspect;
            let y0 = rng.next_f32();
            let sway_amp = rng.range_f32(0.01, 0.06);
            let sway_freq = rng.range_f32(0.8, 2.4);
            let phase = rng.next_f32() * TAU;
            let vel = rng.range_f32(0.5, 1.5) * speed;
            let rad = size * rng.range_f32(0.55, 1.45);
            let flicker = 0.65 + 0.35 * (t * sway_freq * 2.5 + phase).sin();

            let cy = (y0 + t * vel).rem_euclid(1.0);
            let cx = (x0 + (t * sway_freq + phase).sin() * sway_amp).rem_euclid(aspect);
            embers.push(Ember {
                cx,
                cy,
                inv_radius: safe_div_f32(1.0, rad, 100.0),
                brightness: density * flicker,
            });
        }

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                    let px = (x as f32 + 0.5) * inv_w * aspect;
                    let mut emit = 0.0f32;
                    for ember in &embers {
                        let dy = (py - ember.cy) * ember.inv_radius;
                        if dy.abs() >= 1.0 {
                            continue;
                        }
                        let dx = (px - ember.cx) * ember.inv_radius;
                        let d2 = dx * dx + dy * dy;
                        if d2 < 1.0 {
                            let falloff = 1.0 - d2;
                            emit += falloff * falloff * ember.brightness;
                        }
                    }
                    let out_a = safe_clamp_f32(s.a + emit.min(1.0) * (1.0 - s.a), 0.0, 1.0);
                    *o = Rgba32F::new(s.r + cr * emit, s.g + cg * emit, s.b + cb * emit, out_a);
                }
            }
        })
    }
}

/// OpenFX identifier for the Particulae Legales Weather Drift effect.
pub const WEATHER_DRIFT_ID: &str = "br.com.bulldog.complements.particulae_legales.weather_drift";

/// Hard upper bound on simulated precipitation particles per frame (§0.5).
pub const MAX_WEATHER_PARTICLES: usize = 384;

const WEATHER_STYLES: [&str; 2] = ["Snowflakes", "Rain Streaks"];
const DEFAULT_WEATHER_COLOR: [f64; 4] = [0.92, 0.96, 1.0, 1.0];

#[derive(Clone, Copy)]
struct WeatherParticle {
    cx: f32,
    cy: f32,
    dir_x: f32,
    dir_y: f32,
    half_len: f32,
    inv_r2: f32,
    hx: f32,
    min_y: f32,
    max_y: f32,
    alpha: f32,
}

/// Stateless deterministic parallax falling precipitation (soft bokeh flakes or rain streaks).
#[derive(Debug, Default)]
pub struct WeatherDriftEffect;

impl EffectPlugin for WeatherDriftEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: WEATHER_DRIFT_ID.to_owned(),
            label: "Bulldog Weather Drift".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description: "Deterministic parallax precipitation field supporting soft drifting flakes and velocity-aligned rain streaks.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "style",
                    "Style",
                    "Precipitation silhouette (soft bokeh Snowflakes or elongated Rain Streaks)",
                    0,
                    &WEATHER_STYLES,
                ),
                ParamDescriptor::double(
                    "density",
                    "Density",
                    "Master opacity of generated precipitation (0 = off)",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "particle_count",
                    "Particle Count",
                    "Number of active parallax particles per frame (bounded for safety)",
                    96,
                    1,
                    MAX_WEATHER_PARTICLES as i32,
                ),
                ParamDescriptor::double(
                    "size",
                    "Particle Size",
                    "Normalized flake radius or streak thickness relative to frame height",
                    0.009,
                    0.002,
                    0.03,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Fall Speed",
                    "Downward fall velocity per timeline unit",
                    0.6,
                    0.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "wind",
                    "Wind Drift",
                    "Horizontal wind drift velocity (negative left, positive right)",
                    0.15,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "turbulence",
                    "Flutter",
                    "Lateral sinusoidal sway amplitude for drifting flakes",
                    0.3,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "color",
                    "Particle Color",
                    "Linear color tint of flakes or rain streaks",
                    DEFAULT_WEATHER_COLOR,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed selecting particle positions, depths, and phases",
                    42,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("density", 0.55, 0.0, 1.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let density = params.get_double("density", 0.55, 0.0, 1.0) as f32;
        if density <= 1e-6 {
            return output.copy_from(src);
        }

        let rain = params.get_choice("style", 0, WEATHER_STYLES.len()) == 1;
        let count = params.get_int("particle_count", 96, 1, MAX_WEATHER_PARTICLES as i32) as usize;
        let size = params.get_double("size", 0.009, 0.002, 0.03) as f32;
        let speed = params.get_double("speed", 0.6, 0.0, 3.0) as f32;
        let wind = params.get_double("wind", 0.15, -1.0, 1.0) as f32;
        let turbulence = params.get_double("turbulence", 0.3, 0.0, 1.0) as f32;
        let [cr, cg, cb, _] = params.get_rgba("color", DEFAULT_WEATHER_COLOR);
        let seed = params.get_int("seed", 42, 0, 999_999) as u64;

        let t = (sanitize_f64(ctx.frame_time, 0.0) * 0.04) as f32;
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        let mut particles = Vec::with_capacity(count);
        for idx in 0..count {
            let mut rng = DeterministicRng::new(0, seed, (idx as u64 + 1).wrapping_mul(0x9e37));
            let depth = rng.range_f32(0.28, 1.0);
            let x0 = rng.next_f32();
            let y0 = rng.next_f32();
            let vel_jitter = rng.range_f32(0.75, 1.25);
            let phase = rng.next_f32() * TAU;
            let freq = rng.range_f32(1.2, 3.2);

            let vy = speed * depth * vel_jitter * if rain { 2.4 } else { 0.65 };
            let vx = wind * depth * rng.range_f32(0.8, 1.2) * if rain { 1.2 } else { 0.55 };
            let flutter = if rain {
                0.0
            } else {
                (t * freq + phase).sin() * turbulence * 0.055 * depth
            };

            let pad = if rain {
                (size * 8.0 * depth).min(0.18)
            } else {
                size * 2.0
            };
            let span_y = 1.0 + 2.0 * pad;
            let span_x = aspect + 2.0 * pad;
            // OpenFX coordinates are bottom-up (+Y is up), so falling moves in -Y.
            let cy = (y0 * span_y - t * vy).rem_euclid(span_y) - pad;
            let cx = (x0 * span_x + t * vx + flutter).rem_euclid(span_x) - pad;

            let (radius, half_len, dir_x, dir_y, alpha) = if rain {
                let speed_mag = (vx * vx + vy * vy).sqrt();
                let (dx, dy) = if speed_mag > 1e-4 {
                    (vx / speed_mag, -vy / speed_mag)
                } else {
                    (0.0, -1.0)
                };
                let r = (size * 0.24 * (0.5 + 0.7 * depth)).max(0.0014);
                let hl = (size * 4.5 * depth * (0.4 + 0.6 * speed_mag.min(2.5))).max(r);
                (r, hl, dx, dy, density * (0.28 + 0.62 * depth))
            } else {
                let r = size * (0.45 + 0.95 * depth);
                (r, 0.0, 0.0, -1.0, density * (0.35 + 0.65 * depth))
            };

            let hx = dir_x.abs() * half_len + radius;
            let hy = dir_y.abs() * half_len + radius;
            particles.push(WeatherParticle {
                cx,
                cy,
                dir_x,
                dir_y,
                half_len,
                inv_r2: safe_div_f32(1.0, radius * radius, 1.0),
                hx,
                min_y: cy - hy,
                max_y: cy + hy,
                alpha: safe_clamp_f32(alpha, 0.0, 1.0),
            });
        }

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            // Fixed-size stack bin of particles intersecting this row (zero heap allocation).
            let mut active = [0usize; MAX_WEATHER_PARTICLES];
            let mut active_len = 0usize;
            for (i, p) in particles.iter().enumerate() {
                if py >= p.min_y
                    && py <= p.max_y
                    && let Some(slot) = active.get_mut(active_len)
                {
                    *slot = i;
                    active_len += 1;
                }
            }

            if active_len == 0 {
                out_row.copy_from_slice(s_row);
                return;
            }

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let px = (x as f32 + 0.5) * inv_w * aspect;
                let mut cov = 0.0_f32;
                for &idx in active.iter().take(active_len) {
                    let Some(p) = particles.get(idx) else {
                        continue;
                    };
                    let rx = px - p.cx;
                    if rx.abs() > p.hx {
                        continue;
                    }
                    let ry = py - p.cy;
                    let (d2, taper) = if p.half_len > 1e-6 {
                        let proj =
                            safe_clamp_f32(rx * p.dir_x + ry * p.dir_y, -p.half_len, p.half_len);
                        let qx = rx - p.dir_x * proj;
                        let qy = ry - p.dir_y * proj;
                        let end_t = 1.0 - 0.35 * (proj.abs() / p.half_len);
                        ((qx * qx + qy * qy) * p.inv_r2, end_t)
                    } else {
                        ((rx * rx + ry * ry) * p.inv_r2, 1.0)
                    };
                    if d2 < 1.0 {
                        let falloff = 1.0 - d2;
                        let a_p = falloff * falloff * taper * p.alpha;
                        cov = 1.0 - (1.0 - cov) * (1.0 - a_p);
                    }
                }
                if cov <= 1e-6 {
                    *o = *s;
                } else {
                    *o = Rgba32F::new(cr, cg, cb, safe_clamp_f32(cov, 0.0, 1.0)).over(*s);
                }
            }
        })
    }
}

/// OpenFX identifier for the Particulae Legales Spark Burst effect.
pub const SPARK_BURST_ID: &str = "br.com.bulldog.complements.particulae_legales.spark_burst";

/// Hard upper bound on simulated ballistic spark particles per frame (§0.5).
pub const MAX_SPARK_PARTICLES: usize = 384;

const SPARK_EMITTER_MODES: [&str; 2] = ["Point Burst", "Line Emitter"];
const DEFAULT_SPARK_CORE_COLOR: [f64; 4] = [1.0, 0.92, 0.72, 1.0];
const DEFAULT_SPARK_TAIL_COLOR: [f64; 4] = [1.0, 0.34, 0.05, 1.0];

#[derive(Clone, Copy)]
struct SparkSegment {
    ax: f32,
    ay: f32,
    abx: f32,
    aby: f32,
    inv_ab_len2: f32,
    inv_r2: f32,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
    brightness: f32,
    heat: f32,
}

#[inline]
fn ballistic_pos(
    p0x: f32,
    p0y: f32,
    v0x: f32,
    v0y: f32,
    gravity: f32,
    drag: f32,
    age: f32,
) -> (f32, f32) {
    let tau = age.max(0.0);
    if drag <= 1e-4 {
        let px = p0x + v0x * tau;
        let py = p0y + v0y * tau - 0.5 * gravity * tau * tau;
        (px, py)
    } else {
        let inv_k = 1.0 / drag;
        let e = (-drag * tau).exp();
        let f = (1.0 - e) * inv_k;
        let v_term_y = -gravity * inv_k;
        let px = p0x + v0x * f;
        let py = p0y + (v0y - v_term_y) * f + v_term_y * tau;
        (px, py)
    }
}

/// Stateless deterministic ballistic spark emitter with gravity, aerodynamic drag,
/// temperature color ramp, and analytical velocity-aligned motion blur streaks.
#[derive(Debug, Default)]
pub struct SparkBurstEffect;

impl EffectPlugin for SparkBurstEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SPARK_BURST_ID.to_owned(),
            label: "Bulldog Spark Burst".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description: "Deterministic ballistic spark emitter with gravity, aerodynamic drag, and analytical velocity-aligned motion streaks in linear light.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "intensity",
                    "Intensity",
                    "Master linear emission strength of generated sparks (0 = off)",
                    0.85,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::choice(
                    "emitter_mode",
                    "Emitter Mode",
                    "Point radial burst or linear bar emitter",
                    0,
                    &SPARK_EMITTER_MODES,
                ),
                ParamDescriptor::point2d(
                    "origin",
                    "Emitter Origin",
                    "Normalized emitter position (0.5, 0.5 = frame center)",
                    [0.5, 0.5],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::double(
                    "emitter_span",
                    "Emitter Span",
                    "Normalized width of the line emitter or point jitter radius",
                    0.22,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "particle_count",
                    "Spark Count",
                    "Maximum active sparks evaluated per frame (bounded for safety)",
                    128,
                    1,
                    MAX_SPARK_PARTICLES as i32,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Ejection Speed",
                    "Initial spark speed in frame heights per timeline unit",
                    0.85,
                    0.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "direction",
                    "Direction",
                    "Primary emission angle in degrees (0 = right, 90 = up)",
                    90.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "spread",
                    "Cone Spread",
                    "Angular emission cone in degrees (360 = full radial burst)",
                    160.0,
                    0.0,
                    360.0,
                ),
                ParamDescriptor::double(
                    "gravity",
                    "Gravity",
                    "Downward gravitational acceleration (negative floats upward)",
                    0.95,
                    -2.0,
                    3.0,
                ),
                ParamDescriptor::double(
                    "drag",
                    "Air Drag",
                    "Exponential aerodynamic drag slowing sparks over time",
                    0.65,
                    0.0,
                    4.0,
                ),
                ParamDescriptor::double(
                    "streak_length",
                    "Motion Streak",
                    "Analytical shutter duration controlling velocity-aligned spark trails",
                    0.055,
                    0.0,
                    0.25,
                ),
                ParamDescriptor::double(
                    "size",
                    "Spark Thickness",
                    "Normalized half-width of spark cores relative to frame height",
                    0.0055,
                    0.0015,
                    0.025,
                ),
                ParamDescriptor::rgba(
                    "core_color",
                    "Core Color",
                    "Hot linear emission color of newborn sparks and streak heads",
                    DEFAULT_SPARK_CORE_COLOR,
                ),
                ParamDescriptor::rgba(
                    "tail_color",
                    "Tail Color",
                    "Cooled linear emission color of aging sparks and streak tails",
                    DEFAULT_SPARK_TAIL_COLOR,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed controlling spark trajectories and lifetimes",
                    77,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("intensity", 0.85, 0.0, 2.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let intensity = params.get_double("intensity", 0.85, 0.0, 2.0) as f32;
        if intensity <= 1e-6 {
            return output.copy_from(src);
        }

        let line_emitter = params.get_choice("emitter_mode", 0, SPARK_EMITTER_MODES.len()) == 1;
        let [orig_u, orig_v] = params.get_point2d("origin", [0.5, 0.5], [-0.5, -0.5], [1.5, 1.5]);
        let span = params.get_double("emitter_span", 0.22, 0.0, 1.0) as f32;
        let count = params.get_int("particle_count", 128, 1, MAX_SPARK_PARTICLES as i32) as usize;
        let speed = params.get_double("speed", 0.85, 0.0, 3.0) as f32;
        let dir_rad = (params.get_double("direction", 90.0, -180.0, 180.0) as f32).to_radians();
        let spread_rad = (params.get_double("spread", 160.0, 0.0, 360.0) as f32).to_radians();
        let gravity = params.get_double("gravity", 0.95, -2.0, 3.0) as f32;
        let drag = params.get_double("drag", 0.65, 0.0, 4.0) as f32;
        let streak_dt = params.get_double("streak_length", 0.055, 0.0, 0.25) as f32;
        let base_size = params.get_double("size", 0.0055, 0.0015, 0.025) as f32;
        let [core_r, core_g, core_b, _] = params.get_rgba("core_color", DEFAULT_SPARK_CORE_COLOR);
        let [tail_r, tail_g, tail_b, _] = params.get_rgba("tail_color", DEFAULT_SPARK_TAIL_COLOR);
        let seed = params.get_int("seed", 77, 0, 999_999) as u64;

        let t = (sanitize_f64(ctx.frame_time, 0.0) * 0.04) as f32;
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        let emitter_cx = orig_u * aspect;
        let emitter_cy = orig_v;
        // Tangent vector perpendicular to emission direction for Line Emitter mode.
        let tan_x = -dir_rad.sin();
        let tan_y = dir_rad.cos();

        let mut sparks = Vec::with_capacity(count);
        for idx in 0..count {
            let mut life_rng =
                DeterministicRng::new(0, seed, (idx as u64 + 1).wrapping_mul(0x517c));
            let lifetime = life_rng.range_f32(0.55, 1.45);
            let phase_offset = life_rng.next_f32() * lifetime;
            let cycle_time = t + phase_offset;
            let generation = cycle_time.div_euclid(lifetime).round() as i64 as u64;
            let age = cycle_time.rem_euclid(lifetime);
            let norm_age = safe_clamp_f32(safe_div_f32(age, lifetime, 0.0), 0.0, 1.0);

            // Re-seed per particle generation so each respawn follows a fresh trajectory.
            let salt = (idx as u64 + 1)
                .wrapping_mul(0x9e37_79b9)
                .wrapping_add(generation.wrapping_mul(0xbf58_476d));
            let mut rng = DeterministicRng::new(0, seed, salt);

            let (p0x, p0y) = if line_emitter {
                let offset = rng.range_f32(-0.5, 0.5) * span * aspect;
                (emitter_cx + tan_x * offset, emitter_cy + tan_y * offset)
            } else {
                let jitter_r = rng.next_f32().sqrt() * span * 0.08;
                let jitter_a = rng.next_f32() * TAU;
                (
                    emitter_cx + jitter_a.cos() * jitter_r,
                    emitter_cy + jitter_a.sin() * jitter_r,
                )
            };

            let angle = dir_rad + rng.range_f32(-0.5, 0.5) * spread_rad;
            let v_mag = speed * rng.range_f32(0.35, 1.25);
            let v0x = angle.cos() * v_mag;
            let v0y = angle.sin() * v_mag;

            let (hx, hy) = ballistic_pos(p0x, p0y, v0x, v0y, gravity, drag, age);
            let tail_age = (age - streak_dt).max(0.0);
            let (tx, ty) = ballistic_pos(p0x, p0y, v0x, v0y, gravity, drag, tail_age);

            let radius = base_size * rng.range_f32(0.6, 1.35) * (1.0 - 0.35 * norm_age);
            let halo_r = (radius * 2.2).max(0.0015);
            let abx = hx - tx;
            let aby = hy - ty;
            let ab_len2 = abx * abx + aby * aby;
            let inv_ab_len2 = if ab_len2 > 1e-10 { 1.0 / ab_len2 } else { 0.0 };

            let min_x = tx.min(hx) - halo_r;
            let max_x = tx.max(hx) + halo_r;
            let min_y = ty.min(hy) - halo_r;
            let max_y = ty.max(hy) + halo_r;

            // Skip sparks completely outside the canonical frame rectangle.
            if max_x < 0.0 || min_x > aspect || max_y < 0.0 || min_y > 1.0 {
                continue;
            }

            let birth_fade = safe_clamp_f32(norm_age * 16.0, 0.0, 1.0);
            let death_fade = (1.0 - norm_age).powf(1.45);
            let flicker = 0.78 + 0.22 * (age * 38.0 + rng.next_f32() * TAU).sin();
            let brightness =
                intensity * birth_fade * death_fade * flicker * rng.range_f32(0.7, 1.3);
            let heat = safe_clamp_f32(1.0 - norm_age * 0.9, 0.0, 1.0);

            sparks.push(SparkSegment {
                ax: tx,
                ay: ty,
                abx,
                aby,
                inv_ab_len2,
                inv_r2: safe_div_f32(1.0, halo_r * halo_r, 1.0),
                min_x,
                max_x,
                min_y,
                max_y,
                brightness,
                heat,
            });
        }

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            // Stack-allocated active spark list intersecting this scanline (zero heap allocation).
            let mut active = [0usize; MAX_SPARK_PARTICLES];
            let mut active_len = 0usize;
            for (i, seg) in sparks.iter().enumerate() {
                if py >= seg.min_y
                    && py <= seg.max_y
                    && let Some(slot) = active.get_mut(active_len)
                {
                    *slot = i;
                    active_len += 1;
                }
            }

            if active_len == 0 {
                out_row.copy_from_slice(s_row);
                return;
            }

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let px = (x as f32 + 0.5) * inv_w * aspect;
                let mut add_r = 0.0_f32;
                let mut add_g = 0.0_f32;
                let mut add_b = 0.0_f32;
                let mut emit_peak = 0.0_f32;

                for &idx in active.iter().take(active_len) {
                    let Some(seg) = sparks.get(idx) else {
                        continue;
                    };
                    if px < seg.min_x || px > seg.max_x {
                        continue;
                    }
                    let apx = px - seg.ax;
                    let apy = py - seg.ay;
                    let proj = if seg.inv_ab_len2 > 0.0 {
                        safe_clamp_f32((apx * seg.abx + apy * seg.aby) * seg.inv_ab_len2, 0.0, 1.0)
                    } else {
                        1.0
                    };
                    let dx = apx - seg.abx * proj;
                    let dy = apy - seg.aby * proj;
                    let d2 = (dx * dx + dy * dy) * seg.inv_r2;
                    if d2 < 1.0 {
                        let soft = (1.0 - d2) * (1.0 - d2);
                        let core = (1.0 - (d2 * 4.0).min(1.0)).powi(2);
                        // Brightest at the moving head (proj = 1), tapering cleanly toward the tail.
                        let head_taper = 0.25 + 0.75 * proj;
                        let energy = (soft * 0.45 + core * 1.15) * head_taper * seg.brightness;
                        let local_heat = safe_clamp_f32(seg.heat * (0.45 + 0.55 * proj), 0.0, 1.0);
                        let cr = tail_r + (core_r - tail_r) * local_heat;
                        let cg = tail_g + (core_g - tail_g) * local_heat;
                        let cb = tail_b + (core_b - tail_b) * local_heat;
                        add_r += cr * energy;
                        add_g += cg * energy;
                        add_b += cb * energy;
                        emit_peak += energy;
                    }
                }

                if emit_peak <= 1e-6 {
                    *o = *s;
                } else {
                    let out_a = safe_clamp_f32(s.a + emit_peak.min(1.0) * (1.0 - s.a), 0.0, 1.0);
                    *o = Rgba32F::new(s.r + add_r, s.g + add_g, s.b + add_b, out_a);
                }
            }
        })
    }
}

/// Returns static descriptors for every plugin in the Particulae Legales suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// Instantiates every plugin in the Particulae Legales suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![
        Box::new(AmbientEmbersEffect),
        Box::new(WeatherDriftEffect),
        Box::new(SparkBurstEffect),
    ]
}

bulldog_ofx::register_ofx_suite!(
    (
        PARTICULAE_AMBIENT_EMBERS,
        c"br.com.bulldog.complements.particulae_legales.ambient_embers",
        1,
        0,
        || Box::new(AmbientEmbersEffect)
    ),
    (
        PARTICULAE_WEATHER_DRIFT,
        c"br.com.bulldog.complements.particulae_legales.weather_drift",
        1,
        0,
        || Box::new(WeatherDriftEffect)
    ),
    (
        PARTICULAE_SPARK_BURST,
        c"br.com.bulldog.complements.particulae_legales.spark_burst",
        1,
        0,
        || Box::new(SparkBurstEffect)
    ),
);

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, NeverAbort, ParamValue, RectD, RectI};
    use bulldog_ofx::validate_suite;

    use super::*;

    #[test]
    fn embers_random_access_determinism_and_particle_bound() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = AmbientEmbersEffect;
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        for px in src.pixels_mut() {
            *px = Rgba32F::BLACK;
        }

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        // Hostile particle count far above ceiling must be clamped cleanly.
        params.insert("max_particles", ParamValue::Int(10_000_000));
        params.insert("density", ParamValue::Double(0.9));

        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
        };

        let mut f100_a = pool.acquire(32, 32).unwrap();
        let mut f5 = pool.acquire(32, 32).unwrap();
        let mut f100_b = pool.acquire(32, 32).unwrap();
        effect
            .render(&inputs, &mut f100_a, &params, &mk_ctx(100.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f5, &params, &mk_ctx(5.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f100_b, &params, &mk_ctx(100.0), &mut pool)
            .unwrap();

        assert_eq!(f100_a, f100_b);
        assert_ne!(f100_a, f5);
    }

    #[test]
    fn weather_drift_is_deterministic_handles_snow_and_rain_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = WeatherDriftEffect;
        let mut id_params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_params, 0.0), None);
        id_params.insert("density", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&id_params, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 32).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);

        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 32),
            rod: RectD::new(0.0, 0.0, 48.0, 32.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
        };

        for style in 0..WEATHER_STYLES.len() {
            let mut params = ParamSet::defaults_from(&effect.descriptor().params);
            params.insert("style", ParamValue::Choice(style));
            // Hostile particle count far above ceiling must be clamped cleanly.
            params.insert("particle_count", ParamValue::Int(10_000_000));
            params.insert("density", ParamValue::Double(0.85));
            params.insert("size", ParamValue::Double(0.02));

            let mut f60_a = pool.acquire(1, 1).unwrap();
            let mut f12 = pool.acquire(1, 1).unwrap();
            let mut f60_b = pool.acquire(1, 1).unwrap();
            effect
                .render(&inputs, &mut f60_a, &params, &mk_ctx(60.0), &mut pool)
                .unwrap();
            effect
                .render(&inputs, &mut f12, &params, &mk_ctx(12.0), &mut pool)
                .unwrap();
            effect
                .render(&inputs, &mut f60_b, &params, &mk_ctx(60.0), &mut pool)
                .unwrap();

            assert_eq!(f60_a, f60_b);
            assert_ne!(f60_a, f12);
            assert!(
                f60_a.pixels().iter().any(|p| p.a > 0.1 && p.b > 0.5),
                "style {style} should render visible precipitation over alpha"
            );
            assert!(
                f60_a.pixels().iter().all(|p| p.r.is_finite()
                    && p.g.is_finite()
                    && p.b.is_finite()
                    && p.a.is_finite())
            );
        }
    }

    #[test]
    fn spark_burst_is_deterministic_handles_modes_gravity_and_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = SparkBurstEffect;
        let mut id_params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_params, 0.0), None);
        id_params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&id_params, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(64, 48).unwrap();
        src.pixels_mut().fill(Rgba32F::TRANSPARENT);

        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 64, 48),
            rod: RectD::new(0.0, 0.0, 64.0, 48.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
        };

        for mode in 0..SPARK_EMITTER_MODES.len() {
            let mut params = ParamSet::defaults_from(&effect.descriptor().params);
            params.insert("emitter_mode", ParamValue::Choice(mode));
            params.insert("particle_count", ParamValue::Int(10_000_000));
            params.insert("intensity", ParamValue::Double(1.2));
            params.insert("size", ParamValue::Double(0.014));

            let mut f40_a = pool.acquire(1, 1).unwrap();
            let mut f8 = pool.acquire(1, 1).unwrap();
            let mut f40_b = pool.acquire(1, 1).unwrap();
            effect
                .render(&inputs, &mut f40_a, &params, &mk_ctx(40.0), &mut pool)
                .unwrap();
            effect
                .render(&inputs, &mut f8, &params, &mk_ctx(8.0), &mut pool)
                .unwrap();
            effect
                .render(&inputs, &mut f40_b, &params, &mk_ctx(40.0), &mut pool)
                .unwrap();

            assert_eq!(f40_a, f40_b);
            assert_ne!(f40_a, f8);
            assert!(
                f40_a.pixels().iter().any(|p| p.r > 0.25 && p.a > 0.1),
                "emitter mode {mode} should emit visible warm sparks"
            );
            assert!(
                f40_a.pixels().iter().all(|p| p.r.is_finite()
                    && p.g.is_finite()
                    && p.b.is_finite()
                    && p.a.is_finite())
            );
        }

        // Positive gravity (downward in OpenFX +Y up) must shift spark energy lower than negative gravity.
        let mut down_params = ParamSet::defaults_from(&effect.descriptor().params);
        down_params.insert("direction", ParamValue::Double(0.0));
        down_params.insert("spread", ParamValue::Double(20.0));
        down_params.insert("gravity", ParamValue::Double(2.5));
        down_params.insert("size", ParamValue::Double(0.015));

        let mut up_params = down_params.clone();
        up_params.insert("gravity", ParamValue::Double(-2.5));

        let mut down_out = pool.acquire(1, 1).unwrap();
        let mut up_out = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &inputs,
                &mut down_out,
                &down_params,
                &mk_ctx(15.0),
                &mut pool,
            )
            .unwrap();
        effect
            .render(&inputs, &mut up_out, &up_params, &mk_ctx(15.0), &mut pool)
            .unwrap();

        let mean_y = |frame: &LinearFrame| -> f32 {
            let mut sum_w = 0.0_f32;
            let mut sum_yw = 0.0_f32;
            for y in 0..frame.height() {
                for x in 0..frame.width() {
                    let p = frame.get_pixel(x, y).unwrap_or(Rgba32F::TRANSPARENT);
                    let w = p.r.max(0.0);
                    sum_w += w;
                    sum_yw += w * y as f32;
                }
            }
            safe_div_f32(sum_yw, sum_w, 0.0)
        };
        assert!(
            mean_y(&down_out) < mean_y(&up_out),
            "positive gravity should pull sparks below negative gravity"
        );
    }
}
