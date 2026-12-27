package com.uneflixcraft.cornetajbl.listener;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.model.BlockKey;
import com.uneflixcraft.cornetajbl.model.FixedSpeakerData;
import com.uneflixcraft.cornetajbl.model.SongInfo;
import com.uneflixcraft.cornetajbl.util.TextUtil;
import org.bukkit.GameMode;
import org.bukkit.Material;
import org.bukkit.Sound;
import org.bukkit.block.Block;
import org.bukkit.entity.Player;
import org.bukkit.event.EventHandler;
import org.bukkit.event.EventPriority;
import org.bukkit.event.Listener;
import org.bukkit.event.block.Action;
import org.bukkit.event.block.BlockBreakEvent;
import org.bukkit.event.block.BlockExplodeEvent;
import org.bukkit.event.block.BlockPlaceEvent;
import org.bukkit.event.entity.EntityExplodeEvent;
import org.bukkit.event.inventory.CraftItemEvent;
import org.bukkit.event.inventory.PrepareItemCraftEvent;
import org.bukkit.event.player.PlayerInteractEvent;
import org.bukkit.event.player.PlayerQuitEvent;
import org.bukkit.inventory.EquipmentSlot;
import org.bukkit.inventory.ItemStack;

import java.util.Iterator;

public class SpeakerListener implements Listener {

    private final CornetaJblPlugin plugin;

    public SpeakerListener(CornetaJblPlugin plugin) {
        this.plugin = plugin;
    }

    // Evitar usar ítems custom del plugin por error en crafteos vanilla
    @EventHandler
    public void onPrepareCraft(PrepareItemCraftEvent event) {
        for (ItemStack item : event.getInventory().getMatrix()) {
            if (plugin.getItemFactory().isCustomItem(item)) {
                event.getInventory().setResult(null);
                return;
            }
        }
        // Si es la receta de Cornetica Bluetooth, regenerar UID en la vista previa para evitar colisiones
        ItemStack result = event.getInventory().getResult();
        if (plugin.getItemFactory().isBluetoothSpeaker(result)) {
            plugin.getItemFactory().assignNewBluetoothUid(result);
            event.getInventory().setResult(result);
        }
    }

    // Garantizar que cada Cornetica Bluetooth crafteada tenga un UID único (incluso con Shift+Clic)
    @EventHandler(priority = EventPriority.HIGH, ignoreCancelled = true)
    public void onCraftItem(CraftItemEvent event) {
        ItemStack current = event.getCurrentItem();
        if (!plugin.getItemFactory().isBluetoothSpeaker(current)) return;
        plugin.getItemFactory().assignNewBluetoothUid(current);
        event.setCurrentItem(current);
    }

    // Colocar Corneta JBL (Shift + Clic derecho la instala fija; sin Shift abre panel portátil)
    @EventHandler(priority = EventPriority.HIGH, ignoreCancelled = true)
    public void onBlockPlace(BlockPlaceEvent event) {
        ItemStack item = event.getItemInHand();
        Player player = event.getPlayer();

        if (plugin.getItemFactory().isBluetoothSpeaker(item)) {
            if (!player.isSneaking()) {
                event.setCancelled(true);
                plugin.getGuiManager().openBluetoothMenu(player, item);
                return;
            }
            // Instalar como Corneta JBL Fija conservando volumen, bucle y disco si tenía uno
            double vol = plugin.getItemFactory().getSpeakerVolume(item);
            boolean loop = plugin.getItemFactory().isSpeakerLoop(item);
            SongInfo disc = plugin.getItemFactory().readSong(item);

            plugin.getVoiceBridge().stopPortable(player.getUniqueId());
            BlockKey key = BlockKey.of(event.getBlockPlaced());
            FixedSpeakerData data = plugin.getFixedSpeakerManager().register(key, player.getUniqueId());
            data.setVolume(vol);
            data.setLoop(loop);
            if (disc != null) {
                data.setInsertedDisc(disc);
            }
            plugin.getFixedSpeakerManager().save();

            player.playSound(event.getBlockPlaced().getLocation(), Sound.BLOCK_ANVIL_LAND, 0.45f, 1.5f);
            player.sendMessage(plugin.prefix().append(TextUtil.color(
                    "&a¡Corneta JBL instalada fija! &7Rómpela cuando quieras para llevártela de nuevo encima."
            )));
            return;
        }

        if (plugin.getItemFactory().isFixedJbl(item)) {
            BlockKey key = BlockKey.of(event.getBlockPlaced());
            plugin.getFixedSpeakerManager().register(key, player.getUniqueId());
            player.playSound(event.getBlockPlaced().getLocation(), Sound.BLOCK_ANVIL_LAND, 0.45f, 1.5f);
            player.sendMessage(plugin.prefix().append(TextUtil.color(
                    "&a¡Corneta JBL instalada fija! &7Clic derecho con un &dDisco Quemado &7para poner música o con la mano vacía para controles."
            )));
        }
    }

