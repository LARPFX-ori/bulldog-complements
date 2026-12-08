//! Benchmarks CPU (`rayon`) vs GPU (`wgpu`/WGSL) throughput at 1080p and 4K UHD.
//!
//! Run with: `cargo run --release -p bulldog_gpu --example bench_4k`

use std::time::Instant;

use bulldog_core::dsp::gaussian_approx_blur;
use bulldog_core::{BufferPool, NeverAbort, Rgba32F};
use bulldog_gpu::{GpuContext, bilateral_smooth_cpu_reference};

fn run_bench(label: &str, width: u32, height: u32, iterations: u32) {
    let mut pool = BufferPool::new();
    let Ok(mut src) = pool.acquire(width, height) else {
        eprintln!("failed to allocate {width}x{height} frame");
        return;
    };
    for (i, px) in src.pixels_mut().iter_mut().enumerate() {
        let v = ((i % 257) as f32) / 256.0;
        *px = Rgba32F::new(v, 0.5 * v, 1.0 - v, 1.0);
    }

    let Ok(mut cpu_dst) = pool.acquire(width, height) else {
        return;
    };
    let Ok(mut scratch) = pool.acquire(width, height) else {
        return;
    };

    // Warmup + measure CPU separable blur (radius 12px)
    let _ = gaussian_approx_blur(&src, &mut cpu_dst, &mut scratch, 12, &NeverAbort);
    let t0 = Instant::now();
    for _ in 0..iterations {
        let _ = gaussian_approx_blur(&src, &mut cpu_dst, &mut scratch, 12, &NeverAbort);
    }
    let cpu_blur_ms = t0.elapsed().as_secs_f64() * 1000.0 / f64::from(iterations);

    // Warmup + measure CPU 2D bilateral (radius 4px)
    let _ = bilateral_smooth_cpu_reference(&src, &mut cpu_dst, 4, 2.5, 0.15, 1.0, &NeverAbort);
    let t1 = Instant::now();
    for _ in 0..iterations {
        let _ = bilateral_smooth_cpu_reference(&src, &mut cpu_dst, 4, 2.5, 0.15, 1.0, &NeverAbort);
    }
    let cpu_bilat_ms = t1.elapsed().as_secs_f64() * 1000.0 / f64::from(iterations);

    println!("\n=== {label} ({width}x{height}, {iterations} iters) ===");
    println!("  CPU separable blur (r=12): {cpu_blur_ms:.2} ms/frame");
    println!("  CPU bilateral 2D   (r=4) : {cpu_bilat_ms:.2} ms/frame");

    if let Some(gpu) = GpuContext::global() {
        let Ok(mut gpu_dst) = pool.acquire(width, height) else {
            return;
        };
        let _ = gpu.gaussian_approx_blur(&src, &mut gpu_dst, 12);
        let tg0 = Instant::now();
        for _ in 0..iterations {
            let _ = gpu.gaussian_approx_blur(&src, &mut gpu_dst, 12);
        }
        let gpu_blur_ms = tg0.elapsed().as_secs_f64() * 1000.0 / f64::from(iterations);

        let _ = gpu.bilateral_smooth(&src, &mut gpu_dst, 4, 2.5, 0.15, 1.0);
        let tg1 = Instant::now();
        for _ in 0..iterations {
            let _ = gpu.bilateral_smooth(&src, &mut gpu_dst, 4, 2.5, 0.15, 1.0);
        }
        let gpu_bilat_ms = tg1.elapsed().as_secs_f64() * 1000.0 / f64::from(iterations);

        println!(
            "  GPU separable blur (r=12): {gpu_blur_ms:.2} ms/frame (adapter: {})",
            gpu.adapter_summary().name
        );
        println!(
            "  GPU bilateral 2D   (r=4) : {gpu_bilat_ms:.2} ms/frame ({:.2}x vs CPU)",
            cpu_bilat_ms / gpu_bilat_ms.max(0.001)
        );
    } else {
        println!("  GPU: no wgpu adapter available (CPU fallback active)");
    }
}

fn main() {
    run_bench("Full HD 1080p", 1920, 1080, 3);
    run_bench("4K UHD 2160p", 3840, 2160, 2);
}
