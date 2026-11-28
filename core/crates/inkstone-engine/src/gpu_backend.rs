//! GPU backend abstraction bridging `inkstone-engine` to `inkstone-gpu` (Direct3D 12)
//! and to an in-memory software reference backend for headless unit tests.

use std::ffi::c_void;

use crate::error::InkResult;
use crate::types::{CanvasColorSpace, Dab, PaintGpu, RectF, RegionGpu, TileKey, Viewport, WarpGpu};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GpuFormat {
    Rgba8Unorm,
    R16Float,
    Rgba16Float,
    R8Unorm,
    Rgba32Float,
}

impl GpuFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba8Unorm => 4,
            Self::R16Float => 2,
            Self::Rgba16Float => 8,
            Self::R8Unorm => 1,
            Self::Rgba32Float => 16,
        }
    }
}

/// Complete scene description passed to the D3D12 SwapChain / offscreen renderer.
pub struct PresentFrameDesc<'a, Tex> {
    pub doc_bounds: RectF,
    pub color_space: CanvasColorSpace,
    pub viewport: Viewport,
    pub ground: &'a Tex,
    pub tiles: Vec<(RectF, [f32; 4], &'a Tex)>,
    pub selection: Option<SelectionOverlayDesc<'a, Tex>>,
}

pub struct SelectionOverlayDesc<'a, Tex> {
    pub texture: &'a Tex,
    pub bounds: RectF,
    pub mapping: [i32; 4],
    pub doc_size: [i32; 2],
    pub ants_phase: f32,
}

