use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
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
const SPOTIFY_WEB_URL: &str = "https://open.spotify.com";
const SPOTIFY_PAIR_URL: &str = "https://spotify.com/pair";
const GO_LIBRESPOT_RELEASE_API: &str =
    "https://api.github.com/repos/devgianlu/go-librespot/releases/latest";
const MIN_GO_LIBRESPOT_BYTES: u64 = 1_000_000;
const MSYS2_MINGW64_BASE_URL: &str = "https://repo.msys2.org/mingw/mingw64/";
const MSYS2_MINGW64_DB_URL: &str = "https://repo.msys2.org/mingw/mingw64/mingw64.db";
const MIN_RUNTIME_DLL_BYTES: u64 = 4_096;
const MAX_MSYS2_ARCHIVE_BYTES: u64 = 32 * 1024 * 1024;
const WINDOWS_STATUS_DLL_NOT_FOUND: u32 = 0xC0000135;

struct DllPackageSpec {
    package: &'static str,
    dlls: &'static [&'static str],
}

// Dependencias verificadas por tabla de importaciones PE de go-librespot.exe (windows/amd64):
//   Directas:    libFLAC.dll, libmpg123-0.dll, libvorbis-0.dll, libvorbisenc-2.dll
//   Transitivas: libogg-0.dll (libvorbis/libFLAC), libwinpthread-1.dll (libFLAC)
// Soloist (soloist.exe) solo importa DLLs nativas de Windows y no requiere paquetes externos.
const GO_LIBRESPOT_DLL_PACKAGES: &[DllPackageSpec] = &[
    DllPackageSpec {
        package: "mingw-w64-x86_64-libogg",
        dlls: &["libogg-0.dll"],
    },
    DllPackageSpec {
        package: "mingw-w64-x86_64-libvorbis",
        dlls: &["libvorbis-0.dll", "libvorbisenc-2.dll"],
    },
    DllPackageSpec {
        package: "mingw-w64-x86_64-flac",
        dlls: &["libFLAC.dll"],
    },
    DllPackageSpec {
        package: "mingw-w64-x86_64-mpg123",
        dlls: &["libmpg123-0.dll"],
    },
    DllPackageSpec {
        package: "mingw-w64-x86_64-libwinpthread",
        dlls: &["libwinpthread-1.dll"],
    },
];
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
    #[serde(default)]
    id: String,
    server_url: String,
    name: String,
    token: String,
    #[serde(default)]
    engine: String, // "soloist" | "golibrespot"
    #[serde(default)]
    soloist_key_configured: bool,
    #[serde(default)]
    soloist_etag: String,
    #[serde(default)]
    soloist_content_length: u64,
    #[serde(default)]
    soloist_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MultiConfigFile {
    profiles: Vec<AppConfig>,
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

#[derive(Clone, PartialEq)]
enum LiveAudioState {
    Disabled,
    Connecting,
    Active,
    Fallback,
}

struct DashboardState {
    device_name: String,
    server: ServerState,
    spotify: SpotifyState,
    mute: MuteState,
    live_audio: LiveAudioState,
    title: String,
    artist: String,
    playback: String, // "playing" | "paused" | "stopped" | "idle"
    volume: Option<i32>,
    position_ms: u64,
    duration_ms: u64,
    recent: VecDeque<String>,
    notice: Option<String>,
    net_status: Option<String>,
    pair_code: Option<String>,
    firewall_needed: bool,
    spotify_desktop_installed: bool,
    soloist_version: String,
    engine_label: String,
    theme: Theme,
}

impl DashboardState {
    fn new(
        device_name: String,
        soloist_version: String,
        engine_label: String,
        live_enabled: bool,
        ansi_enabled: bool,
    ) -> Self {
        Self {
            device_name,
            server: ServerState::Checking,
            spotify: SpotifyState::Starting,
            mute: MuteState::Pending,
            live_audio: if live_enabled {
                LiveAudioState::Connecting
            } else {
                LiveAudioState::Disabled
            },
            title: String::new(),
            artist: String::new(),
            playback: "idle".to_string(),
            volume: None,
            position_ms: 0,
            duration_ms: 0,
            recent: VecDeque::with_capacity(4),
            notice: None,
            net_status: None,
            pair_code: None,
            firewall_needed: false,
            spotify_desktop_installed: find_spotify_desktop_exe().is_some(),
            soloist_version,
            engine_label,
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
    let force_reset = args.iter().any(|a| a == "--reset");
    let force_update = args.iter().any(|a| a == "--update");
    let verbose = args.iter().any(|a| a == "--verbose");
    let no_mute = args.iter().any(|a| a == "--no-mute");
    let no_live = args.iter().any(|a| a == "--no-live");
    let mut forced_engine: Option<String> = None;
    let mut forced_profile: Option<String> = None;
    for i in 0..args.len() {
        if args[i] == "--pair" || args[i] == "--web" {
            forced_engine = Some("golibrespot".to_string());
        } else if args[i] == "--engine" {
            if let Some(val) = args.get(i + 1) {
                let low = val.trim().to_ascii_lowercase();
                if low == "soloist" || low == "golibrespot" || low == "go-librespot" {
                    forced_engine = Some(if low == "soloist" {
                        "soloist".to_string()
                    } else {
                        "golibrespot".to_string()
                    });
                }
            }
        } else if args[i] == "--profile" {
            if let Some(val) = args.get(i + 1) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    forced_profile = Some(trimmed.to_string());
                }
            }
        }
    }
    run_app(
        force_reset,
        force_update,
        verbose,
        no_mute,
        no_live,
        forced_engine,
        forced_profile,
    );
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

fn is_spotify_placeholder(uri: &str, title: &str, artist: &str) -> bool {
    let low_uri = uri.trim().to_ascii_lowercase();
    if low_uri.contains("spotify:media:") {
        return true;
    }
    let low_title = title.trim().to_ascii_lowercase();
    let low_artist = artist.trim().to_ascii_lowercase();
    (low_title == "up next" || low_title == "dj")
        && (low_artist.is_empty() || low_artist == "n/a")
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

// --- MODO APP PRINCIPAL (soporta múltiples cornetas por PC en ventanas independientes) ---
fn run_app(
    force_reset: bool,
    force_update: bool,
    verbose: bool,
    no_mute: bool,
    no_live: bool,
    forced_engine: Option<String>,
    forced_profile: Option<String>,
) {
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
        println!("  {} Cierra esta ventana.", theme.bold_green("1."));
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

    let bootstrap_logger = AppLogger::new(&exe_dir, verbose);
    let cfg_path = exe_dir.join("config.json");
    let cache_dir = exe_dir.join("cache");
    let profiles_root = exe_dir.join("profiles");

    cleanup_leftover_files(&exe_dir, &bootstrap_logger);
    rescue_misplaced_soloist(&exe_dir, &bootstrap_logger);

    if force_reset {
        stop_local_engine_processes(&exe_dir, None, &bootstrap_logger);
        let _ = fs::remove_file(&cfg_path);
        let _ = fs::remove_dir_all(&cache_dir);
        let _ = fs::remove_dir_all(exe_dir.join("soloist_data"));
        let _ = fs::remove_dir_all(exe_dir.join("golibrespot_data"));
        let _ = fs::remove_dir_all(&profiles_root);
        bootstrap_logger.log("Configuración reiniciada con --reset.");
    }

    let soloist_bin = exe_dir.join("soloist.exe");
    let golib_bin = exe_dir.join("go-librespot.exe");

    // Elegir o crear corneta (1 sola => entra directo; 2+ => menú rápido; --profile => directo)
    let mut cfg = match select_startup_profile(
        &cfg_path,
        forced_profile.as_deref(),
        &theme,
        &bootstrap_logger,
        ansi_enabled,
        &mut stdin_hub,
    ) {
        Some(c) => c,
        None => {
            pause_exit(&theme, &mut stdin_hub);
            return;
        }
    };

    // Evitar abrir LA MISMA corneta dos veces, pero permitir varias distintas en paralelo
    let mut _instance_guard = match acquire_single_instance_guard(&cfg.id) {
        Some(g) => g,
        None => {
            print_header(
                &theme,
                ansi_enabled,
                "Esa corneta ya está abierta",
                &format!("'{}' ya tiene una ventana activa en esta PC", cfg.name),
            );
            println!(
                "  {}",
                theme.gray("Si quieres usar otra corneta a la vez, abre de nuevo y elige otro perfil o [A].")
            );
            pause_exit(&theme, &mut stdin_hub);
            return;
        }
    };

    let (mut soloist_data_dir, mut golib_data_dir, mut log_dir) = profile_dirs(&exe_dir, &cfg.id);
    let _ = fs::create_dir_all(&log_dir);
    let mut logger = AppLogger::new(&log_dir, verbose);
    set_console_title(&format!("CornetaSpotify • {}", cfg.name));

    // Normalizar motor
    if let Some(eng) = forced_engine {
        cfg.engine = eng;
        save_config(&cfg_path, &cfg);
    } else if cfg.engine != "soloist" && cfg.engine != "golibrespot" {
        cfg.engine = "soloist".to_string();
        save_config(&cfg_path, &cfg);
    }

    // Bucle principal de motores (permite cambiar en caliente entre soloist <-> go-librespot y cornetas)
    let mut golib_force_update = force_update;
    let mut golib_dll_retries: u32 = 0;
    let mut soloist_deps_logged = false;
    loop {
        if cfg.engine == "golibrespot" {
            let do_update = golib_force_update;
            golib_force_update = false;
            if do_update {
                stop_local_engine_processes(&exe_dir, None, &logger);
            }
            if !ensure_go_librespot_available(
                &exe_dir,
                &golib_bin,
                do_update,
                &theme,
                &logger,
                ansi_enabled,
            ) {
                print_header(
                    &theme,
                    ansi_enabled,
                    "No se pudo preparar el modo navegador",
                    "Volviendo al motor Spotify Soloist",
                );
                thread::sleep(Duration::from_secs(2));
                cfg.engine = "soloist".to_string();
                save_config(&cfg_path, &cfg);
                continue;
            }

            stop_local_engine_processes(&exe_dir, Some(&golib_data_dir), &logger);
            let outcome = run_go_librespot_speaker(
                &exe_dir,
                &golib_bin,
                &golib_data_dir,
                &cfg,
                &logger,
                ansi_enabled,
                no_mute,
                no_live,
                &mut stdin_hub,
            );
            match outcome {
                EngineExit::Normal => break,
                EngineExit::SwitchEngine(target) => {
                    golib_dll_retries = 0;
                    cfg.engine = target;
                    save_config(&cfg_path, &cfg);
                    continue;
                }
                EngineExit::ManageProfiles => {
                    if let Some(next_cfg) = manage_profiles_menu(
                        &cfg_path,
                        &cfg,
                        &theme,
                        &logger,
                        ansi_enabled,
                        &mut stdin_hub,
                    ) {
                        if next_cfg.id != cfg.id {
                            if let Some(g) = acquire_single_instance_guard(&next_cfg.id) {
                                _instance_guard = g;
                                cfg = next_cfg;
                                let (sdir, gdir, ldir) = profile_dirs(&exe_dir, &cfg.id);
                                soloist_data_dir = sdir;
                                golib_data_dir = gdir;
                                log_dir = ldir;
                                let _ = fs::create_dir_all(&log_dir);
                                logger = AppLogger::new(&log_dir, verbose);
                                set_console_title(&format!("CornetaSpotify • {}", cfg.name));
                                golib_dll_retries = 0;
                                soloist_deps_logged = false;
                            } else {
                                open_profile_in_new_window(&next_cfg.id);
                            }
                        }
                    }
                    continue;
                }
                EngineExit::TokenRevoked => {
                    if !prompt_relink_mc_token(&cfg_path, &mut cfg, &soloist_data_dir, &theme, &logger, ansi_enabled, &mut stdin_hub) {
                        break;
                    }
                    continue;
                }
                EngineExit::MissingBinary => {
                    golib_dll_retries += 1;
                    if golib_dll_retries <= 2 {
                        let force_redownload = golib_dll_retries == 2;
                        logger.log(&format!(
                            "go-librespot reportó falta de DLL/dependencia; intentando reparar ({}/2, forzar={})...",
                            golib_dll_retries, force_redownload
                        ));
                        stop_local_engine_processes(&exe_dir, Some(&golib_data_dir), &logger);
                        if ensure_go_librespot_dlls(
                            &exe_dir,
                            force_redownload,
                            &theme,
                            &logger,
                            ansi_enabled,
                        ) {
                            continue;
                        }
                    }
                    print_header(
                        &theme,
                        ansi_enabled,
                        "Faltan librerías (DLL) para go-librespot",
                        "No se pudieron descargar automáticamente; verifica tu conexión",
                    );
                    println!(
                        "  {}",
                        theme.yellow("Puedes reintentar más tarde o usar Spotify Soloist.")
                    );
                    println!(
                        "  {}",
                        theme.gray("Volviendo al motor Spotify Soloist en 3 segundos...")
                    );
                    thread::sleep(Duration::from_secs(3));
                    golib_dll_retries = 0;
                    cfg.engine = "soloist".to_string();
                    save_config(&cfg_path, &cfg);
                    continue;
                }
                EngineExit::Crashed { ran_secs } => {
                    if ran_secs >= 15 {
                        golib_dll_retries = 0;
                    }
                    logger.log("go-librespot.exe terminó inesperadamente; reintentando en 3s...");
                    thread::sleep(Duration::from_secs(3));
                    continue;
                }
                _ => {
                    logger.log("go-librespot.exe terminó inesperadamente; reintentando en 3s...");
                    thread::sleep(Duration::from_secs(3));
                    continue;
                }
            }
        }

        // Motor Spotify Soloist
        if !soloist_deps_logged {
            soloist_deps_logged = true;
            logger.log("Motor 'soloist' seleccionado: solo requiere DLLs del sistema de Windows (0 descargas extra).");
        }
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
        if !use_soloist {
            if ensure_go_librespot_available(
                &exe_dir,
                &golib_bin,
                false,
                &theme,
                &logger,
                ansi_enabled,
            ) {
                cfg.engine = "golibrespot".to_string();
                save_config(&cfg_path, &cfg);
                continue;
            }
            show_soloist_manual_help(&theme, ansi_enabled, &mut stdin_hub);
            break;
        }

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
            break;
        } else {
            cfg.soloist_key_configured = true;
            save_config(&cfg_path, &cfg);
        }

        let mut quick_crashes: u32 = 0;
        let mut switch_to: Option<String> = None;
        let mut manage_profiles_requested = false;
        let mut exit_all = false;
        loop {
            stop_local_engine_processes(&exe_dir, Some(&soloist_data_dir), &logger);
            let outcome = run_soloist_speaker(
                &exe_dir,
                &soloist_bin,
                &soloist_data_dir,
                &cfg,
                &logger,
                ansi_enabled,
                no_mute,
                no_live,
                &mut stdin_hub,
            );
            match outcome {
                EngineExit::Normal => {
                    exit_all = true;
                    break;
                }
                EngineExit::SwitchEngine(target) => {
                    switch_to = Some(target);
                    break;
                }
                EngineExit::ManageProfiles => {
                    manage_profiles_requested = true;
                    break;
                }
                EngineExit::TokenRevoked => {
                    if prompt_relink_mc_token(&cfg_path, &mut cfg, &soloist_data_dir, &theme, &logger, ansi_enabled, &mut stdin_hub) {
                        quick_crashes = 0;
                        continue;
                    }
                    exit_all = true;
                    break;
                }
                EngineExit::MissingBinary => {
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
                        exit_all = true;
                        break;
                    }
                    quick_crashes += 1;
                    if quick_crashes >= 2 {
                        exit_all = true;
                        break;
                    }
                }
                EngineExit::MaybeInvalidKey => {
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
                        exit_all = true;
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
                    exit_all = true;
                    break;
                }
                EngineExit::Crashed { ran_secs } => {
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
                        exit_all = true;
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
        if manage_profiles_requested {
            if let Some(next_cfg) = manage_profiles_menu(
                &cfg_path,
                &cfg,
                &theme,
                &logger,
                ansi_enabled,
                &mut stdin_hub,
            ) {
                if next_cfg.id != cfg.id {
                    if let Some(g) = acquire_single_instance_guard(&next_cfg.id) {
                        _instance_guard = g;
                        cfg = next_cfg;
                        let (sdir, gdir, ldir) = profile_dirs(&exe_dir, &cfg.id);
                        soloist_data_dir = sdir;
                        golib_data_dir = gdir;
                        log_dir = ldir;
                        let _ = fs::create_dir_all(&log_dir);
                        logger = AppLogger::new(&log_dir, verbose);
                        set_console_title(&format!("CornetaSpotify • {}", cfg.name));
                        golib_dll_retries = 0;
                        soloist_deps_logged = false;
                    } else {
                        open_profile_in_new_window(&next_cfg.id);
                    }
                }
            }
            continue;
        }
        if let Some(target) = switch_to {
            cfg.engine = target;
            save_config(&cfg_path, &cfg);
            continue;
        }
        if exit_all {
            break;
        }
    }

    pause_exit(&theme, &mut stdin_hub);
}

#[allow(clippy::too_many_arguments)]
fn prompt_relink_mc_token(
    cfg_path: &Path,
    cfg: &mut AppConfig,
    soloist_data_dir: &Path,
    theme: &Theme,
    logger: &AppLogger,
    ansi_enabled: bool,
    stdin_hub: &mut StdinHub,
) -> bool {
    print_header(
        theme,
        ansi_enabled,
        "Tu token de Minecraft cambió",
        "Necesitamos copiar tu token nuevo (tu Spotify sigue intacto)",
    );
    let _ = fs::remove_file(cfg_path);
    match setup_wizard(cfg_path, theme, logger, ansi_enabled, stdin_hub) {
        Some(new_cfg) => {
            cfg.token = new_cfg.token;
            cfg.name = new_cfg.name;
            cfg.soloist_key_configured =
                has_file_content(&soloist_data_dir.join("credentials").join("api_key"));
            save_config(cfg_path, cfg);
            true
        }
        None => false,
    }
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
                    let existing_profiles = load_profiles(cfg_path);
                    let id = next_profile_id(&device, &existing_profiles);
                    let cfg = AppConfig {
                        id,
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
                    let existing_profiles = load_profiles(cfg_path);
                    let name = "Mi Corneta Uneflix".to_string();
                    let id = next_profile_id(&name, &existing_profiles);
                    let cfg = AppConfig {
                        id,
                        server_url,
                        name,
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
            bring_terminal_to_front();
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
                    let existing_profiles = load_profiles(cfg_path);
                    let id = next_profile_id(&device, &existing_profiles);
                    let cfg = AppConfig {
                        id,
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
                    let existing_profiles = load_profiles(cfg_path);
                    let name = "Mi Corneta Uneflix".to_string();
                    let id = next_profile_id(&name, &existing_profiles);
                    let cfg = AppConfig {
                        id,
                        server_url,
                        name,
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

    // Cerrar cualquier motor antiguo de esta misma carpeta antes de reemplazar el archivo
    stop_local_engine_processes(exe_dir, None, logger);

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
            bring_terminal_to_front();
            clear_current_line(ansi_enabled);
            println!("  {}", theme.cyan("Guardando y verificando tu clave de Spotify..."));
            match run_soloist_setup_key(exe_dir, soloist_bin, soloist_data_dir, &key, logger) {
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
    soloist_data_dir: &Path,
    api_key: &str,
    logger: &AppLogger,
) -> Result<(), String> {
    let clean_key = api_key.trim();
    if clean_key.is_empty() {
        return Err("La API Key está vacía.".to_string());
    }

    for attempt in 0..2 {
        // Evitar "cannot lock data directory" si quedó un soloist.exe colgado para este perfil
        stop_local_engine_processes(exe_dir, Some(soloist_data_dir), logger);

        let mut cmd = Command::new(soloist_bin);
        cmd.current_dir(exe_dir)
            .arg("setup-api-key")
            .arg("--data-dir")
            .arg(soloist_data_dir)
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

// --- MOTORES: SPOTIFY SOLOIST & GO-LIBRESPOT (spotify.com/pair + DJ X + audio real) ---
enum EngineExit {
    Normal,
    SwitchEngine(String),
    ManageProfiles,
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
    no_live: bool,
    stdin_hub: &mut StdinHub,
) -> EngineExit {
    let _ = fs::create_dir_all(soloist_data_dir);
    let _ = fs::remove_file(soloist_data_dir.join("ws.addr"));
    let _ = fs::remove_file(soloist_data_dir.join("ws.port"));

    let live_enabled = !no_live;
    let ui = Arc::new(Mutex::new(DashboardState::new(
        cfg.name.clone(),
        cfg.soloist_version.clone(),
        "Soloist".to_string(),
        live_enabled,
        ansi_enabled,
    )));
    if let Ok(s) = ui.lock() {
        render_dashboard(&s, ansi_enabled);
    }

    let server_live_supported = Arc::new(AtomicBool::new(false));
    {
        let ui_srv = Arc::clone(&ui);
        let srv_url = cfg.server_url.clone();
        let tok_srv = cfg.token.clone();
        let log_srv = logger.clone();
        let live_sup = Arc::clone(&server_live_supported);
        thread::spawn(move || {
            let (ok, supports_live) = check_mcserver_caps(&srv_url, &tok_srv, &log_srv);
            live_sup.store(supports_live, Ordering::Relaxed);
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
                } else if live_enabled && !supports_live {
                    s.live_audio = LiveAudioState::Fallback;
                }
                render_dashboard(&s, ansi_enabled);
            }
        });
    }

    if !soloist_bin.exists() {
        return EngineExit::MissingBinary;
    }

    let mut cmd = Command::new(soloist_bin);
    cmd.current_dir(exe_dir)
        .arg("--data-dir")
        .arg(soloist_data_dir)
        .args([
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
                return EngineExit::MissingBinary;
            }
            if let Ok(mut s) = ui.lock() {
                s.notice = Some(format!("No pude iniciar soloist.exe: {}", e));
                render_dashboard(&s, ansi_enabled);
            }
            return EngineExit::Crashed { ran_secs: 0 };
        }
    };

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
    let live_active = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::new(Mutex::new(false));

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

    // Helper único Windows: silencia/atenúa en PC + captura audio real de soloist.exe (Process Loopback)
    let local_audio_port = if live_enabled {
        start_live_audio_uploader(
            cfg.server_url.clone(),
            cfg.token.clone(),
            Arc::clone(&server_live_supported),
            Arc::clone(&live_active),
            Arc::clone(&ui),
            logger.clone(),
            Arc::clone(&stop_flag),
            ansi_enabled,
        )
    } else {
        0
    };
    {
        let ui_audio = Arc::clone(&ui);
        let log_audio = logger.clone();
        let stop_audio = Arc::clone(&stop_flag);
        let live_act_audio = Arc::clone(&live_active);
        thread::spawn(move || {
            run_windows_audio_bridge(
                soloist_pid,
                "soloist",
                local_audio_port,
                no_mute,
                live_enabled && local_audio_port > 0,
                live_act_audio,
                ui_audio,
                log_audio,
                stop_audio,
                ansi_enabled,
            );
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
        let live_ws = Arc::clone(&live_active);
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
                live_ws,
                ansi_enabled,
            );
        });
    }

    let rx = stdin_hub.receiver();
    let started = Instant::now();
    let mut switch_target: Option<String> = None;
    let mut manage_profiles_flag = false;
    let exit_status = loop {
        while let Ok(line) = rx.try_recv() {
            let cmd_txt = line.trim().to_ascii_lowercase();
            match cmd_txt.as_str() {
                "p" | "g" => {
                    logger.log("Usuario cambió a motor go-librespot (spotify.com/pair).");
                    switch_target = Some("golibrespot".to_string());
                    let _ = child.kill();
                    break;
                }
                "w" => {
                    open_url_in_browser(SPOTIFY_WEB_URL);
                    if let Ok(mut s) = ui.lock() {
                        s.push_event("Abriendo Spotify Web en navegador...".to_string());
                        render_dashboard(&s, ansi_enabled);
                    }
                }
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
                "c" => {
                    logger.log("Usuario abrió gestor de cornetas.");
                    manage_profiles_flag = true;
                    let _ = child.kill();
                    break;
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
        if manage_profiles_flag {
            let _ = child.wait();
            if let Ok(mut f) = stop_flag.lock() {
                *f = true;
            }
            return EngineExit::ManageProfiles;
        }
        if switch_target.is_some() {
            let _ = child.wait();
            if let Ok(mut f) = stop_flag.lock() {
                *f = true;
            }
            return EngineExit::SwitchEngine(switch_target.unwrap());
        }
        if token_revoked.lock().map(|v| *v).unwrap_or(false) {
            let _ = child.kill();
            let _ = child.wait();
            if let Ok(mut f) = stop_flag.lock() {
                *f = true;
            }
            return EngineExit::TokenRevoked;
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
                return EngineExit::MissingBinary;
            }
            if !st.success() && locked {
                return EngineExit::Crashed { ran_secs };
            }
            if !st.success() && flagged {
                return EngineExit::MaybeInvalidKey;
            }
            if !st.success() {
                if ran_secs < 10 {
                    return EngineExit::MaybeInvalidKey;
                }
                return EngineExit::Crashed { ran_secs };
            }
        }
        Err(e) => logger.log(&format!("Error esperando a soloist.exe: {}", e)),
    }

    EngineExit::Normal
}

fn looks_like_invalid_key_log(line: &str) -> bool {
    let low = line.to_lowercase();
    low.contains("invalid api key")
        || low.contains("api key is invalid")
        || low.contains("api key rejected")
        || low.contains("unauthorized")
        || (low.contains("api-key") && low.contains("error"))
}

// --- CODIFICADOR IMA ADPCM 48kHz MONO (cero crates extra, idéntico a UneflixBridgeServer.java) ---
const IMA_INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408,
    449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
    2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630,
    9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
    32767,
];

struct ImaAdpcmEncoder {
    predictor: i32,
    step_index: i32,
    seq: u16,
}

impl ImaAdpcmEncoder {
    fn new() -> Self {
        Self {
            predictor: 0,
            step_index: 0,
            seq: 0,
        }
    }

    fn encode_frame(&mut self, samples: &[i16; 960]) -> [u8; 492] {
        let mut out = [0u8; 492];
        out[0] = b'C';
        out[1] = b'J';
        out[2] = b'B';
        out[3] = b'L';
        out[4] = 1; // codec 1 = IMA ADPCM 48kHz mono
        out[5] = 0; // flags
        let seq_be = self.seq.to_be_bytes();
        out[6] = seq_be[0];
        out[7] = seq_be[1];
        self.seq = self.seq.wrapping_add(1);

        let pred_le = (self.predictor.clamp(-32768, 32767) as i16).to_le_bytes();
        out[8] = pred_le[0];
        out[9] = pred_le[1];
        out[10] = self.step_index.clamp(0, 88) as u8;
        out[11] = 0;

        for i in 0..480 {
            let n0 = self.encode_sample(samples[i * 2] as i32);
            let n1 = self.encode_sample(samples[i * 2 + 1] as i32);
            out[12 + i] = (n0 & 0x0F) | ((n1 & 0x0F) << 4);
        }
        out
    }

    fn encode_silence_heartbeat(&mut self) -> [u8; 8] {
        self.predictor = 0;
        self.step_index = 0;
        let seq_be = self.seq.to_be_bytes();
        self.seq = self.seq.wrapping_add(1);
        [b'C', b'J', b'B', b'L', 1, 1, seq_be[0], seq_be[1]]
    }

    fn encode_sample(&mut self, sample: i32) -> u8 {
        let step = IMA_STEP_TABLE[self.step_index as usize];
        let mut diff = sample - self.predictor;
        let mut nibble = 0i32;
        if diff < 0 {
            nibble = 8;
            diff = -diff;
        }
        let mut vpdiff = step >> 3;
        if diff >= step {
            nibble |= 4;
            diff -= step;
            vpdiff += step;
        }
        let step_h = step >> 1;
        if diff >= step_h {
            nibble |= 2;
            diff -= step_h;
            vpdiff += step_h;
        }
        let step_q = step >> 2;
        if diff >= step_q {
            nibble |= 1;
            vpdiff += step_q;
        }
        if (nibble & 8) != 0 {
            self.predictor -= vpdiff;
        } else {
            self.predictor += vpdiff;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.step_index = (self.step_index + IMA_INDEX_TABLE[nibble as usize]).clamp(0, 88);
        nibble as u8
    }
}

fn parse_http_host_port(server_url: &str) -> Option<(String, u16, String)> {
    let trimmed = server_url.trim().trim_end_matches('/');
    let rest = trimmed.strip_prefix("http://")?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let (host, port) = if let Some((h, p)) = host_port.rsplit_once(':') {
        let parsed = p.parse::<u16>().ok()?;
        (h.to_string(), parsed)
    } else {
        (host_port.to_string(), 80u16)
    };
    if host.is_empty() {
        return None;
    }
    Some((host, port, path.to_string()))
}

fn open_chunked_audio_stream(server_url: &str, token: &str) -> io::Result<TcpStream> {
    let (host, port, base_path) = parse_http_host_port(server_url)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "URL no es HTTP plano"))?;
    let addr = format!("{}:{}", host, port);
    let mut stream = TcpStream::connect(&addr)?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(4)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
    let req = format!(
        "POST {}/audio HTTP/1.1\r\nHost: {}:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/octet-stream\r\nX-Audio-Codec: ima-adpcm-48k\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        base_path, host, port, token
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    Ok(stream)
}

fn write_http_chunk(stream: &mut TcpStream, data: &[u8]) -> io::Result<()> {
    let head = format!("{:X}\r\n", data.len());
    stream.write_all(head.as_bytes())?;
    stream.write_all(data)?;
    stream.write_all(b"\r\n")?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn start_live_audio_uploader(
    server_url: String,
    token: String,
    server_live_supported: Arc<AtomicBool>,
    live_active: Arc<AtomicBool>,
    ui: Arc<Mutex<DashboardState>>,
    logger: AppLogger,
    stop_flag: Arc<Mutex<bool>>,
    ansi_enabled: bool,
) -> u16 {
    if parse_http_host_port(&server_url).is_none() {
        logger.log("Audio en vivo omitido: solo compatible con URL http:// (usando respaldo YouTube).");
        if let Ok(mut s) = ui.lock() {
            s.live_audio = LiveAudioState::Fallback;
            render_dashboard(&s, ansi_enabled);
        }
        return 0;
    }

    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => {
            logger.log(&format!("No se pudo abrir socket local de audio: {}", e));
            if let Ok(mut s) = ui.lock() {
                s.live_audio = LiveAudioState::Fallback;
                render_dashboard(&s, ansi_enabled);
            }
            return 0;
        }
    };
    let port = match listener.local_addr() {
        Ok(a) => a.port(),
        Err(_) => return 0,
    };
    let _ = listener.set_nonblocking(true);

    thread::spawn(move || {
        // Esperar conexión del capturador WASAPI local
        let local_stream = loop {
            if stop_flag.lock().map(|v| *v).unwrap_or(true) {
                return;
            }
            match listener.accept() {
                Ok((sock, _)) => {
                    let _ = sock.set_nonblocking(false);
                    let _ = sock.set_read_timeout(Some(Duration::from_secs(3)));
                    let _ = sock.set_nodelay(true);
                    break sock;
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(100));
                }
                Err(_) => return,
            }
        };

        let mut reader = BufReader::with_capacity(16384, local_stream);
        let mut raw_buf = [0u8; 1920];
        let mut samples = [0i16; 960];
        let mut encoder = ImaAdpcmEncoder::new();
        let mut remote: Option<TcpStream> = None;
        let mut last_connect_attempt = Instant::now() - Duration::from_secs(10);
        let mut silent_frames: u32 = 0;
        let mut fail_count: u32 = 0;

        while !stop_flag.lock().map(|v| *v).unwrap_or(true) {
            match reader.read_exact(&mut raw_buf) {
                Ok(()) => {}
                Err(ref e)
                    if e.kind() == io::ErrorKind::TimedOut
                        || e.kind() == io::ErrorKind::WouldBlock =>
                {
                    continue;
                }
                Err(_) => break,
            }

            if !server_live_supported.load(Ordering::Relaxed) {
                live_active.store(false, Ordering::Relaxed);
                continue;
            }

            let mut max_abs: i32 = 0;
            for i in 0..960 {
                let s = i16::from_le_bytes([raw_buf[i * 2], raw_buf[i * 2 + 1]]);
                samples[i] = s;
                let a = (s as i32).abs();
                if a > max_abs {
                    max_abs = a;
                }
            }

            if remote.is_none() && last_connect_attempt.elapsed() >= Duration::from_secs(2) {
                last_connect_attempt = Instant::now();
                match open_chunked_audio_stream(&server_url, &token) {
                    Ok(sock) => {
                        logger.log("Stream de audio real conectado a MCServerHost (/audio).");
                        remote = Some(sock);
                        fail_count = 0;
                        live_active.store(true, Ordering::Relaxed);
                        if let Ok(mut s) = ui.lock() {
                            if s.live_audio != LiveAudioState::Active {
                                s.live_audio = LiveAudioState::Active;
                                render_dashboard(&s, ansi_enabled);
                            }
                        }
                    }
                    Err(e) => {
                        fail_count += 1;
                        logger.log(&format!("No se pudo abrir /audio ({}): {}", fail_count, e));
                        live_active.store(false, Ordering::Relaxed);
                        if fail_count >= 2 {
                            if let Ok(mut s) = ui.lock() {
                                if s.live_audio != LiveAudioState::Fallback {
                                    s.live_audio = LiveAudioState::Fallback;
                                    render_dashboard(&s, ansi_enabled);
                                }
                            }
                        }
                    }
                }
            }

            let Some(ref mut sock) = remote else {
                continue;
            };

            let send_res = if max_abs <= 3 {
                silent_frames = silent_frames.saturating_add(1);
                if silent_frames <= 40 {
                    let pkt = encoder.encode_frame(&samples);
                    write_http_chunk(sock, &pkt)
                } else if silent_frames % 25 == 0 {
                    let hb = encoder.encode_silence_heartbeat();
                    write_http_chunk(sock, &hb)
                } else {
                    Ok(())
                }
            } else {
                silent_frames = 0;
                let pkt = encoder.encode_frame(&samples);
                write_http_chunk(sock, &pkt)
            };

            if send_res.is_err() {
                logger.log("Conexión de audio en vivo (/audio) cerrada; reconectando...");
                remote = None;
                live_active.store(false, Ordering::Relaxed);
                last_connect_attempt = Instant::now();
                if let Ok(mut s) = ui.lock() {
                    s.live_audio = LiveAudioState::Connecting;
                    render_dashboard(&s, ansi_enabled);
                }
            }
        }

        if let Some(mut sock) = remote {
            let _ = sock.write_all(b"0\r\n\r\n");
            let _ = sock.flush();
        }
        live_active.store(false, Ordering::Relaxed);
    });

    port
}

// --- HELPER ÚNICO WINDOWS: SILENCIO/ATENUACIÓN + CAPTURA PROCESS LOOPBACK ---
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn run_windows_audio_bridge(
    target_pid: u32,
    proc_name_hint: &str,
    local_audio_port: u16,
    no_mute: bool,
    capture_enabled: bool,
    live_active: Arc<AtomicBool>,
    ui: Arc<Mutex<DashboardState>>,
    logger: AppLogger,
    stop_flag: Arc<Mutex<bool>>,
    ansi_enabled: bool,
) {
    let use_atten = capture_enabled && !no_mute;
    let hard_mute = !capture_enabled && !no_mute;
    let script = format!(
        r#"
$ErrorActionPreference = 'SilentlyContinue'
$targetPid = [uint32]{pid}
$procHint = '{hint}'
$tcpPort = [int]{port}
$useAtten = ${use_atten}
$hardMute = ${hard_mute}
$captureOn = ${cap_on}
$attenVol = [float]0.002
$src = @'
using System;
using System.IO;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Threading;

public static class CornetaAudioBridge {{
    [ComImport, Guid("41D949AB-9862-444A-80F6-C261334DA5EB"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IActivateAudioInterfaceCompletionHandler {{
        [PreserveSig] int ActivateCompleted(IActivateAudioInterfaceAsyncOperation op);
    }}
    [ComImport, Guid("94ea2b94-e9cc-49e0-c0ff-ee64ca8f5b90"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAgileObject {{}}
    [ComImport, Guid("72A22D78-CDE4-431D-B8CC-843A71199B6D"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IActivateAudioInterfaceAsyncOperation {{
        [PreserveSig] int GetActivateResult(out int r, [MarshalAs(UnmanagedType.IUnknown)] out object o);
    }}
    [ComImport, Guid("1CB9AD4C-DBFA-4c32-B178-C2F568A703B2"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioClient {{
        [PreserveSig] int Initialize(int s, uint f, long b, long p, IntPtr wf, IntPtr g);
        [PreserveSig] int GetBufferSize(out uint sz);
        [PreserveSig] int GetStreamLatency(out long lat);
        [PreserveSig] int GetCurrentPadding(out uint pad);
        [PreserveSig] int IsFormatSupported(int s, IntPtr wf, out IntPtr cm);
        [PreserveSig] int GetMixFormat(out IntPtr mf);
        [PreserveSig] int GetDevicePeriod(out long dp, out long mp);
        [PreserveSig] int Start();
        [PreserveSig] int Stop();
        [PreserveSig] int Reset();
        [PreserveSig] int SetEventHandle(IntPtr ev);
        [PreserveSig] int GetService(ref Guid riid, [MarshalAs(UnmanagedType.IUnknown)] out object ppv);
    }}
    [ComImport, Guid("C8ADBD64-E71E-48a0-A4DE-185C395CD317"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioCaptureClient {{
        [PreserveSig] int GetBuffer(out IntPtr d, out uint n, out uint f, out ulong dp, out ulong qpc);
        [PreserveSig] int ReleaseBuffer(uint n);
        [PreserveSig] int GetNextPacketSize(out uint n);
    }}
    [ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")]
    class MMDeviceEnumerator {{}}
    [Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDeviceEnumerator {{
        int NotImpl1();
        [PreserveSig] int GetDefaultAudioEndpoint(int df, int r, out IMMDevice pp);
    }}
    [Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDevice {{
        [PreserveSig] int Activate(ref Guid iid, int ctx, IntPtr p, [MarshalAs(UnmanagedType.IUnknown)] out object o);
    }}
    [Guid("77AA99A0-1BD6-484F-8BC7-2C654C9A9B6F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioSessionManager2 {{
        int a(); int b();
        [PreserveSig] int GetSessionEnumerator(out IAudioSessionEnumerator e);
    }}
    [Guid("E2F5BB11-0570-40CA-ACDD-3AA01277DEE8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioSessionEnumerator {{
        [PreserveSig] int GetCount(out int c);
        [PreserveSig] int GetSession(int i, out IAudioSessionControl2 s);
    }}
    [Guid("bfb7ff88-7239-4fc9-8fa2-07c950be9c6d"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioSessionControl2 {{
        int a(); int b(); int c(); int d(); int e(); int f(); int g(); int h(); int i(); int j(); int k();
        [PreserveSig] int GetProcessId(out uint p);
    }}
    [Guid("87CE5498-68D6-44E5-9215-6DA47EF883D8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface ISimpleAudioVolume {{
        [PreserveSig] int SetMasterVolume(float lvl, ref Guid ctx);
        [PreserveSig] int GetMasterVolume(out float lvl);
        [PreserveSig] int SetMute(bool m, ref Guid ctx);
        [PreserveSig] int GetMute(out bool m);
    }}
    [StructLayout(LayoutKind.Sequential)] struct WF {{ public ushort tag, ch; public uint sr, abps; public ushort ba, bits, cb; }}
    [StructLayout(LayoutKind.Sequential)] struct PP {{ public uint pid; public int mode; }}
    [StructLayout(LayoutKind.Sequential)] struct AP {{ public int type; public PP p; }}
    [StructLayout(LayoutKind.Sequential)] struct PV {{ public ushort vt, r1, r2, r3; public uint cb; public IntPtr d; }}

    [DllImport("Mmdevapi.dll", CharSet = CharSet.Unicode)]
    static extern int ActivateAudioInterfaceAsync(string path, ref Guid riid, ref PV pv, IActivateAudioInterfaceCompletionHandler h, out IActivateAudioInterfaceAsyncOperation op);

    [ComVisible(true), ClassInterface(ClassInterfaceType.None)]
    class ActHandler : IActivateAudioInterfaceCompletionHandler, IAgileObject {{
        public ManualResetEvent Done = new ManualResetEvent(false);
        public int Result = -1;
        public object Interface = null;
        public int ActivateCompleted(IActivateAudioInterfaceAsyncOperation op) {{
            op.GetActivateResult(out Result, out Interface);
            Done.Set();
            return 0;
        }}
    }}

    public static string ApplySessionLevel(uint targetPid, string procNameHint, float targetVol, bool hardMute) {{
        try {{
            var en = (IMMDeviceEnumerator)(new MMDeviceEnumerator());
            IMMDevice dev;
            if (en.GetDefaultAudioEndpoint(0, 1, out dev) != 0 || dev == null) return "ERR_DEV";
            Guid iid = typeof(IAudioSessionManager2).GUID;
            object o;
            if (dev.Activate(ref iid, 23, IntPtr.Zero, out o) != 0 || o == null) return "ERR_MGR";
            IAudioSessionEnumerator ses;
            if (((IAudioSessionManager2)o).GetSessionEnumerator(out ses) != 0 || ses == null) return "ERR_ENUM";
            int n; ses.GetCount(out n);
            bool found = false;
            Guid empty = Guid.Empty;
            for (int i = 0; i < n; i++) {{
                IAudioSessionControl2 c;
                if (ses.GetSession(i, out c) == 0 && c != null) {{
                    uint p = 0;
                    if (c.GetProcessId(out p) == 0 && p > 0) {{
                        bool match = (p == targetPid);
                        if (!match && !string.IsNullOrEmpty(procNameHint)) {{
                            try {{
                                string pn = System.Diagnostics.Process.GetProcessById((int)p).ProcessName;
                                if (string.Equals(pn, procNameHint, StringComparison.OrdinalIgnoreCase)) match = true;
                            }} catch {{}}
                        }}
                        if (match) {{
                            found = true;
                            var vol = c as ISimpleAudioVolume;
                            if (vol != null) {{
                                if (hardMute) {{
                                    bool m = false; vol.GetMute(out m);
                                    if (!m) vol.SetMute(true, ref empty);
                                }} else {{
                                    bool m = false; vol.GetMute(out m);
                                    if (m) vol.SetMute(false, ref empty);
                                    float cur = 1.0f; vol.GetMasterVolume(out cur);
                                    if (Math.Abs(cur - targetVol) > 0.0002f) {{
                                        vol.SetMasterVolume(targetVol, ref empty);
                                    }}
                                }}
                            }}
                        }}
                    }}
                }}
            }}
            if (!found) return "WAITING";
            return hardMute ? "MUTED" : "QUIET_ATTEN";
        }} catch {{
            return "ERR_DEV";
        }}
    }}

    public static void RestoreSession(uint targetPid, string procNameHint) {{
        ApplySessionLevel(targetPid, procNameHint, 1.0f, false);
    }}

    public static void StartCapture(uint targetPid, int tcpPort, float attenVol, bool useAtten, Action<string> log) {{
        var t = new Thread(() => {{
            IAudioClient client = null;
            TcpClient tcp = null;
            try {{
                Guid iidC = new Guid("1CB9AD4C-DBFA-4c32-B178-C2F568A703B2");
                Guid iidCap = new Guid("C8ADBD64-E71E-48a0-A4DE-185C395CD317");
                var ap = new AP {{ type = 1, p = new PP {{ pid = targetPid, mode = 0 }} }};
                IntPtr pPtr = Marshal.AllocHGlobal(Marshal.SizeOf(ap));
                IntPtr wfPtr = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(WF)));
                try {{
                    Marshal.StructureToPtr(ap, pPtr, false);
                    var pv = new PV {{ vt = 65, cb = (uint)Marshal.SizeOf(ap), d = pPtr }};
                    var h = new ActHandler();
                    IActivateAudioInterfaceAsyncOperation op;
                    int hr = ActivateAudioInterfaceAsync("VAD\\Process_Loopback", ref iidC, ref pv, h, out op);
                    if (hr != 0) {{ log("ERR_LOOPBACK:ACT_CALL:0x" + hr.ToString("X8")); return; }}
                    if (!h.Done.WaitOne(5000)) {{ log("ERR_LOOPBACK:TIMEOUT"); return; }}
                    if (h.Result != 0 || h.Interface == null) {{ log("ERR_LOOPBACK:ACT_RES:0x" + h.Result.ToString("X8")); return; }}
                    client = (IAudioClient)h.Interface;
                    var wf = new WF {{ tag = 3, ch = 1, sr = 48000, bits = 32, ba = 4, abps = 192000, cb = 0 }};
                    Marshal.StructureToPtr(wf, wfPtr, false);
                    uint flags = 0x00020000 | 0x80000000 | 0x08000000;
                    hr = client.Initialize(0, flags, 1000000, 0, wfPtr, IntPtr.Zero);
                    if (hr != 0) {{ log("ERR_LOOPBACK:INIT:0x" + hr.ToString("X8")); return; }}
                    object co;
                    hr = client.GetService(ref iidCap, out co);
                    if (hr != 0 || co == null) {{ log("ERR_LOOPBACK:SVC:0x" + hr.ToString("X8")); return; }}
                    var cap = (IAudioCaptureClient)co;
                    tcp = new TcpClient();
                    tcp.NoDelay = true;
                    tcp.Connect("127.0.0.1", tcpPort);
                    NetworkStream ns = tcp.GetStream();
                    hr = client.Start();
                    if (hr != 0) {{ log("ERR_LOOPBACK:START:0x" + hr.ToString("X8")); return; }}
                    log("CAPTURE_OK");

                    float linearGain = useAtten ? (1.0f / attenVol) : 1.0f;
                    float quadGain = useAtten ? (1.0f / (attenVol * attenVol)) : 1.0f;
                    float activeGain = linearGain;
                    bool detectedQuad = false;
                    int lowSignalWindows = 0;
                    float[] windowBuf = null;
                    byte[] outFrame = new byte[960 * 2];
                    int outPos = 0;

                    while (true) {{
                        uint pkt;
                        bool gotAny = false;
                        while (cap.GetNextPacketSize(out pkt) == 0 && pkt > 0) {{
                            gotAny = true;
                            IntPtr data; uint nf, fl; ulong dp, qpc;
                            if (cap.GetBuffer(out data, out nf, out fl, out dp, out qpc) != 0) break;
                            if (nf > 0) {{
                                if (windowBuf == null || windowBuf.Length < nf) windowBuf = new float[nf];
                                bool silent = (fl & 2) != 0;
                                float rawPeak = 0f;
                                if (!silent) {{
                                    Marshal.Copy(data, windowBuf, 0, (int)nf);
                                    for (int i = 0; i < (int)nf; i++) {{
                                        float a = Math.Abs(windowBuf[i]);
                                        if (a > rawPeak) rawPeak = a;
                                    }}
                                    if (useAtten) {{
                                        if (!detectedQuad && rawPeak > 1e-8f && rawPeak * linearGain < 0.008f && rawPeak * quadGain <= 1.25f) {{
                                            lowSignalWindows++;
                                            if (lowSignalWindows >= 8) {{
                                                detectedQuad = true;
                                                activeGain = quadGain;
                                                log("CAPTURE_SCALE:QUAD");
                                            }}
                                        }} else {{
                                            lowSignalWindows = 0;
                                        }}
                                        if (detectedQuad && rawPeak * activeGain > 4.0f) {{
                                            detectedQuad = false;
                                            activeGain = linearGain;
                                            log("CAPTURE_SCALE:LINEAR");
                                        }}
                                    }}
                                }}
                                for (int i = 0; i < (int)nf; i++) {{
                                    short s = 0;
                                    if (!silent) {{
                                        float v = windowBuf[i] * activeGain;
                                        if (v > 1.0f || v < -1.0f) v = (float)Math.Tanh(v);
                                        int iv = (int)Math.Round(v * 32767.0f);
                                        if (iv > 32767) iv = 32767;
                                        else if (iv < -32768) iv = -32768;
                                        s = (short)iv;
                                    }}
                                    outFrame[outPos++] = (byte)(s & 0xFF);
                                    outFrame[outPos++] = (byte)((s >> 8) & 0xFF);
                                    if (outPos >= outFrame.Length) {{
                                        ns.Write(outFrame, 0, outFrame.Length);
                                        outPos = 0;
                                    }}
                                }}
                            }}
                            cap.ReleaseBuffer(nf);
                        }}
                        if (!gotAny) Thread.Sleep(5);
                    }}
                }} finally {{
                    Marshal.FreeHGlobal(wfPtr);
                    Marshal.FreeHGlobal(pPtr);
                }}
            }} catch (IOException) {{
            }} catch (SocketException) {{
            }} catch (Exception ex) {{
                log("ERR_LOOPBACK:" + ex.GetType().Name);
            }} finally {{
                if (client != null) {{ try {{ client.Stop(); }} catch {{}} }}
                if (tcp != null) {{ try {{ tcp.Close(); }} catch {{}} }}
            }}
        }});
        t.IsBackground = true;
        t.SetApartmentState(ApartmentState.MTA);
        t.Start();
    }}
}}
'@
Add-Type -TypeDefinition $src -Language CSharp | Out-Null
$capFailed = $false
if ($captureOn -and $tcpPort -gt 0) {{
    $logAction = [Action[string]]{{ param($m) Write-Output $m; [Console]::Out.Flush() }}
    [CornetaAudioBridge]::StartCapture($targetPid, $tcpPort, $attenVol, $useAtten, $logAction)
}}
$last = ""
$loops = 0
try {{
    while ($true) {{
        if (-not (Get-Process -Id $targetPid -ErrorAction SilentlyContinue)) {{
            break
        }}
        if ($useAtten -or $hardMute) {{
            $res = [CornetaAudioBridge]::ApplySessionLevel($targetPid, $procHint, $attenVol, $hardMute)
            if ($res -ne $last) {{
                Write-Output $res
                [Console]::Out.Flush()
                $last = $res
            }}
        }}
        $loops++
        if ($loops -lt 30) {{
            Start-Sleep -Milliseconds 800
        }} else {{
            Start-Sleep -Milliseconds 2000
        }}
    }}
}} finally {{
    if ($useAtten) {{
        [CornetaAudioBridge]::RestoreSession($targetPid, $procHint)
    }}
}}
"#,
        pid = target_pid,
        hint = proc_name_hint,
        port = local_audio_port,
        use_atten = if use_atten { "true" } else { "false" },
        hard_mute = if hard_mute { "true" } else { "false" },
        cap_on = if capture_enabled { "true" } else { "false" },
    );

    if no_mute {
        if let Ok(mut s) = ui.lock() {
            s.mute = MuteState::ManualNeeded;
            render_dashboard(&s, ansi_enabled);
        }
    }

    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_window(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            logger.log(&format!("Helper de audio no pudo iniciar: {}", e));
            if let Ok(mut s) = ui.lock() {
                if !no_mute {
                    s.mute = MuteState::ManualNeeded;
                }
                if capture_enabled {
                    s.live_audio = LiveAudioState::Fallback;
                }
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
                "MUTED" | "QUIET_ATTEN" => {
                    logger.log(&format!(
                        "Audio en PC silenciado automáticamente ({}) para {}.",
                        st, proc_name_hint
                    ));
                    if let Ok(mut s) = ui.lock() {
                        if s.mute != MuteState::Muted {
                            s.mute = MuteState::Muted;
                            render_dashboard(&s, ansi_enabled);
                        }
                    }
                }
                "CAPTURE_OK" => {
                    logger.log("Captura real de audio del proceso activada (48kHz mono).");
                }
                "CAPTURE_SCALE:QUAD" => {
                    logger.log("Calibración automática de ganancia aplicada (modo preciso x2).");
                }
                "CAPTURE_SCALE:LINEAR" => {
                    logger.log("Calibración automática ajustada (modo lineal).");
                }
                s if s.starts_with("ERR_LOOPBACK") => {
                    logger.log(&format!(
                        "Captura directa no disponible ({}); usando respaldo YouTube.",
                        s
                    ));
                    live_active.store(false, Ordering::Relaxed);
                    if let Ok(mut ui_s) = ui.lock() {
                        ui_s.live_audio = LiveAudioState::Fallback;
                        render_dashboard(&ui_s, ansi_enabled);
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
#[allow(clippy::too_many_arguments)]
fn run_windows_audio_bridge(
    _target_pid: u32,
    _proc_name_hint: &str,
    _local_audio_port: u16,
    _no_mute: bool,
    _capture_enabled: bool,
    _live_active: Arc<AtomicBool>,
    ui: Arc<Mutex<DashboardState>>,
    _logger: AppLogger,
    _stop_flag: Arc<Mutex<bool>>,
    ansi_enabled: bool,
) {
    if let Ok(mut s) = ui.lock() {
        s.mute = MuteState::ManualNeeded;
        s.live_audio = LiveAudioState::Fallback;
        render_dashboard(&s, ansi_enabled);
    }
}

// --- MOTOR GO-LIBRESPOT (autorización web spotify.com/pair + DJ X nativo) ---
fn is_valid_pe_dll(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() < MIN_RUNTIME_DLL_BYTES {
        return false;
    }
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic).is_ok() && &magic == b"MZ"
}

fn missing_go_librespot_dll_packages(exe_dir: &Path, force_update: bool) -> Vec<&'static DllPackageSpec> {
    if force_update {
        return GO_LIBRESPOT_DLL_PACKAGES.iter().collect();
    }
    GO_LIBRESPOT_DLL_PACKAGES
        .iter()
        .filter(|spec| spec.dlls.iter().any(|dll| !is_valid_pe_dll(&exe_dir.join(dll))))
        .collect()
}

fn list_missing_go_librespot_dlls(exe_dir: &Path) -> Vec<&'static str> {
    let mut out = Vec::new();
    for spec in GO_LIBRESPOT_DLL_PACKAGES {
        for dll in spec.dlls {
            if !is_valid_pe_dll(&exe_dir.join(dll)) {
                out.push(*dll);
            }
        }
    }
    out
}

fn download_bytes_limited(url: &str, timeout_secs: u64) -> Result<Vec<u8>, String> {
    let resp = ureq::get(url)
        .set("User-Agent", "CornetaSpotify")
        .timeout(Duration::from_secs(timeout_secs))
        .call()
        .map_err(|e| format!("Error descargando {}: {}", url, e))?;
    let mut buf = Vec::new();
    resp.into_reader()
        .take(MAX_MSYS2_ARCHIVE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Error leyendo respuesta de {}: {}", url, e))?;
    if buf.len() as u64 > MAX_MSYS2_ARCHIVE_BYTES {
        return Err(format!("Archivo demasiado grande: {}", url));
    }
    Ok(buf)
}

fn fetch_msys2_mingw64_filenames(needed_pkgs: &[&str]) -> Result<HashMap<String, String>, String> {
    let db_bytes = download_bytes_limited(MSYS2_MINGW64_DB_URL, 30)?;
    let decoder = ruzstd::decoding::StreamingDecoder::new(io::Cursor::new(&db_bytes[..]))
        .map_err(|e| format!("Error descomprimiendo mingw64.db: {:?}", e))?;
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| format!("Error abriendo índice tar de mingw64.db: {}", e))?;

    let mut map = HashMap::new();
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("Error leyendo entrada de mingw64.db: {}", e))?;
        let path = entry
            .path()
            .map_err(|e| format!("Ruta inválida en mingw64.db: {}", e))?
            .to_string_lossy()
            .replace('\\', "/");
        if !path.ends_with("/desc") {
            continue;
        }
        let mut content = String::new();
        if entry.read_to_string(&mut content).is_err() {
            continue;
        }
        let mut pkg_name: Option<String> = None;
        let mut pkg_file: Option<String> = None;
        let lines: Vec<&str> = content.lines().collect();
        let mut i = 0;
        while i < lines.len() {
            match lines[i].trim() {
                "%NAME%" if i + 1 < lines.len() => {
                    pkg_name = Some(lines[i + 1].trim().to_string());
                    i += 1;
                }
                "%FILENAME%" if i + 1 < lines.len() => {
                    pkg_file = Some(lines[i + 1].trim().to_string());
                    i += 1;
                }
                _ => {}
            }
            i += 1;
        }
        if let (Some(name), Some(file)) = (pkg_name, pkg_file) {
            if needed_pkgs.iter().any(|p| *p == name) {
                map.insert(name, file);
            }
        }
    }
    Ok(map)
}

fn extract_dlls_from_msys2_pkg(
    pkg_bytes: &[u8],
    wanted_dlls: &[&str],
    dest_dir: &Path,
    logger: &AppLogger,
) -> Result<usize, String> {
    let decoder = ruzstd::decoding::StreamingDecoder::new(io::Cursor::new(pkg_bytes))
        .map_err(|e| format!("Error descomprimiendo paquete zstd: {:?}", e))?;
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| format!("Error leyendo paquete tar: {}", e))?;

    let mut extracted = 0usize;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("Error en entrada tar: {}", e))?;
        let norm_path = entry
            .path()
            .map_err(|e| format!("Ruta inválida en paquete: {}", e))?
            .to_string_lossy()
            .replace('\\', "/");
        if !norm_path.to_ascii_lowercase().starts_with("mingw64/bin/") {
            continue;
        }
        let Some(file_name) = norm_path.rsplit('/').next() else {
            continue;
        };
        let Some(canonical_name) = wanted_dlls
            .iter()
            .copied()
            .find(|w| w.eq_ignore_ascii_case(file_name))
        else {
            continue;
        };

        let tmp_path = dest_dir.join(format!("{}.tmp", canonical_name));
        let dst_path = dest_dir.join(canonical_name);
        let _ = fs::remove_file(&tmp_path);
        let mut out = fs::File::create(&tmp_path)
            .map_err(|e| format!("No se pudo crear {}: {}", tmp_path.display(), e))?;
        io::copy(&mut entry, &mut out)
            .map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                format!("Error extrayendo {}: {}", canonical_name, e)
            })?;
        drop(out);

        if !is_valid_pe_dll(&tmp_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("DLL extraída inválida: {}", canonical_name));
        }

        let _ = clear_readonly(&dst_path);
        let _ = fs::remove_file(&dst_path);
        if fs::rename(&tmp_path, &dst_path).is_err() {
            fs::copy(&tmp_path, &dst_path).map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                format!("No se pudo instalar {}: {}", canonical_name, e)
            })?;
            let _ = fs::remove_file(&tmp_path);
        }
        logger.log(&format!("DLL instalada: {}", canonical_name));
        extracted += 1;
    }
    Ok(extracted)
}

fn ensure_go_librespot_dlls(
    exe_dir: &Path,
    force_update: bool,
    theme: &Theme,
    logger: &AppLogger,
    ansi_enabled: bool,
) -> bool {
    let missing_pkgs = missing_go_librespot_dll_packages(exe_dir, force_update);
    if missing_pkgs.is_empty() {
        return true;
    }

    let missing_names: Vec<&str> = if force_update {
        GO_LIBRESPOT_DLL_PACKAGES
            .iter()
            .flat_map(|s| s.dlls.iter().copied())
            .collect()
    } else {
        list_missing_go_librespot_dlls(exe_dir)
    };

    print_header(
        theme,
        ansi_enabled,
        "Descargando librerías de audio (DLL)",
        "Dependencias oficiales de go-librespot desde MSYS2 (~1.7 MB)",
    );
    println!(
        "  {} {}",
        theme.gray("Librerías a obtener:"),
        theme.cyan(&missing_names.join(", "))
    );
    logger.log(&format!(
        "Faltan/actualizan DLLs de go-librespot: {}",
        missing_names.join(", ")
    ));

    let needed_pkg_names: Vec<&str> = missing_pkgs.iter().map(|s| s.package).collect();
    println!("  {}", theme.gray("Consultando índice oficial de MSYS2 MINGW64..."));
    let filenames = match fetch_msys2_mingw64_filenames(&needed_pkg_names) {
        Ok(m) => m,
        Err(e) => {
            logger.log(&format!("Error consultando mingw64.db: {}", e));
            println!(
                "  {} {}",
                theme.red("✗"),
                theme.yellow("No se pudo consultar el repositorio de DLLs (MSYS2).")
            );
            return list_missing_go_librespot_dlls(exe_dir).is_empty();
        }
    };

    for spec in missing_pkgs {
        let missing_in_spec: Vec<&str> = if force_update {
            spec.dlls.to_vec()
        } else {
            spec.dlls
                .iter()
                .copied()
                .filter(|dll| !is_valid_pe_dll(&exe_dir.join(dll)))
                .collect()
        };
        if missing_in_spec.is_empty() {
            continue;
        }
        let Some(filename) = filenames.get(spec.package) else {
            logger.log(&format!("Paquete no encontrado en mingw64.db: {}", spec.package));
            continue;
        };
        println!(
            "  {} {}",
            theme.cyan("Descargando"),
            theme.bold_white(&missing_in_spec.join(", "))
        );
        let url = format!("{}{}", MSYS2_MINGW64_BASE_URL, filename);
        let pkg_bytes = match download_bytes_limited(&url, 60) {
            Ok(b) => b,
            Err(e) => {
                logger.log(&format!("Error descargando {}: {}", spec.package, e));
                continue;
            }
        };
        if let Err(e) = extract_dlls_from_msys2_pkg(&pkg_bytes, &missing_in_spec, exe_dir, logger) {
            logger.log(&format!("Error extrayendo {}: {}", spec.package, e));
        }
    }

    let still_missing = list_missing_go_librespot_dlls(exe_dir);
    if still_missing.is_empty() {
        logger.log("Todas las DLLs requeridas por go-librespot están listas (6/6).");
        println!(
            "  {} {}",
            theme.bold_green("✓"),
            theme.bold_white("Librerías de audio listas.")
        );
        true
    } else {
        logger.log(&format!(
            "Siguen faltando DLLs de go-librespot: {}",
            still_missing.join(", ")
        ));
        println!(
            "  {} {}",
            theme.red("✗"),
            theme.yellow(&format!("Faltan DLLs: {}", still_missing.join(", ")))
        );
        false
    }
}

fn ensure_go_librespot_available(
    exe_dir: &Path,
    golib_bin: &Path,
    force_update: bool,
    theme: &Theme,
    logger: &AppLogger,
    ansi_enabled: bool,
) -> bool {
    let valid = golib_bin.exists()
        && fs::metadata(golib_bin)
            .map(|m| m.len() >= MIN_GO_LIBRESPOT_BYTES)
            .unwrap_or(false);
    if valid && !force_update {
        return ensure_go_librespot_dlls(exe_dir, false, theme, logger, ansi_enabled);
    }

    print_header(
        theme,
        ansi_enabled,
        "Preparando vinculación desde navegador",
        "Descargando go-librespot oficial (solo 1 vez, ~5 MB)",
    );
    println!("  {}", theme.gray("Buscando última versión en GitHub..."));

    let rel_resp = match ureq::get(GO_LIBRESPOT_RELEASE_API)
        .set("User-Agent", "CornetaSpotify")
        .timeout(Duration::from_secs(15))
        .call()
    {
        Ok(r) => r,
        Err(e) => {
            logger.log(&format!("Error consultando release de go-librespot: {}", e));
            return valid;
        }
    };
    let rel_json: Value = match rel_resp.into_json() {
        Ok(v) => v,
        Err(e) => {
            logger.log(&format!("JSON inválido de GitHub release go-librespot: {}", e));
            return valid;
        }
    };

    let dl_url = rel_json
        .get("assets")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter().find_map(|a| {
                let name = a.get("name")?.as_str()?;
                if name.contains("windows") && name.contains("amd64") && name.ends_with(".tar.gz")
                {
                    a.get("browser_download_url")?.as_str().map(|s| s.to_string())
                } else {
                    None
                }
            })
        });
    let Some(dl_url) = dl_url else {
        logger.log("No se encontró asset windows_amd64 en release de go-librespot.");
        return valid;
    };

    println!("  {}", theme.cyan("Descargando go-librespot..."));
    let tgz_path = exe_dir.join("go-librespot-tmp.tar.gz");
    let extract_dir = exe_dir.join("go-librespot-tmp-extract");
    let _ = fs::remove_file(&tgz_path);
    let _ = fs::remove_dir_all(&extract_dir);

    let resp = match ureq::get(&dl_url)
        .set("User-Agent", "CornetaSpotify")
        .timeout(Duration::from_secs(60))
        .call()
    {
        Ok(r) => r,
        Err(e) => {
            logger.log(&format!("Error descargando go-librespot: {}", e));
            return valid;
        }
    };
    let mut reader = resp.into_reader();
    let mut out_file = match fs::File::create(&tgz_path) {
        Ok(f) => f,
        Err(e) => {
            logger.log(&format!("No se pudo crear archivo temporal: {}", e));
            return valid;
        }
    };
    if io::copy(&mut reader, &mut out_file).is_err() {
        let _ = fs::remove_file(&tgz_path);
        return valid;
    }
    drop(out_file);

    let _ = fs::create_dir_all(&extract_dir);
    let mut tar_cmd = Command::new("tar");
    tar_cmd
        .args(["-xzf"])
        .arg(&tgz_path)
        .arg("-C")
        .arg(&extract_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_window(&mut tar_cmd);
    let status = tar_cmd.status();
    let _ = fs::remove_file(&tgz_path);
    if !matches!(status, Ok(s) if s.success()) {
        logger.log("No se pudo extraer go-librespot-tmp.tar.gz con tar.");
        let _ = fs::remove_dir_all(&extract_dir);
        return valid;
    }

    let extracted_bin = find_file_recursive(&extract_dir, "go-librespot.exe");
    let ok = if let Some(src) = extracted_bin {
        let _ = fs::remove_file(golib_bin);
        fs::rename(&src, golib_bin)
            .or_else(|_| fs::copy(&src, golib_bin).map(|_| ()))
            .is_ok()
    } else {
        false
    };
    let _ = fs::remove_dir_all(&extract_dir);
    if ok {
        logger.log("go-librespot.exe descargado/instalado correctamente.");
        ensure_go_librespot_dlls(exe_dir, force_update, theme, logger, ansi_enabled)
    } else {
        logger.log("No se encontró go-librespot.exe dentro del paquete descargado.");
        if valid {
            ensure_go_librespot_dlls(exe_dir, false, theme, logger, ansi_enabled)
        } else {
            false
        }
    }
}

fn find_file_recursive(dir: &Path, filename: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_file_recursive(&p, filename) {
                return Some(found);
            }
        } else if p
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case(filename))
            .unwrap_or(false)
        {
            return Some(p);
        }
    }
    None
}

fn pick_free_local_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or(3678)
}

fn write_go_librespot_config(data_dir: &Path, device_name: &str, api_port: u16) -> io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let safe_name = device_name.replace('"', "'");
    let yaml = format!(
        "log_level: info\n\
         device_name: \"{}\"\n\
         device_type: speaker\n\
         audio_backend: wasapi\n\
         bitrate: 160\n\
         external_volume: true\n\
         zeroconf_enabled: false\n\
         credentials:\n\
           type: device_auth\n\
         server:\n\
           enabled: true\n\
           address: 127.0.0.1\n\
           port: {}\n",
        safe_name, api_port
    );
    fs::write(data_dir.join("config.yml"), yaml)
}

#[allow(clippy::too_many_arguments)]
fn run_go_librespot_speaker(
    exe_dir: &Path,
    golib_bin: &Path,
    data_dir: &Path,
    cfg: &AppConfig,
    logger: &AppLogger,
    ansi_enabled: bool,
    no_mute: bool,
    no_live: bool,
    stdin_hub: &mut StdinHub,
) -> EngineExit {
    let api_port = pick_free_local_port();
    if let Err(e) = write_go_librespot_config(data_dir, &cfg.name, api_port) {
        logger.log(&format!("No se pudo escribir config.yml de go-librespot: {}", e));
        return EngineExit::Crashed { ran_secs: 0 };
    }

    let live_enabled = !no_live;
    let ui = Arc::new(Mutex::new(DashboardState::new(
        cfg.name.clone(),
        "go-librespot".to_string(),
        "Navegador / DJ X".to_string(),
        live_enabled,
        ansi_enabled,
    )));
    if let Ok(mut s) = ui.lock() {
        s.spotify = SpotifyState::WaitingLogin;
        render_dashboard(&s, ansi_enabled);
    }

    let server_live_supported = Arc::new(AtomicBool::new(false));
    {
        let ui_srv = Arc::clone(&ui);
        let srv_url = cfg.server_url.clone();
        let tok_srv = cfg.token.clone();
        let log_srv = logger.clone();
        let live_sup = Arc::clone(&server_live_supported);
        thread::spawn(move || {
            let (ok, supports_live) = check_mcserver_caps(&srv_url, &tok_srv, &log_srv);
            live_sup.store(supports_live, Ordering::Relaxed);
            if let Ok(mut s) = ui_srv.lock() {
                s.server = if ok {
                    ServerState::Online
                } else {
                    ServerState::Offline
                };
                if live_enabled && !supports_live {
                    s.live_audio = LiveAudioState::Fallback;
                }
                render_dashboard(&s, ansi_enabled);
            }
        });
    }

    let mut cmd = Command::new(golib_bin);
    cmd.current_dir(exe_dir)
        .arg("--config_dir")
        .arg(data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_window(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            logger.log(&format!("Error iniciando go-librespot.exe: {}", e));
            return EngineExit::Crashed { ran_secs: 0 };
        }
    };
    let _job_guard = attach_kill_on_close_job(&child, logger);
    let pid = child.id();
    logger.log(&format!(
        "go-librespot.exe iniciado (PID {}, API 127.0.0.1:{}) para '{}'.",
        pid, api_port, cfg.name
    ));

    if let Some(stdout) = child.stdout.take() {
        let log_out = logger.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                log_out.log(&format!("[go-librespot] {}", line));
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let log_err = logger.clone();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                log_err.log(&format!("[go-librespot] {}", line));
            }
        });
    }

    let stop_flag = Arc::new(Mutex::new(false));
    let token_revoked = Arc::new(Mutex::new(false));
    let live_active = Arc::new(AtomicBool::new(false));
    let opened_pair_url = Arc::new(Mutex::new(String::new()));

    // Audio real en vivo + silencio en PC
    let local_audio_port = if live_enabled {
        start_live_audio_uploader(
            cfg.server_url.clone(),
            cfg.token.clone(),
            Arc::clone(&server_live_supported),
            Arc::clone(&live_active),
            Arc::clone(&ui),
            logger.clone(),
            Arc::clone(&stop_flag),
            ansi_enabled,
        )
    } else {
        0
    };
    {
        let ui_audio = Arc::clone(&ui);
        let log_audio = logger.clone();
        let stop_audio = Arc::clone(&stop_flag);
        let live_act_audio = Arc::clone(&live_active);
        thread::spawn(move || {
            run_windows_audio_bridge(
                pid,
                "go-librespot",
                local_audio_port,
                no_mute,
                live_enabled && local_audio_port > 0,
                live_act_audio,
                ui_audio,
                log_audio,
                stop_audio,
                ansi_enabled,
            );
        });
    }

    // Puente de autorización web (spotify.com/pair) + eventos WebSocket
    {
        let srv_bg = cfg.server_url.clone();
        let tok_bg = cfg.token.clone();
        let ui_bg = Arc::clone(&ui);
        let log_bg = logger.clone();
        let stop_bg = Arc::clone(&stop_flag);
        let revoked_bg = Arc::clone(&token_revoked);
        let live_bg = Arc::clone(&live_active);
        let pair_bg = Arc::clone(&opened_pair_url);
        thread::spawn(move || {
            go_librespot_ws_and_auth_bridge(
                api_port,
                srv_bg,
                tok_bg,
                ui_bg,
                log_bg,
                stop_bg,
                revoked_bg,
                live_bg,
                pair_bg,
                ansi_enabled,
            );
        });
    }

    let rx = stdin_hub.receiver();
    let started = Instant::now();
    let mut switch_target: Option<String> = None;
    let mut manage_profiles_flag = false;
    let exit_status = loop {
        while let Ok(line) = rx.try_recv() {
            match line.trim().to_ascii_lowercase().as_str() {
                "p" => {
                    let url = opened_pair_url
                        .lock()
                        .ok()
                        .filter(|u| !u.is_empty())
                        .map(|u| u.clone())
                        .unwrap_or_else(|| SPOTIFY_PAIR_URL.to_string());
                    open_url_in_browser(&url);
                    if let Ok(mut s) = ui.lock() {
                        s.push_event("Reabriendo spotify.com/pair en navegador...".to_string());
                        render_dashboard(&s, ansi_enabled);
                    }
                }
                "w" => {
                    open_url_in_browser(SPOTIFY_WEB_URL);
                }
                "g" => {
                    logger.log("Usuario cambió de go-librespot a Soloist.");
                    switch_target = Some("soloist".to_string());
                    let _ = child.kill();
                    break;
                }
                "c" => {
                    logger.log("Usuario abrió gestor de cornetas.");
                    manage_profiles_flag = true;
                    let _ = child.kill();
                    break;
                }
                _ => {}
            }
        }
        if manage_profiles_flag {
            let _ = child.wait();
            if let Ok(mut f) = stop_flag.lock() {
                *f = true;
            }
            return EngineExit::ManageProfiles;
        }
        if let Some(target) = switch_target {
            let _ = child.wait();
            if let Ok(mut f) = stop_flag.lock() {
                *f = true;
            }
            return EngineExit::SwitchEngine(target);
        }
        if token_revoked.lock().map(|v| *v).unwrap_or(false) {
            let _ = child.kill();
            let _ = child.wait();
            if let Ok(mut f) = stop_flag.lock() {
                *f = true;
            }
            return EngineExit::TokenRevoked;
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
    let ran_secs = started.elapsed().as_secs();
    if let Ok(st) = exit_status {
        let code_u32 = st.code().map(|c| c as u32);
        logger.log(&format!("go-librespot.exe terminó con {} tras {}s.", st, ran_secs));
        if code_u32 == Some(WINDOWS_STATUS_DLL_NOT_FOUND) {
            logger.log("Error 0xC0000135 detectado (falta una DLL requerida por go-librespot.exe).");
            return EngineExit::MissingBinary;
        }
    }
    EngineExit::Crashed { ran_secs }
}

#[allow(clippy::too_many_arguments)]
fn go_librespot_ws_and_auth_bridge(
    api_port: u16,
    server_url: String,
    token: String,
    ui: Arc<Mutex<DashboardState>>,
    logger: AppLogger,
    stop_flag: Arc<Mutex<bool>>,
    token_revoked: Arc<Mutex<bool>>,
    live_active: Arc<AtomicBool>,
    opened_pair_url: Arc<Mutex<String>>,
    ansi_enabled: bool,
) {
    let auth_url = format!("http://127.0.0.1:{}/auth/code", api_port);
    let status_url = format!("http://127.0.0.1:{}/status", api_port);
    let ws_url = format!("ws://127.0.0.1:{}/events", api_port);
    let mut logged_in = false;
    let mut last_opened_code = String::new();

    // 1. Esperar a que esté autenticado o mostrar automáticamente el código de spotify.com/pair
    while !stop_flag.lock().map(|v| *v).unwrap_or(true) && !logged_in {
        if let Ok(resp) = ureq::get(&status_url).timeout(Duration::from_secs(2)).call() {
            if let Ok(st) = resp.into_json::<Value>() {
                let user = st.get("username").and_then(|v| v.as_str()).unwrap_or("");
                if !user.is_empty() {
                    logged_in = true;
                    break;
                }
            }
        }
        if let Ok(resp) = ureq::get(&auth_url).timeout(Duration::from_secs(2)).call() {
            if resp.status() == 200 {
                if let Ok(val) = resp.into_json::<Value>() {
                    let code = val.get("code").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                    let url = val.get("url").and_then(|v| v.as_str()).unwrap_or(SPOTIFY_PAIR_URL).trim().to_string();
                    if !url.is_empty() && code != last_opened_code {
                        last_opened_code = code.clone();
                        if !code.is_empty() {
                            let _ = write_clipboard(&code);
                        }
                        if let Ok(mut u) = opened_pair_url.lock() {
                            *u = url.clone();
                        }
                        open_url_in_browser(&url);
                        logger.log(&format!("Abierta autorización web spotify.com/pair (código={}).", code));
                        if let Ok(mut s) = ui.lock() {
                            s.spotify = SpotifyState::WaitingLogin;
                            s.pair_code = if code.is_empty() { None } else { Some(code) };
                            s.push_event("Navegador abierto para autorizar Spotify".to_string());
                            render_dashboard(&s, ansi_enabled);
                        }
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(800));
    }

    if !logged_in || stop_flag.lock().map(|v| *v).unwrap_or(true) {
        return;
    }

    // ¡Autorizado! Traer la terminal al frente automáticamente
    bring_terminal_to_front();
    logger.log("go-librespot vinculado correctamente desde navegador.");
    if let Ok(mut s) = ui.lock() {
        s.spotify = SpotifyState::Connected;
        s.pair_code = None;
        s.notice = None;
        s.push_event("✓ ¡Spotify vinculado desde el navegador!".to_string());
        render_dashboard(&s, ansi_enabled);
    }

    let mut last_track_key = String::new();
    let mut last_volume: Option<i32> = None;

    // 2. Bucle de eventos WebSocket hacia Minecraft
    while !stop_flag.lock().map(|v| *v).unwrap_or(true) {
        let (mut socket, _) = match connect(ws_url.as_str()) {
            Ok(pair) => pair,
            Err(_) => {
                thread::sleep(Duration::from_millis(900));
                continue;
            }
        };
        logger.log("Puente WS conectado a go-librespot.");

        loop {
            if stop_flag.lock().map(|v| *v).unwrap_or(true) {
                return;
            }
            match socket.read() {
                Ok(Message::Text(txt)) => {
                    if let Ok(msg) = serde_json::from_str::<Value>(&txt) {
                        handle_go_librespot_event(
                            &msg,
                            &server_url,
                            &token,
                            &mut last_track_key,
                            &mut last_volume,
                            &live_active,
                            &ui,
                            &logger,
                            &token_revoked,
                            ansi_enabled,
                        );
                    }
                }
                Ok(Message::Ping(d)) => {
                    let _ = socket.send(Message::Pong(d));
                }
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_go_librespot_event(
    msg: &Value,
    server_url: &str,
    token: &str,
    last_track_key: &mut String,
    last_volume: &mut Option<i32>,
    live_active: &Arc<AtomicBool>,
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
    let data = msg.get("data").unwrap_or(&Value::Null);
    let is_live = live_active.load(Ordering::Relaxed);

    match ev_type.as_str() {
        "metadata" => {
            let uri = data.get("uri").and_then(|v| v.as_str()).unwrap_or("");
            let title = data.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
            let artist = data
                .get("artist_names")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str())
                        .take(2)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let duration_ms = data.get("duration").and_then(|v| v.as_u64()).unwrap_or(0);
            let key = format!("{}|{}|{}", uri, title, artist);
            if key == *last_track_key || title.is_empty() {
                return;
            }
            if !is_live && is_spotify_placeholder(uri, title, &artist) {
                logger.log(&format!("Segmento DJ/especial omitido en respaldo YouTube: '{}' ({})", title, uri));
                return;
            }
            *last_track_key = key;
            let payload = if is_live {
                json!({ "action": "play", "live": true, "title": title, "artist": artist, "duration_ms": duration_ms })
            } else if let Some(sp_url) = extract_spotify_track_url("", uri) {
                json!({ "action": "play", "spotify_url": sp_url, "title": title, "artist": artist })
            } else {
                json!({ "action": "play", "title": title, "artist": artist })
            };
            let res = post_event(server_url, token, payload, Some(logger));
            let lbl = if artist.is_empty() {
                title.to_string()
            } else {
                format!("{} - {}", title, artist)
            };
            if let Ok(mut s) = ui.lock() {
                s.title = title.to_string();
                s.artist = artist;
                s.duration_ms = duration_ms;
                s.playback = "playing".to_string();
                apply_post_result(res, &mut s, token_revoked);
                s.push_event(format!("♫ {}", truncate_chars(&lbl, 42)));
                render_dashboard(&s, ansi_enabled);
            }
        }
        "playing" => {
            let res = post_event(server_url, token, json!({ "action": "resume" }), Some(logger));
            if let Ok(mut s) = ui.lock() {
                s.playback = "playing".to_string();
                apply_post_result(res, &mut s, token_revoked);
                render_dashboard(&s, ansi_enabled);
            }
        }
        "paused" => {
            let res = post_event(server_url, token, json!({ "action": "pause" }), Some(logger));
            if let Ok(mut s) = ui.lock() {
                s.playback = "paused".to_string();
                apply_post_result(res, &mut s, token_revoked);
                render_dashboard(&s, ansi_enabled);
            }
        }
        "stopped" => {
            *last_track_key = String::new();
            let res = post_event(server_url, token, json!({ "action": "stop" }), Some(logger));
            if let Ok(mut s) = ui.lock() {
                s.playback = "stopped".to_string();
                s.title.clear();
                s.artist.clear();
                apply_post_result(res, &mut s, token_revoked);
                render_dashboard(&s, ansi_enabled);
            }
        }
        "volume" => {
            let val = data.get("value").and_then(|v| v.as_f64()).unwrap_or(-1.0);
            let max = data.get("max").and_then(|v| v.as_f64()).unwrap_or(100.0).max(1.0);
            if val >= 0.0 {
                let pct = ((val / max) * 100.0).round().clamp(0.0, 100.0) as i32;
                if *last_volume != Some(pct) {
                    *last_volume = Some(pct);
                    let res = post_event(
                        server_url,
                        token,
                        json!({ "action": "volume", "volume": pct }),
                        Some(logger),
                    );
                    if let Ok(mut s) = ui.lock() {
                        s.volume = Some(pct);
                        apply_post_result(res, &mut s, token_revoked);
                        render_dashboard(&s, ansi_enabled);
                    }
                }
            }
        }
        _ => {}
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
    live_active: Arc<AtomicBool>,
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
                            bring_terminal_to_front();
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
                            &live_active,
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
    live_active: &Arc<AtomicBool>,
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
    let is_live = live_active.load(Ordering::Relaxed);

    match ev_type.as_str() {
        "track_changed" => {
            send_soloist_item_if_new(
                msg,
                server_url,
                token,
                last_track_key,
                playhead,
                is_live,
                ui,
                logger,
                token_revoked,
                ansi_enabled,
            );
        }
        "position_sync" | "seek" | "seeked" | "position_changed" => {
            let explicit_seek = matches!(ev_type.as_str(), "seek" | "seeked");
            if !is_live {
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
            } else if let Some((pos_ms, sp)) = extract_soloist_position(msg) {
                playhead.update(pos_ms, sp.unwrap_or(1.0));
                if let Ok(mut s) = ui.lock() {
                    s.position_ms = pos_ms;
                    render_dashboard(&s, ansi_enabled);
                }
            }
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
                if !is_live {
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
                is_live,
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
            if !started_new && !is_live {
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
    is_live: bool,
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

    // En modo respaldo YouTube, ignorar placeholders del DJ / spotify:media:
    if !is_live && is_spotify_placeholder(uri, title, &artist) {
        logger.log(&format!(
            "Segmento DJ/especial omitido en modo respaldo YouTube: '{}' ({})",
            title, uri
        ));
        return false;
    }

    let (track_key, mut payload, label) = if is_live {
        let lbl = if title.is_empty() {
            "Spotify en vivo".to_string()
        } else if artist.is_empty() || artist.eq_ignore_ascii_case("N/A") {
            title.to_string()
        } else {
            format!("{} - {}", title, artist)
        };
        let display_artist = if artist.eq_ignore_ascii_case("N/A") {
            ""
        } else {
            &artist
        };
        (
            format!("live|{}|{}|{}", uri, title, display_artist),
            json!({
                "action": "play",
                "live": true,
                "title": if title.is_empty() { "Spotify en vivo" } else { title },
                "artist": display_artist,
                "duration_ms": duration_ms
            }),
            lbl,
        )
    } else if let Some(sp_url) = extract_spotify_track_url(id, uri) {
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
    if !is_live && initial_pos > 2000 {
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

    // Audio en tu PC (auto-mute / atenuación)
    let (m_txt, m_styled) = match s.mute {
        MuteState::Pending => ("● Silenciando automáticamente...", t.yellow("● Silenciando automáticamente...")),
        MuteState::Muted => ("● Silenciado (suena en el juego)", t.bold_green("● Silenciado (suena en el juego)")),
        MuteState::ManualNeeded => ("! Silencia en Windows", t.yellow("! Silencia en Windows")),
    };
    let m_plain = format!("Audio en PC:  {}", m_txt);
    box_line(
        t,
        &m_plain,
        &format!("{}  {}", t.gray("Audio en PC:"), m_styled),
    );

    // Audio en vivo (DJ / podcasts / Spotify real)
    let (lv_txt, lv_styled) = match s.live_audio {
        LiveAudioState::Active => ("● Directo (incluye voz del DJ)", t.bold_green("● Directo (incluye voz del DJ)")),
        LiveAudioState::Connecting => ("● Preparando audio real...", t.yellow("● Preparando audio real...")),
        LiveAudioState::Fallback => ("● Respaldo YouTube/SoundCloud", t.cyan("● Respaldo YouTube/SoundCloud")),
        LiveAudioState::Disabled => ("● Desactivado (--no-live)", t.gray("● Desactivado (--no-live)")),
    };
    let lv_plain = format!("Audio vivo:   {}", lv_txt);
    box_line(
        t,
        &lv_plain,
        &format!("{}  {}", t.gray("Audio vivo: "), lv_styled),
    );

    if let Some(ref code) = s.pair_code {
        let p_plain = format!("Código web:   {} (copiado — spotify.com/pair)", code);
        box_line(
            t,
            &truncate_chars(&p_plain, BOX_INNER_WIDTH),
            &format!(
                "{}  {} {}",
                t.gray("Código web: "),
                t.bold_green(code),
                t.gray("(copiado)")
            ),
        );
    }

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
    let is_golib = s.engine_label.contains("DJ X") || s.soloist_version == "go-librespot";
    box_line(t, "Cómo usarla:", &t.bold_white("Cómo usarla:"));
    let h1 = if is_golib && s.spotify == SpotifyState::WaitingLogin {
        "  1. Acepta en la página spotify.com/pair abierta"
    } else {
        "  1. Abre Spotify en tu teléfono o PC"
    };
    let h2 = truncate_chars(
        &format!("  2. Toca Dispositivos -> \"{}\"", s.device_name),
        BOX_INNER_WIDTH,
    );
    let h3 = "  3. Controla música, DJ y volumen desde ahí";
    box_line(t, h1, &t.gray(h1));
    box_line(t, &h2, &t.gray(&h2));
    box_line(t, h3, &t.gray(h3));
    if s.spotify == SpotifyState::WaitingLogin {
        box_line(t, "", "");
        box_line(t, "Opciones de vinculación:", &t.bold_white("Opciones de vinculación:"));
        if is_golib {
            let p_line = "  [P + Enter] Reabrir página spotify.com/pair";
            box_line(t, p_line, &t.bold_green(p_line));
            let w_line = "  [W + Enter] Abrir Spotify Web (open.spotify.com)";
            box_line(t, w_line, &t.cyan(w_line));
            let g_line = "  [G + Enter] Volver al motor Soloist";
            box_line(t, g_line, &t.gray(g_line));
        } else {
            let p_line = "  [P + Enter] Autorizar en navegador (sin instalar Spotify)";
            box_line(t, p_line, &t.bold_green(p_line));
            let w_line = "  [W + Enter] Abrir Spotify Web (open.spotify.com)";
            box_line(t, w_line, &t.cyan(w_line));
            if s.spotify_desktop_installed {
                let s_line = "  [S + Enter] Abrir Spotify en esta PC";
                box_line(t, s_line, &t.cyan(s_line));
            }
            if s.firewall_needed {
                let f_line = "  [F + Enter] Permitir en Firewall (para celular)";
                box_line(t, f_line, &t.yellow(f_line));
            }
            let r_line = "  [R + Enter] Re-anunciar corneta en el Wi-Fi";
            box_line(t, r_line, &t.gray(r_line));
        }
    } else {
        box_line(t, "", "");
        let g_line = if is_golib {
            "  [G + Enter] Cambiar a motor Soloist"
        } else {
            "  [G + Enter] Cambiar a modo Navegador / DJ X"
        };
        box_line(t, g_line, &t.gray(g_line));
    }
    let c_line = "  [C + Enter] Cornetas (agregar / abrir otra)";
    box_line(t, c_line, &t.gray(c_line));
    box_line(t, "", "");
    let foot = "Deja esta ventana abierta mientras juegas.";
    box_line(t, foot, &t.gray(foot));
    println!("  {}{}{}", t.green("╰"), t.green(&border), t.green("╯"));
    println!();
    println!(
        "  {}",
        t.gray(&format!(
            "{} {}  •  corneta.log  •  --update  •  --reset",
            s.engine_label,
            if s.soloist_version.is_empty() {
                "".to_string()
            } else {
                s.soloist_version.clone()
            }
        ))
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

fn check_mcserver_caps(server_url: &str, token: &str, logger: &AppLogger) -> (bool, bool) {
    let status_url = format!("{}/status", server_url.trim_end_matches('/'));
    match ureq::get(&status_url)
        .set("Authorization", &format!("Bearer {}", token))
        .timeout(Duration::from_secs(5))
        .call()
    {
        Ok(resp) => {
            let supports_live = resp
                .into_json::<Value>()
                .ok()
                .and_then(|v| v.get("audioStream").and_then(|b| b.as_bool()))
                .unwrap_or(false);
            logger.log(&format!(
                "MCServerHost accesible en {} (audio en vivo={}).",
                server_url, supports_live
            ));
            (true, supports_live)
        }
        Err(e) => {
            logger.log(&format!("MCServerHost no respondió ({}): {}", status_url, e));
            (false, false)
        }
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

fn has_file_content(p: &Path) -> bool {
    p.exists() && fs::metadata(p).map(|m| m.len() > 10).unwrap_or(false)
}

fn sanitize_profile_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch == ' ') && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 20 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "corneta".to_string()
    } else {
        trimmed
    }
}

fn next_profile_id(name: &str, existing: &[AppConfig]) -> String {
    if existing.is_empty() {
        return "default".to_string();
    }
    let base = sanitize_profile_slug(name);
    if !existing.iter().any(|p| p.id.eq_ignore_ascii_case(&base)) {
        return base;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{}-{}", base, n);
        if !existing.iter().any(|p| p.id.eq_ignore_ascii_case(&candidate)) {
            return candidate;
        }
        n += 1;
    }
}

fn profile_dirs(exe_dir: &Path, profile_id: &str) -> (PathBuf, PathBuf, PathBuf) {
    let clean = profile_id.trim();
    if clean.is_empty() || clean.eq_ignore_ascii_case("default") {
        (
            exe_dir.join("soloist_data"),
            exe_dir.join("golibrespot_data"),
            exe_dir.to_path_buf(),
        )
    } else {
        let base = exe_dir.join("profiles").join(sanitize_profile_slug(clean));
        (base.join("soloist_data"), base.join("golibrespot_data"), base)
    }
}

fn normalize_profile(mut cfg: AppConfig, idx: usize) -> Option<AppConfig> {
    if cfg.token.trim().is_empty() || cfg.name.trim().is_empty() {
        return None;
    }
    if cfg.id.trim().is_empty() {
        cfg.id = if idx == 0 {
            "default".to_string()
        } else {
            sanitize_profile_slug(&cfg.name)
        };
    }
    if cfg.server_url.trim().is_empty()
        || (!cfg.server_url.starts_with("http://") && !cfg.server_url.starts_with("https://"))
    {
        cfg.server_url = DEFAULT_SERVER_URL.to_string();
    }
    Some(cfg)
}

fn load_profiles(path: &Path) -> Vec<AppConfig> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    if let Ok(multi) = serde_json::from_str::<MultiConfigFile>(&text) {
        return multi
            .profiles
            .into_iter()
            .enumerate()
            .filter_map(|(i, p)| normalize_profile(p, i))
            .collect();
    }
    if let Ok(single) = serde_json::from_str::<AppConfig>(&text) {
        return normalize_profile(single, 0).into_iter().collect();
    }
    Vec::new()
}

fn write_profiles_atomic(path: &Path, profiles: &[AppConfig]) {
    let file_data = MultiConfigFile {
        profiles: profiles.to_vec(),
    };
    if let Ok(text) = serde_json::to_string_pretty(&file_data) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, &text).is_ok() {
            if fs::rename(&tmp, path).is_err() {
                let _ = fs::write(path, &text);
                let _ = fs::remove_file(&tmp);
            }
        }
    }
}

fn save_config(path: &Path, cfg: &AppConfig) {
    let mut profiles = load_profiles(path);
    let mut updated = cfg.clone();
    if updated.id.trim().is_empty() {
        updated.id = next_profile_id(&updated.name, &profiles);
    }
    if let Some(slot) = profiles.iter_mut().find(|p| p.id == updated.id) {
        *slot = updated;
    } else {
        profiles.push(updated);
    }
    write_profiles_atomic(path, &profiles);
}

fn delete_profile(path: &Path, profile_id: &str) {
    let mut profiles = load_profiles(path);
    profiles.retain(|p| p.id != profile_id);
    write_profiles_atomic(path, &profiles);
}

fn select_startup_profile(
    cfg_path: &Path,
    forced_profile: Option<&str>,
    theme: &Theme,
    logger: &AppLogger,
    ansi_enabled: bool,
    stdin_hub: &mut StdinHub,
) -> Option<AppConfig> {
    let mut profiles = load_profiles(cfg_path);
    if let Some(target) = forced_profile {
        if let Some(found) = profiles
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(target) || p.name.eq_ignore_ascii_case(target))
        {
            return Some(found.clone());
        }
        print_header(
            theme,
            ansi_enabled,
            "No encontré esa corneta",
            &format!("Perfil solicitado: {}", target),
        );
    }
    if profiles.is_empty() {
        return setup_wizard(cfg_path, theme, logger, ansi_enabled, stdin_hub);
    }
    if profiles.len() == 1 && forced_profile.is_none() {
        return Some(profiles[0].clone());
    }

    loop {
        print_header(
            theme,
            ansi_enabled,
            "Tus Cornetas Guardadas",
            "Puedes abrir varias cornetas a la vez en ventanas separadas",
        );
        for (idx, p) in profiles.iter().enumerate() {
            let eng = if p.engine == "golibrespot" {
                "Navegador / DJ X"
            } else {
                "Soloist"
            };
            println!(
                "  {} {} {}",
                theme.bold_green(&format!("[{}]", idx + 1)),
                theme.bold_white(&p.name),
                theme.gray(&format!("({}, id={})", eng, p.id))
            );
        }
        println!();
        println!("  {} Agregar otra corneta (nuevo token)", theme.cyan("[A]"));
        println!("  {} Abrir TODAS en ventanas separadas", theme.cyan("[T]"));
        println!("  {} Borrar una corneta guardada", theme.gray("[D]"));
        println!();

        let choice = prompt_with_hub(
            stdin_hub,
            &format!("  {} ", theme.bold_white("Elige una opción (Enter = 1):")),
        );
        let low = choice.trim().to_ascii_lowercase();
        if low.is_empty() {
            return profiles.into_iter().next();
        }
        if low == "a" {
            if let Some(new_cfg) = setup_wizard(cfg_path, theme, logger, ansi_enabled, stdin_hub) {
                return Some(new_cfg);
            }
            profiles = load_profiles(cfg_path);
            continue;
        }
        if low == "t" {
            for p in profiles.iter().skip(1) {
                open_profile_in_new_window(&p.id);
            }
            return profiles.into_iter().next();
        }
        if low == "d" {
            let num = prompt_with_hub(
                stdin_hub,
                &format!("  {} ", theme.yellow("Número de corneta a borrar:")),
            );
            if let Ok(n) = num.trim().parse::<usize>() {
                if n >= 1 && n <= profiles.len() {
                    let removed = profiles[n - 1].clone();
                    delete_profile(cfg_path, &removed.id);
                    profiles = load_profiles(cfg_path);
                    if profiles.is_empty() {
                        return setup_wizard(cfg_path, theme, logger, ansi_enabled, stdin_hub);
                    }
                }
            }
            continue;
        }
        if let Ok(n) = low.parse::<usize>() {
            if n >= 1 && n <= profiles.len() {
                return Some(profiles[n - 1].clone());
            }
        }
    }
}

fn manage_profiles_menu(
    cfg_path: &Path,
    current: &AppConfig,
    theme: &Theme,
    logger: &AppLogger,
    ansi_enabled: bool,
    stdin_hub: &mut StdinHub,
) -> Option<AppConfig> {
    loop {
        let profiles = load_profiles(cfg_path);
        print_header(
            theme,
            ansi_enabled,
            "Gestionar Cornetas",
            &format!("Actual: {}", current.name),
        );
        for (idx, p) in profiles.iter().enumerate() {
            let mark = if p.id == current.id { " ★" } else { "" };
            println!(
                "  {} {}{}",
                theme.bold_green(&format!("[{}]", idx + 1)),
                theme.bold_white(&p.name),
                theme.green(mark)
            );
        }
        println!();
        println!("  {} Agregar nueva corneta (y abrir en esta ventana)", theme.cyan("[A]"));
        println!("  {} Abrir otra corneta en ventana NUEVA (sonar a la vez)", theme.cyan("[V]"));
        println!("  {} Volver a la corneta actual", theme.gray("[Enter]"));
        println!();

        let choice = prompt_with_hub(
            stdin_hub,
            &format!("  {} ", theme.bold_white("Opción:")),
        );
        let low = choice.trim().to_ascii_lowercase();
        if low.is_empty() {
            return None;
        }
        if low == "a" {
            return setup_wizard(cfg_path, theme, logger, ansi_enabled, stdin_hub);
        }
        if low == "v" {
            let num = prompt_with_hub(
                stdin_hub,
                &format!("  {} ", theme.bold_white("Número de corneta (Enter = nueva):")),
            );
            if num.trim().is_empty() {
                if let Some(new_cfg) = setup_wizard(cfg_path, theme, logger, ansi_enabled, stdin_hub) {
                    open_profile_in_new_window(&new_cfg.id);
                }
                return None;
            }
            if let Ok(n) = num.trim().parse::<usize>() {
                if n >= 1 && n <= profiles.len() {
                    let target = &profiles[n - 1];
                    if target.id != current.id {
                        open_profile_in_new_window(&target.id);
                    }
                    return None;
                }
            }
            continue;
        }
        if let Ok(n) = low.parse::<usize>() {
            if n >= 1 && n <= profiles.len() {
                return Some(profiles[n - 1].clone());
            }
        }
    }
}

#[cfg(windows)]
fn open_profile_in_new_window(profile_id: &str) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    if let Ok(exe) = env::current_exe() {
        let _ = Command::new(exe)
            .args(["--profile", profile_id])
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn();
    }
}

#[cfg(not(windows))]
fn open_profile_in_new_window(_profile_id: &str) {}

#[cfg(windows)]
fn set_console_title(title: &str) {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleTitleW(lp_console_title: *const u16) -> i32;
    }
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetConsoleTitleW(wide.as_ptr());
    }
}

#[cfg(not(windows))]
fn set_console_title(_title: &str) {}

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
fn bring_terminal_to_front() {
    use std::ffi::c_void;
    const SW_RESTORE: i32 = 9;
    const SW_SHOW: i32 = 5;
    const ASFW_ANY: u32 = u32::MAX;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleWindow() -> *mut c_void;
        fn GetCurrentThreadId() -> u32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn IsIconic(h_wnd: *mut c_void) -> i32;
        fn ShowWindow(h_wnd: *mut c_void, n_cmd_show: i32) -> i32;
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(h_wnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
        fn AttachThreadInput(id_attach: u32, id_attach_to: u32, f_attach: i32) -> i32;
        fn SetForegroundWindow(h_wnd: *mut c_void) -> i32;
        fn BringWindowToTop(h_wnd: *mut c_void) -> i32;
        fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
    }

    unsafe {
        let hwnd = GetConsoleWindow();
        if hwnd.is_null() {
            return;
        }
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if IsIconic(hwnd) != 0 {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let fg = GetForegroundWindow();
        let fg_thread = if !fg.is_null() {
            GetWindowThreadProcessId(fg, std::ptr::null_mut())
        } else {
            0
        };
        let my_thread = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != my_thread
            && AttachThreadInput(my_thread, fg_thread, 1) != 0;
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(my_thread, fg_thread, 0);
        }
    }
}

#[cfg(not(windows))]
fn bring_terminal_to_front() {}

#[cfg(windows)]
fn write_clipboard(text: &str) -> bool {
    let escaped = text.replace('\'', "''");
    let mut cmd = Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-Command",
        &format!("Set-Clipboard -Value '{}'", escaped),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    hide_window(&mut cmd);
    matches!(cmd.status(), Ok(s) if s.success())
}

#[cfg(not(windows))]
fn write_clipboard(_text: &str) -> bool {
    false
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
fn stop_local_engine_processes(exe_dir: &Path, data_dir_filter: Option<&Path>, logger: &AppLogger) {
    let target_soloist = exe_dir.join("soloist.exe").to_string_lossy().replace('\'', "''");
    let target_golib = exe_dir
        .join("go-librespot.exe")
        .to_string_lossy()
        .replace('\'', "''");
    let filter_dir = data_dir_filter
        .map(|p| p.to_string_lossy().replace('\'', "''"))
        .unwrap_or_default();
    let script = format!(
        "$ErrorActionPreference = 'SilentlyContinue'\n\
         $targets = @('{soloist}', '{golib}')\n\
         $filterDir = '{filter}'\n\
         $procs = Get-CimInstance Win32_Process -Filter \"Name='soloist.exe' OR Name='go-librespot.exe'\"\n\
         foreach ($p in $procs) {{\n\
           if ($p.ExecutablePath -and ($targets | Where-Object {{ $_ -ieq $p.ExecutablePath }})) {{\n\
             if ($filterDir -ne '') {{\n\
               if (-not $p.CommandLine -or $p.CommandLine.IndexOf($filterDir, [StringComparison]::OrdinalIgnoreCase) -lt 0) {{\n\
                 continue\n\
               }}\n\
             }}\n\
             Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue\n\
             Write-Output ('KILLED:' + $p.Name + ':' + $p.ProcessId)\n\
           }}\n\
         }}",
        soloist = target_soloist,
        golib = target_golib,
        filter = filter_dir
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
                logger.log(&format!("Cerrado proceso previo ({}).", trimmed));
            }
        }
        if !txt.trim().is_empty() {
            thread::sleep(Duration::from_millis(500));
        }
    }
}

#[cfg(not(windows))]
fn stop_local_engine_processes(_exe_dir: &Path, _data_dir_filter: Option<&Path>, _logger: &AppLogger) {}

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
fn acquire_single_instance_guard(profile_id: &str) -> Option<SingleInstanceGuard> {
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

    let slug = sanitize_profile_slug(profile_id);
    let mutex_name = format!("Local\\CornetaSpotify_{}", slug);
    let name: Vec<u16> = mutex_name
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
fn acquire_single_instance_guard(_profile_id: &str) -> Option<SingleInstanceGuard> {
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
        bring_terminal_to_front();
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
