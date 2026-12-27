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
 * Gestiona el vínculo personal de Spotify (Uneflix Server/go-librespot/Soloist + Modo Espejo PKCE)
 * de forma independiente para cada jugador, permitiendo múltiples cornetas vinculables por usuario.
 */
public class PlayerSpotifyManager {

    public enum LinkMode {
        NONE,
        FIXED,
        BLUETOOTH
    }

    public static class SpeakerLink {
        private final String id;
        private String name;
        private LinkMode mode;
        private BlockKey fixedKey;
        private String bridgeToken;

        public SpeakerLink(String id, String name, LinkMode mode, BlockKey fixedKey, String bridgeToken) {
            this.id = id;
            this.name = name != null ? name : ("Corneta #" + id);
            this.mode = mode != null ? mode : LinkMode.NONE;
            this.fixedKey = fixedKey;
            this.bridgeToken = bridgeToken != null ? bridgeToken : "";
        }

        public String getId() { return id; }
        public String getName() { return name; }
        public void setName(String name) { this.name = name != null ? name : this.name; }
        public LinkMode getMode() { return mode; }
        public void setMode(LinkMode mode) { this.mode = mode != null ? mode : LinkMode.NONE; }
        public BlockKey getFixedKey() { return fixedKey; }
        public void setFixedKey(BlockKey fixedKey) { this.fixedKey = fixedKey; }
        public String getBridgeToken() { return bridgeToken; }
        public void setBridgeToken(String bridgeToken) { this.bridgeToken = bridgeToken != null ? bridgeToken : ""; }

        public boolean isLinked() {
            return (mode == LinkMode.FIXED && fixedKey != null) || mode == LinkMode.BLUETOOTH;
        }

        public String getTargetSummary() {
            return switch (mode) {
                case FIXED -> fixedKey != null
                        ? "JBL Fija (" + fixedKey.world() + " " + fixedKey.x() + ", " + fixedKey.y() + ", " + fixedKey.z() + ")"
                        : "Ninguna";
                case BLUETOOTH -> "Cornetica Bluetooth";
                case NONE -> "Ninguna";
            };
        }
    }

    public record SpeakerMatch(PlayerLink playerLink, SpeakerLink speaker) {}

    public static class PlayerLink {
        private final UUID playerUuid;
        private String defaultDeviceName;
        private final Map<String, SpeakerLink> speakers = new LinkedHashMap<>();
        private String activeSpeakerId = "";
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
            this.defaultDeviceName = deviceName;
            this.mirrorEnabled = false;
            this.clientId = "";
            this.refreshToken = "";
            this.spotifyAccountName = "";
        }

        public UUID getPlayerUuid() { return playerUuid; }

        public synchronized List<SpeakerLink> getSpeakers() {
            return new ArrayList<>(speakers.values());
        }

        public synchronized SpeakerLink getSpeaker(String id) {
            if (id == null || id.isBlank()) return null;
            return speakers.get(id.trim());
        }

        public synchronized SpeakerLink getActiveSpeaker() {
            if (!activeSpeakerId.isBlank()) {
                SpeakerLink active = speakers.get(activeSpeakerId);
                if (active != null && active.isLinked()) return active;
            }
            for (SpeakerLink s : speakers.values()) {
                if (s.isLinked()) {
                    activeSpeakerId = s.getId();
                    return s;
                }
            }
            return null;
        }

        public synchronized String getActiveSpeakerId() {
            SpeakerLink active = getActiveSpeaker();
            return active != null ? active.getId() : "";
        }

        public synchronized void setActiveSpeakerId(String id) {
            if (id != null && speakers.containsKey(id)) {
                this.activeSpeakerId = id;
                this.lastTrackId = null;
            }
        }

        synchronized String allocateNextSpeakerId() {
            int max = 0;
            for (String k : speakers.keySet()) {
                try {
                    int n = Integer.parseInt(k);
                    if (n > max) max = n;
                } catch (NumberFormatException ignored) {}
            }
            return String.valueOf(max + 1);
        }

        synchronized void putSpeaker(SpeakerLink speaker) {
            speakers.put(speaker.getId(), speaker);
        }

