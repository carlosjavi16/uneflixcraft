package com.uneflixcraft.cornetajbl.model;

public record SongInfo(
        String videoId,
        String title,
        String author,
        long durationMs,
        String burnedBy
) {
    public boolean isDirectUrl() {
        return videoId != null && (videoId.startsWith("http://") || videoId.startsWith("https://"));
    }

    public String sourceUrl() {
        if (isDirectUrl()) return videoId;
        return "https://www.youtube.com/watch?v=" + videoId;
    }
}
