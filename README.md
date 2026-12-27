# CornetaJBL v2.5 (Paper 1.21.4+ — Java 21 + Simple Voice Chat)

Música en vivo desde **YouTube, SoundCloud y Spotify** en audio **3D real** vía **Simple Voice Chat**, sin Resource Packs ni mods propios.

## Bocina real en la app de Spotify (Windows 1-clic, sin VPS)
1. En Minecraft, mirando tu **JBL Fija** o llevando tu **Cornetica Bluetooth**:
   ```text
   /corneta spotify token
   ```
   *(Auto-vincula tu corneta y te da tu token clicable para copiarlo).*
2. Abre [`uneflix-spotify-bridge/INICIAR_CORNETAS.bat`](uneflix-spotify-bridge/INICIAR_CORNETAS.bat):
   - Primera vez: instala WSL2/Ubuntu, detecta tu token del portapapeles, abre `spotify.com/pair` y guarda tu sesión solo (sin pulsar `Ctrl+C`).
   - Días siguientes: abre `INICIAR_CORNETAS.bat` (o `ARRANCAR_TODO.bat`) y enciende todas las cornetas configuradas (hasta 6 amigos).
   - Para agregar o gestionar amigos: abre `CONFIGURAR_AMIGOS.bat` o pulsa `M` al iniciar.

Más detalles (incluyendo opción VPS Linux) en [`uneflix-spotify-bridge/LEEME.md`](uneflix-spotify-bridge/LEEME.md).

## Comandos (`/corneta`)
- `/corneta quemar <enlace o nombre>` — Quema YouTube, SoundCloud o Spotify en tu Disco Virgen.
- `/corneta recetas` — Muestra los 3 crafteos en GUI.
- `/corneta menu` — Abre el panel de tu Cornetica Bluetooth.
- `/corneta volumen <0-100>` — Ajusta el volumen (`0` = silencio).
- `/corneta parar` — Apaga tu corneta portátil o la JBL Fija que estés mirando.
- `/corneta spotify` — Panel clicable (`token`, `vincular`, `nombre`, `conectar`, etc.).
- `/corneta admin <dar|reload|oauth>` — Comandos de administrador (`cornetajbl.admin`).

Permisos de LuckPerms en [`LUCKPERMS.md`](LUCKPERMS.md).

## Compilar
Ejecuta `COMPILAR.bat` o:
```bash
gradle clean build
```
Salida: `build/libs/CornetaJBL-2.5.0.jar`
