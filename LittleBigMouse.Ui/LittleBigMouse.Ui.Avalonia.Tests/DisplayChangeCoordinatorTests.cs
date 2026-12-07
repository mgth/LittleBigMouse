using LittleBigMouse.Ui.Avalonia.Main;
using Xunit;

namespace LittleBigMouse.Ui.Avalonia.Tests;

/// <summary>
/// What the coordinator is for is <em>not</em> rebuilding. A display change arrives as a burst
/// while the OS is still moving, and every filter here exists because rebuilding once per event
/// was tried and cost something real: a fully-wired layout generation dropped per spurious
/// event is what fills gigabytes over a storm (#412), and a rebuild skipped without re-hooking
/// is what leaves the engine stopped ("blue") after a monitor's power-save blink.
/// <para>
/// The timings are shrunk to the millisecond so a burst can be replayed in a test; the
/// generation counter that collapses it does not depend on how long the windows are.
/// </para>
/// </summary>
public sealed class DisplayChangeCoordinatorTests
{
    static readonly DisplayChangeTimings Fast = new(DebounceMs: 1, StabilityStepMs: 1, StabilityMaxSteps: 4);

    /// <summary>
    /// A display configuration under test: what it reads as, and a record of what was asked of
    /// it. <see cref="Signature"/> is what a real factory would return from a cheap probe.
    /// </summary>
    sealed class Display
    {
        public string Signature { get; set; } = "one-monitor";
        public bool Suspended { get; set; }
        public int SignatureReads { get; private set; }
        public int Rebuilds { get; private set; }
        public int Starts { get; private set; }
        public int Reconciles { get; private set; }

        public string Read()
        {
            SignatureReads++;
            return Signature;
        }

        public void Rebuild() => Rebuilds++;

        public Task StartAsync()
        {
            Starts++;
            return Task.CompletedTask;
        }

        public Task ReconcileAsync()
        {
            Reconciles++;
            return Task.CompletedTask;
        }
    }

    static DisplayChangeCoordinator Over(Display display) => new(
        display.Read,
        () => display.Suspended,
        display.Rebuild,
        display.StartAsync,
        display.ReconcileAsync,
        Fast);

    [Fact]
    public async Task TheFirstChangeAlwaysRebuilds()
    {
        var display = new Display();
        var coordinator = Over(display);

        await coordinator.NotifyAsync();

        Assert.Equal(1, display.Rebuilds);
        Assert.Equal(1, display.Starts);
        Assert.Equal("one-monitor", coordinator.LastBuiltSignature);
    }

    [Fact]
    public async Task ABurstOfChangesCollapsesIntoASingleRebuild()
    {
        // Every notification increments the generation before it awaits anything, so by the
        // time the debounce expires only the last one still matches — which is the whole of the
        // trailing debounce. Ten WM_DISPLAYCHANGE, one layout.
        var display = new Display();
        var coordinator = Over(display);

        var burst = Enumerable.Range(0, 10).Select(_ => coordinator.NotifyAsync()).ToArray();
        await Task.WhenAll(burst);

        Assert.Equal(1, display.Rebuilds);
        Assert.Equal(1, display.Starts);
    }

    [Fact]
    public async Task ABurstThatKeepsChangingTheConfigurationStillRebuildsOnce()
    {
        // The realistic wake-from-sleep shape: the events arrive while the configuration is
        // still moving under them. Only the final, settled signature must be built.
        var display = new Display();
        var coordinator = Over(display);

        var burst = new List<Task>();
        foreach (var step in new[] { "detaching", "one-monitor", "two-monitors" })
        {
            display.Signature = step;
            burst.Add(coordinator.NotifyAsync());
        }

        await Task.WhenAll(burst);

        Assert.Equal(1, display.Rebuilds);
        Assert.Equal("two-monitors", coordinator.LastBuiltSignature);
    }

    [Fact]
    public async Task AConfigurationThatSettlesBackToItselfIsReHookedNotRebuilt()
    {
        // A monitor's DPMS power-save blink, a mode re-apply, a stray broadcast: the signature
        // is the one already built. Rebuilding would drop a live layout generation for nothing —
        // but the daemon unhooked itself over the change, so somebody has to re-hook.
        var display = new Display();
        var coordinator = Over(display);

        await coordinator.NotifyAsync();
        await coordinator.NotifyAsync();

        Assert.Equal(1, display.Rebuilds);
        Assert.Equal(1, display.Reconciles);
    }

