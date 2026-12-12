param(
    [string]$Version = "1.0.0",
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$app = Split-Path -Parent $PSScriptRoot
$repo = Resolve-Path (Join-Path $app "..\..")
$release = Join-Path $app "target\release"
$package = Join-Path $release "package"
$output = Join-Path $app "target\installer"

if (-not $SkipBuild) {
    Push-Location $app
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
    } finally {
        Pop-Location
    }
}

if (Test-Path $package) { Remove-Item -Recurse -Force $package }
New-Item -ItemType Directory -Force $package | Out-Null
Copy-Item (Join-Path $release "Vexil.exe") $package

$ffmpeg = Join-Path $repo "target\ffmpeg\bin"
Get-ChildItem $ffmpeg -Filter *.dll | Copy-Item -Destination $package

foreach ($name in "dxcompiler.dll", "dxil.dll", "onnxruntime.dll", "onnxruntime_providers_shared.dll") {
    $found = @($release, (Join-Path $repo "target\release")) |
        ForEach-Object { Join-Path $_ $name } |
        Where-Object { Test-Path $_ } |
        Select-Object -First 1
    if (-not $found) { throw "missing $name" }
    Copy-Item $found $package
}

$iscc = @(
    (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"),
    "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
    "C:\Program Files\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw "Inno Setup 6 is not installed: winget install JRSoftware.InnoSetup" }

& $iscc "/DAppVersion=$Version" "/DSourceDir=$package" "/DOutputDir=$output" (Join-Path $PSScriptRoot "vexil.iss")
if ($LASTEXITCODE -ne 0) { throw "ISCC failed" }

$zip = Join-Path $output "Vexil-$Version-windows-x64-portable.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive -Path (Join-Path $package "*") -DestinationPath $zip
Get-ChildItem $output
