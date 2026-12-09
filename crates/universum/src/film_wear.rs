//! **Bulldog Film Wear** — Procedural celluloid dust, vertical scratches, gate weave, and flicker.
//!
//! Deterministically synthesizes drifting vertical projector emulsion scratches, frame-locked
//! dust specks and hairs, micro-oscillating projector gate weave, and lamp luminance flicker.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, DeterministicRng, EffectContext, EffectDescriptor,
    EffectPlugin, IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, frame_time_to_key, hash_u64, render_rows_parallel, safe_clamp_f32,
    safe_div_f32, sanitize_f32, sanitize_f64,
};

/// OpenFX identifier for the Universum Film Wear archival celluloid aging effect.
pub const FILM_WEAR_ID: &str = "br.com.bulldog.complements.universum.film_wear";

const MAX_SCRATCHES: usize = 16;
const MAX_SPECKS: usize = 64;

#[derive(Clone, Copy)]
struct ScratchLine {
    u: f32,
    width: f32,
    strength: f32,
    bright: bool,
    wobble_freq: f32,
    wobble_phase: f32,
}

#[derive(Clone, Copy)]
struct DustSpeck {
    u: f32,
    v: f32,
    rx: f32,
    ry: f32,
    strength: f32,
    bright: bool,
}

/// Procedural archival film damage generator (scratches, dust, gate weave, projector flicker).
#[derive(Debug, Default)]
pub struct FilmWearEffect;

