//! Procedural synthetic test plates, safe P6 PPM I/O, and fast linear-to-sRGB
//! RGBA8 conversion for `bulldog_studio` (`AGENTS.md` §0.4, §1.3).

use std::fs;
use std::path::Path;

use bulldog_core::{CoreError, CoreResult, LinearFrame, Rgba32F, safe_clamp_f32, safe_f32_to_u8};

/// Maximum P6 PPM file size accepted by `bulldog_studio` (32 MiB, §0.4).
pub const MAX_PPM_FILE_BYTES: usize = 32 * 1024 * 1024;

/// Built-in original procedural test plates available inside `bulldog_studio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestPlateKind {
    TwilightSkyline,
    WarmDesert,
    ColorChart,
}

impl TestPlateKind {
    pub const ALL: &'static [Self] = &[Self::TwilightSkyline, Self::WarmDesert, Self::ColorChart];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::TwilightSkyline => "Twilight Skyline (HDR)",
            Self::WarmDesert => "Warm Canyon (Secondary)",
            Self::ColorChart => "Color Calibration Chart",
        }
    }
}

/// Generates an original procedural linear-light test plate in canonical OpenFX Y-up order.
pub fn build_test_plate(kind: TestPlateKind, width: u32, height: u32) -> CoreResult<LinearFrame> {
    match kind {
        TestPlateKind::TwilightSkyline => build_twilight_skyline(width, height),
        TestPlateKind::WarmDesert => build_warm_desert(width, height),
        TestPlateKind::ColorChart => build_color_chart(width, height),
    }
}

fn build_twilight_skyline(w: u32, h: u32) -> CoreResult<LinearFrame> {
    let mut frame = LinearFrame::try_new(w, h)?;
    let inv_w = 1.0 / (w.max(1) as f32);
    let inv_h = 1.0 / (h.max(1) as f32);
    let aspect = (w as f32) * inv_h;

    for y in 0..h {
        let v = (y as f32 + 0.5) * inv_h;
        for x in 0..w {
            let u = (x as f32 + 0.5) * inv_w;
            let horizon = 0.36_f32;
            let mut r;
            let mut g;
            let mut b;

            if v >= horizon {
                let sky_t = safe_clamp_f32((v - horizon) / (1.0 - horizon), 0.0, 1.0);
                r = 0.02 + 0.30 * (1.0 - sky_t).powf(2.5);
                g = 0.035 + 0.16 * (1.0 - sky_t).powf(1.8) + 0.03 * (1.0 - sky_t);
                b = 0.10 + 0.24 * (1.0 - sky_t).powf(1.3);

                // Radiant HDR studio orb at (0.72, 0.72) for optical glows & lens flares.
                let dx = (u - 0.72) * aspect;
                let dy = v - 0.72;
                let dist = (dx * dx + dy * dy).sqrt();
                let halo = (-dist * 5.2).exp() * 0.42;
                r += halo * 1.15;
                g += halo * 0.88;
                b += halo * 0.56;
                if dist < 0.085 {
                    let core = safe_clamp_f32((0.085 - dist) / 0.015, 0.0, 1.0);
                    r += core * 2.1;
                    g += core * 1.75;
                    b += core * 1.15;
                }

                // Stylized skyline towers with warm lit windows.
                let tower_band = (u * 11.0).floor() as i32;
                let tower_h = match tower_band {
                    1 => 0.52,
                    2 => 0.62,
                    3 => 0.48,
                    4 => 0.68,
                    5 => 0.55,
                    7 => 0.58,
                    8 => 0.50,
                    9 => 0.44,
                    _ => 0.36,
                };
                if v < tower_h {
                    r = 0.016;
                    g = 0.022;
                    b = 0.038;
                    let wx = ((u * 44.0).fract() - 0.5).abs();
                    let wy = ((v * 34.0).fract() - 0.5).abs();
                    if wx < 0.22 && wy < 0.20 && ((tower_band * 13 + (v * 34.0) as i32) % 3 != 0) {
                        r = 1.15;
                        g = 0.78;
                        b = 0.28;
                    }
                }
            } else {
                // Reflective twilight water below horizon.
                let depth = safe_clamp_f32((horizon - v) / horizon, 0.0, 1.0);
                let ripple = ((v * 90.0 + (u * 25.0).sin() * 1.6).sin()) * 0.5 + 0.5;
                r = 0.015 + 0.09 * (1.0 - depth) + 0.02 * ripple;
                g = 0.032 + 0.08 * (1.0 - depth) + 0.025 * ripple;
                b = 0.075 + 0.14 * (1.0 - depth);

                // Shimmering reflection of the orb.
                let rx = (u - 0.72 + (v * 65.0).sin() * 0.012).abs();
                let shimmer = (-rx * 24.0).exp() * (0.45 + 0.55 * ripple) * (1.0 - 0.4 * depth);
                r += shimmer * 0.85;
                g += shimmer * 0.62;
                b += shimmer * 0.32;
            }

            frame.set_pixel(x, y, Rgba32F::new(r, g, b, 1.0));
        }
    }
    Ok(frame)
}

