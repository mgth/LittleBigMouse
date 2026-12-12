using System.Text.Json.Nodes;
using LittleBigMouse.Ui.Avalonia.Updater;
using Xunit;

namespace LittleBigMouse.Ui.Avalonia.Tests;

/// <summary>
/// The update rule and the release naming that carries it to versions that predate it.
/// <para>
/// The rule: an updater stays within its own major; a later major is announced, never
/// offered as the update. 5.7 applies it itself. The 4.1–5.6 already installed cannot, so
/// a 6.x release is named in a form they do not read (docs/release-naming.md), and that is
/// proved here against frozen copies of their code (<see cref="LegacyUpdaters"/>).
/// </para>
/// </summary>
public sealed class ReleaseCatalogTests
{
    const string Pages = "https://github.com/mgth/LittleBigMouse/releases";

    /// <summary>One entry of the list, shaped as the API gives it.</summary>
    static JsonObject Release(string tag, string name, bool prerelease = false, bool draft = false,
        string[]? assets = null, string? page = null)
    {
        var files = new JsonArray();
        foreach (var file in assets ?? [$"LittleBigMouse_{tag.TrimStart('v').Replace("lbm-", "")}.exe"])
            files.Add(new JsonObject
            {
                ["name"] = file.Split('/')[^1],
                ["browser_download_url"] = file.Contains("://") ? file : $"{Pages}/download/{tag}/{file}",
            });

        return new JsonObject
        {
            ["tag_name"] = tag,
            ["name"] = name,
            ["draft"] = draft,
            ["prerelease"] = prerelease,
            ["body"] = $"notes of {tag}",
            ["html_url"] = page ?? $"{Pages}/tag/{tag}",
            ["assets"] = files,
        };
    }

    static JsonArray List(params JsonObject[] newestFirst) => new(newestFirst);

    // The 5.x line keeps the naming every installed version reads.
    static JsonObject V5(string version) => Release($"v{version}", version);

    // From 6.0 on: a tag and a name no installed 4.1–5.6 reads as a version.
    static JsonObject V6(string version, bool prerelease = false)
        => Release($"lbm-{version}", $"LittleBigMouse {version}", prerelease);

    static Version V(string text) => Version.Parse(text);

    // ---- what the installed versions do with the list --------------------------------

