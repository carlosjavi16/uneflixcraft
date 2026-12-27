import asyncio
import json
import os
import threading
import time
import urllib.parse

import requests
import websockets

LIBRESPOT_WS_URL = os.environ.get("LIBRESPOT_WS_URL", "ws://127.0.0.1:3678/events")
UNEFLIX_EVENT_URL = os.environ.get("UNEFLIX_SERVER_URL", "http://135.148.171.88:10445").rstrip("/") + "/event"
UNEFLIX_TOKEN = os.environ.get("UNEFLIX_TOKEN", "").strip()
AUDIO_PIPE_PATH = os.environ.get("AUDIO_PIPE_PATH", "").strip()


def drain_fifo(path: str) -> None:
    """Drena el pipe de audio de go-librespot para que no se bloquee en un VPS sin bocinas."""
    if not path:
        return
    try:
        if not os.path.exists(path):
            os.mkfifo(path)
    except Exception:
        pass
    while True:
        try:
            with open(path, "rb", buffering=0) as f:
                while f.read(8192):
                    pass
        except Exception:
            time.sleep(1)


def send_event(payload: dict) -> None:
    if not UNEFLIX_TOKEN:
        print("[ERROR] Falta UNEFLIX_TOKEN. Saca tu token en Minecraft con /corneta spotify token")
        return
    headers = {
        "Authorization": f"Bearer {UNEFLIX_TOKEN}",
        "Content-Type": "application/json",
    }
    try:
        r = requests.post(UNEFLIX_EVENT_URL, json=payload, headers=headers, timeout=8)
        if r.status_code >= 400:
            print(f"[WARN] CornetaJBL respondió {r.status_code}: {r.text}")
        else:
            print(f"[OK] {payload}")
    except Exception as exc:
        print(f"[WARN] No se pudo enviar evento a CornetaJBL: {exc}")


def extract_spotify_track_url(uri: str) -> str:
    if not uri:
        return ""
    if uri.startswith("spotify:track:"):
        track_id = uri.split("spotify:track:", 1)[1].strip()
        if track_id:
            return f"https://open.spotify.com/track/{urllib.parse.quote(track_id)}"
    if uri.startswith("https://open.spotify.com/track/"):
        return uri
    return ""


async def listen() -> None:
    last_track_uri = None
    last_volume_sent = None
    is_paused = False

    while True:
        try:
            print(f"[INFO] Conectando a {LIBRESPOT_WS_URL} ...")
            async with websockets.connect(LIBRESPOT_WS_URL) as ws:
                print(f"[INFO] Escuchando eventos de go-librespot -> {UNEFLIX_EVENT_URL}")
                async for raw in ws:
                    try:
                        event = json.loads(raw)
                    except json.JSONDecodeError:
                        continue

                    ev_type = str(event.get("type", "")).lower()
                    data = event.get("data") if isinstance(event.get("data"), dict) else event

                    if ev_type == "metadata":
                        uri = str(data.get("uri", "")).strip()
                        title = str(data.get("name", "")).strip()
                        artists = data.get("artist_names") or []
                        artist = artists[0] if isinstance(artists, list) and artists else ""
                        if uri and uri != last_track_uri:
                            last_track_uri = uri
                            is_paused = False
                            sp_url = extract_spotify_track_url(uri)
                            payload = {"action": "play"}
                            if sp_url:
                                payload["spotify_url"] = sp_url
                            elif title:
                                payload["title"] = title
                                if artist:
                                    payload["artist"] = artist
                            else:
                                continue
                            await asyncio.to_thread(send_event, payload)

                    elif ev_type == "playing":
                        resume = bool(data.get("resume", False))
                        if resume or is_paused:
                            is_paused = False
                            await asyncio.to_thread(send_event, {"action": "resume"})

                    elif ev_type == "paused":
                        is_paused = True
                        await asyncio.to_thread(send_event, {"action": "pause"})

                    elif ev_type == "stopped":
                        last_track_uri = None
                        is_paused = False
                        await asyncio.to_thread(send_event, {"action": "stop"})

                    elif ev_type == "volume":
                        try:
                            val = float(data.get("value", 0))
                            max_val = float(data.get("max", 100) or 100)
                            pct = max(0, min(100, round((val / max_val) * 100)))
                        except Exception:
                            continue
                        if pct != last_volume_sent:
                            last_volume_sent = pct
                            await asyncio.to_thread(send_event, {"action": "volume", "volume": pct})

        except Exception as exc:
            print(f"[WARN] Desconectado ({exc}). Reintentando en 3s...")
            await asyncio.sleep(3)


def main() -> None:
    if AUDIO_PIPE_PATH and os.name == "posix":
        t = threading.Thread(target=drain_fifo, args=(AUDIO_PIPE_PATH,), daemon=True)
        t.start()
    asyncio.run(listen())


if __name__ == "__main__":
    main()