/// Abstract GPU device/queue/command-batch interface matching all 21 compute kernels
/// and 3 render shaders in `Engine.metal` / `inkstone-gpu`.
pub trait GpuBackend: Send + Sync + 'static {
    type Texture: Clone + Send + Sync + 'static;
    type Batch;

    // Immutable sentinel textures
    fn empty_tile(&self) -> Self::Texture;
    fn empty_smudge_tile(&self) -> Self::Texture;
    fn black_tile(&self) -> Self::Texture;
    fn paper_tile(&self) -> Self::Texture;
    fn full_mask_tex(&self) -> Self::Texture;

    // Allocation & identity
    fn alloc_texture(
        &self,
        width: u32,
        height: u32,
        format: GpuFormat,
        render_target: bool,
    ) -> InkResult<Self::Texture>;

    fn alloc_tile(&self) -> InkResult<Self::Texture> {
        self.alloc_texture(256, 256, GpuFormat::Rgba8Unorm, false)
    }

    fn texture_id(&self, tex: &Self::Texture) -> u64;
    fn texture_dims(&self, tex: &Self::Texture) -> (u32, u32);
    fn texture_allocated_bytes(&self, tex: &Self::Texture) -> usize;
    fn opacity_backdrop_budget_bytes(&self) -> usize {
        64 * 1024 * 1024
    }
    fn gpu_info_json(&self) -> String;
    fn trim_pools(&self) {}

    // Command batching
    fn begin_batch(&self) -> InkResult<Self::Batch>;
    fn submit_batch(&self, batch: Self::Batch) -> InkResult<()>;
    fn submit_and_wait(&self, batch: Self::Batch) -> InkResult<()>;
    fn sync(&self) -> InkResult<()>;

    // Host <-> GPU texture transfers
    fn upload_rgba8(
        &self,
        tex: &Self::Texture,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        data: &[u8],
        row_bytes: usize,
    ) -> InkResult<()>;

    fn upload_r8(
        &self,
        tex: &Self::Texture,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        data: &[u8],
        row_bytes: usize,
    ) -> InkResult<()>;

    fn upload_rgba32f(
        &self,
        tex: &Self::Texture,
        w: u32,
        h: u32,
        data: &[[f32; 4]],
    ) -> InkResult<()>;

    fn readback_rgba8(
        &self,
        tex: &Self::Texture,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        out: &mut [u8],
        out_row_bytes: usize,
    ) -> InkResult<()>;

    fn readback_tile_rgba8(&self, tex: &Self::Texture) -> InkResult<Vec<u8>> {
        let mut buf = vec![0u8; 256 * 256 * 4];
        self.readback_rgba8(tex, 0, 0, 256, 256, &mut buf, 256 * 4)?;
        Ok(buf)
    }

    /// Reads back several whole RGBA8 tiles. The default implementation reads
    /// them one by one; backends that can share a single submission should
    /// override it, since a per-tile path costs one queue wait per tile.
    fn readback_tiles_rgba8(&self, tiles: &[Self::Texture]) -> InkResult<Vec<Vec<u8>>> {
        tiles.iter().map(|tex| self.readback_tile_rgba8(tex)).collect()
    }

    fn readback_pixel_rgba8(&self, tex: &Self::Texture, x: u32, y: u32) -> InkResult<[u8; 4]> {
        let mut px = [0u8; 4];
        self.readback_rgba8(tex, x, y, 1, 1, &mut px, 4)?;
        Ok(px)
    }

    // Blit & fill
    fn copy_texture(
        &self,
        batch: &mut Self::Batch,
        src: &Self::Texture,
        dst: &Self::Texture,
        src_xy: (u32, u32),
        dst_xy: (u32, u32),
        size: (u32, u32),
    );

    fn copy_full_tile(&self, batch: &mut Self::Batch, src: &Self::Texture, dst: &Self::Texture) {
        self.copy_texture(batch, src, dst, (0, 0), (0, 0), (256, 256));
    }

    fn fill_tex(&self, batch: &mut Self::Batch, dst: &Self::Texture, color: [f32; 4]);

    // Compute kernels (all 21 kernels from Engine.metal)
    #[allow(clippy::too_many_arguments)]
    fn dispatch_paint(
        &self,
        batch: &mut Self::Batch,
        dst: &Self::Texture,
        original: &Self::Texture,
        coverage: &Self::Texture,
        selection: &Self::Texture,
        mask_mapping: [i32; 4],
        region: &RegionGpu,
        params: &PaintGpu,
        dabs: &[Dab],
    );

    fn dispatch_paint_willow(
        &self,
        batch: &mut Self::Batch,
        dst: &Self::Texture,
        original: &Self::Texture,
        mask: &Self::Texture,
        ink: [f32; 4],
        flags: u32,
    );

    fn dispatch_load_smudge_tile(
        &self,
        batch: &mut Self::Batch,
        original: &Self::Texture,
        working: &Self::Texture,
    );

    fn dispatch_reduce_smudge_color(
        &self,
        batch: &mut Self::Batch,
        source: &Self::Texture,
        reduced: &Self::Texture,
        area: [u32; 4],
        w: u32,
        h: u32,
    );

    #[allow(clippy::too_many_arguments)]
    fn dispatch_filter_smudge_color(
        &self,
        batch: &mut Self::Batch,
        source: &Self::Texture,
        filtered: &Self::Texture,
        area: [u32; 4],
        weights: &[[f32; 2]],
        w: u32,
        h: u32,
    );

    #[allow(clippy::too_many_arguments)]
    fn dispatch_smudge(
        &self,
        batch: &mut Self::Batch,
        dst: &Self::Texture,
        snapshot: &Self::Texture,
        selection: &Self::Texture,
        filtered: &Self::Texture,
        mask_mapping: [i32; 4],
        region: &RegionGpu,
        params: &PaintGpu,
        dab: &Dab,
    );

    #[allow(clippy::too_many_arguments)]
    fn dispatch_resolve_smudge_tile(
        &self,
        batch: &mut Self::Batch,
        working: &Self::Texture,
        original: &Self::Texture,
        dst: &Self::Texture,
        selection: &Self::Texture,
        mask_mapping: [i32; 4],
        region: &RegionGpu,
        params: [u32; 4],
    );

    fn dispatch_apply_layer_mask(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        color: &Self::Texture,
        mask: &Self::Texture,
    );

    fn dispatch_invert_layer_mask(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        mask: &Self::Texture,
    );

    #[allow(clippy::too_many_arguments)]
    fn dispatch_paste_layer_mask(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        old: &Self::Texture,
        paste: &Self::Texture,
        selection: &Self::Texture,
        origin: [i32; 2],
        mask_mapping: [i32; 4],
    );

    fn dispatch_composite(
        &self,
        batch: &mut Self::Batch,
        dst: &Self::Texture,
        src: &Self::Texture,
        params: [f32; 4],
    );

    fn dispatch_bake_merge_backdrop(
        &self,
        batch: &mut Self::Batch,
        layer: &Self::Texture,
        backdrop: &Self::Texture,
        appearance: &Self::Texture,
    );

    fn dispatch_thumbnail_ground(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        ground: &Self::Texture,
        w: u32,
        h: u32,
    );

    #[allow(clippy::too_many_arguments)]
    fn dispatch_thumbnail_tile(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        tile: &Self::Texture,
        ground: &Self::Texture,
        region: [u32; 4],
        scale: [f32; 2],
        w: u32,
        h: u32,
    );

    fn dispatch_thumbnail_resolve(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        sums: &Self::Texture,
        w: u32,
        h: u32,
    );

    /// Runs `boundsK` across all provided tiles and returns `(alpha_bounds, rgb_bounds)`
    /// as `[min_x, min_y, max_x, max_y]` per entry (empty when `max <= min`).
    fn compute_bounds(
        &self,
        entries: &[(TileKey, Self::Texture)],
        doc_w: i32,
        doc_h: i32,
        selection: &Self::Texture,
        mask_mapping: [i32; 4],
        mask_background: f32,
    ) -> InkResult<Vec<([u32; 4], [u32; 4])>>;

    fn dispatch_lift(
        &self,
        batch: &mut Self::Batch,
        dst: &Self::Texture,
        src: &Self::Texture,
        selection: &Self::Texture,
        mask_mapping: [i32; 4],
        region: &RegionGpu,
    );

    #[allow(clippy::too_many_arguments)]
    fn dispatch_warp(
        &self,
        batch: &mut Self::Batch,
        dst: &Self::Texture,
        src: &Self::Texture,
        floating: &Self::Texture,
        selection: &Self::Texture,
        mask_mapping: [i32; 4],
        origin: [i32; 4],
        warp: &WarpGpu,
    );

    #[allow(clippy::too_many_arguments)]
    fn dispatch_edit_selection(
        &self,
        batch: &mut Self::Batch,
        dst: &Self::Texture,
        src: &Self::Texture,
        mask: &Self::Texture,
        mask_mapping: [i32; 4],
        region: &RegionGpu,
        color: [f32; 4],
        mode: u32,
    );

    #[allow(clippy::too_many_arguments)]
    fn dispatch_apply_gradient(
        &self,
        batch: &mut Self::Batch,
        dst: &Self::Texture,
        src: &Self::Texture,
        mask: &Self::Texture,
        ramp: &Self::Texture,
        mask_mapping: [i32; 4],
        region: &RegionGpu,
        geometry: [f32; 4],
        settings: [f32; 4],
    );

    // Render passes (displayTile & selectionEdge)
    fn render_layer_thumbnail(
        &self,
        batch: Self::Batch,
        base: Option<(RectF, &Self::Texture)>,
        tiles: &[(RectF, [f32; 4], &Self::Texture)],
        size: u32,
    ) -> InkResult<Vec<u8>>;

    // SwapChainPanel presentation (G-Sync / VRR safe)
    /// # Safety
    /// A non-null pointer must be a live SwapChainPanel IUnknown for the duration
    /// of the call. Attach on the panel's owning UI thread.
    unsafe fn attach_swap_chain_panel(
        &self,
        panel_unknown: *mut c_void,
        width_px: u32,
        height_px: u32,
        dpi_scale_x: f32,
        dpi_scale_y: f32,
    ) -> InkResult<()>;

    fn detach_swap_chain_panel(&self) -> InkResult<()>;

    fn resize_swap_chain(
        &self,
        width_px: u32,
        height_px: u32,
        dpi_scale_x: f32,
        dpi_scale_y: f32,
    ) -> InkResult<()>;

    fn swap_chain_size(&self) -> Option<(u32, u32)>;

    /// Poll before preparing any cached tiles. Busy presenters retry on the next UI frame.
    fn frame_ready(&self) -> InkResult<bool> {
        Ok(true)
    }

    fn present_frame(
        &self,
        batch: Self::Batch,
        frame: &PresentFrameDesc<'_, Self::Texture>,
    ) -> InkResult<bool>;

    fn render_offscreen_rgba(
        &self,
        batch: Self::Batch,
        width_px: u32,
        height_px: u32,
        frame: &PresentFrameDesc<'_, Self::Texture>,
    ) -> InkResult<Vec<u8>>;
}
