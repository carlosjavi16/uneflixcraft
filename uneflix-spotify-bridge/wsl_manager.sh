#!/usr/bin/env bash
set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
WIN_BRIDGE_PY="${1:-$SCRIPT_DIR/bridge.py}"
MODE="${2:-auto}"

BASE_DIR="$HOME/cornetas"
VENV_DIR="$BASE_DIR/venv"
BIN_PATH="$BASE_DIR/go-librespot"
SERVER_URL_FILE="$BASE_DIR/server_url.txt"
DEFAULT_SERVER_URL="http://135.148.171.88:10445"

mkdir -p "$BASE_DIR"

get_server_url() {
    if [ -s "$SERVER_URL_FILE" ]; then
        tr -d '\r\n' < "$SERVER_URL_FILE"
    else
        printf '%s' "$DEFAULT_SERVER_URL"
    fi
}

sync_bridge_py() {
    if [ -f "$WIN_BRIDGE_PY" ]; then
        cp -f "$WIN_BRIDGE_PY" "$BASE_DIR/bridge.py"
    elif [ ! -f "$BASE_DIR/bridge.py" ]; then
        echo "[ERROR] No se encontro bridge.py en: $WIN_BRIDGE_PY"
        echo "Asegurate de mantener INICIAR_CORNETAS.bat junto a bridge.py."
        exit 1
    fi
}

win_get_clipboard() {
    if command -v powershell.exe >/dev/null 2>&1; then
        powershell.exe -NoProfile -Command "Get-Clipboard" 2>/dev/null | tr -d '\r\n' | sed 's/^[[:space:]]*//; s/[[:space:]]*$//'
    fi
}

win_set_clipboard() {
    local txt="$1"
    if command -v clip.exe >/dev/null 2>&1 && [ -n "$txt" ]; then
        printf '%s' "$txt" | clip.exe 2>/dev/null || true
        return 0
    fi
    return 1
}

win_open_url() {
    local url="$1"
    [ -z "$url" ] && return 1
    # Solo abrir URLs http/https seguras
    case "$url" in
        https://*|http://*) ;;
        *) return 1 ;;
    esac
    if command -v powershell.exe >/dev/null 2>&1; then
        local safe_url
        safe_url="$(printf '%s' "$url" | sed "s/'/''/g")"
        powershell.exe -NoProfile -Command "Start-Process '$safe_url'" >/dev/null 2>&1 && return 0
    fi
    if command -v rundll32.exe >/dev/null 2>&1; then
        rundll32.exe url.dll,FileProtocolHandler "$url" >/dev/null 2>&1 && return 0
    fi
    return 1
}

ensure_deps() {
    local missing_pkgs=()
    command -v python3 >/dev/null 2>&1 || missing_pkgs+=(python3)
    python3 -m venv --help >/dev/null 2>&1 || missing_pkgs+=(python3-venv)
    command -v curl >/dev/null 2>&1 || missing_pkgs+=(curl)
    command -v tar >/dev/null 2>&1 || missing_pkgs+=(tar)

    if [ "${#missing_pkgs[@]}" -gt 0 ]; then
        echo
        echo "[SETUP] Instalando lo necesario en Ubuntu (solo la primera vez): ${missing_pkgs[*]}"
        echo "(Si te pide tu contrasena de Linux, escribela aunque no se vean letras y pulsa Enter)"
        sudo apt-get update && sudo apt-get install -y "${missing_pkgs[@]}"
        if [ $? -ne 0 ]; then
            echo "[ERROR] No se pudieron instalar los paquetes de Ubuntu."
            read -r -p "Pulsa Enter para salir..." _
            exit 1
        fi
    fi

    if [ ! -x "$VENV_DIR/bin/python" ]; then
        echo "[SETUP] Preparando entorno de Python..."
        python3 -m venv "$VENV_DIR" || {
            echo "[ERROR] No se pudo crear el entorno virtual de Python."
            read -r -p "Pulsa Enter para salir..." _
            exit 1
        }
    fi

    if ! "$VENV_DIR/bin/python" -c "import websockets, requests" >/dev/null 2>&1; then
        echo "[SETUP] Instalando websockets y requests..."
        "$VENV_DIR/bin/pip" install --quiet --upgrade pip websockets requests || {
            echo "[ERROR] No se pudieron instalar websockets/requests."
            read -r -p "Pulsa Enter para salir..." _
            exit 1
        }
    fi

    if [ ! -x "$BIN_PATH" ]; then
        local arch asset tmp_dir found_bin
        arch="$(uname -m)"
        case "$arch" in
            x86_64|amd64) asset="go-librespot_linux_x86_64.tar.gz" ;;
            aarch64|arm64) asset="go-librespot_linux_arm64.tar.gz" ;;
            *)
                echo "[ERROR] Arquitectura no soportada automaticamente: $arch"
                read -r -p "Pulsa Enter para salir..." _
                exit 1
                ;;
        esac

        echo "[SETUP] Descargando go-librespot oficial ($asset)..."
        tmp_dir="$(mktemp -d)"
        if curl -fL "https://github.com/devgianlu/go-librespot/releases/latest/download/${asset}" -o "$tmp_dir/librespot.tar.gz"; then
            tar -xzf "$tmp_dir/librespot.tar.gz" -C "$tmp_dir"
            found_bin="$(find "$tmp_dir" -type f -name go-librespot | head -n 1)"
            if [ -n "$found_bin" ]; then
                mv -f "$found_bin" "$BIN_PATH"
                chmod +x "$BIN_PATH"
                echo "[OK] go-librespot listo."
            else
                echo "[ERROR] No se encontro el ejecutable go-librespot."
                rm -rf "$tmp_dir"
                read -r -p "Pulsa Enter para salir..." _
                exit 1
            fi
        else
            echo "[ERROR] Fallo la descarga de go-librespot. Revisa tu internet."
            rm -rf "$tmp_dir"
            read -r -p "Pulsa Enter para salir..." _
            exit 1
        fi
        rm -rf "$tmp_dir"
    fi
}

