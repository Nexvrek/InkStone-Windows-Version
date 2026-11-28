use std::collections::HashMap;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use parking_lot::Mutex;

use windows::core::Interface;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::descriptors::ShaderVisibleRingHeap;
use crate::memory::{align_up, create_buffer_resource, ReadbackStaging, UploadRingBuffer};
use crate::pipelines::Pipelines;
use crate::texture::{GpuTexture, ResourceLifecycle, TextureFormat, TILE_SIDE};
use crate::{
    DabGpu, GpuError, GpuInfo, GpuOptions, PaintParamsGpu, RegionGpu, RenderScene, WarpParamsGpu,
};

const UPLOAD_RING_BYTES: usize = 32 * 1024 * 1024;
const SHADER_VISIBLE_RING_SLOTS: u32 = 65_536;
const ALLOCATOR_POOL_SIZE: usize = 8;

#[derive(Debug, Clone)]
pub struct BoundsQueryEntry {
    pub texture: Arc<GpuTexture>,
    pub origin_x: i32,
    pub origin_y: i32,
    pub doc_width: i32,
    pub doc_height: i32,
    pub background: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct ThumbDrawQuad<'a> {
    pub doc_rect: [f32; 4],
    pub uv_rect: [f32; 4],
    pub texture: &'a Arc<GpuTexture>,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct ThumbTileConstants {
    region: [u32; 4],
    scale: [f32; 2],
    _pad: [f32; 2],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct PasteMaskConstants {
    origin: [i32; 2],
    _pad: [i32; 2],
    mapping: [i32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct BoundsConstants {
    s: [i32; 4],
    mask_mapping: [i32; 4],
    background: f32,
    box_byte_offset: u32,
    _pad: [u32; 2],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct WillowConstants {
    ink: [f32; 4],
    flags: u32,
    _pad: [u32; 3],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct PaintConstants {
    region: RegionGpu,
    s: PaintParamsGpu,
    mask_mapping: [i32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct ResolveSmudgeConstants {
    region: RegionGpu,
    settings: [u32; 4],
    mask_mapping: [i32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct LiftConstants {
    r: RegionGpu,
    mask_mapping: [i32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct WarpConstants {
    origin: [i32; 4],
    w: WarpParamsGpu,
    mask_mapping: [i32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct EditSelConstants {
    r: RegionGpu,
    color: [f32; 4],
    mode: u32,
    _pad: [u32; 3],
    mask_mapping: [i32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct GradientConstants {
    region: RegionGpu,
    geometry: [f32; 4],
    settings: [f32; 4],
    mask_mapping: [i32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct LiftCopyRegion {
    src_x: u32,
    src_y: u32,
    dst_x: u32,
    dst_y: u32,
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ViewportConstants {
    pub box_rect: [f32; 4],
    pub view: [f32; 4],
    pub uv: [f32; 4],
    pub row_x: [f32; 4],
    pub row_y: [f32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct SelectionEdgeConstants {
    opt: [f32; 4],
    mapping: [i32; 4],
    canvas: [i32; 2],
    _pad: [i32; 2],
}

pub(crate) enum GpuCommand {
    FillTex {
        dst: Arc<GpuTexture>,
        color: [f32; 4],
    },
    CopyTexture {
        src: Arc<GpuTexture>,
        dst: Arc<GpuTexture>,
    },
    CopyTextureRegion {
        src: Arc<GpuTexture>,
        dst: Arc<GpuTexture>,
        region: LiftCopyRegion,
    },
    UploadTexture {
        dst: Arc<GpuTexture>,
        bytes: Vec<u8>,
        row_pitch: usize,
    },
    Paint {
        dst: Arc<GpuTexture>,
        original: Arc<GpuTexture>,
        coverage: Arc<GpuTexture>,
        selection: Option<Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
        params: PaintParamsGpu,
        dabs: Vec<DabGpu>,
    },
    PaintWillow {
        dst: Arc<GpuTexture>,
        original: Arc<GpuTexture>,
        mask: Arc<GpuTexture>,
        ink: [f32; 4],
        flags: u32,
    },
    ReduceSmudgeColor {
        source: Arc<GpuTexture>,
        reduced: Arc<GpuTexture>,
        area: [u32; 4],
    },
    FilterSmudgeColor {
        source: Arc<GpuTexture>,
        filtered: Arc<GpuTexture>,
        area: [u32; 4],
        weights: Vec<[f32; 2]>,
    },
    Smudge {
        dst: Arc<GpuTexture>,
        snapshot: Arc<GpuTexture>,
        selection: Option<Arc<GpuTexture>>,
        filtered: Arc<GpuTexture>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
        params: PaintParamsGpu,
        dab: DabGpu,
    },
    LoadSmudgeTile {
        original: Arc<GpuTexture>,
        working: Arc<GpuTexture>,
    },
    ResolveSmudgeTile {
        working: Arc<GpuTexture>,
        original: Arc<GpuTexture>,
        dst: Arc<GpuTexture>,
        selection: Option<Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
        settings: [u32; 4],
    },
    ApplyLayerMask {
        out: Arc<GpuTexture>,
        color: Arc<GpuTexture>,
        mask: Arc<GpuTexture>,
    },
    InvertLayerMask {
        out: Arc<GpuTexture>,
        mask: Arc<GpuTexture>,
    },
    PasteLayerMask {
        out: Arc<GpuTexture>,
        old: Arc<GpuTexture>,
        paste: Arc<GpuTexture>,
        selection: Option<Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        origin: [i32; 2],
    },
    Composite {
        dst: Arc<GpuTexture>,
        src: Arc<GpuTexture>,
        opacity: f32,
        blend_mode: u32,
        atop: bool,
    },
    BakeMergeBackdrop {
        layer: Arc<GpuTexture>,
        backdrop: Arc<GpuTexture>,
        appearance: Arc<GpuTexture>,
    },
    ThumbnailGround {
        out: Arc<GpuTexture>,
        ground: Arc<GpuTexture>,
    },
    ThumbnailTile {
        out: Arc<GpuTexture>,
        tile: Arc<GpuTexture>,
        ground: Arc<GpuTexture>,
        region: [u32; 4],
        scale: [f32; 2],
    },
    ThumbnailResolve {
        out: Arc<GpuTexture>,
        sums: Arc<GpuTexture>,
    },
    Lift {
        dst: Arc<GpuTexture>,
        src: Arc<GpuTexture>,
        selection: Option<Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
    },
    Warp {
        dst: Arc<GpuTexture>,
        src: Arc<GpuTexture>,
        floating: Arc<GpuTexture>,
        selection: Option<Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        origin: [i32; 4],
        warp: WarpParamsGpu,
    },
    EditSelection {
        dst: Arc<GpuTexture>,
        src: Arc<GpuTexture>,
        selection: Option<Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
        color: [f32; 4],
        mode: u32,
    },
    ApplyGradient {
        dst: Arc<GpuTexture>,
        src: Arc<GpuTexture>,
        selection: Option<Arc<GpuTexture>>,
        ramp: Arc<GpuTexture>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
        geometry: [f32; 4],
        settings: [f32; 4],
    },
}

impl GpuCommand {
    fn collect_refs(&self, out: &mut Vec<Arc<GpuTexture>>) {
        match self {
            Self::FillTex { dst, .. } => out.push(dst.clone()),
            Self::CopyTexture { src, dst } | Self::CopyTextureRegion { src, dst, .. } => {
                out.push(src.clone());
                out.push(dst.clone());
            }
            Self::UploadTexture { dst, .. } => out.push(dst.clone()),
            Self::Paint {
                dst,
                original,
                coverage,
                selection,
                ..
            } => {
                out.push(dst.clone());
                out.push(original.clone());
                out.push(coverage.clone());
                if let Some(s) = selection {
                    out.push(s.clone());
                }
            }
            Self::PaintWillow {
                dst,
                original,
                mask,
                ..
            } => {
                out.push(dst.clone());
                out.push(original.clone());
                out.push(mask.clone());
            }
            Self::ReduceSmudgeColor {
                source, reduced, ..
            } => {
                out.push(source.clone());
                out.push(reduced.clone());
            }
            Self::FilterSmudgeColor {
                source, filtered, ..
            } => {
                out.push(source.clone());
                out.push(filtered.clone());
            }
            Self::Smudge {
                dst,
                snapshot,
                selection,
                filtered,
                ..
            } => {
                out.push(dst.clone());
                out.push(snapshot.clone());
                out.push(filtered.clone());
                if let Some(s) = selection {
                    out.push(s.clone());
                }
            }
            Self::LoadSmudgeTile { original, working } => {
                out.push(original.clone());
                out.push(working.clone());
            }
            Self::ResolveSmudgeTile {
                working,
                original,
                dst,
                selection,
                ..
            } => {
                out.push(working.clone());
                out.push(original.clone());
                out.push(dst.clone());
                if let Some(s) = selection {
                    out.push(s.clone());
                }
            }
            Self::ApplyLayerMask { out: o, color, mask } => {
                out.push(o.clone());
                out.push(color.clone());
                out.push(mask.clone());
            }
            Self::InvertLayerMask { out: o, mask } => {
                out.push(o.clone());
                out.push(mask.clone());
            }
            Self::PasteLayerMask {
                out: o,
                old,
                paste,
                selection,
                ..
            } => {
                out.push(o.clone());
                out.push(old.clone());
                out.push(paste.clone());
                if let Some(s) = selection {
                    out.push(s.clone());
                }
            }
            Self::Composite { dst, src, .. } => {
                out.push(dst.clone());
                out.push(src.clone());
            }
            Self::BakeMergeBackdrop {
                layer,
                backdrop,
                appearance,
            } => {
                out.push(layer.clone());
                out.push(backdrop.clone());
                out.push(appearance.clone());
            }
            Self::ThumbnailGround { out: o, ground } => {
                out.push(o.clone());
                out.push(ground.clone());
            }
            Self::ThumbnailTile {
                out: o,
                tile,
                ground,
                ..
            } => {
                out.push(o.clone());
                out.push(tile.clone());
                out.push(ground.clone());
            }
            Self::ThumbnailResolve { out: o, sums } => {
                out.push(o.clone());
                out.push(sums.clone());
            }
            Self::Lift {
                dst,
                src,
                selection,
                ..
            } => {
                out.push(dst.clone());
                out.push(src.clone());
                if let Some(s) = selection {
                    out.push(s.clone());
                }
            }
            Self::Warp {
                dst,
                src,
                floating,
                selection,
                ..
            } => {
                out.push(dst.clone());
                out.push(src.clone());
                out.push(floating.clone());
                if let Some(s) = selection {
                    out.push(s.clone());
                }
            }
            Self::EditSelection {
                dst,
                src,
                selection,
                ..
            } => {
                out.push(dst.clone());
                out.push(src.clone());
                if let Some(s) = selection {
                    out.push(s.clone());
                }
            }
            Self::ApplyGradient {
                dst,
                src,
                selection,
                ramp,
                ..
            } => {
                out.push(dst.clone());
                out.push(src.clone());
                out.push(ramp.clone());
                if let Some(s) = selection {
                    out.push(s.clone());
                }
            }
        }
    }
}

/// Deferred GPU command recorder; executes cleanly on `submit()` or `submit_and_wait()`.
pub struct GpuBatch {
    ctx: Arc<GpuContext>,
    commands: Vec<GpuCommand>,
}

impl GpuBatch {
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    pub fn fill_texture(&mut self, dst: &Arc<GpuTexture>, color: [f32; 4]) {
        self.commands.push(GpuCommand::FillTex {
            dst: dst.clone(),
            color,
        });
    }

    pub fn copy_texture(&mut self, src: &Arc<GpuTexture>, dst: &Arc<GpuTexture>) {
        self.commands.push(GpuCommand::CopyTexture {
            src: src.clone(),
            dst: dst.clone(),
        });
    }

    pub fn copy_texture_region(
        &mut self,
        src: &Arc<GpuTexture>,
        src_x: u32,
        src_y: u32,
        dst: &Arc<GpuTexture>,
        dst_x: u32,
        dst_y: u32,
        width: u32,
        height: u32,
    ) {
        if width == 0 || height == 0 {
            return;
        }
        self.commands.push(GpuCommand::CopyTextureRegion {
            src: src.clone(),
            dst: dst.clone(),
            region: LiftCopyRegion {
                src_x,
                src_y,
                dst_x,
                dst_y,
                width,
                height,
            },
        });
    }

    pub fn upload_texture(&mut self, dst: &Arc<GpuTexture>, bytes: Vec<u8>, row_pitch: usize) {
        self.commands.push(GpuCommand::UploadTexture {
            dst: dst.clone(),
            bytes,
            row_pitch,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        dst: &Arc<GpuTexture>,
        original: &Arc<GpuTexture>,
        coverage: &Arc<GpuTexture>,
        selection: Option<&Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
        params: PaintParamsGpu,
        dabs: Vec<DabGpu>,
    ) {
        if region.area[2] == 0 || region.area[3] == 0 || dabs.is_empty() {
            return;
        }
        self.commands.push(GpuCommand::Paint {
            dst: dst.clone(),
            original: original.clone(),
            coverage: coverage.clone(),
            selection: selection.cloned(),
            mask_mapping,
            region,
            params,
            dabs,
        });
    }

    pub fn paint_willow(
        &mut self,
        dst: &Arc<GpuTexture>,
        original: &Arc<GpuTexture>,
        mask: &Arc<GpuTexture>,
        ink: [f32; 4],
        flags: u32,
    ) {
        self.commands.push(GpuCommand::PaintWillow {
            dst: dst.clone(),
            original: original.clone(),
            mask: mask.clone(),
            ink,
            flags,
        });
    }

    pub fn reduce_smudge_color(
        &mut self,
        source: &Arc<GpuTexture>,
        reduced: &Arc<GpuTexture>,
        area: [u32; 4],
    ) {
        if area[0] == 0 || area[1] == 0 || area[2] == 0 {
            return;
        }
        self.commands.push(GpuCommand::ReduceSmudgeColor {
            source: source.clone(),
            reduced: reduced.clone(),
            area,
        });
    }

    pub fn filter_smudge_color(
        &mut self,
        source: &Arc<GpuTexture>,
        filtered: &Arc<GpuTexture>,
        area: [u32; 4],
        weights: Vec<[f32; 2]>,
    ) {
        if weights.is_empty() || area[0] == 0 || area[1] == 0 {
            return;
        }
        self.commands.push(GpuCommand::FilterSmudgeColor {
            source: source.clone(),
            filtered: filtered.clone(),
            area,
            weights,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn smudge(
        &mut self,
        dst: &Arc<GpuTexture>,
        snapshot: &Arc<GpuTexture>,
        selection: Option<&Arc<GpuTexture>>,
        filtered: &Arc<GpuTexture>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
        params: PaintParamsGpu,
        dab: DabGpu,
    ) {
        if region.area[2] == 0 || region.area[3] == 0 {
            return;
        }
        self.commands.push(GpuCommand::Smudge {
            dst: dst.clone(),
            snapshot: snapshot.clone(),
            selection: selection.cloned(),
            filtered: filtered.clone(),
            mask_mapping,
            region,
            params,
            dab,
        });
    }

    pub fn load_smudge_tile(&mut self, original: &Arc<GpuTexture>, working: &Arc<GpuTexture>) {
        self.commands.push(GpuCommand::LoadSmudgeTile {
            original: original.clone(),
            working: working.clone(),
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resolve_smudge_tile(
        &mut self,
        working: &Arc<GpuTexture>,
        original: &Arc<GpuTexture>,
        dst: &Arc<GpuTexture>,
        selection: Option<&Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
        settings: [u32; 4],
    ) {
        if region.area[2] == 0 || region.area[3] == 0 {
            return;
        }
        self.commands.push(GpuCommand::ResolveSmudgeTile {
            working: working.clone(),
            original: original.clone(),
            dst: dst.clone(),
            selection: selection.cloned(),
            mask_mapping,
            region,
            settings,
        });
    }

    pub fn apply_layer_mask(
        &mut self,
        out: &Arc<GpuTexture>,
        color: &Arc<GpuTexture>,
        mask: &Arc<GpuTexture>,
    ) {
        self.commands.push(GpuCommand::ApplyLayerMask {
            out: out.clone(),
            color: color.clone(),
            mask: mask.clone(),
        });
    }

    pub fn invert_layer_mask(&mut self, out: &Arc<GpuTexture>, mask: &Arc<GpuTexture>) {
        self.commands.push(GpuCommand::InvertLayerMask {
            out: out.clone(),
            mask: mask.clone(),
        });
    }

    pub fn paste_layer_mask(
        &mut self,
        out: &Arc<GpuTexture>,
        old: &Arc<GpuTexture>,
        paste: &Arc<GpuTexture>,
        selection: Option<&Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        origin: [i32; 2],
    ) {
        self.commands.push(GpuCommand::PasteLayerMask {
            out: out.clone(),
            old: old.clone(),
            paste: paste.clone(),
            selection: selection.cloned(),
            mask_mapping,
            origin,
        });
    }

    pub fn composite(
        &mut self,
        dst: &Arc<GpuTexture>,
        src: &Arc<GpuTexture>,
        opacity: f32,
        blend_mode: u32,
        atop: bool,
    ) {
        self.commands.push(GpuCommand::Composite {
            dst: dst.clone(),
            src: src.clone(),
            opacity,
            blend_mode,
            atop,
        });
    }

    pub fn bake_merge_backdrop(
        &mut self,
        layer: &Arc<GpuTexture>,
        backdrop: &Arc<GpuTexture>,
        appearance: &Arc<GpuTexture>,
    ) {
        self.commands.push(GpuCommand::BakeMergeBackdrop {
            layer: layer.clone(),
            backdrop: backdrop.clone(),
            appearance: appearance.clone(),
        });
    }

    pub fn thumbnail_ground(&mut self, out: &Arc<GpuTexture>, ground: &Arc<GpuTexture>) {
        self.commands.push(GpuCommand::ThumbnailGround {
            out: out.clone(),
            ground: ground.clone(),
        });
    }

    pub fn thumbnail_tile(
        &mut self,
        out: &Arc<GpuTexture>,
        tile: &Arc<GpuTexture>,
        ground: &Arc<GpuTexture>,
        region: [u32; 4],
        scale: [f32; 2],
    ) {
        self.commands.push(GpuCommand::ThumbnailTile {
            out: out.clone(),
            tile: tile.clone(),
            ground: ground.clone(),
            region,
            scale,
        });
    }

    pub fn thumbnail_resolve(&mut self, out: &Arc<GpuTexture>, sums: &Arc<GpuTexture>) {
        self.commands.push(GpuCommand::ThumbnailResolve {
            out: out.clone(),
            sums: sums.clone(),
        });
    }

    pub fn lift(
        &mut self,
        dst: &Arc<GpuTexture>,
        src: &Arc<GpuTexture>,
        selection: Option<&Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
    ) {
        if region.area[2] == 0 || region.area[3] == 0 {
            return;
        }
        self.commands.push(GpuCommand::Lift {
            dst: dst.clone(),
            src: src.clone(),
            selection: selection.cloned(),
            mask_mapping,
            region,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn warp(
        &mut self,
        dst: &Arc<GpuTexture>,
        src: &Arc<GpuTexture>,
        floating: &Arc<GpuTexture>,
        selection: Option<&Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        origin: [i32; 4],
        warp: WarpParamsGpu,
    ) {
        self.commands.push(GpuCommand::Warp {
            dst: dst.clone(),
            src: src.clone(),
            floating: floating.clone(),
            selection: selection.cloned(),
            mask_mapping,
            origin,
            warp,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn edit_selection(
        &mut self,
        dst: &Arc<GpuTexture>,
        src: &Arc<GpuTexture>,
        selection: Option<&Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
        color: [f32; 4],
        mode: u32,
    ) {
        if region.area[2] == 0 || region.area[3] == 0 {
            return;
        }
        self.commands.push(GpuCommand::EditSelection {
            dst: dst.clone(),
            src: src.clone(),
            selection: selection.cloned(),
            mask_mapping,
            region,
            color,
            mode,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_gradient(
        &mut self,
        dst: &Arc<GpuTexture>,
        src: &Arc<GpuTexture>,
        selection: Option<&Arc<GpuTexture>>,
        ramp: &Arc<GpuTexture>,
        mask_mapping: [i32; 4],
        region: RegionGpu,
        geometry: [f32; 4],
        settings: [f32; 4],
    ) {
        if region.area[2] == 0 || region.area[3] == 0 {
            return;
        }
        self.commands.push(GpuCommand::ApplyGradient {
            dst: dst.clone(),
            src: src.clone(),
            selection: selection.cloned(),
            ramp: ramp.clone(),
            mask_mapping,
            region,
            geometry,
            settings,
        });
    }

    pub fn submit(self) -> Result<u64, GpuError> {
        let ctx = self.ctx.clone();
        ctx.submit_batch(self)
    }

    pub fn submit_and_wait(self) -> Result<(), GpuError> {
        let ctx = self.ctx.clone();
        let fence = ctx.submit_batch(self)?;
        ctx.wait_for_fence(fence)
    }
}

struct AllocatorSlot {
    allocator: ID3D12CommandAllocator,
    fence_value: u64,
}

pub(crate) struct GpuInner {
    pub(crate) device: ID3D12Device,
    pub(crate) queue: ID3D12CommandQueue,
    pub(crate) command_list: ID3D12GraphicsCommandList,
    allocators: Vec<AllocatorSlot>,
    next_allocator: usize,
    fence: ID3D12Fence,
    fence_event: OwnedHandle,
    next_fence_value: AtomicU64,
    pub(crate) upload_ring: UploadRingBuffer,
    pub(crate) readback: ReadbackStaging,
    pub(crate) srv_uav_ring: ShaderVisibleRingHeap,
    pub(crate) pipelines: Pipelines,
    pingpong_scratch: HashMap<(u32, u32, TextureFormat), Arc<GpuTexture>>,
    recording_refs: Vec<Arc<GpuTexture>>,
    recording_buffers: Vec<ID3D12Resource>,
}


impl GpuInner {
    fn check_device(&self) -> Result<(), GpuError> {
        unsafe { self.device.GetDeviceRemovedReason() }.map_err(|e| {
            let mut detail = String::from("GetDeviceRemovedReason");
            // DRED owns the returned data for the lifetime of this removed device.
            if let Ok(dred) = self.device.cast::<ID3D12DeviceRemovedExtendedData>() {
                unsafe {
                    if let Ok(fault) = dred.GetPageFaultAllocationOutput() {
                        detail.push_str(&format!("; DRED page fault VA {:#x}", fault.PageFaultVA));
                    }
                    if let Ok(output) = dred.GetAutoBreadcrumbsOutput() {
                        if let Some(node) = output.pHeadAutoBreadcrumbNode.as_ref() {
                            if let Some(last) = node.pLastBreadcrumbValue.as_ref() {
                                detail.push_str(&format!("; DRED breadcrumb {last}/{}", node.BreadcrumbCount));
                                if *last < node.BreadcrumbCount && !node.pCommandHistory.is_null() {
                                    let op = *node.pCommandHistory.add(*last as usize);
                                    detail.push_str(&format!(" (next operation {})", op.0));
                                }
                            }
                        }
                    }
                }
            }
            GpuError::from_hresult(&detail, e)
        })
    }

    fn completed_fence(&self) -> Result<u64, GpuError> {
        let completed = unsafe { self.fence.GetCompletedValue() };
        if completed == u64::MAX {
            self.check_device()?;
            return Err(GpuError::D3D12("Fence reports device removal".into(), DXGI_ERROR_DEVICE_REMOVED.0));
        }
        Ok(completed)
    }

    fn wait_for_fence(&self, value: u64) -> Result<(), GpuError> {
        if self.completed_fence()? >= value {
            return Ok(());
        }
        let event = HANDLE(self.fence_event.as_raw_handle());
        unsafe { self.fence.SetEventOnCompletion(value, event) }
            .map_err(|e| GpuError::from_hresult("SetEventOnCompletion", e))?;
        let start = std::time::Instant::now();
        loop {
            match unsafe { WaitForSingleObject(event, 250) } {
                WAIT_OBJECT_0 | WAIT_TIMEOUT => {
                    if self.completed_fence()? >= value {
                        return Ok(());
                    }
                    self.check_device()?;
                    if start.elapsed() >= std::time::Duration::from_secs(30) {
                        if let Ok(device) = self.device.cast::<ID3D12Device5>() {
                            unsafe { device.RemoveDevice(); }
                            self.check_device()?;
                        }
                        return Err(GpuError::D3D12("GPU fence did not complete within 30 seconds".into(), DXGI_ERROR_WAIT_TIMEOUT.0));
                    }
                }
                _ => return Err(GpuError::from_hresult("WaitForSingleObject", windows::core::Error::from_win32())),
            }
        }
    }

    fn acquire_and_begin_list(&mut self, lifecycle: &Arc<Mutex<ResourceLifecycle>>) -> Result<(), GpuError> {
        let idx = self.next_allocator;
        self.next_allocator = (idx + 1) % self.allocators.len();
        let slot_fence = self.allocators[idx].fence_value;
        self.wait_for_fence(slot_fence)?;

        let completed = self.completed_fence()?;
        self.upload_ring.retire(completed);
        self.srv_uav_ring.retire(completed);
        ResourceLifecycle::reclaim_completed_unlocked(lifecycle, completed);

        let allocator = &self.allocators[idx].allocator;
        unsafe {
            allocator
                .Reset()
                .map_err(|e| GpuError::from_hresult("CommandAllocator::Reset", e))?;
            self.command_list
                .Reset(allocator, None)
                .map_err(|e| GpuError::from_hresult("CommandList::Reset", e))?;
            self.command_list
                .SetDescriptorHeaps(&[Some(self.srv_uav_ring.heap.clone())]);
            self.command_list
                .SetComputeRootSignature(&self.pipelines.compute_root_sig);
        }
        Ok(())
    }

    fn submit_open_list(&mut self, lifecycle: &Arc<Mutex<ResourceLifecycle>>) -> Result<u64, GpuError> {
        unsafe {
            self.command_list
                .Close()
                .map_err(|e| GpuError::from_hresult("CommandList::Close", e))?;
            let lists = [Some(self.command_list.cast::<ID3D12CommandList>().unwrap())];
            self.queue.ExecuteCommandLists(&lists);
        }
        let fence_val = self.next_fence_value.load(Ordering::Relaxed);
        unsafe {
            self.queue
                .Signal(&self.fence, fence_val)
                .map_err(|e| GpuError::from_hresult("CommandQueue::Signal", e))?;
        }
        // Only wait for fence values successfully submitted to the queue.
        self.next_fence_value.store(fence_val + 1, Ordering::Relaxed);
        let prev_idx = (self.next_allocator + self.allocators.len() - 1) % self.allocators.len();
        self.allocators[prev_idx].fence_value = fence_val;
        self.upload_ring.mark_submitted(fence_val);
        self.srv_uav_ring.mark_submitted(fence_val);

        let refs = std::mem::take(&mut self.recording_refs);
        let bufs = std::mem::take(&mut self.recording_buffers);
        let completed = self.completed_fence()?;
        let drained = {
            let mut lc = lifecycle.lock();
            if !refs.is_empty() {
                lc.in_flight_textures.push_back((fence_val, refs));
            }
            if !bufs.is_empty() {
                lc.in_flight_buffers.push_back((fence_val, bufs));
            }
            lc.drain_completed(completed)
        };
        drop(drained);
        Ok(fence_val)
    }

    fn split_and_continue(&mut self, lifecycle: &Arc<Mutex<ResourceLifecycle>>) -> Result<(), GpuError> {
        let fence = self.submit_open_list(lifecycle)?;
        self.wait_for_fence(fence)?;
        self.acquire_and_begin_list(lifecycle)?;
        Ok(())
    }

    // A command's constants and descriptors must survive until the list using them completes.
    fn ensure_ring_space(
        &mut self,
        bytes: usize,
        slots: usize,
        lifecycle: &Arc<Mutex<ResourceLifecycle>>,
    ) -> Result<(), GpuError> {
        let slots = u32::try_from(slots.max(1))
            .map_err(|_| GpuError::OutOfMemory("Too many graphics descriptors".into()))?;
        let fits = |inner: &Self| {
            inner.upload_ring.allocation_offset(bytes, 256).is_some()
                && inner.srv_uav_ring.allocation_start(slots).is_some()
        };
        if !fits(self) {
            self.split_and_continue(lifecycle)?;
            if !fits(self) {
                return Err(GpuError::OutOfMemory("Command exceeds GPU ring capacity".into()));
            }
        }
        Ok(())
    }

    fn alloc_cbv<T: Copy>(
        &mut self,
        pod: &T,
        lifecycle: &Arc<Mutex<ResourceLifecycle>>,
    ) -> Result<u64, GpuError> {
        if let Some(slice) = self.upload_ring.write_pod(pod) {
            return Ok(slice.gpu_va);
        }
        self.split_and_continue(lifecycle)?;
        self.upload_ring
            .write_pod(pod)
            .map(|s| s.gpu_va)
            .ok_or_else(|| GpuError::OutOfMemory("Constant buffer exceeds upload ring capacity".into()))
    }

    fn alloc_structured<T: Copy>(
        &mut self,
        values: &[T],
        align: usize,
        lifecycle: &Arc<Mutex<ResourceLifecycle>>,
    ) -> Result<u64, GpuError> {
        if let Some(slice) = self.upload_ring.write_slice(values, align) {
            return Ok(slice.gpu_va);
        }
        self.split_and_continue(lifecycle)?;
        self.upload_ring
            .write_slice(values, align)
            .map(|s| s.gpu_va)
            .ok_or_else(|| GpuError::OutOfMemory("Structured buffer exceeds upload ring capacity".into()))
    }

    fn alloc_descriptors(
        &mut self,
        count: u32,
        lifecycle: &Arc<Mutex<ResourceLifecycle>>,
    ) -> Result<(D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_GPU_DESCRIPTOR_HANDLE), GpuError> {
        if let Some(handles) = self.srv_uav_ring.alloc_contiguous(count) {
            return Ok(handles);
        }
        self.split_and_continue(lifecycle)?;
        self.srv_uav_ring
            .alloc_contiguous(count)
            .ok_or_else(|| GpuError::OutOfMemory("Descriptor ring capacity exhausted".into()))
    }

    fn bind_srv_uav(
        &mut self,
        srvs: &[D3D12_CPU_DESCRIPTOR_HANDLE],
        uavs: &[D3D12_CPU_DESCRIPTOR_HANDLE],
        lifecycle: &Arc<Mutex<ResourceLifecycle>>,
    ) -> Result<(), GpuError> {
        let total = (srvs.len() + uavs.len()) as u32;
        if total == 0 {
            return Ok(());
        }
        let (cpu_base, gpu_base) = self.alloc_descriptors(total, lifecycle)?;
        let srv_gpu = gpu_base;
        let uav_gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: gpu_base.ptr
                + (srvs.len() as u64)
                    * (unsafe {
                        self.device
                            .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                    } as u64),
        };
        for (i, &src_cpu) in srvs.iter().enumerate() {
            let dst_cpu = self.srv_uav_ring.cpu_at(cpu_base, i as u32);
            unsafe {
                self.device.CopyDescriptorsSimple(
                    1,
                    dst_cpu,
                    src_cpu,
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                );
            }
        }
        for (j, &src_cpu) in uavs.iter().enumerate() {
            let dst_cpu = self.srv_uav_ring.cpu_at(cpu_base, (srvs.len() + j) as u32);
            unsafe {
                self.device.CopyDescriptorsSimple(
                    1,
                    dst_cpu,
                    src_cpu,
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                );
            }
        }
        unsafe {
            if !srvs.is_empty() {
                self.command_list.SetComputeRootDescriptorTable(1, srv_gpu);
            }
            if !uavs.is_empty() {
                self.command_list.SetComputeRootDescriptorTable(2, uav_gpu);
            }
        }
        Ok(())
    }

    fn get_pingpong_scratch(
        &mut self,
        target: &Arc<GpuTexture>,
        lifecycle: &Arc<Mutex<ResourceLifecycle>>,
    ) -> Result<Arc<GpuTexture>, GpuError> {
        let key = (target.width, target.height, target.format);
        if let Some(existing) = self.pingpong_scratch.get(&key) {
            return Ok(existing.clone());
        }
        let tex = GpuTexture::create(&self.device, lifecycle, target.width, target.height, target.format, false)?;
        self.pingpong_scratch.insert(key, tex.clone());
        Ok(tex)
    }

    fn prepare_pingpong_copy(
        &mut self,
        target: &Arc<GpuTexture>,
        lifecycle: &Arc<Mutex<ResourceLifecycle>>,
    ) -> Result<Arc<GpuTexture>, GpuError> {
        let scratch = self.get_pingpong_scratch(target, lifecycle)?;
        self.recording_refs.push(scratch.clone());
        target.transition(&self.command_list, D3D12_RESOURCE_STATE_COPY_SOURCE, false);
        scratch.transition(&self.command_list, D3D12_RESOURCE_STATE_COPY_DEST, false);
        unsafe {
            self.command_list
                .CopyResource(scratch.resource(), target.resource());
        }
        Ok(scratch)
    }

    fn copy_texture_region_internal(
        &self,
        src: &Arc<GpuTexture>,
        dst: &Arc<GpuTexture>,
        r: LiftCopyRegion,
    ) {
        src.transition(&self.command_list, D3D12_RESOURCE_STATE_COPY_SOURCE, false);
        dst.transition(&self.command_list, D3D12_RESOURCE_STATE_COPY_DEST, false);
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(dst.resource().clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(src.resource().clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src_box = D3D12_BOX {
            left: r.src_x,
            top: r.src_y,
            front: 0,
            right: r.src_x + r.width,
            bottom: r.src_y + r.height,
            back: 1,
        };
        unsafe {
            self.command_list.CopyTextureRegion(
                &dst_loc,
                r.dst_x,
                r.dst_y,
                0,
                &src_loc,
                Some(&src_box),
            );
            let mut d = std::mem::ManuallyDrop::into_inner(dst_loc.pResource);
            let _ = d.take();
            let mut s = std::mem::ManuallyDrop::into_inner(src_loc.pResource);
            let _ = s.take();
        }
    }

    fn encode_upload(
        &mut self,
        dst: &Arc<GpuTexture>,
        bytes: &[u8],
        src_row_pitch: usize,
        lifecycle: &Arc<Mutex<ResourceLifecycle>>,
    ) -> Result<(), GpuError> {
        let desc = unsafe { dst.resource().GetDesc() };
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut num_rows = 0u32;
        let mut row_size_bytes = 0u64;
        let mut total_bytes = 0u64;
        unsafe {
            self.device.GetCopyableFootprints(
                &desc,
                0,
                1,
                0,
                Some(&mut footprint),
                Some(&mut num_rows),
                Some(&mut row_size_bytes),
                Some(&mut total_bytes),
            );
        }

        let total = total_bytes as usize;
        let dst_pitch = footprint.Footprint.RowPitch as usize;
        let copy_row_bytes = (row_size_bytes as usize).min(src_row_pitch);

        let (upload_res, base_offset, cpu_ptr) = if total <= 8 * 1024 * 1024 {
            let slice = match self.upload_ring.alloc(total, D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as usize) {
                Some(s) => s,
                None => {
                    self.split_and_continue(lifecycle)?;
                    self.upload_ring
                        .alloc(total, D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as usize)
                        .ok_or_else(|| GpuError::OutOfMemory("Upload ring alloc failed".into()))?
                }
            };
            (self.upload_ring.resource.clone(), slice.offset as u64, slice.cpu_ptr.as_ptr())
        } else {
            let buf = create_buffer_resource(
                &self.device,
                total_bytes,
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            )?;
            let mut mapped = std::ptr::null_mut();
            unsafe { buf.Map(0, None, Some(&mut mapped)) }
                .map_err(|e| GpuError::from_hresult("Map dedicated upload buffer", e))?;
            for y in 0..(num_rows as usize) {
                let src_off = y * src_row_pitch;
                let dst_off = y * dst_pitch;
                if src_off + copy_row_bytes <= bytes.len() {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            bytes.as_ptr().add(src_off),
                            mapped.cast::<u8>().add(dst_off),
                            copy_row_bytes,
                        );
                    }
                }
            }
            unsafe { buf.Unmap(0, None) };
            self.recording_buffers.push(buf.clone());
            footprint.Offset = 0;
            dst.transition(&self.command_list, D3D12_RESOURCE_STATE_COPY_DEST, false);
            let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(dst.resource().clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(buf)),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            unsafe {
                self.command_list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                let mut d = std::mem::ManuallyDrop::into_inner(dst_loc.pResource);
                let _ = d.take();
                let mut s = std::mem::ManuallyDrop::into_inner(src_loc.pResource);
                let _ = s.take();
            }
            return Ok(());
        };

        for y in 0..(num_rows as usize) {
            let src_off = y * src_row_pitch;
            let dst_off = y * dst_pitch;
            if src_off + copy_row_bytes <= bytes.len() {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        bytes.as_ptr().add(src_off),
                        cpu_ptr.add(dst_off),
                        copy_row_bytes,
                    );
                }
            }
        }
        footprint.Offset = base_offset;
        dst.transition(&self.command_list, D3D12_RESOURCE_STATE_COPY_DEST, false);
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(dst.resource().clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(upload_res)),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        unsafe {
            self.command_list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
            let mut d = std::mem::ManuallyDrop::into_inner(dst_loc.pResource);
            let _ = d.take();
            let mut s = std::mem::ManuallyDrop::into_inner(src_loc.pResource);
            let _ = s.take();
        }
        Ok(())
    }
}

impl Drop for GpuInner {
    fn drop(&mut self) {
        let last = self.next_fence_value.load(Ordering::Relaxed).saturating_sub(1);
        let _ = self.wait_for_fence(last);
    }
}

pub struct GpuContext {
    pub(crate) adapter: IDXGIAdapter3,
    pub(crate) factory: IDXGIFactory4,
    pub(crate) lifecycle: Arc<Mutex<ResourceLifecycle>>,
    // Serializes command list/allocator recording and mapped upload-ring writes.
    pub(crate) inner: Mutex<GpuInner>,
    info: GpuInfo,
    typed_uav_rgba8: bool,
    typed_uav_rgba16f: bool,
    typed_uav_r16f: bool,
    typed_uav_rgba32f: bool,
    empty: Arc<GpuTexture>,
    empty_smudge: Arc<GpuTexture>,
    black: Arc<GpuTexture>,
    paper: Arc<GpuTexture>,
    full_mask: Arc<GpuTexture>,
}


impl Drop for GpuContext {
    fn drop(&mut self) {
        {
            let inner = self.inner.lock();
            let last = inner.next_fence_value.load(Ordering::Relaxed).saturating_sub(1);
            let _ = inner.wait_for_fence(last);
        }
        ResourceLifecycle::reclaim_completed_unlocked(&self.lifecycle, u64::MAX);
    }
}

impl GpuContext {
    pub fn new() -> Result<Arc<Self>, GpuError> {
        Self::new_with_options(GpuOptions::default())
    }

    pub fn new_with_options(options: GpuOptions) -> Result<Arc<Self>, GpuError> {
        let prefer_warp = options.prefer_warp || std::env::var_os("INKSTONE_USE_WARP").is_some();
        let enable_debug = options.enable_debug_layer || std::env::var_os("INKSTONE_D3D12_DEBUG").is_some();

        static CONFIGURE_DRED: std::sync::Once = std::sync::Once::new();
        CONFIGURE_DRED.call_once(|| unsafe {
            let mut settings: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut settings).is_ok() {
                if let Some(settings) = settings {
                    settings.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                    settings.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }
            }
        });
        if enable_debug {
            unsafe {
                let mut debug: Option<ID3D12Debug> = None;
                if D3D12GetDebugInterface(&mut debug).is_ok() {
                    if let Some(d) = debug {
                        d.EnableDebugLayer();
                    }
                }
            }
        }

        let factory_flags = if enable_debug { DXGI_CREATE_FACTORY_DEBUG } else { DXGI_CREATE_FACTORY_FLAGS(0) };
        let factory4: IDXGIFactory4 = unsafe { CreateDXGIFactory2(factory_flags) }
            .map_err(|e| GpuError::from_hresult("CreateDXGIFactory2", e))?;

        let (adapter, device) = select_adapter_and_device(&factory4, prefer_warp)?;
        let adapter_desc = unsafe { adapter.GetDesc1() }
            .map_err(|e| GpuError::from_hresult("IDXGIAdapter1::GetDesc1", e))?;
        let adapter_name = String::from_utf16_lossy(
            &adapter_desc.Description[..adapter_desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(adapter_desc.Description.len())],
        );

        let mut d3d_opts = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS,
                (&mut d3d_opts as *mut D3D12_FEATURE_DATA_D3D12_OPTIONS).cast(),
                std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
            )
        }
        .map_err(|e| GpuError::from_hresult("CheckFeatureSupport (D3D12_OPTIONS)", e))?;

        let typed_base = d3d_opts.TypedUAVLoadAdditionalFormats.as_bool() && !options.force_pingpong;
        let typed_uav_rgba8 = typed_base && check_uav_load_format(&device, DXGI_FORMAT_R8G8B8A8_UNORM);
        let typed_uav_rgba16f = typed_base && check_uav_load_format(&device, DXGI_FORMAT_R16G16B16A16_FLOAT);
        let typed_uav_r16f = typed_base && check_uav_load_format(&device, DXGI_FORMAT_R16_FLOAT);
        let typed_uav_rgba32f = typed_base && check_uav_load_format(&device, DXGI_FORMAT_R32G32B32A32_FLOAT);
        let using_pingpong_fallback =
            !(typed_uav_rgba8 && typed_uav_rgba16f && typed_uav_r16f && typed_uav_rgba32f);

        let queue_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        };
        let queue: ID3D12CommandQueue = unsafe { device.CreateCommandQueue(&queue_desc) }
            .map_err(|e| GpuError::from_hresult("CreateCommandQueue", e))?;

        let mut allocators = Vec::with_capacity(ALLOCATOR_POOL_SIZE);
        for _ in 0..ALLOCATOR_POOL_SIZE {
            let allocator: ID3D12CommandAllocator =
                unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                    .map_err(|e| GpuError::from_hresult("CreateCommandAllocator", e))?;
            allocators.push(AllocatorSlot {
                allocator,
                fence_value: 0,
            });
        }

        let command_list: ID3D12GraphicsCommandList = unsafe {
            device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocators[0].allocator,
                None,
            )
        }
        .map_err(|e| GpuError::from_hresult("CreateCommandList", e))?;
        unsafe {
            command_list
                .Close()
                .map_err(|e| GpuError::from_hresult("Initial CommandList::Close", e))?;
        }

        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(|e| GpuError::from_hresult("CreateFence", e))?;
        let fence_event = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|e| GpuError::from_hresult("CreateEventW", e.into()))?;

        // SAFETY: CreateEventW returned a new, owned kernel handle.
        let fence_event = unsafe { OwnedHandle::from_raw_handle(fence_event.0) };
        let lifecycle = Arc::new(Mutex::new(ResourceLifecycle::new(&device)?));
        let upload_ring = UploadRingBuffer::new(&device, UPLOAD_RING_BYTES)?;
        let srv_uav_ring = ShaderVisibleRingHeap::new(&device, SHADER_VISIBLE_RING_SLOTS)?;
        let pipelines = Pipelines::new(&device)?;

        let empty = GpuTexture::create(&device, &lifecycle, TILE_SIDE, TILE_SIDE, TextureFormat::Rgba8Unorm, false)?;
        let empty_smudge = GpuTexture::create(&device, &lifecycle, TILE_SIDE, TILE_SIDE, TextureFormat::Rgba16Float, false)?;
        let black = GpuTexture::create(&device, &lifecycle, TILE_SIDE, TILE_SIDE, TextureFormat::Rgba8Unorm, false)?;
        let paper = GpuTexture::create(&device, &lifecycle, TILE_SIDE, TILE_SIDE, TextureFormat::Rgba8Unorm, false)?;
        let full_mask = GpuTexture::create(&device, &lifecycle, 1, 1, TextureFormat::R8Unorm, false)?;

        let mut vram_info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let recommended_budget_bytes = if unsafe {
            adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut vram_info)
        }
        .is_ok()
        {
            vram_info.Budget
        } else {
            adapter_desc.DedicatedVideoMemory as u64
        };

        let info = GpuInfo {
            adapter_name,
            vendor_id: adapter_desc.VendorId,
            device_id: adapter_desc.DeviceId,
            dedicated_video_memory: adapter_desc.DedicatedVideoMemory as u64,
            shared_system_memory: adapter_desc.SharedSystemMemory as u64,
            typed_uav_load_additional_formats: d3d_opts.TypedUAVLoadAdditionalFormats.as_bool(),
            rgba8_typed_uav_load: typed_uav_rgba8,
            rgba16f_typed_uav_load: typed_uav_rgba16f,
            r16f_typed_uav_load: typed_uav_r16f,
            rgba32f_typed_uav_load: typed_uav_rgba32f,
            using_pingpong_fallback,
            recommended_budget_bytes,
        };

        let inner = GpuInner {
            device,
            queue,
            command_list,
            allocators,
            next_allocator: 0,
            fence,
            fence_event,
            next_fence_value: AtomicU64::new(1),
            upload_ring,
            readback: ReadbackStaging::new(),
            srv_uav_ring,
            pipelines,
            pingpong_scratch: HashMap::new(),
            recording_refs: Vec::new(),
            recording_buffers: Vec::new(),
        };

        let ctx = Arc::new(Self {
            adapter,
            factory: factory4,
            lifecycle,
            inner: Mutex::new(inner),
            info,
            typed_uav_rgba8,
            typed_uav_rgba16f,
            typed_uav_r16f,
            typed_uav_rgba32f,
            empty: empty.clone(),
            empty_smudge: empty_smudge.clone(),
            black: black.clone(),
            paper: paper.clone(),
            full_mask: full_mask.clone(),
        });

        let mut init_batch = ctx.begin_batch();
        init_batch.fill_texture(&empty, [0.0, 0.0, 0.0, 0.0]);
        init_batch.fill_texture(&empty_smudge, [0.0, 0.0, 0.0, 0.0]);
        init_batch.fill_texture(&black, [0.0, 0.0, 0.0, 1.0]);
        init_batch.fill_texture(&paper, [1.0, 1.0, 1.0, 1.0]);
        init_batch.fill_texture(&full_mask, [1.0, 1.0, 1.0, 1.0]);
        init_batch.submit_and_wait()?;

        Ok(ctx)
    }

    pub fn check_device(&self) -> Result<(), GpuError> {
        self.inner.lock().check_device()
    }

    pub fn info(&self) -> &GpuInfo {
        &self.info
    }

    pub fn empty_tile(&self) -> &Arc<GpuTexture> {
        &self.empty
    }

    pub fn empty_smudge_tile(&self) -> &Arc<GpuTexture> {
        &self.empty_smudge
    }

    pub fn black_tile(&self) -> &Arc<GpuTexture> {
        &self.black
    }

    pub fn paper_tile(&self) -> &Arc<GpuTexture> {
        &self.paper
    }

    pub fn full_mask(&self) -> &Arc<GpuTexture> {
        &self.full_mask
    }

    pub fn can_allocate_texture(&self, bytes: u64) -> bool {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        if unsafe {
            self.adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
        }
        .is_ok()
            && info.Budget > 0
        {
            return info.CurrentUsage < info.Budget && bytes <= info.Budget - info.CurrentUsage;
        }
        let budget = self.info.dedicated_video_memory;
        if budget == 0 {
            return true;
        }
        let used = self
            .lifecycle
            .lock()
            .total_allocated_bytes
            .load(Ordering::Relaxed);
        used < budget && bytes <= budget - used
    }

    pub fn opacity_backdrop_budget_bytes(&self) -> usize {
        let budget = self.info.recommended_budget_bytes.max(128 * 1024 * 1024);
        let slice = (budget / 128) as usize;
        slice.clamp(8 * 1024 * 1024, 64 * 1024 * 1024)
    }

    pub fn trim_pools(&self) {
        let _ = self.sync();
        self.lifecycle.lock().trim_pools();
    }

    pub fn create_texture(
        &self,
        width: u32,
        height: u32,
        format: TextureFormat,
        render_target: bool,
    ) -> Result<Arc<GpuTexture>, GpuError> {
        let inner = self.inner.lock();
        GpuTexture::create(&inner.device, &self.lifecycle, width, height, format, render_target)
    }

    pub fn create_document_tile(&self) -> Result<Arc<GpuTexture>, GpuError> {
        if !self.can_allocate_texture(crate::TILE_BYTES as u64) {
            return Err(GpuError::OutOfMemory(
                "Insufficient GPU memory for document tile".into(),
            ));
        }
        self.create_texture(TILE_SIDE, TILE_SIDE, TextureFormat::Rgba8Unorm, false)
    }

    pub fn begin_batch(self: &Arc<Self>) -> GpuBatch {
        GpuBatch {
            ctx: self.clone(),
            commands: Vec::new(),
        }
    }

    pub fn wait_for_fence(&self, fence_value: u64) -> Result<(), GpuError> {
        let completed = {
            let inner = self.inner.lock();
            inner.wait_for_fence(fence_value)?;
            inner.completed_fence()?
        };
        ResourceLifecycle::reclaim_completed_unlocked(&self.lifecycle, completed);
        Ok(())
    }

    pub fn sync(&self) -> Result<(), GpuError> {
        let completed = {
            let inner = self.inner.lock();
            let latest = inner.next_fence_value.load(Ordering::Relaxed).saturating_sub(1);
            inner.wait_for_fence(latest)?;
            inner.completed_fence()?
        };
        ResourceLifecycle::reclaim_completed_unlocked(&self.lifecycle, completed);
        Ok(())
    }

    pub fn upload_texture(
        &self,
        dst: &Arc<GpuTexture>,
        bytes: &[u8],
        row_pitch: usize,
    ) -> Result<(), GpuError> {
        let completed = {
            let mut inner = self.inner.lock();
            inner.acquire_and_begin_list(&self.lifecycle)?;
            inner.recording_refs.push(dst.clone());
            inner.encode_upload(dst, bytes, row_pitch, &self.lifecycle)?;
            let fence = inner.submit_open_list(&self.lifecycle)?;
            inner.wait_for_fence(fence)?;
            inner.completed_fence()?
        };
        ResourceLifecycle::reclaim_completed_unlocked(&self.lifecycle, completed);
        Ok(())
    }

    pub fn read_texture_bytes(&self, src: &Arc<GpuTexture>) -> Result<Vec<u8>, GpuError> {
        let row_bytes = (src.width as usize) * (src.format.bytes_per_pixel() as usize);
        let mut out = vec![0u8; row_bytes * (src.height as usize)];
        self.read_texture_region(src, 0, 0, src.width, src.height, &mut out, row_bytes)?;
        Ok(out)
    }

    /// Reads back the full contents of several textures in a single submission.
    ///
    /// The single-texture path pays one submission, one fence wait and one `Map`
    /// per texture, so callers that need dozens of tiles at once repeat that
    /// latency dozens of times while holding the device lock. Here every copy
    /// goes into one command list, followed by one fence wait and one `Map`,
    /// with each texture placed at a 512-byte-aligned offset inside the shared
    /// readback buffer. Results are returned in the order of `srcs`.
    pub fn read_tile_bytes_batch(&self, srcs: &[Arc<GpuTexture>]) -> Result<Vec<Vec<u8>>, GpuError> {
        if srcs.is_empty() {
            return Ok(Vec::new());
        }

        struct Placement {
            footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            row_bytes: usize,
            rows: usize,
        }

        let mut inner = self.inner.lock();
        let mut placements = Vec::with_capacity(srcs.len());
        let mut cursor: usize = 0;
        for src in srcs {
            if src.width == 0 || src.height == 0 {
                return Err(GpuError::InvalidArg("Readback source is empty".into()));
            }
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: src.width as u64,
                Height: src.height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: src.format.dxgi_format(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            };
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total_bytes = 0u64;
            unsafe {
                inner.device.GetCopyableFootprints(
                    &desc,
                    0,
                    1,
                    0,
                    Some(&mut footprint),
                    None,
                    None,
                    Some(&mut total_bytes),
                );
            }
            cursor = align_up(cursor, D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as usize);
            footprint.Offset = cursor as u64;
            cursor += total_bytes as usize;
            placements.push(Placement {
                footprint,
                row_bytes: (src.width as usize) * (src.format.bytes_per_pixel() as usize),
                rows: src.height as usize,
            });
        }

        let device = inner.device.clone();
        let staging = inner.readback.ensure(&device, cursor)?;
        inner.acquire_and_begin_list(&self.lifecycle)?;

        for (index, src) in srcs.iter().enumerate() {
            inner.recording_refs.push(src.clone());
            src.transition(&inner.command_list, D3D12_RESOURCE_STATE_COPY_SOURCE, false);
            let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(staging.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: placements[index].footprint,
                },
            };
            let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(src.resource().clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let src_box = D3D12_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: src.width,
                bottom: src.height,
                back: 1,
            };
            unsafe {
                inner
                    .command_list
                    .CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&src_box));
                let mut d = std::mem::ManuallyDrop::into_inner(dst_loc.pResource);
                let _ = d.take();
                let mut s = std::mem::ManuallyDrop::into_inner(src_loc.pResource);
                let _ = s.take();
            }
        }

        let fence = inner.submit_open_list(&self.lifecycle)?;
        inner.wait_for_fence(fence)?;
        let completed = inner.completed_fence()?;
        // Keep exclusive ownership of the shared staging buffer through Unmap.
        let read_range = D3D12_RANGE {
            Begin: 0,
            End: cursor,
        };
        let mut mapped = std::ptr::null_mut();
        unsafe { staging.Map(0, Some(&read_range), Some(&mut mapped)) }
            .map_err(|e| GpuError::from_hresult("Map batch readback buffer", e))?;
        let mut outs = Vec::with_capacity(srcs.len());
        for placement in &placements {
            let pitch = placement.footprint.Footprint.RowPitch as usize;
            let base = placement.footprint.Offset as usize;
            let mut out = vec![0u8; placement.row_bytes * placement.rows];
            for row in 0..placement.rows {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        mapped.cast::<u8>().add(base + row * pitch),
                        out.as_mut_ptr().add(row * placement.row_bytes),
                        placement.row_bytes,
                    );
                }
            }
            outs.push(out);
        }
        let empty_written = D3D12_RANGE { Begin: 0, End: 0 };
        unsafe { staging.Unmap(0, Some(&empty_written)) };
        drop(inner);
        ResourceLifecycle::reclaim_completed_unlocked(&self.lifecycle, completed);
        Ok(outs)
    }

    pub fn read_pixel_rgba8(&self, src: &Arc<GpuTexture>, x: u32, y: u32) -> Result<[u8; 4], GpuError> {
        let mut px = [0u8; 4];
        self.read_texture_region(src, x, y, 1, 1, &mut px, 4)?;
        Ok(px)
    }

    pub fn read_texture_region(
        &self,
        src: &Arc<GpuTexture>,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        out: &mut [u8],
        out_stride: usize,
    ) -> Result<(), GpuError> {
        if w == 0 || h == 0 {
            return Ok(());
        }
        if x + w > src.width || y + h > src.height {
            return Err(GpuError::InvalidArg("Readback region out of bounds".into()));
        }
        let bpp = src.format.bytes_per_pixel() as usize;
        let row_bytes = (w as usize) * bpp;
        if out_stride < row_bytes || out.len() < (h as usize - 1) * out_stride + row_bytes {
            return Err(GpuError::InvalidArg("Readback output slice too small".into()));
        }

        let mut inner = self.inner.lock();
        let region_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: w as u64,
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: src.format.dxgi_format(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut num_rows = 0u32;
        let mut row_size_bytes = 0u64;
        let mut total_bytes = 0u64;
        unsafe {
            inner.device.GetCopyableFootprints(
                &region_desc,
                0,
                1,
                0,
                Some(&mut footprint),
                Some(&mut num_rows),
                Some(&mut row_size_bytes),
                Some(&mut total_bytes),
            );
        }

        let device = inner.device.clone();
        let staging = inner.readback.ensure(&device, total_bytes as usize)?;
        inner.acquire_and_begin_list(&self.lifecycle)?;
        inner.recording_refs.push(src.clone());
        src.transition(&inner.command_list, D3D12_RESOURCE_STATE_COPY_SOURCE, false);

        footprint.Offset = 0;
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(staging.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(src.resource().clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src_box = D3D12_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + w,
            bottom: y + h,
            back: 1,
        };
        unsafe {
            inner
                .command_list
                .CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&src_box));
            let mut d = std::mem::ManuallyDrop::into_inner(dst_loc.pResource);
            let _ = d.take();
            let mut s = std::mem::ManuallyDrop::into_inner(src_loc.pResource);
            let _ = s.take();
        }

        let fence = inner.submit_open_list(&self.lifecycle)?;
        inner.wait_for_fence(fence)?;
        let completed = inner.completed_fence()?;
        // Keep exclusive ownership of the shared staging buffer through Unmap.
        let read_range = D3D12_RANGE {
            Begin: 0,
            End: total_bytes as usize,
        };
        let mut mapped = std::ptr::null_mut();
        unsafe { staging.Map(0, Some(&read_range), Some(&mut mapped)) }
            .map_err(|e| GpuError::from_hresult("Map readback buffer", e))?;
        let src_pitch = footprint.Footprint.RowPitch as usize;
        for row in 0..(h as usize) {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    mapped.cast::<u8>().add(row * src_pitch),
                    out.as_mut_ptr().add(row * out_stride),
                    row_bytes,
                );
            }
        }
        let empty_written = D3D12_RANGE { Begin: 0, End: 0 };
        unsafe { staging.Unmap(0, Some(&empty_written)) };
        drop(inner);
        ResourceLifecycle::reclaim_completed_unlocked(&self.lifecycle, completed);
        Ok(())
    }

    /// Runs `boundsK` across a batch of tiles in one submission and returns `(alpha_box, rgba_box)` pairs.
    pub fn compute_bounds(
        &self,
        entries: &[BoundsQueryEntry],
        selection: Option<&Arc<GpuTexture>>,
        mask_mapping: [i32; 4],
    ) -> Result<Vec<([u32; 4], [u32; 4])>, GpuError> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let byte_size = (entries.len() * 32) as u64;
        let mut inner = self.inner.lock();
        let uav_buffer = create_buffer_resource(
            &inner.device,
            byte_size,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        )?;
        let device = inner.device.clone();
        let readback_buf = inner.readback.ensure(&device, byte_size as usize)?;

        let init_vals = vec![[u32::MAX, u32::MAX, 0u32, 0u32]; entries.len() * 2];
        let init_bytes = unsafe {
            std::slice::from_raw_parts(init_vals.as_ptr().cast::<u8>(), entries.len() * 32)
        };

        inner.acquire_and_begin_list(&self.lifecycle)?;
        // Each entry binds two SRVs and one aligned constant block after the initializer.
        inner.ensure_ring_space(align_up(init_bytes.len(), 256) + entries.len() * 256, entries.len() * 2, &self.lifecycle)?;
        let upload_slice = inner
            .upload_ring
            .write_bytes(init_bytes, 16)
            .ok_or_else(|| GpuError::OutOfMemory("Bounds init upload exceeded ring".into()))?;

        emit_transition(
            &inner.command_list,
            &uav_buffer,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        unsafe {
            inner.command_list.CopyBufferRegion(
                &uav_buffer,
                0,
                &inner.upload_ring.resource,
                upload_slice.offset as u64,
                byte_size,
            );
        }
        emit_transition(
            &inner.command_list,
            &uav_buffer,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );

        let mask_tex = selection.unwrap_or(&self.full_mask);
        inner.recording_refs.push(mask_tex.clone());
        let uav_gpu_va = unsafe { uav_buffer.GetGPUVirtualAddress() };
        let pso = inner.pipelines.bounds_k.clone();
        unsafe { inner.command_list.SetPipelineState(&pso) };

        for (index, entry) in entries.iter().enumerate() {
            inner.recording_refs.push(entry.texture.clone());
            entry.texture.transition(
                &inner.command_list,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                false,
            );
            mask_tex.transition(
                &inner.command_list,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                false,
            );
            let cb = BoundsConstants {
                s: [
                    entry.origin_x,
                    entry.origin_y,
                    entry.doc_width,
                    entry.doc_height,
                ],
                mask_mapping,
                background: entry.background,
                box_byte_offset: (index * 32) as u32,
                _pad: [0, 0],
            };
            let cb_va = inner.alloc_cbv(&cb, &self.lifecycle)?;
            inner.bind_srv_uav(&[entry.texture.srv_cpu(), mask_tex.srv_cpu()], &[], &self.lifecycle)?;
            unsafe {
                inner.command_list.SetComputeRootConstantBufferView(0, cb_va);
                inner.command_list.SetComputeRootUnorderedAccessView(3, uav_gpu_va);
                inner.command_list.Dispatch(
                    entry.texture.width.div_ceil(16),
                    entry.texture.height.div_ceil(8),
                    1,
                );
            }
        }

        emit_transition(
            &inner.command_list,
            &uav_buffer,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        unsafe {
            inner
                .command_list
                .CopyBufferRegion(&readback_buf, 0, &uav_buffer, 0, byte_size);
        }
        inner.recording_buffers.push(uav_buffer);

        let fence = inner.submit_open_list(&self.lifecycle)?;
        inner.wait_for_fence(fence)?;
        let completed = inner.completed_fence()?;
        let range = D3D12_RANGE {
            Begin: 0,
            End: byte_size as usize,
        };
        let mut ptr = std::ptr::null_mut();
        unsafe { readback_buf.Map(0, Some(&range), Some(&mut ptr)) }
            .map_err(|e| GpuError::from_hresult("Map bounds readback", e))?;
        let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<[u32; 4]>(), entries.len() * 2) };
        let mut results = Vec::with_capacity(entries.len());
        for i in 0..entries.len() {
            results.push((slice[i * 2], slice[i * 2 + 1]));
        }
        let empty = D3D12_RANGE { Begin: 0, End: 0 };
        unsafe { readback_buf.Unmap(0, Some(&empty)) };
        drop(inner);
        ResourceLifecycle::reclaim_completed_unlocked(&self.lifecycle, completed);
        Ok(results)
    }

    pub fn render_layer_thumbnail(
        &self,
        thumb_size: u32,
        base: Option<( [f32; 4], &Arc<GpuTexture> )>,
        tiles: &[ThumbDrawQuad<'_>],
    ) -> Result<Vec<u8>, GpuError> {
        let size = thumb_size.max(1);
        let target = self.create_texture(size, size, TextureFormat::Rgba8Unorm, true)?;
        let rtv = target.rtv_cpu().expect("Render target missing RTV");

        let mut inner = self.inner.lock();
        inner.acquire_and_begin_list(&self.lifecycle)?;
        let draws = tiles.len() + usize::from(base.is_some());
        inner.ensure_ring_space((draws + 1) * 256, draws, &self.lifecycle)?;
        inner.recording_refs.push(target.clone());
        target.transition(&inner.command_list, D3D12_RESOURCE_STATE_RENDER_TARGET, false);

        let viewport = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: size as f32,
            Height: size as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let scissor = windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: size as i32,
            bottom: size as i32,
        };

        let gfx_sig = inner.pipelines.graphics_root_sig.clone();
        let pso = inner.pipelines.display_tile_rgba8.clone();
        unsafe {
            inner
                .command_list
                .ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0], None);
            inner.command_list.SetGraphicsRootSignature(&gfx_sig);
            inner.command_list.SetPipelineState(&pso);
            inner
                .command_list
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            inner.command_list.RSSetViewports(&[viewport]);
            inner.command_list.RSSetScissorRects(&[scissor]);
            inner.command_list.OMSetRenderTargets(1, Some(&rtv), false, None);
        }

        let ps_opts = [0.0f32, 1.0, 0.0, 0.0];
        let ps_cb = inner.alloc_cbv(&ps_opts, &self.lifecycle)?;

        if let Some((area, base_tex)) = base {
            Self::draw_thumb_quad(
                &mut inner,
                &self.lifecycle,
                base_tex,
                area,
                [0.0, 0.0, 1.0, 1.0],
                size as f32,
                ps_cb,
            )?;
        }
        for quad in tiles {
            Self::draw_thumb_quad(
                &mut inner,
                &self.lifecycle,
                quad.texture,
                quad.doc_rect,
                quad.uv_rect,
                size as f32,
                ps_cb,
            )?;
        }

        let fence = inner.submit_open_list(&self.lifecycle)?;
        inner.wait_for_fence(fence)?;
        drop(inner);

        self.read_texture_bytes(&target)
    }

    fn draw_thumb_quad(
        inner: &mut GpuInner,
        lifecycle: &Arc<Mutex<ResourceLifecycle>>,
        tex: &Arc<GpuTexture>,
        rect: [f32; 4],
        uv: [f32; 4],
        size: f32,
        ps_cb: u64,
    ) -> Result<(), GpuError> {
        inner.recording_refs.push(tex.clone());
        tex.transition(
            &inner.command_list,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            false,
        );
        let vp = ViewportConstants {
            box_rect: rect,
            view: [size, size, 0.0, 0.0],
            uv,
            row_x: [1.0, 0.0, 0.0, 0.0],
            row_y: [0.0, 1.0, 0.0, 0.0],
        };
        let vs_cb = inner.alloc_cbv(&vp, lifecycle)?;
        let (cpu_desc, gpu_desc) = inner.alloc_descriptors(1, lifecycle)?;
        unsafe {
            inner.device.CopyDescriptorsSimple(
                1,
                cpu_desc,
                tex.srv_cpu(),
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            );
            inner.command_list.SetGraphicsRootConstantBufferView(0, vs_cb);
            inner.command_list.SetGraphicsRootConstantBufferView(1, ps_cb);
            inner
                .command_list
                .SetGraphicsRootDescriptorTable(2, gpu_desc);
            inner.command_list.DrawInstanced(4, 1, 0, 0);
        }
        Ok(())
    }

    /// Renders `pre_batch` (if any) and `scene` into a persistent `Rgba8Unorm` or `Bgra8Unorm`
    /// render-target texture, waiting on the GPU fence without CPU readback.
    pub fn render_scene_to_texture(
        &self,
        target: &Arc<GpuTexture>,
        pre_batch: Option<GpuBatch>,
        scene: &RenderScene<'_>,
    ) -> Result<(), GpuError> {
        let rtv = target.rtv_cpu().ok_or_else(|| {
            GpuError::InvalidArg("render_scene_to_texture requires render_target = true".into())
        })?;
        let rgba8_target = match target.format {
            TextureFormat::Rgba8Unorm => true,
            TextureFormat::Bgra8Unorm => false,
            other => {
                return Err(GpuError::InvalidArg(format!(
                    "Unsupported render_scene_to_texture target format: {other:?}"
                )))
            }
        };

        let mut inner = self.inner.lock();
        inner.acquire_and_begin_list(&self.lifecycle)?;
        if let Some(batch) = pre_batch {
            self.encode_batch_commands(&mut inner, &batch)?;
        }
        inner.recording_refs.push(target.clone());
        target.transition(&inner.command_list, D3D12_RESOURCE_STATE_RENDER_TARGET, false);
        self.encode_scene_render(
            &mut inner,
            rtv,
            target.width,
            target.height,
            rgba8_target,
            scene,
        )?;
        let fence = inner.submit_open_list(&self.lifecycle)?;
        inner.wait_for_fence(fence)?;
        let completed = inner.completed_fence()?;
        drop(inner);
        ResourceLifecycle::reclaim_completed_unlocked(&self.lifecycle, completed);
        Ok(())
    }

    pub fn render_scene_to_rgba(
        &self,
        width_px: u32,
        height_px: u32,
        pre_batch: Option<GpuBatch>,
        scene: &RenderScene<'_>,
    ) -> Result<Vec<u8>, GpuError> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        let target = self.create_texture(w, h, TextureFormat::Rgba8Unorm, true)?;
        self.render_scene_to_texture(&target, pre_batch, scene)?;
        self.read_texture_bytes(&target)
    }

    pub(crate) fn encode_scene_render(
        &self,
        inner: &mut GpuInner,
        rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
        width_px: u32,
        height_px: u32,
        rgba8_target: bool,
        scene: &RenderScene<'_>,
    ) -> Result<(), GpuError> {
        let has_selection = usize::from(scene.selection.is_some());
        let draws = scene.tiles.len() + 1 + has_selection;
        inner.ensure_ring_space((draws + 1 + has_selection) * 256, draws, &self.lifecycle)?;
        let matte = scene.viewport.matte_color;
        let clear_color = [matte[0], matte[1], matte[2], 1.0f32];
        let viewport = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width_px as f32,
            Height: height_px as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let scissor = windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: width_px as i32,
            bottom: height_px as i32,
        };

        let gfx_sig = inner.pipelines.graphics_root_sig.clone();
        unsafe {
            inner.command_list.ClearRenderTargetView(rtv, &clear_color, None);
            inner.command_list.SetGraphicsRootSignature(&gfx_sig);
            inner
                .command_list
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            inner.command_list.RSSetViewports(&[viewport]);
            inner.command_list.RSSetScissorRects(&[scissor]);
            inner.command_list.OMSetRenderTargets(1, Some(&rtv), false, None);
        }

        let sx = if scene.viewport.flipped_h { -1.0f32 } else { 1.0f32 };
        let sy = if scene.viewport.flipped_v { -1.0f32 } else { 1.0f32 };
        let c = scene.viewport.rotation.cos() * scene.viewport.zoom;
        let s = scene.viewport.rotation.sin() * scene.viewport.zoom;
        let a = sx * c;
        let b = sy * s;
        let c_m = -sx * s;
        let d = sy * c;
        let row_x = [a, c_m, scene.viewport.offset_x, 0.0];
        let row_y = [b, d, scene.viewport.offset_y, 0.0];
        let dpi_x = scene.viewport.dpi_scale_x.max(0.5);
        let dpi_y = scene.viewport.dpi_scale_y.max(0.5);
        let view_dips = [width_px as f32 / dpi_x, height_px as f32 / dpi_y, 0.0, 0.0];
        let scale = dpi_x.max(1.0);

        let doc_w = scene.doc_width as f32;
        let doc_h = scene.doc_height as f32;

        // Ground and visible tiles.
        let tile_pso = if rgba8_target {
            inner.pipelines.display_tile_rgba8.clone()
        } else {
            inner.pipelines.display_tile_bgra8.clone()
        };
        let tile_ps_opts = [1.0f32, 8.0 * scale, scene.color_space as u32 as f32, 0.0];
        let tile_ps_cb = inner.alloc_cbv(&tile_ps_opts, &self.lifecycle)?;
        unsafe { inner.command_list.SetPipelineState(&tile_pso) };

        let ground_vp = ViewportConstants {
            box_rect: [0.0, 0.0, doc_w, doc_h],
            view: view_dips,
            uv: [0.0, 0.0, 1.0, 1.0],
            row_x,
            row_y,
        };
        Self::draw_scene_quad(
            inner,
            &self.lifecycle,
            scene.ground,
            &ground_vp,
            tile_ps_cb,
        )?;

        for tile in &scene.tiles {
            let tvp = ViewportConstants {
                box_rect: tile.doc_rect,
                view: view_dips,
                uv: tile.uv_rect,
                row_x,
                row_y,
            };
            Self::draw_scene_quad(inner, &self.lifecycle, tile.texture, &tvp, tile_ps_cb)?;
        }

        // Selection marching ants.
        if let Some(sel) = &scene.selection {
            let edge_pso = if rgba8_target {
                inner.pipelines.selection_edge_rgba8.clone()
            } else {
                inner.pipelines.selection_edge_bgra8.clone()
            };
            let step_doc = 1.25 / scene.viewport.zoom.max(0.01);
            let edge_ps = SelectionEdgeConstants {
                opt: [step_doc, step_doc, 8.0 * scale, scene.viewport.ants_phase],
                mapping: sel.mapping,
                canvas: sel.canvas_size,
                _pad: [0, 0],
            };
            let edge_vp = ViewportConstants {
                box_rect: sel.bounds,
                view: view_dips,
                uv: sel.bounds,
                row_x,
                row_y,
            };
            let edge_ps_cb = inner.alloc_cbv(&edge_ps, &self.lifecycle)?;
            unsafe { inner.command_list.SetPipelineState(&edge_pso) };
            Self::draw_scene_quad(inner, &self.lifecycle, sel.texture, &edge_vp, edge_ps_cb)?;
        }

        Ok(())
    }

    fn draw_scene_quad(
        inner: &mut GpuInner,
        lifecycle: &Arc<Mutex<ResourceLifecycle>>,
        tex: &Arc<GpuTexture>,
        vp: &ViewportConstants,
        ps_cb: u64,
    ) -> Result<(), GpuError> {
        inner.recording_refs.push(tex.clone());
        tex.transition(
            &inner.command_list,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            false,
        );
        let vs_cb = inner.alloc_cbv(vp, lifecycle)?;
        let (cpu_desc, gpu_desc) = inner.alloc_descriptors(1, lifecycle)?;
        unsafe {
            inner.device.CopyDescriptorsSimple(
                1,
                cpu_desc,
                tex.srv_cpu(),
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            );
            inner.command_list.SetGraphicsRootConstantBufferView(0, vs_cb);
            inner.command_list.SetGraphicsRootConstantBufferView(1, ps_cb);
            inner
                .command_list
                .SetGraphicsRootDescriptorTable(2, gpu_desc);
            inner.command_list.DrawInstanced(4, 1, 0, 0);
        }
        Ok(())
    }

    fn supports_uav_load(&self, format: TextureFormat) -> bool {
        match format {
            TextureFormat::Rgba8Unorm => self.typed_uav_rgba8,
            TextureFormat::Rgba16Float => self.typed_uav_rgba16f,
            TextureFormat::R16Float => self.typed_uav_r16f,
            TextureFormat::Rgba32Float => self.typed_uav_rgba32f,
            _ => false,
        }
    }

    fn submit_batch(&self, batch: GpuBatch) -> Result<u64, GpuError> {
        if batch.commands.is_empty() {
            return Ok(0);
        }
        let mut inner = self.inner.lock();
        inner.acquire_and_begin_list(&self.lifecycle)?;
        self.encode_batch_commands(&mut inner, &batch)?;
        inner.submit_open_list(&self.lifecycle)
    }

    pub(crate) fn encode_batch_commands(
        &self,
        inner: &mut GpuInner,
        batch: &GpuBatch,
    ) -> Result<(), GpuError> {
        for cmd in &batch.commands {
            match cmd {
                GpuCommand::CopyTexture { .. } | GpuCommand::CopyTextureRegion { .. }
                    | GpuCommand::UploadTexture { .. } => {}
                _ => {
                    let payload = match cmd {
                        GpuCommand::Paint { dabs, .. } => std::mem::size_of_val(dabs.as_slice()).max(16),
                        GpuCommand::FilterSmudgeColor { weights, .. } => std::mem::size_of_val(weights.as_slice()).max(16),
                        GpuCommand::Smudge { .. } => std::mem::size_of::<DabGpu>(),
                        _ => 0,
                    };
                    // At most one CBV, one structured payload and five SRV/UAV descriptors per dispatch.
                    inner.ensure_ring_space(256 + payload, 5, &self.lifecycle)?;
                }
            }
            match cmd {
                GpuCommand::FillTex { dst, color } => {
                    dst.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    let cb = inner.alloc_cbv(color, &self.lifecycle)?;
                    inner.bind_srv_uav(&[], &[dst.uav_cpu()], &self.lifecycle)?;
                    let pso = inner.pipelines.fill_tex.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner
                            .command_list
                            .Dispatch(dst.width.div_ceil(16), dst.height.div_ceil(8), 1);
                    }
                }
                GpuCommand::CopyTexture { src, dst } => {
                    src.transition(&inner.command_list, D3D12_RESOURCE_STATE_COPY_SOURCE, false);
                    dst.transition(&inner.command_list, D3D12_RESOURCE_STATE_COPY_DEST, false);
                    unsafe {
                        inner
                            .command_list
                            .CopyResource(dst.resource(), src.resource());
                    }
                }
                GpuCommand::CopyTextureRegion { src, dst, region } => {
                    inner.copy_texture_region_internal(src, dst, *region);
                }
                GpuCommand::UploadTexture {
                    dst,
                    bytes,
                    row_pitch,
                } => {
                    inner.encode_upload(dst, bytes, *row_pitch, &self.lifecycle)?;
                }
                GpuCommand::Paint {
                    dst,
                    original,
                    coverage,
                    selection,
                    mask_mapping,
                    region,
                    params,
                    dabs,
                } => {
                    let sel = selection.as_ref().unwrap_or(&self.full_mask);
                    let use_pingpong = !self.supports_uav_load(coverage.format);
                    let pp_scratch = if use_pingpong {
                        Some(inner.prepare_pingpong_copy(coverage, &self.lifecycle)?)
                    } else {
                        None
                    };
                    dst.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    coverage.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    original.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    sel.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    if let Some(ref sc) = pp_scratch {
                        sc.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    }

                    let cb_data = PaintConstants {
                        region: *region,
                        s: *params,
                        mask_mapping: *mask_mapping,
                    };
                    let cb = inner.alloc_cbv(&cb_data, &self.lifecycle)?;
                    let dab_va = inner.alloc_structured(dabs, 16, &self.lifecycle)?;

                    if let Some(ref sc) = pp_scratch {
                        inner.bind_srv_uav(
                            &[original.srv_cpu(), sel.srv_cpu(), sc.srv_cpu()],
                            &[dst.uav_cpu(), coverage.uav_cpu()],
                            &self.lifecycle,
                        )?;
                    } else {
                        inner.bind_srv_uav(
                            &[original.srv_cpu(), sel.srv_cpu()],
                            &[dst.uav_cpu(), coverage.uav_cpu()],
                            &self.lifecycle,
                        )?;
                    }
                    let pso = if use_pingpong {
                        inner.pipelines.paint_pingpong.clone()
                    } else {
                        inner.pipelines.paint.clone()
                    };
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner.command_list.SetComputeRootShaderResourceView(4, dab_va);
                        inner.command_list.Dispatch(
                            region.area[2].div_ceil(16),
                            region.area[3].div_ceil(8),
                            1,
                        );
                    }
                }
                GpuCommand::PaintWillow {
                    dst,
                    original,
                    mask,
                    ink,
                    flags,
                } => {
                    dst.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    original.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    mask.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    let cb_data = WillowConstants {
                        ink: *ink,
                        flags: *flags,
                        _pad: [0; 3],
                    };
                    let cb = inner.alloc_cbv(&cb_data, &self.lifecycle)?;
                    inner.bind_srv_uav(
                        &[original.srv_cpu(), mask.srv_cpu()],
                        &[dst.uav_cpu()],
                        &self.lifecycle,
                    )?;
                    let pso = inner.pipelines.paint_willow.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner
                            .command_list
                            .Dispatch(dst.width.div_ceil(16), dst.height.div_ceil(8), 1);
                    }
                }
                GpuCommand::ReduceSmudgeColor {
                    source,
                    reduced,
                    area,
                } => {
                    reduced.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    source.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    let cb = inner.alloc_cbv(area, &self.lifecycle)?;
                    inner.bind_srv_uav(&[source.srv_cpu()], &[reduced.uav_cpu()], &self.lifecycle)?;
                    let pso = inner.pipelines.reduce_smudge_color.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner
                            .command_list
                            .Dispatch(
                                area[0].div_ceil(area[2]).min(reduced.width).div_ceil(16),
                                area[1].div_ceil(area[2]).min(reduced.height).div_ceil(8),
                                1,
                            );
                    }
                }
                GpuCommand::FilterSmudgeColor {
                    source,
                    filtered,
                    area,
                    weights,
                } => {
                    filtered.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    source.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    let cb = inner.alloc_cbv(area, &self.lifecycle)?;
                    let w_va = inner.alloc_structured(weights, 16, &self.lifecycle)?;
                    inner.bind_srv_uav(&[source.srv_cpu()], &[filtered.uav_cpu()], &self.lifecycle)?;
                    let pso = inner.pipelines.filter_smudge_color.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner.command_list.SetComputeRootShaderResourceView(4, w_va);
                        inner
                            .command_list
                            .Dispatch(
                                area[0].min(filtered.width).div_ceil(16),
                                area[1].min(filtered.height).div_ceil(8),
                                1,
                            );
                    }
                }
                GpuCommand::Smudge {
                    dst,
                    snapshot,
                    selection,
                    filtered,
                    mask_mapping,
                    region,
                    params,
                    dab,
                } => {
                    let sel = selection.as_ref().unwrap_or(&self.full_mask);
                    let use_pingpong = !self.supports_uav_load(dst.format);
                    let pp_scratch = if use_pingpong {
                        Some(inner.prepare_pingpong_copy(dst, &self.lifecycle)?)
                    } else {
                        None
                    };
                    dst.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    snapshot.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    sel.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    filtered.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    if let Some(ref sc) = pp_scratch {
                        sc.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    }
                    let cb_data = PaintConstants {
                        region: *region,
                        s: *params,
                        mask_mapping: *mask_mapping,
                    };
                    let cb = inner.alloc_cbv(&cb_data, &self.lifecycle)?;
                    let dab_va = inner.alloc_structured(&[*dab], 16, &self.lifecycle)?;
                    if let Some(ref sc) = pp_scratch {
                        inner.bind_srv_uav(
                            &[snapshot.srv_cpu(), sel.srv_cpu(), filtered.srv_cpu(), sc.srv_cpu()],
                            &[dst.uav_cpu()],
                            &self.lifecycle,
                        )?;
                    } else {
                        inner.bind_srv_uav(
                            &[snapshot.srv_cpu(), sel.srv_cpu(), filtered.srv_cpu()],
                            &[dst.uav_cpu()],
                            &self.lifecycle,
                        )?;
                    }
                    let pso = if use_pingpong {
                        inner.pipelines.smudge_pingpong.clone()
                    } else {
                        inner.pipelines.smudge.clone()
                    };
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner.command_list.SetComputeRootShaderResourceView(4, dab_va);
                        inner.command_list.Dispatch(
                            region.area[2].div_ceil(16),
                            region.area[3].div_ceil(8),
                            1,
                        );
                    }
                }
                GpuCommand::LoadSmudgeTile { original, working } => {
                    working.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    original.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    inner.bind_srv_uav(&[original.srv_cpu()], &[working.uav_cpu()], &self.lifecycle)?;
                    let pso = inner.pipelines.load_smudge_tile.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner
                            .command_list
                            .Dispatch(working.width.div_ceil(16), working.height.div_ceil(8), 1);
                    }
                }
                GpuCommand::ResolveSmudgeTile {
                    working,
                    original,
                    dst,
                    selection,
                    mask_mapping,
                    region,
                    settings,
                } => {
                    let sel = selection.as_ref().unwrap_or(&self.full_mask);
                    dst.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    working.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    original.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    sel.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    let cb_data = ResolveSmudgeConstants {
                        region: *region,
                        settings: *settings,
                        mask_mapping: *mask_mapping,
                    };
                    let cb = inner.alloc_cbv(&cb_data, &self.lifecycle)?;
                    inner.bind_srv_uav(
                        &[working.srv_cpu(), original.srv_cpu(), sel.srv_cpu()],
                        &[dst.uav_cpu()],
                        &self.lifecycle,
                    )?;
                    let pso = inner.pipelines.resolve_smudge_tile.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner.command_list.Dispatch(
                            region.area[2].div_ceil(16),
                            region.area[3].div_ceil(8),
                            1,
                        );
                    }
                }
                GpuCommand::ApplyLayerMask { out, color, mask } => {
                    out.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    color.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    mask.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    inner.bind_srv_uav(
                        &[color.srv_cpu(), mask.srv_cpu()],
                        &[out.uav_cpu()],
                        &self.lifecycle,
                    )?;
                    let pso = inner.pipelines.apply_layer_mask.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner
                            .command_list
                            .Dispatch(out.width.div_ceil(16), out.height.div_ceil(8), 1);
                    }
                }
                GpuCommand::InvertLayerMask { out, mask } => {
                    out.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    mask.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    inner.bind_srv_uav(&[mask.srv_cpu()], &[out.uav_cpu()], &self.lifecycle)?;
                    let pso = inner.pipelines.invert_layer_mask.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner
                            .command_list
                            .Dispatch(out.width.div_ceil(16), out.height.div_ceil(8), 1);
                    }
                }
                GpuCommand::PasteLayerMask {
                    out,
                    old,
                    paste,
                    selection,
                    mask_mapping,
                    origin,
                } => {
                    let sel = selection.as_ref().unwrap_or(&self.full_mask);
                    out.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    old.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    paste.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    sel.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    let cb_data = PasteMaskConstants {
                        origin: *origin,
                        _pad: [0, 0],
                        mapping: *mask_mapping,
                    };
                    let cb = inner.alloc_cbv(&cb_data, &self.lifecycle)?;
                    inner.bind_srv_uav(
                        &[old.srv_cpu(), paste.srv_cpu(), sel.srv_cpu()],
                        &[out.uav_cpu()],
                        &self.lifecycle,
                    )?;
                    let pso = inner.pipelines.paste_layer_mask.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner
                            .command_list
                            .Dispatch(out.width.div_ceil(16), out.height.div_ceil(8), 1);
                    }
                }
                GpuCommand::Composite {
                    dst,
                    src,
                    opacity,
                    blend_mode,
                    atop,
                } => {
                    let use_pingpong = !self.supports_uav_load(dst.format);
                    let pp_scratch = if use_pingpong {
                        Some(inner.prepare_pingpong_copy(dst, &self.lifecycle)?)
                    } else {
                        None
                    };
                    dst.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    src.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    if let Some(ref sc) = pp_scratch {
                        sc.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    }
                    let params = [*opacity, *blend_mode as f32, if *atop { 1.0 } else { 0.0 }, 0.0];
                    let cb = inner.alloc_cbv(&params, &self.lifecycle)?;
                    if let Some(ref sc) = pp_scratch {
                        inner.bind_srv_uav(
                            &[src.srv_cpu(), sc.srv_cpu()],
                            &[dst.uav_cpu()],
                            &self.lifecycle,
                        )?;
                    } else {
                        inner.bind_srv_uav(&[src.srv_cpu()], &[dst.uav_cpu()], &self.lifecycle)?;
                    }
                    let pso = if use_pingpong {
                        inner.pipelines.composite_pingpong.clone()
                    } else {
                        inner.pipelines.composite.clone()
                    };
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner
                            .command_list
                            .Dispatch(dst.width.div_ceil(16), dst.height.div_ceil(8), 1);
                    }
                }
                GpuCommand::BakeMergeBackdrop {
                    layer,
                    backdrop,
                    appearance,
                } => {
                    let use_pingpong = !self.supports_uav_load(layer.format);
                    let pp_scratch = if use_pingpong {
                        Some(inner.prepare_pingpong_copy(layer, &self.lifecycle)?)
                    } else {
                        None
                    };
                    layer.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    backdrop.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    appearance.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    if let Some(ref sc) = pp_scratch {
                        sc.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    }
                    if let Some(ref sc) = pp_scratch {
                        inner.bind_srv_uav(
                            &[backdrop.srv_cpu(), appearance.srv_cpu(), sc.srv_cpu()],
                            &[layer.uav_cpu()],
                            &self.lifecycle,
                        )?;
                    } else {
                        inner.bind_srv_uav(
                            &[backdrop.srv_cpu(), appearance.srv_cpu()],
                            &[layer.uav_cpu()],
                            &self.lifecycle,
                        )?;
                    }
                    let pso = if use_pingpong {
                        inner.pipelines.bake_merge_backdrop_pingpong.clone()
                    } else {
                        inner.pipelines.bake_merge_backdrop.clone()
                    };
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner
                            .command_list
                            .Dispatch(layer.width.div_ceil(16), layer.height.div_ceil(8), 1);
                    }
                }
                GpuCommand::ThumbnailGround { out, ground } => {
                    out.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    ground.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    inner.bind_srv_uav(&[ground.srv_cpu()], &[out.uav_cpu()], &self.lifecycle)?;
                    let pso = inner.pipelines.thumbnail_ground.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner
                            .command_list
                            .Dispatch(out.width.div_ceil(16), out.height.div_ceil(8), 1);
                    }
                }
                GpuCommand::ThumbnailTile {
                    out,
                    tile,
                    ground,
                    region,
                    scale,
                } => {
                    let use_pingpong = !self.supports_uav_load(out.format);
                    let pp_scratch = if use_pingpong {
                        Some(inner.prepare_pingpong_copy(out, &self.lifecycle)?)
                    } else {
                        None
                    };
                    out.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    tile.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    ground.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    if let Some(ref sc) = pp_scratch {
                        sc.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    }
                    let cb_data = ThumbTileConstants {
                        region: *region,
                        scale: *scale,
                        _pad: [0.0, 0.0],
                    };
                    let cb = inner.alloc_cbv(&cb_data, &self.lifecycle)?;
                    if let Some(ref sc) = pp_scratch {
                        inner.bind_srv_uav(
                            &[tile.srv_cpu(), ground.srv_cpu(), sc.srv_cpu()],
                            &[out.uav_cpu()],
                            &self.lifecycle,
                        )?;
                    } else {
                        inner.bind_srv_uav(
                            &[tile.srv_cpu(), ground.srv_cpu()],
                            &[out.uav_cpu()],
                            &self.lifecycle,
                        )?;
                    }
                    let dispatch_w = out.width.saturating_sub(region[2]).max(1);
                    let dispatch_h = out.height.saturating_sub(region[3]).max(1);
                    let pso = if use_pingpong {
                        inner.pipelines.thumbnail_tile_pingpong.clone()
                    } else {
                        inner.pipelines.thumbnail_tile.clone()
                    };
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner
                            .command_list
                            .Dispatch(dispatch_w.div_ceil(16), dispatch_h.div_ceil(8), 1);
                    }
                }
                GpuCommand::ThumbnailResolve { out, sums } => {
                    out.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    sums.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    inner.bind_srv_uav(&[sums.srv_cpu()], &[out.uav_cpu()], &self.lifecycle)?;
                    let pso = inner.pipelines.thumbnail_resolve.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner
                            .command_list
                            .Dispatch(out.width.div_ceil(16), out.height.div_ceil(8), 1);
                    }
                }
                GpuCommand::Lift {
                    dst,
                    src,
                    selection,
                    mask_mapping,
                    region,
                } => {
                    let sel = selection.as_ref().unwrap_or(&self.full_mask);
                    dst.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    src.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    sel.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    let cb_data = LiftConstants {
                        r: *region,
                        mask_mapping: *mask_mapping,
                    };
                    let cb = inner.alloc_cbv(&cb_data, &self.lifecycle)?;
                    inner.bind_srv_uav(&[src.srv_cpu(), sel.srv_cpu()], &[dst.uav_cpu()], &self.lifecycle)?;
                    let pso = inner.pipelines.lift.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner.command_list.Dispatch(
                            region.area[2].div_ceil(16),
                            region.area[3].div_ceil(8),
                            1,
                        );
                    }
                }
                GpuCommand::Warp {
                    dst,
                    src,
                    floating,
                    selection,
                    mask_mapping,
                    origin,
                    warp,
                } => {
                    let sel = selection.as_ref().unwrap_or(&self.full_mask);
                    dst.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    src.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    floating.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    sel.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    let cb_data = WarpConstants {
                        origin: *origin,
                        w: *warp,
                        mask_mapping: *mask_mapping,
                    };
                    let cb = inner.alloc_cbv(&cb_data, &self.lifecycle)?;
                    inner.bind_srv_uav(
                        &[src.srv_cpu(), floating.srv_cpu(), sel.srv_cpu()],
                        &[dst.uav_cpu()],
                        &self.lifecycle,
                    )?;
                    let pso = inner.pipelines.warp.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner
                            .command_list
                            .Dispatch(dst.width.div_ceil(16), dst.height.div_ceil(8), 1);
                    }
                }
                GpuCommand::EditSelection {
                    dst,
                    src,
                    selection,
                    mask_mapping,
                    region,
                    color,
                    mode,
                } => {
                    let sel = selection.as_ref().unwrap_or(&self.full_mask);
                    dst.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    src.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    sel.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    let cb_data = EditSelConstants {
                        r: *region,
                        color: *color,
                        mode: *mode,
                        _pad: [0; 3],
                        mask_mapping: *mask_mapping,
                    };
                    let cb = inner.alloc_cbv(&cb_data, &self.lifecycle)?;
                    inner.bind_srv_uav(&[src.srv_cpu(), sel.srv_cpu()], &[dst.uav_cpu()], &self.lifecycle)?;
                    let pso = inner.pipelines.edit_selection.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner.command_list.Dispatch(
                            region.area[2].div_ceil(16),
                            region.area[3].div_ceil(8),
                            1,
                        );
                    }
                }
                GpuCommand::ApplyGradient {
                    dst,
                    src,
                    selection,
                    ramp,
                    mask_mapping,
                    region,
                    geometry,
                    settings,
                } => {
                    let sel = selection.as_ref().unwrap_or(&self.full_mask);
                    dst.transition(&inner.command_list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true);
                    src.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    sel.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    ramp.transition(&inner.command_list, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, false);
                    let cb_data = GradientConstants {
                        region: *region,
                        geometry: *geometry,
                        settings: *settings,
                        mask_mapping: *mask_mapping,
                    };
                    let cb = inner.alloc_cbv(&cb_data, &self.lifecycle)?;
                    inner.bind_srv_uav(
                        &[src.srv_cpu(), sel.srv_cpu(), ramp.srv_cpu()],
                        &[dst.uav_cpu()],
                        &self.lifecycle,
                    )?;
                    let pso = inner.pipelines.apply_gradient.clone();
                    unsafe {
                        inner.command_list.SetPipelineState(&pso);
                        inner.command_list.SetComputeRootConstantBufferView(0, cb);
                        inner.command_list.Dispatch(
                            region.area[2].div_ceil(16),
                            region.area[3].div_ceil(8),
                            1,
                        );
                    }
                }
            }
            cmd.collect_refs(&mut inner.recording_refs);
        }
        Ok(())
    }

    pub(crate) fn alloc_rtv_slot(&self) -> Result<crate::descriptors::CpuSlot, GpuError> {
        self.lifecycle.lock().rtv_cpu.alloc()
    }

    pub(crate) fn free_rtv_slot(&self, slot: crate::descriptors::CpuSlot) {
        self.lifecycle.lock().rtv_cpu.free(slot);
    }

    pub(crate) fn is_fence_complete(&self, fence: u64) -> Result<bool, GpuError> {
        Ok(self.inner.lock().completed_fence()? >= fence)
    }

    pub(crate) fn wait_for_fence_unlocked_check(&self, fence: u64) -> Result<(), GpuError> {
        self.wait_for_fence(fence)
    }

    pub(crate) fn present_to_backbuffer(
        &self,
        pre_batch: Option<GpuBatch>,
        backbuffer: &ID3D12Resource,
        rtv_cpu: D3D12_CPU_DESCRIPTOR_HANDLE,
        width_px: u32,
        height_px: u32,
        scene: &RenderScene<'_>,
    ) -> Result<u64, GpuError> {
        let mut inner = self.inner.lock();
        inner.acquire_and_begin_list(&self.lifecycle)?;
        if let Some(batch) = pre_batch {
            self.encode_batch_commands(&mut inner, &batch)?;
        }
        emit_transition(
            &inner.command_list,
            backbuffer,
            D3D12_RESOURCE_STATE_PRESENT,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        );

        self.encode_scene_render(&mut inner, rtv_cpu, width_px, height_px, false, scene)?;

        emit_transition(
            &inner.command_list,
            backbuffer,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_PRESENT,
        );
        inner.submit_open_list(&self.lifecycle)
    }
}

