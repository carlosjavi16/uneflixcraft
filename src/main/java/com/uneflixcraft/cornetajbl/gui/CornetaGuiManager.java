package com.uneflixcraft.cornetajbl.gui;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.audio.PlaybackSession;
import com.uneflixcraft.cornetajbl.audio.VolumeMath;
import com.uneflixcraft.cornetajbl.model.BlockKey;
import com.uneflixcraft.cornetajbl.model.FixedSpeakerData;
import com.uneflixcraft.cornetajbl.model.SongInfo;
import com.uneflixcraft.cornetajbl.util.TextUtil;
import net.kyori.adventure.text.Component;
import org.bukkit.Bukkit;
import org.bukkit.Material;
import org.bukkit.entity.Player;
import org.bukkit.inventory.Inventory;
import org.bukkit.inventory.ItemStack;
import org.bukkit.inventory.meta.ItemMeta;

import java.util.ArrayList;
import java.util.List;

public class CornetaGuiManager {

    private final CornetaJblPlugin plugin;

    public CornetaGuiManager(CornetaJblPlugin plugin) {
        this.plugin = plugin;
    }

    // --- PANEL DE CORNETICA BLUETOOTH PORTÁTIL ---
    public void openBluetoothMenu(Player player, ItemStack speaker) {
        if (!plugin.getItemFactory().isBluetoothSpeaker(speaker)) return;
        String uid = plugin.getItemFactory().getBluetoothUid(speaker);
        SongInfo song = plugin.getItemFactory().readSong(speaker);
        double vol = plugin.getItemFactory().getSpeakerVolume(speaker);
        boolean loop = plugin.getItemFactory().isSpeakerLoop(speaker);
        PlaybackSession session = plugin.getVoiceBridge().getPortableSession(player.getUniqueId());
        boolean playingThis = session != null && session.isRunning() && uid.equals(session.getBluetoothUid());

        CornetaMenuHolder holder = new CornetaMenuHolder(CornetaMenuHolder.Type.BLUETOOTH, null, uid, 0);
        Inventory inv = Bukkit.createInventory(holder, 36, TextUtil.color("&b&l🔊 Cornetica Bluetooth"));
        holder.setInventory(inv);

        var btSpeaker = plugin.getPlayerSpotifyManager().findBluetoothSpeakerLink(player.getUniqueId());
        var playerLink = plugin.getPlayerSpotifyManager().get(player.getUniqueId());
        boolean mirrorActiveOnBt = btSpeaker != null && playerLink != null
                && playerLink.isMirrorEnabled()
                && btSpeaker.getId().equals(playerLink.getActiveSpeakerId());
        String spotifyBadge = btSpeaker != null
                ? btSpeaker.getName() + (mirrorActiveOnBt ? " &8(&aEspejo ON&8)" : "")
                : (plugin.getUneflixBridgeServer().isLinkedToBluetoothOwner(player.getUniqueId())
                    ? plugin.getUneflixBridgeServer().getDeviceName()
                    : null);
        SongInfo activeSong = playingThis ? session.getSong() : song;
        populateSpeakerControls(inv, Material.LIGHT_BLUE_STAINED_GLASS_PANE, song, activeSong, vol, loop,
                playingThis, playingThis && session.isPaused(),
                (int) Math.round(plugin.getConfig().getDouble("audio.distancia-bluetooth", 18.0)),
                spotifyBadge);
        player.openInventory(inv);
    }

