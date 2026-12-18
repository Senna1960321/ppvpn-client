<#
.SYNOPSIS
  Installs, runs and uninstalls the Flutter app's Windows installer (ci.yml,
  job flutter, on the administrator runner).

.DESCRIPTION
  1. Installs -Installer silently and checks the install directory (the
     Flutter bundle, the push agent, the service binaries, wintun.dll,
     WinSparkle.dll, install-files.txt, uninstall.exe, LICENSE.txt), the
     running service, the uninstall entry and the Start menu shortcut's
     AppUserModelID. Then runs it again with WinSparkle.dll held open (sharing
     reads only, as a VM's guest agent held it): it must stop before changing
     anything, exit code 2, the service running again and the installed files
     as they were.
  2. Starts the installed app in the tray (--background), checks its
     notification registration, sets the installer's quit event and
     expects the app to exit by itself.
  3. Starts it again and uninstalls with /S /PURGE: the app, the service,
     the directory, the entries and the user's data are gone.
  Leaves no PPVPN installed, whatever fails.
#>
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][string] $Installer,
  # Optional public .cer produced by package-windows.ps1 -TestSparseMsix so
  # Add-AppxPackage trusts the temporary CI sparse package and verifies
  # registration + uninstall cleanup. Always removed in finally.
  [string] $SparseTestCert
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version 3

# apps/flutter/packaging/windows/ppvpn.nsi
$dir = Join-Path $env:ProgramFiles "PPVPN"
$exe = Join-Path $dir "ppvpn.exe"
$uninstallKey = "HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\PPVPN"
$shortcut = Join-Path $env:ProgramData "Microsoft\Windows\Start Menu\Programs\PPVPN.lnk"
$service = "ppvpn_service"
$quitEvent = "Local\PPVPN.Desktop.Quit"
$aumid = "PeakPass.PPVPN"

# Point local or test-enabled builds at a closed loopback port so background
# launches do not contact a live backend or fail when built without
# PPVPN_API_BASE_DEFAULT.
$env:PPVPN_API_BASE = "http://127.0.0.1:9"

# Checks the installed Flutter bundle against the expected layout and
# install-files.txt.
function Test-FlutterInstall {
  foreach ($file in @("ppvpn.exe", "flutter_windows.dll", "ppvpn_flutter.dll", "data\icudtl.dat", "data\app.so",
      "data\flutter_assets", "Assets\AppLogo.png", "ppvpn-service.exe",
      "ppvpn-service-install.exe", "ppvpn-service-uninstall.exe", "wintun.dll", "WinSparkle.dll",
      "install-files.txt", "uninstall.exe", "LICENSE.txt")) {
    if (-not (Test-Path -LiteralPath (Join-Path $dir $file))) { throw "not installed: $file" }
  }
  foreach ($file in @("ppvpn-push-agent.exe", "ppvpn.pri", "runtimes", "Microsoft.WindowsAppRuntime.dll")) {
    if (Test-Path -LiteralPath (Join-Path $dir $file)) { throw "retired file still installed: $file" }
  }
  $listed = @(Get-Content -LiteralPath (Join-Path $dir "install-files.txt"))
  foreach ($file in Get-ChildItem -LiteralPath $dir -Recurse -File) {
    $relative = $file.FullName.Substring($dir.Length + 1)
    if ($relative -notin $listed -and $relative -ne "uninstall.exe" -and $relative -notlike "*.log") {
      throw "installed but not in install-files.txt: $relative"
    }
  }
}

function Install([string] $Path) {
  Write-Host "==> $Path /S"
  $process = Start-Process -FilePath $Path -ArgumentList "/S" -Wait -PassThru
  if ($process.ExitCode -ne 0) {
    Show-FilesInUse
    throw "$Path /S exited with $($process.ExitCode)"
  }
}

# What a silent installer that stopped on files in use (exit code 2) reported.
function Show-FilesInUse {
  $report = Join-Path $env:TEMP "ppvpn-setup-files-in-use.txt"
  if (Test-Path -LiteralPath $report) {
    Write-Host "files in use, as the installer reported them:"
    Get-Content -LiteralPath $report | ForEach-Object { Write-Host "  $_" }
    Remove-Item -LiteralPath $report
  }
}

