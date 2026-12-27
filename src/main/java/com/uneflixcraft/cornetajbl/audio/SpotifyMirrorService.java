package com.uneflixcraft.cornetajbl.audio;

import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.manager.PlayerSpotifyManager;
import com.uneflixcraft.cornetajbl.manager.PlayerSpotifyManager.LinkMode;
import com.uneflixcraft.cornetajbl.manager.PlayerSpotifyManager.PlayerLink;
import com.uneflixcraft.cornetajbl.model.BlockKey;
import com.uneflixcraft.cornetajbl.model.FixedSpeakerData;
import com.uneflixcraft.cornetajbl.model.SongInfo;
import com.uneflixcraft.cornetajbl.util.TextUtil;
import org.bukkit.Bukkit;
import org.bukkit.Sound;
import org.bukkit.block.Block;
import org.bukkit.entity.Player;
import org.bukkit.inventory.ItemStack;
import org.bukkit.scheduler.BukkitTask;

import java.net.URI;
import java.net.URLDecoder;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.time.Duration;
import java.util.Base64;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * Servicio "Modo Espejo" por jugador usando Authorization Code + PKCE (igual que Spotifast).
 * Soporta:
 *   1. Callback automático (/callback) -> conexión en 1 clic desde el navegador.
 *   2. Formulario web (/conectar) -> evita el límite de 256 caracteres del chat de Minecraft.
 *   3. Pegado por partes en el chat (/corneta spotify codigo <parte> + /corneta spotify listo).
 *   4. Auto-vinculación inteligente de la corneta del jugador al conectar.
 */
public class SpotifyMirrorService {

    public record PkceStartResult(String authUrl, String shortPin, boolean autoCallback, String redirectUri) {}

    public static class PendingPkce {
        private final UUID playerUuid;
        private final String playerName;
        private final String clientId;
        private final String codeVerifier;
        private final String state;
        private final String shortPin;
        private final long createdAtMs;
        private final StringBuilder chunkBuffer = new StringBuilder();

        PendingPkce(UUID playerUuid, String playerName, String clientId, String codeVerifier, String state, String shortPin, long createdAtMs) {
            this.playerUuid = playerUuid;
            this.playerName = playerName;
            this.clientId = clientId;
            this.codeVerifier = codeVerifier;
            this.state = state;
            this.shortPin = shortPin;
            this.createdAtMs = createdAtMs;
        }

        public UUID getPlayerUuid() { return playerUuid; }
        public String getPlayerName() { return playerName; }
        public String getClientId() { return clientId; }
        public String getCodeVerifier() { return codeVerifier; }
        public String getState() { return state; }
        public String getShortPin() { return shortPin; }
        public long getCreatedAtMs() { return createdAtMs; }
        public boolean isExpired() { return System.currentTimeMillis() - createdAtMs > PKCE_TTL_MS; }

        public synchronized int appendChunk(String part) {
            String trimmed = part.trim();
            if (trimmed.startsWith("http://") || trimmed.startsWith("https://")) {
                chunkBuffer.setLength(0);
            }
            chunkBuffer.append(trimmed);
            return chunkBuffer.length();
        }

        public synchronized String getBufferedText() {
            return chunkBuffer.toString();
        }

        public synchronized void clearBuffer() {
            chunkBuffer.setLength(0);
        }
    }

    private static final String AUTH_URL = "https://accounts.spotify.com/authorize";
    private static final String TOKEN_URL = "https://accounts.spotify.com/api/token";
    private static final String CURRENTLY_PLAYING_URL = "https://api.spotify.com/v1/me/player/currently-playing";
    private static final String ME_URL = "https://api.spotify.com/v1/me";
    private static final String SCOPES = "user-read-currently-playing user-read-playback-state";
    private static final String PIN_CHARS = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    private static final long PKCE_TTL_MS = 10 * 60_000L;
    private static final SecureRandom RNG = new SecureRandom();

    private final CornetaJblPlugin plugin;
    private final HttpClient httpClient;
    private final ExecutorService executor;
    private final Map<UUID, PendingPkce> pendingAuths = new ConcurrentHashMap<>();
    private BukkitTask pollTask;

    public SpotifyMirrorService(CornetaJblPlugin plugin) {
        this.plugin = plugin;
        this.httpClient = HttpClient.newBuilder()
                .connectTimeout(Duration.ofSeconds(6))
                .build();
        this.executor = Executors.newCachedThreadPool(r -> {
            Thread t = new Thread(r, "CornetaJBL-SpotifyMirror");
            t.setDaemon(true);
            return t;
        });
    }

