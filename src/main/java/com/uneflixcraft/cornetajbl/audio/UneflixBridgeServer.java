package com.uneflixcraft.cornetajbl.audio;

import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.audio.SpotifyMirrorService.PendingPkce;
import com.uneflixcraft.cornetajbl.manager.PlayerSpotifyManager.LinkMode;
import com.uneflixcraft.cornetajbl.manager.PlayerSpotifyManager.PlayerLink;
import com.uneflixcraft.cornetajbl.manager.PlayerSpotifyManager.SpeakerLink;
import com.uneflixcraft.cornetajbl.manager.PlayerSpotifyManager.SpeakerMatch;
import com.uneflixcraft.cornetajbl.model.BlockKey;
import com.uneflixcraft.cornetajbl.model.FixedSpeakerData;
import com.uneflixcraft.cornetajbl.model.SongInfo;
import com.uneflixcraft.cornetajbl.util.TextUtil;
import org.bukkit.Bukkit;
import org.bukkit.configuration.file.YamlConfiguration;
import org.bukkit.entity.Player;
import org.bukkit.inventory.ItemStack;

import java.io.BufferedInputStream;
import java.io.EOFException;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.URLDecoder;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.HashMap;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Puente HTTP multiusuario ("Uneflix Server") para conectar receptores externos de Spotify Connect
 * basados en librespot o go-librespot (como funciona Spotifast) con la corneta personal de cada jugador.
 *
 * Cada jugador puede usar su propio token (/corneta spotify token) para controlar exclusivamente su corneta.
 * También mantiene soporte opcional para un token global de administrador definido en config.yml.
 */
public class UneflixBridgeServer {

    private record AuthTarget(boolean isGlobal, PlayerLink playerLink, SpeakerLink speaker) {
        String label(String globalName) {
            if (isGlobal) return globalName;
            return speaker != null ? speaker.getName() : playerLink.getDeviceName();
        }
        boolean hasSpeakerLinked() {
            return speaker != null && speaker.isLinked();
        }
        LinkMode mode() {
            return speaker != null ? speaker.getMode() : LinkMode.NONE;
        }
        BlockKey fixedKey() {
            return speaker != null ? speaker.getFixedKey() : null;
        }
    }

    private static final String DEFAULT_PLACEHOLDER_TOKEN = "cambia-este-token-secreto";
    private static final int MAX_BODY_BYTES = 16 * 1024;
    private static final long LIVE_AUDIO_ACTIVE_WINDOW_MS = 4_000L;
    private static final short[] SILENCE_FRAME = new short[960];
    private static final int[] IMA_INDEX_TABLE = {
            -1, -1, -1, -1, 2, 4, 6, 8,
            -1, -1, -1, -1, 2, 4, 6, 8
    };
    private static final int[] IMA_STEP_TABLE = {
            7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31,
            34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143,
            157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658,
            724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024,
            3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899,
            15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767
    };

    private final CornetaJblPlugin plugin;
    private final File stateFile;
    private final ConcurrentHashMap<String, Long> activeAudioStreams = new ConcurrentHashMap<>();
    private final AtomicLong audioStreamSeq = new AtomicLong(1L);

    private HttpServer server;
    private ExecutorService httpExecutor;
    private volatile boolean running;
    private volatile String deviceName = "Corneta Uneflix";
    private volatile int port = 8765;
    private volatile String globalToken = "";

    private volatile BlockKey linkedFixedKey;
    private volatile UUID linkedBluetoothOwner;

    public UneflixBridgeServer(CornetaJblPlugin plugin) {
        this.plugin = plugin;
        File dataDir = new File(plugin.getDataFolder(), "data");
        if (!dataDir.exists()) dataDir.mkdirs();
        this.stateFile = new File(dataDir, "uneflix.yml");
        loadLinkState();
    }

    public synchronized void startOrReload() {
        stop();

        this.deviceName = plugin.getConfig().getString("spotify.uneflix-server.nombre-dispositivo", "Corneta Uneflix");
        this.port = plugin.getConfig().getInt("spotify.uneflix-server.puerto", 8765);
        this.globalToken = plugin.getConfig().getString("spotify.uneflix-server.token", "").trim();
        if (DEFAULT_PLACEHOLDER_TOKEN.equals(this.globalToken)) {
            this.globalToken = "";
        }

        boolean enabled = plugin.getConfig().getBoolean("spotify.uneflix-server.habilitado", false);
        if (!enabled) {
            return;
        }

        String host = plugin.getConfig().getString("spotify.uneflix-server.host", "0.0.0.0").trim();
        try {
            HttpServer http = HttpServer.create(new InetSocketAddress(host, port), 0);
            http.createContext("/status", this::handleStatus);
            http.createContext("/event", this::handleEvent);
            http.createContext("/audio", this::handleAudioStream);
            http.createContext("/callback", this::handleSpotifyCallback);
            http.createContext("/conectar", this::handleWebConnect);
            ExecutorService exec = Executors.newCachedThreadPool(r -> {
                Thread t = new Thread(r, "CornetaJBL-UneflixServer");
                t.setDaemon(true);
                return t;
            });
            http.setExecutor(exec);
            http.start();
            this.httpExecutor = exec;
            this.server = http;
            this.running = true;
            String modeNote = globalToken.isBlank()
                    ? "tokens personales por jugador"
                    : "tokens por jugador + token global admin";
            plugin.getLogger().info("[Uneflix Server] Activo en " + host + ":" + port + " (" + modeNote + ").");
        } catch (IOException e) {
            plugin.getLogger().severe("[Uneflix Server] No se pudo abrir el puerto " + port + ": " + e.getMessage());
        }
    }

