using System.Runtime.InteropServices;
using HLab.Geo;
using HLab.Sys.Windows.API;
using HLab.Sys.Windows.Monitors;
using HLab.Sys.Windows.Monitors.Factory;

namespace LittleBigMouse.DisplayLayout.Tests;

public class MonitorWallpaperTests
{
    [Fact]
    public void MissingDesktopWallpaper_ClearsStalePathsAndKeepsTheDisplayGeometry()
    {
        var bounds = new Rect(-1920, 0, 1920, 1080);
        var adapter = new PhysicalAdapter { MonitorArea = bounds, WallpaperPath = "old.jpg" };
        var root = new DisplayDevice { Children = { adapter } };

        root.UpdateWallpaper(_ => throw new COMException("Class not registered", unchecked((int)0x80040154)));

        Assert.Same(adapter, Assert.Single(root.AllChildren<PhysicalAdapter>()));
        Assert.Equal(bounds, adapter.MonitorArea);
        Assert.Null(adapter.WallpaperPath);
    }

    [Fact]
    public void AvailableDesktopWallpaper_MapsByBoundsAndClearsOnlyUnmatchedPaths()
    {
        var primary = new PhysicalAdapter { MonitorArea = new Rect(0, 0, 1920, 1080), WallpaperPath = "old.jpg" };
        var left = new PhysicalAdapter { MonitorArea = new Rect(-1920, 0, 1920, 1080) };
        var root = new DisplayDevice { Children = { primary, left } };

        root.UpdateWallpaper(report =>
        {
            report(new WindowsWallpaperHelper.WallpaperPerMonitorInfo
            {
                Rect = new WinDef.Rect(-1920, 0, 0, 1080),
                FilePath = "left.jpg",
                Position = DesktopWallpaperPosition.Fit,
                Background = 0x123456
            });
            return default;
        });

        Assert.Equal("left.jpg", left.WallpaperPath);
        Assert.Equal(DesktopWallpaperPosition.Fit, left.WallpaperPosition);
        Assert.Equal(0x123456u, left.Background);
        Assert.Null(primary.WallpaperPath);
    }

    [Fact]
    public void OtherComErrors_StillPropagate()
    {
        var error = new COMException("Unrelated failure", (int)HResult.Fail);
        var root = new DisplayDevice();

        Assert.Same(error, Assert.Throws<COMException>(() => root.UpdateWallpaper(_ => throw error)));
    }
}
