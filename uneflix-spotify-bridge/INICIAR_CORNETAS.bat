@echo off
chcp 65001 >nul
setlocal EnableExtensions
title CornetaJBL - Bocinas Spotify Connect (PC)
cd /d "%~dp0"

set "MODE=%~1"
if "%MODE%"=="" set "MODE=auto"

echo ================================================================
echo   CornetaJBL - Puente Spotify Connect (Windows + WSL2)
echo ================================================================
echo.

where wsl.exe >nul 2>&1
if errorlevel 1 (
    echo [INFO] Windows no tiene instalado WSL2 todavia.
    goto :INSTALL_WSL
)

set "DISTRO="
for /f "usebackq delims=" %%D in (`powershell -NoProfile -Command "$out = & wsl.exe -l -q 2>$null; if ($LASTEXITCODE -ne 0) { exit 0 }; $list = ($out | Out-String) -replace [char]0,''; $names = $list -split '\r?\n' | ForEach-Object { $_.Trim() } | Where-Object { $_ -and $_ -notmatch '\s' -and $_ -notmatch '^docker-desktop' }; $u = $names | Where-Object { $_ -match '^Ubuntu' } | Select-Object -First 1; if ($u) { $u } elseif ($names.Count -gt 0) { $names[0] }"`) do set "DISTRO=%%D"

if "%DISTRO%"=="" (
    goto :INSTALL_WSL
)

echo [OK] Linux detectado en WSL2: %DISTRO%
echo.

for /f "usebackq delims=" %%P in (`wsl.exe -d "%DISTRO%" -- wslpath -a -u "%~dp0."`) do set "WSL_DIR=%%P"
if "%WSL_DIR%"=="" (
    echo [ERROR] No se pudo convertir la ruta de esta carpeta para WSL2.
    echo Si es la primera vez que instalas Ubuntu, abre "Ubuntu" desde el menu Inicio,
    echo crea tu usuario/contrasena de Linux y vuelve a abrir este archivo.
    echo.
    pause
    exit /b 1
)

wsl.exe -d "%DISTRO%" -- bash -lc "mkdir -p \"$HOME/cornetas\" && tr -d '\r' < '%WSL_DIR%/wsl_manager.sh' > \"$HOME/cornetas/wsl_manager.sh\" && chmod +x \"$HOME/cornetas/wsl_manager.sh\" && bash \"$HOME/cornetas/wsl_manager.sh\" '%WSL_DIR%/bridge.py' '%MODE%'"

echo.
pause
exit /b 0

:INSTALL_WSL
echo ================================================================
echo   PRIMERA VEZ: Instalando Ubuntu gratis en Windows (WSL2)
echo ================================================================
echo.
echo   1. Windows te pedira permiso de Administrador -> pulsa SI.
echo   2. Espera a que termine la descarga.
echo   3. Si Windows te pide reiniciar la PC, reiniciala.
echo   4. Cuando abra Ubuntu, te pedira crear un usuario y una
echo      contrasena de Linux (al escribirla no se ven letras, normal).
echo   5. Luego vuelve a abrir INICIAR_CORNETAS.bat y listo!
echo.
pause

powershell -NoProfile -Command "Start-Process wsl.exe -ArgumentList '--install','-d','Ubuntu' -Verb RunAs -Wait"
echo.
echo [LISTO] Si te pidio reiniciar Windows, reiniciala ahora y vuelve
echo a abrir INICIAR_CORNETAS.bat. Si ya se abrio Ubuntu y creaste tu
echo usuario, cierra esta ventana y abre INICIAR_CORNETAS.bat.
echo.
pause
exit /b 0
