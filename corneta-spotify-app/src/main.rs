use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tungstenite::{connect, Message};

const DEFAULT_SERVER_URL: &str = "http://135.148.171.88:10445";
const SOLOIST_DOWNLOAD_URL: &str =
    "https://soloist-builds.spotifycdn.com/soloist_release_windows_x86_64.zip";
const SPOTIFY_DEV_URL: &str = "https://developer.spotify.com/";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppConfig {
    server_url: String,
    name: String,
    token: String,
    #[serde(default)]
    engine: String, // "soloist" | "librespot"
    #[serde(default)]
    soloist_key_configured: bool,
}

enum TokenCheck {
    Ok { device: String, linked: bool },
    Invalid,
    Offline,
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|a| a == "--event") || env::var("CORNETA_MODE").as_deref() == Ok("event") {
        run_event_sender();
        return;
    }

    let force_reset = args.iter().any(|a| a == "--reset");
    run_app(force_reset);
}

// --- MODO EVENTO (llamado automaticamente por librespot.exe --onevent) ---
fn run_event_sender() {
    let server_url = match env::var("CORNETA_SERVER_URL") {
        Ok(v) if !v.trim().is_empty() => v.trim().trim_end_matches('/').to_string(),
        _ => return,
    };
    let token = match env::var("CORNETA_TOKEN") {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => return,
    };

    let event = env::var("PLAYER_EVENT").unwrap_or_default().to_lowercase();
    let payload: Value = match event.as_str() {
        "track_changed" => {
            let track_id = env::var("TRACK_ID").unwrap_or_default();
            let uri = env::var("URI").unwrap_or_default();
            let title = env::var("NAME").unwrap_or_default();
            let artists = env::var("ARTISTS").unwrap_or_default();

            if let Some(url) = extract_spotify_track_url(&track_id, &uri) {
                if !mark_and_should_send_track(&url) {
                    return;
                }
                json!({ "action": "play", "spotify_url": url })
            } else if !title.trim().is_empty() {
                let first_artist = artists.lines().next().unwrap_or("").trim().to_string();
                let key = format!("{}|{}", title.trim(), first_artist);
                if !mark_and_should_send_track(&key) {
                    return;
                }
                if first_artist.is_empty() {
                    json!({ "action": "play", "title": title.trim() })
                } else {
                    json!({ "action": "play", "title": title.trim(), "artist": first_artist })
                }
            } else {
                return;
            }
        }
        "playing" => json!({ "action": "resume" }),
        "paused" => json!({ "action": "pause" }),
        "stopped" => {
            if should_ignore_stop_due_to_audio_key() {
                return;
            }
            json!({ "action": "stop" })
        }
        "volume_changed" => {
            let raw: f64 = match env::var("VOLUME").ok().and_then(|v| v.trim().parse().ok()) {
                Some(n) => n,
                None => return,
            };
            let pct = ((raw / 65535.0) * 100.0).round().clamp(0.0, 100.0) as i32;
            json!({ "action": "volume", "volume": pct })
        }
        _ => return,
    };

    post_event(&server_url, &token, payload, None);
}

fn post_event(server_url: &str, token: &str, payload: Value, label: Option<&str>) {
    let endpoint = format!("{}/event", server_url.trim_end_matches('/'));
    let act = payload
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("event")
        .to_string();
    match ureq::post(&endpoint)
        .set("Authorization", &format!("Bearer {}", token))
        .timeout(Duration::from_secs(8))
        .send_json(payload)
    {
        Ok(r) => {
            if let Some(lbl) = label {
                println!("[OK] {} ({}) -> {}", act, r.status(), lbl);
            } else {
                eprintln!("[EVENTO] {} -> OK ({})", act, r.status());
            }
        }
        Err(e) => {
            eprintln!("[EVENTO] Error enviando {} a MCServerHost: {}", act, e);
        }
    }
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn state_file_path(name: &str) -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("cache").join(name)))
        .unwrap_or_else(|| PathBuf::from(name))
}

fn mark_and_should_send_track(track_key: &str) -> bool {
    let path = state_file_path("last_track.txt");
    let now = now_unix_secs();
    if let Ok(prev) = fs::read_to_string(&path) {
        let mut parts = prev.splitn(2, '|');
        let prev_ts: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let prev_key = parts.next().unwrap_or("");
        if prev_key == track_key && now.saturating_sub(prev_ts) < 15 {
            return false;
        }
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&path, format!("{}|{}", now, track_key));
    true
}

