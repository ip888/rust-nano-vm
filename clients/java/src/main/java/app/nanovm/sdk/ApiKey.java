package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import com.fasterxml.jackson.annotation.JsonProperty;

/** Public metadata for a runtime-issued API key. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record ApiKey(String id, String org, @JsonProperty("created_at") String createdAt) {}
