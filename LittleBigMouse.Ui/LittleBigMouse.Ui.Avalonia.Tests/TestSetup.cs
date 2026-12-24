using System.Reactive.Concurrency;
using System.Runtime.CompilerServices;
using ReactiveUI.Builder;

namespace LittleBigMouse.Ui.Avalonia.Tests;

static class TestSetup
{
    // ReactiveUI 23 refuses WhenAnyValue before the builder ran; the app gets this
    // through Avalonia's UseReactiveUI, tests need the core services only. Same
    // initializer as LittleBigMouse.DisplayLayout.Tests.
    //
    // The app's main-thread scheduler is Avalonia's dispatcher: a view model changes its
    // collections on the thread that reads them. The default here would be the thread
    // pool, where a test reads a list while another thread rebuilds it.
    [ModuleInitializer]
    internal static void InitReactiveUI()
        => RxAppBuilder.CreateReactiveUIBuilder()
            .WithMainThreadScheduler(CurrentThreadScheduler.Instance)
            .WithCoreServices()
            .BuildApp();
}