fn build_warm_desert(w: u32, h: u32) -> CoreResult<LinearFrame> {
    let mut frame = LinearFrame::try_new(w, h)?;
    let inv_w = 1.0 / (w.max(1) as f32);
    let inv_h = 1.0 / (h.max(1) as f32);

    for y in 0..h {
        let v = (y as f32 + 0.5) * inv_h;
        for x in 0..w {
            let u = (x as f32 + 0.5) * inv_w;
            let dune = 0.40 + 0.08 * (u * 5.2).sin() + 0.04 * (u * 12.0 + 1.1).cos();
            let (r, g, b) = if v >= dune {
                let t = safe_clamp_f32((v - dune) / (1.0 - dune).max(0.01), 0.0, 1.0);
                (
                    0.55 * (1.0 - t) + 0.12 * t,
                    0.28 * (1.0 - t) + 0.18 * t,
                    0.12 * (1.0 - t) + 0.36 * t,
                )
            } else {
                let d = safe_clamp_f32((dune - v) / dune.max(0.01), 0.0, 1.0);
                let ridge = ((u * 18.0 + v * 10.0).sin() * 0.5 + 0.5) * 0.06;
                (
                    0.34 * (1.0 - 0.55 * d) + ridge,
                    0.16 * (1.0 - 0.60 * d) + ridge * 0.5,
                    0.07 * (1.0 - 0.50 * d),
                )
            };
            frame.set_pixel(x, y, Rgba32F::new(r, g, b, 1.0));
        }
    }
    Ok(frame)
}

fn build_color_chart(w: u32, h: u32) -> CoreResult<LinearFrame> {
    const PATCHES: [[f32; 3]; 12] = [
        [0.45, 0.08, 0.06],
        [0.72, 0.34, 0.08],
        [0.82, 0.72, 0.10],
        [0.10, 0.52, 0.14],
        [0.06, 0.48, 0.56],
        [0.08, 0.16, 0.62],
        [0.42, 0.12, 0.54],
        [0.64, 0.24, 0.44],
        [0.52, 0.36, 0.26],
        [0.30, 0.20, 0.14],
        [0.18, 0.42, 0.64],
        [0.76, 0.58, 0.44],
    ];

    let mut frame = LinearFrame::try_new(w, h)?;
    let inv_w = 1.0 / (w.max(1) as f32);
    let inv_h = 1.0 / (h.max(1) as f32);

    for y in 0..h {
        let v = (y as f32 + 0.5) * inv_h;
        for x in 0..w {
            let u = (x as f32 + 0.5) * inv_w;
            let px = if v < 0.22 {
                // Bottom 12-step neutral gray ramp.
                let step = ((u * 12.0).floor() as usize).min(11);
                let luma = (step as f32 / 11.0).powf(2.2);
                Rgba32F::new(luma, luma, luma, 1.0)
            } else if v > 0.28 && v < 0.88 && u > 0.06 && u < 0.94 {
                let cu = (u - 0.06) / 0.88;
                let cv = (v - 0.28) / 0.60;
                let col = ((cu * 6.0).floor() as usize).min(5);
                let row = ((cv * 2.0).floor() as usize).min(1);
                let fx = (cu * 6.0).fract();
                let fy = (cv * 2.0).fract();
                if fx < 0.08 || fx > 0.92 || fy < 0.10 || fy > 0.90 {
                    Rgba32F::new(0.02, 0.02, 0.025, 1.0)
                } else {
                    let idx = (row * 6 + col).min(PATCHES.len() - 1);
                    let rgb = PATCHES.get(idx).copied().unwrap_or([0.2, 0.2, 0.2]);
                    Rgba32F::new(rgb[0], rgb[1], rgb[2], 1.0)
                }
            } else {
                Rgba32F::new(0.035, 0.038, 0.044, 1.0)
            };
            frame.set_pixel(x, y, px);
        }
    }
    Ok(frame)
}

