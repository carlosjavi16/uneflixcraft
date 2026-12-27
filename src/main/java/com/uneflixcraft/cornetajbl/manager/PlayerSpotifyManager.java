package com.uneflixcraft.cornetajbl.manager;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.model.BlockKey;
import org.bukkit.Bukkit;
import org.bukkit.configuration.ConfigurationSection;
import org.bukkit.configuration.file.YamlConfiguration;

import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;

/**
 * Gestiona el vínculo personal de Spotify (Uneflix Server/librespot + Modo Espejo PKCE)
 * de forma independiente para cada jugador.
 */
public class PlayerSpotifyManager {

    public enum LinkMode {
        NONE,
        FIXED,
        BLUETOOTH
    }

    public static class PlayerLink {
        private final UUID playerUuid;
        private String deviceName;
        private String bridgeToken;
        private LinkMode mode;
        private BlockKey fixedKey;
        private boolean mirrorEnabled;
        private String clientId;
        private String refreshToken;
        private String spotifyAccountName;

        // Estado volátil en memoria (nunca se guarda en disco)
        private volatile String accessToken;
        private volatile long accessTokenExpiresAtMs;
        private volatile String lastTrackId;
        private volatile boolean lastIsPlaying;
        private volatile long retryAfterMs;
        private volatile boolean authFailureNotified;

        public PlayerLink(UUID playerUuid, String deviceName) {
            this.playerUuid = playerUuid;
            this.deviceName = deviceName;
            this.bridgeToken = "";
            this.mode = LinkMode.NONE;
            this.fixedKey = null;
            this.mirrorEnabled = false;
            this.clientId = "";
            this.refreshToken = "";
            this.spotifyAccountName = "";
        }

        public UUID getPlayerUuid() { return playerUuid; }
        public String getDeviceName() { return deviceName; }
        public void setDeviceName(String deviceName) { this.deviceName = deviceName; }
        public String getBridgeToken() { return bridgeToken; }
        public void setBridgeToken(String bridgeToken) { this.bridgeToken = bridgeToken; }
        public LinkMode getMode() { return mode; }
        public void setMode(LinkMode mode) { this.mode = mode; }
        public BlockKey getFixedKey() { return fixedKey; }
        public void setFixedKey(BlockKey fixedKey) { this.fixedKey = fixedKey; }
        public boolean isMirrorEnabled() { return mirrorEnabled; }
        public void setMirrorEnabled(boolean mirrorEnabled) { this.mirrorEnabled = mirrorEnabled; }
        public String getClientId() { return clientId; }
        public void setClientId(String clientId) { this.clientId = clientId != null ? clientId : ""; }
        public String getRefreshToken() { return refreshToken; }
        public void setRefreshToken(String refreshToken) { this.refreshToken = refreshToken != null ? refreshToken : ""; }
        public String getSpotifyAccountName() { return spotifyAccountName; }
        public void setSpotifyAccountName(String spotifyAccountName) { this.spotifyAccountName = spotifyAccountName != null ? spotifyAccountName : ""; }

        public String getAccessToken() { return accessToken; }
        public void setAccessToken(String accessToken, long expiresAtMs) {
            this.accessToken = accessToken;
            this.accessTokenExpiresAtMs = expiresAtMs;
        }
        public long getAccessTokenExpiresAtMs() { return accessTokenExpiresAtMs; }
        public String getLastTrackId() { return lastTrackId; }
        public void setLastTrackId(String lastTrackId) { this.lastTrackId = lastTrackId; }
        public boolean isLastIsPlaying() { return lastIsPlaying; }
        public void setLastIsPlaying(boolean lastIsPlaying) { this.lastIsPlaying = lastIsPlaying; }
        public long getRetryAfterMs() { return retryAfterMs; }
        public void setRetryAfterMs(long retryAfterMs) { this.retryAfterMs = retryAfterMs; }
        public boolean isAuthFailureNotified() { return authFailureNotified; }
        public void setAuthFailureNotified(boolean authFailureNotified) { this.authFailureNotified = authFailureNotified; }

