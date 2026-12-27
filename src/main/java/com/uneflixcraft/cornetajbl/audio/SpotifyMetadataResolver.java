package com.uneflixcraft.cornetajbl.audio;

import com.google.gson.JsonObject;
import com.google.gson.JsonParser;

import java.net.URI;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutorService;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Resuelve metadatos públicos de enlaces de Spotify (sin API key ni cuenta)
 * usando las meta-etiquetas públicas de open.spotify.com y su oEmbed oficial.
 */
public final class SpotifyMetadataResolver {

    public record SpotifyTrackInfo(String trackId, String title, String artist) {
        public String buildSearchQuery() {
            if (artist != null && !artist.isBlank()
                    && !title.toLowerCase().contains(artist.toLowerCase())) {
                return artist + " - " + title;
            }
            return title;
        }
    }

    private static final Pattern TRACK_URL_PATTERN = Pattern.compile(
            "(?:open\\.spotify\\.com/(?:intl-[a-z-]+/)?(?:embed/)?track/|spotify:track:)([A-Za-z0-9]{22})"
    );
    private static final Pattern SHORT_LINK_PATTERN = Pattern.compile(
            "^https?://(?:spotify\\.link|spoti\\.fi)/[A-Za-z0-9_-]+"
    );
    private static final Pattern NON_TRACK_SPOTIFY_PATTERN = Pattern.compile(
            "(?:open\\.spotify\\.com/(?:intl-[a-z-]+/)?(?:embed/)?(playlist|album|artist|show|episode)/|spotify:(playlist|album|artist|show|episode):)"
    );

    private static final Pattern OG_TITLE_PATTERN = Pattern.compile(
            "<meta[^>]+property=[\"']og:title[\"'][^>]+content=[\"']([^\"']+)[\"']",
            Pattern.CASE_INSENSITIVE
    );
    private static final Pattern MUSICIAN_PATTERN = Pattern.compile(
            "<meta[^>]+name=[\"']music:musician_description[\"'][^>]+content=[\"']([^\"']+)[\"']",
            Pattern.CASE_INSENSITIVE
    );
    private static final Pattern OG_DESC_PATTERN = Pattern.compile(
            "<meta[^>]+property=[\"']og:description[\"'][^>]+content=[\"']([^\"']+)[\"']",
            Pattern.CASE_INSENSITIVE
    );

    private static final String USER_AGENT = "Mozilla/5.0 (compatible; CornetaJBL/2.2)";

    private final HttpClient httpClient;
    private final ExecutorService executor;

    public SpotifyMetadataResolver(ExecutorService executor) {
        this.executor = executor;
        this.httpClient = HttpClient.newBuilder()
                .followRedirects(HttpClient.Redirect.NORMAL)
                .connectTimeout(Duration.ofSeconds(6))
                .build();
    }

    public static boolean isSpotifyInput(String raw) {
        if (raw == null) return false;
        String t = raw.trim();
        return TRACK_URL_PATTERN.matcher(t).find()
                || SHORT_LINK_PATTERN.matcher(t).find()
                || NON_TRACK_SPOTIFY_PATTERN.matcher(t).find();
    }

    public static boolean isNonTrackSpotifyUrl(String raw) {
        if (raw == null) return false;
        String t = raw.trim();
        return !TRACK_URL_PATTERN.matcher(t).find() && NON_TRACK_SPOTIFY_PATTERN.matcher(t).find();
    }

    public static String extractTrackId(String raw) {
        if (raw == null) return null;
        Matcher m = TRACK_URL_PATTERN.matcher(raw.trim());
        return m.find() ? m.group(1) : null;
    }