    public synchronized void stop() {
        if (server != null) {
            try { server.stop(0); } catch (Exception ignored) {}
            server = null;
        }
        if (httpExecutor != null) {
            httpExecutor.shutdownNow();
            httpExecutor = null;
        }
        running = false;
    }

    public boolean isRunning() { return running; }
    public String getDeviceName() { return deviceName; }
    public int getPort() { return port; }
    public String getPublicUrl() {
        String configured = plugin.getConfig().getString("spotify.uneflix-server.url-publica", "").trim();
        if (configured.endsWith("/")) configured = configured.substring(0, configured.length() - 1);
        return configured;
    }
    public boolean hasWebConnectPage() {
        return running && !getPublicUrl().isBlank();
    }
    public boolean isLinkedToFixed(BlockKey key) { return key != null && key.equals(linkedFixedKey); }
    public boolean isLinkedToBluetoothOwner(UUID ownerUuid) { return ownerUuid != null && ownerUuid.equals(linkedBluetoothOwner); }

    public String getLinkedSummary() {
        if (linkedFixedKey != null) {
            return "Corneta JBL Fija (" + linkedFixedKey.world() + " "
                    + linkedFixedKey.x() + ", " + linkedFixedKey.y() + ", " + linkedFixedKey.z() + ")";
        }
        if (linkedBluetoothOwner != null) {
            var op = Bukkit.getOfflinePlayer(linkedBluetoothOwner);
            String name = op.getName() != null ? op.getName() : linkedBluetoothOwner.toString();
            return "Cornetica Bluetooth de " + name;
        }
        return "Ninguna";
    }

    public void unlinkFixedIfMatches(BlockKey key) {
        if (key != null && key.equals(this.linkedFixedKey)) {
            this.linkedFixedKey = null;
            this.linkedBluetoothOwner = null;
            saveLinkState();
        }
    }

    private void handleStatus(HttpExchange exchange) throws IOException {
        if (!"GET".equalsIgnoreCase(exchange.getRequestMethod())) {
            sendJson(exchange, 405, errorJson("Usa GET para /status"));
            return;
        }

        AuthTarget auth = authenticate(exchange);
        if (auth == null) {
            // Sin token: solo estado público mínimo para no filtrar canciones de jugadores
            JsonObject pub = new JsonObject();
            pub.addProperty("ok", true);
            pub.addProperty("server", "Uneflix Server");
            pub.addProperty("multiUser", true);
            pub.addProperty("audioReady", plugin.getVoiceBridge().isAudioReady());
            pub.addProperty("audioStream", true);
            pub.addProperty("audioCodec", "ima-adpcm-48k");
            sendJson(exchange, 200, pub);
            return;
        }

        JsonObject obj = new JsonObject();
        obj.addProperty("ok", true);
        obj.addProperty("audioReady", plugin.getVoiceBridge().isAudioReady());
        obj.addProperty("audioStream", true);
        obj.addProperty("audioCodec", "ima-adpcm-48k");

        if (auth.isGlobal()) {
            obj.addProperty("scope", "global");
            obj.addProperty("device", deviceName);
            obj.addProperty("linked", linkedFixedKey != null || linkedBluetoothOwner != null);
            obj.addProperty("target", getLinkedSummary());
            fillSessionStatus(obj, findGlobalSession(), readGlobalVolume());
        } else {
            SpeakerLink sp = auth.speaker();
            obj.addProperty("scope", "player");
            obj.addProperty("speakerId", sp != null ? sp.getId() : "");
            obj.addProperty("device", auth.label(deviceName));
            obj.addProperty("linked", auth.hasSpeakerLinked());
            obj.addProperty("target", sp != null ? sp.getTargetSummary() : "Ninguna");
            fillSessionStatus(obj, findSession(auth), readSpeakerVolumeForAuth(auth));
        }
        sendJson(exchange, 200, obj);
    }

    private void fillSessionStatus(JsonObject obj, PlaybackSession session, double fallbackVol) {
        if (session != null && session.isRunning()) {
            obj.addProperty("playing", !session.isPaused());
            obj.addProperty("paused", session.isPaused());
            obj.addProperty("volume", VolumeMath.toPercent(session.getVolume()));
            obj.addProperty("position_ms", session.getPositionMs());
            obj.addProperty("duration_ms", session.getDurationMs());
            obj.addProperty("title", session.getSong().title());
            obj.addProperty("artist", session.getSong().author());
        } else {
            obj.addProperty("playing", false);
            obj.addProperty("paused", false);
            obj.addProperty("volume", VolumeMath.toPercent(fallbackVol));
            obj.addProperty("position_ms", 0L);
            obj.addProperty("duration_ms", 0L);
        }
    }

