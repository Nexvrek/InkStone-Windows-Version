/**
 * @file inkstone_core.h
 * @brief Frozen flat C99 ABI contract for inkstone_core.dll (InkStone Windows).
 *
 * Conventions:
 * - All strings are UTF-8 null-terminated (`const char*` / `char*`).
 * - Strings and buffers allocated by inkstone_core.dll MUST be freed with
 *   `inkstone_string_free`, `inkstone_bytes_free`, or `inkstone_image_buffer_free`.
 * - `InkBool` is a 1-byte `uint8_t` (`0` = false, non-zero = true) for 100%
 *   blittable struct layout parity across C, Rust `#[repr(C)]`, and .NET 10 P/Invoke.
 * - `InkUuid` stores 16 bytes in RFC 4122 big-endian order
 *   (Rust: `Uuid::as_bytes()`, .NET 10: `guid.ToByteArray(bigEndian: true)`).
 * - All exported functions catch Rust panics at the FFI boundary and report
 *   detailed UTF-8 error text via `inkstone_last_error()`.
 */

#ifndef INKSTONE_CORE_H
#define INKSTONE_CORE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#if defined(_WIN32)
  #if defined(INKSTONE_CORE_EXPORTS)
    #define INKSTONE_API __declspec(dllexport)
  #elif defined(INKSTONE_CORE_STATIC)
    #define INKSTONE_API
  #else
    #define INKSTONE_API __declspec(dllimport)
  #endif
#else
  #define INKSTONE_API __attribute__((visibility("default")))
#endif

#define INKSTONE_ABI_VERSION 4u
#define INKSTONE_TILE_SIDE 256u
#define INKSTONE_MAX_CANVAS_SIDE 8192u

typedef uint8_t InkBool;
#define INK_FALSE ((InkBool)0u)
#define INK_TRUE  ((InkBool)1u)

/* ============================================================================
 * Opaque Handles
 * ========================================================================== */

typedef struct InkEngine InkEngine;
typedef struct InkLibrary InkLibrary;
typedef struct InkBrushImport InkBrushImport;

/* ============================================================================
 * Status & Basic Types
 * ========================================================================== */

typedef int32_t InkStatus;
enum {
    INK_OK                 = 0,
    INK_ERR_NULL_POINTER   = 1,
    INK_ERR_INVALID_ARG    = 2,
    INK_ERR_INVALID_STATE  = 3,
    INK_ERR_NOT_FOUND      = 4,
    INK_ERR_GPU            = 5,
    INK_ERR_IO             = 6,
    INK_ERR_FORMAT         = 7,
    INK_ERR_OUT_OF_MEMORY  = 8,
    INK_ERR_LOCKED         = 9,
    INK_ERR_PANIC          = 10,
    INK_ERR_UNSUPPORTED    = 11
};

typedef struct InkUuid {
    uint8_t bytes[16];
} InkUuid;

typedef struct InkByteBuffer {
    uint8_t* data;
    size_t len;
} InkByteBuffer;

/** Premultiplied 8-bit RGBA image buffer (`len == stride * height`). */
typedef struct InkImageBuffer {
    uint8_t* pixels;
    size_t len;
    uint32_t width;
    uint32_t height;
    uint32_t stride;
} InkImageBuffer;

typedef struct InkPoint {
    float x;
    float y;
} InkPoint;

typedef struct InkRect {
    float x;
    float y;
    float width;
    float height;
} InkRect;

/**
 * 2D affine transform matching CGAffineTransform:
 *   x' = a * x + c * y + tx
 *   y' = b * x + d * y + ty
 */
typedef struct InkAffineTransform {
    float a;
    float b;
    float c;
    float d;
    float tx;
    float ty;
} InkAffineTransform;

/** Straight sRGB color in [0, 1] (`a` defaults to 1.0). */
typedef struct InkColor {
    float r;
    float g;
    float b;
    float a;
} InkColor;

/** HSV color: h in [0, 1], s in [0, 1], v in [0, 1]. */
typedef struct InkHsvColor {
    float h;
    float s;
    float v;
} InkHsvColor;

/** HSL color: h in [0, 360], s in [0, 100], l in [0, 100]. */
typedef struct InkHslColor {
    float h;
    float s;
    float l;
} InkHslColor;

/** CIE LAB color (D65): l in [0, 100], a, b. */
typedef struct InkLabColor {
    float l;
    float a;
    float b;
} InkLabColor;

/* ============================================================================
 * Domain Enums (exact numeric parity with InkStone macOS)
 * ========================================================================== */

typedef int32_t InkColorSpace;
enum {
    INK_COLOR_SPACE_SRGB       = 0,
    INK_COLOR_SPACE_DISPLAY_P3 = 1,
    INK_COLOR_SPACE_ADOBE_RGB  = 2
};

typedef int32_t InkBlendMode;
enum {
    INK_BLEND_NORMAL      = 0,
    INK_BLEND_MULTIPLY    = 1,
    INK_BLEND_SCREEN      = 2,
    INK_BLEND_OVERLAY     = 3,
    INK_BLEND_SOFT_LIGHT  = 4,
    INK_BLEND_HARD_LIGHT  = 5,
    INK_BLEND_DARKEN      = 6,
    INK_BLEND_LIGHTEN     = 7,
    INK_BLEND_COLOR_DODGE = 8,
    INK_BLEND_COLOR_BURN  = 9,
    INK_BLEND_DIFFERENCE  = 10,
    INK_BLEND_EXCLUSION   = 11,
    INK_BLEND_ADD         = 12
};

