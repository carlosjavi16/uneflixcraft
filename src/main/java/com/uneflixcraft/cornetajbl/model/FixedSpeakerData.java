package com.uneflixcraft.cornetajbl.model;

import com.uneflixcraft.cornetajbl.audio.VolumeMath;

import java.util.UUID;

public class FixedSpeakerData {
    private final BlockKey key;
    private final UUID ownerUuid;
    private double volume;
    private double lastNonZeroVolume;
    private boolean loop;
    private SongInfo insertedDisc;

    public FixedSpeakerData(BlockKey key, UUID ownerUuid, double volume, boolean loop, SongInfo insertedDisc) {
        this.key = key;
        this.ownerUuid = ownerUuid;
        this.volume = VolumeMath.clamp(volume);
        this.lastNonZeroVolume = this.volume > 0.0 ? this.volume : 0.50;
        this.loop = loop;
        this.insertedDisc = insertedDisc;
    }

    public BlockKey getKey() { return key; }
    public UUID getOwnerUuid() { return ownerUuid; }
    public double getVolume() { return volume; }
    public void setVolume(double volume) {
        double next = VolumeMath.clamp(volume);
        if (next > 0.0) {
            this.lastNonZeroVolume = next;
        }
        this.volume = next;
    }
    public double getLastNonZeroVolume() { return lastNonZeroVolume; }
    public boolean isLoop() { return loop; }
    public void setLoop(boolean loop) { this.loop = loop; }
    public SongInfo getInsertedDisc() { return insertedDisc; }
    public void setInsertedDisc(SongInfo insertedDisc) { this.insertedDisc = insertedDisc; }
}
