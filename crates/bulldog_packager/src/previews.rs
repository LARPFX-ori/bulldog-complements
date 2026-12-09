//! Procedural v0.1.0 gallery preview renderer for GitHub Pages.
//!
//! Renders every plugin across the 9 suites against original procedural synthetic
//! test scenes (zero external copyrighted media, `AGENTS.md` §1.3) and emits
//! top-down `P6` PPM frames plus a JSON catalog manifest (`effects-v0.1.0.json`).

use core::f32::consts::FRAC_1_SQRT_2;
use std::fs;
use std::path::Path;

use bulldog_core::{
    AuxFrame, BackendKind, BufferPool, ColorSpace, EffectContext, EffectPlugin, LinearFrame,
    NeverAbort, ParamSet, ParamValue, PreMultiplication, RectD, RectI, RenderContext, RenderInputs,
    Rgba32F, TemporalFrame, hash_2d_signed, safe_clamp_f32, safe_f32_to_u8,
};

const PREVIEW_W: u32 = 480;
const PREVIEW_H: u32 = 270;

struct SuiteEntry {
    suite_id: &'static str,
    suite_name: &'static str,
    bundle_name: &'static str,
    plugins: Vec<Box<dyn EffectPlugin>>,
}

fn all_suites_with_plugins() -> Vec<SuiteEntry> {
    vec![
        SuiteEntry {
            suite_id: "continuus",
            suite_name: "Continuus",
            bundle_name: "BulldogContinuus.ofx.bundle",
            plugins: continuus::suite_plugins(),
        },
        SuiteEntry {
            suite_id: "sapphirus",
            suite_name: "Sapphirus",
            bundle_name: "BulldogSapphirus.ofx.bundle",
            plugins: sapphirus::suite_plugins(),
        },
        SuiteEntry {
            suite_id: "dulcia_nitentia",
            suite_name: "Dulcia Nitentia",
            bundle_name: "BulldogDulciaNitentia.ofx.bundle",
            plugins: dulcia_nitentia::suite_plugins(),
        },
        SuiteEntry {
            suite_id: "caeruleus_nebulosus",
            suite_name: "Caeruleus Nebulosus",
            bundle_name: "BulldogCaeruleusNebulosus.ofx.bundle",
            plugins: caeruleus_nebulosus::suite_plugins(),
        },
        SuiteEntry {
            suite_id: "transitions_3d",
            suite_name: "3D Transitions",
            bundle_name: "BulldogTransitions3d.ofx.bundle",
            plugins: transitions_3d::suite_plugins(),
        },
        SuiteEntry {
            suite_id: "tracker_man",
            suite_name: "TrackerMan",
            bundle_name: "BulldogTrackerMan.ofx.bundle",
            plugins: tracker_man::suite_plugins(),
        },
        SuiteEntry {
            suite_id: "glass_brokers",
            suite_name: "Glass Brokers",
            bundle_name: "BulldogGlassBrokers.ofx.bundle",
            plugins: glass_brokers::suite_plugins(),
        },
        SuiteEntry {
            suite_id: "universum",
            suite_name: "Universum",
            bundle_name: "BulldogUniversum.ofx.bundle",
            plugins: universum::suite_plugins(),
        },
        SuiteEntry {
            suite_id: "particulae_legales",
            suite_name: "Particulae Legales",
            bundle_name: "BulldogParticulaeLegales.ofx.bundle",
            plugins: particulae_legales::suite_plugins(),
        },
    ]
}

