@echo off
cd /d "%~dp0"
if not exist "quick-write-windows.exe" (
    echo No existe quick-write-windows.exe. Ejecuta primero install.ps1
    pause
    exit /b 1
)
start "" "%~dp0quick-write-windows.exe" %*
