# Packages the Windows build into target/windows/:
#   K-tune-<version>-windows-x64.zip   (portable: extract and run)
#   K-tune-<version>-windows-x64.msi   (installer, per user, no administrator rights)
# Needs: cargo build --release, ./scripts/setup-windows.ps1 (lib/), and for the MSI
# WiX Toolset 5 and its Util extension:
#   dotnet tool install --global wix --version 5.0.2
#   wix extension add -g WixToolset.Util.wixext/5.0.2
param(
    [string]$Exe = "target/release/k-tune.exe",
    [switch]$NoMsi
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$out = "target/windows"
$stage = "$out/K-tune"
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
New-Item -ItemType Directory -Force "$stage/lib" | Out-Null
Copy-Item $Exe "$stage/k-tune.exe"
Copy-Item README.md, LICENSE, THIRD-PARTY-NOTICES.md $stage
Copy-Item lib/libmpv-2.dll "$stage/lib/"
Copy-Item lib/yt-dlp "$stage/lib/yt-dlp" -Recurse

$zip = "$out/K-tune-$version-windows-x64.zip"
Compress-Archive -Path $stage -DestinationPath $zip
Write-Host "$zip  $((Get-FileHash $zip -Algorithm SHA256).Hash)"

if ($NoMsi) { return }
# MSI versions are numbers only: "0.12.0-beta.1" -> "0.12.0".
$msiVersion = ($version -split '[-+]')[0]
$msi = "$out/K-tune-$version-windows-x64.msi"
wix build installer/k-tune.wxs -arch x64 -ext WixToolset.Util.wixext -o $msi `
    -d "Version=$msiVersion" -d "Stage=$((Resolve-Path $stage).Path)" -d "Assets=$((Resolve-Path assets).Path)"
if ($LASTEXITCODE -ne 0) { throw "wix build failed ($LASTEXITCODE)" }
Remove-Item "$out/*.wixpdb" -ErrorAction SilentlyContinue
Write-Host "$msi  $((Get-FileHash $msi -Algorithm SHA256).Hash)"
