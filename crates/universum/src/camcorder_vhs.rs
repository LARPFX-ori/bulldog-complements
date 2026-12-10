//! **Bulldog Camcorder VHS** — Complete analog home-camcorder VHS playback & recording look.
//!
//! Combines SP/LP/EP bandwidth-limited YCbCr chroma bleed, horizontal analog peaking halos,
//! tape wrinkle warp, tracking snow bands, bottom head-switching tear, vintage tone fade,
//! deterministic luma/chroma tape noise, and an optional crisp 5x7 bitmap camcorder OSD
//! (`PLAY`, `REC`, `PAUSE`, `FF`, speed badge, and ticking retro date/time stamp).

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, ColorSpace, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin,
    IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    frame_time_to_key, hash_2d, hash_2d_signed, render_rows_parallel, safe_clamp_f32, safe_div_f32,
    sanitize_f64,
};

/// OpenFX identifier for the Universum Camcorder VHS effect.
pub const CAMCORDER_VHS_ID: &str = "br.com.bulldog.complements.universum.camcorder_vhs";

const TAPE_SPEEDS: [&str; 3] = ["SP (Standard)", "LP (Long Play)", "EP / SLP (Extended)"];
const OSD_MODES: [&str; 5] = ["Off", "PLAY", "REC", "PAUSE", "FF"];
const VIRTUAL_SCANLINES: f32 = 240.0;

/// Complete analog VHS camcorder emulation with optional retro on-screen display.
#[derive(Debug, Default)]
pub struct CamcorderVhsEffect;

#[inline]
fn rgb_to_ycbcr(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = (b - y) * 0.538_909_24;
    let cr = (r - y) * 0.635_001_27;
    (y, cb, cr)
}

#[inline]
fn ycbcr_to_rgb(y: f32, cb: f32, cr: f32) -> (f32, f32, f32) {
    let r = y + 1.5748 * cr;
    let g = y - 0.187_324_27 * cb - 0.468_124_27 * cr;
    let b = y + 1.8556 * cb;
    (r.max(0.0), g.max(0.0), b.max(0.0))
}

/// Original clean-room 5x7 uppercase/digit bitmap rows (bit 4 = leftmost pixel, bit 0 = rightmost).
fn glyph_5x7(ch: u8) -> [u8; 7] {
    match ch {
        b'0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        b'1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        b'2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        b'3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        b'4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        b'5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        b'6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        b'7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        b'8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        b'9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        b'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        b'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        b'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        b'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        b'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        b'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        b'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        b'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        b'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        b'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        b'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        b'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        b':' => [
            0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000,
        ],
        b'.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100,
        ],
        b'>' => [
            0b10000, 0b11000, 0b11100, 0b11110, 0b11100, 0b11000, 0b10000,
        ],
        b'|' => [
            0b11011, 0b11011, 0b11011, 0b11011, 0b11011, 0b11011, 0b11011,
        ],
        b'*' => [
            0b00000, 0b01110, 0b11111, 0b11111, 0b11111, 0b01110, 0b00000,
        ],
        _ => [0; 7],
    }
}

/// Evaluates whether normalized point `(u, v_top)` hits a bitmap string anchored at `(org_u, org_v)`.
/// `v_top` is `0.0` at the top edge of the frame and `1.0` at the bottom edge.
fn sample_osd_string(
    text: &[u8],
    u: f32,
    v_top: f32,
    org_u: f32,
    org_v: f32,
    char_w: f32,
    char_h: f32,
) -> (bool, bool) {
    let advance = char_w * 1.25;
    let total_w = (text.len() as f32) * advance;
    if u < org_u - char_w * 0.25
        || u > org_u + total_w + char_w * 0.25
        || v_top < org_v - char_h * 0.2
        || v_top > org_v + char_h * 1.2
    {
        return (false, false);
    }

    let hit_at = |su: f32, sv: f32| -> bool {
        if su < org_u || sv < org_v || sv >= org_v + char_h {
            return false;
        }
        let rel_u = su - org_u;
        let idx = (rel_u / advance).floor() as isize;
        if idx < 0 || (idx as usize) >= text.len() {
            return false;
        }
        let local_u = (rel_u - (idx as f32) * advance) / char_w;
        if !(0.0..1.0).contains(&local_u) {
            return false;
        }
        let local_v = (sv - org_v) / char_h;
        let col = ((local_u * 5.0).floor() as u32).min(4);
        let row = ((local_v * 7.0).floor() as usize).min(6);
        let ch = text.get(idx as usize).copied().unwrap_or(b' ');
        let bitmap = glyph_5x7(ch);
        let bits = bitmap.get(row).copied().unwrap_or(0);
        ((bits >> (4 - col)) & 1) != 0
    };

    let fg = hit_at(u, v_top);
    let shadow = !fg && hit_at(u - char_w * 0.18, v_top - char_h * 0.14);
    (fg, shadow)
}

