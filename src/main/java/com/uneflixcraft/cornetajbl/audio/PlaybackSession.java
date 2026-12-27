package com.uneflixcraft.cornetajbl.audio;

import com.sedmelluq.discord.lavaplayer.player.AudioPlayer;
import com.sedmelluq.discord.lavaplayer.track.AudioTrack;
import com.sedmelluq.discord.lavaplayer.track.playback.AudioFrame;
import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.model.BlockKey;
import com.uneflixcraft.cornetajbl.model.SongInfo;
import com.uneflixcraft.cornetajbl.util.TextUtil;
import de.maxhenkel.voicechat.api.Position;
import de.maxhenkel.voicechat.api.ServerLevel;
import de.maxhenkel.voicechat.api.VoicechatServerApi;
import de.maxhenkel.voicechat.api.audiochannel.LocationalAudioChannel;
import de.maxhenkel.voicechat.api.opus.OpusEncoder;
import org.bukkit.Bukkit;
import org.bukkit.Color;
import org.bukkit.Location;
import org.bukkit.World;
import org.bukkit.entity.Display;
import org.bukkit.entity.TextDisplay;
import org.bukkit.persistence.PersistentDataType;

import java.util.UUID;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.atomic.AtomicBoolean;

public class PlaybackSession {

    private static final short[] SILENCE_FRAME = new short[960];
    private static final int LIVE_QUEUE_CAPACITY = 30;      // ~600 ms máx para evitar lag
    private static final int LIVE_PREBUFFER_FRAMES = 4;     // ~80 ms jitter buffer inicial
    private static final long LIVE_IDLE_TIMEOUT_MS = 20_000L;

    private final CornetaJblPlugin plugin;
    private final VoicechatServerApi vcApi;
    private volatile SongInfo song;
    private final boolean portable;
    private final boolean liveAudio;
    private final UUID ownerPlayerUuid; // non-null for portable
    private final String bluetoothUid;  // non-null for portable
    private final BlockKey fixedKey;    // non-null for fixed JBL

    private volatile double volume;
    private volatile double targetGain;
    private double currentGain;
    private volatile boolean loop;
    private volatile boolean paused;
    private volatile boolean loading;
    private volatile boolean trackStartedOnce;
    private volatile long emptyFramesAfterStart;
    private volatile long pendingSeekMs;
    private volatile long livePositionMs;
    private volatile long lastLiveFrameAtMs;
    private volatile boolean liveBuffering = true;
    private final ArrayBlockingQueue<short[]> liveQueue;
    private final AtomicBoolean running = new AtomicBoolean(true);

    private final AudioPlayer lavaPlayer;
    private final LocationalAudioChannel channel;
    private final OpusEncoder encoder;
    private final de.maxhenkel.voicechat.api.audiochannel.AudioPlayer vcPlayer;

    private volatile String currentWorldName;
    private TextDisplay hologram;
    private final Runnable onFinishCallback;

    public PlaybackSession(CornetaJblPlugin plugin, VoicechatServerApi vcApi, SongInfo song,
                           Location initialLocation, float distance, double volume, boolean loop,
                           boolean portable, UUID ownerPlayerUuid, String bluetoothUid, BlockKey fixedKey,
                           Runnable onFinishCallback) {
        this(plugin, vcApi, song, initialLocation, distance, volume, loop,
                portable, ownerPlayerUuid, bluetoothUid, fixedKey, 0L, false, onFinishCallback);
    }

    public PlaybackSession(CornetaJblPlugin plugin, VoicechatServerApi vcApi, SongInfo song,
                           Location initialLocation, float distance, double volume, boolean loop,
                           boolean portable, UUID ownerPlayerUuid, String bluetoothUid, BlockKey fixedKey,
                           long initialPositionMs, Runnable onFinishCallback) {
        this(plugin, vcApi, song, initialLocation, distance, volume, loop,
                portable, ownerPlayerUuid, bluetoothUid, fixedKey, initialPositionMs, false, onFinishCallback);
    }

