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


/// <summary>
/// The window the updater's own window belongs to, if one is open: the configuration
/// window. Owned, the updater stays above it and only above it.
/// </summary>
public delegate Window? UpdaterOwner();

public class ApplicationUpdaterViewModel : ViewModel, IApplicationUpdater
{
    IMvvmService _mvvm;
    readonly IMajorAnnouncementStore _announcements;
    readonly UpdaterOwner _owner;

    public ApplicationUpdaterViewModel(IMvvmService mvvm, UpdaterOwner owner)
        : this(mvvm, new MajorAnnouncementStore(), owner)
    {
    }

    internal ApplicationUpdaterViewModel(IMvvmService mvvm, IMajorAnnouncementStore announcements, UpdaterOwner owner)
    {
        _mvvm = mvvm;
        _announcements = announcements;
        _owner = owner;
        _newVersionFound = this.WhenAnyValue(
            e => e.CurrentVersion,
            e => e.NewVersion,
            (o, n) => ReleaseCatalog.IsNewer(n, o))
            .ToProperty(this, e => e.NewVersionFound);

        _nextMajorFound = this.WhenAnyValue(e => e.NextMajor)
            .Select(next => next is not null)
            .ToProperty(this, e => e.NextMajorFound);

        UpdateCommand = ReactiveCommand.Create(Update, this.WhenAnyValue(e => e.NewVersionFound));
        OpenNextMajorCommand = ReactiveCommand.Create(OpenNextMajor, this.WhenAnyValue(e => e.NextMajorFound));
    }
    public object MainIcon { get; } = new WindowIcon(AssetLoader.Open(new Uri("avares://LittleBigMouse.Ui.Avalonia/Assets/lbm-logo.ico")));