impl EffectPlugin for FilmWearEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: FILM_WEAR_ID.to_owned(),
            label: "Bulldog Film Wear".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Deterministic celluloid film damage featuring drifting vertical emulsion scratches, frame dust specks, gate weave, and projector lamp flicker."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "scratches",
                    "Vertical Scratches",
                    "Intensity and visibility of drifting vertical film scratches",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "dust",
                    "Dust & Specks",
                    "Density and opacity of frame-seeded celluloid dust and hairs",
                    0.50,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "gate_weave",
                    "Gate Weave",
                    "Subtle deterministic horizontal and vertical projector frame wobble",
                    0.25,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "flicker",
                    "Projector Flicker",
                    "Deterministic shutter/lamp luminance variation per frame",
                    0.18,
                    0.0,
                    0.6,
                ),
                ParamDescriptor::double(
                    "age_warmth",
                    "Archival Tint",
                    "Subtle aged celluloid warmth and contrast fade",
                    0.15,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic scratch and dust sequence seed",
                    41,
                    0,
                    10_000,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and aged film output (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let scr = params.get_double("scratches", 0.55, 0.0, 1.0);
        let dst = params.get_double("dust", 0.50, 0.0, 1.0);
        let wv = params.get_double("gate_weave", 0.25, 0.0, 1.0);
        let flk = params.get_double("flicker", 0.18, 0.0, 0.6);
        let warm = params.get_double("age_warmth", 0.15, 0.0, 1.0);
        if mix <= 1e-6 || (scr <= 1e-6 && dst <= 1e-6 && wv <= 1e-6 && flk <= 1e-6 && warm <= 1e-6)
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
        let scratches_amt = params.get_double("scratches", 0.55, 0.0, 1.0) as f32;
        let dust_amt = params.get_double("dust", 0.50, 0.0, 1.0) as f32;
        let weave_amt = params.get_double("gate_weave", 0.25, 0.0, 1.0) as f32;
        let flicker_amt = params.get_double("flicker", 0.18, 0.0, 0.6) as f32;
        let age_warmth = params.get_double("age_warmth", 0.15, 0.0, 1.0) as f32;
        let seed = params.get_int("seed", 41, 0, 10_000) as u64;
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if mix <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let t = sanitize_f64(ctx.frame_time, 0.0).clamp(-1e6, 1e6) as f32;
        let frame_key = frame_time_to_key(ctx.frame_time);

        // Smooth deterministic projector gate weave.
        let weave_u = ((t * 0.73).sin() * 0.6 + (t * 1.91 + 1.4).sin() * 0.4) * 0.005 * weave_amt;
        let weave_v = ((t * 0.59 + 0.7).cos() * 0.6 + (t * 2.17).sin() * 0.4) * 0.006 * weave_amt;

        // Deterministic frame-locked lamp flicker.
        let fh = hash_u64(frame_key ^ seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let f_rand = ((fh & 0xFFFF) as f32 / 65_535.0) * 2.0 - 1.0;
        let flicker_gain = (1.0 + f_rand * flicker_amt).max(0.25);

        // Synthesize drifting vertical scratches (persistent across short frame intervals).
        let scratch_count =
            ((scratches_amt * MAX_SCRATCHES as f32).round() as usize).min(MAX_SCRATCHES);
        let mut scratch_list = [ScratchLine {
            u: 0.5,
            width: 0.001,
            strength: 0.0,
            bright: true,
            wobble_freq: 1.0,
            wobble_phase: 0.0,
        }; MAX_SCRATCHES];
        for (i, slot) in scratch_list.iter_mut().take(scratch_count).enumerate() {
            let bucket = (t * 0.25 + (i as f32) * 0.37).floor() as i64 as u64;
            let mut rng = DeterministicRng::new(bucket, seed, (i as u64 + 1).wrapping_mul(0x517C));
            let base_u = rng.next_f32();
            let drift = (t * rng.range_f32(-0.004, 0.004)).sin() * 0.02;
            *slot = ScratchLine {
                u: (base_u + drift).rem_euclid(1.0),
                width: rng.range_f32(0.0005, 0.0018),
                strength: rng.range_f32(0.35, 0.95) * scratches_amt,
                bright: rng.next_f32() > 0.42,
                wobble_freq: rng.range_f32(2.0, 9.0),
                wobble_phase: rng.range_f32(0.0, core::f32::consts::TAU),
            };
        }

        // Synthesize single-frame dust specks & micro-hairs.
        let speck_count = ((dust_amt * MAX_SPECKS as f32).round() as usize).min(MAX_SPECKS);
        let mut specks = [DustSpeck {
            u: 0.0,
            v: 0.0,
            rx: 0.001,
            ry: 0.001,
            strength: 0.0,
            bright: false,
        }; MAX_SPECKS];
        let mut dust_rng = DeterministicRng::new(frame_key, seed, 0xD1B5_4A32);
        for slot in specks.iter_mut().take(speck_count) {
            let is_hair = dust_rng.next_f32() > 0.82;
            let rx = if is_hair {
                dust_rng.range_f32(0.004, 0.016)
            } else {
                dust_rng.range_f32(0.0012, 0.005)
            };
            let ry = if is_hair {
                dust_rng.range_f32(0.0007, 0.0016)
            } else {
                dust_rng.range_f32(0.0012, 0.005)
            };
            *slot = DustSpeck {
                u: dust_rng.next_f32(),
                v: dust_rng.next_f32(),
                rx,
                ry,
                strength: dust_rng.range_f32(0.45, 1.0) * dust_amt,
                bright: dust_rng.next_f32() > 0.55,
            };
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            // Filter specks whose vertical span intersects this row.
            let mut active_specks = [0usize; MAX_SPECKS];
            let mut active_len = 0usize;
            for (idx, sp) in specks.iter().take(speck_count).enumerate() {
                if (v - sp.v).abs() <= sp.ry * 1.4
                    && let Some(slot) = active_specks.get_mut(active_len)
                {
                    *slot = idx;
                    active_len += 1;
                }
            }

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let u = (x as f32 + 0.5) * inv_w;

                let base = if weave_amt > 1e-5 {
                    let su = safe_clamp_f32(u + weave_u, 0.0, 1.0);
                    let sv = safe_clamp_f32(v + weave_v, 0.0, 1.0);
                    src.sample_bilinear(su, sv, true).sanitized()
                } else {
                    clean
                };

                let mut r = base.r.max(0.0) * flicker_gain;
                let mut g = base.g.max(0.0) * flicker_gain;
                let mut b = base.b.max(0.0) * flicker_gain;

                // Archival warm sepia lift & gentle contrast fade.
                if age_warmth > 1e-5 {
                    let lift = 0.025 * age_warmth;
                    r = r * (1.0 + 0.06 * age_warmth) + lift * 1.1;
                    g += lift * 0.9;
                    b = b * (1.0 - 0.12 * age_warmth) + lift * 0.55;
                }

                // Vertical scratches.
                for sc in scratch_list.iter().take(scratch_count) {
                    let wobble = (v * sc.wobble_freq + sc.wobble_phase).sin() * 0.0018;
                    let du = (u - (sc.u + wobble)).abs();
                    if du < sc.width {
                        let cov = (1.0 - du / sc.width) * sc.strength;
                        if sc.bright {
                            let add = cov * 0.85;
                            r += add;
                            g += add * 0.96;
                            b += add * 0.88;
                        } else {
                            let mul = (1.0 - cov * 0.85).max(0.05);
                            r *= mul;
                            g *= mul;
                            b *= mul;
                        }
                    }
                }

                // Frame dust specks & hairs.
                for &sp_idx in active_specks.iter().take(active_len) {
                    if let Some(sp) = specks.get(sp_idx) {
                        let dx = (u - sp.u) * aspect / sp.rx.max(1e-4);
                        let dy = (v - sp.v) / sp.ry.max(1e-4);
                        let d2 = dx * dx + dy * dy;
                        if d2 < 1.0 {
                            let cov = (1.0 - d2) * sp.strength;
                            if sp.bright {
                                let add = cov * 0.75;
                                r += add;
                                g += add * 0.95;
                                b += add * 0.85;
                            } else {
                                let mul = (1.0 - cov * 0.9).max(0.04);
                                r *= mul;
                                g *= mul;
                                b *= mul;
                            }
                        }
                    }
                }

                let aged = Rgba32F::new(
                    sanitize_f32(r, 0.0).max(0.0),
                    sanitize_f32(g, 0.0).max(0.0),
                    sanitize_f32(b, 0.0).max(0.0),
                    base.a,
                );
                *o = if mix >= 1.0 - 1e-6 {
                    aged
                } else {
                    clean.lerp(aged, mix)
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

    #[test]
    fn film_wear_is_deterministic_varies_across_frames_and_respects_identity() {
        let effect = FilmWearEffect;
        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&params, 0.0), None);
        params.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 48).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.4, 0.4, 0.4, 1.0));

        let mk_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 48, 48),
            rod: RectD::new(0.0, 0.0, 48.0, 48.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let active = ParamSet::defaults_from(&effect.descriptor().params);

        let mut f10_a = pool.acquire(1, 1).unwrap();
        let mut f20 = pool.acquire(1, 1).unwrap();
        let mut f10_b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut f10_a, &active, &mk_ctx(10.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f20, &active, &mk_ctx(20.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut f10_b, &active, &mk_ctx(10.0), &mut pool)
            .unwrap();

        assert_eq!(f10_a, f10_b);
        assert_ne!(f10_a, f20);
        assert_ne!(f10_a, src);
    }
}
