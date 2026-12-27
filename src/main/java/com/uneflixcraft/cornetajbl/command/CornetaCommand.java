package com.uneflixcraft.cornetajbl.command;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.audio.PlaybackSession;
import com.uneflixcraft.cornetajbl.audio.SpotifyMirrorService.PendingPkce;
import com.uneflixcraft.cornetajbl.audio.SpotifyMirrorService.PkceStartResult;
import com.uneflixcraft.cornetajbl.audio.VolumeMath;
import com.uneflixcraft.cornetajbl.manager.PlayerSpotifyManager.LinkMode;
import com.uneflixcraft.cornetajbl.manager.PlayerSpotifyManager.PlayerLink;
import com.uneflixcraft.cornetajbl.model.BlockKey;
import com.uneflixcraft.cornetajbl.model.FixedSpeakerData;
import com.uneflixcraft.cornetajbl.util.TextUtil;
import net.kyori.adventure.text.event.ClickEvent;
import net.kyori.adventure.text.event.HoverEvent;
import org.bukkit.Bukkit;
import org.bukkit.Sound;
import org.bukkit.block.Block;
import org.bukkit.command.Command;
import org.bukkit.command.CommandExecutor;
import org.bukkit.command.CommandSender;
import org.bukkit.command.TabCompleter;
import org.bukkit.entity.Player;
import org.bukkit.inventory.ItemStack;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * Sintaxis única de comandos bajo /corneta:
 *   /corneta quemar <enlace o nombre>
 *   /corneta recetas
 *   /corneta menu
 *   /corneta volumen <0-100>
 *   /corneta parar
 *   /corneta spotify <estado|vincular|desvincular|nombre|token|conectar|codigo|listo|espejo|desconectar>
 *   /corneta admin <dar|reload|oauth> ...
 */
public class CornetaCommand implements CommandExecutor, TabCompleter {

    private final CornetaJblPlugin plugin;

    public CornetaCommand(CornetaJblPlugin plugin) {
        this.plugin = plugin;
    }

