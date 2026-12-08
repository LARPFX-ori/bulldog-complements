//! GPU × CPU numerical parity (`<= 1e-3`) and automatic CPU fallback tests for `bulldog_gpu`.

use bulldog_core::dsp::gaussian_approx_blur;
use bulldog_core::{
    AtomicAbort, BackendKind, BufferPool, CoreError, LinearFrame, NeverAbort, Rgba32F,
};
use bulldog_gpu::{
    GpuContext, bilateral_smooth_cpu_reference, bilateral_smooth_gpu_or_cpu,
    gaussian_approx_blur_gpu_or_cpu, optical_glow_cpu_reference,
};

#[allow(clippy::unwrap_used)]
fn build_synthetic_hdr_alpha_frame(pool: &mut BufferPool, w: u32, h: u32) -> LinearFrame {
    let mut frame = pool.acquire(w, h).unwrap();
    for y in 0..h {
        for x in 0..w {
            let px = if x < w / 4 {
                Rgba32F::TRANSPARENT
            } else if x == w / 2 && y == h / 2 {
                Rgba32F::new(4.5, 2.8, 1.2, 1.0)
            } else {
                let u = (x as f32 + 0.5) / w as f32;
                let v = (y as f32 + 0.5) / h as f32;
                let ripple = if (x + y) % 2 == 0 { 0.04 } else { -0.04 };
                Rgba32F::new(
                    (0.2 + 0.6 * u + ripple).max(0.0),
                    (0.15 + 0.5 * v - ripple).max(0.0),
                    (0.35 + 0.3 * (u * v)).max(0.0),
                    if x < w / 3 { 0.5 } else { 1.0 },
                )
            };
            frame.set_pixel(x, y, px);
        }
    }
    frame
}

fn max_channel_delta(a: &LinearFrame, b: &LinearFrame) -> f32 {
    assert_eq!(a.width(), b.width());
    assert_eq!(a.height(), b.height());
    let mut max_d = 0.0_f32;
    for (pa, pb) in a.pixels().iter().zip(b.pixels().iter()) {
        for c in [pa.r, pa.g, pa.b, pa.a, pb.r, pb.g, pb.b, pb.a] {
            assert!(c.is_finite(), "non-finite pixel: a={pa:?} b={pb:?}");
        }
        let d = (pa.r - pb.r)
            .abs()
            .max((pa.g - pb.g).abs())
            .max((pa.b - pb.b).abs())
            .max((pa.a - pb.a).abs());
        if d > max_d {
            max_d = d;
        }
    }
    max_d
}

#[test]
fn gpu_kernels_match_cpu_reference_within_1e3_tolerance() {
    let Some(gpu) = GpuContext::global() else {
        eprintln!(
            "bulldog_gpu: no hardware/software wgpu adapter on this runner; skipping GPU parity assertions"
        );
        return;
    };
    eprintln!("bulldog_gpu active adapter: {:?}", gpu.adapter_summary());

    let mut pool = BufferPool::new();
    let src = build_synthetic_hdr_alpha_frame(&mut pool, 63, 47);

    // 1. Separable 3-pass Gaussian-approx blur parity (including premultiplied alpha & HDR).
    let mut cpu_blur = pool.acquire(1, 1).unwrap();
    let mut scratch = pool.acquire(1, 1).unwrap();
    gaussian_approx_blur(&src, &mut cpu_blur, &mut scratch, 5, &NeverAbort).unwrap();

    let mut gpu_blur = pool.acquire(1, 1).unwrap();
    gpu.gaussian_approx_blur(&src, &mut gpu_blur, 5).unwrap();

    let blur_delta = max_channel_delta(&cpu_blur, &gpu_blur);
    assert!(
        blur_delta <= 1e-3,
        "GPU/CPU blur delta exceeded 1e-3: {blur_delta}"
    );

    // 2. Edge-preserving bilateral smooth parity.
    let mut cpu_bilat = pool.acquire(1, 1).unwrap();
    bilateral_smooth_cpu_reference(&src, &mut cpu_bilat, 4, 2.5, 0.15, 0.85, &NeverAbort).unwrap();

    let mut gpu_bilat = pool.acquire(1, 1).unwrap();
    gpu.bilateral_smooth(&src, &mut gpu_bilat, 4, 2.5, 0.15, 0.85)
        .unwrap();

    let bilat_delta = max_channel_delta(&cpu_bilat, &gpu_bilat);
    assert!(
        bilat_delta <= 1e-3,
        "GPU/CPU bilateral delta exceeded 1e-3: {bilat_delta}"
    );

    // 3. Optical HDR glow parity (extract + 3-pass blur + composite).
    let mut cpu_glow = pool.acquire(1, 1).unwrap();
    optical_glow_cpu_reference(
        &src,
        &mut cpu_glow,
        0.75,
        1.1,
        4,
        [1.0, 0.85, 0.65],
        &NeverAbort,
        &mut pool,
    )
    .unwrap();

    let mut gpu_glow = pool.acquire(1, 1).unwrap();
    gpu.optical_glow(&src, &mut gpu_glow, 0.75, 1.1, 4, [1.0, 0.85, 0.65])
        .unwrap();

    let glow_delta = max_channel_delta(&cpu_glow, &gpu_glow);
    assert!(
        glow_delta <= 1e-3,
        "GPU/CPU optical glow delta exceeded 1e-3: {glow_delta}"
    );

    // 4. Multi-tap kinetic blur executes cleanly across Linear, Zoom, and Spin modes.
    let mut gpu_kin = pool.acquire(1, 1).unwrap();
    for mode in 0..3u32 {
        gpu.kinetic_blur(&src, &mut gpu_kin, mode, 0.06, 0.4, [0.5, 0.5], 15, true)
            .unwrap();
        assert!(
            gpu_kin
                .pixels()
                .iter()
                .all(|p| p.r.is_finite() && p.a.is_finite())
        );
    }
}

