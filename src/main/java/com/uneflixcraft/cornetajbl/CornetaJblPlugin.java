package com.uneflixcraft.cornetajbl;

import com.uneflixcraft.cornetajbl.audio.SpotifyMirrorService;
import com.uneflixcraft.cornetajbl.audio.UneflixBridgeServer;
import com.uneflixcraft.cornetajbl.audio.VoiceChatBridge;
import com.uneflixcraft.cornetajbl.audio.YouTubeAudioService;
import com.uneflixcraft.cornetajbl.command.CornetaCommand;
import com.uneflixcraft.cornetajbl.gui.CornetaGuiManager;
import com.uneflixcraft.cornetajbl.item.ItemFactory;
import com.uneflixcraft.cornetajbl.item.RecipeManager;
import com.uneflixcraft.cornetajbl.listener.GuiListener;
import com.uneflixcraft.cornetajbl.listener.SpeakerListener;
import com.uneflixcraft.cornetajbl.manager.BurnManager;
import com.uneflixcraft.cornetajbl.manager.FixedSpeakerManager;
import com.uneflixcraft.cornetajbl.manager.PlayerSpotifyManager;
import com.uneflixcraft.cornetajbl.util.TextUtil;
import net.kyori.adventure.text.Component;
import org.bukkit.Bukkit;
import org.bukkit.NamespacedKey;
import org.bukkit.World;
import org.bukkit.command.PluginCommand;
import org.bukkit.entity.TextDisplay;
import org.bukkit.persistence.PersistentDataType;
import org.bukkit.plugin.java.JavaPlugin;

public class CornetaJblPlugin extends JavaPlugin {

    private NamespacedKey holoKey;
    private ItemFactory itemFactory;
    private RecipeManager recipeManager;
    private YouTubeAudioService youtubeService;
    private VoiceChatBridge voiceBridge;
    private FixedSpeakerManager fixedSpeakerManager;
    private BurnManager burnManager;
    private CornetaGuiManager guiManager;
    private PlayerSpotifyManager playerSpotifyManager;
    private UneflixBridgeServer uneflixBridgeServer;
    private SpotifyMirrorService spotifyMirrorService;

    @Override
    public void onEnable() {
        saveDefaultConfig();
        this.holoKey = new NamespacedKey(this, "corneta_holo");
        cleanupOrphanedHolograms();

        this.itemFactory = new ItemFactory(this);
        this.recipeManager = new RecipeManager(this);
        this.youtubeService = new YouTubeAudioService(this);
        this.voiceBridge = new VoiceChatBridge(this);
        this.fixedSpeakerManager = new FixedSpeakerManager(this);
        this.burnManager = new BurnManager(this);
        this.guiManager = new CornetaGuiManager(this);
        this.playerSpotifyManager = new PlayerSpotifyManager(this);
        this.uneflixBridgeServer = new UneflixBridgeServer(this);
        this.spotifyMirrorService = new SpotifyMirrorService(this);

        recipeManager.registerAll();
        voiceBridge.hook();
        uneflixBridgeServer.startOrReload();
        spotifyMirrorService.startOrReload();

        getServer().getPluginManager().registerEvents(new SpeakerListener(this), this);
        getServer().getPluginManager().registerEvents(new GuiListener(this), this);

        CornetaCommand cmd = new CornetaCommand(this);
        PluginCommand pc = getCommand("corneta");
        if (pc != null) {
            pc.setExecutor(cmd);
            pc.setTabCompleter(cmd);
        }

        getLogger().info("CornetaJBL v" + getPluginMeta().getVersion() + " listo para quemar discos y sonar en 3D.");
    }

    @Override
    public void onDisable() {
        if (spotifyMirrorService != null) spotifyMirrorService.shutdown();
        if (uneflixBridgeServer != null) uneflixBridgeServer.stop();
        if (voiceBridge != null) voiceBridge.shutdown();
        if (fixedSpeakerManager != null) fixedSpeakerManager.save();
        if (playerSpotifyManager != null) playerSpotifyManager.save();
        if (youtubeService != null) youtubeService.shutdown();
        if (recipeManager != null) recipeManager.unregisterAll();
        cleanupOrphanedHolograms();
    }

    public void reloadAll() {
        reloadConfig();
        recipeManager.registerAll();
        youtubeService.reloadIfConfigChanged();
        voiceBridge.refreshAllVolumeGains();
        uneflixBridgeServer.startOrReload();
        spotifyMirrorService.startOrReload();
    }

    private void cleanupOrphanedHolograms() {
        for (World w : Bukkit.getWorlds()) {
            for (TextDisplay td : w.getEntitiesByClass(TextDisplay.class)) {
                if (td.getPersistentDataContainer().has(holoKey, PersistentDataType.BYTE)) {
                    td.remove();
                }
            }
        }
    }

    public Component prefix() {
        return TextUtil.color(getConfig().getString("prefijo", "&c&l[&f&lCorneta&4&lJBL&c&l] &r"));
    }

    public NamespacedKey getHoloKey() { return holoKey; }
    public ItemFactory getItemFactory() { return itemFactory; }
    public RecipeManager getRecipeManager() { return recipeManager; }
    public YouTubeAudioService getYoutubeService() { return youtubeService; }
    public VoiceChatBridge getVoiceBridge() { return voiceBridge; }
    public FixedSpeakerManager getFixedSpeakerManager() { return fixedSpeakerManager; }
    public BurnManager getBurnManager() { return burnManager; }
    public CornetaGuiManager getGuiManager() { return guiManager; }
    public PlayerSpotifyManager getPlayerSpotifyManager() { return playerSpotifyManager; }
    public UneflixBridgeServer getUneflixBridgeServer() { return uneflixBridgeServer; }
    public SpotifyMirrorService getSpotifyMirrorService() { return spotifyMirrorService; }
}
