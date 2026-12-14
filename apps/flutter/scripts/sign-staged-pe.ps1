# Signs staged Windows PE files (.exe and .dll) and verifies that every staged
# PE file carries a Valid Authenticode signature before packaging:
#   - files in -AlwaysSign (our own binaries) are always signed;
#   - other staged .exe / .dll files that already have a Valid third-party
#     signature (e.g. wintun.dll, Visual C++ runtime DLLs) are preserved;
#   - any remaining unsigned or non-Valid .exe / .dll (e.g. Flutter engine,
#     WinSparkle, plugin or native-asset DLLs) is signed;
#   - non-PE files such as Flutter's ELF AOT snapshot data\app.so are ignored;
#   - after signing, every staged .exe / .dll is re-checked and any non-Valid
#     signature fails the build.
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)]
  [string] $StageDir,
  [string] $SignScript = (Join-Path $PSScriptRoot "sign-file.ps1"),
  [string[]] $AlwaysSign = @(),
  [scriptblock] $SignFile,
  [scriptblock] $GetSignature
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version 3

function ConvertTo-NormalizedRelPath([string] $Path) {
  $Path.Replace('/', '\').TrimStart('\').ToLowerInvariant()
}

function Get-StagedPeFiles([string] $Root) {
  @(Get-ChildItem -LiteralPath $Root -Recurse -File |
    Where-Object { $_.Extension.ToLowerInvariant() -in @(".exe", ".dll") } |
    Sort-Object FullName)
}

function Get-SignatureStatus($Signature) {
  if ($null -ne $Signature -and $null -ne $Signature.PSObject.Properties["Status"]) {
    return "$($Signature.Status)"
  }
  return "Unknown"
}

if (-not (Test-Path -LiteralPath $StageDir -PathType Container)) {
  throw "Stage directory does not exist: $StageDir"
}

if ($null -eq $SignFile) {
  if (-not (Test-Path -LiteralPath $SignScript -PathType Leaf)) {
    throw "Signing script not found: $SignScript"
  }
  $SignFile = {
    param([string] $FilePath)
    $prev = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
      & powershell -NoProfile -ExecutionPolicy Bypass -File $SignScript $FilePath
      if ($LASTEXITCODE -ne 0) {
        throw "sign-file.ps1 failed with exit code $LASTEXITCODE for $FilePath"
      }
    } finally {
      $ErrorActionPreference = $prev
    }
  }
}

if ($null -eq $GetSignature) {
  $GetSignature = {
    param([string] $FilePath)
    Get-AuthenticodeSignature -LiteralPath $FilePath
  }
}

$stageRoot = (Resolve-Path -LiteralPath $StageDir).Path.TrimEnd('\') + '\'
$peFiles = @(Get-StagedPeFiles $stageRoot)

$peByRel = @{}
foreach ($pe in $peFiles) {
  $rel = $pe.FullName.Substring($stageRoot.Length)
  $peByRel[(ConvertTo-NormalizedRelPath $rel)] = $pe
}

$alwaysSignSet = @{}
$missingAlways = @()
foreach ($entry in @($AlwaysSign)) {
  if (-not $entry) { continue }
  $norm = ConvertTo-NormalizedRelPath $entry
  if (-not $peByRel.ContainsKey($norm)) {
    $missingAlways += $entry
  }
  $alwaysSignSet[$norm] = $true
}
if (@($missingAlways).Count -gt 0) {
  throw "Required binaries missing from ${StageDir}: $($missingAlways -join ', ')"
}

$signedCount = 0
$keptCount = 0
foreach ($pe in $peFiles) {
  $rel = $pe.FullName.Substring($stageRoot.Length)
  $relNorm = ConvertTo-NormalizedRelPath $rel
  if ($alwaysSignSet.ContainsKey($relNorm)) {
    Write-Host "signing (own): $rel"
    & $SignFile $pe.FullName
    $signedCount++
    continue
  }

  $sig = & $GetSignature $pe.FullName
  $status = Get-SignatureStatus $sig
  if ($status -eq "Valid") {
    $subject = ""
    if ($null -ne $sig -and
        $null -ne $sig.PSObject.Properties["SignerCertificate"] -and
        $null -ne $sig.SignerCertificate -and
        $null -ne $sig.SignerCertificate.PSObject.Properties["Subject"]) {
      $subject = " ($($sig.SignerCertificate.Subject))"
    }
    Write-Host "keeping valid signature: $rel$subject"
    $keptCount++
  } else {
    Write-Host "signing ($status): $rel"
    & $SignFile $pe.FullName
    $signedCount++
  }
}

$verifiedPeFiles = @(Get-StagedPeFiles $stageRoot)
$invalid = @()
foreach ($pe in $verifiedPeFiles) {
  $rel = $pe.FullName.Substring($stageRoot.Length)
  $sig = & $GetSignature $pe.FullName
  $status = Get-SignatureStatus $sig
  if ($status -ne "Valid") {
    $invalid += "$rel ($status)"
  }
}
if (@($invalid).Count -gt 0) {
  throw "Staged PE files without a Valid Authenticode signature:`n  $($invalid -join "`n  ")"
}

Write-Host "verified Authenticode signatures on $(@($verifiedPeFiles).Count) staged PE files (signed: $signedCount, kept existing: $keptCount)"