friend_dir() {
    printf '%s/amigo%s' "$BASE_DIR" "$1"
}

friend_fifo() {
    printf '/tmp/corneta%s.fifo' "$1"
}

friend_port() {
    printf '%d' $((3677 + $1))
}

friend_name() {
    local dir
    dir="$(friend_dir "$1")"
    if [ -f "$dir/config.yml" ]; then
        sed -n 's/^device_name: "\(.*\)"$/\1/p' "$dir/config.yml" | head -n 1
    fi
}

friend_token() {
    local dir
    dir="$(friend_dir "$1")"
    if [ -f "$dir/.env" ]; then
        sed -n 's/^UNEFLIX_TOKEN=//p' "$dir/.env" | head -n 1
    fi
}

is_configured() {
    local dir
    dir="$(friend_dir "$1")"
    [ -f "$dir/config.yml" ] && [ -f "$dir/.env" ]
}

is_linked() {
    local dir
    dir="$(friend_dir "$1")"
    [ -s "$dir/state.json" ] || [ -s "$dir/credentials.json" ]
}

count_linked() {
    local id count=0
    for id in 1 2 3 4 5 6; do
        if is_configured "$id" && is_linked "$id"; then
            count=$((count + 1))
        fi
    done
    printf '%d' "$count"
}

next_free_slot() {
    local id
    for id in 1 2 3 4 5 6; do
        if ! is_configured "$id"; then
            printf '%d' "$id"
            return 0
        fi
    done
    return 1
}

find_slot_by_token() {
    local target="$1"
    local id
    for id in 1 2 3 4 5 6; do
        if is_configured "$id" && [ "$(friend_token "$id")" = "$target" ]; then
            printf '%d' "$id"
            return 0
        fi
    done
    return 1
}

is_pid_alive() {
    local pid_file="$1"
    if [ -f "$pid_file" ]; then
        local pid
        pid="$(cat "$pid_file" 2>/dev/null || true)"
        if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
            return 0
        fi
    fi
    return 1
}

stop_friend() {
    local id="$1"
    local dir
    dir="$(friend_dir "$id")"
    for name in librespot bridge; do
        local pf="$dir/${name}.pid"
        if [ -f "$pf" ]; then
            local pid
            pid="$(cat "$pf" 2>/dev/null || true)"
            if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
                kill "$pid" 2>/dev/null || true
            fi
            rm -f "$pf"
        fi
    done
}

stop_all() {
    local id
    for id in 1 2 3 4 5 6; do
        stop_friend "$id"
    done
    sleep 0.3
    pkill -f "$BIN_PATH --config_dir $BASE_DIR/amigo" 2>/dev/null || true
    pkill -f "$VENV_DIR/bin/python -u $BASE_DIR/bridge.py" 2>/dev/null || true
}

