package com.uneflixcraft.cornetajbl.audio;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.model.BlockKey;
import com.uneflixcraft.cornetajbl.model.FixedSpeakerData;
import com.uneflixcraft.cornetajbl.model.SongInfo;
import com.uneflixcraft.cornetajbl.util.TextUtil;
import de.maxhenkel.voicechat.api.BukkitVoicechatService;
import de.maxhenkel.voicechat.api.VoicechatConnection;
import de.maxhenkel.voicechat.api.VoicechatPlugin;
import de.maxhenkel.voicechat.api.VoicechatServerApi;
import de.maxhenkel.voicechat.api.VolumeCategory;
import de.maxhenkel.voicechat.api.events.EventRegistration;
import de.maxhenkel.voicechat.api.events.VoicechatServerStartedEvent;
import org.bukkit.Bukkit;
import org.bukkit.Location;
import org.bukkit.Particle;
import org.bukkit.entity.Player;
import org.bukkit.inventory.ItemStack;
import org.bukkit.scheduler.BukkitTask;

import java.util.*;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicReference;

public class VoiceChatBridge implements VoicechatPlugin {

    public static final String VOLUME_CATEGORY_ID = "cornetajbl";

    private final CornetaJblPlugin plugin;
    private volatile VoicechatServerApi serverApi;

    private final Map<BlockKey, PlaybackSession> fixedSessions = new ConcurrentHashMap<>();
    private final Map<UUID, PlaybackSession> portableSessions = new ConcurrentHashMap<>();
    private final Map<UUID, Long> noVcNoticeCooldown = new ConcurrentHashMap<>();

    private BukkitTask trackerTask;
    private int tickCount = 0;

    public VoiceChatBridge(CornetaJblPlugin plugin) {
        this.plugin = plugin;
    }

    public boolean hook() {
        BukkitVoicechatService service = plugin.getServer().getServicesManager().load(BukkitVoicechatService.class);
        if (service == null) {
            plugin.getLogger().warning("Simple Voice Chat no está instalado. Los crafteos y discos funcionarán, pero el audio 3D requiere Simple Voice Chat.");
            return false;
        }
        service.registerPlugin(this);
        startTracker();
        return true;
    }

    @Override
    public String getPluginId() {
        return "cornetajbl";
    }

    @Override
    public void registerEvents(EventRegistration registration) {
        registration.registerEvent(VoicechatServerStartedEvent.class, this::onVoicechatStarted);
    }

    private void onVoicechatStarted(VoicechatServerStartedEvent event) {
        this.serverApi = event.getVoicechat();
        VolumeCategory category = serverApi.volumeCategoryBuilder()
                .setId(VOLUME_CATEGORY_ID)
                .setName("Corneta JBL")
                .setDescription("Música en 3D de Cornetas JBL y Corneticas Bluetooth")
                .build();
        serverApi.registerVolumeCategory(category);
        plugin.getLogger().info("Conectado a Simple Voice Chat API (categoría de volumen 'Corneta JBL' registrada).");
    }

    public boolean isAudioReady() {
        return serverApi != null;
    }

    public boolean hasVoiceChatConnected(Player player) {
        if (serverApi == null) return false;
        VoicechatConnection conn = serverApi.getConnectionOf(player.getUniqueId());
        return conn != null && conn.isConnected();
    }

    public int getActiveCount() {
        return fixedSessions.size() + portableSessions.size();
    }

    private boolean checkGlobalLimit(Player actor) {
        int max = Math.max(1, plugin.getConfig().getInt("audio.max-reproducciones-simultaneas", 6));
        if (getActiveCount() >= max) {
            if (actor != null) {
                actor.sendMessage(plugin.prefix().append(TextUtil.color(
                        "&cYa hay demasiadas cornetas sonando al mismo tiempo (&e" + max + "&c). Espera que paren una."
                )));
            }
            return false;
        }
        return true;
    }

