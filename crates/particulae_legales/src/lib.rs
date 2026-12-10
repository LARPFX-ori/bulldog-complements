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

pub mod bounce_sparks;
pub mod constellation_net;
pub mod dust_motes;
pub mod fog_layer;
pub mod particle_matrix;
pub mod ribbon_wave;
pub mod starfield_space;
pub mod terrain_mesh;
pub mod water_caustics;
pub use bounce_sparks::{BOUNCE_SPARKS_ID, BounceSparksEffect};
pub use constellation_net::{CONSTELLATION_NET_ID, ConstellationNetEffect};
pub use dust_motes::{DUST_MOTES_ID, DustMotesEffect};
pub use fog_layer::{FOG_LAYER_ID, FogLayerEffect};
pub use particle_matrix::{PARTICLE_MATRIX_ID, ParticleMatrixEffect};
pub use ribbon_wave::{RIBBON_WAVE_ID, RibbonWaveEffect};
pub use starfield_space::{STARFIELD_SPACE_ID, StarfieldSpaceGenerator};
pub use terrain_mesh::{TERRAIN_MESH_ID, TerrainMeshEffect};
pub use water_caustics::{WATER_CAUSTICS_ID, WaterCausticsEffect};

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, DeterministicRng, EffectContext, EffectDescriptor,
    EffectPlugin, IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, hash_u64, render_rows_parallel, safe_clamp_f32, safe_div_f32,
    sanitize_f64,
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
    fn supports_generator_context(&self) -> bool {
        true
    }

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
    fn supports_generator_context(&self) -> bool {
        true
    }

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
    fn supports_generator_context(&self) -> bool {
        true
    }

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

/// OpenFX identifier for the Particulae Legales Drift Smoke effect.
pub const DRIFT_SMOKE_ID: &str = "br.com.bulldog.complements.particulae_legales.drift_smoke";

const DEFAULT_SMOKE_COLOR: [f64; 4] = [0.82, 0.85, 0.9, 1.0];
const DEFAULT_SMOKE_SHADOW: [f64; 4] = [0.18, 0.21, 0.26, 1.0];

