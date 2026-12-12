@echo off
title Cup-string-Cup - administrator
powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Process -FilePath '%~dp0cup-string-cup.exe' -WorkingDirectory '%~dp0' -Verb RunAs"
