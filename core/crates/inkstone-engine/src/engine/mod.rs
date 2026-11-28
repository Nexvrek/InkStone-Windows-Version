//! Core painting engine (`Engine<G>`): strokes, FP16 smudge, Willow, compositing cache,
//! viewport presentation, thumbnails, brush preview, undo/redo, and diagnostics.
//! Ported from `Engine.swift`, `BrushPreview.swift`, `DocumentPreview.swift`, `LayerThumbnail.swift`, and `Canvas.swift`.

pub mod layers;
mod prediction;
pub mod transform;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use self::prediction::PredictionScratch;
use uuid::Uuid;

use crate::brush::{BrushPreviewKey, StrokeSampler};
use crate::color::InkColor;
use crate::document::Painting;
use crate::error::{InkError, InkResult};
use crate::gpu_backend::{GpuBackend, GpuFormat, PresentFrameDesc, SelectionOverlayDesc};
use crate::selection::PixelMask;
use crate::types::{
    clamp_f32, tile_keys_in_rect, Blend, BrushProfile, BrushSettings, CanvasColorSpace, Dab,
    EraserSettings, LayerKind, PaintGpu, PointF, RectF, RegionGpu, Sample, TileKey, Tool, Viewport,
    WillowMode, MAX_CANVAS_SIDE, TILE_BYTES, TILE_SIDE,
};
use crate::undo::{
    HistoryContents, HistoryEntry, Snapshot, UndoArchive, UndoArchiveStore, HOT_UNDO_BUDGET_BYTES,
    MAX_UNDO_STEPS,
};
use crate::willow::WillowStroke;

use self::transform::Floating;

pub struct StrokeState<T: Clone> {
    pub before: Snapshot<T>,
    pub settings: BrushSettings,
    pub tool: Tool,
    pub id: Uuid,
    pub on_mask: bool,
    pub profile: BrushProfile,
    pub grain_seed: Option<u32>,
    phase: TexturePhase,
    pub coverage: HashMap<TileKey, T>,
    pub smudge_tiles: HashMap<TileKey, T>,
    pub touched: HashSet<TileKey>,
}

impl<T: Clone> StrokeState<T> {
    pub fn new(
        doc: Painting<T>,
        mask: Option<PixelMask<T>>,
        settings: BrushSettings,
        tool: Tool,
        grain_seed: Option<u32>,
    ) -> Self {
        let id = doc.active;
        let on_mask = doc.editing_mask();
        let profile = settings.stroke_profile(tool);
        let uses_texture = (tool == Tool::Brush
            && matches!(
                profile.tip_shape,
                crate::types::BrushTipShape::Grain | crate::types::BrushTipShape::Bristle
            ))
            || (tool == Tool::Smudge && settings.smudge_dither);
        let seed = if uses_texture {
            Some(grain_seed.filter(|&s| s != 0).unwrap_or_else(|| {
                let u = Uuid::new_v4();
                let b = u.as_bytes();
                u32::from_le_bytes([b[0], b[1], b[2], b[3]]).max(1)
            }))
        } else {
            None
        };
        Self {
            before: Snapshot { doc, mask },
            settings,
            tool,
            id,
            on_mask,
            profile,
            grain_seed: seed,
            phase: TexturePhase::default(),
            coverage: HashMap::new(),
            smudge_tiles: HashMap::new(),
            touched: HashSet::new(),
        }
    }

    /// Exact port of `Stroke.applyTexturePhases` in `Engine.swift`.
    pub fn apply_texture_phases(&mut self, dabs: &mut [Dab]) {
        self.phase.apply(dabs, self.tool, self.profile.tip_shape, self.grain_seed);
    }
}

#[derive(Default, Clone, Copy)]
struct TexturePhase {
    dab_index: u32,
    previous_bristle_dab: Option<[f32; 4]>,
    bristle_travel: f32,
}

impl TexturePhase {
    fn apply(&mut self, dabs: &mut [Dab], tool: Tool, tip: crate::types::BrushTipShape, seed: Option<u32>) {
        if tool != Tool::Brush {
            return;
        }
        let Some(grain_seed) = seed else {
            return;
        };
        if tip == crate::types::BrushTipShape::Bristle {
            for dab in dabs.iter_mut() {
                let shape = dab.shape;
                if let Some(prev) = self.previous_bristle_dab {
                    let dist = (shape[0] - prev[0]).hypot(shape[1] - prev[1]);
                    self.bristle_travel += dist / ((shape[2] + prev[2]) * 0.5).max(1e-5);
                }
                self.previous_bristle_dab = Some(shape);
                dab.bristle_travel = self.bristle_travel;
                dab.grain_phase = grain_seed;
            }
            return;
        }
        for dab in dabs.iter_mut() {
            let mut phase = grain_seed ^ self.dab_index.wrapping_mul(0x9e37_79b9);
            phase = (phase ^ (phase >> 16)).wrapping_mul(0x7feb_352d);
            phase = (phase ^ (phase >> 15)).wrapping_mul(0x846c_a68b);
            dab.grain_phase = phase ^ (phase >> 16);
            self.dab_index = self.dab_index.wrapping_add(1);
        }
    }
}

struct OpacityBackdrop<T: Clone> {
    layer: Uuid,
    below: Vec<Uuid>,
    above: Vec<Uuid>,
    tiles: HashMap<TileKey, T>,
}

pub struct DocumentSummary {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub color_space: CanvasColorSpace,
    pub active_layer_id: Uuid,
    pub layer_count: u32,
    pub revision: u64,
    pub editing_mask: bool,
    pub solo_mask: bool,
    pub has_selection: bool,
    pub has_floating_transform: bool,
    pub has_active_willow: bool,
    pub is_dirty: bool,
    pub can_undo: bool,
    pub can_redo: bool,
}

/// Timing captured by the most recent `end_stroke`, surfaced to the shell for
/// diagnostics. Not used by rendering; a stale value is harmless.
#[derive(Default, Clone, Debug)]
pub struct StrokeEndProfile {
    pub finish_ms: f64,
    pub record_ms: f64,
    pub trim_ms: f64,
    pub total_ms: f64,
    pub touched_tiles: usize,
}

pub struct Engine<G: GpuBackend> {
    pub gpu: Arc<G>,
    pub doc: Painting<G::Texture>,
    pub mask: Option<PixelMask<G::Texture>>,
    mask_id: u64,
    wand_generation: u64,
    wand_preview: Option<PixelMask<G::Texture>>,
    pub solo_mask: bool,
    pub stroke: Option<StrokeState<G::Texture>>,
    pub sampler: Option<StrokeSampler>,
    pub willow: Option<WillowStroke<G::Texture>>,
    pub floating: Option<Floating<G::Texture>>,
    pub saved_revision: u64,
    pub tool: Tool,
    pub settings: BrushSettings,
    pub eraser: EraserSettings,
    pub foreground: InkColor,
    pub background: InkColor,
    pub viewport: Viewport,
    canvas_dirty: Arc<AtomicBool>,
    notifications: VecDeque<String>,
    pub past: Vec<HistoryEntry<G::Texture>>,
    pub future: Vec<HistoryEntry<G::Texture>>,
    pub undo_store: UndoArchiveStore,
    pub hot_undo_limit: usize,
    draining_undo_history: bool,
    pub(crate) blend_preview: Option<(Uuid, Blend)>,
    opacity_backdrop: Option<OpacityBackdrop<G::Texture>>,
    opacity_drag_before: Option<(Uuid, Snapshot<G::Texture>)>,
    pub dirty: HashSet<TileKey>,
    pub cache: HashMap<TileKey, G::Texture>,
    shared_cache_keys: HashSet<TileKey>,
    pub ground: Option<G::Texture>,
    scratch_tiles: Vec<G::Texture>,
    pub(crate) scratch_index: usize,
    last_cache_viewport: Option<RectF>,
    prediction_deadline: Option<Instant>,
    prediction_scratch: Option<PredictionScratch<G::Texture>>,
    smudge_scratch: Option<G::Texture>,
    smudge_filter_textures: Vec<G::Texture>,
    pub(crate) transform_preview: HashMap<TileKey, G::Texture>,
    pub(crate) stale_preview: HashSet<TileKey>,
    next_revision: u64,
    pub last_stroke_profile: StrokeEndProfile,
}

impl<G: GpuBackend> Engine<G> {
    pub fn new(gpu: Arc<G>, width: u32, height: u32) -> InkResult<Self> {
        Self::new_with_spec(gpu, width, height, 300, CanvasColorSpace::SRgb, true)
    }

    pub fn new_with_spec(
        gpu: Arc<G>,
        width: u32,
        height: u32,
        dpi: u32,
        color_space: CanvasColorSpace,
        with_paper: bool,
    ) -> InkResult<Self> {
        if width == 0 || height == 0 || width > MAX_CANVAS_SIDE || height > MAX_CANVAS_SIDE {
            return Err(InkError::InvalidArg(format!(
                "画布尺寸 {}×{} 超出有效范围 (1..={})",
                width, height, MAX_CANVAS_SIDE
            )));
        }
        let doc = Painting::blank(
            width as i32,
            height as i32,
            with_paper,
            color_space,
            dpi.max(1),
        );
        let saved_revision = doc.revision;
        let settings = BrushSettings::default();
        let foreground = settings.color;
        let mut engine = Self {
            gpu,
            doc,
            mask: None,
            mask_id: 0,
            wand_generation: 0,
            wand_preview: None,
            solo_mask: false,
            stroke: None,
            sampler: None,
            willow: None,
            floating: None,
            saved_revision,
            tool: Tool::Brush,
            settings,
            eraser: EraserSettings::default(),
            foreground,
            background: InkColor::WHITE,
            viewport: Viewport::default(),
            canvas_dirty: Arc::new(AtomicBool::new(true)),
            notifications: VecDeque::new(),
            past: Vec::new(),
            future: Vec::new(),
            undo_store: UndoArchiveStore::default(),
            hot_undo_limit: HOT_UNDO_BUDGET_BYTES,
            draining_undo_history: false,
            blend_preview: None,
            opacity_backdrop: None,
            opacity_drag_before: None,
            dirty: HashSet::new(),
            cache: HashMap::new(),
            shared_cache_keys: HashSet::new(),
            ground: None,
            scratch_tiles: Vec::new(),
            scratch_index: 0,
            last_cache_viewport: None,
            prediction_deadline: None,
            prediction_scratch: None,
            smudge_scratch: None,
            smudge_filter_textures: Vec::new(),
            transform_preview: HashMap::new(),
            stale_preview: HashSet::new(),
            next_revision: 2,
            last_stroke_profile: StrokeEndProfile::default(),
        };
        engine.invalidate();
        Ok(engine)
    }