    // Romper Corneta JBL Fija -> devolver la corneta y el disco si tenía uno adentro
    @EventHandler(priority = EventPriority.HIGH, ignoreCancelled = true)
    public void onBlockBreak(BlockBreakEvent event) {
        Block block = event.getBlock();
        BlockKey key = BlockKey.of(block);
        if (!plugin.getFixedSpeakerManager().isFixedSpeaker(key)) return;

        FixedSpeakerData removed = plugin.getFixedSpeakerManager().remove(key);
        plugin.getPlayerSpotifyManager().unlinkFixedIfMatches(key);
        plugin.getUneflixBridgeServer().unlinkFixedIfMatches(key);
        event.setDropItems(false);

        if (event.getPlayer().getGameMode() != GameMode.CREATIVE) {
            block.getWorld().dropItemNaturally(block.getLocation().add(0.5, 0.5, 0.5), plugin.getItemFactory().createFixedJblItem());
        }
        if (removed != null && removed.getInsertedDisc() != null) {
            block.getWorld().dropItemNaturally(block.getLocation().add(0.5, 0.5, 0.5),
                    plugin.getItemFactory().createBurnedDisc(removed.getInsertedDisc()));
        }
    }

    // Proteger ante explosiones (Creeper / TNT) para limpiar audio y dropear corneta + disco
    @EventHandler(priority = EventPriority.HIGH, ignoreCancelled = true)
    public void onEntityExplode(EntityExplodeEvent event) {
        handleExplosion(event.blockList().iterator());
    }

    @EventHandler(priority = EventPriority.HIGH, ignoreCancelled = true)
    public void onBlockExplode(BlockExplodeEvent event) {
        handleExplosion(event.blockList().iterator());
    }

    private void handleExplosion(Iterator<Block> it) {
        while (it.hasNext()) {
            Block b = it.next();
            BlockKey key = BlockKey.of(b);
            if (!plugin.getFixedSpeakerManager().isFixedSpeaker(key)) continue;
            it.remove();
            FixedSpeakerData removed = plugin.getFixedSpeakerManager().remove(key);
            plugin.getPlayerSpotifyManager().unlinkFixedIfMatches(key);
            plugin.getUneflixBridgeServer().unlinkFixedIfMatches(key);
            b.setType(Material.AIR);
            b.getWorld().dropItemNaturally(b.getLocation().add(0.5, 0.5, 0.5), plugin.getItemFactory().createFixedJblItem());
            if (removed != null && removed.getInsertedDisc() != null) {
                b.getWorld().dropItemNaturally(b.getLocation().add(0.5, 0.5, 0.5),
                        plugin.getItemFactory().createBurnedDisc(removed.getInsertedDisc()));
            }
        }
    }

