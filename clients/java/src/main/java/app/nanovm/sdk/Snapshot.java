package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;

/** Snapshot identity returned after capture. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record Snapshot(long id, String display, String dir) {}