function Wait-Until([string] $What, [int] $Seconds, [scriptblock] $Condition) {
  $deadline = (Get-Date).AddSeconds($Seconds)
  while (-not (& $Condition)) {
    if ((Get-Date) -gt $deadline) { throw "timed out after $Seconds s: $What" }
    Start-Sleep -Milliseconds 500
  }
}

function Test-QuitEvent {
  try {
    [System.Threading.EventWaitHandle]::OpenExisting($quitEvent).Dispose()
    return $true
  } catch {
    # Not there (yet).
    return $false
  }
}

function Start-App {
  Get-Process ppvpn -ErrorAction SilentlyContinue | Stop-Process -Force
  $process = Start-Process -FilePath $exe -ArgumentList "--background" -PassThru
  Wait-Until "the app's quit event" 60 { Test-QuitEvent }
  return $process
}

function Uninstall {
  $uninstaller = Join-Path $dir "uninstall.exe"
  if (-not (Test-Path -LiteralPath $uninstaller)) { return }
  Write-Host "==> $uninstaller /S /PURGE"
  # The uninstaller runs from a copy in %TEMP%: wait for what it removes, the
  # user's data (/PURGE) last.
  $process = Start-Process -FilePath $uninstaller -ArgumentList "/S", "/PURGE" -PassThru
  try {
    Wait-Until "the uninstaller" 120 {
      -not (Test-Path -LiteralPath $dir) -and -not (Test-Path $uninstallKey) -and
      -not (Test-Path -LiteralPath (Join-Path $env:LOCALAPPDATA "PPVPN"))
    }
  } catch {
    Show-UninstallState $process
    throw
  }
}

# What is left when the uninstaller times out (#425): its launcher's exit, which of the
# three conditions still holds and the files in each place, and what still runs (the
# app, the push agent, NSIS's copy of the uninstaller in %TEMP%, the service).
function Show-UninstallState($Process) {
  Write-Host "--- the uninstaller timed out; what is left:"
  $launcher = if ($Process.HasExited) { "exited with $($Process.ExitCode)" } else { "still running" }
  Write-Host "uninstall.exe: $launcher"
  Write-Host "uninstall key: $(if (Test-Path $uninstallKey) { 'present' } else { 'gone' })"
  foreach ($path in @($dir, (Join-Path $env:LOCALAPPDATA "PPVPN"))) {
    if (-not (Test-Path -LiteralPath $path)) { Write-Host "gone: $path"; continue }
    Write-Host "left: $path"
    Get-ChildItem -LiteralPath $path -Recurse -Force -ErrorAction SilentlyContinue |
      Select-Object -First 40 | ForEach-Object { Write-Host "  $($_.FullName)" }
  }
  Get-Process -ErrorAction SilentlyContinue |
    Where-Object { $_.ProcessName -like "ppvpn*" -or $_.ProcessName -like "Un_*" -or $_.ProcessName -like "Au_*" } |
    ForEach-Object {
      $path = try { $_.Path } catch { "" }
      Write-Host "running: $($_.ProcessName) (pid $($_.Id)) $path"
    }
  Get-Service $service -ErrorAction SilentlyContinue | ForEach-Object { Write-Host "service ${service}: $($_.Status)" }
  # Whatever else still has a file of the install loaded (a crash report, a
  # scanner), and the app's crashes in the last minutes.
  Get-Process -ErrorAction SilentlyContinue | ForEach-Object {
    $process = $_
    $held = try { @($process.Modules | Where-Object { $_.FileName -like "$dir\*" }) } catch { @() }
    if ($held.Count -gt 0) {
      Write-Host "holds files: $($process.ProcessName) (pid $($process.Id)): $(($held | ForEach-Object { Split-Path -Leaf $_.FileName }) -join ', ')"
    }
  }
  Get-WinEvent -FilterHashtable @{ LogName = "Application"; Id = 1000, 1001, 1002; StartTime = (Get-Date).AddMinutes(-10) } `
    -ErrorAction SilentlyContinue |
    Where-Object { $_.Message -like "*ppvpn*" } |
    ForEach-Object { Write-Host "event $($_.Id) at $($_.TimeCreated): $(($_.Message -split "`n")[0..3] -join ' | ')" }
}

