@echo off
chcp 65001 >nul
title Compilando CornetaJBL...
cd /d "%~dp0"

echo ============================================================
echo   Compilando CornetaJBL v2.5.0 (Java 21 + Gradle)
echo ============================================================
echo.

where gradle >nul 2>&1
if errorlevel 1 (
    echo [ERROR] No se encontro el comando 'gradle' en tu PATH.
    echo Verifica que Gradle 8.12 este instalado y agregado a las variables de entorno.
    echo.
    pause
    exit /b 1
)

echo Ejecutando: gradle clean build --no-daemon
echo (La primera vez puede tardar 1-2 minutos descargando LavaPlayer y YouTube...)
echo.

call gradle clean build --no-daemon > "%~dp0build_log.txt" 2>&1
set EXITCODE=%ERRORLEVEL%

type "%~dp0build_log.txt"
echo.
echo ============================================================

if %EXITCODE% NEQ 0 (
    echo [ERROR] La compilacion fallo. Revisa el error arriba o abre build_log.txt
    echo ============================================================
    echo.
    pause
    exit /b %EXITCODE%
)

if exist "%~dp0build\libs\CornetaJBL-2.5.0.jar" (
    echo [LISTO] Plugin compilado correctamente:
    echo   %~dp0build\libs\CornetaJBL-2.5.0.jar
    echo ============================================================
    echo Abriendo carpeta build\libs...
    explorer "%~dp0build\libs"
) else (
    echo [AVISO] Gradle termino pero no aparecio CornetaJBL-2.5.0.jar en build\libs.
    echo Revisa build_log.txt para ver que paso.
)

echo.
pause
