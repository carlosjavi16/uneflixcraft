package com.uneflixcraft.cornetajbl.item;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import org.bukkit.Bukkit;
import org.bukkit.Material;
import org.bukkit.NamespacedKey;
import org.bukkit.inventory.ShapedRecipe;

public class RecipeManager {

    private final CornetaJblPlugin plugin;
    private final NamespacedKey blankDiscKey;
    private final NamespacedKey bluetoothKey;
    private final NamespacedKey fixedJblKey;

    public RecipeManager(CornetaJblPlugin plugin) {
        this.plugin = plugin;
        this.blankDiscKey = new NamespacedKey(plugin, "recipe_disco_virgen");
        this.bluetoothKey = new NamespacedKey(plugin, "recipe_cornetica_bluetooth");
        this.fixedJblKey = new NamespacedKey(plugin, "recipe_corneta_jbl_fija");
    }

    public void registerAll() {
        unregisterAll();

        // 1. Disco Virgen (CD-R)
        if (plugin.getConfig().getBoolean("crafteos.habilitar-disco-virgen", true)) {
            ShapedRecipe blank = new ShapedRecipe(blankDiscKey, plugin.getItemFactory().createBlankDisc(1));
            blank.shape("GRG", "RCR", "GIG");
            blank.setIngredient('G', Material.GLASS_PANE);
            blank.setIngredient('R', Material.REDSTONE);
            blank.setIngredient('C', Material.COAL);
            blank.setIngredient('I', Material.IRON_INGOT);
            Bukkit.addRecipe(blank);
        }

        // 2. Cornetica Bluetooth Portátil
        if (plugin.getConfig().getBoolean("crafteos.habilitar-cornetica-bluetooth", true)) {
            ShapedRecipe bt = new ShapedRecipe(bluetoothKey, plugin.getItemFactory().createBluetoothSpeaker());
            bt.shape("ILI", "RNR", "ICI");
            bt.setIngredient('I', Material.IRON_INGOT);
            bt.setIngredient('L', Material.LAPIS_LAZULI);
            bt.setIngredient('R', Material.REDSTONE);
            bt.setIngredient('N', Material.NOTE_BLOCK);
            bt.setIngredient('C', Material.COPPER_INGOT);
            Bukkit.addRecipe(bt);
        }

        // 3. Corneta JBL Fija
        if (plugin.getConfig().getBoolean("crafteos.habilitar-corneta-jbl-fija", true)) {
            ShapedRecipe jbl = new ShapedRecipe(fixedJblKey, plugin.getItemFactory().createFixedJblItem());
            jbl.shape("IRI", "NJN", "IDI");
            jbl.setIngredient('I', Material.IRON_INGOT);
            jbl.setIngredient('R', Material.REDSTONE_BLOCK);
            jbl.setIngredient('N', Material.NOTE_BLOCK);
            jbl.setIngredient('J', Material.JUKEBOX);
            jbl.setIngredient('D', Material.DIAMOND);
            Bukkit.addRecipe(jbl);
        }
    }

    public void unregisterAll() {
        Bukkit.removeRecipe(blankDiscKey);
        Bukkit.removeRecipe(bluetoothKey);
        Bukkit.removeRecipe(fixedJblKey);
    }
}