fn mark_audio_key_error() {
    let path = state_file_path("audio_key_error.txt");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&path, now_unix_secs().to_string());
}

fn should_ignore_stop_due_to_audio_key() -> bool {
    let path = state_file_path("audio_key_error.txt");
    let err_ts: u64 = fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    now_unix_secs().saturating_sub(err_ts) < 12
}

fn extract_spotify_track_url(track_id: &str, uri: &str) -> Option<String> {
    let raw_uri = uri.trim();
    if let Some(id) = raw_uri.strip_prefix("spotify:track:") {
        let clean = id.trim();
        if !clean.is_empty() {
            return Some(format!("https://open.spotify.com/track/{}", clean));
        }
    }
    if raw_uri.starts_with("https://open.spotify.com/track/") {
        return Some(raw_uri.to_string());
    }

    let raw_id = track_id.trim();
    if let Some(id) = raw_id.strip_prefix("spotify:track:") {
        let clean = id.trim();
        if !clean.is_empty() {
            return Some(format!("https://open.spotify.com/track/{}", clean));
        }
    }
    if !raw_id.is_empty()
        && !raw_id.contains(':')
        && raw_id.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return Some(format!("https://open.spotify.com/track/{}", raw_id));
    }
    None
}

// --- MODO APP PRINCIPAL (1 corneta por PC) ---
fn run_app(force_reset: bool) {
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    println!("================================================================");
    println!("  CornetaSpotify - Tu corneta real en la app de Spotify");
    println!("================================================================");
    println!();

    let cfg_path = exe_dir.join("config.json");
    let cache_dir = exe_dir.join("cache");
    let soloist_data_dir = exe_dir.join("soloist_data");

    if force_reset {
        let _ = fs::remove_file(&cfg_path);
        let _ = fs::remove_dir_all(&cache_dir);
        let _ = fs::remove_dir_all(&soloist_data_dir);
    }

    let soloist_bin = exe_dir.join("soloist.exe");
    let librespot_bin = exe_dir.join("librespot.exe");

    let mut cfg = match load_config(&cfg_path) {
        Some(c) => c,
        None => match setup_wizard(&cfg_path) {
            Some(c) => c,
            None => {
                pause_exit();
                return;
            }
        },
    };

    // Si existe soloist.exe (motor oficial de Spotify), siempre usarlo con prioridad
    let use_soloist = if soloist_bin.exists() {
        true
    } else if cfg.engine == "soloist" {
        show_soloist_install_help();
        pause_exit();
        return;
    } else if librespot_bin.exists() {
        println!("[INFO] Usando librespot.exe (respaldo para cuentas Premium viejas).");
        println!("       Para cuentas nuevas sin error audio key, pon el oficial 'soloist.exe' en esta carpeta.");
        println!();
        false
    } else {
        show_soloist_install_help();
        pause_exit();
        return;
    };

    if use_soloist {
        cfg.engine = "soloist".to_string();
        if !cfg.soloist_key_configured {
            if !setup_soloist_api_key(&exe_dir, &soloist_bin, &soloist_data_dir) {
                pause_exit();
                return;
            }
            cfg.soloist_key_configured = true;
            save_config(&cfg_path, &cfg);
        }
        run_soloist_speaker(&exe_dir, &soloist_bin, &soloist_data_dir, &cfg);
    } else {
        if !has_credentials(&cache_dir) {
            if !link_spotify_oauth(&exe_dir, &librespot_bin, &cache_dir, &cfg) {
                pause_exit();
                return;
            }
        }
        run_librespot_speaker(&exe_dir, &librespot_bin, &cfg);
    }

    pause_exit();
}