    public boolean isMirrorFeatureEnabled() {
        return plugin.getConfig().getBoolean("spotify.espejo.habilitado", true);
    }

    public String getServerDefaultClientId() {
        return plugin.getConfig().getString("spotify.espejo.client-id-servidor", "").trim();
    }

    public String getRedirectUri() {
        return plugin.getConfig().getString("spotify.espejo.redirect-uri", "http://127.0.0.1:8989/login").trim();
    }

    public boolean isAutoCallbackUri() {
        String lower = getRedirectUri().toLowerCase();
        return lower.endsWith("/callback") || lower.contains("/callback?");
    }

    public void startOrReload() {
        stop();
        if (!isMirrorFeatureEnabled()) return;

        long intervalSec = Math.max(3L, Math.min(30L, plugin.getConfig().getLong("spotify.espejo.intervalo-segundos", 5L)));
        long ticks = intervalSec * 20L;
        this.pollTask = Bukkit.getScheduler().runTaskTimer(plugin, this::pollAllPlayers, ticks, ticks);
    }

    public void stop() {
        if (pollTask != null) {
            pollTask.cancel();
            pollTask = null;
        }
    }

    public void shutdown() {
        stop();
        executor.shutdownNow();
    }

    public String resolveClientIdFor(Player player, String providedClientId) {
        if (providedClientId != null && !providedClientId.isBlank()) {
            return providedClientId.trim();
        }
        PlayerLink link = plugin.getPlayerSpotifyManager().get(player.getUniqueId());
        if (link != null && !link.getClientId().isBlank()) {
            return link.getClientId().trim();
        }
        return getServerDefaultClientId();
    }

    public PkceStartResult beginPkceAuth(Player player, String clientId) {
        cleanupExpired();
        String cleanClientId = clientId.trim();
        String verifier = generateRandomUrlSafe(48);
        String challenge = computeS256Challenge(verifier);
        String state = generateRandomUrlSafe(18);
        String shortPin = generateShortPin(6);
        String redirectUri = getRedirectUri();

        PendingPkce pending = new PendingPkce(
                player.getUniqueId(), player.getName(), cleanClientId,
                verifier, state, shortPin, System.currentTimeMillis()
        );
        pendingAuths.put(player.getUniqueId(), pending);

        String authUrl = AUTH_URL
                + "?client_id=" + encode(cleanClientId)
                + "&response_type=code"
                + "&redirect_uri=" + encode(redirectUri)
                + "&scope=" + encode(SCOPES)
                + "&code_challenge_method=S256"
                + "&code_challenge=" + encode(challenge)
                + "&state=" + encode(state)
                + "&show_dialog=true";

        return new PkceStartResult(authUrl, shortPin, isAutoCallbackUri(), redirectUri);
    }

    public PendingPkce getPendingForPlayer(UUID playerUuid) {
        PendingPkce p = pendingAuths.get(playerUuid);
        if (p != null && p.isExpired()) {
            pendingAuths.remove(playerUuid);
            return null;
        }
        return p;
    }

    public PendingPkce findPendingByState(String state) {
        if (state == null || state.isBlank()) return null;
        cleanupExpired();
        for (PendingPkce p : pendingAuths.values()) {
            if (state.equals(p.getState())) return p;
        }
        return null;
    }

    public PendingPkce findPendingByPin(String pin) {
        if (pin == null || pin.isBlank()) return null;
        cleanupExpired();
        String upper = pin.trim().toUpperCase();
        for (PendingPkce p : pendingAuths.values()) {
            if (upper.equals(p.getShortPin())) return p;
        }
        return null;
    }

    public CompletableFuture<String> finishPkceAuth(Player player, String rawUrlOrCode) {
        PendingPkce pending = getPendingForPlayer(player.getUniqueId());
        if (pending == null) {
            return CompletableFuture.failedFuture(new IllegalStateException(
                    "No tienes una conexión pendiente (o ya venció). Usa /corneta spotify conectar."
            ));
        }
        return exchangePending(pending, rawUrlOrCode);
    }

    public CompletableFuture<String> finishPkceFromWeb(PendingPkce pending, String rawUrlOrCode) {
        if (pending == null || pending.isExpired()) {
            return CompletableFuture.failedFuture(new IllegalStateException(
                    "Este enlace ya venció. Vuelve a ejecutar /corneta spotify conectar en Minecraft."
            ));
        }
        return exchangePending(pending, rawUrlOrCode);
    }