    pub(crate) fn push_message(&mut self, msg: impl Into<String>) {
        self.notifications.push_back(msg.into());
    }

    pub fn take_notification(&mut self) -> Option<String> {
        self.notifications.pop_front()
    }

    #[inline]
    pub fn mark_canvas_dirty(&self) {
        self.canvas_dirty.store(true, Ordering::Release);
    }

    #[inline]
    pub fn is_canvas_dirty(&self) -> bool {
        self.canvas_dirty.load(Ordering::Acquire)
    }

    #[inline]
    pub fn dirty_flag(&self) -> Arc<AtomicBool> {
        self.canvas_dirty.clone()
    }

    #[inline]
    pub fn snapshot(&self) -> Snapshot<G::Texture> {
        Snapshot {
            doc: self.doc.clone(),
            mask: self.mask.clone(),
        }
    }

    #[inline]
    pub fn is_edited(&self) -> bool {
        self.saved_revision != self.doc.revision || self.stroke.is_some()
    }

    /// An autosave must never commit an interaction or capture its temporary pixels.
    pub fn can_checkpoint(&self) -> bool {
        self.is_edited() && self.stroke.is_none() && self.floating.is_none()
            && self.willow.is_none() && self.opacity_drag_before.is_none() && self.blend_preview.is_none()
    }

    pub fn mark_saved(&mut self) {
        self.saved_revision = self.doc.revision;
    }

    pub fn doc_summary(&self) -> DocumentSummary {
        DocumentSummary {
            width: self.doc.width as u32,
            height: self.doc.height as u32,
            dpi: self.doc.dpi,
            color_space: self.doc.color_space,
            active_layer_id: self.doc.active,
            layer_count: self.doc.layers.len() as u32,
            revision: self.doc.revision,
            editing_mask: self.doc.editing_mask(),
            solo_mask: self.solo_mask,
            has_selection: self.mask.is_some(),
            has_floating_transform: self.floating.is_some(),
            has_active_willow: self.willow.is_some(),
            is_dirty: self.is_edited(),
            can_undo: !self.past.is_empty() || self.willow.is_some() || self.floating.is_some(),
            can_redo: !self.future.is_empty() && self.floating.is_none(),
        }
    }

    pub(crate) fn bump_mask_id(&mut self) {
        self.cancel_wand_preview();
        self.mask_id = self.mask_id.wrapping_add(1);
    }

    pub(crate) fn current_selection_id(&self) -> Option<u64> {
        self.mask.as_ref().map(|_| self.mask_id)
    }

    pub(crate) fn selection_binding(&self) -> (G::Texture, [i32; 4]) {
        match &self.mask {
            Some(m) => (m.texture.clone(), m.texture_mapping()),
            None => (self.gpu.full_mask_tex(), [0, 0, 255, 0]),
        }
    }

    pub fn invalidate(&mut self) {
        self.opacity_backdrop = None;
        self.dirty = self.doc.visible_painted_keys();
        self.cache.retain(|k, _| self.dirty.contains(k));
        self.shared_cache_keys
            .retain(|k| self.cache.contains_key(k));
        self.ground = None;
        self.transform_preview.clear();
        self.stale_preview.clear();
        if let Some(f) = &self.floating {
            self.dirty.extend(f.affected_keys.iter().copied());
        }
        self.mark_canvas_dirty();
    }

    pub fn invalidate_appearance(&mut self, id: Uuid) {
        if self
            .opacity_backdrop
            .as_ref()
            .map(|b| b.layer != id)
            .unwrap_or(false)
        {
            self.opacity_backdrop = None;
        }
        let subtree = self.doc.descendants(id);
        if subtree.iter().any(|lid| {
            self.doc
                .layers
                .get(lid)
                .map(|l| l.info.kind == LayerKind::Paper)
                .unwrap_or(false)
        }) {
            self.invalidate();
            return;
        }
        for lid in &subtree {
            if let Some(layer) = self.doc.layers.get(lid) {
                self.dirty.extend(layer.occupied_keys());
            }
        }
        if let Some(f) = &self.floating {
            if subtree.contains(&f.id) {
                self.dirty.extend(f.affected_keys.iter().copied());
            }
        }
        self.mark_canvas_dirty();
    }

    pub fn release_render_caches(&mut self) {
        self.opacity_backdrop = None;
        self.dirty.extend(self.cache.keys().copied());
        self.cache.clear();
        self.shared_cache_keys.clear();
        self.ground = None;
        self.scratch_tiles.clear();
        self.scratch_index = 0;
        self.smudge_scratch = None;
        self.smudge_filter_textures.clear();
        self.transform_preview.clear();
        self.last_cache_viewport = None;
    }

    pub fn trim_memory(&mut self, under_pressure: bool) -> InkResult<()> {
        if under_pressure {
            self.release_render_caches();
            self.gpu.trim_pools();
        }
        self.trim_undo_memory(under_pressure)
    }

    /// # Safety
    /// A non-null pointer must be a live SwapChainPanel IUnknown for the duration
    /// of the call. Attach on the panel's owning UI thread.
    pub unsafe fn attach_swap_chain_panel(
        &mut self,
        panel_unknown: *mut std::ffi::c_void,
        width_px: u32,
        height_px: u32,
        dpi_scale_x: f32,
        dpi_scale_y: f32,
    ) -> InkResult<()> {
        // SAFETY: the UI caller supplies the live COM reference required by this method.
        unsafe { self.gpu.attach_swap_chain_panel(panel_unknown, width_px, height_px, dpi_scale_x, dpi_scale_y)? };
        self.viewport.dpi_scale_x = dpi_scale_x.max(0.5);
        self.viewport.dpi_scale_y = dpi_scale_y.max(0.5);
        self.mark_canvas_dirty();
        Ok(())
    }

    pub fn detach_swap_chain_panel(&mut self) -> InkResult<()> {
        self.gpu.detach_swap_chain_panel()
    }

    pub fn resize_swap_chain(
        &mut self,
        width_px: u32,
        height_px: u32,
        dpi_scale_x: f32,
        dpi_scale_y: f32,
    ) -> InkResult<()> {
        self.gpu
            .resize_swap_chain(width_px, height_px, dpi_scale_x, dpi_scale_y)?;
        self.viewport.dpi_scale_x = dpi_scale_x.max(0.5);
        self.viewport.dpi_scale_y = dpi_scale_y.max(0.5);
        self.mark_canvas_dirty();
        let _ = self.present_if_dirty()?;
        Ok(())
    }

    pub fn replace(&mut self, mut p: Painting<G::Texture>, saved: bool) {
        self.willow = None;
        self.solo_mask = false;
        self.release_render_caches();
        if p.revision == 0 {
            p.revision = self.allocate_revision();
        } else {
            self.next_revision = self.next_revision.max(p.revision + 1);
        }
        self.saved_revision = if saved {
            p.revision
        } else {
            p.revision.wrapping_sub(1)
        };
        self.doc = p;
        self.stroke = None;
        self.sampler = None;
        self.floating = None;
        self.mask = None;
        self.bump_mask_id();
        self.blend_preview = None;
        self.opacity_drag_before = None;
        self.past.clear();
        self.future.clear();
        self.draining_undo_history = false;
        self.invalidate();
    }

    fn allocate_revision(&mut self) -> u64 {
        let rev = self.next_revision;
        self.next_revision = self.next_revision.wrapping_add(1).max(1);
        rev
    }

    // -------------------------------------------------------------------------
    // Undo / Redo + Lossless Temp-Disk Spill (72 steps, 192 MiB hot budget)
    // -------------------------------------------------------------------------

    pub fn record(
        &mut self,
        before: Snapshot<G::Texture>,
        label: &str,
        cost: usize,
        changes_pixels: bool,
    ) -> InkResult<()> {
        self.cancel_willow();
        self.cancel_wand_preview();
        if changes_pixels {
            self.doc.revision = self.allocate_revision();
        }
        let removed_bytes: usize = before
            .doc
            .layers
            .iter()
            .map(|(k, layer)| {
                if !self.doc.layers.contains_key(k) {
                    let mask_tiles = layer.layer_mask.as_ref().map(|m| m.tiles.len()).unwrap_or(0);
                    (layer.tiles.len() + mask_tiles) * TILE_BYTES
                } else {
                    0
                }
            })
            .sum();
        let tile_alloc = self.gpu.texture_allocated_bytes(&self.gpu.empty_tile());
        let total = cost + removed_bytes;
        let tile_est = total / TILE_BYTES;
        let rem = total % TILE_BYTES;
        let real_cost = tile_est * tile_alloc + rem;

        self.past.push(HistoryEntry::hot(before, real_cost, label));
        self.future.clear();
        if self.past.len() > MAX_UNDO_STEPS {
            let excess = self.past.len() - MAX_UNDO_STEPS;
            self.past.drain(0..excess);
        }
        let trim_start = Instant::now();
        let trimmed = self.trim_undo_memory(false);
        self.last_stroke_profile.trim_ms = trim_start.elapsed().as_secs_f64() * 1000.0;
        trimmed
    }

    pub fn restore(&mut self, s: Snapshot<G::Texture>) {
        self.willow = None;
        self.solo_mask = false;
        self.doc = s.doc;
        self.mask = s.mask;
        self.bump_mask_id();
        self.stroke = None;
        self.sampler = None;
        self.floating = None;
        self.blend_preview = None;
        self.opacity_drag_before = None;
        self.invalidate();
    }

    pub fn undo(&mut self) -> InkResult<()> {
        if self.willow.is_some() {
            self.cancel_willow();
            return Ok(());
        }
        if self.floating.is_some() {
            self.cancel_transform();
            return Ok(());
        }
        self.end_stroke()?;
        let Some(last) = self.past.last() else {
            return Ok(());
        };
        let anchor = self.snapshot();
        let target = match last.restore(&anchor, self.gpu.as_ref()) {
            Ok(t) => t,
            Err(err) => {
                self.push_message(format!("无法恢复撤销记录：{}", err));
                return Err(err);
            }
        };
        let popped = self.past.pop().unwrap();
        self.future
            .push(HistoryEntry::hot(anchor, popped.cost, popped.label));
        self.restore(target);
        self.trim_undo_memory(false)?;
        Ok(())
    }

    pub fn redo(&mut self) -> InkResult<()> {
        if self.floating.is_some() {
            return Ok(());
        }
        let Some(last) = self.future.last() else {
            return Ok(());
        };
        let anchor = self.snapshot();
        let target = match last.restore(&anchor, self.gpu.as_ref()) {
            Ok(t) => t,
            Err(err) => {
                self.push_message(format!("无法恢复重做记录：{}", err));
                return Err(err);
            }
        };
        let popped = self.future.pop().unwrap();
        self.past
            .push(HistoryEntry::hot(anchor, popped.cost, popped.label));
        self.restore(target);
        self.trim_undo_memory(false)?;
        Ok(())
    }