/// Procedural Twilight Neon Skyline & Reflective Lake scene (cool indigo/teal + warm HDR highlights).
fn build_scene_main(w: u32, h: u32) -> Result<LinearFrame, String> {
    let mut frame = LinearFrame::try_new(w, h).map_err(|e| format!("alloc scene_main: {e}"))?;
    let inv_w = 1.0 / (w.max(1) as f32);
    let inv_h = 1.0 / (h.max(1) as f32);
    let aspect = (w as f32) * inv_h;

    for y in 0..h {
        // Canonical OpenFX Y-up: v=0 bottom, v=1 top.
        let v = (y as f32 + 0.5) * inv_h;
        for x in 0..w {
            let u = (x as f32 + 0.5) * inv_w;

            // Twilight sky gradient (deep indigo top -> teal -> warm amber horizon at v=0.38).
            let horizon = 0.38_f32;
            let sky_t = safe_clamp_f32((v - horizon) / (1.0 - horizon), 0.0, 1.0);
            let mut r = 0.018 + 0.28 * (1.0 - sky_t).powf(2.6);
            let mut g = 0.032 + 0.16 * (1.0 - sky_t).powf(1.8) + 0.04 * (1.0 - sky_t);
            let mut b = 0.095 + 0.22 * (1.0 - sky_t).powf(1.3) + 0.06 * sky_t * (1.0 - sky_t);

            // Radiant HDR moon / studio light orb at (0.72, 0.72).
            let dx_orb = (u - 0.72) * aspect;
            let dy_orb = v - 0.72;
            let d_orb = (dx_orb * dx_orb + dy_orb * dy_orb).sqrt();
            let orb_halo = (-d_orb * 5.5).exp() * 0.45;
            r += orb_halo * 1.1;
            g += orb_halo * 0.85;
            b += orb_halo * 0.55;
            if d_orb < 0.095 {
                let core = safe_clamp_f32((0.095 - d_orb) / 0.015, 0.0, 1.0);
                r += core * 2.4;
                g += core * 2.0;
                b += core * 1.35;
            }

            // Secondary cyan neon beacon at (0.24, 0.64).
            let dx_c = (u - 0.24) * aspect;
            let dy_c = v - 0.64;
            let d_c = (dx_c * dx_c + dy_c * dy_c).sqrt();
            let c_halo = (-d_c * 9.0).exp() * 0.55;
            r += c_halo * 0.15;
            g += c_halo * 1.0;
            b += c_halo * 1.3;
            if d_c < 0.042 {
                let c_core = safe_clamp_f32((0.042 - d_c) / 0.01, 0.0, 1.0);
                r += c_core * 0.4;
                g += c_core * 1.9;
                b += c_core * 2.3;
            }

            // Distant stylized mountain ridge.
            let ridge = horizon
                + 0.075
                + 0.055 * (u * 7.5 + 0.4).sin()
                + 0.032 * (u * 17.0 - 1.1).cos()
                + 0.016 * (u * 31.0).sin();
            if v >= horizon && v < ridge {
                let shade = safe_clamp_f32((v - horizon) / 0.16, 0.0, 1.0);
                r = 0.025 + 0.045 * shade;
                g = 0.038 + 0.065 * shade;
                b = 0.075 + 0.095 * shade;
            }

            // Stylized geometric studio skyline with lit HDR windows.
            let bldg_idx = (u * 14.0).floor() as i32;
            let bldg_u = (u * 14.0).fract();
            let bldg_h = match bldg_idx {
                1 => 0.18,
                2 => 0.27,
                3 => 0.14,
                4 => 0.23,
                5 => 0.11,
                8 => 0.16,
                9 => 0.29,
                10 => 0.21,
                11 => 0.15,
                12 => 0.24,
                _ => 0.0,
            };
            if v >= horizon && v < horizon + bldg_h && (0.08..=0.92).contains(&bldg_u) {
                let grad = safe_clamp_f32((v - horizon) / 0.3, 0.0, 1.0);
                r = 0.014 + 0.02 * grad;
                g = 0.02 + 0.025 * grad;
                b = 0.042 + 0.04 * grad;

                // Crisp lit warm & cyan windows.
                let wx = ((bldg_u - 0.12) * 5.0).fract();
                let wy = ((v - horizon) * 34.0).fract();
                let w_row = ((v - horizon) * 34.0).floor() as i32;
                let w_col = ((bldg_u - 0.12) * 5.0).floor() as i32;
                if (0.22..=0.74).contains(&wx) && (0.28..=0.76).contains(&wy) {
                    let h_val = hash_2d_signed(bldg_idx * 13 + w_col, w_row, 1, 91);
                    if h_val > 0.15 {
                        r = 1.65;
                        g = 1.05;
                        b = 0.35;
                    } else if h_val < -0.55 {
                        r = 0.18;
                        g = 1.15;
                        b = 1.45;
                    }
                }
            }

            // Reflective twilight lake on bottom third (v < horizon).
            if v < horizon {
                let depth = safe_clamp_f32((horizon - v) / horizon, 0.0, 1.0);
                let ripple = (v * 95.0 + (u * 26.0).sin() * 1.4).sin() * 0.5 + 0.5;
                let refl_orb = (-((u - 0.72) * aspect * (4.0 + depth * 6.0)).powi(2)).exp();
                let refl_cyan = (-((u - 0.24) * aspect * (6.0 + depth * 7.0)).powi(2)).exp();
                r = 0.016 + 0.14 * (1.0 - depth) + refl_orb * (0.45 + 0.55 * ripple) * 0.95;
                g = 0.032
                    + 0.11 * (1.0 - depth)
                    + refl_orb * (0.45 + 0.55 * ripple) * 0.65
                    + refl_cyan * (0.4 + 0.6 * ripple) * 0.55;
                b = 0.072
                    + 0.16 * (1.0 - depth)
                    + refl_orb * 0.28
                    + refl_cyan * (0.4 + 0.6 * ripple) * 0.75;
            }

            // Subtle vivid color-grade foreground prism/sphere accent at (0.50, 0.36).
            let dx_s = (u - 0.50) * aspect;
            let dy_s = v - 0.36;
            let d_s = (dx_s * dx_s + dy_s * dy_s).sqrt();
            if d_s < 0.14 {
                let nx = dx_s / 0.14;
                let ny = dy_s / 0.14;
                let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
                let diff = (nx * 0.52 + ny * 0.62 + nz * 0.58).max(0.0);
                let spec = (nx * 0.35 + ny * 0.5 + nz * 0.79).max(0.0).powf(28.0);
                let sr = 0.08 + 0.72 * diff + 1.4 * spec;
                let sg = 0.05 + 0.28 * diff + 0.95 * spec;
                let sb = 0.06 + 0.22 * diff + 0.75 * spec;
                let edge = safe_clamp_f32((0.14 - d_s) / 0.008, 0.0, 1.0);
                r = r * (1.0 - edge) + sr * edge;
                g = g * (1.0 - edge) + sg * edge;
                b = b * (1.0 - edge) + sb * edge;
            }

            frame.set_pixel(x, y, Rgba32F::new(r, g, b, 1.0));
        }
    }
    Ok(frame)
}

