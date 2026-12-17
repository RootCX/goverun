package demo;

import com.fasterxml.jackson.databind.ObjectMapper;
import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import jakarta.persistence.Entity;
import jakarta.persistence.Id;
import jakarta.persistence.Table;
import org.hibernate.SessionFactory;
import org.hibernate.cfg.Configuration;

import java.io.IOException;
import java.net.InetSocketAddress;
import java.util.Map;
import java.util.UUID;

public class Support {
    @Entity(name = "Ticket")
    @Table(name = "tickets", schema = "support")
    public static class Ticket {
        @Id UUID id;
        String reference;
        String tenant;
        String status;
    }

    public record Summary(String reference, String tenant, String status) {}
    private static final ObjectMapper JSON = new ObjectMapper();

    public static void main(String[] args) throws IOException {
        var config = new Configuration().addAnnotatedClass(Ticket.class);
        config.setProperty("hibernate.connection.url", System.getenv("JDBC_URL"));
        config.setProperty("hibernate.connection.username", "app");
        config.setProperty("hibernate.connection.provider_class", "org.hibernate.hikaricp.internal.HikariCPConnectionProvider");
        config.setProperty("hibernate.hikari.minimumIdle", "0");
        boolean pooled = System.getenv("ROOTCX_POOLED") != null;
        config.setProperty("hibernate.hikari.maximumPoolSize", pooled ? System.getenv().getOrDefault("ROOTCX_DEMO_POOL_SIZE", "1") : "4");
        config.setProperty("hibernate.hikari.connectionTimeout", "5000");
        config.setProperty("hibernate.hikari.validationTimeout", "1000");
        config.setProperty("hibernate.hikari.initializationFailTimeout", "-1");
        config.setProperty("hibernate.hbm2ddl.auto", "none");
        config.setProperty("hibernate.boot.allow_jdbc_metadata_access", "false");
        config.setProperty("hibernate.dialect", "org.hibernate.dialect.PostgreSQLDialect");
        var sessions = config.buildSessionFactory();
        // Two Core replicas can each forward up to 64 calls at once.
        if (pooled && System.getenv("ROOTCX_DIRECT_URL") != null) Direct.initialize();
        var server = HttpServer.create(new InetSocketAddress("127.0.0.1", 8080), pooled ? 128 : 16);
        server.createContext("/", exchange -> {
            if (pooled) Pooled.handle(exchange, sessions);
            else handle(exchange, sessions);
        });
        server.setExecutor(java.util.concurrent.Executors.newFixedThreadPool(pooled ? 16 : 4));
        server.start();
    }

    private static void handle(HttpExchange exchange, SessionFactory sessions) throws IOException {
        Object body;
        int code = 200;
        try {
            String route = exchange.getRequestMethod() + " " + exchange.getRequestURI().getPath();
            switch (route) {
                case "GET /tickets" -> body = sessions.fromTransaction(session -> session.createQuery(
                    "select t.reference, t.tenant, t.status from Ticket t order by t.reference",
                    Summary.class).getResultList());
                case "POST /resolve" -> {
                    int changed = sessions.fromTransaction(session -> session.createMutationQuery(
                        "update Ticket set status = :done where status = :open")
                        .setParameter("done", "Resolved").setParameter("open", "Open").executeUpdate());
                    body = Map.of("changed", changed);
                }
                default -> {
                    code = 404;
                    body = Map.of("error", "Use GET /tickets or POST /resolve");
                }
            }
        } catch (RuntimeException error) {
            System.err.println("Support operation failed: " + error.getClass().getName());
            code = 503;
            body = Map.of("error", "Database operation failed");
        }
        byte[] response = JSON.writeValueAsBytes(body);
        exchange.getResponseHeaders().set("Content-Type", "application/json");
        exchange.sendResponseHeaders(code, response.length);
        try (var stream = exchange.getResponseBody()) {
            stream.write(response);
        }
    }
}
