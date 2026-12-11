<#
.SYNOPSIS
  The release a tag names: its version and its release name, or the reason it names none.

.DESCRIPTION
  This branch releases 6.x and later, tagged lbm-6.0.0 and named "LittleBigMouse 6.0.0"
  (docs/release-naming.md). The tag is refused unless all of this holds:

  - it is lbm- and a semantic version, a pre-release allowed (lbm-6.0.0-beta.1), with
    nothing else: no build metadata, no fourth number, no leading zero. That is what the
    6.x updater parses (semver), and what its installer's file name may hold;
  - its major is 6 or more;
  - neither the tag nor the release name reads as a version to the installed 4.x-5.6,
    checked with the parser they use, as they use it: the name as it is (up to 5.3.0),
    the name or the tag less a leading "v" (5.4.0 to 5.6.0). Those versions offer
    whatever they read, whatever its major.

  Written to $env:GITHUB_OUTPUT as version= and name= when that is set.

.EXAMPLE
  ./Resolve-ReleaseTag.ps1 -Tag lbm-6.0.0
.EXAMPLE
  ./Resolve-ReleaseTag.ps1 -SelfTest
#>
[CmdletBinding()]
param(
    [string]$Tag,
    [switch]$SelfTest
)

$ErrorActionPreference = 'Stop'

function Resolve-ReleaseTag([string]$Tag) {
    $pattern = '^lbm-(?<v>(?<major>0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-(?<pre>[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*))?)$'
    if ($Tag -cnotmatch $pattern) {
        throw "Tag '$Tag' is not lbm- and a version such as 6.0.0 or 6.0.0-beta.1: see docs/release-naming.md"
    }
    $version = $Matches['v']
    $major = [int]$Matches['major']
    if ($Matches['pre']) {
        foreach ($part in $Matches['pre'].Split('.')) {
            if ($part -match '^[0-9]+$' -and $part.Length -gt 1 -and $part.StartsWith('0')) {
                throw "Tag '$Tag' has a pre-release number with a leading zero ('$part'): the 6.x updater cannot read it"
            }
        }
    }
    if ($major -lt 6) {
        throw "Tag '$Tag' is not a 6.x or later release: see docs/release-naming.md"
    }
    $name = "LittleBigMouse $version"
    foreach ($text in @($name, $Tag)) {
        $read = $null
        if ([Version]::TryParse(($text.Trim() -replace '^[vV]', ''), [ref]$read)) {
            throw "'$text' reads as version $read to the installed 5.x: see docs/release-naming.md"
        }
    }
    # The 6.x updater installs no file whose name is longer than this.
    $installer = "LittleBigMouse_$version.exe"
    if ($installer.Length -gt 100) {
        throw "Tag '$Tag' makes an installer name longer than 100 characters"
    }
    [pscustomobject]@{ Version = $version; Name = $name; Installer = $installer }
}

if ($SelfTest) {
    $accepted = @{
        'lbm-6.0.0'          = '6.0.0'
        'lbm-6.0.0-beta.1'   = '6.0.0-beta.1'
        'lbm-6.0.0-rc-2'     = '6.0.0-rc-2'
        'lbm-6.10.0'         = '6.10.0'
        'lbm-7.1.2'          = '7.1.2'
        'lbm-6.0.0-beta.0'   = '6.0.0-beta.0'
    }
    $refused = @(
        'lbm-5.7.0', 'lbm-', 'lbm-abc', 'lbm-v6.0.0', 'lbm-6.0.O', 'lbm-6.0.1+build.2',
        'lbm-6.0', 'lbm-6.0.0.0', 'lbm-06.0.0', 'lbm-6.00.0', 'lbm-6.0.0-beta.01',
        'lbm-6.0.0-', 'lbm-6.0.0-beta..1', 'v6.0.0', '6.0.0', 'LBM-6.0.0', 'lbm-6.0.0 '
    )
    $failures = 0
    foreach ($tag in $accepted.Keys) {
        try {
            $release = Resolve-ReleaseTag $tag
            if ($release.Version -ne $accepted[$tag] -or $release.Name -ne "LittleBigMouse $($accepted[$tag])") {
                Write-Host "FAIL $tag -> $($release.Version), '$($release.Name)'"; $failures++
            } else { Write-Host "ok   $tag -> $($release.Version)" }
        } catch { Write-Host "FAIL $tag refused: $($_.Exception.Message)"; $failures++ }
    }
    foreach ($tag in $refused) {
        try {
            $release = Resolve-ReleaseTag $tag
            Write-Host "FAIL '$tag' accepted as $($release.Version)"; $failures++
        } catch { Write-Host "ok   '$tag' refused: $($_.Exception.Message)" }
    }
    if ($failures) { throw "$failures release tag case(s) failed" }
    Write-Host "All $($accepted.Count + $refused.Count) release tag cases passed."
    return
}

if (-not $Tag) { throw 'Give -Tag, or -SelfTest' }
$release = Resolve-ReleaseTag $Tag
if ($env:GITHUB_OUTPUT) {
    "version=$($release.Version)" >> $env:GITHUB_OUTPUT
    "name=$($release.Name)" >> $env:GITHUB_OUTPUT
}
Write-Host "Release version: '$($release.Version)', named '$($release.Name)', installer $($release.Installer)"