        public boolean hasSpeakerLinked() {
            return (mode == LinkMode.FIXED && fixedKey != null) || mode == LinkMode.BLUETOOTH;
        }

        public boolean hasMirrorCredentials() {
            return !clientId.isBlank() && !refreshToken.isBlank();
        }

        public String getLinkedSummary() {
            return switch (mode) {
                case FIXED -> fixedKey != null
                        ? "Corneta JBL Fija (" + fixedKey.world() + " " + fixedKey.x() + ", " + fixedKey.y() + ", " + fixedKey.z() + ")"
                        : "Ninguna";
                case BLUETOOTH -> "Tu Cornetica Bluetooth";
                case NONE -> "Ninguna";
            };
        }
    }

    private static final SecureRandom RNG = new SecureRandom();

    private final CornetaJblPlugin plugin;
    private final File file;
    private final Map<UUID, PlayerLink> links = new ConcurrentHashMap<>();

    public PlayerSpotifyManager(CornetaJblPlugin plugin) {
        this.plugin = plugin;
        File dataDir = new File(plugin.getDataFolder(), "data");
        if (!dataDir.exists()) dataDir.mkdirs();
        this.file = new File(dataDir, "spotify_players.yml");
        load();
    }

    public PlayerLink get(UUID playerUuid) {
        return links.get(playerUuid);
    }

    public PlayerLink getOrCreate(UUID playerUuid, String playerName) {
        return links.computeIfAbsent(playerUuid, id -> {
            String basePrefix = plugin.getConfig().getString("spotify.uneflix-server.prefijo-dispositivo-jugador", "Corneta de ");
            return new PlayerLink(id, (basePrefix + playerName).trim());
        });
    }

    public Collection<PlayerLink> getAll() {
        return links.values();
    }

    public PlayerLink findByBridgeToken(String providedToken) {
        if (providedToken == null || providedToken.isBlank()) return null;
        byte[] providedBytes = providedToken.getBytes(StandardCharsets.UTF_8);
        for (PlayerLink link : links.values()) {
            String t = link.getBridgeToken();
            if (t == null || t.isBlank()) continue;
            if (MessageDigest.isEqual(providedBytes, t.getBytes(StandardCharsets.UTF_8))) {
                return link;
            }
        }
        return null;
    }

    public PlayerLink findByFixedKey(BlockKey key) {
        if (key == null) return null;
        for (PlayerLink link : links.values()) {
            if (link.getMode() == LinkMode.FIXED && key.equals(link.getFixedKey())) {
                return link;
            }
        }
        return null;
    }

    public boolean isBluetoothLinked(UUID playerUuid) {
        PlayerLink link = links.get(playerUuid);
        return link != null && link.getMode() == LinkMode.BLUETOOTH;
    }

    public String ensureBridgeToken(UUID playerUuid, String playerName, boolean regenerate) {
        PlayerLink link = getOrCreate(playerUuid, playerName);
        if (regenerate || link.getBridgeToken() == null || link.getBridgeToken().isBlank()) {
            link.setBridgeToken(generateToken());
            save();
        }
        return link.getBridgeToken();
    }

    public void linkFixed(UUID playerUuid, String playerName, BlockKey key) {
        // Si otro jugador tenía vinculada esta misma corneta fija, limpiarla primero
        PlayerLink prev = findByFixedKey(key);
        if (prev != null && !prev.getPlayerUuid().equals(playerUuid)) {
            prev.setMode(LinkMode.NONE);
            prev.setFixedKey(null);
            prev.setLastTrackId(null);
        }
        PlayerLink link = getOrCreate(playerUuid, playerName);
        link.setMode(LinkMode.FIXED);
        link.setFixedKey(key);
        link.setLastTrackId(null);
        save();
    }

    public void linkBluetooth(UUID playerUuid, String playerName) {
        PlayerLink link = getOrCreate(playerUuid, playerName);
        link.setMode(LinkMode.BLUETOOTH);
        link.setFixedKey(null);
        link.setLastTrackId(null);
        save();
    }

