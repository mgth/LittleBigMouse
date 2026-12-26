<#
.SYNOPSIS
  Fails unless the compiled setup .exe carries the product name and version that
  SignPath constrains it to (SIGNING.md).

.DESCRIPTION
  Reads the one LittleBigMouse_*.exe beside this script. Off a release tag there is
  no version to give: the one in the file's name, which ISCC built from the same
  AppVer, is expected instead.
#>
[CmdletBinding()]
param([string]$Version)

$ErrorActionPreference = 'Stop'

$setup = @(Get-ChildItem (Join-Path $PSScriptRoot 'LittleBigMouse_*.exe'))
if ($setup.Count -ne 1) { throw "expected one installer, found $($setup.Count): $($setup.Name -join ', ')" }
if (-not $Version) { $Version = $setup[0].BaseName -replace '^LittleBigMouse_', '' }

$info = $setup[0].VersionInfo
if ($info.ProductName -cne 'Little Big Mouse') {
    throw "$($setup[0].Name) ProductName is '$($info.ProductName)', expected 'Little Big Mouse'"
}
if ($info.ProductVersion -cne $Version) {
    throw "$($setup[0].Name) ProductVersion is '$($info.ProductVersion)', expected '$Version'"
}
"$($setup[0].Name): '$($info.ProductName)' '$($info.ProductVersion)'"
