package com.uneflixcraft.cornetajbl.audio;

import com.sedmelluq.discord.lavaplayer.format.StandardAudioDataFormats;
import com.sedmelluq.discord.lavaplayer.player.AudioLoadResultHandler;
import com.sedmelluq.discord.lavaplayer.player.AudioPlayer;
import com.sedmelluq.discord.lavaplayer.player.DefaultAudioPlayerManager;
import com.sedmelluq.discord.lavaplayer.source.http.HttpAudioSourceManager;
import com.sedmelluq.discord.lavaplayer.source.soundcloud.SoundCloudAudioSourceManager;
import com.sedmelluq.discord.lavaplayer.tools.FriendlyException;
import com.sedmelluq.discord.lavaplayer.track.AudioPlaylist;
import com.sedmelluq.discord.lavaplayer.track.AudioTrack;
import com.sedmelluq.discord.lavaplayer.track.AudioTrackInfo;
import com.uneflixcraft.cornetajbl.CornetaJblPlugin;
import com.uneflixcraft.cornetajbl.model.SongInfo;
import dev.lavalink.youtube.YoutubeAudioSourceManager;
import dev.lavalink.youtube.YoutubeSourceOptions;
import dev.lavalink.youtube.clients.AndroidVr;
import dev.lavalink.youtube.clients.ClientOptions;
import dev.lavalink.youtube.clients.MWeb;
import dev.lavalink.youtube.clients.Music;
import dev.lavalink.youtube.clients.Tv;
import dev.lavalink.youtube.clients.TvHtml5Simply;
import dev.lavalink.youtube.clients.Web;
import dev.lavalink.youtube.clients.WebEmbedded;

import java.util.concurrent.*;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

public class YouTubeAudioService {

    private static final Pattern YT_ID_PATTERN = Pattern.compile(
            "(?:youtube\\.com/(?:watch\\?.*v=|shorts/|embed/|live/)|youtu\\.be/|music\\.youtube\\.com/watch\\?.*v=)([A-Za-z0-9_-]{11})"
    );
    private static final Pattern RAW_ID_PATTERN = Pattern.compile("^[A-Za-z0-9_-]{11}$");

    private final CornetaJblPlugin plugin;
    private final ExecutorService executor;
    private final SpotifyMetadataResolver spotifyResolver;
    private DefaultAudioPlayerManager playerManager;
    private YoutubeAudioSourceManager ytSourceManager;
    private String lastConfigSignature = "";

    public YouTubeAudioService(CornetaJblPlugin plugin) {
        this.plugin = plugin;
        this.executor = Executors.newCachedThreadPool(r -> {
            Thread t = new Thread(r, "CornetaJBL-Audio");
            t.setDaemon(true);
            return t;
        });
        this.spotifyResolver = new SpotifyMetadataResolver(this.executor);
        initPlayerManager();
    }

    private String computeConfigSignature() {
        return String.join("|",
                plugin.getConfig().getString("youtube.cipher-url", ""),
                plugin.getConfig().getString("youtube.cipher-password", ""),
                plugin.getConfig().getString("youtube.po-token", ""),
                plugin.getConfig().getString("youtube.visitor-data", ""),
                String.valueOf(plugin.getConfig().getBoolean("youtube.oauth-habilitado", false)),
                plugin.getConfig().getString("youtube.oauth-refresh-token", "")
        );
    }

    public synchronized void reloadIfConfigChanged() {
        if (!computeConfigSignature().equals(this.lastConfigSignature)) {
            initPlayerManager();
        }
    }