    private void handleEvent(HttpExchange exchange) throws IOException {
        if (!"POST".equalsIgnoreCase(exchange.getRequestMethod())) {
            sendJson(exchange, 405, errorJson("Usa POST para /event"));
            return;
        }

        AuthTarget auth = authenticate(exchange);
        if (auth == null) {
            sendJson(exchange, 401, errorJson("Token inválido o ausente"));
            return;
        }

        byte[] rawBytes = exchange.getRequestBody().readNBytes(MAX_BODY_BYTES + 1);
        if (rawBytes.length > MAX_BODY_BYTES) {
            sendJson(exchange, 413, errorJson("Body demasiado grande"));
            return;
        }

        JsonObject body;
        try {
            body = JsonParser.parseString(new String(rawBytes, StandardCharsets.UTF_8)).getAsJsonObject();
        } catch (Exception e) {
            sendJson(exchange, 400, errorJson("JSON inválido"));
            return;
        }

        String action = getString(body, "action").toLowerCase();
        if (action.isBlank()) {
            sendJson(exchange, 400, errorJson("Falta el campo 'action' (play|pause|resume|toggle|stop|volume|seek)"));
            return;
        }

        boolean hasTarget = auth.isGlobal()
                ? (linkedFixedKey != null || linkedBluetoothOwner != null)
                : auth.hasSpeakerLinked();

        if (!hasTarget) {
            sendJson(exchange, 409, errorJson("No hay ninguna corneta vinculada. Usa /corneta spotify vincular dentro del juego."));
            return;
        }

        switch (action) {
            case "play" -> handlePlayAction(exchange, auth, body);
            case "metadata" -> handleMetadataAction(exchange, auth, body);
            case "pause" -> {
                Bukkit.getScheduler().runTask(plugin, () -> {
                    PlaybackSession s = findSession(auth);
                    if (s != null) s.setPaused(true);
                });
                sendJson(exchange, 200, okJson("Pausado"));
            }
            case "resume" -> {
                Bukkit.getScheduler().runTask(plugin, () -> {
                    PlaybackSession s = findSession(auth);
                    if (s != null) s.setPaused(false);
                });
                sendJson(exchange, 200, okJson("Reanudado"));
            }
            case "toggle" -> {
                Bukkit.getScheduler().runTask(plugin, () -> {
                    PlaybackSession s = findSession(auth);
                    if (s != null) s.setPaused(!s.isPaused());
                });
                sendJson(exchange, 200, okJson("Alternado play/pausa"));
            }
            case "stop" -> {
                Bukkit.getScheduler().runTask(plugin, () -> stopTarget(auth));
                sendJson(exchange, 200, okJson("Detenido"));
            }
            case "volume" -> {
                if (!body.has("volume") || body.get("volume").isJsonNull()) {
                    sendJson(exchange, 400, errorJson("Falta el campo 'volume' (0-100 o 0.0-1.0)"));
                    return;
                }
                double rawVol;
                try {
                    rawVol = body.get("volume").getAsDouble();
                } catch (Exception e) {
                    sendJson(exchange, 400, errorJson("Valor 'volume' inválido"));
                    return;
                }
                double normalized = rawVol > 1.0 ? rawVol / 100.0 : rawVol;
                double clamped = VolumeMath.clamp(normalized);
                Bukkit.getScheduler().runTask(plugin, () -> applyTargetVolume(auth, clamped));
                JsonObject res = okJson("Volumen actualizado");
                res.addProperty("volume", VolumeMath.toPercent(clamped));
                sendJson(exchange, 200, res);
            }
            case "seek" -> {
                Long rawPos = getOptionalLong(body, "position_ms", "positionMs", "position");
                if (rawPos == null) {
                    sendJson(exchange, 400, errorJson("Falta el campo 'position_ms' (milisegundos >= 0)"));
                    return;
                }
                long posMs = Math.max(0L, rawPos);
                Bukkit.getScheduler().runTask(plugin, () -> {
                    PlaybackSession s = findSession(auth);
                    if (s != null) s.seekTo(posMs);
                });
                JsonObject res = okJson("Posición actualizada");
                res.addProperty("position_ms", posMs);
                sendJson(exchange, 200, res);
            }
            default -> sendJson(exchange, 400, errorJson("Acción desconocida: " + action));
        }
    }

    private void handleMetadataAction(HttpExchange exchange, AuthTarget auth, JsonObject body) throws IOException {
        String title = firstNonBlank(getString(body, "title"), "Spotify en vivo");
        String artist = getString(body, "artist");
        long durationMs = getOptionalLong(body, "duration_ms", "durationMs") != null
                ? Math.max(0L, getOptionalLong(body, "duration_ms", "durationMs"))
                : 0L;
        String label = auth.label(deviceName);
        SongInfo song = new SongInfo("live", title, artist, durationMs, label);
        Bukkit.getScheduler().runTask(plugin, () -> {
            PlaybackSession s = findSession(auth);
            if (s != null && s.isRunning() && s.isLiveAudio()) {
                s.updateSongMetadata(song);
            }
            if (!auth.isGlobal() && auth.mode() == LinkMode.BLUETOOTH) {
                Player p = Bukkit.getPlayer(auth.playerLink().getPlayerUuid());
                if (p != null && p.isOnline()) {
                    p.sendActionBar(TextUtil.color("&a♫ [" + label + "] &f" + TextUtil.truncate(title, 34)));
                }
            }
        });
        sendJson(exchange, 200, okJson("Metadata actualizada"));
    }