/// Contrasting Warm Golden Canyon Sunset scene (for Transitions, Split Layout, Light Wrap BG).
fn build_scene_to(w: u32, h: u32) -> Result<LinearFrame, String> {
    let mut frame = LinearFrame::try_new(w, h).map_err(|e| format!("alloc scene_to: {e}"))?;
    let inv_w = 1.0 / (w.max(1) as f32);
    let inv_h = 1.0 / (h.max(1) as f32);
    let aspect = (w as f32) * inv_h;

    for y in 0..h {
        let v = (y as f32 + 0.5) * inv_h;
        for x in 0..w {
            let u = (x as f32 + 0.5) * inv_w;

            // Warm sunset gradient (deep crimson top -> amber -> luminous gold near v=0.35).
            let sky_t = safe_clamp_f32((v - 0.32) / 0.68, 0.0, 1.0);
            let mut r = 0.85 * (1.0 - sky_t).powf(1.2) + 0.22 * sky_t;
            let mut g = 0.42 * (1.0 - sky_t).powf(1.9) + 0.04 * sky_t;
            let mut b = 0.06 + 0.14 * sky_t * (1.0 - sky_t) + 0.08 * sky_t;

            // Large golden sun disc on left side (0.28, 0.66).
            let dx = (u - 0.28) * aspect;
            let dy = v - 0.66;
            let d = (dx * dx + dy * dy).sqrt();
            let halo = (-d * 4.5).exp() * 0.55;
            r += halo * 1.15;
            g += halo * 0.65;
            b += halo * 0.15;
            if d < 0.12 {
                let c = safe_clamp_f32((0.12 - d) / 0.012, 0.0, 1.0);
                r += c * 1.5;
                g += c * 1.15;
                b += c * 0.45;
            }

            // Layered terracotta canyon dunes / mesas.
            let mesa1 = 0.44 + 0.06 * (u * 5.0 + 1.2).sin() + 0.03 * (u * 13.0).cos();
            let mesa2 = 0.28 + 0.045 * (u * 8.0 - 0.5).cos() + 0.02 * (u * 21.0).sin();
            if v < mesa1 {
                r = 0.34;
                g = 0.10;
                b = 0.05;
            }
            if v < mesa2 {
                let stripe = ((u * 18.0 + v * 12.0).sin() * 0.5 + 0.5) * 0.08;
                r = 0.16 + stripe;
                g = 0.045 + stripe * 0.4;
                b = 0.035;
            }

            // Diagonal golden architectural light beam.
            let diag = (u * 0.7 - v * 0.9 + 0.25).abs();
            if diag < 0.035 {
                let beam = safe_clamp_f32((0.035 - diag) / 0.035, 0.0, 1.0);
                r += beam * 0.45;
                g += beam * 0.32;
                b += beam * 0.12;
            }

            frame.set_pixel(x, y, Rgba32F::new(r, g, b, 1.0));
        }
    }
    Ok(frame)
}

/// Crisp floating geometric emblem cutout with transparent alpha outside (for alpha effects).
fn build_scene_alpha(w: u32, h: u32) -> Result<LinearFrame, String> {
    let mut frame = LinearFrame::try_new(w, h).map_err(|e| format!("alloc scene_alpha: {e}"))?;
    let inv_w = 1.0 / (w.max(1) as f32);
    let inv_h = 1.0 / (h.max(1) as f32);
    let aspect = (w as f32) * inv_h;

    for y in 0..h {
        let v = (y as f32 + 0.5) * inv_h;
        for x in 0..w {
            let u = (x as f32 + 0.5) * inv_w;
            let px = (u - 0.5) * aspect;
            let py = v - 0.5;

            // Rotated rounded-square emblem + circular badge ring.
            let rx = (px * FRAC_1_SQRT_2 - py * FRAC_1_SQRT_2).abs() - 0.16;
            let ry = (px * FRAC_1_SQRT_2 + py * FRAC_1_SQRT_2).abs() - 0.16;
            let dist_diamond =
                (rx.max(0.0).powi(2) + ry.max(0.0).powi(2)).sqrt() + rx.max(ry).min(0.0) - 0.04;
            let dist_circle = (px * px + py * py).sqrt() - 0.25;
            let d = dist_diamond.min(dist_circle.abs() - 0.025);

            let alpha = safe_clamp_f32((0.008 - d) / 0.014, 0.0, 1.0);
            if alpha <= 1e-4 {
                frame.set_pixel(x, y, Rgba32F::TRANSPARENT);
            } else {
                let grad = safe_clamp_f32(v * 1.4 - 0.2, 0.0, 1.0);
                let r = 0.95 - 0.25 * grad;
                let g = 0.24 + 0.56 * grad;
                let b = 0.14 + 0.18 * (1.0 - grad);
                frame.set_pixel(x, y, Rgba32F::new(r, g, b, alpha));
            }
        }
    }
    Ok(frame)
}

/// Luminous plasma flare emblem over pure opaque black (for `luma_unmult`).
fn build_scene_black_glow(w: u32, h: u32) -> Result<LinearFrame, String> {
    let mut frame =
        LinearFrame::try_new(w, h).map_err(|e| format!("alloc scene_black_glow: {e}"))?;
    let inv_w = 1.0 / (w.max(1) as f32);
    let inv_h = 1.0 / (h.max(1) as f32);
    let aspect = (w as f32) * inv_h;

    for y in 0..h {
        let v = (y as f32 + 0.5) * inv_h;
        for x in 0..w {
            let u = (x as f32 + 0.5) * inv_w;
            let dx = (u - 0.5) * aspect;
            let dy = v - 0.5;
            let d = (dx * dx + dy * dy).sqrt();
            let ring = (-((d - 0.22) / 0.045).powi(2)).exp();
            let core = (-d * 7.0).exp();
            let r = (core * 1.4 + ring * 0.95).min(1.5);
            let g = (core * 0.85 + ring * 0.52).min(1.5);
            let b = (core * 0.25 + ring * 0.15).min(1.5);
            frame.set_pixel(x, y, Rgba32F::new(r, g, b, 1.0));
        }
    }
    Ok(frame)
}

