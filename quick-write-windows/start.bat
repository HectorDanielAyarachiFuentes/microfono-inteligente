@echo off
cd /d "%~dp0"
if not exist ".venv\Scripts\python.exe" (
    echo No existe .venv. Ejecuta primero install.ps1
    pause
    exit /b 1
)
".venv\Scripts\python.exe" -m qw_win %*
