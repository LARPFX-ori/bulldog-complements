//! **Bulldog Constellation Net** — Connected procedural particle plexus and node network.
//!
//! Simulates deterministic drifting particle nodes and connects nearby neighbors within
//! `link_distance` using anti-aliased glowing line segments in linear light.

use core::f32::consts::TAU;

use bulldog_core::{
    BufferPool, CoreError, CoreResult, DeterministicRng, EffectContext, EffectDescriptor,
    EffectPlugin, IdentityClip, LinearFrame, ParamDescriptor, ParamSet, RenderContext,
    RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f64,
};

/// OpenFX identifier for the Particulae Legales Constellation Net effect.
pub const CONSTELLATION_NET_ID: &str =
    "br.com.bulldog.complements.particulae_legales.constellation_net";

/// Hard upper bound on plexus nodes per frame (§0.5 bounded work).
pub const MAX_NETWORK_NODES: i32 = 96;

/// Hard upper bound on active connecting segments evaluated per frame (§0.5).
const MAX_NETWORK_LINKS: usize = 256;

#[derive(Clone, Copy)]
struct NetNode {
    x: f32,
    y: f32,
    radius: f32,
    brightness: f32,
}

#[derive(Clone, Copy)]
struct NetLink {
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
    strength: f32,
}

#[inline]
fn dist_point_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    if len2 <= 1e-10 {
        let dx = px - ax;
        let dy = py - ay;
        return (dx * dx + dy * dy).sqrt();
    }
    let apx = px - ax;
    let apy = py - ay;
    let t = safe_clamp_f32((apx * abx + apy * aby) / len2, 0.0, 1.0);
    let cx = ax + abx * t;
    let cy = ay + aby * t;
    let dx = px - cx;
    let dy = py - cy;
    (dx * dx + dy * dy).sqrt()
}

/// Deterministic proximity-connected particle constellation network.
#[derive(Debug, Default)]
pub struct ConstellationNetEffect;

