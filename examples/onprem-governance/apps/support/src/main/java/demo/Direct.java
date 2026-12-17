package demo;

import com.fasterxml.jackson.databind.ObjectMapper;
import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyFactory;
import java.security.KeyStore;
import java.security.cert.Certificate;
import java.security.cert.CertificateFactory;
import java.security.spec.PKCS8EncodedKeySpec;
import java.time.Duration;
import java.util.Base64;
import java.util.Map;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.TrustManagerFactory;

final class Direct {
    private static final HttpClient CLIENT = client();
    // Bound concurrent mTLS handshakes independently from the SQL pool.
    private static final java.util.concurrent.Semaphore CALLS = new java.util.concurrent.Semaphore(8, true);

    static void initialize() {
        // Initialize the shared trust store before accepting the first request.
        CLIENT.sslContext();
    }

    private static Certificate certificate(String file) throws Exception {
        byte[] pem = Files.readAllBytes(Path.of("/direct", file));
        return CertificateFactory.getInstance("X.509").generateCertificate(new ByteArrayInputStream(pem));
    }

    private static HttpClient client() {
        try {
            var keys = KeyStore.getInstance("PKCS12");
            keys.load(null, null);
            var pem = Files.readString(Path.of("/direct/tls.key")).replaceAll("-----[^-]+-----", "");
            var encoded = new PKCS8EncodedKeySpec(Base64.getMimeDecoder().decode(pem));
            var key = KeyFactory.getInstance("EC").generatePrivate(encoded);
            keys.setKeyEntry("app", key, new char[0], new Certificate[]{certificate("tls.crt")});
            var identity = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
            identity.init(keys, new char[0]);
            var anchors = KeyStore.getInstance("PKCS12");
            anchors.load(null, null);
            anchors.setCertificateEntry("tenant", certificate("ca.crt"));
            var trust = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
            trust.init(anchors);
            var ssl = SSLContext.getInstance("TLS");
            ssl.init(identity.getKeyManagers(), trust.getTrustManagers(), null);
            return HttpClient.newBuilder().sslContext(ssl).version(HttpClient.Version.HTTP_1_1)
                .connectTimeout(Duration.ofSeconds(2)).build();
        } catch (Exception error) {
            throw new IllegalStateException("direct TLS initialization", error);
        }
    }

    static void describe(String token, Map<String, Object> output) throws IOException, InterruptedException {
        var request = HttpRequest.newBuilder(URI.create(System.getenv("ROOTCX_DIRECT_URL") + "/v1/tools/describe_app"))
            .timeout(Duration.ofSeconds(6)).header("Authorization", "Bearer " + token)
            .POST(HttpRequest.BodyPublishers.noBody()).build();
        if (!CALLS.tryAcquire(2, java.util.concurrent.TimeUnit.SECONDS))
            throw new IOException("Direct client at capacity");
        HttpResponse<String> response;
        try {
            response = CLIENT.send(request, HttpResponse.BodyHandlers.ofString());
        } finally {
            CALLS.release();
        }
        output.put("direct", response.statusCode());
        if (response.statusCode() == 200)
            output.put("application", new ObjectMapper().readTree(response.body()).get("app").asText());
    }
}