sanitize_yaml() {
    printf '%s' "$1" | tr -d '\r\n' | sed 's/\\/\\\\/g; s/"/\\"/g'
}

looks_like_token() {
    printf '%s' "$1" | grep -Eq '^[A-Za-z0-9_-]{24,64}$'
}

# Consulta GET /status con el token del jugador para obtener su nombre y si tiene corneta vinculada.
# Imprime: OK|<device>|<linked>|<target>   o   INVALID   o   OFFLINE
probe_token_status() {
    local token="$1"
    local url
    url="$(get_server_url)/status"
    "$VENV_DIR/bin/python" - "$url" "$token" <<'PYEOF'
import sys, json, requests

url, token = sys.argv[1], sys.argv[2]
try:
    r = requests.get(url, headers={"Authorization": f"Bearer {token}"}, timeout=5)
    if r.status_code != 200:
        print("OFFLINE")
        sys.exit(0)
    data = r.json()
    if data.get("scope") == "player":
        dev = str(data.get("device", "")).replace("|", " ").strip()
        linked = "1" if data.get("linked") else "0"
        target = str(data.get("target", "")).replace("|", " ").strip()
        print(f"OK|{dev}|{linked}|{target}")
    elif data.get("scope") == "global":
        dev = str(data.get("device", "Corneta Uneflix")).replace("|", " ").strip()
        linked = "1" if data.get("linked") else "0"
        print(f"OK|{dev}|{linked}|global")
    else:
        print("INVALID")
except Exception:
    print("OFFLINE")
PYEOF
}

write_friend_files() {
    local id="$1"
    local name="$2"
    local token="$3"
    local safe_name dir fifo port server_url

    safe_name="$(sanitize_yaml "$name")"
    dir="$(friend_dir "$id")"
    fifo="$(friend_fifo "$id")"
    port="$(friend_port "$id")"
    server_url="$(get_server_url)"

    mkdir -p "$dir"
    [ -e "$fifo" ] && [ ! -p "$fifo" ] && rm -f "$fifo"
    [ -p "$fifo" ] || mkfifo "$fifo"

    cat > "$dir/config.yml" <<EOF
log_level: info
device_name: "${safe_name}"
device_type: "speaker"
bitrate: 96
zeroconf_enabled: false

audio_backend: pipe
audio_output_pipe: ${fifo}

volume_ctrl: cubic
initial_volume: 50

credentials:
  type: device_auth

server:
  enabled: true
  address: 127.0.0.1
  port: ${port}
  allow_origin: ""
EOF

    cat > "$dir/.env" <<EOF
UNEFLIX_SERVER_URL=${server_url}
UNEFLIX_TOKEN=${token}
LIBRESPOT_WS_URL=ws://127.0.0.1:${port}/events
AUDIO_PIPE_PATH=${fifo}
EOF
}

extract_pair_info() {
    local port="$1"
    local log_file="$2"
    "$VENV_DIR/bin/python" - "$port" "$log_file" <<'PYEOF'
import sys, re, json, requests

port, log_file = sys.argv[1], sys.argv[2]

def clean(s):
    return str(s or "").replace("|", " ").replace("\r", "").replace("\n", " ").strip()

# 1. Intentar API oficial de go-librespot: GET /auth/code
try:
    r = requests.get(f"http://127.0.0.1:{port}/auth/code", timeout=1.5)
    if r.status_code == 200:
        d = r.json()
        if isinstance(d, dict):
            code = clean(d.get("user_code") or d.get("code"))
            uri = clean(d.get("verification_uri") or d.get("url") or "https://www.spotify.com/pair")
            uri_full = clean(d.get("verification_uri_complete") or "")
            if code or uri_full:
                if not uri_full and code and "code=" not in uri:
                    uri_full = f"{uri}?code={code}"
                print(f"{code}|{uri}|{uri_full or uri}")
                sys.exit(0)
except Exception:
    pass

# 2. Respaldo: leer el log de go-librespot
try:
    txt = open(log_file, "r", encoding="utf-8", errors="ignore").read()
except Exception:
    sys.exit(0)

m_full = re.search(r'https?://[^\s"\']*spotify\.com/pair\?[^\s"\']+', txt, re.I)
m_uri = re.search(r'https?://[^\s"\']*spotify\.com/pair[^\s"\']*', txt, re.I)
m_code = re.search(r'(?:user_code|code|codigo)["\':=\s]+([A-Z0-9]{4,12})\b', txt)

uri_full = clean(m_full.group(0)) if m_full else ""
uri = clean(m_uri.group(0)) if m_uri else "https://www.spotify.com/pair"
code = clean(m_code.group(1)) if m_code else ""
if not code and uri_full:
    mc = re.search(r'[?&]code=([A-Z0-9-]+)', uri_full, re.I)
    if mc:
        code = clean(mc.group(1))

if code or uri_full:
    print(f"{code}|{uri}|{uri_full or uri}")
PYEOF
}