fn show_soloist_install_help() {
    println!("================================================================");
    println!("  FALTA 'soloist.exe' (cliente OFICIAL de Spotify Connect)");
    println!("================================================================");
    println!("  Spotify bloquea cuentas nuevas en librespot, pero su cliente");
    println!("  OFICIAL 'Spotify Soloist' SI funciona como bocina real 100%,");
    println!("  sin saltos y hasta para cuentas Free y Premium.");
    println!();
    println!("  Por licencia de Spotify no podemos incluirlo en el .zip,");
    println!("  pero bajarlo toma 1 minuto (1 sola vez):");
    println!();
    println!("  1. Descarga soloist.exe oficial:");
    println!("     {}", SOLOIST_DOWNLOAD_URL);
    println!("  2. Extrae 'soloist.exe' DENTRO de esta misma carpeta.");
    println!("  3. Genera tu API Key gratis (necesita Premium 1 sola vez):");
    println!("     {}", SPOTIFY_DEV_URL);
    println!("     -> Seccion 'Spotify Soloist API Key'");
    println!("  4. Vuelve a abrir CornetaSpotify.exe y pega tu API Key.");
    println!("================================================================");
    println!();
    let ans = prompt("  Abrir ambos enlaces oficiales en tu navegador ahora? (Enter = SI, n = NO): ");
    if !is_no(&ans) {
        open_url_in_browser(SOLOIST_DOWNLOAD_URL);
        thread::sleep(Duration::from_millis(500));
        open_url_in_browser(SPOTIFY_DEV_URL);
    }
}

fn setup_soloist_api_key(exe_dir: &Path, soloist_bin: &Path, soloist_data_dir: &Path) -> bool {
    let _ = fs::create_dir_all(soloist_data_dir);

    println!("================================================================");
    println!("  Configurar API Key de Spotify Soloist (solo 1 vez)");
    println!("================================================================");
    println!("  Consigue tu clave en: {}", SPOTIFY_DEV_URL);
    println!("  (Seccion: Spotify Soloist API Key)");
    println!();

    let ans = prompt("  Abrir developer.spotify.com en tu navegador? (s/N): ");
    if matches!(ans.to_lowercase().as_str(), "s" | "si" | "y" | "yes") {
        open_url_in_browser(SPOTIFY_DEV_URL);
    }

    let api_key = prompt("  Pega tu API Key de Soloist (o Enter para leer portapapeles): ");
    let final_key = if api_key.is_empty() {
        read_windows_clipboard().unwrap_or_default()
    } else {
        api_key
    };
    let final_key = final_key.trim().to_string();
    if final_key.is_empty() {
        println!("[AVISO] No ingresaste ninguna API Key.");
        return false;
    }

    let mut child = match Command::new(soloist_bin)
        .current_dir(exe_dir)
        .args(["setup-api-key", "--data-dir", "soloist_data"])
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            println!("[ERROR] No se pudo ejecutar soloist.exe: {}", e);
            return false;
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "{}", final_key);
        let _ = stdin.flush();
    }

    match child.wait() {
        Ok(status) if status.success() => {
            println!("[OK] API Key guardada correctamente en soloist_data/");
            true
        }
        Ok(status) => {
            println!("[ERROR] soloist.exe setup-api-key termino con {}.", status);
            false
        }
        Err(e) => {
            println!("[ERROR] Fallo esperando soloist.exe: {}", e);
            false
        }
    }
}

// --- MODO SOLOIST OFICIAL (bocina real 100% compatible con cuentas nuevas) ---
fn run_soloist_speaker(
    exe_dir: &Path,
    soloist_bin: &Path,
    soloist_data_dir: &Path,
    cfg: &AppConfig,
) {
    let _ = fs::create_dir_all(soloist_data_dir);
    let _ = fs::remove_file(soloist_data_dir.join("ws.addr"));
    let _ = fs::remove_file(soloist_data_dir.join("ws.port"));

    println!();
    check_mcserver(&cfg.server_url);

    let mut child = match Command::new(soloist_bin)
        .current_dir(exe_dir)
        .args([
            "--data-dir",
            "soloist_data",
            "--device-name",
            &cfg.name,
            "--ws",
            "127.0.0.1:0",
            "--volume-passthrough",
        ])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            println!("[ERROR] No se pudo iniciar soloist.exe: {}", e);
            return;
        }
    };

    println!();
    println!("================================================================");
    println!("  Corneta OFICIAL \"{}\" ACTIVA (Spotify Soloist)", cfg.name);
    println!("  1. Abre Spotify en tu telefono -> Dispositivos -> \"{}\"", cfg.name);
    println!("  2. Controla TODO desde tu telefono (play, pausa, volumen, cola).");
    println!("  3. Tip: silencia solo 'soloist.exe' en el Mezclador de volumen");
    println!("     de Windows (1 vez) para oirla solo en 3D en Minecraft.");
    println!("  No cierres esta ventana mientras juegas.");
    println!("  (Para resetear: ejecuta CornetaSpotify.exe --reset)");
    println!("================================================================");
    println!();

    let ws_stop = Arc::new(Mutex::new(false));
    let ws_stop_bg = Arc::clone(&ws_stop);
    let data_dir_bg = soloist_data_dir.to_path_buf();
    let srv_bg = cfg.server_url.clone();
    let tok_bg = cfg.token.clone();

    thread::spawn(move || soloist_ws_bridge(data_dir_bg, srv_bg, tok_bg, ws_stop_bg));

    match child.wait() {
        Ok(status) => println!("[INFO] Soloist detenido ({}).", status),
        Err(e) => println!("[ERROR] Fallo esperando a soloist.exe: {}", e),
    }

    if let Ok(mut s) = ws_stop.lock() {
        *s = true;
    };
}

