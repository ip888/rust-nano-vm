package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import java.util.List;

/** A cursor-paginated VM listing. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record VmList(List<VmSummary> vms, Long next) {
    public VmList {
        vms = vms == null ? List.of() : List.copyOf(vms);
    }
}
