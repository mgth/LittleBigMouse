using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Http;
using System.Reactive.Linq;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Input;
using Avalonia.Controls;
using Avalonia.Platform;
using Avalonia.Threading;
using HLab.Mvvm.Annotations;
using HLab.Mvvm.ReactiveUI;
using LittleBigMouse.Plugins;
using LittleBigMouse.Plugins.Localization;
using ReactiveUI;

namespace LittleBigMouse.Ui.Avalonia.Updater;


public class ApplicationUpdaterViewModel : ViewModel, IApplicationUpdater
{
    IMvvmService _mvvm;
    readonly IMajorAnnouncementStore _announcements;

    public ApplicationUpdaterViewModel(IMvvmService mvvm) : this(mvvm, new MajorAnnouncementStore())
    {
    }

    internal ApplicationUpdaterViewModel(IMvvmService mvvm, IMajorAnnouncementStore announcements)
    {
        _mvvm = mvvm;
        _announcements = announcements;
        _newVersionFound = this.WhenAnyValue(
            e => e.CurrentVersion,
            e => e.NewVersion,
            (o, n) => ReleaseCatalog.IsNewer(n, o))
            .ToProperty(this, e => e.NewVersionFound);

        _nextMajorFound = this.WhenAnyValue(e => e.NextMajor)
            .Select(next => next is not null)
            .ToProperty(this, e => e.NextMajorFound);

        _nextMajorText = this.WhenAnyValue(e => e.NextMajor)
            .Select(next => next is null
                ? ""
                : LbmLocalizer.Current.Format("Updater.NextMajor.Text", next.Version))
            .ToProperty(this, e => e.NextMajorText);

        UpdateCommand = ReactiveCommand.Create(Update, this.WhenAnyValue(e => e.NewVersionFound));
        OpenNextMajorCommand = ReactiveCommand.Create(OpenNextMajor, this.WhenAnyValue(e => e.NextMajorFound));
    }
    public object MainIcon { get; } = new WindowIcon(AssetLoader.Open(new Uri("avares://LittleBigMouse.Ui.Avalonia/Assets/lbm-logo.ico")));

    public void Show()
    {
        var view = new ApplicationUpdaterView
        {
            DataContext = this
        };
        view.ShowDialog(null);
    }

    public double Progress
    {
        get => _progress;
        set => this.RaiseAndSetIfChanged(ref _progress, value);
    }
    double _progress;

    public bool Updated
    {
        get => _updated;
        set => this.RaiseAndSetIfChanged(ref _updated, value);
    }
    bool _updated;

    public Version CurrentVersion { get; } = GetVersion();

    static Version GetVersion()
    {
        try
        {
            var file = Process.GetCurrentProcess().MainModule?.FileName;
            var v = FileVersionInfo.GetVersionInfo(file).FileVersion;
            return Version.TryParse(v, out var version) ? version : new Version();
        }
        catch (FileNotFoundException)
        {
            return new Version();
        }
    }

    public Version NewVersion
    {
        get => _newVersion;
        set => this.RaiseAndSetIfChanged(ref _newVersion, value);
    }
    Version _newVersion = new Version();

    public string Url
    {
        get => _url;
        set => this.RaiseAndSetIfChanged(ref _url, value);
    }
    string _url;

    public string FileName
    {
        get => _fileName;
        set => this.RaiseAndSetIfChanged(ref _fileName, value);
    }
    string _fileName;

    public string Message
    {
        get => _message;
        set => this.RaiseAndSetIfChanged(ref _message, value);
    }
    string _message;

    public ICommand UpdateCommand { get; }

    public bool NewVersionFound => _newVersionFound.Value;
    readonly ObservableAsPropertyHelper<bool> _newVersionFound;

    /// <summary>
    /// The newest release of a later major, if there is one. It is announced with a link
    /// to its page and never becomes <see cref="NewVersion"/>: the Update button stays
    /// within the installed version's own major (<see cref="ReleaseCatalog"/>).
    /// </summary>
    public ReleaseOffer? NextMajor
    {
        get => _nextMajor;
        set => this.RaiseAndSetIfChanged(ref _nextMajor, value);
    }
    ReleaseOffer? _nextMajor;

    public bool NextMajorFound => _nextMajorFound.Value;
    readonly ObservableAsPropertyHelper<bool> _nextMajorFound;

    public string NextMajorText => _nextMajorText.Value;
    readonly ObservableAsPropertyHelper<string> _nextMajorText;

