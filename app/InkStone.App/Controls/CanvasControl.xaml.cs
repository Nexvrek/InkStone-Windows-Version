using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Windows.System;
using Windows.UI.Core;
using InkStone.App.Diagnostics;
using InkStone.App.Models;
using InkStone.App.Native;

namespace InkStone.App.Controls;

/// <summary>
/// How the canvas receives composition ticks. Only the default mode is meant for
/// normal use; the other two exist to test whether WinUI input delivery depends on
/// the compositor producing frames.
/// </summary>
public enum FrameLoopMode
{
    /// <summary>Dirty-only: hook one composition tick per change, then unhook.</summary>
    OnDemand = 0,
    /// <summary>Keep the composition tick hooked; still present only when dirty.</summary>
    KeepHooked = 1,
    /// <summary>Keep the composition tick hooked and present every tick.</summary>
    ForcePresent = 2,
}

/// <summary>
/// Hosts WinUI 3 SwapChainPanel bound to inkstone_core.dll's G-Sync/VRR-safe D3D12 presenter,
/// synced to CompositionTarget.Rendering (dirty-only present — NEVER spin-renders).
/// Handles Windows Pen/Ink/Mouse/Touch, smooth pan/zoom/rotate, and vector overlays.
/// </summary>
public sealed partial class CanvasControl : UserControl
{
    private enum GestureState
    {
        Idle,
        Paint,
        Willow,
        Gradient,
        Pan,
        Rotate,
        Pick,
        Lasso,
        Transform,
        Wand,
    }

    private static readonly Lazy<InputCursor?> TransparentPenCursor = new(TransparentCursor.TryCreate);
    private readonly OverlayRenderer _overlay;
    private TouchpadRotation? _touchpadRotation;
    private CompositionTouchpad? _compositionTouchpad;
    private StudioViewModel? _viewModel;
    private bool _isPanelAttached;
    private bool _isRenderingHooked;
    private bool _viewportUpdatePending;
    private bool _isWindowActive = true;
    private bool _isFitted = true;
    private Size _lastViewportSize;

    // Camera state (matching macOS CanvasStage)
    private double _zoom = 1.0;
    private Point _offset = new(0, 0);
    private double _rotation;
    private bool _flippedH;
    private bool _flippedV;
    private float _antsPhase;

    // Input & Gesture state
    private GestureState _gesture = GestureState.Idle;
    private uint? _activePointerId;
    private Point _pressView;
    private Point _panStartOffset;
    private CanvasPoint? _hoverPoint;
    private bool _isPenCursorSuppressed;
    private InkTool _strokeTool;
    private float _lastStrokeAngle;
    private InkPenSample _lastPenSample;
    private bool _hasLastPenSample;
    private double _lastAirbrushSec;

    private bool _spaceHeld;
    private bool _rotateKeyHeld;
    private bool _altHeld;

    private double _rotateStartScreen;
    private double? _rotateStartPointerAngle;
    private RgbColor? _pickPreviousColor;

    private readonly List<Point> _willowDocPoints = [];
    private readonly List<Point> _lassoDocPoints = [];
    private Point _gradientStartDoc;
    private Point _gradientEndDoc;

    private InkAffineTransform _transformStartMatrix = InkAffineTransform.Identity;
    private InkRect _transformSourceBounds;
    private int _transformHandleIndex = -1;

    private sealed class WandGesture(WandDragHandle handle, int tolerance)
    {
        public readonly WandDragHandle Handle = handle;
        public readonly int InitialTolerance = tolerance;
        public int Tolerance = tolerance;
        public int? ComputedTolerance;
        public bool Dragged, Finished, Computing;
    }

    private WandGesture? _wand;
    private readonly SemaphoreSlim _wandWorker = new(1);
    private InkMaskOp _lassoMaskOp;

    // Timers (never run when idle!)
    private readonly DispatcherTimer _antsTimer;
    private readonly DispatcherTimer _airbrushTimer;
    private readonly DispatcherTimer _toastTimer;
    private readonly DispatcherTimer _diagnosticHeartbeatTimer;
    private long _lastDiagnosticTick;

    // Diagnostic frame modes: aggregate instead of logging every tick, otherwise a
    // 60 Hz persistent loop would bury the rest of the log.
    private FrameLoopMode _frameLoopMode = FrameLoopMode.OnDemand;
    private long _persistentLogTicks;
    private int _persistentFrames;
    private int _persistentPresents;
    private double _persistentMaxMs;

    public CanvasControl()
    {
        InitializeComponent();
        _overlay = new OverlayRenderer(OverlayCanvas);

        _antsTimer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(66) }; // 15 Hz marching ants only when selection active
        _antsTimer.Tick += OnAntsTick;