    public synchronized void initPlayerManager() {
        if (this.playerManager != null) {
            try { this.playerManager.shutdown(); } catch (Exception ignored) {}
        }
        this.lastConfigSignature = computeConfigSignature();

        DefaultAudioPlayerManager pm = new DefaultAudioPlayerManager();
        pm.getConfiguration().setOutputFormat(StandardAudioDataFormats.DISCORD_PCM_S16_LE);
        pm.setFrameBufferDuration(1000);

        YoutubeSourceOptions options = new YoutubeSourceOptions()
                .setAllowSearch(true)
                .setAllowDirectVideoIds(true)
                .setAllowDirectPlaylistIds(false);

        String cipherUrl = plugin.getConfig().getString("youtube.cipher-url", "https://cipher.kikkia.dev/");
        String cipherPass = plugin.getConfig().getString("youtube.cipher-password", "");
        if (cipherUrl != null && !cipherUrl.isBlank()) {
            options.setRemoteCipher(cipherUrl.trim(), cipherPass != null ? cipherPass : "", "CornetaJBL/2.1");
        }

        // PO Token opcional si el admin lo configura
        String poToken = plugin.getConfig().getString("youtube.po-token", "");
        String visitorData = plugin.getConfig().getString("youtube.visitor-data", "");
        if (poToken != null && !poToken.isBlank() && visitorData != null && !visitorData.isBlank()) {
            Web.setPoTokenAndVisitorData(poToken.trim(), visitorData.trim());
            WebEmbedded.setPoTokenAndVisitorData(poToken.trim(), visitorData.trim());
            plugin.getLogger().info("PO Token + Visitor Data configurados para YouTube Web/WebEmbedded.");
        }

        ClientOptions searchOnly = ClientOptions.DEFAULT.copy();
        searchOnly.setPlayback(false);

        // Priorizar Tv, TvHtml5Simply y WebEmbedded que resisten mejor IPs de datacenter (MCServerHost)
        YoutubeAudioSourceManager ytSource = new YoutubeAudioSourceManager(
                options,
                new Tv(),
                new TvHtml5Simply(),
                new WebEmbedded(),
                new AndroidVr(),
                new MWeb(),
                new Music(searchOnly),
                new Web()
        );

        // OAuth2 de YouTube (opcional con cuenta secundaria)
        boolean oauthEnabled = plugin.getConfig().getBoolean("youtube.oauth-habilitado", false);
        String refreshToken = plugin.getConfig().getString("youtube.oauth-refresh-token", "");
        if (oauthEnabled) {
            if (refreshToken != null && !refreshToken.isBlank()) {
                ytSource.useOauth2(refreshToken.trim(), true);
                plugin.getLogger().info("YouTube OAuth2 activado usando refresh_token guardado en config.yml.");
            } else {
                ytSource.useOauth2(null, false);
                plugin.getLogger().info("YouTube OAuth2 iniciado: revisa la consola para autorizar el código en google.com/device.");
            }
        }

        pm.registerSourceManager(ytSource);
        // SoundCloud + HTTP directo: NO bloquean IPs de datacenter (MCServerHost/OVH)
        pm.registerSourceManager(SoundCloudAudioSourceManager.createDefault());
        pm.registerSourceManager(new HttpAudioSourceManager());

        this.ytSourceManager = ytSource;
        this.playerManager = pm;
    }

    public synchronized void startInteractiveOauth() {
        if (ytSourceManager == null) {
            initPlayerManager();
        }
        String existing = ytSourceManager.getOauth2RefreshToken();
        if (existing != null && !existing.isBlank()) {
            plugin.getLogger().info("Ya existe un refresh_token activo: " + existing);
            return;
        }
        ytSourceManager.useOauth2(null, false);
    }

    public String getCurrentOauthRefreshToken() {
        if (ytSourceManager == null) return null;
        return ytSourceManager.getOauth2RefreshToken();
    }

    public AudioPlayer createLavaPlayer() {
        return playerManager.createPlayer();
    }

    public CompletableFuture<SongInfo> searchForBurn(String rawQuery, String burnerName) {
        long maxDurationMs = Math.max(1L, plugin.getConfig().getLong("youtube.max-duracion-minutos", 20L)) * 60_000L;
        long timeoutSec = Math.max(5L, plugin.getConfig().getLong("youtube.timeout-busqueda-segundos", 15L));

        // Si el jugador pegó un enlace o URI de Spotify, resolvemos título/artista públicamente sin API key
        if (SpotifyMetadataResolver.isSpotifyInput(rawQuery)) {
            return spotifyResolver.resolve(rawQuery).thenCompose(info -> {
                String searchQuery = info.buildSearchQuery();
                plugin.getLogger().info("Enlace de Spotify resuelto: '" + searchQuery + "' (" + info.trackId() + ")");
                String identifier = normalizeBurnIdentifier(searchQuery);
                return loadWithSoundCloudFallback(identifier, burnerName, maxDurationMs, timeoutSec)
                        .handle((song, err) -> {
                            if (err == null && song != null) {
                                return CompletableFuture.completedFuture(song);
                            }
                            if (!searchQuery.equals(info.title()) && !info.title().isBlank()) {
                                return loadWithSoundCloudFallback(normalizeBurnIdentifier(info.title()), burnerName, maxDurationMs, timeoutSec);
                            }
                            CompletableFuture<SongInfo> failed = new CompletableFuture<>();
                            failed.completeExceptionally(err);
                            return failed;
                        })
                        .thenCompose(cf -> cf);
            });
        }

        String identifier = normalizeBurnIdentifier(rawQuery);
        return loadWithSoundCloudFallback(identifier, burnerName, maxDurationMs, timeoutSec);
    }