    public PlaybackSession(CornetaJblPlugin plugin, VoicechatServerApi vcApi, SongInfo song,
                           Location initialLocation, float distance, double volume, boolean loop,
                           boolean portable, UUID ownerPlayerUuid, String bluetoothUid, BlockKey fixedKey,
                           long initialPositionMs, boolean liveAudio, Runnable onFinishCallback) {
        this.plugin = plugin;
        this.vcApi = vcApi;
        this.song = song;
        this.portable = portable;
        this.liveAudio = liveAudio;
        this.ownerPlayerUuid = ownerPlayerUuid;
        this.bluetoothUid = bluetoothUid;
        this.fixedKey = fixedKey;
        this.volume = VolumeMath.clamp(volume);
        this.targetGain = VolumeMath.toLinearGain(this.volume, plugin);
        this.currentGain = this.targetGain;
        this.loop = !liveAudio && loop;
        this.paused = false;
        this.loading = !liveAudio;
        this.trackStartedOnce = false;
        this.emptyFramesAfterStart = 0;
        this.pendingSeekMs = Math.max(0L, initialPositionMs);
        this.livePositionMs = Math.max(0L, initialPositionMs);
        this.lastLiveFrameAtMs = System.currentTimeMillis();
        this.liveQueue = liveAudio ? new ArrayBlockingQueue<>(LIVE_QUEUE_CAPACITY) : null;
        this.currentWorldName = initialLocation.getWorld().getName();
        this.onFinishCallback = onFinishCallback;

        this.lavaPlayer = liveAudio ? null : plugin.getYoutubeService().createLavaPlayer();

        ServerLevel vcLevel = vcApi.fromServerLevel(initialLocation.getWorld());
        Position pos = vcApi.createPosition(initialLocation.getX(), initialLocation.getY(), initialLocation.getZ());
        this.channel = vcApi.createLocationalAudioChannel(UUID.randomUUID(), vcLevel, pos);
        if (this.channel == null) {
            if (this.lavaPlayer != null) this.lavaPlayer.destroy();
            throw new IllegalStateException("No se pudo abrir el canal de audio 3D en Simple Voice Chat.");
        }
        this.channel.setDistance(distance);
        this.channel.setCategory(VoiceChatBridge.VOLUME_CATEGORY_ID);

        this.encoder = vcApi.createEncoder();
        this.vcPlayer = vcApi.createAudioPlayer(channel, encoder, this::supplyNextFrame);
        this.vcPlayer.startPlaying();

        if (!portable && plugin.getConfig().getBoolean("audio.holograma-jbl-fija", true)) {
            spawnHologram(initialLocation);
        }

        if (!liveAudio) {
            startLoadingTrack();
        }
    }

    private void startLoadingTrack() {
        this.loading = true;
        this.emptyFramesAfterStart = 0;
        plugin.getYoutubeService().loadPlayableTrack(song).whenComplete((track, error) -> {
            if (!running.get()) return;
            if (error != null || track == null) {
                plugin.getLogger().warning("No se pudo reproducir " + song.videoId() + ": " + (error != null ? error.getMessage() : "null"));
                Bukkit.getScheduler().runTask(plugin, () -> {
                    if (ownerPlayerUuid != null) {
                        var p = Bukkit.getPlayer(ownerPlayerUuid);
                        if (p != null) {
                            p.sendMessage(plugin.prefix().append(TextUtil.color("&cYouTube no soltó el audio de &e" + song.title() + "&c. Intenta de nuevo.")));
                        }
                    }
                    stop();
                });
                return;
            }
            long seekTarget = this.pendingSeekMs;
            this.pendingSeekMs = 0L;
            if (seekTarget > 0L && track.isSeekable()) {
                long duration = track.getDuration();
                long clamped = duration > 500L ? Math.min(seekTarget, duration - 500L) : seekTarget;
                try {
                    track.setPosition(clamped);
                } catch (Exception e) {
                    plugin.getLogger().fine("No se pudo posicionar track inicial en " + clamped + "ms: " + e.getMessage());
                }
            }
            this.lavaPlayer.playTrack(track);
            this.trackStartedOnce = true;
            this.loading = false;
        });
    }

    // Llamado cada 20ms desde el hilo de audio de Simple Voice Chat
    private short[] supplyNextFrame() {
        if (!running.get()) return null;
        if (paused) return SILENCE_FRAME;

        if (liveAudio) {
            return supplyNextLiveFrame();
        }
        if (loading) return SILENCE_FRAME;

        AudioFrame frame = lavaPlayer.provide();
        if (frame != null && !frame.isTerminator()) {
            emptyFramesAfterStart = 0;
            double goal = targetGain;
            if (goal <= 0.00001 && currentGain <= 0.00001) {
                currentGain = 0.0;
                return SILENCE_FRAME;
            }
            byte[] data = frame.getData();
            return stereoLeToMonoScaled(data, goal);
        }

        // Si ya arrancó la canción y LavaPlayer ya no tiene track activo -> terminó
        if (trackStartedOnce && lavaPlayer.getPlayingTrack() == null) {
            emptyFramesAfterStart++;
            if (emptyFramesAfterStart > 15) { // ~300ms de confirmación
                if (loop && running.get()) {
                    startLoadingTrack();
                    return SILENCE_FRAME;
                }
                Bukkit.getScheduler().runTask(plugin, this::stop);
                return null;
            }
        }
        return SILENCE_FRAME;
    }