    public CompletableFuture<String> finishPkceFromCallback(String code, String state) {
        PendingPkce pending = findPendingByState(state);
        if (pending == null) {
            return CompletableFuture.failedFuture(new IllegalStateException(
                    "La autorización venció o no es válida. Vuelve a ejecutar /corneta spotify conectar en Minecraft."
            ));
        }
        if (code == null || code.isBlank()) {
            pendingAuths.remove(pending.getPlayerUuid());
            return CompletableFuture.failedFuture(new IllegalStateException("Spotify no envió ningún código de autorización."));
        }
        return exchangePending(pending, code);
    }

    private CompletableFuture<String> exchangePending(PendingPkce pending, String rawUrlOrCode) {
        String input = rawUrlOrCode != null ? rawUrlOrCode.trim() : "";
        if (input.isBlank()) {
            return CompletableFuture.failedFuture(new IllegalStateException("El código o enlace está vacío."));
        }
        if (input.contains("error=")) {
            pendingAuths.remove(pending.getPlayerUuid());
            return CompletableFuture.failedFuture(new IllegalStateException("Autorización cancelada en Spotify."));
        }

        String code = extractQueryParam(input, "code");
        String state = extractQueryParam(input, "state");
        if (input.contains("?") || input.startsWith("http")) {
            if (state != null && !state.equals(pending.getState())) {
                return CompletableFuture.failedFuture(new IllegalStateException("El enlace no corresponde a tu intento actual. Prueba de nuevo con /corneta spotify conectar."));
            }
        }
        if (code == null || code.isBlank()) {
            code = input;
        }

        final String finalCode = code.trim();
        return CompletableFuture.supplyAsync(() -> {
            String form = "grant_type=authorization_code"
                    + "&code=" + encode(finalCode)
                    + "&redirect_uri=" + encode(getRedirectUri())
                    + "&client_id=" + encode(pending.getClientId())
                    + "&code_verifier=" + encode(pending.getCodeVerifier());

            HttpRequest req = HttpRequest.newBuilder(URI.create(TOKEN_URL))
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .timeout(Duration.ofSeconds(10))
                    .POST(HttpRequest.BodyPublishers.ofString(form))
                    .build();

            HttpResponse<String> resp;
            try {
                resp = httpClient.send(req, HttpResponse.BodyHandlers.ofString(StandardCharsets.UTF_8));
            } catch (Exception e) {
                throw new IllegalStateException("No se pudo conectar con Spotify. Intenta de nuevo en unos segundos.");
            }

            if (resp.statusCode() < 200 || resp.statusCode() >= 300) {
                throw new IllegalStateException("Spotify no aceptó ese código (revisa que el Redirect URI sea exacto: " + getRedirectUri() + ").");
            }

            JsonObject json = JsonParser.parseString(resp.body()).getAsJsonObject();
            String accessToken = getString(json, "access_token");
            String refreshToken = getString(json, "refresh_token");
            long expiresIn = json.has("expires_in") ? json.get("expires_in").getAsLong() : 3600L;
            if (accessToken.isBlank() || refreshToken.isBlank()) {
                throw new IllegalStateException("Spotify no devolvió una sesión válida. Intenta conectar de nuevo.");
            }

            String accountName = fetchDisplayName(accessToken);
            String finalName = accountName.isBlank() ? "Spotify" : accountName;

            PlayerSpotifyManager mgr = plugin.getPlayerSpotifyManager();
            PlayerLink link = mgr.getOrCreate(pending.getPlayerUuid(), pending.getPlayerName());
            link.setClientId(pending.getClientId());
            link.setRefreshToken(refreshToken);
            link.setSpotifyAccountName(finalName);
            link.setAccessToken(accessToken, System.currentTimeMillis() + (expiresIn * 1000L));
            link.setMirrorEnabled(true);
            link.setAuthFailureNotified(false);
            link.setLastTrackId(null);
            mgr.save();

            pendingAuths.remove(pending.getPlayerUuid());

            // Notificar y auto-vincular en el hilo principal de Minecraft
            Bukkit.getScheduler().runTask(plugin, () -> {
                Player online = Bukkit.getPlayer(pending.getPlayerUuid());
                if (online == null || !online.isOnline()) return;

                String autoLinkedMsg = autoLinkIfNeeded(online);
                online.playSound(online.getLocation(), Sound.ENTITY_PLAYER_LEVELUP, 0.7f, 1.4f);
                online.sendMessage(plugin.prefix().append(TextUtil.color(
                        "&a✔ ¡Spotify conectado como &f" + finalName + "&a!"
                )));
                if (autoLinkedMsg != null) {
                    online.sendMessage(plugin.prefix().append(TextUtil.color("&a✔ " + autoLinkedMsg)));
                } else if (!link.hasSpeakerLinked()) {
                    online.sendMessage(TextUtil.color("&eAhora vincula tu corneta con &f/corneta spotify vincular&e."));
                }
            });

            return finalName;
        }, executor);
    }

