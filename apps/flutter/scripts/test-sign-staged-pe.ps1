# Unit tests for apps/flutter/scripts/sign-staged-pe.ps1.
# Runs on Windows without Azure credentials using mock sign/inspect hooks, plus
# a real Get-AuthenticodeSignature check against a Windows SDK binary when provided.
[CmdletBinding()]
param(
  [string] $SignedSampleExe
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version 3

$scriptPath = Join-Path $PSScriptRoot "sign-staged-pe.ps1"
$tempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("sign-staged-pe-test-" + [guid]::NewGuid().ToString("N"))

function Assert-True([bool] $Condition, [string] $Message) {
  if (-not $Condition) { throw "Assertion failed: $Message" }
}

function New-StubFile([string] $Root, [string] $RelPath) {
  $full = Join-Path $Root $RelPath
  $dir = Split-Path -Parent $full
  if (-not (Test-Path -LiteralPath $dir)) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
  }
  [System.IO.File]::WriteAllBytes($full, [byte[]]@(0x4D, 0x5A))
  return $full
}

try {
  # --- Case 1: Mixed staged layout (own binaries, unsigned DLLs, nested DLL,
  #             valid 3rd-party DLLs, non-PE data\app.so) ---
  $case1 = Join-Path $tempRoot "case1"
  New-Item -ItemType Directory -Force -Path $case1 | Out-Null
  $expectedFiles = @(
    "ppvpn.exe",
    "ppvpn_flutter.dll",
    "cnativeapi.dll",
    "flutter_windows.dll",
    "WinSparkle.dll",
    "window_manager_plugin.dll",
    "sub\nested_native.dll",
    "wintun.dll",
    "vcruntime140.dll",
    "data\app.so",
    "data\icudtl.dat"
  )
  foreach ($f in $expectedFiles) { New-StubFile $case1 $f | Out-Null }

  $state = @{
    "wintun.dll"       = [pscustomobject]@{ Status = "Valid"; SignerCertificate = [pscustomobject]@{ Subject = "CN=WireGuard LLC" } }
    "vcruntime140.dll" = [pscustomobject]@{ Status = "Valid"; SignerCertificate = [pscustomobject]@{ Subject = "CN=Microsoft Corporation" } }
    "ppvpn.exe"        = [pscustomobject]@{ Status = "Valid"; SignerCertificate = [pscustomobject]@{ Subject = "CN=Old Signer" } }
  }
  $signed = [System.Collections.Generic.List[string]]::new()
  $case1Root = (Resolve-Path -LiteralPath $case1).Path.TrimEnd('\') + '\'

  & $scriptPath -StageDir $case1 `
    -AlwaysSign @("ppvpn.exe", "ppvpn_flutter.dll") `
    -GetSignature {
      param([string] $p)
      $rel = $p.Substring($case1Root.Length).ToLowerInvariant()
      if ($state.ContainsKey($rel)) { return $state[$rel] }
      return [pscustomobject]@{ Status = "NotSigned"; SignerCertificate = $null }
    } `
    -SignFile {
      param([string] $p)
      $rel = $p.Substring($case1Root.Length).ToLowerInvariant()
      $signed.Add($rel)
      $state[$rel] = [pscustomobject]@{ Status = "Valid"; SignerCertificate = [pscustomobject]@{ Subject = "CN=PeakPass Labs LLC" } }
    }

  $expectedSigned = @(
    "cnativeapi.dll",
    "flutter_windows.dll",
    "ppvpn.exe",
    "ppvpn_flutter.dll",
    "sub\nested_native.dll",
    "window_manager_plugin.dll",
    "winsparkle.dll"
  )
  $actualSigned = @($signed | Sort-Object)
  Assert-True ($actualSigned.Count -eq $expectedSigned.Count) "Expected $($expectedSigned.Count) signed files, got $($actualSigned.Count): $($actualSigned -join ', ')"
  for ($i = 0; $i -lt $expectedSigned.Count; $i++) {
    Assert-True ($actualSigned[$i] -eq $expectedSigned[$i]) "Mismatch at index ${i}: expected '$($expectedSigned[$i])', got '$($actualSigned[$i])'"
  }
  Assert-True ($actualSigned -notcontains "wintun.dll") "wintun.dll must not be re-signed"
  Assert-True ($actualSigned -notcontains "vcruntime140.dll") "vcruntime140.dll must not be re-signed"
  Assert-True ($actualSigned -notcontains "data\app.so") "data\app.so must not be signed"

  # --- Case 2: Post-signing verification fails loudly if any PE remains unsigned ---
  $case2 = Join-Path $tempRoot "case2"
  New-Item -ItemType Directory -Force -Path $case2 | Out-Null
  New-StubFile $case2 "cnativeapi.dll" | Out-Null
  $failed = $false
  $errMsg = ""
  try {
    & $scriptPath -StageDir $case2 `
      -GetSignature { param([string] $p) [pscustomobject]@{ Status = "NotSigned"; SignerCertificate = $null } } `
      -SignFile { param([string] $p) }
  } catch {
    $failed = $true
    $errMsg = "$_"
  }
  Assert-True $failed "Post-signing verification must throw when a PE remains NotSigned"
  Assert-True ($errMsg -match "cnativeapi\.dll") "Error message must name cnativeapi.dll, got: $errMsg"

  # --- Case 3: Single-file and empty-directory StrictMode v3 boundary ---
  $case3Single = Join-Path $tempRoot "case3-single"
  New-Item -ItemType Directory -Force -Path $case3Single | Out-Null
  New-StubFile $case3Single "only.dll" | Out-Null
  $singleSigned = [System.Collections.Generic.List[string]]::new()
  $singleState = @{ Valid = $false }
  & $scriptPath -StageDir $case3Single `
    -AlwaysSign @("only.dll") `
    -GetSignature {
      param([string] $p)
      if ($singleState.Valid) { return [pscustomobject]@{ Status = "Valid"; SignerCertificate = $null } }
      return [pscustomobject]@{ Status = "NotSigned"; SignerCertificate = $null }
    } `
    -SignFile {
      param([string] $p)
      $singleSigned.Add($p)
      $singleState.Valid = $true
    }
  Assert-True ($singleSigned.Count -eq 1) "Single-file stage must sign exactly once"

  $case3Empty = Join-Path $tempRoot "case3-empty"
  New-Item -ItemType Directory -Force -Path $case3Empty | Out-Null
  New-StubFile $case3Empty "data\app.so" | Out-Null
  & $scriptPath -StageDir $case3Empty `
    -GetSignature { param([string] $p) throw "should not be called for non-PE files" } `
    -SignFile { param([string] $p) throw "should not be called for non-PE files" }

  # --- Case 4: Missing -AlwaysSign binary throws immediately ---
  $missingFailed = $false
  try {
    & $scriptPath -StageDir $case3Empty -AlwaysSign @("ppvpn.exe") `
      -GetSignature { param([string] $p) [pscustomobject]@{ Status = "Valid"; SignerCertificate = $null } } `
      -SignFile { param([string] $p) }
  } catch {
    $missingFailed = $true
  }
  Assert-True $missingFailed "Missing AlwaysSign binary must throw"

  # --- Case 5: Real Get-AuthenticodeSignature path against a real signed binary ---
  if ($SignedSampleExe) {
    $case5 = Join-Path $tempRoot "case5-real"
    New-Item -ItemType Directory -Force -Path $case5 | Out-Null
    Copy-Item -LiteralPath $SignedSampleExe -Destination (Join-Path $case5 (Split-Path -Leaf $SignedSampleExe))
    $realState = @{ Calls = 0 }
    & $scriptPath -StageDir $case5 -SignFile {
      param([string] $p)
      $realState.Calls++
    }
    Assert-True ($realState.Calls -eq 0) "Real valid Microsoft-signed binary must not be re-signed"
  }

  Write-Host "test-sign-staged-pe.ps1: all checks passed"
} finally {
  Remove-Item -Recurse -Force -LiteralPath $tempRoot -ErrorAction SilentlyContinue
}