    private short[] supplyNextLiveFrame() {
        if (liveQueue == null) return null;
        long now = System.currentTimeMillis();
        if (now - lastLiveFrameAtMs > LIVE_IDLE_TIMEOUT_MS) {
            Bukkit.getScheduler().runTask(plugin, this::stop);
            return null;
        }
        if (liveBuffering) {
            if (liveQueue.size() < LIVE_PREBUFFER_FRAMES) {
                return SILENCE_FRAME;
            }
            liveBuffering = false;
        }
        short[] raw = liveQueue.poll();
        if (raw == null) {
            liveBuffering = true;
            return SILENCE_FRAME;
        }
        livePositionMs += 20L;
        double goal = targetGain;
        if (goal <= 0.00001 && currentGain <= 0.00001) {
            currentGain = 0.0;
            return SILENCE_FRAME;
        }
        return monoScaled(raw, goal);
    }

    public void pushLiveFrame(short[] mono960) {
        if (!liveAudio || !running.get() || liveQueue == null || mono960 == null) return;
        this.lastLiveFrameAtMs = System.currentTimeMillis();
        if (paused) return;
        short[] frame = mono960.length == 960 ? mono960 : java.util.Arrays.copyOf(mono960, 960);
        while (!liveQueue.offer(frame)) {
            liveQueue.poll();
        }
    }

    public void markLiveHeartbeat() {
        this.lastLiveFrameAtMs = System.currentTimeMillis();
    }

    public void updateSongMetadata(SongInfo updated) {
        if (updated == null) return;
        this.song = updated;
        this.livePositionMs = 0L;
        if (Bukkit.isPrimaryThread()) {
            refreshHologram();
        } else {
            Bukkit.getScheduler().runTask(plugin, this::refreshHologram);
        }
    }

    private short[] monoScaled(short[] pcmMono, double goalGain) {
        short[] out = new short[960];
        int maxSamples = Math.min(960, pcmMono.length);
        double startGain = this.currentGain;
        double delta = maxSamples > 0 ? (goalGain - startGain) / maxSamples : 0.0;
        double g = startGain;
        for (int i = 0; i < maxSamples; i++) {
            int scaled = (int) Math.round(pcmMono[i] * g);
            if (scaled > Short.MAX_VALUE) scaled = Short.MAX_VALUE;
            else if (scaled < Short.MIN_VALUE) scaled = Short.MIN_VALUE;
            out[i] = (short) scaled;
            g += delta;
        }
        this.currentGain = goalGain;
        return out;
    }

    // Ramp suave de volumen durante los 960 samples (20 ms) para evitar chasquidos (inspirado en Spotifast)
    private short[] stereoLeToMonoScaled(byte[] pcmStereoLe, double goalGain) {
        short[] mono = new short[960];
        int maxSamples = Math.min(960, pcmStereoLe.length / 4);
        double startGain = this.currentGain;
        double delta = maxSamples > 0 ? (goalGain - startGain) / maxSamples : 0.0;
        double g = startGain;
        for (int i = 0; i < maxSamples; i++) {
            int off = i * 4;
            short left = (short) ((pcmStereoLe[off] & 0xFF) | (pcmStereoLe[off + 1] << 8));
            short right = (short) ((pcmStereoLe[off + 2] & 0xFF) | (pcmStereoLe[off + 3] << 8));
            int mixed = (left + right) >> 1;
            int scaled = (int) Math.round(mixed * g);
            if (scaled > Short.MAX_VALUE) scaled = Short.MAX_VALUE;
            else if (scaled < Short.MIN_VALUE) scaled = Short.MIN_VALUE;
            mono[i] = (short) scaled;
            g += delta;
        }
        this.currentGain = goalGain;
        return mono;
    }

    public void updateLocation(Location loc) {
        if (!running.get() || loc == null || loc.getWorld() == null) return;
        if (!loc.getWorld().getName().equals(currentWorldName)) {
            // Si el jugador cambió de dimensión (Overworld -> Nether/End), detener limpio
            stop();
            return;
        }
        channel.updateLocation(vcApi.createPosition(loc.getX(), loc.getY(), loc.getZ()));
    }

    private void spawnHologram(Location centerLoc) {
        World w = centerLoc.getWorld();
        if (w == null) return;
        Location holoLoc = centerLoc.clone().add(0, 1.05, 0);
        this.hologram = w.spawn(holoLoc, TextDisplay.class, td -> {
            td.setBillboard(Display.Billboard.CENTER);
            td.setShadowed(true);
            td.setPersistent(false);
            td.setBackgroundColor(Color.fromARGB(130, 15, 15, 22));
            td.getPersistentDataContainer().set(plugin.getHoloKey(), PersistentDataType.BYTE, (byte) 1);
            td.text(buildHologramText());
        });
    }

