//! **Bulldog Timecode Slate** — Zero-input OpenFX Media Generator (`OfxImageEffectContextGenerator`)
//! rendering crisp analytical SDF broadcast timecode (`HH:MM:SS:FF`), countdown timers, and
//! frame-number burn-in slates with optional translucent plate and recording indicator.

use bulldog_core::{
    BufferPool, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    LinearFrame, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Caeruleus Nebulosus Timecode Slate media generator.
pub const TIMECODE_SLATE_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.timecode_slate";

const DISPLAY_MODES: [&str; 3] = [
    "Timecode (HH:MM:SS:FF)",
    "Countdown (MM:SS)",
    "Frame Counter (000000)",
];

const FPS_PRESETS: [&str; 4] = ["24 fps", "25 fps", "30 fps", "60 fps"];
const FPS_VALUES: [i64; 4] = [24, 25, 30, 60];

// Seven-segment bitmasks: bit0=top, bit1=top-right, bit2=bot-right, bit3=bot, bit4=bot-left, bit5=top-left, bit6=mid.
const DIGIT_SEGMENTS: [u8; 10] = [
    0b011_1111, // 0
    0b000_0110, // 1
    0b101_1011, // 2
    0b100_1111, // 3
    0b110_0110, // 4
    0b110_1101, // 5
    0b111_1101, // 6
    0b000_0111, // 7
    0b111_1111, // 8
    0b110_1111, // 9
];

#[derive(Clone, Copy)]
enum Glyph {
    Digit(u8),
    Colon,
    Minus,
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let h = safe_clamp_f32(
        (pax * bax + pay * bay) / (bax * bax + bay * bay).max(1e-6),
        0.0,
        1.0,
    );
    (pax - bax * h).hypot(pay - bay * h)
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

fn eval_glyph_dist(glyph: Glyph, lx: f32, ly: f32) -> f32 {
    // Local cell coordinates: lx in [-0.5, 0.5], ly in [-0.5, 0.5] (Y-up).
    match glyph {
        Glyph::Colon => {
            let d1 = lx.hypot(ly - 0.17) - 0.075;
            let d2 = lx.hypot(ly + 0.17) - 0.075;
            d1.min(d2)
        }
        Glyph::Minus => sd_segment(lx, ly, -0.26, 0.0, 0.26, 0.0) - 0.065,
        Glyph::Digit(d) => {
            let mask = DIGIT_SEGMENTS.get(d as usize).copied().unwrap_or(0);
            let mut dist = 1e6_f32;
            let w = 0.27_f32;
            let h = 0.40_f32;
            let g = 0.045_f32;
            if (mask & 0b000_0001) != 0 {
                dist = dist.min(sd_segment(lx, ly, -w + g, h, w - g, h));
            }
            if (mask & 0b000_0010) != 0 {
                dist = dist.min(sd_segment(lx, ly, w, h - g, w, g));
            }
            if (mask & 0b000_0100) != 0 {
                dist = dist.min(sd_segment(lx, ly, w, -g, w, -h + g));
            }
            if (mask & 0b000_1000) != 0 {
                dist = dist.min(sd_segment(lx, ly, -w + g, -h, w - g, -h));
            }
            if (mask & 0b001_0000) != 0 {
                dist = dist.min(sd_segment(lx, ly, -w, -g, -w, -h + g));
            }
            if (mask & 0b010_0000) != 0 {
                dist = dist.min(sd_segment(lx, ly, -w, h - g, -w, g));
            }
            if (mask & 0b100_0000) != 0 {
                dist = dist.min(sd_segment(lx, ly, -w + g, 0.0, w - g, 0.0));
            }
            dist - 0.062
        }
    }
}

fn build_glyphs(mode: usize, frame_idx: i64, fps: i64, countdown_secs: i64) -> Vec<Glyph> {
    let mut out = Vec::with_capacity(12);
    let push_2 = |val: i64, dst: &mut Vec<Glyph>| {
        let clamped = val.clamp(0, 99);
        dst.push(Glyph::Digit((clamped / 10) as u8));
        dst.push(Glyph::Digit((clamped % 10) as u8));
    };

    match mode {
        1 => {
            let total_frames = countdown_secs.saturating_mul(fps).max(0);
            let rem_frames = (total_frames - frame_idx).max(0);
            let rem_secs = rem_frames / fps.max(1);
            let mins = (rem_secs / 60).clamp(0, 99);
            let secs = rem_secs % 60;
            push_2(mins, &mut out);
            out.push(Glyph::Colon);
            push_2(secs, &mut out);
        }
        2 => {
            let mut v = frame_idx;
            if v < 0 {
                out.push(Glyph::Minus);
                v = v.saturating_abs();
            }
            let clamped = v.clamp(0, 999_999);
            for div in [100_000, 10_000, 1_000, 100, 10, 1] {
                out.push(Glyph::Digit(((clamped / div) % 10) as u8));
            }
        }
        _ => {
            let f = frame_idx.max(0);
            let fps_safe = fps.max(1);
            let ff = f % fps_safe;
            let total_s = f / fps_safe;
            let ss = total_s % 60;
            let mm = (total_s / 60) % 60;
            let hh = (total_s / 3600) % 100;
            push_2(hh, &mut out);
            out.push(Glyph::Colon);
            push_2(mm, &mut out);
            out.push(Glyph::Colon);
            push_2(ss, &mut out);
            out.push(Glyph::Colon);
            push_2(ff, &mut out);
        }
    }
    out
}

/// Zero-input procedural Timecode, Countdown, and Frame-Counter Slate Media Generator.
#[derive(Debug, Default)]
pub struct TimecodeSlateGenerator;

impl EffectPlugin for TimecodeSlateGenerator {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: TIMECODE_SLATE_ID.to_owned(),
            label: "Bulldog Timecode Slate".to_owned(),
            grouping: "Bulldog Generators".to_owned(),
            description: "Zero-input broadcast timecode (HH:MM:SS:FF), countdown timer, and frame counter slate rendered via resolution-independent SDF vector digits."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Generator,
            params: vec![
                ParamDescriptor::choice(
                    "mode",
                    "Counter Mode",
                    "Timecode HH:MM:SS:FF, countdown MM:SS, or raw frame counter",
                    0,
                    &DISPLAY_MODES,
                ),
                ParamDescriptor::choice(
                    "fps",
                    "Timebase FPS",
                    "Frame rate used to convert timeline time into HH:MM:SS:FF or countdown",
                    0,
                    &FPS_PRESETS,
                ),
                ParamDescriptor::int(
                    "start_frame",
                    "Start Offset (Frames)",
                    "Base frame offset added to the current timeline frame",
                    0,
                    0,
                    2_000_000,
                ),
                ParamDescriptor::int(
                    "countdown_seconds",
                    "Countdown Duration (s)",
                    "Starting seconds for Countdown mode",
                    60,
                    1,
                    3600,
                ),
                ParamDescriptor::point2d(
                    "position",
                    "Slate Position",
                    "Normalized center position of the timecode slate",
                    [0.5, 0.5],
                    [0.05, 0.05],
                    [0.95, 0.95],
                ),
                ParamDescriptor::double(
                    "scale",
                    "Digit Scale",
                    "Normalized height of the timecode digits relative to frame height",
                    0.16,
                    0.04,
                    0.45,
                ),
                ParamDescriptor::rgba(
                    "digit_color",
                    "Digit Color",
                    "Linear RGBA color of the luminous LED/broadcast digits",
                    [0.98, 0.80, 0.24, 1.0],
                ),
                ParamDescriptor::rgba(
                    "card_color",
                    "Card Backdrop Color",
                    "Linear RGBA color of the rounded slate backing card (set alpha 0 for transparent overlay)",
                    [0.03, 0.04, 0.06, 0.88],
                ),
                ParamDescriptor::boolean(
                    "show_rec_dot",
                    "Blinking REC Indicator",
                    "Shows a deterministic 1 Hz blinking broadcast tally dot on the left of the slate",
                    true,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Master Opacity",
                    "Master opacity of the generated slate",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("position", "Slate Center")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([1.0, 0.80, 0.24, 1.0]),
                OverlayHandle::radius(
                    "scale",
                    "Digit Scale",
                    Some("position"),
                    [0.5, 0.5],
                    90.0,
                    0.5,
                )
                .with_color([0.35, 0.88, 1.0, 1.0]),
            ],
            Vec::new(),
            Vec::new(),
        ))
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

        let mode = params.get_choice("mode", 0, DISPLAY_MODES.len());
        let fps_idx = params.get_choice("fps", 0, FPS_PRESETS.len());
        let fps = FPS_VALUES.get(fps_idx).copied().unwrap_or(24);
        let start_frame = i64::from(params.get_int("start_frame", 0, 0, 2_000_000));
        let countdown_secs = i64::from(params.get_int("countdown_seconds", 60, 1, 3600));
        let pos = params.get_point2d("position", [0.5, 0.5], [0.05, 0.05], [0.95, 0.95]);
        let scale = params.get_double("scale", 0.16, 0.04, 0.45) as f32;
        let digit_col = params.get_rgba("digit_color", [0.98, 0.80, 0.24, 1.0]);
        let card_col = params.get_rgba("card_color", [0.03, 0.04, 0.06, 0.88]);
        let show_rec = params.get_bool("show_rec_dot", true);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;

        let t_frames = sanitize_f64(ctx.frame_time, 0.0).round() as i64;
        let active_frame = start_frame.saturating_add(t_frames);
        let glyphs = build_glyphs(mode, active_frame, fps, countdown_secs);
        let glyph_count = glyphs.len().max(1);

        let rec_lit = show_rec && ((active_frame.rem_euclid(fps.max(1))) < (fps.max(1) / 2));

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let aa = (1.5 * inv_h).max(1e-4);

        // Cell dimensions in isotropic frame-height units.
        let cell_h = scale;
        let cell_w = scale * 0.62;
        let extra_rec_w = if show_rec { scale * 0.55 } else { 0.0 };
        let text_w = (glyph_count as f32) * cell_w;
        let card_hw = (text_w + extra_rec_w) * 0.5 + scale * 0.36;
        let card_hh = cell_h * 0.5 + scale * 0.28;
        let card_r = scale * 0.16;

        let text_start_x = -0.5 * (text_w + extra_rec_w) + extra_rec_w;

        render_rows_parallel(output, ctx.abort, |y, row| {
            let v = (y as f32 + 0.5) * inv_h;
            let py = v - pos[1];
            for (x, px_out) in row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let px = (u - pos[0]) * aspect;

                // Rounded card background + subtle bright rim.
                let card_d = sd_rounded_box(px, py, card_hw, card_hh, card_r);
                let card_cov = safe_clamp_f32(0.5 - card_d / aa, 0.0, 1.0);
                let rim_cov = safe_clamp_f32(1.0 - (card_d.abs() / (aa * 1.4)), 0.0, 1.0) * 0.35;

                let mut out_r = card_col[0];
                let mut out_g = card_col[1];
                let mut out_b = card_col[2];
                let mut out_a = card_col[3] * card_cov;

                if rim_cov > 1e-4 && card_col[3] > 1e-4 {
                    out_r = out_r + (0.45 - out_r) * rim_cov;
                    out_g = out_g + (0.50 - out_g) * rim_cov;
                    out_b = out_b + (0.60 - out_b) * rim_cov;
                    out_a = out_a.max(rim_cov * card_col[3]);
                }

                // Blinking REC dot.
                if show_rec {
                    let dot_x = -0.5 * (text_w + extra_rec_w) + extra_rec_w * 0.42;
                    let dot_d = (px - dot_x).hypot(py) - scale * 0.13;
                    let dot_cov = safe_clamp_f32(0.5 - dot_d / aa, 0.0, 1.0);
                    if dot_cov > 1e-4 {
                        let (dr, dg, db) = if rec_lit {
                            (0.95, 0.08, 0.06)
                        } else {
                            (0.22, 0.03, 0.03)
                        };
                        out_r = out_r * (1.0 - dot_cov) + dr * dot_cov;
                        out_g = out_g * (1.0 - dot_cov) + dg * dot_cov;
                        out_b = out_b * (1.0 - dot_cov) + db * dot_cov;
                        out_a = out_a + dot_cov * (1.0 - out_a);
                    }
                }

                // Vector SDF digits.
                if py.abs() <= cell_h * 0.6 && px >= text_start_x && px <= text_start_x + text_w {
                    let slot = ((px - text_start_x) / cell_w).floor() as usize;
                    if let Some(&glyph) = glyphs.get(slot) {
                        let cell_cx = text_start_x + (slot as f32 + 0.5) * cell_w;
                        let lx = (px - cell_cx) / cell_w;
                        let ly = py / cell_h;
                        let gd = eval_glyph_dist(glyph, lx, ly);
                        let glyph_aa = (aa / cell_h).max(1e-3);
                        let cov = safe_clamp_f32(0.5 - gd / glyph_aa, 0.0, 1.0) * digit_col[3];
                        if cov > 1e-4 {
                            out_r = out_r * (1.0 - cov) + digit_col[0] * cov;
                            out_g = out_g * (1.0 - cov) + digit_col[1] * cov;
                            out_b = out_b * (1.0 - cov) + digit_col[2] * cov;
                            out_a = out_a + cov * (1.0 - out_a);
                        }
                    }
                }

                let final_a = safe_clamp_f32(out_a * opacity, 0.0, 1.0);
                *px_out = Rgba32F::new(out_r.max(0.0), out_g.max(0.0), out_b.max(0.0), final_a);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    #[test]
    fn timecode_slate_advances_across_frames_deterministically() {
        let plugin = TimecodeSlateGenerator;
        let desc = plugin.descriptor();
        assert_eq!(desc.context, EffectContext::Generator);

        let params = ParamSet::defaults_from(&desc.params);
        let mut pool = BufferPool::new();
        let make_ctx = |t: f64| RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 128, 72),
            rod: RectD::new(0.0, 0.0, 128.0, 72.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };

        let mut f0 = LinearFrame::try_new(1, 1).expect("frame");
        let mut f25 = LinearFrame::try_new(1, 1).expect("frame");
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
                &mut f25,
                &params,
                &make_ctx(25.0),
                &mut pool,
            )
            .expect("frame 25");

        assert_ne!(f0.pixels(), f25.pixels());

        let mut cd_params = params;
        cd_params.insert("mode", ParamValue::Choice(1));
        let mut cd = LinearFrame::try_new(1, 1).expect("frame");
        plugin
            .render(
                &RenderInputs::generator(),
                &mut cd,
                &cd_params,
                &make_ctx(24.0),
                &mut pool,
            )
            .expect("countdown mode");
        assert!(cd.pixels().iter().any(|p| p.r > 0.5 && p.a > 0.5));
    }
}
