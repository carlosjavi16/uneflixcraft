package com.uneflixcraft.cornetajbl.item;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import org.bukkit.Bukkit;
import org.bukkit.Material;
import org.bukkit.NamespacedKey;
import org.bukkit.configuration.ConfigurationSection;
import org.bukkit.inventory.ShapedRecipe;

import java.util.HashMap;
import java.util.List;
import java.util.Map;

public class RecipeManager {

    private final CornetaJblPlugin plugin;
    private final NamespacedKey blankDiscKey;
    private final NamespacedKey unifiedSpeakerKey;
    private final NamespacedKey bluetoothKey;
    private final NamespacedKey fixedJblKey;

    public RecipeManager(CornetaJblPlugin plugin) {
        this.plugin = plugin;
        this.blankDiscKey = new NamespacedKey(plugin, "recipe_disco_virgen");
        this.unifiedSpeakerKey = new NamespacedKey(plugin, "recipe_corneta_jbl");
        this.bluetoothKey = new NamespacedKey(plugin, "recipe_cornetica_bluetooth");
        this.fixedJblKey = new NamespacedKey(plugin, "recipe_corneta_jbl_fija");
    }

    public Material[] getUnifiedRecipeGrid() {
        String[] rows = loadUnifiedShape();
        Map<Character, Material> map = loadUnifiedIngredients();
        Material[] grid = new Material[9];
        for (int r = 0; r < 3; r++) {
            String row = rows[r];
            for (int c = 0; c < 3; c++) {
                char ch = c < row.length() ? row.charAt(c) : ' ';
                grid[r * 3 + c] = ch == ' ' ? Material.AIR : map.getOrDefault(ch, Material.AIR);
            }
        }
        return grid;
    }

    private String[] loadUnifiedShape() {
        List<String> cfgShape = plugin.getConfig().getStringList("crafteos.corneta-jbl.forma");
        if (cfgShape.size() == 3) {
            return new String[]{
                    padRow(cfgShape.get(0)),
                    padRow(cfgShape.get(1)),
                    padRow(cfgShape.get(2))
            };
        }
        return new String[]{"DRD", "NJN", "DHD"};
    }

    private String padRow(String s) {
        if (s == null) return "   ";
        if (s.length() >= 3) return s.substring(0, 3);
        return s + " ".repeat(3 - s.length());
    }

    private Map<Character, Material> loadUnifiedIngredients() {
        Map<Character, Material> map = new HashMap<>();
        ConfigurationSection sec = plugin.getConfig().getConfigurationSection("crafteos.corneta-jbl.ingredientes");
        if (sec != null && !sec.getKeys(false).isEmpty()) {
            for (String k : sec.getKeys(false)) {
                if (k.isEmpty()) continue;
                char ch = k.charAt(0);
                String matName = sec.getString(k, "").trim().toUpperCase();
                Material mat = Material.matchMaterial(matName);
                if (mat != null && !mat.isAir()) {
                    map.put(ch, mat);
                }
            }
        }
        if (map.isEmpty()) {
            map.put('D', Material.DIAMOND);
            map.put('R', Material.REDSTONE_BLOCK);
            map.put('N', Material.NOTE_BLOCK);
            map.put('J', Material.JUKEBOX);
            map.put('H', Material.IRON_BLOCK);
        }
        return map;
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

        // 2. Corneta JBL Unificada (portátil en mano / fija con Shift+Clic en bloque)
        if (plugin.getConfig().getBoolean("crafteos.habilitar-corneta-jbl", true)) {
            ShapedRecipe unified = new ShapedRecipe(unifiedSpeakerKey, plugin.getItemFactory().createUnifiedSpeaker());
            String[] rows = loadUnifiedShape();
            unified.shape(rows[0], rows[1], rows[2]);
            Map<Character, Material> ingredients = loadUnifiedIngredients();
            for (Map.Entry<Character, Material> e : ingredients.entrySet()) {
                char key = e.getKey();
                if (rows[0].indexOf(key) >= 0 || rows[1].indexOf(key) >= 0 || rows[2].indexOf(key) >= 0) {
                    unified.setIngredient(key, e.getValue());
                }
            }
            Bukkit.addRecipe(unified);
        }
    }

    public void unregisterAll() {
        Bukkit.removeRecipe(blankDiscKey);
        Bukkit.removeRecipe(unifiedSpeakerKey);
        Bukkit.removeRecipe(bluetoothKey);
        Bukkit.removeRecipe(fixedJblKey);
    }
}