    public void refreshHologram() {
        if (hologram != null && !hologram.isDead()) {
            hologram.text(buildHologramText());
        }
    }

    private net.kyori.adventure.text.Component buildHologramText() {
        String state;
        if (paused) state = "&e⏸ EN PAUSA";
        else if (volume <= 0.0) state = "&8🔇 SILENCIADO";
        else state = "&a♫ SONANDO";
        String volTxt = volume <= 0.0 ? "&c0%" : "&7(" + VolumeMath.toPercent(volume) + "%)";
        String loopTxt = loop ? " &8• &b🔁" : "";
        return TextUtil.color(state + " " + volTxt + loopTxt + "\n&f" + TextUtil.truncate(song.title(), 36));
    }

    public void stop() {
        if (!running.compareAndSet(true, false)) return;
        try { vcPlayer.stopPlaying(); } catch (Exception ignored) {}
        try { channel.flush(); } catch (Exception ignored) {}
        try { encoder.close(); } catch (Exception ignored) {}
        if (lavaPlayer != null) {
            try { lavaPlayer.destroy(); } catch (Exception ignored) {}
        }
        if (liveQueue != null) liveQueue.clear();

        if (hologram != null && !hologram.isDead()) {
            if (Bukkit.isPrimaryThread()) {
                hologram.remove();
            } else {
                TextDisplay ref = hologram;
                Bukkit.getScheduler().runTask(plugin, () -> { if (!ref.isDead()) ref.remove(); });
            }
        }
        if (onFinishCallback != null) {
            onFinishCallback.run();
        }
    }

    public boolean isRunning() { return running.get(); }
    public SongInfo getSong() { return song; }
    public boolean isPortable() { return portable; }
    public boolean isLiveAudio() { return liveAudio; }
    public long getLastLiveFrameAtMs() { return lastLiveFrameAtMs; }
    public UUID getOwnerPlayerUuid() { return ownerPlayerUuid; }
    public String getBluetoothUid() { return bluetoothUid; }
    public BlockKey getFixedKey() { return fixedKey; }
    public double getVolume() { return volume; }
    public void setVolume(double volume) {
        this.volume = VolumeMath.clamp(volume);
        this.targetGain = VolumeMath.toLinearGain(this.volume, plugin);
        refreshHologram();
    }
    public void refreshVolumeGain() {
        this.targetGain = VolumeMath.toLinearGain(this.volume, plugin);
        refreshHologram();
    }
    public boolean isLoop() { return loop; }
    public void setLoop(boolean loop) {
        this.loop = !liveAudio && loop;
        refreshHologram();
    }
    public boolean isPaused() { return paused; }
    public void setPaused(boolean paused) {
        this.paused = paused;
        if (lavaPlayer != null) {
            lavaPlayer.setPaused(paused);
        }
        if (liveQueue != null && paused) {
            liveQueue.clear();
            liveBuffering = true;
        }
        refreshHologram();
    }

    public long getPositionMs() {
        if (liveAudio) return Math.max(0L, livePositionMs);
        AudioTrack track = lavaPlayer != null ? lavaPlayer.getPlayingTrack() : null;
        if (track != null) return Math.max(0L, track.getPosition());
        return Math.max(0L, pendingSeekMs);
    }

    public long getDurationMs() {
        if (liveAudio) return Math.max(0L, song.durationMs());
        AudioTrack track = lavaPlayer != null ? lavaPlayer.getPlayingTrack() : null;
        if (track != null) return Math.max(0L, track.getDuration());
        return Math.max(0L, song.durationMs());
    }

    public boolean seekTo(long positionMs) {
        if (!running.get()) return false;
        long target = Math.max(0L, positionMs);
        if (liveAudio) {
            this.livePositionMs = target;
            return true;
        }
        AudioTrack track = lavaPlayer != null ? lavaPlayer.getPlayingTrack() : null;
        if (loading || track == null) {
            this.pendingSeekMs = target;
            return true;
        }
        if (!track.isSeekable()) {
            return false;
        }
        long duration = track.getDuration();
        long clamped = duration > 500L ? Math.min(target, duration - 500L) : target;
        try {
            track.setPosition(clamped);
            try { channel.flush(); } catch (Exception ignored) {}
            return true;
        } catch (Exception e) {
            plugin.getLogger().fine("No se pudo mover la posición a " + clamped + "ms: " + e.getMessage());
            return false;
        }
    }
}
