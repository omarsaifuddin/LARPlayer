param([ValidateRange(1,30)][int]$Rounds = 3, [switch]$Release, [switch]$Offline)
$ErrorActionPreference = 'Stop'
Set-Location "$PSScriptRoot/.."
$target = (Resolve-Path ../gpui-webgl).Path + '/target'
$profile = if ($Release) { 'release' } else { 'dev' }
$bin = if ($Release) { 'release' } else { 'debug' }
function Extract-Source($source, $pattern) {
    $match = [regex]::Match($source, "(?ms)$pattern")
    if (!$match.Success) { throw "LARPlayer source changed at $pattern" }
    $match.Value
}
$config = Get-Content src/config.rs -Raw -Encoding UTF8
$look = Extract-Source $config '^pub struct XrbLook .*?^}'
$colour = Extract-Source $config '^pub enum XrbColour .*?^}'
$defaults = Extract-Source $config '^impl Default for XrbLook .*?^}'
$cpu = Extract-Source (Get-Content src/ui.rs -Raw) '^fn process_cpu\(.*?^}'
foreach ($name in 'stock','fork') {
    $p = "target/xrb-$name"
    New-Item -ItemType Directory -Force "$p/src/xrb" | Out-Null
    $dep = if ($name -eq 'stock') {
        'git = "https://github.com/zed-industries/gpui", rev = "569d7cb873edffc25e47794f0c240c07bc01703f"'
    } else {
        'git = "https://github.com/omarsaifuddin/gpui-paint-surface", rev = "4d59d1c2"'
    }
    @"
[package]
name = "xrb-$name"
version = "0.1.0"
edition = "2024"
[profile.dev.package.xrb-$name]
opt-level = 3
[features]
surface = ["dep:gpui-webgl"]
[dependencies]
gpui = { $dep }
gpui_platform = { $dep }
anyhow = "1"
image = {version="0.25",default-features=false}
time = {version="0.3",features=["local-offset"]}
fastrand = "2"
windows = {version="0.62",features=["Win32_System_Threading"]}
gpui-webgl = {path="../../../gpui-webgl",optional=true}
"@ | Set-Content "$p/Cargo.toml" -Encoding ascii
    if (!(Test-Path "$p/Cargo.lock")) { Copy-Item ../gpui-webgl/Cargo.lock $p }
    # Use the player's wave and its defaults without pulling in audio, accounts or
    # vendor-only DirectComposition overlays. No rendering math is duplicated.
    $wave = Get-Content src/xrb.rs -Raw -Encoding UTF8
    if (!$wave.Contains('mod gpu;') -or !$wave.Contains('pub mod native;')) { throw 'XRB module layout changed' }
    $wave.Replace('mod gpu;', '#[cfg(feature="surface")] pub mod gpu;').Replace('pub mod native;', 'const _: () = ();') |
        Set-Content "$p/src/xrb.rs" -Encoding UTF8
    Copy-Item src/xrb/software.rs,src/xrb/gpu.rs "$p/src/xrb"
    "#[derive(Clone,Copy)] $look`n#[derive(Clone,Copy,PartialEq,Default)] $colour`n$defaults" |
        Set-Content "$p/src/config.rs" -Encoding UTF8
    $cpu | Set-Content "$p/src/cpu.rs" -Encoding ascii
    Copy-Item scripts/xrb-bench.rs "$p/src/main.rs"
    $flags = @()
    if ($Offline) { $flags += '--offline' }
    if ($name -eq 'fork') { $flags += '--features','surface' }
    cargo build --manifest-path "$p/Cargo.toml" --target-dir $target --profile $profile @flags
    if ($LASTEXITCODE) { throw "$name build failed" }
}
$paths = 'stock-cpu','fork-cpu','fork-gpu'
$results = @()
for ($round = 0; $round -lt $Rounds; $round++) {
    for ($i = 0; $i -lt 3; $i++) {
        $case = $paths[($round + $i) % 3]
        $name,$mode = $case.Split('-')
        $log = "$PWD/target/xrb-$case-$round.log"
        $info = New-Object System.Diagnostics.ProcessStartInfo
        $info.FileName = "$target/$bin/xrb-$name.exe"
        $info.Arguments = $mode
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        $proc = [System.Diagnostics.Process]::Start($info)
        $stdout = $proc.StandardOutput.ReadToEndAsync()
        $stderr = $proc.StandardError.ReadToEndAsync()
        if (!$proc.WaitForExit(90000)) { $proc.Kill(); throw "$case timed out, see $log.err" }
        $stdout.Result | Set-Content $log
        $stderr.Result | Set-Content "$log.err"
        $line = Get-Content $log | Where-Object { $_ -like 'RESULT *' }
        if ($proc.ExitCode -ne 0 -or $line -notmatch '^RESULT (\d+x\d+) ([\d.]+) ([\d.]+) ([\d.]+) ([\d.]+)$') {
            throw "$case failed, see $log.err"
        }
        if ($results.Count -and $Matches[1] -ne $results[0].Size) { throw "Different window dimensions" }
        $row = [pscustomobject]@{
            Round = $round+1
            Profile = $profile
            Case = $case
            Size = $Matches[1]
            FPS = $Matches[2]
            P50ms = $Matches[3]
            P95ms = $Matches[4]
            CPUmsPerFrame = $Matches[5]
        }
        $results += $row
        $row
    }
}
$results | Export-Csv "target/xrb-$profile.csv" -NoTypeInformation