/// Smooth sinusoidal displacement map (for `displacement_map`).
fn build_displacement_map(w: u32, h: u32) -> Result<LinearFrame, String> {
    let mut frame = LinearFrame::try_new(w, h).map_err(|e| format!("alloc disp_map: {e}"))?;
    let inv_w = 1.0 / (w.max(1) as f32);
    let inv_h = 1.0 / (h.max(1) as f32);
    for y in 0..h {
        let v = (y as f32 + 0.5) * inv_h;
        for x in 0..w {
            let u = (x as f32 + 0.5) * inv_w;
            let rx = 0.5 + 0.5 * (u * 18.0 + (v * 12.0).sin() * 2.0).sin();
            let gy = 0.5 + 0.5 * (v * 14.0 + (u * 10.0).cos() * 2.0).cos();
            frame.set_pixel(x, y, Rgba32F::new(rx, gy, 0.5, 1.0));
        }
    }
    Ok(frame)
}

/// Builds a noisy version of `base` for `temporal_denoise` preview.
fn build_noisy_variant(base: &LinearFrame, frame_seed: u64) -> Result<LinearFrame, String> {
    let w = base.width();
    let h = base.height();
    let mut out = LinearFrame::try_new(w, h).map_err(|e| format!("alloc noisy: {e}"))?;
    for y in 0..h {
        for x in 0..w {
            let p = base.get_pixel_clamped(x as i32, y as i32);
            let nr = hash_2d_signed(x as i32, y as i32, frame_seed, 101) * 0.12;
            let ng = hash_2d_signed(x as i32, y as i32, frame_seed, 202) * 0.12;
            let nb = hash_2d_signed(x as i32, y as i32, frame_seed, 303) * 0.12;
            out.set_pixel(
                x,
                y,
                Rgba32F::new(
                    (p.r + nr).max(0.0),
                    (p.g + ng).max(0.0),
                    (p.b + nb).max(0.0),
                    p.a,
                ),
            );
        }
    }
    Ok(out)
}

/// Builds a scene with a central magenta obstacle patch (for `clean_plate_fill`).
fn build_obstacle_scene(base: &LinearFrame) -> Result<LinearFrame, String> {
    let mut out = LinearFrame::try_new(base.width(), base.height())
        .map_err(|e| format!("alloc obstacle: {e}"))?;
    out.copy_from(base)
        .map_err(|e| format!("copy obstacle: {e}"))?;
    let w = base.width();
    let h = base.height();
    for y in (h * 35 / 100)..(h * 65 / 100) {
        for x in (w * 38 / 100)..(w * 62 / 100) {
            out.set_pixel(x, y, Rgba32F::new(0.95, 0.08, 0.55, 1.0));
        }
    }
    Ok(out)
}

/// Writes a small procedural 9x9x9 warm-teal cinema `.cube` LUT for `cube_lut` preview.
fn write_synthetic_cube_lut(path: &Path) -> Result<(), String> {
    let n = 9usize;
    let mut text = String::from("TITLE \"Bulldog Synthetic Showcase LUT\"\nLUT_3D_SIZE 9\n");
    for bi in 0..n {
        let b = (bi as f32) / ((n - 1) as f32);
        for gi in 0..n {
            let g = (gi as f32) / ((n - 1) as f32);
            for ri in 0..n {
                let r = (ri as f32) / ((n - 1) as f32);
                // S-curve contrast + warm highlights / teal shadows.
                let s = |v: f32| v * v * (3.0 - 2.0 * v);
                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                let rr = safe_clamp_f32(s(r) * 1.12 + 0.08 * luma - 0.04 * (1.0 - luma), 0.0, 1.0);
                let gg = safe_clamp_f32(s(g) * 1.02 + 0.03 * (1.0 - luma), 0.0, 1.0);
                let bb = safe_clamp_f32(s(b) * 0.92 + 0.14 * (1.0 - luma) - 0.05 * luma, 0.0, 1.0);
                text.push_str(&format!("{rr:.5} {gg:.5} {bb:.5}\n"));
            }
        }
    }
    fs::write(path, text).map_err(|e| format!("write synthetic LUT {}: {e}", path.display()))
}