    public boolean unlinkSpeaker(UUID playerUuid) {
        PlayerLink link = links.get(playerUuid);
        if (link == null || !link.hasSpeakerLinked()) return false;
        link.setMode(LinkMode.NONE);
        link.setFixedKey(null);
        link.setLastTrackId(null);
        save();
        return true;
    }

    public void unlinkFixedIfMatches(BlockKey key) {
        PlayerLink link = findByFixedKey(key);
        if (link != null) {
            link.setMode(LinkMode.NONE);
            link.setFixedKey(null);
            link.setLastTrackId(null);
            save();
        }
    }

    public void disconnectMirror(UUID playerUuid) {
        PlayerLink link = links.get(playerUuid);
        if (link == null) return;
        link.setMirrorEnabled(false);
        link.setClientId("");
        link.setRefreshToken("");
        link.setSpotifyAccountName("");
        link.setAccessToken(null, 0L);
        link.setLastTrackId(null);
        link.setAuthFailureNotified(false);
        save();
    }

    public String getDefaultNameFor(UUID playerUuid) {
        var op = Bukkit.getOfflinePlayer(playerUuid);
        String name = op.getName() != null ? op.getName() : "Jugador";
        String basePrefix = plugin.getConfig().getString("spotify.uneflix-server.prefijo-dispositivo-jugador", "Corneta de ");
        return (basePrefix + name).trim();
    }

    private String generateToken() {
        byte[] bytes = new byte[24];
        RNG.nextBytes(bytes);
        return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes);
    }

    public void load() {
        links.clear();
        if (!file.exists()) return;
        YamlConfiguration cfg = YamlConfiguration.loadConfiguration(file);
        for (String rawUuid : cfg.getKeys(false)) {
            UUID uuid;
            try {
                uuid = UUID.fromString(rawUuid);
            } catch (IllegalArgumentException e) {
                continue;
            }
            ConfigurationSection sec = cfg.getConfigurationSection(rawUuid);
            if (sec == null) continue;
            String deviceName = sec.getString("deviceName", getDefaultNameFor(uuid));
            PlayerLink link = new PlayerLink(uuid, deviceName);
            link.setBridgeToken(sec.getString("bridgeToken", ""));
            try {
                link.setMode(LinkMode.valueOf(sec.getString("mode", "NONE").toUpperCase()));
            } catch (IllegalArgumentException e) {
                link.setMode(LinkMode.NONE);
            }
            link.setFixedKey(BlockKey.deserialize(sec.getString("fixedKey", "")));
            if (link.getMode() == LinkMode.FIXED && link.getFixedKey() == null) {
                link.setMode(LinkMode.NONE);
            }
            link.setMirrorEnabled(sec.getBoolean("mirrorEnabled", false));
            link.setClientId(sec.getString("clientId", ""));
            link.setRefreshToken(sec.getString("refreshToken", ""));
            link.setSpotifyAccountName(sec.getString("spotifyAccountName", ""));
            links.put(uuid, link);
        }
    }

    public synchronized void save() {
        YamlConfiguration cfg = new YamlConfiguration();
        for (PlayerLink link : links.values()) {
            String k = link.getPlayerUuid().toString();
            cfg.set(k + ".deviceName", link.getDeviceName());
            cfg.set(k + ".bridgeToken", link.getBridgeToken());
            cfg.set(k + ".mode", link.getMode().name());
            if (link.getFixedKey() != null) {
                cfg.set(k + ".fixedKey", link.getFixedKey().serialize());
            }
            cfg.set(k + ".mirrorEnabled", link.isMirrorEnabled());
            cfg.set(k + ".clientId", link.getClientId());
            cfg.set(k + ".refreshToken", link.getRefreshToken());
            cfg.set(k + ".spotifyAccountName", link.getSpotifyAccountName());
        }
        try {
            cfg.save(file);
        } catch (IOException e) {
            plugin.getLogger().severe("[Spotify] No se pudo guardar spotify_players.yml: " + e.getMessage());
        }
    }
}