    // --- PANEL DE CORNETA JBL FIJA ---
    public void openFixedJblMenu(Player player, FixedSpeakerData data) {
        BlockKey key = data.getKey();
        PlaybackSession session = plugin.getVoiceBridge().getFixedSession(key);
        boolean playing = session != null && session.isRunning();

        CornetaMenuHolder holder = new CornetaMenuHolder(CornetaMenuHolder.Type.FIXED_JBL, key, null, 0);
        Inventory inv = Bukkit.createInventory(holder, 36, TextUtil.color("&c&l🔊 Corneta JBL Fija"));
        holder.setInventory(inv);

        var fixedMatch = plugin.getPlayerSpotifyManager().findSpeakerByFixedKey(key);
        boolean mirrorActiveOnFixed = fixedMatch != null
                && fixedMatch.playerLink().isMirrorEnabled()
                && fixedMatch.speaker().getId().equals(fixedMatch.playerLink().getActiveSpeakerId());
        String spotifyBadge = fixedMatch != null
                ? fixedMatch.speaker().getName() + (mirrorActiveOnFixed ? " &8(&aEspejo ON&8)" : "")
                : (plugin.getUneflixBridgeServer().isLinkedToFixed(key)
                    ? plugin.getUneflixBridgeServer().getDeviceName()
                    : null);
        SongInfo activeSong = playing ? session.getSong() : data.getInsertedDisc();
        populateSpeakerControls(inv, Material.RED_STAINED_GLASS_PANE, data.getInsertedDisc(), activeSong, data.getVolume(), data.isLoop(),
                playing, playing && session.isPaused(),
                (int) Math.round(plugin.getConfig().getDouble("audio.distancia-jbl-fija", 48.0)),
                spotifyBadge);
        player.openInventory(inv);
    }