typedef int32_t InkLayerKind;
enum {
    INK_LAYER_PAINT = 0,
    INK_LAYER_GROUP = 1,
    INK_LAYER_PAPER = 2
};

typedef int32_t InkTool;
enum {
    INK_TOOL_BRUSH     = 0,
    INK_TOOL_SMUDGE    = 1,
    INK_TOOL_ERASER    = 2,
    INK_TOOL_WILLOW    = 3,
    INK_TOOL_BUCKET    = 4,
    INK_TOOL_GRADIENT  = 5,
    INK_TOOL_PICKER    = 6,
    INK_TOOL_LASSO     = 7,
    INK_TOOL_WAND      = 8,
    INK_TOOL_MOVE      = 9,
    INK_TOOL_TRANSFORM = 10,
    INK_TOOL_HAND      = 11,
    INK_TOOL_ZOOM      = 12
};

typedef int32_t InkBrushFamily;
enum {
    INK_BRUSH_HARD     = 0,
    INK_BRUSH_AIR      = 1,
    INK_BRUSH_NINETEEN = 2,
    INK_BRUSH_BRISTLE  = 3,
    INK_BRUSH_PENCIL   = 4
};

typedef int32_t InkBrushTipShape;
enum {
    INK_TIP_ROUND           = 0,
    INK_TIP_FLAT            = 1,
    INK_TIP_BRISTLE         = 2,
    INK_TIP_GRAIN           = 3,
    INK_TIP_OBTUSE_TRIANGLE = 4
};

typedef int32_t InkBrushPresetGroup;
enum {
    INK_BRUSH_GROUP_PAINTING  = 0,
    INK_BRUSH_GROUP_SKETCHING = 1,
    INK_BRUSH_GROUP_TEXTURE   = 2,
    INK_BRUSH_GROUP_CUSTOM    = 3
};

typedef int32_t InkWillowMode;
enum {
    INK_WILLOW_FILL  = 0,
    INK_WILLOW_ERASE = 1
};

typedef int32_t InkGradientOp;
enum {
    INK_GRADIENT_LINEAR = 0,
    INK_GRADIENT_RADIAL = 1,
    INK_GRADIENT_MAP    = 2
};

typedef int32_t InkMaskOp;
enum {
    INK_MASK_OP_REPLACE   = 0,
    INK_MASK_OP_ADD       = 1,
    INK_MASK_OP_SUBTRACT  = 2,
    INK_MASK_OP_INTERSECT = 3
};

typedef int32_t InkLayerMaskSource;
enum {
    INK_LAYER_MASK_WHITE            = 0,
    INK_LAYER_MASK_BLACK            = 1,
    INK_LAYER_MASK_REVEAL_SELECTION = 2,
    INK_LAYER_MASK_HIDE_SELECTION   = 3
};

typedef int32_t InkExportFormat;
enum {
    INK_EXPORT_PNG      = 0,
    INK_EXPORT_JPEG     = 1,
    INK_EXPORT_INKSTONE = 2,
    INK_EXPORT_TIFF     = 3,
    INK_EXPORT_BMP      = 4,
    INK_EXPORT_WEBP     = 5
};

typedef int32_t InkLibrarySort;
enum {
    INK_SORT_MODIFIED_DESC = 0,
    INK_SORT_CREATED_DESC  = 1,
    INK_SORT_NAME_ASC      = 2,
    INK_SORT_SIZE_DESC     = 3
};

/* ============================================================================
 * Composite POD Parameter Structs
 * ========================================================================== */

/**
 * Pen / Mouse / Touch sample in document pixel coordinates.
 * High-frequency batches from WinUI `PointerPoint.GetIntermediatePoints`
 * are passed directly as a contiguous array.
 */
typedef struct InkPenSample {
    float x;
    float y;
    float pressure;      /* [0, 1]; mouse sends 1.0 */
    float tilt_x;        /* [-1, 1]; sin(tiltX) or normalized [-90°, 90°] */
    float tilt_y;        /* [-1, 1]; sin(tiltY) or normalized [-90°, 90°] */
    float roll;          /* Barrel twist / roll in radians */
    double timestamp;    /* Monotonic timestamp in seconds */
    InkBool is_eraser;   /* INK_TRUE when stylus eraser end is active */
    uint8_t _pad[7];
} InkPenSample;

typedef struct InkBrushProfile {
    InkBrushTipShape tip_shape;
    float hardness;
    float roundness;
    float angle;                    /* Degrees */
    float spacing;                  /* Fraction of diameter [0.02, 1.50] */
    float flow;                     /* [0.01, 1.0] */
    float size_pressure_min;        /* [0.0, 1.0] */
    float size_pressure_curve;      /* Gamma exponent */
    float flow_pressure_min;        /* [0.0, 1.0] */
    float flow_pressure_curve;      /* Gamma exponent */
    float smoothing;                /* [0.0, 1.0] */
    float grain_intensity;          /* Charcoal grain intensity [0.0, 1.0] */
    float grain_size;               /* Charcoal grain scale [1.0, 4.0] */
    InkBool follow_direction;
    InkBool pressure_size_enabled;
    InkBool pressure_flow_enabled;
    InkBool pressure_opacity_enabled;
    InkBool tilt_enabled;
    uint8_t prediction_ms;          /* Display-only lead [0, 24] ms; zero disables prediction */
    uint8_t _pad[2];
} InkBrushProfile;

