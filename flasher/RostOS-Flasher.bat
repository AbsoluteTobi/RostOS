@echo off
rem RostOS-Flasher: startet das PowerShell-Skript mit Administratorrechten
cd /d "%~dp0"
net session >nul 2>&1
if %errorlevel% neq 0 (
  powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
  exit /b
)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0RostOS-Flasher.ps1"