    [Fact]
    public async Task AChangedConfigurationRebuildsAgain()
    {
        var display = new Display();
        var coordinator = Over(display);

        await coordinator.NotifyAsync();
        display.Signature = "two-monitors";
        await coordinator.NotifyAsync();

        Assert.Equal(2, display.Rebuilds);
        Assert.Equal(0, display.Reconciles);
        Assert.Equal("two-monitors", coordinator.LastBuiltSignature);
    }

    [Fact]
    public async Task WhileTheDisplayIsOffNothingIsEvenRead()
    {
        // Not "rebuild and discard": the point is that no work starts at all. There is no
        // desktop to fingerprint, and the daemon's Resumed reconciles once there is.
        var display = new Display { Suspended = true };
        var coordinator = Over(display);

        await coordinator.NotifyAsync();

        Assert.Equal(0, display.SignatureReads);
        Assert.Equal(0, display.Rebuilds);
        Assert.Equal(0, display.Reconciles);
    }

    [Fact]
    public async Task ADisplayGoingOffMidSettleDropsTheRebuild()
    {
        // Suspended arrived while this change was being settled. The daemon has unhooked; the
        // desktop it describes no longer exists.
        var display = new Display();
        var coordinator = Over(display);

        var pending = coordinator.NotifyAsync();
        display.Suspended = true;
        await pending;

        Assert.Equal(0, display.Rebuilds);
        Assert.Equal("", coordinator.LastBuiltSignature);
    }

    [Fact]
    public async Task RefreshRebuildsWhatTheGuardWouldHaveSkipped()
    {
        // The tray's Refresh (#443): the escape hatch for a change the automatic detection
        // missed. It must go through the idempotence guard, not around and back into it — so it
        // also realigns the built signature, or the next event would rebuild on its account.
        var display = new Display();
        var coordinator = Over(display);

        await coordinator.NotifyAsync();
        await coordinator.RefreshAsync();

        Assert.Equal(2, display.Rebuilds);
        Assert.Equal(2, display.Starts);

        await coordinator.NotifyAsync();
        Assert.Equal(2, display.Rebuilds);
        Assert.Equal(1, display.Reconciles);
    }

    [Fact]
    public async Task RefreshDoesNothingWhileTheDisplayIsOff()
    {
        var display = new Display { Suspended = true };
        var coordinator = Over(display);

        await coordinator.RefreshAsync();

        Assert.Equal(0, display.Rebuilds);
    }

    [Fact]
    public async Task AFlappingConfigurationDoesNotHangTheSettleLoop()
    {
        // A signature that never repeats would loop forever without the step cap. It builds
        // whatever it last saw rather than hanging: a wrong layout is recoverable, a frozen UI
        // is not.
        var flapping = 0;
        var display = new Display();
        var coordinator = new DisplayChangeCoordinator(
            () => $"flap-{flapping++}",
            () => display.Suspended,
            display.Rebuild,
            display.StartAsync,
            display.ReconcileAsync,
            Fast);

        await coordinator.NotifyAsync().WaitAsync(TimeSpan.FromSeconds(5));

        Assert.Equal(1, display.Rebuilds);
    }

    // --- Incomplete builds (a wake where the device tree lags behind the desktop) ----------

    static readonly DisplayChangeTimings FastRetry =
        Fast with { IncompleteRetryMs = 1, IncompleteMaxRetries = 3 };

    const string Primary = @"\\.\DISPLAY1";

    // The real failure, replayed: three monitors woke up, the signature (EnumDisplayMonitors)
    // already listed all three, but the device tree the layout is built from did not have the
    // primary yet. The engine got a two-monitor layout with the primary missing — a wall in the
    // middle of the desk — and because the three-monitor signature was recorded as built, every
    // later display event settled to it and re-served the broken layout until a manual Refresh.
    static DisplayChangeCoordinator Over(Display display, Queue<string[]> missingPerBuild, List<string>? log = null) => new(
        display.Read,
        () => display.Suspended,
        display.Rebuild,
        display.StartAsync,
        display.ReconcileAsync,
        FastRetry,
        () => missingPerBuild.Count > 0 ? missingPerBuild.Dequeue() : [],
        message => log?.Add(message));

    [Fact]
    public async Task ABuildMissingADesktopDisplayIsRebuiltUntilComplete()
    {
        var display = new Display { Signature = "three-monitors" };
        var log = new List<string>();
        var coordinator = Over(display, new([[Primary], [Primary]]), log);

        await coordinator.NotifyAsync();

        Assert.Equal(3, display.Rebuilds);
        Assert.Equal(3, display.Starts);
        Assert.Equal("three-monitors", coordinator.LastBuiltSignature);
        Assert.Equal(2, log.Count);
        Assert.Contains(Primary, log[0]);
    }