typedef struct InkBrushSettings {
    InkBrushFamily brush;
    float size;                     /* Diameter in document px [1, 512] */
    float opacity;                  /* [0, 1] */
    float smudge_strength;          /* [0, 1] */
    float smudge_drag;              /* [0, 1] */
    InkColor color;
    InkBrushProfile profile;
    InkBool pigment;                /* Spectral Kubelka-Munk pigment mixing */
    InkBool smudge_axis_lock;       /* Dual-axis lock */
    InkBool smudge_dither;          /* Anti-banding 8-bit dither */
    uint8_t _pad[1];
} InkBrushSettings;

typedef struct InkEraserSettings {
    float size;                     /* [1, 512] */
    float opacity;                  /* [0, 1] */
    float hardness;                 /* [0, 1] */
    InkBool pressure_size_enabled;
    InkBool pressure_opacity_enabled;
    uint8_t _pad[2];
} InkEraserSettings;

typedef struct InkWandOptions {
    int32_t tolerance;              /* [0, 255] */
    float feather;                  /* [0, 32] px */
    int32_t expand;                 /* [-16, 16] px */
    InkBool contiguous;
    InkBool sample_all_layers;
    InkBool anti_alias;
    uint8_t _pad[1];
} InkWandOptions;

typedef struct InkGradientStop {
    float position;                 /* [0, 1] */
    InkColor color;                 /* r, g, b, a (a = stop opacity) */
} InkGradientStop;

typedef struct InkViewport {
    float offset_x;                 /* Canvas origin in DIPs */
    float offset_y;                 /* Canvas origin in DIPs */
    float zoom;                     /* Logical DIP zoom */
    float rotation;                 /* Radians */
    float dpi_scale_x;              /* SwapChainPanel CompositionScaleX */
    float dpi_scale_y;              /* SwapChainPanel CompositionScaleY */
    InkColor matte_color;           /* Backdrop color around artboard (premultiplied on GPU) */
    float ants_phase;               /* Selection marching ants phase [0, 1) */
    InkBool flipped_h;
    InkBool flipped_v;
    InkBool dark_mode;
    uint8_t _pad[1];
} InkViewport;

typedef struct InkDocumentInfo {
    uint32_t width;
    uint32_t height;
    uint32_t dpi;
    InkColorSpace color_space;
    InkUuid active_layer_id;
    uint32_t layer_count;
    uint64_t revision;
    InkBool editing_mask;
    InkBool solo_mask;
    InkBool has_selection;
    InkBool has_floating_transform;
    InkBool has_active_willow;
    InkBool is_dirty;
    InkBool can_undo;
    InkBool can_redo;
} InkDocumentInfo;

/** Flat layer descriptor returned by `inkstone_layers_list` (bottom-to-top root order, depth-first). */
typedef struct InkLayerDesc {
    InkUuid id;
    InkUuid parent_id;              /* All-zero for top-level root layers */
    InkUuid content_version;        /* Changes whenever layer/mask pixels change */
    InkLayerKind kind;
    InkBlendMode blend;
    float opacity;
    uint32_t child_count;
    uint32_t depth;
    InkBool visible;
    InkBool alpha_lock;
    InkBool clipped;
    InkBool has_mask;
    InkBool mask_enabled;
    uint8_t mask_background;
    uint8_t _pad[2];
    char name[128];                 /* UTF-8 null-terminated display name */
} InkLayerDesc;

/* ============================================================================
 * 1. ABI Version, Errors & Memory Deallocation
 * ========================================================================== */

INKSTONE_API uint32_t inkstone_abi_version(void);

/** Thread-local UTF-8 error message from the last failed call, or NULL. Borrowed pointer. */
INKSTONE_API const char* inkstone_last_error(void);
INKSTONE_API void inkstone_clear_error(void);

INKSTONE_API void inkstone_string_free(char* ptr);
INKSTONE_API void inkstone_bytes_free(uint8_t* ptr, size_t len);
INKSTONE_API void inkstone_image_buffer_free(InkImageBuffer buf);

/* ============================================================================
 * 2. Engine Lifecycle & Diagnostics
 * ========================================================================== */

INKSTONE_API InkEngine* inkstone_engine_create(
    uint32_t width,
    uint32_t height,
    uint32_t dpi,
    InkColorSpace color_space,
    InkBool with_paper);

INKSTONE_API void inkstone_engine_destroy(InkEngine* engine);

/** Returns JSON with D3D12 adapter name, VRAM bytes, typed UAV load support, etc. */
INKSTONE_API InkStatus inkstone_engine_get_gpu_info(const InkEngine* engine, char** out_json);

/* Device health includes the DRED diagnosis in inkstone_last_error on removal. */
INKSTONE_API InkStatus inkstone_engine_check_device(const InkEngine* engine);
/* Capture only a new committed revision. A NULL snapshot on success means no change.
 * The snapshot is independent of the engine. write_recovery consumes it on every return. */
