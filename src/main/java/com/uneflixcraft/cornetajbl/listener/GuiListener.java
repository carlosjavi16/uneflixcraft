package com.uneflixcraft.cornetajbl.listener;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.audio.PlaybackSession;
import com.uneflixcraft.cornetajbl.audio.VolumeMath;
import com.uneflixcraft.cornetajbl.gui.CornetaMenuHolder;
import com.uneflixcraft.cornetajbl.model.FixedSpeakerData;
import com.uneflixcraft.cornetajbl.model.SongInfo;
import com.uneflixcraft.cornetajbl.util.TextUtil;
import org.bukkit.Sound;
import org.bukkit.entity.Player;
import org.bukkit.event.EventHandler;
import org.bukkit.event.Listener;
import org.bukkit.event.inventory.InventoryClickEvent;
import org.bukkit.inventory.Inventory;
import org.bukkit.inventory.ItemStack;

import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

public class GuiListener implements Listener {

    private final CornetaJblPlugin plugin;
    private final Map<String, Double> lastNonZeroBluetoothVol = new ConcurrentHashMap<>();

    public GuiListener(CornetaJblPlugin plugin) {
        this.plugin = plugin;
    }

    @EventHandler
    public void onGuiClick(InventoryClickEvent event) {
        if (!(event.getWhoClicked() instanceof Player player)) return;
        Inventory top = event.getView().getTopInventory();
        if (!(top.getHolder() instanceof CornetaMenuHolder holder)) return;

        event.setCancelled(true);

        if (holder.getType() == CornetaMenuHolder.Type.RECIPES) {
            if (event.getClickedInventory() != top) return;
            int slot = event.getRawSlot();
            if (slot == 38) plugin.getGuiManager().openRecipesMenu(player, 0);
            else if (slot == 40) plugin.getGuiManager().openRecipesMenu(player, 1);
            else if (slot == 42) plugin.getGuiManager().openRecipesMenu(player, 2);
            return;
        }

        // Permitir hacer clic en un Disco Quemado del inventario inferior del jugador para cargarlo en la corneta
        if (event.getClickedInventory() != top) {
            ItemStack clicked = event.getCurrentItem();
            if (plugin.getItemFactory().isBurnedDisc(clicked)) {
                insertDiscFromPlayerInventory(player, holder, event.getSlot(), clicked);
            }
            return;
        }

        int slot = event.getRawSlot();
        if (holder.getType() == CornetaMenuHolder.Type.BLUETOOTH) {
            handleBluetoothClick(player, holder.getBluetoothUid(), slot);
        } else if (holder.getType() == CornetaMenuHolder.Type.FIXED_JBL) {
            handleFixedClick(player, holder, slot);
        }
    }

    private void insertDiscFromPlayerInventory(Player player, CornetaMenuHolder holder, int invSlot, ItemStack discItem) {
        SongInfo newSong = plugin.getItemFactory().readSong(discItem);
        if (newSong == null) return;

        if (holder.getType() == CornetaMenuHolder.Type.BLUETOOTH) {
            int btSlot = findBluetoothSpeakerSlot(player, holder.getBluetoothUid());
            if (btSlot < 0) {
                player.closeInventory();
                return;
            }
            ItemStack speaker = player.getInventory().getItem(btSlot);
            if (speaker == null) {
                player.closeInventory();
                return;
            }
            SongInfo oldSong = plugin.getItemFactory().readSong(speaker);
            consumeOneFromSlot(player, invSlot, discItem);
            if (oldSong != null) giveOrDrop(player, plugin.getItemFactory().createBurnedDisc(oldSong));

            plugin.getVoiceBridge().stopPortable(player.getUniqueId());
            plugin.getItemFactory().setBluetoothDisc(speaker, newSong);
            player.getInventory().setItem(btSlot, speaker);
            player.playSound(player.getLocation(), Sound.BLOCK_WOODEN_BUTTON_CLICK_ON, 0.8f, 1.3f);
            plugin.getGuiManager().openBluetoothMenu(player, speaker);

        } else if (holder.getType() == CornetaMenuHolder.Type.FIXED_JBL) {
            FixedSpeakerData data = plugin.getFixedSpeakerManager().get(holder.getFixedKey());
            if (data == null) {
                player.closeInventory();
                return;
            }
            SongInfo oldSong = data.getInsertedDisc();
            consumeOneFromSlot(player, invSlot, discItem);
            if (oldSong != null) giveOrDrop(player, plugin.getItemFactory().createBurnedDisc(oldSong));

            plugin.getVoiceBridge().stopFixed(data.getKey());
            data.setInsertedDisc(newSong);
            plugin.getFixedSpeakerManager().save();
            player.playSound(player.getLocation(), Sound.BLOCK_WOODEN_BUTTON_CLICK_ON, 0.8f, 1.3f);
            plugin.getGuiManager().openFixedJblMenu(player, data);
        }
    }