link_friend() {
    local id="${1:-}"
    if [ -z "$id" ]; then
        echo
        read -r -p "Numero del amigo a vincular con Spotify (1-6): " id
    fi
    case "$id" in
        1|2|3|4|5|6) ;;
        *)
            echo "[AVISO] Numero invalido."
            return 1
            ;;
    esac

    if ! is_configured "$id"; then
        echo "[AVISO] Primero configura el Amigo $id."
        return 1
    fi

    local dir fifo port pair_log pair_pid
    dir="$(friend_dir "$id")"
    fifo="$(friend_fifo "$id")"
    port="$(friend_port "$id")"
    pair_log="$dir/pair.log"

    stop_friend "$id"
    rm -f "$dir/state.json" "$dir/credentials.json" "$pair_log"
    [ -e "$fifo" ] && [ ! -p "$fifo" ] && rm -f "$fifo"
    [ -p "$fifo" ] || mkfifo "$fifo"

    echo
    echo "================================================================"
    echo "  Conectando Spotify Premium -> $(friend_name "$id")"
    echo "================================================================"
    echo "  Pidiendo codigo a Spotify..."

    "$BIN_PATH" --config_dir "$dir" > "$pair_log" 2>&1 &
    pair_pid=$!

    local got_info="" shown=0 waited=0 linked_ok=0
    local cancel=0
    trap 'cancel=1' INT

    while [ "$cancel" -eq 0 ]; do
        if is_linked "$id"; then
            linked_ok=1
            break
        fi

        if ! kill -0 "$pair_pid" 2>/dev/null; then
            echo
            echo "[ERROR] go-librespot se cerro antes de terminar. Ultimas lineas:"
            tail -n 10 "$pair_log" 2>/dev/null || true
            break
        fi

        if [ "$shown" -eq 0 ]; then
            got_info="$(extract_pair_info "$port" "$pair_log")"
            if [ -n "$got_info" ]; then
                local code uri uri_full
                IFS='|' read -r code uri uri_full <<< "$got_info"
                shown=1

                echo
                echo "  +------------------------------------------------------------+"
                if [ -n "$code" ]; then
                    echo "  |  CODIGO:  $code"
                    if win_set_clipboard "$code"; then
                        echo "  |  (Ya lo copie a tu portapapeles automaticamente!)"
                    fi
                fi
                echo "  |  LINK:    ${uri_full:-$uri}"
                echo "  +------------------------------------------------------------+"
                echo

                if win_open_url "${uri_full:-$uri}"; then
                    echo "  [OK] Abri Spotify en tu navegador!"
                    echo "       Solo inicia sesion (si te lo pide), confirma y acepta."
                else
                    echo "  Abre ese enlace en tu telefono/PC y escribe el codigo."
                fi
                echo "  (Si es para un amigo, pasale el CODIGO y que entre a spotify.com/pair)"
                echo
                echo "  Esperando confirmacion en Spotify... (Ctrl+C para cancelar)"
            fi
        fi

        sleep 1
        waited=$((waited + 1))
        if [ "$shown" -eq 0 ] && [ "$waited" -ge 15 ]; then
            echo
            echo "[AVISO] Todavia no detecto el codigo automatico. Log actual:"
            tail -n 8 "$pair_log" 2>/dev/null || true
            shown=2
            echo "  Esperando confirmacion en Spotify... (Ctrl+C para cancelar)"
        fi
    done

    trap - INT
    if kill -0 "$pair_pid" 2>/dev/null; then
        kill "$pair_pid" 2>/dev/null || true
        sleep 0.4
        kill -9 "$pair_pid" 2>/dev/null || true
    fi

    echo
    if [ "$linked_ok" -eq 1 ]; then
        echo "  [LISTO] Spotify conectado automaticamente para \"$(friend_name "$id")\"!"
        return 0
    else
        echo "  [AVISO] No se completo la vinculacion para Amigo $id."
        return 1
    fi
}

