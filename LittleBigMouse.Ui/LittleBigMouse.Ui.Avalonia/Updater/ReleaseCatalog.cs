#nullable enable
using System;
using System.Text.Json.Nodes;

namespace LittleBigMouse.Ui.Avalonia.Updater;

/// <summary>A published release this version may act on.</summary>
/// <param name="Version">The release's version, as its name or tag gives it.</param>
/// <param name="Notes">The release's body.</param>
/// <param name="InstallerUrl">Where its Windows installer is, or empty when it carries none.</param>
/// <param name="PageUrl">Its page on GitHub, or empty when the list gave none of ours.</param>
public sealed record ReleaseOffer(Version Version, string Notes, string InstallerUrl, string PageUrl);

/// <summary>What the list of releases holds for one installed version.</summary>
/// <param name="SameMajor">
/// The newest release of the installed version's own major, with an installer. It may be
/// the installed version itself, or older: the caller compares.
/// </param>
/// <param name="NextMajor">
/// The newest release of a later major. It is announced, never offered as an update.
/// </param>
public sealed record ReleaseChoice(ReleaseOffer? SameMajor, ReleaseOffer? NextMajor)
{
    public static readonly ReleaseChoice None = new(null, null);
}

/// <summary>
/// Reads GitHub's list of releases for the updater. The rule: a version is only ever
/// updated within its own major. A release of a later major is a different product line
/// (6.x replaces the C# application with a Rust one); the user is told it exists and
/// chooses, it is never the update the window proposes.
/// <para>
/// The installed 4.x–5.6 cannot be taught that rule, so releases from 6.0 on are named in
/// a form they do not read as a version (tag <c>lbm-6.0.0</c>, name
/// <c>LittleBigMouse 6.0.0</c>): see docs/release-naming.md. This class reads both forms.
/// </para>
/// </summary>
public static class ReleaseCatalog
{
    /// <summary>
    /// The list's first page: a hundred releases rather than GitHub's default thirty, and
    /// every further page GitHub links (<see cref="NextPage"/>), so that 5.x fixes stay
    /// found however many 6.x releases pile up above them.
    /// </summary>
    public const string ReleasesUrl =
        "https://api.github.com/repos/mgth/LittleBigMouse/releases?per_page=100";

    /// <summary>
    /// More pages than any real list (a thousand releases): past that the answer is taken
    /// for a loop, and the check fails rather than say what it saw.
    /// </summary>
    public const int MaxPages = 10;

    /// <summary>
    /// The next page GitHub's <c>Link</c> header names (<c>&lt;url&gt;; rel="next"</c>), if
    /// it is on GitHub's API; <c>null</c> at the last page.
    /// </summary>
    public static string? NextPage(string? link)
    {
        if (string.IsNullOrEmpty(link)) return null;
        foreach (var part in link.Split(','))
        {
            var fields = part.Split(';');
            if (fields.Length < 2) continue;
            var target = fields[0].Trim();
            var isNext = false;
            for (var i = 1; i < fields.Length; i++)
                if (fields[i].Trim() is "rel=\"next\"" or "rel=next") isNext = true;
            if (!isNext || target.Length < 2 || target[0] != '<' || target[^1] != '>') continue;
            var url = target[1..^1];
            return url.StartsWith("https://api.github.com/", StringComparison.Ordinal) ? url : null;
        }
        return null;
    }

    /// <summary>Where a release's page and files must be, compared without regard to case.</summary>
    const string ReleasePages = "https://github.com/mgth/littlebigmouse/releases/";

    /// <summary>What a release's name or tag may put before its number.</summary>
    static readonly string[] Prefixes = ["LittleBigMouse", "Little Big Mouse", "lbm-"];