    private CompletableFuture<SongInfo> loadWithSoundCloudFallback(String identifier, String burnerName, long maxDurationMs, long timeoutSec) {
        CompletableFuture<SongInfo> primary = loadSongInfo(identifier, burnerName, maxDurationMs, timeoutSec);

        // Si el usuario buscó por texto en YouTube y YouTube falló por login/bloqueo, intentar SoundCloud automáticamente
        boolean allowScFallback = plugin.getConfig().getBoolean("youtube.fallback-soundcloud", true);
        if (allowScFallback && identifier.startsWith("ytsearch:")) {
            String plainQuery = identifier.substring("ytsearch:".length()).trim();
            return primary.handle((song, err) -> {
                if (err == null && song != null) {
                    return CompletableFuture.completedFuture(song);
                }
                plugin.getLogger().info("Búsqueda en YouTube falló para '" + plainQuery + "', intentando SoundCloud...");
                return loadSongInfo("scsearch:" + plainQuery, burnerName, maxDurationMs, timeoutSec);
            }).thenCompose(cf -> cf);
        }

        return primary;
    }

    private CompletableFuture<SongInfo> loadSongInfo(String identifier, String burnerName, long maxDurationMs, long timeoutSec) {
        CompletableFuture<SongInfo> future = new CompletableFuture<>();
        executor.submit(() -> playerManager.loadItem(identifier, new AudioLoadResultHandler() {
            @Override
            public void trackLoaded(AudioTrack track) {
                handleCandidate(track, burnerName, maxDurationMs, future);
            }

            @Override
            public void playlistLoaded(AudioPlaylist playlist) {
                if (playlist.getTracks().isEmpty()) {
                    future.completeExceptionally(new IllegalStateException("No se encontró ninguna canción con esa búsqueda."));
                    return;
                }
                for (AudioTrack track : playlist.getTracks()) {
                    AudioTrackInfo info = track.getInfo();
                    if (!info.isStream && info.length > 0 && info.length <= maxDurationMs) {
                        future.complete(toSongInfo(info, burnerName));
                        return;
                    }
                }
                future.completeExceptionally(new IllegalStateException(
                        "No se encontró una canción válida menor a " + (maxDurationMs / 60_000L) + " minutos."
                ));
            }

            @Override
            public void noMatches() {
                future.completeExceptionally(new IllegalStateException("No apareció nada con ese nombre o enlace."));
            }

            @Override
            public void loadFailed(FriendlyException exception) {
                future.completeExceptionally(new IllegalStateException("Falló la búsqueda: " + exception.getMessage()));
            }
        }));
        return future.orTimeout(timeoutSec, TimeUnit.SECONDS);
    }

    public CompletableFuture<AudioTrack> loadPlayableTrack(SongInfo song) {
        long timeoutSec = Math.max(5L, plugin.getConfig().getLong("youtube.timeout-busqueda-segundos", 15L));
        boolean allowScFallback = plugin.getConfig().getBoolean("youtube.fallback-soundcloud", true);

        CompletableFuture<AudioTrack> primary = loadTrackByIdentifier(song.videoId(), timeoutSec);

        // Si ya es URL de SoundCloud / HTTP directo o el fallback está desactivado, devolver directo
        if (song.isDirectUrl() || !allowScFallback) {
            return primary;
        }

        // Si YouTube falla (ej. "This video requires login" por IP de MCServerHost), buscar automáticamente en SoundCloud
        return primary.handle((track, err) -> {
            if (err == null && track != null) {
                return CompletableFuture.completedFuture(track);
            }
            String cleanTitle = stripYouTubeNoise(song.title());
            String cleanAuthor = stripYouTubeNoise(song.author());
            String queryWithAuthor = cleanAuthor.isBlank() || cleanTitle.toLowerCase().contains(cleanAuthor.toLowerCase())
                    ? cleanTitle
                    : cleanTitle + " " + cleanAuthor;

            plugin.getLogger().info("YouTube bloqueó reproducción de " + song.videoId()
                    + " (IP de hosting). Buscando respaldo en SoundCloud: " + queryWithAuthor);

            return loadTrackByIdentifier("scsearch:" + queryWithAuthor, timeoutSec)
                    .handle((scTrack, scErr) -> {
                        if (scErr == null && scTrack != null) {
                            return CompletableFuture.completedFuture(scTrack);
                        }
                        if (!queryWithAuthor.equals(cleanTitle) && !cleanTitle.isBlank()) {
                            return loadTrackByIdentifier("scsearch:" + cleanTitle, timeoutSec);
                        }
                        CompletableFuture<AudioTrack> failed = new CompletableFuture<>();
                        failed.completeExceptionally(err != null ? err : scErr);
                        return failed;
                    })
                    .thenCompose(cf -> cf);
        }).thenCompose(cf -> cf);
    }

