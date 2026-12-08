//! **Bulldog GPU** — Optional `wgpu` / WGSL compute acceleration with mandatory CPU fallback.
//!
//! Upholds `AGENTS.md` §0 and §3.5:
//! - `#![forbid(unsafe_code)]` and zero panics in production.
//! - Lazy, fallible GPU adapter/device initialization wrapped in `catch_unwind` so missing or
//!   unstable drivers never crash the host NLE.
//! - Reusable pooled `Rgba32Float` storage/readback buffers bounded by `MAX_GPU_BUFFER_BYTES`.
//! - Every GPU kernel pairs with an exact CPU fallback (`*_gpu_or_cpu`) selected automatically
//!   whenever `BackendKind::Cpu` is requested or GPU execution cannot run.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable,
    clippy::indexing_slicing
)]

pub mod shaders;

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, OnceLock, PoisonError, mpsc};

use bulldog_core::dsp::{MAX_BLUR_RADIUS_PX, gaussian_approx_blur};
use bulldog_core::{
    AbortCheck, BackendKind, BufferPool, CoreError, CoreResult, LinearFrame, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// Maximum single frame storage buffer size permitted on GPU (256 MiB — comfortably holds 4K DCI).
pub const MAX_GPU_BUFFER_BYTES: usize = 256 * 1024 * 1024;
const WORKGROUP_DIM: u32 = 16;

/// Recoverable GPU initialization or execution error (triggers automatic CPU fallback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuError {
    /// No compatible Vulkan/DX12/Metal adapter was available on this machine.
    NoAdapter,
    /// Adapter rejected device creation or required compute limits.
    DeviceRequestFailed(String),
    /// Frame buffer dimensions exceed `MAX_GPU_BUFFER_BYTES` or are zero.
    InvalidFrameSize {
        /// Frame width in pixels.
        width: u32,
        /// Frame height in pixels.
        height: u32,
    },
    /// GPU readback mapping failed or was cancelled.
    ReadbackFailed,
    /// Driver panicked inside FFI/backend initialization; caught safely.
    DriverPanic,
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter => write!(f, "no compatible wgpu GPU adapter available"),
            Self::DeviceRequestFailed(msg) => write!(f, "wgpu device creation failed: {msg}"),
            Self::InvalidFrameSize { width, height } => {
                write!(f, "frame dimensions {width}x{height} invalid for GPU pool")
            }
            Self::ReadbackFailed => write!(f, "wgpu staging buffer readback failed"),
            Self::DriverPanic => write!(f, "wgpu driver panicked during initialization"),
        }
    }
}

impl std::error::Error for GpuError {}

/// Diagnostic summary of the initialized GPU adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuAdapterSummary {
    /// Human-readable adapter name reported by the graphics driver.
    pub name: String,
    /// Active graphics API backend (Vulkan, Dx12, Metal, etc.).
    pub backend: String,
    /// Adapter class (DiscreteGpu, IntegratedGpu, Cpu, etc.).
    pub device_type: String,
}

struct PooledBuffers {
    capacity_bytes: u64,
    buf_a: wgpu::Buffer,
    buf_b: wgpu::Buffer,
    buf_c: wgpu::Buffer,
    readback: wgpu::Buffer,
    staging_bytes: Vec<u8>,
}

/// Self-contained `wgpu` compute device, precompiled WGSL pipelines, and reusable buffer arena.
pub struct GpuContext {
    adapter_summary: GpuAdapterSummary,
    device: wgpu::Device,
    queue: wgpu::Queue,
    blur_bgl: wgpu::BindGroupLayout,
    premult_pipeline: wgpu::ComputePipeline,
    unpremult_pipeline: wgpu::ComputePipeline,
    box_blur_pipeline: wgpu::ComputePipeline,
    bilateral_bgl: wgpu::BindGroupLayout,
    bilateral_pipeline: wgpu::ComputePipeline,
    kinetic_bgl: wgpu::BindGroupLayout,
    kinetic_pipeline: wgpu::ComputePipeline,
    glow_bgl: wgpu::BindGroupLayout,
    glow_extract_pipeline: wgpu::ComputePipeline,
    glow_composite_pipeline: wgpu::ComputePipeline,
    uniform_buf: wgpu::Buffer,
    pool: Mutex<Option<PooledBuffers>>,
}

impl fmt::Debug for GpuContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GpuContext")
            .field("adapter", &self.adapter_summary)
            .finish_non_exhaustive()
    }
}

