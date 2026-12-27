package com.uneflixcraft.cornetajbl.audio;

import com.uneflixcraft.cornetajbl.CornetaJblPlugin;

public final class VolumeMath {

    private VolumeMath() {}

    /**
     * Normaliza el volumen del usuario al rango [0.0, 1.0] con precisión de 1% (0.01).
     */
    public static double clamp(double volume) {
        if (Double.isNaN(volume) || Double.isInfinite(volume)) return 0.5;
        double clamped = Math.max(0.0, Math.min(1.0, volume));
        return Math.round(clamped * 100.0) / 100.0;
    }

    /**
     * Convierte el porcentaje percibido por el jugador (0.0 a 1.0) en ganancia PCM lineal.
     * La curva logarítmica/cuadrática permite bajar mucho más el volumen real en niveles bajos
     * (p.ej. 5% -> -52 dB, 10% -> -40 dB) en lugar de la curva lineal plana.
     */
    public static double toLinearGain(double userVolume, CornetaJblPlugin plugin) {
        double v = clamp(userVolume);
        if (v <= 0.0) return 0.0;

        String curve = plugin.getConfig().getString("audio.curva-volumen", "logaritmica");
        double exponent = Math.max(1.0, Math.min(4.0, plugin.getConfig().getDouble("audio.exponente-curva", 2.0)));
        double maxGain = Math.max(0.05, Math.min(1.5, plugin.getConfig().getDouble("audio.ganancia-maxima", 1.0)));

        double curved;
        if ("lineal".equalsIgnoreCase(curve)) {
            curved = v;
        } else {
            curved = Math.pow(v, exponent);
        }
        return curved * maxGain;
    }

    public static String toDecibelsLabel(double userVolume, CornetaJblPlugin plugin) {
        double gain = toLinearGain(userVolume, plugin);
        if (gain <= 0.00005) {
            return "Silenciado";
        }
        double db = 20.0 * Math.log10(gain);
        if (Math.abs(db) < 0.05) return "0.0 dB";
        return String.format("%.1f dB", db);
    }

    public static String volumeBar(double userVolume, int segments) {
        double v = clamp(userVolume);
        int filled = (int) Math.round(v * segments);
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < segments; i++) {
            if (i < filled) {
                if (v <= 0.25) sb.append("&b▌");
                else if (v <= 0.60) sb.append("&a▌");
                else if (v <= 0.85) sb.append("&e▌");
                else sb.append("&c▌");
            } else {
                sb.append("&8▌");
            }
        }
        return sb.toString();
    }

    public static int toPercent(double userVolume) {
        return (int) Math.round(clamp(userVolume) * 100.0);
    }
}
