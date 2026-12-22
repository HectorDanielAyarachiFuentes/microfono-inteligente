# Build release binary for quick-write-windows and create config.toml if needed
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

$repoRoot = Split-Path -Parent $PSScriptRoot
$cargoExe = Get-Command cargo -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
if (-not $cargoExe) {
    $fallbackCargo = Join-Path $env:USERPROFILE ".cargo\bin\cargo.exe"
    if (Test-Path $fallbackCargo) {
        $env:Path = "$(Join-Path $env:USERPROFILE '.cargo\bin');$env:Path"
        $cargoExe = $fallbackCargo
    } else {
        throw "No se encontró 'cargo'. Instalá Rust (https://rustup.rs/) antes de ejecutar install.ps1."
    }
}

$winlibsBin = Join-Path $env:LOCALAPPDATA "Programs\winlibs-msvcrt\mingw64\bin"
if ((Test-Path $winlibsBin) -and ($env:Path -notlike "*$winlibsBin*")) {
    $env:Path = "$winlibsBin;$env:Path"
    if (-not $env:LIBCLANG_PATH) {
        $env:LIBCLANG_PATH = $winlibsBin
    }
}

Push-Location $repoRoot
try {
    & $cargoExe build --release -p quick-write-windows
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release falló con código $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

$builtExe = Join-Path $repoRoot "target\release\quick-write-windows.exe"
Copy-Item $builtExe (Join-Path $PSScriptRoot "quick-write-windows.exe") -Force

# If built with MinGW (GNU toolchain), copy the required MinGW runtime DLLs next to the exe.
$gccCmd = Get-Command gcc -ErrorAction SilentlyContinue
if ($gccCmd) {
    $gccDir = Split-Path -Parent $gccCmd.Source
    foreach ($dll in @("libstdc++-6.dll", "libgcc_s_seh-1.dll", "libwinpthread-1.dll")) {
        $srcDll = Join-Path $gccDir $dll
        if (Test-Path $srcDll) {
            Copy-Item $srcDll (Join-Path $PSScriptRoot $dll) -Force
        }
    }
}

if (-not (Test-Path "config.toml")) {
    Copy-Item "config.example.toml" "config.toml"
    Write-Host "Creado config.toml desde config.example.toml"
}

Write-Host "Listo. Abrí quick-write-windows.exe o start.bat cuando quieras usarlo."
