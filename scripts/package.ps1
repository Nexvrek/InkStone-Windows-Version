#!/usr/bin/env pwsh
[CmdletBinding()]
param(
    [string]$InnoCompiler = 'ISCC.exe'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$project = Join-Path $repo 'app/InkStone.App/InkStone.App.csproj'
$installer = Join-Path $repo 'installer/InkStone.iss'
$compiler = (Get-Command $InnoCompiler -CommandType Application).Source
$version = Select-Xml -LiteralPath $project -XPath '/Project/PropertyGroup/Version' |
    ForEach-Object { $_.Node.InnerText }
if ($version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Expected a three-part app version in $project."
}
# An optional prerelease tag such as 1.1.1-rc.20261128.1 only affects the file
# name; Windows version resources must stay numeric.
$informational = Select-Xml -LiteralPath $project -XPath '/Project/PropertyGroup/InformationalVersion' |
    ForEach-Object { $_.Node.InnerText }
$buildSuffix = ''
if ($informational -and $informational -ne $version) {
    $buildSuffix = '-' + ($informational -replace ('^' + [regex]::Escape($version) + '-?'), '')
}

$dist = Join-Path $repo 'dist'
$publish = Join-Path $dist ("publish-" + [guid]::NewGuid())
$setupName = "InkStone-$version$buildSuffix-Windows-x64-Setup.exe"
$setupPath = Join-Path $dist $setupName
New-Item -ItemType Directory -Path $publish -Force | Out-Null

$previousRustDebug = $env:CARGO_PROFILE_RELEASE_DEBUG
$previousRustFlags = $env:CARGO_ENCODED_RUSTFLAGS
$flagSeparator = [char]31
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustFlags = if ($previousRustFlags) { $previousRustFlags -split $flagSeparator }
    elseif ($env:RUSTFLAGS) { $env:RUSTFLAGS -split '\s+' }
    else { @() }
try {
    $env:CARGO_PROFILE_RELEASE_DEBUG = '0'
    $env:CARGO_ENCODED_RUSTFLAGS = (@($rustFlags) + @(
        "-Ctarget-feature=+crt-static",
        "--remap-path-prefix=$cargoHome=/cargo",
        "--remap-path-prefix=$repo=/inkstone"
    )) -join $flagSeparator
    & (Join-Path $PSScriptRoot 'build.ps1') -Configuration Release -SkipApp
    & dotnet publish $project -c Release -r win-x64 --self-contained true -p:Platform=x64 `
        -p:InkStoneRuntimeVersion=10.0.15 -p:DebugType=none -o $publish
    if ($LASTEXITCODE -ne 0) {
        throw "dotnet publish exited with code $LASTEXITCODE."
    }
    foreach ($file in @('InkStone.App.exe', 'inkstone_core.dll', 'Microsoft.UI.Xaml.dll', 'coreclr.dll',
                       'InkStone.App.pri', 'MainWindow.xbf', 'LICENSE.txt', 'THIRD-PARTY-NOTICES.txt')) {
        if (-not (Test-Path -LiteralPath (Join-Path $publish $file) -PathType Leaf)) {
            throw "The publish output is missing $file."
        }
    }

    & $compiler "/DAppVersion=$version" "/DBuildSuffix=$buildSuffix" "/DPublishDir=$publish" "/DOutputDir=$dist" $installer
    if ($LASTEXITCODE -ne 0) {
        throw "Inno Setup exited with code $LASTEXITCODE."
    }

    $hash = (Get-FileHash -LiteralPath $setupPath -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $setupName" | Set-Content -LiteralPath "$setupPath.sha256" -Encoding ascii
    Write-Host "Installer: $setupPath"
    Write-Host "SHA-256:   $hash"
}
finally {
    $env:CARGO_PROFILE_RELEASE_DEBUG = $previousRustDebug
    $env:CARGO_ENCODED_RUSTFLAGS = $previousRustFlags
    $resolvedPublish = (Resolve-Path -LiteralPath $publish).Path
    $resolvedDist = (Resolve-Path -LiteralPath $dist).Path
    if ([System.IO.Path]::GetDirectoryName($resolvedPublish) -ne $resolvedDist) {
        throw "Refusing to remove an unexpected publish directory: $resolvedPublish"
    }
    Remove-Item -LiteralPath $resolvedPublish -Recurse -Force
}