        synchronized SpeakerLink removeSpeaker(String id) {
            SpeakerLink removed = speakers.remove(id);
            if (removed != null && id.equals(activeSpeakerId)) {
                activeSpeakerId = "";
                for (SpeakerLink s : speakers.values()) {
                    if (s.isLinked()) {
                        activeSpeakerId = s.getId();
                        break;
                    }
                }
                lastTrackId = null;
            }
            return removed;
        }

        synchronized void clearAllSpeakers() {
            speakers.clear();
            activeSpeakerId = "";
            lastTrackId = null;
        }

        public synchronized String getDeviceName() {
            SpeakerLink active = getActiveSpeaker();
            return active != null ? active.getName() : defaultDeviceName;
        }

        public synchronized void setDeviceName(String deviceName) {
            if (deviceName == null || deviceName.isBlank()) return;
            SpeakerLink active = getActiveSpeaker();
            if (active != null) active.setName(deviceName);
            this.defaultDeviceName = deviceName;
        }

        public synchronized String getDefaultDeviceName() { return defaultDeviceName; }

        public synchronized String getBridgeToken() {
            SpeakerLink active = getActiveSpeaker();
            return active != null ? active.getBridgeToken() : "";
        }

        public synchronized void setBridgeToken(String bridgeToken) {
            SpeakerLink active = getActiveSpeaker();
            if (active != null) active.setBridgeToken(bridgeToken);
        }

        public synchronized LinkMode getMode() {
            SpeakerLink active = getActiveSpeaker();
            return active != null ? active.getMode() : LinkMode.NONE;
        }

        public synchronized BlockKey getFixedKey() {
            SpeakerLink active = getActiveSpeaker();
            return active != null ? active.getFixedKey() : null;
        }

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

        public synchronized boolean hasSpeakerLinked() {
            return getActiveSpeaker() != null;
        }

        public boolean hasMirrorCredentials() {
            return !clientId.isBlank() && !refreshToken.isBlank();
        }