impl EffectPlugin for CamcorderVhsEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CAMCORDER_VHS_ID.to_owned(),
            label: "Bulldog Camcorder VHS".to_owned(),
            grouping: "Bulldog Universum".to_owned(),
            description: "All-in-one analog VHS camcorder emulation with SP/LP/EP chroma smear, luma ringing halo, tape wrinkle warp, tracking snow, vintage fade, and optional retro OSD timestamp.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "intensity",
                    "Master Mix",
                    "Overall wet/dry blend of the VHS camcorder look",
                    0.85,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "tape_speed",
                    "Tape Speed",
                    "Magnetic recording speed controlling luma softness, chroma smear, and noise floor",
                    1,
                    &TAPE_SPEEDS,
                ),
                ParamDescriptor::double(
                    "chroma_bleed",
                    "Chroma Bleed",
                    "Narrowband YCbCr horizontal color smearing and phase delay",
                    0.55,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "luma_ringing",
                    "Analog Ringing",
                    "Horizontal peaking overshoot/undershoot along bright edges",
                    0.40,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "tape_warp",
                    "Tape Warp & Tracking",
                    "Horizontal line jitter, drifting tape wrinkle, tracking snow band, and head-switching tear",
                    0.45,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "tape_noise",
                    "Tape Snow & Grain",
                    "Deterministic analog luma snow and coarse chroma speckle",
                    0.35,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "vintage_fade",
                    "Vintage Fade",
                    "Lifted warm blacks, gentle highlight compression, and subtle tape desaturation",
                    0.30,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::choice(
                    "osd_mode",
                    "Camcorder OSD",
                    "Classic camcorder transport badge displayed in the top-left corner",
                    1,
                    &OSD_MODES,
                ),
                ParamDescriptor::boolean(
                    "show_timestamp",
                    "Show Date & Time",
                    "Display ticking retro camcorder date/time stamp in the bottom-left corner",
                    true,
                ),
                ParamDescriptor::double(
                    "osd_opacity",
                    "OSD Opacity",
                    "Opacity of the camcorder on-screen display text",
                    0.85,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for tape noise, tracking drift, and dropouts",
                    1994,
                    0,
                    9999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let intensity = params.get_double("intensity", 0.85, 0.0, 1.0);
        if intensity <= 1e-6 {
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
        pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let src = inputs.source.ok_or(CoreError::MissingInputClip("Source"))?;
        let width = src.width();
        let height = src.height();
        if width == 0 || height == 0 {
            return Err(CoreError::InvalidDimensions { width, height });
        }

        let intensity = params.get_double("intensity", 0.85, 0.0, 1.0) as f32;
        if intensity <= 1e-6 {
            return output.copy_from(src);
        }

        let speed_idx = params.get_choice("tape_speed", 1, TAPE_SPEEDS.len());
        let (speed_luma_blur, speed_chroma_mult, speed_noise_mult, speed_tag): (
            f32,
            f32,
            f32,
            &[u8],
        ) = match speed_idx {
            0 => (0.55, 0.75, 0.70, b"SP"),
            1 => (1.00, 1.15, 1.05, b"LP"),
            _ => (1.55, 1.65, 1.45, b"EP"),
        };

        let chroma_bleed = params.get_double("chroma_bleed", 0.55, 0.0, 1.0) as f32;
        let luma_ringing = params.get_double("luma_ringing", 0.40, 0.0, 1.0) as f32;
        let tape_warp = params.get_double("tape_warp", 0.45, 0.0, 1.0) as f32;
        let tape_noise = params.get_double("tape_noise", 0.35, 0.0, 1.0) as f32;
        let vintage_fade = params.get_double("vintage_fade", 0.30, 0.0, 1.0) as f32;
        let osd_mode = params.get_choice("osd_mode", 1, OSD_MODES.len());
        let show_timestamp = params.get_bool("show_timestamp", true);
        let osd_opacity = params.get_double("osd_opacity", 0.85, 0.0, 1.0) as f32;
        let seed = params.get_int("seed", 1994, 0, 9999) as u64;

        let frame_key = frame_time_to_key(ctx.frame_time);
        let t_sec = sanitize_f64(ctx.frame_time, 0.0) as f32 / 30.0;
        let total_secs = (t_sec.abs().floor() as u64).min(86_399);
        let hh = ((total_secs / 3600) % 24) as u8;
        let mm = ((total_secs / 60) % 60) as u8;
        let ss = (total_secs % 60) as u8;

        // Build deterministic retro date/time strings without heap allocation per pixel.
        let status_text: &[u8] = match osd_mode {
            1 => b"PLAY >",
            2 => {
                // Blink the REC dot every ~15 frames.
                if ((frame_key / 15) & 1) == 0 {
                    b"REC *"
                } else {
                    b"REC  "
                }
            }
            3 => b"PAUSE |",
            4 => b"FF >>",
            _ => b"",
        };
        let is_rec_mode = osd_mode == 2;
        let time_bytes: [u8; 8] = [
            b'0' + (hh / 10),
            b'0' + (hh % 10),
            b':',
            b'0' + (mm / 10),
            b'0' + (mm % 10),
            b':',
            b'0' + (ss / 10),
            b'0' + (ss % 10),
        ];
        let date_bytes: &[u8] = b"OCT.24 1994";

        // Work in display-referred sRGB for authentic analog signal processing.
        let mut srgb_src = pool.acquire(width, height)?;
        render_rows_parallel(&mut srgb_src, ctx.abort, |y, row| {
            let Some(src_row) = src.row(y) else {
                return;
            };
            for (dst_px, s_px) in row.iter_mut().zip(src_row.iter()) {
                *dst_px = s_px.from_linear(ColorSpace::Srgb);
            }
        })?;

        output.resize_clear(width, height)?;

        let wf = width as f32;
        let hf = height as f32;
        let max_x = width.saturating_sub(1);
        let max_y = height.saturating_sub(1);
        let chroma_span_px =
            ((chroma_bleed * speed_chroma_mult * 0.018 * wf).round() as i32).clamp(0, 28);
        let chroma_lag_px = (chroma_bleed * speed_chroma_mult * 0.0055 * wf).round() as i32;
        let ring_step_px = ((0.0032 * wf * speed_luma_blur).round() as i32).clamp(1, 6);
        let track_center = (t_sec * 0.22 + (seed as f32) * 0.073).rem_euclid(1.0);
        let wrinkle_center = (t_sec * 0.09 + 0.37 + (seed as f32) * 0.031).rem_euclid(1.0);
        let aspect = safe_div_f32(wf, hf, 16.0 / 9.0);
        let char_h = 0.044_f32;
        let char_w = safe_div_f32(char_h * 0.62, aspect.max(0.25), 0.016);

        let src_ref = &srgb_src;
        render_rows_parallel(output, ctx.abort, |y, dst_row| {
            let Some(orig_lin_row) = src.row(y) else {
                return;
            };
            let v_up = safe_div_f32(y as f32 + 0.5, hf, 0.5);
            let v_top = 1.0 - v_up;
            let scan_idx = (v_up * VIRTUAL_SCANLINES).floor() as i32;
            let scan_phase = (v_up * VIRTUAL_SCANLINES * TAU).sin();
            let scanline_mul = 1.0 - (0.045 + 0.035 * speed_luma_blur) * (0.5 - 0.5 * scan_phase);

            // Horizontal timebase jitter + slow tape wrinkle wave + tracking band tear.
            let line_jit = hash_2d_signed(scan_idx, 0, frame_key, seed ^ 0x5648_5331)
                * tape_warp
                * 0.0055
                * wf;
            let wrinkle_dist = (v_up - wrinkle_center)
                .abs()
                .min(1.0 - (v_up - wrinkle_center).abs());
            let wrinkle_env = (-wrinkle_dist * wrinkle_dist / 0.0014).exp();
            let wrinkle_shift =
                (v_up * 70.0 + t_sec * 9.0).sin() * wrinkle_env * tape_warp * 0.014 * wf;

            let track_dist = (v_up - track_center)
                .abs()
                .min(1.0 - (v_up - track_center).abs());
            let track_env = if tape_warp > 1e-4 {
                (-track_dist * track_dist / 0.0012).exp()
            } else {
                0.0
            };
            let track_jitter = hash_2d_signed(scan_idx + 19, 1, frame_key, seed ^ 0x5648_5332)
                * track_env
                * tape_warp
                * 0.022
                * wf;

            // Bottom head-switching tear (~4.2% of frame height).
            let head_tear = if v_up < 0.042 && tape_warp > 1e-4 {
                let edge_t = safe_div_f32(0.042 - v_up, 0.042, 0.0);
                let tear_n = hash_2d_signed(scan_idx, 2, frame_key, seed ^ 0x5648_5333);
                (edge_t * edge_t) * (0.028 + 0.018 * tear_n) * tape_warp * wf
            } else {
                0.0
            };

            let row_shift = line_jit + wrinkle_shift + track_jitter + head_tear;
            let sample_y = y.min(max_y);
            let Some(sample_row) = src_ref.row(sample_y) else {
                return;
            };

            let fetch_srgb = |fx: f32| -> Rgba32F {
                let cx = safe_clamp_f32(fx, 0.0, max_x as f32);
                let x0 = cx.floor() as u32;
                let x1 = (x0 + 1).min(max_x);
                let frac = cx - (x0 as f32);
                let p0 = sample_row
                    .get(x0 as usize)
                    .copied()
                    .unwrap_or(Rgba32F::BLACK);
                let p1 = sample_row.get(x1 as usize).copied().unwrap_or(p0);
                p0.lerp(p1, frac)
            };

            for (x_idx, dst_px) in dst_row.iter_mut().enumerate() {
                let x = x_idx as u32;
                let u = safe_div_f32(x as f32 + 0.5, wf, 0.5);
                let fx = x as f32 + row_shift;

                // Softened luma sampling + horizontal analog peaking halo.
                let c0 = fetch_srgb(fx);
                let c_l = fetch_srgb(fx - ring_step_px as f32);
                let c_r = fetch_srgb(fx + ring_step_px as f32);
                let (y0, cb0, cr0) = rgb_to_ycbcr(c0.r, c0.g, c0.b);
                let (yl, _, _) = rgb_to_ycbcr(c_l.r, c_l.g, c_l.b);
                let (yr, _, _) = rgb_to_ycbcr(c_r.r, c_r.g, c_r.b);

                let y_soft = y0 * (1.0 - 0.24 * speed_luma_blur).max(0.45)
                    + (yl + yr) * (0.12 * speed_luma_blur).min(0.275);
                // Asymmetric VHS peaking: slight dark undershoot left, bright overshoot right.
                let edge_lap = y0 - 0.5 * (yl + yr);
                let edge_dir = y0 - yl;
                let mut luma = y_soft + luma_ringing * (0.65 * edge_lap + 0.35 * edge_dir);

                // Narrowband horizontal YCbCr chroma bleed + phase lag.
                let (mut cb, mut cr) = if chroma_span_px > 0 {
                    let mut sum_cb = 0.0_f32;
                    let mut sum_cr = 0.0_f32;
                    let mut w_sum = 0.0_f32;
                    let step = (chroma_span_px / 3).max(1);
                    let mut off = -chroma_span_px;
                    while off <= chroma_span_px {
                        let px = fetch_srgb(fx - chroma_lag_px as f32 + off as f32);
                        let (_, scb, scr) = rgb_to_ycbcr(px.r, px.g, px.b);
                        let wt = 1.0
                            - safe_div_f32((off.abs()) as f32, (chroma_span_px + 1) as f32, 0.0);
                        sum_cb += scb * wt;
                        sum_cr += scr * wt;
                        w_sum += wt;
                        off += step;
                    }
                    let inv_w = safe_div_f32(1.0, w_sum, 1.0);
                    (
                        cb0 + (sum_cb * inv_w - cb0) * chroma_bleed,
                        cr0 + (sum_cr * inv_w - cr0) * chroma_bleed,
                    )
                } else {
                    (cb0, cr0)
                };

                // Slight analog chroma phase wobble per scanline.
                let phase_angle = hash_2d_signed(scan_idx, 3, frame_key, seed ^ 0x5648_5334)
                    * chroma_bleed
                    * 0.14;
                let (ps, pc) = phase_angle.sin_cos();
                let rcb = cb * pc - cr * ps;
                let rcr = cb * ps + cr * pc;
                cb = rcb;
                cr = rcr;

                // Deterministic tape snow, tracking burst, and fine chroma speckle.
                let cell_x = ((u * 320.0).floor() as i32).clamp(0, 4096);
                let n_luma = hash_2d_signed(cell_x, scan_idx, frame_key, seed ^ 0x5648_5335);
                let n_chroma = hash_2d_signed(cell_x / 2, scan_idx, frame_key, seed ^ 0x5648_5336);
                let snow_amp = tape_noise * speed_noise_mult;
                luma += n_luma * (0.065 * snow_amp + 0.22 * track_env * tape_warp);
                cb += n_chroma * (0.045 * snow_amp);
                cr -= n_chroma * (0.040 * snow_amp);

                // Occasional horizontal white/gray oxide dropout streak.
                let drop_cell = (u * 28.0).floor() as i32;
                let drop_h = hash_2d(drop_cell, scan_idx, frame_key, seed ^ 0x5648_5337);
                let drop_thresh = 1.0 - (0.0025 * tape_warp + 0.018 * track_env * tape_warp);
                if drop_h > drop_thresh {
                    luma = (luma + 0.55).min(1.0);
                    cb *= 0.2;
                    cr *= 0.2;
                }

                // Subtle CRT/VHS scanline modulation.
                luma = safe_clamp_f32(luma * scanline_mul, 0.0, 1.0);

                // Vintage magnetic tape tone fade (warm lifted blacks + mild chroma rolloff).
                let sat_scale = 1.0 - 0.22 * vintage_fade;
                let (mut sr, mut sg, mut sb) = ycbcr_to_rgb(luma, cb * sat_scale, cr * sat_scale);
                if vintage_fade > 1e-4 {
                    sr = sr * (1.0 - 0.09 * vintage_fade) + 0.048 * vintage_fade;
                    sg = sg * (1.0 - 0.10 * vintage_fade) + 0.040 * vintage_fade;
                    sb = sb * (1.0 - 0.13 * vintage_fade) + 0.032 * vintage_fade;
                }

                // Optional camcorder OSD overlay (applied in display space for authentic look).
                if osd_opacity > 1e-4 {
                    let mut osd_hit = false;
                    let mut osd_shadow = false;
                    let mut osd_color = [0.96_f32, 0.97_f32, 0.94_f32];

                    if !status_text.is_empty() {
                        let (fg, sh) =
                            sample_osd_string(status_text, u, v_top, 0.055, 0.065, char_w, char_h);
                        if fg {
                            osd_hit = true;
                            if is_rec_mode && u > 0.055 + char_w * 4.7 {
                                osd_color = [0.98, 0.20, 0.18];
                            }
                        } else if sh {
                            osd_shadow = true;
                        }

                        // Tape speed badge top-right (`SP`, `LP`, `EP`).
                        let (sfg, ssh) =
                            sample_osd_string(speed_tag, u, v_top, 0.875, 0.065, char_w, char_h);
                        if sfg {
                            osd_hit = true;
                        } else if ssh {
                            osd_shadow = true;
                        }
                    }

                    if show_timestamp {
                        let (tfg, tsh) = sample_osd_string(
                            &time_bytes,
                            u,
                            v_top,
                            0.055,
                            0.835,
                            char_w * 0.92,
                            char_h * 0.92,
                        );
                        let (dfg, dsh) = sample_osd_string(
                            date_bytes,
                            u,
                            v_top,
                            0.055,
                            0.895,
                            char_w * 0.92,
                            char_h * 0.92,
                        );
                        if tfg || dfg {
                            osd_hit = true;
                        } else if tsh || dsh {
                            osd_shadow = true;
                        }
                    }

                    if osd_hit {
                        sr = sr + (osd_color[0] - sr) * osd_opacity;
                        sg = sg + (osd_color[1] - sg) * osd_opacity;
                        sb = sb + (osd_color[2] - sb) * osd_opacity;
                    } else if osd_shadow {
                        let sh_mul = 1.0 - 0.65 * osd_opacity;
                        sr *= sh_mul;
                        sg *= sh_mul;
                        sb *= sh_mul;
                    }
                }

                // Convert back to linear light and mix with original pixel.
                let wet = Rgba32F::new(
                    safe_clamp_f32(sr, 0.0, 1.0),
                    safe_clamp_f32(sg, 0.0, 1.0),
                    safe_clamp_f32(sb, 0.0, 1.0),
                    c0.a,
                )
                .to_linear(ColorSpace::Srgb);
                let orig = orig_lin_row.get(x_idx).copied().unwrap_or(Rgba32F::BLACK);
                *dst_px = orig.lerp(wet, intensity);
            }
        })?;

        pool.release(srgb_src);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, NeverAbort, ParamValue, RectD, RectI};

    use super::*;

    fn mk_ctx(t: f64, w: u32, h: u32) -> RenderContext<'static> {
        RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        }
    }

    #[test]
    fn camcorder_vhs_is_deterministic_and_supports_identity() {
        let effect = CamcorderVhsEffect;
        let desc = effect.descriptor();
        let mut params = ParamSet::defaults_from(&desc.params);

        let mut id_params = params.clone();
        id_params.insert("intensity", ParamValue::Double(0.0));
        assert_eq!(
            effect.is_identity(&id_params, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(96, 72).unwrap();
        for y in 0..72u32 {
            for x in 0..96u32 {
                let r = if x > 48 { 0.85 } else { 0.12 };
                let g = (y as f32) / 72.0;
                src.set_pixel(x, y, Rgba32F::new(r, g, 0.25, 1.0));
            }
        }

        params.insert("intensity", ParamValue::Double(1.0));
        params.insert("osd_mode", ParamValue::Choice(1));
        params.insert("show_timestamp", ParamValue::Bool(true));

        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut out_a = pool.acquire(1, 1).unwrap();
        let mut out_b = pool.acquire(1, 1).unwrap();
        let mut out_t2 = pool.acquire(1, 1).unwrap();

        effect
            .render(
                &inputs,
                &mut out_a,
                &params,
                &mk_ctx(15.0, 96, 72),
                &mut pool,
            )
            .unwrap();
        effect
            .render(
                &inputs,
                &mut out_b,
                &params,
                &mk_ctx(15.0, 96, 72),
                &mut pool,
            )
            .unwrap();
        effect
            .render(
                &inputs,
                &mut out_t2,
                &params,
                &mk_ctx(45.0, 96, 72),
                &mut pool,
            )
            .unwrap();

        assert_eq!(out_a, out_b);
        assert_ne!(out_a, out_t2);
        assert_ne!(out_a, src);
    }
}