    @Override
    public boolean onCommand(CommandSender sender, Command command, String label, String[] args) {
        if (args.length == 0) {
            if (sender instanceof Player player) {
                sendHelp(player);
            } else {
                sender.sendMessage("Uso: /corneta admin reload");
            }
            return true;
        }

        String sub = args[0].toLowerCase();
        switch (sub) {
            case "quemar" -> {
                if (!(sender instanceof Player player)) {
                    sender.sendMessage("Solo jugadores pueden quemar discos.");
                    return true;
                }
                if (!checkPerm(player, "cornetajbl.quemar")) return true;
                if (args.length < 2) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&eUso: &f/corneta quemar <enlace o nombre>")));
                    return true;
                }
                String query = String.join(" ", Arrays.copyOfRange(args, 1, args.length));
                plugin.getBurnManager().startBurn(player, query);
            }
            case "recetas" -> {
                if (!(sender instanceof Player player)) return true;
                if (!checkPerm(player, "cornetajbl.recetas")) return true;
                plugin.getGuiManager().openRecipesMenu(player, 0);
            }
            case "menu" -> {
                if (!(sender instanceof Player player)) return true;
                if (!checkPerm(player, "cornetajbl.menu")) return true;
                ItemStack bt = findAnyBluetooth(player);
                if (bt == null) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&cNo tienes ninguna &bCornetica Bluetooth &cen tu inventario. Mira el crafteo con &e/corneta recetas&c.")));
                    return true;
                }
                plugin.getGuiManager().openBluetoothMenu(player, bt);
            }
            case "volumen" -> {
                if (!(sender instanceof Player player)) return true;
                if (!checkPerm(player, "cornetajbl.volumen")) return true;
                handleVolume(player, args);
            }
            case "parar" -> {
                if (!(sender instanceof Player player)) return true;
                if (!checkPerm(player, "cornetajbl.parar")) return true;
                if (plugin.getVoiceBridge().getPortableSession(player.getUniqueId()) != null) {
                    plugin.getVoiceBridge().stopPortable(player.getUniqueId());
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&eApagaste tu Cornetica Bluetooth.")));
                    return true;
                }
                Block target = player.getTargetBlockExact(6);
                if (target != null && plugin.getFixedSpeakerManager().isFixedSpeaker(BlockKey.of(target))) {
                    plugin.getVoiceBridge().stopFixed(BlockKey.of(target));
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&eApagaste esa Corneta JBL Fija.")));
                    return true;
                }
                player.sendMessage(plugin.prefix().append(TextUtil.color("&7No tienes ninguna corneta sonando ni estás mirando una JBL Fija.")));
            }
            case "spotify" -> {
                if (!(sender instanceof Player player)) {
                    sender.sendMessage("[Uneflix Server] " + (plugin.getUneflixBridgeServer().isRunning()
                            ? "Activo en puerto " + plugin.getUneflixBridgeServer().getPort()
                            : "Desactivado en config.yml"));
                    return true;
                }
                if (!checkPerm(player, "cornetajbl.spotify")) return true;
                handleSpotify(player, args);
            }
            case "admin" -> handleAdmin(sender, args);
            default -> {
                if (sender instanceof Player player) sendHelp(player);
                else sender.sendMessage("Uso: /corneta admin reload");
            }
        }
        return true;
    }

    private boolean checkPerm(Player player, String permission) {
        if (player.hasPermission(permission) || player.hasPermission("cornetajbl.admin")) {
            return true;
        }
        player.sendMessage(plugin.prefix().append(TextUtil.color("&cNo tienes permiso para usar ese comando (&7" + permission + "&c).")));
        return false;
    }

    private void handleAdmin(CommandSender sender, String[] args) {
        if (!sender.hasPermission("cornetajbl.admin")) {
            sender.sendMessage(plugin.prefix().append(TextUtil.color("&cNo tienes permiso para eso (&7cornetajbl.admin&c).")));
            return;
        }
        if (args.length < 2) {
            sender.sendMessage(TextUtil.color("&eUso: &f/corneta admin <dar|reload|oauth>"));
            return;
        }
        switch (args[1].toLowerCase()) {
            case "reload" -> {
                plugin.reloadAll();
                sender.sendMessage(plugin.prefix().append(TextUtil.color("&aConfiguración, crafteos y servidores de CornetaJBL recargados.")));
            }
            case "oauth" -> {
                String token = plugin.getYoutubeService().getCurrentOauthRefreshToken();
                if (token != null && !token.isBlank()) {
                    sender.sendMessage(plugin.prefix().append(TextUtil.color("&aYa hay un refresh_token activo. Cópialo en &fconfig.yml &a(youtube.oauth-refresh-token):")));
                    sender.sendMessage(TextUtil.color("&e" + token));
                } else {
                    plugin.getYoutubeService().startInteractiveOauth();
                    sender.sendMessage(plugin.prefix().append(TextUtil.color(
                            "&eOAuth2 de YouTube iniciado. Mira la &fconsola del servidor&e para autorizar el código."
                    )));
                    sender.sendMessage(plugin.prefix().append(TextUtil.color(
                            "&cUsa una cuenta secundaria de Google, NO tu cuenta principal. Luego ejecuta &f/corneta admin oauth &epara copiar tu token."
                    )));
                }
            }
            case "dar" -> {
                if (args.length < 3) {
                    sender.sendMessage(TextUtil.color("&eUso: &f/corneta admin dar <disco|bluetooth|jbl> [jugador]"));
                    return;
                }
                Player target = args.length >= 4 ? Bukkit.getPlayer(args[3]) : (sender instanceof Player p ? p : null);
                if (target == null) {
                    sender.sendMessage(plugin.prefix().append(TextUtil.color("&cJugador no conectado.")));
                    return;
                }
                ItemStack item = switch (args[2].toLowerCase()) {
                    case "disco" -> plugin.getItemFactory().createBlankDisc(1);
                    case "bluetooth" -> plugin.getItemFactory().createBluetoothSpeaker();
                    case "jbl" -> plugin.getItemFactory().createFixedJblItem();
                    default -> null;
                };
                if (item == null) {
                    sender.sendMessage(TextUtil.color("&cElige: disco, bluetooth o jbl."));
                    return;
                }
                target.getInventory().addItem(item);
                sender.sendMessage(plugin.prefix().append(TextUtil.color("&aEntregado &e" + args[2] + " &aa &f" + target.getName() + "&a.")));
            }
            default -> sender.sendMessage(TextUtil.color("&eUso: &f/corneta admin <dar|reload|oauth>"));
        }
    }

    private void handleVolume(Player player, String[] args) {
        if (args.length < 2) {
            player.sendMessage(plugin.prefix().append(TextUtil.color("&eUso: &f/corneta volumen <0-100> &7(0 = silencio)")));
            return;
        }
        double vol;
        try {
            double parsed = Double.parseDouble(args[1].replace("%", ""));
            vol = VolumeMath.clamp(parsed / 100.0);
        } catch (NumberFormatException e) {
            player.sendMessage(plugin.prefix().append(TextUtil.color("&cEscribe un número entre &e0 &cy &e100&c.")));
            return;
        }

        // Prioridad: Corneta JBL Fija que el jugador esté mirando (hasta 6 bloques), si no su Cornetica Bluetooth
        Block target = player.getTargetBlockExact(6);
        if (target != null && plugin.getFixedSpeakerManager().isFixedSpeaker(BlockKey.of(target))) {
            BlockKey key = BlockKey.of(target);
            FixedSpeakerData data = plugin.getFixedSpeakerManager().get(key);
            data.setVolume(vol);
            plugin.getFixedSpeakerManager().save();
            PlaybackSession session = plugin.getVoiceBridge().getFixedSession(key);
            if (session != null) session.setVolume(vol);
            sendVolumeConfirmation(player, "Corneta JBL Fija", vol);
            return;
        }

        int btSlot = findAnyBluetoothSlot(player);
        if (btSlot >= 0) {
            ItemStack bt = player.getInventory().getItem(btSlot);
            if (bt != null) {
                plugin.getItemFactory().setSpeakerVolume(bt, vol);
                player.getInventory().setItem(btSlot, bt);
                String uid = plugin.getItemFactory().getBluetoothUid(bt);
                PlaybackSession session = plugin.getVoiceBridge().getPortableSession(player.getUniqueId());
                if (session != null && uid.equals(session.getBluetoothUid())) {
                    session.setVolume(vol);
                }
                sendVolumeConfirmation(player, "Cornetica Bluetooth", vol);
                return;
            }
        }

        player.sendMessage(plugin.prefix().append(TextUtil.color("&cMira una &cCorneta JBL Fija &co lleva una &bCornetica Bluetooth &cpara cambiar su volumen.")));
    }

    private void sendVolumeConfirmation(Player player, String label, double vol) {
        int pct = VolumeMath.toPercent(vol);
        String db = VolumeMath.toDecibelsLabel(vol, plugin);
        String state = pct == 0 ? "&c🔇 Silenciado (0%)" : "&a" + pct + "% &8(" + db + ")";
        player.sendMessage(plugin.prefix().append(TextUtil.color(
                "&fVolumen de &e" + label + "&f: " + state + " &8[" + VolumeMath.volumeBar(vol, 10) + "&8]"
        )));
        player.playSound(player.getLocation(), Sound.UI_BUTTON_CLICK, 0.6f, pct == 0 ? 0.6f : (float) (0.7 + vol * 0.7));
    }

    private void handleSpotify(Player player, String[] args) {
        var mgr = plugin.getPlayerSpotifyManager();
        var bridge = plugin.getUneflixBridgeServer();
        var mirror = plugin.getSpotifyMirrorService();
        String sub = args.length >= 2 ? args[1].toLowerCase() : "estado";

        switch (sub) {
            case "estado" -> {
                PlayerLink link = mgr.get(player.getUniqueId());
                String devName = link != null ? link.getDeviceName() : mgr.getDefaultNameFor(player.getUniqueId());
                String linkedSummary = link != null ? link.getLinkedSummary() : "Ninguna";
                boolean hasSpeaker = link != null && link.hasSpeakerLinked();
                boolean hasMirror = link != null && link.hasMirrorCredentials();
                boolean mirrorOn = link != null && link.isMirrorEnabled();
                boolean hasDefaultClient = !mirror.getServerDefaultClientId().isBlank();
                PlaybackSession activeSession = null;
                if (link != null && link.hasSpeakerLinked()) {
                    activeSession = link.getMode() == LinkMode.FIXED
                            ? plugin.getVoiceBridge().getFixedSession(link.getFixedKey())
                            : plugin.getVoiceBridge().getPortableSession(player.getUniqueId());
                }
                boolean liveNow = activeSession != null && activeSession.isRunning() && activeSession.isLiveAudio();

                player.sendMessage(TextUtil.color("&a&l━━━ Tu Spotify • " + devName + " ━━━"));
                player.sendMessage(TextUtil.color("&7• Corneta: " + (hasSpeaker ? "&f" + linkedSummary : "&eSin vincular")));
                player.sendMessage(TextUtil.color("&7• Audio real (DJ): " + (liveNow
                        ? "&aActivo en vivo (Simple Voice Chat)"
                        : (bridge.isRunning() ? "&7En espera (abre CornetaSpotify.exe)" : "&8Desactivado"))));
                player.sendMessage(TextUtil.color("&7• Modo Espejo web: " + (hasMirror
                        ? (mirrorOn ? "&aConectado &8(" + link.getSpotifyAccountName() + ")" : "&eEn pausa &8(" + link.getSpotifyAccountName() + ")")
                        : "&7Opcional")));

                // Botones clicables para que el jugador casi no escriba nada
                var actions = TextUtil.color("");
                if (!hasSpeaker) {
                    actions = actions.append(TextUtil.color("&e&l[Vincular corneta] ")
                            .clickEvent(ClickEvent.runCommand("/corneta spotify vincular"))
                            .hoverEvent(HoverEvent.showText(TextUtil.color("&7Mira tu JBL Fija o lleva tu Bluetooth"))));
                } else {
                    actions = actions.append(TextUtil.color("&7[Desvincular] ")
                            .clickEvent(ClickEvent.runCommand("/corneta spotify desvincular"))
                            .hoverEvent(HoverEvent.showText(TextUtil.color("&7Quita el vínculo de tu corneta"))));
                }

                if (!hasMirror) {
                    if (hasDefaultClient || (link != null && !link.getClientId().isBlank())) {
                        actions = actions.append(TextUtil.color("&a&l[Conectar Spotify] ")
                                .clickEvent(ClickEvent.runCommand("/corneta spotify conectar"))
                                .hoverEvent(HoverEvent.showText(TextUtil.color("&aInicia sesión en 1 clic"))));
                    } else {
                        actions = actions.append(TextUtil.color("&a&l[Conectar Spotify] ")
                                .clickEvent(ClickEvent.suggestCommand("/corneta spotify conectar "))
                                .hoverEvent(HoverEvent.showText(TextUtil.color("&7Escribe tu Client ID de Spotify"))));
                    }
                } else {
                    actions = actions.append(TextUtil.color(mirrorOn ? "&e&l[Pausar Espejo] " : "&a&l[Activar Espejo] ")
                            .clickEvent(ClickEvent.runCommand("/corneta spotify espejo " + (mirrorOn ? "off" : "on")))
                            .hoverEvent(HoverEvent.showText(TextUtil.color("&7Activa o pausa la sincronización"))));
                    actions = actions.append(TextUtil.color("&c[Desconectar] ")
                            .clickEvent(ClickEvent.runCommand("/corneta spotify desconectar"))
                            .hoverEvent(HoverEvent.showText(TextUtil.color("&7Borra tu sesión de Spotify"))));
                }

                if (bridge.isRunning()) {
                    actions = actions.append(TextUtil.color("&b&l[Mi Token (CornetaSpotify.exe)]")
                            .clickEvent(ClickEvent.runCommand("/corneta spotify token"))
                            .hoverEvent(HoverEvent.showText(TextUtil.color("&7Auto-vincula tu corneta y copia tu token para CornetaSpotify.exe"))));
                }
                player.sendMessage(actions);
            }
            case "vincular" -> {
                Block target = player.getTargetBlockExact(6);
                if (target != null && plugin.getFixedSpeakerManager().isFixedSpeaker(BlockKey.of(target))) {
                    BlockKey key = BlockKey.of(target);
                    FixedSpeakerData data = plugin.getFixedSpeakerManager().get(key);
                    boolean isOwner = data.getOwnerUuid() != null && data.getOwnerUuid().equals(player.getUniqueId());
                    if (!isOwner && !player.hasPermission("cornetajbl.admin")) {
                        player.sendMessage(plugin.prefix().append(TextUtil.color("&cEsa Corneta JBL Fija pertenece a otro jugador.")));
                        return;
                    }
                    mgr.linkFixed(player.getUniqueId(), player.getName(), key);
                    PlayerLink link = mgr.get(player.getUniqueId());
                    player.playSound(player.getLocation(), Sound.ENTITY_EXPERIENCE_ORB_PICKUP, 0.8f, 1.3f);
                    player.sendMessage(plugin.prefix().append(TextUtil.color(
                            "&a✔ Corneta JBL Fija vinculada como &f" + link.getDeviceName() + "&a."
                    )));
                    return;
                }
                if (findAnyBluetooth(player) != null) {
                    mgr.linkBluetooth(player.getUniqueId(), player.getName());
                    PlayerLink link = mgr.get(player.getUniqueId());
                    player.playSound(player.getLocation(), Sound.ENTITY_EXPERIENCE_ORB_PICKUP, 0.8f, 1.3f);
                    player.sendMessage(plugin.prefix().append(TextUtil.color(
                            "&a✔ Cornetica Bluetooth vinculada como &f" + link.getDeviceName() + "&a."
                    )));
                    return;
                }
                player.sendMessage(plugin.prefix().append(TextUtil.color("&cMira tu Corneta JBL Fija o lleva una Cornetica Bluetooth para vincularla.")));
            }
            case "desvincular" -> {
                if (mgr.unlinkSpeaker(player.getUniqueId())) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&eListo, desvinculaste tu corneta de Spotify.")));
                } else {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&7No tenías ninguna corneta vinculada.")));
                }
            }
            case "nombre" -> {
                if (args.length < 3) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&eUso: &f/corneta spotify nombre <texto>")));
                    return;
                }
                String customName = String.join(" ", Arrays.copyOfRange(args, 2, args.length)).trim();
                if (customName.length() > 36) customName = customName.substring(0, 36);
                PlayerLink link = mgr.getOrCreate(player.getUniqueId(), player.getName());
                link.setDeviceName(customName);
                mgr.save();
                player.sendMessage(plugin.prefix().append(TextUtil.color("&a✔ Tu corneta ahora se llama: &f" + customName)));
            }
            case "token" -> {
                String autoLinked = mirror.autoLinkIfNeeded(player);
                if (autoLinked != null) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&a✔ " + autoLinked)));
                }
                boolean regen = args.length >= 3 && args[2].equalsIgnoreCase("nuevo");
                String tok = mgr.ensureBridgeToken(player.getUniqueId(), player.getName(), regen);
                player.sendMessage(plugin.prefix().append(TextUtil.color(
                        regen ? "&aNuevo token generado (el anterior ya no sirve):" : "&aTu token personal:"
                )));
                player.sendMessage(TextUtil.color("&e" + tok + " &8(clic para copiar)")
                        .clickEvent(ClickEvent.copyToClipboard(tok))
                        .hoverEvent(HoverEvent.showText(TextUtil.color("&aClic para copiar tu token secreto"))));
                player.sendMessage(TextUtil.color("&7Solo copia el token y vuelve a &fCornetaSpotify.exe &7(se detecta y vincula solo, incluye DJ y modo navegador)."));
            }
            case "conectar" -> {
                if (!mirror.isMirrorFeatureEnabled()) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&cLa conexión con Spotify está desactivada en config.yml.")));
                    return;
                }
                String provided = args.length >= 3 ? args[2] : "";
                String clientId = mirror.resolveClientIdFor(player, provided);
                if (clientId.isBlank()) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&ePara conectar tu Spotify necesitas tu &fClient ID&e:")));
                    player.sendMessage(TextUtil.color("&71. Abre &b&ndeveloper.spotify.com/dashboard")
                            .clickEvent(ClickEvent.openUrl("https://developer.spotify.com/dashboard"))
                            .hoverEvent(HoverEvent.showText(TextUtil.color("&aAbrir Spotify Developer Dashboard"))));
                    player.sendMessage(TextUtil.color("&72. Redirect URI: &f" + mirror.getRedirectUri() + " &8(clic para copiar)")
                            .clickEvent(ClickEvent.copyToClipboard(mirror.getRedirectUri()))
                            .hoverEvent(HoverEvent.showText(TextUtil.color("&aCopiar Redirect URI"))));
                    player.sendMessage(TextUtil.color("&73. Luego ejecuta: &e/corneta spotify conectar <CLIENT_ID>"));
                    return;
                }

                // Auto-vincular corneta desde ya si el jugador tiene una en mano o la está mirando
                String autoLinked = mirror.autoLinkIfNeeded(player);
                if (autoLinked != null) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&a✔ " + autoLinked)));
                }

                PkceStartResult res = mirror.beginPkceAuth(player, clientId);
                player.sendMessage(TextUtil.color("&a&l━━━ Conecta tu Spotify ━━━"));
                player.sendMessage(TextUtil.color("&a&l[1. Clic aquí para aceptar en Spotify]")
                        .clickEvent(ClickEvent.openUrl(res.authUrl()))
                        .hoverEvent(HoverEvent.showText(TextUtil.color("&aAbrir página oficial de Spotify"))));

                if (res.autoCallback() && bridge.isRunning()) {
                    player.sendMessage(TextUtil.color("&7¡Y listo! Cuando aceptes en el navegador se conectará &aautomáticamente &7(no tienes que copiar nada)."));
                } else if (bridge.hasWebConnectPage()) {
                    String formUrl = bridge.getPublicUrl() + "/conectar?p=" + res.shortPin();
                    player.sendMessage(TextUtil.color("&b&l[2. Clic aquí para pegar el enlace largo]")
                            .clickEvent(ClickEvent.openUrl(formUrl))
                            .hoverEvent(HoverEvent.showText(TextUtil.color("&7Sin límite de caracteres del chat de Minecraft"))));
                    player.sendMessage(TextUtil.color("&7Tu código PIN es: &e&l" + res.shortPin() + " &8(si se borra en la página)"));
                } else {
                    player.sendMessage(TextUtil.color("&7Como el chat de Minecraft corta enlaces largos, pega tu URL por partes:"));
                    player.sendMessage(TextUtil.color("&e/corneta spotify codigo <primera_parte>")
                            .clickEvent(ClickEvent.suggestCommand("/corneta spotify codigo ")));
                    player.sendMessage(TextUtil.color("&7Y cuando termines pulsa &a/corneta spotify listo&7."));
                }
            }
            case "codigo" -> {
                if (args.length < 3) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&eUso: &f/corneta spotify codigo <parte_del_enlace_o_codigo>")));
                    return;
                }
                PendingPkce pending = mirror.getPendingForPlayer(player.getUniqueId());
                if (pending == null) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&cPrimero usa &e/corneta spotify conectar&c.")));
                    return;
                }
                String chunk = String.join(" ", Arrays.copyOfRange(args, 2, args.length)).trim();
                int totalLen = pending.appendChunk(chunk);

                // Si es un código corto completo o ya contiene &state=, intentar finalizar de inmediato
                if (chunk.contains("&state=") && totalLen > 120) {
                    finishCodeAttempt(player, pending);
                    return;
                }

                player.sendMessage(plugin.prefix().append(TextUtil.color(
                        "&aParte guardada (&e" + totalLen + " caracteres&a)."
                )));
                player.sendMessage(TextUtil.color("&e[Pegar siguiente parte] ")
                        .clickEvent(ClickEvent.suggestCommand("/corneta spotify codigo "))
                        .append(TextUtil.color("&a&l[Listo, conectar ahora]")
                                .clickEvent(ClickEvent.runCommand("/corneta spotify listo"))
                                .hoverEvent(HoverEvent.showText(TextUtil.color("&aFinalizar conexión con Spotify")))));
            }
            case "listo" -> {
                PendingPkce pending = mirror.getPendingForPlayer(player.getUniqueId());
                if (pending == null || pending.getBufferedText().isBlank()) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&cNo has pegado ningún enlace todavía. Usa &e/corneta spotify codigo <texto>&c.")));
                    return;
                }
                finishCodeAttempt(player, pending);
            }
            case "espejo" -> {
                PlayerLink link = mgr.get(player.getUniqueId());
                if (link == null || !link.hasMirrorCredentials()) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&cPrimero conecta tu Spotify con &e/corneta spotify conectar&c.")));
                    return;
                }
                if (args.length < 3 || (!args[2].equalsIgnoreCase("on") && !args[2].equalsIgnoreCase("off"))) {
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&eUso: &f/corneta spotify espejo <on|off>")));
                    return;
                }
                boolean next = args[2].equalsIgnoreCase("on");
                link.setMirrorEnabled(next);
                link.setLastTrackId(null);
                mgr.save();
                player.sendMessage(plugin.prefix().append(TextUtil.color(
                        next ? "&a✔ Spotify activado. Tu corneta seguirá lo que escuches."
                                : "&eSpotify en pausa. No cambiará tu corneta hasta que lo actives."
                )));
            }
            case "desconectar" -> {
                mgr.disconnectMirror(player.getUniqueId());
                player.sendMessage(plugin.prefix().append(TextUtil.color("&eTu Spotify fue desconectado y tus datos eliminados.")));
            }
            default -> player.sendMessage(plugin.prefix().append(TextUtil.color(
                    "&eUsa &f/corneta spotify &epara ver todos los botones clicables."
            )));
        }
    }

    private void finishCodeAttempt(Player player, PendingPkce pending) {
        String full = pending.getBufferedText();
        player.sendMessage(plugin.prefix().append(TextUtil.color("&eConectando con Spotify...")));
        plugin.getSpotifyMirrorService().finishPkceFromWeb(pending, full).whenComplete((accName, err) -> {
            if (err != null) {
                pending.clearBuffer();
                Bukkit.getScheduler().runTask(plugin, () -> {
                    Throwable cause = err.getCause() != null ? err.getCause() : err;
                    player.sendMessage(plugin.prefix().append(TextUtil.color("&cNo se pudo conectar: &7" + cause.getMessage())));
                    player.sendMessage(TextUtil.color("&7Prueba pegando el enlace de nuevo con &e/corneta spotify codigo <parte>&7."));
                });
            }
        });
    }

    private ItemStack findAnyBluetooth(Player player) {
        int slot = findAnyBluetoothSlot(player);
        return slot >= 0 ? player.getInventory().getItem(slot) : null;
    }

    private int findAnyBluetoothSlot(Player player) {
        int held = player.getInventory().getHeldItemSlot();
        ItemStack hand = player.getInventory().getItem(held);
        if (plugin.getItemFactory().isBluetoothSpeaker(hand)) return held;
        ItemStack[] contents = player.getInventory().getContents();
        for (int i = 0; i < contents.length; i++) {
            if (plugin.getItemFactory().isBluetoothSpeaker(contents[i])) return i;
        }
        return -1;
    }

    private void sendHelp(Player player) {
        player.sendMessage(TextUtil.color("&c&l=== CornetaJBL • UneflixCraft ==="));
        player.sendMessage(TextUtil.color("&e/corneta quemar <enlace o nombre> &7- Quema YouTube, SoundCloud o Spotify"));
        player.sendMessage(TextUtil.color("&e/corneta recetas &7- Ver los 3 crafteos"));
        player.sendMessage(TextUtil.color("&e/corneta menu &7- Abre el panel de tu Cornetica Bluetooth"));
        player.sendMessage(TextUtil.color("&e/corneta volumen <0-100> &7- Ajusta volumen (0 = silencio)"));
        player.sendMessage(TextUtil.color("&e/corneta parar &7- Apaga tu corneta o la JBL que mires"));
        player.sendMessage(TextUtil.color("&e/corneta spotify estado &7- Configura tu Spotify personal"));
        if (player.hasPermission("cornetajbl.admin")) {
            player.sendMessage(TextUtil.color("&c/corneta admin dar <disco|bluetooth|jbl> [jugador]"));
            player.sendMessage(TextUtil.color("&c/corneta admin reload &7| &c/corneta admin oauth"));
        }
    }

    @Override
    public List<String> onTabComplete(CommandSender sender, Command command, String alias, String[] args) {
        if (args.length == 1) {
            List<String> subs = new ArrayList<>();
            if (sender.hasPermission("cornetajbl.quemar") || sender.hasPermission("cornetajbl.admin")) subs.add("quemar");
            if (sender.hasPermission("cornetajbl.recetas") || sender.hasPermission("cornetajbl.admin")) subs.add("recetas");
            if (sender.hasPermission("cornetajbl.menu") || sender.hasPermission("cornetajbl.admin")) subs.add("menu");
            if (sender.hasPermission("cornetajbl.volumen") || sender.hasPermission("cornetajbl.admin")) subs.add("volumen");
            if (sender.hasPermission("cornetajbl.parar") || sender.hasPermission("cornetajbl.admin")) subs.add("parar");
            if (sender.hasPermission("cornetajbl.spotify") || sender.hasPermission("cornetajbl.admin")) subs.add("spotify");
            if (sender.hasPermission("cornetajbl.admin")) subs.add("admin");
            return subs.stream().filter(s -> s.startsWith(args[0].toLowerCase())).toList();
        }
        if (args.length == 2 && args[0].equalsIgnoreCase("volumen")) {
            return List.of("0", "5", "10", "25", "50", "75", "100")
                    .stream().filter(s -> s.startsWith(args[1])).toList();
        }
        if (args.length == 2 && args[0].equalsIgnoreCase("spotify")) {
            return List.of("estado", "vincular", "desvincular", "nombre", "token", "conectar", "codigo", "listo", "espejo", "desconectar")
                    .stream().filter(s -> s.startsWith(args[1].toLowerCase())).toList();
        }
        if (args.length == 3 && args[0].equalsIgnoreCase("spotify")) {
            if (args[1].equalsIgnoreCase("token")) return List.of("nuevo");
            if (args[1].equalsIgnoreCase("espejo")) return List.of("on", "off");
        }
        if (args.length == 2 && args[0].equalsIgnoreCase("admin") && sender.hasPermission("cornetajbl.admin")) {
            return List.of("dar", "reload", "oauth")
                    .stream().filter(s -> s.startsWith(args[1].toLowerCase())).toList();
        }
        if (args.length == 3 && args[0].equalsIgnoreCase("admin") && args[1].equalsIgnoreCase("dar")) {
            return List.of("disco", "bluetooth", "jbl")
                    .stream().filter(s -> s.startsWith(args[2].toLowerCase())).toList();
        }
        if (args.length == 4 && args[0].equalsIgnoreCase("admin") && args[1].equalsIgnoreCase("dar")) {
            return Bukkit.getOnlinePlayers().stream()
                    .map(Player::getName)
                    .filter(n -> n.toLowerCase().startsWith(args[3].toLowerCase()))
                    .toList();
        }
        return List.of();
    }
}
