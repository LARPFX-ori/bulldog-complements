//! **Bulldog Data Counter** — Procedural animated HUD counter, timecode, and telemetry gauge.
//!
//! Renders crisp, resolution-independent vector typography (reusing `text_title`'s embedded
//! stroke font) inside an optional translucent HUD badge with an animated progress bar,
//! supporting numeric counters, percentage gauges, timecodes, and hexadecimal telemetry.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, StringParamMode,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

use crate::text_title::vector_glyph_segments;

/// OpenFX identifier for the Caeruleus Nebulosus Data Counter HUD utility.
pub const DATA_COUNTER_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.data_counter";

const MAX_READOUT_CHARS: usize = 32;

/// Procedural animated HUD numeric counter, timecode, and progress telemetry overlay.
#[derive(Debug, Default)]
pub struct DataCounterEffect;

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = safe_clamp_f32(safe_div_f32(x - edge0, edge1 - edge0, 0.0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn dist_point_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    if len2 <= 1e-10 {
        return (px - ax).hypot(py - ay);
    }
    let t = safe_clamp_f32(((px - ax) * abx + (py - ay) * aby) / len2, 0.0, 1.0);
    (px - (ax + abx * t)).hypot(py - (ay + aby * t))
}

#[inline]
fn sdf_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let rr = r.min(hx).min(hy).max(0.0);
    let qx = (px.abs() - (hx - rr)).max(0.0);
    let qy = (py.abs() - (hy - rr)).max(0.0);
    qx.hypot(qy) + (px.abs() - (hx - rr)).max(py.abs() - (hy - rr)).min(0.0) - rr
}

fn format_readout(
    mode: usize,
    start_val: f64,
    end_val: f64,
    progress: f64,
    frame_time: f64,
    decimals: usize,
    prefix: &str,
) -> String {
    let value = start_val + (end_val - start_val) * progress;
    let core = match mode {
        1 => {
            let pct = progress * 100.0;
            format!("{pct:.decimals$}%")
        }
        2 => {
            let total_frames = sanitize_f64(frame_time, 0.0).max(0.0).round() as u64;
            let ff = total_frames % 24;
            let total_secs = total_frames / 24;
            let ss = total_secs % 60;
            let mm = (total_secs / 60) % 100;
            format!("{mm:02}:{ss:02}:{ff:02}")
        }
        3 => {
            let scaled = (value.abs() * 256.0).round() as u64;
            format!("0X{:06X}", scaled & 0x00FF_FFFF)
        }
        _ => format!("{value:.decimals$}"),
    };
    let mut combined = String::with_capacity(MAX_READOUT_CHARS);
    for ch in prefix.chars().chain(core.chars()).take(MAX_READOUT_CHARS) {
        combined.push(ch.to_ascii_uppercase());
    }
    combined
}

fn eval_vector_text(
    pt: [f32; 2],
    origin: [f32; 2],
    glyph_h: f32,
    chars: &[char],
    stroke_r: f32,
    aa: f32,
) -> f32 {
    let [px, py] = pt;
    let [ox, oy] = origin;
    if chars.is_empty() || glyph_h <= 1e-5 {
        return 0.0;
    }
    let pad = stroke_r + aa;
    if py < oy - pad || py > oy + glyph_h + pad {
        return 0.0;
    }

    let glyph_w = glyph_h * 0.62;
    let advance = glyph_h * 0.80;
    let total_w = (chars.len() as f32) * advance;
    if px < ox - pad || px > ox + total_w + pad {
        return 0.0;
    }

    let rel_x = px - ox;
    let idx_approx = (rel_x / advance).floor() as isize;
    let mut min_dist = f32::INFINITY;

    for offset in -1..=1_isize {
        let ci = idx_approx + offset;
        if ci < 0 {
            continue;
        }
        let Some(&ch) = chars.get(ci as usize) else {
            continue;
        };
        let gx = ox + (ci as f32) * advance;
        for &(x0, y0, x1, y1) in vector_glyph_segments(ch) {
            let d = dist_point_segment(
                px,
                py,
                gx + x0 * glyph_w,
                oy + y0 * glyph_h,
                gx + x1 * glyph_w,
                oy + y1 * glyph_h,
            );
            if d < min_dist {
                min_dist = d;
            }
        }
    }

    1.0 - smoothstep(stroke_r - aa, stroke_r + aa, min_dist)
}

