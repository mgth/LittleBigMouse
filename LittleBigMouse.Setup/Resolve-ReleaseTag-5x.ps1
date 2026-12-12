<#
.SYNOPSIS
  The 5.x release a tag names: its version, its release name, whether it is a
  pre-release, or the reason it names none.

.DESCRIPTION
  This branch releases the 5.x line, tagged v5.7.0 and named "5.7.0", a form every
  installed version reads (docs/release-naming.md). The tag is refused unless it is:

  - v5 and a numeric version of three parts (v5.7.0), no leading zero, each part at
    most 65534, the most an assembly version takes (the hook's version resource, built
    from it, takes no fourth): the name every installed updater reads with
    Version.TryParse. Anything after it (v5.7.1+build.2) would leave the release
    unreadable to all of them, the fix invisible;
  - or such a version and a pre-release label (v5.7.0-beta.1), whose numeric parts have
    no leading zero (beta.01 is no version .NET builds): released as a pre-release,
    which 5.4 and later skip and 4.1 to 5.3.0 cannot read by its name.

  Written to $env:GITHUB_OUTPUT as version=, name= and prerelease= when that is set.

.EXAMPLE
  ./Resolve-ReleaseTag-5x.ps1 -Tag v5.7.0
.EXAMPLE
  ./Resolve-ReleaseTag-5x.ps1 -SelfTest
#>
[CmdletBinding()]
param(
    [string]$Tag,
    [switch]$SelfTest
)

$ErrorActionPreference = 'Stop'

function Resolve-ReleaseTag([string]$Tag) {
    $number = '(0|[1-9][0-9]{0,4})'
    # A pre-release identifier: digits alone without a leading zero, or any word.
    $label = '(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)'
    $pattern = "^v(?<v>5\.$number\.$number)(-(?<pre>$label(\.$label)*))?$"
    if ($Tag -cnotmatch $pattern) {
        throw "Tag '$Tag' is not v5 and a version such as 5.7.0 or 5.7.0-beta.1: see docs/release-naming.md"
    }
    $numeric = $Matches['v']
    $pre = $Matches['pre']
    $read = $null
    if (-not [Version]::TryParse($numeric, [ref]$read)) {
        throw "Tag '$Tag': '$numeric' is not a version the installed updaters read"
    }
    if ($read.Minor -gt 65534 -or $read.Build -gt 65534) {
        throw "Tag '$Tag': a part of '$numeric' is past 65534, the most an assembly version takes"
    }
    if ($pre) {
        [pscustomobject]@{ Version = "$numeric-$pre"; Name = "$numeric-$pre"; Prerelease = $true }
    } else {
        [pscustomobject]@{ Version = $numeric; Name = $numeric; Prerelease = $false }
    }
}

if ($SelfTest) {
    $accepted = @{
        'v5.7.0'        = @('5.7.0', $false)
        'v5.7.1'        = @('5.7.1', $false)
        'v5.10.0'       = @('5.10.0', $false)
        'v5.7.0-beta.1' = @('5.7.0-beta.1', $true)
        'v5.8.0-rc-2'   = @('5.8.0-rc-2', $true)
        'v5.7.0-beta.0' = @('5.7.0-beta.0', $true)
        'v5.7.0-0a.1'   = @('5.7.0-0a.1', $true)
        'v5.7.65534'    = @('5.7.65534', $false)
        'v5.65534.0'    = @('5.65534.0', $false)
    }
    $refused = @(
        'v6.0.0', 'v4.2.1', 'vnext', 'v5', 'v5.7', 'v5.7.1+build.2', 'v5.7.O', 'v05.7.0',
        'v5.07.0', 'v5.7.0.1', 'v5.7.0-', 'v5.7.0-beta..1', '5.7.0', 'V5.7.0', 'v5.7.0 ',
        'lbm-5.7.0', 'v5.99999999999.0', 'v5.7.0-beta.01', 'v5.7.0-01', 'v5.7.65535',
        'v5.7.65536', 'v5.65535.0'
    )
    $failures = 0
    foreach ($tag in $accepted.Keys) {
        $want = $accepted[$tag]
        try {
            $release = Resolve-ReleaseTag $tag
            if ($release.Version -ne $want[0] -or $release.Name -ne $want[0] -or $release.Prerelease -ne $want[1]) {
                Write-Host "FAIL $tag -> $($release.Version), '$($release.Name)', prerelease $($release.Prerelease)"; $failures++
            } else { Write-Host "ok   $tag -> $($release.Version), prerelease $($release.Prerelease)" }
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
    "prerelease=$(if ($release.Prerelease) { 'true' } else { 'false' })" >> $env:GITHUB_OUTPUT
}
Write-Host "Release version: '$($release.Version)', named '$($release.Name)', pre-release: $($release.Prerelease)"
