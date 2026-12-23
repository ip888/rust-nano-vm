package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonInclude;
import com.fasterxml.jackson.annotation.JsonProperty;
import java.util.List;

/** A command to execute in the guest through the control plane. */
@JsonInclude(JsonInclude.Include.NON_NULL)
public record ExecRequest(
        String program,
        List<String> args,
        String cwd,
        List<List<String>> env,
        @JsonProperty("timeout_ms") Long timeoutMs) {
    public ExecRequest {
        args = args == null ? List.of() : List.copyOf(args);
        env = env == null ? List.of() : List.copyOf(env);
        if (program == null || program.isBlank()) {
            throw new IllegalArgumentException("program must not be blank");
        }
    }

    public static ExecRequest of(String program, String... args) {
        return new ExecRequest(program, List.of(args), null, List.of(), null);
    }
}
