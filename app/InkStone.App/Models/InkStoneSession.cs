using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using InkStone.App.Diagnostics;
using InkStone.App.Native;

namespace InkStone.App.Models;

/// <summary>
/// Safe managed wrapper owning the native InkEngine* and InkLibrary* handles from inkstone_core.dll.
/// All calls serialize safely across UI and background tasks, translating native errors and notifications.
/// </summary>
public sealed unsafe partial class InkStoneSession : IDisposable
{
    private readonly object _sync = new();
    private nint _engine;
    private nint _library;
    private readonly Mutex _galleryMutex = new(false, @"Local\InkStone.Gallery." +
        Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(Path.GetFullPath(GalleryVault.DefaultDataRoot).ToUpperInvariant()))));
    private readonly string _indexPath = Path.Combine(GalleryVault.DefaultDataRoot, "Library", "library.json");
    private (DateTime Modified, long Length)? _libraryVersion;
    private bool _insideGalleryIndex;
    private bool _nativeAvailable;
    private bool _disposed;
    private int _sampledRenderFrames;

    public bool IsNativeLoaded => _engine != 0;
    public string? LoadError { get; private set; }
    public event Action<string>? NotificationReceived;

    public InkStoneSession(uint width = 3000, uint height = 4000, uint dpi = 300, InkColorSpace colorSpace = InkColorSpace.DisplayP3, bool withPaper = true)
    {
        _restoreSource = eng => InkStoneNative.inkstone_doc_new(eng, width, height, dpi, colorSpace, withPaper ? (byte)1 : (byte)0);
        try
        {
            uint abi = InkStoneNative.inkstone_abi_version();
            if (abi != InkStoneNative.ExpectedAbiVersion)
            {
                LoadError = $"inkstone_core.dll ABI 版本不匹配（期望 {InkStoneNative.ExpectedAbiVersion}，实际 {abi}）。";
                return;
            }

            _nativeAvailable = true;
            _engine = InkStoneNative.inkstone_engine_create(width, height, dpi, colorSpace, withPaper ? (byte)1 : (byte)0);
            if (_engine == 0)
            {
                LoadError = InkStoneNative.GetLastError() ?? "无法初始化 Direct3D 12 绘画引擎。";
            }

            WithGalleryIndex(() => true, false);
        }
        catch (Exception ex)
        {
            LoadError = $"无法加载 inkstone_core.dll：{ex.Message}";
        }
    }

    public void Dispose()
    {
        lock (_sync)
        {
            if (_disposed) return;
            _disposed = true;
            if (_engine != 0)
            {
                ReleaseEngine();
            }
            if (_library != 0)
            {
                InkStoneNative.inkstone_library_destroy(_library);
                _library = 0;
            }
            if (!_recovering) ForgetCheckpoint();
            _galleryMutex.Dispose();
        }
    }

    private void DrainNotificationsLocked()
    {
        if (_engine == 0) return;
        while (InkStoneNative.inkstone_engine_take_notification(_engine, out nint ptr) == InkStatus.Ok && ptr != 0)
        {
            string? msg = InkStoneNative.ConsumeOwnedString(ptr);
            if (!string.IsNullOrEmpty(msg))
            {
                NotificationReceived?.Invoke(msg);
            }
        }
    }

    public InkStatus AttachPanel(nint swapChainPanelUnknown, uint widthPx, uint heightPx, float dpiScaleX, float dpiScaleY)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            return InkStoneNative.inkstone_present_attach_panel(_engine, swapChainPanelUnknown, widthPx, heightPx, dpiScaleX, dpiScaleY);
        }
    }

    public void DetachPanel()
    {
        lock (_sync)
        {
            if (_engine == 0) return;
            InkStoneNative.inkstone_present_detach_panel(_engine);
        }
    }

    public InkStatus ResizePresenter(uint widthPx, uint heightPx, float dpiScaleX, float dpiScaleY)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            return InkStoneNative.inkstone_present_resize(_engine, Math.Max(1u, widthPx), Math.Max(1u, heightPx), dpiScaleX, dpiScaleY);
        }
    }

    public void SetViewport(in InkViewport viewport)
    {
        lock (_sync)
        {
            if (_engine == 0) return;
            InkStoneNative.inkstone_present_set_viewport(_engine, in viewport);
        }
    }

    /// <summary>Fast atomic dirty check, synchronized only with engine replacement.</summary>
    public bool IsPresentDirty()
    {
        lock (_engineLifetime) return _engine != 0 && InkStoneNative.inkstone_present_is_dirty(_engine) != 0;
    }

    public void MarkPresentDirty()
    {
        lock (_engineLifetime)
        {
            if (_engine != 0) InkStoneNative.inkstone_present_mark_dirty(_engine);
        }
    }

    public InkStatus RenderIfDirty(out bool presented)
    {
        bool trace = DebugLog.Enabled;
        // Persistent frame modes call this every composition tick; keep one line per
        // thirty frames plus every slow frame instead of flooding the log.
        bool sampled = trace && DebugLog.SampleRapidFrameTraces;
        long waitTicks = trace ? DebugLog.NowTicks() : 0;
        if (trace && !sampled) DebugLog.Trace("engine", ">> render_if_dirty");
        lock (_sync)
        {
            presented = false;
            if (_engine == 0) return InkStatus.ErrInvalidState;
            long callTicks = trace ? DebugLog.NowTicks() : 0;
            var status = InkStoneNative.inkstone_present_render_if_dirty(_engine, out byte result);
            presented = result != 0;
            if (trace)
            {
                if (sampled)
                {
                    double nativeMs = DebugLog.MillisecondsSince(callTicks);
                    if (nativeMs >= 5.0 || ++_sampledRenderFrames % 30 == 0)
                    {
                        DebugLog.Trace("engine", $"render_if_dirty（采样）等锁={DebugLog.MillisecondsBetween(waitTicks, callTicks):0.000}ms " +
                            $"native={nativeMs:0.000}ms presented={presented} status={status}");
                    }
                }
                else
                {
                    DebugLog.Trace("engine", $"<< render_if_dirty 等锁={DebugLog.MillisecondsBetween(waitTicks, callTicks):0.000}ms " +
                        $"native={DebugLog.MillisecondsSince(callTicks):0.000}ms presented={presented} status={status}");
                }
            }
            return status;
        }
    }

    public string? GetGpuInfoJson()
    {
        lock (_sync)
        {
            if (_engine == 0) return null;
            return InkStoneNative.inkstone_engine_get_gpu_info(_engine, out nint ptr) == InkStatus.Ok
                ? InkStoneNative.ConsumeOwnedString(ptr)
                : null;
        }
    }

    public void TrimMemory(bool underPressure)
    {
        lock (_sync)
        {
            if (_engine == 0) return;
            InkStoneNative.inkstone_engine_trim_memory(_engine, underPressure ? (byte)1 : (byte)0);
        }
    }

    // Document
    public InkStatus NewDocument(uint width, uint height, uint dpi, InkColorSpace colorSpace, bool withPaper)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            byte paper = withPaper ? (byte)1 : (byte)0;
            InkStatus st = InkStoneNative.inkstone_doc_new(_engine, width, height, dpi, colorSpace, paper);
            if (st == InkStatus.Ok) SetRecoverySource(eng => InkStoneNative.inkstone_doc_new(eng, width, height, dpi, colorSpace, paper));
            DrainNotificationsLocked();
            return st;
        }
    }

    public InkStatus OpenDocument(string path)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            InkStatus st = InkStoneNative.inkstone_doc_open(_engine, path);
            if (st == InkStatus.Ok) SetRecoverySource(eng => InkStoneNative.inkstone_doc_open(eng, path));
            DrainNotificationsLocked();
            return st;
        }
    }

    public InkStatus ImportFile(string path)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            InkStatus st = InkStoneNative.inkstone_doc_import_file(_engine, path);
            if (st == InkStatus.Ok) SetRecoverySource(eng => InkStoneNative.inkstone_doc_import_file(eng, path));
            DrainNotificationsLocked();
            return st;
        }
    }

    public string? PlaceImage(string path)
    {
        lock (_sync)
        {
            if (_engine == 0) return LoadError ?? "绘画引擎不可用";
            var status = InkStoneNative.inkstone_doc_place_image(_engine, path);
            return status == InkStatus.Ok ? null : InkStoneNative.GetLastError() ?? "图片无法读取";
        }
    }

    public InkStatus SaveDocument(string path)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            InkStatus st = InkStoneNative.inkstone_doc_save(_engine, path);
            if (st == InkStatus.Ok) SetRecoverySource(eng => InkStoneNative.inkstone_doc_open(eng, path));
            DrainNotificationsLocked();
            return st;
        }
    }

    public InkStatus ExportDocument(string path, InkExportFormat format, float jpegQuality = 0.92f)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            InkStatus st = InkStoneNative.inkstone_doc_export(_engine, path, format, jpegQuality);
            DrainNotificationsLocked();
            return st;
        }
    }

    public bool TryGetDocumentInfo(out InkDocumentInfo info)
    {
        lock (_sync)
        {
            if (_engine == 0)
            {
                info = default;
                return false;
            }
            return InkStoneNative.inkstone_doc_get_info(_engine, out info) == InkStatus.Ok;
        }
    }

    public void MarkDocumentSaved()
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_doc_mark_saved(_engine);
        }
    }

    // Tools, Brushes, Colors
    public void SetTool(InkTool tool)
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_tool_set(_engine, tool);
        }
    }

    public void SetBrushSettings(in InkBrushSettings settings)
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_brush_set_settings(_engine, in settings);
        }
    }

    public bool TryGetBrushSettings(out InkBrushSettings settings)
    {
        lock (_sync)
        {
            if (_engine == 0) { settings = default; return false; }
            return InkStoneNative.inkstone_brush_get_settings(_engine, out settings) == InkStatus.Ok;
        }
    }

    public void SetEraserSettings(in InkEraserSettings settings)
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_eraser_set_settings(_engine, in settings);
        }
    }

    public RenderedImageData? RenderBrushPreview(in InkBrushSettings settings, uint width, uint height, bool isDarkTheme)
    {
        lock (_sync)
        {
            if (_engine == 0) return null;
            var strokeColor = isDarkTheme ? new InkColor(1f, 1f, 1f, 1f) : new InkColor(0.08f, 0.09f, 0.11f, 1f);
            InkStatus st = InkStoneNative.inkstone_brush_render_preview(_engine, in settings, width, height, strokeColor, out InkImageBuffer buf);
            if (st != InkStatus.Ok || buf.Pixels == null)
            {
                return null;
            }
            try
            {
                byte tint = isDarkTheme ? (byte)242 : (byte)28;
                byte[] bgra = ImageBufferHelper.CopyRgbaToTintedBgra(in buf, tint, tint, tint);
                return new RenderedImageData(bgra, (int)buf.Width, (int)buf.Height);
            }
            finally
            {
                InkStoneNative.inkstone_image_buffer_free(buf);
            }
        }
    }

    public void SetForegroundColor(RgbColor color)
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_color_set_foreground(_engine, color.ToNative());
        }
    }

    public void SetBackgroundColor(RgbColor color)
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_color_set_background(_engine, color.ToNative());
        }
    }

    public void SwapColors()
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_color_swap(_engine);
        }
    }

    public void ResetColors()
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_color_reset(_engine);
        }
    }

    public RgbColor? SampleColor(float docX, float docY, bool sampleMaskIfEditing)
    {
        lock (_sync)
        {
            if (_engine == 0) return null;
            InkStatus st = InkStoneNative.inkstone_color_sample(_engine, docX, docY, sampleMaskIfEditing ? (byte)1 : (byte)0, out InkColor color, out byte found);
            return st == InkStatus.Ok && found != 0 ? RgbColor.FromNative(color) : null;
        }
    }

    // Strokes
    public InkStatus BeginStroke(InkTool tool, uint grainSeed = 0)
    {
        bool trace = DebugLog.Enabled;
        long waitTicks = trace ? DebugLog.NowTicks() : 0;
        if (trace) DebugLog.Trace("engine", $">> stroke_begin tool={tool}");
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            long callTicks = trace ? DebugLog.NowTicks() : 0;
            InkStatus st = InkStoneNative.inkstone_stroke_begin(_engine, tool, grainSeed);
            DrainNotificationsLocked();
            if (trace)
            {
                DebugLog.Trace("engine", $"<< stroke_begin tool={tool} 等锁={DebugLog.MillisecondsBetween(waitTicks, callTicks):0.000}ms " +
                    $"native={DebugLog.MillisecondsSince(callTicks):0.000}ms status={st}");
            }
            return st;
        }
    }

    public InkStatus PushStrokeSamples(ReadOnlySpan<InkPenSample> samples) => PushStrokeSamples(samples, out _);

    public InkStatus PushStrokeSamples(ReadOnlySpan<InkPenSample> samples, out float angle)
    {
        angle = 0;
        if (samples.IsEmpty) return InkStatus.Ok;
        bool trace = DebugLog.Enabled;
        long waitTicks = trace ? DebugLog.NowTicks() : 0;
        if (trace) DebugLog.Trace("engine", $">> push_samples n={samples.Length}");
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            fixed (InkPenSample* ptr = samples)
            {
                long callTicks = trace ? DebugLog.NowTicks() : 0;
                InkStatus status = InkStoneNative.inkstone_stroke_push_samples_with_angle(
                    _engine, ptr, (nuint)samples.Length, out angle);
                if (trace)
                {
                    DebugLog.Trace("engine", $"<< push_samples n={samples.Length} " +
                        $"等锁={DebugLog.MillisecondsBetween(waitTicks, callTicks):0.000}ms " +
                        $"native={DebugLog.MillisecondsSince(callTicks):0.000}ms status={status}");
                }
                return status;
            }
        }
    }

    public InkStatus AirbrushHold(in InkPenSample sample, double elapsedSeconds)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            return InkStoneNative.inkstone_stroke_airbrush_hold(_engine, in sample, elapsedSeconds);
        }
    }

    public void EndStroke()
    {
        bool trace = DebugLog.Enabled;
        long waitTicks = trace ? DebugLog.NowTicks() : 0;
        if (trace) DebugLog.Trace("engine", ">> stroke_end");
        lock (_sync)
        {
            if (_engine == 0) return;
            long callTicks = trace ? DebugLog.NowTicks() : 0;
            InkStoneNative.inkstone_stroke_end(_engine);
            DrainNotificationsLocked();
            if (trace)
            {
                DebugLog.Trace("engine", $"<< stroke_end 等锁={DebugLog.MillisecondsBetween(waitTicks, callTicks):0.000}ms " +
                    $"native+notify={DebugLog.MillisecondsSince(callTicks):0.000}ms");
                if (InkStoneNative.inkstone_engine_take_stroke_profile(_engine, out nint profilePtr) == InkStatus.Ok)
                {
                    string? profile = InkStoneNative.ConsumeOwnedString(profilePtr);
                    if (profile != null) DebugLog.Trace("engine", $"stroke_end 明细 {profile}");
                }
            }
        }
    }

    public void CancelStroke()
    {
        lock (_sync)
        {
            if (_engine == 0) return;
            InkStoneNative.inkstone_stroke_cancel(_engine);
        }
    }

    // Willow
    public InkStatus BeginWillow(float docX, float docY, float zoom, InkWillowMode mode, float opacity, bool pigment)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            InkStatus st = InkStoneNative.inkstone_willow_begin(_engine, docX, docY, zoom, mode, opacity, pigment ? (byte)1 : (byte)0);
            DrainNotificationsLocked();
            return st;
        }
    }

    public void AppendWillow(ReadOnlySpan<InkPoint> points)
    {
        if (points.IsEmpty) return;
        lock (_sync)
        {
            if (_engine == 0) return;
            fixed (InkPoint* ptr = points)
            {
                InkStoneNative.inkstone_willow_append(_engine, ptr, (nuint)points.Length);
            }
        }
    }

    public void FinishWillow()
    {
        lock (_sync)
        {
            if (_engine == 0) return;
            InkStoneNative.inkstone_willow_finish(_engine);
            DrainNotificationsLocked();
        }
    }

    public void CancelWillow()
    {
        lock (_sync)
        {
            if (_engine == 0) return;
            InkStoneNative.inkstone_willow_cancel(_engine);
        }
    }

    // Bucket & Gradient
    public InkStatus BucketFill(float docX, float docY, RgbColor color, in InkWandOptions options)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            InkStatus st = InkStoneNative.inkstone_bucket_fill(_engine, docX, docY, color.ToNative(), in options);
            DrainNotificationsLocked();
            return st;
        }
    }

    public InkStatus ApplyGradient(ReadOnlySpan<InkGradientStop> stops, bool reversed, InkGradientOp op, InkPoint start, InkPoint end, float opacity)
    {
        if (stops.Length < 2) return InkStatus.ErrInvalidArg;
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            fixed (InkGradientStop* ptr = stops)
            {
                InkStatus st = InkStoneNative.inkstone_gradient_apply(_engine, ptr, (nuint)stops.Length, reversed ? (byte)1 : (byte)0, op, start, end, opacity);
                DrainNotificationsLocked();
                return st;
            }
        }
    }

    // Selection & Pixel ops
    public InkStatus SelectionLasso(ReadOnlySpan<InkPoint> points, InkMaskOp op)
    {
        if (points.Length < 3) return InkStatus.ErrInvalidArg;
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            fixed (InkPoint* ptr = points)
            {
                InkStatus st = InkStoneNative.inkstone_selection_lasso(_engine, ptr, (nuint)points.Length, op);
                DrainNotificationsLocked();
                return st;
            }
        }
    }

    public InkStatus SelectionWand(float docX, float docY, in InkWandOptions options, InkMaskOp op)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            InkStatus st = InkStoneNative.inkstone_selection_wand(_engine, docX, docY, in options, op);
            DrainNotificationsLocked();
            return st;
        }
    }

    internal WandDragHandle? BeginWandDrag(InkPoint seed, in InkWandOptions options, InkMaskOp op)
    {
        lock (_sync)
        {
            if (_engine == 0) return null;
            return InkStoneNative.inkstone_wand_drag_begin(_engine, seed, options, op, out var handle) == InkStatus.Ok ? handle : null;
        }
    }

    internal InkStatus ShowWandResult(WandDragHandle drag, bool commit)
    {
        lock (_sync)
        {
            if (_engine == 0) return InkStatus.ErrInvalidState;
            return InkStoneNative.inkstone_wand_drag_show(_engine, drag, commit ? (byte)1 : (byte)0);
        }
    }

    internal void CancelWandPreview()
    {
        lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_wand_preview_cancel(_engine); }
    }

    public void SelectAll() { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_selection_select_all(_engine); } }
    public void ClearSelection() { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_selection_clear(_engine); } }
    public void InvertSelection() { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_selection_invert(_engine); } }

    public void SelectFromLayerAlpha(Guid layerId, InkMaskOp op)
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_selection_from_layer_alpha(_engine, InkUuid.FromGuid(layerId), op);
        }
    }

    public void SelectFromLayerMask(Guid layerId, InkMaskOp op)
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_selection_from_layer_mask(_engine, InkUuid.FromGuid(layerId), op);
        }
    }

    public void ClearPixels()
    {
        lock (_sync)
        {
            if (_engine == 0) return;
            InkStoneNative.inkstone_pixels_clear(_engine);
            DrainNotificationsLocked();
        }
    }

    public void FillPixels(RgbColor color)
    {
        lock (_sync)
        {
            if (_engine == 0) return;
            InkStoneNative.inkstone_pixels_fill(_engine, color.ToNative());
            DrainNotificationsLocked();
        }
    }

    // Transform
    public bool BeginTransform(out InkRect sourceBounds)
    {
        lock (_sync)
        {
            sourceBounds = default;
            if (_engine == 0) return false;
            InkStatus st = InkStoneNative.inkstone_transform_begin(_engine, out sourceBounds);
            DrainNotificationsLocked();
            return st == InkStatus.Ok;
        }
    }

    public void SetTransformMatrix(InkAffineTransform matrix)
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_transform_set_matrix(_engine, matrix);
        }
    }

    public void RelativeTransform(float scaleX = 1f, float scaleY = 1f, float angleRadians = 0f)
    {
        lock (_sync)
        {
            if (_engine == 0) return;
            InkStoneNative.inkstone_transform_relative(_engine, scaleX, scaleY, angleRadians);
            DrainNotificationsLocked();
        }
    }

    public bool TryGetTransformState(out InkPoint[] corners, out InkRect sourceBounds, out InkAffineTransform matrix)
    {
        corners = new InkPoint[4];
        sourceBounds = default;
        matrix = InkAffineTransform.Identity;
        lock (_sync)
        {
            if (_engine == 0) return false;
            fixed (InkPoint* ptr = corners)
            {
                InkStatus st = InkStoneNative.inkstone_transform_get_state(_engine, ptr, out sourceBounds, out matrix, out byte active);
                return st == InkStatus.Ok && active != 0;
            }
        }
    }

    public void ApplyTransform()
    {
        lock (_sync)
        {
            if (_engine == 0) return;
            InkStoneNative.inkstone_transform_apply(_engine);
            DrainNotificationsLocked();
        }
    }

    public void CancelTransform()
    {
        lock (_sync)
        {
            if (_engine != 0) InkStoneNative.inkstone_transform_cancel(_engine);
        }
    }

    // Layers & Masks
    public InkLayerDesc[] ListLayers()
    {
        lock (_sync)
        {
            if (_engine == 0) return [];
            if (InkStoneNative.inkstone_layers_list(_engine, null, 0, out nuint count) != InkStatus.Ok || count == 0)
            {
                return [];
            }
            var buffer = new InkLayerDesc[(int)count];
            fixed (InkLayerDesc* ptr = buffer)
            {
                if (InkStoneNative.inkstone_layers_list(_engine, ptr, count, out nuint actual) != InkStatus.Ok)
                {
                    return [];
                }
                if ((int)actual != buffer.Length)
                {
                    Array.Resize(ref buffer, (int)actual);
                }
            }
            return buffer;
        }
    }

    public void SetActiveLayer(Guid id, bool editMask) { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_layer_set_active(_engine, InkUuid.FromGuid(id), editMask ? (byte)1 : (byte)0); } }
    public Guid AddLayer(InkLayerKind kind)
    {
        lock (_sync)
        {
            if (_engine == 0) return Guid.Empty;
            InkStatus st = InkStoneNative.inkstone_layer_add(_engine, kind, out InkUuid id);
            DrainNotificationsLocked();
            return st == InkStatus.Ok ? id.ToGuid() : Guid.Empty;
        }
    }
    public Guid GroupActiveLayer()
    {
        lock (_sync)
        {
            if (_engine == 0) return Guid.Empty;
            InkStatus st = InkStoneNative.inkstone_layer_group_active(_engine, out InkUuid id);
            DrainNotificationsLocked();
            return st == InkStatus.Ok ? id.ToGuid() : Guid.Empty;
        }
    }
    public Guid DuplicateLayer()
    {
        lock (_sync)
        {
            if (_engine == 0) return Guid.Empty;
            InkStatus st = InkStoneNative.inkstone_layer_duplicate(_engine, out InkUuid id);
            DrainNotificationsLocked();
            return st == InkStatus.Ok ? id.ToGuid() : Guid.Empty;
        }
    }
    public void RemoveLayer(Guid id) { lock (_sync) { if (_engine != 0) { InkStoneNative.inkstone_layer_remove(_engine, InkUuid.FromGuid(id)); DrainNotificationsLocked(); } } }
    public void MoveLayer(Guid id, Guid newParentId, uint index) { lock (_sync) { if (_engine != 0) { InkStoneNative.inkstone_layer_move(_engine, InkUuid.FromGuid(id), InkUuid.FromGuid(newParentId), index); DrainNotificationsLocked(); } } }
    public void ShiftLayer(int delta) { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_layer_shift(_engine, delta); } }
    public void RenameLayer(Guid id, string name) { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_layer_rename(_engine, InkUuid.FromGuid(id), name); } }
    public void SetLayerVisible(Guid id, bool visible) { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_layer_set_visible(_engine, InkUuid.FromGuid(id), visible ? (byte)1 : (byte)0); } }
    public void BeginOpacityDrag(Guid id) { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_layer_begin_opacity_drag(_engine, InkUuid.FromGuid(id)); } }
    public void SetLayerOpacity(Guid id, float opacity, bool recordUndo) { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_layer_set_opacity(_engine, InkUuid.FromGuid(id), opacity, recordUndo ? (byte)1 : (byte)0); } }
    public void EndOpacityDrag(bool commit) { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_layer_end_opacity_drag(_engine, commit ? (byte)1 : (byte)0); } }
    public void SetLayerBlend(Guid id, InkBlendMode blend) { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_layer_set_blend(_engine, InkUuid.FromGuid(id), blend); } }
    public void PreviewLayerBlend(Guid id, int blendOrNeg1) { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_layer_preview_blend(_engine, InkUuid.FromGuid(id), blendOrNeg1); } }
    public void ToggleLayerClip(Guid id) { lock (_sync) { if (_engine != 0) { InkStoneNative.inkstone_layer_toggle_clip(_engine, InkUuid.FromGuid(id)); DrainNotificationsLocked(); } } }
    public void ToggleLayerAlphaLock(Guid id) { lock (_sync) { if (_engine != 0) { InkStoneNative.inkstone_layer_toggle_alpha_lock(_engine, InkUuid.FromGuid(id)); DrainNotificationsLocked(); } } }
    public void MergeDown() { lock (_sync) { if (_engine != 0) { InkStoneNative.inkstone_layer_merge_down(_engine); DrainNotificationsLocked(); } } }
    public void MergeGroup() { lock (_sync) { if (_engine != 0) { InkStoneNative.inkstone_layer_merge_group(_engine); DrainNotificationsLocked(); } } }
    public void MergeVisible() { lock (_sync) { if (_engine != 0) { InkStoneNative.inkstone_layer_merge_visible(_engine); DrainNotificationsLocked(); } } }
    public void CreateLayerMask(InkLayerMaskSource source) { lock (_sync) { if (_engine != 0) { InkStoneNative.inkstone_mask_create(_engine, source); DrainNotificationsLocked(); } } }
    public void ToggleLayerMaskEnabled(Guid id) { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_mask_toggle_enabled(_engine, InkUuid.FromGuid(id)); } }
    public void ToggleMaskSoloPreview() { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_mask_toggle_solo_preview(_engine); } }
    public void InvertLayerMask() { lock (_sync) { if (_engine != 0) InkStoneNative.inkstone_mask_invert(_engine); } }
    public void RemoveLayerMask(bool applyToLayer) { lock (_sync) { if (_engine != 0) { InkStoneNative.inkstone_mask_remove(_engine, applyToLayer ? (byte)1 : (byte)0); DrainNotificationsLocked(); } } }

    public RenderedImageData? RenderLayerThumbnail(Guid layerId, bool isMask, uint sizePx = 64)
    {
        lock (_sync)
        {
            if (_engine == 0) return null;
            InkStatus st = InkStoneNative.inkstone_layer_render_thumbnail(_engine, InkUuid.FromGuid(layerId), isMask ? (byte)1 : (byte)0, sizePx, out InkImageBuffer buf);
            if (st != InkStatus.Ok || buf.Pixels == null) return null;
            try
            {
                byte[] bgra = ImageBufferHelper.CopyRgbaToBgra(in buf);
                return new RenderedImageData(bgra, (int)buf.Width, (int)buf.Height);
            }
            finally
            {
                InkStoneNative.inkstone_image_buffer_free(buf);
            }
        }
    }

    // Undo / Redo
    public void Undo() { lock (_sync) { if (_engine != 0) { InkStoneNative.inkstone_undo(_engine); DrainNotificationsLocked(); } } }
    public void Redo() { lock (_sync) { if (_engine != 0) { InkStoneNative.inkstone_redo(_engine); DrainNotificationsLocked(); } } }

    public (string? UndoLabel, string? RedoLabel) GetHistoryLabels()
    {
        lock (_sync)
        {
            if (_engine == 0) return (null, null);
            if (InkStoneNative.inkstone_history_get_labels(_engine, out nint uPtr, out nint rPtr) != InkStatus.Ok)
            {
                return (null, null);
            }
            return (InkStoneNative.ConsumeOwnedString(uPtr), InkStoneNative.ConsumeOwnedString(rPtr));
        }
    }

    // Clipboard
    public bool TryCopySelectionPng(out byte[] pngBytes, out int originX, out int originY, out uint docW, out uint docH)
    {
        pngBytes = [];
        originX = originY = 0;
        docW = docH = 0;
        lock (_sync)
        {
            if (_engine == 0) return false;
            InkStatus st = InkStoneNative.inkstone_clipboard_copy_png(_engine, out InkByteBuffer buf, out originX, out originY, out docW, out docH);
            DrainNotificationsLocked();
            if (st != InkStatus.Ok || buf.Data == null || buf.Len == 0) return false;
            try
            {
                pngBytes = new byte[(int)buf.Len];
                Marshal.Copy((nint)buf.Data, pngBytes, 0, pngBytes.Length);
                return true;
            }
            finally
            {
                InkStoneNative.inkstone_bytes_free(buf.Data, buf.Len);
            }
        }
    }

    public InkStatus PasteEncodedImage(byte[] encoded, bool hasOrigin, int originX, int originY, uint srcDocW, uint srcDocH)
    {
        lock (_sync)
        {
            if (_engine == 0 || encoded.Length == 0) return InkStatus.ErrInvalidArg;
            fixed (byte* ptr = encoded)
            {
                InkStatus st = InkStoneNative.inkstone_clipboard_paste_encoded(
                    _engine, ptr, (nuint)encoded.Length, hasOrigin ? (byte)1 : (byte)0, originX, originY, srcDocW, srcDocH);
                DrainNotificationsLocked();
                return st;
            }
        }
    }

    public InkStatus PasteRgbaImage(byte[] rgba, uint width, uint height, bool hasOrigin, int originX, int originY, uint srcDocW, uint srcDocH)
    {
        lock (_sync)
        {
            if (_engine == 0 || rgba.Length == 0) return InkStatus.ErrInvalidArg;
            fixed (byte* ptr = rgba)
            {
                InkStatus st = InkStoneNative.inkstone_clipboard_paste_rgba(
                    _engine, ptr, width, height, hasOrigin ? (byte)1 : (byte)0, originX, originY, srcDocW, srcDocH);
                DrainNotificationsLocked();
                return st;
            }
        }
    }

    // Library / Presets / Templates / Workspace
    // A second editor can change the gallery while a password prompt is open. Reload its
    // atomic index replacement before committing an action under the per-library mutex.
    internal T WithGalleryIndex<T>(Func<T> action, T failure)
    {
        lock (_sync)
        {
            if (_disposed || !_nativeAvailable) return failure;
            if (_insideGalleryIndex) return action();
            try { _galleryMutex.WaitOne(); }
            catch (AbandonedMutexException) { }
            try
            {
                var index = new FileInfo(_indexPath);
                var version = (index.LastWriteTimeUtc, index.Exists ? index.Length : -1L);
                if (_library == 0 || _libraryVersion != version)
                {
                    nint current = InkStoneNative.inkstone_library_open(null);
                    if (current == 0) return failure;
                    if (_library != 0) InkStoneNative.inkstone_library_destroy(_library);
                    _library = current;
                    _libraryVersion = version;
                }
                _insideGalleryIndex = true;
                T result = action();
                index.Refresh();
                _libraryVersion = (index.LastWriteTimeUtc, index.Exists ? index.Length : -1L);
                return result;
            }
            catch (IOException) { return failure; }
            catch (UnauthorizedAccessException) { return failure; }
            finally
            {
                _insideGalleryIndex = false;
                _galleryMutex.ReleaseMutex();
            }
        }
    }

    public string? ListLibraryJson(string? search, bool lockedOnly, Guid stackId)
    {
        return WithGalleryIndex(() =>
        {
            if (_library == 0) return null;
            return InkStoneNative.inkstone_library_list_json(_library, search, lockedOnly ? (byte)1 : (byte)0, InkUuid.FromGuid(stackId), out nint ptr) == InkStatus.Ok
                ? InkStoneNative.ConsumeOwnedString(ptr)
                : null;
        }, (string?)null);
    }

    public void SetLibrarySort(InkLibrarySort sort)
    {
        WithGalleryIndex(() => InkStoneNative.inkstone_library_set_sort(_library, sort), InkStatus.ErrInvalidState);
    }

    public Guid CreateLibraryProject(CanvasSpec spec, Guid stackId = default)
    {
        return WithGalleryIndex(() =>
        {
            if (_library == 0 || _engine == 0) return Guid.Empty;
            InkStatus st = InkStoneNative.inkstone_library_create_project(
                _library, _engine, spec.Title, (uint)spec.Width, (uint)spec.Height, (uint)spec.Dpi,
                spec.ColorSpace, spec.Paper ? (byte)1 : (byte)0, InkUuid.FromGuid(stackId), out InkUuid id);
            DrainNotificationsLocked();
            if (st == InkStatus.Ok) SetLibraryRecoverySource(id.ToGuid());
            return st == InkStatus.Ok ? id.ToGuid() : Guid.Empty;
        }, Guid.Empty);
    }

    public Guid ImportLibraryProject(string filePath, Guid stackId = default)
    {
        return WithGalleryIndex(() =>
        {
            if (_library == 0 || _engine == 0) return Guid.Empty;
            InkStatus st = InkStoneNative.inkstone_library_import_project(
                _library, _engine, filePath, InkUuid.FromGuid(stackId), out InkUuid id);
            DrainNotificationsLocked();
            if (st == InkStatus.Ok) SetLibraryRecoverySource(id.ToGuid());
            return st == InkStatus.Ok ? id.ToGuid() : Guid.Empty;
        }, Guid.Empty);
    }

    public InkStatus OpenLibraryProject(Guid projectId)
    {
        return WithGalleryIndex(() =>
        {
            if (_library == 0 || _engine == 0) return InkStatus.ErrInvalidState;
            InkStatus st = InkStoneNative.inkstone_library_open_project(_library, _engine, InkUuid.FromGuid(projectId));
            if (st == InkStatus.Ok) SetLibraryRecoverySource(projectId);
            DrainNotificationsLocked();
            return st;
        }, InkStatus.ErrInvalidState);
    }

    public InkStatus SaveLibraryProject(Guid projectId)
    {
        return WithGalleryIndex(() =>
        {
            if (_library == 0 || _engine == 0) return InkStatus.ErrInvalidState;
            InkStatus st = InkStoneNative.inkstone_library_save_project(_library, _engine, InkUuid.FromGuid(projectId));
            if (st == InkStatus.Ok) SetLibraryRecoverySource(projectId);
            DrainNotificationsLocked();
            return st;
        }, InkStatus.ErrInvalidState);
    }

    public Guid SaveNewLibraryProject(string title)
    {
        return WithGalleryIndex(() =>
        {
            if (_library == 0 || _engine == 0) return Guid.Empty;
            InkStatus status = InkStoneNative.inkstone_library_save_new_project(
                _library, _engine, title, out InkUuid id);
            DrainNotificationsLocked();
            if (status == InkStatus.Ok) SetLibraryRecoverySource(id.ToGuid());
            return status == InkStatus.Ok ? id.ToGuid() : Guid.Empty;
        }, Guid.Empty);
    }

    public Guid DuplicateLibraryProject(Guid projectId)
    {
        return WithGalleryIndex(() =>
        {
            if (_library == 0) return Guid.Empty;
            return InkStoneNative.inkstone_library_duplicate_project(_library, InkUuid.FromGuid(projectId), out InkUuid newId) == InkStatus.Ok
                ? newId.ToGuid()
                : Guid.Empty;
        }, Guid.Empty);
    }

    public InkStatus RenameLibraryProject(Guid projectId, string title)
    {
        return WithGalleryIndex(() =>
        {
            if (_library == 0) return InkStatus.ErrInvalidState;
            return InkStoneNative.inkstone_library_rename_project(_library, InkUuid.FromGuid(projectId), title);
        }, InkStatus.ErrInvalidState);
    }

    public InkStatus DeleteLibraryProject(Guid projectId)
    {
        return WithGalleryIndex(() =>
        {
            if (_library == 0) return InkStatus.ErrInvalidState;
            return InkStoneNative.inkstone_library_delete_project(_library, InkUuid.FromGuid(projectId));
        }, InkStatus.ErrInvalidState);
    }

    public InkStatus SetLibraryProjectLocked(Guid projectId, bool locked) =>
        WithGalleryIndex(() => InkStoneNative.inkstone_library_set_locked(_library, InkUuid.FromGuid(projectId),
            locked ? (byte)1 : (byte)0), InkStatus.ErrInvalidState);

    public string? GetProjectThumbnailPath(Guid projectId)
    {
        lock (_sync)
        {
            if (_library == 0) return null;
            return InkStoneNative.inkstone_library_get_thumbnail_path(_library, InkUuid.FromGuid(projectId), out nint ptr) == InkStatus.Ok
                ? InkStoneNative.ConsumeOwnedString(ptr)
                : null;
        }
    }

    public string? ListTemplatesJson(uint screenW, uint screenH)
    {
        lock (_sync)
        {
            return InkStoneNative.inkstone_templates_list_json(screenW, screenH, out nint ptr) == InkStatus.Ok
                ? InkStoneNative.ConsumeOwnedString(ptr)
                : null;
        }
    }

    public string? ListPresetsJson()
    {
        lock (_sync)
        {
            if (_library == 0) return null;
            return InkStoneNative.inkstone_presets_list_json(_library, out nint ptr) == InkStatus.Ok
                ? InkStoneNative.ConsumeOwnedString(ptr)
                : null;
        }
    }

    public string? AddCustomPreset(string title, in InkBrushSettings settings)
    {
        var recipe = settings;
        return WithGalleryIndex(() =>
            InkStoneNative.inkstone_presets_add_custom(_library, title, in recipe, out nint ptr) == InkStatus.Ok
                ? InkStoneNative.ConsumeOwnedString(ptr) : null, (string?)null);
    }

    public InkStatus RenameCustomPreset(string presetId, string title) =>
        WithGalleryIndex(() => InkStoneNative.inkstone_presets_rename_custom(_library, presetId, title), InkStatus.ErrInvalidState);

    public InkStatus MoveCustomPreset(string presetId, string folder) =>
        WithGalleryIndex(() => InkStoneNative.inkstone_presets_move_custom(_library, presetId, folder), InkStatus.ErrInvalidState);

    public InkStatus DeleteCustomPreset(string presetId) =>
        WithGalleryIndex(() => InkStoneNative.inkstone_presets_delete_custom(_library, presetId), InkStatus.ErrInvalidState);

    public string? LoadWorkspaceJson()
    {
        lock (_sync)
        {
            if (_library == 0) return null;
            return InkStoneNative.inkstone_workspace_load_json(_library, out nint ptr) == InkStatus.Ok
                ? InkStoneNative.ConsumeOwnedString(ptr)
                : null;
        }
    }

    public void SaveWorkspaceJson(string json)
    {
        lock (_sync)
        {
            if (_library != 0) InkStoneNative.inkstone_workspace_save_json(_library, json);
        }
    }
}