$importedCertThumbprint = $null
$sparsePackageName = $null
try {
  if ($SparseTestCert) {
    $imported = Import-Certificate -FilePath $SparseTestCert -CertStoreLocation "Cert:\LocalMachine\Root"
    $importedCertThumbprint = $imported.Thumbprint
    Write-Host "imported CI sparse test cert: $importedCertThumbprint"
  }

  # Plant legacy push-agent artifacts to verify upgrade cleanup.
  $runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
  if (-not (Test-Path -LiteralPath $runKey)) { New-Item -Path $runKey -Force | Out-Null }
  Set-ItemProperty -Path $runKey -Name "PPVPNPushAgent" -Value "`"$dir\ppvpn-push-agent.exe`""
  $legacyDataDir = Join-Path $env:LOCALAPPDATA "PPVPN"
  New-Item -ItemType Directory -Force -Path $legacyDataDir | Out-Null
  $legacyAgentFile = Join-Path $legacyDataDir "push-agent.json"
  Set-Content -LiteralPath $legacyAgentFile -Value "{}" -Encoding Ascii

  # --- 1. install --------------------------------------------------------------------
  Install $Installer
  Test-FlutterInstall
  if (Get-ItemProperty -Path $runKey -Name "PPVPNPushAgent" -ErrorAction SilentlyContinue) {
    throw "legacy PPVPNPushAgent Run value was not removed by installer"
  }
  if (Test-Path -LiteralPath $legacyAgentFile) {
    throw "legacy push-agent.json was not removed by installer"
  }
  Write-Host "legacy push-agent autostart and state cleaned up on install"
  $sparseNameFile = Join-Path $dir "sparse-package-name.txt"
  if (Test-Path -LiteralPath $sparseNameFile) {
    $sparsePackageName = (Get-Content -LiteralPath $sparseNameFile | Select-Object -First 1).Trim()
    if (-not $sparsePackageName) { throw "sparse-package-name.txt is empty" }
    $pkg = Get-AppxPackage -Name $sparsePackageName -ErrorAction SilentlyContinue |
      Where-Object { $_.Name -eq $sparsePackageName }
    if (-not $pkg) { throw "sparse MSIX package '$sparsePackageName' was not registered" }
    Write-Host "registered sparse MSIX package: $($pkg.PackageFullName)"
  }
  $state = (Get-Service $service).Status
  if ($state -ne "Running") { throw "$service is $state" }
  $imagePath = (Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Services\$service").ImagePath
  if ($imagePath.Trim('"') -ne (Join-Path $dir "ppvpn-service.exe")) { throw "$service runs $imagePath" }
  $entry = Get-ItemProperty $uninstallKey
  if ($entry.DisplayName -ne "PPVPN" -or -not $entry.DisplayVersion) { throw "uninstall entry: $($entry | Out-String)" }
  Write-Host "installed $($entry.DisplayVersion)"
  # ppvpn.exe --set-shortcut-aumid (rust/src/aumid.rs), run by the installer.
  $shell = New-Object -ComObject Shell.Application
  $link = $shell.Namespace((Split-Path -Parent $shortcut)).ParseName((Split-Path -Leaf $shortcut))
  if (-not $link) { throw "no Start menu shortcut at $shortcut" }
  $linkAumid = $link.ExtendedProperty("System.AppUserModel.ID")
  if ($linkAumid -ne $aumid) { throw "the shortcut's AppUserModelID is '$linkAumid', not $aumid" }
  $held = Join-Path $dir "WinSparkle.dll"
  $handle = [System.IO.File]::Open($held, "Open", "Read", "Read")
  try {
    Write-Host "==> $Installer /S, $held held open"
    $process = Start-Process -FilePath $Installer -ArgumentList "/S" -Wait -PassThru
    if ($process.ExitCode -ne 2) { throw "with $held held open, $Installer /S exited with $($process.ExitCode), not 2" }
    # Restart Manager named this script's process as the holder.
    $report = Join-Path $env:TEMP "ppvpn-setup-files-in-use.txt"
    if (-not (Select-String -LiteralPath $report -SimpleMatch "WinSparkle.dll: " -Quiet) -or
        -not (Select-String -LiteralPath $report -SimpleMatch "(pid $PID" -Quiet)) {
      Show-FilesInUse
      throw "the installer's report does not name pid $PID holding WinSparkle.dll"
    }
    Show-FilesInUse
  } finally {
    $handle.Dispose()
  }
  Wait-Until "$service running again" 30 { (Get-Service $service).Status -eq "Running" }
  Test-FlutterInstall
  Write-Host "the installer stopped on a held file and left the install as it was"

  # --- 2. the installer's quit event -----------------------------------------------------
  $app = Start-App
  $classes = "HKCU:\Software\Classes"
  $display = (Get-ItemProperty "$classes\AppUserModelId\$aumid").DisplayName
  $server = (Get-ItemProperty "$classes\CLSID\{FCD3C3FA-FCA6-4F2D-BC9E-BEA74D70EBBE}\LocalServer32").'(default)'
  if ($display -ne "PPVPN" -or $server -ne "`"$exe`" --toast-activated") {
    throw "notification registration: '$display', '$server'"
  }
  # Protocol activation forwarding (both numeric and non-numeric ppvpn://push/<ref>).
  foreach ($link in @("ppvpn://push/42", "ppvpn://push/dlv_smoke-1")) {
    $fwd = Start-Process -FilePath $exe -ArgumentList $link -Wait -PassThru
    if ($fwd.ExitCode -ne 0) { throw "protocol activation $link exited with $($fwd.ExitCode)" }
  }
  if ($app.HasExited) { throw "running instance exited unexpectedly after protocol activation" }
  Write-Host "protocol activation links forwarded cleanly to running instance"
  $signal = [System.Threading.EventWaitHandle]::OpenExisting($quitEvent)
  [void]$signal.Set()
  $signal.Dispose()
  if (-not $app.WaitForExit(30000)) { throw "the app did not quit on $quitEvent" }
  Write-Host "the app quit on $quitEvent"

  # --- 3. uninstall, the app running ------------------------------------------------------
  [void](Start-App)
  Uninstall
  if (Get-Process ppvpn -ErrorAction SilentlyContinue) { throw "ppvpn.exe still runs after the uninstall" }
  if (Get-Service $service -ErrorAction SilentlyContinue) { throw "$service is still registered" }
  foreach ($path in @($shortcut, "$classes\AppUserModelId\$aumid", (Join-Path $env:LOCALAPPDATA "PPVPN"))) {
    if (Test-Path -LiteralPath $path) { throw "left after the uninstall: $path" }
  }
  if ($sparsePackageName) {
    $leftPkg = Get-AppxPackage -Name $sparsePackageName -ErrorAction SilentlyContinue |
      Where-Object { $_.Name -eq $sparsePackageName }
    if ($leftPkg) { throw "sparse MSIX package '$sparsePackageName' remained after uninstall" }
    Write-Host "sparse MSIX package removed on uninstall"
  }
  Write-Host "installer smoke test passed"
} finally {
  try { Uninstall } catch { Write-Warning "cleanup: $_" }
  if ($sparsePackageName) {
    try {
      Get-AppxPackage -Name $sparsePackageName -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -eq $sparsePackageName } |
        Remove-AppxPackage -ErrorAction SilentlyContinue
    } catch { Write-Warning "sparse package cleanup: $_" }
  }
  if ($importedCertThumbprint) {
    Remove-Item -LiteralPath "Cert:\LocalMachine\Root\$importedCertThumbprint" -Force -ErrorAction SilentlyContinue
  }
  Get-Process ppvpn, ppvpn-push-agent -ErrorAction SilentlyContinue | Stop-Process -Force
}
