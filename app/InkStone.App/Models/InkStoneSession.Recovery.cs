using InkStone.App.Diagnostics;
using InkStone.App.Native;

namespace InkStone.App.Models;

public sealed unsafe partial class InkStoneSession
{
    // Dirty polling never waits on compression, thumbnail rendering or tile readback.
    private readonly object _engineLifetime = new();
    private Func<nint, InkStatus> _restoreSource;
    private string? _checkpointPath;
    private ulong _checkpointRevision;
    private long _documentGeneration;
    private bool _recovering;
    internal bool IsRecovering { get { lock (_sync) return _recovering; } }
    private bool _captureFailed;
    internal event Action? DeviceLost;
    internal string RecoveryMessage { get; private set; } = string.Empty;

    private void ReleaseEngine()
    {
        nint old;
        lock (_engineLifetime) { old = _engine; _engine = 0; }
        InkStoneNative.inkstone_present_detach_panel(old);
        InkStoneNative.inkstone_engine_destroy(old);
    }

    private static void DeleteCheckpoint(string? path)
    {
        if (path == null) return;
        try { File.Delete(path); }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
    }

    private void ForgetCheckpoint()
    {
        _documentGeneration++;
        DeleteCheckpoint(_checkpointPath);
        _checkpointPath = null;
        _checkpointRevision = 0;
        _captureFailed = false;
    }

    private void SetRecoverySource(Func<nint, InkStatus> restore)
    {
        ForgetCheckpoint();
        _restoreSource = restore;
    }

    private void SetLibraryRecoverySource(Guid projectId) =>
        SetRecoverySource(eng => WithGalleryIndex(() =>
            InkStoneNative.inkstone_library_open_project(_library, eng, InkUuid.FromGuid(projectId)), InkStatus.ErrInvalidState));

    internal void CaptureCheckpoint()
    {
        string path = Path.Combine(GalleryVault.DefaultDataRoot, "Library", "Recovery", $"{Guid.NewGuid():N}.inkstone");
        nint snapshot;
        ulong revision;
        long generation;
        long totalTicks = DebugLog.NowTicks();
        long waitTicks = totalTicks;
        if (DebugLog.Enabled) DebugLog.Trace("recovery", ">> capture_recovery（等待会话锁）");
        lock (_sync)
        {
            if (_disposed || _recovering || _engine == 0) return;
            generation = _documentGeneration;
            long captureTicks = DebugLog.NowTicks();
            InkStatus status = InkStoneNative.inkstone_doc_capture_recovery(_engine, _checkpointRevision, out snapshot, out revision);
            if (DebugLog.Enabled)
            {
                DebugLog.Trace("recovery", $"capture 等锁={DebugLog.MillisecondsBetween(waitTicks, captureTicks):0.000}ms " +
                    $"capture={DebugLog.MillisecondsSince(captureTicks):0.000}ms status={status} revision={revision}");
            }
            if (status != InkStatus.Ok) { ReportCheckpointFailure(); return; }
            if (snapshot == 0) return;
        }

        // The native snapshot owns only CPU data. Save in the background even if the
        // user opens another painting or the old GPU disappears during compression.
        long writeTicks = DebugLog.NowTicks();
        bool written = InkStoneNative.inkstone_doc_write_recovery(snapshot, path) == InkStatus.Ok;
        if (DebugLog.Enabled)
        {
            DebugLog.Trace("recovery", $"write_recovery 耗时={DebugLog.MillisecondsSince(writeTicks):0.000}ms " +
                $"written={written} 文件={Path.GetFileName(path)} 总耗时={DebugLog.MillisecondsSince(totalTicks):0.000}ms");
        }
        lock (_sync)
        {
            if (_disposed || generation != _documentGeneration || !written)
            {
                DeleteCheckpoint(path);
                if (!_disposed && generation == _documentGeneration && !written) ReportCheckpointFailure();
                return;
            }
            DeleteCheckpoint(_checkpointPath);
            _checkpointPath = path;
            _checkpointRevision = revision;
            _captureFailed = false;
        }
    }

    private void ReportCheckpointFailure()
    {
        if (!_captureFailed) NotificationReceived?.Invoke("自动恢复副本未能保存，将稍后重试。");
        _captureFailed = true;
    }

    // Called on the panel's UI thread. Do not publish an empty replacement engine
    // while restoration is pending. Normal save/close operations must see no document.
    internal bool RecoverDevice()
    {
        lock (_sync)
        {
            if (_disposed || (!_recovering && _engine == 0)) return false;
            if (!_recovering)
            {
                if (InkStoneNative.inkstone_engine_check_device(_engine) != InkStatus.ErrGpu) return false;
                var reason = InkStoneNative.GetLastError();
                try
                {
                    Directory.CreateDirectory(GalleryVault.DefaultDataRoot);
                    File.WriteAllText(Path.Combine(GalleryVault.DefaultDataRoot, "last-device-removal.log"),
                        $"{DateTimeOffset.Now:O} {reason}{Environment.NewLine}");
                }
                catch (IOException) { }
                catch (UnauthorizedAccessException) { }
                if (TryGetDocumentInfo(out var info) && info.IsDirty == 0 && info.HasFloatingTransform == 0)
                    ForgetCheckpoint(); // Undo may have returned all the way to the saved original.
                _recovering = true;
                ReleaseEngine();
                // A wand gesture owns GPU objects independently of the engine. Cancel it
                // before recreating D3D12's per-adapter singleton, even if creation needs a retry.
                DeviceLost?.Invoke();
                NotificationReceived?.Invoke("显卡连接已重置，正在恢复画稿。");
            }

            nint candidate = InkStoneNative.inkstone_engine_create(1, 1, 144, InkColorSpace.SRgb, 0);
            if (candidate == 0) return false;
            try
            {
                bool usedSourceFallback = false;
                InkStatus status;
                if (_checkpointPath is { } path)
                {
                    status = InkStoneNative.inkstone_doc_restore_recovery(candidate, path);
                    if (status is InkStatus.ErrIo or InkStatus.ErrFormat or InkStatus.ErrNotFound)
                    {
                        status = _restoreSource(candidate);
                        usedSourceFallback = status == InkStatus.Ok;
                    }
                }
                else status = _restoreSource(candidate);
                if (status != InkStatus.Ok) return false;
                if (usedSourceFallback)
                {
                    // Leave the unreadable file at its unique path for diagnosis.
                    _checkpointPath = null;
                    _checkpointRevision = 0;
                }
                _documentGeneration++; // Discard older snapshots still being compressed.
                if (_checkpointPath != null && InkStoneNative.inkstone_doc_get_info(candidate, out var restored) == InkStatus.Ok)
                    _checkpointRevision = restored.Revision;
                lock (_engineLifetime) _engine = candidate;
                candidate = 0;
                _recovering = false;
                RecoveryMessage = usedSourceFallback
                    ? "自动恢复副本无法读取，已重新打开上次保存的画稿。"
                    : "显卡已重新连接，画稿已恢复到最近保存的状态。";
                return true;
            }
            finally
            {
                if (candidate != 0) InkStoneNative.inkstone_engine_destroy(candidate);
            }
        }
    }
}