fn select_adapter_and_device(
    factory: &IDXGIFactory4,
    prefer_warp: bool,
) -> Result<(IDXGIAdapter3, ID3D12Device), GpuError> {
    if !prefer_warp {
        if let Ok(factory6) = factory.cast::<IDXGIFactory6>() {
            let mut idx = 0u32;
            while let Ok(adapter) = unsafe {
                factory6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                    idx,
                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                )
            } {
                idx += 1;
                if let Ok(desc) = unsafe { adapter.GetDesc1() } {
                    if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                        continue;
                    }
                }
                let mut dev: Option<ID3D12Device> = None;
                if unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut dev) }.is_ok() {
                    if let (Some(device), Ok(adapter3)) = (dev, adapter.cast::<IDXGIAdapter3>()) {
                        return Ok((adapter3, device));
                    }
                }
            }
        }
    }

    let warp: IDXGIAdapter1 = unsafe { factory.EnumWarpAdapter() }
        .map_err(|e| GpuError::from_hresult("EnumWarpAdapter", e))?;
    let mut dev: Option<ID3D12Device> = None;
    unsafe { D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_12_0, &mut dev) }
        .map_err(|e| GpuError::from_hresult("D3D12CreateDevice (WARP)", e))?;
    let device = dev.ok_or_else(|| GpuError::AdapterNotFound("D3D12CreateDevice returned None".into()))?;
    let adapter3 = warp
        .cast::<IDXGIAdapter3>()
        .map_err(|e| GpuError::from_hresult("IDXGIAdapter3 cast", e))?;
    Ok((adapter3, device))
}