        public synchronized String getLinkedSummary() {
            SpeakerLink active = getActiveSpeaker();
            return active != null ? active.getTargetSummary() : "Ninguna";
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

    public SpeakerMatch findSpeakerByToken(String providedToken) {
        if (providedToken == null || providedToken.isBlank()) return null;
        byte[] providedBytes = providedToken.getBytes(StandardCharsets.UTF_8);
        for (PlayerLink link : links.values()) {
            for (SpeakerLink sp : link.getSpeakers()) {
                String t = sp.getBridgeToken();
                if (t == null || t.isBlank()) continue;
                if (MessageDigest.isEqual(providedBytes, t.getBytes(StandardCharsets.UTF_8))) {
                    return new SpeakerMatch(link, sp);
                }
            }
        }
        return null;
    }

    public PlayerLink findByBridgeToken(String providedToken) {
        SpeakerMatch match = findSpeakerByToken(providedToken);
        return match != null ? match.playerLink() : null;
    }

    public SpeakerMatch findSpeakerByFixedKey(BlockKey key) {
        if (key == null) return null;
        for (PlayerLink link : links.values()) {
            for (SpeakerLink sp : link.getSpeakers()) {
                if (sp.getMode() == LinkMode.FIXED && key.equals(sp.getFixedKey())) {
                    return new SpeakerMatch(link, sp);
                }
            }
        }
        return null;
    }

    public PlayerLink findByFixedKey(BlockKey key) {
        SpeakerMatch match = findSpeakerByFixedKey(key);
        return match != null ? match.playerLink() : null;
    }

    public SpeakerLink findBluetoothSpeakerLink(UUID playerUuid) {
        PlayerLink link = links.get(playerUuid);
        if (link == null) return null;
        for (SpeakerLink sp : link.getSpeakers()) {
            if (sp.getMode() == LinkMode.BLUETOOTH) return sp;
        }
        return null;
    }

    public boolean isBluetoothLinked(UUID playerUuid) {
        return findBluetoothSpeakerLink(playerUuid) != null;
    }

    public String ensureSpeakerToken(UUID playerUuid, String playerName, String speakerId, boolean regenerate) {
        PlayerLink link = getOrCreate(playerUuid, playerName);
        SpeakerLink sp = (speakerId != null && !speakerId.isBlank())
                ? link.getSpeaker(speakerId)
                : link.getActiveSpeaker();
        if (sp == null) return null;
        if (regenerate || sp.getBridgeToken().isBlank()) {
            sp.setBridgeToken(generateToken());
            save();
        }
        return sp.getBridgeToken();
    }

    public String ensureBridgeToken(UUID playerUuid, String playerName, boolean regenerate) {
        String tok = ensureSpeakerToken(playerUuid, playerName, null, regenerate);
        if (tok != null) return tok;
        // Sin cornetas todavía: crear una reserva sin vincular para no devolver null
        PlayerLink link = getOrCreate(playerUuid, playerName);
        String id = link.allocateNextSpeakerId();
        SpeakerLink sp = new SpeakerLink(id, link.getDefaultDeviceName(), LinkMode.NONE, null, generateToken());
        link.putSpeaker(sp);
        save();
        return sp.getBridgeToken();
    }

    public SpeakerLink linkFixed(UUID playerUuid, String playerName, BlockKey key) {
        return linkFixed(playerUuid, playerName, key, null);
    }

    public SpeakerLink linkFixed(UUID playerUuid, String playerName, BlockKey key, String customName) {
        // Si otro jugador tenía vinculada esta misma corneta fija, quitar solo ese vínculo
        SpeakerMatch prev = findSpeakerByFixedKey(key);
        if (prev != null && !prev.playerLink().getPlayerUuid().equals(playerUuid)) {
            prev.playerLink().removeSpeaker(prev.speaker().getId());
        }

        PlayerLink link = getOrCreate(playerUuid, playerName);
        // Si ya existía en este jugador, reutilizarla y actualizar nombre si se indicó
        for (SpeakerLink sp : link.getSpeakers()) {
            if (sp.getMode() == LinkMode.FIXED && key.equals(sp.getFixedKey())) {
                if (customName != null && !customName.isBlank()) {
                    sp.setName(customName.trim());
                }
                if (sp.getBridgeToken().isBlank()) {
                    sp.setBridgeToken(generateToken());
                }
                link.setActiveSpeakerId(sp.getId());
                save();
                return sp;
            }
        }

        String id = link.allocateNextSpeakerId();
        String name = (customName != null && !customName.isBlank())
                ? customName.trim()
                : defaultSpeakerName(link.getDefaultDeviceName(), "JBL", id, link.getSpeakers().isEmpty());
        SpeakerLink sp = new SpeakerLink(id, name, LinkMode.FIXED, key, generateToken());
        link.putSpeaker(sp);
        link.setActiveSpeakerId(id);
        save();
        return sp;
    }

    public SpeakerLink linkBluetooth(UUID playerUuid, String playerName) {
        return linkBluetooth(playerUuid, playerName, null);
    }

    public SpeakerLink linkBluetooth(UUID playerUuid, String playerName, String customName) {
        PlayerLink link = getOrCreate(playerUuid, playerName);
        for (SpeakerLink sp : link.getSpeakers()) {
            if (sp.getMode() == LinkMode.BLUETOOTH) {
                if (customName != null && !customName.isBlank()) {
                    sp.setName(customName.trim());
                }
                if (sp.getBridgeToken().isBlank()) {
                    sp.setBridgeToken(generateToken());
                }
                link.setActiveSpeakerId(sp.getId());
                save();
                return sp;
            }
        }

        String id = link.allocateNextSpeakerId();
        String name = (customName != null && !customName.isBlank())
                ? customName.trim()
                : defaultSpeakerName(link.getDefaultDeviceName(), "BT", id, link.getSpeakers().isEmpty());
        SpeakerLink sp = new SpeakerLink(id, name, LinkMode.BLUETOOTH, null, generateToken());
        link.putSpeaker(sp);
        link.setActiveSpeakerId(id);
        save();
        return sp;
    }

    public SpeakerLink unlinkSpeakerById(UUID playerUuid, String speakerId) {
        PlayerLink link = links.get(playerUuid);
        if (link == null) return null;
        SpeakerLink removed = link.removeSpeaker(speakerId);
        if (removed != null) save();
        return removed;
    }

    public boolean unlinkSpeaker(UUID playerUuid) {
        PlayerLink link = links.get(playerUuid);
        if (link == null) return false;
        SpeakerLink active = link.getActiveSpeaker();
        if (active == null) return false;
        link.removeSpeaker(active.getId());
        save();
        return true;
    }

    public void unlinkFixedIfMatches(BlockKey key) {
        SpeakerMatch match = findSpeakerByFixedKey(key);
        if (match != null) {
            match.playerLink().removeSpeaker(match.speaker().getId());
            save();
        }
    }

    public boolean activateSpeaker(UUID playerUuid, String speakerId) {
        PlayerLink link = links.get(playerUuid);
        if (link == null || link.getSpeaker(speakerId) == null) return false;
        link.setActiveSpeakerId(speakerId);
        save();
        return true;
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

    private String defaultSpeakerName(String baseName, String kind, String id, boolean isFirst) {
        String base = baseName != null ? baseName.trim() : "Corneta";
        String candidate = isFirst ? base : (base + " (" + kind + " #" + id + ")");
        return candidate.length() > 36 ? candidate.substring(0, 36) : candidate;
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

            ConfigurationSection speakersSec = sec.getConfigurationSection("speakers");
            if (speakersSec != null && !speakersSec.getKeys(false).isEmpty()) {
                for (String sid : speakersSec.getKeys(false)) {
                    ConfigurationSection sSec = speakersSec.getConfigurationSection(sid);
                    if (sSec == null) continue;
                    LinkMode mode;
                    try {
                        mode = LinkMode.valueOf(sSec.getString("mode", "NONE").toUpperCase());
                    } catch (IllegalArgumentException e) {
                        mode = LinkMode.NONE;
                    }
                    BlockKey key = BlockKey.deserialize(sSec.getString("fixedKey", ""));
                    if (mode == LinkMode.FIXED && key == null) mode = LinkMode.NONE;
                    String name = sSec.getString("name", deviceName);
                    String tok = sSec.getString("bridgeToken", "");
                    link.putSpeaker(new SpeakerLink(sid, name, mode, key, tok));
                }
                String activeId = sec.getString("activeSpeakerId", "");
                if (!activeId.isBlank()) link.setActiveSpeakerId(activeId);
            } else {
                // Migración automática desde formato antiguo (1 corneta por jugador)
                LinkMode mode;
                try {
                    mode = LinkMode.valueOf(sec.getString("mode", "NONE").toUpperCase());
                } catch (IllegalArgumentException e) {
                    mode = LinkMode.NONE;
                }
                BlockKey key = BlockKey.deserialize(sec.getString("fixedKey", ""));
                if (mode == LinkMode.FIXED && key == null) mode = LinkMode.NONE;
                String tok = sec.getString("bridgeToken", "");
                if (mode != LinkMode.NONE || !tok.isBlank()) {
                    link.putSpeaker(new SpeakerLink("1", deviceName, mode, key, tok));
                    link.setActiveSpeakerId("1");
                }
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
            SpeakerLink active = link.getActiveSpeaker();
            // Mantener campos legacy sincronizados con la corneta activa
            cfg.set(k + ".deviceName", active != null ? active.getName() : link.getDefaultDeviceName());
            cfg.set(k + ".bridgeToken", active != null ? active.getBridgeToken() : "");
            cfg.set(k + ".mode", active != null ? active.getMode().name() : LinkMode.NONE.name());
            if (active != null && active.getFixedKey() != null) {
                cfg.set(k + ".fixedKey", active.getFixedKey().serialize());
            }
            cfg.set(k + ".activeSpeakerId", active != null ? active.getId() : "");
            for (SpeakerLink sp : link.getSpeakers()) {
                String sk = k + ".speakers." + sp.getId();
                cfg.set(sk + ".name", sp.getName());
                cfg.set(sk + ".mode", sp.getMode().name());
                cfg.set(sk + ".bridgeToken", sp.getBridgeToken());
                if (sp.getFixedKey() != null) {
                    cfg.set(sk + ".fixedKey", sp.getFixedKey().serialize());
                }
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
