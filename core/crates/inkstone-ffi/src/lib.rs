//! Flat C ABI implementation for `inkstone_core.dll` matching `include/inkstone_core.h`.
//! Every `extern "C"` entrypoint catches Rust panics at the FFI boundary and stores
//! diagnostic UTF-8 error strings in thread-local storage (`inkstone_last_error`).

pub mod brush_import;
pub mod ffi_types;
pub mod library_ffi;
pub mod recovery;

use std::ffi::{c_void, CString};
use std::os::raw::c_char;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use parking_lot::Mutex;

use inkstone_engine::{
    Affine2D, Blend, BrushFamily, BrushProfile, ColorGradient, ColorPalettePreset, D3D12Engine,
    EraserSettings, GradientOperation, GradientPreset, GradientShape, GradientStop, HslColor,
    HsvColor, InkColor, InkError, LabColor, LayerMaskSource, MaskOp, Painting, PointF, Sample,
    Tool, Viewport, WandOptions, WillowMode,
};
use inkstone_io::{
    decode_encoded_image_to_premul_rgba, encode_png_bytes, ExportImageFormat,
};

pub use ffi_types::*;
pub use library_ffi::InkLibrary;

pub struct InkEngine {
    pub(crate) inner: Mutex<D3D12Engine>,
    pub(crate) dirty: Arc<AtomicBool>,
}

// ============================================================================
// 1. ABI Version, Errors & Memory Deallocation
// ============================================================================

#[no_mangle]
pub extern "C" fn inkstone_abi_version() -> u32 {
    INKSTONE_ABI_VERSION
}

#[no_mangle]
pub extern "C" fn inkstone_last_error() -> *const c_char {
    get_last_error_ptr()
}

#[no_mangle]
pub extern "C" fn inkstone_clear_error() {
    clear_last_error();
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_string_free(ptr: *mut c_char) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !ptr.is_null() {
            drop(CString::from_raw(ptr));
        }
    }));
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_bytes_free(ptr: *mut u8, len: usize) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !ptr.is_null() && len > 0 {
            let slice = std::ptr::slice_from_raw_parts_mut(ptr, len);
            drop(Box::from_raw(slice));
        }
    }));
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_image_buffer_free(buf: InkImageBuffer) {
    inkstone_bytes_free(buf.pixels, buf.len);
}

// ============================================================================
// 2. Engine Lifecycle & Diagnostics
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_engine_create(
    width: u32,
    height: u32,
    dpi: u32,
    color_space: InkColorSpace,
    with_paper: InkBool,
) -> *mut InkEngine {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let cs = parse_color_space(color_space)?;
        let engine = D3D12Engine::create_hardware(width, height, dpi, cs, with_paper != 0)?;
        let dirty = engine.dirty_flag();
        Ok::<_, InkError>(Box::into_raw(Box::new(InkEngine {
            inner: Mutex::new(engine),
            dirty,
        })))
    }));
    match res {
        Ok(Ok(ptr)) => ptr,
        Ok(Err(err)) => {
            set_last_error(err.to_string());
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("Rust panic in inkstone_engine_create");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_engine_destroy(engine: *mut InkEngine) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !engine.is_null() {
            drop(Box::from_raw(engine));
        }
    }));
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_engine_get_gpu_info(
    engine: *const InkEngine,
    out_json: *mut *mut c_char,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_json.is_null() {
            return Err(InkError::NullPointer("engine or out_json".into()));
        }
        let eng = (*engine).inner.lock();
        *out_json = alloc_c_string(eng.gpu.ctx.info().to_json());
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_engine_trim_memory(
    engine: *mut InkEngine,
    under_pressure: InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().trim_memory(under_pressure != 0)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_engine_take_notification(
    engine: *mut InkEngine,
    out_message: *mut *mut c_char,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_message.is_null() {
            return Err(InkError::NullPointer("engine or out_message".into()));
        }
        let msg = (*engine).inner.lock().take_notification();
        *out_message = match msg {
            Some(s) => alloc_c_string(s),
            None => std::ptr::null_mut(),
        };
        Ok(())
    })
}

/// Returns the timing captured by the most recent `end_stroke` as JSON.
/// Diagnostic only; the caller must free the string with `inkstone_string_free`.
#[no_mangle]
pub unsafe extern "C" fn inkstone_engine_take_stroke_profile(
    engine: *mut InkEngine,
    out_json: *mut *mut c_char,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_json.is_null() {
            return Err(InkError::NullPointer("engine or out_json".into()));
        }
        let profile = (*engine).inner.lock().last_stroke_profile.clone();
        *out_json = alloc_c_string(format!(
            "{{\"finishMs\":{:.3},\"recordMs\":{:.3},\"trimMs\":{:.3},\"totalMs\":{:.3},\"touchedTiles\":{}}}",
            profile.finish_ms, profile.record_ms, profile.trim_ms, profile.total_ms, profile.touched_tiles
        ));
        Ok(())
    })
}

