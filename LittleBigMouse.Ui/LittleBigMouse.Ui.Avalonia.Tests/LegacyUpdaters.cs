#nullable disable warnings
using System.Text.Json.Nodes;

namespace LittleBigMouse.Ui.Avalonia.Tests;

/// <summary>
/// Frozen copies of how the versions already installed choose a release from GitHub's
/// list. They cannot be changed any more, so the way releases are named has to be proved
/// against them as they are: do not "fix" or modernise these, a difference from what
/// shipped makes the tests that use them worthless.
/// <para>
/// Each is <c>ApplicationUpdaterViewModel.CheckVersion</c> at the tag named, reduced to
/// what it decides: the version it would compare with its own, and the file it would
/// download and run.
/// </para>
/// </summary>
static class LegacyUpdaters
{
    /// <summary>What an installed updater ends up holding after its check.</summary>
    /// <param name="Version">0.0 when it read no version: it then offers nothing.</param>
    /// <param name="Url">What its Update button would download and run.</param>
    public readonly record struct Offer(Version Version, string Url)
    {
        public bool Offered => Version > new Version();
    }

    /// <summary>
    /// 4.1 to 5.3.0 (tags 4.1.6581.3033 … 4.2.7124.42685, v5.0-beta1 … v5.3.0; the 4.0
    /// betas and earlier have no check): only the first entry of
    /// the list, whatever it is (a pre-release too), read by its name alone, and its first
    /// asset.
    /// </summary>
    public static Offer UpTo530(JsonNode json)
    {
        var newVersion = new Version();

        var name = json[0]["name"].GetValue<string>();

        var url = json[0]["assets"][0]["browser_download_url"].ToString();

        if (Version.TryParse(name, out var onlineVersion))
        {
            newVersion = onlineVersion;
        }

        return new Offer(newVersion, url);
    }

    /// <summary>
    /// 5.4.0 to 5.6.0 (tags v5.4.0 … v5.6.0): the first published, non-prerelease entry
    /// with an asset and a version, read from its name and else from its tag.
    /// </summary>
    public static Offer From540To560(JsonNode json)
    {
        if (json is not JsonArray releases) return new Offer(new Version(), "");

        foreach (var release in releases)
        {
            if (release is null) continue;
            if (release["draft"]?.GetValue<bool>() == true) continue;
            if (release["prerelease"]?.GetValue<bool>() == true) continue;

            if (release["assets"] is not JsonArray assets || assets.Count == 0) continue;

            if (!TryParseVersion(release["name"]?.GetValue<string>(), out var onlineVersion)
                && !TryParseVersion(release["tag_name"]?.GetValue<string>(), out onlineVersion))
                continue;

            return new Offer(onlineVersion, assets[0]?["browser_download_url"]?.ToString() ?? "");
        }

        return new Offer(new Version(), "");
    }

    static bool TryParseVersion(string? text, out Version version)
    {
        version = new Version();
        if (string.IsNullOrWhiteSpace(text)) return false;
        text = text.Trim();
        if (text[0] is 'v' or 'V') text = text[1..];
        return Version.TryParse(text, out version!);
    }
}