typedef struct InkRecoverySnapshot InkRecoverySnapshot;
INKSTONE_API InkStatus inkstone_doc_capture_recovery(const InkEngine* engine, uint64_t known_revision,
    InkRecoverySnapshot** out_snapshot, uint64_t* out_revision);
INKSTONE_API InkStatus inkstone_doc_write_recovery(InkRecoverySnapshot* snapshot, const char* utf8_path);
INKSTONE_API InkStatus inkstone_doc_restore_recovery(InkEngine* engine, const char* utf8_path);

/** Trims render caches / spills cold undo entries under memory pressure. */
INKSTONE_API InkStatus inkstone_engine_trim_memory(InkEngine* engine, InkBool under_pressure);

/** Pops the next user-facing notification string (or sets *out_message = NULL if none). */
INKSTONE_API InkStatus inkstone_engine_take_notification(InkEngine* engine, char** out_message);

/* Diagnostic: timing of the most recent end_stroke as JSON. Free with inkstone_string_free. */
INKSTONE_API InkStatus inkstone_engine_take_stroke_profile(InkEngine* engine, char** out_json);

/* ============================================================================
 * 3. D3D12 SwapChainPanel Presentation (G-Sync / VRR Safe)
 * ========================================================================== */

/**
 * Attaches a WinUI 3 `SwapChainPanel` (`IUnknown*` queried for `ISwapChainPanelNative`).
 * Creates a `CreateSwapChainForComposition` swap chain with:
 * - B8G8R8A8_UNORM, BufferCount=3, FLIP_SEQUENTIAL, STRETCH, ALPHA_MODE_PREMULTIPLIED
 * - FRAME_LATENCY_WAITABLE_OBJECT, SetMaximumFrameLatency(1), NO ALLOW_TEARING
 * - Inverse DPI `SetMatrixTransform(1/dpi_scale_x, 1/dpi_scale_y)`
 */
INKSTONE_API InkStatus inkstone_present_attach_panel(
    InkEngine* engine,
    void* swap_chain_panel_unknown,
    uint32_t width_px,
    uint32_t height_px,
    float dpi_scale_x,
    float dpi_scale_y);

INKSTONE_API InkStatus inkstone_present_detach_panel(InkEngine* engine);

/**
 * GPU-fence-synchronized resize + inverse DPI transform update + immediate redraw.
 */
INKSTONE_API InkStatus inkstone_present_resize(
    InkEngine* engine,
    uint32_t width_px,
    uint32_t height_px,
    float dpi_scale_x,
    float dpi_scale_y);

INKSTONE_API InkStatus inkstone_present_set_viewport(
    InkEngine* engine,
    const InkViewport* viewport);

/** Cheap atomic check for WinUI `CompositionTarget.Rendering` (dirty-only present). */
INKSTONE_API InkBool inkstone_present_is_dirty(const InkEngine* engine);
INKSTONE_API void inkstone_present_mark_dirty(InkEngine* engine);

/**
 * If dirty, waits on the waitable latency object, composites visible dirty tiles,
 * renders to the backbuffer, and calls `Present1(1, 0, ...)`. Never spins when clean.
 */
INKSTONE_API InkStatus inkstone_present_render_if_dirty(
    InkEngine* engine,
    InkBool* out_presented);

/** Headless offscreen viewport render (for GPU verification & benchmarks). */
INKSTONE_API InkStatus inkstone_present_render_to_rgba(
    InkEngine* engine,
    uint32_t width_px,
    uint32_t height_px,
    InkImageBuffer* out_image);

/* ============================================================================
 * 4. Document Lifecycle, Save/Open, Export & PSD Import
 * ========================================================================== */

INKSTONE_API InkStatus inkstone_doc_new(
    InkEngine* engine,
    uint32_t width,
    uint32_t height,
    uint32_t dpi,
    InkColorSpace color_space,
    InkBool with_paper);

/** Opens a native `.inkstone` v1/v2/v3 painting file. */
INKSTONE_API InkStatus inkstone_doc_open(InkEngine* engine, const char* utf8_path);

/** Imports `.psd`, `.png`, `.jpg`/`.jpeg`, `.tif`/`.tiff`, `.bmp`, `.webp`, or `.inkstone`. */
INKSTONE_API InkStatus inkstone_doc_import_file(InkEngine* engine, const char* utf8_path);

INKSTONE_API InkStatus inkstone_doc_place_image(InkEngine* engine, const char* utf8_path);

/** Atomically saves the current document to `.inkstone` (v2 or v3 if masks exist). */
INKSTONE_API InkStatus inkstone_doc_save(InkEngine* engine, const char* utf8_path);

/** Exports flattened image (PNG/JPEG/TIFF/BMP/WebP) or native `.inkstone`. */
INKSTONE_API InkStatus inkstone_doc_export(
    InkEngine* engine,
    const char* utf8_path,
    InkExportFormat format,
    float jpeg_quality);

INKSTONE_API InkStatus inkstone_doc_get_info(const InkEngine* engine, InkDocumentInfo* out_info);
INKSTONE_API InkStatus inkstone_doc_mark_saved(InkEngine* engine);

