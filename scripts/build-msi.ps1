# Builds LARPlayer's Windows installer: target\installer\LARPlayer-<version>-x64.msi.
#
# The exe is built here on its own, in target\installer, so a dev build is never what ships:
# with the C runtime linked in, so it runs on a PC without the Visual C++ redistributable.
# WiX comes from the repo's tool manifest (.config/dotnet-tools.json; needs the .NET SDK).
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches.Groups[1].Value
$target = Join-Path $root 'target\installer'

# Every library's licence travels with the program. Without the right cargo-about on PATH, it is
# built once, in target\tools.
$about = 'cargo-about'
if (!(Get-Command $about -ErrorAction Ignore) -or (& $about --version) -ne 'cargo-about 0.9.3') {
    $localAbout = Join-Path $root 'target\tools\bin\cargo-about.exe'
    if ((Test-Path $localAbout) -and (& $localAbout --version) -eq 'cargo-about 0.9.3') {
        $about = $localAbout
    } else {
        cargo install cargo-about --version 0.9.3 --features cli --locked --root target\tools
        if ($LASTEXITCODE) { exit $LASTEXITCODE }
        $about = $localAbout
    }
}
New-Item -ItemType Directory -Force $target | Out-Null
$licenses = Join-Path $target 'THIRD-PARTY-LICENSES.txt'
& $about generate --locked --fail -o $licenses about.hbs
if ($LASTEXITCODE) { exit $LASTEXITCODE }

$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --release --locked --bin LARPlayer --target-dir $target
if ($LASTEXITCODE) { exit $LASTEXITCODE }

# The licence page shows COPYING, which the dialog only reads as RTF.
$text = (Get-Content COPYING -Raw).Replace('\', '\\').Replace('{', '\{').Replace('}', '\}') -replace "`r?`n", "\par`r`n"
$license = Join-Path $target 'License.rtf'
Set-Content -Path $license -Encoding ascii -Value "{\rtf1\ansi\deff0{\fonttbl{\f0 Segoe UI;}}\fs16 $text}"

dotnet tool restore | Out-Null
dotnet tool run wix extension add -g WixToolset.UI.wixext/5.0.2 | Out-Null
$msi = Join-Path $target "LARPlayer-$version-x64.msi"
dotnet tool run wix build installer\LARPlayer.wxs -arch x64 -ext WixToolset.UI.wixext `
    -d Version=$version -d Exe="$target\release\LARPlayer.exe" -d License=$license `
    -d ThirdParty=$licenses -o $msi
if ($LASTEXITCODE) { exit $LASTEXITCODE }
Write-Host "Built $msi"