    public CompletableFuture<SpotifyTrackInfo> resolve(String rawInput) {
        return CompletableFuture.supplyAsync(() -> {
            String input = rawInput.trim();
            if (isNonTrackSpotifyUrl(input)) {
                throw new IllegalStateException("Por ahora pega el enlace de una canción individual de Spotify (open.spotify.com/track/...), no de una playlist o álbum.");
            }

            String trackId = extractTrackId(input);
            if (trackId == null && SHORT_LINK_PATTERN.matcher(input).find()) {
                trackId = resolveShortLinkTrackId(input);
            }
            if (trackId == null) {
                throw new IllegalStateException("No se pudo leer el ID de la canción de Spotify.");
            }

            String trackUrl = "https://open.spotify.com/track/" + trackId;

            // 1. Intentar página pública para obtener título + artista exacto
            SpotifyTrackInfo fromPage = fetchFromTrackPage(trackId, trackUrl);
            if (fromPage != null && !fromPage.title().isBlank()) {
                return fromPage;
            }

            // 2. Respaldo: endpoint oEmbed público oficial de Spotify
            SpotifyTrackInfo fromOembed = fetchFromOembed(trackId, trackUrl);
            if (fromOembed != null && !fromOembed.title().isBlank()) {
                return fromOembed;
            }

            throw new IllegalStateException("Spotify no devolvió los datos de esa canción. Prueba con el nombre o enlace de YouTube/SoundCloud.");
        }, executor);
    }

    private String resolveShortLinkTrackId(String shortUrl) {
        try {
            HttpRequest req = HttpRequest.newBuilder(URI.create(shortUrl))
                    .header("User-Agent", USER_AGENT)
                    .timeout(Duration.ofSeconds(6))
                    .GET()
                    .build();
            HttpResponse<Void> resp = httpClient.send(req, HttpResponse.BodyHandlers.discarding());
            return extractTrackId(resp.uri().toString());
        } catch (Exception ignored) {
            return null;
        }
    }

    private SpotifyTrackInfo fetchFromTrackPage(String trackId, String trackUrl) {
        try {
            HttpRequest req = HttpRequest.newBuilder(URI.create(trackUrl))
                    .header("User-Agent", USER_AGENT)
                    .header("Accept-Language", "en-US,en;q=0.9,es;q=0.8")
                    .timeout(Duration.ofSeconds(8))
                    .GET()
                    .build();
            HttpResponse<String> resp = httpClient.send(req, HttpResponse.BodyHandlers.ofString(StandardCharsets.UTF_8));
            if (resp.statusCode() < 200 || resp.statusCode() >= 300) return null;

            String html = resp.body();
            String title = firstMatch(OG_TITLE_PATTERN, html);
            String artist = firstMatch(MUSICIAN_PATTERN, html);
            if (artist == null || artist.isBlank()) {
                String desc = firstMatch(OG_DESC_PATTERN, html);
                if (desc != null && desc.contains("·")) {
                    artist = desc.split("·", 2)[0].trim();
                }
            }
            if (title == null || title.isBlank()) return null;
            return new SpotifyTrackInfo(trackId, unescapeHtml(title), artist != null ? unescapeHtml(artist) : "");
        } catch (Exception ignored) {
            return null;
        }
    }

    private SpotifyTrackInfo fetchFromOembed(String trackId, String trackUrl) {
        try {
            String encoded = URLEncoder.encode(trackUrl, StandardCharsets.UTF_8);
            HttpRequest req = HttpRequest.newBuilder(URI.create("https://open.spotify.com/oembed?url=" + encoded))
                    .header("User-Agent", USER_AGENT)
                    .timeout(Duration.ofSeconds(6))
                    .GET()
                    .build();
            HttpResponse<String> resp = httpClient.send(req, HttpResponse.BodyHandlers.ofString(StandardCharsets.UTF_8));
            if (resp.statusCode() < 200 || resp.statusCode() >= 300) return null;

            JsonObject json = JsonParser.parseString(resp.body()).getAsJsonObject();
            String title = json.has("title") && !json.get("title").isJsonNull() ? json.get("title").getAsString().trim() : "";
            if (title.isBlank()) return null;
            return new SpotifyTrackInfo(trackId, title, "");
        } catch (Exception ignored) {
            return null;
        }
    }

    private String firstMatch(Pattern pattern, String text) {
        Matcher m = pattern.matcher(text);
        return m.find() ? m.group(1).trim() : null;
    }

    private String unescapeHtml(String s) {
        return s.replace("&amp;", "&")
                .replace("&quot;", "\"")
                .replace("&#39;", "'")
                .replace("&#x27;", "'")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&#x2F;", "/")
                .trim();
    }
}