# Asistente ultra-rapido: detecta token en el portapapeles, consulta nombre en MCServerHost,
# elige espacio libre, abre Spotify en el navegador y espera confirmacion sin Ctrl+C.
quick_add_wizard() {
    echo
    echo "================================================================"
    echo "  Asistente Rapido - Agregar corneta de Spotify"
    echo "================================================================"

    local slot="${1:-}"
    local clip token probe status dev linked target name existing

    clip="$(win_get_clipboard)"
    token=""

    if looks_like_token "$clip"; then
        echo
        echo "  [AUTO] Detecte un token en tu portapapeles!"
        probe="$(probe_token_status "$clip")"
        IFS='|' read -r status dev linked target <<< "$probe"
        if [ "$status" = "OK" ]; then
            echo "  [OK] Corneta encontrada en Minecraft: \"$dev\""
            if [ "$linked" = "0" ]; then
                echo "  [AVISO] Tu token es valido, pero aun no vinculaste una corneta en el juego."
                echo "          En Minecraft mira tu JBL Fija (o lleva tu Bluetooth) y usa:"
                echo "          /corneta spotify vincular"
            fi
            local use_clip
            read -r -p "  Usar este token? (Enter = SI, n = escribir otro): " use_clip
            case "$use_clip" in
                n|N|no|NO) ;;
                *) token="$clip" ;;
            esac
        elif [ "$status" = "INVALID" ]; then
            echo "  (El texto del portapapeles no es un token valido de CornetaJBL.)"
        else
            local use_clip
            read -r -p "  Usar el token detectado del portapapeles? (Enter = SI, n = otro): " use_clip
            case "$use_clip" in
                n|N|no|NO) ;;
                *) token="$clip" ;;
            esac
        fi
    fi

    if [ -z "$token" ]; then
        echo
        echo "  En Minecraft ejecuta:"
        echo "    /corneta spotify token   (auto-vincula y haz CLIC para copiar)"
        echo
        local enter_or_tok
        read -r -p "  Pega el TOKEN aqui (o copialo en el juego y pulsa Enter): " enter_or_tok
        enter_or_tok="$(printf '%s' "$enter_or_tok" | tr -d '[:space:]')"
        if [ -z "$enter_or_tok" ]; then
            clip="$(win_get_clipboard)"
            if looks_like_token "$clip"; then
                token="$clip"
                echo "  [AUTO] Token leido de tu portapapeles!"
            else
                echo "  [AVISO] No encontre ningun token. Intenta de nuevo."
                return 1
            fi
        else
            token="$enter_or_tok"
        fi

        probe="$(probe_token_status "$token")"
        IFS='|' read -r status dev linked target <<< "$probe"
        if [ "$status" = "INVALID" ]; then
            echo "  [ERROR] Ese token no es valido en $(get_server_url)."
            echo "          Verifica con /corneta spotify token en Minecraft."
            return 1
        elif [ "$status" = "OK" ] && [ "$linked" = "0" ]; then
            echo "  [AVISO] Token valido, pero falta ejecutar /corneta spotify vincular en Minecraft."
        fi
    fi

    # Si ese token ya estaba guardado, reusar su espacio; si no, elegir el primer espacio libre
    if [ -z "$slot" ]; then
        existing="$(find_slot_by_token "$token" || true)"
        if [ -n "$existing" ]; then
            slot="$existing"
            echo "  [INFO] Actualizando espacio existente: Amigo $slot"
        else
            slot="$(next_free_slot || true)"
            if [ -z "$slot" ]; then
                echo "  [AVISO] Los 6 espacios ya estan ocupados. Borra uno primero (opcion 4)."
                return 1
            fi
        fi
    fi

    local default_name="${dev:-}"
    [ -z "$default_name" ] && default_name="$(friend_name "$slot")"
    [ -z "$default_name" ] && default_name="Corneta Amigo $slot"

    echo
    read -r -p "  Nombre en Spotify [Enter = \"$default_name\"]: " name
    name="$(printf '%s' "$name" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')"
    [ -z "$name" ] && name="$default_name"

    write_friend_files "$slot" "$name" "$token"
    echo "  [OK] Guardado en espacio $slot -> \"$name\""

    link_friend "$slot"
}

