using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Diagnostics.Tracing;
using System.Globalization;
using System.Linq;

namespace InkStone.App.Diagnostics;

/// <summary>
/// Samples the runtime's GC events so a field log can show which types are being
/// allocated most, why collections start, and what each collection promoted.
/// Uses the built-in <see cref="EventListener"/> only — no external tracing tool
/// is needed on the reporter's machine.
/// </summary>
internal sealed class GcEventListener : EventListener
{
    private const int MaxPendingStarts = 64;

    private readonly ConcurrentDictionary<string, AllocationSample> _allocations = new(StringComparer.Ordinal);
    private readonly ConcurrentQueue<CollectionStart> _starts = new();
    private readonly object _heapGate = new();
    private string _lastHeapStats = string.Empty;

    protected override void OnEventSourceCreated(EventSource source)
    {
        if (source.Name == "Microsoft-Windows-DotNETRuntime")
        {
            // 0x1 = GC keyword.
            EnableEvents(source, EventLevel.Verbose, (EventKeywords)0x1);
        }
    }

    protected override void OnEventWritten(EventWrittenEventArgs e)
    {
        // Runtime event names carry version suffixes (GCAllocationTick_V4), so match
        // on the prefix rather than the exact name.
        string? name = e.EventName;
        if (name is null) return;

        if (name.StartsWith("GCAllocationTick", StringComparison.Ordinal))
        {
            string? type = PayloadString(e, "TypeName");
            if (string.IsNullOrEmpty(type)) return;
            long bytes = PayloadLong(e, "AllocationAmount");
            _allocations.AddOrUpdate(
                type,
                _ => new AllocationSample(1, bytes),
                (_, sample) => new AllocationSample(sample.Count + 1, sample.Bytes + bytes));
        }
        else if (name.StartsWith("GCStart", StringComparison.Ordinal))
        {
            // GCStart payload: Count, Depth (0=Gen0..2=Gen2), Reason, Type, ClrInstanceID.
            _starts.Enqueue(new CollectionStart(PayloadInt(e, "Reason"), PayloadInt(e, "Depth"),
                PayloadInt(e, "Type")));
            while (_starts.Count > MaxPendingStarts) _starts.TryDequeue(out _);
        }
        else if (name.StartsWith("GCHeapStats", StringComparison.Ordinal))
        {
            // GCHeapStats payload: per-generation sizes and promotions, then
            // FinalizationPromotedSize/Count, PinnedObjectCount, SinkBlockCount,
            // GCHandleCount, ClrInstanceID.
            string stats = string.Create(CultureInfo.InvariantCulture,
                $"g0={Mb(PayloadLong(e, "GenerationSize0"))} g1={Mb(PayloadLong(e, "GenerationSize1"))} " +
                $"g2={Mb(PayloadLong(e, "GenerationSize2"))} loh={Mb(PayloadLong(e, "GenerationSize3"))} " +
                $"finalizePromoted={PayloadLong(e, "FinalizationPromotedCount")} " +
                $"pinned={PayloadLong(e, "PinnedObjectCount")} " +
                $"handles={PayloadLong(e, "GCHandleCount")} " +
                $"promoted0={Mb(PayloadLong(e, "TotalPromotedSize0"))} " +
                $"promoted1={Mb(PayloadLong(e, "TotalPromotedSize1"))} " +
                $"promoted2={Mb(PayloadLong(e, "TotalPromotedSize2"))}");
            lock (_heapGate) { _lastHeapStats = stats; }
        }
    }

    /// <summary>Top allocated types since the previous call, with sample count and bytes.</summary>
    public string SnapshotAllocations()
    {
        // Snapshot with the dictionary's own ToArray: LINQ would size its destination
        // from ICollection.CopyTo, which throws when allocation events add keys in
        // between, and an unhandled exception here would take down the process.
        var snapshot = _allocations.ToArray();
        _allocations.Clear();
        if (snapshot.Length == 0) return string.Empty;
        var parts = snapshot
            .OrderByDescending(static pair => pair.Value.Bytes)
            .Take(8)
            .Select(static pair =>
                $"{ShortName(pair.Key)}x{pair.Value.Count}/{Mb(pair.Value.Bytes)}")
            .ToArray();
        return string.Join(' ', parts);
    }

    /// <summary>Collection start reasons since the previous call.</summary>
    public string SnapshotStarts()
    {
        if (_starts.IsEmpty) return string.Empty;
        var parts = new List<string>(8);
        while (_starts.TryDequeue(out var start) && parts.Count < 8)
        {
            parts.Add($"{ReasonName(start.Reason)}/g{start.Generation}/{(start.Type == 1 ? "bg" : "fg")}");
        }
        return string.Join(' ', parts);
    }

    /// <summary>Most recent GCHeapStats line, or empty if no collection completed yet.</summary>
    public string SnapshotHeapStats()
    {
        lock (_heapGate)
        {
            string stats = _lastHeapStats;
            _lastHeapStats = string.Empty;
            return stats;
        }
    }

    private static string Mb(long bytes) =>
        (bytes / 1048576.0).ToString("0.00", CultureInfo.InvariantCulture) + "MB";

    private static string? PayloadString(EventWrittenEventArgs e, string name)
    {
        if (e.PayloadNames is not { } names || e.Payload is not { } payload) return null;
        for (int i = 0; i < names.Count && i < payload.Count; i++)
        {
            if (string.Equals(names[i], name, StringComparison.Ordinal)) return payload[i] as string;
        }
        return null;
    }

    private static int PayloadInt(EventWrittenEventArgs e, string name)
    {
        long value = PayloadLong(e, name);
        return value is < int.MinValue or > int.MaxValue ? -1 : (int)value;
    }

    private static long PayloadLong(EventWrittenEventArgs e, string name)
    {
        if (e.PayloadNames is not { } names || e.Payload is not { } payload) return 0;
        for (int i = 0; i < names.Count && i < payload.Count; i++)
        {
            if (!string.Equals(names[i], name, StringComparison.Ordinal)) continue;
            try { return Convert.ToInt64(payload[i], CultureInfo.InvariantCulture); }
            catch (Exception ex) when (ex is FormatException or InvalidCastException or OverflowException)
            {
                return 0;
            }
        }
        return 0;
    }

    private static string ReasonName(int reason) => reason switch
    {
        0 => "AllocSmall",
        1 => "Induced",
        2 => "LowMemory",
        3 => "Empty",
        4 => "AllocLarge",
        5 => "OutOfSpaceSOH",
        6 => "OutOfSpaceLOH",
        7 => "InducedNotForced",
        8 => "Internal",
        9 => "InternalLowMemory",
        10 => "InternalRecordLowMemory",
        11 => "InternalRecordHighMemory",
        _ => $"Reason{reason}",
    };

    private static string ShortName(string type)
    {
        string name = type.StartsWith("System.", StringComparison.Ordinal) ? type[7..] : type;
        int cut = name.LastIndexOfAny(['.', '+', '`']);
        if (cut >= 0 && cut + 1 < name.Length) name = name[(cut + 1)..];
        return name.Length > 40 ? name[..40] : name;
    }

    private readonly record struct AllocationSample(long Count, long Bytes);

    private readonly record struct CollectionStart(int Reason, int Generation, int Type);
}