    // --- REPRODUCIR EN CORNETA JBL FIJA ---
    public boolean playFixed(FixedSpeakerData data, Player actor) {
        if (data.getInsertedDisc() == null) return false;
        return playFixedStream(data, data.getInsertedDisc(), actor);
    }

    /**
     * Reproduce cualquier canción (p.ej. desde Spotify) en una Corneta JBL Fija
     * sin sobrescribir ni duplicar el disco físico insertado.
     */
    public boolean playFixedStream(FixedSpeakerData data, SongInfo song, Player actor) {
        return playFixedStream(data, song, actor, 0L);
    }

    public boolean playFixedStream(FixedSpeakerData data, SongInfo song, Player actor, long initialPositionMs) {
        if (song == null) return false;
        if (serverApi == null) {
            if (actor != null) actor.sendMessage(plugin.prefix().append(TextUtil.color("&cSimple Voice Chat todavía no está activo en el servidor.")));
            return false;
        }

        stopFixed(data.getKey());
        if (!checkGlobalLimit(actor)) return false;

        Location center = data.getKey().toCenterLocation();
        if (center == null) return false;
        float dist = (float) plugin.getConfig().getDouble("audio.distancia-jbl-fija", 48.0);

        AtomicReference<PlaybackSession> ref = new AtomicReference<>();
        PlaybackSession session = new PlaybackSession(
                plugin, serverApi, song, center, dist,
                data.getVolume(), data.isLoop(), false,
                actor != null ? actor.getUniqueId() : data.getOwnerUuid(),
                null, data.getKey(), Math.max(0L, initialPositionMs),
                () -> {
                    PlaybackSession s = ref.get();
                    if (s != null) fixedSessions.remove(data.getKey(), s);
                }
        );
        ref.set(session);
        fixedSessions.put(data.getKey(), session);
        return true;
    }

    public PlaybackSession startOrGetLiveFixedSession(FixedSpeakerData data, SongInfo song, Player actor) {
        if (data == null || serverApi == null) return null;
        PlaybackSession existing = fixedSessions.get(data.getKey());
        if (existing != null && existing.isRunning() && existing.isLiveAudio()) {
            if (song != null) existing.updateSongMetadata(song);
            return existing;
        }
        stopFixed(data.getKey());
        if (!checkGlobalLimit(actor)) return null;

        Location center = data.getKey().toCenterLocation();
        if (center == null) return null;
        float dist = (float) plugin.getConfig().getDouble("audio.distancia-jbl-fija", 48.0);
        SongInfo initial = song != null ? song : new SongInfo("live", "Spotify en vivo", "", 0L, "Spotify");

        AtomicReference<PlaybackSession> ref = new AtomicReference<>();
        PlaybackSession session = new PlaybackSession(
                plugin, serverApi, initial, center, dist,
                data.getVolume(), false, false,
                actor != null ? actor.getUniqueId() : data.getOwnerUuid(),
                null, data.getKey(), 0L, true,
                () -> {
                    PlaybackSession s = ref.get();
                    if (s != null) fixedSessions.remove(data.getKey(), s);
                }
        );
        ref.set(session);
        fixedSessions.put(data.getKey(), session);
        return session;
    }

    public void stopFixed(BlockKey key) {
        PlaybackSession existing = fixedSessions.remove(key);
        if (existing != null) existing.stop();
    }

    public PlaybackSession getFixedSession(BlockKey key) {
        return fixedSessions.get(key);
    }

    // --- REPRODUCIR EN CORNETICA BLUETOOTH PORTÁTIL ---
    public boolean playPortable(Player carrier, ItemStack speakerItem) {
        SongInfo song = plugin.getItemFactory().readSong(speakerItem);
        if (song == null) {
            carrier.sendMessage(plugin.prefix().append(TextUtil.color("&cEsa Cornetica Bluetooth no tiene ningún Disco Quemado adentro.")));
            return false;
        }
        return playPortableStream(carrier, speakerItem, song);
    }

