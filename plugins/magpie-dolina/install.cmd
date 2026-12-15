@echo off
setlocal
set "PS=%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe"
"%PS%" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File "%~dp0install.ps1"
set "result=%errorlevel%"
if not defined DOLINA_NO_PAUSE pause
exit /b %result%
