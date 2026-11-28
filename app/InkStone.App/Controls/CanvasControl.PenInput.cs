using System.ComponentModel;
using System.Diagnostics;
using InkStone.App.Diagnostics;
using InkStone.App.Models;
using InkStone.App.Native;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Windows.Foundation;
using VirtualKeyModifiers = Windows.System.VirtualKeyModifiers;

namespace InkStone.App.Controls;

public sealed partial class CanvasControl
{
    private enum PenEvent { Entered, Pressed, Moved, Released, Exited, Canceled }

    // Independent PointerPoint getters can return RPC_E_WRONG_THREAD after dispatch.
    // Read the complete sample on the dispatcher that received it.
    private readonly record struct CanvasPoint(
        Point Position, uint PointerId, uint FrameId, ulong Timestamp, PointerDeviceType PointerDeviceType,
        bool IsInContact, bool IsCanceled, bool IsLeftButtonPressed, bool IsMiddleButtonPressed,
        bool IsEraser, float Pressure, float XTilt, float YTilt, float Twist)
    {
        public static CanvasPoint Read(PointerPoint point)
        {
            var p = point.Properties;
            return new(point.Position, point.PointerId, point.FrameId, point.Timestamp, point.PointerDeviceType,
                point.IsInContact, p.IsCanceled, p.IsLeftButtonPressed, p.IsMiddleButtonPressed,
                p.IsEraser, p.Pressure, p.XTilt, p.YTilt, p.Twist);
        }
    }

    // XAML owns explicit captures on the routed path. InputPointerSource owns its pen
    // contact stream and reports capture loss or redirection as terminal events.
    private readonly struct CanvasPointerEvent
    {
        private readonly SwapChainPanel? _panel;
        private readonly PointerRoutedEventArgs? _routed;
        private readonly CanvasPoint[]? _history;
        public CanvasPoint Current { get; }
        public VirtualKeyModifiers Modifiers { get; }
        /// <summary>Capture time used to measure how long the event waited for the UI thread.</summary>
        public long ReceivedTicks { get; }

        public CanvasPointerEvent(SwapChainPanel panel, PointerRoutedEventArgs routed)
        {
            _panel = panel;
            _routed = routed;
            Current = CanvasPoint.Read(routed.GetCurrentPoint(panel));
            Modifiers = routed.KeyModifiers;
            ReceivedTicks = DebugLog.Enabled ? DebugLog.NowTicks() : 0;
        }

        public CanvasPointerEvent(CanvasPoint current, VirtualKeyModifiers modifiers, CanvasPoint[] history)
        {
            Current = current;
            Modifiers = modifiers;
            _history = history;
            ReceivedTicks = DebugLog.Enabled ? DebugLog.NowTicks() : 0;
        }

        public void Capture() { if (_routed != null) _panel!.CapturePointer(_routed.Pointer); }
        public void Release() { if (_routed != null) _panel!.ReleasePointerCapture(_routed.Pointer); }
        public void MarkHandled() { if (_routed != null) _routed.Handled = true; }
        public CanvasPoint[] GetHistory() => _history ??
            _routed!.GetIntermediatePoints(_panel).Select(CanvasPoint.Read).ToArray();

        public IEnumerable<CanvasPoint> ContactHistory(CanvasPoint[] history)
        {
            // Both APIs can coalesce packets. Emit only contact history followed by
            // the actual event (also covers a tap with empty history and the lift endpoint).
            bool newestFirst = history.Length > 1 && (history[0].Timestamp > history[^1].Timestamp ||
                (history[0].Timestamp == history[^1].Timestamp && history[0].FrameId == Current.FrameId));
            int count = history.Length;
            for (int i = 0; i < count; i++)
            {
                CanvasPoint p = history[newestFirst ? count - i - 1 : i];
                if (!p.IsInContact || p.IsCanceled || p.Timestamp > Current.Timestamp || p == Current) continue;
                yield return p;
            }
            yield return Current;
        }
    }

    private IndependentPenInput? _penInput;
    private bool _penStartRequested;
    private Task _penShutdown = Task.CompletedTask;
    private int _penLifetime;
    private int _penEpoch;
    private PenInputChannel _penChannel = PenInputChannel.DedicatedThread;
    private long _lastRoutedProbeTicks;
    private ulong _lastRoutedTimestamp;

    private void InvalidatePenEvents() => Interlocked.Increment(ref _penEpoch);