    private void handlePlayAction(HttpExchange exchange, AuthTarget auth, JsonObject body) throws IOException {
        String title = getString(body, "title");
        String artist = getString(body, "artist");
        String rawUrl = firstNonBlank(getString(body, "spotify_url"), getString(body, "url"));
        boolean isLiveHint = body.has("live") && !body.get("live").isJsonNull() && body.get("live").getAsBoolean();
        Long durOpt = getOptionalLong(body, "duration_ms", "durationMs");
        long durationMs = durOpt != null ? Math.max(0L, durOpt) : 0L;

        // Si el stream de audio real (POST /audio) está activo, no lanzar YouTube: solo actualizar metadata
        if (isLiveHint || isLiveStreamActive(auth)) {
            String displayTitle = title.isBlank() ? "Spotify en vivo" : title;
            String label = auth.label(deviceName);
            SongInfo song = new SongInfo("live", displayTitle, artist, durationMs, label);
            Bukkit.getScheduler().runTask(plugin, () -> {
                PlaybackSession live = ensureLiveSession(auth, song);
                if (live != null) live.updateSongMetadata(song);
                if (!auth.isGlobal() && auth.mode() == LinkMode.BLUETOOTH) {
                    Player p = Bukkit.getPlayer(auth.playerLink().getPlayerUuid());
                    if (p != null && p.isOnline()) {
                        p.sendActionBar(TextUtil.color("&a♫ [" + label + "] &f" + TextUtil.truncate(displayTitle, 34)));
                    }
                }
            });
            JsonObject res = okJson("Audio en vivo activo; metadata actualizada");
            res.addProperty("live", true);
            sendJson(exchange, 200, res);
            return;
        }

        // Ignorar placeholders de Spotify DJ/media cuando estamos en modo fallback YouTube
        if (isSpotifyPlaceholder(rawUrl, title, artist)) {
            JsonObject res = okJson("Segmento especial de Spotify omitido en modo respaldo");
            res.addProperty("ignored", true);
            sendJson(exchange, 200, res);
            return;
        }

        String query = firstNonBlank(
                rawUrl,
                getString(body, "query")
        );
        if (query.isBlank() && !title.isBlank()) {
            query = artist.isBlank() ? title : artist + " - " + title;
        }
        if (query.isBlank()) {
            sendJson(exchange, 400, errorJson("Envía 'spotify_url', 'url', 'query' o 'title' (+ 'artist')."));
            return;
        }

        String label = auth.label(deviceName);
        final String finalQuery = query;
        Long requestedPos = getOptionalLong(body, "position_ms", "positionMs", "position");
        final long initialPosMs = requestedPos != null ? Math.max(0L, requestedPos) : 0L;
        plugin.getYoutubeService().searchForBurn(finalQuery, label).whenComplete((song, error) -> {
            if (error != null || song == null) {
                plugin.getLogger().warning("[Uneflix Server] No se encontró audio para '" + finalQuery + "' (" + label + "): "
                        + (error != null ? error.getMessage() : "null"));
                return;
            }
            Bukkit.getScheduler().runTask(plugin, () -> {
                if (isLiveStreamActive(auth)) return;
                playOnTarget(auth, label, song, initialPosMs);
            });
        });

        JsonObject res = okJson("Buscando y enviando canción a " + label);
        res.addProperty("device", label);
        res.addProperty("query", finalQuery);
        if (initialPosMs > 0L) res.addProperty("position_ms", initialPosMs);
        sendJson(exchange, 202, res);
    }

    private boolean isSpotifyPlaceholder(String url, String title, String artist) {
        String lowUrl = url != null ? url.toLowerCase() : "";
        if (lowUrl.contains("spotify:media:")) return true;
        String lowTitle = title != null ? title.trim().toLowerCase() : "";
        String lowArtist = artist != null ? artist.trim().toLowerCase() : "";
        return (lowTitle.equals("up next") || lowTitle.equals("dj")) && (lowArtist.isEmpty() || lowArtist.equals("n/a"));
    }

    private boolean isLiveStreamActive(AuthTarget auth) {
        PlaybackSession s = findSession(auth);
        if (s != null && s.isRunning() && s.isLiveAudio()) {
            return System.currentTimeMillis() - s.getLastLiveFrameAtMs() < LIVE_AUDIO_ACTIVE_WINDOW_MS;
        }
        return false;
    }

    private String authKey(AuthTarget auth) {
        if (auth.isGlobal()) return "global";
        String spId = auth.speaker() != null ? auth.speaker().getId() : "0";
        return auth.playerLink().getPlayerUuid() + ":" + spId;
    }

    private PlaybackSession ensureLiveSession(AuthTarget auth, SongInfo metadata) {
        if (auth.isGlobal()) {
            if (linkedFixedKey != null) {
                FixedSpeakerData data = plugin.getFixedSpeakerManager().get(linkedFixedKey);
                if (data == null) return null;
                return plugin.getVoiceBridge().startOrGetLiveFixedSession(data, metadata, null);
            }
            if (linkedBluetoothOwner != null) {
                Player p = Bukkit.getPlayer(linkedBluetoothOwner);
                if (p == null || !p.isOnline()) return null;
                ItemStack bt = findBluetoothSpeaker(p);
                if (bt == null) return null;
                return plugin.getVoiceBridge().startOrGetLivePortableSession(p, bt, metadata);
            }
            return null;
        }
        if (auth.mode() == LinkMode.FIXED && auth.fixedKey() != null) {
            FixedSpeakerData data = plugin.getFixedSpeakerManager().get(auth.fixedKey());
            if (data == null) return null;
            Player owner = Bukkit.getPlayer(auth.playerLink().getPlayerUuid());
            return plugin.getVoiceBridge().startOrGetLiveFixedSession(data, metadata, owner);
        }
        if (auth.mode() == LinkMode.BLUETOOTH) {
            Player p = Bukkit.getPlayer(auth.playerLink().getPlayerUuid());
            if (p == null || !p.isOnline()) return null;
            ItemStack bt = findBluetoothSpeaker(p);
            if (bt == null) return null;
            return plugin.getVoiceBridge().startOrGetLivePortableSession(p, bt, metadata);
        }
        return null;
    }