show_status() {
    echo
    echo "----------------------------------------------------------------"
    echo "  Servidor Minecraft: $(get_server_url)"
    echo "----------------------------------------------------------------"
    local id any=0
    for id in 1 2 3 4 5 6; do
        local dir name link_txt run_txt
        dir="$(friend_dir "$id")"
        if is_configured "$id"; then
            any=1
            name="$(friend_name "$id")"
            if is_linked "$id"; then
                link_txt="Spotify OK"
            else
                link_txt="FALTA vincular Spotify"
            fi
            if is_pid_alive "$dir/librespot.pid" && is_pid_alive "$dir/bridge.pid"; then
                run_txt="ENCENDIDA"
            else
                run_txt="apagada"
            fi
            printf "  [%d] %-24s | %-22s | %s\n" "$id" "$name" "$link_txt" "$run_txt"
        else
            printf "  [%d] (libre)\n" "$id"
        fi
    done
    echo "----------------------------------------------------------------"
    if [ "$any" -eq 0 ]; then
        echo "  Aun no hay cornetas configuradas. Usa la opcion 2."
    fi
}

remove_friend() {
    echo
    local id
    read -r -p "Numero del amigo a borrar (1-6): " id
    case "$id" in
        1|2|3|4|5|6) ;;
        *)
            echo "[AVISO] Numero invalido."
            return
            ;;
    esac
    stop_friend "$id"
    rm -rf "$(friend_dir "$id")" "$(friend_fifo "$id")"
    echo "[OK] Espacio $id liberado."
}

change_server_url() {
    echo
    echo "URL actual de MCServerHost: $(get_server_url)"
    local new_url id dir
    read -r -p "Nueva URL (Enter para cancelar): " new_url
    new_url="$(printf '%s' "$new_url" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//; s#/$##')"
    [ -z "$new_url" ] && return

    printf '%s' "$new_url" > "$SERVER_URL_FILE"
    for id in 1 2 3 4 5 6; do
        dir="$(friend_dir "$id")"
        if [ -f "$dir/.env" ]; then
            sed -i "s|^UNEFLIX_SERVER_URL=.*|UNEFLIX_SERVER_URL=${new_url}|" "$dir/.env"
        fi
    done
    echo "[OK] URL actualizada a: $new_url"
}

check_server() {
    local url
    url="$(get_server_url)/status"
    if curl -fsS --max-time 5 "$url" >/dev/null 2>&1; then
        echo "[OK] MCServerHost conectado ($url)."
    else
        echo "[AVISO] No pude conectar con $url ahora mismo."
        echo "        Revisa que tu servidor de Minecraft este encendido."
    fi
}

