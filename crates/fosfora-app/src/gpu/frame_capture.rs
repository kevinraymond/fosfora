use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam_channel::{Receiver, Sender};
use wgpu::{
    Buffer, BufferDescriptor, BufferUsages, CommandEncoder, Device, Extent3d, Texture,
    TextureDescriptor, TextureDimension, TextureFormat, TextureUsages, TextureView,
};

/// How many idle buffers a [`FramePool`] keeps. One capture has at most this
/// many frames alive at once: two in the consumer's channel, one in the
/// consumer's hands and one being filled.
const POOL_FRAMES: usize = 4;

/// Recycles the frame-sized buffers a capture hands to a consumer thread.
///
/// A readback has to copy the frame out of the mapped staging buffer, but it
/// does not have to allocate the copy's destination every frame. Each
/// [`FrameBytes`] returns its buffer here when it is dropped, on whichever
/// thread that happens, and the next frame of the same size reuses it.
///
/// The pool is a bounded channel, so neither side holds a lock and neither
/// side waits. A buffer is owned by one side at a time, which is why a
/// consumer can never read one while the next frame is written into it.
pub struct FramePool {
    home: Sender<Vec<u8>>,
    idle: Receiver<Vec<u8>>,
}

impl FramePool {
    pub fn new() -> Self {
        let (home, idle) = crossbeam_channel::bounded(POOL_FRAMES);
        Self { home, idle }
    }

    /// An empty buffer for a frame of `len` bytes: a recycled one if the pool
    /// has one that last held a frame of that size, otherwise a new one.
    ///
    /// A buffer that held another size is freed here, which is how the pool
    /// follows a resolution change.
    fn take(&self, len: usize) -> FrameBytes {
        let mut bytes = loop {
            match self.idle.try_recv() {
                Ok(b) if b.len() == len => break b,
                Ok(_) => {}
                Err(_) => break Vec::with_capacity(len),
            }
        };
        bytes.clear();
        FrameBytes {
            bytes,
            home: Some(self.home.clone()),
        }
    }

    /// Copy the rows of a mapped staging buffer into a buffer from the pool.
    fn frame(&self, mapped: &[u8], padded_row: usize, row: usize) -> FrameBytes {
        let mut frame = self.take(mapped.len() / padded_row * row);
        copy_rows(mapped, padded_row, row, &mut frame.bytes);
        frame
    }
}

/// One frame's bytes. Dropping it returns the buffer to the [`FramePool`] it
/// came from. If the pool is full or gone, the buffer is freed.
#[derive(Debug)]
pub struct FrameBytes {
    bytes: Vec<u8>,
    home: Option<Sender<Vec<u8>>>,
}

impl Deref for FrameBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

/// Bytes that belong to no pool.
impl From<Vec<u8>> for FrameBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self { bytes, home: None }
    }
}

impl Drop for FrameBytes {
    fn drop(&mut self) {
        if let Some(home) = self.home.take() {
            let _ = home.try_send(std::mem::take(&mut self.bytes));
        }
    }
}

/// Replace `out` with the rows of `mapped`, without the padding wgpu adds to
/// each row of a staging buffer.
fn copy_rows(mapped: &[u8], padded_row: usize, row: usize, out: &mut Vec<u8>) {
    out.clear();
    if padded_row == row {
        out.extend_from_slice(mapped);
    } else {
        for padded in mapped.chunks_exact(padded_row) {
            out.extend_from_slice(&padded[..row]);
        }
    }
}

/// GPU capture target with double-buffered staging for CPU readback.
/// Shared by NDI output and video recording.
pub struct FrameCapture {
    pub texture: Texture,
    pub view: TextureView,
    pub width: u32,
    pub height: u32,
    #[allow(dead_code)]
    pub format: TextureFormat,
    staging: [Buffer; 2],
    /// Bytes per row, padded to wgpu's COPY_BYTES_PER_ROW_ALIGNMENT (256).
    padded_bytes_per_row: u32,
    /// Actual bytes per row (width * 4).
    unpadded_bytes_per_row: u32,
    current: usize,
    /// Whether a map has been requested on staging[1 - current] (the "previous" buffer).
    map_pending: bool,
    /// Set to true by the map_async callback when the map completes.
    map_ready: Arc<AtomicBool>,
}