fn soloist_ws_bridge(
    data_dir: PathBuf,
    server_url: String,
    token: String,
    stop_flag: Arc<Mutex<bool>>,
) {
    let mut last_track_key = String::new();
    let mut last_status = String::new();
    let mut last_volume: Option<i32> = None;

    while !stop_flag.lock().map(|v| *v).unwrap_or(true) {
        let addr_path = data_dir.join("ws.addr");
        let port_path = data_dir.join("ws.port");

        let addr = fs::read_to_string(&addr_path)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let port = fs::read_to_string(&port_path)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let (Some(addr), Some(port)) = (addr, port) else {
            thread::sleep(Duration::from_millis(400));
            continue;
        };

        let ws_url = format!("ws://{}:{}", addr, port);
        let (mut socket, _) = match connect(ws_url.as_str()) {
            Ok(pair) => {
                println!("[OK] Puente conectado a Spotify Soloist ({}).", ws_url);
                pair
            }
            Err(_) => {
                thread::sleep(Duration::from_secs(1));
                continue;
            }
        };

        loop {
            if stop_flag.lock().map(|v| *v).unwrap_or(true) {
                return;
            }
            match socket.read() {
                Ok(Message::Text(txt)) => {
                    if let Ok(msg) = serde_json::from_str::<Value>(&txt) {
                        handle_soloist_event(
                            &msg,
                            &server_url,
                            &token,
                            &mut last_track_key,
                            &mut last_status,
                            &mut last_volume,
                        );
                    }
                }
                Ok(Message::Ping(data)) => {
                    let _ = socket.send(Message::Pong(data));
                }
                Ok(Message::Close(_)) => break,
                Err(_) => break,
                _ => {}
            }
        }

        thread::sleep(Duration::from_secs(1));
    }
}

fn handle_soloist_event(
    msg: &Value,
    server_url: &str,
    token: &str,
    last_track_key: &mut String,
    last_status: &mut String,
    last_volume: &mut Option<i32>,
) {
    let ev_type = msg
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();

    match ev_type.as_str() {
        "track_changed" => {
            send_soloist_item_if_new(msg, server_url, token, last_track_key);
        }
        "playback_changed" => {
            let status = msg
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            if status.is_empty() || status == *last_status {
                return;
            }
            match status.as_str() {
                "playing" => {
                    *last_status = status;
                    post_event(server_url, token, json!({ "action": "resume" }), Some("Play"));
                }
                "paused" => {
                    *last_status = status;
                    post_event(server_url, token, json!({ "action": "pause" }), Some("Pausa"));
                }
                "stopped" | "idle" => {
                    *last_status = status;
                    *last_track_key = String::new();
                    post_event(server_url, token, json!({ "action": "stop" }), Some("Detenido"));
                }
                _ => {}
            }
        }
        "volume_changed" => {
            if let Some(vol) = extract_soloist_volume(msg) {
                if *last_volume != Some(vol) {
                    *last_volume = Some(vol);
                    let lbl = format!("Volumen {}%", vol);
                    post_event(
                        server_url,
                        token,
                        json!({ "action": "volume", "volume": vol }),
                        Some(&lbl),
                    );
                }
            }
        }
        "playback_state" => {
            send_soloist_item_if_new(msg, server_url, token, last_track_key);
            if let Some(vol) = extract_soloist_volume(msg) {
                *last_volume = Some(vol);
            }
            if let Some(status) = msg.get("status").and_then(|v| v.as_str()) {
                *last_status = status.to_lowercase();
            }
        }
        _ => {}
    }
}