start_all_and_watch() {
    stop_all
    echo
    check_server

    local id started=0
    local started_ids=()
    for id in 1 2 3 4 5 6; do
        if ! is_configured "$id"; then
            continue
        fi
        if ! is_linked "$id"; then
            echo "[SALTO] Espacio $id ($(friend_name "$id")) aun no tiene Spotify vinculado."
            continue
        fi

        local dir fifo
        dir="$(friend_dir "$id")"
        fifo="$(friend_fifo "$id")"
        [ -e "$fifo" ] && [ ! -p "$fifo" ] && rm -f "$fifo"
        [ -p "$fifo" ] || mkfifo "$fifo"

        (
            set -a
            # shellcheck disable=SC1090
            source "$dir/.env"
            set +a
            exec "$VENV_DIR/bin/python" -u "$BASE_DIR/bridge.py"
        ) > "$dir/bridge.log" 2>&1 &
        echo $! > "$dir/bridge.pid"

        sleep 0.5

        "$BIN_PATH" --config_dir "$dir" > "$dir/librespot.log" 2>&1 &
        echo $! > "$dir/librespot.pid"

        started=$((started + 1))
        started_ids+=("$id")
        echo "[OK] Corneta encendida: \"$(friend_name "$id")\""
    done

    if [ "$started" -eq 0 ]; then
        echo
        echo "[AVISO] No habia ninguna corneta lista para encender."
        return 1
    fi

    echo
    echo "================================================================"
    echo "  LISTO! $started corneta(s) activa(s) en Spotify."
    echo "  Abre Spotify -> Dispositivos -> elige tu corneta."
    echo "  NO cierres esta ventana mientras juegan."
    echo "  Pulsa Ctrl+C para apagar todas las cornetas."
    echo "================================================================"
    echo

    local keep_running=1
    trap 'keep_running=0' INT TERM

    while [ "$keep_running" -eq 1 ]; do
        sleep 4
        [ "$keep_running" -eq 0 ] && break
        [ "${#started_ids[@]}" -eq 0 ] && continue
        local next_ids=()
        for id in "${started_ids[@]}"; do
            [ -z "$id" ] && continue
            local dir failed=0
            dir="$(friend_dir "$id")"
            if ! is_pid_alive "$dir/librespot.pid"; then
                echo "[ALERTA] go-librespot de Amigo $id se detuvo. Ultimas lineas:"
                tail -n 6 "$dir/librespot.log" 2>/dev/null || true
                echo
                failed=1
            fi
            if ! is_pid_alive "$dir/bridge.pid"; then
                echo "[ALERTA] bridge.py de Amigo $id se detuvo. Ultimas lineas:"
                tail -n 6 "$dir/bridge.log" 2>/dev/null || true
                echo
                failed=1
            fi
            [ "$failed" -eq 0 ] && next_ids+=("$id")
        done
        if [ "${#next_ids[@]}" -gt 0 ]; then
            started_ids=("${next_ids[@]}")
        else
            started_ids=()
        fi
    done

    trap - INT TERM
    echo
    echo "Apagando cornetas..."
    stop_all
    echo "[OK] Todas las cornetas detenidas."
}

sync_bridge_py
ensure_deps

if [ "$MODE" = "start" ]; then
    if start_all_and_watch; then
        exit 0
    fi
    echo "Abriendo asistente..."
    MODE="auto"
fi

if [ "$MODE" = "auto" ]; then
    linked_count="$(count_linked)"
    if [ "$linked_count" -eq 0 ]; then
        echo
        echo "  Bienvenido! Vamos a configurar tu primera corneta en 1 minuto."
        if quick_add_wizard; then
            while true; do
                local_next="$(next_free_slot || true)"
                [ -z "$local_next" ] && break
                read -r -p "  Quieres agregar otro amigo ahora? (s/N): " add_more
                case "$add_more" in
                    s|S|si|SI|Si|y|Y) quick_add_wizard || true ;;
                    *) break ;;
                esac
            done
            start_all_and_watch && exit 0
        fi
    else
        echo
        echo "  Se encontraron $linked_count corneta(s) lista(s)!"
        key=""
        read -r -t 3 -n 1 -p "  Encendiendo en 3s... [pulsa M para abrir menu / agregar amigo] " key || true
        echo
        case "$key" in
            m|M) ;;
            *)
                start_all_and_watch && exit 0
                ;;
        esac
    fi
fi

while true; do
    show_status
    echo "  1) Encender TODAS las cornetas listas"
    echo "  2) Agregar amigo rapido (detecta token + abre Spotify solo)"
    echo "  3) Re-vincular Spotify de un amigo (1-6)"
    echo "  4) Borrar un amigo"
    echo "  5) Apagar todas las cornetas"
    echo "  6) Cambiar URL de MCServerHost"
    echo "  7) Ver ultimos logs de un amigo"
    echo "  0) Salir"
    echo
    read -r -p "Elige una opcion: " choice
    case "$choice" in
        1) start_all_and_watch || true ;;
        2) quick_add_wizard || true ;;
        3) link_friend || true ;;
        4) remove_friend ;;
        5) stop_all; echo "[OK] Todas las cornetas apagadas." ;;
        6) change_server_url ;;
        7)
            read -r -p "Numero de amigo (1-6): " lid
            case "$lid" in
                1|2|3|4|5|6)
                    ldir="$(friend_dir "$lid")"
                    echo "--- bridge.log ---"
                    tail -n 15 "$ldir/bridge.log" 2>/dev/null || echo "(sin log)"
                    echo "--- librespot.log ---"
                    tail -n 15 "$ldir/librespot.log" 2>/dev/null || echo "(sin log)"
                    ;;
            esac
            ;;
        0)
            stop_all
            echo "Hasta luego!"
            exit 0
            ;;
        *)
            echo "[AVISO] Opcion no valida."
            ;;
    esac
done
