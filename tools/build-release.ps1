# acre dist build from PowerShell -- a wrapper around tools/build-release.sh (items SHARE1 / DIST1),
# which does the work; this only finds Git's sh.exe and runs the script with it.
#
#   .\tools\build-release.ps1        # from the repo root (or call it by full path from anywhere)
#
# Output: <repo>\..\dist\acre.exe + VERSION.txt (see the .sh header for the details).
$ErrorActionPreference = 'Stop'

$sh = $null
foreach ($c in @(
        (Get-Command sh.exe -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Source),
        "$env:ProgramFiles\Git\bin\sh.exe",
        "${env:ProgramFiles(x86)}\Git\bin\sh.exe")) {
    if ($c -and (Test-Path $c)) { $sh = $c; break }
}
if (-not $sh) { throw 'build-release: Git for Windows sh.exe not found (install Git, or run tools/build-release.sh from Git Bash)' }

$script = Join-Path $PSScriptRoot 'build-release.sh'
& $sh $script @args
exit $LASTEXITCODE