    private void handleAudioStream(HttpExchange exchange) throws IOException {
        if (!"POST".equalsIgnoreCase(exchange.getRequestMethod())) {
            sendJson(exchange, 405, errorJson("Usa POST para /audio"));
            return;
        }
        AuthTarget auth = authenticate(exchange);
        if (auth == null) {
            sendJson(exchange, 401, errorJson("Token inválido o ausente"));
            return;
        }
        boolean hasTarget = auth.isGlobal()
                ? (linkedFixedKey != null || linkedBluetoothOwner != null)
                : auth.hasSpeakerLinked();
        if (!hasTarget) {
            sendJson(exchange, 409, errorJson("No hay ninguna corneta vinculada."));
            return;
        }

        String key = authKey(auth);
        long streamId = audioStreamSeq.getAndIncrement();
        activeAudioStreams.put(key, streamId);

        String label = auth.label(deviceName);
        plugin.getLogger().info("[Uneflix Server] Audio en vivo conectado para " + label + " (stream #" + streamId + ").");

        byte[] header = new byte[8];
        byte[] adpcmBuf = new byte[4 + 480];
        byte[] pcmBuf = new byte[1920];
        long lastEnsureAttemptMs = 0L;
        PlaybackSession cached = findSession(auth);
        if (cached != null && !cached.isLiveAudio()) cached = null;

        try (InputStream in = new BufferedInputStream(exchange.getRequestBody(), 8192)) {
            while (running && Long.valueOf(streamId).equals(activeAudioStreams.get(key))) {
                if (!readFullyOrEof(in, header, 8)) break;
                if (header[0] != 'C' || header[1] != 'J' || header[2] != 'B' || header[3] != 'L') {
                    // Resincronizar buscando el magic 'CJBL'
                    if (!resyncMagic(in, header)) break;
                }
                int codec = header[4] & 0xFF;
                int flags = header[5] & 0xFF;
                boolean isSilence = (flags & 1) != 0;

                short[] frame;
                if (isSilence) {
                    frame = SILENCE_FRAME;
                } else if (codec == 1) {
                    if (!readFullyOrEof(in, adpcmBuf, adpcmBuf.length)) break;
                    int predictor = (short) ((adpcmBuf[0] & 0xFF) | (adpcmBuf[1] << 8));
                    int stepIndex = adpcmBuf[2] & 0xFF;
                    frame = decodeImaAdpcm960(adpcmBuf, 4, predictor, stepIndex);
                } else if (codec == 2) {
                    if (!readFullyOrEof(in, pcmBuf, pcmBuf.length)) break;
                    frame = new short[960];
                    for (int i = 0; i < 960; i++) {
                        int off = i * 2;
                        frame[i] = (short) ((pcmBuf[off] & 0xFF) | (pcmBuf[off + 1] << 8));
                    }
                } else {
                    break;
                }

                long now = System.currentTimeMillis();
                if (cached == null || !cached.isRunning() || !cached.isLiveAudio()) {
                    cached = findSession(auth);
                    if (cached != null && !cached.isLiveAudio()) cached = null;
                }
                if (cached == null && !isSilence && now - lastEnsureAttemptMs > 1500L) {
                    lastEnsureAttemptMs = now;
                    SongInfo fallbackMeta = new SongInfo("live", "Spotify en vivo", "", 0L, label);
                    Bukkit.getScheduler().runTask(plugin, () -> ensureLiveSession(auth, fallbackMeta));
                }
                if (cached != null && cached.isRunning() && cached.isLiveAudio()) {
                    if (isSilence) cached.markLiveHeartbeat();
                    else cached.pushLiveFrame(frame);
                }
            }
        } catch (IOException ignored) {
        } finally {
            activeAudioStreams.remove(key, streamId);
            plugin.getLogger().info("[Uneflix Server] Audio en vivo desconectado para " + label + " (stream #" + streamId + ").");
        }

        try {
            sendJson(exchange, 200, okJson("Stream finalizado"));
        } catch (IOException ignored) {}
    }

    private boolean readFullyOrEof(InputStream in, byte[] buf, int len) throws IOException {
        int off = 0;
        while (off < len) {
            int n = in.read(buf, off, len - off);
            if (n < 0) return false;
            off += n;
        }
        return true;
    }

    private boolean resyncMagic(InputStream in, byte[] header) throws IOException {
        byte[] window = new byte[4];
        System.arraycopy(header, 4, window, 0, 4);
        int skipped = 0;
        while (skipped < 65536) {
            if (window[0] == 'C' && window[1] == 'J' && window[2] == 'B' && window[3] == 'L') {
                System.arraycopy(window, 0, header, 0, 4);
                return readFullyOrEof(in, header, 4);
            }
            int next = in.read();
            if (next < 0) return false;
            window[0] = window[1];
            window[1] = window[2];
            window[2] = window[3];
            window[3] = (byte) next;
            skipped++;
        }
        return false;
    }

    private short[] decodeImaAdpcm960(byte[] data, int offset, int predictor, int stepIndex) {
        short[] out = new short[960];
        int pred = predictor;
        int idx = Math.max(0, Math.min(88, stepIndex));
        int sampleIdx = 0;
        for (int i = 0; i < 480; i++) {
            int b = data[offset + i] & 0xFF;
            for (int n = 0; n < 2; n++) {
                int nibble = (n == 0) ? (b & 0x0F) : ((b >> 4) & 0x0F);
                int step = IMA_STEP_TABLE[idx];
                int diff = step >> 3;
                if ((nibble & 4) != 0) diff += step;
                if ((nibble & 2) != 0) diff += step >> 1;
                if ((nibble & 1) != 0) diff += step >> 2;
                if ((nibble & 8) != 0) pred -= diff;
                else pred += diff;
                if (pred > 32767) pred = 32767;
                else if (pred < -32768) pred = -32768;
                idx += IMA_INDEX_TABLE[nibble];
                if (idx < 0) idx = 0;
                else if (idx > 88) idx = 88;
                out[sampleIdx++] = (short) pred;
            }
        }
        return out;
    }

    private void playOnTarget(AuthTarget auth, String label, SongInfo song, long initialPosMs) {
        if (auth.isGlobal()) {
            playOnSpeaker(linkedFixedKey, linkedBluetoothOwner, label, song, initialPosMs);
        } else {
            BlockKey fixed = auth.mode() == LinkMode.FIXED ? auth.fixedKey() : null;
            UUID btOwner = auth.mode() == LinkMode.BLUETOOTH ? auth.playerLink().getPlayerUuid() : null;
            playOnSpeaker(fixed, btOwner, label, song, initialPosMs);
        }
    }

