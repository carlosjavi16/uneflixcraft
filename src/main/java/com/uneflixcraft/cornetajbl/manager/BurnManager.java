package com.uneflixcraft.cornetajbl.manager;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.model.SongInfo;
import com.uneflixcraft.cornetajbl.util.TextUtil;
import org.bukkit.Bukkit;
import org.bukkit.Sound;
import org.bukkit.entity.Player;
import org.bukkit.inventory.ItemStack;
import org.bukkit.scheduler.BukkitRunnable;

import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;

public class BurnManager {

    private final CornetaJblPlugin plugin;
    private final Set<UUID> burningNow = ConcurrentHashMap.newKeySet();
    private final Map<UUID, Long> cooldowns = new ConcurrentHashMap<>();

    public BurnManager(CornetaJblPlugin plugin) {
        this.plugin = plugin;
    }

    public void startBurn(Player player, String query) {
        if (burningNow.contains(player.getUniqueId())) {
            player.sendMessage(plugin.prefix().append(TextUtil.color("&eAguanta, ya estás quemando un disco ahorita.")));
            return;
        }

        long now = System.currentTimeMillis();
        long cdMs = Math.max(1L, plugin.getConfig().getLong("discos.cooldown-quemado-segundos", 5L)) * 1000L;
        long last = cooldowns.getOrDefault(player.getUniqueId(), 0L);
        if (now - last < cdMs) {
            long left = Math.max(1L, (cdMs - (now - last)) / 1000L);
            player.sendMessage(plugin.prefix().append(TextUtil.color("&cEspera &e" + left + "s &cantes de quemar otro disco.")));
            return;
        }

        ItemStack hand = player.getInventory().getItemInMainHand();
        boolean allowReburn = plugin.getConfig().getBoolean("discos.permitir-requemar", false);
        boolean validDisc = plugin.getItemFactory().isBlankDisc(hand)
                || (allowReburn && plugin.getItemFactory().isBurnedDisc(hand));

        if (!validDisc) {
            player.sendMessage(plugin.prefix().append(TextUtil.color(
                    "&cNecesitas tener un &f&lDisco Virgen &cen tu mano principal para quemar una canción. "
                            + "&7(Mira el crafteo con &e/corneta recetas&7)"
            )));
            player.playSound(player.getLocation(), Sound.ENTITY_VILLAGER_NO, 1f, 1f);
            return;
        }

        burningNow.add(player.getUniqueId());
        player.sendMessage(plugin.prefix().append(TextUtil.color("&eBuscando canción: &f" + query + "&e...")));
        player.playSound(player.getLocation(), Sound.BLOCK_DISPENSER_FAIL, 0.6f, 1.4f);

        plugin.getYoutubeService().searchForBurn(query, player.getName()).whenComplete((song, error) -> {
            Bukkit.getScheduler().runTask(plugin, () -> {
                if (!player.isOnline()) {
                    burningNow.remove(player.getUniqueId());
                    return;
                }
                if (error != null || song == null) {
                    burningNow.remove(player.getUniqueId());
                    Throwable cause = error != null && error.getCause() != null ? error.getCause() : error;
                    String msg = cause != null && cause.getMessage() != null ? cause.getMessage() : "No se encontró el tema.";
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&cError buscando canción: &7" + msg)));
                    player.playSound(player.getLocation(), Sound.ENTITY_VILLAGER_NO, 1f, 0.9f);
                    return;
                }
                runBurnAnimation(player, song, allowReburn);
            });
        });
    }

    private void runBurnAnimation(Player player, SongInfo song, boolean allowReburn) {
        double burnSeconds = Math.max(1.0, plugin.getConfig().getDouble("discos.segundos-quemado", 3.5));
        int totalSteps = Math.max(4, (int) Math.round(burnSeconds * 4)); // 4 ticks = 5 veces por segundo (0.2s)

        player.sendMessage(plugin.prefix().append(TextUtil.color(
                "&aEncontrado: &f" + song.title() + " &8(" + TextUtil.formatDuration(song.durationMs()) + ")&a. Quemando CD-R..."
        )));

        new BukkitRunnable() {
            int step = 0;

            @Override
            public void run() {
                if (!player.isOnline()) {
                    burningNow.remove(player.getUniqueId());
                    cancel();
                    return;
                }

                ItemStack currentHand = player.getInventory().getItemInMainHand();
                boolean stillValid = plugin.getItemFactory().isBlankDisc(currentHand)
                        || (allowReburn && plugin.getItemFactory().isBurnedDisc(currentHand));
                if (!stillValid) {
                    burningNow.remove(player.getUniqueId());
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&c¡Quemado cancelado! Soltaste el Disco Virgen antes de terminar.")));
                    player.playSound(player.getLocation(), Sound.ENTITY_ITEM_BREAK, 0.8f, 0.8f);
                    cancel();
                    return;
                }

                step++;
                double pct = Math.min(1.0, step / (double) totalSteps);
                int pctInt = (int) Math.round(pct * 100.0);
                player.sendActionBar(TextUtil.color(
                        "&d💿 Quemando CD-R... &8[" + TextUtil.progressBar(pct, 12) + "&8] &e" + pctInt + "%"
                ));

                if (step < totalSteps) {
                    player.playSound(player.getLocation(), Sound.BLOCK_NOTE_BLOCK_BIT, 0.35f, (float) (0.7 + pct * 0.9));
                    return;
                }

                // Completado -> consumir 1 disco virgen y entregar el disco quemado
                if (currentHand.getAmount() > 1) {
                    currentHand.setAmount(currentHand.getAmount() - 1);
                    ItemStack burned = plugin.getItemFactory().createBurnedDisc(song);
                    Map<Integer, ItemStack> overflow = player.getInventory().addItem(burned);
                    for (ItemStack drop : overflow.values()) {
                        player.getWorld().dropItemNaturally(player.getLocation(), drop);
                    }
                } else {
                    player.getInventory().setItemInMainHand(plugin.getItemFactory().createBurnedDisc(song));
                }

                cooldowns.put(player.getUniqueId(), System.currentTimeMillis());
                burningNow.remove(player.getUniqueId());
                player.playSound(player.getLocation(), Sound.ENTITY_EXPERIENCE_ORB_PICKUP, 1.0f, 1.3f);
                player.playSound(player.getLocation(), Sound.BLOCK_BELL_USE, 0.6f, 1.4f);
                player.sendMessage(plugin.prefix().append(TextUtil.color(
                        "&a&l¡Disco quemado al pelo! &d💿 " + song.title() + " &7— ya lo puedes meter en tu &bCornetica Bluetooth &7o &cCorneta JBL Fija&7."
                )));
                cancel();
            }
        }.runTaskTimer(plugin, 0L, 4L);
    }
}
