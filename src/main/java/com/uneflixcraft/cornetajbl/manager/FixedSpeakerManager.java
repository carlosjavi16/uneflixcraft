package com.uneflixcraft.cornetajbl.manager;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.model.BlockKey;
import com.uneflixcraft.cornetajbl.model.FixedSpeakerData;
import com.uneflixcraft.cornetajbl.model.SongInfo;
import org.bukkit.configuration.ConfigurationSection;
import org.bukkit.configuration.file.YamlConfiguration;

import java.io.File;
import java.io.IOException;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;

public class FixedSpeakerManager {

    private final CornetaJblPlugin plugin;
    private final File file;
    private final Map<BlockKey, FixedSpeakerData> speakers = new ConcurrentHashMap<>();

    public FixedSpeakerManager(CornetaJblPlugin plugin) {
        this.plugin = plugin;
        File dataDir = new File(plugin.getDataFolder(), "data");
        if (!dataDir.exists()) dataDir.mkdirs();
        this.file = new File(dataDir, "cornetas.yml");
        load();
    }

    public boolean isFixedSpeaker(BlockKey key) {
        return speakers.containsKey(key);
    }

    public FixedSpeakerData get(BlockKey key) {
        return speakers.get(key);
    }

    public FixedSpeakerData register(BlockKey key, UUID ownerUuid) {
        double defVol = plugin.getConfig().getDouble("audio.volumen-defecto", 0.50);
        FixedSpeakerData data = new FixedSpeakerData(key, ownerUuid, defVol, false, null);
        speakers.put(key, data);
        save();
        return data;
    }

    public FixedSpeakerData remove(BlockKey key) {
        plugin.getVoiceBridge().stopFixed(key);
        FixedSpeakerData removed = speakers.remove(key);
        if (removed != null) save();
        return removed;
    }

    public void load() {
        speakers.clear();
        if (!file.exists()) return;
        YamlConfiguration cfg = YamlConfiguration.loadConfiguration(file);
        for (String rawKey : cfg.getKeys(false)) {
            BlockKey key = BlockKey.deserialize(rawKey);
            if (key == null) continue;
            ConfigurationSection sec = cfg.getConfigurationSection(rawKey);
            if (sec == null) continue;
            String ownerRaw = sec.getString("owner", "");
            UUID owner = null;
            if (!ownerRaw.isBlank()) {
                try {
                    owner = UUID.fromString(ownerRaw);
                } catch (IllegalArgumentException ignored) {
                    plugin.getLogger().warning("UUID de dueño inválido en cornetas.yml para " + rawKey + ": " + ownerRaw);
                }
            }
            double vol = sec.getDouble("volume", 0.50);
            boolean loop = sec.getBoolean("loop", false);

            SongInfo disc = null;
            ConfigurationSection dSec = sec.getConfigurationSection("disc");
            if (dSec != null) {
                String vid = dSec.getString("videoId", "");
                if (!vid.isBlank()) {
                    disc = new SongInfo(
                            vid,
                            dSec.getString("title", "Canción"),
                            dSec.getString("author", "Desconocido"),
                            dSec.getLong("durationMs", 0L),
                            dSec.getString("burnedBy", "Alguien")
                    );
                }
            }
            speakers.put(key, new FixedSpeakerData(key, owner, vol, loop, disc));
        }
    }

    public synchronized void save() {
        YamlConfiguration cfg = new YamlConfiguration();
        for (FixedSpeakerData data : speakers.values()) {
            String k = data.getKey().serialize();
            cfg.set(k + ".owner", data.getOwnerUuid() != null ? data.getOwnerUuid().toString() : "");
            cfg.set(k + ".volume", data.getVolume());
            cfg.set(k + ".loop", data.isLoop());
            if (data.getInsertedDisc() != null) {
                SongInfo s = data.getInsertedDisc();
                cfg.set(k + ".disc.videoId", s.videoId());
                cfg.set(k + ".disc.title", s.title());
                cfg.set(k + ".disc.author", s.author());
                cfg.set(k + ".disc.durationMs", s.durationMs());
                cfg.set(k + ".disc.burnedBy", s.burnedBy());
            }
        }
        try {
            cfg.save(file);
        } catch (IOException e) {
            plugin.getLogger().severe("No se pudo guardar cornetas.yml: " + e.getMessage());
        }
    }
}
