package com.uneflixcraft.cornetajbl.util;

import net.kyori.adventure.text.Component;
import net.kyori.adventure.text.serializer.legacy.LegacyComponentSerializer;

public final class TextUtil {

    private static final LegacyComponentSerializer AMP = LegacyComponentSerializer.legacyAmpersand();

    private TextUtil() {}

    public static Component color(String text) {
        if (text == null) return Component.empty();
        return AMP.deserialize(text);
    }

    public static String formatDuration(long millis) {
        if (millis <= 0) return "0:00";
        long totalSeconds = millis / 1000L;
        long hours = totalSeconds / 3600L;
        long minutes = (totalSeconds % 3600L) / 60L;
        long seconds = totalSeconds % 60L;
        if (hours > 0) {
            return String.format("%d:%02d:%02d", hours, minutes, seconds);
        }
        return String.format("%d:%02d", minutes, seconds);
    }

    public static String truncate(String text, int maxLen) {
        if (text == null) return "";
        if (text.length() <= maxLen) return text;
        return text.substring(0, Math.max(1, maxLen - 3)) + "...";
    }

    public static String progressBar(double ratio, int segments) {
        double c = Math.max(0.0, Math.min(1.0, ratio));
        int filled = (int) Math.round(c * segments);
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < segments; i++) {
            sb.append(i < filled ? "&a█" : "&7░");
        }
        return sb.toString();
    }
}
