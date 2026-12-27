package com.uneflixcraft.cornetajbl.item;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.audio.VolumeMath;
import com.uneflixcraft.cornetajbl.model.SongInfo;
import com.uneflixcraft.cornetajbl.util.TextUtil;
import net.kyori.adventure.text.Component;
import org.bukkit.Material;
import org.bukkit.NamespacedKey;
import org.bukkit.inventory.ItemFlag;
import org.bukkit.inventory.ItemStack;
import org.bukkit.inventory.meta.ItemMeta;
import org.bukkit.persistence.PersistentDataContainer;
import org.bukkit.persistence.PersistentDataType;

import java.util.ArrayList;
import java.util.List;
import java.util.UUID;

public class ItemFactory {

    public static final String TYPE_BLANK_DISC = "BLANK_DISC";
    public static final String TYPE_BURNED_DISC = "BURNED_DISC";
    public static final String TYPE_BLUETOOTH = "BLUETOOTH_SPEAKER";
    public static final String TYPE_JBL_FIXED = "JBL_FIXED";

    private final CornetaJblPlugin plugin;
    private final NamespacedKey typeKey;
    private final NamespacedKey videoIdKey;
    private final NamespacedKey titleKey;
    private final NamespacedKey authorKey;
    private final NamespacedKey durationKey;
    private final NamespacedKey burnerKey;

    private final NamespacedKey speakerUidKey;
    private final NamespacedKey speakerVolumeKey;
    private final NamespacedKey speakerLoopKey;

    public ItemFactory(CornetaJblPlugin plugin) {
        this.plugin = plugin;
        this.typeKey = new NamespacedKey(plugin, "item_type");
        this.videoIdKey = new NamespacedKey(plugin, "video_id");
        this.titleKey = new NamespacedKey(plugin, "song_title");
        this.authorKey = new NamespacedKey(plugin, "song_author");
        this.durationKey = new NamespacedKey(plugin, "song_duration");
        this.burnerKey = new NamespacedKey(plugin, "burned_by");
        this.speakerUidKey = new NamespacedKey(plugin, "speaker_uid");
        this.speakerVolumeKey = new NamespacedKey(plugin, "speaker_volume");
        this.speakerLoopKey = new NamespacedKey(plugin, "speaker_loop");
    }

    public String getCustomType(ItemStack item) {
        if (item == null || item.getType().isAir() || !item.hasItemMeta()) return null;
        return item.getItemMeta().getPersistentDataContainer().get(typeKey, PersistentDataType.STRING);
    }

    public boolean isCustomItem(ItemStack item) {
        return getCustomType(item) != null;
    }

    public boolean isBlankDisc(ItemStack item) {
        return TYPE_BLANK_DISC.equals(getCustomType(item));
    }

    public boolean isBurnedDisc(ItemStack item) {
        return TYPE_BURNED_DISC.equals(getCustomType(item));
    }

    public boolean isBluetoothSpeaker(ItemStack item) {
        return TYPE_BLUETOOTH.equals(getCustomType(item));
    }

    public boolean isFixedJbl(ItemStack item) {
        return TYPE_JBL_FIXED.equals(getCustomType(item));
    }

    // --- 1. DISCO VIRGEN ---
    public ItemStack createBlankDisc(int amount) {
        ItemStack stack = new ItemStack(Material.MUSIC_DISC_5, Math.max(1, amount));
        ItemMeta meta = stack.getItemMeta();
        if (meta != null) {
            meta.displayName(TextUtil.color("&f&l💿 Disco Virgen &8(700MB)"));
            meta.lore(List.of(
                    TextUtil.color("&7CD-R vacío listo para quemar música."),
                    TextUtil.color("&7Sostén este disco en la mano y usa:"),
                    TextUtil.color("&e/corneta quemar <YouTube, SoundCloud o Spotify>"),
                    TextUtil.color("&8UneflixCraft • Como en antaño")
            ));
            meta.addItemFlags(ItemFlag.HIDE_ADDITIONAL_TOOLTIP, ItemFlag.HIDE_ATTRIBUTES);
            meta.getPersistentDataContainer().set(typeKey, PersistentDataType.STRING, TYPE_BLANK_DISC);
            stack.setItemMeta(meta);
        }
        return stack;
    }