    private void handleBluetoothClick(Player player, String uid, int slot) {
        int btSlot = findBluetoothSpeakerSlot(player, uid);
        if (btSlot < 0) {
            player.closeInventory();
            return;
        }
        ItemStack speaker = player.getInventory().getItem(btSlot);
        if (speaker == null) {
            player.closeInventory();
            return;
        }
        PlaybackSession session = plugin.getVoiceBridge().getPortableSession(player.getUniqueId());
        boolean playingThis = session != null && session.isRunning() && uid.equals(session.getBluetoothUid());

        switch (slot) {
            case 4 -> { // Abrir menú clicable de Spotify
                player.closeInventory();
                player.performCommand("corneta spotify");
                return;
            }
            case 10 -> { // Sacar disco
                SongInfo current = plugin.getItemFactory().readSong(speaker);
                if (current == null) return;
                if (playingThis) plugin.getVoiceBridge().stopPortable(player.getUniqueId());
                plugin.getItemFactory().setBluetoothDisc(speaker, null);
                player.getInventory().setItem(btSlot, speaker);
                giveOrDrop(player, plugin.getItemFactory().createBurnedDisc(current));
                player.playSound(player.getLocation(), Sound.ENTITY_ITEM_PICKUP, 0.8f, 1.1f);
            }
            case 12 -> { // Play / Pausa
                if (playingThis) {
                    session.setPaused(!session.isPaused());
                    player.playSound(player.getLocation(), Sound.UI_BUTTON_CLICK, 0.7f, session.isPaused() ? 0.8f : 1.2f);
                } else {
                    if (plugin.getVoiceBridge().playPortable(player, speaker)) {
                        SongInfo s = plugin.getItemFactory().readSong(speaker);
                        player.sendMessage(plugin.prefix().append(TextUtil.color("&b♫ Cornetica Bluetooth encendida: &f" + (s != null ? s.title() : ""))));
                        player.playSound(player.getLocation(), Sound.BLOCK_NOTE_BLOCK_PLING, 0.8f, 1.4f);
                    }
                }
            }
            case 14 -> { // Detener
                if (playingThis) {
                    plugin.getVoiceBridge().stopPortable(player.getUniqueId());
                    player.playSound(player.getLocation(), Sound.UI_BUTTON_CLICK, 0.7f, 0.7f);
                }
            }
            case 16 -> { // Loop
                boolean next = !plugin.getItemFactory().isSpeakerLoop(speaker);
                plugin.getItemFactory().setSpeakerLoop(speaker, next);
                player.getInventory().setItem(btSlot, speaker);
                if (playingThis) session.setLoop(next);
                player.playSound(player.getLocation(), Sound.UI_BUTTON_CLICK, 0.7f, 1.1f);
            }
            case 19, 20, 21, 22, 23, 24, 25, 28, 29, 30, 31, 32, 33, 34 -> {
                double current = plugin.getItemFactory().getSpeakerVolume(speaker);
                if (current > 0.0) lastNonZeroBluetoothVol.put(uid, current);
                double restore = lastNonZeroBluetoothVol.getOrDefault(uid, 0.50);
                double next = resolveClickedVolume(slot, current, restore);
                plugin.getItemFactory().setSpeakerVolume(speaker, next);
                player.getInventory().setItem(btSlot, speaker);
                if (playingThis) session.setVolume(next);
                player.playSound(player.getLocation(), Sound.UI_BUTTON_CLICK, 0.7f, next > current ? 1.3f : (next < current ? 0.85f : 1.0f));
            }
            default -> { return; }
        }
        plugin.getGuiManager().openBluetoothMenu(player, speaker);
    }

