<#
.SYNOPSIS
  Removes the padding Inno Setup leaves in the compiled setup .exe's product name
  and product version.

.DESCRIPTION
  Inno Setup writes these two strings over fixed-width fields of blanks in its loader
  (Projects/Res/SetupLdr.version.rc), so the file says 'Little Big Mouse' followed by
  44 spaces, and SignPath compares the whole string with the one it constrains the
  file to (SIGNING.md). Run it on the one LittleBigMouse_*.exe beside this script,
  after ISCC and before anything signs it.

  The bytes are changed in place: the setup program's data is appended to the .exe,
  and the Windows resource update functions would not keep it. The file keeps its
  size; the trailing spaces become NULs and each string's length follows.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

$setup = @(Get-ChildItem (Join-Path $PSScriptRoot 'LittleBigMouse_*.exe'))
if ($setup.Count -ne 1) { throw "expected one installer, found $($setup.Count): $($setup.Name -join ', ')" }
$bytes = [IO.File]::ReadAllBytes($setup[0].FullName)

function U16([int]$at) { [int][BitConverter]::ToUInt16($bytes, $at) }
function U32([int]$at) { [long][BitConverter]::ToUInt32($bytes, $at) }

# PE headers: where the resource directory is, and where its section sits in the file.
$pe = [int](U32 0x3C)
if ((U32 $pe) -ne 0x4550) { throw 'not a PE file' }
$optional = $pe + 24
$directories = if ((U16 $optional) -eq 0x20B) { $optional + 112 } else { $optional + 96 }
$sections = $optional + (U16 ($pe + 20))

function Offset([long]$rva) {
    for ($i = 0; $i -lt (U16 ($pe + 6)); $i++) {
        $header = $sections + 40 * $i
        $start = U32 ($header + 12)
        if ($rva -ge $start -and $rva -lt $start + (U32 ($header + 16))) {
            return [int]($rva - $start + (U32 ($header + 20)))
        }
    }
    throw "address $rva is in no section"
}

$resources = Offset (U32 ($directories + 16))

# The entries of one resource directory: their id, and what they point to.
function Entries([int]$directory) {
    $count = (U16 ($directory + 12)) + (U16 ($directory + 14))
    for ($i = 0; $i -lt $count; $i++) {
        $entry = $directory + 16 + 8 * $i
        $target = U32 ($entry + 4)
        [pscustomobject]@{ Id = U32 $entry; At = [int]($resources + ($target % 0x80000000L)) }
    }
}

# One node of a VS_VERSIONINFO tree, its offsets aligned from the resource's start.
function Node([int]$at, [int]$base) {
    $end = $at + 6
    while ((U16 $end) -ne 0) { $end += 2 }
    $key = [Text.Encoding]::Unicode.GetString($bytes, $at + 6, $end - $at - 6)
    $value = $base + (($end + 2 - $base + 3) -band -4)
    # wValueLength counts characters in a text node, bytes in a binary one.
    $size = (U16 ($at + 2)) * $(if ((U16 ($at + 4)) -eq 1) { 2 } else { 1 })
    [pscustomobject]@{ At = $at; Key = $key; Value = $value; Size = $size; End = $at + (U16 $at); Base = $base }
}

function Children($node) {
    $at = $node.Base + (($node.Value + $node.Size - $node.Base + 3) -band -4)
    while ($at -lt $node.End) {
        $child = Node $at $node.Base
        if ($child.End -le $at) { throw "empty version node '$($child.Key)'" }
        $child
        $at = $node.Base + (($child.End - $node.Base + 3) -band -4)
    }
}

$trimmed = @{}
# Type 16 is RT_VERSION; under it, one directory per name and one entry per language.
foreach ($type in @(Entries $resources | Where-Object Id -eq 16)) {
    foreach ($name in @(Entries $type.At)) {
        foreach ($language in @(Entries $name.At)) {
            $data = Offset (U32 $language.At)
            $root = Node $data $data
            foreach ($info in @(Children $root | Where-Object Key -eq 'StringFileInfo')) {
                foreach ($table in @(Children $info)) {
                    foreach ($string in @(Children $table | Where-Object Key -in 'ProductName', 'ProductVersion')) {
                        if ($string.Value + $string.Size -gt $string.End) { throw "$($string.Key) overruns its node" }
                        $text = [Text.Encoding]::Unicode.GetString($bytes, $string.Value, $string.Size).TrimEnd([char]0, ' ')
                        [Array]::Clear($bytes, $string.Value + 2 * $text.Length, $string.Size - 2 * $text.Length)
                        [BitConverter]::GetBytes([uint16]($text.Length + 1)).CopyTo($bytes, $string.At + 2)
                        $trimmed[$string.Key] = $text
                    }
                }
            }
        }
    }
}
if ($trimmed.Count -ne 2) { throw "found only '$($trimmed.Keys -join ', ')' in the version resource" }

[IO.File]::WriteAllBytes($setup[0].FullName, $bytes)
"$($setup[0].Name): '$($trimmed.ProductName)' '$($trimmed.ProductVersion)'"