    // --- 2. DISCO QUEMADO ---
    public ItemStack createBurnedDisc(SongInfo song) {
        ItemStack stack = new ItemStack(Material.MUSIC_DISC_RELIC, 1);
        ItemMeta meta = stack.getItemMeta();
        if (meta != null) {
            meta.displayName(TextUtil.color("&d&l💿 " + TextUtil.truncate(song.title(), 44)));
            meta.lore(List.of(
                    TextUtil.color("&7Artista / Canal: &f" + TextUtil.truncate(song.author(), 36)),
                    TextUtil.color("&7Duración: &e" + TextUtil.formatDuration(song.durationMs())),
                    TextUtil.color("&7Quemado por: &b" + song.burnedBy()),
                    TextUtil.color(" "),
                    TextUtil.color("&aMételo en una &cCorneta JBL &ao &bCornetica Bluetooth&a.")
            ));
            meta.addItemFlags(ItemFlag.HIDE_ADDITIONAL_TOOLTIP, ItemFlag.HIDE_ATTRIBUTES);
            meta.setEnchantmentGlintOverride(true);
            writeSongToPdc(meta.getPersistentDataContainer(), song);
            meta.getPersistentDataContainer().set(typeKey, PersistentDataType.STRING, TYPE_BURNED_DISC);
            stack.setItemMeta(meta);
        }
        return stack;
    }

    public SongInfo readSong(ItemStack item) {
        if (item == null || item.getType().isAir() || !item.hasItemMeta()) return null;
        return readSongFromPdc(item.getItemMeta().getPersistentDataContainer());
    }

    // --- 3. CORNETICA BLUETOOTH PORTÁTIL ---
    public ItemStack createBluetoothSpeaker() {
        ItemStack stack = new ItemStack(Material.NOTE_BLOCK, 1);
        ItemMeta meta = stack.getItemMeta();
        if (meta != null) {
            PersistentDataContainer pdc = meta.getPersistentDataContainer();
            pdc.set(typeKey, PersistentDataType.STRING, TYPE_BLUETOOTH);
            pdc.set(speakerUidKey, PersistentDataType.STRING, UUID.randomUUID().toString());
            pdc.set(speakerVolumeKey, PersistentDataType.DOUBLE, VolumeMath.clamp(plugin.getConfig().getDouble("audio.volumen-defecto", 0.50)));
            pdc.set(speakerLoopKey, PersistentDataType.BYTE, (byte) 0);
            meta.setEnchantmentGlintOverride(true);
            meta.addItemFlags(ItemFlag.HIDE_ATTRIBUTES);
            stack.setItemMeta(meta);
        }
        refreshBluetoothLore(stack);
        return stack;
    }

    public void refreshBluetoothLore(ItemStack stack) {
        if (!isBluetoothSpeaker(stack)) return;
        ItemMeta meta = stack.getItemMeta();
        if (meta == null) return;
        PersistentDataContainer pdc = meta.getPersistentDataContainer();
        if (!pdc.has(speakerUidKey, PersistentDataType.STRING)) {
            pdc.set(speakerUidKey, PersistentDataType.STRING, UUID.randomUUID().toString());
        }
        SongInfo song = readSongFromPdc(pdc);
        double vol = getSpeakerVolume(stack);
        boolean loop = isSpeakerLoop(stack);
        int range = (int) Math.round(plugin.getConfig().getDouble("audio.distancia-bluetooth", 18.0));

        String volLabel = vol <= 0.0 ? "&cSilenciado" : "&e" + VolumeMath.toPercent(vol) + "%";
        meta.displayName(TextUtil.color("&b&l🔊 Cornetica Bluetooth &7(Portátil)"));
        List<Component> lore = new ArrayList<>();
        lore.add(TextUtil.color("&7Llévatela encima y la música te sigue en 3D."));
        lore.add(TextUtil.color("&7Alcance: &b" + range + " bloques &8| &7Vol: " + volLabel + " &8| &7Bucle: " + (loop ? "&aSí" : "&cNo")));
        if (song != null) {
            lore.add(TextUtil.color("&7Disco cargado: &d" + TextUtil.truncate(song.title(), 34)));
        } else {
            lore.add(TextUtil.color("&7Disco cargado: &8Ninguno"));
        }
        lore.add(TextUtil.color(" "));
        lore.add(TextUtil.color("&eClic derecho &7para abrir panel / meter disco / Play"));
        meta.lore(lore);
        stack.setItemMeta(meta);
    }

    public String getBluetoothUid(ItemStack stack) {
        if (!isBluetoothSpeaker(stack)) return null;
        ItemMeta meta = stack.getItemMeta();
        if (meta == null) return null;
        String uid = meta.getPersistentDataContainer().get(speakerUidKey, PersistentDataType.STRING);
        if (uid == null) {
            uid = UUID.randomUUID().toString();
            meta.getPersistentDataContainer().set(speakerUidKey, PersistentDataType.STRING, uid);
            stack.setItemMeta(meta);
        }
        return uid;
    }

    public void assignNewBluetoothUid(ItemStack stack) {
        if (!isBluetoothSpeaker(stack)) return;
        ItemMeta meta = stack.getItemMeta();
        if (meta == null) return;
        meta.getPersistentDataContainer().set(speakerUidKey, PersistentDataType.STRING, UUID.randomUUID().toString());
        stack.setItemMeta(meta);
    }