    // Interacción con Cornetica Bluetooth (en mano) y Corneta JBL Fija (bloque colocado)
    @EventHandler(priority = EventPriority.HIGH)
    public void onInteract(PlayerInteractEvent event) {
        Action action = event.getAction();
        if (action != Action.RIGHT_CLICK_AIR && action != Action.RIGHT_CLICK_BLOCK) return;

        Player player = event.getPlayer();
        ItemStack usedItem = event.getItem();
        Block clicked = event.getClickedBlock();

        // Protección en ambas manos (principal y secundaria) para evitar meter discos custom en jukebox vanilla
        if (clicked != null && action == Action.RIGHT_CLICK_BLOCK
                && clicked.getType() == Material.JUKEBOX
                && !plugin.getFixedSpeakerManager().isFixedSpeaker(BlockKey.of(clicked))) {
            if (plugin.getItemFactory().isBlankDisc(usedItem)) {
                event.setCancelled(true);
                player.sendMessage(plugin.prefix().append(TextUtil.color(
                        "&eEse disco está virgen. Quémale una canción primero con &f/corneta quemar <canción>&e."
                )));
                return;
            } else if (plugin.getItemFactory().isBurnedDisc(usedItem)) {
                event.setCancelled(true);
                if (plugin.getConfig().getBoolean("discos.permitir-jukebox-vanilla", false)) {
                    FixedSpeakerData data = plugin.getFixedSpeakerManager().register(BlockKey.of(clicked), player.getUniqueId());
                    SongInfo song = plugin.getItemFactory().readSong(usedItem);
                    if (song != null) {
                        if (usedItem.getAmount() > 1) usedItem.setAmount(usedItem.getAmount() - 1);
                        else if (event.getHand() == EquipmentSlot.OFF_HAND) player.getInventory().setItemInOffHand(null);
                        else player.getInventory().setItemInMainHand(null);
                        data.setInsertedDisc(song);
                        plugin.getFixedSpeakerManager().save();
                        plugin.getVoiceBridge().playFixed(data, player);
                    }
                } else {
                    player.sendMessage(plugin.prefix().append(TextUtil.color(
                            "&cEste disco quemado solo suena en una &c&lCorneta JBL Fija &co una &b&lCornetica Bluetooth&c. &7(/corneta recetas)"
                    )));
                }
                return;
            }
        }

        if (event.getHand() != EquipmentSlot.HAND) return;
        ItemStack hand = player.getInventory().getItemInMainHand();

        // 1. Clic derecho sosteniendo la Corneta JBL unificada
        if (plugin.getItemFactory().isBluetoothSpeaker(hand)) {
            // Si está mirando una JBL Fija ya colocada y NO se agacha, abrir el panel de esa fija
            if (clicked != null && action == Action.RIGHT_CLICK_BLOCK && !player.isSneaking()
                    && plugin.getFixedSpeakerManager().isFixedSpeaker(BlockKey.of(clicked))) {
                event.setCancelled(true);
                FixedSpeakerData data = plugin.getFixedSpeakerManager().get(BlockKey.of(clicked));
                plugin.getGuiManager().openFixedJblMenu(player, data);
                return;
            }
            // Si está agachado haciendo clic derecho en un bloque, dejar que BlockPlaceEvent la instale fija
            if (action == Action.RIGHT_CLICK_BLOCK && player.isSneaking()) {
                return;
            }
            event.setCancelled(true);
            plugin.getGuiManager().openBluetoothMenu(player, hand);
            return;
        }

        // 2. Clic derecho sobre un bloque
        if (clicked == null || action != Action.RIGHT_CLICK_BLOCK) return;

        BlockKey key = BlockKey.of(clicked);
        if (plugin.getFixedSpeakerManager().isFixedSpeaker(key)) {
            event.setCancelled(true);
            FixedSpeakerData data = plugin.getFixedSpeakerManager().get(key);

            // Si sostiene un Disco Quemado y la corneta está vacía -> meterlo y reproducir directo
            if (!player.isSneaking() && plugin.getItemFactory().isBurnedDisc(hand) && data.getInsertedDisc() == null) {
                SongInfo song = plugin.getItemFactory().readSong(hand);
                if (song != null) {
                    if (hand.getAmount() > 1) hand.setAmount(hand.getAmount() - 1);
                    else player.getInventory().setItemInMainHand(null);

                    data.setInsertedDisc(song);
                    plugin.getFixedSpeakerManager().save();
                    if (plugin.getVoiceBridge().playFixed(data, player)) {
                        player.playSound(clicked.getLocation(), Sound.BLOCK_WOODEN_BUTTON_CLICK_ON, 0.8f, 1.3f);
                        player.sendMessage(plugin.prefix().append(TextUtil.color(
                                "&a♫ Reproduciendo en Corneta JBL: &f" + song.title()
                        )));
                    }
                    return;
                }
            }

            // En cualquier otro caso -> abrir Panel de Control de la Corneta JBL Fija
            plugin.getGuiManager().openFixedJblMenu(player, data);
        }
    }

    @EventHandler
    public void onQuit(PlayerQuitEvent event) {
        plugin.getVoiceBridge().stopPortable(event.getPlayer().getUniqueId());
    }
}
