#nullable enable
using System;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading;
using HLab.Geo;
using HLab.Sys.Windows.API;

namespace LittleBigMouse.Platform.Windows;

/// <summary>
/// The shell's per-monitor wallpaper slots, read in filing order.
/// <para>
/// <c>GetMonitorDevicePathAt</c> lists one slot per monitor device path, and <c>SetWallpaper</c>
/// paints the image filed under that path on that very monitor: the enumeration order is how the
/// shell lists its slots, not a second order to compensate for. Measured on a two-monitor layout
/// whose primary is the <em>second</em> listed slot (a portrait screen at its left occupies the
/// first): an image written through the portrait slot's path showed on the portrait screen, one
/// written through the primary's path showed on the primary. Reordering here — the "primary
/// first, then filing order" theory this file used to encode — puts every image one screen off.
/// </para>
/// <para>
/// The association is therefore positional and identity, and both ends rely on it: the writer,
/// to file each image under the slot of its own screen; the reader, to attribute a slot's image
/// to the screen that path names.
/// </para>
/// <para>
/// A slot that could not be read must keep its position: dropping it would compact the list and
/// shift every later slot. It is kept as a hole, and a snapshot with holes is not
/// <see cref="SlotPlan.Complete"/> — the writing fallback must then avoid paths that may belong
/// to a hole it could not see.
/// </para>
/// </summary>
internal static class WallpaperSlots
{
    /// <summary>One readable slot: the path it is filed under, that monitor's rect, its image.</summary>
    /// <param name="ImagePath">
    /// What <c>GetWallpaper</c> returned for this slot: "" for a solid colour (or the fade
    /// transient), <c>null</c> when the call itself failed.
    /// </param>
    internal readonly record struct Slot(string DevicePath, WinDef.Rect Rect, string? ImagePath);

    /// <summary>
    /// The raw read of one enumerated slot, failures included: <see cref="DevicePath"/> is null
    /// when <c>GetMonitorDevicePathAt</c> failed, <see cref="Rect"/> when <c>GetMonitorRECT</c>
    /// did, <see cref="ImagePath"/> when <c>GetWallpaper</c> did.
    /// </summary>
    internal readonly record struct SlotRead(string? DevicePath, WinDef.Rect? Rect, string? ImagePath)
    {
        /// <summary>A lookup failed: the slot may be an active monitor we cannot place.</summary>
        public bool Unknown => DevicePath is null || Rect is null;

        /// <summary>Read fine, with an empty rectangle: listed but not on the desktop.</summary>
        public bool Inactive => !Unknown && IsEmpty(Rect!.Value);
    }

    /// <summary>
    /// The snapshot of one read. <see cref="Slots"/> is every readable slot that is on the
    /// desktop, in filing order — the paths an independent write must not collide with.
    /// <see cref="Complete"/> is false when some active slot could not be read.
    /// </summary>
    internal sealed record SlotPlan(IReadOnlyList<Slot> Slots, bool Complete)
    {
        /// <summary>True when a write through <paramref name="devicePath"/> would land in a slot of this plan.</summary>
        public bool Files(string devicePath)
            => Slots.Any(s => string.Equals(s.DevicePath, devicePath, StringComparison.OrdinalIgnoreCase));
    }

    /// <summary>
    /// Reads every enumerated slot in filing order, keeping failed lookups in place.
    /// Null when the shell cannot even count its monitors.
    /// </summary>
    internal static List<SlotRead>? Read(IDesktopWallpaper desktop)
    {
        uint count = 0;
        if (desktop.GetMonitorDevicePathCount(ref count) != HResult.Ok) return null;

        var reads = new List<SlotRead>((int)count);
        for (uint i = 0; i < count; i++)
        {
            var devicePath = "";
            if (desktop.GetMonitorDevicePathAt(i, ref devicePath) != HResult.Ok || devicePath is null)
            {
                reads.Add(new SlotRead(null, null, null));
                continue;
            }

            // S_FALSE is the documented answer for a monitor that is not attached: a stale
            // entry, read as an empty rectangle (Inactive). Only another failure may hide an
            // active monitor.
            WinDef.Rect rect = new();
            var found = desktop.GetMonitorRECT(devicePath, ref rect);
            if (found == HResult.False)
            {
                reads.Add(new SlotRead(devicePath, new WinDef.Rect(), null));
                continue;
            }
            if (found != HResult.Ok)
            {
                reads.Add(new SlotRead(devicePath, null, null));
                continue;
            }

            var imagePath = "";
            var image = desktop.GetWallpaper(devicePath, ref imagePath) == HResult.Ok ? imagePath ?? "" : null;

            reads.Add(new SlotRead(devicePath, rect, image));
        }

        return reads;
    }

