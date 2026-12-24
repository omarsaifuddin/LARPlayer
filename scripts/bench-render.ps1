# Run from the repository root. The test window closes on its own.
param(
    [ValidateSet("redraw", "xrb", "display", "aero", "aero-display", "soap", "soap-display", "verify")]
    [string]$Mode = "redraw",
    [switch]$Reference,
    [switch]$Measure,
    # A settings folder to run with instead of an empty one (a copy, with a library to show).
    [string]$Config
)

$build = cargo test --release --locked --bin LARPlayer --no-run --message-format=json-render-diagnostics
if ($LASTEXITCODE) { throw "Benchmark build failed" }
$binary = $build | ForEach-Object { ConvertFrom-Json $_ } |
    Where-Object { $_.executable -and $_.target.name -eq 'LARPlayer' } |
    Select-Object -Last 1 -ExpandProperty executable
if (!$binary) { throw "No benchmark executable" }
if ($Reference -and $Mode -eq "verify") { throw "Verification requires native XRB" }

# Set variables only in the child. Never load the listener's real accounts.
$info = New-Object System.Diagnostics.ProcessStartInfo
$info.FileName = $binary
$info.Arguments = "ui::render_benchmark --exact --ignored --nocapture"
$info.UseShellExecute = $false
$info.CreateNoWindow = $true
$info.WindowStyle = [System.Diagnostics.ProcessWindowStyle]::Hidden
$vars = $info.EnvironmentVariables
$vars["LARPLAYER_CONFIG_DIR"] = if ($Config) { $Config } else { Join-Path $PWD "target/render-bench/$Mode" }
$vars["LARPLAYER_RENDER_BENCH"] = $Mode
$vars["GPUI_FRAME_TIMING"] = "1"
$vars["LARPLAYER_GPU_TIMING"] = "1"
$vars["LARPLAYER_GLASS_TIMING"] = "1"
foreach ($key in "LARPLAYER_SOFTWARE_XRB", "LARPLAYER_GPUI_AERO") {
    if ($Reference) { $vars[$key] = "1" } else { $vars.Remove($key) }
}
$info.RedirectStandardError = $true
$info.RedirectStandardOutput = $true
$process = [System.Diagnostics.Process]::Start($info)
$stdout = $process.StandardOutput.ReadToEndAsync()
$stderr = $process.StandardError.ReadToEndAsync()
if ($Measure -and $Mode -notin "verify", "themes") {
    # Past startup (the window, its layers and their shaders).
    Start-Sleep -Milliseconds 3500
    $pattern = "pid_$($process.Id)_*engtype_3d"
    $samples = Get-Counter '\GPU Engine(*)\Utilization Percentage' -SampleInterval 1 -MaxSamples 6 -ErrorAction SilentlyContinue |
        ForEach-Object {
            ($_.CounterSamples | Where-Object InstanceName -Like $pattern |
                Measure-Object CookedValue -Maximum).Maximum
        } | Where-Object { $null -ne $_ }
    if ($samples) {
        $stats = $samples | Measure-Object -Average -Maximum
        "{0} reference={1} 3D engine: {2:N2}% average, {3:N2}% peak ({4} samples)" -f $Mode, $Reference, $stats.Average, $stats.Maximum, $stats.Count
    } else {
        Write-Warning "Windows GPU engine counters unavailable"
    }
}
$process.WaitForExit()
$stderr.Result
$stdout.Result
if ($process.ExitCode -ne 0 -or $stdout.Result -notmatch '1 passed') { throw "Benchmark failed" }
