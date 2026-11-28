//! Concrete Direct3D 12 `GpuBackend` implementation backed by `inkstone-gpu`.

use std::ffi::c_void;
use std::sync::Arc;
use parking_lot::Mutex;

use inkstone_gpu::{
    BoundsQueryEntry, DabGpu as GpuDab, GpuBatch, GpuContext, GpuError, GpuOptions, GpuTexture,
    PaintParamsGpu, RegionGpu as GpuRegion, RenderScene, RenderSelection, RenderTile,
    SwapChainPresenter, TextureFormat, ThumbDrawQuad, ViewportParams, WarpParamsGpu,
};

use crate::engine::Engine;
use crate::error::{InkError, InkResult};
use crate::gpu_backend::{GpuBackend, GpuFormat, PresentFrameDesc};
use crate::types::{Dab, PaintGpu, RectF, RegionGpu, TileKey, Viewport, WarpGpu, TILE_SIDE};

impl From<GpuError> for InkError {
    fn from(err: GpuError) -> Self {
        match err {
            GpuError::OutOfMemory(m) => Self::OutOfMemory(m),
            GpuError::InvalidArg(m) => Self::InvalidArg(m),
            other => Self::Gpu(other.to_string()),
        }
    }
}

#[inline]
fn to_gpu_format(fmt: GpuFormat) -> TextureFormat {
    match fmt {
        GpuFormat::Rgba8Unorm => TextureFormat::Rgba8Unorm,
        GpuFormat::R16Float => TextureFormat::R16Float,
        GpuFormat::Rgba16Float => TextureFormat::Rgba16Float,
        GpuFormat::R8Unorm => TextureFormat::R8Unorm,
        GpuFormat::Rgba32Float => TextureFormat::Rgba32Float,
    }
}

#[inline]
fn to_gpu_region(r: &RegionGpu) -> GpuRegion {
    GpuRegion {
        area: r.area,
        origin: r.origin,
    }
}

#[inline]
fn to_gpu_paint(p: &PaintGpu) -> PaintParamsGpu {
    PaintParamsGpu {
        color: p.color,
        controls: p.controls,
        flags: p.flags,
        grain: p.grain,
    }
}

#[inline]
fn to_gpu_dab(d: &Dab) -> GpuDab {
    GpuDab {
        shape: d.shape,
        dynamics: d.dynamics,
        grain_phase: d.grain_phase,
        bristle_travel: d.bristle_travel,
        bristle_direction: d.bristle_direction,
        _pad: d._pad,
    }
}

#[inline]
fn to_gpu_warp(w: &WarpGpu) -> WarpParamsGpu {
    WarpParamsGpu {
        inv_x: w.inv_x,
        inv_y: w.inv_y,
        source: w.source,
        core: w.core,
        sample_origin_and_pass: w.sample_origin_and_pass,
    }
}

#[inline]
fn to_gpu_viewport(v: &Viewport) -> ViewportParams {
    ViewportParams {
        offset_x: v.offset_x,
        offset_y: v.offset_y,
        zoom: v.zoom,
        rotation: v.rotation,
        dpi_scale_x: v.dpi_scale_x,
        dpi_scale_y: v.dpi_scale_y,
        matte_color: v.matte_color,
        ants_phase: v.ants_phase,
        flipped_h: v.flipped_h,
        flipped_v: v.flipped_v,
        dark_mode: v.dark_mode,
    }
}

fn build_render_scene<'a>(frame: &'a PresentFrameDesc<'a, Arc<GpuTexture>>) -> RenderScene<'a> {
    let tiles = frame
        .tiles
        .iter()
        .map(|&(rect, uv, tex)| RenderTile {
            doc_rect: [rect.x, rect.y, rect.width, rect.height],
            uv_rect: uv,
            texture: tex,
        })
        .collect();
    let selection = frame.selection.as_ref().map(|sel| RenderSelection {
        bounds: [sel.bounds.x, sel.bounds.y, sel.bounds.width, sel.bounds.height],
        mapping: sel.mapping,
        canvas_size: sel.doc_size,
        texture: sel.texture,
    });
    RenderScene {
        color_space: match frame.color_space {
            crate::types::CanvasColorSpace::SRgb => inkstone_gpu::SceneColorSpace::Srgb,
            crate::types::CanvasColorSpace::DisplayP3 => inkstone_gpu::SceneColorSpace::DisplayP3,
            crate::types::CanvasColorSpace::AdobeRgb => inkstone_gpu::SceneColorSpace::AdobeRgb,
        },
        doc_width: frame.doc_bounds.width.max(1.0) as u32,
        doc_height: frame.doc_bounds.height.max(1.0) as u32,
        viewport: to_gpu_viewport(&frame.viewport),
        ground: frame.ground,
        tiles,
        selection,
    }
}