/// Soft highlight roll-off + sRGB encoding + dark checkerboard composite for transparent pixels,
/// written top-down as binary PPM (`P6`).
fn write_frame_ppm(frame: &LinearFrame, path: &Path, show_checker: bool) -> Result<(), String> {
    let w = frame.width();
    let h = frame.height();
    let header = format!("P6\n{w} {h}\n255\n");
    let mut bytes = Vec::with_capacity(header.len() + (w as usize) * (h as usize) * 3);
    bytes.extend_from_slice(header.as_bytes());

    for y_top in 0..h {
        // Flip Y from OpenFX canonical Y-up to standard top-down image order.
        let y_src = h.saturating_sub(1).saturating_sub(y_top);
        for x in 0..w {
            let p = frame.get_pixel_clamped(x as i32, y_src as i32).sanitized();

            let (lin_r, lin_g, lin_b) = if show_checker && p.a < 0.999 {
                let tile = ((x / 12) + (y_top / 12)) & 1;
                let bg = if tile == 0 { 0.028_f32 } else { 0.055_f32 };
                let inv_a = 1.0 - p.a;
                (
                    p.r * p.a + bg * inv_a,
                    p.g * p.a + bg * inv_a,
                    p.b * p.a + bg * inv_a,
                )
            } else {
                (p.r, p.g, p.b)
            };

            // Gentle shoulder roll-off above 1.0 so HDR optical glows retain color saturation.
            let tonemap = |v: f32| -> f32 {
                let c = v.max(0.0);
                if c <= 0.85 {
                    c
                } else {
                    0.85 + 0.15 * (1.0 - (-(c - 0.85) * 1.4).exp())
                }
            };
            let enc = Rgba32F::new(tonemap(lin_r), tonemap(lin_g), tonemap(lin_b), 1.0)
                .from_linear(ColorSpace::Srgb);

            bytes.push(safe_f32_to_u8(enc.r));
            bytes.push(safe_f32_to_u8(enc.g));
            bytes.push(safe_f32_to_u8(enc.b));
        }
    }

    fs::write(path, bytes).map_err(|e| format!("write ppm {}: {e}", path.display()))
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Applies showcase-tuned parameters for effects whose defaults are neutral or identity.
fn configure_preview_params(
    plugin_id: &str,
    context: EffectContext,
    params: &mut ParamSet,
    lut_path: &str,
) {
    if context == EffectContext::Transition {
        params.insert("Transition", ParamValue::Double(0.48));
    }

    match plugin_id {
        "br.com.bulldog.complements.continuus.soft_blur" => {
            params.insert("radius", ParamValue::Double(0.025));
        }
        "br.com.bulldog.complements.continuus.brightness_matte" => {
            params.insert("threshold", ParamValue::Double(0.28));
            params.insert("softness", ParamValue::Double(0.12));
        }
        "br.com.bulldog.complements.continuus.color_matte" => {
            params.insert("key_color", ParamValue::Rgba([0.04, 0.14, 0.24, 1.0]));
            params.insert("tolerance", ParamValue::Double(0.32));
            params.insert("softness", ParamValue::Double(0.15));
        }
        "br.com.bulldog.complements.continuus.detail_sharpen" => {
            params.insert("amount", ParamValue::Double(1.8));
            params.insert("radius", ParamValue::Double(0.012));
        }
        "br.com.bulldog.complements.continuus.kinetic_blur" => {
            params.insert("amount", ParamValue::Double(0.08));
        }
        "br.com.bulldog.complements.continuus.deband_dither" => {
            params.insert("threshold", ParamValue::Double(0.06));
            params.insert("radius", ParamValue::Double(0.03));
            params.insert("dither", ParamValue::Double(0.6));
        }
        "br.com.bulldog.complements.continuus.relief_emboss" => {
            params.insert("depth", ParamValue::Double(2.2));
        }
        "br.com.bulldog.complements.continuus.light_wrap" => {
            params.insert("intensity", ParamValue::Double(1.8));
            params.insert("radius", ParamValue::Double(0.045));
        }
        "br.com.bulldog.complements.continuus.displacement_map" => {
            params.insert("max_horizontal", ParamValue::Double(0.09));
            params.insert("max_vertical", ParamValue::Double(0.07));
        }
        "br.com.bulldog.complements.sapphirus.optical_glow" => {
            params.insert("threshold", ParamValue::Double(0.55));
            params.insert("intensity", ParamValue::Double(1.35));
            params.insert("radius", ParamValue::Double(0.045));
        }
        "br.com.bulldog.complements.sapphirus.chromatic_split" => {
            params.insert("strength", ParamValue::Double(1.0));
        }
        "br.com.bulldog.complements.dulcia_nitentia.optical_vignette" => {
            params.insert("strength", ParamValue::Double(0.75));
            params.insert("grain", ParamValue::Double(0.06));
        }
        "br.com.bulldog.complements.dulcia_nitentia.cdl_grade" => {
            params.insert("slope_r", ParamValue::Double(1.22));
            params.insert("slope_g", ParamValue::Double(1.02));
            params.insert("slope_b", ParamValue::Double(0.84));
            params.insert("power_b", ParamValue::Double(0.88));
            params.insert("saturation", ParamValue::Double(1.28));
        }
        "br.com.bulldog.complements.dulcia_nitentia.tone_tint" => {
            params.insert("mix", ParamValue::Double(0.85));
        }
        "br.com.bulldog.complements.dulcia_nitentia.silver_retain" => {
            params.insert("amount", ParamValue::Double(0.85));
        }
        "br.com.bulldog.complements.dulcia_nitentia.film_scatter" => {
            params.insert("intensity", ParamValue::Double(1.4));
            params.insert("radius", ParamValue::Double(0.04));
        }
        "br.com.bulldog.complements.dulcia_nitentia.focal_tilt" => {
            params.insert("blur_radius", ParamValue::Double(0.03));
            params.insert("saturation_boost", ParamValue::Double(0.35));
        }
        "br.com.bulldog.complements.dulcia_nitentia.hue_isolate" => {
            params.insert("target_color", ParamValue::Rgba([0.9, 0.55, 0.18, 1.0]));
            params.insert("hue_range", ParamValue::Double(0.2));
            params.insert("in_saturation", ParamValue::Double(1.45));
            params.insert("out_saturation", ParamValue::Double(0.1));
        }
        "br.com.bulldog.complements.dulcia_nitentia.bilateral_smooth" => {
            params.insert("radius", ParamValue::Double(0.025));
            params.insert("mix", ParamValue::Double(1.0));
        }
        "br.com.bulldog.complements.dulcia_nitentia.filmic_curve" => {
            params.insert("contrast", ParamValue::Double(1.35));
            params.insert("shoulder", ParamValue::Double(0.65));
            params.insert("mix", ParamValue::Double(1.0));
        }
        "br.com.bulldog.complements.dulcia_nitentia.cube_lut" => {
            params.insert("lut_path", ParamValue::String(lut_path.to_owned()));
            params.insert("mix", ParamValue::Double(1.0));
        }
        "br.com.bulldog.complements.dulcia_nitentia.temporal_denoise" => {
            params.insert("temporal_strength", ParamValue::Double(1.0));
            params.insert("spatial_strength", ParamValue::Double(0.55));
            params.insert("luma_threshold", ParamValue::Double(0.18));
        }
        "br.com.bulldog.complements.caeruleus_nebulosus.letterbox_matte" => {
            params.insert("bar_height", ParamValue::Double(0.14));
        }
        "br.com.bulldog.complements.caeruleus_nebulosus.inset_frame" => {
            params.insert("scale", ParamValue::Double(0.72));
            params.insert("corner_radius", ParamValue::Double(0.06));
            params.insert("border_width", ParamValue::Double(0.015));
        }
        "br.com.bulldog.complements.caeruleus_nebulosus.split_layout" => {
            params.insert("split_position", ParamValue::Double(0.5));
            params.insert("angle_deg", ParamValue::Double(12.0));
            params.insert("divider_width", ParamValue::Double(0.014));
        }
        "br.com.bulldog.complements.caeruleus_nebulosus.text_title" => {
            params.insert("text", ParamValue::String("BULLDOG\n0.1.0".to_owned()));
            params.insert("font_size", ParamValue::Double(0.14));
            params.insert("outline_width", ParamValue::Double(0.012));
            params.insert("shadow_opacity", ParamValue::Double(0.75));
        }
        "br.com.bulldog.complements.tracker_man.planar_transform" => {
            params.insert("scale", ParamValue::Double(0.84));
            params.insert("rotation_deg", ParamValue::Double(-9.0));
            params.insert("tilt_x", ParamValue::Double(0.32));
            params.insert("tilt_y", ParamValue::Double(-0.18));
        }
        "br.com.bulldog.complements.tracker_man.lens_undistort" => {
            params.insert("k1", ParamValue::Double(-0.42));
            params.insert("zoom", ParamValue::Double(1.05));
        }
        "br.com.bulldog.complements.tracker_man.corner_insert" => {
            params.insert("bottom_left", ParamValue::Point2D([0.14, 0.12]));
            params.insert("bottom_right", ParamValue::Point2D([0.88, 0.18]));
            params.insert("top_left", ParamValue::Point2D([0.22, 0.86]));
            params.insert("top_right", ParamValue::Point2D([0.80, 0.90]));
        }
        "br.com.bulldog.complements.tracker_man.mesh_warp" => {
            params.insert("p11", ParamValue::Point2D([0.62, 0.62]));
            params.insert("p10", ParamValue::Point2D([0.5, 0.14]));
            params.insert("p01", ParamValue::Point2D([0.12, 0.44]));
            params.insert("p21", ParamValue::Point2D([0.88, 0.58]));
        }
        "br.com.bulldog.complements.tracker_man.clean_plate_fill" => {
            params.insert("ref_bl", ParamValue::Point2D([0.36, 0.33]));
            params.insert("ref_br", ParamValue::Point2D([0.64, 0.33]));
            params.insert("ref_tl", ParamValue::Point2D([0.36, 0.67]));
            params.insert("ref_tr", ParamValue::Point2D([0.64, 0.67]));
            params.insert("dst_bl", ParamValue::Point2D([0.36, 0.33]));
            params.insert("dst_br", ParamValue::Point2D([0.64, 0.33]));
            params.insert("dst_tl", ParamValue::Point2D([0.36, 0.67]));
            params.insert("dst_tr", ParamValue::Point2D([0.64, 0.67]));
            params.insert("edge_feather", ParamValue::Double(0.06));
        }
        "br.com.bulldog.complements.tracker_man.planar_tracker" => {
            params.insert("output_mode", ParamValue::Choice(2));
        }
        "br.com.bulldog.complements.glass_brokers.pixel_smear" => {
            params.insert("position", ParamValue::Double(0.56));
        }
        "br.com.bulldog.complements.glass_brokers.fluid_refract" => {
            params.insert("amplitude", ParamValue::Double(0.035));
        }
        "br.com.bulldog.complements.universum.pixel_blocks" => {
            params.insert("block_size", ParamValue::Double(0.035));
        }
        "br.com.bulldog.complements.universum.frame_tremor" => {
            params.insert("amplitude", ParamValue::Double(0.045));
            params.insert("rotation", ParamValue::Double(5.5));
        }
        _ => {}
    }
}

/// Renders all plugins in the workspace into `out_dir` (PPM files + `effects-v0.1.0.json`).
pub(crate) fn run_render_previews(args: &[String]) -> Result<(), String> {
    let mut out_dir = Path::new("target/preview-ppm").to_path_buf();
    let mut idx = 0usize;
    while let Some(arg) = args.get(idx) {
        match arg.as_str() {
            "--out-dir" => {
                idx += 1;
                let Some(val) = args.get(idx) else {
                    return Err("--out-dir requires a directory path".to_owned());
                };
                out_dir = Path::new(val).to_path_buf();
            }
            other => return Err(format!("unrecognized option '{other}'")),
        }
        idx += 1;
    }

    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("create out dir {}: {e}", out_dir.display()))?;

    let scene_main = build_scene_main(PREVIEW_W, PREVIEW_H)?;
    let scene_to = build_scene_to(PREVIEW_W, PREVIEW_H)?;
    let scene_alpha = build_scene_alpha(PREVIEW_W, PREVIEW_H)?;
    let scene_black_glow = build_scene_black_glow(PREVIEW_W, PREVIEW_H)?;
    let scene_disp = build_displacement_map(PREVIEW_W, PREVIEW_H)?;
    let scene_obstacle = build_obstacle_scene(&scene_main)?;
    let noisy_t8 = build_noisy_variant(&scene_main, 8)?;
    let noisy_t9 = build_noisy_variant(&scene_main, 9)?;
    let noisy_t10 = build_noisy_variant(&scene_main, 10)?;
    let noisy_t11 = build_noisy_variant(&scene_main, 11)?;
    let noisy_t12 = build_noisy_variant(&scene_main, 12)?;

    let lut_file = out_dir.join("showcase.cube");
    write_synthetic_cube_lut(&lut_file)?;
    let lut_path_str = lut_file.to_string_lossy().into_owned();

    // Save reference frames for Before/After comparison in the web gallery.
    write_frame_ppm(&scene_main, &out_dir.join("ref_main.ppm"), false)?;
    write_frame_ppm(&scene_to, &out_dir.join("ref_to.ppm"), false)?;
    write_frame_ppm(&scene_alpha, &out_dir.join("ref_alpha.ppm"), true)?;
    write_frame_ppm(
        &scene_black_glow,
        &out_dir.join("ref_black_glow.ppm"),
        false,
    )?;
    write_frame_ppm(&scene_obstacle, &out_dir.join("ref_obstacle.ppm"), false)?;
    write_frame_ppm(&noisy_t10, &out_dir.join("ref_noisy.ppm"), false)?;

    let mut pool = BufferPool::new();
    let mut output =
        LinearFrame::try_new(PREVIEW_W, PREVIEW_H).map_err(|e| format!("alloc output: {e}"))?;

    let suites = all_suites_with_plugins();
    let mut json_entries = Vec::new();
    let mut rendered_count = 0usize;

    for suite in &suites {
        for plugin in &suite.plugins {
            let desc = plugin.descriptor();
            let short_slug = desc
                .identifier
                .strip_prefix("br.com.bulldog.complements.")
                .unwrap_or(&desc.identifier)
                .replace('.', "__");

            let mut params = ParamSet::defaults_from(&desc.params);
            configure_preview_params(&desc.identifier, desc.context, &mut params, &lut_path_str);

            let frame_time = match desc.identifier.as_str() {
                "br.com.bulldog.complements.dulcia_nitentia.temporal_denoise" => 10.0,
                "br.com.bulldog.complements.tracker_man.planar_tracker" => 5.0,
                _ => 12.0,
            };

            let ctx = RenderContext {
                frame_time,
                render_scale: [1.0, 1.0],
                bounds: RectI::new(0, 0, PREVIEW_W as i32, PREVIEW_H as i32),
                rod: RectD::new(0.0, 0.0, f64::from(PREVIEW_W), f64::from(PREVIEW_H)),
                color_space: ColorSpace::Linear,
                premult: PreMultiplication::UnPreMultiplied,
                backend: BackendKind::Cpu,
                abort: &NeverAbort,
            };

            let (ref_key, show_checker) = match desc.identifier.as_str() {
                "br.com.bulldog.complements.caeruleus_nebulosus.drop_cast"
                | "br.com.bulldog.complements.caeruleus_nebulosus.edge_stroke"
                | "br.com.bulldog.complements.caeruleus_nebulosus.long_cast"
                | "br.com.bulldog.complements.continuus.light_wrap" => ("ref_alpha", true),
                "br.com.bulldog.complements.caeruleus_nebulosus.luma_unmult" => {
                    ("ref_black_glow", true)
                }
                "br.com.bulldog.complements.continuus.brightness_matte"
                | "br.com.bulldog.complements.continuus.color_matte"
                | "br.com.bulldog.complements.caeruleus_nebulosus.shape_matte"
                | "br.com.bulldog.complements.caeruleus_nebulosus.inset_frame"
                | "br.com.bulldog.complements.tracker_man.planar_transform"
                | "br.com.bulldog.complements.tracker_man.corner_insert"
                | "br.com.bulldog.complements.tracker_man.mesh_warp" => ("ref_main", true),
                "br.com.bulldog.complements.tracker_man.clean_plate_fill" => {
                    ("ref_obstacle", false)
                }
                "br.com.bulldog.complements.dulcia_nitentia.temporal_denoise" => {
                    ("ref_noisy", false)
                }
                _ => ("ref_main", false),
            };

            let render_res = match desc.identifier.as_str() {
                id if desc.context == EffectContext::Transition => {
                    let inputs = RenderInputs::transition(&scene_main, &scene_to);
                    plugin
                        .render(&inputs, &mut output, &params, &ctx, &mut pool)
                        .map_err(|e| format!("render {id}: {e}"))
                }
                "br.com.bulldog.complements.caeruleus_nebulosus.split_layout" => {
                    let aux = [AuxFrame {
                        name: "Secondary",
                        frame: &scene_to,
                    }];
                    let inputs = RenderInputs {
                        source: Some(&scene_main),
                        aux: &aux,
                        ..Default::default()
                    };
                    plugin
                        .render(&inputs, &mut output, &params, &ctx, &mut pool)
                        .map_err(|e| format!("render split_layout: {e}"))
                }
                "br.com.bulldog.complements.continuus.light_wrap" => {
                    let aux = [AuxFrame {
                        name: "Background",
                        frame: &scene_to,
                    }];
                    let inputs = RenderInputs {
                        source: Some(&scene_alpha),
                        aux: &aux,
                        ..Default::default()
                    };
                    plugin
                        .render(&inputs, &mut output, &params, &ctx, &mut pool)
                        .map_err(|e| format!("render light_wrap: {e}"))
                }
                "br.com.bulldog.complements.continuus.displacement_map" => {
                    let aux = [AuxFrame {
                        name: "Map",
                        frame: &scene_disp,
                    }];
                    let inputs = RenderInputs {
                        source: Some(&scene_main),
                        aux: &aux,
                        ..Default::default()
                    };
                    plugin
                        .render(&inputs, &mut output, &params, &ctx, &mut pool)
                        .map_err(|e| format!("render displacement_map: {e}"))
                }
                "br.com.bulldog.complements.tracker_man.clean_plate_fill" => {
                    let aux = [AuxFrame {
                        name: "CleanPlate",
                        frame: &scene_main,
                    }];
                    let inputs = RenderInputs {
                        source: Some(&scene_obstacle),
                        aux: &aux,
                        ..Default::default()
                    };
                    plugin
                        .render(&inputs, &mut output, &params, &ctx, &mut pool)
                        .map_err(|e| format!("render clean_plate_fill: {e}"))
                }
                "br.com.bulldog.complements.tracker_man.planar_tracker" => {
                    let temporal = [TemporalFrame {
                        time: 0.0,
                        frame: &scene_main,
                    }];
                    let inputs = RenderInputs {
                        source: Some(&scene_main),
                        temporal: &temporal,
                        ..Default::default()
                    };
                    plugin
                        .render(&inputs, &mut output, &params, &ctx, &mut pool)
                        .map_err(|e| format!("render planar_tracker: {e}"))
                }
                "br.com.bulldog.complements.dulcia_nitentia.temporal_denoise" => {
                    let temporal = [
                        TemporalFrame {
                            time: 8.0,
                            frame: &noisy_t8,
                        },
                        TemporalFrame {
                            time: 9.0,
                            frame: &noisy_t9,
                        },
                        TemporalFrame {
                            time: 11.0,
                            frame: &noisy_t11,
                        },
                        TemporalFrame {
                            time: 12.0,
                            frame: &noisy_t12,
                        },
                    ];
                    let inputs = RenderInputs {
                        source: Some(&noisy_t10),
                        temporal: &temporal,
                        ..Default::default()
                    };
                    plugin
                        .render(&inputs, &mut output, &params, &ctx, &mut pool)
                        .map_err(|e| format!("render temporal_denoise: {e}"))
                }
                "br.com.bulldog.complements.caeruleus_nebulosus.drop_cast"
                | "br.com.bulldog.complements.caeruleus_nebulosus.edge_stroke"
                | "br.com.bulldog.complements.caeruleus_nebulosus.long_cast" => {
                    let inputs = RenderInputs::single(&scene_alpha);
                    plugin
                        .render(&inputs, &mut output, &params, &ctx, &mut pool)
                        .map_err(|e| format!("render {}: {e}", desc.identifier))
                }
                "br.com.bulldog.complements.caeruleus_nebulosus.luma_unmult" => {
                    let inputs = RenderInputs::single(&scene_black_glow);
                    plugin
                        .render(&inputs, &mut output, &params, &ctx, &mut pool)
                        .map_err(|e| format!("render luma_unmult: {e}"))
                }
                _ => {
                    let inputs = RenderInputs::single(&scene_main);
                    plugin
                        .render(&inputs, &mut output, &params, &ctx, &mut pool)
                        .map_err(|e| format!("render {}: {e}", desc.identifier))
                }
            };
            render_res?;

            let ppm_name = format!("{short_slug}.ppm");
            write_frame_ppm(&output, &out_dir.join(&ppm_name), show_checker)?;

            let ctx_label = match desc.context {
                EffectContext::Filter => "Filter",
                EffectContext::Transition => "Transition",
                EffectContext::General => "General",
                EffectContext::Generator => "Generator",
            };

            json_entries.push(format!(
                concat!(
                    "    {{\n",
                    "      \"id\": \"{}\",\n",
                    "      \"slug\": \"{}\",\n",
                    "      \"name\": \"{}\",\n",
                    "      \"suiteId\": \"{}\",\n",
                    "      \"suiteName\": \"{}\",\n",
                    "      \"bundle\": \"{}\",\n",
                    "      \"context\": \"{}\",\n",
                    "      \"description\": \"{}\",\n",
                    "      \"paramCount\": {},\n",
                    "      \"preview\": \"previews/{}.webp\",\n",
                    "      \"before\": \"previews/{}.webp\"\n",
                    "    }}"
                ),
                json_escape(&desc.identifier),
                json_escape(&short_slug),
                json_escape(&desc.label),
                json_escape(suite.suite_id),
                json_escape(suite.suite_name),
                json_escape(suite.bundle_name),
                ctx_label,
                json_escape(&desc.description),
                desc.params.len(),
                json_escape(&short_slug),
                ref_key,
            ));
            rendered_count += 1;
        }
    }

    let _ = fs::remove_file(&lut_file);

    let json = format!(
        "{{\n  \"version\": \"0.1.0\",\n  \"pluginCount\": {rendered_count},\n  \"suiteCount\": {},\n  \"effects\": [\n{}\n  ]\n}}\n",
        suites.len(),
        json_entries.join(",\n")
    );
    fs::write(out_dir.join("effects-v0.1.0.json"), json)
        .map_err(|e| format!("write manifest: {e}"))?;

    println!(
        "Rendered {rendered_count} v0.1.0 effect previews into {}",
        out_dir.display()
    );
    Ok(())
}