    private void handleFixedClick(Player player, CornetaMenuHolder holder, int slot) {
        FixedSpeakerData data = plugin.getFixedSpeakerManager().get(holder.getFixedKey());
        if (data == null) {
            player.closeInventory();
            return;
        }
        PlaybackSession session = plugin.getVoiceBridge().getFixedSession(data.getKey());
        boolean playing = session != null && session.isRunning();

        switch (slot) {
            case 4 -> { // Abrir menú clicable de Spotify
                player.closeInventory();
                player.performCommand("corneta spotify");
                return;
            }
            case 10 -> { // Sacar disco
                SongInfo current = data.getInsertedDisc();
                if (current == null) return;
                plugin.getVoiceBridge().stopFixed(data.getKey());
                data.setInsertedDisc(null);
                plugin.getFixedSpeakerManager().save();
                giveOrDrop(player, plugin.getItemFactory().createBurnedDisc(current));
                player.playSound(player.getLocation(), Sound.ENTITY_ITEM_PICKUP, 0.8f, 1.1f);
            }
            case 12 -> { // Play / Pausa
                if (playing) {
                    session.setPaused(!session.isPaused());
                    player.playSound(player.getLocation(), Sound.UI_BUTTON_CLICK, 0.7f, session.isPaused() ? 0.8f : 1.2f);
                } else if (data.getInsertedDisc() != null) {
                    if (plugin.getVoiceBridge().playFixed(data, player)) {
                        player.sendMessage(plugin.prefix().append(TextUtil.color("&c♫ Corneta JBL encendida: &f" + data.getInsertedDisc().title())));
                        player.playSound(player.getLocation(), Sound.BLOCK_NOTE_BLOCK_PLING, 0.8f, 1.4f);
                    }
                } else {
                    player.playSound(player.getLocation(), Sound.ENTITY_VILLAGER_NO, 0.8f, 1.0f);
                }
            }
            case 14 -> { // Detener
                if (playing) {
                    plugin.getVoiceBridge().stopFixed(data.getKey());
                    player.playSound(player.getLocation(), Sound.UI_BUTTON_CLICK, 0.7f, 0.7f);
                }
            }
            case 16 -> { // Loop
                data.setLoop(!data.isLoop());
                plugin.getFixedSpeakerManager().save();
                if (playing) session.setLoop(data.isLoop());
                player.playSound(player.getLocation(), Sound.UI_BUTTON_CLICK, 0.7f, 1.1f);
            }
            case 19, 20, 21, 22, 23, 24, 25, 28, 29, 30, 31, 32, 33, 34 -> {
                double current = data.getVolume();
                double next = resolveClickedVolume(slot, current, data.getLastNonZeroVolume());
                data.setVolume(next);
                plugin.getFixedSpeakerManager().save();
                if (playing) session.setVolume(data.getVolume());
                player.playSound(player.getLocation(), Sound.UI_BUTTON_CLICK, 0.7f, next > current ? 1.3f : (next < current ? 0.85f : 1.0f));
            }
            default -> { return; }
        }
        plugin.getGuiManager().openFixedJblMenu(player, data);
    }

    private double resolveClickedVolume(int slot, double current, double restoreWhenUnmuting) {
        return switch (slot) {
            case 19 -> VolumeMath.clamp(current - 0.10);
            case 20 -> VolumeMath.clamp(current - 0.05);
            case 21 -> VolumeMath.clamp(current - 0.01);
            case 22 -> current > 0.0 ? 0.0 : VolumeMath.clamp(restoreWhenUnmuting > 0.0 ? restoreWhenUnmuting : 0.50);
            case 23 -> VolumeMath.clamp(current + 0.01);
            case 24 -> VolumeMath.clamp(current + 0.05);
            case 25 -> VolumeMath.clamp(current + 0.10);
            case 28 -> 0.0;
            case 29 -> 0.05;
            case 30 -> 0.10;
            case 31 -> 0.25;
            case 32 -> 0.50;
            case 33 -> 0.75;
            case 34 -> 1.0;
            default -> VolumeMath.clamp(current);
        };
    }

    private int findBluetoothSpeakerSlot(Player player, String uid) {
        if (uid == null) return -1;
        ItemStack[] contents = player.getInventory().getContents();
        for (int i = 0; i < contents.length; i++) {
            ItemStack item = contents[i];
            if (plugin.getItemFactory().isBluetoothSpeaker(item)
                    && uid.equals(plugin.getItemFactory().getBluetoothUid(item))) {
                return i;
            }
        }
        return -1;
    }

    private void consumeOneFromSlot(Player player, int slot, ItemStack item) {
        if (item.getAmount() > 1) {
            item.setAmount(item.getAmount() - 1);
            player.getInventory().setItem(slot, item);
        } else {
            player.getInventory().setItem(slot, null);
        }
    }

    private void giveOrDrop(Player player, ItemStack item) {
        Map<Integer, ItemStack> overflow = player.getInventory().addItem(item);
        for (ItemStack drop : overflow.values()) {
            player.getWorld().dropItemNaturally(player.getLocation(), drop);
        }
    }
}