/// Direct3D 12 GPU backend wrapping `inkstone_gpu::GpuContext` and an optional
/// WinUI 3 `SwapChainPresenter`.
pub struct D3D12GpuBackend {
    pub ctx: Arc<GpuContext>,
    presenter: Mutex<Option<SwapChainPresenter>>,
}

impl D3D12GpuBackend {
    pub fn new() -> InkResult<Arc<Self>> {
        let ctx = GpuContext::new()?;
        Ok(Arc::new(Self {
            ctx,
            presenter: Mutex::new(None),
        }))
    }

    pub fn with_options(options: GpuOptions) -> InkResult<Arc<Self>> {
        let ctx = GpuContext::new_with_options(options)?;
        Ok(Arc::new(Self {
            ctx,
            presenter: Mutex::new(None),
        }))
    }

    pub fn from_context(ctx: Arc<GpuContext>) -> Arc<Self> {
        Arc::new(Self {
            ctx,
            presenter: Mutex::new(None),
        })
    }

    fn upload_subrect(
        &self,
        tex: &Arc<GpuTexture>,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        data: &[u8],
        row_bytes: usize,
        format: TextureFormat,
    ) -> InkResult<()> {
        if w == 0 || h == 0 {
            return Ok(());
        }
        if x == 0 && y == 0 && w == tex.width && h == tex.height {
            self.ctx.upload_texture(tex, data, row_bytes)?;
            return Ok(());
        }
        // Upload into a tight w×h staging texture and GPU-copy into the destination sub-rect.
        let staging = self.ctx.create_texture(w, h, format, false)?;
        self.ctx.upload_texture(&staging, data, row_bytes)?;
        let mut batch = self.ctx.begin_batch();
        batch.copy_texture_region(&staging, 0, 0, tex, x, y, w, h);
        batch.submit_and_wait()?;
        Ok(())
    }
}

impl GpuBackend for D3D12GpuBackend {
    type Texture = Arc<GpuTexture>;
    type Batch = GpuBatch;

    fn empty_tile(&self) -> Self::Texture {
        self.ctx.empty_tile().clone()
    }

    fn empty_smudge_tile(&self) -> Self::Texture {
        self.ctx.empty_smudge_tile().clone()
    }

    fn black_tile(&self) -> Self::Texture {
        self.ctx.black_tile().clone()
    }

    fn paper_tile(&self) -> Self::Texture {
        self.ctx.paper_tile().clone()
    }

    fn full_mask_tex(&self) -> Self::Texture {
        self.ctx.full_mask().clone()
    }

    fn alloc_texture(
        &self,
        width: u32,
        height: u32,
        format: GpuFormat,
        render_target: bool,
    ) -> InkResult<Self::Texture> {
        Ok(self
            .ctx
            .create_texture(width, height, to_gpu_format(format), render_target)?)
    }

    fn alloc_tile(&self) -> InkResult<Self::Texture> {
        Ok(self.ctx.create_document_tile()?)
    }

    fn texture_id(&self, tex: &Self::Texture) -> u64 {
        tex.id()
    }

    fn texture_dims(&self, tex: &Self::Texture) -> (u32, u32) {
        (tex.width, tex.height)
    }

    fn texture_allocated_bytes(&self, tex: &Self::Texture) -> usize {
        tex.allocated_bytes as usize
    }

    fn opacity_backdrop_budget_bytes(&self) -> usize {
        self.ctx.opacity_backdrop_budget_bytes()
    }

    fn gpu_info_json(&self) -> String {
        self.ctx.info().to_json()
    }

    fn trim_pools(&self) {
        self.ctx.trim_pools();
    }

    fn begin_batch(&self) -> InkResult<Self::Batch> {
        Ok(self.ctx.begin_batch())
    }

    fn submit_batch(&self, batch: Self::Batch) -> InkResult<()> {
        if !batch.is_empty() {
            batch.submit()?;
        }
        Ok(())
    }