    private void populateSpeakerControls(Inventory inv, Material borderMat, SongInfo insertedDisc, SongInfo activeSong, double vol, boolean loop,
                                         boolean isPlaying, boolean isPaused, int rangeBlocks, String spotifyBadge) {
        ItemStack glass = icon(borderMat, " ", List.of());
        for (int i = 0; i < 36; i++) inv.setItem(i, glass);

        int pct = VolumeMath.toPercent(vol);
        String dbLabel = VolumeMath.toDecibelsLabel(vol, plugin);
        String curveName = plugin.getConfig().getString("audio.curva-volumen", "logaritmica");
        String statusLine = isPlaying ? (isPaused ? "&e⏸ En pausa" : (pct == 0 ? "&8🔇 Silenciado" : "&a♫ Sonando")) : "&7⏹ Detenido";

        // Slot 4: Estado / vínculo Spotify personal o Uneflix Server
        List<String> infoLore = new ArrayList<>();
        infoLore.add("&7Estado: " + statusLine);
        if (activeSong != null) {
            infoLore.add("&7Canción: &f" + TextUtil.truncate(activeSong.title(), 32));
            infoLore.add("&7Artista: &7" + TextUtil.truncate(activeSong.author(), 30));
        } else {
            infoLore.add("&7Sin disco cargado.");
        }
        infoLore.add("&7Alcance 3D: &a" + rangeBlocks + " bloques");
        if (spotifyBadge != null && !spotifyBadge.isBlank()) {
            infoLore.add(" ");
            infoLore.add("&a✔ Vinculada a &f" + spotifyBadge);
            infoLore.add("&eClic aquí para abrir opciones de Spotify");
        } else {
            infoLore.add(" ");
            infoLore.add("&eClic aquí para conectar tu Spotify");
        }
        inv.setItem(4, icon(spotifyBadge != null ? Material.AMETHYST_SHARD : Material.JUKEBOX,
                spotifyBadge != null ? "&a&lSpotify • " + spotifyBadge : "&f&lInformación de la Corneta",
                infoLore));

        // Fila 2 (Controles de reproducción)
        if (insertedDisc != null) {
            ItemStack disc = plugin.getItemFactory().createBurnedDisc(insertedDisc);
            ItemMeta meta = disc.getItemMeta();
            if (meta != null) {
                List<Component> lore = meta.lore() != null ? new ArrayList<>(meta.lore()) : new ArrayList<>();
                lore.add(TextUtil.color(" "));
                lore.add(TextUtil.color("&eClic aquí para sacar el disco"));
                meta.lore(lore);
                disc.setItemMeta(meta);
            }
            inv.setItem(10, disc);
        } else {
            inv.setItem(10, icon(Material.GRAY_STAINED_GLASS_PANE, "&7Ranura de Disco (Vacía)", List.of(
                    "&7Haz clic en un &dDisco Quemado &7de tu",
                    "&7inventario para cargarlo."
            )));
        }

        if (isPlaying && !isPaused) {
            inv.setItem(12, icon(Material.YELLOW_WOOL, "&e&l⏸ Pausar", List.of(
                    "&7Canción sonando ahora mismo.",
                    "&eClic para pausar"
            )));
        } else {
            inv.setItem(12, icon(Material.LIME_WOOL, isPaused ? "&a&l▶ Reanudar" : "&a&l▶ Reproducir", List.of(
                    activeSong != null ? "&7Tema: &f" + TextUtil.truncate(activeSong.title(), 32) : "&cPrimero mete un Disco Quemado.",
                    "&eClic para darle Play"
            )));
        }

        inv.setItem(14, icon(Material.RED_WOOL, "&c&l⏹ Detener", List.of(
                "&7Apaga la reproducción actual."
        )));

        inv.setItem(16, icon(loop ? Material.REPEATER : Material.COMPARATOR,
                loop ? "&b&l🔁 Bucle: ACTIVADO" : "&7🔁 Bucle: Desactivado",
                List.of("&7Repite el disco automáticamente al terminar.", "&eClic para alternar")));

        // Fila 3 (Control de volumen directo en la interfaz: -10%, -5%, -1%, medidor/mute, +1%, +5%, +10%)
        String currentLabel = pct == 0 ? "&cSilenciado (0%)" : "&e" + pct + "% &8(" + dbLabel + ")";
        inv.setItem(19, icon(Material.RED_CONCRETE, "&c&l- Volumen (-10%)", List.of("&7Bajar rápido", "&7Actual: " + currentLabel)));
        inv.setItem(20, icon(Material.RED_DYE, "&c&l- Volumen (-5%)", List.of("&7Bajar medio", "&7Actual: " + currentLabel)));
        inv.setItem(21, icon(Material.ORANGE_DYE, "&6&l- Volumen (-1%)", List.of("&7Ajuste fino (susurro)", "&7Actual: " + currentLabel)));

        inv.setItem(22, icon(pct == 0 ? Material.BARRIER : Material.NOTE_BLOCK,
                pct == 0 ? "&c&l🔇 Silenciado (0%)" : "&f&lVolumen: &e" + pct + "%",
                List.of(
                        "&8[" + VolumeMath.volumeBar(vol, 14) + "&8]",
                        "&7Nivel real: &b" + dbLabel + " &8(" + curveName + ")",
                        "&eClic aquí para silenciar / restaurar",
                        "&8También: /corneta volumen <0-100>",
                        "&8y en Simple Voice Chat (tecla V -> Corneta JBL)."
                )));

        inv.setItem(23, icon(Material.GREEN_DYE, "&a&l+ Volumen (+1%)", List.of("&7Ajuste fino", "&7Actual: " + currentLabel)));
        inv.setItem(24, icon(Material.LIME_DYE, "&a&l+ Volumen (+5%)", List.of("&7Subir medio", "&7Actual: " + currentLabel)));
        inv.setItem(25, icon(Material.LIME_CONCRETE, "&a&l+ Volumen (+10%)", List.of("&7Subir rápido", "&7Actual: " + currentLabel)));

        // Fila 4 (Presets rápidos de volumen)
        int[] presetSlots = {28, 29, 30, 31, 32, 33, 34};
        int[] presetPcts = {0, 5, 10, 25, 50, 75, 100};
        String[] presetLabels = {"Silencio", "Susurro", "Muy bajo", "Bajo", "Medio", "Alto", "Máximo"};
        Material[] presetMats = {
                Material.GRAY_DYE,
                Material.LIGHT_BLUE_DYE,
                Material.CYAN_DYE,
                Material.GREEN_DYE,
                Material.YELLOW_DYE,
                Material.ORANGE_DYE,
                Material.REDSTONE
        };
        for (int i = 0; i < presetSlots.length; i++) {
            boolean active = pct == presetPcts[i];
            ItemStack item = icon(presetMats[i],
                    (active ? "&a&l✔ " : "&f") + presetPcts[i] + "% &8(" + presetLabels[i] + ")",
                    List.of(active ? "&aPreset activo actualmente." : "&eClic para fijar volumen en " + presetPcts[i] + "%"));
            if (active) {
                ItemMeta meta = item.getItemMeta();
                if (meta != null) {
                    meta.setEnchantmentGlintOverride(true);
                    item.setItemMeta(meta);
                }
            }
            inv.setItem(presetSlots[i], item);
        }
    }