    [Fact]
    public void InstalledVersionsAreOfferedThe5xFixesWhileNothingNewerIsOnTop()
    {
        var list = List(V5("5.7.0"), V5("5.6.0"), V5("5.5.1"));

        Assert.Equal(V("5.7.0"), LegacyUpdaters.UpTo530(list).Version);
        Assert.Equal(V("5.7.0"), LegacyUpdaters.From540To560(list).Version);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void A6xReleaseOnTopIsNeverOfferedToAnInstalledVersion(bool beta)
    {
        var list = List(V6(beta ? "6.0.0-beta.1" : "6.0.0", prerelease: beta), V5("5.7.0"), V5("5.6.0"));

        // 4.1–5.3.0 read only the top of the list: they are offered nothing at all, the
        // 5.7.0 below it included. That is why 5.7.0 goes out first, on its own.
        Assert.False(LegacyUpdaters.UpTo530(list).Offered);

        // 5.4.0–5.6.0 skip what they cannot read and fall back on the newest 5.x.
        var offer = LegacyUpdaters.From540To560(list);
        Assert.Equal(V("5.7.0"), offer.Version);
        Assert.EndsWith("/v5.7.0/LittleBigMouse_5.7.0.exe", offer.Url);
    }

    [Fact]
    public void A5xFixPublishedAfter6xStillReachesInstalledVersions()
    {
        var list = List(V5("5.7.1"), V6("6.0.0"), V5("5.7.0"));

        Assert.Equal(V("5.7.1"), LegacyUpdaters.UpTo530(list).Version);
        Assert.Equal(V("5.7.1"), LegacyUpdaters.From540To560(list).Version);
    }

    [Fact]
    public void BothLinesInterleavedNeverLeakA6xToAnInstalledVersion()
    {
        var list = List(V6("6.0.1"), V5("5.7.1"), V6("6.0.0"), V5("5.7.0"));

        Assert.False(LegacyUpdaters.UpTo530(list).Offered);
        Assert.Equal(V("5.7.1"), LegacyUpdaters.From540To560(list).Version);
    }

    /// <summary>
    /// The mistakes the naming exists to prevent, each of which hands 6.x to installed
    /// versions as an ordinary update. The release workflow refuses them with the same
    /// test (<see cref="ReadByAnInstalledVersion"/> is that test, written with the parser
    /// the installed versions use).
    /// </summary>
    [Theory]
    [InlineData("v6.0.0", "6.0.0")]                  // how 5.x releases are named
    [InlineData("lbm-6.0.0", "6.0.0")]               // right tag, readable name
    [InlineData("v6.0.0", "LittleBigMouse 6.0.0")]   // right name, readable tag
    [InlineData("6.0.0", "LittleBigMouse 6.0.0")]
    [InlineData("lbm-6.0.0", "v6.0.0")]
    public void AReadableNameOrTagWouldOffer6xAsAnOrdinaryUpdate(string tag, string name)
    {
        var list = List(Release(tag, name), V5("5.7.0"));

        Assert.True(ReadByAnInstalledVersion(tag, name));
        Assert.Equal(6, LegacyUpdaters.From540To560(list).Version.Major);
    }

    [Theory]
    [InlineData("lbm-6.0.0", "LittleBigMouse 6.0.0")]
    [InlineData("lbm-6.1.2", "LittleBigMouse 6.1.2")]
    [InlineData("lbm-6.0.0-beta.1", "LittleBigMouse 6.0.0-beta.1")]
    [InlineData("lbm-7.0.0", "LittleBigMouse 7.0.0")]
    public void TheNamingFrom6OnIsReadByNoInstalledVersion(string tag, string name)
    {
        var list = List(Release(tag, name), V5("5.7.0"));

        Assert.False(ReadByAnInstalledVersion(tag, name));
        Assert.False(LegacyUpdaters.UpTo530(list).Offered);
        Assert.Equal(V("5.7.0"), LegacyUpdaters.From540To560(list).Version);
    }

    /// <summary>
    /// Whether some installed 4.1–5.6 reads this release as a version: its name as it is
    /// (4.1–5.3.0), or its name or tag with a leading "v" dropped (5.4.0–5.6.0).
    /// </summary>
    static bool ReadByAnInstalledVersion(string tag, string name)
    {
        foreach (var text in new[] { name, tag })
        {
            var trimmed = text.Trim();
            if (trimmed.Length > 0 && trimmed[0] is 'v' or 'V') trimmed = trimmed[1..];
            if (Version.TryParse(trimmed, out _)) return true;
        }

        return false;
    }

    // ---- what 5.7 does with the list --------------------------------------------------

    [Fact]
    public void TheUpdateStaysInTheInstalledMajorAndTheNextOneIsOnlyAnnounced()
    {
        var list = List(V6("6.0.1"), V5("5.7.1"), V6("6.0.0"), V5("5.7.0"), V5("5.6.0"));

        var choice = ReleaseCatalog.Choose(list, V("5.6.0"));

        Assert.Equal(V("5.7.1"), choice.SameMajor!.Version);
        Assert.Equal($"{Pages}/download/v5.7.1/LittleBigMouse_5.7.1.exe", choice.SameMajor.InstallerUrl);
        Assert.Equal("notes of v5.7.1", choice.SameMajor.Notes);

        Assert.Equal(V("6.0.1"), choice.NextMajor!.Version);
        Assert.Equal($"{Pages}/tag/lbm-6.0.1", choice.NextMajor.PageUrl);
    }

    [Fact]
    public void TheNewestOfTheMajorWinsWhateverTheOrderOfTheList()
    {
        // A 5.6.1 backport published after 5.7.0 sits above it in the list.
        var list = List(V5("5.6.1"), V5("5.7.0"), V5("5.6.0"));

        Assert.Equal(V("5.7.0"), ReleaseCatalog.Choose(list, V("5.6.0")).SameMajor!.Version);
    }

    [Fact]
    public void UpToDateOn5xStillLearnsOf6x()
    {
        var choice = ReleaseCatalog.Choose(List(V6("6.0.0"), V5("5.7.0")), V("5.7.0"));

        Assert.False(ReleaseCatalog.IsNewer(choice.SameMajor!.Version, V("5.7.0")));
        Assert.Equal(V("6.0.0"), choice.NextMajor!.Version);
    }

    [Fact]
    public void PreReleasesAndDraftsAreNeitherOfferedNorAnnounced()
    {
        var list = List(
            V6("6.0.0-beta.1", prerelease: true),
            Release("lbm-6.0.0", "LittleBigMouse 6.0.0", draft: true),
            Release("v5.8.0", "5.8.0", prerelease: true),
            V5("5.7.0"));

        var choice = ReleaseCatalog.Choose(list, V("5.6.0"));

        Assert.Equal(V("5.7.0"), choice.SameMajor!.Version);
        Assert.Null(choice.NextMajor);
    }

    [Fact]
    public void TheNewestLaterMajorIsTheOneAnnounced()
    {
        var choice = ReleaseCatalog.Choose(List(V6("6.2.0"), V6("7.0.0"), V6("6.0.0"), V5("5.7.0")), V("5.7.0"));

        Assert.Equal(V("7.0.0"), choice.NextMajor!.Version);
    }

    [Fact]
    public void AnOlderMajorIsIgnored()
    {
        var choice = ReleaseCatalog.Choose(List(Release("4.2.7124.42685", "4.2.7124.42685")), V("5.7.0"));

        Assert.Equal(ReleaseChoice.None, choice);
    }

    [Fact]
    public void AnUnknownInstalledVersionIsOfferedNothing()
    {
        var list = List(V6("6.0.0"), V5("5.7.0"));

        Assert.Equal(ReleaseChoice.None, ReleaseCatalog.Choose(list, new Version()));
    }

    [Fact]
    public void AnAnswerThatIsNotAListOffersNothing()
    {
        var rateLimited = JsonNode.Parse("""{"message":"API rate limit exceeded"}""");

        Assert.Equal(ReleaseChoice.None, ReleaseCatalog.Choose(rateLimited, V("5.7.0")));
        Assert.Equal(ReleaseChoice.None, ReleaseCatalog.Choose(null, V("5.7.0")));
    }

    [Fact]
    public void TheInstallerIsTheExeAndNotWhateverSortsFirst()
    {
        var list = List(Release("v5.7.0", "5.7.0",
            assets: ["LittleBigMouse.cdx.json", "LittleBigMouse_5.7.0.exe", "SHA256SUMS.txt"]));

        Assert.EndsWith("/LittleBigMouse_5.7.0.exe", ReleaseCatalog.Choose(list, V("5.6.0")).SameMajor!.InstallerUrl);

        // What 5.4.0–5.6.0 do with the same release: the reason a 5.x release carries the
        // installer and nothing else.
        Assert.EndsWith("/LittleBigMouse.cdx.json", LegacyUpdaters.From540To560(list).Url);
    }

    [Fact]
    public void AnInstallerFromElsewhereIsNotAnUpdate()
    {
        var list = List(
            Release("v5.7.1", "5.7.1", assets: ["https://example.com/LittleBigMouse_5.7.1.exe"]),
            V5("5.7.0"));

        Assert.Equal(V("5.7.0"), ReleaseCatalog.Choose(list, V("5.6.0")).SameMajor!.Version);
    }

    [Fact]
    public void ALaterMajorWhosePageIsNotOursIsNotAnnounced()
    {
        var list = List(
            Release("lbm-6.0.0", "LittleBigMouse 6.0.0", page: "https://example.com/releases/tag/lbm-6.0.0"),
            V5("5.7.0"));

        Assert.Null(ReleaseCatalog.Choose(list, V("5.7.0")).NextMajor);
    }

    [Theory]
    [InlineData("5.6.0", "5.6.0")]
    [InlineData("v5.3.0", "5.3.0")]
    [InlineData("5.2.3.0", "5.2.3.0")]
    [InlineData("lbm-6.0.0", "6.0.0")]
    [InlineData("LBM-6.1.2", "6.1.2")]
    [InlineData("LittleBigMouse 6.0.0", "6.0.0")]
    [InlineData("Little Big Mouse 6.0.0", "6.0.0")]
    [InlineData("  LittleBigMouse v6.0.0 ", "6.0.0")]
    public void VersionsAreReadInBothNamings(string text, string expected)
    {
        Assert.True(ReleaseCatalog.TryParseVersion(text, out var version));
        Assert.Equal(V(expected), version);
    }

    [Theory]
    [InlineData(null)]
    [InlineData("")]
    [InlineData("lbm-")]
    [InlineData("lbm-6.0.0-beta.1")]
    [InlineData("Little Big Mouse 5.3.0-beta.1")]
    [InlineData("6")]
    [InlineData("nightly")]
    public void WhatIsNotAPlainVersionIsNotRead(string? text)
    {
        Assert.False(ReleaseCatalog.TryParseVersion(text, out _));
    }

    [Fact]
    public void ThreeAndFourPartNumbersOfTheSameVersionAreEqual()
    {
        Assert.False(ReleaseCatalog.IsNewer(V("5.7.0.0"), V("5.7.0")));
        Assert.False(ReleaseCatalog.IsNewer(V("5.7.0"), V("5.7.0.0")));
        Assert.True(ReleaseCatalog.IsNewer(V("5.7.1"), V("5.7.0.0")));
        Assert.True(ReleaseCatalog.IsNewer(V("5.7.0.1"), V("5.7.0")));
    }

    // ---- when the window opens by itself ----------------------------------------------

    [Fact]
    public void A5xFixOnALaterPageIsStillFound()
    {
        // A hundred 6.x entries above it: the fix is on page two, which is read too.
        var page1 = Enumerable.Range(0, 100).Select(i => Release($"lbm-6.{i}.0", $"LittleBigMouse 6.{i}.0"));
        var page2 = new[] { Release("v5.7.1", "5.7.1"), Release("v5.7.0", "5.7.0") };
        var choice = ReleaseCatalog.Choose(List(page1.Concat(page2).ToArray()), V("5.7.0"));
        Assert.Equal(V("5.7.1"), choice.SameMajor?.Version);
        Assert.Equal(V("6.99.0"), choice.NextMajor?.Version);
    }

    [Theory]
    [InlineData(
        "<https://api.github.com/repositories/30456575/releases?per_page=100&page=2>; rel=\"next\", <https://api.github.com/repositories/30456575/releases?per_page=100&page=3>; rel=\"last\"",
        "https://api.github.com/repositories/30456575/releases?per_page=100&page=2")]
    [InlineData(
        "<https://api.github.com/repositories/30456575/releases?per_page=100&page=1>; rel=\"prev\", <https://api.github.com/repositories/30456575/releases?per_page=100&page=3>; rel=\"next\"",
        "https://api.github.com/repositories/30456575/releases?per_page=100&page=3")]
    [InlineData("<https://api.github.com/repositories/30456575/releases?page=1>; rel=\"first\"", null)]
    [InlineData("<https://example.com/releases?page=2>; rel=\"next\"", null)]
    [InlineData("", null)]
    [InlineData(null, null)]
    public void TheNextPageIsTheOneGitHubLinks(string? link, string? expected)
    {
        Assert.Equal(expected, ReleaseCatalog.NextPage(link));
    }

    [Fact]
    public void TheWindowOpensUnaskedForAnUpdateAndOncePerLaterMajor()
    {
        var six = new ReleaseOffer(V("6.0.0"), "", "", $"{Pages}/tag/lbm-6.0.0");
        var sixOne = six with { Version = V("6.1.0") };
        var seven = six with { Version = V("7.0.0") };

        Assert.False(ReleaseCatalog.OpensUnasked(updateFound: false, nextMajor: null, lastAnnouncedMajor: 0));
        Assert.True(ReleaseCatalog.OpensUnasked(updateFound: true, nextMajor: null, lastAnnouncedMajor: 0));

        Assert.True(ReleaseCatalog.OpensUnasked(false, six, lastAnnouncedMajor: 0));
        Assert.False(ReleaseCatalog.OpensUnasked(false, six, lastAnnouncedMajor: 6));
        Assert.False(ReleaseCatalog.OpensUnasked(false, sixOne, lastAnnouncedMajor: 6));
        Assert.True(ReleaseCatalog.OpensUnasked(false, seven, lastAnnouncedMajor: 6));

        // An update still opens it, announced major or not.
        Assert.True(ReleaseCatalog.OpensUnasked(true, six, lastAnnouncedMajor: 6));
    }

    [Fact]
    public void TheAnnouncedMajorIsRememberedAcrossRuns()
    {
        var dir = Path.Combine(Path.GetTempPath(), $"lbm-announce-{Guid.NewGuid():N}");
        var path = Path.Combine(dir, "announced-major.txt");
        try
        {
            Assert.Equal(0, new MajorAnnouncementStore(path).LastAnnouncedMajor);

            new MajorAnnouncementStore(path).Remember(6);
            Assert.Equal(6, new MajorAnnouncementStore(path).LastAnnouncedMajor);

            File.WriteAllText(path, "not a number");
            Assert.Equal(0, new MajorAnnouncementStore(path).LastAnnouncedMajor);
        }
        finally
        {
            if (Directory.Exists(dir)) Directory.Delete(dir, recursive: true);
        }
    }
}