    /**
     * Reproduce cualquier canción (p.ej. desde Spotify) en la Cornetica Bluetooth
     * sin sobrescribir ni duplicar el disco físico guardado.
     */
    public boolean playPortableStream(Player carrier, ItemStack speakerItem, SongInfo song) {
        return playPortableStream(carrier, speakerItem, song, 0L);
    }

    public boolean playPortableStream(Player carrier, ItemStack speakerItem, SongInfo song, long initialPositionMs) {
        if (song == null) return false;
        if (serverApi == null) {
            carrier.sendMessage(plugin.prefix().append(TextUtil.color("&cSimple Voice Chat todavía no está activo en el servidor.")));
            return false;
        }

        stopPortable(carrier.getUniqueId());
        if (!checkGlobalLimit(carrier)) return false;

        String uid = plugin.getItemFactory().getBluetoothUid(speakerItem);
        double vol = plugin.getItemFactory().getSpeakerVolume(speakerItem);
        boolean loop = plugin.getItemFactory().isSpeakerLoop(speakerItem);
        float dist = (float) plugin.getConfig().getDouble("audio.distancia-bluetooth", 18.0);

        Location startLoc = carrier.getLocation().add(0, 1.0, 0);
        AtomicReference<PlaybackSession> ref = new AtomicReference<>();
        PlaybackSession session = new PlaybackSession(
                plugin, serverApi, song, startLoc, dist,
                vol, loop, true,
                carrier.getUniqueId(), uid, null, Math.max(0L, initialPositionMs),
                () -> {
                    PlaybackSession s = ref.get();
                    if (s != null) portableSessions.remove(carrier.getUniqueId(), s);
                }
        );
        ref.set(session);
        portableSessions.put(carrier.getUniqueId(), session);
        return true;
    }

    public PlaybackSession startOrGetLivePortableSession(Player carrier, ItemStack speakerItem, SongInfo song) {
        if (carrier == null || speakerItem == null || serverApi == null) return null;
        String uid = plugin.getItemFactory().getBluetoothUid(speakerItem);
        PlaybackSession existing = portableSessions.get(carrier.getUniqueId());
        if (existing != null && existing.isRunning() && existing.isLiveAudio() && uid.equals(existing.getBluetoothUid())) {
            if (song != null) existing.updateSongMetadata(song);
            return existing;
        }
        stopPortable(carrier.getUniqueId());
        if (!checkGlobalLimit(carrier)) return null;

        double vol = plugin.getItemFactory().getSpeakerVolume(speakerItem);
        float dist = (float) plugin.getConfig().getDouble("audio.distancia-bluetooth", 18.0);
        Location startLoc = carrier.getLocation().add(0, 1.0, 0);
        SongInfo initial = song != null ? song : new SongInfo("live", "Spotify en vivo", "", 0L, "Spotify");

        AtomicReference<PlaybackSession> ref = new AtomicReference<>();
        PlaybackSession session = new PlaybackSession(
                plugin, serverApi, initial, startLoc, dist,
                vol, false, true,
                carrier.getUniqueId(), uid, null, 0L, true,
                () -> {
                    PlaybackSession s = ref.get();
                    if (s != null) portableSessions.remove(carrier.getUniqueId(), s);
                }
        );
        ref.set(session);
        portableSessions.put(carrier.getUniqueId(), session);
        return session;
    }

    public void stopPortable(UUID playerUuid) {
        PlaybackSession existing = portableSessions.remove(playerUuid);
        if (existing != null) existing.stop();
    }

    public PlaybackSession getPortableSession(UUID playerUuid) {
        return portableSessions.get(playerUuid);
    }

    public void refreshAllVolumeGains() {
        for (PlaybackSession s : fixedSessions.values()) s.refreshVolumeGain();
        for (PlaybackSession s : portableSessions.values()) s.refreshVolumeGain();
    }