fn send_soloist_item_if_new(
    msg: &Value,
    server_url: &str,
    token: &str,
    last_track_key: &mut String,
) {
    let item = msg.get("item").or_else(|| msg.get("track"));
    let Some(item) = item else { return };
    if item.is_null() {
        return;
    }

    let uri = item.get("uri").and_then(|v| v.as_str()).unwrap_or("");
    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let title = item
        .pointer("/decorations/identity/name")
        .or_else(|| item.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let artist = item
        .pointer("/decorations/identity/artists/0/name")
        .or_else(|| item.pointer("/artists/0/name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();

    let (track_key, payload, label) = if let Some(sp_url) = extract_spotify_track_url(id, uri) {
        let lbl = if title.is_empty() {
            sp_url.clone()
        } else if artist.is_empty() {
            title.to_string()
        } else {
            format!("{} - {}", title, artist)
        };
        (
            sp_url.clone(),
            json!({ "action": "play", "spotify_url": sp_url }),
            lbl,
        )
    } else if !title.is_empty() {
        let lbl = if artist.is_empty() {
            title.to_string()
        } else {
            format!("{} - {}", title, artist)
        };
        let payload = if artist.is_empty() {
            json!({ "action": "play", "title": title })
        } else {
            json!({ "action": "play", "title": title, "artist": artist })
        };
        (lbl.clone(), payload, lbl)
    } else {
        return;
    };

    if track_key == *last_track_key {
        return;
    }
    *last_track_key = track_key;
    post_event(server_url, token, payload, Some(&label));
}

fn extract_soloist_volume(msg: &Value) -> Option<i32> {
    let raw = msg
        .get("volume")
        .or_else(|| msg.pointer("/device/volume"))
        .and_then(|v| v.as_f64())?;
    Some(raw.round().clamp(0.0, 100.0) as i32)
}

// --- ASISTENTE INICIAL (comun para Soloist y librespot) ---
fn setup_wizard(cfg_path: &Path) -> Option<AppConfig> {
    let server_url = DEFAULT_SERVER_URL.to_string();
    let mut token = String::new();
    let mut detected_name = String::new();

    println!("  Configuracion inicial (solo se hace 1 vez):");
    if let Some(clip) = read_windows_clipboard() {
        if looks_like_token(&clip) {
            println!("  [AUTO] Detecte tu token en el portapapeles!");
            match check_token(&server_url, &clip) {
                TokenCheck::Ok { device, linked } => {
                    println!("  [OK] Corneta en Minecraft: \"{}\"", device);
                    if !linked {
                        println!("  [AVISO] Recuerda hacer /corneta spotify token mirando tu JBL o llevando tu Bluetooth.");
                    }
                    let ans = prompt("  Usar este token? (Enter = SI, n = escribir otro): ");
                    if !is_no(&ans) {
                        token = clip;
                        detected_name = device;
                    }
                }
                TokenCheck::Invalid => {
                    println!("  (El texto del portapapeles no es un token valido.)");
                }
                TokenCheck::Offline => {
                    let ans = prompt("  Usar el token del portapapeles? (Enter = SI, n = otro): ");
                    if !is_no(&ans) {
                        token = clip;
                    }
                }
            }
        }
    }

    if token.is_empty() {
        println!();
        println!("  En Minecraft (mirando tu JBL Fija o llevando tu Bluetooth) escribe:");
        println!("    /corneta spotify token   (clic para copiarlo)");
        println!();
        let entered = prompt("  Pega tu TOKEN (o copialo en el juego y pulsa Enter): ");
        if entered.is_empty() {
            if let Some(clip) = read_windows_clipboard() {
                if looks_like_token(&clip) {
                    token = clip;
                    println!("  [AUTO] Token leido del portapapeles!");
                }
            }
        } else {
            token = entered.split_whitespace().collect::<String>();
        }

        if token.is_empty() {
            println!("[AVISO] No se ingreso ningun token.");
            return None;
        }

        match check_token(&server_url, &token) {
            TokenCheck::Ok { device, linked } => {
                detected_name = device;
                if !linked {
                    println!("  [AVISO] Aun no tienes una corneta vinculada en Minecraft. Usa /corneta spotify vincular.");
                }
            }
            TokenCheck::Invalid => {
                println!("[ERROR] Ese token no es valido en {}.", server_url);
                return None;
            }
            TokenCheck::Offline => {
                println!("[AVISO] MCServerHost no respondio ahorita, lo guardare igual.");
            }
        }
    }

    let default_name = if !detected_name.is_empty() {
        detected_name
    } else {
        "Mi Corneta Uneflix".to_string()
    };
    let name_prompt = format!("  Nombre en Spotify [Enter = \"{}\"]: ", default_name);
    let entered_name = prompt(&name_prompt);
    let final_name = if entered_name.is_empty() {
        default_name
    } else {
        entered_name
    };

    let cfg = AppConfig {
        server_url,
        name: final_name,
        token,
        engine: String::new(),
        soloist_key_configured: false,
    };
    save_config(cfg_path, &cfg);
    Some(cfg)
}

fn check_mcserver(server_url: &str) {
    let status_url = format!("{}/status", server_url.trim_end_matches('/'));
    if ureq::get(&status_url)
        .timeout(Duration::from_secs(5))
        .call()
        .is_ok()
    {
        println!("[OK] Conectado a MCServerHost ({}).", server_url);
    } else {
        println!(
            "[AVISO] MCServerHost no respondio en {} (revisa si el server esta encendido).",
            status_url
        );
    }
}

// --- MODO RESPALDO: librespot.exe (cuentas Spotify Premium viejas pre-2024) ---
fn link_spotify_oauth(
    exe_dir: &Path,
    librespot_bin: &Path,
    cache_dir: &Path,
    cfg: &AppConfig,
) -> bool {
    let _ = fs::create_dir_all(cache_dir);
    let creds_file = cache_dir.join("credentials.json");

    println!();
    println!("================================================================");
    println!("  Iniciando sesion en Spotify Premium -> \"{}\"", cfg.name);
    println!("  (Se abrira tu navegador solo; inicia sesion y dale Aceptar)");
    println!("================================================================");

    let mut child = match spawn_librespot(exe_dir, librespot_bin, cfg, true) {
        Ok(c) => c,
        Err(e) => {
            println!("[ERROR] No se pudo iniciar librespot.exe: {}", e);
            return false;
        }
    };

    let opened_urls = Arc::new(Mutex::new(HashSet::<String>::new()));
    if let Some(stdout) = child.stdout.take() {
        let opened = Arc::clone(&opened_urls);
        thread::spawn(move || watch_oauth_stream_lossy(stdout, opened, false));
    }
    if let Some(stderr) = child.stderr.take() {
        let opened = Arc::clone(&opened_urls);
        thread::spawn(move || watch_oauth_stream_lossy(stderr, opened, true));
    }

    let mut success = false;
    loop {
        if has_file_content(&creds_file) {
            success = true;
            thread::sleep(Duration::from_millis(800));
            break;
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => thread::sleep(Duration::from_millis(500)),
            Err(_) => break,
        }
    }

    let _ = child.kill();
    let _ = child.wait();

    if success {
        println!();
        println!("  [LISTO] Spotify conectado correctamente!");
    } else {
        println!();
        println!("  [AVISO] No se completo el inicio de sesion en Spotify.");
    }
    success
}

fn run_librespot_speaker(exe_dir: &Path, librespot_bin: &Path, cfg: &AppConfig) {
    println!();
    check_mcserver(&cfg.server_url);

    let mut child = match spawn_librespot(exe_dir, librespot_bin, cfg, false) {
        Ok(c) => c,
        Err(e) => {
            println!("[ERROR] No pude encender librespot.exe: {}", e);
            return;
        }
    };

    if let Some(mut stdout) = child.stdout.take() {
        thread::spawn(move || {
            let _ = io::copy(&mut stdout, &mut io::sink());
        });
    }

    if let Some(stderr) = child.stderr.take() {
        let srv = cfg.server_url.clone();
        let tok = cfg.token.clone();
        thread::spawn(move || watch_runtime_stderr(stderr, srv, tok));
    }

    println!();
    println!("================================================================");
    println!("  LISTO! Tu corneta \"{}\" esta ACTIVA en Spotify.", cfg.name);
    println!("  Abre Spotify -> Dispositivos -> elige \"{}\".", cfg.name);
    println!("  No cierres esta ventana mientras juegas.");
    println!("================================================================");
    println!();

    match child.wait() {
        Ok(status) => println!("[INFO] Corneta detenida ({}).", status),
        Err(e) => println!("[ERROR] Fallo esperando a librespot.exe: {}", e),
    }
}

fn spawn_librespot(
    exe_dir: &Path,
    librespot_bin: &Path,
    cfg: &AppConfig,
    enable_oauth: bool,
) -> io::Result<Child> {
    let self_name = env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .filter(|n| !n.contains(' '))
        .unwrap_or_else(|| "CornetaSpotify.exe".to_string());

    let onevent_cmd = format!("{} --event", self_name);

    let mut path_val = exe_dir.to_string_lossy().to_string();
    if let Ok(existing_path) = env::var("PATH") {
        path_val = format!("{};{}", path_val, existing_path);
    }

    let mut cmd = Command::new(librespot_bin);
    cmd.current_dir(exe_dir).args([
        "--name",
        &cfg.name,
        "--device-type",
        "speaker",
        "--backend",
        "pipe",
        "--bitrate",
        "96",
        "--disable-audio-cache",
        "--disable-discovery",
        "--system-cache",
        "cache",
        "--onevent",
        &onevent_cmd,
    ]);

    if enable_oauth {
        cmd.arg("--enable-oauth");
    }

    cmd.env("PATH", path_val)
        .env("CORNETA_MODE", "event")
        .env("CORNETA_SERVER_URL", cfg.server_url.trim_end_matches('/'))
        .env("CORNETA_TOKEN", &cfg.token)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

fn watch_oauth_stream_lossy<R: io::Read>(
    stream: R,
    opened: Arc<Mutex<HashSet<String>>>,
    print_logs: bool,
) {
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf);
                let trimmed = line.trim();
                if let Some(url) = find_oauth_url(trimmed) {
                    let should_open = opened
                        .lock()
                        .map(|mut s| s.insert(url.clone()))
                        .unwrap_or(false);
                    if should_open {
                        println!("  [OK] Abriendo Spotify en tu navegador...");
                        println!("       (Si no se abrio, entra a: {})", url);
                        open_url_in_browser(&url);
                    }
                } else if print_logs {
                    let low = trimmed.to_lowercase();
                    if low.contains("authenticated")
                        || low.contains("error")
                        || low.contains("failed")
                        || low.contains("warn")
                        || low.contains("oauth")
                        || low.contains("5588")
                    {
                        println!("  {}", trimmed);
                    }
                }
            }
        }
    }
}

