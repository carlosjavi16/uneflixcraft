package com.uneflixcraft.cornetajbl.gui;

import com.uneflixcraft.cornetajbl.model.BlockKey;
import org.bukkit.inventory.Inventory;
import org.bukkit.inventory.InventoryHolder;

public class CornetaMenuHolder implements InventoryHolder {

    public enum Type {
        BLUETOOTH,
        FIXED_JBL,
        RECIPES
    }

    private final Type type;
    private final BlockKey fixedKey;
    private final String bluetoothUid;
    private final int recipeTab; // 0 = disco virgen, 1 = bluetooth, 2 = jbl fija
    private Inventory inventory;

    public CornetaMenuHolder(Type type, BlockKey fixedKey, String bluetoothUid, int recipeTab) {
        this.type = type;
        this.fixedKey = fixedKey;
        this.bluetoothUid = bluetoothUid;
        this.recipeTab = recipeTab;
    }

    public Type getType() { return type; }
    public BlockKey getFixedKey() { return fixedKey; }
    public String getBluetoothUid() { return bluetoothUid; }
    public int getRecipeTab() { return recipeTab; }
    public void setInventory(Inventory inventory) { this.inventory = inventory; }

    @Override
    public Inventory getInventory() { return inventory; }
}
