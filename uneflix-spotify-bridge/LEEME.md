# Puente de Bocina Real Spotify Connect (`go-librespot` + CornetaJBL)

Con esta carpeta tu corneta de Minecraft **SÍ aparece en la app de Spotify de tu teléfono** como un dispositivo más (**"Corneta Uneflix"**), y puedes controlar **play, pausa, canción y volumen** directo desde Spotify.

## Opción rápida en Windows (sin VPS, sin tarjeta, solo abrir `.bat`)
1. En Minecraft (mirando tu JBL Fija o llevando tu Bluetooth), haz **`/corneta spotify token`** (auto-vincula tu corneta; haz clic para copiarlo).
2. Haz doble clic en **`INICIAR_CORNETAS.bat`**:
   - La primera vez instalará **WSL2 + Ubuntu** oficial de Microsoft (si te pide reiniciar Windows, reinicia y vuelve a abrirlo).
   - Detecta tu **token del portapapeles** y tu **nombre de corneta en Minecraft** automáticamente.
   - Abre **`spotify.com/pair`** en tu navegador y copia el código corto por ti (solo aceptas en Spotify, sin pulsar `Ctrl+C`).
   - Luego enciende tu corneta automáticamente.
3. **Los próximos días:** solo abre **`INICIAR_CORNETAS.bat`** (o **`ARRANCAR_TODO.bat`** para encender sin esperar 3 segundos). Para agregar/administrar más amigos, abre **`CONFIGURAR_AMIGOS.bat`** (o pulsa `M` al iniciar).

---

## ¿Qué VPS se necesita? ¿Hay gratis?
Requisitos mínimos (es súper ligero):
- **CPU:** 1 vCPU
- **RAM:** 256–512 MB
- **Disco:** 1 GB
- **Audio:** NO necesita tarjeta de sonido (usa `audio_backend: pipe` y `bridge.py` drena el pipe).
- **Cuenta:** **Spotify Premium** (obligatorio por Spotify Connect).

Opciones gratis reales:
1. **Oracle Cloud Always Free** (Ubuntu ARM/AMD, gratis permanente, sobra potencia).
2. **Google Cloud Free Tier** (`e2-micro` en regiones elegibles de EE. UU.).
3. **Tu propia PC** (sin VPS): corres `go-librespot` y `bridge.py` mientras juegas.

> **Antes de empezar:** confirma que `http://135.148.171.88:10445/status` abra en tu navegador (el puerto `10445` de MCServerHost debe aceptar **TCP**, no solo UDP).

---

## Paso a paso en un VPS Linux (Ubuntu/Debian)

1. Sube esta carpeta `uneflix-spotify-bridge` al VPS.
2. Descarga `go-librespot` desde las releases oficiales:
   `https://github.com/devgianlu/go-librespot/releases`
3. Copia tu config:
   ```bash
   mkdir -p ~/.config/go-librespot
   cp go-librespot-config.yml ~/.config/go-librespot/config.yml
   ```
   *(Cambia `device_name` si quieres, ej. `"Corneta de Carlos"`).*
4. Ejecuta `go-librespot` la primera vez para iniciar sesión con tu **Spotify Premium**:
   ```bash
   ./go-librespot
   ```
   *(Con `credentials.type: interactive` se autentica una sola vez y guarda las credenciales).*
5. En Minecraft, saca tu token personal y vincula tu corneta:
   ```text
   /corneta spotify vincular
   /corneta spotify token
   ```
6. Crea el archivo `.env` desde `.env.example` y pega tu token en `UNEFLIX_TOKEN`.
7. Levanta el puente (con Python o con Docker):
   - **Con Python:**
     ```bash
     pip install -r requirements.txt
     set -a && source .env && set +a
     python3 bridge.py
     ```
   - **Con Docker:**
     ```bash
     docker compose up -d --build
     ```
8. ¡Listo! Abre Spotify en tu teléfono, toca el ícono de **Dispositivos**, elige **"Corneta Uneflix"** y todo lo que pongas, pauses o subas/bajes de volumen sonará en 3D en tu corneta de Minecraft.