fn parse_loading_line(line: &str) -> Option<(String, String, String)> {
    let start_title = line.find("Loading <")? + "Loading <".len();
    let rest1 = &line[start_title..];
    let end_title = rest1.find("> from <")?;
    let title = rest1[..end_title].trim().to_string();

    let rest2 = &rest1[end_title + "> from <".len()..];
    let end_artist = rest2.find("> with Spotify URI <")?;
    let artists = rest2[..end_artist].trim().to_string();

    let rest3 = &rest2[end_artist + "> with Spotify URI <".len()..];
    let end_uri = rest3.find('>')?;
    let uri = rest3[..end_uri].trim().to_string();

    Some((title, artists, uri))
}

fn watch_runtime_stderr<R: io::Read>(stream: R, server_url: String, token: String) {
    let reader = BufReader::new(stream);
    let mut warned_audio_key = false;
    for line in reader.lines().map_while(Result::ok) {
        if let Some((title, artists, uri)) = parse_loading_line(&line) {
            println!("♫ Detectada en Spotify: {} - {}", title, artists);
            let sp_url = extract_spotify_track_url("", &uri);
            let (dedup_key, payload) = if let Some(url) = sp_url {
                (url.clone(), json!({ "action": "play", "spotify_url": url }))
            } else {
                let first_artist = artists.split(',').next().unwrap_or("").trim().to_string();
                let k = format!("{}|{}", title, first_artist);
                (
                    k,
                    json!({ "action": "play", "title": title, "artist": first_artist }),
                )
            };

            if mark_and_should_send_track(&dedup_key) {
                post_event(&server_url, &token, payload, Some(&title));
            }
        } else if line.contains("error audio key")
            || line.contains("Unable to load key")
            || line.contains("Unable to read audio file")
            || line.contains("Skipping to next track")
        {
            mark_audio_key_error();
            if !warned_audio_key {
                warned_audio_key = true;
                println!("[INFO] Spotify bloqueo la clave de audio en librespot (pon soloist.exe para solucion total).");
            }
        } else if line.contains("Authenticated") {
            println!("{}", line);
        } else if (line.contains("ERROR") || line.contains("WARN"))
            && !line.contains("context is not available")
            && !line.contains("context didn't have any tracks")
            && !line.contains("could not dispatch player event")
            && !line.contains("setup of state failed")
            && !line.contains("Response status code: 404")
            && !line.contains("the provided context has no tracks")
        {
            println!("{}", line);
        }
    }
}