    pub fn history_labels(&self) -> (Option<&str>, Option<&str>) {
        (
            self.past.last().map(|e| e.label.as_str()),
            self.future.last().map(|e| e.label.as_str()),
        )
    }

    pub fn hot_undo_cost(&self) -> usize {
        let past_sum: usize = self
            .past
            .iter()
            .map(|e| if e.hot_snapshot().is_some() { e.cost } else { 0 })
            .sum();
        let future_sum: usize = self
            .future
            .iter()
            .map(|e| if e.hot_snapshot().is_some() { e.cost } else { 0 })
            .sum();
        past_sum + future_sum
    }

    /// Spills older hot undo/redo entries losslessly to temp disk whenever hot RAM exceeds budget,
    /// keeping the nearest entry on each side hot as the adjacent anchor.
    pub fn trim_undo_memory(&mut self, under_pressure: bool) -> InkResult<()> {
        let limit = self.hot_undo_limit;
        if under_pressure {
            self.draining_undo_history = true;
        }
        while self.draining_undo_history || self.hot_undo_cost() > limit {
            let mut candidate: Option<(bool, usize)> = None;
            for i in 0..self.past.len().saturating_sub(1) {
                if self.past[i].hot_snapshot().is_some()
                    && self.past[i + 1].hot_snapshot().is_some()
                {
                    candidate = Some((true, i));
                    break;
                }
            }
            if candidate.is_none() {
                for i in 0..self.future.len().saturating_sub(1) {
                    if self.future[i].hot_snapshot().is_some()
                        && self.future[i + 1].hot_snapshot().is_some()
                    {
                        candidate = Some((false, i));
                        break;
                    }
                }
            }
            let Some((in_past, idx)) = candidate else {
                self.draining_undo_history = false;
                break;
            };
            let stack = if in_past {
                &mut self.past
            } else {
                &mut self.future
            };
            let before = stack[idx].hot_snapshot().unwrap().clone();
            let adjacent = stack[idx + 1].hot_snapshot().unwrap().clone();
            match UndoArchive::archive(
                &before,
                &adjacent,
                self.gpu.as_ref(),
                self.undo_store.budget.clone(),
            ) {
                Ok(archive) => {
                    stack[idx].contents = HistoryContents::Cold(archive);
                }
                Err(_) => {
                    self.draining_undo_history = false;
                    while self.hot_undo_cost() > limit {
                        if self.past.len() > 1 {
                            self.past.remove(0);
                        } else if self.future.len() > 1 {
                            self.future.remove(0);
                        } else {
                            break;
                        }
                    }
                    break;
                }
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Painting, Erasing, FP16 Smudging
    // -------------------------------------------------------------------------

    pub fn begin_stroke(
        &mut self,
        settings: BrushSettings,
        tool: Tool,
        grain_seed: Option<u32>,
    ) -> InkResult<bool> {
        self.opacity_backdrop = None;
        if self.floating.is_some() {
            return Ok(false);
        }
        let active = self.doc.active;
        let Some(layer) = self.doc.layers.get(&active) else {
            return Ok(false);
        };
        if (layer.info.kind != LayerKind::Paint && !self.doc.editing_mask())
            || !self.doc.is_visible(active)
        {
            self.push_message("请选择可见的绘画图层");
            return Ok(false);
        }
        if !self.doc.editing_mask() && layer.info.alpha_lock && tool == Tool::Eraser {
            self.push_message("图层已锁定透明像素");
            return Ok(false);
        }
        let mut ink = settings;
        if self.doc.editing_mask() {
            ink.color = if tool == Tool::Eraser {
                InkColor::BLACK
            } else {
                ink.color.grayscale()
            };
            ink.pigment = false;
            ink.smudge_dither = false;
        }
        let mut sampler = StrokeSampler::new(ink.clone(), tool);
        sampler.set_view_scale(self.viewport.zoom);
        self.sampler = Some(sampler);
        self.prediction_deadline = None;
        self.stroke = Some(StrokeState::new(
            self.doc.clone(),
            self.mask.clone(),
            ink,
            tool,
            grain_seed,
        ));
        Ok(true)
    }

    pub fn begin_stroke_with_current(&mut self, tool: Tool, grain_seed: u32) -> InkResult<bool> {
        let mut settings = self.settings.clone();
        settings.color = self.foreground;
        if tool == Tool::Eraser {
            settings = self.eraser.applying_to(&settings);
        }
        let seed = if grain_seed == 0 {
            None
        } else {
            Some(grain_seed)
        };
        self.begin_stroke(settings, tool, seed)
    }

    pub fn push_samples(&mut self, samples: &[Sample]) -> InkResult<()> {
        if self.stroke.is_none() || samples.is_empty() {
            return Ok(());
        }
        if self.stroke.as_ref().is_some_and(|s| s.tool == Tool::Brush && s.profile.prediction_ms > 0) {
            // Expire on a pause even when the pointer sends no further packets.
            self.prediction_deadline = Some(Instant::now() + Duration::from_millis(40));
            self.mark_canvas_dirty();
        }
        let mut dabs = Vec::new();
        if let Some(sampler) = &mut self.sampler {
            for &s in samples {
                dabs.extend(sampler.input(s));
            }
        }
        if !dabs.is_empty() {
            self.paint_dabs(&dabs)?;
        }
        Ok(())
    }

    pub fn airbrush_hold(&mut self, sample: Sample, elapsed_seconds: f64) -> InkResult<()> {
        if self.stroke.is_none() {
            return Ok(());
        }
        let dabs = match &mut self.sampler {
            Some(sampler) => sampler.air_hold(sample, elapsed_seconds),
            None => Vec::new(),
        };
        if !dabs.is_empty() {
            self.paint_dabs(&dabs)?;
        }
        Ok(())
    }

    pub fn end_stroke(&mut self) -> InkResult<()> {
        let total_start = Instant::now();
        let mut profile = StrokeEndProfile::default();
        if self.prediction_deadline.take().is_some() { self.mark_canvas_dirty(); }
        let finish_start = Instant::now();
        if let Some(sampler) = &mut self.sampler {
            let final_dabs = sampler.finish();
            if !final_dabs.is_empty() {
                self.paint_dabs(&final_dabs)?;
            }
        }
        self.sampler = None;
        profile.finish_ms = finish_start.elapsed().as_secs_f64() * 1000.0;
        let Some(s) = self.stroke.take() else {
            profile.total_ms = total_start.elapsed().as_secs_f64() * 1000.0;
            self.last_stroke_profile = profile;
            return Ok(());
        };
        profile.touched_tiles = s.touched.len();
        if !s.touched.is_empty() {
            if let Some(layer) = self.doc.layers.get_mut(&s.id) {
                layer.content_id = Uuid::new_v4();
            }
            let record_start = Instant::now();
            let label = format!("{}{}", if s.on_mask { "蒙版" } else { "" }, s.tool.title());
            let cost = s.touched.len() * TILE_BYTES;
            self.record(s.before, &label, cost, true)?;
            profile.record_ms = record_start.elapsed().as_secs_f64() * 1000.0;
            profile.trim_ms = self.last_stroke_profile.trim_ms;
        }
        profile.total_ms = total_start.elapsed().as_secs_f64() * 1000.0;
        self.last_stroke_profile = profile;
        Ok(())
    }

    pub fn cancel_stroke(&mut self) {
        self.prediction_deadline = None;
        self.sampler = None;
        let Some(s) = self.stroke.take() else {
            return;
        };
        self.doc = s.before.doc;
        self.mask = s.before.mask;
        self.bump_mask_id();
        self.invalidate();
    }

    fn prepare_stroke_tile(
        &mut self,
        s: &mut StrokeState<G::Texture>,
        key: TileKey,
        batch: &mut G::Batch,
    ) -> InkResult<G::Texture> {
        if !s.touched.insert(key) {
            return Ok(self.doc.layers[&s.id]
                .raw_plane_tile(s.on_mask, key)
                .unwrap()
                .clone());
        }
        let fresh = self.gpu.alloc_tile()?;
        let empty = self.gpu.empty_tile();
        let old = s
            .before
            .doc
            .layers
            .get(&s.id)
            .and_then(|l| l.plane_tile(s.on_mask, key))
            .unwrap_or(&empty);
        self.gpu.copy_full_tile(batch, old, &fresh);
        self.doc
            .layers
            .get_mut(&s.id)
            .unwrap()
            .set_plane_tile(s.on_mask, key, Some(fresh.clone()));
        Ok(fresh)
    }

    pub fn paint_dabs(&mut self, dabs: &[Dab]) -> InkResult<()> {
        if dabs.is_empty() || self.stroke.is_none() {
            return Ok(());
        }
        let mut s = self.stroke.take().unwrap();
        let res = (|| -> InkResult<()> {
            let mut batch = self.gpu.begin_batch()?;
            let limit = if s.tool == Tool::Smudge { 1 } else { 48 };
            let mut smudge_regions: HashMap<TileKey, RectF> = HashMap::new();
            for chunk in dabs.chunks(limit) {
                let mut local = chunk.to_vec();
                s.apply_texture_phases(&mut local);
                self.encode_dab_batch(&local, &mut s, &mut batch, &mut smudge_regions, None)?;
            }
            if !smudge_regions.is_empty() {
                self.resolve_smudge(&smudge_regions, &s, &mut batch);
            }
            self.gpu.submit_batch(batch)?;
            self.mark_canvas_dirty();
            Ok(())
        })();
        self.stroke = Some(s);
        res
    }

    fn smudge_tile(
        &self,
        key: TileKey,
        s: &mut StrokeState<G::Texture>,
        batch: &mut G::Batch,
        writable: bool,
    ) -> InkResult<G::Texture> {
        if let Some(tile) = s.smudge_tiles.get(&key) {
            return Ok(tile.clone());
        }
        let original = s
            .before
            .doc
            .layers
            .get(&s.id)
            .and_then(|l| l.plane_tile(s.on_mask, key));
        if original.is_none() && !writable {
            return Ok(self.gpu.empty_smudge_tile());
        }
        let tile = self.gpu.alloc_texture(
            TILE_SIDE as u32,
            TILE_SIDE as u32,
            GpuFormat::Rgba16Float,
            false,
        )?;
        if let Some(orig) = original {
            self.gpu.dispatch_load_smudge_tile(batch, orig, &tile);
        } else {
            let empty_s = self.gpu.empty_smudge_tile();
            self.gpu.copy_full_tile(batch, &empty_s, &tile);
        }
        s.smudge_tiles.insert(key, tile.clone());
        Ok(tile)
    }

    fn resolve_smudge(
        &self,
        regions: &HashMap<TileKey, RectF>,
        s: &StrokeState<G::Texture>,
        batch: &mut G::Batch,
    ) {
        let lock = s.on_mask || s.before.doc.layers[&s.id].info.alpha_lock;
        let preserve_coverage = s.settings.axis_lock || s.settings.drag <= 0.0;
        let params = [
            s.grain_seed.unwrap_or(0),
            if s.settings.smudge_dither { 1 } else { 0 },
            if self.mask.is_some() { 1 } else { 0 },
            if lock {
                2
            } else if preserve_coverage {
                1
            } else {
                0
            },
        ];
        let empty = self.gpu.empty_tile();
        let (sel_tex, sel_map) = self.selection_binding();
        for (&key, &rect) in regions {
            let Some(working) = s.smudge_tiles.get(&key) else {
                continue;
            };
            let Some(dst) = self.doc.layers[&s.id].raw_plane_tile(s.on_mask, key) else {
                continue;
            };
            let orig = s.before.doc.layers[&s.id]
                .plane_tile(s.on_mask, key)
                .unwrap_or(&empty);
            let area = RegionGpu::new(rect, key, PointF::ZERO);
            self.gpu.dispatch_resolve_smudge_tile(
                batch, working, orig, dst, &sel_tex, sel_map, &area, params,
            );
        }
    }

    fn filter_smudge_color(
        &mut self,
        source: &G::Texture,
        extent: [f32; 4],
        sigma: f32,
        scale: u32,
        batch: &mut G::Batch,
    ) -> InkResult<(G::Texture, f32, f32)> {
        let w = ((extent[0] as u32) + scale - 1) / scale;
        let h = ((extent[1] as u32) + scale - 1) / scale;
        let needs_alloc = self.smudge_filter_textures.len() < 2 || {
            let (tw, th) = self.gpu.texture_dims(&self.smudge_filter_textures[0]);
            tw < w || th < h
        };
        if needs_alloc {
            let aw = ((w + 15) / 16) * 16;
            let ah = ((h + 15) / 16) * 16;
            let t0 = self
                .gpu
                .alloc_texture(aw, ah, GpuFormat::Rgba16Float, false)?;
            let t1 = self
                .gpu
                .alloc_texture(aw, ah, GpuFormat::Rgba16Float, false)?;
            self.smudge_filter_textures = vec![t0, t1];
        }
        let reduced = self.smudge_filter_textures[0].clone();
        let horizontal = self.smudge_filter_textures[1].clone();

        let source_area = [extent[0] as u32, extent[1] as u32, scale, 0];
        self.gpu
            .dispatch_reduce_smudge_color(batch, source, &reduced, source_area, w, h);

        let deviation = sigma / (scale as f32);
        let reach = (2.5 * deviation).ceil() as usize;
        let mut weights = vec![[0.0f32, 1.0f32]];
        let mut total = 1.0f32;
        let mut i = 1usize;
        while i <= reach {
            let x = i as f32;
            let y = (i + 1) as f32;
            let a = (-0.5 * (x / deviation) * (x / deviation)).exp();
            let b = if i < reach {
                (-0.5 * (y / deviation) * (y / deviation)).exp()
            } else {
                0.0
            };
            let ab = a + b;
            weights.push([(x * a + y * b) / ab, ab]);
            total += 2.0 * ab;
            i += 2;
        }
        for w_pair in &mut weights {
            w_pair[1] /= total;
        }
        for axis in 0u32..2u32 {
            let area = [w, h, weights.len() as u32, axis];
            let (src, dst) = if axis == 0 {
                (&reduced, &horizontal)
            } else {
                (&horizontal, &reduced)
            };
            self.gpu
                .dispatch_filter_smudge_color(batch, src, dst, area, &weights, w, h);
        }
        Ok((reduced, w as f32, h as f32))
    }

    fn encode_dab_batch(
        &mut self,
        dabs: &[Dab],
        s: &mut StrokeState<G::Texture>,
        batch: &mut G::Batch,
        smudge_regions: &mut HashMap<TileKey, RectF>,
        mut preview: Option<&mut Vec<(TileKey, G::Texture)>>,
    ) -> InkResult<()> {
        let is_smudge = s.tool == Tool::Smudge;
        let bounds: Vec<RectF> = dabs.iter().map(|d| d.bounds(s.tool)).collect();
        let mut union = RectF::NULL;
        for &b in &bounds {
            union = union.union(b);
        }
        union = union.intersection(self.doc.bounds());
        if union.is_empty() {
            return Ok(());
        }
        let affected = tile_keys_in_rect(union, self.doc.bounds());
        let lock = s.on_mask || s.before.doc.layers[&s.id].info.alpha_lock;

        let mut source: Option<G::Texture> = None;
        let mut scratch_origin = PointF::ZERO;
        let mut scratch_extent = [0.0f32; 4];
        let mut smudge_margin = 0.0f32;
        let mut filtered_color: Option<G::Texture> = None;
        let mut filter_strength = 0.0f32;
        let mut filter_scale = 1;

        if is_smudge {
            let radius = dabs[0].shape[2];
            // As the rings widen, sample a footprint around each tap so a thin
            // line cannot reappear as a series of isolated parallel copies.
            let fade = clamp_f32((radius - 8.0) / 16.0, 0.0, 1.0);
            filter_strength = fade * fade * (3.0 - 2.0 * fade);
            let sigma = radius * 0.13;
            // Keep the reduction grid finer than the blur at medium sizes.
            filter_scale = if sigma >= 8.0 {
                8
            } else if sigma >= 4.0 {
                4
            } else {
                2
            };
            let padding = if filter_strength > 0.0 {
                sigma * 2.5 + (filter_scale * 2) as f32
            } else {
                0.0
            };
            smudge_margin = radius * 0.75 + 3.0 + padding;
            let mut aligned = union.inset(-smudge_margin, -smudge_margin).integral();
            if filter_strength > 0.0 {
                let scale = filter_scale as f32;
                let x = (aligned.min_x() / scale).floor() * scale;
                let y = (aligned.min_y() / scale).floor() * scale;
                let x1 = (aligned.max_x() / scale).ceil() * scale;
                let y1 = (aligned.max_y() / scale).ceil() * scale;
                aligned = RectF::new(x, y, x1 - x, y1 - y);
            }
            let box_rect = aligned.intersection(self.doc.bounds());
            if box_rect.is_empty() {
                return Ok(());
            }
            let w = box_rect.width as u32;
            let h = box_rect.height as u32;
            scratch_extent = [w as f32, h as f32, 0.0, 0.0];
            let need_scratch = match &self.smudge_scratch {
                None => true,
                Some(t) => {
                    let (tw, th) = self.gpu.texture_dims(t);
                    tw < w || th < h
                }
            };
            if need_scratch {
                let aw = ((w + 31) / 32) * 32;
                let ah = ((h + 31) / 32) * 32;
                self.smudge_scratch = Some(self.gpu.alloc_texture(
                    aw,
                    ah,
                    GpuFormat::Rgba16Float,
                    false,
                )?);
            }
            let scratch = self.smudge_scratch.clone().unwrap();
            let box_keys = tile_keys_in_rect(box_rect, self.doc.bounds());
            for key in box_keys {
                let src_tile = self.smudge_tile(key, s, batch, false)?;
                let rect = box_rect.intersection(key.rect());
                if rect.is_empty() {
                    continue;
                }
                self.gpu.copy_texture(
                    batch,
                    &src_tile,
                    &scratch,
                    (
                        (rect.min_x() - key.rect().min_x()) as u32,
                        (rect.min_y() - key.rect().min_y()) as u32,
                    ),
                    (
                        (rect.min_x() - box_rect.min_x()) as u32,
                        (rect.min_y() - box_rect.min_y()) as u32,
                    ),
                    (rect.width as u32, rect.height as u32),
                );
            }
            scratch_origin = PointF::new(box_rect.min_x(), box_rect.min_y());
            if filter_strength > 0.0 {
                let (filt, fw, fh) =
                    self.filter_smudge_color(&scratch, scratch_extent, sigma, filter_scale, batch)?;
                filtered_color = Some(filt);
                scratch_extent[2] = fw;
                scratch_extent[3] = fh;
            }
            source = Some(scratch);
        }

        let empty = self.gpu.empty_tile();
        let (sel_tex, sel_map) = self.selection_binding();
        for key in affected {
            let mut local = Vec::new();
            let mut box_rect = RectF::NULL;
            for (&d, &db) in dabs.iter().zip(bounds.iter()) {
                if db.intersects(key.rect()) {
                    local.push(d);
                    box_rect = box_rect.union(db);
                }
            }
            box_rect = box_rect
                .intersection(key.rect())
                .intersection(self.doc.bounds());
            if let Some(sel) = &self.mask {
                box_rect = box_rect.intersection(sel.bounds);
            }
            if box_rect.is_empty() || local.is_empty() {
                continue;
            }
            let old = s
                .before
                .doc
                .layers
                .get(&s.id)
                .and_then(|l| l.plane_tile(s.on_mask, key))
                .cloned();
            if is_smudge {
                if self
                    .doc
                    .layers
                    .get(&s.id)
                    .and_then(|l| l.plane_tile(s.on_mask, key))
                    .is_none()
                {
                    if lock {
                        continue;
                    }
                    let reach = tile_keys_in_rect(
                        box_rect.inset(-smudge_margin, -smudge_margin),
                        self.doc.bounds(),
                    );
                    let any_neighbor = reach
                        .iter()
                        .any(|k| self.doc.layers[&s.id].tiles.contains_key(k));
                    if !any_neighbor {
                        continue;
                    }
                }
            } else if (lock || s.tool == Tool::Eraser) && old.is_none() {
                continue;
            }

            let (dst, coverage) = if preview.is_some() {
                let (dst, cov) = self.prediction_tile(s, key, batch)?;
                (dst, Some(cov))
            } else {
                let layer_tile = self.prepare_stroke_tile(s, key, batch)?;
                if is_smudge {
                    (self.smudge_tile(key, s, batch, true)?, None)
                } else {
                    use std::collections::hash_map::Entry;
                    let coverage = match s.coverage.entry(key) {
                        Entry::Occupied(entry) => entry.into_mut(),
                        Entry::Vacant(entry) => {
                            let cov = self.gpu.alloc_texture(TILE_SIDE as u32, TILE_SIDE as u32, GpuFormat::R16Float, false)?;
                            self.gpu.fill_tex(batch, &cov, [0.0; 4]);
                            entry.insert(cov)
                        }
                    };
                    (layer_tile, Some(coverage.clone()))
                }
            };
            let r = box_rect.offset(-key.rect().min_x(), -key.rect().min_y());
            if is_smudge {
                smudge_regions
                    .entry(key)
                    .and_modify(|e| *e = e.union(r))
                    .or_insert(r);
            }
            let area = RegionGpu::new(r, key, scratch_origin);
            let grain = s.profile.grain;
            let pressure_opacity =
                matches!(s.tool, Tool::Brush | Tool::Eraser) && s.profile.pressure_opacity_enabled;
            let flags = PaintGpu::flags(lock, !s.on_mask && s.tool == Tool::Eraser, s.settings.pigment)
                | if pressure_opacity { 8 } else { 0 };
            let params = PaintGpu {
                color: if is_smudge {
                    scratch_extent
                } else {
                    s.settings.color.to_vec4()
                },
                controls: [
                    s.settings.opacity,
                    if s.settings.axis_lock {
                        0.0
                    } else {
                        s.settings.drag * 0.32
                    },
                    if is_smudge {
                        filter_scale as f32
                    } else {
                        s.profile.hardness
                    },
                    filter_strength,
                ],
                flags: [
                    s.profile.tip_shape as u32,
                    local.len() as u32,
                    if self.mask.is_some() { 1 } else { 0 },
                    flags,
                ],
                grain: [grain.intensity, 1.0 / clamp_f32(grain.size, 1.0, 4.0), 0.0, 0.0],
            };
            if is_smudge {
                let src = source.as_ref().unwrap();
                let filt = filtered_color.as_ref().unwrap_or(src);
                self.gpu.dispatch_smudge(
                    batch,
                    &dst,
                    src,
                    &sel_tex,
                    filt,
                    sel_map,
                    &area,
                    &params,
                    &local[0],
                );
            } else if let Some(cov) = &coverage {
                let orig = old.as_ref().unwrap_or(&empty);
                self.gpu.dispatch_paint(
                    batch,
                    &dst,
                    orig,
                    cov,
                    &sel_tex,
                    sel_map,
                    &area,
                    &params,
                    &local,
                );
            }
            if let Some(tiles) = preview.as_deref_mut() {
                let tile = self.compose_prediction(s, key, &dst, batch, tiles.len())?;
                tiles.push((key, tile));
            } else {
                self.dirty.insert(key);
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Willow (柳叶笔)
    // -------------------------------------------------------------------------

    pub fn begin_willow(
        &mut self,
        start: PointF,
        zoom: f32,
        color: InkColor,
        opacity: f32,
        mode: WillowMode,
        pigment: bool,
    ) -> InkResult<bool> {
        self.end_stroke()?;
        if self.floating.is_some() {
            return Ok(false);
        }
        let active = self.doc.active;
        let Some(layer) = self.doc.layers.get(&active) else {
            return Ok(false);
        };
        if (layer.info.kind != LayerKind::Paint && !self.doc.editing_mask())
            || !self.doc.is_visible(active)
        {
            self.push_message("请选择可见的绘画图层");
            return Ok(false);
        }
        if !self.doc.editing_mask() && layer.info.alpha_lock && mode == WillowMode::Erase {
            self.push_message("图层已锁定透明像素");
            return Ok(false);
        }
        if opacity <= 0.0 {
            return Ok(false);
        }
        let alpha_lock = layer.info.alpha_lock;
        self.end_opacity_adjustment();
        let w = WillowStroke::new(
            active,
            self.doc.revision,
            self.current_selection_id(),
            self.doc.editing_mask(),
            alpha_lock,
            self.doc.bounds(),
            self.mask.as_ref().map(|m| m.bounds),
            start,
            zoom,
            color,
            opacity,
            mode,
            pigment,
        );
        self.willow = Some(w);
        self.mark_canvas_dirty();
        Ok(true)
    }

    pub fn append_willow(&mut self, points: &[PointF]) {
        if let Some(w) = &mut self.willow {
            for &p in points {
                w.append(p);
            }
            self.mark_canvas_dirty();
        }
    }

    pub fn cancel_willow(&mut self) {
        if self.willow.take().is_some() {
            self.mark_canvas_dirty();
        }
    }

    pub fn finish_willow(&mut self) -> InkResult<()> {
        let Some(mut stroke) = self.willow.take() else {
            return Ok(());
        };
        if !stroke.is_current(
            self.doc.editing_mask(),
            self.doc.active,
            self.doc.revision,
            self.current_selection_id(),
        ) {
            self.mark_canvas_dirty();
            return Ok(());
        }
        let mut batch = self.gpu.begin_batch()?;
        self.render_willow_into(&mut stroke, &mut batch, None)?;
        self.gpu.submit_batch(batch)?;
        if stroke.tiles.is_empty() {
            self.mark_canvas_dirty();
            return Ok(());
        }
        let before = self.snapshot();
        let count = stroke.tiles.len();
        for (key, tile) in stroke.tiles {
            if let Some(layer) = self.doc.layers.get_mut(&stroke.layer) {
                layer.set_plane_tile(stroke.on_mask, key, Some(tile));
            }
            self.dirty.insert(key);
        }
        if let Some(layer) = self.doc.layers.get_mut(&stroke.layer) {
            layer.content_id = Uuid::new_v4();
        }
        let label = if stroke.mode == WillowMode::Erase {
            "柳叶擦除"
        } else {
            "柳叶铺色"
        };
        self.record(before, label, count * TILE_BYTES, true)?;
        self.mark_canvas_dirty();
        Ok(())
    }

    fn render_willow_into(
        &mut self,
        stroke: &mut WillowStroke<G::Texture>,
        batch: &mut G::Batch,
        viewport: Option<RectF>,
    ) -> InkResult<()> {
        let updating = stroke.take_pending(viewport);
        if updating.is_empty() {
            return Ok(());
        }
        for key in updating {
            let orig = self
                .doc
                .layers
                .get(&stroke.layer)
                .and_then(|l| l.plane_tile(stroke.on_mask, key))
                .cloned();
            let rendered = stroke.render_tile(
                key,
                orig.as_ref(),
                self.mask.as_ref(),
                self.gpu.as_ref(),
                batch,
            )?;
            if let Some(result) = rendered {
                if viewport.is_some() && !(stroke.on_mask && self.solo_mask) {
                    let merged = match stroke.display_tiles.get(&key) {
                        Some(existing) => existing.clone(),
                        None => self.gpu.alloc_tile()?,
                    };
                    self.gpu.fill_tex(batch, &merged, [0.0; 4]);
                    self.scratch_index = 0;
                    let roots = self.doc.roots.clone();
                    self.compose(&roots, key, batch, &merged, Some((stroke.layer, &result)))?;
                    stroke.display_tiles.insert(key, merged);
                }
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Compositing Tree, Opacity Backdrop, Viewport-Prioritized Tile Cache
    // -------------------------------------------------------------------------

    pub(crate) fn temp_tile(&mut self) -> InkResult<G::Texture> {
        if self.scratch_index == self.scratch_tiles.len() {
            let t = self.gpu.alloc_tile()?;
            self.scratch_tiles.push(t);
        }
        let t = self.scratch_tiles[self.scratch_index].clone();
        self.scratch_index += 1;
        Ok(t)
    }

    pub(crate) fn composite_layer(
        &self,
        dst: &G::Texture,
        src: &G::Texture,
        info: &crate::types::LayerInfo,
        batch: &mut G::Batch,
        atop: bool,
    ) {
        let mode = match self.blend_preview {
            Some((lid, m)) if lid == info.id => m,
            _ => info.blend,
        };
        let params = [
            info.opacity,
            mode as i32 as f32,
            if atop { 1.0 } else { 0.0 },
            0.0,
        ];
        self.gpu.dispatch_composite(batch, dst, src, params);
    }

    pub fn preview_blend(&mut self, mode: Option<Blend>, id: Option<Uuid>) -> bool {
        let previous = self.blend_preview;
        self.blend_preview = match (id, mode) {
            (Some(lid), Some(m)) => {
                if self
                    .doc
                    .layers
                    .get(&lid)
                    .map(|l| l.info.blend != m)
                    .unwrap_or(false)
                {
                    Some((lid, m))
                } else {
                    None
                }
            }
            _ => None,
        };
        if previous == self.blend_preview {
            return false;
        }
        if let Some((lid, _)) = previous {
            self.invalidate_appearance(lid);
        }
        if let Some((lid, _)) = self.blend_preview {
            self.invalidate_appearance(lid);
        }
        true
    }

    pub(crate) fn content(
        &mut self,
        id: Uuid,
        key: TileKey,
        batch: &mut G::Batch,
        replacing: Option<(Uuid, &G::Texture)>,
    ) -> InkResult<Option<G::Texture>> {
        let Some(layer) = self.doc.layers.get(&id).cloned() else {
            return Ok(None);
        };
        if !layer.info.visible {
            return Ok(None);
        }
        let preview_is_mask = replacing.map(|(lid, _)| lid) == Some(id)
            && self.doc.editing_mask()
            && self.doc.active == id;
        let source = self.raw_content(
            &layer,
            key,
            batch,
            if preview_is_mask { None } else { replacing },
        )?;
        let Some(source) = source else {
            return Ok(None);
        };
        if let Some(mask) = &layer.layer_mask {
            if mask.enabled {
                let moved_mask = if self.doc.editing_mask() {
                    self.transformed_tile(id, key, batch)?
                } else {
                    None
                };
                let coverage = if preview_is_mask {
                    replacing.map(|(_, t)| t.clone())
                } else {
                    moved_mask.or_else(|| mask.tiles.get(&key).cloned())
                };
                if coverage.is_none() {
                    if mask.background == 255 {
                        return Ok(Some(source));
                    }
                    if mask.background == 0 {
                        return Ok(None);
                    }
                }
                let result = self.temp_tile()?;
                let cov_tex = coverage.as_ref().unwrap_or(&mask.base);
                self.gpu
                    .dispatch_apply_layer_mask(batch, &result, &source, cov_tex);
                return Ok(Some(result));
            }
        }
        Ok(Some(source))
    }

    fn raw_content(
        &mut self,
        layer: &crate::document::Layer<G::Texture>,
        key: TileKey,
        batch: &mut G::Batch,
        preview: Option<(Uuid, &G::Texture)>,
    ) -> InkResult<Option<G::Texture>> {
        let id = layer.info.id;
        match layer.info.kind {
            LayerKind::Paper => Ok(Some(self.gpu.paper_tile())),
            LayerKind::Paint => {
                if let Some((pid, tile)) = preview {
                    if pid == id {
                        return Ok(Some(tile.clone()));
                    }
                }
                if !self.doc.editing_mask() {
                    if let Some(tile) = self.transformed_tile(id, key, batch)? {
                        return Ok(Some(tile));
                    }
                }
                Ok(layer.tiles.get(&key).cloned())
            }
            LayerKind::Group => {
                let dest = self.temp_tile()?;
                self.gpu.fill_tex(batch, &dest, [0.0; 4]);
                self.compose(&layer.info.children, key, batch, &dest, preview)?;
                Ok(Some(dest))
            }
        }
    }

    pub(crate) fn transformed_tile(
        &mut self,
        id: Uuid,
        key: TileKey,
        batch: &mut G::Batch,
    ) -> InkResult<Option<G::Texture>> {
        let Some(f) = self.floating.clone() else {
            return Ok(None);
        };
        if f.id != id || f.transform.is_identity() || key.x < 0 || !f.affected_keys.contains(&key) {
            return Ok(None);
        }
        if let Some(tile) = self.transform_preview.get(&key) {
            if !self.stale_preview.contains(&key) {
                return Ok(Some(tile.clone()));
            }
        }
        let tile = match self.transform_preview.get(&key) {
            Some(t) => t.clone(),
            None => self.gpu.alloc_tile()?,
        };
        self.warp_tile(key, &f, batch, &tile);
        self.transform_preview.insert(key, tile.clone());
        self.stale_preview.remove(&key);
        Ok(Some(tile))
    }

    pub(crate) fn compose(
        &mut self,
        ids: &[Uuid],
        key: TileKey,
        batch: &mut G::Batch,
        dst: &G::Texture,
        replacing: Option<(Uuid, &G::Texture)>,
    ) -> InkResult<()> {
        let mut i = 0;
        while i < ids.len() {
            let base_id = ids[i];
            let Some(base) = self.doc.layers.get(&base_id).map(|l| l.info.clone()) else {
                i += 1;
                continue;
            };
            let mut end = i + 1;
            while end < ids.len()
                && self
                    .doc
                    .layers
                    .get(&ids[end])
                    .map(|l| l.info.clipped)
                    .unwrap_or(false)
            {
                end += 1;
            }
            let mark = self.scratch_index;
            if !base.clipped {
                if let Some(src) = self.content(base_id, key, batch, replacing)? {
                    if end == i + 1 {
                        self.composite_layer(dst, &src, &base, batch, false);
                    } else {
                        let combined = self.temp_tile()?;
                        self.gpu.copy_full_tile(batch, &src, &combined);
                        self.compose_clips(&ids[i + 1..end], key, batch, &combined, replacing)?;
                        self.composite_layer(dst, &combined, &base, batch, false);
                    }
                }
            }
            self.scratch_index = mark;
            i = end;
        }
        Ok(())
    }

    pub(crate) fn compose_clips(
        &mut self,
        ids: &[Uuid],
        key: TileKey,
        batch: &mut G::Batch,
        dst: &G::Texture,
        replacing: Option<(Uuid, &G::Texture)>,
    ) -> InkResult<()> {
        for &id in ids {
            let mark = self.scratch_index;
            if let Some(source) = self.content(id, key, batch, replacing)? {
                let info = self.doc.layers[&id].info.clone();
                self.composite_layer(dst, &source, &info, batch, true);
            }
            self.scratch_index = mark;
        }
        Ok(())
    }

    pub fn update_ground(&mut self, batch: &mut G::Batch) -> InkResult<()> {
        if self.ground.is_none() {
            let g = self.gpu.alloc_tile()?;
            self.gpu.fill_tex(batch, &g, [0.0; 4]);
            self.scratch_index = 0;
            let roots = self.doc.roots.clone();
            self.compose(&roots, TileKey::new(-1, -1), batch, &g, None)?;
            self.ground = Some(g);
        }
        Ok(())
    }

    pub fn begin_opacity_drag(&mut self, id: Uuid) -> InkResult<()> {
        if !self.doc.layers.contains_key(&id) {
            return Err(InkError::NotFound("图层不存在".into()));
        }
        self.end_stroke()?;
        if self.floating.is_some() {
            self.apply_transform()?;
        }
        self.opacity_drag_before = Some((id, self.snapshot()));
        self.begin_opacity_adjustment(id);
        Ok(())
    }

    pub fn end_opacity_drag(&mut self, commit: bool) -> InkResult<()> {
        self.end_opacity_adjustment();
        let Some((id, before)) = self.opacity_drag_before.take() else {
            return Ok(());
        };
        if !commit {
            self.restore(before);
            return Ok(());
        }
        let old_op = before.doc.layers.get(&id).map(|l| l.info.opacity);
        let new_op = self.doc.layers.get(&id).map(|l| l.info.opacity);
        if old_op != new_op {
            self.record(before, "调整不透明度", 0, true)?;
        }
        Ok(())
    }

    pub fn begin_opacity_adjustment(&mut self, id: Uuid) {
        self.opacity_backdrop = None;
        if self.floating.is_some() || self.blend_preview.is_some() {
            return;
        }
        let Some(mut index) = self.doc.roots.iter().position(|&x| x == id) else {
            return;
        };
        while index > 0
            && self
                .doc
                .layers
                .get(&self.doc.roots[index])
                .map(|l| l.info.clipped)
                .unwrap_or(false)
        {
            index -= 1;
        }
        if index < 3 {
            return;
        }
        self.opacity_backdrop = Some(OpacityBackdrop {
            layer: id,
            below: self.doc.roots[..index].to_vec(),
            above: self.doc.roots[index..].to_vec(),
            tiles: HashMap::new(),
        });
    }

    pub fn end_opacity_adjustment(&mut self) {
        self.opacity_backdrop = None;
    }

    pub fn compose_tile(
        &mut self,
        key: TileKey,
        dst: &G::Texture,
        batch: &mut G::Batch,
    ) -> InkResult<()> {
        let backdrop_plan = self.opacity_backdrop.as_ref().map(|b| {
            let max_tiles = (self.gpu.opacity_backdrop_budget_bytes()
                / self.gpu.texture_allocated_bytes(&self.gpu.empty_tile()).max(1))
            .max(1);
            (
                b.tiles.get(&key).cloned(),
                b.below.clone(),
                b.above.clone(),
                b.tiles.len() < max_tiles,
            )
        });

        if let Some((cached_base, below, above, can_cache)) = backdrop_plan {
            let base = if let Some(b) = cached_base {
                Some(b)
            } else if can_cache {
                let tex = self.gpu.alloc_tile()?;
                self.gpu.fill_tex(batch, &tex, [0.0; 4]);
                self.scratch_index = 0;
                self.compose(&below, key, batch, &tex, None)?;
                if let Some(ob) = &mut self.opacity_backdrop {
                    ob.tiles.insert(key, tex.clone());
                }
                Some(tex)
            } else {
                None
            };
            if let Some(base) = base {
                self.gpu.copy_full_tile(batch, &base, dst);
                self.scratch_index = 0;
                self.compose(&above, key, batch, dst, None)?;
                return Ok(());
            }
        }
        self.gpu.fill_tex(batch, dst, [0.0; 4]);
        self.scratch_index = 0;
        let roots = self.doc.roots.clone();
        self.compose(&roots, key, batch, dst, None)
    }

    fn writable_cached_tile(&mut self, key: TileKey) -> InkResult<G::Texture> {
        if !self.shared_cache_keys.remove(&key) {
            if let Some(existing) = self.cache.get(&key) {
                return Ok(existing.clone());
            }
        }
        let tile = self.gpu.alloc_tile()?;
        self.cache.insert(key, tile.clone());
        Ok(tile)
    }

    pub fn update_cache(
        &mut self,
        batch: &mut G::Batch,
        viewport: Option<RectF>,
    ) -> InkResult<()> {
        self.update_ground(batch)?;
        if let Some(vp) = viewport {
            if self.last_cache_viewport != Some(vp) {
                let nearby = vp.inset(-(TILE_SIDE as f32), -(TILE_SIDE as f32));
                let evict: Vec<TileKey> = self
                    .cache
                    .keys()
                    .copied()
                    .filter(|k| !nearby.intersects(k.rect()))
                    .collect();
                for k in evict {
                    self.cache.remove(&k);
                    self.shared_cache_keys.remove(&k);
                    self.dirty.insert(k);
                }
            }
        }
        self.last_cache_viewport = viewport;

        let needed: Vec<TileKey> = match viewport {
            Some(vp) => self
                .dirty
                .iter()
                .copied()
                .filter(|k| vp.intersects(k.rect()))
                .collect(),
            None => self.dirty.iter().copied().collect(),
        };

        let compare_tiles = needed.len() >= 8
            && self.doc.layers.len().saturating_mul(needed.len()) <= 65_536
            && self.floating.is_none();

        let paint_layer_ids: Vec<Uuid> = if compare_tiles {
            self.doc
                .layers
                .values()
                .filter(|l| l.info.kind == LayerKind::Paint)
                .map(|l| l.info.id)
                .collect()
        } else {
            Vec::new()
        };
        let mask_layer_ids: Vec<Uuid> = if compare_tiles {
            self.doc
                .layers
                .values()
                .filter(|l| l.layer_mask.as_ref().map(|m| m.enabled).unwrap_or(false))
                .map(|l| l.info.id)
                .collect()
        } else {
            Vec::new()
        };

        let mut representative: HashMap<Vec<Option<u64>>, TileKey> = HashMap::new();
        for &key in &needed {
            if compare_tiles {
                let mut sig = Vec::with_capacity(paint_layer_ids.len() + mask_layer_ids.len());
                for &lid in &paint_layer_ids {
                    sig.push(
                        self.doc.layers[&lid]
                            .tiles
                            .get(&key)
                            .map(|t| self.gpu.texture_id(t)),
                    );
                }
                for &lid in &mask_layer_ids {
                    sig.push(
                        self.doc.layers[&lid]
                            .layer_mask
                            .as_ref()
                            .and_then(|m| m.tiles.get(&key))
                            .map(|t| self.gpu.texture_id(t)),
                    );
                }
                if let Some(&first) = representative.get(&sig) {
                    if let Some(tile) = self.cache.get(&first).cloned() {
                        self.cache.insert(key, tile);
                        self.shared_cache_keys.insert(first);
                        self.shared_cache_keys.insert(key);
                        continue;
                    }
                }
                representative.insert(sig, key);
            }
            let dst = self.writable_cached_tile(key)?;
            self.compose_tile(key, &dst, batch)?;
        }
        for key in needed {
            self.dirty.remove(&key);
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Presentation & Offscreen Viewport Render (G-Sync-Safe Dirty-Only)
    // -------------------------------------------------------------------------

    fn build_present_frame(
        &mut self,
        batch: &mut G::Batch,
        width_px: u32,
        height_px: u32,
    ) -> InkResult<(G::Texture, Option<HashMap<TileKey, G::Texture>>)> {
        let view_w = (width_px as f32) / self.viewport.dpi_scale_x.max(0.5);
        let view_h = (height_px as f32) / self.viewport.dpi_scale_y.max(0.5);
        let view_rect = RectF::new(0.0, 0.0, view_w, view_h);
        let doc_viewport = view_rect.applying(&self.viewport.view_to_doc());

        if self.solo_mask && self.doc.editing_mask() {
            if let Some(mask) = self
                .doc
                .layers
                .get(&self.doc.active)
                .and_then(|l| l.layer_mask.clone())
            {
                let bg = mask.base.clone();
                if let Some(mut willow) = self.willow.take() {
                    if willow.is_current(
                        self.doc.editing_mask(),
                        self.doc.active,
                        self.doc.revision,
                        self.current_selection_id(),
                    ) {
                        self.render_willow_into(&mut willow, batch, Some(doc_viewport))?;
                        let mut tiles = mask.tiles.clone();
                        for (k, t) in &willow.tiles {
                            tiles.insert(*k, t.clone());
                        }
                        self.willow = Some(willow);
                        return Ok((bg, Some(tiles)));
                    }
                    self.willow = Some(willow);
                }
                if let Some(floating) = self.floating.clone() {
                    let mut preview = mask.tiles.clone();
                    for &key in &floating.affected_keys {
                        if key.rect().intersects(doc_viewport) {
                            if let Some(tile) = self.transformed_tile(floating.id, key, batch)? {
                                preview.insert(key, tile);
                            }
                        }
                    }
                    return Ok((bg, Some(preview)));
                }
                return Ok((bg, Some(mask.tiles)));
            }
        }

        self.update_cache(batch, Some(doc_viewport))?;
        let bg = self.ground.clone().unwrap();
        let mut tiles = None;
        if let Some(mut willow) = self.willow.take() {
            if willow.is_current(
                self.doc.editing_mask(),
                self.doc.active,
                self.doc.revision,
                self.current_selection_id(),
            ) {
                self.render_willow_into(&mut willow, batch, Some(doc_viewport))?;
                let mut preview = self.cache.clone();
                preview.extend(willow.display_tiles.iter().map(|(k, t)| (*k, t.clone())));
                tiles = Some(preview);
            }
            self.willow = Some(willow);
        }
        Ok((bg, tiles))
    }

    pub fn present_if_dirty(&mut self) -> InkResult<bool> {
        if !self.canvas_dirty.swap(false, Ordering::AcqRel) {
            return Ok(false);
        }
        let Some((w, h)) = self.gpu.swap_chain_size() else {
            return Ok(false);
        };
        if w == 0 || h == 0 {
            return Ok(false);
        }
        match self.gpu.frame_ready() {
            Ok(true) => {}
            result => {
                self.mark_canvas_dirty();
                return result;
            }
        }
        let result = self.with_present_frame(w, h, true, |gpu, batch, frame| gpu.present_frame(batch, frame));
        if !matches!(result, Ok(true)) {
            self.invalidate();
        }
        result
    }

    pub fn render_to_rgba(&mut self, width_px: u32, height_px: u32) -> InkResult<Vec<u8>> {
        if width_px == 0 || height_px == 0 {
            return Err(InkError::InvalidArg("渲染目标尺寸必须大于 0".into()));
        }
        self.with_present_frame(width_px, height_px, false, |gpu, batch, frame| {
            gpu.render_offscreen_rgba(batch, width_px, height_px, frame)
        })
    }

    pub(crate) fn with_present_frame<R>(
        &mut self,
        width_px: u32,
        height_px: u32,
        show_prediction: bool,
        draw: impl FnOnce(&G, G::Batch, &PresentFrameDesc<'_, G::Texture>) -> InkResult<R>,
    ) -> InkResult<R> {
        let mut batch = self.gpu.begin_batch()?;
        let (ground, preview_tiles) = self.build_present_frame(&mut batch, width_px, height_px)?;
        let predicted = if show_prediction { self.render_prediction(&mut batch)? } else { Vec::new() };
        let tiles_map = preview_tiles.as_ref().unwrap_or(&self.cache);
        let xf = self.viewport.doc_to_view();
        let view_rect = RectF::new(
            0.0,
            0.0,
            (width_px as f32) / self.viewport.dpi_scale_x.max(0.5),
            (height_px as f32) / self.viewport.dpi_scale_y.max(0.5),
        );
        let mut draw_tiles = Vec::with_capacity(tiles_map.len());
        for (key, tex) in tiles_map.iter()
            .filter(|(key, _)| !predicted.iter().any(|(k, _)| k == *key))
            .chain(predicted.iter().map(|(k, t)| (k, t)))
        {
            let area = key.rect().intersection(self.doc.bounds());
            if area.is_empty() || !area.applying(&xf).intersects(view_rect) {
                continue;
            }
            let uv = [
                0.0,
                0.0,
                area.width / (TILE_SIDE as f32),
                area.height / (TILE_SIDE as f32),
            ];
            draw_tiles.push((area, uv, tex));
        }
        let selection = self.wand_preview.as_ref().or(self.mask.as_ref()).and_then(|m| {
            if m.bounds.is_empty() {
                None
            } else {
                Some(SelectionOverlayDesc {
                    texture: &m.texture,
                    bounds: m.bounds,
                    mapping: m.texture_mapping(),
                    doc_size: [m.width, m.height],
                    ants_phase: self.viewport.ants_phase,
                })
            }
        });
        let frame = PresentFrameDesc {
            doc_bounds: self.doc.bounds(),
            color_space: if self.solo_mask && self.doc.editing_mask() { CanvasColorSpace::SRgb } else { self.doc.color_space },
            viewport: self.viewport,
            ground: &ground,
            tiles: draw_tiles,
            selection,
        };
        draw(&self.gpu, batch, &frame)
    }

    // -------------------------------------------------------------------------
    // Full / Banded Merged Pixel Readback & Eyedropper Sampling
    // -------------------------------------------------------------------------

    fn read_merged_background(&mut self) -> InkResult<[u8; 4]> {
        let mut batch = self.gpu.begin_batch()?;
        self.update_ground(&mut batch)?;
        self.gpu.submit_and_wait(batch)?;
        let g = self.ground.as_ref().unwrap();
        self.gpu.readback_pixel_rgba8(g, 0, 0)
    }

    fn read_merged_row(
        &mut self,
        tile_y: i32,
        band: &mut [u8],
        background: [u8; 4],
        work_tiles: &mut Vec<G::Texture>,
    ) -> InkResult<()> {
        for px in band.chunks_exact_mut(4) {
            px.copy_from_slice(&background);
        }
        let doc_w = self.doc.width;
        let doc_h = self.doc.height;
        let columns = (doc_w + TILE_SIDE - 1) / TILE_SIDE;
        let row_bytes = (doc_w as usize) * 4;

        let mut start = 0;
        while start < columns {
            let end = (start + 8).min(columns);
            let mut batch: Option<G::Batch> = None;
            let mut pending: Vec<(i32, G::Texture)> = Vec::new();
            let mut work_index = 0usize;

            for x in start..end {
                let key = TileKey::new(x, tile_y);
                if !self.dirty.contains(&key) {
                    if let Some(cached) = self.cache.get(&key) {
                        let w = (doc_w - x * TILE_SIDE).min(TILE_SIDE) as u32;
                        let h = (doc_h - tile_y * TILE_SIDE).min(TILE_SIDE) as u32;
                        let off = (x * TILE_SIDE * 4) as usize;
                        self.gpu
                            .readback_rgba8(cached, 0, 0, w, h, &mut band[off..], row_bytes)?;
                    }
                    continue;
                }
                let tile = if self.cache.contains_key(&key) {
                    self.writable_cached_tile(key)?
                } else {
                    if work_index == work_tiles.len() {
                        work_tiles.push(self.gpu.alloc_tile()?);
                    }
                    let t = work_tiles[work_index].clone();
                    work_index += 1;
                    t
                };
                if batch.is_none() {
                    batch = Some(self.gpu.begin_batch()?);
                }
                self.compose_tile(key, &tile, batch.as_mut().unwrap())?;
                pending.push((x, tile));
            }
            if let Some(b) = batch {
                self.gpu.submit_and_wait(b)?;
                for (x, tile) in pending {
                    let w = (doc_w - x * TILE_SIDE).min(TILE_SIDE) as u32;
                    let h = (doc_h - tile_y * TILE_SIDE).min(TILE_SIDE) as u32;
                    let off = (x * TILE_SIDE * 4) as usize;
                    self.gpu
                        .readback_rgba8(&tile, 0, 0, w, h, &mut band[off..], row_bytes)?;
                    let key = TileKey::new(x, tile_y);
                    if self.cache.contains_key(&key) {
                        self.dirty.remove(&key);
                    }
                }
            }
            start = end;
        }
        Ok(())
    }

    pub fn read_merged_pixels(&mut self) -> InkResult<Vec<u8>> {
        let w = self.doc.width as usize;
        let h = self.doc.height as usize;
        let mut bytes = vec![0u8; w * h * 4];
        let background = self.read_merged_background()?;
        let mut work_tiles = Vec::new();
        let mut y = 0i32;
        while y < self.doc.height {
            let rows = (self.doc.height - y).min(TILE_SIDE) as usize;
            let start = (y as usize) * w * 4;
            let end = start + rows * w * 4;
            self.read_merged_row(
                y / TILE_SIDE,
                &mut bytes[start..end],
                background,
                &mut work_tiles,
            )?;
            y += TILE_SIDE;
        }
        Ok(bytes)
    }

    pub fn for_each_merged_band<F>(&mut self, mut consume: F) -> InkResult<()>
    where
        F: FnMut(&[u8], u32) -> InkResult<()>,
    {
        let background = self.read_merged_background()?;
        let mut work_tiles = Vec::new();
        let row_bytes = (self.doc.width as usize) * 4;
        let max_rows = (self.doc.height.min(TILE_SIDE)) as usize;
        let mut band = vec![0u8; row_bytes * max_rows];
        let mut y = 0i32;
        while y < self.doc.height {
            let rows = (self.doc.height - y).min(TILE_SIDE) as usize;
            let count = rows * row_bytes;
            self.read_merged_row(
                y / TILE_SIDE,
                &mut band[..count],
                background,
                &mut work_tiles,
            )?;
            consume(&band[..count], rows as u32)?;
            y += TILE_SIDE;
        }
        Ok(())
    }

    pub fn sample_color(
        &mut self,
        point: PointF,
        sample_mask_if_editing: bool,
    ) -> InkResult<Option<InkColor>> {
        if !self.doc.bounds().contains_point(point) {
            return Ok(None);
        }
        if sample_mask_if_editing && self.doc.editing_mask() {
            return self.sample_layer_mask(point);
        }
        let x = point.x as i32;
        let y = point.y as i32;
        let key = TileKey::new(x / TILE_SIDE, y / TILE_SIDE);
        let mut batch = self.gpu.begin_batch()?;
        self.update_ground(&mut batch)?;
        let tile = if self.dirty.remove(&key) {
            let dst = self.writable_cached_tile(key)?;
            self.compose_tile(key, &dst, &mut batch)?;
            dst
        } else {
            self.cache
                .get(&key)
                .cloned()
                .unwrap_or_else(|| self.ground.clone().unwrap())
        };
        self.gpu.submit_and_wait(batch)?;
        let c = self
            .gpu
            .readback_pixel_rgba8(&tile, (x % TILE_SIDE) as u32, (y % TILE_SIDE) as u32)?;
        if c[3] == 0 {
            return Ok(None);
        }
        let a = c[3] as f32;
        Ok(Some(InkColor::new(
            (c[0] as f32) / a,
            (c[1] as f32) / a,
            (c[2] as f32) / a,
        )))
    }

    // -------------------------------------------------------------------------
    // GPU 512px Cover Thumbnail, Layer Thumbnail, & Brush Stroke Preview
    // -------------------------------------------------------------------------

    /// Exact port of `DocumentPreview.swift`.
    pub fn document_preview(&mut self, max_side: u32) -> InkResult<(Vec<u8>, u32, u32)> {
        let max_side = max_side.max(1);
        let dw = self.doc.width as f64;
        let dh = self.doc.height as f64;
        let scale = (max_side as f64 / dw.max(dh)).min(1.0);
        let width = ((dw * scale).round() as u32).max(1);
        let height = ((dh * scale).round() as u32).max(1);
        let sums = self
            .gpu
            .alloc_texture(width, height, GpuFormat::Rgba32Float, false)?;
        let result = self
            .gpu
            .alloc_texture(width, height, GpuFormat::Rgba8Unorm, false)?;

        let mut batch = self.gpu.begin_batch()?;
        self.update_ground(&mut batch)?;
        let ground = self.ground.clone().unwrap();
        self.gpu
            .dispatch_thumbnail_ground(&mut batch, &sums, &ground, width, height);

        let mut scratch: Option<G::Texture> = None;
        let pixel_scale = [
            (self.doc.width as f32) / (width as f32),
            (self.doc.height as f32) / (height as f32),
        ];
        let all_keys: HashSet<TileKey> = self
            .dirty
            .iter()
            .copied()
            .chain(self.cache.keys().copied())
            .collect();
        for key in all_keys {
            let tile = if let Some(cached) = self.cache.get(&key) {
                if !self.dirty.contains(&key) {
                    cached.clone()
                } else {
                    if scratch.is_none() {
                        scratch = Some(self.gpu.alloc_tile()?);
                    }
                    let t = scratch.clone().unwrap();
                    self.compose_tile(key, &t, &mut batch)?;
                    t
                }
            } else {
                if scratch.is_none() {
                    scratch = Some(self.gpu.alloc_tile()?);
                }
                let t = scratch.clone().unwrap();
                self.compose_tile(key, &t, &mut batch)?;
                t
            };
            let x = (key.x * TILE_SIDE) as u32;
            let y = (key.y * TILE_SIDE) as u32;
            let doc_wu = self.doc.width as u32;
            let doc_hu = self.doc.height as u32;
            let left = x * width / doc_wu;
            let top = y * height / doc_hu;
            let right = width.min(((x + TILE_SIDE as u32) * width + doc_wu - 1) / doc_wu);
            let bottom = height.min(((y + TILE_SIDE as u32) * height + doc_hu - 1) / doc_hu);
            if right > left && bottom > top {
                self.gpu.dispatch_thumbnail_tile(
                    &mut batch,
                    &sums,
                    &tile,
                    &ground,
                    [x, y, left, top],
                    pixel_scale,
                    right - left,
                    bottom - top,
                );
            }
        }
        self.gpu
            .dispatch_thumbnail_resolve(&mut batch, &result, &sums, width, height);
        self.gpu.submit_and_wait(batch)?;

        let mut bytes = vec![0u8; (width as usize) * (height as usize) * 4];
        self.gpu.readback_rgba8(
            &result,
            0,
            0,
            width,
            height,
            &mut bytes,
            (width as usize) * 4,
        )?;
        Ok((bytes, width, height))
    }

    /// Exact port of `LayerThumbnail.swift`.
    pub fn render_layer_thumbnail(
        &mut self,
        id: Uuid,
        is_mask: bool,
        size_px: u32,
    ) -> InkResult<(Vec<u8>, u32, u32)> {
        let Some(layer) = self.doc.layers.get(&id).cloned() else {
            return Err(InkError::NotFound("图层不存在".into()));
        };
        let side = size_px.clamp(8, 512);
        let dw = self.doc.width as f32;
        let dh = self.doc.height as f32;
        let scale = ((side as f32) / dw).min((side as f32) / dh);
        let area = RectF::new(
            ((side as f32) - dw * scale) * 0.5,
            ((side as f32) - dh * scale) * 0.5,
            dw * scale,
            dh * scale,
        );

        let mut batch = self.gpu.begin_batch()?;
        let mut base: Option<G::Texture> = None;
        let mut list: HashMap<TileKey, G::Texture> = HashMap::new();

        if is_mask {
            if let Some(plane) = &layer.layer_mask {
                base = Some(plane.base.clone());
                list = plane.tiles.clone();
            }
        } else {
            match layer.info.kind {
                LayerKind::Paper => {
                    base = Some(self.gpu.paper_tile());
                }
                LayerKind::Paint => {
                    list = layer.tiles.clone();
                }
                LayerKind::Group => {
                    let bg = self.gpu.alloc_tile()?;
                    self.gpu.fill_tex(&mut batch, &bg, [0.0; 4]);
                    self.scratch_index = 0;
                    self.compose(
                        &layer.info.children,
                        TileKey::new(-1, -1),
                        &mut batch,
                        &bg,
                        None,
                    )?;
                    base = Some(bg);
                    let mut set = HashSet::new();
                    for &child in &layer.info.children {
                        for desc in self.doc.descendants(child) {
                            if let Some(dl) = self.doc.layers.get(&desc) {
                                set.extend(dl.occupied_keys());
                            }
                        }
                    }
                    for key in set {
                        let t = self.gpu.alloc_tile()?;
                        self.gpu.fill_tex(&mut batch, &t, [0.0; 4]);
                        self.scratch_index = 0;
                        self.compose(&layer.info.children, key, &mut batch, &t, None)?;
                        list.insert(key, t);
                    }
                }
            }
        }

        let mut draw_tiles = Vec::with_capacity(list.len());
        for (key, tex) in &list {
            let r = key.rect().intersection(self.doc.bounds());
            if r.is_empty() {
                continue;
            }
            let box_rect = RectF::new(
                area.min_x() + r.min_x() * scale,
                area.min_y() + r.min_y() * scale,
                r.width * scale,
                r.height * scale,
            );
            let uv = [0.0, 0.0, r.width / 256.0, r.height / 256.0];
            draw_tiles.push((box_rect, uv, tex));
        }

        let bytes = self.gpu.render_layer_thumbnail(
            batch,
            base.as_ref().map(|b| (area, b)),
            &draw_tiles,
            side,
        )?;
        Ok((bytes, side, side))
    }

    /// Exact port of `BrushPreview.swift` (real GPU stroke preview on transparent canvas).
    pub fn render_brush_preview(
        gpu: Arc<G>,
        settings: &BrushSettings,
        width: u32,
        height: u32,
        stroke_color: InkColor,
    ) -> InkResult<(Vec<u8>, u32, u32)> {
        if width < 24 || height < 12 {
            return Err(InkError::InvalidArg("笔刷预览尺寸过小".into()));
        }
        let mut engine = Engine::new_with_spec(
            gpu.clone(),
            width,
            height,
            144,
            CanvasColorSpace::SRgb,
            false,
        )?;
        let key = BrushPreviewKey::new(settings, height);
        let mut set = settings.clone();
        set.size = key.size;
        set.color = stroke_color;
        set.pigment = false;
        set.opacity = key.opacity;

        let mut sampler = StrokeSampler::new(set.clone(), Tool::Brush);
        engine.begin_stroke(set.clone(), Tool::Brush, Some(0xb439_4d17))?;

        let w = width as f64;
        let h = height as f64;
        let tilt = if set.profile().tilt_enabled
            && set.profile().tip_shape != crate::types::BrushTipShape::Bristle
        {
            [0.45f32, 0.25f32]
        } else {
            [0.0f32, 0.0f32]
        };
        let duration = if set.brush == crate::types::BrushFamily::Air {
            3.7
        } else {
            0.6
        };
        let mut dabs = Vec::new();
        for i in 0..=90 {
            let t = (i as f64) / 90.0;
            let amp = (t * std::f64::consts::PI).sin();
            let s = Sample {
                point: PointF::new(
                    (10.0 + t * (w - 20.0)) as f32,
                    (h * 0.52 - (h * 0.16) * (t * std::f64::consts::PI * 2.0 - 0.25).sin() * amp)
                        as f32,
                ),
                pressure: (0.10 + 0.9 * amp.powf(0.62)) as f32,
                tilt,
                time: t * duration,
                roll: 0.0,
                is_eraser: false,
            };
            dabs.extend(sampler.input(s));
        }
        dabs.extend(sampler.finish());
        engine.paint_dabs(&dabs)?;
        engine.end_stroke()?;

        if width as i32 <= TILE_SIDE && height as i32 <= TILE_SIDE {
            if let Some(tile) = engine
                .doc
                .layers
                .get(&engine.doc.active)
                .and_then(|l| l.tiles.get(&TileKey::new(0, 0)))
            {
                gpu.sync()?;
                let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
                gpu.readback_rgba8(
                    tile,
                    0,
                    0,
                    width,
                    height,
                    &mut pixels,
                    (width as usize) * 4,
                )?;
                return Ok((pixels, width, height));
            }
        }
        let pixels = engine.read_merged_pixels()?;
        Ok((pixels, width, height))
    }
}