impl EffectPlugin for ConstellationNetEffect {
    fn supports_generator_context(&self) -> bool {
        true
    }

    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CONSTELLATION_NET_ID.to_owned(),
            label: "Bulldog Constellation Net".to_owned(),
            grouping: "Bulldog Particulae Legales".to_owned(),
            description: "Deterministic drifting particle nodes linked dynamically by glowing proximity strands in linear light."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "opacity",
                    "Intensity",
                    "Master opacity and glow intensity of nodes and links",
                    0.85,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "node_count",
                    "Node Count",
                    "Number of drifting network nodes (bounded for real-time speed)",
                    38,
                    4,
                    MAX_NETWORK_NODES,
                ),
                ParamDescriptor::double(
                    "link_distance",
                    "Link Distance",
                    "Maximum normalized distance between connected nodes",
                    0.28,
                    0.04,
                    0.65,
                ),
                ParamDescriptor::double(
                    "node_size",
                    "Node Radius",
                    "Normalized radius of glowing particle nodes",
                    0.009,
                    0.002,
                    0.035,
                ),
                ParamDescriptor::double(
                    "line_width",
                    "Link Thickness",
                    "Normalized thickness of connecting strands",
                    0.0032,
                    0.0008,
                    0.015,
                ),
                ParamDescriptor::double(
                    "speed",
                    "Drift Speed",
                    "Orbital and linear drift velocity of nodes",
                    0.45,
                    0.0,
                    3.0,
                ),
                ParamDescriptor::rgba(
                    "node_color",
                    "Node Color",
                    "Linear RGBA color of glowing network nodes",
                    [0.35, 0.92, 1.0, 1.0],
                ),
                ParamDescriptor::rgba(
                    "link_color",
                    "Link Color",
                    "Linear RGBA color of connecting proximity strands",
                    [0.14, 0.58, 0.96, 1.0],
                ),
                ParamDescriptor::int(
                    "seed",
                    "Seed",
                    "Deterministic seed for node positions and orbits",
                    612,
                    0,
                    999_999,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let opacity = params.get_double("opacity", 0.85, 0.0, 1.0);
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
        let opacity = params.get_double("opacity", 0.85, 0.0, 1.0) as f32;
        if opacity <= 1e-6 {
            return output.copy_from(src);
        }

        let node_count = params.get_int("node_count", 38, 4, MAX_NETWORK_NODES) as usize;
        let link_dist = params.get_double("link_distance", 0.28, 0.04, 0.65) as f32;
        let node_size = params.get_double("node_size", 0.009, 0.002, 0.035) as f32;
        let line_width = params.get_double("line_width", 0.0032, 0.0008, 0.015) as f32;
        let speed = params.get_double("speed", 0.45, 0.0, 3.0) as f32;
        let node_col = params.get_rgba("node_color", [0.35, 0.92, 1.0, 1.0]);
        let link_col = params.get_rgba("link_color", [0.14, 0.58, 0.96, 1.0]);
        let seed = params.get_int("seed", 612, 0, 999_999) as u64;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let t = sanitize_f64(ctx.frame_time, 0.0) as f32 * 0.05 * speed;

        // Precompute deterministic node coordinates once per frame.
        let mut rng = DeterministicRng::new(0, seed, 0xC045_7E11);
        let mut nodes = Vec::with_capacity(node_count);
        for _ in 0..node_count {
            let cx = rng.range_f32(0.05, 0.95) * aspect;
            let cy = rng.range_f32(0.05, 0.95);
            let orbit_rx = rng.range_f32(0.03, 0.14);
            let orbit_ry = rng.range_f32(0.03, 0.14);
            let freq_x = rng.range_f32(0.5, 1.6);
            let freq_y = rng.range_f32(0.5, 1.6);
            let ph_x = rng.range_f32(0.0, TAU);
            let ph_y = rng.range_f32(0.0, TAU);
            let depth = rng.range_f32(0.45, 1.0);

            let x = (cx + (t * freq_x + ph_x).cos() * orbit_rx).clamp(-0.05, aspect + 0.05);
            let y = (cy + (t * freq_y + ph_y).sin() * orbit_ry).clamp(-0.05, 1.05);

            nodes.push(NetNode {
                x,
                y,
                radius: node_size * (0.55 + 0.65 * depth),
                brightness: (0.45 + 0.55 * depth) * opacity,
            });
        }

        // Precompute bounded proximity links with tight AABBs for fast row culling.
        let pad = line_width * 2.5 + inv_h;
        let mut links = Vec::with_capacity(MAX_NETWORK_LINKS.min(node_count * 4));
        'outer: for (i, a) in nodes.iter().enumerate() {
            for b in nodes.iter().skip(i + 1) {
                let dx = b.x - a.x;
                let dy = b.y - a.y;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist < link_dist && dist > 1e-4 {
                    let fade = 1.0 - safe_div_f32(dist, link_dist, 1.0);
                    links.push(NetLink {
                        ax: a.x,
                        ay: a.y,
                        bx: b.x,
                        by: b.y,
                        min_x: a.x.min(b.x) - pad,
                        max_x: a.x.max(b.x) + pad,
                        min_y: a.y.min(b.y) - pad,
                        max_y: a.y.max(b.y) + pad,
                        strength: fade * fade * opacity * 0.85,
                    });
                    if links.len() >= MAX_NETWORK_LINKS {
                        break 'outer;
                    }
                }
            }
        }

        let aa_px = inv_h.max(0.0005);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let row_start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(row_start..row_start + w_usize) else {
                return;
            };

            for (x, (src_px, dst_px)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let px_x = (x as f32 + 0.5) * inv_w * aspect;
                let base = src_px.sanitized();

                let mut link_acc = 0.0_f32;
                for l in &links {
                    if py < l.min_y || py > l.max_y || px_x < l.min_x || px_x > l.max_x {
                        continue;
                    }
                    let d = dist_point_to_segment(px_x, py, l.ax, l.ay, l.bx, l.by);
                    if d < line_width + aa_px * 2.0 {
                        let cov = safe_clamp_f32(
                            safe_div_f32(line_width + aa_px - d, aa_px * 2.0, 0.0),
                            0.0,
                            1.0,
                        );
                        link_acc += cov * l.strength;
                    }
                }

                let mut node_acc = 0.0_f32;
                for n in &nodes {
                    let halo_r = n.radius * 2.4;
                    let dy = py - n.y;
                    if dy.abs() > halo_r {
                        continue;
                    }
                    let dx = px_x - n.x;
                    if dx.abs() > halo_r {
                        continue;
                    }
                    let d = (dx * dx + dy * dy).sqrt();
                    if d < halo_r {
                        let core = safe_clamp_f32(
                            safe_div_f32(n.radius + aa_px - d, aa_px * 2.0, 0.0),
                            0.0,
                            1.0,
                        );
                        let nd = safe_div_f32(d, n.radius.max(1e-4), 10.0);
                        let halo = (-nd * nd * 0.9).exp() * 0.55;
                        node_acc += (core + halo) * n.brightness;
                    }
                }

                if link_acc <= 1e-6 && node_acc <= 1e-6 {
                    *dst_px = base;
                    continue;
                }

                let er = link_acc * link_col[0] + node_acc * node_col[0];
                let eg = link_acc * link_col[1] + node_acc * node_col[1];
                let eb = link_acc * link_col[2] + node_acc * node_col[2];
                let out_a = safe_clamp_f32(base.a.max((link_acc + node_acc).min(1.0)), 0.0, 1.0);
                *dst_px = Rgba32F::new(
                    (base.r + er).max(0.0),
                    (base.g + eg).max(0.0),
                    (base.b + eb).max(0.0),
                    out_a,
                );
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };
    use bulldog_ofx::validate_plugin;

    use super::*;

    fn test_ctx(width: u32, height: u32, t: f64) -> RenderContext<'static> {
        static ABORT: NeverAbort = NeverAbort;
        RenderContext {
            frame_time: t,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, width as i32, height as i32),
            rod: RectD::new(0.0, 0.0, f64::from(width), f64::from(height)),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::UnPreMultiplied,
            abort: &ABORT,
            backend: BackendKind::Cpu,
        }
    }

    #[test]
    fn constellation_net_identity_determinism_and_glow() {
        let effect = ConstellationNetEffect;
        assert!(validate_plugin(&effect.descriptor()).is_ok());

        let mut params = ParamSet::defaults_from(&effect.descriptor().params);
        params.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&params, 0.0), Some(IdentityClip::Source));

        params.insert("opacity", ParamValue::Double(1.0));
        let mut src = LinearFrame::try_new(48, 36).expect("src");
        for px in src.pixels_mut() {
            *px = Rgba32F::BLACK;
        }
        let mut out_a = LinearFrame::try_new(48, 36).expect("out_a");
        let mut out_b = LinearFrame::try_new(48, 36).expect("out_b");
        let mut pool = BufferPool::new();

        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_a,
                &params,
                &test_ctx(48, 36, 3.0),
                &mut pool,
            )
            .expect("render a");
        effect
            .render(
                &RenderInputs::single(&src),
                &mut out_b,
                &params,
                &test_ctx(48, 36, 3.0),
                &mut pool,
            )
            .expect("render b");

        assert_eq!(out_a.pixels(), out_b.pixels());
        let bright_pixels = out_a.pixels().iter().filter(|p| p.b > 0.15).count();
        assert!(
            bright_pixels > 20,
            "expected glowing nodes & links: {bright_pixels}"
        );
    }
}
