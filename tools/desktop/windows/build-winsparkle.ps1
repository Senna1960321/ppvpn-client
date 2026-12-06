# Build the exact upstream version with the display-time fullscreen gate. Never
# fall back to the unpatched NuGet DLL: that would restore the focus race.
param([Parameter(Mandatory=$true)][string]$Work,
      [Parameter(Mandatory=$true)][string]$Output)
$ErrorActionPreference = 'Stop'
$source = Join-Path $Work 'winsparkle-source'
$revision = '9f43e81c1dfcdacd4e8f24a2503d332870ae6ab8' # upstream v0.9.2
if (-not (Test-Path (Join-Path $source '.git'))) {
  git clone --no-checkout https://github.com/vslavik/winsparkle.git $source
  if ($LASTEXITCODE) { throw 'WinSparkle clone failed' }
}
# A separate work directory belongs to this build; do not reuse an arbitrary checkout.
git -C $source checkout --detach $revision
if ($LASTEXITCODE) { throw 'WinSparkle pinned checkout failed' }
if ((git -C $source rev-parse HEAD).Trim() -ne $revision) { throw 'WinSparkle revision mismatch' }
git -C $source submodule update --init --recursive --depth 1
if ($LASTEXITCODE) { throw 'WinSparkle pinned submodules failed' }
$patch = Join-Path $PSScriptRoot 'winsparkle-0.9.2-fullscreen.patch'
$patchMark = Join-Path $source '.ppvpn-fullscreen-patch.sha256'
$patchHash = (Get-FileHash $patch -Algorithm SHA256).Hash
if (Test-Path $patchMark) {
  if ((Get-Content $patchMark -Raw).Trim() -ne $patchHash) { throw 'Use a fresh build work directory for a changed WinSparkle patch' }
} else {
  git -C $source apply --unidiff-zero --check $patch
  if ($LASTEXITCODE) { throw 'WinSparkle patch does not apply cleanly' }
  git -C $source apply --unidiff-zero $patch
  if ($LASTEXITCODE) { throw 'WinSparkle patch failed' }
  Set-Content $patchMark $patchHash
}
Copy-Item (Join-Path $PSScriptRoot 'update_fullscreen.h') (Join-Path $source 'src/ppvpn_update_fullscreen.h')
$nugetFeed = Join-Path $Work 'winsparkle-nuget-feed'
Remove-Item -Recurse -Force $nugetFeed -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $nugetFeed | Out-Null
$nugetFeed = (Resolve-Path -LiteralPath $nugetFeed).Path
$pinnedNuGetPackages = @(
  @{ Id = 'gettext.tools'; Version = '0.23.1'; Sha256 = '5ebe03ccaacf61adb1854e444627ff41c8f03945e48a3af08c21d5c80e4a33fe' },
  @{ Id = 'microsoft.web.webview2'; Version = '1.0.3124.44'; Sha256 = '31d61a59a5d5ae2ef5dcb9f175b626c1d64218217f879701ec73ed8fd74b65ae' }
)
foreach ($pkg in $pinnedNuGetPackages) {
  $file = "$($pkg.Id).$($pkg.Version).nupkg"
  $dest = Join-Path $nugetFeed $file
  Invoke-WebRequest "https://api.nuget.org/v3-flatcontainer/$($pkg.Id)/$($pkg.Version)/$file" -OutFile $dest
  $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $dest).Hash.ToLowerInvariant()
  if ($actual -ne $pkg.Sha256) { throw "${file}: sha256 mismatch ($actual != $($pkg.Sha256))" }
}
$nugetConfig = Join-Path $nugetFeed 'NuGet.Config'
$escapedFeed = [System.Security.SecurityElement]::Escape($nugetFeed)
[System.IO.File]::WriteAllText($nugetConfig, @"
<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <packageSources>
    <clear />
    <add key="pinned" value="$escapedFeed" />
  </packageSources>
</configuration>
"@, [System.Text.UTF8Encoding]::new($false))
$packagesDir = Join-Path (Resolve-Path -LiteralPath $source).Path 'packages'
Remove-Item -Recurse -Force $packagesDir -ErrorAction SilentlyContinue
Push-Location $source
try {
  nuget restore WinSparkle.sln -NonInteractive -ConfigFile $nugetConfig -PackagesDirectory $packagesDir
  if ($LASTEXITCODE) { throw 'WinSparkle NuGet restore failed' }
  # Same supported MSBuild path as upstream. Dwmapi supplies physical frame bounds.
  $msbuild = Get-Command MSBuild.exe -ErrorAction SilentlyContinue
  if ($msbuild) { $msbuildPath = $msbuild.Source } else {
    $vswhere = "${env:ProgramFiles(x86)}/Microsoft Visual Studio/Installer/vswhere.exe"
    $msbuildPath = & $vswhere -latest -products '*' -requires Microsoft.Component.MSBuild -find 'MSBuild\**\Bin\MSBuild.exe' | Select-Object -First 1
    if (-not $msbuildPath) { throw 'MSBuild not found in the installed Visual Studio' }
  }
  & $msbuildPath WinSparkle.vcxproj /m /t:Build /p:Configuration=Release /p:Platform=x64 /p:PlatformToolset=v143
  if ($LASTEXITCODE) { throw 'Patched WinSparkle build failed' }
  $dll = Join-Path $source 'x64/Release/WinSparkle.dll'
  if (-not (Test-Path $dll)) { throw 'Patched WinSparkle output missing' }
  New-Item -ItemType Directory -Force (Split-Path $Output) | Out-Null
  Copy-Item $dll $Output
  Write-Host "WinSparkle $revision + fullscreen gate: $((Get-FileHash $Output -Algorithm SHA256).Hash)"
} finally { Pop-Location }
