using HLab.Geo;
using HLab.Sys.Windows.API;
using LittleBigMouse.DisplayLayout.Dimensions;
using LittleBigMouse.DisplayLayout.Monitors;
using LittleBigMouse.Platform.Windows;
using LittleBigMouse.Plugins;

namespace LittleBigMouse.DisplayLayout.Tests;

/// <summary>
/// The shell's per-monitor wallpaper slots (<see cref="WallpaperSlots"/>), on both ends: the
/// writer (<see cref="WindowsWallpaperService.WriteImages"/>) and the preview read-back
/// (<see cref="WindowsWallpaperMapping.RebindSlotImages(WallpaperSlots.SlotPlan, IEnumerable{DisplaySource}, string?)"/>).
/// <para>
/// Everything runs against <see cref="FakeDesktop"/>, a scripted <see cref="IDesktopWallpaper"/>,
/// so it runs off Windows. What it encodes about the shell — the image filed under a device path
/// is painted on that monitor, whatever its position in the enumeration — was measured on a
/// two-monitor layout whose primary is the second listed slot.
/// </para>
/// <para>
/// The cases a single machine cannot be talked into: every enumeration order (the slot list is
/// not a property of the hardware, it is re-read on every write), re-enumeration between two
/// writes, a desktop someone else left crossed, a screen list ordered like the layout (primary
/// first) rather than like the shell, an enumeration longer than the desktop (unplugged monitors
/// still listed with an empty rectangle), rects off by a pixel of rounding. All of them are written
/// down here because "quit and reopen the app and the wallpaper is swapped again" is exactly a
/// second application of the same write.
/// </para>
/// </summary>
public class WallpaperSlotsTests
{
    // Primary at the origin, a portrait screen at its left, a landscape one at its right.
    static readonly WinDef.Rect Primary = new(0, 0, 1920, 1080);
    static readonly WinDef.Rect Left = new(-1080, -420, 0, 1500);
    static readonly WinDef.Rect Right = new(1920, 0, 3840, 1080);

    const string PathP = @"\\?\DISPLAY#PRI#1";
    const string PathL = @"\\?\DISPLAY#LEFT#1";
    const string PathR = @"\\?\DISPLAY#RIGHT#1";

    static readonly TimeSpan NoDelay = TimeSpan.Zero;

    // ---- Writer ------------------------------------------------------------------