#[test]
fn hybrid_dispatchers_support_cpu_fallback_and_cooperative_abort() {
    let mut pool = BufferPool::new();
    let src = build_synthetic_hdr_alpha_frame(&mut pool, 32, 24);
    let mut out_cpu = pool.acquire(1, 1).unwrap();
    let mut out_hybrid = pool.acquire(1, 1).unwrap();

    gaussian_approx_blur_gpu_or_cpu(
        &src,
        &mut out_cpu,
        3,
        BackendKind::Cpu,
        &NeverAbort,
        &mut pool,
    )
    .unwrap();
    gaussian_approx_blur_gpu_or_cpu(
        &src,
        &mut out_hybrid,
        3,
        BackendKind::GpuWithCpuFallback,
        &NeverAbort,
        &mut pool,
    )
    .unwrap();
    assert!(max_channel_delta(&out_cpu, &out_hybrid) <= 1e-3);

    bilateral_smooth_gpu_or_cpu(
        &src,
        &mut out_cpu,
        2,
        2.0,
        0.2,
        1.0,
        BackendKind::Cpu,
        &NeverAbort,
    )
    .unwrap();
    bilateral_smooth_gpu_or_cpu(
        &src,
        &mut out_hybrid,
        2,
        2.0,
        0.2,
        1.0,
        BackendKind::GpuWithCpuFallback,
        &NeverAbort,
    )
    .unwrap();
    assert!(max_channel_delta(&out_cpu, &out_hybrid) <= 1e-3);

    // Aborted flag is honored immediately before touching GPU or CPU.
    let aborted = AtomicAbort::new(true);
    let err = gaussian_approx_blur_gpu_or_cpu(
        &src,
        &mut out_hybrid,
        3,
        BackendKind::GpuWithCpuFallback,
        &aborted,
        &mut pool,
    );
    assert_eq!(err, Err(CoreError::Aborted));
}

#[test]
fn concurrent_gpu_dispatches_do_not_race_on_uniform_buffer() {
    let Some(gpu) = GpuContext::global() else {
        return;
    };
    let mut pool = BufferPool::new();
    let src_small = build_synthetic_hdr_alpha_frame(&mut pool, 32, 24);
    let src_large = build_synthetic_hdr_alpha_frame(&mut pool, 64, 48);

    let mut ref_bilat = pool.acquire(1, 1).unwrap();
    bilateral_smooth_cpu_reference(&src_small, &mut ref_bilat, 2, 2.0, 0.2, 1.0, &NeverAbort)
        .unwrap();
    let mut ref_blur = pool.acquire(1, 1).unwrap();
    let mut scratch = pool.acquire(1, 1).unwrap();
    gaussian_approx_blur(&src_large, &mut ref_blur, &mut scratch, 4, &NeverAbort).unwrap();

    std::thread::scope(|s| {
        let t1 = s.spawn(|| {
            let mut p = BufferPool::new();
            let mut out = p.acquire(1, 1).unwrap();
            for _ in 0..4 {
                gpu.bilateral_smooth(&src_small, &mut out, 2, 2.0, 0.2, 1.0)
                    .unwrap();
                assert!(max_channel_delta(&ref_bilat, &out) <= 1e-3);
            }
        });
        let t2 = s.spawn(|| {
            let mut p = BufferPool::new();
            let mut out = p.acquire(1, 1).unwrap();
            for _ in 0..4 {
                gpu.gaussian_approx_blur(&src_large, &mut out, 4).unwrap();
                assert!(max_channel_delta(&ref_blur, &out) <= 1e-3);
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();
    });
}