    public double getSpeakerVolume(ItemStack stack) {
        if (stack == null || !stack.hasItemMeta()) return 0.50;
        Double v = stack.getItemMeta().getPersistentDataContainer().get(speakerVolumeKey, PersistentDataType.DOUBLE);
        return v != null ? VolumeMath.clamp(v) : 0.50;
    }

    public void setSpeakerVolume(ItemStack stack, double vol) {
        if (!isBluetoothSpeaker(stack)) return;
        ItemMeta meta = stack.getItemMeta();
        if (meta == null) return;
        meta.getPersistentDataContainer().set(speakerVolumeKey, PersistentDataType.DOUBLE, VolumeMath.clamp(vol));
        stack.setItemMeta(meta);
        refreshBluetoothLore(stack);
    }

    public boolean isSpeakerLoop(ItemStack stack) {
        if (stack == null || !stack.hasItemMeta()) return false;
        Byte b = stack.getItemMeta().getPersistentDataContainer().get(speakerLoopKey, PersistentDataType.BYTE);
        return b != null && b == 1;
    }

    public void setSpeakerLoop(ItemStack stack, boolean loop) {
        if (!isBluetoothSpeaker(stack)) return;
        ItemMeta meta = stack.getItemMeta();
        if (meta == null) return;
        meta.getPersistentDataContainer().set(speakerLoopKey, PersistentDataType.BYTE, (byte) (loop ? 1 : 0));
        stack.setItemMeta(meta);
        refreshBluetoothLore(stack);
    }

    public void setBluetoothDisc(ItemStack speaker, SongInfo song) {
        if (!isBluetoothSpeaker(speaker)) return;
        ItemMeta meta = speaker.getItemMeta();
        if (meta == null) return;
        PersistentDataContainer pdc = meta.getPersistentDataContainer();
        if (song == null) {
            pdc.remove(videoIdKey);
            pdc.remove(titleKey);
            pdc.remove(authorKey);
            pdc.remove(durationKey);
            pdc.remove(burnerKey);
        } else {
            writeSongToPdc(pdc, song);
        }
        speaker.setItemMeta(meta);
        refreshBluetoothLore(speaker);
    }

    // --- 4. CORNETA JBL FIJA ---
    public ItemStack createFixedJblItem() {
        ItemStack stack = new ItemStack(Material.JUKEBOX, 1);
        ItemMeta meta = stack.getItemMeta();
        if (meta != null) {
            int range = (int) Math.round(plugin.getConfig().getDouble("audio.distancia-jbl-fija", 48.0));
            meta.displayName(TextUtil.color("&c&l🔊 Corneta JBL &f&lFija"));
            meta.lore(List.of(
                    TextUtil.color("&7Colócala en tu base o en la plaza para armar la rumba."),
                    TextUtil.color("&7Alcance de sonido 3D: &c" + range + " bloques"),
                    TextUtil.color(" "),
                    TextUtil.color("&eClic derecho con Disco Quemado &7para poner música."),
                    TextUtil.color("&eClic derecho con mano vacía &7para abrir controles.")
            ));
            meta.setEnchantmentGlintOverride(true);
            meta.addItemFlags(ItemFlag.HIDE_ATTRIBUTES);
            meta.getPersistentDataContainer().set(typeKey, PersistentDataType.STRING, TYPE_JBL_FIXED);
            stack.setItemMeta(meta);
        }
        return stack;
    }

    private void writeSongToPdc(PersistentDataContainer pdc, SongInfo song) {
        pdc.set(videoIdKey, PersistentDataType.STRING, song.videoId());
        pdc.set(titleKey, PersistentDataType.STRING, song.title());
        pdc.set(authorKey, PersistentDataType.STRING, song.author());
        pdc.set(durationKey, PersistentDataType.LONG, song.durationMs());
        pdc.set(burnerKey, PersistentDataType.STRING, song.burnedBy());
    }

    private SongInfo readSongFromPdc(PersistentDataContainer pdc) {
        String videoId = pdc.get(videoIdKey, PersistentDataType.STRING);
        if (videoId == null || videoId.isBlank()) return null;
        String title = pdc.getOrDefault(titleKey, PersistentDataType.STRING, "Canción");
        String author = pdc.getOrDefault(authorKey, PersistentDataType.STRING, "Desconocido");
        long dur = pdc.getOrDefault(durationKey, PersistentDataType.LONG, 0L);
        String burner = pdc.getOrDefault(burnerKey, PersistentDataType.STRING, "Alguien");
        return new SongInfo(videoId, title, author, dur, burner);
    }
}
