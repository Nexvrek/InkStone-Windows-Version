using System;
using System.Collections.Generic;
using System.Collections.ObjectModel;
using System.ComponentModel;
using System.Linq;
using System.Text.Json;
using System.Threading.Tasks;
using CommunityToolkit.Mvvm.ComponentModel;
using CommunityToolkit.Mvvm.Input;
using InkStone.App.Diagnostics;
using InkStone.App.Native;

namespace InkStone.App.Models;

/// <summary>
/// Central MVVM ViewModel shared across MainWindow, StudioView, CanvasControl, BottomBar,
/// FloatingPanelWindow, and all Inspector/Gallery panels.
/// </summary>
public sealed partial class StudioViewModel : ObservableObject, IDisposable
{
    private readonly Dictionary<string, BrushPresetModel> _presetById = new(StringComparer.Ordinal);
    private readonly Dictionary<InkBrushFamily, float> _familySizes = new()
    {
        [InkBrushFamily.Hard] = 36f,
        [InkBrushFamily.Air] = 128f,
        [InkBrushFamily.Nineteen] = 19f,
        [InkBrushFamily.Bristle] = 64f,
        [InkBrushFamily.Pencil] = 8f,
    };

    private float _smudgeSize = 94f;
    private (RgbColor Foreground, RgbColor Background)? _savedPaintingColors;
    private (RgbColor Foreground, RgbColor Background) _maskColors = (RgbColor.FromHex(0x000000), RgbColor.FromHex(0xFFFFFF));
    private readonly HashSet<Guid> _foldedLayerIds = [];
    private readonly HashSet<StudioPanelKind> _detachedPanels = [];

    public InkStoneSession Session { get; }

    public StudioViewModel()
    {
        Session = new InkStoneSession();
        var uiQueue = Microsoft.UI.Dispatching.DispatcherQueue.GetForCurrentThread();
        StartRecoveryTimer(uiQueue);
        Session.NotificationReceived += msg =>
        {
            if (uiQueue == null || uiQueue.HasThreadAccess) RaiseNotification(msg);
            else uiQueue.TryEnqueue(() => RaiseNotification(msg));
        };

        InitializeFactoryPalettes();
        InitializeGradientPresets();
        BrushPresets.CollectionChanged += (_, _) => BrushCatalogRevision++;
        InitializeFactoryBrushPresets();
        LoadCustomBrushPresets();
        LoadWorkspaceState();
        ApplyActiveBrushToEngine();
        RefreshTemplates(2560, 1440);
        SyncFromEngine();
        RefreshGallery();
        PropertyChanged += OnDiagnosticPropertyChanged;
    }

    // ── Diagnostics ──────────────────────────────────────────────────────────
    private static readonly HashSet<string> DiagnosticProperties = new(StringComparer.Ordinal)
    {
        nameof(ActiveTool), nameof(BrushFamily), nameof(SelectedPresetTitle), nameof(BrushSize),
        nameof(BrushOpacity), nameof(PigmentMixing), nameof(IsGalleryVisible), nameof(DocumentTitle),
        nameof(IsDocumentDirty), nameof(HasSelection), nameof(HasFloatingTransform), nameof(IsEditingMask),
    };

    private void OnDiagnosticPropertyChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (!DebugLog.Enabled || e.PropertyName is not { } name || !DiagnosticProperties.Contains(name)) return;
        object? value;
        try { value = GetType().GetProperty(name)?.GetValue(this); }
        catch (Exception ex) { value = $"<读取失败: {ex.GetType().Name}>"; }
        DebugLog.Trace("model", $"{name} = {value}");
    }

    public void Dispose()
    {
        _recoveryTimer?.Stop();
        SaveWorkspaceState();
        Session.Dispose();
    }

    // ── Events consumed by Views & CanvasControl ─────────────────────────────
    public event Action? CanvasRedrawRequested;
    public event Action? FitToWindowRequested;
    public event Action<double>? PixelZoomRequested;
    public event Action<double>? ZoomFactorRequested;
    public event Action? FlipHorizontalRequested;
    public event Action? FlipVerticalRequested;
    public event Action<double>? RotateStepRequested;
    public event Action? ResetOrientationRequested;
    public event Action? ViewportMetricsChanged;
    public event Action<StudioPanelKind>? PanelDetachRequested;
    public event Action<StudioPanelKind>? PanelDockRequested;
    public event Action? ShowBrushLibraryRequested;
    public event Action? ShowBrushParametersRequested;
    public event Action? ShowGradientPanelRequested;
    public event Action? ShowNewCanvasDialogRequested;
    public event Action? ShowCanvasPropertiesDialogRequested;
    public event Action? ShowExportDialogRequested;
    public event Action? ShowOpenFileDialogRequested;
    public event Action? ShowSaveAsDialogRequested;
    public event Action? ShowRefineSelectionDialogRequested;
    public event Action? ShowShortcutsDialogRequested;
    public event Action? FocusGallerySearchRequested;
    public event Action? FocusBrushSearchRequested;
    public event Action<string>? NotificationRaised;
    public event Action? StateSynced;
    public event Action? BrushPreviewInvalidated;
    public event Action? LayerThumbnailsInvalidated;

    // ── Shell & Navigation State ─────────────────────────────────────────────
    [ObservableProperty]
    public partial bool IsGalleryVisible { get; set; }

    [ObservableProperty]
    public partial bool IsInspectorVisible { get; set; } = true;

    [ObservableProperty]
    public partial double InspectorWidth { get; set; } = 304;

    [ObservableProperty]
    public partial int UpperInspectorTabIndex { get; set; } // Color, tool parameters (brush or gradient), stroke optimization

    [ObservableProperty]
    public partial int LowerInspectorTabIndex { get; set; } // 0 = Layers, 1 = Brush Library

    [ObservableProperty]
    public partial string DocumentTitle { get; set; } = "未命名作品";

    [ObservableProperty]
    public partial Guid? ActiveProjectId { get; set; }

    [ObservableProperty]
    public partial string? ActiveFilePath { get; set; }

    [ObservableProperty]
    public partial uint DocumentWidth { get; set; } = 3000;

    [ObservableProperty]
    public partial uint DocumentHeight { get; set; } = 4000;

    [ObservableProperty]
    public partial uint DocumentDpi { get; set; } = 300;

    [ObservableProperty]
    public partial InkColorSpace DocumentColorSpace { get; set; } = InkColorSpace.DisplayP3;

    [ObservableProperty]
    public partial bool IsDocumentDirty { get; set; }

    [ObservableProperty]
    public partial bool CanUndo { get; set; }

    [ObservableProperty]
    public partial bool CanRedo { get; set; }

    [ObservableProperty]
    public partial string UndoTooltip { get; set; } = "撤销 (Ctrl+Z)";

    [ObservableProperty]
    public partial string RedoTooltip { get; set; } = "重做 (Ctrl+Shift+Z)";

    [ObservableProperty]
    public partial bool HasSelection { get; set; }

    [ObservableProperty]
    public partial bool HasFloatingTransform { get; set; }

    [ObservableProperty]
    public partial bool IsEditingMask { get; set; }

    [ObservableProperty]
    public partial bool IsSoloMask { get; set; }

    [ObservableProperty]
    public partial string ActiveLayerStatusText { get; set; } = "图层 1";

    [ObservableProperty]
    public partial double PixelZoomPercent { get; set; } = 100.0;

    [ObservableProperty]
    public partial double ScreenRotationDegrees { get; set; }

    [ObservableProperty]
    public partial bool IsViewFlippedH { get; set; }

    [ObservableProperty]
    public partial bool IsViewFlippedV { get; set; }

    [ObservableProperty]
    public partial string? StatusMessage { get; set; }

    public string DocumentSubtitle => $"{DocumentWidth} × {DocumentHeight} px · {DocumentDpi} DPI · {DocumentColorSpace.Title()}";
    public string WindowTitleText => IsDocumentDirty ? $"{DocumentTitle} •" : DocumentTitle;
    private bool HasVisibleRotation => Math.Abs(ScreenRotationDegrees) >= 0.25;
    public bool HasOrientationTransform => HasVisibleRotation || IsViewFlippedH || IsViewFlippedV;
    public string RotationHudText => HasVisibleRotation
        ? Math.Abs(ScreenRotationDegrees) < 1.0 ? $"{ScreenRotationDegrees:F1}°" : $"{(int)Math.Round(ScreenRotationDegrees)}°"
        : "0°";
    public string OrientationHudText => (IsViewFlippedH, IsViewFlippedV) switch
    {
        (true, true) => $"{RotationHudText} · 水平及垂直镜像",
        (true, false) => $"{RotationHudText} · 水平镜像",
        (false, true) => $"{RotationHudText} · 垂直镜像",
        _ => RotationHudText,
    };

    // ── Active Tool & Tool Options ───────────────────────────────────────────
    [ObservableProperty]
    public partial InkTool ActiveTool { get; set; } = InkTool.Brush;

    [ObservableProperty]
    public partial InkTool ActiveFillTool { get; set; } = InkTool.Bucket;

    [ObservableProperty]
    public partial InkBrushFamily BrushFamily { get; set; } = InkBrushFamily.Nineteen;

    [ObservableProperty]
    public partial string SelectedPresetId { get; set; } = "nineteen";

    [ObservableProperty]
    public partial string SelectedPresetTitle { get; set; } = "19 号笔刷";

    [ObservableProperty]
    public partial float BrushSize { get; set; } = 19f;

    [ObservableProperty]
    public partial float BrushOpacity { get; set; } = 1f;

    [ObservableProperty]
    public partial bool PigmentMixing { get; set; } = true;

    [ObservableProperty]
    public partial float SmudgeStrength { get; set; } = 0.62f;

    [ObservableProperty]
    public partial float SmudgeDrag { get; set; } = 0.14f;

    [ObservableProperty]
    public partial bool SmudgeAxisLock { get; set; } = true;

    [ObservableProperty]
    public partial bool SmudgeDither { get; set; }

    [ObservableProperty]
    public partial InkBrushProfile BrushProfile { get; set; } = DefaultProfileFor(InkBrushFamily.Nineteen);

    [ObservableProperty]
    public partial float? LiveTipDirectionRadians { get; set; }

    // Eraser
    [ObservableProperty]
    public partial float EraserSize { get; set; } = 52f;

    [ObservableProperty]
    public partial float EraserOpacity { get; set; } = 1f;

    [ObservableProperty]
    public partial float EraserHardness { get; set; } = 1f;

    [ObservableProperty]
    public partial bool EraserPressureSize { get; set; } = true;

    [ObservableProperty]
    public partial bool EraserPressureOpacity { get; set; }

    // Willow
    [ObservableProperty]
    public partial InkWillowMode WillowMode { get; set; } = InkWillowMode.Fill;

    [ObservableProperty]
    public partial float WillowOpacity { get; set; } = 1f;

    // Bucket & Wand
    [ObservableProperty]
    public partial int BucketTolerance { get; set; } = 24;

    [ObservableProperty]
    public partial bool BucketContiguous { get; set; } = true;

    [ObservableProperty]
    public partial bool BucketSampleAllLayers { get; set; } = true;

    [ObservableProperty]
    public partial int BucketExpand { get; set; }

    [ObservableProperty]
    public partial int WandTolerance { get; set; } = 32;

    [ObservableProperty]
    public partial bool WandContiguous { get; set; } = true;

    [ObservableProperty]
    public partial bool WandSampleAllLayers { get; set; } = true;

    [ObservableProperty]
    public partial bool WandAntiAlias { get; set; } = true;

    [ObservableProperty]
    public partial float WandFeather { get; set; }

    [ObservableProperty]
    public partial int WandExpand { get; set; }

    // Color Studio
    [ObservableProperty]
    public partial RgbColor ForegroundColor { get; set; } = RgbColor.FromHex(0x364D56);

    [ObservableProperty]
    public partial RgbColor BackgroundColor { get; set; } = RgbColor.FromHex(0xFFFFFF);

    [ObservableProperty]
    public partial ColorPickerMode PickerMode { get; set; } = ColorPickerMode.Wheel;

    [ObservableProperty]
    public partial int SelectedPaletteIndex { get; set; }

    [ObservableProperty]
    public partial bool IsPaletteExpanded { get; set; } = true;

    // Gradient
    [ObservableProperty]
    public partial InkGradientOp GradientShape { get; set; } = InkGradientOp.Linear;

    [ObservableProperty]
    public partial float GradientOpacity { get; set; } = 1f;

    [ObservableProperty]
    public partial bool GradientReversed { get; set; }

    [ObservableProperty]
    public partial string SelectedGradientPresetId { get; set; } = "colors";

    [ObservableProperty]
    public partial int SelectedGradientStopIndex { get; set; }

    // Brush Library & Gallery Search
    [ObservableProperty]
    public partial string BrushSearchQuery { get; set; } = string.Empty;

    [ObservableProperty]
    public partial InkLibrarySort GallerySort { get; set; } = InkLibrarySort.ModifiedDesc;

    [ObservableProperty]
    public partial Guid ActiveLayerId { get; set; }

    // ── Collections (never replaced — always Clear + Add) ────────────────────
    public ObservableCollection<LayerItemViewModel> Layers { get; } = [];
    public ObservableCollection<BrushPresetModel> BrushPresets { get; } = [];
    public long BrushCatalogRevision { get; private set; }
    public ObservableCollection<RgbColor> RecentColors { get; } = [];
    public ObservableCollection<ColorPaletteModel> ColorPalettes { get; } = [];
    public ObservableCollection<GradientPresetModel> GradientPresets { get; } = [];
    public ObservableCollection<GradientStopModel> GradientStops { get; } = [];
    public ObservableCollection<GalleryProjectModel> GalleryProjects { get; } = [];
    public ObservableCollection<GalleryStackModel> GalleryStacks { get; } = [];
    public ObservableCollection<CanvasTemplateGroupModel> TemplateGroups { get; } = [];

    public HashSet<InkBrushPresetGroup> ExpandedBrushGroups { get; } =
    [
        InkBrushPresetGroup.Painting,
        InkBrushPresetGroup.Sketching,
        InkBrushPresetGroup.Texture,
        InkBrushPresetGroup.Custom,
    ];

    public LayerItemViewModel? ActiveLayer => Layers.FirstOrDefault(l => l.Id == ActiveLayerId);
    public BrushPresetModel? SelectedPreset => _presetById.GetValueOrDefault(SelectedPresetId);

    public bool IsPanelDetached(StudioPanelKind kind) => _detachedPanels.Contains(kind);

    public void SetPanelDetached(StudioPanelKind kind, bool detached)
    {
        if (detached) _detachedPanels.Add(kind);
        else _detachedPanels.Remove(kind);
        OnPropertyChanged(nameof(IsInspectorVisible));
        StateSynced?.Invoke();
    }

    // ── Sync & Notifications ─────────────────────────────────────────────────
    public void RaiseNotification(string text)
    {
        StatusMessage = text;
        NotificationRaised?.Invoke(text);
    }

    public void NotifyCanvasRedraw()
    {
        Session.MarkPresentDirty();
        CanvasRedrawRequested?.Invoke();
    }

    public void SyncFromEngine()
    {
        long syncTicks = DebugLog.NowTicks();
        if (DebugLog.Enabled) DebugLog.Trace("model", ">> SyncFromEngine");
        if (Session.TryGetDocumentInfo(out InkDocumentInfo info))
        {
            DocumentWidth = info.Width;
            DocumentHeight = info.Height;
            DocumentDpi = info.Dpi;
            DocumentColorSpace = info.ColorSpace;
            ActiveLayerId = info.ActiveLayerId.ToGuid();
            IsEditingMask = info.EditingMask != 0;
            IsSoloMask = info.SoloMask != 0;
            HasSelection = info.HasSelection != 0;
            HasFloatingTransform = info.HasFloatingTransform != 0;
            IsDocumentDirty = info.IsDirty != 0;
            CanUndo = info.CanUndo != 0;
            CanRedo = info.CanRedo != 0;

            if (IsEditingMask && _savedPaintingColors == null)
            {
                _savedPaintingColors = (ForegroundColor, BackgroundColor);
                ForegroundColor = _maskColors.Foreground;
                BackgroundColor = _maskColors.Background;
                Session.SetForegroundColor(ForegroundColor);
                Session.SetBackgroundColor(BackgroundColor);
            }
            else if (!IsEditingMask && _savedPaintingColors is { } saved)
            {
                _maskColors = (ForegroundColor, BackgroundColor);
                _savedPaintingColors = null;
                ForegroundColor = saved.Foreground;
                BackgroundColor = saved.Background;
                Session.SetForegroundColor(ForegroundColor);
                Session.SetBackgroundColor(BackgroundColor);
            }
        }

        var (undoLabel, redoLabel) = Session.GetHistoryLabels();
        UndoTooltip = string.IsNullOrEmpty(undoLabel) ? "撤销 (Ctrl+Z)" : $"撤销 {undoLabel} (Ctrl+Z)";
        RedoTooltip = string.IsNullOrEmpty(redoLabel) ? "重做 (Ctrl+Shift+Z)" : $"重做 {redoLabel} (Ctrl+Shift+Z)";

        RebuildLayerList();

        OnPropertyChanged(nameof(DocumentSubtitle));
        OnPropertyChanged(nameof(WindowTitleText));
        OnPropertyChanged(nameof(ActiveLayer));
        StateSynced?.Invoke();
        if (DebugLog.Enabled)
        {
            DebugLog.Trace("model", $"SyncFromEngine 耗时={DebugLog.MillisecondsSince(syncTicks):0.000}ms " +
                $"图层={Layers.Count} undo={CanUndo} redo={CanRedo} dirty={IsDocumentDirty}");
        }
    }

    private void RebuildLayerList()
    {
        InkLayerDesc[] raw = Session.ListLayers();
        // Native returns bottom-to-top root order, depth-first.
        // Build hierarchical display list (top-to-bottom within each parent, honoring folded groups).
        var byParent = new Dictionary<Guid, List<InkLayerDesc>>();
        foreach (InkLayerDesc desc in raw)
        {
            Guid pid = desc.ParentId.ToGuid();
            if (!byParent.TryGetValue(pid, out var list))
            {
                list = [];
                byParent[pid] = list;
            }
            list.Add(desc);
        }

        List<LayerItemViewModel> ordered = [];
        void Visit(Guid parentId)
        {
            if (!byParent.TryGetValue(parentId, out var children)) return;
            for (int i = children.Count - 1; i >= 0; i--)
            {
                InkLayerDesc d = children[i];
                Guid id = d.Id.ToGuid();
                bool folded = _foldedLayerIds.Contains(id);
                ordered.Add(new LayerItemViewModel
                {
                    Id = id,
                    ParentId = parentId,
                    ContentVersion = d.ContentVersion.ToGuid(),
                    Kind = d.Kind,
                    ChildCount = d.ChildCount,
                    Depth = d.Depth,
                    Name = d.GetName(),
                    Blend = d.Blend,
                    Opacity = d.Opacity,
                    IsVisible = d.Visible != 0,
                    IsAlphaLocked = d.AlphaLock != 0,
                    IsClipped = d.Clipped != 0,
                    HasMask = d.HasMask != 0,
                    IsMaskEnabled = d.MaskEnabled != 0,
                    MaskBackground = d.MaskBackground,
                    IsActive = id == ActiveLayerId,
                    IsEditingMask = id == ActiveLayerId && IsEditingMask,
                    IsFolded = folded,
                });
                if (d.Kind == InkLayerKind.Group && !folded)
                {
                    Visit(id);
                }
            }
        }
        Visit(Guid.Empty);

        Layers.Clear();
        foreach (var item in ordered)
        {
            Layers.Add(item);
        }

        var active = ActiveLayer;
        ActiveLayerStatusText = active == null
            ? string.Empty
            : (IsEditingMask ? $"{active.Name} · 蒙版" : active.Name);
        LayerThumbnailsInvalidated?.Invoke();
    }

    // ── Tool & Brush Commands ────────────────────────────────────────────────
    public InkBrushSettings BuildNativeBrushSettings() => new()
    {
        Brush = BrushFamily,
        Size = BrushSize,
        Opacity = BrushOpacity,
        SmudgeStrength = SmudgeStrength,
        SmudgeDrag = SmudgeDrag,
        Color = ForegroundColor.ToNative(),
        Profile = BrushProfile,
        Pigment = PigmentMixing ? (byte)1 : (byte)0,
        SmudgeAxisLock = SmudgeAxisLock ? (byte)1 : (byte)0,
        SmudgeDither = SmudgeDither ? (byte)1 : (byte)0,
    };

    public InkEraserSettings BuildNativeEraserSettings() => new()
    {
        Size = EraserSize,
        Opacity = EraserOpacity,
        Hardness = EraserHardness,
        PressureSizeEnabled = EraserPressureSize ? (byte)1 : (byte)0,
        PressureOpacityEnabled = EraserPressureOpacity ? (byte)1 : (byte)0,
    };

    public InkWandOptions BuildNativeBucketOptions() => new()
    {
        Tolerance = BucketTolerance,
        Feather = 0f,
        Expand = BucketExpand,
        Contiguous = BucketContiguous ? (byte)1 : (byte)0,
        SampleAllLayers = BucketSampleAllLayers ? (byte)1 : (byte)0,
        AntiAlias = 1,
    };

    public InkWandOptions BuildNativeWandOptions() => new()
    {
        Tolerance = WandTolerance,
        Feather = WandFeather,
        Expand = WandExpand,
        Contiguous = WandContiguous ? (byte)1 : (byte)0,
        SampleAllLayers = WandSampleAllLayers ? (byte)1 : (byte)0,
        AntiAlias = WandAntiAlias ? (byte)1 : (byte)0,
    };

    public void ApplyActiveBrushToEngine()
    {
        bool trace = DebugLog.Enabled;
        long ticks = trace ? DebugLog.NowTicks() : 0;
        Session.SetBrushSettings(BuildNativeBrushSettings());
        Session.SetEraserSettings(BuildNativeEraserSettings());
        if (trace) DebugLog.Trace("model", $"ApplyActiveBrushToEngine 耗时={DebugLog.MillisecondsSince(ticks):0.000}ms");
    }

    public void SelectTool(InkTool tool)
    {
        if (HasFloatingTransform && tool is not (InkTool.Transform or InkTool.Move))
        {
            Session.ApplyTransform();
        }
        if (ActiveTool == InkTool.Brush) _familySizes[BrushFamily] = BrushSize;
        else if (ActiveTool == InkTool.Smudge) _smudgeSize = BrushSize;

        LiveTipDirectionRadians = null;
        ActiveTool = tool;
        if (tool.IsFillTool()) ActiveFillTool = tool;

        if (tool == InkTool.Smudge)
        {
            BrushSize = _smudgeSize;
        }
        else if (tool == InkTool.Brush && _familySizes.TryGetValue(BrushFamily, out float saved))
        {
            BrushSize = saved;
        }

        Session.SetTool(tool);
        ApplyActiveBrushToEngine();

        if (tool == InkTool.Transform)
        {
            Session.BeginTransform(out _);
            SyncFromEngine();
        }
        else if (tool == InkTool.Gradient)
        {
            UpperInspectorTabIndex = 1;
        }
        NotifyCanvasRedraw();
        StateSynced?.Invoke();
    }

    public void SelectBrushPreset(string presetId)
    {
        if (!_presetById.TryGetValue(presetId, out var preset)) return;
        SelectedPresetId = preset.Id;
        SelectedPresetTitle = preset.Title;
        BrushFamily = preset.Family;
        BrushSize = preset.Size;
        BrushOpacity = preset.Opacity;
        PigmentMixing = preset.Pigment;
        BrushProfile = preset.Profile;
        _familySizes[BrushFamily] = BrushSize;
        if (ActiveTool != InkTool.Brush) SelectTool(InkTool.Brush);
        else ApplyActiveBrushToEngine();
        BrushPreviewInvalidated?.Invoke();
        StateSynced?.Invoke();
    }

    public void ResetCurrentBrushPreset()
    {
        if (SelectedPreset is { } preset)
        {
            SelectBrushPreset(preset.Id);
            RaiseNotification($"已重置笔刷「{preset.Title}」");
        }
    }

    internal void EditBrushProfile(Func<InkBrushProfile, InkBrushProfile> mutator)
    {
        if (ActiveTool != InkTool.Brush) SelectTool(InkTool.Brush);
        UpdateBrushProfile(mutator);
    }

    public void UpdateBrushProfile(Func<InkBrushProfile, InkBrushProfile> mutator)
    {
        BrushProfile = mutator(BrushProfile);
        ApplyActiveBrushToEngine();
        BrushPreviewInvalidated?.Invoke();
        StateSynced?.Invoke();
    }

    public void SetBrushSize(float size)
    {
        float clamped = Math.Clamp(size, 1f, 512f);
        if (ActiveTool == InkTool.Eraser)
        {
            EraserSize = clamped;
        }
        else
        {
            BrushSize = clamped;
            if (ActiveTool == InkTool.Brush) _familySizes[BrushFamily] = clamped;
            else if (ActiveTool == InkTool.Smudge) _smudgeSize = clamped;
        }
        ApplyActiveBrushToEngine();
        BrushPreviewInvalidated?.Invoke();
        StateSynced?.Invoke();
    }

    public void SetActiveToolOpacity(float opacity)
    {
        float clamped = Math.Clamp(opacity, 0.01f, 1f);
        switch (ActiveTool)
        {
            case InkTool.Willow:
                WillowOpacity = clamped;
                break;
            case InkTool.Eraser:
                EraserOpacity = clamped;
                ApplyActiveBrushToEngine();
                break;
            case InkTool.Gradient:
                GradientOpacity = clamped;
                break;
            default:
                BrushOpacity = clamped;
                ApplyActiveBrushToEngine();
                break;
        }
        BrushPreviewInvalidated?.Invoke();
        StateSynced?.Invoke();
    }

    public void AdjustBrushSizeBySteps(int steps)
    {
        if (ActiveTool == InkTool.Willow) return;
        float factor = MathF.Pow(2f, steps / 8f);
        float current = ActiveTool == InkTool.Eraser ? EraserSize : BrushSize;
        SetBrushSize(current * factor);
    }

    public void AdjustHardnessByDelta(float delta)
    {
        if (ActiveTool == InkTool.Eraser)
        {
            EraserHardness = Math.Clamp(EraserHardness + delta, 0f, 1f);
            ApplyActiveBrushToEngine();
            RaiseNotification($"橡皮擦硬度 {(int)MathF.Round(EraserHardness * 100f)}%");
            StateSynced?.Invoke();
        }
        else if (ActiveTool == InkTool.Brush)
        {
            UpdateBrushProfile(p => { p.Hardness = Math.Clamp(p.Hardness + delta, 0f, 1f); return p; });
            RaiseNotification($"笔刷硬度 {(int)MathF.Round(BrushProfile.Hardness * 100f)}%");
        }
    }

    public void ToggleWillowMode()
    {
        WillowMode = WillowMode == InkWillowMode.Fill ? InkWillowMode.Erase : InkWillowMode.Fill;
        if (ActiveTool != InkTool.Willow) SelectTool(InkTool.Willow);
        StateSynced?.Invoke();
    }

    public string? SaveCurrentBrushAsCustom(string title)
    {
        string clean = title.Trim();
        if (string.IsNullOrEmpty(clean)) return null;
        var nativeSettings = BuildNativeBrushSettings();
        string? newId = Session.AddCustomPreset(clean, in nativeSettings);
        if (newId == null)
        {
            RaiseNotification("无法保存笔刷");
            return null;
        }
        var model = new BrushPresetModel
        {
            Id = newId,
            Title = clean,
            Group = InkBrushPresetGroup.Custom,
            Family = BrushFamily,
            Size = BrushSize,
            Opacity = BrushOpacity,
            Pigment = PigmentMixing,
            Profile = BrushProfile,
            IsFactory = false,
        };
        _presetById[model.Id] = model;
        BrushPresets.Add(model);
        SelectedPresetId = model.Id;
        SelectedPresetTitle = model.Title;
        RaiseNotification($"已保存自定义笔刷「{clean}」");
        StateSynced?.Invoke();
        return newId;
    }

    public void RenameCustomBrush(string presetId, string newTitle)
    {
        string clean = newTitle.Trim();
        if (string.IsNullOrEmpty(clean)) return;
        if (_presetById.TryGetValue(presetId, out var preset) && !preset.IsFactory)
        {
            if (Session.RenameCustomPreset(presetId, clean) != InkStatus.Ok)
            {
                RaiseNotification("无法重命名笔刷");
                return;
            }
            preset.Title = clean;
            BrushCatalogRevision++;
            if (SelectedPresetId == presetId) SelectedPresetTitle = clean;
            StateSynced?.Invoke();
        }
    }

    public void MoveCustomBrush(BrushPresetModel preset, string folder)
    {
        if (preset.IsFactory) return;
        string path = string.Join('/', folder.Split('/', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries));
        if (Session.MoveCustomPreset(preset.Id, path) != InkStatus.Ok)
        {
            RaiseNotification(InkStoneNative.GetLastError() ?? "无法移动笔刷");
            return;
        }
        preset.Folder = path;
        BrushCatalogRevision++;
        StateSynced?.Invoke();
    }

    public void DeleteCustomBrush(string presetId)
    {
        if (_presetById.TryGetValue(presetId, out var preset) && !preset.IsFactory)
        {
            if (Session.DeleteCustomPreset(presetId) != InkStatus.Ok)
            {
                RaiseNotification("无法删除笔刷");
                return;
            }
            _presetById.Remove(presetId);
            BrushPresets.Remove(preset);
            if (SelectedPresetId == presetId) SelectBrushPreset("nineteen");
            StateSynced?.Invoke();
        }
    }

    public Task<RenderedImageData?> RenderBrushPreviewAsync(BrushPresetModel? preset, int width, int height, bool isDarkTheme)
    {
        InkBrushSettings settings = preset != null
            ? preset.ToNativeSettings(ForegroundColor)
            : BuildNativeBrushSettings();
        return Task.Run(() => Session.RenderBrushPreview(in settings, (uint)Math.Max(16, width), (uint)Math.Max(12, height), isDarkTheme));
    }

    public Task<RenderedImageData?> RenderLayerThumbnailAsync(Guid layerId, bool isMask, int sizePx = 64)
    {
        return Task.Run(() => Session.RenderLayerThumbnail(layerId, isMask, (uint)Math.Max(16, sizePx)));
    }

    // ── Color Actions ────────────────────────────────────────────────────────
    public void PreviewForegroundColor(RgbColor color)
    {
        ForegroundColor = IsEditingMask ? color.Grayscale : color;
        // The native foreground setter also updates the active brush color.
        Session.SetForegroundColor(ForegroundColor);
    }

    public void SetForegroundColor(RgbColor color, bool remember = true)
    {
        PreviewForegroundColor(color);
        CommitForegroundColor(remember);
    }

    public void CommitForegroundColor(bool remember = true)
    {
        if (remember) RememberCurrentColor();
        RefreshDynamicGradientStopsIfPreset();
        StateSynced?.Invoke();
    }

    public void SetBackgroundColor(RgbColor color)
    {
        BackgroundColor = IsEditingMask ? color.Grayscale : color;
        Session.SetBackgroundColor(BackgroundColor);
        RefreshDynamicGradientStopsIfPreset();
        StateSynced?.Invoke();
    }

    public void RememberCurrentColor()
    {
        var current = ForegroundColor;
        for (int i = RecentColors.Count - 1; i >= 0; i--)
        {
            if (RecentColors[i].Hex == current.Hex) RecentColors.RemoveAt(i);
        }
        RecentColors.Insert(0, current);
        while (RecentColors.Count > 10) RecentColors.RemoveAt(RecentColors.Count - 1);
    }

    [RelayCommand]
    public void SwapColors()
    {
        var oldFg = ForegroundColor;
        ForegroundColor = BackgroundColor;
        BackgroundColor = oldFg;
        Session.SwapColors();
        ApplyActiveBrushToEngine();
        RefreshDynamicGradientStopsIfPreset();
        StateSynced?.Invoke();
    }

    [RelayCommand]
    public void ResetColors()
    {
        ForegroundColor = RgbColor.FromHex(0x000000);
        BackgroundColor = RgbColor.FromHex(0xFFFFFF);
        Session.ResetColors();
        ApplyActiveBrushToEngine();
        RefreshDynamicGradientStopsIfPreset();
        StateSynced?.Invoke();
    }

    public void AddCustomSwatch(RgbColor color)
    {
        var custom = ColorPalettes.FirstOrDefault(p => p.IsCustom);
        if (custom == null) return;
        if (!custom.Swatches.Any(s => s.Color.Hex == color.Hex))
        {
            custom.Swatches.Add(new ColorSwatchModel(color.Hex, color));
            StateSynced?.Invoke();
        }
    }

    // ── Gradient Actions ─────────────────────────────────────────────────────
    public void SelectGradientPreset(string presetId)
    {
        var preset = GradientPresets.FirstOrDefault(p => p.Id == presetId);
        if (preset == null) return;
        ApplyGradientPreset(preset);
        StateSynced?.Invoke();
    }

    private void ApplyGradientPreset(GradientPresetModel preset)
    {
        SelectedGradientPresetId = preset.Id;
        GradientStops.Clear();
        foreach (var stop in preset.BuildStops(ForegroundColor, BackgroundColor))
        {
            GradientStops.Add(stop);
        }
        SelectedGradientStopIndex = 0;
    }

    private void RefreshDynamicGradientStopsIfPreset()
    {
        var preset = GradientPresets.FirstOrDefault(p => p.Id == SelectedGradientPresetId);
        if (preset != null && (preset.UsesForegroundBackground || preset.ForegroundToTransparent))
        {
            ApplyGradientPreset(preset);
        }
    }

    public void UpdateGradientStop(int index, float? position = null, RgbColor? color = null, float? opacity = null)
    {
        if (index < 0 || index >= GradientStops.Count) return;
        SelectedGradientPresetId = string.Empty;
        var stop = GradientStops[index];
        if (position.HasValue && index > 0 && index < GradientStops.Count - 1)
        {
            float lo = GradientStops[index - 1].Position + 0.01f;
            float hi = GradientStops[index + 1].Position - 0.01f;
            stop.Position = Math.Clamp(position.Value, lo, hi);
        }
        if (color.HasValue) stop.Color = color.Value;
        if (opacity.HasValue) stop.Opacity = Math.Clamp(opacity.Value, 0f, 1f);
        StateSynced?.Invoke();
    }

    public void AddGradientStop()
    {
        if (GradientStops.Count >= 8 || GradientStops.Count < 2) return;
        SelectedGradientPresetId = string.Empty;
        int bestLeft = 0;
        float bestGap = -1f;
        for (int i = 0; i < GradientStops.Count - 1; i++)
        {
            float gap = GradientStops[i + 1].Position - GradientStops[i].Position;
            if (gap > bestGap)
            {
                bestGap = gap;
                bestLeft = i;
            }
        }
        float mid = (GradientStops[bestLeft].Position + GradientStops[bestLeft + 1].Position) * 0.5f;
        var c = SampleGradientColor(mid);
        SelectedGradientStopIndex = bestLeft + 1;
        GradientStops.Insert(SelectedGradientStopIndex, new GradientStopModel { Position = mid, Color = c, Opacity = c.A });
        StateSynced?.Invoke();
    }

    public void RemoveGradientStop(int index)
    {
        if (index <= 0 || index >= GradientStops.Count - 1) return;
        SelectedGradientPresetId = string.Empty;
        GradientStops.RemoveAt(index);
        SelectedGradientStopIndex = Math.Clamp(index - 1, 0, GradientStops.Count - 1);
        StateSynced?.Invoke();
    }

    public RgbColor SampleGradientColor(float position)
    {
        if (GradientStops.Count == 0) return ForegroundColor;
        float t = GradientReversed ? 1f - position : position;
        if (t <= GradientStops[0].Position) return GradientStops[0].Color with { A = GradientStops[0].Opacity };
        var last = GradientStops[^1];
        if (t >= last.Position) return last.Color with { A = last.Opacity };
        for (int i = 1; i < GradientStops.Count; i++)
        {
            if (GradientStops[i].Position >= t)
            {
                var lo = GradientStops[i - 1];
                var hi = GradientStops[i];
                float f = Math.Clamp((t - lo.Position) / MathF.Max(1e-5f, hi.Position - lo.Position), 0f, 1f);
                float a = lo.Opacity * (1f - f) + hi.Opacity * f;
                float r = lo.Color.R * (1f - f) + hi.Color.R * f;
                float g = lo.Color.G * (1f - f) + hi.Color.G * f;
                float b = lo.Color.B * (1f - f) + hi.Color.B * f;
                return new RgbColor(r, g, b, a);
            }
        }
        return last.Color with { A = last.Opacity };
    }

    public InkGradientStop[] GetNativeGradientStops() => GradientStops.Select(s => s.ToNative()).ToArray();

    [RelayCommand]
    public void ApplyGradientMap()
    {
        var nativeStops = GetNativeGradientStops();
        var st = Session.ApplyGradient(nativeStops, GradientReversed, InkGradientOp.Map, default, default, GradientOpacity);
        if (st == InkStatus.Ok)
        {
            SyncFromEngine();
            NotifyCanvasRedraw();
        }
    }

    // ── Layer & Mask Commands ────────────────────────────────────────────────
    public void SetActiveLayer(Guid id, bool editMask = false)
    {
        Session.SetActiveLayer(id, editMask);
        SyncFromEngine();
        NotifyCanvasRedraw();
    }

    public void ToggleFoldGroup(Guid id)
    {
        if (!_foldedLayerIds.Add(id)) _foldedLayerIds.Remove(id);
        RebuildLayerList();
    }

    [RelayCommand] public void AddPaintLayer() { Session.AddLayer(InkLayerKind.Paint); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void AddGroupLayer() { Session.AddLayer(InkLayerKind.Group); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void GroupActiveLayer() { Session.GroupActiveLayer(); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void DuplicateActiveLayer() { Session.DuplicateLayer(); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void RemoveActiveLayer() { if (ActiveLayerId != Guid.Empty) { Session.RemoveLayer(ActiveLayerId); SyncFromEngine(); NotifyCanvasRedraw(); } }
    [RelayCommand] public void ToggleActiveClip() { if (ActiveLayerId != Guid.Empty) { Session.ToggleLayerClip(ActiveLayerId); SyncFromEngine(); NotifyCanvasRedraw(); } }
    [RelayCommand] public void ToggleActiveAlphaLock() { if (ActiveLayerId != Guid.Empty) { Session.ToggleLayerAlphaLock(ActiveLayerId); SyncFromEngine(); NotifyCanvasRedraw(); } }
    [RelayCommand] public void MergeDown() { Session.MergeDown(); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void MergeGroup() { Session.MergeGroup(); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void MergeVisible() { Session.MergeVisible(); SyncFromEngine(); NotifyCanvasRedraw(); }

    public void ShiftActiveLayer(int delta) { Session.ShiftLayer(delta); SyncFromEngine(); NotifyCanvasRedraw(); }
    public void MoveLayer(Guid id, Guid newParentId, uint index) { Session.MoveLayer(id, newParentId, index); SyncFromEngine(); NotifyCanvasRedraw(); }
    public void RenameLayer(Guid id, string newName) { if (!string.IsNullOrWhiteSpace(newName)) { Session.RenameLayer(id, newName.Trim()); SyncFromEngine(); } }
    public void SetLayerVisible(Guid id, bool visible) { Session.SetLayerVisible(id, visible); SyncFromEngine(); NotifyCanvasRedraw(); }
    public void BeginLayerOpacityDrag(Guid id) => Session.BeginOpacityDrag(id);
    public void SetLayerOpacity(Guid id, float opacity, bool recordUndo) { Session.SetLayerOpacity(id, opacity, recordUndo); NotifyCanvasRedraw(); if (recordUndo) SyncFromEngine(); }
    public void EndLayerOpacityDrag(bool commit) { Session.EndOpacityDrag(commit); SyncFromEngine(); NotifyCanvasRedraw(); }
    public void SetLayerBlend(Guid id, InkBlendMode blend) { Session.SetLayerBlend(id, blend); SyncFromEngine(); NotifyCanvasRedraw(); }
    public void PreviewLayerBlend(Guid id, int blendOrNeg1) { Session.PreviewLayerBlend(id, blendOrNeg1); NotifyCanvasRedraw(); }

    public void CreateLayerMask(InkLayerMaskSource source) { Session.CreateLayerMask(source); SyncFromEngine(); NotifyCanvasRedraw(); }
    public void ToggleLayerMaskEnabled(Guid id) { Session.ToggleLayerMaskEnabled(id); SyncFromEngine(); NotifyCanvasRedraw(); }
    public void ToggleMaskSoloPreview() { Session.ToggleMaskSoloPreview(); SyncFromEngine(); NotifyCanvasRedraw(); }
    public void InvertLayerMask() { Session.InvertLayerMask(); SyncFromEngine(); NotifyCanvasRedraw(); }
    public void RemoveLayerMask(bool applyToLayer) { Session.RemoveLayerMask(applyToLayer); SyncFromEngine(); NotifyCanvasRedraw(); }
    public void SelectLayerAlpha(Guid id, InkMaskOp op = InkMaskOp.Replace) { Session.SelectFromLayerAlpha(id, op); SyncFromEngine(); NotifyCanvasRedraw(); }
    public void SelectLayerMask(Guid id, InkMaskOp op = InkMaskOp.Replace) { Session.SelectFromLayerMask(id, op); SyncFromEngine(); NotifyCanvasRedraw(); }

    // ── Edit, Selection & Transform Commands ─────────────────────────────────
    [RelayCommand] public void Undo()
    {
        long ticks = DebugLog.NowTicks();
        Session.Undo();
        SyncFromEngine();
        NotifyCanvasRedraw();
        if (DebugLog.Enabled) DebugLog.Trace("model", $"Undo 总耗时={DebugLog.MillisecondsSince(ticks):0.000}ms");
    }

    [RelayCommand] public void Redo()
    {
        long ticks = DebugLog.NowTicks();
        Session.Redo();
        SyncFromEngine();
        NotifyCanvasRedraw();
        if (DebugLog.Enabled) DebugLog.Trace("model", $"Redo 总耗时={DebugLog.MillisecondsSince(ticks):0.000}ms");
    }
    [RelayCommand] public void SelectAll() { Session.SelectAll(); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void ClearSelection() { Session.ClearSelection(); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void InvertSelection() { Session.InvertSelection(); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void ClearPixels() { Session.ClearPixels(); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void FillForeground() { Session.FillPixels(ForegroundColor); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void FillBackground() { Session.FillPixels(BackgroundColor); SyncFromEngine(); NotifyCanvasRedraw(); }

    [RelayCommand] public void TransformFlipHorizontal() { EnsureTransformActive(); Session.RelativeTransform(scaleX: -1f); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void TransformFlipVertical() { EnsureTransformActive(); Session.RelativeTransform(scaleY: -1f); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void TransformRotate90CW() { EnsureTransformActive(); Session.RelativeTransform(angleRadians: MathF.PI / 2f); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void ApplyTransform() { Session.ApplyTransform(); SyncFromEngine(); NotifyCanvasRedraw(); }
    [RelayCommand] public void CancelTransform() { Session.CancelTransform(); SyncFromEngine(); NotifyCanvasRedraw(); }

    private void EnsureTransformActive()
    {
        if (!HasFloatingTransform)
        {
            SelectTool(InkTool.Transform);
        }
    }

    public bool CopyToClipboard()
    {
        if (HasFloatingTransform) Session.ApplyTransform();
        if (!Session.TryCopySelectionPng(out byte[] png, out int ox, out int oy, out uint dw, out uint dh))
        {
            return false;
        }
        bool ok = ClipboardHelper.WritePngToClipboard(png, ox, oy, dw, dh);
        if (ok) RaiseNotification("已复制到剪贴板");
        return ok;
    }

    public void CutToClipboard()
    {
        if (CopyToClipboard())
        {
            ClearPixels();
        }
    }

    public void PlaceImage(string path)
    {
        if (IsGalleryVisible || GalleryOperationPending) return;
        if (Session.PlaceImage(path) is { } error)
        {
            RaiseNotification($"无法添加图片：{error}");
            return;
        }
        SyncFromEngine();
        NotifyCanvasRedraw();
    }

    public async Task PasteFromClipboardAsync()
    {
        var payload = await ClipboardHelper.ReadImageFromClipboardAsync();
        if (payload == null)
        {
            RaiseNotification("剪贴板里没有可粘贴的图像");
            return;
        }

        InkStatus st = payload.EncodedBytes is { Length: > 0 }
            ? Session.PasteEncodedImage(payload.EncodedBytes, payload.HasOrigin, payload.OriginX, payload.OriginY, payload.SrcDocWidth, payload.SrcDocHeight)
            : Session.PasteRgbaImage(payload.RgbaPixels ?? [], payload.Width, payload.Height, payload.HasOrigin, payload.OriginX, payload.OriginY, payload.SrcDocWidth, payload.SrcDocHeight);

        if (st == InkStatus.Ok)
        {
            SyncFromEngine();
            NotifyCanvasRedraw();
        }
    }

    // ── View & Panel Navigation Requests ─────────────────────────────────────
    [RelayCommand] public void FitToWindow() => FitToWindowRequested?.Invoke();
    [RelayCommand] public void ActualPixels() => PixelZoomRequested?.Invoke(1.0);
    public void SetPixelZoom(double zoom) => PixelZoomRequested?.Invoke(zoom);
    [RelayCommand] public void ZoomIn() => ZoomFactorRequested?.Invoke(1.25);
    [RelayCommand] public void ZoomOut() => ZoomFactorRequested?.Invoke(0.8);
    [RelayCommand] public void FlipViewHorizontal() => FlipHorizontalRequested?.Invoke();
    [RelayCommand] public void FlipViewVertical() => FlipVerticalRequested?.Invoke();
    [RelayCommand] public void RotateViewLeft15() => RotateStepRequested?.Invoke(-Math.PI / 12.0);
    [RelayCommand] public void RotateViewRight15() => RotateStepRequested?.Invoke(Math.PI / 12.0);
    [RelayCommand] public void ResetViewOrientation() => ResetOrientationRequested?.Invoke();
    [RelayCommand] public void ToggleInspector() { IsInspectorVisible = !IsInspectorVisible; StateSynced?.Invoke(); }
    public void RequestDetachPanel(StudioPanelKind kind) => PanelDetachRequested?.Invoke(kind);
    public void RequestDockPanel(StudioPanelKind kind) => PanelDockRequested?.Invoke(kind);
    public void RequestShowBrushLibrary() => ShowBrushLibraryRequested?.Invoke();
    public void RequestShowBrushParameters() => ShowBrushParametersRequested?.Invoke();
    public void RequestShowGradientPanel() => ShowGradientPanelRequested?.Invoke();
    public void RequestNewCanvasDialog() => ShowNewCanvasDialogRequested?.Invoke();
    public void RequestCanvasPropertiesDialog() => ShowCanvasPropertiesDialogRequested?.Invoke();
    public void RequestExportDialog() => ShowExportDialogRequested?.Invoke();
    public void RequestOpenFileDialog() => ShowOpenFileDialogRequested?.Invoke();
    public void RequestSaveAsDialog() => ShowSaveAsDialogRequested?.Invoke();
    public void RequestRefineSelectionDialog() => ShowRefineSelectionDialogRequested?.Invoke();
    public void RequestShortcutsDialog() => ShowShortcutsDialogRequested?.Invoke();
    public void RequestFocusSearch() { if (IsGalleryVisible) FocusGallerySearchRequested?.Invoke(); else FocusBrushSearchRequested?.Invoke(); }

    public void UpdateViewportMetrics(double pixelZoom, double screenRotationRadians, bool flippedH, bool flippedV)
    {
        double zoomPercent = pixelZoom * 100.0;
        double rotationDegrees = screenRotationRadians * 180.0 / Math.PI;
        bool rotationChanged = rotationDegrees != ScreenRotationDegrees;
        bool orientationChanged = rotationChanged || flippedH != IsViewFlippedH || flippedV != IsViewFlippedV;
        if (!orientationChanged && zoomPercent == PixelZoomPercent) return;

        PixelZoomPercent = zoomPercent;
        ScreenRotationDegrees = rotationDegrees;
        IsViewFlippedH = flippedH;
        IsViewFlippedV = flippedV;
        if (orientationChanged)
        {
            OnPropertyChanged(nameof(HasOrientationTransform));
            OnPropertyChanged(nameof(OrientationHudText));
        }
        if (rotationChanged) OnPropertyChanged(nameof(RotationHudText));
        ViewportMetricsChanged?.Invoke();
    }

    // ── Document & Gallery Operations ────────────────────────────────────────
    [RelayCommand]
    public async Task ToggleGalleryAsync()
    {
        if (GalleryOperationPending) return;
        if (!IsGalleryVisible)
        {
            if (!SaveDocumentSilent()) return;
            RefreshGallery();
            IsGalleryVisible = true;
        }
        else if (ActiveProjectId is not Guid id || await WithProjectAsync(id, "返回这幅上锁的作品", _ => true))
        {
            IsGalleryVisible = false;
            NotifyCanvasRedraw();
        }
    }

    [RelayCommand]
    public void SaveDocument()
    {
        bool untitled = ActiveProjectId == null && string.IsNullOrEmpty(ActiveFilePath);
        if (SaveCurrentDocument())
            RaiseNotification(untitled ? "画稿已保存到作品库" : "画稿已保存");
        else if (untitled)
            RequestSaveAsDialog();
    }

    public bool SaveDocumentSilent()
    {
        // Keep navigation/close from rebinding the pending recovery to another document.
        if (Session.IsRecovering) return false;
        // Read the engine state here; a queued UI update may still describe the previous stroke.
        bool dirty = Session.TryGetDocumentInfo(out var info)
            ? info.IsDirty != 0 || info.HasFloatingTransform != 0
            : IsDocumentDirty || HasFloatingTransform;
        return !dirty || SaveCurrentDocument();
    }

    private bool SaveCurrentDocument()
    {
        bool saved;
        if (ActiveProjectId is { } projectId)
        {
            saved = Session.SaveLibraryProject(projectId) == InkStatus.Ok;
        }
        else if (!string.IsNullOrEmpty(ActiveFilePath))
        {
            saved = Session.SaveDocument(ActiveFilePath) == InkStatus.Ok;
        }
        else
        {
            string title = string.IsNullOrWhiteSpace(DocumentTitle) ? "未命名作品" : DocumentTitle.Trim();
            Guid id = Session.SaveNewLibraryProject(title);
            saved = id != Guid.Empty;
            if (saved) ActiveProjectId = id;
        }
        if (!saved)
        {
            RaiseNotification("画稿未能保存。请重试或选择「另存为」。");
            return false;
        }
        SyncFromEngine();
        if (ActiveProjectId != null) RefreshGallery();
        return true;
    }

    public void CreateNewDocument(CanvasSpec spec)
    {
        if (GalleryOperationPending) return;
        if (!SaveDocumentSilent()) return;
        Guid pid = Session.CreateLibraryProject(spec);
        if (pid != Guid.Empty)
        {
            ActiveProjectId = pid;
            ActiveFilePath = null;
            DocumentTitle = string.IsNullOrWhiteSpace(spec.Title) ? "未命名作品" : spec.Title.Trim();
        }
        else
        {
            if (Session.NewDocument((uint)spec.Width, (uint)spec.Height, (uint)spec.Dpi, spec.ColorSpace, spec.Paper) != InkStatus.Ok)
                return;
            ActiveProjectId = null;
            ActiveFilePath = null;
            DocumentTitle = string.IsNullOrWhiteSpace(spec.Title) ? "未命名作品" : spec.Title.Trim();
        }
        IsGalleryVisible = false;
        SelectTool(InkTool.Brush);
        SyncFromEngine();
        ResetOrientationRequested?.Invoke();
        FitToWindowRequested?.Invoke();
        RefreshGallery();
    }

    private bool OpenGalleryProject(GalleryProjectModel project)
    {
        if (!SaveDocumentSilent()) return false;
        if (Session.OpenLibraryProject(project.Id) == InkStatus.Ok)
        {
            ActiveProjectId = project.Id;
            ActiveFilePath = null;
            DocumentTitle = project.Title;
            IsGalleryVisible = false;
            SelectTool(InkTool.Brush);
            SyncFromEngine();
            ResetOrientationRequested?.Invoke();
            FitToWindowRequested?.Invoke();
            return true;
        }
        return false;
    }

    public async Task ImportExternalFileAsync(string filePath)
    {
        if (GalleryOperationPending) return;
        if (IsManagedLibraryPath(filePath))
        {
            GalleryProjectModel? project = ReadProjectCatalog()?.FirstOrDefault(item =>
                SamePath(filePath, System.IO.Path.Combine(LibraryDirectory, "Projects", item.FileName)));
            if (project != null) await OpenGalleryProjectAsync(project.Id);
            else RaiseNotification("请从图库中打开这幅作品。");
            return;
        }
        if (!SaveDocumentSilent()) return;
        Guid pid = Session.ImportLibraryProject(filePath);
        if (pid != Guid.Empty)
        {
            ActiveProjectId = pid;
            ActiveFilePath = null;
            DocumentTitle = System.IO.Path.GetFileNameWithoutExtension(filePath);
            IsGalleryVisible = false;
            SyncFromEngine();
            ResetOrientationRequested?.Invoke();
            FitToWindowRequested?.Invoke();
            RefreshGallery();
            return;
        }

        bool isInk = filePath.EndsWith(".inkstone", StringComparison.OrdinalIgnoreCase);
        InkStatus st = isInk ? Session.OpenDocument(filePath) : Session.ImportFile(filePath);
        if (st == InkStatus.Ok)
        {
            ActiveProjectId = null;
            ActiveFilePath = isInk ? filePath : null;
            DocumentTitle = System.IO.Path.GetFileNameWithoutExtension(filePath);
            IsGalleryVisible = false;
            SyncFromEngine();
            ResetOrientationRequested?.Invoke();
            FitToWindowRequested?.Invoke();
        }
    }

    public void RenameCurrentDocument(string newTitle)
    {
        string clean = newTitle.Trim();
        if (string.IsNullOrEmpty(clean)) return;
        if (ActiveProjectId is { } pid)
        {
            Session.RenameLibraryProject(pid, clean);
            RefreshGallery();
        }
        DocumentTitle = clean;
        OnPropertyChanged(nameof(WindowTitleText));
        StateSynced?.Invoke();
    }

    public void SetGallerySort(InkLibrarySort sort)
    {
        GallerySort = sort;
        Session.SetLibrarySort(sort);
        RefreshGallery();
    }

    public void RefreshGallery()
    {
        GalleryProjects.Clear();
        GalleryStacks.Clear();
        string? json = Session.ListLibraryJson(null, false, Guid.Empty);
        if (string.IsNullOrWhiteSpace(json)) return;

        try
        {
            using JsonDocument doc = JsonDocument.Parse(json);
            if (doc.RootElement.ValueKind != JsonValueKind.Array) return;
            foreach (JsonElement elem in doc.RootElement.EnumerateArray())
            {
                if (elem.TryGetProperty("kind", out var kindEl) && kindEl.GetString() == "stack"
                    && elem.TryGetProperty("stack", out JsonElement stackEl))
                {
                    if (stackEl.TryGetProperty("id", out var sidEl) && Guid.TryParse(sidEl.GetString(), out Guid sid))
                    {
                        var stackModel = new GalleryStackModel
                        {
                            Id = sid,
                            Title = stackEl.TryGetProperty("title", out var st) ? st.GetString() ?? "叠放组" : "叠放组",
                            ModifiedAt = stackEl.TryGetProperty("modified_at", out var sm) && DateTimeOffset.TryParse(sm.GetString(), out var sdt)
                                ? sdt : DateTimeOffset.Now,
                        };
                        if (elem.TryGetProperty("projects", out JsonElement childrenEl) && childrenEl.ValueKind == JsonValueKind.Array)
                        {
                            foreach (JsonElement child in childrenEl.EnumerateArray())
                            {
                                var cp = ParseProject(child);
                                if (cp != null) stackModel.Children.Add(cp);
                            }
                        }
                        GalleryStacks.Add(stackModel);
                    }
                }
                else if (elem.TryGetProperty("project", out JsonElement projEl))
                {
                    var p = ParseProject(projEl);
                    if (p != null) GalleryProjects.Add(p);
                }
                else if (elem.TryGetProperty("id", out _) && elem.TryGetProperty("title", out _))
                {
                    var p = ParseProject(elem);
                    if (p != null) GalleryProjects.Add(p);
                }
            }
        }
        catch { }
    }

    private GalleryProjectModel? ParseProject(JsonElement el, bool includeThumbnail = true)
    {
        if (!el.TryGetProperty("id", out var idEl) || !Guid.TryParse(idEl.GetString(), out Guid id))
        {
            return null;
        }
        bool locked = !el.TryGetProperty("is_locked", out var lk) || lk.ValueKind != JsonValueKind.False;
        return new GalleryProjectModel
        {
            Id = id,
            Title = el.TryGetProperty("title", out var t) ? t.GetString() ?? "未命名作品" : "未命名作品",
            FileName = el.TryGetProperty("file_name", out var f) ? f.GetString() ?? string.Empty : string.Empty,
            ThumbFileName = el.TryGetProperty("thumb_file_name", out var tf) ? tf.GetString() ?? string.Empty : string.Empty,
            ThumbnailPath = !locked && includeThumbnail ? Session.GetProjectThumbnailPath(id) : null,
            Width = el.TryGetProperty("width", out var w) ? w.GetInt32() : 3000,
            Height = el.TryGetProperty("height", out var h) ? h.GetInt32() : 4000,
            Dpi = el.TryGetProperty("dpi", out var dpi) ? dpi.GetInt32() : 300,
            ColorSpace = el.TryGetProperty("color_space", out var cs) && cs.ValueKind == JsonValueKind.Number
                ? (InkColorSpace)cs.GetInt32()
                : InkColorSpace.DisplayP3,
            IsLocked = locked,
            CreatedAt = el.TryGetProperty("created_at", out var created) && DateTimeOffset.TryParse(created.GetString(), out var date)
                ? date : DateTimeOffset.MinValue,
            FileSizeBytes = el.TryGetProperty("file_size_bytes", out var sz) ? sz.GetInt64() : 0,
            ModifiedAt = el.TryGetProperty("modified_at", out var m) && DateTimeOffset.TryParse(m.GetString(), out var dt)
                ? dt
                : DateTimeOffset.Now,
        };
    }

    public void RefreshTemplates(uint screenW, uint screenH)
    {
        TemplateGroups.Clear();
        TemplateGroups.Add(new CanvasTemplateGroupModel("default", "默认画布", true,
        [
            new CanvasPresetModel("illustration-portrait", "插画竖版", "插画", 3000, 4000, 300, InkColorSpace.DisplayP3),
            new CanvasPresetModel("screen", "屏幕尺寸", "屏幕", (int)screenW, (int)screenH, 144, InkColorSpace.DisplayP3),
        ]));
        TemplateGroups.Add(new CanvasTemplateGroupModel("creative", "常用创作", false,
        [
            new CanvasPresetModel("illustration-landscape", "插画横版", "插画", 4000, 3000, 300, InkColorSpace.DisplayP3),
            new CanvasPresetModel("square", "方形画稿", "插画", 2400, 2400, 300, InkColorSpace.DisplayP3),
            new CanvasPresetModel("sketchbook", "速写本", "插画", 2732, 2048, 264, InkColorSpace.DisplayP3),
            new CanvasPresetModel("social-portrait", "社媒竖版", "社媒", 1242, 1660, 144, InkColorSpace.SRgb),
            new CanvasPresetModel("story-vertical", "竖屏故事", "社媒", 1080, 1920, 144, InkColorSpace.SRgb),
        ]));
        TemplateGroups.Add(new CanvasTemplateGroupModel("print-screen", "印刷与屏幕", false,
        [
            new CanvasPresetModel("a4-print", "A4 印刷", "印刷", 2480, 3508, 300, InkColorSpace.AdobeRgb),
            new CanvasPresetModel("a3-print", "A3 印刷", "印刷", 3508, 4961, 300, InkColorSpace.AdobeRgb),
            new CanvasPresetModel("postcard", "明信片", "印刷", 1748, 1240, 300, InkColorSpace.AdobeRgb),
            new CanvasPresetModel("4k-widescreen", "4K 宽屏", "屏幕", 3840, 2160, 144, InkColorSpace.DisplayP3),
            new CanvasPresetModel("fhd-screen", "1080p 屏幕", "屏幕", 1920, 1080, 72, InkColorSpace.SRgb),
        ]));
    }

    // ── Factory Defaults & Persistence ───────────────────────────────────────
    private void InitializeFactoryPalettes()
    {
        ColorPalettes.Clear();
        ColorPalettes.Add(new ColorPaletteModel
        {
            Id = "inkstone",
            Title = "砚绘经典",
            Swatches =
            [
                new("墨黑", RgbColor.FromHex(0x1F2421)), new("松烟", RgbColor.FromHex(0x364D56)),
                new("暖白", RgbColor.FromHex(0xF3EDE1)), new("宣纸", RgbColor.FromHex(0xE7DFCE)),
                new("镉黄", RgbColor.FromHex(0xF2BE43)), new("藤黄", RgbColor.FromHex(0xE39B2D)),
                new("朱砂", RgbColor.FromHex(0xD64E51)), new("胭脂", RgbColor.FromHex(0xA4374C)),
                new("紫罗兰", RgbColor.FromHex(0x87589B)), new("花青", RgbColor.FromHex(0x2F4E78)),
                new("群青", RgbColor.FromHex(0x395BB2)), new("石青", RgbColor.FromHex(0x4E86C6)),
                new("石绿", RgbColor.FromHex(0x299387)), new("竹青", RgbColor.FromHex(0x5D8F68)),
                new("赭石", RgbColor.FromHex(0x93644D)), new("焦茶", RgbColor.FromHex(0x5B3E31)),
            ],
        });
        ColorPalettes.Add(new ColorPaletteModel
        {
            Id = "nature",
            Title = "自然写生",
            Swatches =
            [
                new("晴空", RgbColor.FromHex(0x76B3DE)), new("湖蓝", RgbColor.FromHex(0x3C7FA6)),
                new("深海", RgbColor.FromHex(0x1E4663)), new("雾灰", RgbColor.FromHex(0x98A8B3)),
                new("嫩芽", RgbColor.FromHex(0xA8C968)), new("苔藓", RgbColor.FromHex(0x6D8C4A)),
                new("松针", RgbColor.FromHex(0x2F5238)), new("橄榄", RgbColor.FromHex(0x7F7D3E)),
                new("向日葵", RgbColor.FromHex(0xF5C742)), new("杏橙", RgbColor.FromHex(0xE88A3E)),
                new("陶土", RgbColor.FromHex(0xC45D3B)), new("秋枫", RgbColor.FromHex(0x8C3626)),
                new("沙丘", RgbColor.FromHex(0xDCC6A0)), new("卡其", RgbColor.FromHex(0xB3936A)),
                new("树皮", RgbColor.FromHex(0x6F513B)), new("岩灰", RgbColor.FromHex(0x4E4A45)),
            ],
        });
        ColorPalettes.Add(new ColorPaletteModel
        {
            Id = "grayscale",
            Title = "灰度明度",
            Swatches =
            [
                new("纯黑", RgbColor.FromHex(0x000000)), new("90% 灰", RgbColor.FromHex(0x1A1A1A)),
                new("80% 灰", RgbColor.FromHex(0x333333)), new("70% 灰", RgbColor.FromHex(0x4D4D4D)),
                new("60% 灰", RgbColor.FromHex(0x666666)), new("50% 灰", RgbColor.FromHex(0x808080)),
                new("40% 灰", RgbColor.FromHex(0x999999)), new("30% 灰", RgbColor.FromHex(0xB3B3B3)),
                new("20% 灰", RgbColor.FromHex(0xCCCCCC)), new("10% 灰", RgbColor.FromHex(0xE5E5E5)),
                new("5% 灰", RgbColor.FromHex(0xF2F2F2)), new("纯白", RgbColor.FromHex(0xFFFFFF)),
                new("冷灰深", RgbColor.FromHex(0x3E464D)), new("冷灰浅", RgbColor.FromHex(0xC8D0D6)),
                new("暖灰深", RgbColor.FromHex(0x4C463F)), new("暖灰浅", RgbColor.FromHex(0xD8D1C7)),
            ],
        });
        ColorPalettes.Add(new ColorPaletteModel
        {
            Id = "custom",
            Title = "自定色板",
            IsCustom = true,
            Swatches = [],
        });
    }

    private void InitializeGradientPresets()
    {
        GradientPresets.Clear();
        GradientPresets.Add(new("colors", "前景到背景", true, false, []));
        GradientPresets.Add(new("transparent", "前景到透明", false, true, []));
        GradientPresets.Add(new("mist", "松烟", false, false, [0x151E27, 0x627A80, 0xE9E4D5]));
        GradientPresets.Add(new("tide", "潮汐", false, false, [0x142B46, 0x2B7777, 0x81B3A3, 0xF5E7BB]));
        GradientPresets.Add(new("dusk", "落霞", false, false, [0x382849, 0xA54E69, 0xFF996A, 0xFFDF9B]));
        GradientPresets.Add(new("jade", "青瓷", false, false, [0x173B37, 0x5A957D, 0xD9E4C8]));
        GradientPresets.Add(new("violet", "暮紫", false, false, [0x242143, 0x654B8A, 0xCFA7CF, 0xFAEAF1]));
        GradientPresets.Add(new("amber", "琥珀", false, false, [0x3D2630, 0xB36237, 0xEAB864, 0xFFF0CD]));
        SelectGradientPreset("colors");
    }

    public static InkBrushProfile DefaultProfileFor(InkBrushFamily family) => family switch
    {
        InkBrushFamily.Hard => new InkBrushProfile
        {
            TipShape = InkBrushTipShape.Round, Hardness = 1f, Roundness = 1f, Angle = 0f, Spacing = 0.10f, Flow = 0.94f,
            SizePressureMin = 0.16f, SizePressureCurve = 0.68f, FlowPressureMin = 1f, FlowPressureCurve = 1f,
            Smoothing = 0f, GrainIntensity = 0.94f, GrainSize = 1f, PressureSizeEnabled = 1,
        },
        InkBrushFamily.Air => new InkBrushProfile
        {
            TipShape = InkBrushTipShape.Round, Hardness = 0f, Roundness = 1f, Angle = 0f, Spacing = 0.12f, Flow = 0.35f,
            SizePressureMin = 0.56f, SizePressureCurve = 1f, FlowPressureMin = 0.15f, FlowPressureCurve = 1f,
            Smoothing = 0f, GrainIntensity = 0.94f, GrainSize = 1f, PressureSizeEnabled = 1, PressureFlowEnabled = 1,
        },
        InkBrushFamily.Nineteen => new InkBrushProfile
        {
            TipShape = InkBrushTipShape.ObtuseTriangle, Hardness = 0.92f, Roundness = 0.48f, Angle = -18f, Spacing = 0.10f, Flow = 0.94f,
            SizePressureMin = 0.38f, SizePressureCurve = 0.73f, FlowPressureMin = 0.10f, FlowPressureCurve = 0.95f,
            Smoothing = 0f, GrainIntensity = 0.94f, GrainSize = 1f, PressureSizeEnabled = 1, PressureFlowEnabled = 1,
        },
        InkBrushFamily.Bristle => new InkBrushProfile
        {
            TipShape = InkBrushTipShape.Bristle, Hardness = 0.88f, Roundness = 0.60f, Angle = 0f, Spacing = 0.10f, Flow = 0.52f,
            SizePressureMin = 0.48f, SizePressureCurve = 1f, FlowPressureMin = 0.33f, FlowPressureCurve = 1f,
            Smoothing = 0f, GrainIntensity = 0.94f, GrainSize = 1f, FollowDirection = 1, PressureSizeEnabled = 1, PressureFlowEnabled = 1, TiltEnabled = 1,
        },
        InkBrushFamily.Pencil => new InkBrushProfile
        {
            TipShape = InkBrushTipShape.Grain, Hardness = 0.78f, Roundness = 0.85f, Angle = 0f, Spacing = 0.105f, Flow = 0.45f,
            SizePressureMin = 0.32f, SizePressureCurve = 0.74f, FlowPressureMin = 0.24f, FlowPressureCurve = 1f,
            Smoothing = 0f, GrainIntensity = 0.94f, GrainSize = 1f, FollowDirection = 1, PressureSizeEnabled = 1, PressureFlowEnabled = 1, TiltEnabled = 1,
        },
        _ => DefaultProfileFor(InkBrushFamily.Hard),
    };

    private void InitializeFactoryBrushPresets()
    {
        BrushPresets.Clear();
        _presetById.Clear();

        void AddPreset(string id, InkBrushPresetGroup group, InkBrushFamily family, string title, float size, float opacity = 1f, bool pigment = true, Func<InkBrushProfile, InkBrushProfile>? cfg = null)
        {
            var prof = DefaultProfileFor(family);
            if (cfg != null) prof = cfg(prof);
            var preset = new BrushPresetModel
            {
                Id = id, Title = title, Group = group, Family = family,
                Size = size, Opacity = opacity, Pigment = pigment, Profile = prof, IsFactory = true,
            };
            _presetById[id] = preset;
            BrushPresets.Add(preset);
        }

        AddPreset("nineteen", InkBrushPresetGroup.Painting, InkBrushFamily.Nineteen, "19 号笔刷", 19f);
        AddPreset("hard-round", InkBrushPresetGroup.Painting, InkBrushFamily.Hard, "硬边圆", 36f);
        AddPreset("flat", InkBrushPresetGroup.Painting, InkBrushFamily.Hard, "扁平刷", 56f, 1f, true, p =>
        {
            p.TipShape = InkBrushTipShape.Flat; p.Hardness = 0.96f; p.Roundness = 0.37f; p.Angle = 343f;
            p.Spacing = 0.052f; p.Flow = 0.66f; p.SizePressureMin = 0.50f; p.PressureFlowEnabled = 1; p.FlowPressureMin = 0.34f;
            return p;
        });
        AddPreset("bristle", InkBrushPresetGroup.Painting, InkBrushFamily.Bristle, "实感鬃毛", 64f);
        AddPreset("airbrush", InkBrushPresetGroup.Painting, InkBrushFamily.Air, "喷枪", 128f);

        AddPreset("graphite-2h", InkBrushPresetGroup.Sketching, InkBrushFamily.Pencil, "2H 结构铅笔", 5f, 0.73f, false, p =>
        {
            p.Hardness = 0.94f; p.Roundness = 0.97f; p.Spacing = 0.09f; p.Flow = 0.26f;
            p.SizePressureMin = 0.58f; p.SizePressureCurve = 0.82f; p.FlowPressureMin = 0.17f; p.FlowPressureCurve = 1.30f;
            p.FollowDirection = 0; p.TiltEnabled = 0; p.GrainIntensity = 0.34f; p.GrainSize = 1f;
            return p;
        });
        AddPreset("graphite", InkBrushPresetGroup.Sketching, InkBrushFamily.Pencil, "石墨铅笔", 8f, 1f, false, p =>
        {
            p.GrainIntensity = 0.55f; p.GrainSize = 1f; p.Flow = 0.38f; p.FlowPressureCurve = 1.14f;
            return p;
        });
        AddPreset("graphite-6b", InkBrushPresetGroup.Sketching, InkBrushFamily.Pencil, "6B 石墨侧锋", 18f, 1f, false, p =>
        {
            p.Hardness = 0.57f; p.Roundness = 0.74f; p.Spacing = 0.10f; p.Flow = 0.56f;
            p.SizePressureMin = 0.48f; p.SizePressureCurve = 0.84f; p.FlowPressureMin = 0.28f; p.FlowPressureCurve = 0.90f;
            p.GrainIntensity = 0.67f; p.GrainSize = 1.2f;
            return p;
        });

        AddPreset("soft-charcoal", InkBrushPresetGroup.Texture, InkBrushFamily.Pencil, "软炭条", 32f, 1f, false, p =>
        {
            p.Hardness = 0.74f; p.Roundness = 0.78f; p.Spacing = 0.12f; p.Flow = 0.49f;
            p.SizePressureMin = 0.36f; p.SizePressureCurve = 0.82f; p.FlowPressureMin = 0.25f; p.FlowPressureCurve = 1.15f;
            p.GrainIntensity = 0.96f; p.GrainSize = 2f;
            return p;
        });
        AddPreset("dry-pastel", InkBrushPresetGroup.Texture, InkBrushFamily.Pencil, "干粉彩", 42f, 0.90f, false, p =>
        {
            p.Hardness = 0.67f; p.Roundness = 0.55f; p.Spacing = 0.11f; p.Flow = 0.64f;
            p.SizePressureMin = 0.62f; p.SizePressureCurve = 0.78f; p.FlowPressureMin = 0.45f; p.FlowPressureCurve = 0.82f;
            p.GrainIntensity = 0.74f; p.GrainSize = 3.3f;
            return p;
        });
        AddPreset("dry-bristle", InkBrushPresetGroup.Texture, InkBrushFamily.Bristle, "干扫鬃毛", 54f, 1f, true, p =>
        {
            p.Hardness = 0.78f; p.Roundness = 0.73f; p.Spacing = 0.145f; p.Flow = 0.31f;
            p.SizePressureMin = 0.63f; p.FlowPressureMin = 0.13f; p.FlowPressureCurve = 1.21f;
            return p;
        });
    }

    private void LoadWorkspaceState()
    {
        string? json = Session.LoadWorkspaceJson();
        if (string.IsNullOrWhiteSpace(json)) return;
        try
        {
            var state = JsonSerializer.Deserialize<WorkspaceStateModel>(json);
            if (state == null) return;
            if (RgbColor.TryParseHex(state.ForegroundHex, out var fg)) ForegroundColor = fg;
            if (RgbColor.TryParseHex(state.BackgroundHex, out var bg)) BackgroundColor = bg;
            IsInspectorVisible = state.SidebarVisible;
            InspectorWidth = Math.Clamp(state.SidebarWidth, 252, 420);
            LowerInspectorTabIndex = state.ShowsLibrary ? 1 : 0;
            IsPaletteExpanded = state.PaletteExpanded;
            SelectedPaletteIndex = Math.Clamp(state.PaletteIndex, 0, Math.Max(0, ColorPalettes.Count - 1));
            PickerMode = Enum.IsDefined((ColorPickerMode)state.ColorMode)
                ? (ColorPickerMode)state.ColorMode
                : ColorPickerMode.Wheel;
            RecentColors.Clear();
            foreach (string hex in state.RecentHex.Take(10))
            {
                if (RgbColor.TryParseHex(hex, out var c)) RecentColors.Add(c);
            }
            var custom = ColorPalettes.FirstOrDefault(p => p.IsCustom);
            if (custom != null)
            {
                custom.Swatches.Clear();
                foreach (string hex in state.CustomPaletteHex)
                {
                    if (RgbColor.TryParseHex(hex, out var c)) custom.Swatches.Add(new ColorSwatchModel(c.Hex, c));
                }
            }
            if (_presetById.ContainsKey(state.CurrentBrush))
            {
                SelectBrushPreset(state.CurrentBrush);
                var profile = BrushProfile;
                if (state.BrushSmoothing is { } strength) profile.Smoothing = Math.Clamp(strength, 0f, 1f);
                if (state.BrushPredictionMs is { } lead) profile.PredictionMs = Math.Min(lead, (byte)24);
                BrushProfile = profile;
            }
        }
        catch { }
    }

    /// <summary>
    /// Drives the real production InkStoneSession BeginStroke/PushStrokeSamples/EndStroke pipeline
    /// to paint the 5 macOS showcase waves + Kubelka-Munk pigment mixing strokes (matching BrushProof.swift).
    /// Invoked when the app is launched with `--demo-strokes`.
    /// </summary>
    public void RunDemoBrushProof()
    {
        if (!Session.IsNativeLoaded) return;

        var demoSpec = new CanvasSpec
        {
            Title = "笔触与混色",
            Width = 3000,
            Height = 4000,
            Dpi = 300,
            ColorSpace = InkColorSpace.DisplayP3,
            Paper = true,
        };
        Guid demoPid = Session.CreateLibraryProject(demoSpec);
        if (demoPid != Guid.Empty)
        {
            ActiveProjectId = demoPid;
            ActiveFilePath = null;
        }
        else
        {
            Session.NewDocument(3000, 4000, 300, InkColorSpace.DisplayP3, withPaper: true);
        }
        SyncFromEngine();

        void PaintCurve(
            (double X, double Y)[] pts,
            InkBrushSettings brushSettings,
            Func<double, float> pressureFn,
            float tiltX,
            float tiltY,
            double totalTime = 1.6)
        {
            Session.SetBrushSettings(in brushSettings);
            if (Session.BeginStroke(InkTool.Brush, 1) != InkStatus.Ok) return;

            double[] segLen = new double[Math.Max(0, pts.Length - 1)];
            double totalLen = 0;
            for (int i = 0; i < segLen.Length; i++)
            {
                segLen[i] = double.Hypot(pts[i + 1].X - pts[i].X, pts[i + 1].Y - pts[i].Y);
                totalLen += segLen[i];
            }
            totalLen = Math.Max(1.0, totalLen);

            var samples = new InkPenSample[pts.Length];
            double walk = 0;
            for (int i = 0; i < pts.Length; i++)
            {
                if (i > 0) walk += segLen[i - 1];
                double f = walk / totalLen;
                samples[i] = new InkPenSample
                {
                    X = (float)pts[i].X,
                    Y = (float)pts[i].Y,
                    Pressure = Math.Clamp(pressureFn(f), 0.001f, 1f),
                    TiltX = tiltX,
                    TiltY = tiltY,
                    Roll = 0f,
                    Timestamp = f * totalTime,
                    IsEraser = 0,
                };
            }

            Session.PushStrokeSamples(samples);
            Session.EndStroke();
        }

        InkBrushFamily[] families = [InkBrushFamily.Hard, InkBrushFamily.Air, InkBrushFamily.Nineteen, InkBrushFamily.Bristle, InkBrushFamily.Pencil];
        string[] names = ["硬边圆", "喷枪", "19 号笔刷", "实感鬃毛", "石墨铅笔"];
        float[] sizes = [106f, 230f, 98f, 146f, 27f];
        int[] inks = [0x354E58, 0xBA6D54, 0x344C64, 0x628078, 0x484547];

        for (int i = 0; i < families.Length; i++)
        {
            Guid layerId = i == 0 ? ActiveLayerId : Session.AddLayer(InkLayerKind.Paint);
            if (layerId != Guid.Empty) Session.RenameLayer(layerId, names[i]);

            var s = new InkBrushSettings
            {
                Brush = families[i],
                Size = sizes[i],
                Opacity = 1f,
                SmudgeStrength = 0.62f,
                SmudgeDrag = 0.14f,
                Color = InkColor.FromHex(inks[i]),
                Profile = DefaultProfileFor(families[i]),
                Pigment = 1,
                SmudgeAxisLock = 1,
                SmudgeDither = 0,
            };

            var pts = new (double X, double Y)[231];
            for (int j = 0; j <= 230; j++)
            {
                double t = j / 230.0;
                pts[j] = (
                    370.0 + 2210.0 * t,
                    540.0 + i * 470.0 - 146.0 * Math.Sin(t * 6.0 - 0.32) * Math.Sin(Math.PI * t) + 78.0 * Math.Sin(2.25 * t + Math.PI)
                );
            }

            PaintCurve(
                pts,
                s,
                f => (float)(0.025 + 0.97 * Math.Pow(Math.Sin(Math.PI * f), 0.78)),
                i == 4 ? 0.57f : 0.10f,
                i == 4 ? 0.16f : 0.05f,
                i == 1 ? 9.0 : 2.0);
        }

        // Pigment mixing layer: yellow+blue -> green, red+blue -> violet
        Guid mixLayerId = Session.AddLayer(InkLayerKind.Paint);
        if (mixLayerId != Guid.Empty) Session.RenameLayer(mixLayerId, "颜料混色");

        int[] bases = [0xF1C64A, 0xCB4B62];
        for (int i = 0; i < bases.Length; i++)
        {
            double cx = i * 1170.0 + 908.0;
            var baseSettings = new InkBrushSettings
            {
                Brush = InkBrushFamily.Bristle,
                Size = 230f,
                Opacity = 1f,
                Color = InkColor.FromHex(bases[i]),
                Profile = DefaultProfileFor(InkBrushFamily.Bristle),
                Pigment = 1,
                SmudgeAxisLock = 1,
            };
            for (int pass = 0; pass < 3; pass++)
            {
                var pts = new (double X, double Y)[65];
                for (int j = 0; j <= 64; j++)
                {
                    double t = j / 64.0;
                    pts[j] = (cx - 450.0 + t * 740.0, 3125.0 + pass * 70.0 - 130.0 * Math.Sin(t * 2.6));
                }
                PaintCurve(pts, baseSettings, f => 0.35f + 0.62f * (float)Math.Sin(Math.PI * f), 0.32f, 0.10f);
            }

            var blueSettings = new InkBrushSettings
            {
                Brush = InkBrushFamily.Nineteen,
                Size = 193f,
                Opacity = 0.82f,
                Color = InkColor.FromHex(0x325ACA),
                Profile = DefaultProfileFor(InkBrushFamily.Nineteen),
                Pigment = 1,
                SmudgeAxisLock = 1,
            };
            for (int pass = 0; pass < 2; pass++)
            {
                var pts = new (double X, double Y)[81];
                for (int j = 0; j <= 80; j++)
                {
                    double t = j / 80.0;
                    pts[j] = (cx - 165.0 + t * 630.0, 3150.0 + pass * 98.0 + 132.0 * Math.Sin(t * 2.4 - 0.3));
                }
                PaintCurve(pts, blueSettings, f => 0.40f + 0.55f * (float)Math.Sin(Math.PI * f), 0f, 0f);
            }
        }

        DocumentTitle = "笔触与混色";
        SetForegroundColor(RgbColor.FromHex(0x325ACA), remember: true);
        SelectBrushPreset("nineteen");
        if (ActiveProjectId is { } savedPid)
        {
            Session.SaveLibraryProject(savedPid);
            Session.MarkDocumentSaved();
        }
        SyncFromEngine();
        RefreshGallery();
        FitToWindow();
        NotifyCanvasRedraw();
    }

    public void SaveWorkspaceState()
    {
        try
        {
            var custom = ColorPalettes.FirstOrDefault(p => p.IsCustom);
            var state = new WorkspaceStateModel
            {
                CurrentBrush = SelectedPresetId,
                BrushSmoothing = BrushProfile.Smoothing,
                BrushPredictionMs = BrushProfile.PredictionMs,
                ForegroundHex = (_savedPaintingColors?.Foreground ?? ForegroundColor).Hex,
                BackgroundHex = (_savedPaintingColors?.Background ?? BackgroundColor).Hex,
                RecentHex = RecentColors.Select(c => c.Hex).ToList(),
                CustomPaletteHex = custom?.Swatches.Select(s => s.Color.Hex).ToList() ?? [],
                SidebarVisible = IsInspectorVisible,
                SidebarWidth = InspectorWidth,
                ShowsLibrary = LowerInspectorTabIndex == 1,
                PaletteExpanded = IsPaletteExpanded,
                PaletteIndex = SelectedPaletteIndex,
                ColorMode = (int)PickerMode,
                ExpandedBrushGroups = ExpandedBrushGroups.Select(g => (int)g).ToList(),
            };
            Session.SaveWorkspaceJson(JsonSerializer.Serialize(state));
        }
        catch { }
    }
}
