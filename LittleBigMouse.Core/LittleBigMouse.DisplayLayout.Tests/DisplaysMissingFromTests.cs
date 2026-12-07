using DynamicData;
using LittleBigMouse.DisplayLayout.Dimensions;
using LittleBigMouse.DisplayLayout.Monitors;
using LittleBigMouse.Platform.Windows;
using Xunit;

namespace LittleBigMouse.DisplayLayout.Tests;

/// <summary>
/// Which desktop displays a built layout fails to cover. "Covered" has to mean exactly what
/// turns a source into a zone, or the check either misses the wall it exists to catch, or
/// cries wolf on a healthy desktop and turns every display change into a round of rebuilds.
/// </summary>
public sealed class DisplaysMissingFromTests
{
    static readonly string[] Desktop = [@"\\.\DISPLAY1", @"\\.\DISPLAY2", @"\\.\DISPLAY3"];

    static (PhysicalMonitor Monitor, PhysicalSource Source) Add(
        MonitorsLayout layout, string id, string? gdiName, bool attached = true)
    {
        var monitor = new PhysicalMonitor(id, layout, new PhysicalMonitorModel($"PNP-{id}"));
        var source = new PhysicalSource($"DEV-{id}", monitor,
            new DisplaySource($"SRC-{id}") { DisplayName = gdiName!, AttachedToDesktop = attached });

        monitor.Sources.Add(source);
        monitor.ActiveSource = source;
        layout.AddOrUpdatePhysicalMonitor(monitor);
        layout.AddOrUpdatePhysicalSource(source);
        return (monitor, source);
    }

    static MonitorsLayout ThreeMonitors()
    {
        var layout = new MonitorsLayout(new ILayoutOptions.Design());
        Add(layout, "MSI", @"\\.\DISPLAY2");
        Add(layout, "SAM", @"\\.\DISPLAY1");
        Add(layout, "LEN", @"\\.\DISPLAY3");
        return layout;
    }

    [Fact]
    public void AHealthyLayoutMissesNothing()
    {
        Assert.Empty(WindowsLayoutFactory.MissingFrom(ThreeMonitors(), Desktop));
    }

    [Fact]
    public void AMonitorTheDeviceTreeDidNotReportIsMissing()
    {
        // The wake failure: the primary is on the desktop but not in the layout at all.
        var layout = new MonitorsLayout(new ILayoutOptions.Design());
        Add(layout, "MSI", @"\\.\DISPLAY2");
        Add(layout, "LEN", @"\\.\DISPLAY3");

        Assert.Equal([@"\\.\DISPLAY1"], WindowsLayoutFactory.MissingFrom(layout, Desktop));
    }

    [Fact]
    public void AMonitorReportedAsNotAttachedIsMissing()
    {
        // Present in the tree, but without AttachedToDesktop it never becomes a zone.
        var layout = new MonitorsLayout(new ILayoutOptions.Design());
        Add(layout, "MSI", @"\\.\DISPLAY2");
        Add(layout, "SAM", @"\\.\DISPLAY1", attached: false);
        Add(layout, "LEN", @"\\.\DISPLAY3");

        Assert.Equal([@"\\.\DISPLAY1"], WindowsLayoutFactory.MissingFrom(layout, Desktop));
    }

    [Fact]
    public void OnlyTheActiveSourceCovers()
    {
        // A monitor with a stale second source: if the active one is the detached source, the
        // attached one does not make a zone, so the display is not covered.
        var layout = ThreeMonitors();
        var sam = layout.PhysicalMonitors.Single(m => m.Id == "SAM");
        var stale = new PhysicalSource("DEV-SAM-OLD", sam,
            new DisplaySource("SRC-SAM-OLD") { DisplayName = @"\\.\DISPLAY9", AttachedToDesktop = false });
        sam.Sources.Add(stale);
        layout.AddOrUpdatePhysicalSource(stale);
        sam.ActiveSource = stale;

        Assert.Equal([@"\\.\DISPLAY1"], WindowsLayoutFactory.MissingFrom(layout, Desktop));
    }

    [Fact]
    public void AnExcludedMonitorIsDeliberatelyZonelessNotMissing()
    {
        var layout = ThreeMonitors();
        layout.PhysicalMonitors.Single(m => m.Id == "LEN").ExcludedFromLayout = true;

        Assert.Empty(WindowsLayoutFactory.MissingFrom(layout, Desktop));
    }

    [Fact]
    public void NamesCompareWithoutCase()
    {
        Assert.Empty(WindowsLayoutFactory.MissingFrom(
            ThreeMonitors(), [@"\\.\display1", @"\\.\Display2", @"\\.\DISPLAY3"]));
    }
}