    public ICommand OpenNextMajorCommand { get; }

    void OpenNextMajor()
    {
        if (NextMajor is not { PageUrl.Length: > 0 } next) return;
        try
        {
            // UseShellExecute routes to the OS opener. The address was checked to be one
            // of this project's release pages when the list was read.
            Process.Start(new ProcessStartInfo(next.PageUrl) { UseShellExecute = true });
        }
        catch (Win32Exception error)
        {
            Console.Error.WriteLine($"Updater: could not open {next.PageUrl}: {error.Message}");
        }
    }

    void Update()
    {
        var filename = Url.Split('/').Last(); //FileName.Replace("{version}", NewVersion.ToString());
        var path = Path.GetTempPath() + filename;

        var thread = new Thread(() =>
        {
            var client = new WebClient();
            client.DownloadProgressChanged += DownloadProgressChanged;
            client.DownloadFileCompleted += DownloadFileCompleted;
            client.DownloadFileAsync(new Uri(Url), path);
        });
        thread.Start();
    }

    void DownloadProgressChanged(object sender, DownloadProgressChangedEventArgs e)
    {
        var bytesIn = double.Parse(e.BytesReceived.ToString());
        var totalBytes = double.Parse(e.TotalBytesToReceive.ToString());
        Progress = bytesIn / totalBytes * 100;
    }

    void DownloadFileCompleted(object sender, AsyncCompletedEventArgs e)
    {
        RunUpdate();
    }

    void RunUpdate()
    {
        var filename = Url.Split('/').Last(); //FileName.Replace("{version}", NewVersion.ToString());
        var path = Path.GetTempPath() + filename;
        var startInfo = new ProcessStartInfo(path) { Verb = "runas" };
        try
        {
            Process.Start(startInfo);
            Updated = true;

            Dispatcher.UIThread.BeginInvokeShutdown(DispatcherPriority.Normal);
        }
        catch (Win32Exception)
        {
            Message = LbmLocalizer.Current.Get("Updater.UpdateFailed");
        }
        catch (WebException)
        {
            Message = LbmLocalizer.Current.Get("Updater.DownloadFailed");
        }
    }

    public async Task CheckVersion()
    {
        JsonNode? json;
        try
        {
            using var client = new HttpClient();

            client.DefaultRequestHeaders.Add("User-Agent", "LittleBigMouse");
            var r = await client.GetAsync(ReleaseCatalog.ReleasesUrl);
            json = JsonNode.Parse(await r.Content.ReadAsStringAsync());
        }
        catch (Exception error) when (error is HttpRequestException or TaskCanceledException or JsonException)
        {
            // No network, or an answer that is not a list: nothing is known, which is not
            // an error worth failing the startup this check is part of.
            Console.Error.WriteLine($"Updater: the list of releases could not be read: {error.Message}");
            return;
        }

        var choice = ReleaseCatalog.Choose(json, CurrentVersion);

        if (choice.SameMajor is { } update)
        {
            NewVersion = update.Version;
            Message = update.Notes;
            Url = update.InstallerUrl;
        }

        NextMajor = choice.NextMajor;
    }

    /// <summary>
    /// The GitHub releases only carry the Windows installer, and <see cref="RunUpdate"/>
    /// downloads that asset and executes it. Everywhere else the app is installed by a
    /// package manager (AUR, ...) which owns the update path — so the check is skipped
    /// entirely rather than offering to download and run an .exe.
    /// </summary>
    public bool IsSupported => OperatingSystem.IsWindows();

    public async Task CheckUpdateAsync(bool show)
    {
        if (!IsSupported) return;

        if(show)
        {
            var updaterView = new ApplicationUpdaterView
            {
                DataContext = this
            };
            updaterView.Show();
        }

        await CheckVersion();

        // Unasked, the window opens for an update, and once for each later major the
        // first time it is seen. After that the announcement is only read by someone who
        // opens the window themselves.
        var shown = show;
        if (!show && ReleaseCatalog.OpensUnasked(NewVersionFound, NextMajor, _announcements.LastAnnouncedMajor))
        {
            var updaterView = new ApplicationUpdaterView
            {
                DataContext = this
            };
            updaterView.Show();
            shown = true;
        }

        if (shown && NextMajor is { } next && next.Version.Major > _announcements.LastAnnouncedMajor)
            _announcements.Remember(next.Version.Major);
    }
    
}