/// Converts a canonical OpenFX Y-up [`LinearFrame`] into a top-down sRGB RGBA8 byte buffer
/// ready for `egui::ColorImage::from_rgba_unmultiplied`.
#[must_use]
pub fn linear_frame_to_srgb_rgba8(frame: &LinearFrame) -> Vec<u8> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let mut out = vec![0u8; w.saturating_mul(h).saturating_mul(4)];
    let src = frame.pixels();

    for top_y in 0..h {
        let ofx_y = h.saturating_sub(1).saturating_sub(top_y);
        let src_start = ofx_y.saturating_mul(w);
        let src_end = src_start.saturating_add(w);
        let dst_start = top_y.saturating_mul(w).saturating_mul(4);
        let dst_end = dst_start.saturating_add(w.saturating_mul(4));
        let (Some(src_row), Some(dst_row)) =
            (src.get(src_start..src_end), out.get_mut(dst_start..dst_end))
        else {
            break;
        };
        for (px, chunk) in src_row.iter().zip(dst_row.chunks_exact_mut(4)) {
            if let [r, g, b, a] = chunk {
                *r = linear_to_srgb_u8(px.r);
                *g = linear_to_srgb_u8(px.g);
                *b = linear_to_srgb_u8(px.b);
                *a = safe_f32_to_u8(px.a);
            }
        }
    }
    out
}

#[inline]
fn linear_to_srgb_u8(linear: f32) -> u8 {
    let x = safe_clamp_f32(linear, 0.0, 1.0);
    let srgb = if x <= 0.003_130_8 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    safe_f32_to_u8(srgb)
}