fn check_uav_load_format(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: format,
        Support1: D3D12_FORMAT_SUPPORT1_NONE,
        Support2: D3D12_FORMAT_SUPPORT2_NONE,
    };
    let ok = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            (&mut support as *mut D3D12_FEATURE_DATA_FORMAT_SUPPORT).cast(),
            std::mem::size_of::<D3D12_FEATURE_DATA_FORMAT_SUPPORT>() as u32,
        )
    }
    .is_ok();
    ok && (support.Support2 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD) != D3D12_FORMAT_SUPPORT2_NONE
}

fn emit_transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    let barriers = [D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }];
    unsafe {
        list.ResourceBarrier(&barriers);
        let [barrier] = barriers;
        let mut t = std::mem::ManuallyDrop::into_inner(barrier.Anonymous.Transition);
        std::mem::ManuallyDrop::drop(&mut t.pResource);
    }
}

pub fn align_upload_row_pitch(row_bytes: usize) -> usize {
    align_up(row_bytes, D3D12_TEXTURE_DATA_PITCH_ALIGNMENT as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RenderTile, SceneColorSpace, ViewportParams};

    #[test]
    fn removed_warp_device_rejects_fences_and_recreates() {
        // D3D12 devices are per-process/adapter singletons. Never remove a device
        // used by another GPU test, even when all tests use WARP.
        const CHILD: &str = "INKSTONE_TEST_REMOVED_WARP_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "context::tests::removed_warp_device_rejects_fences_and_recreates"])
                .env(CHILD, "1")
                .env("INKSTONE_USE_WARP", "1")
                .status().unwrap();
            assert!(status.success());
            return;
        }
        let ctx = GpuContext::new().unwrap();
        {
            let inner = ctx.inner.lock();
            let device: ID3D12Device5 = inner.device.cast().unwrap();
            unsafe { device.RemoveDevice(); }
        }
        assert!(ctx.check_device().is_err());
        assert!(ctx.wait_for_fence(0).is_err());
        assert!(ctx.wait_for_fence(1_000_000).is_err());
        assert!(ctx.is_fence_complete(1).is_err());
        drop(ctx);
        GpuContext::new().unwrap().sync().unwrap();
    }

    #[test]
    fn canvas_can_follow_compute_at_a_ring_boundary() {
        let ctx = GpuContext::new().unwrap();
        ctx.sync().unwrap();
        {
            let mut inner = ctx.inner.lock();
            let device = inner.device.clone();
            inner.upload_ring = UploadRingBuffer::new(&device, 4096).unwrap();
            inner.srv_uav_ring = ShaderVisibleRingHeap::new(&device, 16).unwrap();
        }
        let tile = ctx.create_document_tile().unwrap();
        let mut batch = ctx.begin_batch();
        for _ in 0..15 {
            batch.fill_texture(&tile, [0.0, 1.0, 0.0, 1.0]);
        }
        let viewport = ViewportParams {
            offset_x: 0.0, offset_y: 0.0, zoom: 1.0, rotation: 0.0,
            dpi_scale_x: 1.0, dpi_scale_y: 1.0, matte_color: [0.0; 4],
            ants_phase: 0.0, flipped_h: false, flipped_v: false, dark_mode: false,
        };
        let tiles = (0..8).map(|x| RenderTile {
            doc_rect: [x as f32, 0.0, 1.0, 1.0], uv_rect: [0.0, 0.0, 1.0, 1.0], texture: &tile,
        }).collect();
        let scene = RenderScene {
            doc_width: 8, doc_height: 1, color_space: SceneColorSpace::Srgb,
            viewport, ground: ctx.paper_tile(), tiles, selection: None,
        };
        let pixels = ctx.render_scene_to_rgba(8, 1, Some(batch), &scene).unwrap();
        assert_eq!(pixels, [0, 255, 0, 255].repeat(8));
    }
}
