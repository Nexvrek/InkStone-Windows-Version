//! C99 ABI types and panic/error helpers matching `include/inkstone_core.h` byte-for-byte.

use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};

use inkstone_engine::{
    Affine2D, Blend, BrushFamily, BrushProfile, BrushSettings, BrushTipShape, CanvasColorSpace,
    CharcoalGrain, EraserSettings, FlatLayerDesc, GradientStop, HslColor, HsvColor, InkColor,
    InkError, LabColor, LayerKind, PointF, RectF, Sample, Tool, Viewport, WandOptions,
};
use uuid::Uuid;

pub const INKSTONE_ABI_VERSION: u32 = 4;

pub type InkBool = u8;
pub const INK_FALSE: InkBool = 0;
pub const INK_TRUE: InkBool = 1;

pub type InkStatus = i32;
pub const INK_OK: InkStatus = 0;
pub const INK_ERR_NULL_POINTER: InkStatus = 1;
pub const INK_ERR_INVALID_ARG: InkStatus = 2;
pub const INK_ERR_INVALID_STATE: InkStatus = 3;
pub const INK_ERR_NOT_FOUND: InkStatus = 4;
pub const INK_ERR_GPU: InkStatus = 5;
pub const INK_ERR_IO: InkStatus = 6;
pub const INK_ERR_FORMAT: InkStatus = 7;
pub const INK_ERR_OUT_OF_MEMORY: InkStatus = 8;
pub const INK_ERR_LOCKED: InkStatus = 9;
pub const INK_ERR_PANIC: InkStatus = 10;
pub const INK_ERR_UNSUPPORTED: InkStatus = 11;

pub type InkColorSpace = i32;
pub type InkBlendMode = i32;
pub type InkLayerKind = i32;
pub type InkTool = i32;
pub type InkBrushFamily = i32;
pub type InkBrushTipShape = i32;
pub type InkBrushPresetGroup = i32;
pub type InkWillowMode = i32;
pub type InkGradientOp = i32;
pub type InkMaskOp = i32;
pub type InkLayerMaskSource = i32;
pub type InkExportFormat = i32;
pub type InkLibrarySort = i32;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InkUuid {
    pub bytes: [u8; 16],
}

impl InkUuid {
    pub const ZERO: Self = Self { bytes: [0; 16] };

    #[inline]
    pub fn from_uuid(u: Uuid) -> Self {
        Self {
            bytes: *u.as_bytes(),
        }
    }

    #[inline]
    pub fn to_uuid(self) -> Uuid {
        Uuid::from_bytes(self.bytes)
    }