impl FrameCapture {
    pub fn new(
        device: &Device,
        width: u32,
        height: u32,
        format: TextureFormat,
        label: &str,
    ) -> Self {
        let texture = device.create_texture(&TextureDescriptor {
            label: Some(label),
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let unpadded_bytes_per_row = width * 4;
        let padded_bytes_per_row =
            align_to(unpadded_bytes_per_row, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer_size = (padded_bytes_per_row * height) as u64;

        let staging = [
            device.create_buffer(&BufferDescriptor {
                label: Some(&format!("{label}-staging-0")),
                size: buffer_size,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
            device.create_buffer(&BufferDescriptor {
                label: Some(&format!("{label}-staging-1")),
                size: buffer_size,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
        ];

        Self {
            texture,
            view,
            width,
            height,
            format,
            staging,
            padded_bytes_per_row,
            unpadded_bytes_per_row,
            current: 0,
            map_pending: false,
            map_ready: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Copy the capture texture to the current staging buffer.
    pub fn copy_to_staging(&self, encoder: &mut CommandEncoder) {
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.staging[self.current],
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_bytes_per_row),
                    rows_per_image: Some(self.height),
                },
            },
            Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Whether a map is still outstanding (caller should skip capture if true).
    pub fn is_map_pending(&self) -> bool {
        self.map_pending
    }

    /// Request async map on the current staging buffer, then flip to the other buffer.
    pub fn request_map(&mut self) {
        if self.map_pending {
            return; // Previous map still outstanding, skip.
        }
        let ready = Arc::new(AtomicBool::new(false));
        let ready_clone = ready.clone();
        let buf = &self.staging[self.current];
        buf.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            if result.is_ok() {
                ready_clone.store(true, Ordering::Release);
            }
        });
        self.map_ready = ready;
        self.map_pending = true;
        self.current = 1 - self.current;
    }

    /// Non-blocking: try to read the previously-mapped staging buffer.
    /// Returns frame data (tightly packed BGRA rows) if ready, None otherwise.
    pub fn take_mapped_data(&mut self, device: &Device) -> Option<Vec<u8>> {
        self.with_mapped(device, |mapped, padded_row, row| {
            let mut out = Vec::with_capacity(mapped.len() / padded_row * row);
            copy_rows(mapped, padded_row, row, &mut out);
            out
        })
    }

    /// Like [`Self::take_mapped_data`], into a buffer recycled through `pool`.
    /// For a capture that runs every frame.
    pub fn take_mapped_frame(&mut self, device: &Device, pool: &FramePool) -> Option<FrameBytes> {
        self.with_mapped(device, |mapped, padded_row, row| {
            pool.frame(mapped, padded_row, row)
        })
    }

    /// Run `read` on the previously-mapped staging buffer if its map has
    /// completed, then unmap it. `read` gets the mapped bytes, the padded row
    /// size and the real row size.
    fn with_mapped<R>(
        &mut self,
        device: &Device,
        read: impl FnOnce(&[u8], usize, usize) -> R,
    ) -> Option<R> {
        if !self.map_pending {
            return None;
        }

        // Poll to drive the map callback. Non-blocking.
        let _ = device.poll(wgpu::PollType::Poll);

        // Check if the map_async callback has fired.
        if !self.map_ready.load(Ordering::Acquire) {
            return None; // Not ready yet, will retry next frame.
        }

        // The "previous" buffer is the one we mapped (1 - current after flip).
        let prev = 1 - self.current;
        let buf = &self.staging[prev];

        let slice = buf.slice(..);
        let mapped = slice.get_mapped_range();

        let data = read(
            &mapped,
            self.padded_bytes_per_row as usize,
            self.unpadded_bytes_per_row as usize,
        );

        drop(mapped);
        buf.unmap();
        self.map_pending = false;

        Some(data)
    }

    /// Resize capture resources. Recreates texture and staging buffers.
    #[allow(dead_code)]
    pub fn resize(&mut self, device: &Device, width: u32, height: u32, label: &str) {
        if width == self.width && height == self.height {
            return;
        }
        // Unmap any pending buffer before recreating.
        if self.map_pending {
            let prev = 1 - self.current;
            self.staging[prev].unmap();
            self.map_pending = false;
        }
        *self = Self::new(device, width, height, self.format, label);
    }
}

/// Align `value` up to the next multiple of `alignment`.
fn align_to(value: u32, alignment: u32) -> u32 {
    (value + alignment - 1) & !(alignment - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_alloc::count_allocs;

    /// A staging buffer as wgpu maps it: `rows` rows of `row` bytes, each
    /// padded to `padded_row`. Every real byte is `fill` and every padding
    /// byte is 0xEE, so a copy that keeps padding or stale bytes shows up.
    fn staging(rows: usize, row: usize, padded_row: usize, fill: u8) -> Vec<u8> {
        let mut mapped = vec![0xEE; rows * padded_row];
        for r in mapped.chunks_exact_mut(padded_row) {
            r[..row].fill(fill);
        }
        mapped
    }

    /// Run `frames` capture frames against a consumer with a two-frame
    /// channel, as both pipelines have. The consumer takes one frame every
    /// `consume_every` frames, or never. Returns the allocations made.
    fn run(
        pool: &FramePool,
        to_consumer: &(Sender<FrameBytes>, Receiver<FrameBytes>),
        frames: usize,
        consume_every: Option<usize>,
        (rows, row, padded_row): (usize, usize, usize),
    ) -> u64 {
        let mut mapped = staging(rows, row, padded_row, 0);
        let (allocs, ()) = count_allocs(|| {
            for i in 0..frames {
                let fill = i as u8;
                for r in mapped.chunks_exact_mut(padded_row) {
                    r[..row].fill(fill);
                }
                let frame = pool.frame(&mapped, padded_row, row);
                assert_eq!(frame.len(), rows * row);
                assert!(
                    frame.iter().all(|b| *b == fill),
                    "frame {i} holds its own bytes"
                );
                // A full channel drops the frame here, as the pipelines do.
                let _ = to_consumer.0.try_send(frame);
                if consume_every.is_some_and(|n| i % n == 0) {
                    drop(to_consumer.1.try_recv());
                }
            }
        });
        allocs
    }

    const SMALL: (usize, usize, usize) = (40, 400, 512);
    const LARGE: (usize, usize, usize) = (90, 1280, 1280);

    // The regression this guards: the readback allocated a frame-sized Vec on
    // every frame (board #5474).
    #[test]
    fn steady_capture_frames_allocate_nothing() {
        // A consumer that keeps up, one that takes every third frame, and one
        // that has stalled.
        for consume_every in [Some(1), Some(3), None] {
            let pool = FramePool::new();
            let to_consumer = crossbeam_channel::bounded(2);
            let warm_up = run(&pool, &to_consumer, 8, consume_every, SMALL);
            assert!(
                warm_up <= POOL_FRAMES as u64,
                "warm-up allocated {warm_up} buffers, consumer {consume_every:?}"
            );
            let steady = run(&pool, &to_consumer, 300, consume_every, SMALL);
            assert_eq!(
                steady, 0,
                "steady frames allocated, consumer {consume_every:?}"
            );
        }
    }

    #[test]
    fn a_resolution_change_reallocates_once_then_settles() {
        let pool = FramePool::new();
        let to_consumer = crossbeam_channel::bounded(2);
        run(&pool, &to_consumer, 8, Some(1), SMALL);
        for size in [LARGE, SMALL] {
            let change = run(&pool, &to_consumer, 8, Some(1), size);
            assert!(
                (1..=POOL_FRAMES as u64).contains(&change),
                "a new frame size allocated {change} buffers"
            );
            assert_eq!(run(&pool, &to_consumer, 300, Some(1), size), 0);
        }
    }

    #[test]
    fn the_pool_keeps_a_bounded_number_of_buffers() {
        let pool = FramePool::new();
        let mapped = staging(SMALL.0, SMALL.1, SMALL.2, 7);
        let hold = |n: usize| -> Vec<FrameBytes> {
            (0..n)
                .map(|_| pool.frame(&mapped, SMALL.2, SMALL.1))
                .collect()
        };
        drop(hold(POOL_FRAMES + 6));
        // Ten buffers came back and the pool kept four of them.
        let (allocs, held) = count_allocs(|| hold(POOL_FRAMES + 6));
        // One allocation is the Vec that holds the frames.
        assert_eq!(allocs, 6 + 1);
        drop(held);
    }

    #[test]
    fn a_frame_outlives_its_pool() {
        let pool = FramePool::new();
        let mapped = staging(SMALL.0, SMALL.1, SMALL.2, 9);
        let frame = pool.frame(&mapped, SMALL.2, SMALL.1);
        drop(pool);
        assert!(frame.iter().all(|b| *b == 9));
    }

    // The device half: the bytes a real readback returns, and that each
    // frame's buffer comes from the pool and goes back to it.
    //
    // cargo test -p fosfora-app --lib frame_capture -- --ignored
    #[test]
    #[ignore = "needs a wgpu adapter"]
    fn readback_takes_its_buffer_from_the_pool() {
        let _guard = crate::gpu::test_gpu::gpu_guard();
        let (device, queue) = crate::gpu::test_gpu::test_gpu();
        // 100 px wide: 400-byte rows padded to 512, so the padded path runs.
        let (w, h) = (100, 40);
        let mut capture = FrameCapture::new(&device, w, h, TextureFormat::Rgba8Unorm, "pool-probe");
        let pool = FramePool::new();
        for (n, level) in [0.0, 1.0, 0.0, 1.0].into_iter().enumerate() {
            let mut encoder = device.create_command_encoder(&Default::default());
            drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pool-probe-clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &capture.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: level,
                            g: level,
                            b: level,
                            a: level,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            }));
            capture.copy_to_staging(&mut encoder);
            queue.submit(std::iter::once(encoder.finish()));
            capture.request_map();
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                })
                .expect("poll");
            let frame = capture
                .take_mapped_frame(&device, &pool)
                .expect("the map completed");
            assert_eq!(frame.len(), (w * h * 4) as usize);
            let want = if level > 0.5 { 255 } else { 0 };
            assert!(frame.iter().all(|b| *b == want), "level {level}");
            // The frame's buffer left the pool, and goes back when it drops.
            // A freed buffer often comes back at the same address, so the
            // pool's own count is the evidence, not the pointer.
            assert_eq!(pool.idle.len(), 0, "frame {n} holds the pool's buffer");
            drop(frame);
            assert_eq!(pool.idle.len(), 1, "frame {n} returned its buffer");
        }
    }
}
