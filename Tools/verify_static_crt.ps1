# ============================================================================
# AetherDLL - Static CRT (PE import table) verification.
# Used by the POST_BUILD gate in CMake to guarantee shipped DLLs do not depend
# on dynamic MSVC 14.x redistributable DLLs (vcruntime140*.dll, msvcp140*.dll,
# concrt140.dll, vcomp140.dll). Pure PE32+ parser: requires no external tools.
#
#   powershell -File verify_static_crt.ps1 -TargetFile <path.dll>
# ============================================================================
param(
    [Parameter(Mandatory = $true)][string]$TargetFile
)
$ErrorActionPreference = 'Stop'

$name = Split-Path $TargetFile -Leaf
if (!(Test-Path $TargetFile)) {
    Write-Error "[AetherDLL] file not found: $TargetFile"
    exit 1
}

$bytes = [System.IO.File]::ReadAllBytes($TargetFile)
if ($bytes.Length -lt 64 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
    Write-Error "[AetherDLL] $name is not a valid PE file (missing MZ header)"
    exit 1
}

$peOffset = [BitConverter]::ToInt32($bytes, 0x3C)
if ($peOffset -lt 0 -or ($peOffset + 24) -gt $bytes.Length) {
    Write-Error "[AetherDLL] $name has invalid PE header offset"
    exit 1
}
if ($bytes[$peOffset] -ne 0x50 -or $bytes[$peOffset + 1] -ne 0x45 -or $bytes[$peOffset + 2] -ne 0 -or $bytes[$peOffset + 3] -ne 0) {
    Write-Error "[AetherDLL] $name is missing PE signature"
    exit 1
}

$numSections = [BitConverter]::ToUInt16($bytes, $peOffset + 6)
$optHeaderSize = [BitConverter]::ToUInt16($bytes, $peOffset + 20)
$optOffset = $peOffset + 24
$magic = [BitConverter]::ToUInt16($bytes, $optOffset)

# PE32 (0x10B): DataDirectory starts at +96; PE32+ (0x20B): DataDirectory starts at +112.
if ($magic -eq 0x20B) {
    $importDirRva = [BitConverter]::ToUInt32($bytes, $optOffset + 112 + 8)
} elseif ($magic -eq 0x10B) {
    $importDirRva = [BitConverter]::ToUInt32($bytes, $optOffset + 96 + 8)
} else {
    Write-Error "[AetherDLL] $name has unsupported PE magic 0x$($magic.ToString('X'))"
    exit 1
}

$sectionsOffset = $optOffset + $optHeaderSize
$sections = @()
for ($i = 0; $i -lt $numSections; $i++) {
    $off = $sectionsOffset + ($i * 40)
    $vSize = [BitConverter]::ToUInt32($bytes, $off + 8)
    $vAddr = [BitConverter]::ToUInt32($bytes, $off + 12)
    $rawSize = [BitConverter]::ToUInt32($bytes, $off + 16)
    $rawPtr = [BitConverter]::ToUInt32($bytes, $off + 20)
    $sections += [PSCustomObject]@{
        VirtualAddress = $vAddr
        Span           = [Math]::Max($vSize, $rawSize)
        RawPtr         = $rawPtr
    }
}

function Convert-RvaToOffset([uint32]$rva) {
    foreach ($s in $sections) {
        if ($rva -ge $s.VirtualAddress -and $rva -lt ($s.VirtualAddress + $s.Span)) {
            return [int]($s.RawPtr + ($rva - $s.VirtualAddress))
        }
    }
    return -1
}

function Read-AsciiZ([int]$offset) {
    $end = $offset
    while ($end -lt $bytes.Length -and $bytes[$end] -ne 0) { $end++ }
    return [System.Text.Encoding]::ASCII.GetString($bytes, $offset, $end - $offset)
}

$imports = @()
if ($importDirRva -ne 0) {
    $descOff = Convert-RvaToOffset $importDirRva
    if ($descOff -lt 0) {
        Write-Error "[AetherDLL] ${name}: could not map import directory RVA 0x$($importDirRva.ToString('X'))"
        exit 1
    }
    while (($descOff + 20) -le $bytes.Length) {
        $nameRva = [BitConverter]::ToUInt32($bytes, $descOff + 12)
        $firstThunk = [BitConverter]::ToUInt32($bytes, $descOff + 16)
        if ($nameRva -eq 0 -and $firstThunk -eq 0) { break }
        if ($nameRva -ne 0) {
            $nameOff = Convert-RvaToOffset $nameRva
            if ($nameOff -ge 0) {
                $imports += Read-AsciiZ $nameOff
            }
        }
        $descOff += 20
    }
}

$forbidden = $imports | Where-Object { $_ -match '^(vcruntime|msvcp|concrt|vcomp)140.*\.dll$' }
if ($forbidden.Count -gt 0) {
    Write-Error "[AetherDLL] $name dynamically imports MSVC runtime DLL(s): $($forbidden -join ', '). Link with static CRT (/MT)."
    exit 1
}

Write-Host "[AetherDLL] $name -> static CRT OK ($($imports.Count) OS DLL imports)"
exit 0
