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

const DEFAULT_SERVER_URL: &str = "http://135.148.171.88:10445";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppConfig {
    server_url: String,
    friends: Vec<FriendConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FriendConfig {
    id: u8,
    name: String,
    token: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            server_url: DEFAULT_SERVER_URL.to_string(),
            friends: Vec::new(),
        }
    }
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

    run_app();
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

            let sp_url = extract_spotify_track_url(&track_id, &uri);
            if let Some(url) = sp_url {
                json!({ "action": "play", "spotify_url": url })
            } else if !title.trim().is_empty() {
                let first_artist = artists.lines().next().unwrap_or("").trim().to_string();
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
        "stopped" => json!({ "action": "stop" }),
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

    let endpoint = format!("{}/event", server_url);
    let _ = ureq::post(&endpoint)
        .set("Authorization", &format!("Bearer {}", token))
        .timeout(Duration::from_secs(8))
        .send_json(payload);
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

// --- MODO APP PRINCIPAL (doble clic en CornetaSpotify.exe) ---
fn run_app() {
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    println!("================================================================");
    println!("  CornetaSpotify - Bocinas reales de Spotify para CornetaJBL");
    println!("================================================================");
    println!();

    let librespot_bin = exe_dir.join("librespot.exe");
    if !librespot_bin.exists() {
        println!("[ERROR] Falta 'librespot.exe' en la misma carpeta que CornetaSpotify.exe.");
        println!("        Asegurate de extraer TODO el .zip antes de abrirlo.");
        pause_exit();
        return;
    }

    let cfg_path = exe_dir.join("config.json");
    let mut cfg = load_config(&cfg_path);

    // Si es la primera vez (sin amigos), lanzar asistente rapido directo
    if cfg.friends.is_empty() {
        println!("  Primera vez! Vamos a conectar tu corneta en menos de 1 minuto.");
        if quick_add_friend(&exe_dir, &librespot_bin, &mut cfg) {
            save_config(&cfg_path, &cfg);
            while cfg.friends.len() < 6 {
                let ans = prompt("  Quieres agregar otro amigo ahora? (s/N): ");
                if is_yes(&ans) {
                    if quick_add_friend(&exe_dir, &librespot_bin, &mut cfg) {
                        save_config(&cfg_path, &cfg);
                    }
                } else {
                    break;
                }
            }
            start_all_speakers(&exe_dir, &librespot_bin, &cfg);
            pause_exit();
            return;
        }
    } else {
        println!(
            "  Listo! {} corneta(s) guardada(s).",
            cfg.friends.len()
        );
        println!("  [Enter] Encender todas ahora   |   [M] Menu (agregar/editar amigos)");
        let choice = prompt("  Elige (Enter = encender): ");
        if choice.is_empty() {
            start_all_speakers(&exe_dir, &librespot_bin, &cfg);
            pause_exit();
            return;
        }
    }

    // Menu de administracion
    loop {
        println!();
        println!("----------------------------------------------------------------");
        println!("  Servidor Minecraft: {}", cfg.server_url);
        if cfg.friends.is_empty() {
            println!("  (Sin cornetas guardadas todavia)");
        } else {
            for f in &cfg.friends {
                let linked = is_friend_cached(&exe_dir, f.id);
                println!(
                    "  [{}] {:<24} | {}",
                    f.id,
                    f.name,
                    if linked {
                        "Spotify OK"
                    } else {
                        "Falta iniciar sesion"
                    }
                );
            }
        }
        println!("----------------------------------------------------------------");
        println!("  1) Encender TODAS las cornetas");
        println!("  2) Agregar / actualizar amigo (1-6)");
        println!("  3) Re-vincular sesion Spotify de un amigo");
        println!("  4) Borrar un amigo");
        println!("  5) Cambiar URL de MCServerHost");
        println!("  0) Salir");
        println!();

        let opt = prompt("Elige una opcion: ");
        match opt.as_str() {
            "1" => {
                start_all_speakers(&exe_dir, &librespot_bin, &cfg);
            }
            "2" => {
                if quick_add_friend(&exe_dir, &librespot_bin, &mut cfg) {
                    save_config(&cfg_path, &cfg);
                }
            }
            "3" => {
                let raw_id = prompt("Numero del amigo (1-6): ");
                if let Ok(id) = raw_id.parse::<u8>() {
                    if let Some(friend) = cfg.friends.iter().find(|f| f.id == id).cloned() {
                        let cache_dir = friend_cache_dir(&exe_dir, id);
                        let _ = fs::remove_file(cache_dir.join("credentials.json"));
                        link_spotify_oauth(&exe_dir, &librespot_bin, &cfg.server_url, &friend);
                    } else {
                        println!("[AVISO] No existe ningun amigo con numero {}.", id);
                    }
                }
            }
            "4" => {
                let raw_id = prompt("Numero del amigo a borrar (1-6): ");
                if let Ok(id) = raw_id.parse::<u8>() {
                    let before = cfg.friends.len();
                    cfg.friends.retain(|f| f.id != id);
                    if cfg.friends.len() < before {
                        let _ = fs::remove_dir_all(friend_cache_dir(&exe_dir, id));
                        save_config(&cfg_path, &cfg);
                        println!("[OK] Amigo {} eliminado.", id);
                    } else {
                        println!("[AVISO] No existe ningun amigo con numero {}.", id);
                    }
                }
            }
            "5" => {
                println!("URL actual: {}", cfg.server_url);
                let next = prompt("Nueva URL (Enter para cancelar): ");
                let cleaned = next.trim().trim_end_matches('/').to_string();
                if !cleaned.is_empty() {
                    cfg.server_url = cleaned;
                    save_config(&cfg_path, &cfg);
                    println!("[OK] URL actualizada.");
                }
            }
            "0" => break,
            _ => println!("[AVISO] Opcion no valida."),
        }
    }
}

fn quick_add_friend(exe_dir: &Path, librespot_bin: &Path, cfg: &mut AppConfig) -> bool {
    println!();
    println!("=== Agregar corneta de Spotify ===");

    let mut token = String::new();
    let mut detected_name = String::new();

    if let Some(clip) = read_windows_clipboard() {
        if looks_like_token(&clip) {
            println!("  [AUTO] Detecte un token en tu portapapeles!");
            match check_token(&cfg.server_url, &clip) {
                TokenCheck::Ok { device, linked } => {
                    println!("  [OK] Corneta en Minecraft: \"{}\"", device);
                    if !linked {
                        println!("  [AVISO] Recuerda ejecutar /corneta spotify token mirando tu JBL Fija o llevando tu Bluetooth.");
                    }
                    let ans = prompt("  Usar este token? (Enter = SI, n = otro): ");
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
        let entered = prompt("  Pega el TOKEN (o copialo y pulsa Enter): ");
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
            return false;
        }

        match check_token(&cfg.server_url, &token) {
            TokenCheck::Ok { device, linked } => {
                detected_name = device;
                if !linked {
                    println!("  [AVISO] Aun no vinculaste una corneta en Minecraft. Haz /corneta spotify vincular.");
                }
            }
            TokenCheck::Invalid => {
                println!("[ERROR] Ese token no es valido en {}.", cfg.server_url);
                return false;
            }
            TokenCheck::Offline => {
                println!("[AVISO] No pude validar el token ahorita (MCServerHost no respondio), lo guardare igual.");
            }
        }
    }

    let id = if let Some(existing) = cfg.friends.iter().find(|f| f.token == token) {
        existing.id
    } else {
        match (1u8..=6u8).find(|candidate| !cfg.friends.iter().any(|f| f.id == *candidate)) {
            Some(free_id) => free_id,
            None => {
                println!("[AVISO] Ya tienes los 6 amigos llenos. Borra uno primero.");
                return false;
            }
        }
    };

    let default_name = if !detected_name.is_empty() {
        detected_name
    } else {
        format!("Corneta Amigo {}", id)
    };
    let name_prompt = format!("  Nombre en Spotify [Enter = \"{}\"]: ", default_name);
    let entered_name = prompt(&name_prompt);
    let final_name = if entered_name.is_empty() {
        default_name
    } else {
        entered_name
    };

    let friend = FriendConfig {
        id,
        name: final_name,
        token,
    };

    cfg.friends.retain(|f| f.id != id);
    cfg.friends.push(friend.clone());
    cfg.friends.sort_by_key(|f| f.id);

    link_spotify_oauth(exe_dir, librespot_bin, &cfg.server_url, &friend);
    true
}

fn link_spotify_oauth(exe_dir: &Path, librespot_bin: &Path, server_url: &str, friend: &FriendConfig) -> bool {
    let cache_dir = friend_cache_dir(exe_dir, friend.id);
    let _ = fs::create_dir_all(&cache_dir);
    let rel_cache = format!("cache/amigo{}", friend.id);

    println!();
    println!("================================================================");
    println!("  Iniciando sesion Spotify Premium -> \"{}\"", friend.name);
    println!("  (Se abrira tu navegador automaticamente; inicia sesion y acepta)");
    println!("================================================================");

    let mut child = match spawn_librespot(exe_dir, librespot_bin, server_url, friend, &rel_cache, true) {
        Ok(c) => c,
        Err(e) => {
            println!("[ERROR] No se pudo iniciar librespot.exe: {}", e);
            return false;
        }
    };

    let opened_urls = Arc::new(Mutex::new(HashSet::<String>::new()));
    let creds_file = cache_dir.join("credentials.json");

    if let Some(stdout) = child.stdout.take() {
        let opened = Arc::clone(&opened_urls);
        thread::spawn(move || watch_oauth_stream(stdout, opened));
    }
    if let Some(stderr) = child.stderr.take() {
        let opened = Arc::clone(&opened_urls);
        thread::spawn(move || watch_oauth_stream(stderr, opened));
    }

    let mut success = false;
    loop {
        if creds_file.exists() && fs::metadata(&creds_file).map(|m| m.len() > 10).unwrap_or(false) {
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
        println!("  [LISTO] Spotify conectado para \"{}\"!", friend.name);
    } else {
        println!();
        println!("  [AVISO] No se completo el inicio de sesion para \"{}\".", friend.name);
    }
    success
}

fn start_all_speakers(exe_dir: &Path, librespot_bin: &Path, cfg: &AppConfig) {
    if cfg.friends.is_empty() {
        println!("[AVISO] No hay cornetas configuradas.");
        return;
    }

    println!();
    let status_url = format!("{}/status", cfg.server_url.trim_end_matches('/'));
    if ureq::get(&status_url).timeout(Duration::from_secs(5)).call().is_ok() {
        println!("[OK] Conectado a MCServerHost ({}).", cfg.server_url);
    } else {
        println!("[AVISO] MCServerHost no respondio en {} (revisa si el server esta prendido).", status_url);
    }

    let mut children: Vec<(String, Child)> = Vec::new();
    for friend in &cfg.friends {
        if !is_friend_cached(exe_dir, friend.id) {
            println!("[SALTO] \"{}\" aun no ha iniciado sesion en Spotify (usa Menu -> 3).", friend.name);
            continue;
        }
        let rel_cache = format!("cache/amigo{}", friend.id);
        match spawn_librespot(exe_dir, librespot_bin, &cfg.server_url, friend, &rel_cache, false) {
            Ok(mut child) => {
                let opened = Arc::new(Mutex::new(HashSet::<String>::new()));
                let tag = friend.name.clone();
                if let Some(stdout) = child.stdout.take() {
                    let o = Arc::clone(&opened);
                    let t = tag.clone();
                    thread::spawn(move || watch_runtime_stream(stdout, o, t));
                }
                if let Some(stderr) = child.stderr.take() {
                    let o = Arc::clone(&opened);
                    let t = tag.clone();
                    thread::spawn(move || watch_runtime_stream(stderr, o, t));
                }
                println!("[OK] Corneta encendida: \"{}\"", friend.name);
                children.push((friend.name.clone(), child));
            }
            Err(e) => {
                println!("[ERROR] No pude encender \"{}\": {}", friend.name, e);
            }
        }
    }

    if children.is_empty() {
        println!("[AVISO] No se encendio ninguna corneta.");
        return;
    }

    println!();
    println!("================================================================");
    println!("  LISTO! {} corneta(s) activa(s) en Spotify.", children.len());
    println!("  Abre Spotify -> Dispositivos -> elige tu corneta.");
    println!("  Cierra esta ventana (o pulsa Ctrl+C) para apagarlas.");
    println!("================================================================");
    println!();

    loop {
        thread::sleep(Duration::from_secs(3));
        let mut alive = 0usize;
        for (name, child) in &mut children {
            match child.try_wait() {
                Ok(None) => alive += 1,
                Ok(Some(code)) => {
                    println!("[ALERTA] \"{}\" se detuvo ({}).", name, code);
                }
                Err(_) => {}
            }
        }
        if alive == 0 {
            break;
        }
    }

    for (_, child) in &mut children {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn spawn_librespot(
    exe_dir: &Path,
    librespot_bin: &Path,
    server_url: &str,
    friend: &FriendConfig,
    rel_cache: &str,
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
        &friend.name,
        "--device-type",
        "speaker",
        "--backend",
        "null",
        "--bitrate",
        "96",
        "--disable-discovery",
        "--cache",
        rel_cache,
        "--onevent",
        &onevent_cmd,
    ]);
    if enable_oauth {
        // Sin --oauth-port 0: librespot usa su puerto local por defecto (5588)
        // para atrapar automaticamente la redireccion de Spotify en el navegador.
        cmd.arg("--enable-oauth");
    }

    cmd.env("PATH", path_val)
        .env("CORNETA_MODE", "event")
        .env("CORNETA_SERVER_URL", server_url.trim_end_matches('/'))
        .env("CORNETA_TOKEN", &friend.token)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

fn watch_oauth_stream<R: io::Read>(stream: R, opened: Arc<Mutex<HashSet<String>>>) {
    let reader = BufReader::new(stream);
    for line in reader.lines().map_while(Result::ok) {
        if let Some(url) = find_oauth_url(&line) {
            let should_open = opened.lock().map(|mut s| s.insert(url.clone())).unwrap_or(false);
            if should_open {
                println!("  [OK] Abriendo Spotify en tu navegador...");
                println!("       (Si no se abrio, entra a: {})", url);
                open_url_in_browser(&url);
            }
        } else {
            let low = line.to_lowercase();
            if low.contains("authenticated")
                || low.contains("error")
                || low.contains("failed")
                || low.contains("warn")
                || low.contains("5588")
                || low.contains("oauth")
            {
                println!("  {}", line);
            }
        }
    }
}

fn watch_runtime_stream<R: io::Read>(stream: R, opened: Arc<Mutex<HashSet<String>>>, tag: String) {
    let reader = BufReader::new(stream);
    for line in reader.lines().map_while(Result::ok) {
        if let Some(url) = find_oauth_url(&line) {
            let should_open = opened.lock().map(|mut s| s.insert(url.clone())).unwrap_or(false);
            if should_open {
                println!("[{}] Spotify pidio iniciar sesion de nuevo. Abriendo navegador...", tag);
                open_url_in_browser(&url);
            }
        } else if line.contains("Loading <") || line.contains("Authenticated") || line.contains("ERROR") || line.contains("WARN") {
            println!("[{}] {}", tag, line);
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

fn friend_cache_dir(exe_dir: &Path, id: u8) -> PathBuf {
    exe_dir.join("cache").join(format!("amigo{}", id))
}

fn is_friend_cached(exe_dir: &Path, id: u8) -> bool {
    let p = friend_cache_dir(exe_dir, id).join("credentials.json");
    p.exists() && fs::metadata(p).map(|m| m.len() > 10).unwrap_or(false)
}

fn load_config(path: &Path) -> AppConfig {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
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

fn is_yes(s: &str) -> bool {
    matches!(s.to_lowercase().as_str(), "s" | "si" | "y" | "yes")
}

fn is_no(s: &str) -> bool {
    matches!(s.to_lowercase().as_str(), "n" | "no")
}