    /**
     * Si el jugador todavía no ha vinculado ninguna corneta, intenta vincular automáticamente
     * la JBL Fija que esté mirando (si es suya) o su Cornetica Bluetooth en el inventario.
     */
    public String autoLinkIfNeeded(Player player) {
        PlayerSpotifyManager mgr = plugin.getPlayerSpotifyManager();
        PlayerLink link = mgr.get(player.getUniqueId());
        if (link != null && link.hasSpeakerLinked()) return null;

        Block target = player.getTargetBlockExact(6);
        if (target != null && plugin.getFixedSpeakerManager().isFixedSpeaker(BlockKey.of(target))) {
            BlockKey key = BlockKey.of(target);
            FixedSpeakerData data = plugin.getFixedSpeakerManager().get(key);
            boolean isOwner = data != null && data.getOwnerUuid() != null && data.getOwnerUuid().equals(player.getUniqueId());
            if (isOwner || player.hasPermission("cornetajbl.admin")) {
                mgr.linkFixed(player.getUniqueId(), player.getName(), key);
                return "Vinculada automáticamente a tu Corneta JBL Fija.";
            }
        }
        if (findBluetoothSpeaker(player) != null) {
            mgr.linkBluetooth(player.getUniqueId(), player.getName());
            return "Vinculada automáticamente a tu Cornetica Bluetooth.";
        }
        return null;
    }

    private void cleanupExpired() {
        pendingAuths.entrySet().removeIf(e -> e.getValue().isExpired());
    }

    private void pollAllPlayers() {
        if (!plugin.getVoiceBridge().isAudioReady()) return;
        boolean onlyOnline = plugin.getConfig().getBoolean("spotify.espejo.solo-online", true);
        long now = System.currentTimeMillis();

        for (PlayerLink link : plugin.getPlayerSpotifyManager().getAll()) {
            if (!link.isMirrorEnabled() || !link.hasMirrorCredentials() || !link.hasSpeakerLinked()) continue;
            if (now < link.getRetryAfterMs()) continue;

            Player onlinePlayer = Bukkit.getPlayer(link.getPlayerUuid());
            if (onlyOnline && (onlinePlayer == null || !onlinePlayer.isOnline())) continue;
            if (link.getMode() == LinkMode.BLUETOOTH && (onlinePlayer == null || !onlinePlayer.isOnline())) continue;

            executor.submit(() -> pollSinglePlayer(link));
        }
    }

