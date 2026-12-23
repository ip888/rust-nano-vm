package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import com.fasterxml.jackson.annotation.JsonProperty;

/** Newly issued bearer token. The plaintext token is returned only once. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record IssuedApiKey(
        String token, String id, String org, @JsonProperty("created_at") String createdAt) {}