    #[inline]
    pub fn to_option_uuid(self) -> Option<Uuid> {
        if self.bytes == [0; 16] {
            None
        } else {
            Some(Uuid::from_bytes(self.bytes))
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct InkByteBuffer {
    pub data: *mut u8,
    pub len: usize,
}

impl Default for InkByteBuffer {
    fn default() -> Self {
        Self {
            data: std::ptr::null_mut(),
            len: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct InkImageBuffer {
    pub pixels: *mut u8,
    pub len: usize,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

impl Default for InkImageBuffer {
    fn default() -> Self {
        Self {
            pixels: std::ptr::null_mut(),
            len: 0,
            width: 0,
            height: 0,
            stride: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkPoint {
    pub x: f32,
    pub y: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl From<RectF> for InkRect {
    fn from(r: RectF) -> Self {
        Self {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct InkAffineTransform {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub tx: f32,
    pub ty: f32,
}

impl From<Affine2D> for InkAffineTransform {
    fn from(t: Affine2D) -> Self {
        Self {
            a: t.a,
            b: t.b,
            c: t.c,
            d: t.d,
            tx: t.tx,
            ty: t.ty,
        }
    }
}

impl From<InkAffineTransform> for Affine2D {
    fn from(t: InkAffineTransform) -> Self {
        Self::new(t.a, t.b, t.c, t.d, t.tx, t.ty)
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkColorC {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl From<InkColor> for InkColorC {
    fn from(c: InkColor) -> Self {
        Self {
            r: c.r,
            g: c.g,
            b: c.b,
            a: 1.0,
        }
    }
}

impl From<InkColorC> for InkColor {
    fn from(c: InkColorC) -> Self {
        Self::new(c.r, c.g, c.b)
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkHsvColor {
    pub h: f32,
    pub s: f32,
    pub v: f32,
}

impl From<HsvColor> for InkHsvColor {
    fn from(c: HsvColor) -> Self {
        Self {
            h: c.h,
            s: c.s,
            v: c.v,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkHslColor {
    pub h: f32,
    pub s: f32,
    pub l: f32,
}

impl From<HslColor> for InkHslColor {
    fn from(c: HslColor) -> Self {
        Self {
            h: c.h,
            s: c.s,
            l: c.l,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkLabColor {
    pub l: f32,
    pub a: f32,
    pub b: f32,
}

impl From<LabColor> for InkLabColor {
    fn from(c: LabColor) -> Self {
        Self {
            l: c.l,
            a: c.a,
            b: c.b,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkPenSample {
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
    pub tilt_x: f32,
    pub tilt_y: f32,
    pub roll: f32,
    pub timestamp: f64,
    pub is_eraser: InkBool,
    pub _pad: [u8; 7],
}

impl From<InkPenSample> for Sample {
    fn from(s: InkPenSample) -> Self {
        Self {
            point: PointF::new(s.x, s.y),
            pressure: s.pressure,
            tilt: [s.tilt_x, s.tilt_y],
            time: s.timestamp,
            roll: s.roll,
            is_eraser: s.is_eraser != 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkBrushProfile {
    pub tip_shape: InkBrushTipShape,
    pub hardness: f32,
    pub roundness: f32,
    pub angle: f32,
    pub spacing: f32,
    pub flow: f32,
    pub size_pressure_min: f32,
    pub size_pressure_curve: f32,
    pub flow_pressure_min: f32,
    pub flow_pressure_curve: f32,
    pub smoothing: f32,
    pub grain_intensity: f32,
    pub grain_size: f32,
    pub follow_direction: InkBool,
    pub pressure_size_enabled: InkBool,
    pub pressure_flow_enabled: InkBool,
    pub pressure_opacity_enabled: InkBool,
    pub tilt_enabled: InkBool,
    pub prediction_ms: u8,
    pub _pad: [u8; 2],
}

impl From<BrushProfile> for InkBrushProfile {
    fn from(p: BrushProfile) -> Self {
        Self {
            tip_shape: p.tip_shape as i32,
            hardness: p.hardness,
            roundness: p.roundness,
            angle: p.angle,
            spacing: p.spacing,
            flow: p.flow,
            size_pressure_min: p.size_pressure_min,
            size_pressure_curve: p.size_pressure_curve,
            flow_pressure_min: p.flow_pressure_min,
            flow_pressure_curve: p.flow_pressure_curve,
            smoothing: p.smoothing,
            grain_intensity: p.grain.intensity,
            grain_size: p.grain.size,
            follow_direction: u8::from(p.follow_direction),
            pressure_size_enabled: u8::from(p.pressure_size_enabled),
            pressure_flow_enabled: u8::from(p.pressure_flow_enabled),
            pressure_opacity_enabled: u8::from(p.pressure_opacity_enabled),
            tilt_enabled: u8::from(p.tilt_enabled),
            prediction_ms: p.prediction_ms,
            _pad: [0; 2],
        }
    }
}

impl TryFrom<InkBrushProfile> for BrushProfile {
    type Error = InkError;

    fn try_from(p: InkBrushProfile) -> Result<Self, Self::Error> {
        let tip_shape = BrushTipShape::from_i32(p.tip_shape)
            .ok_or_else(|| InkError::InvalidArg(format!("无效笔尖形状: {}", p.tip_shape)))?;
        Ok(Self {
            tip_shape,
            hardness: p.hardness.clamp(0.0, 1.0),
            roundness: p.roundness.clamp(0.05, 1.0),
            angle: p.angle,
            follow_direction: p.follow_direction != 0,
            spacing: p.spacing.clamp(0.02, 1.50),
            flow: p.flow.clamp(0.01, 1.0),
            pressure_size_enabled: p.pressure_size_enabled != 0,
            size_pressure_min: p.size_pressure_min.clamp(0.0, 1.0),
            size_pressure_curve: p.size_pressure_curve.clamp(0.1, 4.0),
            pressure_flow_enabled: p.pressure_flow_enabled != 0,
            flow_pressure_min: p.flow_pressure_min.clamp(0.0, 1.0),
            flow_pressure_curve: p.flow_pressure_curve.clamp(0.1, 4.0),
            pressure_opacity_enabled: p.pressure_opacity_enabled != 0,
            tilt_enabled: p.tilt_enabled != 0,
            smoothing: p.smoothing.clamp(0.0, 1.0),
            prediction_ms: p.prediction_ms.min(24),
            grain: CharcoalGrain {
                intensity: p.grain_intensity.clamp(0.0, 1.0),
                size: p.grain_size.clamp(1.0, 4.0),
            },
        })
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkBrushSettings {
    pub brush: InkBrushFamily,
    pub size: f32,
    pub opacity: f32,
    pub smudge_strength: f32,
    pub smudge_drag: f32,
    pub color: InkColorC,
    pub profile: InkBrushProfile,
    pub pigment: InkBool,
    pub smudge_axis_lock: InkBool,
    pub smudge_dither: InkBool,
    pub _pad: [u8; 1],
}

impl From<&BrushSettings> for InkBrushSettings {
    fn from(s: &BrushSettings) -> Self {
        Self {
            brush: s.brush as i32,
            size: s.size,
            opacity: s.opacity,
            smudge_strength: s.strength,
            smudge_drag: s.drag,
            color: InkColorC::from(s.color),
            profile: InkBrushProfile::from(s.profile()),
            pigment: u8::from(s.pigment),
            smudge_axis_lock: u8::from(s.axis_lock),
            smudge_dither: u8::from(s.smudge_dither),
            _pad: [0],
        }
    }
}

impl InkBrushSettings {
    pub fn apply_to(&self, dst: &mut BrushSettings) -> Result<(), InkError> {
        let brush = BrushFamily::from_i32(self.brush)
            .ok_or_else(|| InkError::InvalidArg(format!("无效笔刷族: {}", self.brush)))?;
        let profile = BrushProfile::try_from(self.profile)?;
        dst.brush = brush;
        dst.size = self.size.clamp(1.0, 512.0);
        dst.opacity = self.opacity.clamp(0.0, 1.0);
        dst.strength = self.smudge_strength.clamp(0.0, 1.0);
        dst.drag = self.smudge_drag.clamp(0.0, 1.0);
        dst.color = InkColor::from(self.color);
        dst.set_profile(profile);
        dst.pigment = self.pigment != 0;
        dst.axis_lock = self.smudge_axis_lock != 0;
        dst.smudge_dither = self.smudge_dither != 0;
        Ok(())
    }

    pub fn to_brush_settings(&self) -> Result<BrushSettings, InkError> {
        let mut s = BrushSettings::default();
        self.apply_to(&mut s)?;
        Ok(s)
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkEraserSettings {
    pub size: f32,
    pub opacity: f32,
    pub hardness: f32,
    pub pressure_size_enabled: InkBool,
    pub pressure_opacity_enabled: InkBool,
    pub _pad: [u8; 2],
}

impl From<EraserSettings> for InkEraserSettings {
    fn from(e: EraserSettings) -> Self {
        Self {
            size: e.size,
            opacity: e.opacity,
            hardness: e.hardness,
            pressure_size_enabled: u8::from(e.pressure_size_enabled),
            pressure_opacity_enabled: u8::from(e.pressure_opacity_enabled),
            _pad: [0; 2],
        }
    }
}

impl From<InkEraserSettings> for EraserSettings {
    fn from(e: InkEraserSettings) -> Self {
        Self {
            size: e.size.clamp(1.0, 512.0),
            opacity: e.opacity.clamp(0.0, 1.0),
            hardness: e.hardness.clamp(0.0, 1.0),
            pressure_size_enabled: e.pressure_size_enabled != 0,
            pressure_opacity_enabled: e.pressure_opacity_enabled != 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkWandOptions {
    pub tolerance: i32,
    pub feather: f32,
    pub expand: i32,
    pub contiguous: InkBool,
    pub sample_all_layers: InkBool,
    pub anti_alias: InkBool,
    pub _pad: [u8; 1],
}

impl From<InkWandOptions> for WandOptions {
    fn from(o: InkWandOptions) -> Self {
        Self {
            tolerance: o.tolerance.clamp(0, 255),
            contiguous: o.contiguous != 0,
            sample_all_layers: o.sample_all_layers != 0,
            anti_alias: o.anti_alias != 0,
            feather: o.feather.clamp(0.0, 32.0),
            expand: o.expand.clamp(-16, 16),
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkGradientStop {
    pub position: f32,
    pub color: InkColorC,
}

impl From<InkGradientStop> for GradientStop {
    fn from(s: InkGradientStop) -> Self {
        Self {
            position: s.position.clamp(0.0, 1.0),
            color: InkColor::new(s.color.r, s.color.g, s.color.b),
            opacity: s.color.a.clamp(0.0, 1.0),
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkViewport {
    pub offset_x: f32,
    pub offset_y: f32,
    pub zoom: f32,
    pub rotation: f32,
    pub dpi_scale_x: f32,
    pub dpi_scale_y: f32,
    pub matte_color: InkColorC,
    pub ants_phase: f32,
    pub flipped_h: InkBool,
    pub flipped_v: InkBool,
    pub dark_mode: InkBool,
    pub _pad: [u8; 1],
}

impl From<InkViewport> for Viewport {
    fn from(v: InkViewport) -> Self {
        Self {
            offset_x: v.offset_x,
            offset_y: v.offset_y,
            zoom: v.zoom.max(0.005),
            rotation: v.rotation,
            dpi_scale_x: v.dpi_scale_x.max(0.5),
            dpi_scale_y: v.dpi_scale_y.max(0.5),
            matte_color: [
                v.matte_color.r,
                v.matte_color.g,
                v.matte_color.b,
                if v.matte_color.a <= 0.0 {
                    1.0
                } else {
                    v.matte_color.a
                },
            ],
            ants_phase: v.ants_phase,
            flipped_h: v.flipped_h != 0,
            flipped_v: v.flipped_v != 0,
            dark_mode: v.dark_mode != 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InkDocumentInfo {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub color_space: InkColorSpace,
    pub active_layer_id: InkUuid,
    pub layer_count: u32,
    pub revision: u64,
    pub editing_mask: InkBool,
    pub solo_mask: InkBool,
    pub has_selection: InkBool,
    pub has_floating_transform: InkBool,
    pub has_active_willow: InkBool,
    pub is_dirty: InkBool,
    pub can_undo: InkBool,
    pub can_redo: InkBool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct InkLayerDesc {
    pub id: InkUuid,
    pub parent_id: InkUuid,
    pub content_version: InkUuid,
    pub kind: InkLayerKind,
    pub blend: InkBlendMode,
    pub opacity: f32,
    pub child_count: u32,
    pub depth: u32,
    pub visible: InkBool,
    pub alpha_lock: InkBool,
    pub clipped: InkBool,
    pub has_mask: InkBool,
    pub mask_enabled: InkBool,
    pub mask_background: u8,
    pub _pad: [u8; 2],
    pub name: [c_char; 128],
}

impl From<&FlatLayerDesc> for InkLayerDesc {
    fn from(d: &FlatLayerDesc) -> Self {
        let mut name_buf = [0 as c_char; 128];
        let bytes = d.name.as_bytes();
        // Truncate cleanly on UTF-8 char boundary so name is always valid UTF-8 + NUL.
        let mut copy_len = bytes.len().min(127);
        while copy_len > 0 && !d.name.is_char_boundary(copy_len) {
            copy_len -= 1;
        }
        for i in 0..copy_len {
            name_buf[i] = bytes[i] as c_char;
        }
        Self {
            id: InkUuid::from_uuid(d.id),
            parent_id: d.parent_id.map(InkUuid::from_uuid).unwrap_or(InkUuid::ZERO),
            content_version: InkUuid::from_uuid(d.content_version),
            kind: d.kind as i32,
            blend: d.blend as i32,
            opacity: d.opacity,
            child_count: d.child_count,
            depth: d.depth,
            visible: u8::from(d.visible),
            alpha_lock: u8::from(d.alpha_lock),
            clipped: u8::from(d.clipped),
            has_mask: u8::from(d.has_mask),
            mask_enabled: u8::from(d.mask_enabled),
            mask_background: d.mask_background,
            _pad: [0; 2],
            name: name_buf,
        }
    }
}

// ============================================================================
// Thread-local Error Storage & Panic-safe FFI Boundary Helpers
// ============================================================================

thread_local! {
    static LAST_ERROR: RefCell<Option<CString>> = const { RefCell::new(None) };
}

pub fn set_last_error(msg: impl AsRef<str>) {
    let cleaned = msg.as_ref().replace('\0', " ");
    let cs = CString::new(cleaned).unwrap_or_else(|_| CString::new("error").unwrap());
    LAST_ERROR.with(|slot| {
        *slot.borrow_mut() = Some(cs);
    });
}

pub fn clear_last_error() {
    LAST_ERROR.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

pub fn get_last_error_ptr() -> *const c_char {
    LAST_ERROR.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|c| c.as_ptr())
            .unwrap_or(std::ptr::null())
    })
}

pub fn status_from_error(err: &InkError) -> InkStatus {
    set_last_error(err.to_string());
    match err {
        InkError::NullPointer(_) => INK_ERR_NULL_POINTER,
        InkError::InvalidArg(_) => INK_ERR_INVALID_ARG,
        InkError::InvalidState(_) => INK_ERR_INVALID_STATE,
        InkError::NotFound(_) => INK_ERR_NOT_FOUND,
        InkError::Gpu(_) => INK_ERR_GPU,
        InkError::Io(_) => INK_ERR_IO,
        InkError::Format(_) => INK_ERR_FORMAT,
        InkError::OutOfMemory(_) => INK_ERR_OUT_OF_MEMORY,
        InkError::Locked(_) => INK_ERR_LOCKED,
        InkError::Unsupported(_) => INK_ERR_UNSUPPORTED,
    }
}

pub fn ffi_guard<F>(f: F) -> InkStatus
where
    F: FnOnce() -> Result<(), InkError>,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => INK_OK,
        Ok(Err(err)) => status_from_error(&err),
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                format!("Rust panic: {s}")
            } else if let Some(s) = payload.downcast_ref::<String>() {
                format!("Rust panic: {s}")
            } else {
                "Rust panic (unknown payload)".to_string()
            };
            set_last_error(msg);
            INK_ERR_PANIC
        }
    }
}

pub unsafe fn cstr_to_str<'a>(ptr: *const c_char, name: &str) -> Result<&'a str, InkError> {
    if ptr.is_null() {
        return Err(InkError::NullPointer(name.to_string()));
    }
    CStr::from_ptr(ptr)
        .to_str()
        .map_err(|_| InkError::InvalidArg(format!("{name} 不是有效的 UTF-8 字符串")))
}

pub unsafe fn opt_cstr_to_str<'a>(ptr: *const c_char) -> Result<Option<&'a str>, InkError> {
    if ptr.is_null() {
        return Ok(None);
    }
    CStr::from_ptr(ptr)
        .to_str()
        .map(Some)
        .map_err(|_| InkError::InvalidArg("参数不是有效的 UTF-8 字符串".into()))
}

pub fn alloc_c_string(s: impl Into<String>) -> *mut c_char {
    let cleaned = s.into().replace('\0', "");
    CString::new(cleaned)
        .unwrap_or_else(|_| CString::new("").unwrap())
        .into_raw()
}

pub fn vec_into_byte_buffer(bytes: Vec<u8>) -> InkByteBuffer {
    let boxed: Box<[u8]> = bytes.into_boxed_slice();
    let len = boxed.len();
    let data = if len == 0 {
        std::ptr::null_mut()
    } else {
        Box::into_raw(boxed) as *mut u8
    };
    InkByteBuffer { data, len }
}

pub fn vec_into_image_buffer(pixels: Vec<u8>, width: u32, height: u32) -> InkImageBuffer {
    let stride = width.saturating_mul(4);
    let boxed: Box<[u8]> = pixels.into_boxed_slice();
    let len = boxed.len();
    let ptr = if len == 0 {
        std::ptr::null_mut()
    } else {
        Box::into_raw(boxed) as *mut u8
    };
    InkImageBuffer {
        pixels: ptr,
        len,
        width,
        height,
        stride,
    }
}

pub fn parse_color_space(v: InkColorSpace) -> Result<CanvasColorSpace, InkError> {
    CanvasColorSpace::from_i32(v)
        .ok_or_else(|| InkError::InvalidArg(format!("无效色彩空间: {v}")))
}

pub fn parse_blend(v: InkBlendMode) -> Result<Blend, InkError> {
    Blend::from_i32(v).ok_or_else(|| InkError::InvalidArg(format!("无效混合模式: {v}")))
}

pub fn parse_layer_kind(v: InkLayerKind) -> Result<LayerKind, InkError> {
    LayerKind::from_i32(v).ok_or_else(|| InkError::InvalidArg(format!("无效图层类型: {v}")))
}

pub fn parse_tool(v: InkTool) -> Result<Tool, InkError> {
    Tool::from_i32(v).ok_or_else(|| InkError::InvalidArg(format!("无效工具: {v}")))
}
