using System;
using System.Runtime.InteropServices;

namespace InkStone.App.Native;

/// <summary>
/// Flat C99 P/Invoke bindings matching core/crates/inkstone-ffi/include/inkstone_core.h (ABI v1).
/// </summary>
public static unsafe partial class InkStoneNative
{
    public const string DllName = "inkstone_core.dll";
    public const uint ExpectedAbiVersion = 4;

    // 1. ABI Version, Errors & Memory Deallocation
    [LibraryImport(DllName)]
    public static partial uint inkstone_abi_version();

    [LibraryImport(DllName)]
    public static partial nint inkstone_last_error();

    [LibraryImport(DllName)]
    public static partial void inkstone_clear_error();

    [LibraryImport(DllName)]
    public static partial void inkstone_string_free(nint ptr);

    [LibraryImport(DllName)]
    public static partial void inkstone_bytes_free(byte* ptr, nuint len);

    [LibraryImport(DllName)]
    public static partial void inkstone_image_buffer_free(InkImageBuffer buf);

    public static string? GetLastError()
    {
        nint ptr = inkstone_last_error();
        return ptr == 0 ? null : Marshal.PtrToStringUTF8(ptr);
    }

    public static string? ConsumeOwnedString(nint ptr)
    {
        if (ptr == 0)
        {
            return null;
        }
        try
        {
            return Marshal.PtrToStringUTF8(ptr);
        }
        finally
        {
            inkstone_string_free(ptr);
        }
    }

    // 2. Engine Lifecycle & Diagnostics
    [LibraryImport(DllName)]
    public static partial nint inkstone_engine_create(
        uint width,
        uint height,
        uint dpi,
        InkColorSpace colorSpace,
        byte withPaper);