    private void playOnSpeaker(BlockKey fixedKey, UUID btOwner, String label, SongInfo song, long initialPosMs) {
        if (fixedKey != null) {
            FixedSpeakerData data = plugin.getFixedSpeakerManager().get(fixedKey);
            if (data == null) return;
            Player actor = btOwner != null ? Bukkit.getPlayer(btOwner) : null;
            plugin.getVoiceBridge().playFixedStream(data, song, actor, initialPosMs);
            return;
        }
        if (btOwner != null) {
            Player player = Bukkit.getPlayer(btOwner);
            if (player == null || !player.isOnline()) return;
            ItemStack bt = findBluetoothSpeaker(player);
            if (bt == null) return;
            if (plugin.getVoiceBridge().playPortableStream(player, bt, song, initialPosMs)) {
                player.sendActionBar(TextUtil.color("&a♫ [" + label + "] &f" + TextUtil.truncate(song.title(), 34)));
            }
        }
    }

    private void stopTarget(AuthTarget auth) {
        if (auth.isGlobal()) {
            if (linkedFixedKey != null) plugin.getVoiceBridge().stopFixed(linkedFixedKey);
            else if (linkedBluetoothOwner != null) plugin.getVoiceBridge().stopPortable(linkedBluetoothOwner);
        } else {
            if (auth.mode() == LinkMode.FIXED && auth.fixedKey() != null) {
                plugin.getVoiceBridge().stopFixed(auth.fixedKey());
            } else if (auth.mode() == LinkMode.BLUETOOTH) {
                plugin.getVoiceBridge().stopPortable(auth.playerLink().getPlayerUuid());
            }
        }
    }

    private void applyTargetVolume(AuthTarget auth, double volume) {
        if (auth.isGlobal()) {
            applySpeakerVolume(linkedFixedKey, linkedBluetoothOwner, volume);
        } else {
            BlockKey fixed = auth.mode() == LinkMode.FIXED ? auth.fixedKey() : null;
            UUID btOwner = auth.mode() == LinkMode.BLUETOOTH ? auth.playerLink().getPlayerUuid() : null;
            applySpeakerVolume(fixed, btOwner, volume);
        }
    }

    private void applySpeakerVolume(BlockKey fixedKey, UUID btOwner, double volume) {
        if (fixedKey != null) {
            FixedSpeakerData data = plugin.getFixedSpeakerManager().get(fixedKey);
            if (data != null) {
                data.setVolume(volume);
                plugin.getFixedSpeakerManager().save();
            }
            PlaybackSession s = plugin.getVoiceBridge().getFixedSession(fixedKey);
            if (s != null) s.setVolume(volume);
            return;
        }
        if (btOwner != null) {
            Player player = Bukkit.getPlayer(btOwner);
            if (player != null) {
                ItemStack bt = findBluetoothSpeaker(player);
                if (bt != null) plugin.getItemFactory().setSpeakerVolume(bt, volume);
            }
            PlaybackSession s = plugin.getVoiceBridge().getPortableSession(btOwner);
            if (s != null) s.setVolume(volume);
        }
    }

    private double readGlobalVolume() {
        return readSpeakerVolume(linkedFixedKey, linkedBluetoothOwner);
    }

    private double readSpeakerVolumeForAuth(AuthTarget auth) {
        BlockKey fixed = auth.mode() == LinkMode.FIXED ? auth.fixedKey() : null;
        UUID btOwner = auth.mode() == LinkMode.BLUETOOTH ? auth.playerLink().getPlayerUuid() : null;
        return readSpeakerVolume(fixed, btOwner);
    }

    private double readSpeakerVolume(BlockKey fixedKey, UUID btOwner) {
        if (fixedKey != null) {
            FixedSpeakerData data = plugin.getFixedSpeakerManager().get(fixedKey);
            return data != null ? data.getVolume() : 0.5;
        }
        if (btOwner != null) {
            Player player = Bukkit.getPlayer(btOwner);
            if (player != null) {
                ItemStack bt = findBluetoothSpeaker(player);
                if (bt != null) return plugin.getItemFactory().getSpeakerVolume(bt);
            }
        }
        return 0.5;
    }

    private PlaybackSession findSession(AuthTarget auth) {
        if (auth.isGlobal()) return findGlobalSession();
        if (auth.mode() == LinkMode.FIXED && auth.fixedKey() != null) {
            return plugin.getVoiceBridge().getFixedSession(auth.fixedKey());
        }
        if (auth.mode() == LinkMode.BLUETOOTH) {
            return plugin.getVoiceBridge().getPortableSession(auth.playerLink().getPlayerUuid());
        }
        return null;
    }

    private PlaybackSession findGlobalSession() {
        if (linkedFixedKey != null) return plugin.getVoiceBridge().getFixedSession(linkedFixedKey);
        if (linkedBluetoothOwner != null) return plugin.getVoiceBridge().getPortableSession(linkedBluetoothOwner);
        return null;
    }

    private ItemStack findBluetoothSpeaker(Player player) {
        for (ItemStack item : player.getInventory().getContents()) {
            if (plugin.getItemFactory().isBluetoothSpeaker(item)) return item;
        }
        return null;
    }

    private AuthTarget authenticate(HttpExchange exchange) {
        String provided = extractToken(exchange);
        if (provided == null || provided.isBlank()) return null;

        // 1. Verificar token global admin (si está configurado)
        if (!globalToken.isBlank() && MessageDigest.isEqual(
                provided.getBytes(StandardCharsets.UTF_8),
                globalToken.getBytes(StandardCharsets.UTF_8))) {
            return new AuthTarget(true, null, null);
        }

        // 2. Verificar token personal de cada corneta vinculada por jugador
        SpeakerMatch match = plugin.getPlayerSpotifyManager().findSpeakerByToken(provided);
        if (match != null) {
            return new AuthTarget(false, match.playerLink(), match.speaker());
        }
        return null;
    }

