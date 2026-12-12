@echo off
title Cup-string-Cup - unblock
echo Removing the "downloaded from the Internet" mark (Mark of the Web)...
powershell -NoProfile -ExecutionPolicy Bypass -Command "Get-ChildItem -LiteralPath '%~dp0' -Recurse -File | Unblock-File"
if errorlevel 1 (
  echo.
  echo Could not unblock automatically.
  echo Right-click cup-string-cup.exe, choose Properties, tick Unblock, Apply.
) else (
  echo.
  echo Done. You can now start cup-string-cup.exe.
  echo If SmartScreen still appears: More info - Run anyway.
)
echo.
pause
