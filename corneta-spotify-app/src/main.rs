use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tungstenite::{connect, Message};

const DEFAULT_SERVER_URL: &str = "http://135.148.171.88:10445";
const SOLOIST_DOWNLOAD_URL: &str =
    "https://soloist-builds.spotifycdn.com/soloist_release_windows_x86_64.zip";
const SPOTIFY_SOLOIST_KEY_URL: &str = "https://developer.spotify.com/dashboard/soloist";
const BOX_INNER_WIDTH: usize = 56;
const MIN_SOLOIST_VERSION: (u32, u32, u32) = (2, 1, 0);
const MIN_SOLOIST_BYTES: u64 = 1_000_000; // ~1 MB mínimo para descartar descargas corruptas

// --- Colores ANSI (tema limpio estilo Spotify) ---
struct Theme {
    enabled: bool,
}

impl Theme {
    fn new(enabled: bool) -> Self {
        Self { enabled }
    }
    fn green(&self, s: &str) -> String {
        self.wrap("\x1b[38;2;30;215;96m", s)
    }
    fn bold_green(&self, s: &str) -> String {
        self.wrap("\x1b[1;38;2;30;215;96m", s)
    }
    fn bold_white(&self, s: &str) -> String {
        self.wrap("\x1b[1;97m", s)
    }
    fn gray(&self, s: &str) -> String {
        self.wrap("\x1b[38;2;160;166;176m", s)
    }
    fn yellow(&self, s: &str) -> String {
        self.wrap("\x1b[38;2;255;209;102m", s)
    }
    fn red(&self, s: &str) -> String {
        self.wrap("\x1b[38;2;255;107;107m", s)
    }
    fn cyan(&self, s: &str) -> String {
        self.wrap("\x1b[38;2;100;210;255m", s)
    }
    fn wrap(&self, code: &str, s: &str) -> String {
        if self.enabled {
            format!("{}{}\x1b[0m", code, s)
        } else {
            s.to_string()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppConfig {
    server_url: String,
    name: String,
    token: String,
    #[serde(default)]
    engine: String, // "soloist" | "librespot"
    #[serde(default)]
    soloist_key_configured: bool,
    #[serde(default)]
    soloist_etag: String,
    #[serde(default)]
    soloist_content_length: u64,
    #[serde(default)]
    soloist_version: String,
}

#[derive(Debug, Clone, Default)]
struct RemoteSoloistMeta {
    etag: String,
    content_length: u64,
    last_modified_unix: Option<u64>,
}

enum PostResult {
    Ok(u16),
    Unauthorized,
    NoSpeakerLinked,
    UnsupportedSeek,
    Offline(String),
}

#[derive(Default)]
struct PlayheadTracker {
    position_ms: u64,
    duration_ms: u64,
    observed_at: Option<Instant>,
    speed: f64,
    last_seek_sent_at: Option<Instant>,
    warned_unsupported_seek: bool,
}

impl PlayheadTracker {
    fn expected_position_ms(&self) -> Option<u64> {
        let obs = self.observed_at?;
        let elapsed = obs.elapsed().as_millis() as f64;
        let delta = if self.speed > 0.0 {
            elapsed * self.speed
        } else {
            0.0
        };
        Some(self.position_ms.saturating_add(delta.round().max(0.0) as u64))
    }

    fn update(&mut self, pos_ms: u64, speed: f64) {
        self.position_ms = pos_ms;
        self.speed = speed;
        self.observed_at = Some(Instant::now());
    }

    fn clear_track(&mut self) {
        self.position_ms = 0;
        self.duration_ms = 0;
        self.observed_at = None;
        self.speed = 0.0;
    }
}

enum TokenCheck {
    Ok { device: String, linked: bool },
    Invalid,
    Offline,
}

#[derive(Clone, PartialEq)]
enum ServerState {
    Checking,
    Online,
    Offline,
}

#[derive(Clone, PartialEq)]
enum SpotifyState {
    Starting,
    WaitingLogin,
    Connected,
    Reconnecting,
}

#[derive(Clone, PartialEq)]
enum MuteState {
    Pending,
    Muted,
    ManualNeeded,
}

struct DashboardState {
    device_name: String,
    server: ServerState,
    spotify: SpotifyState,
    mute: MuteState,
    title: String,
    artist: String,
    playback: String, // "playing" | "paused" | "stopped" | "idle"
    volume: Option<i32>,
    position_ms: u64,
    duration_ms: u64,
    recent: VecDeque<String>,
    notice: Option<String>,
    net_status: Option<String>,
    firewall_needed: bool,
    spotify_desktop_installed: bool,
    soloist_version: String,
    theme: Theme,
}

impl DashboardState {
    fn new(device_name: String, soloist_version: String, ansi_enabled: bool) -> Self {
        Self {
            device_name,
            server: ServerState::Checking,
            spotify: SpotifyState::Starting,
            mute: MuteState::Pending,
            title: String::new(),
            artist: String::new(),
            playback: "idle".to_string(),
            volume: None,
            position_ms: 0,
            duration_ms: 0,
            recent: VecDeque::with_capacity(4),
            notice: None,
            net_status: None,
            firewall_needed: false,
            spotify_desktop_installed: find_spotify_desktop_exe().is_some(),
            soloist_version,
            theme: Theme::new(ansi_enabled),
        }
    }

    fn push_event(&mut self, text: String) {
        let stamp = local_hhmm();
        let entry = format!("{}  {}", stamp, text);
        if self.recent.len() >= 4 {
            self.recent.pop_front();
        }
        self.recent.push_back(entry);
    }
}

#[derive(Clone)]
struct AppLogger {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
    verbose: bool,
}

impl AppLogger {
    fn new(exe_dir: &Path, verbose: bool) -> Self {
        let path = exe_dir.join("corneta.log");
        // Rotar si supera ~1 MB para no acumular basura
        if let Ok(meta) = fs::metadata(&path) {
            if meta.len() > 1_048_576 {
                let _ = fs::remove_file(&path);
            }
        }
        let logger = Self {
            path,
            lock: Arc::new(Mutex::new(())),
            verbose,
        };
        logger.log("===== Inicio de CornetaSpotify =====");
        logger
    }

    fn log(&self, line: &str) {
        let cleaned = line.trim_end_matches(&['\r', '\n'][..]);
        if cleaned.is_empty() {
            return;
        }
        if let Ok(_guard) = self.lock.lock() {
            if let Ok(mut f) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            {
                let _ = writeln!(f, "[{}] {}", local_hhmmss(), cleaned);
            }
        }
        if self.verbose {
            eprintln!("{}", cleaned);
        }
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|a| a == "--event") || env::var("CORNETA_MODE").as_deref() == Ok("event") {
        run_event_sender();
        return;
    }

    let force_reset = args.iter().any(|a| a == "--reset");
    let force_update = args.iter().any(|a| a == "--update");
    let verbose = args.iter().any(|a| a == "--verbose");
    let no_mute = args.iter().any(|a| a == "--no-mute");
    run_app(force_reset, force_update, verbose, no_mute);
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

fn post_event(
    server_url: &str,
    token: &str,
    payload: Value,
    logger: Option<&AppLogger>,
) -> PostResult {
    let endpoint = format!("{}/event", server_url.trim_end_matches('/'));
    let act = payload
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("event")
        .to_string();
    let is_seek = act == "seek";
    match ureq::post(&endpoint)
        .set("Authorization", &format!("Bearer {}", token))
        .timeout(Duration::from_secs(8))
        .send_json(payload)
    {
        Ok(r) => {
            let status = r.status();
            if let Some(log) = logger {
                log.log(&format!("EVENTO {} -> HTTP {}", act, status));
            }
            PostResult::Ok(status)
        }
        Err(ureq::Error::Status(400, _)) if is_seek => {
            if let Some(log) = logger {
                log.log("EVENTO seek -> HTTP 400 (el plugin del servidor necesita actualizarse para seek)");
            }
            PostResult::UnsupportedSeek
        }
        Err(ureq::Error::Status(401, _)) => {
            if let Some(log) = logger {
                log.log(&format!("EVENTO {} -> HTTP 401 (token inválido o revocado)", act));
            }
            PostResult::Unauthorized
        }
        Err(ureq::Error::Status(409, _)) => {
            if let Some(log) = logger {
                log.log(&format!("EVENTO {} -> HTTP 409 (sin corneta vinculada)", act));
            }
            PostResult::NoSpeakerLinked
        }
        Err(e) => {
            let msg = format!("Error enviando '{}' al servidor: {}", act, e);
            if let Some(log) = logger {
                log.log(&msg);
            }
            PostResult::Offline(msg)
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

struct StdinHub {
    rx: Option<mpsc::Receiver<String>>,
}

impl StdinHub {
    fn new() -> Self {
        Self { rx: None }
    }

    fn receiver(&mut self) -> &mpsc::Receiver<String> {
        if self.rx.is_none() {
            let (tx, rx) = mpsc::channel::<String>();
            thread::spawn(move || {
                let mut buf = String::new();
                while io::stdin().read_line(&mut buf).is_ok() {
                    let line = buf.trim().to_string();
                    buf.clear();
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            self.rx = Some(rx);
        }
        self.rx.as_ref().unwrap()
    }

    fn read_line_blocking(&mut self) -> String {
        if let Some(rx) = &self.rx {
            rx.recv().unwrap_or_default()
        } else {
            let mut buf = String::new();
            let _ = io::stdin().read_line(&mut buf);
            buf.trim().to_string()
        }
    }
}

// --- MODO APP PRINCIPAL (1 corneta por PC) ---
fn run_app(force_reset: bool, force_update: bool, verbose: bool, no_mute: bool) {
    let ansi_enabled = init_console_ui("CornetaSpotify • CornetaJBL");
    let theme = Theme::new(ansi_enabled);
    let mut stdin_hub = StdinHub::new();

    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    // Aviso claro si el usuario abrió el .exe directamente desde dentro del .zip sin extraerlo
    if looks_like_running_from_zip_temp(&exe_dir) {
        print_header(
            &theme,
            ansi_enabled,
            "¡Primero extrae la carpeta del ZIP!",
            "Windows abrió este programa desde una carpeta temporal",
        );
        println!(
            "  {} Cierra esta ventana.",
            theme.bold_green("1.")
        );
        println!(
            "  {} Haz clic derecho en {} -> {}.",
            theme.bold_green("2."),
            theme.bold_white("CornetaSpotify-Windows.zip"),
            theme.bold_white("Extraer todo...")
        );
        println!(
            "  {} Abre {} desde la carpeta extraída.",
            theme.bold_green("3."),
            theme.bold_white("CornetaSpotify.exe")
        );
        pause_exit(&theme, &mut stdin_hub);
        return;
    }

    // Evitar 2 instancias abiertas a la vez (sin afectar al modo --event)
    let _instance_guard = match acquire_single_instance_guard() {
        Some(g) => g,
        None => {
            print_header(
                &theme,
                ansi_enabled,
                "CornetaSpotify ya está abierto",
                "Revisa tu barra de tareas o las ventanas abiertas",
            );
            println!(
                "  {}",
                theme.gray("Solo puede haber una ventana de CornetaSpotify abierta por PC.")
            );
            pause_exit(&theme, &mut stdin_hub);
            return;
        }
    };

    let logger = AppLogger::new(&exe_dir, verbose);
    let cfg_path = exe_dir.join("config.json");
    let cache_dir = exe_dir.join("cache");
    let soloist_data_dir = exe_dir.join("soloist_data");

    // Limpiar sobras de actualizaciones anteriores y mover soloist.exe si quedó en subcarpeta
    cleanup_leftover_files(&exe_dir, &logger);
    rescue_misplaced_soloist(&exe_dir, &logger);

    if force_reset {
        stop_local_soloist_processes(&exe_dir, &logger);
        let _ = fs::remove_file(&cfg_path);
        let _ = fs::remove_dir_all(&cache_dir);
        let _ = fs::remove_dir_all(&soloist_data_dir);
        logger.log("Configuración reiniciada con --reset.");
    }

    let soloist_bin = exe_dir.join("soloist.exe");
    let librespot_bin = exe_dir.join("librespot.exe");

    // Paso 1: Configuración inicial de la corneta de Minecraft
    let mut cfg = match load_config(&cfg_path) {
        Some(c) => c,
        None => match setup_wizard(&cfg_path, &theme, &logger, ansi_enabled, &mut stdin_hub) {
            Some(c) => c,
            None => {
                pause_exit(&theme, &mut stdin_hub);
                return;
            }
        },
    };

    // Paso 2: Asegurar motor oficial soloist.exe (descarga o auto-actualización si está viejo/corrupto)
    let use_soloist = ensure_soloist_up_to_date(
        &exe_dir,
        &soloist_bin,
        &cfg_path,
        &mut cfg,
        force_update,
        &theme,
        &logger,
        ansi_enabled,
    );

    let use_soloist = if use_soloist {
        true
    } else if librespot_bin.exists() && cfg.engine != "soloist" {
        print_header(
            &theme,
            ansi_enabled,
            "Usando modo de respaldo",
            "No se pudo bajar Spotify Soloist ahora mismo",
        );
        println!(
            "  {}",
            theme.gray("Se usará librespot.exe temporalmente para cuentas antiguas.")
        );
        println!();
        thread::sleep(Duration::from_secs(2));
        false
    } else {
        show_soloist_manual_help(&theme, ansi_enabled, &mut stdin_hub);
        pause_exit(&theme, &mut stdin_hub);
        return;
    };

    if use_soloist {
        cfg.engine = "soloist".to_string();
        save_config(&cfg_path, &cfg);

        // Paso 3: Configurar API Key oficial de Spotify Soloist (solo 1 vez)
        let api_key_file = soloist_data_dir.join("credentials").join("api_key");
        if has_file_content(&api_key_file) {
            if !cfg.soloist_key_configured {
                cfg.soloist_key_configured = true;
                save_config(&cfg_path, &cfg);
                logger.log("API Key existente detectada en soloist_data/credentials/api_key; omitiendo Paso 3.");
            }
        } else if !setup_soloist_api_key(
            &exe_dir,
            &soloist_bin,
            &soloist_data_dir,
            &cfg.token,
            &theme,
            &logger,
            ansi_enabled,
            &mut stdin_hub,
        ) {
            pause_exit(&theme, &mut stdin_hub);
            return;
        } else {
            cfg.soloist_key_configured = true;
            save_config(&cfg_path, &cfg);
        }

        // Ejecutar dashboard en vivo con auto-mute y auto-recuperación de soloist.exe
        let mut quick_crashes: u32 = 0;
        loop {
            // Limpiar cualquier soloist.exe colgado en esta carpeta antes de arrancar
            stop_local_soloist_processes(&exe_dir, &logger);

            let outcome = run_soloist_speaker(
                &exe_dir,
                &soloist_bin,
                &soloist_data_dir,
                &cfg,
                &logger,
                ansi_enabled,
                no_mute,
                &mut stdin_hub,
            );
            match outcome {
                SoloistExit::Normal => break,
                SoloistExit::TokenRevoked => {
                    print_header(
                        &theme,
                        ansi_enabled,
                        "Tu token de Minecraft cambió",
                        "Necesitamos copiar tu token nuevo (tu Spotify sigue intacto)",
                    );
                    let _ = fs::remove_file(&cfg_path);
                    match setup_wizard(&cfg_path, &theme, &logger, ansi_enabled, &mut stdin_hub) {
                        Some(new_cfg) => {
                            cfg.token = new_cfg.token;
                            cfg.name = new_cfg.name;
                            cfg.engine = "soloist".to_string();
                            cfg.soloist_key_configured =
                                has_file_content(&soloist_data_dir.join("credentials").join("api_key"));
                            save_config(&cfg_path, &cfg);
                            quick_crashes = 0;
                            continue;
                        }
                        None => break,
                    }
                }
                SoloistExit::MissingBinary => {
                    logger.log("soloist.exe desapareció (posible antivirus); intentando reinstalar.");
                    if !ensure_soloist_up_to_date(
                        &exe_dir,
                        &soloist_bin,
                        &cfg_path,
                        &mut cfg,
                        true,
                        &theme,
                        &logger,
                        ansi_enabled,
                    ) {
                        print_header(
                            &theme,
                            ansi_enabled,
                            "No se encontró soloist.exe",
                            "Es posible que tu antivirus lo haya puesto en cuarentena",
                        );
                        println!(
                            "  {}",
                            theme.gray("Permite soloist.exe en Seguridad de Windows y vuelve a abrir.")
                        );
                        break;
                    }
                    quick_crashes += 1;
                    if quick_crashes >= 2 {
                        break;
                    }
                }
                SoloistExit::MaybeInvalidKey => {
                    print_header(
                        &theme,
                        ansi_enabled,
                        "Parece que tu clave de Spotify no es válida",
                        "Vamos a actualizarla en un segundo",
                    );
                    let ans = prompt_with_hub(
                        &mut stdin_hub,
                        &format!(
                            "  {} ",
                            theme.bold_white("¿Abrir Spotify para copiar una clave nueva? (Enter = Sí, n = Salir):")
                        ),
                    );
                    if is_no(&ans) {
                        break;
                    }
                    if setup_soloist_api_key(
                        &exe_dir,
                        &soloist_bin,
                        &soloist_data_dir,
                        &cfg.token,
                        &theme,
                        &logger,
                        ansi_enabled,
                        &mut stdin_hub,
                    ) {
                        cfg.soloist_key_configured = true;
                        save_config(&cfg_path, &cfg);
                        quick_crashes = 0;
                        continue;
                    }
                    break;
                }
                SoloistExit::Crashed { ran_secs } => {
                    if ran_secs >= 30 {
                        quick_crashes = 0;
                    } else {
                        quick_crashes += 1;
                    }
                    if quick_crashes >= 3 {
                        print_header(
                            &theme,
                            ansi_enabled,
                            "Spotify Soloist se cerró varias veces",
                            "Intentando actualizar soloist.exe automáticamente",
                        );
                        if ensure_soloist_up_to_date(
                            &exe_dir,
                            &soloist_bin,
                            &cfg_path,
                            &mut cfg,
                            true,
                            &theme,
                            &logger,
                            ansi_enabled,
                        ) && quick_crashes == 3
                        {
                            continue;
                        }
                        println!(
                            "  {}",
                            theme.gray("Revisa corneta.log para ver el detalle técnico.")
                        );
                        break;
                    }
                    logger.log(&format!(
                        "soloist.exe se cerró inesperadamente ({}s); reiniciando ({}/3)...",
                        ran_secs, quick_crashes
                    ));
                    thread::sleep(Duration::from_secs(3));
                    continue;
                }
            }
        }
    } else {
        if !has_credentials(&cache_dir) {
            if !link_spotify_oauth(
                &exe_dir,
                &librespot_bin,
                &cache_dir,
                &cfg,
                &theme,
                &logger,
                ansi_enabled,
            ) {
                pause_exit(&theme, &mut stdin_hub);
                return;
            }
        }
        run_librespot_speaker(&exe_dir, &librespot_bin, &cfg, &theme, &logger, ansi_enabled);
    }

    pause_exit(&theme, &mut stdin_hub);
}

// --- PASO 1: ASISTENTE AUTOMÁTICO DEL TOKEN DE MINECRAFT ---
fn setup_wizard(
    cfg_path: &Path,
    theme: &Theme,
    logger: &AppLogger,
    ansi_enabled: bool,
    stdin_hub: &mut StdinHub,
) -> Option<AppConfig> {
    let server_url = DEFAULT_SERVER_URL.to_string();

    print_header(
        theme,
        ansi_enabled,
        "Paso 1 de 3 • Conecta tu corneta de Minecraft",
        "Solo se hace una vez y queda guardado para siempre",
    );

    // 1. Si ya hay un token válido en el portapapeles, usarlo automáticamente
    if let Some(clip) = read_clipboard() {
        if looks_like_token(&clip) {
            println!("  {}", theme.cyan("Detecté un token copiado en tu portapapeles, comprobando..."));
            match check_token(&server_url, &clip) {
                TokenCheck::Ok { device, linked } => {
                    println!(
                        "  {} {}",
                        theme.bold_green("✓"),
                        theme.bold_white(&format!("¡Listo! Corneta detectada: \"{}\"", device))
                    );
                    if !linked {
                        println!(
                            "  {}",
                            theme.yellow("  Nota: recuerda mirar tu JBL o llevar tu Bluetooth en el juego.")
                        );
                    }
                    let cfg = AppConfig {
                        server_url,
                        name: device,
                        token: clip,
                        engine: String::new(),
                        soloist_key_configured: false,
                        soloist_etag: String::new(),
                        soloist_content_length: 0,
                        soloist_version: String::new(),
                    };
                    save_config(cfg_path, &cfg);
                    logger.log("Token detectado automáticamente al iniciar.");
                    thread::sleep(Duration::from_millis(1200));
                    return Some(cfg);
                }
                TokenCheck::Offline => {
                    println!(
                        "  {}",
                        theme.yellow("El servidor de Minecraft no respondió aún, guardaré este token.")
                    );
                    let cfg = AppConfig {
                        server_url,
                        name: "Mi Corneta Uneflix".to_string(),
                        token: clip,
                        engine: String::new(),
                        soloist_key_configured: false,
                        soloist_etag: String::new(),
                        soloist_content_length: 0,
                        soloist_version: String::new(),
                    };
                    save_config(cfg_path, &cfg);
                    thread::sleep(Duration::from_millis(1200));
                    return Some(cfg);
                }
                TokenCheck::Invalid => {
                    logger.log("El texto inicial del portapapeles parecía token pero no era válido.");
                }
            }
        }
    }

    // 2. Vigilar el portapapeles en vivo hasta que el usuario haga clic en Minecraft
    println!("  {}", theme.bold_white("Haz esto dentro de Minecraft:"));
    println!();
    println!(
        "    {} {}",
        theme.bold_green("1."),
        "Mira tu JBL Fija o lleva tu Cornetica Bluetooth"
    );
    println!(
        "    {} Escribe {}",
        theme.bold_green("2."),
        theme.bold_white("/corneta spotify token")
    );
    println!(
        "    {} {}",
        theme.bold_green("3."),
        "Haz clic en el token que aparece en el chat para copiarlo"
    );
    println!();
    println!(
        "  {}",
        theme.gray("No necesitas pegarlo aquí: en cuanto lo copies lo detectaré solo.")
    );
    println!(
        "  {}",
        theme.gray("(También puedes pegarlo y pulsar Enter si prefieres.)")
    );
    println!();

    let rx = stdin_hub.receiver();
    let initial_clip = read_clipboard().unwrap_or_default();
    let mut last_seen = initial_clip;
    let spinner = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
    let mut tick: usize = 0;

    loop {
        let mut candidate: Option<String> = None;

        if let Ok(typed) = rx.try_recv() {
            let clean = typed.split_whitespace().collect::<String>();
            if !clean.is_empty() {
                candidate = Some(clean);
            }
        } else if let Some(clip) = read_clipboard() {
            if clip != last_seen {
                last_seen = clip.clone();
                let clean = clip.split_whitespace().collect::<String>();
                if looks_like_token(&clean) {
                    candidate = Some(clean);
                }
            }
        }

        if let Some(tok) = candidate {
            clear_current_line(ansi_enabled);
            println!("  {}", theme.cyan("Comprobando token con el servidor..."));
            match check_token(&server_url, &tok) {
                TokenCheck::Ok { device, linked } => {
                    println!(
                        "  {} {}",
                        theme.bold_green("✓"),
                        theme.bold_white(&format!("¡Conectado! Tu corneta es \"{}\"", device))
                    );
                    if !linked {
                        println!(
                            "  {}",
                            theme.yellow("  Nota: recuerda usar /corneta spotify vincular en el juego.")
                        );
                    }
                    let cfg = AppConfig {
                        server_url,
                        name: device,
                        token: tok,
                        engine: String::new(),
                        soloist_key_configured: false,
                        soloist_etag: String::new(),
                        soloist_content_length: 0,
                        soloist_version: String::new(),
                    };
                    save_config(cfg_path, &cfg);
                    logger.log("Token configurado correctamente.");
                    thread::sleep(Duration::from_millis(1200));
                    return Some(cfg);
                }
                TokenCheck::Offline => {
                    println!(
                        "  {} {}",
                        theme.yellow("!"),
                        "El servidor de Minecraft no respondió ahora, guardaré tu token igual."
                    );
                    let cfg = AppConfig {
                        server_url,
                        name: "Mi Corneta Uneflix".to_string(),
                        token: tok,
                        engine: String::new(),
                        soloist_key_configured: false,
                        soloist_etag: String::new(),
                        soloist_content_length: 0,
                        soloist_version: String::new(),
                    };
                    save_config(cfg_path, &cfg);
                    thread::sleep(Duration::from_millis(1200));
                    return Some(cfg);
                }
                TokenCheck::Invalid => {
                    println!(
                        "  {} {}",
                        theme.red("✗"),
                        "Ese texto no es un token válido. Copia de nuevo el de /corneta spotify token."
                    );
                    println!();
                }
            }
        } else {
            if ansi_enabled {
                print!(
                    "\r  {} {} ",
                    theme.green(&spinner[tick % spinner.len()].to_string()),
                    theme.gray("Esperando que copies tu token en Minecraft...")
                );
                let _ = io::stdout().flush();
            } else if tick == 0 {
                println!("  Esperando que copies tu token en Minecraft...");
            }
            tick = tick.wrapping_add(1);
        }

        thread::sleep(Duration::from_millis(450));
    }
}

// --- PASO 2: AUTO-VERIFICACIÓN, AUTO-ACTUALIZACIÓN Y DESCARGA ATÓMICA DE SOLOIST.EXE ---
#[allow(clippy::too_many_arguments)]
fn ensure_soloist_up_to_date(
    exe_dir: &Path,
    soloist_bin: &Path,
    cfg_path: &Path,
    cfg: &mut AppConfig,
    force_update: bool,
    theme: &Theme,
    logger: &AppLogger,
    ansi_enabled: bool,
) -> bool {
    // 1. Verificar si existe localmente y si corre bien
    let local_valid = soloist_bin.exists()
        && fs::metadata(soloist_bin)
            .map(|m| m.len() >= MIN_SOLOIST_BYTES)
            .unwrap_or(false);
    let local_ver_str = if local_valid {
        probe_soloist_version(soloist_bin, logger)
    } else {
        None
    };
    let local_ver_tuple = local_ver_str.as_deref().and_then(parse_soloist_semver);
    let too_old = local_ver_tuple
        .map(|v| v < MIN_SOLOIST_VERSION)
        .unwrap_or(local_valid); // Si existe pero no responde --version, está roto o muy viejo

    // 2. Consultar metadatos en Spotify CDN (HEAD rápido, 0 bytes descargados)
    let remote = fetch_remote_soloist_meta(logger);

    let (need_download, reason) = if !local_valid {
        (true, "Descargando componente oficial de Spotify (solo 1 vez)")
    } else if force_update {
        (true, "Actualizando Spotify Soloist a la versión más reciente")
    } else if local_ver_str.is_none() {
        (true, "Reparando soloist.exe (el archivo actual estaba dañado)")
    } else if too_old {
        (
            true,
            "Tu versión de soloist.exe es antigua — actualizando automáticamente",
        )
    } else if let Some(ref rem) = remote {
        if !cfg.soloist_etag.is_empty() && !rem.etag.is_empty() {
            if rem.etag != cfg.soloist_etag {
                (
                    true,
                    "¡Hay una versión nueva de Spotify Soloist! Actualizando...",
                )
            } else {
                (false, "")
            }
        } else if cfg.soloist_content_length > 0 && rem.content_length > 0 {
            if rem.content_length != cfg.soloist_content_length {
                (
                    true,
                    "¡Hay una versión nueva de Spotify Soloist! Actualizando...",
                )
            } else {
                (false, "")
            }
        } else {
            // Primera vez que este CornetaSpotify revisa un soloist.exe ya instalado:
            // comparar fecha del CDN contra fecha del archivo local (+1 día de margen).
            let local_mtime = fs::metadata(soloist_bin)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if let Some(rem_ts) = rem.last_modified_unix {
                if local_mtime > 0 && rem_ts > local_mtime.saturating_add(86_400) {
                    (
                        true,
                        "¡Hay una versión nueva de Spotify Soloist! Actualizando...",
                    )
                } else {
                    (false, "")
                }
            } else {
                (false, "")
            }
        }
    } else {
        (false, "")
    };

    if !need_download {
        // Guardar versión y ETag actual para futuras comparaciones
        let mut changed = false;
        if let Some(v) = local_ver_str.as_deref() {
            let short = short_soloist_version(v);
            if cfg.soloist_version != short {
                cfg.soloist_version = short;
                changed = true;
            }
        }
        if let Some(rem) = remote {
            if !rem.etag.is_empty() && cfg.soloist_etag != rem.etag {
                cfg.soloist_etag = rem.etag;
                changed = true;
            }
            if rem.content_length > 0 && cfg.soloist_content_length != rem.content_length {
                cfg.soloist_content_length = rem.content_length;
                changed = true;
            }
        }
        if changed {
            save_config(cfg_path, cfg);
        }
        return true;
    }

    // 3. Descargar, verificar y reemplazar de forma atómica (sin borrar el bueno hasta verificar el nuevo)
    if auto_download_and_replace_soloist(
        exe_dir,
        soloist_bin,
        reason,
        local_valid,
        theme,
        logger,
        ansi_enabled,
    ) {
        if let Some(v) = probe_soloist_version(soloist_bin, logger) {
            cfg.soloist_version = short_soloist_version(&v);
        }
        if let Some(rem) = remote {
            cfg.soloist_etag = rem.etag;
            cfg.soloist_content_length = rem.content_length;
        }
        save_config(cfg_path, cfg);
        return true;
    }

    // Si falló la actualización pero el binario local es válido y compatible (>= 2.1.0), seguir usándolo
    if local_valid && local_ver_str.is_some() && !too_old {
        println!(
            "  {}",
            theme.yellow("Seguiré usando tu versión actual de soloist.exe por ahora.")
        );
        logger.log("Fallo actualizando soloist.exe; se continúa con la versión local válida.");
        thread::sleep(Duration::from_millis(1200));
        return true;
    }

    false
}

fn fetch_remote_soloist_meta(logger: &AppLogger) -> Option<RemoteSoloistMeta> {
    match ureq::head(SOLOIST_DOWNLOAD_URL)
        .timeout(Duration::from_secs(6))
        .call()
    {
        Ok(resp) => {
            let etag = resp
                .header("etag")
                .unwrap_or("")
                .trim()
                .trim_matches('"')
                .to_string();
            let content_length = resp
                .header("content-length")
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0);
            let last_modified_unix = resp
                .header("last-modified")
                .and_then(parse_http_date_unix);
            logger.log(&format!(
                "Check Soloist CDN: etag='{}' size={} lm={:?}",
                etag, content_length, last_modified_unix
            ));
            Some(RemoteSoloistMeta {
                etag,
                content_length,
                last_modified_unix,
            })
        }
        Err(e) => {
            logger.log(&format!("No se pudo consultar actualización de Soloist: {}", e));
            None
        }
    }
}

fn parse_http_date_unix(s: &str) -> Option<u64> {
    // Formato RFC 1123: "Fri, 25 Dec 2026 18:25:07 GMT"
    let parts: Vec<&str> = s.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let day: i64 = parts[1].parse().ok()?;
    let month: i64 = match parts[2].to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[3].parse().ok()?;
    let time_parts: Vec<&str> = parts[4].split(':').collect();
    if time_parts.len() != 3 {
        return None;
    }
    let hour: i64 = time_parts[0].parse().ok()?;
    let min: i64 = time_parts[1].parse().ok()?;
    let sec: i64 = time_parts[2].parse().ok()?;
    if year < 1970 || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3_600 + min * 60 + sec;
    if secs < 0 {
        None
    } else {
        Some(secs as u64)
    }
}

fn probe_soloist_version(soloist_bin: &Path, logger: &AppLogger) -> Option<String> {
    let mut cmd = Command::new(soloist_bin);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_window(&mut cmd);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        logger.log(&format!("soloist.exe --version falló con {}", out.status));
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if line.is_empty() {
        return None;
    }
    logger.log(&format!("Versión local de Soloist: {}", line));
    Some(line)
}

fn parse_soloist_semver(version_line: &str) -> Option<(u32, u32, u32)> {
    // Ej: "soloist 2.1.1.16 build 1798221707 (20261225) ..."
    let token = version_line
        .split_whitespace()
        .find(|tok| tok.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false))?;
    let mut nums = token.split('.').map(|p| p.parse::<u32>().ok());
    let major = nums.next()??;
    let minor = nums.next().flatten().unwrap_or(0);
    let patch = nums.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

fn short_soloist_version(version_line: &str) -> String {
    if let Some((maj, min, pat)) = parse_soloist_semver(version_line) {
        format!("v{}.{}.{}", maj, min, pat)
    } else {
        String::new()
    }
}

fn auto_download_and_replace_soloist(
    exe_dir: &Path,
    soloist_bin: &Path,
    subtitle: &str,
    replacing_existing: bool,
    theme: &Theme,
    logger: &AppLogger,
    ansi_enabled: bool,
) -> bool {
    print_header(
        theme,
        ansi_enabled,
        "Paso 2 de 3 • Preparando Spotify oficial",
        subtitle,
    );
    println!(
        "  {}",
        theme.gray("Tamaño aproximado: 10 MB. Tu sesión y API Key NO se borran.")
    );
    println!();

    // Cerrar cualquier soloist.exe antiguo de esta misma carpeta antes de reemplazar el archivo
    stop_local_soloist_processes(exe_dir, logger);

    let exe_dir_str = exe_dir.to_string_lossy().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference = 'Stop'\n\
         [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12\n\
         $dest = '{dest}'\n\
         $target = Join-Path $dest 'soloist.exe'\n\
         $backup = Join-Path $dest 'soloist.exe.old'\n\
         $zip = Join-Path $env:TEMP ('corneta_soloist_' + [guid]::NewGuid().ToString('N') + '.zip')\n\
         $tmp = Join-Path $env:TEMP ('corneta_soloist_' + [guid]::NewGuid().ToString('N'))\n\
         try {{\n\
           $downloaded = $false\n\
           for ($try = 1; $try -le 2 -and -not $downloaded; $try++) {{\n\
             try {{\n\
               Invoke-WebRequest -Uri '{url}' -OutFile $zip -UseBasicParsing -TimeoutSec 90\n\
               $downloaded = $true\n\
             }} catch {{\n\
               if ($try -eq 2) {{ throw }}\n\
               Start-Sleep -Seconds 2\n\
             }}\n\
           }}\n\
           if ((Get-Item $zip).Length -lt 500000) {{ throw 'El archivo descargado está incompleto.' }}\n\
           Expand-Archive -Path $zip -DestinationPath $tmp -Force\n\
           $exe = Get-ChildItem -Path $tmp -Recurse -Filter 'soloist.exe' | Select-Object -First 1\n\
           if (-not $exe) {{ throw 'No se encontró soloist.exe dentro del archivo.' }}\n\
           if ($exe.Length -lt 1000000) {{ throw 'soloist.exe descargado es inválido o muy pequeño.' }}\n\
           $verOut = & $exe.FullName --version 2>&1\n\
           if ($LASTEXITCODE -ne 0) {{ throw 'El nuevo soloist.exe no pudo ejecutarse.' }}\n\
           if (Test-Path $backup) {{\n\
             Set-ItemProperty -Path $backup -Name IsReadOnly -Value $false -ErrorAction SilentlyContinue\n\
             Remove-Item -Path $backup -Force -ErrorAction SilentlyContinue\n\
           }}\n\
           $hadOld = Test-Path $target\n\
           if ($hadOld) {{\n\
             Set-ItemProperty -Path $target -Name IsReadOnly -Value $false -ErrorAction SilentlyContinue\n\
             Move-Item -Path $target -Destination $backup -Force\n\
           }}\n\
           try {{\n\
             Copy-Item -Path $exe.FullName -Destination $target -Force\n\
             Set-ItemProperty -Path $target -Name IsReadOnly -Value $false -ErrorAction SilentlyContinue\n\
           }} catch {{\n\
             if ($hadOld -and (Test-Path $backup)) {{ Move-Item -Path $backup -Destination $target -Force -ErrorAction SilentlyContinue }}\n\
             throw\n\
           }}\n\
           if (Test-Path $backup) {{ Remove-Item -Path $backup -Force -ErrorAction SilentlyContinue }}\n\
           $lic = Get-ChildItem -Path $tmp -Recurse -Filter 'THIRD_PARTY_LICENSES.txt' | Select-Object -First 1\n\
           if ($lic) {{ Copy-Item -Path $lic.FullName -Destination (Join-Path $dest 'THIRD_PARTY_LICENSES.txt') -Force -ErrorAction SilentlyContinue }}\n\
           $chg = Get-ChildItem -Path $tmp -Recurse -Filter 'CHANGELOG.md' | Select-Object -First 1\n\
           if ($chg) {{ Copy-Item -Path $chg.FullName -Destination (Join-Path $dest 'CHANGELOG.md') -Force -ErrorAction SilentlyContinue }}\n\
         }} finally {{\n\
           if (Test-Path $zip) {{ Remove-Item -Path $zip -Force -ErrorAction SilentlyContinue }}\n\
           if (Test-Path $tmp) {{ Remove-Item -Path $tmp -Recurse -Force -ErrorAction SilentlyContinue }}\n\
         }}",
        dest = exe_dir_str,
        url = SOLOIST_DOWNLOAD_URL
    );

    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_window(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            logger.log(&format!("No se pudo lanzar PowerShell para descargar soloist: {}", e));
            return false;
        }
    };

    let spinner = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
    let mut tick: usize = 0;
    let label = if replacing_existing {
        "Reemplazando versión antigua por la más reciente..."
    } else {
        "Descargando e instalando soloist.exe desde Spotify..."
    };

    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {
                if ansi_enabled {
                    print!(
                        "\r  {} {} ",
                        theme.green(&spinner[tick % spinner.len()].to_string()),
                        theme.cyan(label)
                    );
                    let _ = io::stdout().flush();
                } else if tick == 0 {
                    println!("  {}", label);
                }
                tick = tick.wrapping_add(1);
                thread::sleep(Duration::from_millis(160));
            }
            Err(e) => break Err(e),
        }
    };

    clear_current_line(ansi_enabled);

    if let Some(stderr) = child.stderr.take() {
        let mut s = String::new();
        let _ = io::Read::read_to_string(&mut BufReader::new(stderr), &mut s);
        if !s.trim().is_empty() {
            logger.log(&format!("Soloist update stderr: {}", s.trim()));
        }
    }

    match status {
        Ok(st) if st.success() && soloist_bin.exists() => {
            println!(
                "  {} {}",
                theme.bold_green("✓"),
                theme.bold_white(if replacing_existing {
                    "Spotify Soloist actualizado correctamente."
                } else {
                    "Componente oficial de Spotify instalado."
                })
            );
            logger.log("soloist.exe descargado/actualizado correctamente.");
            thread::sleep(Duration::from_millis(900));
            true
        }
        _ => {
            println!(
                "  {} {}",
                theme.red("✗"),
                "No pude descargar soloist.exe automáticamente (revisa tu internet o antivirus)."
            );
            false
        }
    }
}

fn show_soloist_manual_help(theme: &Theme, ansi_enabled: bool, stdin_hub: &mut StdinHub) {
    print_header(
        theme,
        ansi_enabled,
        "Descarga manual necesaria",
        "Solo tomará 1 minuto la primera vez",
    );
    println!(
        "  {} Descarga el archivo oficial de Spotify:",
        theme.bold_green("1.")
    );
    println!("     {}", theme.cyan(SOLOIST_DOWNLOAD_URL));
    println!(
        "  {} Extrae {} dentro de esta misma carpeta.",
        theme.bold_green("2."),
        theme.bold_white("soloist.exe")
    );
    println!(
        "  {} Vuelve a abrir {}.",
        theme.bold_green("3."),
        theme.bold_white("CornetaSpotify.exe")
    );
    println!();
    let ans = prompt_with_hub(
        stdin_hub,
        "  ¿Abrir la descarga en tu navegador ahora? (Enter = Sí, n = No): ",
    );
    if !is_no(&ans) {
        open_url_in_browser(SOLOIST_DOWNLOAD_URL);
    }
}

// --- PASO 3: AUTO-APERTURA + AUTO-DETECCIÓN DE SOLOIST API KEY ---
#[allow(clippy::too_many_arguments)]
fn setup_soloist_api_key(
    exe_dir: &Path,
    soloist_bin: &Path,
    soloist_data_dir: &Path,
    mc_token: &str,
    theme: &Theme,
    logger: &AppLogger,
    ansi_enabled: bool,
    stdin_hub: &mut StdinHub,
) -> bool {
    let _ = fs::create_dir_all(soloist_data_dir);

    print_header(
        theme,
        ansi_enabled,
        "Paso 3 de 3 • Tu clave personal de Spotify",
        "Se abre la página oficial automáticamente (solo 1 vez)",
    );

    println!(
        "  {} Se abrirá tu navegador en Spotify Developers.",
        theme.bold_green("1.")
    );
    println!(
        "  {} Inicia sesión (pide Spotify Premium solo esta vez).",
        theme.bold_green("2.")
    );
    println!(
        "  {} Crea/genera tu {} y cópiala.",
        theme.bold_green("3."),
        theme.bold_white("Spotify Soloist API Key")
    );
    println!();
    println!(
        "  {}",
        theme.cyan(&format!("Página: {}", SPOTIFY_SOLOIST_KEY_URL))
    );
    println!(
        "  {}",
        theme.gray("En cuanto la copies, la guardaré automáticamente.")
    );
    println!(
        "  {}",
        theme.gray("(También puedes pegarla aquí y pulsar Enter.)")
    );
    println!();

    open_url_in_browser(SPOTIFY_SOLOIST_KEY_URL);
    logger.log("Abierta página oficial de Spotify Soloist API Key.");

    let rx = stdin_hub.receiver();
    // Ignorar lo que ya estaba en el portapapeles (por ejemplo el token de Minecraft del paso 1)
    let mut last_seen = read_clipboard().unwrap_or_default();
    let spinner = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
    let mut tick: usize = 0;

    loop {
        let mut candidate: Option<String> = None;

        if let Ok(typed) = rx.try_recv() {
            let clean = typed.trim().to_string();
            if !clean.is_empty() {
                candidate = Some(clean);
            }
        } else if let Some(clip) = read_clipboard() {
            if clip != last_seen {
                last_seen = clip.clone();
                let clean = clip.trim().to_string();
                if looks_like_soloist_api_key(&clean, mc_token) {
                    candidate = Some(clean);
                }
            }
        }

        if let Some(key) = candidate {
            clear_current_line(ansi_enabled);
            println!("  {}", theme.cyan("Guardando y verificando tu clave de Spotify..."));
            match run_soloist_setup_key(exe_dir, soloist_bin, &key, logger) {
                Ok(()) => {
                    println!(
                        "  {} {}",
                        theme.bold_green("✓"),
                        theme.bold_white("¡Clave guardada! Ya no tendrás que hacer esto otra vez.")
                    );
                    logger.log("Soloist API Key configurada correctamente.");
                    thread::sleep(Duration::from_millis(1200));
                    return true;
                }
                Err(msg) => {
                    println!("  {} {}", theme.red("✗"), msg);
                    println!(
                        "  {}",
                        theme.gray("Copia la clave correcta desde Spotify Developers o pégala abajo.")
                    );
                    println!();
                }
            }
        } else {
            if ansi_enabled {
                print!(
                    "\r  {} {} ",
                    theme.green(&spinner[tick % spinner.len()].to_string()),
                    theme.gray("Esperando que copies tu API Key de Spotify...")
                );
                let _ = io::stdout().flush();
            } else if tick == 0 {
                println!("  Esperando que copies tu API Key de Spotify...");
            }
            tick = tick.wrapping_add(1);
        }

        thread::sleep(Duration::from_millis(450));
    }
}

fn run_soloist_setup_key(
    exe_dir: &Path,
    soloist_bin: &Path,
    api_key: &str,
    logger: &AppLogger,
) -> Result<(), String> {
    let clean_key = api_key.trim();
    if clean_key.is_empty() {
        return Err("La API Key está vacía.".to_string());
    }

    for attempt in 0..2 {
        // Evitar "cannot lock data directory" si quedó un soloist.exe colgado en esta carpeta
        stop_local_soloist_processes(exe_dir, logger);

        let mut cmd = Command::new(soloist_bin);
        cmd.current_dir(exe_dir)
            .args(["setup-api-key", "--data-dir", "soloist_data"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_window(&mut cmd);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("No se pudo ejecutar soloist.exe: {}", e))?;

        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = writeln!(stdin, "{}", clean_key).and_then(|()| stdin.flush()) {
                logger.log(&format!("Error escribiendo API Key en stdin: {}", e));
            }
        }

        let output = child
            .wait_with_output()
            .map_err(|e| format!("Error esperando a soloist.exe: {}", e))?;

        let out_txt = String::from_utf8_lossy(&output.stdout);
        let err_txt = String::from_utf8_lossy(&output.stderr);
        if !out_txt.trim().is_empty() {
            logger.log(&format!("setup-api-key stdout: {}", out_txt.trim()));
        }
        if !err_txt.trim().is_empty() {
            logger.log(&format!("setup-api-key stderr: {}", err_txt.trim()));
        }

        if output.status.success() {
            return Ok(());
        }

        let combined = format!("{}\n{}", err_txt.trim(), out_txt.trim());
        if looks_like_lock_error(&combined) {
            if attempt == 0 {
                logger.log("soloist_data bloqueado al guardar API Key; reintentando tras esperar...");
                thread::sleep(Duration::from_millis(800));
                continue;
            }
            return Err(
                "No se pudo guardar la clave porque soloist_data sigue bloqueada por otro proceso soloist.exe."
                    .to_string(),
            );
        }

        let detail = if !err_txt.trim().is_empty() {
            err_txt.trim()
        } else {
            out_txt.trim()
        };
        if detail.is_empty() {
            return Err(format!(
                "No se pudo guardar la API Key (código de salida: {}).",
                output.status
            ));
        }
        return Err(format!(
            "No se pudo guardar la API Key: {}",
            truncate_chars(detail, 120)
        ));
    }

    Err("No se pudo guardar la API Key.".to_string())
}

fn looks_like_lock_error(text: &str) -> bool {
    let low = text.to_lowercase();
    low.contains("cannot lock")
        || low.contains("lock data directory")
        || low.contains("bloqueada una parte del archivo")
        || low.contains("used by another process")
}

// --- MODO SOLOIST OFICIAL + DASHBOARD BONITO + AUTO-MUTE ---
enum SoloistExit {
    Normal,
    MaybeInvalidKey,
    TokenRevoked,
    MissingBinary,
    Crashed { ran_secs: u64 },
}

#[allow(clippy::too_many_arguments)]
fn run_soloist_speaker(
    exe_dir: &Path,
    soloist_bin: &Path,
    soloist_data_dir: &Path,
    cfg: &AppConfig,
    logger: &AppLogger,
    ansi_enabled: bool,
    no_mute: bool,
    stdin_hub: &mut StdinHub,
) -> SoloistExit {
    let _ = fs::create_dir_all(soloist_data_dir);
    let _ = fs::remove_file(soloist_data_dir.join("ws.addr"));
    let _ = fs::remove_file(soloist_data_dir.join("ws.port"));

    let ui = Arc::new(Mutex::new(DashboardState::new(
        cfg.name.clone(),
        cfg.soloist_version.clone(),
        ansi_enabled,
    )));
    if let Ok(s) = ui.lock() {
        render_dashboard(&s, ansi_enabled);
    }

    // Comprobar servidor de Minecraft en segundo plano sin bloquear el arranque
    {
        let ui_srv = Arc::clone(&ui);
        let srv_url = cfg.server_url.clone();
        let log_srv = logger.clone();
        thread::spawn(move || {
            let ok = check_mcserver_quiet(&srv_url, &log_srv);
            if let Ok(mut s) = ui_srv.lock() {
                s.server = if ok {
                    ServerState::Online
                } else {
                    ServerState::Offline
                };
                if !ok {
                    s.notice = Some(
                        "El servidor de Minecraft no respondió (revisa si está encendido)."
                            .to_string(),
                    );
                }
                render_dashboard(&s, ansi_enabled);
            }
        });
    }

    if !soloist_bin.exists() {
        return SoloistExit::MissingBinary;
    }

    let mut cmd = Command::new(soloist_bin);
    cmd.current_dir(exe_dir)
        .args([
            "--data-dir",
            "soloist_data",
            "--device-name",
            &cfg.name,
            "--integrator-name",
            "CornetaSpotify",
            "--ws",
            "127.0.0.1:0",
            "--volume-passthrough",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_window(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            logger.log(&format!("No se pudo iniciar soloist.exe: {}", e));
            if !soloist_bin.exists() {
                return SoloistExit::MissingBinary;
            }
            if let Ok(mut s) = ui.lock() {
                s.notice = Some(format!("No pude iniciar soloist.exe: {}", e));
                render_dashboard(&s, ansi_enabled);
            }
            return SoloistExit::Crashed { ran_secs: 0 };
        }
    };

    // Garantizar que Windows mate soloist.exe (y su crashpad) si se cierra CornetaSpotify
    let _job_guard = attach_kill_on_close_job(&child, logger);

    let soloist_pid = child.id();
    logger.log(&format!(
        "soloist.exe iniciado (PID {}) para dispositivo '{}'.",
        soloist_pid, cfg.name
    ));

    let maybe_invalid_key = Arc::new(Mutex::new(false));
    let saw_lock_error = Arc::new(Mutex::new(false));
    let token_revoked = Arc::new(Mutex::new(false));
    let logged_in = Arc::new(AtomicBool::new(false));
    let mdns_reannounce = Arc::new(AtomicBool::new(false));
    if let Some(stdout) = child.stdout.take() {
        let log_out = logger.clone();
        let key_flag = Arc::clone(&maybe_invalid_key);
        let lock_flag = Arc::clone(&saw_lock_error);
        let ui_out = Arc::clone(&ui);
        let login_out = Arc::clone(&logged_in);
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if looks_like_lock_error(&line) {
                    if let Ok(mut f) = lock_flag.lock() {
                        *f = true;
                    }
                }
                if looks_like_invalid_key_log(&line) {
                    if let Ok(mut f) = key_flag.lock() {
                        *f = true;
                    }
                }
                let low = line.to_lowercase();
                if low.contains("waiting for login") && !login_out.load(Ordering::Relaxed) {
                    if let Ok(mut s) = ui_out.lock() {
                        if s.spotify != SpotifyState::Connected {
                            s.spotify = SpotifyState::WaitingLogin;
                            render_dashboard(&s, ansi_enabled);
                        }
                    }
                }
                log_out.log(&format!("[soloist] {}", line));
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let log_err = logger.clone();
        let key_flag = Arc::clone(&maybe_invalid_key);
        let lock_flag = Arc::clone(&saw_lock_error);
        thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                if looks_like_lock_error(&line) {
                    if let Ok(mut f) = lock_flag.lock() {
                        *f = true;
                    }
                }
                if looks_like_invalid_key_log(&line) {
                    if let Ok(mut f) = key_flag.lock() {
                        *f = true;
                    }
                }
                log_err.log(&format!("[soloist] {}", line));
            }
        });
    }

    // Silenciar automáticamente soloist.exe en el Mezclador de volumen de Windows
    let stop_flag = Arc::new(Mutex::new(false));
    if no_mute {
        logger.log("Auto-mute desactivado por --no-mute.");
        if let Ok(mut s) = ui.lock() {
            s.mute = MuteState::ManualNeeded;
            render_dashboard(&s, ansi_enabled);
        }
    } else {
        let ui_mute = Arc::clone(&ui);
        let log_mute = logger.clone();
        let stop_mute = Arc::clone(&stop_flag);
        thread::spawn(move || {
            run_windows_auto_mute_watcher(soloist_pid, ui_mute, log_mute, stop_mute, ansi_enabled);
        });
    }

    // Asistente anti-VPN / anti-Radmin: detecta interfaces reales, firewall y re-anuncia mDNS por LAN
    {
        let exe_dir_mdns = exe_dir.to_path_buf();
        let soloist_bin_mdns = soloist_bin.to_path_buf();
        let data_dir_mdns = soloist_data_dir.to_path_buf();
        let ui_mdns = Arc::clone(&ui);
        let log_mdns = logger.clone();
        let stop_mdns = Arc::clone(&stop_flag);
        let login_mdns = Arc::clone(&logged_in);
        let reannounce_mdns = Arc::clone(&mdns_reannounce);
        thread::spawn(move || {
            run_login_and_mdns_helper(
                soloist_pid,
                exe_dir_mdns,
                soloist_bin_mdns,
                data_dir_mdns,
                ui_mdns,
                log_mdns,
                stop_mdns,
                login_mdns,
                reannounce_mdns,
                ansi_enabled,
            );
        });
    }

    // Puente WebSocket hacia MCServerHost
    {
        let data_dir_bg = soloist_data_dir.to_path_buf();
        let srv_bg = cfg.server_url.clone();
        let tok_bg = cfg.token.clone();
        let ui_ws = Arc::clone(&ui);
        let log_ws = logger.clone();
        let stop_ws = Arc::clone(&stop_flag);
        let revoked_ws = Arc::clone(&token_revoked);
        let login_ws = Arc::clone(&logged_in);
        thread::spawn(move || {
            soloist_ws_bridge(
                data_dir_bg,
                srv_bg,
                tok_bg,
                ui_ws,
                log_ws,
                stop_ws,
                revoked_ws,
                login_ws,
                ansi_enabled,
            );
        });
    }

    let rx = stdin_hub.receiver();
    let started = Instant::now();
    let exit_status = loop {
        while let Ok(line) = rx.try_recv() {
            let cmd_txt = line.trim().to_ascii_lowercase();
            match cmd_txt.as_str() {
                "f" => {
                    if let Ok(mut s) = ui.lock() {
                        s.push_event("Solicitando permiso de Firewall...".to_string());
                        render_dashboard(&s, ansi_enabled);
                    }
                    let ok = request_firewall_rules(exe_dir, soloist_bin, logger);
                    if ok {
                        mdns_reannounce.store(true, Ordering::Relaxed);
                        if let Ok(mut s) = ui.lock() {
                            s.firewall_needed = false;
                            s.notice = None;
                            s.push_event("✓ Firewall permitido para Wi-Fi".to_string());
                            render_dashboard(&s, ansi_enabled);
                        }
                    } else if let Ok(mut s) = ui.lock() {
                        s.push_event("! No se otorgó permiso de Firewall".to_string());
                        render_dashboard(&s, ansi_enabled);
                    }
                }
                "s" => {
                    if open_spotify_desktop(logger) {
                        if let Ok(mut s) = ui.lock() {
                            s.push_event("Abriendo Spotify en esta PC...".to_string());
                            render_dashboard(&s, ansi_enabled);
                        }
                    }
                }
                "r" => {
                    mdns_reannounce.store(true, Ordering::Relaxed);
                    if let Ok(mut s) = ui.lock() {
                        s.push_event("Re-anunciando corneta en la red...".to_string());
                        render_dashboard(&s, ansi_enabled);
                    }
                }
                _ => {}
            }
        }
        if token_revoked.lock().map(|v| *v).unwrap_or(false) {
            let _ = child.kill();
            let _ = child.wait();
            if let Ok(mut f) = stop_flag.lock() {
                *f = true;
            }
            return SoloistExit::TokenRevoked;
        }
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => thread::sleep(Duration::from_millis(350)),
            Err(e) => break Err(e),
        }
    };

    if let Ok(mut f) = stop_flag.lock() {
        *f = true;
    }

    match exit_status {
        Ok(st) => {
            let ran_secs = started.elapsed().as_secs();
            logger.log(&format!("soloist.exe terminó con estado {} tras {}s.", st, ran_secs));
            let flagged = maybe_invalid_key.lock().map(|v| *v).unwrap_or(false);
            let locked = saw_lock_error.lock().map(|v| *v).unwrap_or(false);
            if !soloist_bin.exists() {
                return SoloistExit::MissingBinary;
            }
            if !st.success() && locked {
                return SoloistExit::Crashed { ran_secs };
            }
            if !st.success() && flagged {
                return SoloistExit::MaybeInvalidKey;
            }
            if !st.success() {
                if ran_secs < 10 {
                    return SoloistExit::MaybeInvalidKey;
                }
                return SoloistExit::Crashed { ran_secs };
            }
        }
        Err(e) => logger.log(&format!("Error esperando a soloist.exe: {}", e)),
    }

    SoloistExit::Normal
}

fn looks_like_invalid_key_log(line: &str) -> bool {
    let low = line.to_lowercase();
    low.contains("invalid api key")
        || low.contains("api key is invalid")
        || low.contains("api key rejected")
        || low.contains("unauthorized")
        || (low.contains("api-key") && low.contains("error"))
}

// --- AUTO-MUTE WASAPI EN WINDOWS (manteniendo volumen passthrough en Spotify) ---
#[cfg(windows)]
fn run_windows_auto_mute_watcher(
    target_pid: u32,
    ui: Arc<Mutex<DashboardState>>,
    logger: AppLogger,
    stop_flag: Arc<Mutex<bool>>,
    ansi_enabled: bool,
) {
    let script = format!(
        r#"
$ErrorActionPreference = 'SilentlyContinue'
$targetPid = [uint32]{pid}
$src = @'
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;

public static class CornetaAudioMute {{
    [ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")]
    private class MMDeviceEnumerator {{}}

    [Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IMMDeviceEnumerator {{
        int NotImpl1();
        [PreserveSig]
        int GetDefaultAudioEndpoint(int dataFlow, int role, out IMMDevice ppDevice);
    }}

    [Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IMMDevice {{
        [PreserveSig]
        int Activate(ref Guid iid, int dwClsCtx, IntPtr pActivationParams, [MarshalAs(UnmanagedType.IUnknown)] out object ppInterface);
    }}

    [Guid("77AA99A0-1BD6-484F-8BC7-2C654C9A9B6F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IAudioSessionManager2 {{
        int NotImpl1();
        int NotImpl2();
        [PreserveSig]
        int GetSessionEnumerator(out IAudioSessionEnumerator SessionEnum);
    }}

    [Guid("E2F5BB11-0570-40CA-ACDD-3AA01277DEE8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IAudioSessionEnumerator {{
        [PreserveSig]
        int GetCount(out int SessionCount);
        [PreserveSig]
        int GetSession(int SessionCount, out IAudioSessionControl2 Session);
    }}

    [Guid("bfb7ff88-7239-4fc9-8fa2-07c950be9c6d"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IAudioSessionControl2 {{
        int GetState();
        int GetDisplayName();
        int SetDisplayName();
        int GetIconPath();
        int SetIconPath();
        int GetGroupingParam();
        int SetGroupingParam();
        int RegisterAudioSessionNotification();
        int UnregisterAudioSessionNotification();
        int GetSessionIdentifier();
        int GetSessionInstanceIdentifier();
        [PreserveSig]
        int GetProcessId(out uint pRetVal);
    }}

    [Guid("87CE5498-68D6-44E5-9215-6DA47EF883D8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface ISimpleAudioVolume {{
        [PreserveSig]
        int SetMasterVolume(float fLevel, ref Guid EventContext);
        [PreserveSig]
        int GetMasterVolume(out float pfLevel);
        [PreserveSig]
        int SetMute(bool bMute, ref Guid EventContext);
        [PreserveSig]
        int GetMute(out bool pbMute);
    }}

    public static string EnsureMuted(uint targetPid) {{
        IMMDeviceEnumerator enumerator = (IMMDeviceEnumerator)(new MMDeviceEnumerator());
        IMMDevice device;
        int hr = enumerator.GetDefaultAudioEndpoint(0, 1, out device);
        if (hr != 0 || device == null) return "ERR_DEV";
        Guid iid = typeof(IAudioSessionManager2).GUID;
        object obj;
        hr = device.Activate(ref iid, 23, IntPtr.Zero, out obj);
        if (hr != 0 || obj == null) return "ERR_MGR";
        IAudioSessionManager2 mgr = (IAudioSessionManager2)obj;
        IAudioSessionEnumerator sessions;
        hr = mgr.GetSessionEnumerator(out sessions);
        if (hr != 0 || sessions == null) return "ERR_ENUM";
        int count;
        sessions.GetCount(out count);
        bool found = false;
        Guid empty = Guid.Empty;
        for (int i = 0; i < count; i++) {{
            IAudioSessionControl2 ctrl;
            if (sessions.GetSession(i, out ctrl) == 0 && ctrl != null) {{
                uint pid = 0;
                if (ctrl.GetProcessId(out pid) == 0 && pid > 0) {{
                    bool match = (pid == targetPid);
                    if (!match) {{
                        try {{
                            string pn = Process.GetProcessById((int)pid).ProcessName;
                            if (string.Equals(pn, "soloist", StringComparison.OrdinalIgnoreCase)) {{
                                match = true;
                            }}
                        }} catch {{}}
                    }}
                    if (match) {{
                        found = true;
                        ISimpleAudioVolume vol = ctrl as ISimpleAudioVolume;
                        if (vol != null) {{
                            bool isMuted = false;
                            vol.GetMute(out isMuted);
                            if (!isMuted) {{
                                vol.SetMute(true, ref empty);
                            }}
                        }}
                    }}
                }}
            }}
        }}
        return found ? "MUTED" : "WAITING";
    }}
}}
'@
Add-Type -TypeDefinition $src -Language CSharp | Out-Null
$last = ""
$loops = 0
while ($true) {{
    if (-not (Get-Process -Id $targetPid -ErrorAction SilentlyContinue)) {{
        break
    }}
    $res = [CornetaAudioMute]::EnsureMuted($targetPid)
    if ($res -ne $last) {{
        Write-Output $res
        [Console]::Out.Flush()
        $last = $res
    }}
    $loops++
    if ($loops -lt 30) {{
        Start-Sleep -Milliseconds 1000
    }} else {{
        Start-Sleep -Milliseconds 2500
    }}
}}
"#,
        pid = target_pid
    );

    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_window(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            logger.log(&format!("Auto-mute no pudo iniciar: {}", e));
            if let Ok(mut s) = ui.lock() {
                s.mute = MuteState::ManualNeeded;
                render_dashboard(&s, ansi_enabled);
            }
            return;
        }
    };

    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if stop_flag.lock().map(|v| *v).unwrap_or(true) {
                break;
            }
            let st = line.trim();
            match st {
                "MUTED" => {
                    logger.log("Auto-mute aplicado correctamente a soloist.exe.");
                    if let Ok(mut s) = ui.lock() {
                        if s.mute != MuteState::Muted {
                            s.mute = MuteState::Muted;
                            render_dashboard(&s, ansi_enabled);
                        }
                    }
                }
                "ERR_DEV" | "ERR_MGR" | "ERR_ENUM" => {
                    logger.log(&format!("Auto-mute aviso: {}", st));
                    if let Ok(mut s) = ui.lock() {
                        if s.mute == MuteState::Pending {
                            s.mute = MuteState::ManualNeeded;
                            render_dashboard(&s, ansi_enabled);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(not(windows))]
fn run_windows_auto_mute_watcher(
    _target_pid: u32,
    ui: Arc<Mutex<DashboardState>>,
    _logger: AppLogger,
    _stop_flag: Arc<Mutex<bool>>,
    ansi_enabled: bool,
) {
    if let Ok(mut s) = ui.lock() {
        s.mute = MuteState::ManualNeeded;
        render_dashboard(&s, ansi_enabled);
    }
}

#[allow(clippy::too_many_arguments)]
fn soloist_ws_bridge(
    data_dir: PathBuf,
    server_url: String,
    token: String,
    ui: Arc<Mutex<DashboardState>>,
    logger: AppLogger,
    stop_flag: Arc<Mutex<bool>>,
    token_revoked: Arc<Mutex<bool>>,
    logged_in: Arc<AtomicBool>,
    ansi_enabled: bool,
) {
    let mut last_track_key = String::new();
    let mut last_status = String::new();
    let mut last_volume: Option<i32> = None;
    let mut playhead = PlayheadTracker::default();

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
            thread::sleep(Duration::from_millis(350));
            continue;
        };

        let ws_url = format!("ws://{}:{}", addr, port);
        let (mut socket, _) = match connect(ws_url.as_str()) {
            Ok(pair) => {
                logger.log(&format!("Puente WS conectado a {}.", ws_url));
                if let Ok(mut s) = ui.lock() {
                    if logged_in.load(Ordering::Relaxed) {
                        s.spotify = SpotifyState::Connected;
                        s.notice = None;
                    } else if s.spotify == SpotifyState::Starting
                        || s.spotify == SpotifyState::Reconnecting
                    {
                        s.spotify = SpotifyState::WaitingLogin;
                    }
                    render_dashboard(&s, ansi_enabled);
                }
                pair
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(900));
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
                        let ev = msg
                            .get("type")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_lowercase();
                        let implies_login = matches!(ev.as_str(), "track_changed" | "volume_changed")
                            || (ev == "playback_changed"
                                && msg
                                    .get("status")
                                    .and_then(|v| v.as_str())
                                    .map(|st| !st.is_empty())
                                    .unwrap_or(false))
                            || (ev == "playback_state"
                                && (msg.get("item").map(|i| !i.is_null()).unwrap_or(false)
                                    || msg
                                        .get("track")
                                        .map(|i| !i.is_null())
                                        .unwrap_or(false)
                                    || msg
                                        .get("status")
                                        .and_then(|v| v.as_str())
                                        .map(|st| matches!(st, "playing" | "paused"))
                                        .unwrap_or(false)));
                        if implies_login && !logged_in.swap(true, Ordering::Relaxed) {
                            if let Ok(mut s) = ui.lock() {
                                s.spotify = SpotifyState::Connected;
                                s.firewall_needed = false;
                                s.net_status = None;
                                if s.notice
                                    .as_deref()
                                    .map(|n| n.contains("Firewall"))
                                    .unwrap_or(false)
                                {
                                    s.notice = None;
                                }
                                render_dashboard(&s, ansi_enabled);
                            }
                        }
                        handle_soloist_event(
                            &msg,
                            &server_url,
                            &token,
                            &mut last_track_key,
                            &mut last_status,
                            &mut last_volume,
                            &mut playhead,
                            &ui,
                            &logger,
                            &token_revoked,
                            ansi_enabled,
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

        if !stop_flag.lock().map(|v| *v).unwrap_or(true) {
            logger.log("Conexión WS cerrada; reintentando...");
            if let Ok(mut s) = ui.lock() {
                s.spotify = SpotifyState::Reconnecting;
                render_dashboard(&s, ansi_enabled);
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn apply_post_result(
    res: PostResult,
    s: &mut DashboardState,
    token_revoked: &Arc<Mutex<bool>>,
) {
    match res {
        PostResult::Ok(_) => {
            s.server = ServerState::Online;
            s.notice = None;
        }
        PostResult::Unauthorized => {
            s.server = ServerState::Offline;
            s.notice = Some("Tu token de Minecraft ya no es válido.".to_string());
            if let Ok(mut f) = token_revoked.lock() {
                *f = true;
            }
        }
        PostResult::NoSpeakerLinked => {
            s.server = ServerState::Online;
            s.notice = Some("Usa /corneta spotify vincular en el juego.".to_string());
        }
        PostResult::UnsupportedSeek => {
            s.server = ServerState::Online;
            s.notice = Some("Actualiza CornetaJBL.jar en el server para sincronizar seeks.".to_string());
        }
        PostResult::Offline(_) => {
            s.server = ServerState::Offline;
            s.notice = Some("El servidor de Minecraft no respondió.".to_string());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_soloist_event(
    msg: &Value,
    server_url: &str,
    token: &str,
    last_track_key: &mut String,
    last_status: &mut String,
    last_volume: &mut Option<i32>,
    playhead: &mut PlayheadTracker,
    ui: &Arc<Mutex<DashboardState>>,
    logger: &AppLogger,
    token_revoked: &Arc<Mutex<bool>>,
    ansi_enabled: bool,
) {
    let ev_type = msg
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();

    match ev_type.as_str() {
        "track_changed" => {
            send_soloist_item_if_new(
                msg,
                server_url,
                token,
                last_track_key,
                playhead,
                ui,
                logger,
                token_revoked,
                ansi_enabled,
            );
        }
        "position_sync" | "seek" | "seeked" | "position_changed" => {
            let explicit_seek = matches!(ev_type.as_str(), "seek" | "seeked");
            handle_possible_seek(
                msg,
                server_url,
                token,
                last_track_key,
                last_status,
                playhead,
                explicit_seek,
                ui,
                logger,
                token_revoked,
                ansi_enabled,
            );
        }
        "playback_changed" => {
            let status = msg
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            if status.is_empty() {
                return;
            }
            if status == *last_status {
                handle_possible_seek(
                    msg,
                    server_url,
                    token,
                    last_track_key,
                    last_status,
                    playhead,
                    false,
                    ui,
                    logger,
                    token_revoked,
                    ansi_enabled,
                );
                return;
            }
            match status.as_str() {
                "playing" => {
                    *last_status = status;
                    let res = post_event(
                        server_url,
                        token,
                        json!({ "action": "resume" }),
                        Some(logger),
                    );
                    if let Ok(mut s) = ui.lock() {
                        s.playback = "playing".to_string();
                        apply_post_result(res, &mut s, token_revoked);
                        s.push_event("▶ Reproduciendo".to_string());
                        render_dashboard(&s, ansi_enabled);
                    }
                    if let Some((pos_ms, sp)) = extract_soloist_position(msg) {
                        playhead.update(pos_ms, sp.unwrap_or(1.0));
                    } else if let Some(exp) = playhead.expected_position_ms() {
                        playhead.update(exp, 1.0);
                    }
                }
                "paused" => {
                    *last_status = status;
                    let res = post_event(
                        server_url,
                        token,
                        json!({ "action": "pause" }),
                        Some(logger),
                    );
                    if let Ok(mut s) = ui.lock() {
                        s.playback = "paused".to_string();
                        apply_post_result(res, &mut s, token_revoked);
                        s.push_event("▌▌ En pausa".to_string());
                        render_dashboard(&s, ansi_enabled);
                    }
                    if let Some((pos_ms, _)) = extract_soloist_position(msg) {
                        playhead.update(pos_ms, 0.0);
                    } else if let Some(exp) = playhead.expected_position_ms() {
                        playhead.update(exp, 0.0);
                    }
                }
                "stopped" | "idle" => {
                    *last_status = status;
                    *last_track_key = String::new();
                    playhead.clear_track();
                    let res = post_event(
                        server_url,
                        token,
                        json!({ "action": "stop" }),
                        Some(logger),
                    );
                    if let Ok(mut s) = ui.lock() {
                        s.playback = "stopped".to_string();
                        s.title.clear();
                        s.artist.clear();
                        s.position_ms = 0;
                        s.duration_ms = 0;
                        apply_post_result(res, &mut s, token_revoked);
                        s.push_event("■ Música detenida".to_string());
                        render_dashboard(&s, ansi_enabled);
                    }
                }
                _ => {}
            }
        }
        "volume_changed" => {
            if let Some(vol) = extract_soloist_volume(msg) {
                if *last_volume != Some(vol) {
                    *last_volume = Some(vol);
                    let res = post_event(
                        server_url,
                        token,
                        json!({ "action": "volume", "volume": vol }),
                        Some(logger),
                    );
                    if let Ok(mut s) = ui.lock() {
                        s.volume = Some(vol);
                        apply_post_result(res, &mut s, token_revoked);
                        s.push_event(format!("Volumen en Minecraft: {}%", vol));
                        render_dashboard(&s, ansi_enabled);
                    }
                }
            }
        }
        "playback_state" => {
            let started_new = send_soloist_item_if_new(
                msg,
                server_url,
                token,
                last_track_key,
                playhead,
                ui,
                logger,
                token_revoked,
                ansi_enabled,
            );
            let mut changed = false;
            if let Some(vol) = extract_soloist_volume(msg) {
                if *last_volume != Some(vol) {
                    *last_volume = Some(vol);
                    changed = true;
                }
            }
            if let Some(status) = msg.get("status").and_then(|v| v.as_str()) {
                let low = status.to_lowercase();
                if low != *last_status {
                    *last_status = low;
                    changed = true;
                }
            }
            if !started_new {
                handle_possible_seek(
                    msg,
                    server_url,
                    token,
                    last_track_key,
                    last_status,
                    playhead,
                    false,
                    ui,
                    logger,
                    token_revoked,
                    ansi_enabled,
                );
            }
            if changed {
                if let Ok(mut s) = ui.lock() {
                    s.volume = *last_volume;
                    s.playback = last_status.clone();
                    render_dashboard(&s, ansi_enabled);
                }
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_possible_seek(
    msg: &Value,
    server_url: &str,
    token: &str,
    last_track_key: &str,
    last_status: &str,
    playhead: &mut PlayheadTracker,
    explicit_seek: bool,
    ui: &Arc<Mutex<DashboardState>>,
    logger: &AppLogger,
    token_revoked: &Arc<Mutex<bool>>,
    ansi_enabled: bool,
) {
    let Some((pos_ms, opt_speed)) = extract_soloist_position(msg) else {
        return;
    };
    let speed = opt_speed.unwrap_or(if last_status == "playing" { 1.0 } else { 0.0 });
    let prev_expected = playhead.expected_position_ms();
    playhead.update(pos_ms, speed);

    if last_track_key.is_empty() {
        return;
    }

    let jumped = match prev_expected {
        Some(exp) => {
            let diff = if pos_ms >= exp {
                pos_ms - exp
            } else {
                exp - pos_ms
            };
            diff >= 1800
        }
        None => explicit_seek,
    };

    if !explicit_seek && !jumped {
        return;
    }

    // Evitar ráfaga si el usuario arrastra la barra rápido
    if !explicit_seek {
        if let Some(last) = playhead.last_seek_sent_at {
            if last.elapsed() < Duration::from_millis(280) {
                return;
            }
        }
    }
    playhead.last_seek_sent_at = Some(Instant::now());

    let res = post_event(
        server_url,
        token,
        json!({ "action": "seek", "position_ms": pos_ms }),
        Some(logger),
    );
    let is_unsupported = matches!(res, PostResult::UnsupportedSeek);
    if is_unsupported && playhead.warned_unsupported_seek {
        return;
    }
    if is_unsupported {
        playhead.warned_unsupported_seek = true;
    }

    if let Ok(mut s) = ui.lock() {
        s.position_ms = pos_ms;
        if playhead.duration_ms > 0 {
            s.duration_ms = playhead.duration_ms;
        }
        apply_post_result(res, &mut s, token_revoked);
        if !is_unsupported {
            s.push_event(format!("Posición: {}", format_ms(pos_ms)));
        }
        render_dashboard(&s, ansi_enabled);
    }
}

#[allow(clippy::too_many_arguments)]
fn send_soloist_item_if_new(
    msg: &Value,
    server_url: &str,
    token: &str,
    last_track_key: &mut String,
    playhead: &mut PlayheadTracker,
    ui: &Arc<Mutex<DashboardState>>,
    logger: &AppLogger,
    token_revoked: &Arc<Mutex<bool>>,
    ansi_enabled: bool,
) -> bool {
    let item = msg.get("item").or_else(|| msg.get("track"));
    let Some(item) = item else { return false };
    if item.is_null() {
        return false;
    }

    let uri = item.get("uri").and_then(|v| v.as_str()).unwrap_or("");
    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let title = item
        .pointer("/decorations/identity/name")
        .or_else(|| item.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let artist = extract_soloist_artists(item);
    let duration_ms = item
        .pointer("/decorations/playback/duration_ms")
        .or_else(|| item.get("duration_ms"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let (track_key, mut payload, label) = if let Some(sp_url) = extract_spotify_track_url(id, uri) {
        let lbl = if title.is_empty() {
            "Canción de Spotify".to_string()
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
        return false;
    };

    if track_key == *last_track_key {
        if duration_ms > 0 {
            playhead.duration_ms = duration_ms;
        }
        return false;
    }
    *last_track_key = track_key;

    let initial_pos = extract_soloist_position(msg).map(|(p, _)| p).unwrap_or(0);
    let initial_speed = extract_soloist_position(msg)
        .and_then(|(_, sp)| sp)
        .unwrap_or(1.0);
    if initial_pos > 2000 {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("position_ms".to_string(), json!(initial_pos));
        }
    }
    playhead.duration_ms = duration_ms;
    playhead.update(initial_pos, initial_speed);

    let res = post_event(server_url, token, payload, Some(logger));
    if let Ok(mut s) = ui.lock() {
        s.title = if title.is_empty() {
            "Canción de Spotify".to_string()
        } else {
            title.to_string()
        };
        s.artist = artist.to_string();
        s.playback = "playing".to_string();
        s.position_ms = initial_pos;
        s.duration_ms = duration_ms;
        apply_post_result(res, &mut s, token_revoked);
        s.push_event(format!("♫ {}", truncate_chars(&label, 42)));
        render_dashboard(&s, ansi_enabled);
    }
    true
}

fn extract_soloist_artists(item: &Value) -> String {
    // Formato oficial Soloist v2.x: /decorations/creators/*/entity/decorations/identity/name
    if let Some(arr) = item.pointer("/decorations/creators").and_then(|v| v.as_array()) {
        let names: Vec<String> = arr
            .iter()
            .filter_map(|c| {
                c.pointer("/entity/decorations/identity/name")
                    .or_else(|| c.get("name"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .take(2)
            .collect();
        if !names.is_empty() {
            return names.join(", ");
        }
    }
    item.pointer("/decorations/identity/artists/0/name")
        .or_else(|| item.pointer("/artists/0/name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn extract_soloist_position(msg: &Value) -> Option<(u64, Option<f64>)> {
    let pos_ms = msg
        .pointer("/position/position_ms")
        .or_else(|| msg.get("position_ms"))
        .or_else(|| msg.get("positionMs"))
        .or_else(|| msg.get("position").filter(|v| v.is_number()))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_f64().map(|f| f.max(0.0).round() as u64))
        })?;
    let speed = msg
        .pointer("/position/speed")
        .or_else(|| msg.get("speed"))
        .and_then(|v| v.as_f64());
    Some((pos_ms, speed))
}

fn format_ms(ms: u64) -> String {
    let total_sec = ms / 1000;
    let m = total_sec / 60;
    let s = total_sec % 60;
    format!("{:02}:{:02}", m, s)
}

fn extract_soloist_volume(msg: &Value) -> Option<i32> {
    let raw = msg
        .get("volume")
        .or_else(|| msg.pointer("/device/volume"))
        .and_then(|v| v.as_f64())?;
    Some(raw.round().clamp(0.0, 100.0) as i32)
}

// --- RENDERIZADO BONITO DE LA VENTANA ---
fn clear_screen(ansi_enabled: bool) {
    if ansi_enabled {
        print!("\x1b[2J\x1b[H");
        let _ = io::stdout().flush();
    }
}

fn clear_current_line(ansi_enabled: bool) {
    if ansi_enabled {
        print!("\r\x1b[2K");
        let _ = io::stdout().flush();
    }
}

fn box_line(theme: &Theme, plain: &str, styled: &str) {
    let vis_len = visual_len(plain);
    let pad = BOX_INNER_WIDTH.saturating_sub(vis_len);
    println!(
        "  {} {}{} {}",
        theme.green("│"),
        styled,
        " ".repeat(pad),
        theme.green("│")
    );
}

fn print_header(theme: &Theme, ansi_enabled: bool, title: &str, subtitle: &str) {
    clear_screen(ansi_enabled);
    let border = "─".repeat(BOX_INNER_WIDTH + 2);
    println!();
    println!("  {}{}{}", theme.green("╭"), theme.green(&border), theme.green("╮"));
    let h_plain = "♫  CornetaSpotify  •  Tu corneta real en Minecraft";
    box_line(theme, h_plain, &theme.bold_white(h_plain));
    println!("  {}{}{}", theme.green("├"), theme.green(&border), theme.green("┤"));
    let t_plain = truncate_chars(title, BOX_INNER_WIDTH);
    box_line(theme, &t_plain, &theme.bold_green(&t_plain));
    let s_plain = truncate_chars(subtitle, BOX_INNER_WIDTH);
    box_line(theme, &s_plain, &theme.gray(&s_plain));
    println!("  {}{}{}", theme.green("╰"), theme.green(&border), theme.green("╯"));
    println!();
}

fn render_dashboard(s: &DashboardState, ansi_enabled: bool) {
    clear_screen(ansi_enabled);
    let t = &s.theme;
    let border = "─".repeat(BOX_INNER_WIDTH + 2);

    println!();
    println!("  {}{}{}", t.green("╭"), t.green(&border), t.green("╮"));
    let status_badge = match s.spotify {
        SpotifyState::Connected => "ACTIVA",
        SpotifyState::WaitingLogin => "VINCULANDO",
        _ => "CONECTANDO",
    };
    let head_plain = format!("♫  CornetaSpotify  •  {}", status_badge);
    let head_styled = format!(
        "{}  {}  {}",
        t.bold_white("♫  CornetaSpotify"),
        t.gray("•"),
        if s.spotify == SpotifyState::Connected {
            t.bold_green(status_badge)
        } else {
            t.yellow(status_badge)
        }
    );
    box_line(t, &head_plain, &head_styled);

    println!("  {}{}{}", t.green("├"), t.green(&border), t.green("┤"));

    // Corneta
    let dev = truncate_chars(&s.device_name, 38);
    let dev_plain = format!("Corneta:      {}", dev);
    let dev_styled = format!("{}  {}", t.gray("Corneta:    "), t.bold_white(&dev));
    box_line(t, &dev_plain, &dev_styled);

    // Servidor Minecraft
    let (srv_txt, srv_styled) = match s.server {
        ServerState::Checking => ("● Comprobando...", t.yellow("● Comprobando...")),
        ServerState::Online => ("● Conectado", t.bold_green("● Conectado")),
        ServerState::Offline => ("● Sin respuesta", t.red("● Sin respuesta")),
    };
    let srv_plain = format!("Minecraft:    {}", srv_txt);
    box_line(
        t,
        &srv_plain,
        &format!("{}  {}", t.gray("Minecraft:  "), srv_styled),
    );

    // Spotify
    let (sp_txt, sp_styled) = match s.spotify {
        SpotifyState::Starting => ("● Iniciando...", t.yellow("● Iniciando...")),
        SpotifyState::WaitingLogin => ("● Esperando vínculo en Spotify", t.yellow("● Esperando vínculo en Spotify")),
        SpotifyState::Connected => ("● Listo para elegir", t.bold_green("● Listo para elegir")),
        SpotifyState::Reconnecting => ("● Reconectando...", t.yellow("● Reconectando...")),
    };
    let sp_plain = format!("Spotify:      {}", sp_txt);
    box_line(
        t,
        &sp_plain,
        &format!("{}  {}", t.gray("Spotify:    "), sp_styled),
    );

    // Estado de red LAN/VPN (solo visible mientras espera el primer vínculo)
    if let Some(ref net_txt) = s.net_status {
        let net_short = truncate_chars(net_txt, 40);
        let net_plain = format!("Red LAN:      {}", net_short);
        box_line(
            t,
            &net_plain,
            &format!("{}  {}", t.gray("Red LAN:    "), t.cyan(&net_short)),
        );
    }

    // Audio en tu PC (auto-mute)
    let (m_txt, m_styled) = match s.mute {
        MuteState::Pending => ("● Silenciando automáticamente...", t.yellow("● Silenciando automáticamente...")),
        MuteState::Muted => ("● Silenciado (suena en el juego)", t.bold_green("● Silenciado (suena en el juego)")),
        MuteState::ManualNeeded => ("! Silencia soloist.exe en Windows", t.yellow("! Silencia soloist.exe en Windows")),
    };
    let m_plain = format!("Audio en PC:  {}", m_txt);
    box_line(
        t,
        &m_plain,
        &format!("{}  {}", t.gray("Audio en PC:"), m_styled),
    );

    println!("  {}{}{}", t.green("├"), t.green(&border), t.green("┤"));

    // Ahora suena
    box_line(t, "Ahora suena", &t.gray("Ahora suena"));
    if s.title.is_empty() {
        let idle = "  En espera — elige tu corneta en Spotify";
        box_line(t, idle, &t.gray(idle));
    } else {
        let song_full = if s.artist.is_empty() {
            s.title.clone()
        } else {
            format!("{} - {}", s.title, s.artist)
        };
        let song_short = truncate_chars(&song_full, BOX_INNER_WIDTH - 4);
        let song_plain = format!("  ♫ {}", song_short);
        box_line(
            t,
            &song_plain,
            &format!("  {} {}", t.bold_green("♫"), t.bold_white(&song_short)),
        );
    }

    let (st_plain, st_styled) = match s.playback.as_str() {
        "playing" => ("  Estado: ▶ Reproduciendo", format!("  {} {}", t.gray("Estado:"), t.bold_green("▶ Reproduciendo"))),
        "paused" => ("  Estado: ▌▌ En pausa", format!("  {} {}", t.gray("Estado:"), t.yellow("▌▌ En pausa"))),
        _ => ("  Estado: ■ En espera", format!("  {} {}", t.gray("Estado:"), t.gray("■ En espera"))),
    };
    box_line(t, st_plain, &st_styled);

    if !s.title.is_empty() && s.duration_ms > 0 {
        let p_plain = format!(
            "  Tiempo: {} / {}",
            format_ms(s.position_ms),
            format_ms(s.duration_ms)
        );
        let p_styled = format!(
            "  {} {} / {}",
            t.gray("Tiempo:"),
            t.bold_white(&format_ms(s.position_ms)),
            t.gray(&format_ms(s.duration_ms))
        );
        box_line(t, &p_plain, &p_styled);
    }

    if let Some(vol) = s.volume {
        let bar_w = 14usize;
        let filled = ((vol.clamp(0, 100) as usize) * bar_w + 50) / 100;
        let filled_str = "█".repeat(filled);
        let empty_str = "░".repeat(bar_w.saturating_sub(filled));
        let v_plain = format!("  Volumen: {}{}  {}%", filled_str, empty_str, vol);
        let v_styled = format!(
            "  {} {}{}  {}",
            t.gray("Volumen:"),
            t.green(&filled_str),
            t.gray(&empty_str),
            t.bold_white(&format!("{}%", vol))
        );
        box_line(t, &v_plain, &v_styled);
    }

    if let Some(ref note) = s.notice {
        println!("  {}{}{}", t.green("├"), t.green(&border), t.green("┤"));
        let n_plain = truncate_chars(&format!("Aviso: {}", note), BOX_INNER_WIDTH);
        box_line(t, &n_plain, &t.yellow(&n_plain));
    }

    if !s.recent.is_empty() {
        println!("  {}{}{}", t.green("├"), t.green(&border), t.green("┤"));
        box_line(t, "Actividad reciente", &t.gray("Actividad reciente"));
        for ev in &s.recent {
            let e_plain = truncate_chars(ev, BOX_INNER_WIDTH);
            box_line(t, &e_plain, &t.gray(&e_plain));
        }
    }

    println!("  {}{}{}", t.green("├"), t.green(&border), t.green("┤"));
    box_line(t, "Cómo usarla:", &t.bold_white("Cómo usarla:"));
    let h1 = "  1. Abre Spotify en tu teléfono o PC";
    let h2 = truncate_chars(
        &format!("  2. Toca Dispositivos -> \"{}\"", s.device_name),
        BOX_INNER_WIDTH,
    );
    let h3 = "  3. Controla música y volumen desde ahí";
    box_line(t, h1, &t.gray(h1));
    box_line(t, &h2, &t.gray(&h2));
    box_line(t, h3, &t.gray(h3));
    if s.spotify == SpotifyState::WaitingLogin {
        box_line(t, "", "");
        box_line(t, "Si no aparece la corneta:", &t.bold_white("Si no aparece la corneta:"));
        if s.firewall_needed {
            let f_line = "  [F + Enter] Permitir en Firewall (para celular)";
            box_line(t, f_line, &t.yellow(f_line));
        }
        if s.spotify_desktop_installed {
            let s_line = "  [S + Enter] Abrir Spotify en esta PC";
            box_line(t, s_line, &t.cyan(s_line));
        }
        let r_line = "  [R + Enter] Re-anunciar corneta en el Wi-Fi";
        box_line(t, r_line, &t.gray(r_line));
    }
    box_line(t, "", "");
    let foot = "Deja esta ventana abierta mientras juegas.";
    box_line(t, foot, &t.gray(foot));
    println!("  {}{}{}", t.green("╰"), t.green(&border), t.green("╯"));
    println!();
    println!(
        "  {}",
        t.gray(&if s.soloist_version.is_empty() {
            "Logs: corneta.log  •  Actualizar: --update  •  Reset: --reset".to_string()
        } else {
            format!(
                "Soloist {}  •  corneta.log  •  --update  •  --reset",
                s.soloist_version
            )
        })
    );
}

fn visual_len(s: &str) -> usize {
    s.chars().count()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn check_mcserver_quiet(server_url: &str, logger: &AppLogger) -> bool {
    let status_url = format!("{}/status", server_url.trim_end_matches('/'));
    match ureq::get(&status_url)
        .timeout(Duration::from_secs(5))
        .call()
    {
        Ok(_) => {
            logger.log(&format!("MCServerHost accesible en {}.", server_url));
            true
        }
        Err(e) => {
            logger.log(&format!("MCServerHost no respondió ({}): {}", status_url, e));
            false
        }
    }
}

// --- MODO RESPALDO: librespot.exe (cuentas Spotify Premium viejas pre-2024) ---
fn link_spotify_oauth(
    exe_dir: &Path,
    librespot_bin: &Path,
    cache_dir: &Path,
    cfg: &AppConfig,
    theme: &Theme,
    logger: &AppLogger,
    ansi_enabled: bool,
) -> bool {
    let _ = fs::create_dir_all(cache_dir);
    let creds_file = cache_dir.join("credentials.json");

    print_header(
        theme,
        ansi_enabled,
        "Inicia sesión en Spotify",
        "Se abrirá tu navegador automáticamente",
    );
    println!(
        "  Conectando con tu corneta \"{}\"",
        theme.bold_white(&cfg.name)
    );
    println!();

    let mut child = match spawn_librespot(exe_dir, librespot_bin, cfg, true) {
        Ok(c) => c,
        Err(e) => {
            logger.log(&format!("Error iniciando librespot.exe: {}", e));
            println!("  {} No pude iniciar librespot.exe.", theme.red("✗"));
            return false;
        }
    };

    let opened_urls = Arc::new(Mutex::new(HashSet::<String>::new()));
    if let Some(stdout) = child.stdout.take() {
        let opened = Arc::clone(&opened_urls);
        let log_out = logger.clone();
        thread::spawn(move || watch_oauth_stream_lossy(stdout, opened, log_out));
    }
    if let Some(stderr) = child.stderr.take() {
        let opened = Arc::clone(&opened_urls);
        let log_err = logger.clone();
        thread::spawn(move || watch_oauth_stream_lossy(stderr, opened, log_err));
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
        println!("  {} {}", theme.bold_green("✓"), "¡Spotify conectado!");
        true
    } else {
        println!(
            "  {} No se completó el inicio de sesión en Spotify.",
            theme.red("✗")
        );
        false
    }
}

fn run_librespot_speaker(
    exe_dir: &Path,
    librespot_bin: &Path,
    cfg: &AppConfig,
    theme: &Theme,
    logger: &AppLogger,
    ansi_enabled: bool,
) {
    let ui = Arc::new(Mutex::new(DashboardState::new(
        cfg.name.clone(),
        "librespot".to_string(),
        ansi_enabled,
    )));
    {
        let mut s = ui.lock().unwrap();
        s.mute = MuteState::Muted; // librespot usa backend pipe (sin audio en PC)
        render_dashboard(&s, ansi_enabled);
    }

    let srv_ok = check_mcserver_quiet(&cfg.server_url, logger);
    if let Ok(mut s) = ui.lock() {
        s.server = if srv_ok { ServerState::Online } else { ServerState::Offline };
        render_dashboard(&s, ansi_enabled);
    }

    let mut child = match spawn_librespot(exe_dir, librespot_bin, cfg, false) {
        Ok(c) => c,
        Err(e) => {
            logger.log(&format!("Error iniciando librespot.exe: {}", e));
            println!("  {} No pude encender librespot.exe.", theme.red("✗"));
            return;
        }
    };

    if let Ok(mut s) = ui.lock() {
        s.spotify = SpotifyState::Connected;
        render_dashboard(&s, ansi_enabled);
    }

    if let Some(mut stdout) = child.stdout.take() {
        thread::spawn(move || {
            let _ = io::copy(&mut stdout, &mut io::sink());
        });
    }

    if let Some(stderr) = child.stderr.take() {
        let srv = cfg.server_url.clone();
        let tok = cfg.token.clone();
        let ui_bg = Arc::clone(&ui);
        let log_bg = logger.clone();
        thread::spawn(move || {
            watch_runtime_stderr(stderr, srv, tok, ui_bg, log_bg, ansi_enabled);
        });
    }

    let _ = child.wait();
    logger.log("librespot.exe detenido.");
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
        .stderr(Stdio::piped());
    hide_window(&mut cmd);
    cmd.spawn()
}

fn watch_oauth_stream_lossy<R: io::Read>(
    stream: R,
    opened: Arc<Mutex<HashSet<String>>>,
    logger: AppLogger,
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
                        println!("  Abriendo Spotify en tu navegador...");
                        open_url_in_browser(&url);
                    }
                } else {
                    logger.log(&format!("[librespot] {}", trimmed));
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

fn watch_runtime_stderr<R: io::Read>(
    stream: R,
    server_url: String,
    token: String,
    ui: Arc<Mutex<DashboardState>>,
    logger: AppLogger,
    ansi_enabled: bool,
) {
    let reader = BufReader::new(stream);
    let mut warned_audio_key = false;
    for line in reader.lines().map_while(Result::ok) {
        if let Some((title, artists, uri)) = parse_loading_line(&line) {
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
                let res = post_event(&server_url, &token, payload, Some(&logger));
                if let Ok(mut s) = ui.lock() {
                    s.title = title.clone();
                    s.artist = artists.clone();
                    s.playback = "playing".to_string();
                    s.server = match res {
                        PostResult::Ok(_) | PostResult::NoSpeakerLinked => ServerState::Online,
                        _ => ServerState::Offline,
                    };
                    s.push_event(format!("♫ {}", truncate_chars(&format!("{} - {}", title, artists), 42)));
                    render_dashboard(&s, ansi_enabled);
                }
            }
        } else if line.contains("error audio key")
            || line.contains("Unable to load key")
            || line.contains("Unable to read audio file")
            || line.contains("Skipping to next track")
        {
            mark_audio_key_error();
            if !warned_audio_key {
                warned_audio_key = true;
                if let Ok(mut s) = ui.lock() {
                    s.notice = Some(
                        "Tu cuenta necesita Spotify Soloist (borra librespot para actualizar)."
                            .to_string(),
                    );
                    render_dashboard(&s, ansi_enabled);
                }
            }
            logger.log(&format!("[librespot] {}", line));
        } else {
            logger.log(&format!("[librespot] {}", line));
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

fn looks_like_soloist_api_key(s: &str, mc_token: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t == mc_token.trim() {
        return false;
    }
    if t.starts_with("http://") || t.starts_with("https://") {
        return false;
    }
    if t.contains(char::is_whitespace) {
        return false;
    }
    t.len() >= 20 && t.len() <= 256 && t.is_ascii()
}

fn open_url_in_browser(url: &str) {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return;
    }
    let escaped = url.replace('\'', "''");
    let mut cmd = Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-Command",
        &format!("Start-Process '{}'", escaped),
    ]);
    hide_window(&mut cmd);
    let _ = cmd.spawn();
}

fn has_credentials(cache_dir: &Path) -> bool {
    has_file_content(&cache_dir.join("credentials.json"))
}

fn has_file_content(p: &Path) -> bool {
    p.exists() && fs::metadata(p).map(|m| m.len() > 10).unwrap_or(false)
}

fn load_config(path: &Path) -> Option<AppConfig> {
    let text = fs::read_to_string(path).ok()?;
    let mut cfg: AppConfig = serde_json::from_str(&text).ok()?;
    if cfg.token.trim().is_empty() || cfg.name.trim().is_empty() {
        return None;
    }
    if cfg.server_url.trim().is_empty()
        || (!cfg.server_url.starts_with("http://") && !cfg.server_url.starts_with("https://"))
    {
        cfg.server_url = DEFAULT_SERVER_URL.to_string();
    }
    Some(cfg)
}

fn save_config(path: &Path, cfg: &AppConfig) {
    if let Ok(text) = serde_json::to_string_pretty(cfg) {
        let _ = fs::write(path, text);
    }
}

fn prompt_with_hub(stdin_hub: &mut StdinHub, msg: &str) -> String {
    print!("{}", msg);
    let _ = io::stdout().flush();
    stdin_hub.read_line_blocking()
}

fn pause_exit(theme: &Theme, stdin_hub: &mut StdinHub) {
    println!();
    let _ = prompt_with_hub(
        stdin_hub,
        &format!("  {}", theme.gray("Pulsa Enter para cerrar...")),
    );
}

fn is_no(s: &str) -> bool {
    matches!(s.to_lowercase().as_str(), "n" | "no")
}

// --- UTILIDADES NATIVAS DE WINDOWS (sin crates extra) ---
#[cfg(windows)]
fn hide_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_window(_cmd: &mut Command) {}

#[cfg(windows)]
fn init_console_ui(title: &str) -> bool {
    use std::ffi::c_void;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    const CP_UTF8: u32 = 65001;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
        fn GetConsoleMode(h_console_handle: *mut c_void, lp_mode: *mut u32) -> i32;
        fn SetConsoleMode(h_console_handle: *mut c_void, dw_mode: u32) -> i32;
        fn SetConsoleTitleW(lp_console_title: *const u16) -> i32;
        fn SetConsoleOutputCP(w_code_page_id: u32) -> i32;
    }

    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetConsoleTitleW(wide.as_ptr());
        let _ = SetConsoleOutputCP(CP_UTF8);
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if handle.is_null() || handle == (-1isize) as *mut c_void {
            return false;
        }
        let mut mode: u32 = 0;
        if GetConsoleMode(handle, &mut mode) == 0 {
            return false;
        }
        SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}

#[cfg(not(windows))]
fn init_console_ui(_title: &str) -> bool {
    true
}

#[cfg(windows)]
fn read_clipboard() -> Option<String> {
    use std::ffi::c_void;
    const CF_UNICODETEXT: u32 = 13;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(h_wnd_new_owner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(u_format: u32) -> *mut c_void;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalLock(h_mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(h_mem: *mut c_void) -> i32;
    }

    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            let _ = CloseClipboard();
            return None;
        }
        let ptr = GlobalLock(handle) as *const u16;
        if ptr.is_null() {
            let _ = CloseClipboard();
            return None;
        }

        let mut len = 0usize;
        const MAX_CHARS: usize = 2048;
        while len < MAX_CHARS && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let text = String::from_utf16_lossy(slice).trim().to_string();

        let _ = GlobalUnlock(handle);
        let _ = CloseClipboard();

        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }
}

#[cfg(not(windows))]
fn read_clipboard() -> Option<String> {
    None
}

#[cfg(windows)]
fn local_hhmm() -> String {
    let (h, m, _) = win_local_time();
    format!("{:02}:{:02}", h, m)
}

#[cfg(windows)]
fn local_hhmmss() -> String {
    let (h, m, s) = win_local_time();
    format!("{:02}:{:02}:{:02}", h, m, s)
}

#[cfg(windows)]
fn win_local_time() -> (u16, u16, u16) {
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTime);
    }
    let mut st = SystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    unsafe {
        GetLocalTime(&mut st);
    }
    (st.hour, st.minute, st.second)
}

#[cfg(not(windows))]
fn local_hhmm() -> String {
    "00:00".to_string()
}

#[cfg(not(windows))]
fn local_hhmmss() -> String {
    "00:00:00".to_string()
}

// --- PROTECCIONES AUTOMÁTICAS (ZIP, INSTANCIA ÚNICA, PROCESOS COLGADOS, RESTOS) ---
fn looks_like_running_from_zip_temp(exe_dir: &Path) -> bool {
    let low = exe_dir.to_string_lossy().to_lowercase();
    (low.contains("\\appdata\\local\\temp\\") || low.contains("\\temp\\"))
        && (low.contains(".zip\\") || low.contains(".zip"))
}

fn cleanup_leftover_files(exe_dir: &Path, logger: &AppLogger) {
    let old_bin = exe_dir.join("soloist.exe.old");
    if old_bin.exists() {
        let _ = clear_readonly(&old_bin);
        if fs::remove_file(&old_bin).is_ok() {
            logger.log("Limpiado archivo temporal soloist.exe.old.");
        }
    }
    if let Ok(entries) = fs::read_dir(exe_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    let low = name.to_lowercase();
                    if low.starts_with("soloist") && low.ends_with(".zip") {
                        let _ = fs::remove_file(&p);
                        logger.log(&format!("Limpiado zip temporal: {}", name));
                    }
                }
            }
        }
    }
}

fn rescue_misplaced_soloist(exe_dir: &Path, logger: &AppLogger) {
    let target = exe_dir.join("soloist.exe");
    if target.exists() {
        return;
    }
    let Ok(entries) = fs::read_dir(exe_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let dir_name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_lowercase();
        if dir_name == "soloist_data" || dir_name == "cache" {
            continue;
        }
        let candidate = dir.join("soloist.exe");
        if candidate.exists()
            && fs::metadata(&candidate)
                .map(|m| m.len() >= MIN_SOLOIST_BYTES)
                .unwrap_or(false)
        {
            if fs::rename(&candidate, &target).is_ok() || fs::copy(&candidate, &target).is_ok() {
                logger.log(&format!(
                    "Rescatado soloist.exe desde subcarpeta '{}'.",
                    dir_name
                ));
                return;
            }
        }
    }
}

fn clear_readonly(path: &Path) -> io::Result<()> {
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_readonly(false);
    fs::set_permissions(path, perms)
}

#[cfg(windows)]
fn stop_local_soloist_processes(exe_dir: &Path, logger: &AppLogger) {
    let target_exe = exe_dir.join("soloist.exe").to_string_lossy().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference = 'SilentlyContinue'\n\
         $target = '{target}'\n\
         $procs = Get-CimInstance Win32_Process -Filter \"Name='soloist.exe'\"\n\
         foreach ($p in $procs) {{\n\
           if ($p.ExecutablePath -and ($p.ExecutablePath -ieq $target)) {{\n\
             Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue\n\
             Write-Output ('KILLED:' + $p.ProcessId)\n\
           }}\n\
         }}",
        target = target_exe
    );
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_window(&mut cmd);
    if let Ok(out) = cmd.output() {
        let txt = String::from_utf8_lossy(&out.stdout);
        for line in txt.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                logger.log(&format!("Cerrado proceso previo de soloist ({}).", trimmed));
            }
        }
        if !txt.trim().is_empty() {
            thread::sleep(Duration::from_millis(500));
        }
    }
}

#[cfg(not(windows))]
fn stop_local_soloist_processes(_exe_dir: &Path, _logger: &AppLogger) {}

#[cfg(windows)]
struct SingleInstanceGuard {
    handle: *mut std::ffi::c_void,
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            #[link(name = "kernel32")]
            extern "system" {
                fn CloseHandle(h_object: *mut std::ffi::c_void) -> i32;
            }
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(windows)]
fn acquire_single_instance_guard() -> Option<SingleInstanceGuard> {
    use std::ffi::c_void;
    const ERROR_ALREADY_EXISTS: u32 = 183;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *mut c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn GetLastError() -> u32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    let name: Vec<u16> = "Local\\CornetaSpotify_Instance"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null_mut(), 1, name.as_ptr());
        if handle.is_null() {
            return Some(SingleInstanceGuard {
                handle: std::ptr::null_mut(),
            });
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard { handle })
    }
}

#[cfg(not(windows))]
struct SingleInstanceGuard;

#[cfg(not(windows))]
fn acquire_single_instance_guard() -> Option<SingleInstanceGuard> {
    Some(SingleInstanceGuard)
}

// --- ANTI-VPN / ANTI-RADMIN: PUENTE mDNS POR INTERFAZ REAL + FIREWALL + JOB OBJECT ---
#[derive(Debug, Clone, Deserialize, Default)]
struct NetInterfaceInfo {
    #[serde(default)]
    alias: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    ip: String,
    #[serde(default)]
    metric: u32,
    #[serde(default)]
    has_gateway: bool,
    #[serde(default)]
    category: String,
}

#[derive(Debug, Clone, Default)]
struct NetworkSummary {
    lan_interfaces: Vec<NetInterfaceInfo>,
    vpn_interfaces: Vec<NetInterfaceInfo>,
    vpn_taking_priority: bool,
    firewall_soloist_ok: bool,
    firewall_corneta_ok: bool,
    is_admin: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct RawNetReport {
    #[serde(default)]
    interfaces: Vec<NetInterfaceInfo>,
    #[serde(default)]
    fw_soloist: bool,
    #[serde(default)]
    fw_corneta: bool,
    #[serde(default)]
    is_admin: bool,
}

fn is_vpn_or_virtual_iface(iface: &NetInterfaceInfo) -> bool {
    let text = format!("{} {}", iface.alias, iface.description).to_lowercase();
    const KEYWORDS: &[&str] = &[
        "radmin",
        "hamachi",
        "tailscale",
        "zerotier",
        "wireguard",
        "openvpn",
        "wintun",
        "tap-",
        "tap ",
        "tun",
        "vpn",
        "proton",
        "nordlynx",
        "mullvad",
        "expressvpn",
        "surfshark",
        "cyberghost",
        "softether",
        "vmware",
        "virtualbox",
        "vbox",
        "vethernet",
        "hyper-v",
        "bluetooth",
        "pseudo",
        "teredo",
        "loopback",
        "docker",
        "wsl",
        "npcap",
        "anyconnect",
        "fortinet",
        "pangp",
        "globalprotect",
        "pulse secure",
    ];
    KEYWORDS.iter().any(|k| text.contains(k))
}

fn is_usable_ipv4(ip: &str) -> Option<Ipv4Addr> {
    let parsed: Ipv4Addr = ip.trim().parse().ok()?;
    let o = parsed.octets();
    if parsed.is_loopback() || parsed.is_unspecified() || (o[0] == 169 && o[1] == 254) {
        return None;
    }
    Some(parsed)
}

#[cfg(windows)]
fn discover_network_info(exe_dir: &Path, soloist_bin: &Path, logger: &AppLogger) -> NetworkSummary {
    let self_exe = env::current_exe().unwrap_or_else(|_| exe_dir.join("CornetaSpotify.exe"));
    let soloist_esc = soloist_bin.to_string_lossy().replace('\'', "''");
    let corneta_esc = self_exe.to_string_lossy().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference = 'SilentlyContinue'\n\
         $ifaces = @()\n\
         $ips = Get-NetIPAddress -AddressFamily IPv4 | Where-Object {{ $_.IPAddress -ne '127.0.0.1' -and $_.IPAddress -notlike '169.254.*' }}\n\
         foreach ($ip in $ips) {{\n\
           $ni = Get-NetIPInterface -InterfaceIndex $ip.InterfaceIndex -AddressFamily IPv4 | Select-Object -First 1\n\
           if (-not $ni -or $ni.ConnectionState -ne 'Connected') {{ continue }}\n\
           $ad = Get-NetAdapter -InterfaceIndex $ip.InterfaceIndex | Select-Object -First 1\n\
           $gw = Get-NetRoute -InterfaceIndex $ip.InterfaceIndex -DestinationPrefix '0.0.0.0/0' | Select-Object -First 1\n\
           $pr = Get-NetConnectionProfile -InterfaceIndex $ip.InterfaceIndex | Select-Object -First 1\n\
           $ifaces += @{{\n\
             alias = [string]$ip.InterfaceAlias\n\
             description = [string]$(if ($ad) {{ $ad.InterfaceDescription }} else {{ '' }})\n\
             ip = [string]$ip.IPAddress\n\
             metric = [uint32]$(if ($ni.InterfaceMetric) {{ $ni.InterfaceMetric }} else {{ 999 }})\n\
             has_gateway = [bool]($null -ne $gw)\n\
             category = [string]$(if ($pr) {{ $pr.NetworkCategory }} else {{ 'Unknown' }})\n\
           }}\n\
         }}\n\
         function Test-FwAllow([string]$prog) {{\n\
           $filters = Get-NetFirewallApplicationFilter | Where-Object {{ $_.Program -and ($_.Program -ieq $prog) }}\n\
           foreach ($f in $filters) {{\n\
             $r = $f | Get-NetFirewallRule\n\
             if ($r -and $r.Enabled -eq 'True' -and $r.Direction -eq 'Inbound' -and $r.Action -eq 'Allow') {{ return $true }}\n\
           }}\n\
           return $false\n\
         }}\n\
         $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)\n\
         $out = @{{\n\
           interfaces = @($ifaces)\n\
           fw_soloist = [bool](Test-FwAllow '{soloist}')\n\
           fw_corneta = [bool](Test-FwAllow '{corneta}')\n\
           is_admin = [bool]$isAdmin\n\
         }}\n\
         $out | ConvertTo-Json -Depth 4 -Compress",
        soloist = soloist_esc,
        corneta = corneta_esc
    );

    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_window(&mut cmd);

    let raw = match cmd.output() {
        Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        Err(e) => {
            logger.log(&format!("No se pudo inspeccionar interfaces de red: {}", e));
            return NetworkSummary::default();
        }
    };
    let report: RawNetReport = match serde_json::from_str(&raw) {
        Ok(r) => r,
        Err(e) => {
            logger.log(&format!("Error leyendo JSON de red: {}", e));
            return NetworkSummary::default();
        }
    };

    let mut lan_interfaces = Vec::new();
    let mut vpn_interfaces = Vec::new();
    for iface in report.interfaces {
        if is_usable_ipv4(&iface.ip).is_none() {
            continue;
        }
        if is_vpn_or_virtual_iface(&iface) {
            vpn_interfaces.push(iface);
        } else {
            lan_interfaces.push(iface);
        }
    }

    lan_interfaces.sort_by(|a, b| b.has_gateway.cmp(&a.has_gateway).then(a.metric.cmp(&b.metric)));
    let best_lan_metric = lan_interfaces.first().map(|i| i.metric).unwrap_or(u32::MAX);
    let vpn_taking_priority = vpn_interfaces.iter().any(|v| v.metric < best_lan_metric);

    NetworkSummary {
        lan_interfaces,
        vpn_interfaces,
        vpn_taking_priority,
        firewall_soloist_ok: report.fw_soloist,
        firewall_corneta_ok: report.fw_corneta,
        is_admin: report.is_admin,
    }
}

#[cfg(not(windows))]
fn discover_network_info(_exe_dir: &Path, _soloist_bin: &Path, _logger: &AppLogger) -> NetworkSummary {
    NetworkSummary::default()
}

#[cfg(windows)]
fn build_firewall_script(exe_dir: &Path, soloist_bin: &Path) -> String {
    let self_exe = env::current_exe().unwrap_or_else(|_| exe_dir.join("CornetaSpotify.exe"));
    let soloist_esc = soloist_bin.to_string_lossy().replace('\'', "''");
    let corneta_esc = self_exe.to_string_lossy().replace('\'', "''");
    format!(
        "$ErrorActionPreference = 'SilentlyContinue'\n\
         Remove-NetFirewallRule -DisplayName 'CornetaJBL Soloist TCP' -ErrorAction SilentlyContinue\n\
         Remove-NetFirewallRule -DisplayName 'CornetaJBL Soloist UDP' -ErrorAction SilentlyContinue\n\
         Remove-NetFirewallRule -DisplayName 'CornetaJBL mDNS UDP' -ErrorAction SilentlyContinue\n\
         $ErrorActionPreference = 'Stop'\n\
         New-NetFirewallRule -DisplayName 'CornetaJBL Soloist TCP' -Direction Inbound -Protocol TCP -Program '{soloist}' -Action Allow -Profile Domain,Private,Public | Out-Null\n\
         New-NetFirewallRule -DisplayName 'CornetaJBL Soloist UDP' -Direction Inbound -Protocol UDP -Program '{soloist}' -Action Allow -Profile Domain,Private,Public | Out-Null\n\
         New-NetFirewallRule -DisplayName 'CornetaJBL mDNS UDP' -Direction Inbound -Protocol UDP -LocalPort 5353 -Program '{corneta}' -Action Allow -Profile Domain,Private,Public | Out-Null",
        soloist = soloist_esc,
        corneta = corneta_esc
    )
}

#[cfg(windows)]
fn add_firewall_rules_directly(exe_dir: &Path, soloist_bin: &Path, logger: &AppLogger) -> bool {
    let script = build_firewall_script(exe_dir, soloist_bin);
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_window(&mut cmd);
    match cmd.output() {
        Ok(o) if o.status.success() => {
            logger.log("Reglas de Firewall creadas automáticamente (modo Administrador).");
            true
        }
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            logger.log(&format!("No se pudieron crear reglas de Firewall: {}", err.trim()));
            false
        }
        Err(e) => {
            logger.log(&format!("Error ejecutando Firewall PowerShell: {}", e));
            false
        }
    }
}

#[cfg(windows)]
fn request_firewall_rules(exe_dir: &Path, soloist_bin: &Path, logger: &AppLogger) -> bool {
    let tmp_script = env::temp_dir().join("corneta_firewall_setup.ps1");
    let script = build_firewall_script(exe_dir, soloist_bin);
    if fs::write(&tmp_script, script).is_err() {
        return false;
    }
    let tmp_esc = tmp_script.to_string_lossy().replace('\'', "''");
    let launcher = format!(
        "try {{ $f = '\"' + '{file}' + '\"'; $p = Start-Process powershell -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File',$f -Verb RunAs -Wait -PassThru; exit $p.ExitCode }} catch {{ exit 1 }}",
        file = tmp_esc
    );
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &launcher])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_window(&mut cmd);
    let ok = cmd.status().map(|st| st.success()).unwrap_or(false);
    let _ = fs::remove_file(&tmp_script);
    if ok {
        logger.log("Reglas de Firewall de Windows creadas correctamente.");
    } else {
        logger.log("Permiso UAC de Firewall cancelado o fallido.");
    }
    ok
}

#[cfg(not(windows))]
fn add_firewall_rules_directly(_exe_dir: &Path, _soloist_bin: &Path, _logger: &AppLogger) -> bool {
    true
}

#[cfg(not(windows))]
fn request_firewall_rules(_exe_dir: &Path, _soloist_bin: &Path, _logger: &AppLogger) -> bool {
    false
}

fn find_spotify_desktop_exe() -> Option<PathBuf> {
    if let Ok(appdata) = env::var("APPDATA") {
        let p = PathBuf::from(appdata).join("Spotify").join("Spotify.exe");
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(local) = env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local)
            .join("Microsoft")
            .join("WindowsApps")
            .join("Spotify.exe");
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn open_spotify_desktop(logger: &AppLogger) -> bool {
    let Some(exe) = find_spotify_desktop_exe() else {
        return false;
    };
    let mut cmd = Command::new(&exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.spawn() {
        Ok(_) => {
            logger.log(&format!("Abierta app de escritorio de Spotify: {}", exe.display()));
            true
        }
        Err(e) => {
            logger.log(&format!("No se pudo abrir Spotify Desktop: {}", e));
            false
        }
    }
}

fn check_soloist_logged_in(soloist_bin: &Path, data_dir: &Path) -> Option<bool> {
    let mut cmd = Command::new(soloist_bin);
    cmd.args(["ctl", "status", "--data-dir"])
        .arg(data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_window(&mut cmd);
    let out = cmd.output().ok()?;
    let txt = String::from_utf8_lossy(&out.stdout).to_lowercase();
    if txt.contains("logged in: yes") {
        Some(true)
    } else if txt.contains("logged in: no") {
        Some(false)
    } else {
        None
    }
}

#[cfg(windows)]
fn find_soloist_zeroconf_info(
    soloist_pid: u32,
    data_dir: &Path,
    logger: &AppLogger,
) -> Option<(u16, String)> {
    let ws_port: u16 = fs::read_to_string(data_dir.join("ws.port"))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let script = format!(
        "$ErrorActionPreference = 'SilentlyContinue'\n\
         Get-NetTCPConnection -OwningProcess {pid} -State Listen | Where-Object {{ $_.LocalAddress -eq '0.0.0.0' -or $_.LocalAddress -eq '::' }} | Select-Object -ExpandProperty LocalPort",
        pid = soloist_pid
    );
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_window(&mut cmd);
    let out = cmd.output().ok()?;
    let txt = String::from_utf8_lossy(&out.stdout);
    let fallback_id = fs::read_to_string(data_dir.join(".device_id"))
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    for line in txt.lines() {
        let Ok(port) = line.trim().parse::<u16>() else {
            continue;
        };
        if port == 0 || port == ws_port {
            continue;
        }
        let url = format!("http://127.0.0.1:{}/zc?action=getInfo", port);
        if let Ok(resp) = ureq::get(&url).timeout(Duration::from_secs(2)).call() {
            if let Ok(val) = resp.into_json::<Value>() {
                let dev_id = val
                    .get("deviceID")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&fallback_id)
                    .trim()
                    .to_string();
                if !dev_id.is_empty() {
                    logger.log(&format!(
                        "Zeroconf local detectado en puerto {} (deviceID={}).",
                        port, dev_id
                    ));
                    return Some((port, dev_id));
                }
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn find_soloist_zeroconf_info(
    _soloist_pid: u32,
    _data_dir: &Path,
    _logger: &AppLogger,
) -> Option<(u16, String)> {
    None
}

#[cfg(windows)]
fn open_lan_mdns_socket(lan_ip: Ipv4Addr) -> io::Result<UdpSocket> {
    use std::ffi::c_int;
    use std::os::windows::io::{FromRawSocket, RawSocket};

    const AF_INET: c_int = 2;
    const SOCK_DGRAM: c_int = 2;
    const IPPROTO_UDP: c_int = 17;
    const IPPROTO_IP: c_int = 0;
    const SOL_SOCKET: c_int = 0xFFFF;
    const SO_REUSEADDR: c_int = 0x0004;
    const IP_MULTICAST_IF: c_int = 9; // ws2ipdef.h
    const INVALID_SOCKET: usize = !0usize;

    #[repr(C)]
    struct SockAddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: [u8; 4],
        sin_zero: [u8; 8],
    }

    #[link(name = "ws2_32")]
    extern "system" {
        fn socket(af: c_int, sock_type: c_int, protocol: c_int) -> usize;
        fn setsockopt(
            s: usize,
            level: c_int,
            optname: c_int,
            optval: *const u8,
            optlen: c_int,
        ) -> c_int;
        fn bind(s: usize, name: *const SockAddrIn, namelen: c_int) -> c_int;
        fn closesocket(s: usize) -> c_int;
        fn WSAGetLastError() -> c_int;
    }

    // Asegura que std inicialice Winsock (WSAStartup) de forma segura
    let _ = UdpSocket::bind("127.0.0.1:0");

    let raw = unsafe { socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP) };
    if raw == INVALID_SOCKET {
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }

    let reuse: u32 = 1;
    let res_reuse = unsafe {
        setsockopt(
            raw,
            SOL_SOCKET,
            SO_REUSEADDR,
            (&reuse as *const u32) as *const u8,
            std::mem::size_of::<u32>() as c_int,
        )
    };
    if res_reuse != 0 {
        let code = unsafe { WSAGetLastError() };
        unsafe { closesocket(raw) };
        return Err(io::Error::from_raw_os_error(code));
    }

    let addr = SockAddrIn {
        sin_family: AF_INET as u16,
        sin_port: 5353u16.to_be(),
        sin_addr: lan_ip.octets(),
        sin_zero: [0u8; 8],
    };
    let res_bind = unsafe { bind(raw, &addr, std::mem::size_of::<SockAddrIn>() as c_int) };
    if res_bind != 0 {
        let code = unsafe { WSAGetLastError() };
        unsafe { closesocket(raw) };
        return Err(io::Error::from_raw_os_error(code));
    }

    let ip_octets = lan_ip.octets();
    let res_if = unsafe { setsockopt(raw, IPPROTO_IP, IP_MULTICAST_IF, ip_octets.as_ptr(), 4) };
    if res_if != 0 {
        let code = unsafe { WSAGetLastError() };
        unsafe { closesocket(raw) };
        return Err(io::Error::from_raw_os_error(code));
    }

    let sock = unsafe { UdpSocket::from_raw_socket(raw as RawSocket) };
    sock.join_multicast_v4(&Ipv4Addr::new(224, 0, 0, 251), &lan_ip)?;
    let _ = sock.set_multicast_ttl_v4(255);
    let _ = sock.set_multicast_loop_v4(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(350)));
    Ok(sock)
}

fn push_dns_name(buf: &mut Vec<u8>, name: &str) {
    for label in name.split('.') {
        if label.is_empty() {
            continue;
        }
        let bytes = label.as_bytes();
        let len = bytes.len().min(63);
        buf.push(len as u8);
        buf.extend_from_slice(&bytes[..len]);
    }
    buf.push(0);
}

fn build_mdns_response(
    lan_ip: Ipv4Addr,
    zc_port: u16,
    instance_fqdn: &str,
    host_fqdn: &str,
    ttl: u32,
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(280);
    // Header DNS: ID=0, QR=1|AA=1 (0x8400), QD=0, AN=4, NS=0, AR=0
    pkt.extend_from_slice(&[
        0x00, 0x00, 0x84, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00,
    ]);
    let ttl_bytes = ttl.to_be_bytes();

    // 1. PTR: _spotify-connect._tcp.local. -> <instance_fqdn> (sin cache-flush)
    push_dns_name(&mut pkt, "_spotify-connect._tcp.local.");
    pkt.extend_from_slice(&0x000Cu16.to_be_bytes());
    pkt.extend_from_slice(&0x0001u16.to_be_bytes());
    pkt.extend_from_slice(&ttl_bytes);
    let mut rdata = Vec::new();
    push_dns_name(&mut rdata, instance_fqdn);
    pkt.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&rdata);

    // 2. SRV: <instance_fqdn> -> 0 0 <zc_port> <host_fqdn> (cache-flush)
    push_dns_name(&mut pkt, instance_fqdn);
    pkt.extend_from_slice(&0x0021u16.to_be_bytes());
    pkt.extend_from_slice(&0x8001u16.to_be_bytes());
    pkt.extend_from_slice(&ttl_bytes);
    rdata.clear();
    rdata.extend_from_slice(&0u16.to_be_bytes());
    rdata.extend_from_slice(&0u16.to_be_bytes());
    rdata.extend_from_slice(&zc_port.to_be_bytes());
    push_dns_name(&mut rdata, host_fqdn);
    pkt.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&rdata);

    // 3. TXT: <instance_fqdn> -> CPath=/zc, VERSION=1.0, Stack=SP (cache-flush)
    push_dns_name(&mut pkt, instance_fqdn);
    pkt.extend_from_slice(&0x0010u16.to_be_bytes());
    pkt.extend_from_slice(&0x8001u16.to_be_bytes());
    pkt.extend_from_slice(&ttl_bytes);
    rdata.clear();
    for entry in [b"CPath=/zc".as_slice(), b"VERSION=1.0".as_slice(), b"Stack=SP".as_slice()] {
        rdata.push(entry.len() as u8);
        rdata.extend_from_slice(entry);
    }
    pkt.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&rdata);

    // 4. A: <host_fqdn> -> <lan_ip> (cache-flush)
    push_dns_name(&mut pkt, host_fqdn);
    pkt.extend_from_slice(&0x0001u16.to_be_bytes());
    pkt.extend_from_slice(&0x8001u16.to_be_bytes());
    pkt.extend_from_slice(&ttl_bytes);
    pkt.extend_from_slice(&4u16.to_be_bytes());
    pkt.extend_from_slice(&lan_ip.octets());

    pkt
}

fn read_dns_name(pkt: &[u8], start: usize) -> Option<(String, usize)> {
    let mut pos = start;
    let mut end_pos = None;
    let mut labels = Vec::new();
    let mut jumps = 0usize;

    loop {
        if pos >= pkt.len() {
            return None;
        }
        let len = pkt[pos];
        if len == 0 {
            let next = pos + 1;
            return Some((labels.join(".").to_ascii_lowercase(), end_pos.unwrap_or(next)));
        }
        if (len & 0xC0) == 0xC0 {
            if pos + 1 >= pkt.len() || jumps >= 16 {
                return None;
            }
            let ptr = (((len & 0x3F) as usize) << 8) | (pkt[pos + 1] as usize);
            if end_pos.is_none() {
                end_pos = Some(pos + 2);
            }
            pos = ptr;
            jumps += 1;
            continue;
        }
        if (len & 0xC0) != 0 {
            return None;
        }
        let llen = len as usize;
        let s_start = pos + 1;
        let s_end = s_start + llen;
        if s_end > pkt.len() {
            return None;
        }
        let label = std::str::from_utf8(&pkt[s_start..s_end]).ok()?;
        labels.push(label.to_string());
        pos = s_end;
    }
}

fn parse_dns_questions(pkt: &[u8]) -> Vec<(String, u16, bool)> {
    let mut out = Vec::new();
    if pkt.len() < 12 || (pkt[2] & 0x80) != 0 {
        return out;
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let mut pos = 12usize;
    for _ in 0..qdcount.min(16) {
        let Some((name, next)) = read_dns_name(pkt, pos) else {
            break;
        };
        if next + 4 > pkt.len() {
            break;
        }
        let qtype = u16::from_be_bytes([pkt[next], pkt[next + 1]]);
        let qclass = u16::from_be_bytes([pkt[next + 2], pkt[next + 3]]);
        let unicast = (qclass & 0x8000) != 0;
        out.push((name, qtype, unicast));
        pos = next + 4;
    }
    out
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn run_login_and_mdns_helper(
    soloist_pid: u32,
    exe_dir: PathBuf,
    soloist_bin: PathBuf,
    data_dir: PathBuf,
    ui: Arc<Mutex<DashboardState>>,
    logger: AppLogger,
    stop_flag: Arc<Mutex<bool>>,
    logged_in: Arc<AtomicBool>,
    reannounce: Arc<AtomicBool>,
    ansi_enabled: bool,
) {
    let mcast_dest = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353));
    let mut last_status_check = Instant::now() - Duration::from_secs(10);
    let mut last_net_scan = Instant::now() - Duration::from_secs(60);
    let mut last_announce = Instant::now() - Duration::from_secs(10);
    let mut zc_info: Option<(u16, String)> = None;
    let mut sockets: Vec<(Ipv4Addr, UdpSocket, String, String, String)> = Vec::new();
    let mut logged_waiting = false;
    let mut buf = [0u8; 1500];

    while !stop_flag.lock().map(|v| *v).unwrap_or(true) {
        if logged_in.load(Ordering::Relaxed) {
            break;
        }

        // 1. Verificar periódicamente si Soloist ya quedó vinculado (ctl status)
        if last_status_check.elapsed() >= Duration::from_secs(2) {
            last_status_check = Instant::now();
            match check_soloist_logged_in(&soloist_bin, &data_dir) {
                Some(true) => {
                    logged_in.store(true, Ordering::Relaxed);
                    break;
                }
                Some(false) => {
                    if !logged_waiting {
                        logged_waiting = true;
                        if let Ok(mut s) = ui.lock() {
                            if s.spotify != SpotifyState::Connected {
                                s.spotify = SpotifyState::WaitingLogin;
                                render_dashboard(&s, ansi_enabled);
                            }
                        }
                    }
                }
                None => {}
            }
        }

        // 2. Descubrir puerto Zeroconf y deviceID real de soloist.exe
        if zc_info.is_none() {
            zc_info = find_soloist_zeroconf_info(soloist_pid, &data_dir, &logger);
            if zc_info.is_none() {
                thread::sleep(Duration::from_millis(500));
                continue;
            }
        }
        let (zc_port, ref device_id) = *zc_info.as_ref().unwrap();

        let force_rescan = reannounce.swap(false, Ordering::Relaxed);
        // 3. Escanear interfaces reales (sin VPN/Radmin/APIPA) y estado del Firewall
        if force_rescan || last_net_scan.elapsed() >= Duration::from_secs(20) {
            last_net_scan = Instant::now();
            let mut summary = discover_network_info(&exe_dir, &soloist_bin, &logger);

            if (!summary.firewall_soloist_ok || !summary.firewall_corneta_ok) && summary.is_admin {
                if add_firewall_rules_directly(&exe_dir, &soloist_bin, &logger) {
                    summary.firewall_soloist_ok = true;
                    summary.firewall_corneta_ok = true;
                }
            }

            let short_id: String = device_id
                .to_ascii_lowercase()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(8)
                .collect();
            let short_id = if short_id.is_empty() {
                "corneta".to_string()
            } else {
                short_id
            };
            let instance_fqdn = format!("corneta-{}._spotify-connect._tcp.local.", short_id);
            let host_fqdn = format!("corneta-{}.local.", short_id);
            let raw_dev_fqdn = format!("{}._spotify-connect._tcp.local", device_id.to_ascii_lowercase());

            sockets.clear();
            let mut active_lan_labels = Vec::new();
            for iface in &summary.lan_interfaces {
                let Some(lan_ip) = is_usable_ipv4(&iface.ip) else {
                    continue;
                };
                match open_lan_mdns_socket(lan_ip) {
                    Ok(sock) => {
                        let pkt = build_mdns_response(lan_ip, zc_port, &instance_fqdn, &host_fqdn, 120);
                        let _ = sock.send_to(&pkt, mcast_dest);
                        active_lan_labels.push(format!("{} ({})", iface.alias, lan_ip));
                        sockets.push((
                            lan_ip,
                            sock,
                            instance_fqdn.clone(),
                            host_fqdn.clone(),
                            raw_dev_fqdn.clone(),
                        ));
                    }
                    Err(e) => {
                        logger.log(&format!(
                            "No se pudo abrir mDNS en {} ({}): {}",
                            iface.alias, lan_ip, e
                        ));
                    }
                }
            }

            logger.log(&format!(
                "Red LAN detectada: {:?} | VPNs: {} (prioridad VPN={}) | FW soloist={} corneta={}",
                active_lan_labels,
                summary
                    .vpn_interfaces
                    .iter()
                    .map(|v| format!("{}({})", v.alias, v.ip))
                    .collect::<Vec<_>>()
                    .join(", "),
                summary.vpn_taking_priority,
                summary.firewall_soloist_ok,
                summary.firewall_corneta_ok
            ));

            let net_label = if let Some(first) = summary.lan_interfaces.first() {
                if summary.vpn_taking_priority {
                    format!("{} {} (VPN aislada)", first.alias, first.ip)
                } else if !summary.vpn_interfaces.is_empty() {
                    format!("{} {} (puente LAN activo)", first.alias, first.ip)
                } else {
                    format!("{} {} (anuncio LAN activo)", first.alias, first.ip)
                }
            } else {
                "Solo local (sin Wi-Fi/Ethernet)".to_string()
            };

            let fw_missing = (!summary.firewall_soloist_ok || !summary.firewall_corneta_ok)
                && !summary.lan_interfaces.is_empty();

            if let Ok(mut s) = ui.lock() {
                if !logged_in.load(Ordering::Relaxed) {
                    s.net_status = Some(net_label);
                    s.firewall_needed = fw_missing;
                    if fw_missing {
                        s.notice = Some(
                            "Pulsa F + Enter para permitir el Firewall (si usas el celular)."
                                .to_string(),
                        );
                    } else if s
                        .notice
                        .as_deref()
                        .map(|n| n.contains("Firewall"))
                        .unwrap_or(false)
                    {
                        s.notice = None;
                    }
                    render_dashboard(&s, ansi_enabled);
                }
            }
            last_announce = Instant::now();
        }

        // 4. Anuncio periódico mDNS en cada interfaz real (bypassea VPN / Radmin / métrica)
        if last_announce.elapsed() >= Duration::from_secs(4) {
            last_announce = Instant::now();
            for (lan_ip, sock, inst_fqdn, host_fqdn, _) in &sockets {
                let pkt = build_mdns_response(*lan_ip, zc_port, inst_fqdn, host_fqdn, 120);
                let _ = sock.send_to(&pkt, mcast_dest);
            }
        }

        // 5. Responder consultas mDNS entrantes en cada interfaz real
        if sockets.is_empty() {
            thread::sleep(Duration::from_millis(350));
            continue;
        }
        for (lan_ip, sock, inst_fqdn, host_fqdn, raw_dev_fqdn) in &sockets {
            if stop_flag.lock().map(|v| *v).unwrap_or(true) || logged_in.load(Ordering::Relaxed) {
                break;
            }
            match sock.recv_from(&mut buf) {
                Ok((n, src)) => {
                    let questions = parse_dns_questions(&buf[..n]);
                    let inst_cmp = inst_fqdn.trim_end_matches('.');
                    let host_cmp = host_fqdn.trim_end_matches('.');
                    let mut should_reply = false;
                    let mut want_unicast = false;
                    for (qname, qtype, unicast) in questions {
                        let name_match = qname == "_spotify-connect._tcp.local"
                            || qname == inst_cmp
                            || qname == host_cmp
                            || qname == raw_dev_fqdn.as_str();
                        let type_match = matches!(qtype, 12 | 33 | 16 | 1 | 255);
                        if name_match && type_match {
                            should_reply = true;
                            if unicast {
                                want_unicast = true;
                            }
                        }
                    }
                    if should_reply {
                        let pkt = build_mdns_response(*lan_ip, zc_port, inst_fqdn, host_fqdn, 120);
                        let _ = sock.send_to(&pkt, mcast_dest);
                        if want_unicast {
                            let _ = sock.send_to(&pkt, src);
                        }
                    }
                }
                Err(_) => {}
            }
        }
    }

    // Enviar goodbye (TTL=0) al vincularse o cerrar para limpiar el alias temporal
    if let Some((zc_port, _)) = zc_info {
        for (lan_ip, sock, inst_fqdn, host_fqdn, _) in &sockets {
            let pkt = build_mdns_response(*lan_ip, zc_port, inst_fqdn, host_fqdn, 0);
            let _ = sock.send_to(&pkt, mcast_dest);
        }
    }

    if logged_in.load(Ordering::Relaxed) && !stop_flag.lock().map(|v| *v).unwrap_or(true) {
        logger.log("Spotify vinculado correctamente; puente mDNS LAN detenido.");
        if let Ok(mut s) = ui.lock() {
            s.spotify = SpotifyState::Connected;
            s.firewall_needed = false;
            s.net_status = None;
            if s.notice
                .as_deref()
                .map(|n| n.contains("Firewall"))
                .unwrap_or(false)
            {
                s.notice = None;
            }
            s.push_event("✓ Spotify vinculado".to_string());
            render_dashboard(&s, ansi_enabled);
        }
    }
}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
fn run_login_and_mdns_helper(
    _soloist_pid: u32,
    _exe_dir: PathBuf,
    _soloist_bin: PathBuf,
    _data_dir: PathBuf,
    _ui: Arc<Mutex<DashboardState>>,
    _logger: AppLogger,
    _stop_flag: Arc<Mutex<bool>>,
    _logged_in: Arc<AtomicBool>,
    _reannounce: Arc<AtomicBool>,
    _ansi_enabled: bool,
) {
}

#[cfg(windows)]
struct JobObjectGuard(usize);

#[cfg(windows)]
impl Drop for JobObjectGuard {
    fn drop(&mut self) {
        if self.0 != 0 {
            #[link(name = "kernel32")]
            extern "system" {
                fn CloseHandle(h_object: *mut std::ffi::c_void) -> i32;
            }
            unsafe {
                let _ = CloseHandle(self.0 as *mut std::ffi::c_void);
            }
        }
    }
}

#[cfg(windows)]
fn attach_kill_on_close_job(child: &Child, logger: &AppLogger) -> Option<JobObjectGuard> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: i32 = 9;

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_info_class: i32,
            lp_job_object_info: *const c_void,
            cb_job_object_info_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    unsafe {
        let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut info = JobObjectExtendedLimitInformation::default();
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok_set = SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
            (&info as *const JobObjectExtendedLimitInformation) as *const c_void,
            std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
        );
        if ok_set == 0 {
            let _ = CloseHandle(job);
            logger.log("Aviso: no se pudo configurar Job Object kill-on-close.");
            return None;
        }
        let proc_handle = child.as_raw_handle() as *mut c_void;
        let ok_assign = AssignProcessToJobObject(job, proc_handle);
        if ok_assign == 0 {
            let _ = CloseHandle(job);
            logger.log("Aviso: no se pudo asignar soloist.exe al Job Object.");
            return None;
        }
        Some(JobObjectGuard(job as usize))
    }
}

#[cfg(not(windows))]
struct JobObjectGuard;

#[cfg(not(windows))]
fn attach_kill_on_close_job(_child: &Child, _logger: &AppLogger) -> Option<JobObjectGuard> {
    None
}