impl GpuContext {
    /// Lazily initializes a shared process-wide `GpuContext` on first use.
    /// Returns `None` cleanly if no GPU adapter is present.
    #[must_use]
    pub fn global() -> Option<&'static Self> {
        static GLOBAL: OnceLock<Option<GpuContext>> = OnceLock::new();
        GLOBAL.get_or_init(|| Self::try_init().ok()).as_ref()
    }

    /// Attempts to initialize `wgpu` on the best available GPU adapter without ever panicking.
    pub fn try_init() -> Result<Self, GpuError> {
        catch_unwind(AssertUnwindSafe(Self::try_init_inner)).map_err(|_| GpuError::DriverPanic)?
    }

    fn try_init_inner() -> Result<Self, GpuError> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .or_else(|_| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: true,
            }))
        })
        .map_err(|_| GpuError::NoAdapter)?;

        let info = adapter.get_info();
        let adapter_summary = GpuAdapterSummary {
            name: info.name,
            backend: format!("{:?}", info.backend),
            device_type: format!("{:?}", info.device_type),
        };

        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(
            adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("bulldog_gpu_device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits {
                    max_storage_buffer_binding_size: limits
                        .max_storage_buffer_binding_size
                        .min(MAX_GPU_BUFFER_BYTES as u32),
                    max_buffer_size: limits.max_buffer_size.min(MAX_GPU_BUFFER_BYTES as u64),
                    ..wgpu::Limits::downlevel_defaults()
                },
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            }),
        )
        .map_err(|e| GpuError::DeviceRequestFailed(e.to_string()))?;

        // Standard 1-uniform + 1-read-storage + 1-rw-storage bind group layout.
        let standard_bgl = |label: &str| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: true },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: false },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                ],
            })
        };

        let blur_bgl = standard_bgl("bulldog_blur_bgl");
        let blur_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bulldog_box_blur_wgsl"),
            source: wgpu::ShaderSource::Wgsl(shaders::BOX_BLUR_WGSL.into()),
        });
        let blur_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bulldog_blur_pl"),
            bind_group_layouts: &[&blur_bgl],
            push_constant_ranges: &[],
        });
        let premult_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("bulldog_premult_pipeline"),
            layout: Some(&blur_pl),
            module: &blur_module,
            entry_point: Some("premultiply_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let unpremult_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("bulldog_unpremult_pipeline"),
            layout: Some(&blur_pl),
            module: &blur_module,
            entry_point: Some("unpremultiply_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let box_blur_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("bulldog_box_blur_pipeline"),
            layout: Some(&blur_pl),
            module: &blur_module,
            entry_point: Some("box_blur_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        let bilateral_bgl = standard_bgl("bulldog_bilateral_bgl");
        let bilateral_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bulldog_bilateral_wgsl"),
            source: wgpu::ShaderSource::Wgsl(shaders::BILATERAL_WGSL.into()),
        });
        let bilateral_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bulldog_bilateral_pl"),
            bind_group_layouts: &[&bilateral_bgl],
            push_constant_ranges: &[],
        });
        let bilateral_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("bulldog_bilateral_pipeline"),
            layout: Some(&bilateral_pl),
            module: &bilateral_module,
            entry_point: Some("bilateral_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        let kinetic_bgl = standard_bgl("bulldog_kinetic_bgl");
        let kinetic_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bulldog_kinetic_wgsl"),
            source: wgpu::ShaderSource::Wgsl(shaders::KINETIC_BLUR_WGSL.into()),
        });
        let kinetic_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bulldog_kinetic_pl"),
            bind_group_layouts: &[&kinetic_bgl],
            push_constant_ranges: &[],
        });
        let kinetic_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("bulldog_kinetic_pipeline"),
            layout: Some(&kinetic_pl),
            module: &kinetic_module,
            entry_point: Some("kinetic_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        // 1-uniform + 2-read-storage + 1-rw-storage layout for optical glow composite.
        let glow_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bulldog_glow_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let glow_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bulldog_glow_wgsl"),
            source: wgpu::ShaderSource::Wgsl(shaders::OPTICAL_GLOW_WGSL.into()),
        });
        let glow_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bulldog_glow_pl"),
            bind_group_layouts: &[&glow_bgl],
            push_constant_ranges: &[],
        });
        let glow_extract_pipeline =
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("bulldog_glow_extract_pipeline"),
                layout: Some(&glow_pl),
                module: &glow_module,
                entry_point: Some("extract_highlights_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });
        let glow_composite_pipeline =
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("bulldog_glow_composite_pipeline"),
                layout: Some(&glow_pl),
                module: &glow_module,
                entry_point: Some("composite_glow_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bulldog_uniform_buf"),
            size: 256,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Ok(Self {
            adapter_summary,
            device,
            queue,
            blur_bgl,
            premult_pipeline,
            unpremult_pipeline,
            box_blur_pipeline,
            bilateral_bgl,
            bilateral_pipeline,
            kinetic_bgl,
            kinetic_pipeline,
            glow_bgl,
            glow_extract_pipeline,
            glow_composite_pipeline,
            uniform_buf,
            pool: Mutex::new(None),
        })
    }

    /// Returns diagnostic information about the active graphics adapter.
    #[must_use]
    pub fn adapter_summary(&self) -> &GpuAdapterSummary {
        &self.adapter_summary
    }

    fn checked_byte_len(width: u32, height: u32) -> Result<usize, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidFrameSize { width, height });
        }
        let byte_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(16))
            .ok_or(GpuError::InvalidFrameSize { width, height })?;
        if byte_len > MAX_GPU_BUFFER_BYTES {
            return Err(GpuError::InvalidFrameSize { width, height });
        }
        Ok(byte_len)
    }

    fn ensure_pool<'a>(
        &self,
        slot: &'a mut Option<PooledBuffers>,
        byte_len: usize,
    ) -> &'a mut PooledBuffers {
        let needed = (byte_len as u64).max(16);
        let needs_realloc = slot.as_ref().is_none_or(|p| p.capacity_bytes < needed);
        if needs_realloc {
            let mk_storage = |label: &str| {
                self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: needed,
                    usage: wgpu::BufferUsages::STORAGE
                        | wgpu::BufferUsages::COPY_DST
                        | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                })
            };
            let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("bulldog_gpu_readback"),
                size: needed,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            *slot = Some(PooledBuffers {
                capacity_bytes: needed,
                buf_a: mk_storage("bulldog_gpu_buf_a"),
                buf_b: mk_storage("bulldog_gpu_buf_b"),
                buf_c: mk_storage("bulldog_gpu_buf_c"),
                readback,
                staging_bytes: vec![0u8; byte_len],
            });
        }
        // Safe: `slot` was just populated above when `None`.
        slot.get_or_insert_with(|| unreachable_fallback_pool(&self.device))
    }

    fn upload_frame(&self, src: &LinearFrame, target: &wgpu::Buffer, staging: &mut Vec<u8>) {
        let byte_len = src.pixels().len().saturating_mul(16);
        staging.resize(byte_len, 0);
        for (px, chunk) in src.pixels().iter().zip(staging.chunks_exact_mut(16)) {
            for (val, dst4) in [px.r, px.g, px.b, px.a]
                .into_iter()
                .zip(chunk.chunks_exact_mut(4))
            {
                dst4.copy_from_slice(&val.to_ne_bytes());
            }
        }
        if let Some(slice) = staging.get(..byte_len) {
            self.queue.write_buffer(target, 0, slice);
        }
    }

    fn readback_frame(
        &self,
        readback: &wgpu::Buffer,
        byte_len: usize,
        dst: &mut LinearFrame,
    ) -> Result<(), GpuError> {
        let slice = readback.slice(..byte_len as u64);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait);
        match rx.recv() {
            Ok(Ok(())) => {}
            _ => {
                readback.unmap();
                return Err(GpuError::ReadbackFailed);
            }
        }
        let mapped = slice.get_mapped_range();
        for (px, chunk) in dst.pixels_mut().iter_mut().zip(mapped.chunks_exact(16)) {
            if let (Some(b0), Some(b1), Some(b2), Some(b3)) = (
                chunk.get(0..4).and_then(|s| s.try_into().ok()),
                chunk.get(4..8).and_then(|s| s.try_into().ok()),
                chunk.get(8..12).and_then(|s| s.try_into().ok()),
                chunk.get(12..16).and_then(|s| s.try_into().ok()),
            ) {
                *px = Rgba32F::new(
                    f32::from_ne_bytes(b0),
                    f32::from_ne_bytes(b1),
                    f32::from_ne_bytes(b2),
                    f32::from_ne_bytes(b3),
                );
            }
        }
        drop(mapped);
        readback.unmap();
        Ok(())
    }

    fn dispatch_workgroups(width: u32, height: u32) -> (u32, u32) {
        (
            width.div_ceil(WORKGROUP_DIM).max(1),
            height.div_ceil(WORKGROUP_DIM).max(1),
        )
    }

    /// Executes the exact 3-pass premultiplied separable box blur (`gaussian_approx_blur`) on GPU.
    pub fn gaussian_approx_blur(
        &self,
        src: &LinearFrame,
        dst: &mut LinearFrame,
        radius_px: u32,
    ) -> Result<(), GpuError> {
        let width = src.width();
        let height = src.height();
        let byte_len = Self::checked_byte_len(width, height)?;
        let r = radius_px.min(MAX_BLUR_RADIUS_PX);
        if r == 0 {
            return dst
                .copy_from(src)
                .map_err(|_| GpuError::InvalidFrameSize { width, height });
        }
        dst.resize_clear(width, height)
            .map_err(|_| GpuError::InvalidFrameSize { width, height })?;

        let mut guard = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
        let arena = self.ensure_pool(&mut guard, byte_len);
        self.upload_frame(src, &arena.buf_a, &mut arena.staging_bytes);

        let (wg_x, wg_y) = Self::dispatch_workgroups(width, height);
        let mk_bg = |in_buf: &wgpu::Buffer, out_buf: &wgpu::Buffer| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bulldog_blur_bg"),
                layout: &self.blur_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniform_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: in_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: out_buf.as_entire_binding(),
                    },
                ],
            })
        };

        let bg_a_to_b = mk_bg(&arena.buf_a, &arena.buf_b);
        let bg_b_to_a = mk_bg(&arena.buf_b, &arena.buf_a);

        // Premultiply: A -> B
        let u_pre = pack_u32_4(width, height, r, 0);
        self.queue.write_buffer(&self.uniform_buf, 0, &u_pre);
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bulldog_blur_premult_enc"),
            });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.premult_pipeline);
            pass.set_bind_group(0, &bg_a_to_b, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        self.queue.submit(Some(enc.finish()));

        // Three separable horizontal + vertical box passes: B -> A -> B
        for _ in 0..3 {
            let u_h = pack_u32_4(width, height, r, 0);
            self.queue.write_buffer(&self.uniform_buf, 0, &u_h);
            let mut enc_h = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("bulldog_blur_h"),
                });
            {
                let mut pass = enc_h.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                pass.set_pipeline(&self.box_blur_pipeline);
                pass.set_bind_group(0, &bg_b_to_a, &[]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            self.queue.submit(Some(enc_h.finish()));

            let u_v = pack_u32_4(width, height, r, 1);
            self.queue.write_buffer(&self.uniform_buf, 0, &u_v);
            let mut enc_v = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("bulldog_blur_v"),
                });
            {
                let mut pass = enc_v.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                pass.set_pipeline(&self.box_blur_pipeline);
                pass.set_bind_group(0, &bg_a_to_b, &[]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            self.queue.submit(Some(enc_v.finish()));
        }

        // Unpremultiply B -> A and copy A -> readback
        let mut enc_fin = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bulldog_blur_unpremult"),
            });
        {
            let mut pass = enc_fin.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.unpremult_pipeline);
            pass.set_bind_group(0, &bg_b_to_a, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        enc_fin.copy_buffer_to_buffer(&arena.buf_a, 0, &arena.readback, 0, byte_len as u64);
        self.queue.submit(Some(enc_fin.finish()));

        self.readback_frame(&arena.readback, byte_len, dst)
    }

    /// Executes the edge-preserving 2D bilateral filter on GPU.
    pub fn bilateral_smooth(
        &self,
        src: &LinearFrame,
        dst: &mut LinearFrame,
        radius_px: u32,
        sigma_spatial: f32,
        sigma_range: f32,
        mix: f32,
    ) -> Result<(), GpuError> {
        let width = src.width();
        let height = src.height();
        let byte_len = Self::checked_byte_len(width, height)?;
        let r = radius_px.min(12);
        if r == 0 || mix <= 1e-6 {
            return dst
                .copy_from(src)
                .map_err(|_| GpuError::InvalidFrameSize { width, height });
        }
        dst.resize_clear(width, height)
            .map_err(|_| GpuError::InvalidFrameSize { width, height })?;

        let inv_2sig_s = 0.5 / (sigma_spatial.max(1e-3) * sigma_spatial.max(1e-3));
        let inv_2sig_r = 0.5 / (sigma_range.max(1e-3) * sigma_range.max(1e-3));

        let mut u_bytes = [0u8; 32];
        write_u32(&mut u_bytes, 0, width);
        write_u32(&mut u_bytes, 4, height);
        write_u32(&mut u_bytes, 8, r);
        write_u32(&mut u_bytes, 12, 0);
        write_f32(&mut u_bytes, 16, inv_2sig_s);
        write_f32(&mut u_bytes, 20, inv_2sig_r);
        write_f32(&mut u_bytes, 24, safe_clamp_f32(mix, 0.0, 1.0));
        write_f32(&mut u_bytes, 28, 0.0);
        let mut guard = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
        let arena = self.ensure_pool(&mut guard, byte_len);
        self.queue.write_buffer(&self.uniform_buf, 0, &u_bytes);
        self.upload_frame(src, &arena.buf_a, &mut arena.staging_bytes);

        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bulldog_bilateral_bg"),
            layout: &self.bilateral_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: arena.buf_a.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: arena.buf_b.as_entire_binding(),
                },
            ],
        });

        let (wg_x, wg_y) = Self::dispatch_workgroups(width, height);
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bulldog_bilateral_enc"),
            });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.bilateral_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        enc.copy_buffer_to_buffer(&arena.buf_b, 0, &arena.readback, 0, byte_len as u64);
        self.queue.submit(Some(enc.finish()));

        self.readback_frame(&arena.readback, byte_len, dst)
    }

    /// Executes the multi-tap directional/zoom/spin kinetic blur kernel on GPU.
    #[allow(clippy::too_many_arguments)]
    pub fn kinetic_blur(
        &self,
        src: &LinearFrame,
        dst: &mut LinearFrame,
        mode: u32,
        amount: f32,
        angle_rad: f32,
        center: [f32; 2],
        samples: u32,
        clamp_edge: bool,
    ) -> Result<(), GpuError> {
        let width = src.width();
        let height = src.height();
        let byte_len = Self::checked_byte_len(width, height)?;
        if amount <= 1e-6 {
            return dst
                .copy_from(src)
                .map_err(|_| GpuError::InvalidFrameSize { width, height });
        }
        dst.resize_clear(width, height)
            .map_err(|_| GpuError::InvalidFrameSize { width, height })?;

        let w_f = width as f32;
        let h_f = height as f32;
        let min_dim = w_f.min(h_f);
        let aspect = safe_div_f32(w_f, h_f, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);
        let (sin_a, cos_a) = angle_rad.sin_cos();
        let lin_dx = cos_a * amount * safe_div_f32(min_dim, w_f, 1.0);
        let lin_dy = sin_a * amount * safe_div_f32(min_dim, h_f, 1.0);

        let mut u_bytes = [0u8; 48];
        write_u32(&mut u_bytes, 0, width);
        write_u32(&mut u_bytes, 4, height);
        write_u32(&mut u_bytes, 8, mode.min(2));
        write_u32(&mut u_bytes, 12, samples.clamp(3, 64));
        write_f32(&mut u_bytes, 16, amount);
        write_f32(&mut u_bytes, 20, lin_dx);
        write_f32(&mut u_bytes, 24, lin_dy);
        write_f32(&mut u_bytes, 28, center[0]);
        write_f32(&mut u_bytes, 32, center[1]);
        write_f32(&mut u_bytes, 36, aspect);
        write_f32(&mut u_bytes, 40, inv_aspect);
        write_u32(&mut u_bytes, 44, u32::from(clamp_edge));
        let mut guard = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
        let arena = self.ensure_pool(&mut guard, byte_len);
        self.queue.write_buffer(&self.uniform_buf, 0, &u_bytes);
        self.upload_frame(src, &arena.buf_a, &mut arena.staging_bytes);

        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bulldog_kinetic_bg"),
            layout: &self.kinetic_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: arena.buf_a.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: arena.buf_b.as_entire_binding(),
                },
            ],
        });

        let (wg_x, wg_y) = Self::dispatch_workgroups(width, height);
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bulldog_kinetic_enc"),
            });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.kinetic_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        enc.copy_buffer_to_buffer(&arena.buf_b, 0, &arena.readback, 0, byte_len as u64);
        self.queue.submit(Some(enc.finish()));

        self.readback_frame(&arena.readback, byte_len, dst)
    }

    /// Executes highlight extraction + 3-pass separable blur + additive HDR glow composite on GPU.
    pub fn optical_glow(
        &self,
        src: &LinearFrame,
        dst: &mut LinearFrame,
        threshold: f32,
        intensity: f32,
        radius_px: u32,
        tint: [f32; 3],
    ) -> Result<(), GpuError> {
        let width = src.width();
        let height = src.height();
        let byte_len = Self::checked_byte_len(width, height)?;
        let r = radius_px.min(MAX_BLUR_RADIUS_PX);
        if intensity <= 1e-6 {
            return dst
                .copy_from(src)
                .map_err(|_| GpuError::InvalidFrameSize { width, height });
        }
        dst.resize_clear(width, height)
            .map_err(|_| GpuError::InvalidFrameSize { width, height })?;

        let mut guard = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
        let arena = self.ensure_pool(&mut guard, byte_len);
        // Keep original source intact in `buf_c`, extract highlights into `buf_b`.
        self.upload_frame(src, &arena.buf_c, &mut arena.staging_bytes);

        let (wg_x, wg_y) = Self::dispatch_workgroups(width, height);
        let glow_u = pack_glow_uniform(width, height, threshold, intensity, tint);
        self.queue.write_buffer(&self.uniform_buf, 0, &glow_u);

        let bg_extract = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bulldog_glow_extract_bg"),
            layout: &self.glow_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: arena.buf_c.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: arena.buf_a.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: arena.buf_b.as_entire_binding(),
                },
            ],
        });

        let mut enc_ext = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bulldog_glow_extract_enc"),
            });
        {
            let mut pass = enc_ext.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.glow_extract_pipeline);
            pass.set_bind_group(0, &bg_extract, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        self.queue.submit(Some(enc_ext.finish()));

        // Blur extracted highlights in `buf_b` <-> `buf_a` (3 separable box passes).
        if r > 0 {
            let mk_blur_bg = |in_buf: &wgpu::Buffer, out_buf: &wgpu::Buffer| {
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("bulldog_glow_blur_bg"),
                    layout: &self.blur_bgl,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: self.uniform_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: in_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: out_buf.as_entire_binding(),
                        },
                    ],
                })
            };
            let bg_b_to_a = mk_blur_bg(&arena.buf_b, &arena.buf_a);
            let bg_a_to_b = mk_blur_bg(&arena.buf_a, &arena.buf_b);
            for _ in 0..3 {
                let u_h = pack_u32_4(width, height, r, 0);
                self.queue.write_buffer(&self.uniform_buf, 0, &u_h);
                let mut enc_h = self
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                {
                    let mut pass =
                        enc_h.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                    pass.set_pipeline(&self.box_blur_pipeline);
                    pass.set_bind_group(0, &bg_b_to_a, &[]);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                }
                self.queue.submit(Some(enc_h.finish()));

                let u_v = pack_u32_4(width, height, r, 1);
                self.queue.write_buffer(&self.uniform_buf, 0, &u_v);
                let mut enc_v = self
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                {
                    let mut pass =
                        enc_v.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                    pass.set_pipeline(&self.box_blur_pipeline);
                    pass.set_bind_group(0, &bg_a_to_b, &[]);
                    pass.dispatch_workgroups(wg_x, wg_y, 1);
                }
                self.queue.submit(Some(enc_v.finish()));
            }
        }

        // Composite blurred halo (`buf_b`) over original source (`buf_c`) into `buf_a`.
        self.queue.write_buffer(&self.uniform_buf, 0, &glow_u);
        let bg_comp = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bulldog_glow_comp_bg"),
            layout: &self.glow_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: arena.buf_c.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: arena.buf_b.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: arena.buf_a.as_entire_binding(),
                },
            ],
        });
        let mut enc_comp = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bulldog_glow_comp_enc"),
            });
        {
            let mut pass = enc_comp.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.glow_composite_pipeline);
            pass.set_bind_group(0, &bg_comp, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        enc_comp.copy_buffer_to_buffer(&arena.buf_a, 0, &arena.readback, 0, byte_len as u64);
        self.queue.submit(Some(enc_comp.finish()));

        self.readback_frame(&arena.readback, byte_len, dst)
    }
}