    private void pollSinglePlayer(PlayerLink link) {
        try {
            String token = ensureValidAccessToken(link);
            if (token == null || token.isBlank()) return;

            HttpRequest req = HttpRequest.newBuilder(URI.create(CURRENTLY_PLAYING_URL))
                    .header("Authorization", "Bearer " + token)
                    .timeout(Duration.ofSeconds(8))
                    .GET()
                    .build();

            HttpResponse<String> resp = httpClient.send(req, HttpResponse.BodyHandlers.ofString(StandardCharsets.UTF_8));
            int code = resp.statusCode();

            if (code == 204) {
                if (link.isLastIsPlaying()) {
                    link.setLastIsPlaying(false);
                    Bukkit.getScheduler().runTask(plugin, () -> setPausedOnLink(link, true));
                }
                return;
            }
            if (code == 429) {
                long retrySec = parseRetryAfter(resp, 15L);
                link.setRetryAfterMs(System.currentTimeMillis() + (retrySec * 1000L));
                return;
            }
            if (code == 401) {
                link.setAccessToken(null, 0L);
                return;
            }
            if (code < 200 || code >= 300 || resp.body() == null || resp.body().isBlank()) {
                return;
            }

            JsonObject json = JsonParser.parseString(resp.body()).getAsJsonObject();
            boolean isPlaying = json.has("is_playing") && !json.get("is_playing").isJsonNull() && json.get("is_playing").getAsBoolean();
            if (!json.has("item") || json.get("item").isJsonNull()) return;
            JsonObject item = json.getAsJsonObject("item");

            String trackId = getString(item, "id");
            String title = getString(item, "name");
            if (trackId.isBlank() || title.isBlank()) return;

            String artist = "";
            if (item.has("artists") && item.get("artists").isJsonArray()) {
                JsonArray artists = item.getAsJsonArray("artists");
                if (!artists.isEmpty() && artists.get(0).isJsonObject()) {
                    artist = getString(artists.get(0).getAsJsonObject(), "name");
                }
            }

            if (trackId.equals(link.getLastTrackId())) {
                if (isPlaying != link.isLastIsPlaying()) {
                    link.setLastIsPlaying(isPlaying);
                    final boolean paused = !isPlaying;
                    Bukkit.getScheduler().runTask(plugin, () -> setPausedOnLink(link, paused));
                }
                return;
            }

            link.setLastTrackId(trackId);
            link.setLastIsPlaying(isPlaying);
            if (!isPlaying) return;

            String query = artist.isBlank() ? title : artist + " - " + title;
            plugin.getYoutubeService().searchForBurn(query, link.getDeviceName()).whenComplete((song, err) -> {
                if (err != null || song == null) {
                    plugin.getLogger().info("[Spotify Espejo] No se encontró audio para '" + query + "' (" + link.getDeviceName() + ").");
                    return;
                }
                if (!trackId.equals(link.getLastTrackId())) return;
                Bukkit.getScheduler().runTask(plugin, () -> playOnLink(link, song));
            });
        } catch (Exception ignored) {}
    }

    private String ensureValidAccessToken(PlayerLink link) {
        long now = System.currentTimeMillis();
        String current = link.getAccessToken();
        if (current != null && !current.isBlank() && now < link.getAccessTokenExpiresAtMs() - 60_000L) {
            return current;
        }
        if (!link.hasMirrorCredentials()) return null;

        try {
            String form = "grant_type=refresh_token"
                    + "&refresh_token=" + encode(link.getRefreshToken())
                    + "&client_id=" + encode(link.getClientId());
            HttpRequest req = HttpRequest.newBuilder(URI.create(TOKEN_URL))
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .timeout(Duration.ofSeconds(8))
                    .POST(HttpRequest.BodyPublishers.ofString(form))
                    .build();

            HttpResponse<String> resp = httpClient.send(req, HttpResponse.BodyHandlers.ofString(StandardCharsets.UTF_8));
            if (resp.statusCode() == 429) {
                long retrySec = parseRetryAfter(resp, 30L);
                link.setRetryAfterMs(now + (retrySec * 1000L));
                return null;
            }
            if (resp.statusCode() == 400 || resp.statusCode() == 401) {
                if (!link.isAuthFailureNotified()) {
                    link.setAuthFailureNotified(true);
                    link.setMirrorEnabled(false);
                    plugin.getPlayerSpotifyManager().save();
                    Player p = Bukkit.getPlayer(link.getPlayerUuid());
                    if (p != null) {
                        Bukkit.getScheduler().runTask(plugin, () -> p.sendMessage(plugin.prefix().append(TextUtil.color(
                                "&cTu sesión de Spotify venció. Vuelve a conectar con &e/corneta spotify conectar&c."
                        ))));
                    }
                }
                return null;
            }
            if (resp.statusCode() < 200 || resp.statusCode() >= 300) return null;

            JsonObject json = JsonParser.parseString(resp.body()).getAsJsonObject();
            String newAccess = getString(json, "access_token");
            String newRefresh = getString(json, "refresh_token");
            long expiresIn = json.has("expires_in") ? json.get("expires_in").getAsLong() : 3600L;
            if (!newAccess.isBlank()) {
                link.setAccessToken(newAccess, now + (expiresIn * 1000L));
            }
            if (!newRefresh.isBlank()) {
                link.setRefreshToken(newRefresh);
                plugin.getPlayerSpotifyManager().save();
            }
            return newAccess;
        } catch (Exception ignored) {
            return null;
        }
    }

