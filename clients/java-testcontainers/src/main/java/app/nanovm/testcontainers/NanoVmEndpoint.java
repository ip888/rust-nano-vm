package app.nanovm.testcontainers;

import app.nanovm.sdk.NanoVmClient;
import java.net.URI;
import java.net.URISyntaxException;
import java.net.http.HttpResponse;
import java.util.Map;

/** Typed endpoint metadata plus authenticated guest-proxy operations. */
public record NanoVmEndpoint(
        long vmId,
        int guestPort,
        String hostAddress,
        int hostPort,
        URI controlPlaneUri,
        NanoVmClient.Endpoint clientEndpoint) {
    public URI proxyUri(String pathAndQuery) {
        String suffix = pathAndQuery.startsWith("/") ? pathAndQuery : "/" + pathAndQuery;
        return controlPlaneUri.resolve("/v1/vms/" + vmId + "/ports/" + guestPort + suffix);
    }

    public URI hostUri(String pathAndQuery) {
        String suffix = pathAndQuery.startsWith("/") ? pathAndQuery : "/" + pathAndQuery;
        URI suffixUri = URI.create(suffix);
        try {
            return new URI(
                    "http",
                    null,
                    hostAddress,
                    hostPort,
                    suffixUri.getRawPath(),
                    suffixUri.getRawQuery(),
                    null);
        } catch (URISyntaxException error) {
            throw new IllegalArgumentException("invalid endpoint path: " + pathAndQuery, error);
        }
    }

    public HttpResponse<byte[]> request(
            String method, String pathAndQuery, byte[] body, Map<String, String> headers) {
        return clientEndpoint.request(method, pathAndQuery, body, headers);
    }

    public HttpResponse<byte[]> requestUnchecked(
            String method, String pathAndQuery, byte[] body, Map<String, String> headers) {
        return clientEndpoint.requestUnchecked(method, pathAndQuery, body, headers);
    }
}