    fn submit_and_wait(&self, batch: Self::Batch) -> InkResult<()> {
        if !batch.is_empty() {
            batch.submit_and_wait()?;
        } else {
            self.ctx.sync()?;
        }
        Ok(())
    }

    fn sync(&self) -> InkResult<()> {
        Ok(self.ctx.sync()?)
    }

    fn upload_rgba8(
        &self,
        tex: &Self::Texture,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        data: &[u8],
        row_bytes: usize,
    ) -> InkResult<()> {
        self.upload_subrect(tex, x, y, w, h, data, row_bytes, TextureFormat::Rgba8Unorm)
    }

    fn upload_r8(
        &self,
        tex: &Self::Texture,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        data: &[u8],
        row_bytes: usize,
    ) -> InkResult<()> {
        self.upload_subrect(tex, x, y, w, h, data, row_bytes, TextureFormat::R8Unorm)
    }

    fn upload_rgba32f(
        &self,
        tex: &Self::Texture,
        w: u32,
        _h: u32,
        data: &[[f32; 4]],
    ) -> InkResult<()> {
        let bytes = bytemuck::cast_slice(data);
        self.ctx.upload_texture(tex, bytes, (w as usize) * 16)?;
        Ok(())
    }

    fn readback_rgba8(
        &self,
        tex: &Self::Texture,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        out: &mut [u8],
        out_row_bytes: usize,
    ) -> InkResult<()> {
        Ok(self
            .ctx
            .read_texture_region(tex, x, y, w, h, out, out_row_bytes)?)
    }

    fn readback_tile_rgba8(&self, tex: &Self::Texture) -> InkResult<Vec<u8>> {
        Ok(self.ctx.read_texture_bytes(tex)?)
    }

    fn readback_tiles_rgba8(&self, tiles: &[Self::Texture]) -> InkResult<Vec<Vec<u8>>> {
        Ok(self.ctx.read_tile_bytes_batch(tiles)?)
    }

    fn readback_pixel_rgba8(&self, tex: &Self::Texture, x: u32, y: u32) -> InkResult<[u8; 4]> {
        Ok(self.ctx.read_pixel_rgba8(tex, x, y)?)
    }

    fn copy_texture(
        &self,
        batch: &mut Self::Batch,
        src: &Self::Texture,
        dst: &Self::Texture,
        src_xy: (u32, u32),
        dst_xy: (u32, u32),
        size: (u32, u32),
    ) {
        if src_xy == (0, 0)
            && dst_xy == (0, 0)
            && size == (src.width, src.height)
            && size == (dst.width, dst.height)
        {
            batch.copy_texture(src, dst);
        } else {
            batch.copy_texture_region(src, src_xy.0, src_xy.1, dst, dst_xy.0, dst_xy.1, size.0, size.1);
        }
    }

