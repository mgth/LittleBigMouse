#nullable enable
using System;
using System.Globalization;
using System.IO;
using LittleBigMouse.Plugins;

namespace LittleBigMouse.Ui.Avalonia.Updater;

/// <summary>
/// Remembers the latest major version whose existence the updater window has opened
/// itself to announce, so that it does so once per major and not at every startup.
/// </summary>
public interface IMajorAnnouncementStore
{
    /// <summary>0 when nothing was ever announced, or when the record cannot be read.</summary>
    int LastAnnouncedMajor { get; }

    void Remember(int major);
}

/// <summary>
/// One number in a file of <see cref="LbmPaths.DataDir"/>. Kept out of the layout options
/// on purpose: it is not a setting, and those are a contract shared with the daemon.
/// A record that cannot be read or written costs one more announcement, nothing else.
/// </summary>
public sealed class MajorAnnouncementStore : IMajorAnnouncementStore
{
    readonly string _path;

    public MajorAnnouncementStore() : this(Path.Combine(LbmPaths.DataDir, "announced-major.txt"))
    {
    }

    internal MajorAnnouncementStore(string path) => _path = path;

    public int LastAnnouncedMajor
    {
        get
        {
            try
            {
                return int.TryParse(File.ReadAllText(_path).Trim(), NumberStyles.None,
                    CultureInfo.InvariantCulture, out var major)
                    ? major
                    : 0;
            }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException)
            {
                return 0;
            }
        }
    }

    public void Remember(int major)
    {
        try
        {
            Directory.CreateDirectory(Path.GetDirectoryName(_path)!);
            File.WriteAllText(_path, major.ToString(CultureInfo.InvariantCulture));
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException)
        {
            Console.Error.WriteLine($"Updater: could not record the announced major: {error.Message}");
        }
    }
}