/** Reads full-resolution premultiplied RGBA8 composite pixels. */
INKSTONE_API InkStatus inkstone_doc_read_merged_rgba(InkEngine* engine, InkImageBuffer* out_image);

/** Renders GPU-composited cover thumbnail with longest edge <= `max_side` (default 512). */
INKSTONE_API InkStatus inkstone_doc_render_cover(
    InkEngine* engine,
    uint32_t max_side,
    InkImageBuffer* out_image);

/* ============================================================================
 * 5. Tools, Brushes, Eraser & Color Math
 * ========================================================================== */

INKSTONE_API InkStatus inkstone_tool_set(InkEngine* engine, InkTool tool);
INKSTONE_API InkTool inkstone_tool_get(const InkEngine* engine);

INKSTONE_API InkStatus inkstone_brush_set_settings(InkEngine* engine, const InkBrushSettings* settings);
INKSTONE_API InkStatus inkstone_brush_get_settings(const InkEngine* engine, InkBrushSettings* out_settings);

INKSTONE_API InkStatus inkstone_brush_set_profile(
    InkEngine* engine,
    InkBrushFamily family,
    const InkBrushProfile* profile);
INKSTONE_API InkStatus inkstone_brush_get_profile(
    const InkEngine* engine,
    InkBrushFamily family,
    InkBrushProfile* out_profile);
INKSTONE_API InkStatus inkstone_brush_default_profile(
    InkBrushFamily family,
    InkBrushProfile* out_profile);

INKSTONE_API InkStatus inkstone_eraser_set_settings(InkEngine* engine, const InkEraserSettings* settings);
INKSTONE_API InkStatus inkstone_eraser_get_settings(const InkEngine* engine, InkEraserSettings* out_settings);

/** Renders an authentic GPU stroke preview into premultiplied RGBA8 for BrushLibrary/BrushStudio. */
INKSTONE_API InkStatus inkstone_brush_render_preview(
    InkEngine* engine,
    const InkBrushSettings* settings,
    uint32_t width,
    uint32_t height,
    InkColor stroke_color,
    InkImageBuffer* out_image);

INKSTONE_API InkStatus inkstone_color_set_foreground(InkEngine* engine, InkColor color);
INKSTONE_API InkColor inkstone_color_get_foreground(const InkEngine* engine);
INKSTONE_API InkStatus inkstone_color_set_background(InkEngine* engine, InkColor color);
INKSTONE_API InkColor inkstone_color_get_background(const InkEngine* engine);
INKSTONE_API InkStatus inkstone_color_swap(InkEngine* engine);
INKSTONE_API InkStatus inkstone_color_reset(InkEngine* engine);

/** Eyedropper color sampling across visible layers (or active mask grayscale when editing mask). */
INKSTONE_API InkStatus inkstone_color_sample(
    InkEngine* engine,
    float doc_x,
    float doc_y,
    InkBool sample_mask_if_editing,
    InkColor* out_color,
    InkBool* out_found);

/* Pure ColorMath helpers (stateless, safe on any thread) */
INKSTONE_API InkHsvColor inkstone_color_rgb_to_hsv(InkColor rgb);
INKSTONE_API InkColor inkstone_color_hsv_to_rgb(InkHsvColor hsv);
INKSTONE_API InkHslColor inkstone_color_rgb_to_hsl(InkColor rgb);
INKSTONE_API InkColor inkstone_color_hsl_to_rgb(InkHslColor hsl);
INKSTONE_API InkLabColor inkstone_color_rgb_to_lab(InkColor rgb);
INKSTONE_API InkColor inkstone_color_lab_to_rgb(InkLabColor lab, InkBool* out_in_gamut);
INKSTONE_API InkStatus inkstone_color_palettes_json(char** out_json);

/* ============================================================================
 * 6. Pen / Stroke Input (Brush, Eraser, Smudge)
 * ========================================================================== */

/**
 * Starts a stroke (`tool` is INK_TOOL_BRUSH, INK_TOOL_ERASER, or INK_TOOL_SMUDGE).
 * Pass `grain_seed == 0` for a random seed, or non-zero for deterministic replay/tests.
 */
INKSTONE_API InkStatus inkstone_stroke_begin(
    InkEngine* engine,
    InkTool tool,
    uint32_t grain_seed);

/** Ingests a batch of high-frequency pen/mouse samples (e.g. from `GetIntermediatePoints`). */
INKSTONE_API InkStatus inkstone_stroke_push_samples(
    InkEngine* engine,
    const InkPenSample* samples,
    size_t count);

/* Also returns the latest smoothed document-space stroke direction (radians). */
INKSTONE_API InkStatus inkstone_stroke_push_samples_with_angle(
    InkEngine* engine, const InkPenSample* samples, size_t count, float* out_angle);

/** Emits a timed airbrush hold dab while stationary pen/button remains pressed. */
INKSTONE_API InkStatus inkstone_stroke_airbrush_hold(
    InkEngine* engine,
    const InkPenSample* sample,
    double elapsed_seconds);

INKSTONE_API InkStatus inkstone_stroke_end(InkEngine* engine);
INKSTONE_API InkStatus inkstone_stroke_cancel(InkEngine* engine);

/* ============================================================================
 * 7. Willow Tool (柳叶笔)
 * ========================================================================== */

