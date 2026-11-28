using System;
using System.Collections.Concurrent;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Text;
using System.Text.Json;
using System.Threading;
using InkStone.App.Models;

namespace InkStone.App.Diagnostics;

/// <summary>
/// Opt-in, file-backed diagnostic recorder for field troubleshooting.
/// <para>
/// Disabled by default. When enabled from「帮助 → 调试检测」it appends timestamped
/// lines from the pen-input, frame-scheduling, engine-call and recovery paths to a
/// rolling file under <c>%LOCALAPPDATA%\InkStone\logs</c>. Formatting happens on the
/// calling thread but all disk I/O runs on a dedicated background thread, so the
/// recorder cannot sync-block the canvas while it is writing.
/// </para>
/// <para>
/// Call sites that can run at pointer/frame rate must guard with
/// <see cref="Enabled"/> before building an interpolated string. Use
/// <see cref="Trace(string, string)"/> for the rare, cheap messages.
/// </para>
/// </summary>
public static class DebugLog
{
    private const int MaxQueuedLines = 50_000;
    private const long MaxFileBytes = 32L * 1024 * 1024;
    private const int RetainedFiles = 5;
    private const string PreferenceFileName = "diagnostics.json";

    private static readonly Stopwatch Clock = Stopwatch.StartNew();
    private static readonly ConcurrentQueue<string> Pending = new();
    private static readonly AutoResetEvent Signal = new(false);
    private static readonly object StateGate = new();

    // The idle heartbeat timer fires every 100 ms; the stall threshold must sit well
    // above that or an idle canvas would be reported as a freeze.
    private const double UiStallThresholdMs = 400.0;

    private static Thread? _writerThread;
    private static Thread? _watchdogThread;
    private static GcEventListener? _gcListener;
    private static StreamWriter? _stream;
    private static string? _filePath;
    private static long _bytesWritten;
    private static long _linesWritten;
    private static long _droppedLines;
    private static long _uiHeartbeatTicks;
    private static volatile bool _enabled;
    private static bool _initialized;

    /// <summary>True while detailed logging is being collected.</summary>
    public static bool Enabled => _enabled;

    /// <summary>
    /// Set while a diagnostic frame mode drives the canvas every composition tick.
    /// Per-frame render traces then emit a sampled summary instead of one pair per
    /// frame, so a persistent loop cannot bury the rest of the log.
    /// </summary>
    public static bool SampleRapidFrameTraces { get; set; }

    /// <summary>Raised after logging is switched on or off, on the switching thread.</summary>
    public static event Action? Changed;

    public static string LogDirectory => Path.Combine(GalleryVault.DefaultDataRoot, "logs");

    public static string? CurrentFilePath { get { lock (StateGate) return _filePath; } }

    public static long LinesWritten => Interlocked.Read(ref _linesWritten);

    public static long DroppedLines => Interlocked.Read(ref _droppedLines);

    public static long BytesWritten => Interlocked.Read(ref _bytesWritten);

    public static TimeSpan Uptime => Clock.Elapsed;

    private static string PreferencePath => Path.Combine(GalleryVault.DefaultDataRoot, PreferenceFileName);

    /// <summary>Restores the persisted preference and opens the log file if it was left on.</summary>
    public static void Initialize()
    {
        lock (StateGate)
        {
            if (_initialized) return;
            _initialized = true;
        }

        if (!ReadPreference()) return;
        try
        {
            Start("应用启动时恢复上次开启的设置");
        }
        catch (InvalidOperationException)
        {
            // No writable data directory: stay disabled rather than blocking startup.
        }
    }

    /// <summary>Turns detailed logging on or off at runtime.</summary>
    public static void SetEnabled(bool enabled, string reason)
    {
        if (enabled) Start(reason);
        else Stop(reason);
    }

