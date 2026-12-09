//! **Bulldog Codec Corrupt** — Deterministic macroblock compression, bit-error, and chroma-block artifacts.
//!
//! Simulates heavy DCT-style block quantization, displaced/duplicated corrupted macroblocks,
//! chroma subsampling block bleed, and stepped bit-depth posterization deterministically per frame.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    frame_time_to_key, hash_u64, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Universum Codec Corrupt digital compression artifact effect.
pub const CODEC_CORRUPT_ID: &str = "br.com.bulldog.complements.universum.codec_corrupt";

/// Deterministic macroblock quantization, displaced packet-loss blocks, and chroma-bleed simulator.
#[derive(Debug, Default)]
pub struct CodecCorruptEffect;

#[inline]
fn quantize_level(v: f32, levels: f32) -> f32 {
    if levels <= 1.0 {
        return v;
    }
    let s = safe_clamp_f32(v.max(0.0).sqrt(), 0.0, 1.0);
    let q = (s * levels).round() / levels;
    q * q
}

impl EffectPlugin for CodecCorruptEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CODEC_CORRUPT_ID.to_owned(),
            label: "Bulldog Codec Corrupt".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "Deterministic digital compression corruption featuring macroblock quantization, displaced packet-loss blocks, bit-depth stepping, and chroma block bleed."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "block_size",
                    "Macroblock Size",
                    "Resolution-normalized macroblock pitch relative to frame height",
                    0.025,
                    0.005,
                    0.12,
                ),
                ParamDescriptor::double(
                    "corruption",
                    "Packet Corruption",
                    "Fraction of macroblocks exhibiting displaced or inverted bit-error corruption",
                    0.28,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "quantize",
                    "Compression Quantize",
                    "Strength of flat macroblock averaging and color bit-depth stepping",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "chroma_damage",
                    "Chroma Block Bleed",
                    "Color subsampling block offset and green/magenta macroblock tint errors",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic corruption pattern seed",
                    83,
                    0,
                    10_000,
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and corrupted stream (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        let corr = params.get_double("corruption", 0.28, 0.0, 1.0);
        let quant = params.get_double("quantize", 0.55, 0.0, 1.0);
        let chr = params.get_double("chroma_damage", 0.35, 0.0, 1.0);
        if mix <= 1e-6 || (corr <= 1e-6 && quant <= 1e-6 && chr <= 1e-6) {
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
        let block_norm = params.get_double("block_size", 0.025, 0.005, 0.12) as f32;
        let corruption = params.get_double("corruption", 0.28, 0.0, 1.0) as f32;
        let quantize = params.get_double("quantize", 0.55, 0.0, 1.0) as f32;
        let chroma_damage = params.get_double("chroma_damage", 0.35, 0.0, 1.0) as f32;
        let seed = params.get_int("seed", 83, 0, 10_000) as u64;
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

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let block_u = safe_div_f32(block_norm, aspect, block_norm).max(inv_w);
        let block_v = block_norm.max(inv_h);
        let frame_key = frame_time_to_key(ctx.frame_time);
        let levels = (28.0 - quantize * 22.0).max(4.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let by = (v / block_v).floor() as i64 as u64;
            let bv_center = ((by as f32) + 0.5) * block_v;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let u = (x as f32 + 0.5) * inv_w;
                let bx = (u / block_u).floor() as i64 as u64;
                let bu_center = ((bx as f32) + 0.5) * block_u;

                let h_blk = hash_u64(
                    bx.wrapping_mul(0x9E37_79B9)
                        ^ by.wrapping_mul(0xBF58_476D)
                        ^ frame_key
                        ^ seed.wrapping_mul(0x517C_C1B7),
                );
                let prob = ((h_blk & 0xFFFF) as f32) / 65_535.0;
                let corrupted = prob < corruption * 0.42;

                // Displaced macroblock sampling on packet-loss hits.
                let (su, sv) = if corrupted {
                    let dx = ((((h_blk >> 16) & 0xFF) as f32 / 127.5) - 1.0) * block_u * 4.5;
                    let dy = ((((h_blk >> 24) & 0xFF) as f32 / 127.5) - 1.0) * block_v * 2.5;
                    (
                        safe_clamp_f32(u + dx, 0.0, 1.0),
                        safe_clamp_f32(v + dy, 0.0, 1.0),
                    )
                } else {
                    (u, v)
                };

                let detail_px = src.sample_bilinear(su, sv, true).sanitized();
                let block_px = src
                    .sample_bilinear(
                        safe_clamp_f32(bu_center, 0.0, 1.0),
                        safe_clamp_f32(bv_center, 0.0, 1.0),
                        true,
                    )
                    .sanitized();

                // Blend fine detail toward flat macroblock DC average based on `quantize`.
                let dc_weight = if corrupted {
                    (quantize * 0.85 + 0.15).min(1.0)
                } else {
                    quantize * 0.65
                };
                let mut r = detail_px.r + (block_px.r - detail_px.r) * dc_weight;
                let mut g = detail_px.g + (block_px.g - detail_px.g) * dc_weight;
                let mut b = detail_px.b + (block_px.b - detail_px.b) * dc_weight;

                // Step-quantize luminance/color levels.
                if quantize > 1e-4 {
                    let qr = quantize_level(r, levels);
                    let qg = quantize_level(g, levels);
                    let qb = quantize_level(b, levels);
                    r += (qr - r) * quantize;
                    g += (qg - g) * quantize;
                    b += (qb - b) * quantize;
                }

                // Chroma block bleed & occasional green/magenta macroblock corruption tint.
                if chroma_damage > 1e-4 {
                    let c_u = safe_clamp_f32(bu_center + block_u * chroma_damage, 0.0, 1.0);
                    let c_px = src
                        .sample_bilinear(c_u, safe_clamp_f32(bv_center, 0.0, 1.0), true)
                        .sanitized();
                    let y_cur = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    let y_chr = c_px.luma_rec709();
                    let dr = (c_px.r - y_chr) * chroma_damage * 0.65;
                    let db = (c_px.b - y_chr) * chroma_damage * 0.65;
                    r = (r + dr).max(0.0);
                    b = (b + db).max(0.0);
                    if corrupted && ((h_blk >> 32) & 0x7) == 0 {
                        // Classic MPEG green/magenta bit-error macroblock cast.
                        let green_cast = ((h_blk >> 35) & 1) == 0;
                        if green_cast {
                            g = (g + y_cur * 0.45 * chroma_damage).max(0.0);
                            r *= 1.0 - 0.35 * chroma_damage;
                        } else {
                            r = (r + y_cur * 0.4 * chroma_damage).max(0.0);
                            b = (b + y_cur * 0.4 * chroma_damage).max(0.0);
                            g *= 1.0 - 0.35 * chroma_damage;
                        }
                    }
                }

                let out_px = Rgba32F::new(r.max(0.0), g.max(0.0), b.max(0.0), clean.a);
                *o = if mix >= 1.0 - 1e-6 {
                    out_px
                } else {
                    clean.lerp(out_px, mix)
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
    fn codec_corrupt_quantizes_macroblocks_deterministically_and_respects_identity() {
        let effect = CodecCorruptEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(48, 32).unwrap();
        for y in 0..32u32 {
            for x in 0..48u32 {
                src.set_pixel(
                    x,
                    y,
                    Rgba32F::new(x as f32 / 47.0, y as f32 / 31.0, 0.35, 1.0),
                );
            }
        }

        let ctx = RenderContext {
            frame_time: 14.0,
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
        let mut out_a = pool.acquire(1, 1).unwrap();
        let mut out_b = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out_a, &active, &ctx, &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut out_b, &active, &ctx, &mut pool)
            .unwrap();
        assert_eq!(out_a, out_b);
        assert_ne!(out_a, src);
    }
}