INKSTONE_API InkStatus inkstone_willow_begin(
    InkEngine* engine,
    float doc_x,
    float doc_y,
    float zoom,
    InkWillowMode mode,
    float opacity,
    InkBool pigment);

INKSTONE_API InkStatus inkstone_willow_append(
    InkEngine* engine,
    const InkPoint* points,
    size_t count);

INKSTONE_API InkStatus inkstone_willow_finish(InkEngine* engine);
INKSTONE_API InkStatus inkstone_willow_cancel(InkEngine* engine);

/* ============================================================================
 * 8. Bucket Flood Fill & Gradient
 * ========================================================================== */

INKSTONE_API InkStatus inkstone_bucket_fill(
    InkEngine* engine,
    float doc_x,
    float doc_y,
    InkColor color,
    const InkWandOptions* options);

INKSTONE_API InkStatus inkstone_gradient_apply(
    InkEngine* engine,
    const InkGradientStop* stops,
    size_t stop_count,
    InkBool reversed,
    InkGradientOp op,
    InkPoint start_pt,
    InkPoint end_pt,
    float opacity);

INKSTONE_API InkStatus inkstone_gradient_presets_json(char** out_json);

/* ============================================================================
 * 9. Selection & Pixel Fill / Clear
 * ========================================================================== */

INKSTONE_API InkStatus inkstone_selection_lasso(
    InkEngine* engine,
    const InkPoint* points,
    size_t count,
    InkMaskOp op);

INKSTONE_API InkStatus inkstone_selection_wand(
    InkEngine* engine,
    float doc_x,
    float doc_y,
    const InkWandOptions* options,
    InkMaskOp op);

/* A drag owns its readback and result. Serialize compute/show/free for one handle.
 * compute can run on a worker independently of engine input and presentation. */
typedef struct InkWandDrag InkWandDrag;
INKSTONE_API InkStatus inkstone_wand_drag_begin(InkEngine* engine, InkPoint seed,
    const InkWandOptions* options, InkMaskOp op, InkWandDrag** out_drag);
INKSTONE_API InkStatus inkstone_wand_drag_compute(InkWandDrag* drag, int32_t tolerance);
INKSTONE_API InkStatus inkstone_wand_drag_show(InkEngine* engine, const InkWandDrag* drag, InkBool commit);
INKSTONE_API InkStatus inkstone_wand_preview_cancel(InkEngine* engine);
INKSTONE_API void inkstone_wand_drag_free(InkWandDrag* drag);

INKSTONE_API InkStatus inkstone_selection_select_all(InkEngine* engine);
INKSTONE_API InkStatus inkstone_selection_clear(InkEngine* engine);
INKSTONE_API InkStatus inkstone_selection_invert(InkEngine* engine);

INKSTONE_API InkStatus inkstone_selection_from_layer_alpha(
    InkEngine* engine,
    InkUuid layer_id,
    InkMaskOp op);

INKSTONE_API InkStatus inkstone_selection_from_layer_mask(
    InkEngine* engine,
    InkUuid layer_id,
    InkMaskOp op);

INKSTONE_API InkStatus inkstone_selection_get_bounds(
    const InkEngine* engine,
    InkRect* out_bounds,
    InkBool* out_has_selection);

INKSTONE_API InkStatus inkstone_pixels_clear(InkEngine* engine);
INKSTONE_API InkStatus inkstone_pixels_fill(InkEngine* engine, InkColor color);

/* ============================================================================
 * 10. Move & Free Transform
 * ========================================================================== */

INKSTONE_API InkStatus inkstone_transform_begin(InkEngine* engine, InkRect* out_source_bounds);
INKSTONE_API InkStatus inkstone_transform_set_matrix(InkEngine* engine, InkAffineTransform matrix);

/** Applies scale/rotation around the current transformed center (Flip H/V, Rotate 90°). */
INKSTONE_API InkStatus inkstone_transform_relative(
    InkEngine* engine,
    float scale_x,
    float scale_y,
    float angle_radians);

INKSTONE_API InkStatus inkstone_transform_get_state(
    const InkEngine* engine,
    InkPoint out_corners[4],
    InkRect* out_source_bounds,
    InkAffineTransform* out_matrix,
    InkBool* out_active);

INKSTONE_API InkStatus inkstone_transform_apply(InkEngine* engine);
INKSTONE_API InkStatus inkstone_transform_cancel(InkEngine* engine);

/* ============================================================================
 * 11. Layers, Groups, Blend Modes, Layer Masks & Thumbnails
 * ========================================================================== */

/**
 * Copies flat layer descriptors into `out_buf` (pass NULL to query `*out_count`).
 * Order: bottom-to-top roots, depth-first children.
 */
INKSTONE_API InkStatus inkstone_layers_list(
    const InkEngine* engine,
    InkLayerDesc* out_buf,
    size_t capacity,
    size_t* out_count);

INKSTONE_API InkStatus inkstone_layers_list_json(const InkEngine* engine, char** out_json);

INKSTONE_API InkStatus inkstone_layer_set_active(InkEngine* engine, InkUuid layer_id, InkBool edit_mask);
INKSTONE_API InkStatus inkstone_layer_add(InkEngine* engine, InkLayerKind kind, InkUuid* out_id);
INKSTONE_API InkStatus inkstone_layer_group_active(InkEngine* engine, InkUuid* out_group_id);
INKSTONE_API InkStatus inkstone_layer_duplicate(InkEngine* engine, InkUuid* out_id);
INKSTONE_API InkStatus inkstone_layer_remove(InkEngine* engine, InkUuid layer_id);