    public void Show() => Open();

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
        set
        {
            // Anything set from outside (release notes) is not a text of ours to translate.
            _status = null;
            SetMessage(value);
        }
    }
    string _message;

    void SetMessage(string value) => this.RaiseAndSetIfChanged(ref _message, value, nameof(Message));

    /// <summary>
    /// The application's own text in <see cref="Message"/>, as a key and its arguments, so
    /// that it is translated again when the display language changes.
    /// </summary>
    (string Key, object?[] Args)? _status;

    void Say(string key, params object?[] args)
    {
        _status = (key, args);
        SetMessage(LbmLocalizer.Current.Format(key, args));
    }

    public ICommand UpdateCommand { get; }

    /// <summary>
    /// The last check could not read the list (no network, GitHub refusing, an answer
    /// that is not a list): the window says so instead of an online version of 0.0.
    /// </summary>
    public bool CheckFailed
    {
        get => _checkFailed;
        set => this.RaiseAndSetIfChanged(ref _checkFailed, value);
    }
    bool _checkFailed;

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
        set
        {
            this.RaiseAndSetIfChanged(ref _nextMajor, value);
            NextMajorText = Announcement(value);
        }
    }
    ReleaseOffer? _nextMajor;

    static string Announcement(ReleaseOffer? next) => next is null
        ? ""
        : LbmLocalizer.Current.Format("Updater.NextMajor.Text", next.Version);

    public bool NextMajorFound => _nextMajorFound.Value;
    readonly ObservableAsPropertyHelper<bool> _nextMajorFound;

    public string NextMajorText
    {
        get => _nextMajorText;
        private set => this.RaiseAndSetIfChanged(ref _nextMajorText, value);
    }
    string _nextMajorText = "";

    /// <summary>The texts this view-model writes itself, in the language now displayed.</summary>
    void Translate()
    {
        NextMajorText = Announcement(NextMajor);
        if (_status is { } status) SetMessage(LbmLocalizer.Current.Format(status.Key, status.Args));
    }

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
            Say("Updater.UpdateFailed");
        }
        catch (WebException)
        {
            Say("Updater.DownloadFailed");
        }
    }

    /// <summary>
    /// Reads every page of the list and chooses from all of it. <c>false</c> when the list
    /// could not be read: <see cref="CheckFailed"/> is then set and <see cref="Message"/>
    /// says why, for a window that shows it.
    /// </summary>
    public async Task<bool> CheckVersion()
    {
        JsonArray releases;
        try
        {
            releases = await ReadReleases();
        }
        catch (Exception error) when (error is HttpRequestException or TaskCanceledException
                                          or JsonException or ReleaseListException)
        {
            // Nothing is known, which is not an error worth failing the startup this check
            // is part of; a window opened by the user says it.
            Console.Error.WriteLine($"Updater: the list of releases could not be read: {error.Message}");
            CheckFailed = true;
            Say("Updater.CheckFailed", error.Message);
            return false;
        }

        CheckFailed = false;
        var choice = ReleaseCatalog.Choose(releases, CurrentVersion);

        if (choice.SameMajor is { } update)
        {
            NewVersion = update.Version;
            Message = update.Notes;
            Url = update.InstallerUrl;
        }
        else if (_status is not null)
        {
            // A failure an earlier check reported is not true any more.
            Message = "";
        }

        NextMajor = choice.NextMajor;
        return true;
    }

    sealed class ReleaseListException(string message) : Exception(message);

    /// <summary>
    /// Every page GitHub links from <see cref="ReleaseCatalog.ReleasesUrl"/>, as one list.
    /// A page refused or not a list fails the whole check: never "up to date" on part of
    /// the list.
    /// </summary>
    static async Task<JsonArray> ReadReleases()
    {
        using var client = new HttpClient();
        client.DefaultRequestHeaders.Add("User-Agent", "LittleBigMouse");

        var all = new JsonArray();
        string? url = ReleaseCatalog.ReleasesUrl;
        for (var page = 0; url is not null; page++)
        {
            if (page == ReleaseCatalog.MaxPages)
                throw new ReleaseListException($"GitHub lists more than {ReleaseCatalog.MaxPages} pages of releases");

            using var response = await client.GetAsync(url);
            if (!response.IsSuccessStatusCode)
                throw new ReleaseListException($"GitHub answered {(int)response.StatusCode} {response.ReasonPhrase}");

            if (JsonNode.Parse(await response.Content.ReadAsStringAsync()) is not JsonArray list)
                throw new ReleaseListException("GitHub's answer is not a list of releases");
            foreach (var release in list)
                all.Add(release?.DeepClone());

            url = ReleaseCatalog.NextPage(
                response.Headers.TryGetValues("Link", out var links) ? string.Join(",", links) : null);
        }
        return all;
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

        // Asked, the window opens at once and fills in when the answer comes.
        var view = show ? Open() : null;

        if (!await CheckVersion()) return;

        // Unasked, the window opens for an update, and once for each later major the
        // first time it is seen. After that the announcement is only read by someone who
        // opens the window themselves.
        if (view is null && ReleaseCatalog.OpensUnasked(NewVersionFound, NextMajor, _announcements.LastAnnouncedMajor))
            view = Open();

        if (view is not null) RememberWhenSeen(view);
    }

    /// <summary>
    /// Opens a window on this view-model, owned by the configuration window when that is
    /// open: above it (at startup the update window opens after it), and below any other
    /// application, such as the browser its links open. Each window follows the display
    /// language while it is open, and no longer once closed: nothing outlives it.
    /// </summary>
    ApplicationUpdaterView Open()
    {
        var view = new ApplicationUpdaterView { DataContext = this };

        void OnLanguageChanged(object? sender, EventArgs e) => Dispatcher.UIThread.Post(Translate);
        LbmLocalizer.Current.LanguageChanged += OnLanguageChanged;
        view.Closed += (_, _) => LbmLocalizer.Current.LanguageChanged -= OnLanguageChanged;
        Translate();

        if (_owner() is { IsVisible: true } owner) view.Show(owner);
        else view.Show();
        return view;
    }

    /// <summary>
    /// The later major is remembered as announced once the window shows it to the user:
    /// open, not minimized, and in front (active), now or the next time it is brought
    /// back. A window closed before that, or left minimized or behind another, has told
    /// nothing.
    /// </summary>
    void RememberWhenSeen(Window view)
    {
        if (!Announcing()) return;
        if (Presented(view))
        {
            Acknowledge();
            return;
        }

        void OnActivated(object? sender, EventArgs e)
        {
            if (!Presented(view)) return;
            view.Activated -= OnActivated;
            Acknowledge();
        }
        view.Activated += OnActivated;
        view.Closed += (_, _) => view.Activated -= OnActivated;
    }

    static bool Presented(Window view)
        => view.IsVisible && view.IsActive && view.WindowState != WindowState.Minimized;

    bool Announcing()
        => NextMajor is { } next && next.Version.Major > _announcements.LastAnnouncedMajor;

    void Acknowledge()
    {
        if (Announcing()) _announcements.Remember(NextMajor!.Version.Major);
    }
}