    private String extractToken(HttpExchange exchange) {
        String auth = exchange.getRequestHeaders().getFirst("Authorization");
        if (auth != null && auth.regionMatches(true, 0, "Bearer ", 0, 7)) {
            return auth.substring(7).trim();
        }
        String custom = exchange.getRequestHeaders().getFirst("X-Uneflix-Token");
        return custom != null ? custom.trim() : null;
    }

    private void loadLinkState() {
        this.linkedFixedKey = null;
        this.linkedBluetoothOwner = null;
        if (!stateFile.exists()) return;
        YamlConfiguration cfg = YamlConfiguration.loadConfiguration(stateFile);
        String mode = cfg.getString("mode", "");
        if ("fixed".equalsIgnoreCase(mode)) {
            this.linkedFixedKey = BlockKey.deserialize(cfg.getString("fixedKey", ""));
        } else if ("bluetooth".equalsIgnoreCase(mode)) {
            String rawUuid = cfg.getString("playerUuid", "");
            if (!rawUuid.isBlank()) {
                try { this.linkedBluetoothOwner = UUID.fromString(rawUuid); }
                catch (IllegalArgumentException ignored) {}
            }
        }
    }

    private synchronized void saveLinkState() {
        YamlConfiguration cfg = new YamlConfiguration();
        if (linkedFixedKey != null) {
            cfg.set("mode", "fixed");
            cfg.set("fixedKey", linkedFixedKey.serialize());
        } else if (linkedBluetoothOwner != null) {
            cfg.set("mode", "bluetooth");
            cfg.set("playerUuid", linkedBluetoothOwner.toString());
        } else {
            cfg.set("mode", "");
        }
        try {
            cfg.save(stateFile);
        } catch (IOException e) {
            plugin.getLogger().severe("[Uneflix Server] No se pudo guardar uneflix.yml: " + e.getMessage());
        }
    }

    private String getString(JsonObject obj, String key) {
        if (obj == null || !obj.has(key) || obj.get(key).isJsonNull()) return "";
        try { return obj.get(key).getAsString().trim(); } catch (Exception e) { return ""; }
    }

    private Long getOptionalLong(JsonObject obj, String... keys) {
        if (obj == null) return null;
        for (String key : keys) {
            if (!obj.has(key) || obj.get(key).isJsonNull()) continue;
            try {
                return Math.round(obj.get(key).getAsDouble());
            } catch (Exception ignored) {}
        }
        return null;
    }

    private String firstNonBlank(String... values) {
        for (String v : values) {
            if (v != null && !v.isBlank()) return v;
        }
        return "";
    }

    private JsonObject okJson(String message) {
        JsonObject o = new JsonObject();
        o.addProperty("ok", true);
        o.addProperty("message", message);
        return o;
    }

    private JsonObject errorJson(String error) {
        JsonObject o = new JsonObject();
        o.addProperty("ok", false);
        o.addProperty("error", error);
        return o;
    }

    private void sendJson(HttpExchange exchange, int status, JsonObject json) throws IOException {
        byte[] bytes = json.toString().getBytes(StandardCharsets.UTF_8);
        exchange.getResponseHeaders().set("Content-Type", "application/json; charset=utf-8");
        exchange.sendResponseHeaders(status, bytes.length);
        try (OutputStream os = exchange.getResponseBody()) {
            os.write(bytes);
        }
    }

    // --- CALLBACK AUTOMÁTICO 1-CLIC DE SPOTIFY (/callback?code=...&state=...) ---
    private void handleSpotifyCallback(HttpExchange exchange) throws IOException {
        if (!"GET".equalsIgnoreCase(exchange.getRequestMethod())) {
            sendHtml(exchange, 405, renderHtmlPage("Método no válido", "Usa este enlace desde Spotify.", false, null));
            return;
        }
        Map<String, String> query = parseQueryParams(exchange.getRequestURI().getRawQuery());
        if (query.containsKey("error")) {
            sendHtml(exchange, 400, renderHtmlPage("Conexión cancelada", "Cancelaste el permiso en Spotify. Puedes cerrar esta pestaña.", false, null));
            return;
        }
        String code = query.getOrDefault("code", "");
        String state = query.getOrDefault("state", "");

        plugin.getSpotifyMirrorService().finishPkceFromCallback(code, state).whenComplete((accName, err) -> {
            try {
                if (err != null) {
                    Throwable cause = err.getCause() != null ? err.getCause() : err;
                    sendHtml(exchange, 400, renderHtmlPage("No se pudo conectar", cause.getMessage(), false, null));
                } else {
                    sendHtml(exchange, 200, renderHtmlPage(
                            "¡Spotify conectado!",
                            "Tu cuenta " + accName + " ya está vinculada a tu corneta en Minecraft. Ya puedes cerrar esta pestaña y poner música.",
                            true, null
                    ));
                }
            } catch (IOException ignored) {}
        });
    }

