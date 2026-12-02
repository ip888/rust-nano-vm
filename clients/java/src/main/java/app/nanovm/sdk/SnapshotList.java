package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import java.util.List;

/** A cursor-paginated snapshot listing. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record SnapshotList(List<SnapshotSummary> snapshots, Long next) {
    public SnapshotList {
        snapshots = snapshots == null ? List.of() : List.copyOf(snapshots);
    }
}