// ============================================================================
// 3. D3D12 SwapChainPanel Presentation (G-Sync / VRR Safe)
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_present_attach_panel(
    engine: *mut InkEngine,
    swap_chain_panel_unknown: *mut c_void,
    width_px: u32,
    height_px: u32,
    dpi_scale_x: f32,
    dpi_scale_y: f32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || swap_chain_panel_unknown.is_null() {
            return Err(InkError::NullPointer("engine or swap_chain_panel_unknown".into()));
        }
        (*engine).inner.lock().attach_swap_chain_panel(
            swap_chain_panel_unknown,
            width_px,
            height_px,
            dpi_scale_x,
            dpi_scale_y,
        )
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_present_detach_panel(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().detach_swap_chain_panel()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_present_resize(
    engine: *mut InkEngine,
    width_px: u32,
    height_px: u32,
    dpi_scale_x: f32,
    dpi_scale_y: f32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .resize_swap_chain(width_px, height_px, dpi_scale_x, dpi_scale_y)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_present_set_viewport(
    engine: *mut InkEngine,
    viewport: *const InkViewport,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || viewport.is_null() {
            return Err(InkError::NullPointer("engine or viewport".into()));
        }
        let mut eng = (*engine).inner.lock();
        let next = Viewport::from(*viewport);
        if eng.viewport != next {
            eng.viewport = next;
            eng.mark_canvas_dirty();
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_present_is_dirty(engine: *const InkEngine) -> InkBool {
    if engine.is_null() {
        return INK_FALSE;
    }
    if (*engine).dirty.load(Ordering::Acquire) {
        INK_TRUE
    } else {
        INK_FALSE
    }
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_present_mark_dirty(engine: *mut InkEngine) {
    if !engine.is_null() {
        (*engine).dirty.store(true, Ordering::Release);
    }
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_present_render_if_dirty(
    engine: *mut InkEngine,
    out_presented: *mut InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let presented = (*engine).inner.lock().present_if_dirty()?;
        if !out_presented.is_null() {
            *out_presented = u8::from(presented);
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_present_render_to_rgba(
    engine: *mut InkEngine,
    width_px: u32,
    height_px: u32,
    out_image: *mut InkImageBuffer,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_image.is_null() {
            return Err(InkError::NullPointer("engine or out_image".into()));
        }
        let pixels = (*engine).inner.lock().render_to_rgba(width_px, height_px)?;
        *out_image = vec_into_image_buffer(pixels, width_px, height_px);
        Ok(())
    })
}

// ============================================================================
// 4. Document Lifecycle, Save/Open, Export & PSD Import
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_doc_new(
    engine: *mut InkEngine,
    width: u32,
    height: u32,
    dpi: u32,
    color_space: InkColorSpace,
    with_paper: InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        if width == 0
            || height == 0
            || width > inkstone_engine::MAX_CANVAS_SIDE
            || height > inkstone_engine::MAX_CANVAS_SIDE
        {
            return Err(InkError::InvalidArg("画布尺寸超出有效范围".into()));
        }
        let cs = parse_color_space(color_space)?;
        let fresh = Painting::blank(
            width as i32,
            height as i32,
            with_paper != 0,
            cs,
            dpi.max(1),
        );
        (*engine).inner.lock().replace(fresh, true);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_doc_open(
    engine: *mut InkEngine,
    utf8_path: *const c_char,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let path = cstr_to_str(utf8_path, "utf8_path")?;
        (*engine).inner.lock().open_inkstone(Path::new(path))
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_doc_import_file(
    engine: *mut InkEngine,
    utf8_path: *const c_char,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let path = cstr_to_str(utf8_path, "utf8_path")?;
        (*engine).inner.lock().import_file(Path::new(path))
    })
}

/// # Safety
/// The engine handle must remain live and the path must reference a NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn inkstone_doc_place_image(
    engine: *mut InkEngine,
    utf8_path: *const c_char,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let path = cstr_to_str(utf8_path, "utf8_path")?;
        (*engine).inner.lock().place_image_file(Path::new(path))
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_doc_save(
    engine: *mut InkEngine,
    utf8_path: *const c_char,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let path = cstr_to_str(utf8_path, "utf8_path")?;
        (*engine).inner.lock().save_inkstone(Path::new(path))
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_doc_export(
    engine: *mut InkEngine,
    utf8_path: *const c_char,
    format: InkExportFormat,
    jpeg_quality: f32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let path = cstr_to_str(utf8_path, "utf8_path")?;
        let fmt = ExportImageFormat::from_i32(format)
            .ok_or_else(|| InkError::InvalidArg(format!("无效导出格式: {format}")))?;
        (*engine)
            .inner
            .lock()
            .export_file(Path::new(path), fmt, jpeg_quality)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_doc_get_info(
    engine: *const InkEngine,
    out_info: *mut InkDocumentInfo,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_info.is_null() {
            return Err(InkError::NullPointer("engine or out_info".into()));
        }
        let s = (*engine).inner.lock().doc_summary();
        *out_info = InkDocumentInfo {
            width: s.width,
            height: s.height,
            dpi: s.dpi,
            color_space: s.color_space as i32,
            active_layer_id: InkUuid::from_uuid(s.active_layer_id),
            layer_count: s.layer_count,
            revision: s.revision,
            editing_mask: u8::from(s.editing_mask),
            solo_mask: u8::from(s.solo_mask),
            has_selection: u8::from(s.has_selection),
            has_floating_transform: u8::from(s.has_floating_transform),
            has_active_willow: u8::from(s.has_active_willow),
            is_dirty: u8::from(s.is_dirty),
            can_undo: u8::from(s.can_undo),
            can_redo: u8::from(s.can_redo),
        };
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_doc_mark_saved(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().mark_saved();
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_doc_read_merged_rgba(
    engine: *mut InkEngine,
    out_image: *mut InkImageBuffer,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_image.is_null() {
            return Err(InkError::NullPointer("engine or out_image".into()));
        }
        let mut eng = (*engine).inner.lock();
        let w = eng.doc.width as u32;
        let h = eng.doc.height as u32;
        let pixels = eng.read_merged_pixels()?;
        *out_image = vec_into_image_buffer(pixels, w, h);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_doc_render_cover(
    engine: *mut InkEngine,
    max_side: u32,
    out_image: *mut InkImageBuffer,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_image.is_null() {
            return Err(InkError::NullPointer("engine or out_image".into()));
        }
        let side = if max_side == 0 { 512 } else { max_side };
        let (pixels, w, h) = (*engine).inner.lock().document_preview(side)?;
        *out_image = vec_into_image_buffer(pixels, w, h);
        Ok(())
    })
}

// ============================================================================
// 5. Tools, Brushes, Eraser & Color Math
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_tool_set(engine: *mut InkEngine, tool: InkTool) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let t = parse_tool(tool)?;
        (*engine).inner.lock().tool = t;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_tool_get(engine: *const InkEngine) -> InkTool {
    if engine.is_null() {
        return Tool::Brush as i32;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        (*engine).inner.lock().tool as i32
    }))
    .unwrap_or(Tool::Brush as i32)
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_brush_set_settings(
    engine: *mut InkEngine,
    settings: *const InkBrushSettings,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || settings.is_null() {
            return Err(InkError::NullPointer("engine or settings".into()));
        }
        let mut eng = (*engine).inner.lock();
        (*settings).apply_to(&mut eng.settings)?;
        eng.foreground = eng.settings.color;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_brush_get_settings(
    engine: *const InkEngine,
    out_settings: *mut InkBrushSettings,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_settings.is_null() {
            return Err(InkError::NullPointer("engine or out_settings".into()));
        }
        let eng = (*engine).inner.lock();
        *out_settings = InkBrushSettings::from(&eng.settings);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_brush_set_profile(
    engine: *mut InkEngine,
    family: InkBrushFamily,
    profile: *const InkBrushProfile,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || profile.is_null() {
            return Err(InkError::NullPointer("engine or profile".into()));
        }
        let f = BrushFamily::from_i32(family)
            .ok_or_else(|| InkError::InvalidArg(format!("无效笔刷族: {family}")))?;
        let p = BrushProfile::try_from(*profile)?;
        (*engine).inner.lock().settings.set_profile_for(f, p);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_brush_get_profile(
    engine: *const InkEngine,
    family: InkBrushFamily,
    out_profile: *mut InkBrushProfile,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_profile.is_null() {
            return Err(InkError::NullPointer("engine or out_profile".into()));
        }
        let f = BrushFamily::from_i32(family)
            .ok_or_else(|| InkError::InvalidArg(format!("无效笔刷族: {family}")))?;
        let p = (*engine).inner.lock().settings.profile_for(f);
        *out_profile = InkBrushProfile::from(p);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_brush_default_profile(
    family: InkBrushFamily,
    out_profile: *mut InkBrushProfile,
) -> InkStatus {
    ffi_guard(|| {
        if out_profile.is_null() {
            return Err(InkError::NullPointer("out_profile".into()));
        }
        let f = BrushFamily::from_i32(family)
            .ok_or_else(|| InkError::InvalidArg(format!("无效笔刷族: {family}")))?;
        *out_profile = InkBrushProfile::from(BrushProfile::default_profile(f));
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_eraser_set_settings(
    engine: *mut InkEngine,
    settings: *const InkEraserSettings,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || settings.is_null() {
            return Err(InkError::NullPointer("engine or settings".into()));
        }
        let mut eng = (*engine).inner.lock();
        let eraser = EraserSettings::from(*settings);
        eng.eraser = eraser;
        eng.settings.eraser_profile = eraser.to_eraser_profile();
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_eraser_get_settings(
    engine: *const InkEngine,
    out_settings: *mut InkEraserSettings,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_settings.is_null() {
            return Err(InkError::NullPointer("engine or out_settings".into()));
        }
        *out_settings = InkEraserSettings::from((*engine).inner.lock().eraser);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_brush_render_preview(
    engine: *mut InkEngine,
    settings: *const InkBrushSettings,
    width: u32,
    height: u32,
    stroke_color: InkColorC,
    out_image: *mut InkImageBuffer,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || settings.is_null() || out_image.is_null() {
            return Err(InkError::NullPointer("engine, settings, or out_image".into()));
        }
        let bs = (*settings).to_brush_settings()?;
        let gpu = (*engine).inner.lock().gpu.clone();
        let (pixels, w, h) = D3D12Engine::render_brush_preview(
            gpu,
            &bs,
            width,
            height,
            InkColor::from(stroke_color),
        )?;
        *out_image = vec_into_image_buffer(pixels, w, h);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_color_set_foreground(
    engine: *mut InkEngine,
    color: InkColorC,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let mut eng = (*engine).inner.lock();
        let c = InkColor::from(color);
        eng.foreground = c;
        eng.settings.color = c;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_color_get_foreground(engine: *const InkEngine) -> InkColorC {
    if engine.is_null() {
        return InkColorC::default();
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        InkColorC::from((*engine).inner.lock().foreground)
    }))
    .unwrap_or_default()
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_color_set_background(
    engine: *mut InkEngine,
    color: InkColorC,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().background = InkColor::from(color);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_color_get_background(engine: *const InkEngine) -> InkColorC {
    if engine.is_null() {
        return InkColorC::default();
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        InkColorC::from((*engine).inner.lock().background)
    }))
    .unwrap_or_default()
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_color_swap(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let mut eng = (*engine).inner.lock();
        let eng = &mut *eng;
        std::mem::swap(&mut eng.foreground, &mut eng.background);
        eng.settings.color = eng.foreground;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_color_reset(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let mut eng = (*engine).inner.lock();
        eng.foreground = InkColor::BLACK;
        eng.background = InkColor::WHITE;
        eng.settings.color = InkColor::BLACK;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_color_sample(
    engine: *mut InkEngine,
    doc_x: f32,
    doc_y: f32,
    sample_mask_if_editing: InkBool,
    out_color: *mut InkColorC,
    out_found: *mut InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_color.is_null() || out_found.is_null() {
            return Err(InkError::NullPointer("engine, out_color, or out_found".into()));
        }
        let found = (*engine)
            .inner
            .lock()
            .sample_color(PointF::new(doc_x, doc_y), sample_mask_if_editing != 0)?;
        match found {
            Some(c) => {
                *out_color = InkColorC::from(c);
                *out_found = INK_TRUE;
            }
            None => {
                *out_color = InkColorC::default();
                *out_found = INK_FALSE;
            }
        }
        Ok(())
    })
}

#[no_mangle]
pub extern "C" fn inkstone_color_rgb_to_hsv(rgb: InkColorC) -> InkHsvColor {
    InkHsvColor::from(InkColor::from(rgb).to_hsv())
}

#[no_mangle]
pub extern "C" fn inkstone_color_hsv_to_rgb(hsv: InkHsvColor) -> InkColorC {
    InkColorC::from(InkColor::from_hsv(HsvColor {
        h: hsv.h,
        s: hsv.s,
        v: hsv.v,
    }))
}

#[no_mangle]
pub extern "C" fn inkstone_color_rgb_to_hsl(rgb: InkColorC) -> InkHslColor {
    InkHslColor::from(InkColor::from(rgb).to_hsl())
}

#[no_mangle]
pub extern "C" fn inkstone_color_hsl_to_rgb(hsl: InkHslColor) -> InkColorC {
    InkColorC::from(InkColor::from_hsl(HslColor {
        h: hsl.h,
        s: hsl.s,
        l: hsl.l,
    }))
}

#[no_mangle]
pub extern "C" fn inkstone_color_rgb_to_lab(rgb: InkColorC) -> InkLabColor {
    InkLabColor::from(InkColor::from(rgb).to_lab())
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_color_lab_to_rgb(
    lab: InkLabColor,
    out_in_gamut: *mut InkBool,
) -> InkColorC {
    let (rgb, in_gamut) = InkColor::from_lab(LabColor {
        l: lab.l,
        a: lab.a,
        b: lab.b,
    });
    if !out_in_gamut.is_null() {
        *out_in_gamut = u8::from(in_gamut);
    }
    InkColorC::from(rgb)
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_color_palettes_json(out_json: *mut *mut c_char) -> InkStatus {
    ffi_guard(|| {
        if out_json.is_null() {
            return Err(InkError::NullPointer("out_json".into()));
        }
        *out_json = alloc_c_string(ColorPalettePreset::all_json());
        Ok(())
    })
}

// ============================================================================
// 6. Pen / Stroke Input (Brush, Eraser, Smudge)
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_stroke_begin(
    engine: *mut InkEngine,
    tool: InkTool,
    grain_seed: u32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let t = parse_tool(tool)?;
        let started = (*engine)
            .inner
            .lock()
            .begin_stroke_with_current(t, grain_seed)?;
        if !started {
            return Err(InkError::InvalidState("无法在当前图层开始绘画".into()));
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_stroke_push_samples(
    engine: *mut InkEngine,
    samples: *const InkPenSample,
    count: usize,
) -> InkStatus {
    inkstone_stroke_push_samples_with_angle(engine, samples, count, std::ptr::null_mut())
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_stroke_push_samples_with_angle(
    engine: *mut InkEngine,
    samples: *const InkPenSample,
    count: usize,
    out_angle: *mut f32,
) -> InkStatus {
    ffi_guard(|| {
        if !out_angle.is_null() { *out_angle = 0.0; }
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        if count == 0 {
            return Ok(());
        }
        if samples.is_null() {
            return Err(InkError::NullPointer("samples".into()));
        }
        let slice = std::slice::from_raw_parts(samples, count);
        let converted: Vec<Sample> = slice.iter().copied().map(Sample::from).collect();
        let mut editor = (*engine).inner.lock();
        editor.push_samples(&converted)?;
        if let (Some(target), Some(sampler)) = (out_angle.as_mut(), editor.sampler.as_ref()) {
            *target = sampler.last_angle();
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_stroke_airbrush_hold(
    engine: *mut InkEngine,
    sample: *const InkPenSample,
    elapsed_seconds: f64,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || sample.is_null() {
            return Err(InkError::NullPointer("engine or sample".into()));
        }
        (*engine)
            .inner
            .lock()
            .airbrush_hold(Sample::from(*sample), elapsed_seconds)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_stroke_end(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().end_stroke()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_stroke_cancel(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().cancel_stroke();
        Ok(())
    })
}

// ============================================================================
// 7. Willow Tool (柳叶笔)
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_willow_begin(
    engine: *mut InkEngine,
    doc_x: f32,
    doc_y: f32,
    zoom: f32,
    mode: InkWillowMode,
    opacity: f32,
    pigment: InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let m = WillowMode::from_i32(mode)
            .ok_or_else(|| InkError::InvalidArg(format!("无效柳叶笔模式: {mode}")))?;
        let mut eng = (*engine).inner.lock();
        let color = eng.foreground;
        let ok = eng.begin_willow(
            PointF::new(doc_x, doc_y),
            zoom.max(0.01),
            color,
            opacity,
            m,
            pigment != 0,
        )?;
        if !ok {
            return Err(InkError::InvalidState("无法在当前图层开始柳叶笔".into()));
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_willow_append(
    engine: *mut InkEngine,
    points: *const InkPoint,
    count: usize,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        if count == 0 {
            return Ok(());
        }
        if points.is_null() {
            return Err(InkError::NullPointer("points".into()));
        }
        let pts: Vec<PointF> = std::slice::from_raw_parts(points, count)
            .iter()
            .map(|p| PointF::new(p.x, p.y))
            .collect();
        (*engine).inner.lock().append_willow(&pts);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_willow_finish(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().finish_willow()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_willow_cancel(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().cancel_willow();
        Ok(())
    })
}

// ============================================================================
// 8. Bucket Flood Fill & Gradient
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_bucket_fill(
    engine: *mut InkEngine,
    doc_x: f32,
    doc_y: f32,
    color: InkColorC,
    options: *const InkWandOptions,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let opts = if options.is_null() {
            WandOptions {
                tolerance: 24,
                ..WandOptions::default()
            }
        } else {
            WandOptions::from(*options)
        };
        (*engine)
            .inner
            .lock()
            .bucket_fill(doc_x, doc_y, InkColor::from(color), opts)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_gradient_apply(
    engine: *mut InkEngine,
    stops: *const InkGradientStop,
    stop_count: usize,
    reversed: InkBool,
    op: InkGradientOp,
    start_pt: InkPoint,
    end_pt: InkPoint,
    opacity: f32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || stops.is_null() {
            return Err(InkError::NullPointer("engine or stops".into()));
        }
        if stop_count < 2 {
            return Err(InkError::InvalidArg("渐变至少需要 2 个色标".into()));
        }
        let grad_stops: Vec<GradientStop> = std::slice::from_raw_parts(stops, stop_count)
            .iter()
            .copied()
            .map(GradientStop::from)
            .collect();
        let gradient = ColorGradient::new(grad_stops, reversed != 0);
        let operation = match op {
            0 => GradientOperation::Fill {
                from: PointF::new(start_pt.x, start_pt.y),
                to: PointF::new(end_pt.x, end_pt.y),
                shape: GradientShape::Linear,
            },
            1 => GradientOperation::Fill {
                from: PointF::new(start_pt.x, start_pt.y),
                to: PointF::new(end_pt.x, end_pt.y),
                shape: GradientShape::Radial,
            },
            2 => GradientOperation::Map,
            _ => return Err(InkError::InvalidArg(format!("无效渐变操作: {op}"))),
        };
        (*engine)
            .inner
            .lock()
            .apply_gradient(&gradient, operation, opacity)?;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_gradient_presets_json(out_json: *mut *mut c_char) -> InkStatus {
    ffi_guard(|| {
        if out_json.is_null() {
            return Err(InkError::NullPointer("out_json".into()));
        }
        *out_json = alloc_c_string(GradientPreset::all_json());
        Ok(())
    })
}

// ============================================================================
// 9. Selection & Pixel Fill / Clear
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_selection_lasso(
    engine: *mut InkEngine,
    points: *const InkPoint,
    count: usize,
    op: InkMaskOp,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || points.is_null() {
            return Err(InkError::NullPointer("engine or points".into()));
        }
        let mask_op = MaskOp::from_i32(op)
            .ok_or_else(|| InkError::InvalidArg(format!("无效选区操作: {op}")))?;
        let pts: Vec<PointF> = std::slice::from_raw_parts(points, count)
            .iter()
            .map(|p| PointF::new(p.x, p.y))
            .collect();
        (*engine).inner.lock().select_lasso(&pts, mask_op)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_selection_wand(
    engine: *mut InkEngine,
    doc_x: f32,
    doc_y: f32,
    options: *const InkWandOptions,
    op: InkMaskOp,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let mask_op = MaskOp::from_i32(op)
            .ok_or_else(|| InkError::InvalidArg(format!("无效选区操作: {op}")))?;
        let opts = if options.is_null() {
            WandOptions::default()
        } else {
            WandOptions::from(*options)
        };
        (*engine)
            .inner
            .lock()
            .select_wand(doc_x, doc_y, opts, mask_op)
    })
}

pub type InkWandDrag = inkstone_engine::engine::transform::WandDrag<inkstone_engine::D3D12GpuBackend>;

#[no_mangle]
pub unsafe extern "C" fn inkstone_wand_drag_begin(
    engine: *mut InkEngine, seed: InkPoint, options: *const InkWandOptions, op: InkMaskOp,
    out_drag: *mut *mut InkWandDrag,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || options.is_null() || out_drag.is_null() {
            return Err(InkError::NullPointer("engine, options or out_drag".into()));
        }
        *out_drag = std::ptr::null_mut();
        let op = MaskOp::from_i32(op).ok_or_else(|| InkError::InvalidArg("魔棒选区操作".into()))?;
        let drag = (*engine).inner.lock().begin_wand_drag(PointF::new(seed.x, seed.y), (*options).into(), op)?;
        *out_drag = Box::into_raw(Box::new(drag));
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_wand_drag_compute(drag: *mut InkWandDrag, tolerance: i32) -> InkStatus {
    ffi_guard(|| drag.as_mut().ok_or_else(|| InkError::NullPointer("drag".into()))?.compute(tolerance))
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_wand_drag_show(engine: *mut InkEngine, drag: *const InkWandDrag, commit: InkBool) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || drag.is_null() {
            return Err(InkError::NullPointer("engine or drag".into()));
        }
        (*engine).inner.lock().show_wand_result(&*drag, commit != 0)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_wand_preview_cancel(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        let engine = engine.as_ref().ok_or_else(|| InkError::NullPointer("engine".into()))?;
        engine.inner.lock().cancel_wand_preview();
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_wand_drag_free(drag: *mut InkWandDrag) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !drag.is_null() { drop(Box::from_raw(drag)); }
    }));
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_selection_select_all(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().select_all()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_selection_clear(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().clear_selection()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_selection_invert(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().invert_selection()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_selection_from_layer_alpha(
    engine: *mut InkEngine,
    layer_id: InkUuid,
    op: InkMaskOp,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let mask_op = MaskOp::from_i32(op)
            .ok_or_else(|| InkError::InvalidArg(format!("无效选区操作: {op}")))?;
        (*engine)
            .inner
            .lock()
            .select_layer_alpha(layer_id.to_uuid(), mask_op)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_selection_from_layer_mask(
    engine: *mut InkEngine,
    layer_id: InkUuid,
    op: InkMaskOp,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let mask_op = MaskOp::from_i32(op)
            .ok_or_else(|| InkError::InvalidArg(format!("无效选区操作: {op}")))?;
        (*engine)
            .inner
            .lock()
            .select_layer_mask(layer_id.to_uuid(), mask_op)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_selection_get_bounds(
    engine: *const InkEngine,
    out_bounds: *mut InkRect,
    out_has_selection: *mut InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_bounds.is_null() || out_has_selection.is_null() {
            return Err(InkError::NullPointer("engine, out_bounds, or out_has_selection".into()));
        }
        let eng = (*engine).inner.lock();
        match &eng.mask {
            Some(m) if !m.bounds.is_empty() => {
                *out_bounds = InkRect::from(m.bounds);
                *out_has_selection = INK_TRUE;
            }
            _ => {
                *out_bounds = InkRect::default();
                *out_has_selection = INK_FALSE;
            }
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_pixels_clear(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().clear_pixels()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_pixels_fill(
    engine: *mut InkEngine,
    color: InkColorC,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().fill_pixels(InkColor::from(color))
    })
}

// ============================================================================
// 10. Move & Free Transform
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_transform_begin(
    engine: *mut InkEngine,
    out_source_bounds: *mut InkRect,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let mut eng = (*engine).inner.lock();
        let ok = eng.start_transform()?;
        if !ok {
            return Err(InkError::InvalidState("没有可变换的像素".into()));
        }
        if !out_source_bounds.is_null() {
            if let Some(f) = &eng.floating {
                *out_source_bounds = InkRect::from(f.bounds);
            }
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_transform_set_matrix(
    engine: *mut InkEngine,
    matrix: InkAffineTransform,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .set_transform(Affine2D::from(matrix))
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_transform_relative(
    engine: *mut InkEngine,
    scale_x: f32,
    scale_y: f32,
    angle_radians: f32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .relative_transform(scale_x, scale_y, angle_radians)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_transform_get_state(
    engine: *const InkEngine,
    out_corners: *mut InkPoint,
    out_source_bounds: *mut InkRect,
    out_matrix: *mut InkAffineTransform,
    out_active: *mut InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_active.is_null() {
            return Err(InkError::NullPointer("engine or out_active".into()));
        }
        let eng = (*engine).inner.lock();
        match &eng.floating {
            Some(f) => {
                *out_active = INK_TRUE;
                if !out_corners.is_null() {
                    let c = f.corners();
                    for i in 0..4 {
                        *out_corners.add(i) = InkPoint {
                            x: c[i].x,
                            y: c[i].y,
                        };
                    }
                }
                if !out_source_bounds.is_null() {
                    *out_source_bounds = InkRect::from(f.bounds);
                }
                if !out_matrix.is_null() {
                    *out_matrix = InkAffineTransform::from(f.transform);
                }
            }
            None => {
                *out_active = INK_FALSE;
                if !out_source_bounds.is_null() {
                    *out_source_bounds = InkRect::default();
                }
                if !out_matrix.is_null() {
                    *out_matrix = InkAffineTransform::from(Affine2D::IDENTITY);
                }
            }
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_transform_apply(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().apply_transform()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_transform_cancel(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().cancel_transform();
        Ok(())
    })
}

// ============================================================================
// 11. Layers, Groups, Blend Modes, Layer Masks & Thumbnails
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_layers_list(
    engine: *const InkEngine,
    out_buf: *mut InkLayerDesc,
    capacity: usize,
    out_count: *mut usize,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_count.is_null() {
            return Err(InkError::NullPointer("engine or out_count".into()));
        }
        let descs = (*engine).inner.lock().doc.flat_layer_descriptors();
        *out_count = descs.len();
        if !out_buf.is_null() {
            let n = descs.len().min(capacity);
            for (i, d) in descs.iter().take(n).enumerate() {
                *out_buf.add(i) = InkLayerDesc::from(d);
            }
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layers_list_json(
    engine: *const InkEngine,
    out_json: *mut *mut c_char,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_json.is_null() {
            return Err(InkError::NullPointer("engine or out_json".into()));
        }
        let descs = (*engine).inner.lock().doc.flat_layer_descriptors();
        *out_json = alloc_c_string(serde_json::to_string(&descs)?);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_set_active(
    engine: *mut InkEngine,
    layer_id: InkUuid,
    edit_mask: InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .set_active(layer_id.to_uuid(), edit_mask != 0)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_add(
    engine: *mut InkEngine,
    kind: InkLayerKind,
    out_id: *mut InkUuid,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let k = parse_layer_kind(kind)?;
        let id = (*engine).inner.lock().add_layer(k)?;
        if !out_id.is_null() {
            *out_id = InkUuid::from_uuid(id);
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_group_active(
    engine: *mut InkEngine,
    out_group_id: *mut InkUuid,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let id = (*engine).inner.lock().group_active()?;
        if !out_group_id.is_null() {
            *out_group_id = InkUuid::from_uuid(id);
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_duplicate(
    engine: *mut InkEngine,
    out_id: *mut InkUuid,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let id = (*engine).inner.lock().duplicate_layer()?;
        if !out_id.is_null() {
            *out_id = InkUuid::from_uuid(id);
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_remove(
    engine: *mut InkEngine,
    layer_id: InkUuid,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .remove_layer(layer_id.to_option_uuid())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_move(
    engine: *mut InkEngine,
    layer_id: InkUuid,
    new_parent_id: InkUuid,
    index: u32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().move_layer(
            layer_id.to_uuid(),
            new_parent_id.to_option_uuid(),
            index as usize,
        )
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_shift(engine: *mut InkEngine, delta: i32) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().shift_layer(delta)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_rename(
    engine: *mut InkEngine,
    layer_id: InkUuid,
    utf8_name: *const c_char,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let name = cstr_to_str(utf8_name, "utf8_name")?;
        (*engine)
            .inner
            .lock()
            .rename_layer(layer_id.to_uuid(), name)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_set_visible(
    engine: *mut InkEngine,
    layer_id: InkUuid,
    visible: InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .set_layer_visible(layer_id.to_uuid(), visible != 0)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_begin_opacity_drag(
    engine: *mut InkEngine,
    layer_id: InkUuid,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .begin_opacity_drag(layer_id.to_uuid())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_set_opacity(
    engine: *mut InkEngine,
    layer_id: InkUuid,
    opacity: f32,
    record_undo: InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .set_layer_opacity(layer_id.to_uuid(), opacity, record_undo != 0)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_end_opacity_drag(
    engine: *mut InkEngine,
    commit: InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().end_opacity_drag(commit != 0)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_set_blend(
    engine: *mut InkEngine,
    layer_id: InkUuid,
    blend: InkBlendMode,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let b = parse_blend(blend)?;
        (*engine).inner.lock().set_layer_blend(layer_id.to_uuid(), b)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_preview_blend(
    engine: *mut InkEngine,
    layer_id: InkUuid,
    blend_or_neg1: i32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let mode = if blend_or_neg1 < 0 {
            None
        } else {
            Some(Blend::from_i32(blend_or_neg1).ok_or_else(|| {
                InkError::InvalidArg(format!("无效混合模式: {blend_or_neg1}"))
            })?)
        };
        (*engine)
            .inner
            .lock()
            .preview_blend(mode, layer_id.to_option_uuid());
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_toggle_clip(
    engine: *mut InkEngine,
    layer_id: InkUuid,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .toggle_clip(layer_id.to_option_uuid())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_toggle_alpha_lock(
    engine: *mut InkEngine,
    layer_id: InkUuid,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .toggle_alpha_lock(layer_id.to_option_uuid())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_merge_down(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().merge_down()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_merge_group(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().merge_group()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_merge_visible(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().merge_visible()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_mask_create(
    engine: *mut InkEngine,
    source: InkLayerMaskSource,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let s = LayerMaskSource::from_i32(source)
            .ok_or_else(|| InkError::InvalidArg(format!("无效蒙版来源: {source}")))?;
        (*engine).inner.lock().create_layer_mask(s)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_mask_toggle_enabled(
    engine: *mut InkEngine,
    layer_id: InkUuid,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .toggle_layer_mask(layer_id.to_option_uuid())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_mask_toggle_solo_preview(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().toggle_mask_preview()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_mask_invert(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().invert_layer_mask()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_mask_remove(
    engine: *mut InkEngine,
    apply_to_layer: InkBool,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine)
            .inner
            .lock()
            .remove_layer_mask(apply_to_layer != 0)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_layer_render_thumbnail(
    engine: *mut InkEngine,
    layer_id: InkUuid,
    is_mask: InkBool,
    size_px: u32,
    out_image: *mut InkImageBuffer,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_image.is_null() {
            return Err(InkError::NullPointer("engine or out_image".into()));
        }
        let side = if size_px == 0 { 64 } else { size_px };
        let (pixels, w, h) = (*engine).inner.lock().render_layer_thumbnail(
            layer_id.to_uuid(),
            is_mask != 0,
            side,
        )?;
        *out_image = vec_into_image_buffer(pixels, w, h);
        Ok(())
    })
}

// ============================================================================
// 12. Undo / Redo History
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_undo(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().undo()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_redo(engine: *mut InkEngine) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        (*engine).inner.lock().redo()
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_history_get_labels(
    engine: *const InkEngine,
    out_undo_label: *mut *mut c_char,
    out_redo_label: *mut *mut c_char,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() {
            return Err(InkError::NullPointer("engine".into()));
        }
        let eng = (*engine).inner.lock();
        let (undo, redo) = eng.history_labels();
        if !out_undo_label.is_null() {
            *out_undo_label = undo.map(alloc_c_string).unwrap_or(std::ptr::null_mut());
        }
        if !out_redo_label.is_null() {
            *out_redo_label = redo.map(alloc_c_string).unwrap_or(std::ptr::null_mut());
        }
        Ok(())
    })
}

// ============================================================================
// 13. Clipboard Helpers (RGBA / Encoded PNG + Document Origin)
// ============================================================================

#[no_mangle]
pub unsafe extern "C" fn inkstone_clipboard_copy_rgba(
    engine: *mut InkEngine,
    out_image: *mut InkImageBuffer,
    out_origin_x: *mut i32,
    out_origin_y: *mut i32,
    out_doc_width: *mut u32,
    out_doc_height: *mut u32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_image.is_null() {
            return Err(InkError::NullPointer("engine or out_image".into()));
        }
        let mut eng = (*engine).inner.lock();
        let dw = eng.doc.width as u32;
        let dh = eng.doc.height as u32;
        let Some((pixels, w, h, ox, oy)) = eng.copy_pixels_rgba()? else {
            return Err(InkError::NotFound("没有可复制的像素".into()));
        };
        *out_image = vec_into_image_buffer(pixels, w, h);
        if !out_origin_x.is_null() {
            *out_origin_x = ox;
        }
        if !out_origin_y.is_null() {
            *out_origin_y = oy;
        }
        if !out_doc_width.is_null() {
            *out_doc_width = dw;
        }
        if !out_doc_height.is_null() {
            *out_doc_height = dh;
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_clipboard_copy_png(
    engine: *mut InkEngine,
    out_png: *mut InkByteBuffer,
    out_origin_x: *mut i32,
    out_origin_y: *mut i32,
    out_doc_width: *mut u32,
    out_doc_height: *mut u32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || out_png.is_null() {
            return Err(InkError::NullPointer("engine or out_png".into()));
        }
        let mut eng = (*engine).inner.lock();
        let dw = eng.doc.width as u32;
        let dh = eng.doc.height as u32;
        let dpi = eng.doc.dpi;
        let Some((pixels, w, h, ox, oy)) = eng.copy_pixels_rgba()? else {
            return Err(InkError::NotFound("没有可复制的像素".into()));
        };
        let png = encode_png_bytes(&pixels, w, h, dpi)?;
        *out_png = vec_into_byte_buffer(png);
        if !out_origin_x.is_null() {
            *out_origin_x = ox;
        }
        if !out_origin_y.is_null() {
            *out_origin_y = oy;
        }
        if !out_doc_width.is_null() {
            *out_doc_width = dw;
        }
        if !out_doc_height.is_null() {
            *out_doc_height = dh;
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_clipboard_paste_rgba(
    engine: *mut InkEngine,
    rgba_pixels: *const u8,
    width: u32,
    height: u32,
    has_origin: InkBool,
    origin_x: i32,
    origin_y: i32,
    src_doc_width: u32,
    src_doc_height: u32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || rgba_pixels.is_null() {
            return Err(InkError::NullPointer("engine or rgba_pixels".into()));
        }
        let byte_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| InkError::InvalidArg("像素尺寸溢出".into()))?;
        let slice = std::slice::from_raw_parts(rgba_pixels, byte_len);
        let origin = if has_origin != 0 {
            Some((origin_x, origin_y, src_doc_width, src_doc_height))
        } else {
            None
        };
        (*engine)
            .inner
            .lock()
            .paste_pixels_rgba(slice, width, height, origin)
    })
}

#[no_mangle]
pub unsafe extern "C" fn inkstone_clipboard_paste_encoded(
    engine: *mut InkEngine,
    encoded_bytes: *const u8,
    len: usize,
    has_origin: InkBool,
    origin_x: i32,
    origin_y: i32,
    src_doc_width: u32,
    src_doc_height: u32,
) -> InkStatus {
    ffi_guard(|| {
        if engine.is_null() || encoded_bytes.is_null() || len == 0 {
            return Err(InkError::NullPointer("engine or encoded_bytes".into()));
        }
        let slice = std::slice::from_raw_parts(encoded_bytes, len);
        let (rgba, w, h) = decode_encoded_image_to_premul_rgba(slice)?;
        let origin = if has_origin != 0 {
            Some((origin_x, origin_y, src_doc_width, src_doc_height))
        } else {
            None
        };
        (*engine)
            .inner
            .lock()
            .paste_pixels_rgba(&rgba, w, h, origin)
    })
}