    fn fill_tex(&self, batch: &mut Self::Batch, dst: &Self::Texture, color: [f32; 4]) {
        batch.fill_texture(dst, color);
    }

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
    ) {
        let gpu_dabs: Vec<GpuDab> = dabs.iter().map(to_gpu_dab).collect();
        batch.paint(
            dst,
            original,
            coverage,
            Some(selection),
            mask_mapping,
            to_gpu_region(region),
            to_gpu_paint(params),
            gpu_dabs,
        );
    }

    fn dispatch_paint_willow(
        &self,
        batch: &mut Self::Batch,
        dst: &Self::Texture,
        original: &Self::Texture,
        mask: &Self::Texture,
        ink: [f32; 4],
        flags: u32,
    ) {
        batch.paint_willow(dst, original, mask, ink, flags);
    }

    fn dispatch_load_smudge_tile(
        &self,
        batch: &mut Self::Batch,
        original: &Self::Texture,
        working: &Self::Texture,
    ) {
        batch.load_smudge_tile(original, working);
    }

    fn dispatch_reduce_smudge_color(
        &self,
        batch: &mut Self::Batch,
        source: &Self::Texture,
        reduced: &Self::Texture,
        area: [u32; 4],
        _w: u32,
        _h: u32,
    ) {
        batch.reduce_smudge_color(source, reduced, area);
    }

    fn dispatch_filter_smudge_color(
        &self,
        batch: &mut Self::Batch,
        source: &Self::Texture,
        filtered: &Self::Texture,
        area: [u32; 4],
        weights: &[[f32; 2]],
        _w: u32,
        _h: u32,
    ) {
        batch.filter_smudge_color(source, filtered, area, weights.to_vec());
    }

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
    ) {
        batch.smudge(
            dst,
            snapshot,
            Some(selection),
            filtered,
            mask_mapping,
            to_gpu_region(region),
            to_gpu_paint(params),
            to_gpu_dab(dab),
        );
    }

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
    ) {
        batch.resolve_smudge_tile(
            working,
            original,
            dst,
            Some(selection),
            mask_mapping,
            to_gpu_region(region),
            params,
        );
    }

    fn dispatch_apply_layer_mask(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        color: &Self::Texture,
        mask: &Self::Texture,
    ) {
        batch.apply_layer_mask(out, color, mask);
    }

    fn dispatch_invert_layer_mask(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        mask: &Self::Texture,
    ) {
        batch.invert_layer_mask(out, mask);
    }

    fn dispatch_paste_layer_mask(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        old: &Self::Texture,
        paste: &Self::Texture,
        selection: &Self::Texture,
        origin: [i32; 2],
        mask_mapping: [i32; 4],
    ) {
        batch.paste_layer_mask(out, old, paste, Some(selection), mask_mapping, origin);
    }

    fn dispatch_composite(
        &self,
        batch: &mut Self::Batch,
        dst: &Self::Texture,
        src: &Self::Texture,
        params: [f32; 4],
    ) {
        batch.composite(dst, src, params[0], params[1] as u32, params[2] > 0.0);
    }

    fn dispatch_bake_merge_backdrop(
        &self,
        batch: &mut Self::Batch,
        layer: &Self::Texture,
        backdrop: &Self::Texture,
        appearance: &Self::Texture,
    ) {
        batch.bake_merge_backdrop(layer, backdrop, appearance);
    }

    fn dispatch_thumbnail_ground(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        ground: &Self::Texture,
        _w: u32,
        _h: u32,
    ) {
        batch.thumbnail_ground(out, ground);
    }

    fn dispatch_thumbnail_tile(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        tile: &Self::Texture,
        ground: &Self::Texture,
        region: [u32; 4],
        scale: [f32; 2],
        _w: u32,
        _h: u32,
    ) {
        batch.thumbnail_tile(out, tile, ground, region, scale);
    }

    fn dispatch_thumbnail_resolve(
        &self,
        batch: &mut Self::Batch,
        out: &Self::Texture,
        sums: &Self::Texture,
        _w: u32,
        _h: u32,
    ) {
        batch.thumbnail_resolve(out, sums);
    }

    fn compute_bounds(
        &self,
        entries: &[(TileKey, Self::Texture)],
        doc_w: i32,
        doc_h: i32,
        selection: &Self::Texture,
        mask_mapping: [i32; 4],
        mask_background: f32,
    ) -> InkResult<Vec<([u32; 4], [u32; 4])>> {
        let queries: Vec<BoundsQueryEntry> = entries
            .iter()
            .map(|(key, tex)| BoundsQueryEntry {
                texture: tex.clone(),
                origin_x: key.x * TILE_SIDE,
                origin_y: key.y * TILE_SIDE,
                doc_width: doc_w,
                doc_height: doc_h,
                background: mask_background,
            })
            .collect();
        Ok(self
            .ctx
            .compute_bounds(&queries, Some(selection), mask_mapping)?)
    }

    fn dispatch_lift(
        &self,
        batch: &mut Self::Batch,
        dst: &Self::Texture,
        src: &Self::Texture,
        selection: &Self::Texture,
        mask_mapping: [i32; 4],
        region: &RegionGpu,
    ) {
        batch.lift(dst, src, Some(selection), mask_mapping, to_gpu_region(region));
    }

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
    ) {
        batch.warp(
            dst,
            src,
            floating,
            Some(selection),
            mask_mapping,
            origin,
            to_gpu_warp(warp),
        );
    }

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
    ) {
        batch.edit_selection(
            dst,
            src,
            Some(mask),
            mask_mapping,
            to_gpu_region(region),
            color,
            mode,
        );
    }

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
    ) {
        batch.apply_gradient(
            dst,
            src,
            Some(mask),
            ramp,
            mask_mapping,
            to_gpu_region(region),
            geometry,
            settings,
        );
    }

    fn render_layer_thumbnail(
        &self,
        batch: Self::Batch,
        base: Option<(RectF, &Self::Texture)>,
        tiles: &[(RectF, [f32; 4], &Self::Texture)],
        size: u32,
    ) -> InkResult<Vec<u8>> {
        if !batch.is_empty() {
            batch.submit()?;
        }
        let base_arg = base.map(|(r, t)| ([r.x, r.y, r.width, r.height], t));
        let quads: Vec<ThumbDrawQuad<'_>> = tiles
            .iter()
            .map(|&(r, uv, t)| ThumbDrawQuad {
                doc_rect: [r.x, r.y, r.width, r.height],
                uv_rect: uv,
                texture: t,
            })
            .collect();
        Ok(self.ctx.render_layer_thumbnail(size, base_arg, &quads)?)
    }

    unsafe fn attach_swap_chain_panel(
        &self,
        panel_unknown: *mut c_void,
        width_px: u32,
        height_px: u32,
        dpi_scale_x: f32,
        dpi_scale_y: f32,
    ) -> InkResult<()> {
        let mut slot = self.presenter.lock();
        // Detach previous presenter cleanly before attaching new one.
        if let Some(prev) = slot.take() {
            prev.detach();
        }
        let presenter = unsafe {
            SwapChainPresenter::attach_panel(
                self.ctx.clone(),
                panel_unknown,
                width_px,
                height_px,
                dpi_scale_x,
                dpi_scale_y,
            )?
        };
        *slot = Some(presenter);
        Ok(())
    }

    fn detach_swap_chain_panel(&self) -> InkResult<()> {
        let mut slot = self.presenter.lock();
        if let Some(prev) = slot.take() {
            prev.detach();
        }
        Ok(())
    }

    fn resize_swap_chain(
        &self,
        width_px: u32,
        height_px: u32,
        dpi_scale_x: f32,
        dpi_scale_y: f32,
    ) -> InkResult<()> {
        let mut slot = self.presenter.lock();
        if let Some(presenter) = slot.as_mut() {
            presenter.resize(width_px, height_px, dpi_scale_x, dpi_scale_y)?;
        }
        Ok(())
    }

    fn swap_chain_size(&self) -> Option<(u32, u32)> {
        let slot = self.presenter.lock();
        slot.as_ref().map(|p| (p.width_px(), p.height_px()))
    }

    fn frame_ready(&self) -> InkResult<bool> {
        match self.presenter.lock().as_mut() {
            Some(presenter) => Ok(presenter.frame_ready()?),
            None => Ok(false),
        }
    }

    fn present_frame(
        &self,
        batch: Self::Batch,
        frame: &PresentFrameDesc<'_, Self::Texture>,
    ) -> InkResult<bool> {
        let mut slot = self.presenter.lock();
        let Some(presenter) = slot.as_mut() else {
            return Ok(false);
        };
        let scene = build_render_scene(frame);
        let pre = if batch.is_empty() { None } else { Some(batch) };
        presenter.present_frame(pre, &scene)?;
        Ok(true)
    }

    fn render_offscreen_rgba(
        &self,
        batch: Self::Batch,
        width_px: u32,
        height_px: u32,
        frame: &PresentFrameDesc<'_, Self::Texture>,
    ) -> InkResult<Vec<u8>> {
        let scene = build_render_scene(frame);
        let pre = if batch.is_empty() { None } else { Some(batch) };
        Ok(self
            .ctx
            .render_scene_to_rgba(width_px, height_px, pre, &scene)?)
    }
}

/// Concrete hardware-accelerated D3D12 InkStone painting engine.
pub type D3D12Engine = Engine<D3D12GpuBackend>;

impl D3D12Engine {
    pub fn create_hardware(
        width: u32,
        height: u32,
        dpi: u32,
        color_space: crate::types::CanvasColorSpace,
        with_paper: bool,
    ) -> InkResult<Self> {
        let gpu = D3D12GpuBackend::new()?;
        Engine::new_with_spec(gpu, width, height, dpi, color_space, with_paper)
    }

    /// Zero-readback offscreen render into a persistent D3D12 render target (for GPU benchmarks).
    pub fn render_to_texture(&mut self, target: &Arc<GpuTexture>) -> InkResult<()> {
        self.with_present_frame(target.width, target.height, false, |gpu, batch, frame| {
            let scene = build_render_scene(frame);
            let pre = if batch.is_empty() { None } else { Some(batch) };
            Ok(gpu.ctx.render_scene_to_texture(target, pre, &scene)?)
        })
    }
}