#[inline]
fn quintic_fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn lattice_hash_3d(ix: i32, iy: i32, iz: i32, seed: u64) -> f32 {
    let hx = (ix as u32 as u64).wrapping_mul(0x9e37_79b1_85eb_ca87);
    let hy = (iy as u32 as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
    let hz = (iz as u32 as u64).wrapping_mul(0x1656_67b1_9e37_79f9);
    let h = hash_u64(hx ^ hy ^ hz ^ seed);
    ((h >> 40) as f32) * (1.0 / 16_777_216.0)
}

#[inline]
fn value_noise_3d(x: f32, y: f32, z: f32, seed: u64) -> f32 {
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let iz = z.floor() as i32;
    let fx = quintic_fade(x - ix as f32);
    let fy = quintic_fade(y - iy as f32);
    let fz = quintic_fade(z - iz as f32);

    let c000 = lattice_hash_3d(ix, iy, iz, seed);
    let c100 = lattice_hash_3d(ix.wrapping_add(1), iy, iz, seed);
    let c010 = lattice_hash_3d(ix, iy.wrapping_add(1), iz, seed);
    let c110 = lattice_hash_3d(ix.wrapping_add(1), iy.wrapping_add(1), iz, seed);
    let c001 = lattice_hash_3d(ix, iy, iz.wrapping_add(1), seed);
    let c101 = lattice_hash_3d(ix.wrapping_add(1), iy, iz.wrapping_add(1), seed);
    let c011 = lattice_hash_3d(ix, iy.wrapping_add(1), iz.wrapping_add(1), seed);
    let c111 = lattice_hash_3d(
        ix.wrapping_add(1),
        iy.wrapping_add(1),
        iz.wrapping_add(1),
        seed,
    );

    let x00 = c000 + (c100 - c000) * fx;
    let x10 = c010 + (c110 - c010) * fx;
    let x01 = c001 + (c101 - c001) * fx;
    let x11 = c011 + (c111 - c011) * fx;

    let y0 = x00 + (x10 - x00) * fy;
    let y1 = x01 + (x11 - x01) * fy;
    y0 + (y1 - y0) * fz
}

#[inline]
fn fbm_smoke_3d(mut x: f32, mut y: f32, mut z: f32, seed: u64) -> f32 {
    let mut sum = 0.0_f32;
    let mut amp = 0.5_f32;
    let mut norm = 0.0_f32;
    for oct in 0..4u64 {
        sum += value_noise_3d(x, y, z, seed.wrapping_add(oct.wrapping_mul(0x517c_c1b7))) * amp;
        norm += amp;
        // Slight octave rotation suppresses axis-aligned lattice artifacts.
        let nx = x * 1.62 - y * 1.18 + 3.1;
        let ny = x * 1.18 + y * 1.62 - 2.7;
        x = nx;
        y = ny;
        z = z * 1.85 + 1.3;
        amp *= 0.5;
    }
    safe_div_f32(sum, norm, 0.5)
}

#[inline]
fn curl_offset_2d(x: f32, y: f32, z: f32, seed: u64) -> (f32, f32) {
    let eps = 0.08_f32;
    let inv_2e = 0.5 / eps;
    let d_dy = (value_noise_3d(x, y + eps, z, seed) - value_noise_3d(x, y - eps, z, seed)) * inv_2e;
    let d_dx = (value_noise_3d(x + eps, y, z, seed) - value_noise_3d(x - eps, y, z, seed)) * inv_2e;
    (d_dy, -d_dx)
}

/// Stateless deterministic volumetric smoke and atmospheric mist advected by
/// divergence-free curl noise in linear light.
#[derive(Debug, Default)]
pub struct DriftSmokeEffect;

impl EffectPlugin for DriftSmokeEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: DRIFT_SMOKE_ID.to_owned(),
            label: "Bulldog Drift Smoke".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description: "Deterministic volumetric smoke and mist advected by divergence-free curl noise with soft self-shadowing in linear light.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "density",
                    "Density",
                    "Master opacity of generated smoke and mist (0 = off)",
                    0.6,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "scale",
                    "Scale",
                    "Spatial frequency of smoke plumes relative to frame height",
                    3.2,
                    0.5,
                    12.0,
                ),
                ParamDescriptor::double(
                    "turbulence",
                    "Curl Turbulence",
                    "Strength of divergence-free curl advection swirling the plumes",
                    0.65,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "wind_x",
                    "Wind X",
                    "Horizontal smoke drift speed",
                    0.35,
                    -2.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "wind_y",
                    "Wind Y",
                    "Vertical rise/fall drift speed (+Y rises upward)",
                    0.25,
                    -2.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "evolution",
                    "Evolution",
                    "Internal billowing evolution rate over timeline time",
                    0.4,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "softness",
                    "Softness",
                    "Billow contrast (lower = wispy plumes, higher = uniform mist)",
                    0.5,
                    0.05,
                    1.0,
                ),
                ParamDescriptor::double(
                    "vertical_fade",
                    "Ground Bias",
                    "Concentrates mist near the bottom edge (0 = uniform, 1 = ground fog)",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::rgba(
                    "color",
                    "Lit Smoke Color",
                    "Linear color of illuminated smoke crests",
                    DEFAULT_SMOKE_COLOR,
                ),
                ParamDescriptor::rgba(
                    "shadow_color",
                    "Shadow Smoke Color",
                    "Linear color of dense shaded smoke interiors",
                    DEFAULT_SMOKE_SHADOW,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed selecting smoke field topology",
                    303,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("density", 0.6, 0.0, 1.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let density = params.get_double("density", 0.6, 0.0, 1.0) as f32;
        if density <= 1e-6 {
            return output.copy_from(src);
        }

        let scale = params.get_double("scale", 3.2, 0.5, 12.0) as f32;
        let turbulence = params.get_double("turbulence", 0.65, 0.0, 2.0) as f32;
        let wind_x = params.get_double("wind_x", 0.35, -2.0, 2.0) as f32;
        let wind_y = params.get_double("wind_y", 0.25, -2.0, 2.0) as f32;
        let evolution = params.get_double("evolution", 0.4, 0.0, 2.0) as f32;
        let softness = params.get_double("softness", 0.5, 0.05, 1.0) as f32;
        let vertical_fade = params.get_double("vertical_fade", 0.35, 0.0, 1.0) as f32;
        let [lr, lg, lb, _] = params.get_rgba("color", DEFAULT_SMOKE_COLOR);
        let [sr, sg, sb, _] = params.get_rgba("shadow_color", DEFAULT_SMOKE_SHADOW);
        let seed = params.get_int("seed", 303, 0, 999_999) as u64;

        let t = (sanitize_f64(ctx.frame_time, 0.0) * 0.04) as f32;
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        let curl_seed = hash_u64(seed.wrapping_add(0x2545_f491));
        let bg_seed = hash_u64(seed.wrapping_add(0x94d0_49bb));
        let lo_edge = (0.48 - 0.38 * softness).max(0.05);
        let hi_edge = (0.58 + 0.38 * softness).min(0.98);
        let inv_edge = safe_div_f32(1.0, hi_edge - lo_edge, 1.0);
        let z_fg = t * evolution;
        let z_bg = t * evolution * 0.65 + 7.3;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            // Ground-mist vertical weighting: OpenFX +Y is up, so v=0 is bottom.
            let v_weight = 1.0 - vertical_fade * (v * v);
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let u = (x as f32 + 0.5) * inv_w * aspect;

                // Foreground billowing layer advected by divergence-free curl velocity.
                let fx = u * scale - t * wind_x;
                let fy = v * scale - t * wind_y;
                let (cx, cy) = if turbulence > 1e-4 {
                    let (vx, vy) = curl_offset_2d(fx * 0.55, fy * 0.55, z_fg, curl_seed);
                    (vx * turbulence * 0.65, vy * turbulence * 0.65)
                } else {
                    (0.0, 0.0)
                };
                let ax = fx + cx;
                let ay = fy + cy;
                let fg_raw = fbm_smoke_3d(ax, ay, z_fg, seed);

                // Background parallax haze layer drifting slower at lower frequency.
                let bx = u * (scale * 0.58) - t * wind_x * 0.55 + cx * 0.4;
                let by = v * (scale * 0.58) - t * wind_y * 0.55 + cy * 0.4;
                let bg_raw = fbm_smoke_3d(bx, by, z_bg, bg_seed);

                let combined = fg_raw * 0.68 + bg_raw * 0.32;
                let shaped_t = safe_clamp_f32((combined - lo_edge) * inv_edge, 0.0, 1.0);
                let billow = shaped_t * shaped_t * (3.0 - 2.0 * shaped_t);
                let alpha = safe_clamp_f32(billow * density * v_weight, 0.0, 1.0);

                if alpha <= 1e-5 {
                    *o = *s;
                    continue;
                }

                // Cheap directional volumetric self-shadowing from upper-left key light.
                let lit_sample = value_noise_3d(ax - 0.18, ay + 0.24, z_fg, seed);
                let slope = safe_clamp_f32(0.55 + (fg_raw - lit_sample) * 1.85, 0.0, 1.0);
                let r = sr + (lr - sr) * slope;
                let g = sg + (lg - sg) * slope;
                let b = sb + (lb - sb) * slope;
                *o = Rgba32F::new(r, g, b, alpha).over(*s);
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
        Box::new(DriftSmokeEffect),
        Box::new(DustMotesEffect),
        Box::new(FogLayerEffect),
        Box::new(ConstellationNetEffect),
        Box::new(WaterCausticsEffect),
        Box::new(ParticleMatrixEffect),
        Box::new(RibbonWaveEffect),
        Box::new(BounceSparksEffect),
        Box::new(TerrainMeshEffect),
        Box::new(StarfieldSpaceGenerator),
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
    (
        PARTICULAE_DRIFT_SMOKE,
        c"br.com.bulldog.complements.particulae_legales.drift_smoke",
        1,
        0,
        || Box::new(DriftSmokeEffect)
    ),
    (
        PARTICULAE_DUST_MOTES,
        c"br.com.bulldog.complements.particulae_legales.dust_motes",
        1,
        0,
        || Box::new(DustMotesEffect)
    ),
    (
        PARTICULAE_FOG_LAYER,
        c"br.com.bulldog.complements.particulae_legales.fog_layer",
        1,
        0,
        || Box::new(FogLayerEffect)
    ),
    (
        PARTICULAE_CONSTELLATION_NET,
        c"br.com.bulldog.complements.particulae_legales.constellation_net",
        1,
        0,
        || Box::new(ConstellationNetEffect)
    ),
    (
        PARTICULAE_WATER_CAUSTICS,
        c"br.com.bulldog.complements.particulae_legales.water_caustics",
        1,
        0,
        || Box::new(WaterCausticsEffect)
    ),
    (
        PARTICULAE_PARTICLE_MATRIX,
        c"br.com.bulldog.complements.particulae_legales.particle_matrix",
        1,
        0,
        || Box::new(ParticleMatrixEffect)
    ),
    (
        PARTICULAE_RIBBON_WAVE,
        c"br.com.bulldog.complements.particulae_legales.ribbon_wave",
        1,
        0,
        || Box::new(RibbonWaveEffect)
    ),
    (
        PARTICULAE_BOUNCE_SPARKS,
        c"br.com.bulldog.complements.particulae_legales.bounce_sparks",
        1,
        0,
        || Box::new(BounceSparksEffect)
    ),
    (
        PARTICULAE_TERRAIN_MESH,
        c"br.com.bulldog.complements.particulae_legales.terrain_mesh",
        1,
        0,
        || Box::new(TerrainMeshEffect)
    ),
    (
        PARTICULAE_STARFIELD_SPACE,
        c"br.com.bulldog.complements.particulae_legales.starfield_space",
        1,
        0,
        || Box::new(StarfieldSpaceGenerator)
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
            ..Default::default()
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
            ..Default::default()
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
            ..Default::default()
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

    #[test]
    fn drift_smoke_is_deterministic_drifts_respects_ground_bias_and_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = DriftSmokeEffect;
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
            ..Default::default()
        };

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("density", ParamValue::Double(0.85));
        params.insert("vertical_fade", ParamValue::Double(0.95));

        let mut f50_a = pool.acquire(1, 1).unwrap();
        let mut f10 = pool.acquire(1, 1).unwrap();
        let mut f50_b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut f50_a, &params, &mk_ctx(50.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f10, &params, &mk_ctx(10.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f50_b, &params, &mk_ctx(50.0), &mut pool)
            .unwrap();

        assert_eq!(f50_a, f50_b);
        assert_ne!(f50_a, f10);

        // Ground bias concentrates smoke alpha in the lower rows (small y) vs upper rows.
        let mut lower_alpha = 0.0_f32;
        let mut upper_alpha = 0.0_f32;
        for x in 0..48u32 {
            for y in 0..10u32 {
                lower_alpha += f50_a.get_pixel(x, y).unwrap().a;
            }
            for y in 22..32u32 {
                upper_alpha += f50_a.get_pixel(x, y).unwrap().a;
            }
        }
        assert!(
            lower_alpha > upper_alpha * 1.5 && lower_alpha > 1.0,
            "ground bias should concentrate mist near bottom: lower={lower_alpha} upper={upper_alpha}"
        );
    }
}