/// Hybrid blur dispatcher: executes on `wgpu` when `BackendKind::GpuWithCpuFallback` is
/// requested and a GPU adapter is available, transparently falling back to CPU otherwise (§3.5).
pub fn gaussian_approx_blur_gpu_or_cpu(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    radius_px: u32,
    backend: BackendKind,
    abort: &dyn AbortCheck,
    pool: &mut BufferPool,
) -> CoreResult<()> {
    if abort.is_aborted() {
        return Err(CoreError::Aborted);
    }
    if backend == BackendKind::GpuWithCpuFallback
        && let Some(gpu) = GpuContext::global()
        && gpu.gaussian_approx_blur(src, dst, radius_px).is_ok()
    {
        return Ok(());
    }
    let mut scratch = pool.acquire(src.width(), src.height())?;
    let res = gaussian_approx_blur(src, dst, &mut scratch, radius_px, abort);
    pool.release(scratch);
    res
}

/// Exact CPU reference implementation matching `BILATERAL_WGSL` (used for automatic CPU fallback
/// and GPU×CPU parity testing).
pub fn bilateral_smooth_cpu_reference(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    radius_px: u32,
    sigma_spatial: f32,
    sigma_range: f32,
    mix: f32,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    let width = src.width();
    let height = src.height();
    let r = radius_px.min(12) as i32;
    dst.resize_clear(width, height)?;
    if r == 0 || mix <= 1e-6 {
        return dst.copy_from(src);
    }
    let inv_2sig_s = 0.5 / (sigma_spatial.max(1e-3) * sigma_spatial.max(1e-3));
    let inv_2sig_r = 0.5 / (sigma_range.max(1e-3) * sigma_range.max(1e-3));
    let max_x = width.saturating_sub(1) as i32;
    let max_y = height.saturating_sub(1) as i32;
    let mix = safe_clamp_f32(mix, 0.0, 1.0);

    render_rows_parallel(dst, abort, |y, out_row| {
        let y0 = y as i32;
        for (x, o) in out_row.iter_mut().enumerate() {
            let x0 = x as i32;
            let center = src
                .get_pixel(x as u32, y)
                .map_or(Rgba32F::TRANSPARENT, Rgba32F::sanitized);
            if center.a <= 1e-6 {
                *o = Rgba32F::TRANSPARENT;
                continue;
            }
            let (mut ar, mut ag, mut ab, mut w_sum) = (center.r, center.g, center.b, 1.0_f32);
            for dy in -r..=r {
                let sy = (y0 + dy).clamp(0, max_y) as u32;
                let dy2 = (dy * dy) as f32;
                for dx in -r..=r {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let sx = (x0 + dx).clamp(0, max_x) as u32;
                    let nb = src
                        .get_pixel(sx, sy)
                        .map_or(Rgba32F::TRANSPARENT, Rgba32F::sanitized);
                    if nb.a <= 1e-6 {
                        continue;
                    }
                    let dist2 = (dx * dx) as f32 + dy2;
                    let dr = nb.r - center.r;
                    let dg = nb.g - center.g;
                    let db = nb.b - center.b;
                    let range2 = (dr * dr + dg * dg + db * db) * (1.0 / 3.0);
                    let w = (-dist2 * inv_2sig_s - range2 * inv_2sig_r).exp();
                    ar += nb.r * w;
                    ag += nb.g * w;
                    ab += nb.b * w;
                    w_sum += w;
                }
            }
            let inv_w = 1.0 / w_sum.max(1e-6);
            let fr = ar * inv_w;
            let fg = ag * inv_w;
            let fb = ab * inv_w;
            *o = Rgba32F::new(
                center.r + (fr - center.r) * mix,
                center.g + (fg - center.g) * mix,
                center.b + (fb - center.b) * mix,
                safe_clamp_f32(center.a, 0.0, 1.0),
            );
        }
    })
}