        _airbrushTimer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(18) }; // 55 Hz only while holding airbrush
        _airbrushTimer.Tick += OnAirbrushTick;

        _toastTimer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(2.8) };
        _toastTimer.Tick += (_, _) =>
        {
            _toastTimer.Stop();
            MessageBanner.Visibility = Visibility.Collapsed;
        };

        // Only runs while detailed logging is enabled; gives the watchdog thread a
        // signal that the UI thread is alive even when the canvas is idle.
        _diagnosticHeartbeatTimer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(50) };
        _diagnosticHeartbeatTimer.Tick += (_, _) =>
        {
            long now = DebugLog.NowTicks();
            if (_lastDiagnosticTick != 0)
            {
                double gap = DebugLog.MillisecondsBetween(_lastDiagnosticTick, now);
                if (gap >= 80) DebugLog.Trace("ui", $"UI 定时器间隔 {gap:0.0} ms（UI 线程被占用）");
            }
            _lastDiagnosticTick = now;
            DebugLog.IdleHeartbeat();
        };

        Loaded += OnLoaded;
        Unloaded += OnUnloaded;
        ActualThemeChanged += OnActualThemeChanged;

        SurfacePanel.SizeChanged += OnSurfaceSizeChanged;
        SurfacePanel.CompositionScaleChanged += OnCompositionScaleChanged;
        SurfacePanel.PointerEntered += OnSurfacePointerEntered;
        SurfacePanel.PointerPressed += OnSurfacePointerPressed;
        SurfacePanel.PointerMoved += OnSurfacePointerMoved;
        SurfacePanel.PointerReleased += OnSurfacePointerReleased;
        SurfacePanel.PointerCanceled += OnSurfacePointerCanceled;
        SurfacePanel.PointerCaptureLost += OnSurfacePointerCaptureLost;
        SurfacePanel.PointerExited += OnSurfacePointerExited;
        SurfacePanel.PointerWheelChanged += OnSurfacePointerWheelChanged;

        RootGrid.ManipulationDelta += OnManipulationDelta;
    }

    public StudioViewModel? ViewModel
    {
        get => _viewModel;
        set
        {
            if (ReferenceEquals(_viewModel, value)) return;
            InvalidatePenEvents();
            if (_viewModel != null)
            {
                _viewModel.PropertyChanged -= OnPenContextChanged;
                ClearPointerHover();
                CancelActiveGesture();
            }
            UnhookViewModel();
            _viewModel = value;
            if (value != null) value.PropertyChanged += OnPenContextChanged;
            HookViewModel();
        }
    }

    public double ScreenRotation => (_flippedH != _flippedV) ? -_rotation : _rotation;
    public double PixelZoom => _zoom * Math.Max(1.0, SurfacePanel.CompositionScaleX);

    public void SetWindowActive(bool active)
    {
        if (_isWindowActive && !active) InvalidatePenEvents();
        _isWindowActive = active;
        if (!active)
        {
            _touchpadRotation?.Reset();
            _compositionTouchpad?.StopInertia();
            ClearPointerHover();
            CancelActiveGesture();
        }
        UpdateAntsTimer();
    }

    public void ShowToast(string message)
    {
        MessageBannerText.Text = message;
        MessageBanner.Visibility = Visibility.Visible;
        _toastTimer.Stop();
        _toastTimer.Start();
    }

    // ── ViewModel Wiring ─────────────────────────────────────────────────────
    private void OnZoomFactorRequested(double factor) => SetZoom(_zoom * factor);
    private void OnFlipHorizontalRequested() => FlipHorizontal();
    private void OnFlipVerticalRequested() => FlipVertical();
    private void OnRotateStepRequested(double rad) => RotateBy(rad);
    private void OnResetOrientationRequested() => ResetOrientation();

    private void HookViewModel()
    {
        if (_viewModel == null) return;
        _viewModel.Session.DeviceLost += OnDeviceLost;
        _viewModel.DeviceRestored += OnDeviceRestored;
        _viewModel.CanvasRedrawRequested += OnCanvasRedrawRequested;
        _viewModel.FitToWindowRequested += FitToWindow;
        _viewModel.PixelZoomRequested += SetPixelZoom;
        _viewModel.ZoomFactorRequested += OnZoomFactorRequested;
        _viewModel.FlipHorizontalRequested += OnFlipHorizontalRequested;
        _viewModel.FlipVerticalRequested += OnFlipVerticalRequested;
        _viewModel.RotateStepRequested += OnRotateStepRequested;
        _viewModel.ResetOrientationRequested += OnResetOrientationRequested;
        _viewModel.NotificationRaised += ShowToast;
        _viewModel.StateSynced += OnViewModelStateSynced;
    }

    private void UnhookViewModel()
    {
        if (_viewModel == null) return;
        _viewModel.Session.DeviceLost -= OnDeviceLost;
        _viewModel.DeviceRestored -= OnDeviceRestored;
        _viewModel.CanvasRedrawRequested -= OnCanvasRedrawRequested;
        _viewModel.FitToWindowRequested -= FitToWindow;
        _viewModel.PixelZoomRequested -= SetPixelZoom;
        _viewModel.ZoomFactorRequested -= OnZoomFactorRequested;
        _viewModel.FlipHorizontalRequested -= OnFlipHorizontalRequested;
        _viewModel.FlipVerticalRequested -= OnFlipVerticalRequested;
        _viewModel.RotateStepRequested -= OnRotateStepRequested;
        _viewModel.ResetOrientationRequested -= OnResetOrientationRequested;
        _viewModel.NotificationRaised -= ShowToast;
        _viewModel.StateSynced -= OnViewModelStateSynced;
    }

    private void OnDeviceLost()
    {
        DebugLog.Marker("GPU 设备丢失，画布重置");
        StopIndependentPenInput();
        _isPanelAttached = false;
        StopFrameCallbacks();
        CancelActiveGesture();
        ClearPointerHover();
    }

    private bool OnDeviceRestored()
    {
        if (DebugLog.Enabled) DebugLog.Trace("gpu", $"尝试恢复画布面板 loaded={IsLoaded}");
        if (!IsLoaded) return true;
        EnsurePanelAttached();
        ApplyFrameLoopMode();
        if (DebugLog.Enabled) DebugLog.Trace("gpu", $"画布面板恢复结果 attached={_isPanelAttached}");
        return _isPanelAttached;
    }

    private void OnViewModelStateSynced()
    {
        if (_viewModel?.IsGalleryVisible != false) ClearPointerHover();
        if (_wand != null && _viewModel is not { ActiveTool: InkTool.Wand, IsGalleryVisible: false })
            CancelActiveGesture();
        UpdateAntsTimer();
        RefreshTransformOverlay();
        RefreshCursorOverlay();
        RequestFrame();
    }

    private void OnCanvasRedrawRequested()
    {
        UpdateAntsTimer();
        RequestFrame();
        RefreshTransformOverlay();
    }

    // ── Lifecycle & G-Sync-Safe D3D12 Presentation ───────────────────────────
    private void OnDebugLogChanged()
    {
        if (DispatcherQueue.HasThreadAccess) UpdateDiagnosticHeartbeatTimer();
        else DispatcherQueue.TryEnqueue(UpdateDiagnosticHeartbeatTimer);
    }

    private void UpdateDiagnosticHeartbeatTimer()
    {
        if (DebugLog.Enabled && IsLoaded && !_diagnosticHeartbeatTimer.IsEnabled) _diagnosticHeartbeatTimer.Start();
        else if ((!DebugLog.Enabled || !IsLoaded) && _diagnosticHeartbeatTimer.IsEnabled) _diagnosticHeartbeatTimer.Stop();
    }

    private void OnLoaded(object sender, RoutedEventArgs e)
    {
        DebugLog.Marker("画布加载");
        DebugLog.Changed += OnDebugLogChanged;
        UpdateDiagnosticHeartbeatTimer();
        EnsurePanelAttached();
        ApplyFrameLoopMode();
        FitToWindow();
        UpdateAntsTimer();
        var root = XamlRoot;
        nint window = Microsoft.UI.Win32Interop.GetWindowFromWindowId(root.ContentIslandEnvironment.AppWindowId);
        var visual = Microsoft.UI.Xaml.Hosting.ElementCompositionPreview.GetElementVisual(SurfacePanel);
        _compositionTouchpad ??= new CompositionTouchpad(visual, ApplyTouchpadNavigation);
        _touchpadRotation ??= new TouchpadRotation(window, IsOverCanvas, RotateBy);
    }

    private void ApplyTouchpadNavigation(Point before, Point after, double scale, double rotation)
    {
        if (!_isWindowActive || _viewModel?.IsGalleryVisible != false || _gesture != GestureState.Idle) return;
        ApplyCameraGesture(before, after, scale, rotation);
    }

    private bool IsOverCanvas(Point clientPixels)
    {
        if (_viewModel?.IsGalleryVisible != false || _gesture != GestureState.Idle || XamlRoot is not { } root)
            return false;
        if (VisualTreeHelper.GetOpenPopupsForXamlRoot(root).Any(p => p.IsLightDismissEnabled || p.Child is ContentDialog))
            return false;
        Point at = new(clientPixels.X / root.RasterizationScale, clientPixels.Y / root.RasterizationScale);
        Point local = root.Content.TransformToVisual(SurfacePanel).TransformPoint(at);
        if (local.X < 0 || local.Y < 0 || local.X >= SurfacePanel.ActualWidth || local.Y >= SurfacePanel.ActualHeight)
            return false;
        return true;
    }

    private void OnUnloaded(object sender, RoutedEventArgs e)
    {
        DebugLog.Marker("画布卸载");
        DebugLog.Changed -= OnDebugLogChanged;
        _diagnosticHeartbeatTimer.Stop();
        StopIndependentPenInput();
        ClearPointerHover();
        CancelActiveGesture();
        _touchpadRotation?.Dispose();
        _touchpadRotation = null;
        _compositionTouchpad?.Dispose();
        _compositionTouchpad = null;
        _antsTimer.Stop();
        _airbrushTimer.Stop();
        _toastTimer.Stop();
        StopFrameCallbacks();
        if (_isPanelAttached && _viewModel != null)
        {
            _viewModel.Session.DetachPanel();
            _isPanelAttached = false;
        }
    }

    private void OnActualThemeChanged(FrameworkElement sender, object args)
    {
        QueueViewportUpdate();
    }

    private void EnsurePanelAttached()
    {
        if (_isPanelAttached || _viewModel == null || !_viewModel.Session.IsNativeLoaded) return;
        if (SurfacePanel.ActualWidth < 1 || SurfacePanel.ActualHeight < 1) return;

        float scaleX = MathF.Max(1f, SurfacePanel.CompositionScaleX);
        float scaleY = MathF.Max(1f, SurfacePanel.CompositionScaleY);
        uint wPx = (uint)Math.Max(1, Math.Round(SurfacePanel.ActualWidth * scaleX));
        uint hPx = (uint)Math.Max(1, Math.Round(SurfacePanel.ActualHeight * scaleY));

        nint unk = SwapChainPanelInterop.GetSwapChainPanelUnknown(SurfacePanel);
        try
        {
            long startTicks = DebugLog.NowTicks();
            InkStatus st = _viewModel.Session.AttachPanel(unk, wPx, hPx, scaleX, scaleY);
            if (DebugLog.Enabled)
            {
                DebugLog.Trace("present", $"attach_panel 结果={st} 像素={wPx}x{hPx} 缩放={scaleX:0.00}x{scaleY:0.00} " +
                    $"耗时={DebugLog.MillisecondsSince(startTicks):0.000}ms");
            }
            if (st == InkStatus.Ok)
            {
                _isPanelAttached = true;
                QueueViewportUpdate();
            }
        }
        finally
        {
            if (unk != 0) Marshal.Release(unk);
        }
    }

    /// <summary>Current composition-tick mode; only the default is used in normal runs.</summary>
    public FrameLoopMode CurrentFrameLoopMode => _frameLoopMode;

    /// <summary>
    /// Switches the composition-tick mode from the diagnostics dialog. Unlike the
    /// default mode, the persistent modes keep <c>CompositionTarget.Rendering</c>
    /// attached so the compositor keeps producing frames even while the canvas is
    /// otherwise idle.
    /// </summary>
    public void SetFrameLoopMode(FrameLoopMode mode)
    {
        if (_frameLoopMode == mode) return;
        _frameLoopMode = mode;
        _persistentLogTicks = 0;
        _persistentFrames = 0;
        _persistentPresents = 0;
        _persistentMaxMs = 0;
        DebugLog.Marker($"帧循环模式 → {FrameLoopModeName(mode)}");
        ApplyFrameLoopMode();
    }

    private static string FrameLoopModeName(FrameLoopMode mode) => mode switch
    {
        FrameLoopMode.KeepHooked => "保持帧回调（仍只在脏时呈现）",
        FrameLoopMode.ForcePresent => "保持帧回调并强制出帧",
        _ => "按需渲染（默认）",
    };

    /// <summary>Hooks or unhooks the composition tick so it matches the selected mode.</summary>
    private void ApplyFrameLoopMode()
    {
        DebugLog.SampleRapidFrameTraces = _frameLoopMode != FrameLoopMode.OnDemand;
        if (_frameLoopMode == FrameLoopMode.OnDemand)
        {
            StopFrameCallbacks();
            return;
        }
        if (_isRenderingHooked || !IsLoaded || !_isPanelAttached ||
            _viewModel is not { IsGalleryVisible: false }) return;
        CompositionTarget.Rendering += OnCompositionTargetRendering;
        _isRenderingHooked = true;
        DebugLog.Trace("frame", $"挂接 CompositionTarget.Rendering（{FrameLoopModeName(_frameLoopMode)}）");
    }

    private void RequestFrame()
    {
        if (_isRenderingHooked || !IsLoaded || !_isPanelAttached ||
            _viewModel is not { IsGalleryVisible: false } viewModel ||
            (!_viewportUpdatePending && !viewModel.Session.IsPresentDirty()))
        {
            if (DebugLog.Enabled)
            {
                DebugLog.Trace("frame", $"跳过帧请求 hooked={_isRenderingHooked} loaded={IsLoaded} " +
                    $"attached={_isPanelAttached} gallery={_viewModel?.IsGalleryVisible} " +
                    $"viewportPending={_viewportUpdatePending} dirty={_viewModel?.Session.IsPresentDirty()}");
            }
            return;
        }
        CompositionTarget.Rendering += OnCompositionTargetRendering;
        _isRenderingHooked = true;
        DebugLog.Trace("frame", "挂接 CompositionTarget.Rendering");
    }

    private void StopFrameCallbacks()
    {
        if (!_isRenderingHooked) return;
        CompositionTarget.Rendering -= OnCompositionTargetRendering;
        _isRenderingHooked = false;
        DebugLog.Trace("frame", "解除 CompositionTarget.Rendering");
    }

    private long _lastFrameTicks;
    private long _frameCount;

    private void OnCompositionTargetRendering(object? sender, object e)
    {
        DebugLog.Heartbeat("frame");
        long startTicks = DebugLog.Enabled ? DebugLog.NowTicks() : 0;
        bool persistent = _frameLoopMode != FrameLoopMode.OnDemand;
        bool viewportSubmitted = false;
        bool dirtyBefore = false;
        bool presented = false;

        if (_isPanelAttached && _viewModel is { IsGalleryVisible: false } viewModel)
        {
            viewportSubmitted = _viewportUpdatePending;
            if (_viewportUpdatePending)
            {
                _viewportUpdatePending = false;
                SubmitViewport(viewModel);
            }

            var session = viewModel.Session;
            dirtyBefore = session.IsPresentDirty();
            if (persistent && !dirtyBefore && _frameLoopMode == FrameLoopMode.ForcePresent)
            {
                // Force a present even when nothing changed, to mirror a canvas that
                // renders every composition tick.
                session.MarkPresentDirty();
                dirtyBefore = true;
            }
            if (dirtyBefore && session.RenderIfDirty(out presented) == InkStatus.Ok)
            {
                if (presented && !_penStartRequested) StartIndependentPenInput();
                if (session.IsPresentDirty()) // DXGI is busy; retry on the next composition tick.
                {
                    LogFrame(startTicks, viewportSubmitted, dirtyBefore, presented, retrying: true);
                    if (!persistent) StopFrameCallbacks();
                    return;
                }
            }
            if (_viewportUpdatePending)
            {
                LogFrame(startTicks, viewportSubmitted, dirtyBefore, presented, retrying: false);
                if (!persistent) StopFrameCallbacks();
                return;
            }
        }
        LogFrame(startTicks, viewportSubmitted, dirtyBefore, presented, retrying: false);
        if (!persistent) StopFrameCallbacks();
    }

    private void LogFrame(long startTicks, bool viewportSubmitted, bool dirtyBefore, bool presented, bool retrying)
    {
        if (!DebugLog.Enabled || startTicks == 0) return;
        double frameMs = DebugLog.MillisecondsSince(startTicks);
        if (_frameLoopMode != FrameLoopMode.OnDemand)
        {
            // Persistent modes tick at the display rate, so emit a one-second
            // summary instead of one line per tick.
            _persistentFrames++;
            if (presented) _persistentPresents++;
            if (frameMs > _persistentMaxMs) _persistentMaxMs = frameMs;
            long now = DebugLog.NowTicks();
            if (_persistentLogTicks == 0)
            {
                _persistentLogTicks = now;
                return;
            }
            double seconds = DebugLog.MillisecondsBetween(_persistentLogTicks, now) / 1000.0;
            if (seconds < 1.0) return;
            DebugLog.Trace("frame", $"[{FrameLoopModeName(_frameLoopMode)}] {_persistentFrames} 帧/{seconds:0.0}s " +
                $"呈现={_persistentPresents} 最大耗时={_persistentMaxMs:0.000}ms");
            _persistentFrames = 0;
            _persistentPresents = 0;
            _persistentMaxMs = 0;
            _persistentLogTicks = now;
            return;
        }
        double sinceLast = _lastFrameTicks == 0 ? 0 : DebugLog.MillisecondsSince(_lastFrameTicks);
        _lastFrameTicks = startTicks;
        _frameCount++;
        DebugLog.Trace("frame", $"#{_frameCount} 距上帧={sinceLast:0.000}ms 本帧耗时={frameMs:0.000}ms " +
            $"dirty={dirtyBefore} viewport={viewportSubmitted} presented={presented} retry={retrying}");
    }

    private void OnSurfaceSizeChanged(object sender, SizeChangedEventArgs e)
    {
        if (DebugLog.Enabled)
        {
            DebugLog.Trace("present", $"SurfacePanel 尺寸变化 {e.NewSize.Width:0.0}x{e.NewSize.Height:0.0} " +
                $"DPI 缩放={SurfacePanel.CompositionScaleX:0.00}x{SurfacePanel.CompositionScaleY:0.00} " +
                $"attached={_isPanelAttached}");
        }
        if (!_isPanelAttached)
        {
            EnsurePanelAttached();
        }
        else if (_viewModel != null && e.NewSize.Width >= 1 && e.NewSize.Height >= 1)
        {
            float sx = MathF.Max(1f, SurfacePanel.CompositionScaleX);
            float sy = MathF.Max(1f, SurfacePanel.CompositionScaleY);
            uint wPx = (uint)Math.Max(1, Math.Round(e.NewSize.Width * sx));
            uint hPx = (uint)Math.Max(1, Math.Round(e.NewSize.Height * sy));
            _viewModel.Session.ResizePresenter(wPx, hPx, sx, sy);
        }

        if (_lastViewportSize.Width > 0 && _lastViewportSize.Height > 0)
        {
            if (_isFitted)
            {
                FitToWindow();
            }
            else
            {
                _offset = new Point(
                    _offset.X + (e.NewSize.Width - _lastViewportSize.Width) * 0.5,
                    _offset.Y + (e.NewSize.Height - _lastViewportSize.Height) * 0.5);
                QueueViewportUpdate();
            }
        }
        else if (e.NewSize.Width > 1 && e.NewSize.Height > 1)
        {
            FitToWindow();
        }

        _lastViewportSize = e.NewSize;
    }

    private void OnCompositionScaleChanged(SwapChainPanel sender, object args)
    {
        if (DebugLog.Enabled)
        {
            DebugLog.Trace("present", $"CompositionScale 变化 {SurfacePanel.CompositionScaleX:0.00}x{SurfacePanel.CompositionScaleY:0.00} " +
                $"尺寸 {SurfacePanel.ActualWidth:0.0}x{SurfacePanel.ActualHeight:0.0}");
        }
        if (!_isPanelAttached || _viewModel == null) return;
        if (SurfacePanel.ActualWidth < 1 || SurfacePanel.ActualHeight < 1) return;
        float sx = MathF.Max(1f, SurfacePanel.CompositionScaleX);
        float sy = MathF.Max(1f, SurfacePanel.CompositionScaleY);
        uint wPx = (uint)Math.Max(1, Math.Round(SurfacePanel.ActualWidth * sx));
        uint hPx = (uint)Math.Max(1, Math.Round(SurfacePanel.ActualHeight * sy));
        _viewModel.Session.ResizePresenter(wPx, hPx, sx, sy);
        QueueViewportUpdate();
    }

    private void OnAntsTick(object? sender, object e)
    {
        if (_viewModel is not { HasSelection: true, IsGalleryVisible: false } || !_isWindowActive)
        {
            _antsTimer.Stop();
            return;
        }
        _antsPhase = (_antsPhase + 0.08f) % 1.0f;
        QueueViewportUpdate();
    }

    private void UpdateAntsTimer()
    {
        bool shouldAnimate = IsLoaded && _viewModel is { HasSelection: true, IsGalleryVisible: false } && _isWindowActive;
        if (shouldAnimate && !_antsTimer.IsEnabled) _antsTimer.Start();
        else if (!shouldAnimate && _antsTimer.IsEnabled) _antsTimer.Stop();
    }

    private void OnAirbrushTick(object? sender, object e)
    {
        if (_gesture != GestureState.Paint || _viewModel == null || !_hasLastPenSample ||
            _viewModel.ActiveTool != InkTool.Brush || _viewModel.BrushFamily != InkBrushFamily.Air)
        {
            _airbrushTimer.Stop();
            return;
        }
        double now = Environment.TickCount64 / 1000.0;
        double elapsed = Math.Clamp(now - _lastAirbrushSec, 0.005, 0.06);
        if (elapsed >= 1.0 / 55.0)
        {
            _lastAirbrushSec = now;
            var holdSample = _lastPenSample;
            holdSample.Timestamp = now;
            long startTicks = DebugLog.NowTicks();
            _viewModel.Session.AirbrushHold(in holdSample, elapsed);
            if (DebugLog.Enabled)
            {
                DebugLog.Trace("airbrush", $"hold 间隔={elapsed * 1000:0.0}ms 调用耗时={DebugLog.MillisecondsSince(startTicks):0.000}ms");
            }
            RequestFrame();
        }
    }

    // ── Camera & Coordinate Transforms (1:1 parity with macOS CanvasStage) ──
    private Point ViewCenter => new(SurfacePanel.ActualWidth * 0.5, SurfacePanel.ActualHeight * 0.5);

    private Point DocToView(Point doc)
    {
        double sx = _flippedH ? -1.0 : 1.0;
        double sy = _flippedV ? -1.0 : 1.0;
        double c = Math.Cos(_rotation) * _zoom;
        double s = Math.Sin(_rotation) * _zoom;
        double a = sx * c, b = sy * s, cc = -sx * s, d = sy * c;
        return new Point(a * doc.X + cc * doc.Y + _offset.X, b * doc.X + d * doc.Y + _offset.Y);
    }

    private Point ViewToDoc(Point view)
    {
        double sx = _flippedH ? -1.0 : 1.0;
        double sy = _flippedV ? -1.0 : 1.0;
        double c = Math.Cos(_rotation) * _zoom;
        double s = Math.Sin(_rotation) * _zoom;
        double a = sx * c, b = sy * s, cc = -sx * s, d = sy * c;
        double det = a * d - b * cc;
        if (Math.Abs(det) < 1e-10) return new Point(0, 0);
        double dx = view.X - _offset.X;
        double dy = view.Y - _offset.Y;
        return new Point((d * dx - cc * dy) / det, (-b * dx + a * dy) / det);
    }

    private void Reanchor(Point docPt, Point viewAnchor)
    {
        double sx = _flippedH ? -1.0 : 1.0;
        double sy = _flippedV ? -1.0 : 1.0;
        double c = Math.Cos(_rotation) * _zoom;
        double s = Math.Sin(_rotation) * _zoom;
        double mx = sx * c * docPt.X - sx * s * docPt.Y;
        double my = sy * s * docPt.X + sy * c * docPt.Y;
        _offset = new Point(viewAnchor.X - mx, viewAnchor.Y - my);
    }

    private static double NormalizeAngle(double a)
    {
        double r = a % (2.0 * Math.PI);
        if (r <= -Math.PI) r += 2.0 * Math.PI;
        if (r > Math.PI) r -= 2.0 * Math.PI;
        return Math.Abs(r) < 1e-6 ? 0.0 : r;
    }

    public void FitToWindow()
    {
        if (_viewModel == null || SurfacePanel.ActualWidth < 10 || SurfacePanel.ActualHeight < 10) return;
        const double pad = 24.0;
        double usableW = Math.Max(1.0, SurfacePanel.ActualWidth - pad * 2.0);
        double usableH = Math.Max(1.0, SurfacePanel.ActualHeight - pad * 2.0);
        double docW = Math.Max(1.0, _viewModel.DocumentWidth);
        double docH = Math.Max(1.0, _viewModel.DocumentHeight);
        double absCos = Math.Abs(Math.Cos(_rotation));
        double absSin = Math.Abs(Math.Sin(_rotation));
        double rotW = docW * absCos + docH * absSin;
        double rotH = docW * absSin + docH * absCos;
        _zoom = Math.Max(0.01, Math.Min(usableW / Math.Max(1.0, rotW), usableH / Math.Max(1.0, rotH)));
        Point center = new(pad + usableW * 0.5, pad + usableH * 0.5);
        Reanchor(new Point(docW * 0.5, docH * 0.5), center);
        _isFitted = true;
        QueueViewportUpdate();
    }

    public void SetPixelZoom(double pixelZoom)
    {
        double scale = Math.Max(1.0, SurfacePanel.CompositionScaleX);
        SetZoom(pixelZoom / scale);
    }

    public void SetZoom(double value, Point? anchor = null)
    {
        Point a = anchor ?? ViewCenter;
        Point docA = ViewToDoc(a);
        _zoom = Math.Clamp(value, 0.0125, 32.0);
        Reanchor(docA, a);
        _isFitted = false;
        QueueViewportUpdate();
    }

    public void FlipHorizontal(Point? anchor = null)
    {
        Point a = anchor ?? ViewCenter;
        Point docA = ViewToDoc(a);
        _flippedH = !_flippedH;
        Reanchor(docA, a);
        _isFitted = false;
        QueueViewportUpdate();
    }

    public void FlipVertical(Point? anchor = null)
    {
        Point a = anchor ?? ViewCenter;
        Point docA = ViewToDoc(a);
        _flippedV = !_flippedV;
        Reanchor(docA, a);
        _isFitted = false;
        QueueViewportUpdate();
    }

    public void RotateBy(double deltaScreenRadians) => SetScreenRotation(ScreenRotation + deltaScreenRadians);

    public void SetScreenRotation(double screenRadians)
    {
        Point a = ViewCenter;
        Point docA = ViewToDoc(a);
        _rotation = NormalizeAngle((_flippedH != _flippedV) ? -screenRadians : screenRadians);
        Reanchor(docA, a);
        _isFitted = false;
        QueueViewportUpdate();
    }

    public void ResetOrientation(Point? anchor = null)
    {
        Point a = anchor ?? ViewCenter;
        Point docA = ViewToDoc(a);
        _rotation = 0.0;
        _flippedH = false;
        _flippedV = false;
        Reanchor(docA, a);
        _isFitted = false;
        QueueViewportUpdate();
    }

    private void QueueViewportUpdate()
    {
        // Hit testing uses the camera fields immediately. Only presentation and its readouts wait for a frame.
        _viewportUpdatePending = true;
        RequestFrame();
    }

    private void SubmitViewport(StudioViewModel viewModel)
    {
        long submitTicks = DebugLog.NowTicks();
        bool isDark = ActualTheme == ElementTheme.Dark;
        var matte = isDark ? InkColor.FromHex(0x1F2022) : InkColor.FromHex(0xE5E6E8);
        var vp = new InkViewport
        {
            OffsetX = (float)_offset.X,
            OffsetY = (float)_offset.Y,
            Zoom = (float)_zoom,
            Rotation = (float)_rotation,
            DpiScaleX = MathF.Max(1f, SurfacePanel.CompositionScaleX),
            DpiScaleY = MathF.Max(1f, SurfacePanel.CompositionScaleY),
            MatteColor = matte,
            AntsPhase = _antsPhase,
            FlippedH = _flippedH ? (byte)1 : (byte)0,
            FlippedV = _flippedV ? (byte)1 : (byte)0,
            DarkMode = isDark ? (byte)1 : (byte)0,
        };
        viewModel.Session.SetViewport(in vp);
        viewModel.UpdateViewportMetrics(PixelZoom, ScreenRotation, _flippedH, _flippedV);
        RefreshTransformOverlay();
        RefreshCursorOverlay();
        if (DebugLog.Enabled)
        {
            DebugLog.Trace("present", $"SubmitViewport 耗时={DebugLog.MillisecondsSince(submitTicks):0.000}ms " +
                $"zoom={_zoom:0.000} offset={_offset.X:0.0},{_offset.Y:0.0} rotation={_rotation:0.000}");
        }
    }

    // ── Pointer, High-Frequency Windows Pen & Touch Input ───────────────────
    private (float TiltX, float TiltY) DocumentTilt(CanvasPoint props)
    {
        float rawX = MathF.Sin(props.XTilt * MathF.PI / 180f);
        float rawY = MathF.Sin(props.YTilt * MathF.PI / 180f);
        float sx = _flippedH ? -1f : 1f;
        float sy = _flippedV ? -1f : 1f;
        float c = (float)Math.Cos(_rotation);
        float s = (float)Math.Sin(_rotation);
        float a = sx * c, b = sy * s, cc = -sx * s, d = sy * c;
        return (a * rawX + b * rawY, cc * rawX + d * rawY);
    }

    private InkPenSample ToPenSample(CanvasPoint pt)
    {
        Point doc = ViewToDoc(pt.Position);
        bool isPen = pt.PointerDeviceType == PointerDeviceType.Pen;
        float pressure = isPen ? Math.Clamp(pt.Pressure, 0.001f, 1f) : 1f;
        var (tx, ty) = isPen ? DocumentTilt(pt) : (0f, 0f);
        float roll = isPen ? pt.Twist * MathF.PI / 180f : 0f;
        return new InkPenSample
        {
            X = (float)doc.X,
            Y = (float)doc.Y,
            Pressure = pressure,
            TiltX = tx,
            TiltY = ty,
            Roll = roll,
            Timestamp = pt.Timestamp / 1_000_000.0,
            IsEraser = (isPen && pt.IsEraser) ? (byte)1 : (byte)0,
        };
    }

    private bool IsDocPointInBounds(Point doc) =>
        _viewModel != null && doc.X >= 0 && doc.Y >= 0 && doc.X <= _viewModel.DocumentWidth && doc.Y <= _viewModel.DocumentHeight;

    private static bool IsKeyDown(VirtualKey key) =>
        InputKeyboardSource.GetKeyStateForCurrentThread(key).HasFlag(CoreVirtualKeyStates.Down);

    private static InkMaskOp CurrentMaskOp(VirtualKeyModifiers modifiers)
    {
        bool shift = modifiers.HasFlag(VirtualKeyModifiers.Shift);
        bool alt = modifiers.HasFlag(VirtualKeyModifiers.Menu);
        if (shift && alt) return InkMaskOp.Intersect;
        if (shift) return InkMaskOp.Add;
        if (alt) return InkMaskOp.Subtract;
        return InkMaskOp.Replace;
    }

    private void OnSurfacePointerEntered(object sender, PointerRoutedEventArgs e) =>
        HandlePointerEntered(new CanvasPointerEvent(SurfacePanel, e));

    private void HandlePointerEntered(CanvasPointerEvent e)
    {
        var point = e.Current;
        UpdatePointerHover(point);
        if (_gesture == GestureState.Idle) UpdateHoverTipDirection();
        RefreshCursorOverlay();
    }

    private void OnSurfacePointerPressed(object sender, PointerRoutedEventArgs e) =>
        HandlePointerPressed(new CanvasPointerEvent(SurfacePanel, e));

    private void HandlePointerPressed(CanvasPointerEvent e)
    {
        DebugLog.Heartbeat("press");
        using var pressScope = DebugLog.Measure("input", "HandlePointerPressed");
        _compositionTouchpad?.StopInertia();
        _touchpadRotation?.Reset();
        if (_viewModel == null || _gesture != GestureState.Idle) return;
        Focus(FocusState.Programmatic);

        var pt = e.Current;
        Point view = pt.Position;
        Point doc = ViewToDoc(view);
        UpdatePointerHover(pt);
        RefreshCursorOverlay();
        _pressView = view;
        _panStartOffset = _offset;
        if (DebugLog.Enabled)
        {
            DebugLog.Trace("input", $"press id={pt.PointerId} device={pt.PointerDeviceType} tool={_viewModel.ActiveTool} " +
                $"view={view.X:0.0},{view.Y:0.0} doc={doc.X:0.0},{doc.Y:0.0} pressure={pt.Pressure:0.000} " +
                $"delay={(e.ReceivedTicks == 0 ? 0 : DebugLog.MillisecondsSince(e.ReceivedTicks)):0.000}ms");
        }

        // Middle mouse button always pans
        if (pt.IsMiddleButtonPressed)
        {
            StartPan(e, pt.PointerId);
            return;
        }

        if (!pt.IsLeftButtonPressed && pt.PointerDeviceType == PointerDeviceType.Mouse)
        {
            return;
        }

        bool altDown = e.Modifiers.HasFlag(VirtualKeyModifiers.Menu);
        bool shiftDown = e.Modifiers.HasFlag(VirtualKeyModifiers.Shift);

        if (_rotateKeyHeld || (_spaceHeld && altDown))
        {
            _gesture = GestureState.Rotate;
            _activePointerId = pt.PointerId;
            e.Capture();
            _rotateStartScreen = ScreenRotation;
            _rotateStartPointerAngle = RotationAngleAt(view);
            RefreshCursorOverlay();
            ShowTransientHud($"{(int)Math.Round(ScreenRotation * 180.0 / Math.PI)}°", view);
            e.MarkHandled();
            return;
        }

        InkTool tool = _viewModel.ActiveTool;
        if (_spaceHeld || tool == InkTool.Hand)
        {
            StartPan(e, pt.PointerId);
            return;
        }

        if (tool == InkTool.Zoom)
        {
            SetZoom(_zoom * (altDown ? 0.8 : 1.25), view);
            e.MarkHandled();
            return;
        }

        if (tool is InkTool.Transform or InkTool.Move)
        {
            if (!_viewModel.HasFloatingTransform)
            {
                if (!_viewModel.Session.BeginTransform(out _transformSourceBounds)) return;
                _viewModel.SyncFromEngine();
            }
            if (!_viewModel.Session.TryGetTransformState(out var corners, out _transformSourceBounds, out _transformStartMatrix))
            {
                return;
            }
            _transformHandleIndex = -1;
            if (tool == InkTool.Transform)
            {
                Point[] handles = ComputeTransformHandles(corners);
                double bestDist = 14.0;
                for (int i = 0; i < handles.Length; i++)
                {
                    double d = double.Hypot(handles[i].X - view.X, handles[i].Y - view.Y);
                    if (d < bestDist)
                    {
                        bestDist = d;
                        _transformHandleIndex = i;
                    }
                }
            }
            _gesture = GestureState.Transform;
            _activePointerId = pt.PointerId;
            e.Capture();
            e.MarkHandled();
            return;
        }

        if (!IsDocPointInBounds(doc)) return;

        // Eyedropper (I or Alt+click with painting tools)
        if (tool == InkTool.Picker || (altDown && tool is InkTool.Brush or InkTool.Eraser or InkTool.Smudge or InkTool.Willow))
        {
            _gesture = GestureState.Pick;
            _activePointerId = pt.PointerId;
            e.Capture();
            _pickPreviousColor = _viewModel.ForegroundColor;
            RefreshCursorOverlay();
            SampleColorAt(doc, view);
            e.MarkHandled();
            return;
        }

        // Willow
        if (tool == InkTool.Willow)
        {
            bool eraserEnd = pt.PointerDeviceType == PointerDeviceType.Pen && pt.IsEraser;
            InkWillowMode mode = eraserEnd ? InkWillowMode.Erase : _viewModel.WillowMode;
            if (_viewModel.Session.BeginWillow((float)doc.X, (float)doc.Y, (float)_zoom, mode, _viewModel.WillowOpacity, _viewModel.PigmentMixing) == InkStatus.Ok)
            {
                RequestFrame();
                _gesture = GestureState.Willow;
                _activePointerId = pt.PointerId;
                e.Capture();
                _willowDocPoints.Clear();
                _willowDocPoints.Add(doc);
                UpdateWillowOverlay();
            }
            e.MarkHandled();
            return;
        }

        // Lasso
        if (tool == InkTool.Lasso)
        {
            _gesture = GestureState.Lasso;
            _activePointerId = pt.PointerId;
            e.Capture();
            _lassoMaskOp = CurrentMaskOp(e.Modifiers);
            _lassoDocPoints.Clear();
            _lassoDocPoints.Add(doc);
            UpdateLassoOverlay();
            e.MarkHandled();
            return;
        }

        // Magic Wand (click + drag horizontally for live tolerance)
        if (tool == InkTool.Wand)
        {
            CancelWand();
            var opts = _viewModel.BuildNativeWandOptions();
            var handle = _viewModel.Session.BeginWandDrag(new InkPoint((float)doc.X, (float)doc.Y), in opts, CurrentMaskOp(e.Modifiers));
            if (handle == null) return;
            _wand = new WandGesture(handle, opts.Tolerance);
            _gesture = GestureState.Wand;
            _activePointerId = pt.PointerId;
            e.Capture();
            UpdateWandPreview(_wand);
            e.MarkHandled();
            return;
        }

        // Bucket Fill
        if (tool == InkTool.Bucket)
        {
            var opts = _viewModel.BuildNativeBucketOptions();
            _viewModel.Session.BucketFill((float)doc.X, (float)doc.Y, _viewModel.ForegroundColor, in opts);
            _viewModel.SyncFromEngine();
            e.MarkHandled();
            return;
        }

        // Gradient drag
        if (tool == InkTool.Gradient)
        {
            _gesture = GestureState.Gradient;
            _activePointerId = pt.PointerId;
            e.Capture();
            _gradientStartDoc = doc;
            _gradientEndDoc = doc;
            UpdateGradientOverlay();
            e.MarkHandled();
            return;
        }

        // Brush / Eraser / Smudge stroke
        InkTool strokeTool = (pt.PointerDeviceType == PointerDeviceType.Pen && pt.IsEraser) ? InkTool.Eraser : tool;
        _viewModel.ApplyActiveBrushToEngine();
        if (_viewModel.Session.BeginStroke(strokeTool, 0) == InkStatus.Ok)
        {
            _gesture = GestureState.Paint;
            _strokeTool = strokeTool;
            _lastStrokeAngle = 0;
            _activePointerId = pt.PointerId;
            e.Capture();
            PushIntermediatePenSamples(e);
            RefreshCursorOverlay();
            _lastAirbrushSec = Environment.TickCount64 / 1000.0;
            if (strokeTool == InkTool.Brush && _viewModel.BrushFamily == InkBrushFamily.Air)
            {
                _airbrushTimer.Start();
            }
        }
        e.MarkHandled();
    }

    private void StartPan(CanvasPointerEvent e, uint pointerId)
    {
        _gesture = GestureState.Pan;
        _activePointerId = pointerId;
        e.Capture();
        RefreshCursorOverlay();
        e.MarkHandled();
    }

    private void OnSurfacePointerMoved(object sender, PointerRoutedEventArgs e) =>
        HandlePointerMoved(new CanvasPointerEvent(SurfacePanel, e));

    private void HandlePointerMoved(CanvasPointerEvent e)
    {
        DebugLog.Heartbeat("move");
        using var moveScope = DebugLog.Measure("input", "HandlePointerMoved");
        if (_viewModel == null) return;
        var pt = e.Current;
        Point view = pt.Position;
        Point doc = ViewToDoc(view);
        UpdatePointerHover(pt);
        if (DebugLog.Enabled)
        {
            DebugLog.Trace("input", $"move id={pt.PointerId} gesture={_gesture} doc={doc.X:0.0},{doc.Y:0.0} " +
                $"pressure={pt.Pressure:0.000} contact={pt.IsInContact} " +
                $"delay={(e.ReceivedTicks == 0 ? 0 : DebugLog.MillisecondsSince(e.ReceivedTicks)):0.000}ms");
        }

        if (_gesture == GestureState.Idle || _activePointerId != pt.PointerId)
        {
            if (_gesture == GestureState.Idle)
            {
                UpdateHoverTipDirection();
            }
            RefreshCursorOverlay();
            return;
        }

        switch (_gesture)
        {
            case GestureState.Paint:
                PushIntermediatePenSamples(e);
                RefreshCursorOverlay();
                break;

            case GestureState.Pan:
                _isFitted = false;
                _offset = new Point(_panStartOffset.X + view.X - _pressView.X, _panStartOffset.Y + view.Y - _pressView.Y);
                QueueViewportUpdate();
                break;

            case GestureState.Rotate:
                if (RotationAngleAt(view) is { } curAngle)
                {
                    double startA = _rotateStartPointerAngle ?? curAngle;
                    _rotateStartPointerAngle = startA;
                    double nextScreen = _rotateStartScreen + (curAngle - startA);
                    if (e.Modifiers.HasFlag(VirtualKeyModifiers.Shift))
                    {
                        nextScreen = Math.Round(nextScreen / (Math.PI / 12.0)) * (Math.PI / 12.0);
                    }
                    SetScreenRotation(nextScreen);
                    ShowTransientHud($"{(int)Math.Round(ScreenRotation * 180.0 / Math.PI)}°", view);
                }
                break;

            case GestureState.Pick:
                SampleColorAt(doc, view);
                break;

            case GestureState.Willow:
                PushIntermediateWillowPoints(e);
                UpdateWillowOverlay();
                break;

            case GestureState.Lasso:
                if (_lassoDocPoints.Count == 0 ||
                    double.Hypot(doc.X - _lassoDocPoints[^1].X, doc.Y - _lassoDocPoints[^1].Y) * _zoom >= 1.5)
                {
                    _lassoDocPoints.Add(doc);
                    UpdateLassoOverlay();
                }
                break;

            case GestureState.Gradient:
                _gradientEndDoc = ConstrainGradientEnd(doc, _gradientStartDoc, e.Modifiers.HasFlag(VirtualKeyModifiers.Shift));
                UpdateGradientOverlay();
                break;

            case GestureState.Transform:
                DragTransform(doc, e.Modifiers.HasFlag(VirtualKeyModifiers.Shift), e.Modifiers.HasFlag(VirtualKeyModifiers.Menu));
                RequestFrame();
                break;

            case GestureState.Wand:
                if (_wand is { } wand)
                {
                    UpdateWandTolerance(wand, view);
                    UpdateWandPreview(wand);
                }
                break;
        }
        e.MarkHandled();
    }

    private void OnSurfacePointerReleased(object sender, PointerRoutedEventArgs e) =>
        HandlePointerReleased(new CanvasPointerEvent(SurfacePanel, e));

    private void HandlePointerReleased(CanvasPointerEvent e)
    {
        DebugLog.Heartbeat("release");
        using var releaseScope = DebugLog.Measure("input", "HandlePointerReleased");
        if (_viewModel == null) return;
        var pt = e.Current;
        if (_activePointerId != pt.PointerId) return;
        UpdatePointerHover(pt);

        Point view = pt.Position;
        Point doc = ViewToDoc(view);
        if (DebugLog.Enabled)
        {
            DebugLog.Trace("input", $"release id={pt.PointerId} gesture={_gesture} doc={doc.X:0.0},{doc.Y:0.0} " +
                $"delay={(e.ReceivedTicks == 0 ? 0 : DebugLog.MillisecondsSince(e.ReceivedTicks)):0.000}ms");
        }

        switch (_gesture)
        {
            case GestureState.Paint:
                _airbrushTimer.Stop();
                PushIntermediatePenSamples(e);
                _viewModel.Session.EndStroke();
                _viewModel.SyncFromEngine();
                break;

            case GestureState.Willow:
                PushIntermediateWillowPoints(e);
                _viewModel.Session.FinishWillow();
                _willowDocPoints.Clear();
                _overlay.UpdateWillowPolygon(null);
                _viewModel.SyncFromEngine();
                break;

            case GestureState.Lasso:
                _lassoDocPoints.Add(doc);
                if (_lassoDocPoints.Count >= 3)
                {
                    InkPoint[] pts = new InkPoint[_lassoDocPoints.Count];
                    for (int i = 0; i < _lassoDocPoints.Count; i++)
                    {
                        pts[i] = new InkPoint((float)_lassoDocPoints[i].X, (float)_lassoDocPoints[i].Y);
                    }
                    _viewModel.Session.SelectionLasso(pts, _lassoMaskOp);
                    _viewModel.SyncFromEngine();
                }
                _lassoDocPoints.Clear();
                _overlay.UpdateLassoPolygon(null);
                break;

            case GestureState.Gradient:
                _gradientEndDoc = ConstrainGradientEnd(doc, _gradientStartDoc, e.Modifiers.HasFlag(VirtualKeyModifiers.Shift));
                if (double.Hypot(_gradientEndDoc.X - _gradientStartDoc.X, _gradientEndDoc.Y - _gradientStartDoc.Y) * _zoom >= 2.0)
                {
                    var stops = _viewModel.GetNativeGradientStops();
                    _viewModel.Session.ApplyGradient(
                        stops,
                        _viewModel.GradientReversed,
                        _viewModel.GradientShape,
                        new InkPoint((float)_gradientStartDoc.X, (float)_gradientStartDoc.Y),
                        new InkPoint((float)_gradientEndDoc.X, (float)_gradientEndDoc.Y),
                        _viewModel.GradientOpacity);
                    _viewModel.SyncFromEngine();
                }
                _overlay.UpdateGradientGuide(null, null, _viewModel.GradientShape, default, default);
                break;

            case GestureState.Pick:
                SampleColorAt(doc, view);
                _viewModel.RememberCurrentColor();
                _pickPreviousColor = null;
                _overlay.HideEyedropper();
                break;

            case GestureState.Transform:
                if (_viewModel.ActiveTool == InkTool.Move)
                {
                    _viewModel.ApplyTransform();
                }
                break;

            case GestureState.Wand:
                if (_wand is { } wand)
                {
                    UpdateWandTolerance(wand, view);
                    wand.Finished = true;
                    UpdateWandPreview(wand);
                }
                HideTransientHud();
                break;

            case GestureState.Rotate:
                HideTransientHud();
                break;
        }

        _gesture = GestureState.Idle;
        _activePointerId = null;
        _hasLastPenSample = false;
        e.Release();
        UpdateHoverTipDirection();
        RefreshCursorOverlay();
        e.MarkHandled();
    }

    private void OnSurfacePointerCanceled(object sender, PointerRoutedEventArgs e)
    {
        if (_hoverPoint?.PointerId == e.Pointer.PointerId) ClearPointerHover();
        if (_activePointerId == e.Pointer.PointerId) CancelActiveGesture();
    }
    private void OnSurfacePointerCaptureLost(object sender, PointerRoutedEventArgs e)
    {
        if (_activePointerId != e.Pointer.PointerId) return;
        if (_hoverPoint?.PointerId == e.Pointer.PointerId) ClearPointerHover();
        CancelActiveGesture();
    }

    private void OnSurfacePointerExited(object sender, PointerRoutedEventArgs e)
    {
        if (_hoverPoint?.PointerId == e.Pointer.PointerId) ClearPointerHover();
    }

    private void OnSurfacePointerWheelChanged(object sender, PointerRoutedEventArgs e)
    {
        PointerPoint pt = e.GetCurrentPoint(SurfacePanel);
        UpdatePointerHover(CanvasPoint.Read(pt));
        if (_gesture == GestureState.Idle) UpdateHoverTipDirection();
        RefreshCursorOverlay();
        int delta = pt.Properties.MouseWheelDelta;
        if (delta == 0) return;

        bool ctrl = IsKeyDown(VirtualKey.Control);
        bool alt = IsKeyDown(VirtualKey.Menu);
        bool shift = IsKeyDown(VirtualKey.Shift);

        if (ctrl || alt || !pt.Properties.IsHorizontalMouseWheel)
        {
            if (ctrl || alt)
            {
                double factor = Math.Exp(Math.Clamp(delta / 120.0 * 0.16, -0.7, 0.7));
                SetZoom(_zoom * factor, pt.Position);
            }
            else if (shift)
            {
                _offset = new Point(_offset.X + delta * 0.4, _offset.Y);
                _isFitted = false;
                QueueViewportUpdate();
            }
            else
            {
                // Standard wheel zooms smoothly in painting mode (Photoshop/Clip Studio/InkStone desktop feel)
                double factor = Math.Exp(Math.Clamp(delta / 120.0 * 0.14, -0.7, 0.7));
                SetZoom(_zoom * factor, pt.Position);
            }
            e.Handled = true;
        }
    }

    private void OnManipulationDelta(object sender, ManipulationDeltaRoutedEventArgs e)
    {
        if (e.PointerDeviceType != PointerDeviceType.Touch) return;
        Point center = e.Position;
        var before = new Point(center.X - e.Delta.Translation.X, center.Y - e.Delta.Translation.Y);
        ApplyCameraGesture(before, center, e.Delta.Scale, e.Delta.Rotation * Math.PI / 180.0);
        e.Handled = true;
    }

    private void ApplyCameraGesture(Point before, Point after, double scale, double screenRotation)
    {
        if (before == after && scale == 1 && screenRotation == 0) return;
        Point doc = ViewToDoc(before);
        _zoom = Math.Clamp(_zoom * scale, 0.0125, 32.0);
        Reanchor(doc, after);
        if (screenRotation != 0)
        {
            // Pan and pinch follow the fingers. A twist turns around the visible canvas center.
            RotateBy(screenRotation);
            return;
        }
        _isFitted = false;
        QueueViewportUpdate();
    }

    private void PushIntermediatePenSamples(CanvasPointerEvent e)
    {
        if (_viewModel == null) return;
        var raw = e.GetHistory();
        int capacity = raw.Length + 1;
        Span<InkPenSample> buffer = capacity <= 65 ? stackalloc InkPenSample[capacity] : new InkPenSample[capacity];
        int written = 0;
        foreach (var point in e.ContactHistory(raw))
        {
            var sample = ToPenSample(point);
            if (_hasLastPenSample && sample.Timestamp < _lastPenSample.Timestamp) continue;
            buffer[written++] = sample;
        }
        if (written == 0) return;
        var batch = buffer[..written];
        _lastPenSample = batch[^1];
        _hasLastPenSample = true;
        long pushTicks = DebugLog.NowTicks();
        _viewModel.Session.PushStrokeSamples(batch, out _lastStrokeAngle);
        if (DebugLog.Enabled)
        {
            DebugLog.Trace("stroke", $"raw={raw.Length} 推送={written} " +
                $"ts={batch[0].Timestamp:0.000}..{batch[^1].Timestamp:0.000} " +
                $"push 耗时={DebugLog.MillisecondsSince(pushTicks):0.000}ms");
        }
        var profile = _viewModel.BrushProfile;
        _viewModel.LiveTipDirectionRadians = _viewModel.ActiveTool == InkTool.Brush &&
            profile.IsFollowDirection && _lastPenSample.IsEraser == 0
            ? OverlayRenderer.ComputeTiltDirection(profile, _viewModel.BrushFamily, _lastPenSample.TiltX, _lastPenSample.TiltY) ?? _lastStrokeAngle
            : null;
        RequestFrame();
    }

    private void PushIntermediateWillowPoints(CanvasPointerEvent e)
    {
        if (_viewModel == null) return;
        var raw = e.GetHistory();
        int capacity = raw.Length + 1;
        Span<InkPoint> points = capacity <= 65 ? stackalloc InkPoint[capacity] : new InkPoint[capacity];
        int written = 0;
        foreach (var point in e.ContactHistory(raw))
        {
            Point doc = ViewToDoc(point.Position);
            _willowDocPoints.Add(doc);
            points[written++] = new InkPoint((float)doc.X, (float)doc.Y);
        }
        if (written == 0) return;
        _viewModel.Session.AppendWillow(points[..written]);
        RequestFrame();
    }

    private void UpdateWandTolerance(WandGesture wand, Point view)
    {
        if (!wand.Dragged && double.Hypot(view.X - _pressView.X, view.Y - _pressView.Y) < 4) return;
        wand.Dragged = true;
        wand.Tolerance = Math.Clamp(wand.InitialTolerance + (int)Math.Round((view.X - _pressView.X) / 2.2), 0, 255);
        _viewModel!.WandTolerance = wand.Tolerance;
        ShowTransientHud($"容差 {wand.Tolerance}", view);
    }

    private async void UpdateWandPreview(WandGesture wand)
    {
        if (wand.Computing || (wand.ComputedTolerance == wand.Tolerance && !wand.Finished)) return;
        wand.Computing = true;
        await _wandWorker.WaitAsync();
        try
        {
            while (_wand == wand && _viewModel is { } vm)
            {
                int tolerance = wand.Tolerance;
                if (wand.ComputedTolerance != tolerance)
                {
                    var status = await Task.Run(() => InkStoneNative.inkstone_wand_drag_compute(wand.Handle, tolerance));
                    if (_wand != wand) return;
                    if (status != InkStatus.Ok)
                        throw new InvalidOperationException($"魔棒选区计算失败（{status}）");
                    wand.ComputedTolerance = tolerance;
                }
                bool latest = tolerance == wand.Tolerance;
                bool commit = latest && wand.Finished;
                if (latest || !wand.Finished)
                {
                    // The native preview only affects the marching ants. History changes on commit.
                    var status = vm.Session.ShowWandResult(wand.Handle, commit);
                    if (status != InkStatus.Ok)
                    {
                        CancelWand();
                        return;
                    }
                    if (commit)
                    {
                        _wand = null;
                        vm.SyncFromEngine();
                    }
                    RequestFrame();
                }
                if (latest) return;
            }
        }
        catch (Exception ex)
        {
            if (_wand == wand)
            {
                CancelWand();
                ShowToast(ex.Message);
            }
        }
        finally
        {
            wand.Computing = false;
            if (_wand != wand) wand.Handle.Dispose();
            _wandWorker.Release();
        }
    }

    private void CancelWand()
    {
        if (_wand is not { } wand) return;
        _wand = null;
        _viewModel?.Session.CancelWandPreview();
        if (!wand.Computing) wand.Handle.Dispose();
        HideTransientHud();
        RequestFrame();
    }

    public void CancelActiveGesture()
    {
        CancelWand();
        _airbrushTimer.Stop();
        if (_viewModel != null)
        {
            if (_gesture == GestureState.Paint)
            {
                _viewModel.Session.CancelStroke();
                _viewModel.SyncFromEngine();
            }
            else if (_gesture == GestureState.Willow)
            {
                _viewModel.Session.CancelWillow();
                RequestFrame();
            }
            else if (_gesture == GestureState.Rotate) SetScreenRotation(_rotateStartScreen);
        }
        _gesture = GestureState.Idle;
        _activePointerId = null;
        _hasLastPenSample = false;
        if (_viewModel != null) _viewModel.LiveTipDirectionRadians = null;
        _willowDocPoints.Clear();
        _lassoDocPoints.Clear();
        _pickPreviousColor = null;
        _overlay.HideEyedropper();
        _overlay.UpdateWillowPolygon(null);
        _overlay.UpdateLassoPolygon(null);
        _overlay.UpdateGradientGuide(null, null, InkGradientOp.Linear, default, default);
        HideTransientHud();
        SurfacePanel.ReleasePointerCaptures();
        RefreshCursorOverlay();
    }

    // ── Keyboard Shortcut Modifiers (called from MainWindow / StudioView) ───
    public void OnModifierKeyDown(VirtualKey key)
    {
        if (key == VirtualKey.Space) { _spaceHeld = true; RefreshCursorOverlay(); }
        else if (key == VirtualKey.R) { _rotateKeyHeld = true; RefreshCursorOverlay(); }
        else if (key == VirtualKey.Menu) { _altHeld = true; RefreshCursorOverlay(); }
    }

    public void OnModifierKeyUp(VirtualKey key)
    {
        if (key == VirtualKey.Space) { _spaceHeld = false; RefreshCursorOverlay(); }
        else if (key == VirtualKey.R) { _rotateKeyHeld = false; RefreshCursorOverlay(); }
        else if (key == VirtualKey.Menu) { _altHeld = false; RefreshCursorOverlay(); }
    }

    public bool HandleEscapeKey()
    {
        if (_gesture != GestureState.Idle || _wand != null)
        {
            CancelActiveGesture();
            return true;
        }
        if (_viewModel == null) return false;
        if (_viewModel.HasFloatingTransform)
        {
            _viewModel.CancelTransform();
            return true;
        }
        if (_viewModel.HasSelection)
        {
            _viewModel.ClearSelection();
            return true;
        }
        return false;
    }

    public bool HandleArrowNudge(VirtualKey key, bool shift)
    {
        if (_viewModel == null || _viewModel.ActiveTool is not (InkTool.Move or InkTool.Transform)) return false;
        if (!_viewModel.HasFloatingTransform)
        {
            if (!_viewModel.Session.BeginTransform(out _)) return false;
            _viewModel.SyncFromEngine();
        }
        if (!_viewModel.Session.TryGetTransformState(out _, out _, out var mat)) return false;
        float step = shift ? 10f : 1f;
        var delta = key switch
        {
            VirtualKey.Left => InkAffineTransform.Translation(-step, 0f),
            VirtualKey.Right => InkAffineTransform.Translation(step, 0f),
            VirtualKey.Up => InkAffineTransform.Translation(0f, -step),
            VirtualKey.Down => InkAffineTransform.Translation(0f, step),
            _ => InkAffineTransform.Identity,
        };
        _viewModel.Session.SetTransformMatrix(mat.Concat(delta));
        RequestFrame();
        if (_viewModel.ActiveTool == InkTool.Move)
        {
            _viewModel.ApplyTransform();
        }
        else
        {
            RefreshTransformOverlay();
        }
        return true;
    }

    // ── Transform & Overlay Helpers ──────────────────────────────────────────
    private Point[] ComputeTransformHandles(InkPoint[] corners)
    {
        Point[] c = new Point[4];
        for (int i = 0; i < 4; i++) c[i] = DocToView(new Point(corners[i].X, corners[i].Y));
        static Point Mid(Point a, Point b) => new((a.X + b.X) * 0.5, (a.Y + b.Y) * 0.5);
        Point top = Mid(c[0], c[1]);
        Point center = Mid(c[0], c[2]);
        double len = Math.Max(0.1, double.Hypot(top.X - center.X, top.Y - center.Y));
        return
        [
            c[0], top, c[1], Mid(c[1], c[2]), c[2], Mid(c[2], c[3]), c[3], Mid(c[3], c[0]),
            new Point(top.X + (top.X - center.X) / len * 25.0, top.Y + (top.Y - center.Y) / len * 25.0),
        ];
    }

    private void DragTransform(Point pDoc, bool shift, bool skew)
    {
        if (_viewModel == null) return;
        Point initial = ViewToDoc(_pressView);
        var b = _transformSourceBounds;
        InkPoint bCenter = _transformStartMatrix.TransformPoint(new InkPoint(b.X + b.Width * 0.5f, b.Y + b.Height * 0.5f));

        if (_transformHandleIndex < 0)
        {
            var mat = _transformStartMatrix.Concat(InkAffineTransform.Translation((float)(pDoc.X - initial.X), (float)(pDoc.Y - initial.Y)));
            _viewModel.Session.SetTransformMatrix(mat);
            RefreshTransformOverlay();
            return;
        }

        if (_transformHandleIndex == 8)
        {
            float angle = MathF.Atan2((float)pDoc.Y - bCenter.Y, (float)pDoc.X - bCenter.X)
                        - MathF.Atan2((float)initial.Y - bCenter.Y, (float)initial.X - bCenter.X);
            if (shift) angle = MathF.Round(angle / (MathF.PI / 12f)) * (MathF.PI / 12f);
            var rot = InkAffineTransform.Translation(-bCenter.X, -bCenter.Y)
                .Concat(InkAffineTransform.Rotation(angle))
                .Concat(InkAffineTransform.Translation(bCenter.X, bCenter.Y));
            _viewModel.Session.SetTransformMatrix(_transformStartMatrix.Concat(rot));
            RefreshTransformOverlay();
            return;
        }

        float[] nxArr = [0f, 0.5f, 1f, 1f, 1f, 0.5f, 0f, 0f];
        float[] nyArr = [0f, 0f, 0f, 0.5f, 1f, 1f, 1f, 0.5f];
        float nx = nxArr[_transformHandleIndex];
        float ny = nyArr[_transformHandleIndex];
        InkPoint anchor = new(b.X + b.Width * (1f - nx), b.Y + b.Height * (1f - ny));
        InkAffineTransform inv = _transformStartMatrix.Invert();
        InkPoint a = inv.TransformPoint(new InkPoint((float)initial.X, (float)initial.Y));
        InkPoint d = inv.TransformPoint(new InkPoint((float)pDoc.X, (float)pDoc.Y));

        if (skew && (nx == 0.5f || ny == 0.5f))
        {
            InkAffineTransform shear = nx == 0.5f
                ? new InkAffineTransform { A = 1f, B = 0f, C = (d.X - a.X) / MathF.Max(1e-4f, MathF.Abs(a.Y - anchor.Y)) * MathF.Sign(a.Y - anchor.Y), D = 1f }
                : new InkAffineTransform { A = 1f, B = (d.Y - a.Y) / MathF.Max(1e-4f, MathF.Abs(a.X - anchor.X)) * MathF.Sign(a.X - anchor.X), C = 0f, D = 1f };
            if (!float.IsFinite(shear.B) || !float.IsFinite(shear.C)) return;
            var t = InkAffineTransform.Translation(-anchor.X, -anchor.Y)
                .Concat(shear)
                .Concat(InkAffineTransform.Translation(anchor.X, anchor.Y));
            _viewModel.Session.SetTransformMatrix(t.Concat(_transformStartMatrix));
            RefreshTransformOverlay();
            return;
        }

        float sx = nx == 0.5f ? 1f : (d.X - anchor.X) / (a.X - anchor.X);
        float sy = ny == 0.5f ? 1f : (d.Y - anchor.Y) / (a.Y - anchor.Y);
        if (shift && nx != 0.5f && ny != 0.5f)
        {
            float m = MathF.Max(MathF.Abs(sx), MathF.Abs(sy));
            sx = sx < 0 ? -m : m;
            sy = sy < 0 ? -m : m;
        }
        if (!float.IsFinite(sx) || !float.IsFinite(sy) || MathF.Abs(sx) < 0.005f || MathF.Abs(sy) < 0.005f) return;
        var scaled = InkAffineTransform.Translation(-anchor.X, -anchor.Y)
            .Concat(InkAffineTransform.Scale(sx, sy))
            .Concat(InkAffineTransform.Translation(anchor.X, anchor.Y));
        _viewModel.Session.SetTransformMatrix(scaled.Concat(_transformStartMatrix));
        RefreshTransformOverlay();
    }

    private void RefreshTransformOverlay()
    {
        if (_viewModel == null || _viewModel.ActiveTool != InkTool.Transform || !_viewModel.HasFloatingTransform)
        {
            _overlay.UpdateTransformHandles(null);
            return;
        }
        if (_viewModel.Session.TryGetTransformState(out var corners, out _, out _))
        {
            _overlay.UpdateTransformHandles(ComputeTransformHandles(corners));
        }
        else
        {
            _overlay.UpdateTransformHandles(null);
        }
    }

    private void UpdatePointerHover(CanvasPoint point)
    {
        if (point.PointerDeviceType == PointerDeviceType.Touch && _activePointerId is { } activeId && activeId != point.PointerId)
            return;

        Point p = point.Position;
        if (p.X < 0 || p.Y < 0 || p.X >= SurfacePanel.ActualWidth || p.Y >= SurfacePanel.ActualHeight)
        {
            ClearPointerHover();
            return;
        }

        // A pen that already captured the surface keeps painting when it crosses a
        // floating panel, so no XAML hit test is needed here. Running one per pen
        // move cost 20-26 ms and stalled the input queue (see docs/DIAGNOSTICS.md).
        _hoverPoint = point;
    }

    private void UpdateHoverTipDirection()
    {
        if (_viewModel == null) return;
        var profile = _viewModel.BrushProfile;
        float? direction = null;
        if (_hoverPoint is { PointerDeviceType: PointerDeviceType.Pen } point && !point.IsEraser &&
            _viewModel.ActiveTool == InkTool.Brush && profile.IsFollowDirection && IsDocPointInBounds(ViewToDoc(point.Position)))
        {
            var (tiltX, tiltY) = DocumentTilt(point);
            direction = OverlayRenderer.ComputeTiltDirection(profile, _viewModel.BrushFamily, tiltX, tiltY);
        }
        _viewModel.LiveTipDirectionRadians = direction;
    }

    private void ClearPointerHover()
    {
        _hoverPoint = null;
        if (_gesture == GestureState.Idle) UpdateHoverTipDirection();
        HideBrushCursor();
    }

    private void SetPenCursorSuppressed(bool suppressed)
    {
        if (_isPenCursorSuppressed == suppressed) return;
        ProtectedCursor = suppressed ? TransparentPenCursor.Value : null;
        _penInput?.SetCursorSuppressed(suppressed);
        _isPenCursorSuppressed = suppressed;
    }

    private void HideBrushCursor()
    {
        _overlay.HideCursor();
        SetPenCursorSuppressed(false);
    }

    private void RefreshCursorOverlay()
    {
        if (!_isWindowActive || _viewModel is not { IsGalleryVisible: false } viewModel || _hoverPoint is not { } point)
        {
            HideBrushCursor();
            return;
        }

        Point p = point.Position;
        bool isPen = point.PointerDeviceType == PointerDeviceType.Pen;
        bool painting = _gesture == GestureState.Paint && _activePointerId == point.PointerId;
        InkTool tool = painting ? _strokeTool : viewModel.ActiveTool;
        // The pen replaces the system cursor across the work area, including the canvas matte.
        if (tool is not (InkTool.Brush or InkTool.Eraser or InkTool.Smudge) ||
            _spaceHeld || _rotateKeyHeld || (!painting && (_gesture != GestureState.Idle || _altHeld)) ||
            (!isPen && !IsDocPointInBounds(ViewToDoc(p))))
        {
            HideBrushCursor();
            return;
        }

        if (!painting && isPen && point.IsEraser) tool = InkTool.Eraser;
        float size = tool == InkTool.Eraser ? viewModel.EraserSize : viewModel.BrushSize;
        var profile = tool == InkTool.Eraser
            ? new InkBrushProfile { TipShape = InkBrushTipShape.Round, Roundness = 1f, Hardness = viewModel.EraserHardness, PressureSizeEnabled = viewModel.EraserPressureSize ? (byte)1 : (byte)0 }
            : viewModel.BrushProfile;
        var (tiltX, tiltY) = isPen ? DocumentTilt(point) : (0f, 0f);

        _overlay.UpdateBrushCursor(
            p,
            size * _zoom * 0.5,
            tool,
            viewModel.BrushFamily,
            profile,
            painting && isPen ? Math.Clamp(point.Pressure, 0.001f, 1f) : 1f,
            tiltX,
            tiltY,
            _lastStrokeAngle,
            _rotation,
            _flippedH,
            _flippedV);
        SetPenCursorSuppressed(isPen);
    }

    private void SampleColorAt(Point doc, Point view)
    {
        if (_viewModel == null) return;
        RgbColor? sampled = _viewModel.Session.SampleColor((float)doc.X, (float)doc.Y, _viewModel.IsEditingMask);
        if (sampled is { } c)
        {
            _viewModel.SetForegroundColor(c, remember: false);
        }
        if (_pickPreviousColor is { } prev)
        {
            _overlay.UpdateEyedropper(view, prev, _viewModel.ForegroundColor);
        }
    }

    private void UpdateWillowOverlay()
    {
        List<Point> viewPts = new(_willowDocPoints.Count);
        foreach (var d in _willowDocPoints) viewPts.Add(DocToView(d));
        _overlay.UpdateWillowPolygon(viewPts);
    }

    private void UpdateLassoOverlay()
    {
        List<Point> viewPts = new(_lassoDocPoints.Count);
        foreach (var d in _lassoDocPoints) viewPts.Add(DocToView(d));
        _overlay.UpdateLassoPolygon(viewPts);
    }

    private void UpdateGradientOverlay()
    {
        if (_viewModel == null) return;
        _overlay.UpdateGradientGuide(
            DocToView(_gradientStartDoc),
            DocToView(_gradientEndDoc),
            _viewModel.GradientShape,
            _viewModel.SampleGradientColor(0f),
            _viewModel.SampleGradientColor(1f));
    }

    private Point ConstrainGradientEnd(Point end, Point start, bool shift)
    {
        if (!shift || _viewModel?.GradientShape != InkGradientOp.Linear) return end;
        double dx = end.X - start.X, dy = end.Y - start.Y;
        double len = double.Hypot(dx, dy);
        double step = Math.PI / 4.0;
        double angle = Math.Round(Math.Atan2(dy, dx) / step) * step;
        return new Point(start.X + Math.Cos(angle) * len, start.Y + Math.Sin(angle) * len);
    }

    private double? RotationAngleAt(Point view)
    {
        Point c = ViewCenter;
        return double.Hypot(view.X - c.X, view.Y - c.Y) >= 8.0 ? Math.Atan2(view.Y - c.Y, view.X - c.X) : null;
    }

    private void ShowTransientHud(string text, Point viewAnchor)
    {
        TransientHudText.Text = text;
        TransientHudPill.Visibility = Visibility.Visible;
        double x = Math.Clamp(viewAnchor.X + 18.0, 12.0, Math.Max(12.0, SurfacePanel.ActualWidth - 110.0));
        double y = Math.Clamp(viewAnchor.Y - 34.0, 12.0, Math.Max(12.0, SurfacePanel.ActualHeight - 40.0));
        Canvas.SetLeft(TransientHudPill, x);
        Canvas.SetTop(TransientHudPill, y);
    }

    private void HideTransientHud()
    {
        TransientHudPill.Visibility = Visibility.Collapsed;
    }
}