    /// <summary>
    /// The releases <paramref name="current"/> may act on. Drafts and pre-releases are
    /// never read. An installed version that could not be established (0.x) has no major
    /// to stay in: nothing is returned, rather than offering every release as an update.
    /// </summary>
    public static ReleaseChoice Choose(JsonNode? list, Version current)
    {
        if (list is not JsonArray releases || current.Major <= 0) return ReleaseChoice.None;

        ReleaseOffer? sameMajor = null, nextMajor = null;

        foreach (var release in releases)
        {
            if (release is not JsonObject) continue;
            if (IsTrue(release["draft"]) || IsTrue(release["prerelease"])) continue;

            if (!TryParseVersion(Text(release["name"]), out var version)
                && !TryParseVersion(Text(release["tag_name"]), out version))
                continue;

            var offer = new ReleaseOffer(
                version,
                Text(release["body"]) ?? "",
                Installer(release["assets"]),
                Ours(Text(release["html_url"])) ?? "");

            if (version.Major == current.Major)
            {
                // Without an installer there is nothing the Update button could fetch.
                if (offer.InstallerUrl.Length > 0 && IsNewer(offer, sameMajor)) sameMajor = offer;
            }
            else if (version.Major > current.Major)
            {
                // Without a page there is nothing the announcement could open.
                if (offer.PageUrl.Length > 0 && IsNewer(offer, nextMajor)) nextMajor = offer;
            }
        }

        return new ReleaseChoice(sameMajor, nextMajor);
    }

    /// <summary>
    /// Whether the window opens without having been asked for, at startup: for an update,
    /// as before, and once for each later major, the first time it is seen.
    /// </summary>
    public static bool OpensUnasked(bool updateFound, ReleaseOffer? nextMajor, int lastAnnouncedMajor)
        => updateFound || nextMajor is not null && nextMajor.Version.Major > lastAnnouncedMajor;

    /// <summary>
    /// "5.6.0", "v5.3.0", "5.2.3.0", "lbm-6.0.0", "LittleBigMouse 6.0.0". A pre-release
    /// suffix ("6.0.0-beta.1") is not a version here: such a release is not offered.
    /// </summary>
    public static bool TryParseVersion(string? text, out Version version)
    {
        version = new Version();
        if (string.IsNullOrWhiteSpace(text)) return false;
        text = text.Trim();

        foreach (var prefix in Prefixes)
        {
            if (!text.StartsWith(prefix, StringComparison.OrdinalIgnoreCase)) continue;
            text = text[prefix.Length..].TrimStart();
            break;
        }

        if (text.Length > 0 && text[0] is 'v' or 'V') text = text[1..];
        return Version.TryParse(text, out version!);
    }

    /// <summary>
    /// <paramref name="a"/> newer than <paramref name="b"/>, "5.7.0" and "5.7.0.0" being
    /// the same version (<see cref="Version"/> alone ranks the three-part one lower).
    /// </summary>
    public static bool IsNewer(Version a, Version b) => Padded(a) > Padded(b);

    static bool IsNewer(ReleaseOffer offer, ReleaseOffer? best)
        => best is null || IsNewer(offer.Version, best.Version);

    static Version Padded(Version v)
        => new(v.Major, v.Minor, Math.Max(v.Build, 0), Math.Max(v.Revision, 0));

    /// <summary>
    /// The first <c>.exe</c> the release carries on our release pages. Not simply the
    /// first asset: a checksum file or an SBOM sorting before the installer would be
    /// downloaded and run in its place.
    /// </summary>
    static string Installer(JsonNode? assets)
    {
        if (assets is not JsonArray files) return "";

        foreach (var file in files)
        {
            if (file is not JsonObject) continue;
            if (Text(file["name"]) is not { } name
                || !name.EndsWith(".exe", StringComparison.OrdinalIgnoreCase)) continue;
            if (Ours(Text(file["browser_download_url"])) is { } url) return url;
        }

        return "";
    }

    static string? Ours(string? url)
        => url is not null && url.StartsWith(ReleasePages, StringComparison.OrdinalIgnoreCase) ? url : null;

    static string? Text(JsonNode? node)
        => node is JsonValue value && value.TryGetValue<string>(out var text) ? text : null;

    static bool IsTrue(JsonNode? node)
        => node is JsonValue value && value.TryGetValue<bool>(out var flag) && flag;
}