    [Fact]
    public async Task AnIncompleteBuildIsNeverRecordedSoTheNextChangeRebuildsInsteadOfReServingIt()
    {
        // Retries exhausted and still short: the layout is the best we have and stays started,
        // but the signature is left unrecorded. The next display event must rebuild, not take
        // the idempotence shortcut back to the broken layout.
        var display = new Display { Signature = "three-monitors" };
        var stillMissing = new Queue<string[]>(Enumerable.Repeat(new[] { Primary }, 4));
        var coordinator = Over(display, stillMissing);

        await coordinator.NotifyAsync();

        Assert.Equal(4, display.Rebuilds); // the build + 3 retries, then it gives up
        Assert.Equal("", coordinator.LastBuiltSignature);

        await coordinator.NotifyAsync();

        Assert.Equal(5, display.Rebuilds);
        Assert.Equal(0, display.Reconciles);
        Assert.Equal("three-monitors", coordinator.LastBuiltSignature);
    }

    [Fact]
    public async Task AConfigurationAlreadyGivenUpOnGetsOneBuildNotAnotherRoundOfRetries()
    {
        // A display the platform never models (some virtual display drivers): every build is
        // short. Retrying it on every later display event — an HDR TV's power-save blinks fire
        // them by the hundred — would multiply the layout generations #412 is about.
        var display = new Display { Signature = "three-monitors" };
        var neverCovered = new Queue<string[]>(Enumerable.Repeat(new[] { Primary }, 100));
        var coordinator = Over(display, neverCovered);

        await coordinator.NotifyAsync();
        Assert.Equal(4, display.Rebuilds);

        await coordinator.NotifyAsync();
        Assert.Equal(5, display.Rebuilds);

        // A different configuration is a fresh case and earns its retries again.
        display.Signature = "two-monitors";
        await coordinator.NotifyAsync();
        Assert.Equal(9, display.Rebuilds);
    }

    [Fact]
    public async Task ANewerChangeTakesOverAPendingRetry()
    {
        var display = new Display { Signature = "three-monitors" };
        var missing = new Queue<string[]>([[Primary]]);
        var checks = 0;
        var coordinator = new DisplayChangeCoordinator(
            display.Read,
            () => display.Suspended,
            display.Rebuild,
            display.StartAsync,
            display.ReconcileAsync,
            Fast with { IncompleteRetryMs = 1000, IncompleteMaxRetries = 3 },
            () =>
            {
                checks++;
                return missing.Count > 0 ? missing.Dequeue() : [];
            });

        var first = coordinator.NotifyAsync();
        while (checks == 0) await Task.Delay(1); // the short build has been checked
        await coordinator.NotifyAsync(); // lands while the first one waits to retry
        await first;

        Assert.Equal(2, display.Rebuilds); // the short build, then the newer change's complete one
        Assert.Equal("three-monitors", coordinator.LastBuiltSignature);
    }

    [Fact]
    public async Task ADisplayGoingOffDropsAPendingRetry()
    {
        var display = new Display { Signature = "three-monitors" };
        var missing = new Queue<string[]>(Enumerable.Repeat(new[] { Primary }, 10));
        var checks = 0;
        var coordinator = new DisplayChangeCoordinator(
            display.Read,
            () => display.Suspended,
            display.Rebuild,
            display.StartAsync,
            display.ReconcileAsync,
            Fast with { IncompleteRetryMs = 1000, IncompleteMaxRetries = 3 },
            () =>
            {
                checks++;
                return missing.Count > 0 ? missing.Dequeue() : [];
            });

        var pending = coordinator.NotifyAsync();
        while (checks == 0) await Task.Delay(1);
        display.Suspended = true;
        await pending;

        Assert.Equal(1, display.Rebuilds);
        Assert.Equal("", coordinator.LastBuiltSignature);
    }

    [Fact]
    public async Task RefreshAlsoRefusesToRecordAnIncompleteBuild()
    {
        var display = new Display { Signature = "three-monitors" };
        var missing = new Queue<string[]>([[Primary]]);
        var coordinator = Over(display, missing);

        await coordinator.RefreshAsync();

        Assert.Equal(2, display.Rebuilds);
        Assert.Equal("three-monitors", coordinator.LastBuiltSignature);
    }
}
