using System;
using System.Collections.Generic;
using LittleBigMouse.DisplayLayout.Monitors;

namespace LittleBigMouse.Plugins;

/// <summary>
/// Platform seam: builds the neutral <see cref="MonitorsLayout"/> model from the current
/// system. Each platform provides its own implementation (Windows reads the Win32 display
/// tree; a future Linux one reads RandR/DRM). The UI depends only on this interface and on
/// the model it returns — the model IS the abstraction, there is no intermediate data layer.
/// </summary>
public interface ILayoutFactory
{
    /// <summary>Enumerate the system and build a fresh layout (caller owns/disposes it).</summary>
    MonitorsLayout Create();

    /// <summary>
    /// A cheap fingerprint of the current display configuration (attached monitors + geometry +
    /// DPI + primary), read without the full <see cref="Create"/> enumeration. Two identical
    /// consecutive reads mean the OS has finished reconfiguring — used to react to a display
    /// change once it has settled, instead of waiting a fixed delay. Empty string if unavailable.
    /// </summary>
    string DisplaySignature();

    /// <summary>
    /// The desktop displays a built layout does not cover: every display the system currently
    /// has on the desktop that has no attached, active source in <paramref name="layout"/>.
    /// Empty means the layout is complete. A non-empty answer means it was built from a device
    /// tree that had not caught up yet (seen right after a wake), and handing it to the engine
    /// as-is turns the missing monitor into a wall. Platforms that cannot tell return empty.
    /// </summary>
    IReadOnlyCollection<string> DisplaysMissingFrom(IMonitorsLayout layout) => [];

    /// <summary>
    /// Raised when the platform detects a display configuration change on its own — used where
    /// no daemon reports them (Linux: sysfs plug polling). May fire on a background thread.
    /// The Windows implementation never raises it: display changes arrive through the daemon's
    /// DisplayChanged event, which owns unhook/settle semantics there.
    /// </summary>
    event EventHandler? DisplayChanged;

    /// <summary>
    /// Raised when the OS desktop wallpaper changes. May fire on a background thread — the handler
    /// must marshal to the UI thread before touching the model (e.g. via <see cref="UpdateWallpaper"/>).
    /// </summary>
    event EventHandler? WallpaperChanged;

    /// <summary>
    /// Re-read the current desktop wallpaper into an already-built layout, in place (no
    /// teardown): only the wallpaper path/style/background of the live sources are refreshed,
    /// preserving any in-progress layout edits. Called when <see cref="WallpaperChanged"/> fires.
    /// </summary>
    void UpdateWallpaper(MonitorsLayout layout);
}