    private void playOnLink(PlayerLink link, SongInfo song) {
        if (link.getMode() == LinkMode.FIXED && link.getFixedKey() != null) {
            FixedSpeakerData data = plugin.getFixedSpeakerManager().get(link.getFixedKey());
            if (data == null) return;
            Player owner = Bukkit.getPlayer(link.getPlayerUuid());
            plugin.getVoiceBridge().playFixedStream(data, song, owner);
            return;
        }
        if (link.getMode() == LinkMode.BLUETOOTH) {
            Player player = Bukkit.getPlayer(link.getPlayerUuid());
            if (player == null || !player.isOnline()) return;
            ItemStack bt = findBluetoothSpeaker(player);
            if (bt == null) return;
            if (plugin.getVoiceBridge().playPortableStream(player, bt, song)) {
                player.sendActionBar(TextUtil.color("&a♫ Spotify: &f" + TextUtil.truncate(song.title(), 34)));
            }
        }
    }

    private void setPausedOnLink(PlayerLink link, boolean paused) {
        PlaybackSession session = null;
        if (link.getMode() == LinkMode.FIXED && link.getFixedKey() != null) {
            session = plugin.getVoiceBridge().getFixedSession(link.getFixedKey());
        } else if (link.getMode() == LinkMode.BLUETOOTH) {
            session = plugin.getVoiceBridge().getPortableSession(link.getPlayerUuid());
        }
        if (session != null && session.isRunning()) {
            session.setPaused(paused);
        }
    }

    private String fetchDisplayName(String accessToken) {
        try {
            HttpRequest req = HttpRequest.newBuilder(URI.create(ME_URL))
                    .header("Authorization", "Bearer " + accessToken)
                    .timeout(Duration.ofSeconds(6))
                    .GET()
                    .build();
            HttpResponse<String> resp = httpClient.send(req, HttpResponse.BodyHandlers.ofString(StandardCharsets.UTF_8));
            if (resp.statusCode() >= 200 && resp.statusCode() < 300) {
                JsonObject json = JsonParser.parseString(resp.body()).getAsJsonObject();
                String name = getString(json, "display_name");
                if (!name.isBlank()) return name;
                return getString(json, "id");
            }
        } catch (Exception ignored) {}
        return "";
    }

    private ItemStack findBluetoothSpeaker(Player player) {
        for (ItemStack item : player.getInventory().getContents()) {
            if (plugin.getItemFactory().isBluetoothSpeaker(item)) return item;
        }
        return null;
    }

    private long parseRetryAfter(HttpResponse<?> resp, long fallbackSec) {
        return resp.headers().firstValue("Retry-After")
                .map(v -> {
                    try { return Math.max(5L, Math.min(300L, Long.parseLong(v.trim()))); }
                    catch (NumberFormatException e) { return fallbackSec; }
                })
                .orElse(fallbackSec);
    }

    private String generateRandomUrlSafe(int byteLen) {
        byte[] bytes = new byte[byteLen];
        RNG.nextBytes(bytes);
        return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes);
    }

    private String generateShortPin(int len) {
        StringBuilder sb = new StringBuilder(len);
        for (int i = 0; i < len; i++) {
            sb.append(PIN_CHARS.charAt(RNG.nextInt(PIN_CHARS.length())));
        }
        return sb.toString();
    }

    private String computeS256Challenge(String verifier) {
        try {
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            byte[] digest = md.digest(verifier.getBytes(StandardCharsets.US_ASCII));
            return Base64.getUrlEncoder().withoutPadding().encodeToString(digest);
        } catch (Exception e) {
            throw new IllegalStateException("No se pudo generar PKCE SHA-256.", e);
        }
    }

    private String extractQueryParam(String input, String key) {
        int q = input.indexOf('?');
        if (q < 0) return null;
        String query = input.substring(q + 1);
        int hash = query.indexOf('#');
        if (hash >= 0) query = query.substring(0, hash);
        for (String pair : query.split("&")) {
            int eq = pair.indexOf('=');
            if (eq <= 0) continue;
            String k = URLDecoder.decode(pair.substring(0, eq), StandardCharsets.UTF_8);
            if (k.equals(key)) {
                return URLDecoder.decode(pair.substring(eq + 1), StandardCharsets.UTF_8);
            }
        }
        return null;
    }

    private String encode(String s) {
        return URLEncoder.encode(s, StandardCharsets.UTF_8);
    }

    private String getString(JsonObject obj, String key) {
        if (obj == null || !obj.has(key) || obj.get(key).isJsonNull()) return "";
        try { return obj.get(key).getAsString().trim(); } catch (Exception e) { return ""; }
    }
}