    // --- FORMULARIO WEB SIN LÍMITE DE 256 CARACTERES (/conectar?p=PIN) ---
    private void handleWebConnect(HttpExchange exchange) throws IOException {
        if ("GET".equalsIgnoreCase(exchange.getRequestMethod())) {
            Map<String, String> query = parseQueryParams(exchange.getRequestURI().getRawQuery());
            String pin = query.getOrDefault("p", "").trim().toUpperCase();
            sendHtml(exchange, 200, renderWebConnectForm(pin, null, false));
            return;
        }
        if ("POST".equalsIgnoreCase(exchange.getRequestMethod())) {
            byte[] rawBytes = exchange.getRequestBody().readNBytes(MAX_BODY_BYTES + 1);
            if (rawBytes.length > MAX_BODY_BYTES) {
                sendHtml(exchange, 413, renderWebConnectForm("", "El texto enviado es demasiado largo.", false));
                return;
            }
            Map<String, String> form = parseQueryParams(new String(rawBytes, StandardCharsets.UTF_8));
            String pin = form.getOrDefault("pin", "").trim().toUpperCase();
            String urlOrCode = form.getOrDefault("url", "").trim();

            PendingPkce pending = plugin.getSpotifyMirrorService().findPendingByPin(pin);
            if (pending == null) {
                sendHtml(exchange, 400, renderWebConnectForm(pin, "Ese código PIN no existe o ya venció. Ejecuta /corneta spotify conectar en Minecraft.", false));
                return;
            }
            plugin.getSpotifyMirrorService().finishPkceFromWeb(pending, urlOrCode).whenComplete((accName, err) -> {
                try {
                    if (err != null) {
                        Throwable cause = err.getCause() != null ? err.getCause() : err;
                        sendHtml(exchange, 400, renderWebConnectForm(pin, cause.getMessage(), false));
                    } else {
                        sendHtml(exchange, 200, renderHtmlPage(
                                "¡Spotify conectado!",
                                "Tu cuenta " + accName + " quedó lista en tu corneta de Minecraft. Ya puedes cerrar esta pestaña.",
                                true, null
                        ));
                    }
                } catch (IOException ignored) {}
            });
            return;
        }
        sendHtml(exchange, 405, renderHtmlPage("Método no válido", "Usa GET o POST.", false, null));
    }

    private String renderWebConnectForm(String pin, String errorMsg, boolean ok) {
        String safePin = escapeHtml(pin);
        String alert = (errorMsg != null && !errorMsg.isBlank())
                ? "<div class='err'>" + escapeHtml(errorMsg) + "</div>"
                : "";
        String formHtml = "<form method='POST' action='/conectar'>"
                + alert
                + "<label>Código de Minecraft (PIN)</label>"
                + "<input name='pin' value='" + safePin + "' placeholder='Ej: A7K9P2' required maxlength='12' />"
                + "<label>Pega aquí la URL completa de Spotify (sin límite de caracteres)</label>"
                + "<textarea name='url' rows='4' placeholder='http://127.0.0.1:8989/login?code=...' required></textarea>"
                + "<button type='submit'>Conectar mi corneta</button>"
                + "</form>";
        return renderHtmlPage("Conectar Spotify • CornetaJBL", "Pega el enlace largo que te dio el navegador y listo.", ok, formHtml);
    }

    private String renderHtmlPage(String title, String subtitle, boolean success, String extraBody) {
        String accent = success ? "#1ed760" : "#e74c3c";
        String body = extraBody != null ? extraBody : "<p class='done'>Puedes volver a Minecraft.</p>";
        return "<!DOCTYPE html><html lang='es'><head><meta charset='utf-8'>"
                + "<meta name='viewport' content='width=device-width,initial-scale=1'>"
                + "<title>" + escapeHtml(title) + "</title>"
                + "<style>"
                + "body{margin:0;background:#121212;color:#fff;font-family:system-ui,-apple-system,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;padding:16px}"
                + ".card{background:#1e1e1e;max-width:460px;width:100%;padding:28px;border-radius:16px;box-shadow:0 12px 32px rgba(0,0,0,.45);border-top:4px solid " + accent + "}"
                + "h1{margin:0 0 8px;font-size:22px}p{color:#b3b3b3;margin:0 0 18px;font-size:14px;line-height:1.45}"
                + "label{display:block;font-size:12px;color:#ccc;margin:12px 0 6px}"
                + "input,textarea{width:100%;box-sizing:border-box;background:#2a2a2a;color:#fff;border:1px solid #3a3a3a;border-radius:8px;padding:10px;font-size:13px}"
                + "button{margin-top:16px;width:100%;background:#1ed760;color:#000;border:none;border-radius:999px;padding:12px;font-weight:700;font-size:14px;cursor:pointer}"
                + ".err{background:#4b1f1f;color:#ffb4b4;padding:10px;border-radius:8px;font-size:13px;margin-bottom:10px}"
                + ".done{color:" + accent + ";font-weight:600}"
                + "</style></head><body><div class='card'>"
                + "<h1>" + escapeHtml(title) + "</h1><p>" + escapeHtml(subtitle) + "</p>"
                + body + "</div></body></html>";
    }

    private void sendHtml(HttpExchange exchange, int status, String html) throws IOException {
        byte[] bytes = html.getBytes(StandardCharsets.UTF_8);
        exchange.getResponseHeaders().set("Content-Type", "text/html; charset=utf-8");
        exchange.sendResponseHeaders(status, bytes.length);
        try (OutputStream os = exchange.getResponseBody()) {
            os.write(bytes);
        }
    }

    private Map<String, String> parseQueryParams(String raw) {
        Map<String, String> map = new HashMap<>();
        if (raw == null || raw.isBlank()) return map;
        for (String pair : raw.split("&")) {
            int eq = pair.indexOf('=');
            if (eq <= 0) continue;
            String k = URLDecoder.decode(pair.substring(0, eq), StandardCharsets.UTF_8);
            String v = URLDecoder.decode(pair.substring(eq + 1), StandardCharsets.UTF_8);
            map.put(k, v);
        }
        return map;
    }

    private String escapeHtml(String s) {
        if (s == null) return "";
        return s.replace("&", "&amp;")
                .replace("<", "&lt;")
                .replace(">", "&gt;")
                .replace("\"", "&quot;")
                .replace("'", "&#39;");
    }
}