fn find_oauth_url(line: &str) -> Option<String> {
    let idx = line.find("https://accounts.spotify.com/authorize")?;
    let rest = &line[idx..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == ')')
        .unwrap_or(rest.len());
    let url = rest[..end].trim().to_string();
    if url.len() > 40 {
        Some(url)
    } else {
        None
    }
}

fn check_token(server_url: &str, token: &str) -> TokenCheck {
    let url = format!("{}/status", server_url.trim_end_matches('/'));
    let resp = match ureq::get(&url)
        .set("Authorization", &format!("Bearer {}", token))
        .timeout(Duration::from_secs(6))
        .call()
    {
        Ok(r) => r,
        Err(ureq::Error::Status(401, _)) => return TokenCheck::Invalid,
        Err(_) => return TokenCheck::Offline,
    };

    let json: Value = match resp.into_json() {
        Ok(v) => v,
        Err(_) => return TokenCheck::Offline,
    };

    match json.get("scope").and_then(|v| v.as_str()) {
        Some("player") => TokenCheck::Ok {
            device: json
                .get("device")
                .and_then(|v| v.as_str())
                .unwrap_or("Corneta")
                .to_string(),
            linked: json.get("linked").and_then(|v| v.as_bool()).unwrap_or(false),
        },
        Some("global") => TokenCheck::Ok {
            device: json
                .get("device")
                .and_then(|v| v.as_str())
                .unwrap_or("Corneta Uneflix")
                .to_string(),
            linked: json.get("linked").and_then(|v| v.as_bool()).unwrap_or(false),
        },
        _ => TokenCheck::Invalid,
    }
}

