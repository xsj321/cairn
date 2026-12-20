# Package the Windows x64 distribution from a completed release build.
#
# Inputs:
#   dist\Cairn.exe, dist\extensions\   - written by scripts\build-release.ps1
#   installer\cairn.iss                - Inno Setup script (ISCC.exe required)
#
# The script stages the bundled AI runtime under dist\runtime\python from the
# official embeddable CPython build plus the pinned deepseek-harness-sdk wheel,
# then writes the portable zip, the installer and SHA256SUMS.txt into
# dist\release. Everything is downloaded fresh; no artifact from a previous run
# is reused.
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1 -Version nightly

param(
    [string]$Version = 'nightly',
    [string]$PythonVersion = '3.12.10',
    [string]$SdkVersion = '0.2.2rc2',
    [string]$NumericVersion = '',
    [string]$Iscc = ''
)

$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
$root = (Get-Location).Path
$dist = Join-Path $root 'dist'
$outDir = Join-Path $dist 'release'

function Invoke-NativeChecked {
    # Windows PowerShell 5 turns a native program's stderr into a terminating
    # error when ErrorActionPreference is Stop. Keep stderr as output and judge
    # the step by its exit code instead.
    param([string]$What, [scriptblock]$Command)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $Command
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($code -ne 0) {
        throw "$What failed (exit $code)"
    }
}

foreach ($required in @(
    (Join-Path $dist 'Cairn.exe'),
    (Join-Path $dist 'extensions'),
    (Join-Path $root 'installer\cairn.iss'),
    (Join-Path $root 'LICENSE'),
    (Join-Path $root 'README.md')
)) {
    if (-not (Test-Path $required)) {
        throw "missing $required - run scripts\build-release.ps1 first"
    }
}

# The embeddable distribution names its path file after the major.minor version.
$pyMajorMinor = (($PythonVersion -split '\.')[0..1] -join '')
$pyShort = (($PythonVersion -split '\.')[0..1] -join '.')

# ---------------------------------------------------------------------------
# 1. Stage the bundled AI runtime under dist\runtime\python.
# ---------------------------------------------------------------------------
Write-Host 'staging the bundled AI runtime'
$runtime = Join-Path $dist 'runtime'
if (Test-Path $runtime) {
    Remove-Item -Recurse -Force $runtime
}
$pyDir = Join-Path $runtime 'python'
New-Item -ItemType Directory -Force -Path $pyDir | Out-Null