/// Hybrid bilateral dispatcher: uses GPU when requested and available, falling back to CPU (§3.5).
#[allow(clippy::too_many_arguments)]
pub fn bilateral_smooth_gpu_or_cpu(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    radius_px: u32,
    sigma_spatial: f32,
    sigma_range: f32,
    mix: f32,
    backend: BackendKind,
    abort: &dyn AbortCheck,
) -> CoreResult<()> {
    if abort.is_aborted() {
        return Err(CoreError::Aborted);
    }
    if backend == BackendKind::GpuWithCpuFallback
        && let Some(gpu) = GpuContext::global()
        && gpu
            .bilateral_smooth(src, dst, radius_px, sigma_spatial, sigma_range, mix)
            .is_ok()
    {
        return Ok(());
    }
    bilateral_smooth_cpu_reference(src, dst, radius_px, sigma_spatial, sigma_range, mix, abort)
}

/// Exact CPU reference implementation matching `OPTICAL_GLOW_WGSL`.
#[allow(clippy::too_many_arguments)]
pub fn optical_glow_cpu_reference(
    src: &LinearFrame,
    dst: &mut LinearFrame,
    threshold: f32,
    intensity: f32,
    radius_px: u32,
    tint: [f32; 3],
    abort: &dyn AbortCheck,
    pool: &mut BufferPool,
) -> CoreResult<()> {
    let width = src.width();
    let height = src.height();
    dst.resize_clear(width, height)?;
    if intensity <= 1e-6 {
        return dst.copy_from(src);
    }
    let mut highlights = pool.acquire(width, height)?;
    let src_pixels = src.pixels();
    let w_usize = width as usize;
    let ext_res = render_rows_parallel(&mut highlights, abort, |y, row| {
        let start = (y as usize).saturating_mul(w_usize);
        if let Some(s_row) = src_pixels.get(start..start + w_usize) {
            for (s, o) in s_row.iter().zip(row.iter_mut()) {
                let p = s.sanitized();
                let luma = p.luma_rec709().max(0.0);
                let gain = if luma > threshold && luma > 1e-6 {
                    ((luma - threshold) / luma) * p.a
                } else {
                    0.0
                };
                *o = Rgba32F::new(
                    p.r.max(0.0) * gain,
                    p.g.max(0.0) * gain,
                    p.b.max(0.0) * gain,
                    1.0,
                );
            }
        }
    });
    if let Err(err) = ext_res {
        pool.release(highlights);
        return Err(err);
    }

    let mut halo = pool.acquire(width, height)?;
    let mut scratch = pool.acquire(width, height)?;
    let blur_res = gaussian_approx_blur(&highlights, &mut halo, &mut scratch, radius_px, abort);
    pool.release(highlights);
    pool.release(scratch);
    if let Err(err) = blur_res {
        pool.release(halo);
        return Err(err);
    }

    let halo_pixels = halo.pixels();
    let comp_res = render_rows_parallel(dst, abort, |y, out_row| {
        let start = (y as usize).saturating_mul(w_usize);
        let range = start..start + w_usize;
        if let (Some(s_row), Some(h_row)) = (src_pixels.get(range.clone()), halo_pixels.get(range))
        {
            for ((s, h), o) in s_row.iter().zip(h_row.iter()).zip(out_row.iter_mut()) {
                let p = s.sanitized();
                let add_r = h.r.max(0.0) * intensity * tint[0];
                let add_g = h.g.max(0.0) * intensity * tint[1];
                let add_b = h.b.max(0.0) * intensity * tint[2];
                let pre_r = p.r.max(0.0) * p.a + add_r;
                let pre_g = p.g.max(0.0) * p.a + add_g;
                let pre_b = p.b.max(0.0) * p.a + add_b;
                let glow_a = safe_clamp_f32(add_r.max(add_g).max(add_b), 0.0, 1.0);
                let out_a = safe_clamp_f32(p.a + glow_a * (1.0 - p.a), 0.0, 1.0);
                *o = if out_a <= 1e-6 {
                    Rgba32F::TRANSPARENT
                } else {
                    Rgba32F::new(pre_r / out_a, pre_g / out_a, pre_b / out_a, out_a)
                };
            }
        }
    });
    pool.release(halo);
    comp_res
}