impl EffectPlugin for DataCounterEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: DATA_COUNTER_ID.to_owned(),
            label: "Bulldog Data Counter".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Procedural animated HUD numeric counter, percentage progress gauge, timecode, and hexadecimal telemetry readout using crisp vector glyphs."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "display_mode",
                    "Display Mode",
                    "Telemetry format displayed inside the HUD readout",
                    0,
                    &[
                        "Numeric Counter",
                        "Percentage + Bar",
                        "Timecode (MM:SS:FF)",
                        "Hex Telemetry",
                    ],
                ),
                ParamDescriptor::double(
                    "start_value",
                    "Start Value",
                    "Counter value when progress is 0.0",
                    0.0,
                    -999_999.0,
                    999_999.0,
                ),
                ParamDescriptor::double(
                    "end_value",
                    "End Value",
                    "Counter value when progress is 1.0",
                    100.0,
                    -999_999.0,
                    999_999.0,
                ),
                ParamDescriptor::double(
                    "progress",
                    "Progress",
                    "Normalized animation progress (0.0 to 1.0)",
                    0.5,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::boolean(
                    "use_frame_time",
                    "Auto-Drive by Time",
                    "Automatically animate progress/timecode from timeline frame_time",
                    false,
                ),
                ParamDescriptor::int(
                    "decimals",
                    "Decimal Places",
                    "Number of digits displayed after the decimal point",
                    0,
                    0,
                    3,
                ),
                ParamDescriptor::string(
                    "prefix",
                    "Prefix Label",
                    "Optional short text prefix rendered before the value",
                    "",
                    StringParamMode::SingleLine,
                ),
                ParamDescriptor::point2d(
                    "position",
                    "Position",
                    "Normalized center position of the telemetry badge",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "scale",
                    "Scale",
                    "Resolution-independent HUD scale multiplier",
                    1.0,
                    0.25,
                    3.5,
                ),
                ParamDescriptor::rgba(
                    "text_color",
                    "Text Color",
                    "Color of the vector telemetry characters",
                    [0.92, 0.98, 1.0, 1.0],
                ),
                ParamDescriptor::rgba(
                    "accent_color",
                    "Accent Color",
                    "Color of the progress gauge bar and HUD border",
                    [0.12, 0.78, 1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "plate_opacity",
                    "Plate Opacity",
                    "Opacity of the dark translucent HUD backing plate",
                    0.65,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Master Opacity",
                    "Overall overlay opacity (0.0 = bypass)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0);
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

        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;
        if opacity <= 1e-6 {
            return output.copy_from(src);
        }

        let display_mode = params.get_choice("display_mode", 0, 4);
        let start_val = params.get_double("start_value", 0.0, -999_999.0, 999_999.0);
        let end_val = params.get_double("end_value", 100.0, -999_999.0, 999_999.0);
        let manual_prog = params.get_double("progress", 0.5, 0.0, 1.0);
        let use_frame_time = params.get_bool("use_frame_time", false);
        let decimals = params.get_int("decimals", 0, 0, 3) as usize;
        let prefix = params.get_string("prefix", "");
        let position = params.get_point2d("position", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let scale = params.get_double("scale", 1.0, 0.25, 3.5) as f32;
        let text_col = params.get_rgba("text_color", [0.92, 0.98, 1.0, 1.0]);
        let accent_col = params.get_rgba("accent_color", [0.12, 0.78, 1.0, 1.0]);
        let plate_opacity = params.get_double("plate_opacity", 0.65, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let t = sanitize_f64(ctx.frame_time, 0.0);
        let eff_progress = if use_frame_time {
            ((t.max(0.0) / 120.0) % 1.0001).clamp(0.0, 1.0)
        } else {
            manual_prog
        };
        let tc_frames = if use_frame_time {
            t.max(0.0)
        } else {
            manual_prog * 1440.0
        };

        let readout = format_readout(
            display_mode,
            start_val,
            end_val,
            eff_progress,
            tc_frames,
            decimals,
            prefix,
        );
        let chars: Vec<char> = readout.chars().collect();

        let wf = width as f32;
        let hf = height as f32;
        let ref_dim = wf.min(hf).max(1.0);
        let inv_ref = safe_div_f32(1.0, ref_dim, 0.0);

        let cx = position[0] * wf * inv_ref;
        let cy = position[1] * hf * inv_ref;

        let glyph_h = 0.085 * scale;
        let advance = glyph_h * 0.80;
        let text_w = (chars.len().max(1) as f32) * advance - glyph_h * 0.18;
        let pad_x = glyph_h * 0.45;
        let pad_y = glyph_h * 0.36;
        let has_bar = display_mode == 1;
        let bar_h = if has_bar { glyph_h * 0.20 } else { 0.0 };
        let bar_gap = if has_bar { glyph_h * 0.24 } else { 0.0 };

        let plate_hx = (text_w * 0.5 + pad_x).max(glyph_h * 1.1);
        let plate_hy = (glyph_h + bar_h + bar_gap) * 0.5 + pad_y;
        let corner_r = glyph_h * 0.18;

        let text_ox = cx - text_w * 0.5;
        let text_oy = if has_bar {
            cy - plate_hy + pad_y + bar_h + bar_gap
        } else {
            cy - glyph_h * 0.5
        };
        let bar_y0 = cy - plate_hy + pad_y;
        let bar_y1 = bar_y0 + bar_h;
        let bar_x0 = cx - plate_hx + pad_x;
        let bar_x1 = cx + plate_hx - pad_x;
        let bar_fill_x = bar_x0 + (bar_x1 - bar_x0) * (eff_progress as f32);

        let aa = (inv_ref * 1.15).max(1e-4);
        let stroke_r = (glyph_h * 0.085).max(aa * 1.15);
        let border_w = (glyph_h * 0.038).max(aa * 1.4);

        let src_px = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_ref;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(src_row) = src_px.get(row_start..row_start + w_usize) else {
                return;
            };

            let dy = py - cy;
            if dy.abs() > plate_hy + border_w + aa * 2.0 {
                for (sp, dst) in src_row.iter().zip(out_row.iter_mut()) {
                    let base = sp.sanitized();
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                }
                return;
            }

            for (x, (sp, dst)) in src_row.iter().zip(out_row.iter_mut()).enumerate() {
                let px = (x as f32 + 0.5) * inv_ref;
                let base = sp.sanitized();
                let dx = px - cx;

                if dx.abs() > plate_hx + border_w + aa * 2.0 {
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                    continue;
                }

                let sd = sdf_rounded_box(dx, dy, plate_hx, plate_hy, corner_r);
                let plate_cov = (1.0 - smoothstep(-aa, aa, sd)) * plate_opacity;
                let border_cov =
                    (1.0 - smoothstep(border_w * 0.5 - aa, border_w * 0.5 + aa, sd.abs())) * 0.85;

                // Optional progress bar inside bottom of HUD badge.
                let mut bar_track_cov = 0.0_f32;
                let mut bar_fill_cov = 0.0_f32;
                if has_bar
                    && py >= bar_y0 - aa
                    && py <= bar_y1 + aa
                    && px >= bar_x0 - aa
                    && px <= bar_x1 + aa
                {
                    let vy = (1.0
                        - smoothstep(
                            bar_h * 0.5 - aa,
                            bar_h * 0.5 + aa,
                            (py - 0.5 * (bar_y0 + bar_y1)).abs(),
                        ))
                    .max(0.0);
                    let hx_track = smoothstep(bar_x0 - aa, bar_x0 + aa, px)
                        * (1.0 - smoothstep(bar_x1 - aa, bar_x1 + aa, px));
                    bar_track_cov = vy * hx_track * 0.35;
                    let hx_fill = smoothstep(bar_x0 - aa, bar_x0 + aa, px)
                        * (1.0 - smoothstep(bar_fill_x - aa, bar_fill_x + aa, px));
                    bar_fill_cov = vy * hx_fill;
                }

                let text_cov =
                    eval_vector_text([px, py], [text_ox, text_oy], glyph_h, &chars, stroke_r, aa);

                // Composite HUD layers cleanly: dark plate -> track -> accent border/bar -> crisp glyphs.
                let mut ov_r = 0.025_f32;
                let mut ov_g = 0.035_f32;
                let mut ov_b = 0.055_f32;
                let mut ov_a = plate_cov;

                let track_w = bar_track_cov;
                if track_w > 1e-5 {
                    ov_r = ov_r * (1.0 - track_w) + 0.35 * track_w;
                    ov_g = ov_g * (1.0 - track_w) + 0.42 * track_w;
                    ov_b = ov_b * (1.0 - track_w) + 0.52 * track_w;
                    ov_a = ov_a.max(track_w);
                }

                let acc_w = border_cov.max(bar_fill_cov);
                if acc_w > 1e-5 {
                    ov_r = ov_r * (1.0 - acc_w) + accent_col[0].max(0.0) * acc_w;
                    ov_g = ov_g * (1.0 - acc_w) + accent_col[1].max(0.0) * acc_w;
                    ov_b = ov_b * (1.0 - acc_w) + accent_col[2].max(0.0) * acc_w;
                    ov_a = ov_a.max(acc_w);
                }

                if text_cov > 1e-5 {
                    ov_r = ov_r * (1.0 - text_cov) + text_col[0].max(0.0) * text_cov;
                    ov_g = ov_g * (1.0 - text_cov) + text_col[1].max(0.0) * text_cov;
                    ov_b = ov_b * (1.0 - text_cov) + text_col[2].max(0.0) * text_cov;
                    ov_a = ov_a.max(text_cov);
                }

                let final_a = safe_clamp_f32(ov_a * opacity, 0.0, 1.0);
                if final_a <= 1e-6 {
                    *dst = if base.a <= 1e-6 {
                        Rgba32F::TRANSPARENT
                    } else {
                        base
                    };
                } else {
                    let inv_fa = 1.0 - final_a;
                    let out_a = safe_clamp_f32(final_a + base.a * inv_fa, 0.0, 1.0);
                    *dst = Rgba32F::new(
                        base.r * inv_fa + ov_r * final_a,
                        base.g * inv_fa + ov_g * final_a,
                        base.b * inv_fa + ov_b * final_a,
                        out_a,
                    );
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
    fn data_counter_renders_hud_and_animates_across_progress_and_respects_identity() {
        let effect = DataCounterEffect;
        let mut id_p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&id_p, 0.0), None);
        id_p.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&id_p, 0.0), Some(IdentityClip::Source));

        let (w, h) = (160u32, 90u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.05, 0.05, 0.07, 1.0));
        let inputs = RenderInputs {
            source: Some(&src),
            ..Default::default()
        };

        let mut p20 = ParamSet::defaults_from(&effect.descriptor().params);
        p20.insert("display_mode", ParamValue::Choice(1)); // Percentage + Bar
        p20.insert("progress", ParamValue::Double(0.2));
        let mut p80 = p20.clone();
        p80.insert("progress", ParamValue::Double(0.8));

        let mut out20 = pool.acquire(1, 1).unwrap();
        let mut out80 = pool.acquire(1, 1).unwrap();
        effect
            .render(&inputs, &mut out20, &p20, &mk_ctx(w, h, 0.0), &mut pool)
            .unwrap();
        effect
            .render(&inputs, &mut out80, &p80, &mk_ctx(w, h, 0.0), &mut pool)
            .unwrap();

        assert_ne!(
            out20, out80,
            "counter readout and bar must change with progress"
        );
        let peak_luma = out80
            .pixels()
            .iter()
            .map(|p| p.luma_rec709())
            .fold(0.0_f32, f32::max);
        assert!(
            peak_luma > 0.7,
            "HUD digits and bar should render crisply over dark background: peak={peak_luma}"
        );
    }
}
