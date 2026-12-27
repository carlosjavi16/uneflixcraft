# CornetaJBL v2.5 (Paper 1.21.4+ — Java 21 + Simple Voice Chat)

Música en vivo desde **YouTube, SoundCloud y Spotify** en audio **3D real** vía **Simple Voice Chat**, sin Resource Packs ni mods propios.

## Bocina real en Spotify (audio en vivo 3D + DJ X + modo navegador)
1. Craftea tu **Corneta JBL Fija** o tu **Cornetica Bluetooth** (`/corneta recetas`).
2. En Minecraft, mirando tu JBL Fija o llevando tu Bluetooth:
   ```text
   /corneta spotify token
   ```
   *(Auto-vincula tu corneta y te da tu token clicable para copiarlo).*
3. Abre **`CornetaSpotify.exe`** (descargable desde GitHub Actions):
   - Detecta tu token del portapapeles automáticamente y vuelve al frente.
   - Envía **audio real en vivo** (incluye voz del **DJ de Spotify**, podcasts y transiciones) directo a **Simple Voice Chat** en 3D.
   - Si no aparece la bocina en el teléfono o no tienes Spotify instalado, pulsa **`[P + Enter]`** para autorizar en el navegador (`spotify.com/pair`) con **DJ X nativo**, o **`[W + Enter]`** para Spotify Web.
   - Si no hay audio directo disponible, cae automáticamente al modo respaldo (YouTube/SoundCloud).

*(Opcional: guía legacy de VPS Linux / Docker en [`uneflix-spotify-bridge/LEEME.md`](uneflix-spotify-bridge/LEEME.md)).*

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