    [Fact]
    public void Write_PrimaryListedSecond_FilesEachImageUnderItsOwnSlot()
    {
        // The layout that used to be written swapped: the primary is the second enumerated
        // slot. Each image must go through the path of its own screen, not of its neighbour.
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary));

        var applied = WindowsWallpaperService.WriteImages(desktop,
            [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP)], 2, NoDelay);

        Assert.True(applied);
        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("primary.png", desktop.Images[PathP]);
    }

    [Fact]
    public void Write_FailedWrite_IsRetriedOnceInPlace_AndNeverRerouted()
    {
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary)) { RejectWritesTo = { PathP } };

        var applied = WindowsWallpaperService.WriteImages(desktop,
            [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP)], 2, NoDelay);

        Assert.True(applied);
        // The left write landed and stayed.
        Assert.Equal("left.png", desktop.Images[PathL]);
        // The primary's image is retried under its own path, twice, nowhere else.
        Assert.Equal(2, desktop.Writes.Count(w => w is (PathP, "primary.png")));
        Assert.DoesNotContain(desktop.Writes, w => w is (PathL, "primary.png"));
    }

    [Fact]
    public void Write_IncompleteSnapshot_WritesTheReadableSlotsAndNothingElse()
    {
        // The Right rect cannot be read: the snapshot has a hole, so the device-path fallback
        // must not guess where an unclaimed screen belongs. Left is still certain.
        var desktop = new FakeDesktop((PathL, Left), (PathR, Right), (PathP, Primary))
        {
            RectFailures = { [PathR] = int.MaxValue },
        };

        var applied = WindowsWallpaperService.WriteImages(desktop, [Screen(Left, "left.png", PathL)], 3, NoDelay);

        Assert.True(applied);
        Assert.Equal([(PathL, "left.png")], desktop.Writes);
    }

    [Fact]
    public void Write_IncompleteSnapshot_NeverFallsBackThroughAPathItCouldNotSee()
    {
        // Right's rectangle cannot be read: the hole could be any monitor, so a device-path
        // fallback for a screen without a slot might land in it. With holes the fallback is off.
        var desktop = new FakeDesktop((PathL, Left), (PathR, Right), (PathP, Primary))
        {
            RectFailures = { [PathR] = int.MaxValue },
        };
        var elsewhere = new WinDef.Rect(5000, 0, 6000, 1000);

        WindowsWallpaperService.WriteImages(desktop,
        [
            Screen(Left, "left.png", PathL),
            Screen(elsewhere, "own.png", @"\\?\DISPLAY#OWN#1"),
        ], 3, NoDelay);

        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.DoesNotContain(desktop.Writes, w => w.Path == @"\\?\DISPLAY#OWN#1");
    }

    [Fact]
    public void Write_TransientFailedLookup_IsRetriedIntoAFullSnapshot()
    {
        var desktop = new FakeDesktop((PathL, Left), (PathR, Right), (PathP, Primary))
        {
            RectFailures = { [PathR] = 1 },
        };

        WindowsWallpaperService.WriteImages(desktop,
            [Screen(Left, "left.png", PathL), Screen(Right, "right.png", PathR), Screen(Primary, "primary.png", PathP)],
            3, NoDelay);

        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("right.png", desktop.Images[PathR]);
        Assert.Equal("primary.png", desktop.Images[PathP]);
    }

    [Fact]
    public void Write_StaleUnreadableEntry_DropsOutWhenEveryActiveMonitorWasRead()
    {
        // A listed slot that is not on the desktop (unplugged monitor) fails its rect lookup;
        // SM_CMONITORS says the two readable slots are the whole desktop.
        var desktop = new FakeDesktop((PathL, Left), (@"\\?\DISPLAY#GONE#1", Right), (PathP, Primary))
        {
            RectFailures = { [@"\\?\DISPLAY#GONE#1"] = int.MaxValue },
        };

        WindowsWallpaperService.WriteImages(desktop,
            [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP)], 2, NoDelay);

        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("primary.png", desktop.Images[PathP]);
    }

    [Fact]
    public void Write_ScreenWithoutASlot_FallsBackToItsDevicePath_OnlyWhenThatFilesNoSlot()
    {
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary));
        var elsewhere = new WinDef.Rect(5000, 0, 6000, 1000);

        WindowsWallpaperService.WriteImages(desktop,
        [
            Screen(Left, "left.png", PathL),
            Screen(Primary, "primary.png", PathP),
            Screen(elsewhere, "own.png", @"\\?\DISPLAY#OWN#1"),
            Screen(elsewhere, "collides.png", PathL),
        ], 2, NoDelay);

        Assert.Equal("own.png", desktop.Images[@"\\?\DISPLAY#OWN#1"]);
        Assert.DoesNotContain(desktop.Writes, w => w.Image == "collides.png");
    }

    [Fact]
    public void Write_NoEnumeration_FallsBackToEveryDevicePath()
    {
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary)) { CountFails = true };

        var applied = WindowsWallpaperService.WriteImages(desktop,
            [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP)], 2, NoDelay);

        Assert.True(applied);
        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("primary.png", desktop.Images[PathP]);
    }

    // ---- Repeat applications, re-enumeration, and the orders a machine will not show ---

    [Fact]
    public void Write_AppliedRepeatedly_StaysCorrect()
    {
        // "Quit and reopen": every start re-applies from scratch. A second application must
        // leave the desktop as it was, not shift the images one screen over again.
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary), (PathR, Right));
        ScreenWallpaper[] screens =
        [
            Screen(Left, "left.png", PathL),
            Screen(Primary, "primary.png", PathP),
            Screen(Right, "right.png", PathR),
        ];

        for (var pass = 1; pass <= 4; pass++)
        {
            Assert.True(WindowsWallpaperService.WriteImages(desktop, screens, 3, NoDelay));
            Assert.Equal("left.png", desktop.Images[PathL]);
            Assert.Equal("primary.png", desktop.Images[PathP]);
            Assert.Equal("right.png", desktop.Images[PathR]);
        }
    }

    [Fact]
    public void Write_CrossedDesktop_IsCorrectedByOneApply()
    {
        // Whatever the shell was left showing — here the images sit one screen off, the way an
        // older build wrote them — one apply must land every image on its own screen.
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary))
        {
            Images = { [PathL] = "primary.png", [PathP] = "left.png" },
        };

        Assert.True(WindowsWallpaperService.WriteImages(desktop,
            [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP)], 2, NoDelay));

        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("primary.png", desktop.Images[PathP]);
    }

    [Fact]
    public void Write_EveryEnumerationOrder_FilesEachImageUnderItsOwnSlot()
    {
        // The shell may list the three slots in any order: nothing about the hardware fixes it,
        // and the list is re-read on every write. All six orders must give the same desktop.
        var desks = new[] { PathL, PathP, PathR };

        foreach (var order in Permutations(desks))
        {
            var desktop = new FakeDesktop(order.Select(p => (p, RectOf(p))).ToArray());

            Assert.True(WindowsWallpaperService.WriteImages(desktop,
                [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP), Screen(Right, "right.png", PathR)],
                3, NoDelay), order.Length.ToString());

            Assert.Equal("left.png", desktop.Images[PathL]);
            Assert.Equal("primary.png", desktop.Images[PathP]);
            Assert.Equal("right.png", desktop.Images[PathR]);
        }
    }

    [Fact]
    public void Write_ReorderedEnumeration_StillFilesByIdentity()
    {
        // Two writes with the shell re-enumerating between them — the trigger a user reads as
        // "quitting that desktop manager changed the display slots". Pairing is by rectangle,
        // so the second write must reach the same screens as the first.
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary), (PathR, Right));
        ScreenWallpaper[] screens =
        [
            Screen(Left, "left.png", PathL),
            Screen(Primary, "primary.png", PathP),
            Screen(Right, "right.png", PathR),
        ];

        WindowsWallpaperService.WriteImages(desktop, screens, 3, NoDelay);
        desktop.Reorder(PathR, PathP, PathL);
        WindowsWallpaperService.WriteImages(desktop, screens, 3, NoDelay);

        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("primary.png", desktop.Images[PathP]);
        Assert.Equal("right.png", desktop.Images[PathR]);
    }

    [Fact]
    public void Write_SlotListGainingDetachedEntries_LeavesTheDesktopAsItWas()
    {
        // Unplugging a monitor between two applies grows the enumeration the shell hands out
        // (measured: two slots became four, the two added ones 0x0). The second apply must reach
        // the same screens and leave the desktop as the first one left it.
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary));
        ScreenWallpaper[] screens = [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP)];

        Assert.True(WindowsWallpaperService.WriteImages(desktop, screens, 2, NoDelay));

        desktop.AddSlot(@"\\?\DISPLAY#GONE-A#1", new WinDef.Rect(), detached: true);
        desktop.AddSlot(@"\\?\DISPLAY#GONE-B#1", new WinDef.Rect(), detached: true);

        Assert.True(WindowsWallpaperService.WriteImages(desktop, screens, 2, NoDelay));
        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("primary.png", desktop.Images[PathP]);
    }

    [Fact]
    public void Write_ScreensListedPrimaryFirst_KeepsIdentity()
    {
        // The layout numbers its zones primary first; the shell lists the portrait screen first.
        // The screen list order must not decide which slot an image goes to.
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary), (PathR, Right));

        WindowsWallpaperService.WriteImages(desktop,
        [
            Screen(Primary, "primary.png", PathP),
            Screen(Left, "left.png", PathL),
            Screen(Right, "right.png", PathR),
        ], 3, NoDelay);

        Assert.Equal("primary.png", desktop.Images[PathP]);
        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("right.png", desktop.Images[PathR]);
    }

    [Fact]
    public void Write_RectRoundedByOnePixel_StillMatchesItsScreen()
    {
        // GetMonitorRECT and the layout bounds can disagree by the fractional-pixel round-off
        // of a scaled desktop; a one-pixel drift must not send a screen to the fallback pass.
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary));
        var nudged = new Rect(Left.X + 1, Left.Y - 1, Left.Width, Left.Height);

        WindowsWallpaperService.WriteImages(desktop,
        [
            new ScreenWallpaper(nudged, "left.png", WallpaperStyle.Fill, null, PathL),
            Screen(Primary, "primary.png", PathP),
        ], 2, NoDelay);

        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("primary.png", desktop.Images[PathP]);
    }

    [Fact]
    public void Write_SlotThatMatchesNoScreen_IsLeftUntouched()
    {
        // A monitor the layout does not know (a virtual display adapter, a screen the editor
        // dropped): its slot keeps whatever it was showing.
        var desktop = new FakeDesktop((PathL, Left), (@"\\?\DISPLAY#VIRTUAL#1", Right), (PathP, Primary));

        WindowsWallpaperService.WriteImages(desktop,
            [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP)], 3, NoDelay);

        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("primary.png", desktop.Images[PathP]);
        Assert.DoesNotContain(desktop.Writes, w => w.Path == @"\\?\DISPLAY#VIRTUAL#1");
    }

    [Fact]
    public void Write_DetachedSlotsBesideTheLiveOnes_AreNeverWritten()
    {
        // Unplugged monitors stay in the shell's enumeration with an empty rectangle — measured
        // as four slots, two of them 0x0, on a desktop of two. One answers S_FALSE, one answers
        // OK with an empty rect; neither is a screen. Their stale pictures must survive, and no
        // write may land on them.
        var goneSoft = @"\\?\DISPLAY#GONE-SOFT#1";
        var goneEmpty = @"\\?\DISPLAY#GONE-EMPTY#1";
        var desktop = new FakeDesktop(
            (PathL, Left), (goneSoft, new WinDef.Rect()), (PathP, Primary), (goneEmpty, new WinDef.Rect()))
        {
            Detached = { goneSoft },
            Images =
            {
                [goneSoft] = "left.png",
                [goneEmpty] = "primary.png",
            },
        };

        var plan = PlanOf(desktop, 2);

        Assert.True(plan.Complete);
        Assert.Equal([PathL, PathP], plan.Slots.Select(s => s.DevicePath));

        Assert.True(WindowsWallpaperService.WriteImages(desktop,
            [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP)], 2, NoDelay));

        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("primary.png", desktop.Images[PathP]);
        // The stale pictures of the unplugged monitors are left where they were.
        Assert.Equal("left.png", desktop.Images[goneSoft]);
        Assert.Equal("primary.png", desktop.Images[goneEmpty]);
        Assert.DoesNotContain(desktop.Writes, w => w.Path == goneSoft || w.Path == goneEmpty);
    }

    [Fact]
    public void Write_SingleScreenBesideDetachedSlots_StillFilesItsImage()
    {
        // After one of two monitors is unplugged the shell keeps listing it, so the write sees
        // one live slot and three historical ones. The live screen must still get its image.
        var gone = new[] { @"\\?\DISPLAY#GONE-A#1", @"\\?\DISPLAY#GONE-B#1", @"\\?\DISPLAY#GONE-C#1" };
        var desktop = new FakeDesktop(
            (PathP, Primary), (gone[0], new WinDef.Rect()), (gone[1], new WinDef.Rect()), (gone[2], new WinDef.Rect()))
        {
            Detached = { gone[0], gone[1], gone[2] },
        };

        Assert.True(WindowsWallpaperService.WriteImages(desktop,
            [Screen(Primary, "primary.png", PathP)], 1, NoDelay));

        Assert.Equal("primary.png", desktop.Images[PathP]);
        Assert.DoesNotContain(desktop.Writes, w => gone.Contains(w.Path));
    }

    [Fact]
    public void Write_SolidColourScreen_ClearsItsSlot()
    {
        // A screen with no image shows the desktop colour: the slot is written empty, not
        // skipped (skipping would leave the previous picture on that screen).
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary));

        WindowsWallpaperService.WriteImages(desktop,
        [
            Screen(Left, "left.png", PathL),
            new ScreenWallpaper(new Rect(Primary.X, Primary.Y, Primary.Width, Primary.Height),
                null, WallpaperStyle.Fill, null, PathP),
        ], 2, NoDelay);

        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("", desktop.Images[PathP]);
    }

    [Fact]
    public void Write_SnapshotThatDoesNotAddUp_LeavesTheDesktopUntouched()
    {
        // Enumerated, but two slots failed their lookup while one monitor is missing: a write
        // could land on an unknown screen. Doing nothing is the only safe answer.
        var reads = new List<WallpaperSlots.SlotRead>
        {
            new(PathP, Primary, ""),
            new(PathL, null, null),
            new(PathR, null, null),
        };
        var desktop = new FakeDesktop((PathP, Primary), (PathL, Left), (PathR, Right))
        {
            RectFailures = { [PathL] = int.MaxValue, [PathR] = int.MaxValue },
        };

        var applied = WindowsWallpaperService.WriteImages(desktop,
            [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP)], 2, NoDelay);

        Assert.False(applied);
        Assert.Empty(desktop.Writes);
        Assert.Null(WallpaperSlots.Plan(reads, 2));
    }

    [Fact]
    public void Write_EveryWriteRejected_ReportsNothingApplied()
    {
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary))
        {
            RejectWritesTo = { PathL, PathP },
        };

        var applied = WindowsWallpaperService.WriteImages(desktop,
            [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP)], 2, NoDelay);

        Assert.False(applied);
        Assert.Empty(desktop.Images);
    }

    [Fact]
    public void Write_NoScreens_WritesNothing()
    {
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary));

        Assert.False(WindowsWallpaperService.WriteImages(desktop, [], 2, NoDelay));
        Assert.Empty(desktop.Writes);
    }

    // ---- Preview read-back -------------------------------------------------------

    [Fact]
    public void Preview_PhotoAndSolidColor_PaintsThePhotoOnce()
    {
        // On screen: the primary shows the photo, the left a solid colour. The device-path
        // read-back and the registry both say "photo" for the two of them.
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary))
        {
            Images = { [PathL] = "", [PathP] = @"C:\photo.png" },
        };
        var left = Source("L", Left, @"C:\photo.png");
        var primary = Source("P", Primary, @"C:\photo.png");

        WindowsWallpaperMapping.RebindSlotImages(PlanOf(desktop, 2), [left, primary], @"C:\photo.png");

        Assert.Equal("", left.WallpaperPath);
        Assert.Equal(@"C:\photo.png", primary.WallpaperPath);
    }

    [Fact]
    public void Preview_FadeTransient_KeepsTheRegistryFallback()
    {
        // During the fade every slot reads "": the registry holds the incoming image.
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary))
        {
            Images = { [PathL] = "", [PathP] = "" },
        };
        var left = Source("L", Left, @"C:\new.png");
        var primary = Source("P", Primary, @"C:\new.png");

        WindowsWallpaperMapping.RebindSlotImages(PlanOf(desktop, 2), [left, primary], @"C:\new.png");

        Assert.Equal(@"C:\new.png", left.WallpaperPath);
        Assert.Equal(@"C:\new.png", primary.WallpaperPath);
    }

    [Fact]
    public void Preview_AttributesEachImageToItsOwnSlot()
    {
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary))
        {
            Images = { [PathL] = @"C:\a.png", [PathP] = @"C:\b.png" },
        };
        var left = Source("L", Left, "");
        var primary = Source("P", Primary, "");

        WindowsWallpaperMapping.RebindSlotImages(PlanOf(desktop, 2), [left, primary], @"C:\b.png");

        Assert.Equal(@"C:\a.png", left.WallpaperPath);
        Assert.Equal(@"C:\b.png", primary.WallpaperPath);
    }

    [Fact]
    public void Preview_UnreadableImage_KeepsTheDevicePathReadBack()
    {
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary))
        {
            Images = { [PathL] = @"C:\a.png", [PathP] = @"C:\b.png" },
            ImageReadFailures = { PathL },
        };
        var left = Source("L", Left, @"C:\a.png");
        var primary = Source("P", Primary, @"C:\b.png");

        WindowsWallpaperMapping.RebindSlotImages(PlanOf(desktop, 2), [left, primary], "");

        // The left slot could not be read: the left source keeps the device-path read-back
        // rather than being blanked as a solid colour.
        Assert.Equal(@"C:\a.png", left.WallpaperPath);
        Assert.Equal(@"C:\b.png", primary.WallpaperPath);
    }

    [Fact]
    public void Preview_SourceInAHole_KeepsItsReadBack_AndTheOthersStillBind()
    {
        // The left slot's rectangle could not be read: the preview cannot know what that monitor
        // shows, so that source keeps the device-path read-back — but a hole must not stop the
        // slots that were read from being bound.
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary))
        {
            RectFailures = { [PathL] = int.MaxValue },
        };
        var left = Source("L", Left, @"C:\a.png");
        var primary = Source("P", Primary, @"C:\stale.png");

        WindowsWallpaperMapping.RebindSlotImages(PlanOf(desktop, 2), [left, primary], @"C:\b.png");

        Assert.Equal(@"C:\a.png", left.WallpaperPath);
        Assert.Equal(@"C:\b.png", primary.WallpaperPath);
    }

    [Fact]
    public void Preview_SlotOrderDifferentFromScreenOrder_AttributesByRect()
    {
        // The preview must mirror the desktop, not the enumeration: the sources arrive in the
        // layout's order (primary first) while the shell lists the portrait screen first.
        var desktop = new FakeDesktop((PathL, Left), (PathP, Primary), (PathR, Right))
        {
            Images =
            {
                [PathL] = @"C:\a.png",
                [PathP] = @"C:\b.png",
                [PathR] = @"C:\c.png",
            },
        };
        var primary = Source("P", Primary, @"C:\c.png");
        var left = Source("L", Left, @"C:\c.png");
        var right = Source("R", Right, @"C:\c.png");

        WindowsWallpaperMapping.RebindSlotImages(PlanOf(desktop, 3), [primary, left, right], @"C:\c.png");

        Assert.Equal(@"C:\b.png", primary.WallpaperPath);
        Assert.Equal(@"C:\a.png", left.WallpaperPath);
        Assert.Equal(@"C:\c.png", right.WallpaperPath);
    }

    // ---- Plan ----------------------------------------------------------------------

    [Fact]
    public void Plan_PrimaryListedSecond_KeepsFilingOrder()
    {
        var plan = PlanOf(new FakeDesktop((PathL, Left), (PathP, Primary)), 2);

        Assert.Equal([PathL, PathP], plan.Slots.Select(s => s.DevicePath));
        Assert.True(plan.Complete);
    }

    [Fact]
    public void Plan_ThreeMonitorsPrimaryInTheMiddle_KeepsFilingOrder()
    {
        var plan = PlanOf(new FakeDesktop((PathR, Right), (PathP, Primary), (PathL, Left)), 3);

        Assert.Equal([PathR, PathP, PathL], plan.Slots.Select(s => s.DevicePath));
        Assert.True(plan.Complete);
    }

    [Fact]
    public void Plan_DetachedEntryBesideAFailedLookup_KeepsTheCertainSlots()
    {
        // Three active monitors (Left, Right, Primary) and a historical one. The historical
        // one answers S_FALSE (not attached), Right fails: Right is the hole, not the
        // historical entry.
        var desktop = new FakeDesktop((PathL, Left), (@"\\?\DISPLAY#OLD#1", new WinDef.Rect()), (PathR, Right), (PathP, Primary))
        {
            Detached = { @"\\?\DISPLAY#OLD#1" },
            RectFailures = { [PathR] = int.MaxValue },
        };

        var plan = PlanOf(desktop, 3);

        Assert.False(plan.Complete);
        Assert.Equal([PathL, PathP], plan.Slots.Select(s => s.DevicePath));
    }

    [Fact]
    public void Plan_DetachedSlotsBesideAFailedLookup_KeepTheSnapshotUsable()
    {
        // Two live monitors, two historical 0x0 slots, one lookup that fails. The holes are
        // counted against the desktop alone; if the extra entries were counted as readable the
        // snapshot would no longer add up and every write would stop.
        var gone = new[] { @"\\?\DISPLAY#GONE-A#1", @"\\?\DISPLAY#GONE-B#1" };
        var desktop = new FakeDesktop(
            (PathL, Left), (PathR, Right), (PathP, Primary), (gone[0], new WinDef.Rect()), (gone[1], new WinDef.Rect()))
        {
            Detached = { gone[0], gone[1] },
            RectFailures = { [PathR] = int.MaxValue },
        };

        var plan = PlanOf(desktop, 3);

        Assert.False(plan.Complete);
        Assert.Equal([PathL, PathP], plan.Slots.Select(s => s.DevicePath));

        // The two certain screens are still written.
        Assert.True(WindowsWallpaperService.WriteImages(desktop,
            [Screen(Left, "left.png", PathL), Screen(Primary, "primary.png", PathP)], 3, NoDelay));
        Assert.Equal("left.png", desktop.Images[PathL]);
        Assert.Equal("primary.png", desktop.Images[PathP]);
    }

    [Fact]
    public void Plan_CountThatDoesNotAddUp_IsUnusable()
    {
        // Two unreadable slots, one missing monitor: which one is on the desktop is unknown.
        var reads = new List<WallpaperSlots.SlotRead>
        {
            new(PathP, Primary, ""),
            new(PathL, null, null),
            new(PathR, null, null),
        };

        Assert.Null(WallpaperSlots.Plan(reads, 2));
    }

    [Fact]
    public void Plan_SingleHole_KeepsTheSlotsAroundIt()
    {
        var reads = new List<WallpaperSlots.SlotRead>
        {
            new(PathL, Left, "l"),
            new(PathP, null, null),
            new(PathR, Right, "r"),
        };

        var plan = WallpaperSlots.Plan(reads, 3)!;

        Assert.False(plan.Complete);
        Assert.Equal([PathL, PathR], plan.Slots.Select(s => s.DevicePath));
    }

    // ---- Helpers -------------------------------------------------------------------

    static WallpaperSlots.SlotPlan PlanOf(FakeDesktop desktop, int active)
        => WallpaperSlots.Plan(WallpaperSlots.Read(desktop)!, active)!;

    static WinDef.Rect RectOf(string path) => path switch
    {
        PathL => Left,
        PathP => Primary,
        PathR => Right,
        _ => throw new ArgumentOutOfRangeException(nameof(path)),
    };

    static IEnumerable<string[]> Permutations(string[] items)
    {
        if (items.Length <= 1)
        {
            yield return items;
            yield break;
        }

        foreach (var head in items)
            foreach (var rest in Permutations(items.Where(i => i != head).ToArray()))
                yield return rest.Prepend(head).ToArray();
    }

    static ScreenWallpaper Screen(WinDef.Rect rect, string image, string deviceId)
        => new(new Rect(rect.X, rect.Y, rect.Width, rect.Height), image, WallpaperStyle.Fill, null, deviceId);

    static DisplaySource Source(string id, WinDef.Rect rect, string wallpaper)
    {
        var source = new DisplaySource(id) { WallpaperPath = wallpaper };
        source.InPixel.Set(new Rect(rect.X, rect.Y, rect.Width, rect.Height));
        return source;
    }

    /// <summary>A scripted shell: slots in filing order, with injectable failures.</summary>
    sealed class FakeDesktop(params (string Path, WinDef.Rect Rect)[] slots) : IDesktopWallpaper
    {
        /// <summary>The filing order, which the shell may hand out differently on every read.</summary>
        (string Path, WinDef.Rect Rect)[] _slots = slots;

        /// <summary>Re-enumerates the same monitors in another order.</summary>
        public void Reorder(params string[] paths)
            => _slots = paths.Select(p => _slots.First(s => s.Path == p)).ToArray();

        /// <summary>Appends a slot, as the shell does when a monitor is unplugged and still listed.</summary>
        public void AddSlot(string path, WinDef.Rect rect, bool detached = false)
        {
            _slots = _slots.Append((path, rect)).ToArray();
            if (detached) Detached.Add(path);
        }

        public Dictionary<string, string> Images { get; } = [];
        public List<(string Path, string Image)> Writes { get; } = [];
        public HashSet<string> RejectWritesTo { get; } = [];
        public HashSet<string> ImageReadFailures { get; } = [];
        /// <summary>Per path, how many GetMonitorRECT calls fail before it succeeds.</summary>
        public Dictionary<string, int> RectFailures { get; } = [];
        public bool CountFails { get; init; }
        /// <summary>Paths whose GetMonitorRECT answers S_FALSE: listed, not attached.</summary>
        public HashSet<string> Detached { get; } = [];

        public HResult SetWallpaper(string monitorId, string wallpaper)
        {
            Writes.Add((monitorId, wallpaper));
            if (RejectWritesTo.Contains(monitorId)) return HResult.Fail;
            Images[monitorId] = wallpaper;
            return HResult.Ok;
        }

        public HResult GetWallpaper(string monitorId, ref string wallpaper)
        {
            if (ImageReadFailures.Contains(monitorId)) return HResult.Fail;
            wallpaper = Images.GetValueOrDefault(monitorId, "");
            return HResult.Ok;
        }

        public HResult GetMonitorDevicePathAt(uint monitorIndex, ref string monitorId)
        {
            monitorId = _slots[monitorIndex].Path;
            return HResult.Ok;
        }

        public HResult GetMonitorDevicePathCount(ref uint count)
        {
            if (CountFails) return HResult.Fail;
            count = (uint)_slots.Length;
            return HResult.Ok;
        }

        public HResult GetMonitorRECT(string monitorId, ref WinDef.Rect displayRect)
        {
            if (Detached.Contains(monitorId)) return HResult.False;
            if (RectFailures.TryGetValue(monitorId, out var left) && left > 0)
            {
                RectFailures[monitorId] = left - 1;
                return HResult.Fail;
            }
            displayRect = _slots.First(s => s.Path == monitorId).Rect;
            return HResult.Ok;
        }

        public HResult SetBackgroundColor(uint color) => HResult.Ok;
        public HResult GetBackgroundColor(ref uint color) => HResult.Ok;
        public HResult SetPosition(DesktopWallpaperPosition position) => HResult.Ok;
        public HResult GetPosition(ref DesktopWallpaperPosition position) => HResult.Ok;
        public HResult SetSlideshow(IShellItemArray items) => throw new NotSupportedException();
        public HResult GetSlideshow(ref IShellItemArray items) => throw new NotSupportedException();
        public HResult SetSlideshowOptions(DesktopSlideshowOptions options, uint slideshowTick) => throw new NotSupportedException();
        public HResult GetSlideshowOptions(out DesktopSlideshowOptions options, out uint slideshowTick) => throw new NotSupportedException();
        public HResult AdvanceSlideshow(string monitorId, DesktopSlideshowDirection direction) => throw new NotSupportedException();
        public HResult GetStatus(ref DesktopSlideshowState state) => throw new NotSupportedException();
        public HResult Enable(bool enable) => throw new NotSupportedException();
    }
}