fn looks_like_token(s: &str) -> bool {
    let t = s.trim();
    t.len() >= 24
        && t.len() <= 64
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn read_windows_clipboard() -> Option<String> {
    let out = Command::new("powershell")
        .args(["-NoProfile", "-Command", "Get-Clipboard"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn open_url_in_browser(url: &str) {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return;
    }
    let escaped = url.replace('\'', "''");
    let _ = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!("Start-Process '{}'", escaped),
        ])
        .spawn();
}

fn has_credentials(cache_dir: &Path) -> bool {
    has_file_content(&cache_dir.join("credentials.json"))
}

fn has_file_content(p: &Path) -> bool {
    p.exists() && fs::metadata(p).map(|m| m.len() > 10).unwrap_or(false)
}

fn load_config(path: &Path) -> Option<AppConfig> {
    let text = fs::read_to_string(path).ok()?;
    let cfg: AppConfig = serde_json::from_str(&text).ok()?;
    if cfg.token.trim().is_empty() || cfg.name.trim().is_empty() {
        return None;
    }
    Some(cfg)
}

fn save_config(path: &Path, cfg: &AppConfig) {
    if let Ok(text) = serde_json::to_string_pretty(cfg) {
        let _ = fs::write(path, text);
    }
}

fn prompt(msg: &str) -> String {
    print!("{}", msg);
    let _ = io::stdout().flush();
    let mut buf = String::new();
    let _ = io::stdin().read_line(&mut buf);
    buf.trim().to_string()
}

fn pause_exit() {
    println!();
    let _ = prompt("Pulsa Enter para salir...");
}

fn is_no(s: &str) -> bool {
    matches!(s.to_lowercase().as_str(), "n" | "no")
}