/** Moves `layer_id` into `new_parent_id` (all-zero = root) at child index `index`. */
INKSTONE_API InkStatus inkstone_layer_move(
    InkEngine* engine,
    InkUuid layer_id,
    InkUuid new_parent_id,
    uint32_t index);

INKSTONE_API InkStatus inkstone_layer_shift(InkEngine* engine, int32_t delta);
INKSTONE_API InkStatus inkstone_layer_rename(InkEngine* engine, InkUuid layer_id, const char* utf8_name);
INKSTONE_API InkStatus inkstone_layer_set_visible(InkEngine* engine, InkUuid layer_id, InkBool visible);

INKSTONE_API InkStatus inkstone_layer_begin_opacity_drag(InkEngine* engine, InkUuid layer_id);
INKSTONE_API InkStatus inkstone_layer_set_opacity(
    InkEngine* engine,
    InkUuid layer_id,
    float opacity,
    InkBool record_undo);
INKSTONE_API InkStatus inkstone_layer_end_opacity_drag(InkEngine* engine, InkBool commit);

INKSTONE_API InkStatus inkstone_layer_set_blend(InkEngine* engine, InkUuid layer_id, InkBlendMode blend);

/** Live blend hover preview (`blend_or_neg1 == -1` clears preview). */
INKSTONE_API InkStatus inkstone_layer_preview_blend(
    InkEngine* engine,
    InkUuid layer_id,
    int32_t blend_or_neg1);

INKSTONE_API InkStatus inkstone_layer_toggle_clip(InkEngine* engine, InkUuid layer_id);
INKSTONE_API InkStatus inkstone_layer_toggle_alpha_lock(InkEngine* engine, InkUuid layer_id);

INKSTONE_API InkStatus inkstone_layer_merge_down(InkEngine* engine);
INKSTONE_API InkStatus inkstone_layer_merge_group(InkEngine* engine);
INKSTONE_API InkStatus inkstone_layer_merge_visible(InkEngine* engine);

/* Layer Masks */
INKSTONE_API InkStatus inkstone_mask_create(InkEngine* engine, InkLayerMaskSource source);
INKSTONE_API InkStatus inkstone_mask_toggle_enabled(InkEngine* engine, InkUuid layer_id);
INKSTONE_API InkStatus inkstone_mask_toggle_solo_preview(InkEngine* engine);
INKSTONE_API InkStatus inkstone_mask_invert(InkEngine* engine);
INKSTONE_API InkStatus inkstone_mask_remove(InkEngine* engine, InkBool apply_to_layer);

/** Renders a square `size_px x size_px` (typically 64x64) premultiplied RGBA8 layer or mask thumbnail. */
INKSTONE_API InkStatus inkstone_layer_render_thumbnail(
    InkEngine* engine,
    InkUuid layer_id,
    InkBool is_mask,
    uint32_t size_px,
    InkImageBuffer* out_image);

/* ============================================================================
 * 12. Undo / Redo History
 * ========================================================================== */

INKSTONE_API InkStatus inkstone_undo(InkEngine* engine);
INKSTONE_API InkStatus inkstone_redo(InkEngine* engine);

/** Outputs UTF-8 labels for the next undo/redo action (or NULL if stack is empty). */
INKSTONE_API InkStatus inkstone_history_get_labels(
    const InkEngine* engine,
    char** out_undo_label,
    char** out_redo_label);

/* ============================================================================
 * 13. Clipboard Helpers (RGBA / Encoded PNG + Document Origin)
 * ========================================================================== */

INKSTONE_API InkStatus inkstone_clipboard_copy_rgba(
    InkEngine* engine,
    InkImageBuffer* out_image,
    int32_t* out_origin_x,
    int32_t* out_origin_y,
    uint32_t* out_doc_width,
    uint32_t* out_doc_height);

INKSTONE_API InkStatus inkstone_clipboard_copy_png(
    InkEngine* engine,
    InkByteBuffer* out_png,
    int32_t* out_origin_x,
    int32_t* out_origin_y,
    uint32_t* out_doc_width,
    uint32_t* out_doc_height);

INKSTONE_API InkStatus inkstone_clipboard_paste_rgba(
    InkEngine* engine,
    const uint8_t* rgba_pixels,
    uint32_t width,
    uint32_t height,
    InkBool has_origin,
    int32_t origin_x,
    int32_t origin_y,
    uint32_t src_doc_width,
    uint32_t src_doc_height);

INKSTONE_API InkStatus inkstone_clipboard_paste_encoded(
    InkEngine* engine,
    const uint8_t* encoded_bytes,
    size_t len,
    InkBool has_origin,
    int32_t origin_x,
    int32_t origin_y,
    uint32_t src_doc_width,
    uint32_t src_doc_height);

/* ============================================================================
 * 14. Gallery Library, Custom Brush Presets, Templates & WorkspaceState
 * ========================================================================== */

/** Opens or initializes the local library (pass NULL to use `%LOCALAPPDATA%\InkStone`). */
INKSTONE_API InkLibrary* inkstone_library_open(const char* utf8_root_dir_or_null);
INKSTONE_API void inkstone_library_destroy(InkLibrary* lib);