    /// <summary>
    /// Keeps every readable slot of the desktop in filing order, with no reordering: slot
    /// <c>k</c> belongs to the screen its path names (see the type summary for the measurement).
    /// <para>
    /// <paramref name="activeMonitors"/> (the desktop monitor count, <c>SM_CMONITORS</c>) tells an
    /// unreadable slot that is an active monitor from a stale entry: when every active monitor
    /// has been read, the unreadable ones are not on the desktop and drop out; when exactly the
    /// unreadable ones are missing, they stay as holes. Any other count makes the snapshot
    /// unusable: null.
    /// </para>
    /// </summary>
    internal static SlotPlan? Plan(IReadOnlyList<SlotRead> reads, int activeMonitors)
    {
        var known = reads.Count(r => !r.Unknown && !r.Inactive);
        var unknown = reads.Count(r => r.Unknown);

        // Active monitors in filing order; null marks a hole.
        List<Slot?> active;
        if (unknown == 0 || known == activeMonitors)
        {
            active = reads.Where(r => !r.Unknown && !r.Inactive).Select(ToSlot).ToList();
        }
        else if (activeMonitors > 0 && known + unknown == activeMonitors)
        {
            active = reads.Where(r => !r.Inactive).Select(r => r.Unknown ? null : ToSlot(r)).ToList();
        }
        else
        {
            return null;
        }

        if (active.Count == 0) return null;

        return new SlotPlan(active.OfType<Slot>().ToList(), active.All(s => s is not null));

        static Slot? ToSlot(SlotRead r) => new Slot(r.DevicePath!, r.Rect!.Value, r.ImagePath);
    }

    /// <summary>
    /// Reads and plans, retrying a snapshot that has holes or does not add up: a lookup that
    /// fails transiently usually succeeds a moment later, and writing from a full snapshot
    /// beats skipping a screen. Returns the last plan (possibly incomplete) or null.
    /// <paramref name="enumerated"/> is false when the shell could not enumerate at all.
    /// </summary>
    internal static SlotPlan? ReadPlan(IDesktopWallpaper desktop, int activeMonitors, int attempts,
        out bool enumerated, TimeSpan? retryDelay = null)
    {
        SlotPlan? plan = null;
        enumerated = false;

        for (var attempt = 0; attempt < Math.Max(1, attempts); attempt++)
        {
            if (attempt > 0) Thread.Sleep(retryDelay ?? TimeSpan.FromMilliseconds(50));

            if (Read(desktop) is not { } reads) continue;
            enumerated = true;

            plan = Plan(reads, activeMonitors);
            if (plan is { Complete: true }) return plan;
        }

        return plan;
    }

    /// <summary>Number of monitors on the desktop (<c>SM_CMONITORS</c>), 0 off Windows or on failure.</summary>
    internal static int ActiveMonitorCount()
    {
        if (!OperatingSystem.IsWindows()) return 0;
        try
        {
            return GetSystemMetrics(SmCMonitors);
        }
        catch (Exception)
        {
            return 0;
        }
    }

    const int SmCMonitors = 80;

    [DllImport("user32.dll")]
    static extern int GetSystemMetrics(int index);

    static bool IsEmpty(WinDef.Rect rect) => rect.Right <= rect.Left || rect.Bottom <= rect.Top;

    /// <summary>True when the layout bounds cover that monitor rect (integer rounding tolerant).</summary>
    internal static bool Covers(WinDef.Rect rect, Rect bounds)
        => Math.Abs(rect.X - bounds.X) < 2 && Math.Abs(rect.Y - bounds.Y) < 2
           && Math.Abs(rect.Width - bounds.Width) < 2 && Math.Abs(rect.Height - bounds.Height) < 2;
}