$work = Join-Path ([IO.Path]::GetTempPath()) "cairn-package-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Force -Path $work | Out-Null
try {
    $pythonZip = Join-Path $work "python-$PythonVersion-embed-amd64.zip"
    $pythonUrl = "https://www.python.org/ftp/python/$PythonVersion/python-$PythonVersion-embed-amd64.zip"
    Write-Host "downloading $pythonUrl"
    Invoke-WebRequest -Uri $pythonUrl -OutFile $pythonZip -UseBasicParsing
    Expand-Archive -Path $pythonZip -DestinationPath $pyDir -Force

    # The embeddable _pth file is the only place import paths are configured.
    # Without Lib\site-packages and site enabled, installed wheels are invisible.
    $pth = Join-Path $pyDir "python$pyMajorMinor._pth"
    if (-not (Test-Path $pth)) {
        throw "the embeddable archive did not contain python$pyMajorMinor._pth"
    }
    $pthContent = "python$pyMajorMinor.zip`r`n.`r`nLib\site-packages`r`nimport site`r`n"
    [IO.File]::WriteAllText($pth, $pthContent, (New-Object System.Text.UTF8Encoding($false)))

    $site = Join-Path $pyDir 'Lib\site-packages'
    New-Item -ItemType Directory -Force -Path $site | Out-Null
    $hostPython = (Get-Command python -ErrorAction Stop).Source
    # The wheel target is always Windows x64 CPython 3.12, whatever Python runs
    # pip on the build machine; --only-binary keeps the install deterministic.
    Invoke-NativeChecked -What "installing deepseek-harness-sdk==$SdkVersion" -Command {
        & $hostPython -m pip install --no-cache-dir --disable-pip-version-check `
            --target $site --upgrade `
            --platform win_amd64 --python-version $pyShort --only-binary=:all: `
            "deepseek-harness-sdk==$SdkVersion" 2>&1 | ForEach-Object { Write-Host $_ }
    }

    # Trim bytecode caches so the archive carries only what the runtime needs.
    # Windows PowerShell 5.1 refuses to bind DirectoryInfo to Remove-Item's
    # pipeline, so pass the explicit path for each cache directory.
    Get-ChildItem -Path $pyDir -Recurse -Directory -Filter '__pycache__' -ErrorAction SilentlyContinue |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Recurse -Force }

    $probe = @()
    Invoke-NativeChecked -What 'probing the staged runtime' -Command {
        $script:probe = @(& (Join-Path $pyDir 'python.exe') -c "import sys; print(sys.version.split()[0]); import deepseek_harness; print(getattr(deepseek_harness, '__version__', 'installed'))" 2>&1)
    }
    Write-Host ("runtime: Python {0}, SDK {1}" -f $probe[0], $probe[1])
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

# ---------------------------------------------------------------------------
# 2. Portable zip: one top-level folder holding the whole distribution.
# ---------------------------------------------------------------------------
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

$stageRoot = Join-Path $dist 'portable'
if (Test-Path $stageRoot) {
    Remove-Item -Recurse -Force $stageRoot
}
$bundle = Join-Path $stageRoot "Cairn-$Version"
New-Item -ItemType Directory -Force -Path $bundle | Out-Null
Copy-Item (Join-Path $dist 'Cairn.exe') (Join-Path $bundle 'Cairn.exe')
Copy-Item (Join-Path $dist 'runtime') (Join-Path $bundle 'runtime') -Recurse
Copy-Item (Join-Path $dist 'extensions') (Join-Path $bundle 'extensions') -Recurse
foreach ($doc in @('LICENSE', 'README.md', 'README.zh-CN.md')) {
    $source = Join-Path $root $doc
    if (Test-Path $source) {
        Copy-Item $source (Join-Path $bundle $doc)
    }
}

$portableName = "Cairn-$Version-windows-x64-portable.zip"
$portablePath = Join-Path $outDir $portableName
if (Test-Path $portablePath) {
    Remove-Item -Force $portablePath
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::CreateFromDirectory(
    $bundle, $portablePath, [System.IO.Compression.CompressionLevel]::Optimal, $true)
Write-Host ("portable: {0} ({1} MB)" -f $portablePath, [math]::Round((Get-Item $portablePath).Length / 1MB, 1))

# ---------------------------------------------------------------------------
# 3. Installer, built by Inno Setup from the same dist tree.
# ---------------------------------------------------------------------------
$isccPath = $Iscc
if (-not $isccPath) {
    $command = Get-Command iscc.exe -ErrorAction SilentlyContinue
    if ($command) {
        $isccPath = $command.Source
    }
}
if (-not $isccPath) {
    $candidates = @()
    if (${env:ProgramFiles(x86)}) {
        $candidates += (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe')
    }
    if ($env:ProgramFiles) {
        $candidates += (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe')
    }
    if ($env:LOCALAPPDATA) {
        $candidates += (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
    }
    $candidates += @(Get-ChildItem 'C:\Program Files (x86)' -Filter 'ISCC.exe' -Recurse -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match 'Inno Setup' } | Sort-Object FullName -Descending |
        Select-Object -First 1 -ExpandProperty FullName)
    $isccPath = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
}
if (-not $isccPath) {
    throw 'ISCC.exe (Inno Setup 6) was not found; install Inno Setup or pass -Iscc <path>'
}

if (-not $NumericVersion) {
    $cargoToml = Get-Content (Join-Path $root 'Cargo.toml') -Raw
    $match = [regex]::Match($cargoToml, '(?m)^version\s*=\s*"([^"]+)"')
    if (-not $match.Success) {
        throw 'could not read the workspace version from Cargo.toml'
    }
    # Windows version resources need three integers; drop the prerelease suffix.
    $NumericVersion = ($match.Groups[1].Value -split '-')[0]
}

Write-Host "building the installer with $isccPath (AppVersion=$Version, numeric=$NumericVersion)"
Invoke-NativeChecked -What 'Inno Setup' -Command {
    & $isccPath "/DAppVersion=$Version" "/DAppVersionNumeric=$NumericVersion" (Join-Path $root 'installer\cairn.iss') 2>&1 |
        ForEach-Object { Write-Host $_ }
}
$setupName = "Cairn-$Version-windows-x64-setup.exe"
$setupPath = Join-Path $outDir $setupName
if (-not (Test-Path $setupPath)) {
    throw "Inno Setup reported success but $setupPath was not written"
}
Write-Host ("installer: {0} ({1} MB)" -f $setupPath, [math]::Round((Get-Item $setupPath).Length / 1MB, 1))

# ---------------------------------------------------------------------------
# 4. Checksums, one line per asset, matching the format of published releases.
# ---------------------------------------------------------------------------
$lines = @()
foreach ($name in @($portableName, $setupName)) {
    $hash = (Get-FileHash (Join-Path $outDir $name) -Algorithm SHA256).Hash.ToLower()
    $lines += "$hash  $name"
}
$sumsPath = Join-Path $outDir 'SHA256SUMS.txt'
[IO.File]::WriteAllText($sumsPath, (($lines -join "`n") + "`n"), (New-Object System.Text.UTF8Encoding($false)))
Write-Host ("checksums: {0}" -f $sumsPath)