/** Returns JSON list of top-level gallery items (projects + stacks) or projects inside `stack_id`. */
INKSTONE_API InkStatus inkstone_library_list_json(
    const InkLibrary* lib,
    const char* utf8_search_or_null,
    InkBool locked_only,
    InkUuid stack_id_or_zero,
    char** out_json);

INKSTONE_API InkStatus inkstone_library_set_sort(InkLibrary* lib, InkLibrarySort sort);

INKSTONE_API InkStatus inkstone_library_create_project(
    InkLibrary* lib,
    InkEngine* engine,
    const char* utf8_title,
    uint32_t width,
    uint32_t height,
    uint32_t dpi,
    InkColorSpace color_space,
    InkBool with_paper,
    InkUuid stack_id_or_zero,
    InkUuid* out_project_id);

INKSTONE_API InkStatus inkstone_library_import_project(
    InkLibrary* lib,
    InkEngine* engine,
    const char* utf8_file_path,
    InkUuid stack_id_or_zero,
    InkUuid* out_project_id);

INKSTONE_API InkStatus inkstone_library_open_project(
    const InkLibrary* lib,
    InkEngine* engine,
    InkUuid project_id);

INKSTONE_API InkStatus inkstone_library_save_project(
    InkLibrary* lib,
    InkEngine* engine,
    InkUuid project_id);

/** Saves the current document as a new library project and keeps the engine's undo history. */
INKSTONE_API InkStatus inkstone_library_save_new_project(
    InkLibrary* lib,
    InkEngine* engine,
    const char* utf8_title,
    InkUuid* out_project_id);

INKSTONE_API InkStatus inkstone_library_duplicate_project(
    InkLibrary* lib,
    InkUuid project_id,
    InkUuid* out_new_id);

INKSTONE_API InkStatus inkstone_library_rename_project(
    InkLibrary* lib,
    InkUuid project_id,
    const char* utf8_title);

INKSTONE_API InkStatus inkstone_library_delete_project(InkLibrary* lib, InkUuid project_id);

INKSTONE_API InkStatus inkstone_library_set_locked(
    InkLibrary* lib,
    InkUuid project_id,
    InkBool locked);

INKSTONE_API InkStatus inkstone_library_get_thumbnail_path(
    const InkLibrary* lib,
    InkUuid project_id,
    char** out_utf8_path);

/* Gallery Stacks */
INKSTONE_API InkStatus inkstone_library_create_stack(
    InkLibrary* lib,
    const char* utf8_title,
    const InkUuid* project_ids,
    size_t count,
    InkUuid* out_stack_id);

INKSTONE_API InkStatus inkstone_library_add_to_stack(
    InkLibrary* lib,
    InkUuid project_id,
    InkUuid stack_id);

INKSTONE_API InkStatus inkstone_library_remove_from_stack(InkLibrary* lib, InkUuid project_id);

INKSTONE_API InkStatus inkstone_library_rename_stack(
    InkLibrary* lib,
    InkUuid stack_id,
    const char* utf8_title);

INKSTONE_API InkStatus inkstone_library_ungroup_stack(InkLibrary* lib, InkUuid stack_id);

INKSTONE_API InkStatus inkstone_library_delete_stack(
    InkLibrary* lib,
    InkUuid stack_id,
    InkBool delete_projects);

/* Canvas Templates, Brush Presets & WorkspaceState Persistence */
INKSTONE_API InkStatus inkstone_templates_list_json(
    uint32_t screen_width_px,
    uint32_t screen_height_px,
    char** out_json);

/** Returns JSON array of all 11 factory presets plus user custom presets. */
INKSTONE_API InkStatus inkstone_presets_list_json(const InkLibrary* lib, char** out_json);

INKSTONE_API InkStatus inkstone_presets_add_custom(
    InkLibrary* lib,
    const char* utf8_title,
    const InkBrushSettings* settings,
    char** out_preset_id);

INKSTONE_API InkStatus inkstone_presets_rename_custom(
    InkLibrary* lib,
    const char* utf8_preset_id,
    const char* utf8_title);

INKSTONE_API InkStatus inkstone_presets_move_custom(
    InkLibrary* lib,
    const char* utf8_preset_id,
    const char* utf8_folder);

/* Parse a JSON array of UTF-8 paths off-thread. Release the report with inkstone_string_free.
   Commit any readable members together, then release the batch, including on failure. */
INKSTONE_API InkStatus inkstone_presets_read_files(const char* paths_json, InkBrushImport** out_batch, char** out_report);
INKSTONE_API InkStatus inkstone_presets_commit_import(InkLibrary* lib, InkBrushImport* batch);
INKSTONE_API void inkstone_presets_free_import(InkBrushImport* batch);

INKSTONE_API InkStatus inkstone_presets_delete_custom(
    InkLibrary* lib,
    const char* utf8_preset_id);

INKSTONE_API InkStatus inkstone_workspace_load_json(const InkLibrary* lib, char** out_json);
INKSTONE_API InkStatus inkstone_workspace_save_json(InkLibrary* lib, const char* utf8_json);

#ifdef __cplusplus
}
#endif

#endif /* INKSTONE_CORE_H */