    // --- GUÍA VISUAL DE RECETAS (/corneta recetas) ---
    public void openRecipesMenu(Player player, int tab) {
        int clamped = Math.max(0, Math.min(2, tab));
        String title = switch (clamped) {
            case 1 -> "&b&lReceta: Cornetica Bluetooth";
            case 2 -> "&c&lReceta: Corneta JBL Fija";
            default -> "&f&lReceta: Disco Virgen";
        };
        CornetaMenuHolder holder = new CornetaMenuHolder(CornetaMenuHolder.Type.RECIPES, null, null, clamped);
        Inventory inv = Bukkit.createInventory(holder, 45, TextUtil.color(title));
        holder.setInventory(inv);

        ItemStack bg = icon(Material.BLACK_STAINED_GLASS_PANE, " ", List.of());
        for (int i = 0; i < 45; i++) inv.setItem(i, bg);

        // Slots 3x3 de mesa de crafteo: (11,12,13), (20,21,22), (29,30,31) -> resultado en 24
        int[] grid = {11, 12, 13, 20, 21, 22, 29, 30, 31};
        Material[] mats;
        ItemStack result;
        if (clamped == 0) {
            mats = new Material[]{
                    Material.GLASS_PANE, Material.REDSTONE, Material.GLASS_PANE,
                    Material.REDSTONE, Material.COAL, Material.REDSTONE,
                    Material.GLASS_PANE, Material.IRON_INGOT, Material.GLASS_PANE
            };
            result = plugin.getItemFactory().createBlankDisc(1);
        } else if (clamped == 1) {
            mats = new Material[]{
                    Material.IRON_INGOT, Material.LAPIS_LAZULI, Material.IRON_INGOT,
                    Material.REDSTONE, Material.NOTE_BLOCK, Material.REDSTONE,
                    Material.IRON_INGOT, Material.COPPER_INGOT, Material.IRON_INGOT
            };
            result = plugin.getItemFactory().createBluetoothSpeaker();
        } else {
            mats = new Material[]{
                    Material.IRON_INGOT, Material.REDSTONE_BLOCK, Material.IRON_INGOT,
                    Material.NOTE_BLOCK, Material.JUKEBOX, Material.NOTE_BLOCK,
                    Material.IRON_INGOT, Material.DIAMOND, Material.IRON_INGOT
            };
            result = plugin.getItemFactory().createFixedJblItem();
        }
        for (int i = 0; i < 9; i++) {
            inv.setItem(grid[i], new ItemStack(mats[i]));
        }
        inv.setItem(23, icon(Material.ARROW, "&e➡ Resultado", List.of()));
        inv.setItem(24, result);

        // Pestañas abajo
        inv.setItem(38, icon(Material.MUSIC_DISC_5, (clamped == 0 ? "&a&l▶ " : "&f") + "1. Disco Virgen", List.of("&7Clic para ver crafteo")));
        inv.setItem(40, icon(Material.NOTE_BLOCK, (clamped == 1 ? "&a&l▶ " : "&b") + "2. Cornetica Bluetooth", List.of("&7Clic para ver crafteo")));
        inv.setItem(42, icon(Material.JUKEBOX, (clamped == 2 ? "&a&l▶ " : "&c") + "3. Corneta JBL Fija", List.of("&7Clic para ver crafteo")));

        player.openInventory(inv);
    }

    private ItemStack icon(Material mat, String name, List<String> loreLines) {
        ItemStack stack = new ItemStack(mat);
        ItemMeta meta = stack.getItemMeta();
        if (meta != null) {
            meta.displayName(TextUtil.color(name));
            List<Component> lore = new ArrayList<>();
            for (String l : loreLines) lore.add(TextUtil.color(l));
            meta.lore(lore);
            stack.setItemMeta(meta);
        }
        return stack;
    }
}