    // --- ACTUALIZADOR DE POSICIÓN 3D + PARTÍCULAS + AVISO SIN VOICECHAT ---
    private void startTracker() {
        trackerTask = Bukkit.getScheduler().runTaskTimer(plugin, () -> {
            tickCount++;
            boolean particles = plugin.getConfig().getBoolean("audio.particulas-musica", true);
            boolean notifyNoVc = plugin.getConfig().getBoolean("audio.avisar-sin-voicechat", true);
            double btDist = plugin.getConfig().getDouble("audio.distancia-bluetooth", 18.0);
            double jblDist = plugin.getConfig().getDouble("audio.distancia-jbl-fija", 48.0);

            // 1. Seguir a cada jugador con Cornetica Bluetooth encendida
            for (Map.Entry<UUID, PlaybackSession> entry : new ArrayList<>(portableSessions.entrySet())) {
                UUID uuid = entry.getKey();
                PlaybackSession session = entry.getValue();
                Player carrier = Bukkit.getPlayer(uuid);
                if (carrier == null || !carrier.isOnline() || carrier.isDead() || !stillCarryingSpeaker(carrier, session.getBluetoothUid())) {
                    stopPortable(uuid);
                    continue;
                }
                Location loc = carrier.getLocation().add(0, 1.0, 0);
                session.updateLocation(loc);

                if (particles && !session.isPaused() && tickCount % 4 == 0) {
                    carrier.getWorld().spawnParticle(Particle.NOTE, carrier.getLocation().add(0, 2.1, 0), 1, 0.3, 0.15, 0.3, 1.0);
                }
                if (notifyNoVc && !session.isPaused() && session.getVolume() > 0.0 && tickCount % 15 == 0) {
                    notifyNearbyWithoutVc(loc, btDist, session.getSong().title());
                }
            }

            // 2. Partículas y avisos de Cornetas JBL Fijas
            if (tickCount % 5 == 0) {
                for (Map.Entry<BlockKey, PlaybackSession> entry : new ArrayList<>(fixedSessions.entrySet())) {
                    PlaybackSession session = entry.getValue();
                    Location center = entry.getKey().toCenterLocation();
                    if (center == null) continue;
                    if (particles && !session.isPaused()) {
                        center.getWorld().spawnParticle(Particle.NOTE, center.clone().add(0, 0.8, 0), 2, 0.35, 0.2, 0.35, 1.0);
                    }
                    if (notifyNoVc && !session.isPaused() && session.getVolume() > 0.0 && tickCount % 15 == 0) {
                        notifyNearbyWithoutVc(center, jblDist, session.getSong().title());
                    }
                }
            }
        }, 3L, 3L);
    }

    private boolean stillCarryingSpeaker(Player player, String uid) {
        if (uid == null) return false;
        for (ItemStack item : player.getInventory().getContents()) {
            if (plugin.getItemFactory().isBluetoothSpeaker(item)) {
                if (uid.equals(plugin.getItemFactory().getBluetoothUid(item))) return true;
            }
        }
        ItemStack cursor = player.getItemOnCursor();
        if (plugin.getItemFactory().isBluetoothSpeaker(cursor)) {
            if (uid.equals(plugin.getItemFactory().getBluetoothUid(cursor))) return true;
        }
        return false;
    }

    private void notifyNearbyWithoutVc(Location source, double radius, String title) {
        if (source.getWorld() == null) return;
        long now = System.currentTimeMillis();
        double rSq = radius * radius;
        for (Player p : source.getWorld().getPlayers()) {
            if (hasVoiceChatConnected(p)) continue;
            if (p.getLocation().distanceSquared(source) > rSq) continue;
            long last = noVcNoticeCooldown.getOrDefault(p.getUniqueId(), 0L);
            if (now - last < 12_000L) continue;
            noVcNoticeCooldown.put(p.getUniqueId(), now);
            p.sendActionBar(TextUtil.color("&d♫ Sonando: &f" + TextUtil.truncate(title, 28) + " &8| &7Instala Simple Voice Chat para escuchar"));
        }
    }

    public void shutdown() {
        if (trackerTask != null) trackerTask.cancel();
        for (BlockKey k : new ArrayList<>(fixedSessions.keySet())) stopFixed(k);
        for (UUID u : new ArrayList<>(portableSessions.keySet())) stopPortable(u);
    }
}