    public static void Start(string reason)
    {
        lock (StateGate)
        {
            if (_enabled) return;
            try
            {
                Directory.CreateDirectory(LogDirectory);
                _filePath = CreateLogPath();
                var stream = new FileStream(_filePath, FileMode.CreateNew, FileAccess.Write, FileShare.Read,
                    bufferSize: 64 * 1024, FileOptions.SequentialScan);
                _stream = new StreamWriter(stream, new UTF8Encoding(encoderShouldEmitUTF8Identifier: false))
                {
                    AutoFlush = false,
                };
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
            {
                _stream = null;
                _filePath = null;
                _enabled = false;
                throw new InvalidOperationException($"无法创建调试日志文件：{ex.Message}", ex);
            }

            _enabled = true;
            _bytesWritten = 0;
            _linesWritten = 0;
            Interlocked.Exchange(ref _droppedLines, 0);
            try
            {
                _gcListener = new GcEventListener();
            }
            catch (Exception ex)
            {
                // The listener is diagnostic only; keep logging without it.
                EnqueueRaw(Line("gc", $"GC 事件监听器创建失败: {ex.GetType().Name}: {ex.Message}"));
            }

            _writerThread = new Thread(WriterLoop)
            {
                IsBackground = true,
                Name = "InkStone.DebugLog",
                Priority = ThreadPriority.BelowNormal,
            };
            _writerThread.Start();

            Interlocked.Exchange(ref _uiHeartbeatTicks, Clock.ElapsedTicks);
            _watchdogThread = new Thread(WatchdogLoop)
            {
                IsBackground = true,
                Name = "InkStone.DebugLog.Watchdog",
                Priority = ThreadPriority.BelowNormal,
            };
            _watchdogThread.Start();
        }

        WritePreference(true);
        PurgeOldLogs();
        WriteHeader(reason);
        Changed?.Invoke();
    }

    public static void Stop(string reason)
    {
        Thread? writer;
        lock (StateGate)
        {
            if (!_enabled) return;
            EnqueueRaw(Line("lifecycle", $"日志关闭，原因：{reason}"));
            _enabled = false;
            writer = _writerThread;
            _writerThread = null;
        }

        Signal.Set();
        writer?.Join(TimeSpan.FromSeconds(3));
        _watchdogThread?.Join(TimeSpan.FromSeconds(1));
        _watchdogThread = null;
        _gcListener?.Dispose();
        _gcListener = null;
        CloseStream();
        WritePreference(false);
        Interlocked.Exchange(ref _uiHeartbeatTicks, 0);
        Changed?.Invoke();
    }

    /// <summary>Flushes queued lines; safe to call from any thread.</summary>
    public static void Flush() => Signal.Set();

    /// <summary>
    /// Marks UI-thread progress from a pointer or frame path. The gap itself is
    /// deliberately not reported here: an idle canvas has a large gap between
    /// events that is not a freeze. Short stalls are instead visible in the
    /// per-event「处理耗时」and per-frame「本帧耗时」fields, and anything long
    /// enough to be a hang is caught by the watchdog thread.
    /// </summary>
    public static void Heartbeat(string context) => IdleHeartbeat();

    /// <summary>Refreshes the heartbeat from an idle timer; never reports a gap itself.</summary>
    public static void IdleHeartbeat()
    {
        if (_enabled) Interlocked.Exchange(ref _uiHeartbeatTicks, Clock.ElapsedTicks);
    }

    /// <summary>
    /// Runs independently of the UI thread. If the UI thread stops responding for
    /// a second, this records the stall start and, on recovery, the total duration.
    /// </summary>
    private static void WatchdogLoop()
    {
        bool stalled = false;
        long stallStart = 0;
        long lastSeen = 0;
        long lastLoop = Clock.ElapsedTicks;
        int tick = 0;
        using Process process = Process.GetCurrentProcess();
        long lastAllocated = GC.GetTotalAllocatedBytes(precise: false);
        long lastRuntimeTicks = Clock.ElapsedTicks;
        while (_enabled)
        {
            // 50 ms polling resolves sub-second stalls without busy-spinning.
            Thread.Sleep(50);
            long now = Clock.ElapsedTicks;
            tick++;

            // If this loop itself is late, the whole process (not just the UI thread)
            // was suspended — GPU driver reset, system freeze, debugger break, etc.
            double loopGap = (now - lastLoop) * 1000.0 / Stopwatch.Frequency;
            lastLoop = now;
            if (loopGap >= 200)
            {
                EnqueueRaw(Line("watchdog", $"进程整体停顿 {loopGap:0.0} ms（看门狗自身被挂起）"));
            }

            long heartbeat = Interlocked.Read(ref _uiHeartbeatTicks);
            double since = (now - heartbeat) * 1000.0 / Stopwatch.Frequency;
            if (!stalled && since >= UiStallThresholdMs)
            {
                stalled = true;
                stallStart = heartbeat;
                EnqueueRaw(Line("watchdog", $"UI 线程 {since:0.0} ms 未响应"));
            }
            else if (stalled && heartbeat != lastSeen)
            {
                stalled = false;
                double total = (heartbeat - stallStart) * 1000.0 / Stopwatch.Frequency;
                EnqueueRaw(Line("watchdog", $"UI 线程恢复，阻塞约 {total:0.0} ms"));
            }
            lastSeen = heartbeat;

            if (tick % 20 == 1)
            {
                long allocated = GC.GetTotalAllocatedBytes(precise: false);
                long runtimeTicks = Clock.ElapsedTicks;
                double intervalSec = (runtimeTicks - lastRuntimeTicks) / (double)Stopwatch.Frequency;
                double allocRate = intervalSec > 0
                    ? (allocated - lastAllocated) / intervalSec / 1048576.0
                    : 0;
                lastAllocated = allocated;
                lastRuntimeTicks = runtimeTicks;
                GCMemoryInfo memory = GC.GetGCMemoryInfo();
                double lastPauseMs = memory.PauseDurations.Length > 0
                    ? memory.PauseDurations[0].TotalMilliseconds
                    : 0;
                EnqueueRaw(Line("runtime",
                    $"GC g0={GC.CollectionCount(0)} g1={GC.CollectionCount(1)} g2={GC.CollectionCount(2)} " +
                    $"pause={GC.GetTotalPauseDuration().TotalMilliseconds:0.0}ms lastPause={lastPauseMs:0.0}ms " +
                    $"heap={GC.GetTotalMemory(false) / 1048576.0:0.0}MB live={memory.HeapSizeBytes / 1048576.0:0.0}MB " +
                    $"committed={memory.TotalCommittedBytes / 1048576.0:0.0}MB " +
                    $"avail={memory.TotalAvailableMemoryBytes / 1048576.0:0}MB " +
                    $"frag={memory.FragmentedBytes / 1048576.0:0.0}MB " +
                    $"pinned={memory.PinnedObjectsCount} finalizers={memory.FinalizationPendingCount} " +
                    $"alloc={allocRate:0.0}MB/s gen={memory.Generation} " +
                    $"ws={process.WorkingSet64 / 1048576.0:0}MB " +
                    $"threadpool={ThreadPool.ThreadCount} pending={ThreadPool.PendingWorkItemCount} " +
                    $"cpu={process.TotalProcessorTime.TotalSeconds:0.0}s"));

                if (_gcListener is { } listener)
                {
                    string allocations = listener.SnapshotAllocations();
                    if (allocations.Length > 0) EnqueueRaw(Line("alloc", allocations));
                    string starts = listener.SnapshotStarts();
                    if (starts.Length > 0) EnqueueRaw(Line("gc", starts));
                    string heapStats = listener.SnapshotHeapStats();
                    if (heapStats.Length > 0) EnqueueRaw(Line("heapstats", heapStats));
                }
            }
        }
    }

    /// <summary>
    /// Drains the queue and closes the file on application shutdown. Keeps the
    /// persisted preference untouched so a restarted session resumes logging.
    /// </summary>
    public static void Shutdown()
    {
        if (!_enabled) return;
        Flush();
        DrainPending(TimeSpan.FromSeconds(1));
        CloseStream();
        _enabled = false;
        Signal.Set();
        _writerThread?.Join(TimeSpan.FromSeconds(1));
        _watchdogThread?.Join(TimeSpan.FromSeconds(1));
        _writerThread = null;
        _watchdogThread = null;
        _gcListener?.Dispose();
        _gcListener = null;
    }

    // ── Tracing ──────────────────────────────────────────────────────────────

    /// <summary>Records a line when logging is enabled. Cheap enough for control events.</summary>
    public static void Trace(string category, string message)
    {
        if (!_enabled) return;
        EnqueueRaw(Line(category, message));
    }

    /// <summary>
    /// Defers message construction until logging is known to be enabled.
    /// Preferred for pointer/frame-rate call sites that build strings from many fields.
    /// </summary>
    public static void Trace(string category, Func<string> message)
    {
        if (!_enabled) return;
        string text;
        try { text = message(); }
        catch (Exception ex) { text = $"<日志消息构造失败: {ex.GetType().Name}>"; }
        EnqueueRaw(Line(category, text));
    }

    /// <summary>Writes a section separator so a log can be bisected by user action.</summary>
    public static void Marker(string title) => Trace("marker", $"──── {title} ────");

    /// <summary>
    /// Measures a block of work. The struct is free when logging is disabled.
    /// <code>using (DebugLog.Measure("present", "inkstone_present_render_if_dirty")) { ... }</code>
    /// </summary>
    public static Scope Measure(string category, string label) =>
        _enabled ? new Scope(category, label, Clock.ElapsedTicks) : default;

    public static void Count(string category, string label, long value) =>
        Trace(category, $"{label}={value}");

    /// <summary>Relative timestamp of a Stopwatch tick count captured by <see cref="NowTicks"/>.</summary>
    public static long NowTicks() => Clock.ElapsedTicks;

    public static double MillisecondsSince(long startTicks) =>
        (Clock.ElapsedTicks - startTicks) * 1000.0 / Stopwatch.Frequency;

    /// <summary>Milliseconds between two ticks captured with <see cref="NowTicks"/>.</summary>
    public static double MillisecondsBetween(long startTicks, long endTicks) =>
        (endTicks - startTicks) * 1000.0 / Stopwatch.Frequency;

    public readonly struct Scope : IDisposable
    {
        private readonly string _category;
        private readonly string _label;
        private readonly long _startTicks;
        private readonly bool _active;

        internal Scope(string category, string label, long startTicks)
        {
            _category = category;
            _label = label;
            _startTicks = startTicks;
            _active = true;
        }

        public void Dispose()
        {
            if (!_active) return;
            Trace(_category, string.Create(CultureInfo.InvariantCulture,
                $"{_label} 完成 {MillisecondsSince(_startTicks):0.000} ms"));
        }
    }

    // ── Environment capture ──────────────────────────────────────────────────

    /// <summary>Writes the machine/GPU/canvas header that makes a report reproducible.</summary>
    public static void WriteHeader(string reason)
    {
        if (!_enabled) return;
        var sb = new StringBuilder();
        sb.AppendLine("===== InkStone 调试日志 =====");
        sb.AppendLine($"开启原因: {reason}");
        sb.AppendLine($"开始时间: {DateTimeOffset.Now:yyyy-MM-dd HH:mm:ss.fff zzz}");
        sb.AppendLine($"应用版本: {typeof(DebugLog).Assembly.GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion ?? typeof(DebugLog).Assembly.GetName().Version?.ToString()}");
        sb.AppendLine($"进程: {Environment.ProcessId}  位数: {(Environment.Is64BitProcess ? 64 : 32)}");
        sb.AppendLine($"操作系统: {Environment.OSVersion.VersionString}  ({Environment.OSVersion.Version})");
        sb.AppendLine($"运行时: {System.Runtime.InteropServices.RuntimeInformation.FrameworkDescription}");
        sb.AppendLine($"CPU 逻辑核心: {Environment.ProcessorCount}");
        sb.AppendLine($"GC 模式: server={System.Runtime.GCSettings.IsServerGC} " +
            $"latency={System.Runtime.GCSettings.LatencyMode}");
        try
        {
            foreach (var pair in GC.GetConfigurationVariables())
            {
                sb.AppendLine($"GC 配置: {pair.Key}={pair.Value}");
            }
        }
        catch (Exception ex)
        {
            sb.AppendLine($"GC 配置读取失败: {ex.GetType().Name}");
        }
        sb.AppendLine($"机器名: {Environment.MachineName}  用户: {Environment.UserName}");
        sb.AppendLine($"区域: {CultureInfo.CurrentCulture.Name}  时区: {TimeZoneInfo.Local.Id}");
        sb.AppendLine($"日志目录: {LogDirectory}");
        EnqueueRaw(Line("env", sb.ToString().TrimEnd()));
    }

    /// <summary>Appends the engine's GPU string once the device exists.</summary>
    public static void WriteGpuInfo(string? json)
    {
        if (!_enabled) return;
        Trace("env", $"GPU: {json ?? "（引擎未提供）"}");
    }

    /// <summary>Writes the final exception before the process tears down; flushes synchronously.</summary>
    public static void WriteFatal(string source, Exception? exception)
    {
        if (!_enabled) return;
        var sb = new StringBuilder();
        sb.AppendLine($"未处理异常（{source}）：");
        AppendException(sb, exception);
        EnqueueRaw(Line("fatal", sb.ToString().TrimEnd()));
        Flush();
        // A fatal error may kill the process before the writer thread wakes.
        DrainPending(TimeSpan.FromMilliseconds(1500));
    }

    private static void AppendException(StringBuilder sb, Exception? exception)
    {
        for (int depth = 0; exception != null && depth < 8; depth++, exception = exception.InnerException)
        {
            sb.AppendLine($"{new string(' ', depth * 2)}{exception.GetType().FullName}: {exception.Message}");
            sb.AppendLine(exception.StackTrace ?? "（无堆栈）");
            if (exception is AggregateException aggregate)
            {
                foreach (Exception inner in aggregate.Flatten().InnerExceptions)
                {
                    sb.AppendLine($"  ─ 聚合内部异常 {inner.GetType().FullName}: {inner.Message}");
                    sb.AppendLine(inner.StackTrace ?? "（无堆栈）");
                }
            }
        }
    }

    // ── Writer ───────────────────────────────────────────────────────────────

    private static void WriterLoop()
    {
        var buffer = new StringBuilder(128 * 1024);
        while (true)
        {
            // 100 ms keeps the tail of the log within ~100 ms of a hang or crash.
            Signal.WaitOne(100);
            Drain(buffer);
            bool stopping;
            lock (StateGate) stopping = !_enabled;
            if (stopping && Pending.IsEmpty) break;
        }

        Drain(buffer);
        FlushBuffer(buffer);
    }

    private static void Drain(StringBuilder buffer)
    {
        while (Pending.TryDequeue(out string? line))
        {
            buffer.AppendLine(line);
            Interlocked.Increment(ref _linesWritten);
            if (buffer.Length >= 96 * 1024) FlushBuffer(buffer);
        }
        FlushBuffer(buffer);
    }

    private static void DrainPending(TimeSpan budget)
    {
        var deadline = Stopwatch.StartNew();
        var buffer = new StringBuilder(16 * 1024);
        while (deadline.Elapsed < budget && !Pending.IsEmpty)
        {
            while (Pending.TryDequeue(out string? line) && deadline.Elapsed < budget)
            {
                buffer.AppendLine(line);
                Interlocked.Increment(ref _linesWritten);
            }
            FlushBuffer(buffer);
        }
        FlushBuffer(buffer);
    }

    private static void FlushBuffer(StringBuilder buffer)
    {
        if (buffer.Length == 0) return;
        lock (StateGate)
        {
            if (_stream == null) { buffer.Clear(); return; }
            try
            {
                string text = buffer.ToString();
                _stream.Write(text);
                _stream.Flush();
                long bytes = Encoding.UTF8.GetByteCount(text);
                Interlocked.Add(ref _bytesWritten, bytes);
                if (_bytesWritten >= MaxFileBytes) RollLocked();
            }
            catch (IOException) { /* 磁盘满/被占用：丢弃本批，下一次再试 */ }
            catch (ObjectDisposedException) { }
        }
        buffer.Clear();
    }

    private static void RollLocked()
    {
        try
        {
            _stream?.Flush();
            _stream?.Dispose();
            _stream = null;
            _filePath = CreateLogPath();
            var stream = new FileStream(_filePath, FileMode.CreateNew, FileAccess.Write, FileShare.Read,
                bufferSize: 64 * 1024, FileOptions.SequentialScan);
            _stream = new StreamWriter(stream, new UTF8Encoding(false)) { AutoFlush = false };
            Interlocked.Exchange(ref _bytesWritten, 0);
            PurgeOldLogs();
            _stream.WriteLine($"{DateTime.Now:HH:mm:ss.fff} T+{Clock.Elapsed.TotalSeconds:0.000} [lifecycle] 日志文件已滚动到 {Path.GetFileName(_filePath)}");
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            _stream = null;
        }
    }

    private static void CloseStream()
    {
        lock (StateGate)
        {
            try { _stream?.Flush(); } catch (IOException) { }
            try { _stream?.Dispose(); } catch (IOException) { }
            _stream = null;
            _filePath = null;
        }
    }

    private static void EnqueueRaw(string line)
    {
        if (Pending.Count >= MaxQueuedLines)
        {
            Interlocked.Increment(ref _droppedLines);
            return;
        }
        Pending.Enqueue(line);
        Signal.Set();
    }

    private static string Line(string category, string message)
    {
        long elapsedTicks = Clock.ElapsedTicks;
        double seconds = elapsedTicks / (double)Stopwatch.Frequency;
        string thread = Environment.CurrentManagedThreadId.ToString(CultureInfo.InvariantCulture);
        // Wall clock to milliseconds, monotonic offset to microseconds (Stopwatch resolution).
        return string.Create(CultureInfo.InvariantCulture,
            $"{DateTime.Now:HH:mm:ss.fff} T+{seconds:00000.000000} [T{thread}] [{category}] {message}");
    }

    private static string CreateLogPath()
    {
        Directory.CreateDirectory(LogDirectory);
        string stamp = DateTime.Now.ToString("yyyyMMdd-HHmmss", CultureInfo.InvariantCulture);
        string path = Path.Combine(LogDirectory, $"inkstone-debug-{stamp}.log");
        for (int suffix = 1; File.Exists(path); suffix++)
        {
            path = Path.Combine(LogDirectory, $"inkstone-debug-{stamp}-{suffix}.log");
        }
        return path;
    }

    private static void PurgeOldLogs()
    {
        try
        {
            var files = Directory.EnumerateFiles(LogDirectory, "inkstone-debug-*.log")
                .Select(path => new FileInfo(path))
                .OrderByDescending(file => file.LastWriteTimeUtc)
                .Skip(RetainedFiles)
                .ToList();
            foreach (FileInfo file in files)
            {
                try { file.Delete(); } catch (IOException) { } catch (UnauthorizedAccessException) { }
            }
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
    }

    // ── Preference ───────────────────────────────────────────────────────────

    private static bool ReadPreference()
    {
        try
        {
            if (!File.Exists(PreferencePath)) return false;
            using var stream = File.OpenRead(PreferencePath);
            DebugLogPreference? preference = JsonSerializer.Deserialize<DebugLogPreference>(stream);
            return preference?.Enabled == true;
        }
        catch (Exception ex) when (ex is IOException or JsonException or UnauthorizedAccessException)
        {
            return false;
        }
    }

    private static void WritePreference(bool enabled)
    {
        try
        {
            Directory.CreateDirectory(GalleryVault.DefaultDataRoot);
            using var stream = File.Create(PreferencePath);
            JsonSerializer.Serialize(stream, new DebugLogPreference { Enabled = enabled });
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
    }

    /// <summary>Deletes every collected log file and reopens a fresh one if logging is active.</summary>
    public static void ClearLogs()
    {
        bool active = _enabled;
        if (active) Stop("清空日志");
        try
        {
            if (Directory.Exists(LogDirectory))
            {
                foreach (string file in Directory.EnumerateFiles(LogDirectory, "inkstone-debug-*.log"))
                {
                    try { File.Delete(file); } catch (IOException) { } catch (UnauthorizedAccessException) { }
                }
            }
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
        if (active) Start("清空日志后重新开启");
    }
}

/// <summary>Persisted shape of <c>diagnostics.json</c>.</summary>
internal sealed class DebugLogPreference
{
    public bool Enabled { get; set; }
}
