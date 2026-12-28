# Exercise the debug overlay on an isolated Windows CI runner. The test driver
# supplies synthetic pixels, uses a null clipboard and sends no input events.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Run on a Windows GitHub Actions runner.' }
$exe = (Get-Item -LiteralPath 'target/debug/hypersnip.exe').FullName
$root = Join-Path $env:RUNNER_TEMP ('hs-overlay-' + [Guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($root)
$exports = Join-Path $root 'exports'
[void][IO.Directory]::CreateDirectory($exports)
$env:HYPERSNIP_CONFIG_DIR = $root
$env:HYPERSNIP_MULTI_INSTANCE = '1'
$env:HYPERSNIP_TEST_NOCLIP = '1'
$env:HYPERSNIP_TEST_STEP_MS = '450'
$env:RUST_LOG = 'hypersnip=info'
[IO.File]::WriteAllLines((Join-Path $root 'settings.toml'), @(
    'after_snip = "nothing"', 'sound = false', 'history_enabled = true',
    'history_limit = 3', 'format = "png"', 'autosave = true', "save_dir = '$exports'"
))

function Invoke-HistoryOverlay([string] $Name, [int] $Shade, [string] $Steps, [int] $Width, [int] $Height) {
    Write-Host "Testing $Name"
    $env:HYPERSNIP_TEST_CANVAS = "$Shade"
    $env:HYPERSNIP_TEST = $Steps
    $env:HYPERSNIP_TEST_OUT = Join-Path $root "$Name.png"
    $log = Join-Path $root "$Name.log"
    $app = Start-Process -FilePath $exe -ArgumentList '--snip' -WindowStyle Hidden -RedirectStandardError $log -PassThru
    if (-not $app.WaitForExit(45000)) {
        $app.Kill()
        Get-Content -LiteralPath $log -Tail 25
        throw "Overlay timed out during $Name"
    }
    Get-Content -LiteralPath $log -Tail 15
    if ($app.ExitCode -ne 0) { throw "Overlay exited with $($app.ExitCode)" }
    $picture = [Drawing.Bitmap]::new($env:HYPERSNIP_TEST_OUT)
    try {
        if ($picture.Width -ne $Width -or $picture.Height -ne $Height) {
            throw "Unexpected selection $($picture.Width) x $($picture.Height)"
        }
        $corner = $picture.GetPixel(1,1)
        if ($Name -eq 'first' -and $picture.GetPixel(100,100).ToArgb() -eq $corner.ToArgb()) {
            throw 'Arrow missing from initial capture'
        }
        if ($Name -eq 'edited' -and ($corner.R -ne 230 -or $picture.GetPixel(125,125).ToArgb() -ne $corner.ToArgb())) {
            throw 'The original pixels outside the selection or underneath the arrow were lost'
        }
    } finally { $picture.Dispose() }
}

Add-Type -AssemblyName System.Drawing
Invoke-HistoryOverlay 'first' 230 'select=100,100,400,320;tool=arrow;drag=130,140,270,260;enter' 300 220
Invoke-HistoryOverlay 'second' 90 'select=120,120,360,300;enter' 240 180
Invoke-HistoryOverlay 'revisited' 15 'previous;wait;previous;wait;next;wait;enter' 240 180
if ((Get-FileHash "$root\second.png").Hash -ne (Get-FileHash "$root\revisited.png").Hash) {
    throw 'Back and forward did not restore the second picture'
}
Invoke-HistoryOverlay 'edited' 5 'previous;wait;previous;wait;previous;wait;tool=select;click=200,200;delete;drag=100,100,75,75;undo;redo;enter' 325 245
if (@(Get-ChildItem "$root\history-v1" -Filter '*.hsnap').Count -ne 3) { throw 'Retention limit failed' }
if (@(Get-ChildItem $exports -Filter '*.png').Count -ne 4) { throw 'Auto-save files were missing' }
Write-Host 'Four overlay sessions passed with editable history, crop, undo, redo, auto-save and retention.'