    private CompletableFuture<AudioTrack> loadTrackByIdentifier(String identifier, long timeoutSec) {
        CompletableFuture<AudioTrack> future = new CompletableFuture<>();
        executor.submit(() -> playerManager.loadItem(identifier, new AudioLoadResultHandler() {
            @Override
            public void trackLoaded(AudioTrack track) {
                future.complete(track);
            }

            @Override
            public void playlistLoaded(AudioPlaylist playlist) {
                for (AudioTrack t : playlist.getTracks()) {
                    if (!t.getInfo().isStream) {
                        future.complete(t);
                        return;
                    }
                }
                future.completeExceptionally(new IllegalStateException("No se pudo cargar el stream de audio."));
            }

            @Override
            public void noMatches() {
                future.completeExceptionally(new IllegalStateException("No se encontró audio disponible para " + identifier));
            }

            @Override
            public void loadFailed(FriendlyException exception) {
                future.completeExceptionally(exception);
            }
        }));
        return future.orTimeout(timeoutSec, TimeUnit.SECONDS);
    }

    private void handleCandidate(AudioTrack track, String burnerName, long maxDurationMs, CompletableFuture<SongInfo> future) {
        AudioTrackInfo info = track.getInfo();
        if (info.isStream) {
            future.completeExceptionally(new IllegalStateException("No se pueden quemar transmisiones en vivo (solo canciones)."));
            return;
        }
        if (info.length > maxDurationMs) {
            future.completeExceptionally(new IllegalStateException(
                    "Ese tema dura demasiado (" + (info.length / 60_000L) + " min). Máximo permitido: " + (maxDurationMs / 60_000L) + " min."
            ));
            return;
        }
        future.complete(toSongInfo(info, burnerName));
    }

    private SongInfo toSongInfo(AudioTrackInfo info, String burnerName) {
        // Para YouTube guardamos el videoId (11 chars); para SoundCloud / HTTP guardamos la URI completa
        String id = info.identifier;
        if (id == null || !RAW_ID_PATTERN.matcher(id).matches()) {
            if (info.uri != null && !info.uri.isBlank()) {
                id = info.uri;
            }
        }
        return new SongInfo(
                id != null ? id : "",
                clean(info.title, "Sin título"),
                clean(info.author, "Desconocido"),
                info.length,
                burnerName
        );
    }

    private String normalizeBurnIdentifier(String raw) {
        String trimmed = raw.trim();
        String lower = trimmed.toLowerCase();

        // Prefijo explícito SoundCloud: /quemar sc:rawayana high
        if (lower.startsWith("sc:")) {
            return "scsearch:" + trimmed.substring(3).trim();
        }
        if (lower.startsWith("yt:")) {
            return "ytsearch:" + trimmed.substring(3).trim();
        }

        // Enlace de YouTube
        Matcher m = YT_ID_PATTERN.matcher(trimmed);
        if (m.find()) {
            return m.group(1);
        }
        if (RAW_ID_PATTERN.matcher(trimmed).matches()) {
            return trimmed;
        }

        // Enlace de SoundCloud o URL directa MP3/OGG/WAV
        if (lower.startsWith("http://") || lower.startsWith("https://")) {
            return trimmed;
        }

        // Búsqueda por nombre según config.yml
        String defaultSource = plugin.getConfig().getString("youtube.fuente-busqueda-defecto", "youtube");
        if ("soundcloud".equalsIgnoreCase(defaultSource)) {
            return "scsearch:" + trimmed;
        }
        return "ytsearch:" + trimmed;
    }

    private String stripYouTubeNoise(String text) {
        if (text == null) return "";
        return text
                .replaceAll("(?i)\\((official|oficial|video|audio|lyric|lyrics|visualizer|hd|4k|hq|music video)[^)]*\\)", "")
                .replaceAll("(?i)\\[(official|oficial|video|audio|lyric|lyrics|visualizer|hd|4k|hq|music video)[^\\]]*\\]", "")
                .replaceAll("(?i)\\b-\\s*topic\\b", "")
                .replaceAll("\\s{2,}", " ")
                .trim();
    }

    private String clean(String value, String fallback) {
        if (value == null || value.isBlank()) return fallback;
        return value.replaceAll("[\\r\\n]+", " ").trim();
    }

    public void shutdown() {
        if (playerManager != null) {
            try { playerManager.shutdown(); } catch (Exception ignored) {}
        }
        executor.shutdownNow();
    }
}