    [LibraryImport(DllName)]
    public static partial void inkstone_engine_destroy(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_engine_get_gpu_info(nint engine, out nint outJson);

    [LibraryImport(DllName)]
    internal static partial InkStatus inkstone_engine_check_device(nint engine);

    [LibraryImport(DllName)]
    internal static partial InkStatus inkstone_doc_capture_recovery(nint engine, ulong knownRevision, out nint snapshot, out ulong revision);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    internal static partial InkStatus inkstone_doc_write_recovery(nint snapshot, string path);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    internal static partial InkStatus inkstone_doc_restore_recovery(nint engine, string path);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_engine_trim_memory(nint engine, byte underPressure);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_engine_take_notification(nint engine, out nint outMessage);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_engine_take_stroke_profile(nint engine, out nint outJson);

    // 3. D3D12 SwapChainPanel Presentation (G-Sync / VRR Safe)
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_present_attach_panel(
        nint engine,
        nint swapChainPanelUnknown,
        uint widthPx,
        uint heightPx,
        float dpiScaleX,
        float dpiScaleY);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_present_detach_panel(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_present_resize(
        nint engine,
        uint widthPx,
        uint heightPx,
        float dpiScaleX,
        float dpiScaleY);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_present_set_viewport(nint engine, in InkViewport viewport);

    [LibraryImport(DllName)]
    public static partial byte inkstone_present_is_dirty(nint engine);

    [LibraryImport(DllName)]
    public static partial void inkstone_present_mark_dirty(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_present_render_if_dirty(nint engine, out byte outPresented);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_present_render_to_rgba(
        nint engine,
        uint widthPx,
        uint heightPx,
        out InkImageBuffer outImage);

    // 4. Document Lifecycle, Save/Open, Export & PSD Import
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_doc_new(
        nint engine,
        uint width,
        uint height,
        uint dpi,
        InkColorSpace colorSpace,
        byte withPaper);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_doc_open(nint engine, string utf8Path);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_doc_import_file(nint engine, string utf8Path);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_doc_place_image(nint engine, string utf8Path);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_doc_save(nint engine, string utf8Path);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_doc_export(
        nint engine,
        string utf8Path,
        InkExportFormat format,
        float jpegQuality);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_doc_get_info(nint engine, out InkDocumentInfo outInfo);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_doc_mark_saved(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_doc_read_merged_rgba(nint engine, out InkImageBuffer outImage);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_doc_render_cover(nint engine, uint maxSide, out InkImageBuffer outImage);

    // 5. Tools, Brushes, Eraser & Color Math
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_tool_set(nint engine, InkTool tool);

    [LibraryImport(DllName)]
    public static partial InkTool inkstone_tool_get(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_brush_set_settings(nint engine, in InkBrushSettings settings);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_brush_get_settings(nint engine, out InkBrushSettings outSettings);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_brush_set_profile(nint engine, InkBrushFamily family, in InkBrushProfile profile);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_brush_get_profile(nint engine, InkBrushFamily family, out InkBrushProfile outProfile);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_brush_default_profile(InkBrushFamily family, out InkBrushProfile outProfile);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_eraser_set_settings(nint engine, in InkEraserSettings settings);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_eraser_get_settings(nint engine, out InkEraserSettings outSettings);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_brush_render_preview(
        nint engine,
        in InkBrushSettings settings,
        uint width,
        uint height,
        InkColor strokeColor,
        out InkImageBuffer outImage);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_color_set_foreground(nint engine, InkColor color);

    [LibraryImport(DllName)]
    public static partial InkColor inkstone_color_get_foreground(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_color_set_background(nint engine, InkColor color);

    [LibraryImport(DllName)]
    public static partial InkColor inkstone_color_get_background(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_color_swap(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_color_reset(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_color_sample(
        nint engine,
        float docX,
        float docY,
        byte sampleMaskIfEditing,
        out InkColor outColor,
        out byte outFound);

    [LibraryImport(DllName)]
    public static partial InkHsvColor inkstone_color_rgb_to_hsv(InkColor rgb);

    [LibraryImport(DllName)]
    public static partial InkColor inkstone_color_hsv_to_rgb(InkHsvColor hsv);

    [LibraryImport(DllName)]
    public static partial InkHslColor inkstone_color_rgb_to_hsl(InkColor rgb);

    [LibraryImport(DllName)]
    public static partial InkColor inkstone_color_hsl_to_rgb(InkHslColor hsl);

    [LibraryImport(DllName)]
    public static partial InkLabColor inkstone_color_rgb_to_lab(InkColor rgb);

    [LibraryImport(DllName)]
    public static partial InkColor inkstone_color_lab_to_rgb(InkLabColor lab, out byte outInGamut);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_color_palettes_json(out nint outJson);

    // 6. Pen / Stroke Input
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_stroke_begin(nint engine, InkTool tool, uint grainSeed);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_stroke_push_samples_with_angle(nint engine, InkPenSample* samples, nuint count, out float angle);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_stroke_airbrush_hold(nint engine, in InkPenSample sample, double elapsedSeconds);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_stroke_end(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_stroke_cancel(nint engine);

    // 7. Willow Tool
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_willow_begin(
        nint engine,
        float docX,
        float docY,
        float zoom,
        InkWillowMode mode,
        float opacity,
        byte pigment);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_willow_append(nint engine, InkPoint* points, nuint count);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_willow_finish(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_willow_cancel(nint engine);

    // 8. Bucket Flood Fill & Gradient
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_bucket_fill(
        nint engine,
        float docX,
        float docY,
        InkColor color,
        in InkWandOptions options);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_gradient_apply(
        nint engine,
        InkGradientStop* stops,
        nuint stopCount,
        byte reversed,
        InkGradientOp op,
        InkPoint startPt,
        InkPoint endPt,
        float opacity);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_gradient_presets_json(out nint outJson);

    // 9. Selection & Pixel Fill / Clear
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_selection_lasso(nint engine, InkPoint* points, nuint count, InkMaskOp op);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_selection_wand(
        nint engine,
        float docX,
        float docY,
        in InkWandOptions options,
        InkMaskOp op);

    [LibraryImport(DllName)]
    internal static partial InkStatus inkstone_wand_drag_begin(nint engine, InkPoint seed, in InkWandOptions options, InkMaskOp op, out WandDragHandle drag);

    [LibraryImport(DllName)]
    internal static partial InkStatus inkstone_wand_drag_compute(WandDragHandle drag, int tolerance);

    [LibraryImport(DllName)]
    internal static partial InkStatus inkstone_wand_drag_show(nint engine, WandDragHandle drag, byte commit);

    [LibraryImport(DllName)]
    internal static partial InkStatus inkstone_wand_preview_cancel(nint engine);

    [LibraryImport(DllName)]
    internal static partial void inkstone_wand_drag_free(nint drag);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_selection_select_all(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_selection_clear(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_selection_invert(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_selection_from_layer_alpha(nint engine, InkUuid layerId, InkMaskOp op);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_selection_from_layer_mask(nint engine, InkUuid layerId, InkMaskOp op);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_selection_get_bounds(nint engine, out InkRect outBounds, out byte outHasSelection);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_pixels_clear(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_pixels_fill(nint engine, InkColor color);

    // 10. Move & Free Transform
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_transform_begin(nint engine, out InkRect outSourceBounds);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_transform_set_matrix(nint engine, InkAffineTransform matrix);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_transform_relative(nint engine, float scaleX, float scaleY, float angleRadians);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_transform_get_state(
        nint engine,
        InkPoint* outCorners4,
        out InkRect outSourceBounds,
        out InkAffineTransform outMatrix,
        out byte outActive);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_transform_apply(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_transform_cancel(nint engine);

    // 11. Layers, Groups, Blend Modes, Layer Masks & Thumbnails
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layers_list(nint engine, InkLayerDesc* outBuf, nuint capacity, out nuint outCount);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layers_list_json(nint engine, out nint outJson);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_set_active(nint engine, InkUuid layerId, byte editMask);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_add(nint engine, InkLayerKind kind, out InkUuid outId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_group_active(nint engine, out InkUuid outGroupId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_duplicate(nint engine, out InkUuid outId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_remove(nint engine, InkUuid layerId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_move(nint engine, InkUuid layerId, InkUuid newParentId, uint index);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_shift(nint engine, int delta);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_layer_rename(nint engine, InkUuid layerId, string utf8Name);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_set_visible(nint engine, InkUuid layerId, byte visible);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_begin_opacity_drag(nint engine, InkUuid layerId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_set_opacity(nint engine, InkUuid layerId, float opacity, byte recordUndo);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_end_opacity_drag(nint engine, byte commit);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_set_blend(nint engine, InkUuid layerId, InkBlendMode blend);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_preview_blend(nint engine, InkUuid layerId, int blendOrNeg1);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_toggle_clip(nint engine, InkUuid layerId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_toggle_alpha_lock(nint engine, InkUuid layerId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_merge_down(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_merge_group(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_merge_visible(nint engine);

    // Layer Masks
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_mask_create(nint engine, InkLayerMaskSource source);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_mask_toggle_enabled(nint engine, InkUuid layerId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_mask_toggle_solo_preview(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_mask_invert(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_mask_remove(nint engine, byte applyToLayer);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_layer_render_thumbnail(
        nint engine,
        InkUuid layerId,
        byte isMask,
        uint sizePx,
        out InkImageBuffer outImage);

    // 12. Undo / Redo History
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_undo(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_redo(nint engine);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_history_get_labels(nint engine, out nint outUndoLabel, out nint outRedoLabel);

    // 13. Clipboard Helpers
    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_clipboard_copy_rgba(
        nint engine,
        out InkImageBuffer outImage,
        out int outOriginX,
        out int outOriginY,
        out uint outDocWidth,
        out uint outDocHeight);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_clipboard_copy_png(
        nint engine,
        out InkByteBuffer outPng,
        out int outOriginX,
        out int outOriginY,
        out uint outDocWidth,
        out uint outDocHeight);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_clipboard_paste_rgba(
        nint engine,
        byte* rgbaPixels,
        uint width,
        uint height,
        byte hasOrigin,
        int originX,
        int originY,
        uint srcDocWidth,
        uint srcDocHeight);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_clipboard_paste_encoded(
        nint engine,
        byte* encodedBytes,
        nuint len,
        byte hasOrigin,
        int originX,
        int originY,
        uint srcDocWidth,
        uint srcDocHeight);

    // 14. Gallery Library, Presets, Templates & WorkspaceState
    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial nint inkstone_library_open(string? utf8RootDirOrNull);

    [LibraryImport(DllName)]
    public static partial void inkstone_library_destroy(nint lib);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_library_list_json(
        nint lib,
        string? utf8SearchOrNull,
        byte lockedOnly,
        InkUuid stackIdOrZero,
        out nint outJson);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_library_set_sort(nint lib, InkLibrarySort sort);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_library_create_project(
        nint lib,
        nint engine,
        string utf8Title,
        uint width,
        uint height,
        uint dpi,
        InkColorSpace colorSpace,
        byte withPaper,
        InkUuid stackIdOrZero,
        out InkUuid outProjectId);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_library_import_project(
        nint lib,
        nint engine,
        string utf8FilePath,
        InkUuid stackIdOrZero,
        out InkUuid outProjectId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_library_open_project(nint lib, nint engine, InkUuid projectId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_library_save_project(nint lib, nint engine, InkUuid projectId);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_library_save_new_project(
        nint lib, nint engine, string utf8Title, out InkUuid outProjectId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_library_duplicate_project(nint lib, InkUuid projectId, out InkUuid outNewId);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_library_rename_project(nint lib, InkUuid projectId, string utf8Title);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_library_delete_project(nint lib, InkUuid projectId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_library_set_locked(nint lib, InkUuid projectId, byte locked);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_library_get_thumbnail_path(nint lib, InkUuid projectId, out nint outUtf8Path);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_library_create_stack(
        nint lib,
        string utf8Title,
        InkUuid* projectIds,
        nuint count,
        out InkUuid outStackId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_library_add_to_stack(nint lib, InkUuid projectId, InkUuid stackId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_library_remove_from_stack(nint lib, InkUuid projectId);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_library_rename_stack(nint lib, InkUuid stackId, string utf8Title);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_library_ungroup_stack(nint lib, InkUuid stackId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_library_delete_stack(nint lib, InkUuid stackId, byte deleteProjects);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_templates_list_json(uint screenWidthPx, uint screenHeightPx, out nint outJson);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_presets_list_json(nint lib, out nint outJson);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_presets_add_custom(
        nint lib,
        string utf8Title,
        in InkBrushSettings settings,
        out nint outPresetId);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_presets_rename_custom(nint lib, string utf8PresetId, string utf8Title);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_presets_move_custom(nint lib, string utf8PresetId, string utf8Folder);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_presets_delete_custom(nint lib, string utf8PresetId);

    [LibraryImport(DllName)]
    public static partial InkStatus inkstone_workspace_load_json(nint lib, out nint outJson);

    [LibraryImport(DllName, StringMarshalling = StringMarshalling.Utf8)]
    public static partial InkStatus inkstone_workspace_save_json(nint lib, string utf8Json);
}