    private void OnPenContextChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName is nameof(StudioViewModel.IsGalleryVisible) or nameof(StudioViewModel.ActiveProjectId))
        {
            InvalidatePenEvents();
            ClearPointerHover();
            if (_gesture != GestureState.Idle) CancelActiveGesture();
        }
    }

    private async void StartIndependentPenInput()
    {
        _penStartRequested = true;
        int lifetime = _penLifetime;
        try
        {
            // A quick unload/reload must finish disassociating the old source first.
            await _penShutdown;
            if (lifetime != _penLifetime) return;
            if (_penChannel == PenInputChannel.Routed)
            {
                DebugLog.Trace("pen.thread", "使用路由输入（未创建独立输入源）");
                return;
            }
            _penInput = new IndependentPenInput(this, SurfacePanel, DispatcherQueue,
                dedicatedThread: _penChannel == PenInputChannel.DedicatedThread);
            _penInput.SetCursorSuppressed(_isPenCursorSuppressed);
            DebugLog.Trace("pen.thread", $"已创建独立笔输入源（{PenChannelName(_penChannel)}）");
        }
        catch (Exception ex)
        {
            DebugLog.Trace("pen.thread", $"独立笔输入源创建失败，回退到路由输入：{ex.GetType().Name}: {ex.Message}");
            Debug.WriteLine($"[InkStone] Independent pen input unavailable: {ex}");
        }
    }

    /// <summary>Current pen input channel; only the default is used in normal runs.</summary>
    public PenInputChannel CurrentPenInputChannel => _penChannel;

    /// <summary>
    /// Switches how pen events reach the canvas from the diagnostics dialog. Each
    /// channel ends in the same handlers, so a difference in press latency points at
    /// the delivery layer rather than the drawing code.
    /// </summary>
    public void SetPenInputChannel(PenInputChannel channel)
    {
        if (_penChannel == channel) return;
        _penChannel = channel;
        DebugLog.Marker($"笔输入通道 → {PenChannelName(channel)}");
        StopIndependentPenInput();
        if (channel != PenInputChannel.Routed) StartIndependentPenInput();
    }

    private static string PenChannelName(PenInputChannel channel) => channel switch
    {
        PenInputChannel.UiThreadSource => "界面线程输入源",
        PenInputChannel.Routed => "路由输入",
        _ => "专用线程输入源",
    };

    /// <summary>
    /// Measures routed pen delivery the same way <c>Forward</c> measures the
    /// independent source: wall time between handler entries minus the hardware
    /// timestamp delta, so a late press is visible on either channel.
    /// </summary>
    private void ProbeRoutedPointer(PenEvent kind, CanvasPoint point)
    {
        if (!DebugLog.Enabled) return;
        long now = DebugLog.NowTicks();
        double wall = _lastRoutedProbeTicks == 0 ? -1 : DebugLog.MillisecondsBetween(_lastRoutedProbeTicks, now);
        double tsDelta = _lastRoutedTimestamp > 0 && point.Timestamp >= _lastRoutedTimestamp
            ? (point.Timestamp - _lastRoutedTimestamp) / 1000.0
            : -1;
        _lastRoutedProbeTicks = now;
        _lastRoutedTimestamp = point.Timestamp;
        if (point.PointerDeviceType != PointerDeviceType.Pen) return;
        DebugLog.Trace("pen.routed", $"evt={kind} wall={wall:0.000}ms tsDelta={tsDelta:0.000}ms " +
            $"contact={point.IsInContact} pressure={point.Pressure:0.000}");
    }

    private void StopIndependentPenInput()
    {
        _penLifetime++;
        InvalidatePenEvents();
        _penStartRequested = false;
        if (_penInput == null) return;
        _penShutdown = _penInput.StopAsync();
        _penInput = null;
    }

    private void OnIndependentPen(IndependentPenInput input, int epoch, PenEvent kind, CanvasPointerEvent e)
    {
        if (input != _penInput || epoch != _penEpoch || !_isWindowActive ||
            _viewModel is not { IsGalleryVisible: false } || !IsLoaded)
        {
            if (DebugLog.Enabled)
            {
                DebugLog.Trace("pen.ui", $"丢弃 evt={kind} id={e.Current.PointerId} " +
                    $"reason={(input != _penInput ? "source-changed" : epoch != _penEpoch ? "epoch" : !_isWindowActive ? "inactive" : !IsLoaded ? "unloaded" : "gallery")}");
            }
            return;
        }
        uint id = e.Current.PointerId;
        if (DebugLog.Enabled)
        {
            var p = e.Current;
            double queueDelay = e.ReceivedTicks == 0 ? 0 : DebugLog.MillisecondsSince(e.ReceivedTicks);
            DebugLog.Trace("pen.ui", $"evt={kind} id={id} ts={p.Timestamp} frame={p.FrameId} " +
                $"pos={p.Position.X:0.00},{p.Position.Y:0.00} pressure={p.Pressure:0.000} " +
                $"tilt={p.XTilt:0.0},{p.YTilt:0.0} contact={p.IsInContact} erase={p.IsEraser} " +
                $"queueDelay={queueDelay:0.000}ms");
        }
        switch (kind)
        {
            case PenEvent.Entered: HandlePointerEntered(e); break;
            case PenEvent.Pressed: HandlePointerPressed(e); break;
            case PenEvent.Moved: HandlePointerMoved(e); break;
            case PenEvent.Released: HandlePointerReleased(e); break;
            case PenEvent.Exited:
                if (_hoverPoint?.PointerId == id) ClearPointerHover();
                break;
            case PenEvent.Canceled:
                if (_hoverPoint?.PointerId == id) ClearPointerHover();
                if (_activePointerId == id) CancelActiveGesture();
                break;
        }
    }

    private sealed class IndependentPenInput
    {
        private readonly CanvasControl _canvas;
        private readonly SwapChainPanel _panel;
        private readonly DispatcherQueue _uiQueue;
        // Null when the source runs on the UI thread's dispatcher.
        private readonly DispatcherQueueController? _thread;
        // Only the dedicated dispatcher accesses these WinRT objects.
        private InputPointerSource? _source;
        private InputCursor? _defaultCursor;
        private InputCursor? _transparentCursor;
        private long _lastInputTimestamp;
        private long _lastForwardTicks;

        public IndependentPenInput(CanvasControl canvas, SwapChainPanel panel, DispatcherQueue uiQueue,
            bool dedicatedThread)
        {
            _canvas = canvas;
            _panel = panel;
            _uiQueue = uiQueue;
            _thread = dedicatedThread ? DispatcherQueueController.CreateOnDedicatedThread() : null;
            Queue().TryEnqueue(Connect);
        }

        private DispatcherQueue Queue() => _thread?.DispatcherQueue ?? _uiQueue;

        private void Connect()
        {
            try
            {
                _source = _panel.CreateCoreIndependentInputSource(InputPointerSourceDeviceKinds.Pen);
                _defaultCursor = _source.Cursor;
                _source.PointerEntered += Entered;
                _source.PointerPressed += Pressed;
                _source.PointerMoved += Moved;
                _source.PointerReleased += Released;
                _source.PointerExited += Exited;
                _source.PointerCaptureLost += Canceled;
                _source.PointerRoutedAway += Canceled;
                _source.PointerRoutedReleased += Canceled;
            }
            catch (Exception ex)
            {
                DebugLog.Trace("pen.thread", $"InputPointerSource 连接失败，改用路由输入：{ex.GetType().Name}: {ex.Message}");
                Debug.WriteLine($"[InkStone] Using routed pen input: {ex}");
                _uiQueue.TryEnqueue(() =>
                {
                    if (_canvas._penInput == this)
                    {
                        _canvas._penShutdown = StopAsync();
                        _canvas._penInput = null;
                    }
                });
            }
        }

        private void Entered(InputPointerSource _, PointerEventArgs e) => Forward(PenEvent.Entered, e);
        private void Pressed(InputPointerSource _, PointerEventArgs e) => Forward(PenEvent.Pressed, e);
        private void Moved(InputPointerSource _, PointerEventArgs e) => Forward(PenEvent.Moved, e);
        private void Released(InputPointerSource _, PointerEventArgs e) => Forward(PenEvent.Released, e);
        private void Exited(InputPointerSource _, PointerEventArgs e) => Forward(PenEvent.Exited, e);
        private void Canceled(InputPointerSource _, PointerEventArgs e) => Forward(PenEvent.Canceled, e);

        private void Forward(PenEvent kind, PointerEventArgs e)
        {
            int epoch = Volatile.Read(ref _canvas._penEpoch);
            // Split the handler into segments so a late press can be attributed to
            // delivery, property reads or intermediate-point collection.
            long enterTicks = DebugLog.Enabled ? DebugLog.NowTicks() : 0;
            double wallDelta = enterTicks != 0 && _lastForwardTicks != 0
                ? DebugLog.MillisecondsBetween(_lastForwardTicks, enterTicks)
                : -1;
            _lastForwardTicks = enterTicks;
            if (e.CurrentPoint is not { } current)
            {
                if (DebugLog.Enabled)
                    DebugLog.Trace("pen.thread", $"evt={kind} 无当前点 wall={wallDelta:0.000}ms");
                return;
            }
            long pointTicks = DebugLog.Enabled ? DebugLog.NowTicks() : 0;
            var point = CanvasPoint.Read(current);
            long propsTicks = DebugLog.Enabled ? DebugLog.NowTicks() : 0;
            if (point.IsCanceled) kind = PenEvent.Canceled;
            // Snapshot coalesced history while the input message is current.
            bool sample = kind is PenEvent.Pressed or PenEvent.Released ||
                (kind == PenEvent.Moved && point.IsInContact);
            CanvasPoint[] history = sample
                ? e.GetIntermediatePoints().Select(CanvasPoint.Read).ToArray()
                : [];
            long historyTicks = DebugLog.Enabled ? DebugLog.NowTicks() : 0;
            var packet = new CanvasPointerEvent(point, e.KeyModifiers, history);
            long packetTicks = DebugLog.Enabled ? DebugLog.NowTicks() : 0;
            if (DebugLog.Enabled)
            {
                // PointerPoint.Timestamp uses its own clock, not Environment.TickCount,
                // so the useful signal is the delta between consecutive hardware events:
                // a large jump means the driver/OS stopped delivering packets.
                double tsDelta = _lastInputTimestamp > 0 && point.Timestamp >= (ulong)_lastInputTimestamp
                    ? (point.Timestamp - (ulong)_lastInputTimestamp) / 1000.0
                    : -1;
                _lastInputTimestamp = (long)point.Timestamp;
                DebugLog.Trace("pen.thread", $"evt={kind} id={point.PointerId} device={point.PointerDeviceType} " +
                    $"ts={point.Timestamp} frame={point.FrameId} contact={point.IsInContact} canceled={point.IsCanceled} " +
                    $"pressure={point.Pressure:0.000} tilt={point.XTilt:0.0},{point.YTilt:0.0} twist={point.Twist:0.0} " +
                    $"hist={history.Length} epoch={epoch} tsDelta={tsDelta:0.000}ms " +
                    $"wall={wallDelta:0.000}ms pointRead={DebugLog.MillisecondsBetween(enterTicks, pointTicks):0.000}ms " +
                    $"propsRead={DebugLog.MillisecondsBetween(pointTicks, propsTicks):0.000}ms " +
                    $"histRead={DebugLog.MillisecondsBetween(propsTicks, historyTicks):0.000}ms " +
                    $"packetRead={DebugLog.MillisecondsBetween(historyTicks, packetTicks):0.000}ms");
            }
            if (_thread == null)
            {
                // The source already lives on the UI thread, so a queue hop would
                // only add latency to the exact path under investigation.
                _canvas.OnIndependentPen(this, epoch, kind, packet);
            }
            else if (!_uiQueue.TryEnqueue(() => _canvas.OnIndependentPen(this, epoch, kind, packet)))
            {
                DebugLog.Trace("pen.thread", $"UI 队列已关闭，丢弃 evt={kind}");
            }
            e.Handled = true;
        }

        public void SetCursorSuppressed(bool suppressed) => Queue().TryEnqueue(() =>
        {
            if (_source != null)
                _source.Cursor = suppressed ? (_transparentCursor ??= TransparentCursor.TryCreate()) : _defaultCursor;
        });

        public Task StopAsync()
        {
            Queue().TryEnqueue(() =>
            {
                if (_source == null) return;
                try
                {
                    _source.PointerEntered -= Entered;
                    _source.PointerPressed -= Pressed;
                    _source.PointerMoved -= Moved;
                    _source.PointerReleased -= Released;
                    _source.PointerExited -= Exited;
                    _source.PointerCaptureLost -= Canceled;
                    _source.PointerRoutedAway -= Canceled;
                    _source.PointerRoutedReleased -= Canceled;
                }
                catch (Exception ex)
                {
                    DebugLog.Trace("pen.thread", $"断开笔源时异常：{ex.GetType().Name}: {ex.Message}");
                    Debug.WriteLine($"[InkStone] Pen source already disconnected: {ex}");
                }
                finally
                {
                    _source = null;
                    try { _panel.CreateCoreIndependentInputSource(InputPointerSourceDeviceKinds.None); }
                    catch (Exception ex)
                    {
                        DebugLog.Trace("pen.thread", $"解除 InputPointerSource 时异常：{ex.GetType().Name}: {ex.Message}");
                        Debug.WriteLine($"[InkStone] Detached pen source: {ex}");
                    }
                }
            });
            // A UI-thread source shares the UI dispatcher, which must keep running.
            return _thread?.ShutdownQueueAsync().AsTask() ?? Task.CompletedTask;
        }
    }
}
