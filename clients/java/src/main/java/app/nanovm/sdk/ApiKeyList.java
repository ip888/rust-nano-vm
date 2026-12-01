package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import java.util.List;

/** Runtime API keys belonging to the caller's organization. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record ApiKeyList(List<ApiKey> keys) {
    public ApiKeyList {
        keys = keys == null ? List.of() : List.copyOf(keys);
    }
}