fn unreachable_fallback_pool(device: &wgpu::Device) -> PooledBuffers {
    let mk = || {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bulldog_gpu_min"),
            size: 16,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
    };
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("bulldog_gpu_min_readback"),
        size: 16,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    PooledBuffers {
        capacity_bytes: 16,
        buf_a: mk(),
        buf_b: mk(),
        buf_c: mk(),
        readback,
        staging_bytes: vec![0u8; 16],
    }
}

fn pack_u32_4(a: u32, b: u32, c: u32, d: u32) -> [u8; 16] {
    let mut out = [0u8; 16];
    write_u32(&mut out, 0, a);
    write_u32(&mut out, 4, b);
    write_u32(&mut out, 8, c);
    write_u32(&mut out, 12, d);
    out
}

fn pack_glow_uniform(
    width: u32,
    height: u32,
    threshold: f32,
    intensity: f32,
    tint: [f32; 3],
) -> [u8; 32] {
    let mut out = [0u8; 32];
    write_u32(&mut out, 0, width);
    write_u32(&mut out, 4, height);
    write_f32(&mut out, 8, threshold);
    write_f32(&mut out, 12, intensity);
    write_f32(&mut out, 16, tint[0]);
    write_f32(&mut out, 20, tint[1]);
    write_f32(&mut out, 24, tint[2]);
    write_f32(&mut out, 28, 0.0);
    out
}

#[inline]
fn write_u32(buf: &mut [u8], offset: usize, val: u32) {
    if let Some(dst) = buf.get_mut(offset..offset + 4) {
        dst.copy_from_slice(&val.to_ne_bytes());
    }
}

#[inline]
fn write_f32(buf: &mut [u8], offset: usize, val: f32) {
    if let Some(dst) = buf.get_mut(offset..offset + 4) {
        dst.copy_from_slice(&val.to_ne_bytes());
    }
}
