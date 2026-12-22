# Install dependencies and create config.toml if needed
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

if (-not (Test-Path ".venv\Scripts\python.exe")) {
    if (Get-Command uv -ErrorAction SilentlyContinue) {
        uv venv --python 3.11
    } else {
        py -3.11 -m venv .venv
    }
}

if (Get-Command uv -ErrorAction SilentlyContinue) {
    uv pip install --python .venv\Scripts\python.exe -e ".[dev]"
} else {
    .\.venv\Scripts\python.exe -m pip install -e ".[dev]"
}

if (-not (Test-Path "config.toml")) {
    Copy-Item "config.example.toml" "config.toml"
    Write-Host "Creado config.toml desde config.example.toml"
}

Write-Host "Listo. Ejecutá start.bat cuando quieras usarlo y cerralo cuando termines."