#[inline]
fn srgb_u8_to_linear(v: u8) -> f32 {
    let s = f32::from(v) / 255.0;
    if s <= 0.040_45 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// Loads a binary `P6` PPM image into a canonical OpenFX Y-up [`LinearFrame`] safely.
pub fn load_ppm_frame(path: &Path) -> CoreResult<LinearFrame> {
    let meta = fs::metadata(path).map_err(|err| {
        CoreError::InvalidParameter(format!("cannot stat PPM '{}': {err}", path.display()))
    })?;
    if meta.len() > MAX_PPM_FILE_BYTES as u64 {
        return Err(CoreError::InvalidParameter(format!(
            "PPM '{}' exceeds safety limit ({MAX_PPM_FILE_BYTES} bytes)",
            path.display()
        )));
    }
    let bytes = fs::read(path).map_err(|err| {
        CoreError::InvalidParameter(format!("cannot read PPM '{}': {err}", path.display()))
    })?;

    let mut pos = 0usize;
    let magic = next_ppm_token(&bytes, &mut pos)?;
    if magic != "P6" {
        return Err(CoreError::InvalidParameter(format!(
            "unsupported PPM magic '{magic}' (expected P6)"
        )));
    }
    let width: u32 = next_ppm_token(&bytes, &mut pos)?
        .parse()
        .map_err(|_| CoreError::InvalidParameter("invalid PPM width".to_owned()))?;
    let height: u32 = next_ppm_token(&bytes, &mut pos)?
        .parse()
        .map_err(|_| CoreError::InvalidParameter("invalid PPM height".to_owned()))?;
    let maxval: u32 = next_ppm_token(&bytes, &mut pos)?
        .parse()
        .map_err(|_| CoreError::InvalidParameter("invalid PPM maxval".to_owned()))?;
    if maxval != 255 {
        return Err(CoreError::InvalidParameter(format!(
            "unsupported PPM maxval {maxval} (expected 255)"
        )));
    }
    // Single whitespace byte separates header from binary RGB data.
    if pos < bytes.len() && bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
        pos += 1;
    }

    let expected_rgb = (width as usize)
        .checked_mul(height as usize)
        .and_then(|p| p.checked_mul(3))
        .ok_or(CoreError::InvalidDimensions { width, height })?;
    let data = bytes.get(pos..).ok_or(CoreError::BufferTooSmall {
        required: expected_rgb,
        actual: 0,
    })?;
    if data.len() < expected_rgb {
        return Err(CoreError::BufferTooSmall {
            required: expected_rgb,
            actual: data.len(),
        });
    }

    let mut frame = LinearFrame::try_new(width, height)?;
    let w = width as usize;
    let h = height as usize;
    for top_y in 0..h {
        let ofx_y = (h - 1 - top_y) as u32;
        let row_off = top_y.saturating_mul(w).saturating_mul(3);
        let row_end = row_off.saturating_add(w.saturating_mul(3));
        let Some(row) = data.get(row_off..row_end) else {
            break;
        };
        for (x, rgb) in row.chunks_exact(3).enumerate() {
            if let [r, g, b] = *rgb {
                frame.set_pixel(
                    x as u32,
                    ofx_y,
                    Rgba32F::new(
                        srgb_u8_to_linear(r),
                        srgb_u8_to_linear(g),
                        srgb_u8_to_linear(b),
                        1.0,
                    ),
                );
            }
        }
    }

    Ok(frame)
}

/// Writes a canonical OpenFX Y-up [`LinearFrame`] as a standard top-down binary `P6` PPM.
pub fn save_ppm_frame(path: &Path, frame: &LinearFrame) -> CoreResult<()> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let header = format!("P6\n{w} {h}\n255\n");
    let mut bytes = Vec::with_capacity(
        header
            .len()
            .saturating_add(w.saturating_mul(h).saturating_mul(3)),
    );
    bytes.extend_from_slice(header.as_bytes());

    let src = frame.pixels();
    for top_y in 0..h {
        let ofx_y = h.saturating_sub(1).saturating_sub(top_y);
        let start = ofx_y.saturating_mul(w);
        let end = start.saturating_add(w);
        if let Some(row) = src.get(start..end) {
            for px in row {
                bytes.push(linear_to_srgb_u8(px.r));
                bytes.push(linear_to_srgb_u8(px.g));
                bytes.push(linear_to_srgb_u8(px.b));
            }
        }
    }
    fs::write(path, &bytes).map_err(|err| {
        CoreError::Internal(format!("failed saving PPM '{}': {err}", path.display()))
    })
}

fn next_ppm_token(bytes: &[u8], pos: &mut usize) -> CoreResult<String> {
    while let Some(&b) = bytes.get(*pos) {
        if b == b'#' {
            while let Some(&c) = bytes.get(*pos) {
                *pos += 1;
                if c == b'\n' {
                    break;
                }
            }
        } else if b.is_ascii_whitespace() {
            *pos += 1;
        } else {
            break;
        }
    }
    let start = *pos;
    while let Some(&b) = bytes.get(*pos) {
        if b.is_ascii_whitespace() || b == b'#' {
            break;
        }
        *pos += 1;
    }
    if *pos == start {
        return Err(CoreError::InvalidParameter(
            "unexpected EOF in PPM header".to_owned(),
        ));
    }
    let slice = bytes
        .get(start..*pos)
        .ok_or_else(|| CoreError::InvalidParameter("PPM header slice out of bounds".to_owned()))?;
    std::str::from_utf8(slice)
        .map(str::to_owned)
        .map_err(|_| CoreError::InvalidParameter("non-UTF8 token in PPM header".to_owned()))
}
