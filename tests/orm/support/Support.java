package demo;

import com.fasterxml.jackson.databind.ObjectMapper;
import com.sun.net.httpserver.HttpServer;
import jakarta.persistence.*;
import java.net.*;
import java.sql.SQLException;
import java.time.Instant;
import java.util.*;
import org.hibernate.cfg.Configuration;

public class Support {
    enum Stage { NEW, ASSIGNED, WAITING, RESOLVED, CLOSED }

    @Entity(name = "Ticket")
    @Table(name = "tickets", schema = "support", indexes = {
        @Index(name = "ticket_status", columnList = "owner_id,status"),
        @Index(name = "reference_per_owner", columnList = "owner_id,reference", unique = true)})
    public static class Ticket {
        @Id @GeneratedValue(strategy = GenerationType.IDENTITY) Long id;
        @Column(name = "owner_id", nullable = false) UUID owner;
        @Column(nullable = false, length = 96) String reference;
        @Enumerated(EnumType.STRING) @Column(nullable = false, length = 20) Stage stage = Stage.NEW;
        @Column(name = "created_at", nullable = false, updatable = false) Instant created;
        @Column(name = "updated_at") Instant updated;
        // An imported business date must never determine the audit clock.
        @PrePersist void created() { created = updated = Instant.parse("2001-01-01T00:00:00Z"); }
        @Column(insertable = false) String status;
        @Column(insertable = false) String tenant;
    }
    record Request(String op, UUID target) {}
    static final ObjectMapper json = new ObjectMapper();

    public static void main(String[] args) throws Exception {
        boolean migrate = Arrays.asList(args).contains("migrate") && System.getenv("GOVERUN_APP") == null;
        var uri = URI.create(System.getenv("DATABASE_URL"));
        var cfg = new Configuration().addAnnotatedClass(Ticket.class);
        cfg.setProperty("hibernate.connection.url", "jdbc:postgresql://" + uri.getHost() + ":" +
            uri.getPort() + uri.getPath() + "?prepareThreshold=0&sslmode=disable");
        String[] user = uri.getUserInfo().split(":",2);
        cfg.setProperty("hibernate.connection.username", user[0]);
        if (user.length == 2) cfg.setProperty("hibernate.connection.password", user[1]);
        cfg.setProperty("hibernate.connection.provider_class", "org.hibernate.hikaricp.internal.HikariCPConnectionProvider");
        cfg.setProperty("hibernate.hikari.minimumIdle", "0");
        cfg.setProperty("hibernate.hikari.maximumPoolSize", "8");
        cfg.setProperty("hibernate.hikari.initializationFailTimeout", "-1");
        cfg.setProperty("hibernate.hbm2ddl.auto", migrate ? "update" : "none");
        cfg.setProperty("hibernate.boot.allow_jdbc_metadata_access", "false");
        // Have Hibernate generate RETURNING id. JDBC getGeneratedKeys can request every column.
        cfg.setProperty("hibernate.jdbc.use_get_generated_keys", "false");
        cfg.setProperty("hibernate.dialect", "org.hibernate.dialect.PostgreSQLDialect");
        var sessions = cfg.buildSessionFactory();
        if (migrate) { sessions.close(); return; }
        var server = HttpServer.create(new InetSocketAddress(8080), 256);
        server.createContext("/", exchange -> {
            var req = json.readValue(exchange.getRequestBody(), Request.class);
            String ticket = exchange.getRequestHeaders().getFirst("X-Goverun-Ticket");
            UUID userId = UUID.fromString(exchange.getRequestHeaders().getFirst("X-Goverun-User"));
            var data = new HashMap<String,Object>();
            int status = 200;
            try (var db = sessions.openSession()) {
                var tx = db.beginTransaction();
                try {
                    if (!req.op.equals("unbound"))
                        data.put("pid", db.createNativeQuery("select pooled.bind(:t)", Integer.class)
                            .setParameter("t", ticket).getSingleResult());
                    switch (req.op) {
                        case "secret" -> db.createQuery("select t.tenant from Ticket t", String.class).list();
                        case "cross" -> data.put("changed", db.createMutationQuery(
                            "update Ticket set status='changed' where owner=:target")
                            .setParameter("target", req.target).executeUpdate());
                        case "advance" -> data.put("changed", db.createMutationQuery(
                            "update Ticket set stage=:stage, updated=:time where reference=:reference")
                            .setParameter("stage", Stage.ASSIGNED)
                            .setParameter("time", Instant.parse("2001-01-02T00:00:00Z"))
                            .setParameter("reference", "new-" + userId).executeUpdate());
                        case "create", "wrong", "rollback" -> {
                            var row = new Ticket();
                            row.owner = req.target == null ? userId : req.target;
                            row.reference = "new-" + userId;
                            db.persist(row);
                        }
                    }
                    data.put("owners", db.createQuery("select t.owner from Ticket t", UUID.class).list());
                    if (req.op.equals("rollback")) { tx.rollback(); status = 409; }
                    else tx.commit();
                } catch (Exception e) {
                    if (tx.isActive()) tx.rollback();
                    throw e;
                }
            } catch (Exception e) {
                status = 500;
                for (Throwable cause=e; cause!=null; cause=cause.getCause()) {
                    if (cause instanceof SQLException sql && "42501".equals(sql.getSQLState())) status=403;
                }
                data.clear();
            }
            byte[] body = json.writeValueAsBytes(data);
            exchange.sendResponseHeaders(status, body.length);
            try (var out = exchange.getResponseBody()) { out.write(body); }
        });
        server.setExecutor(java.util.concurrent.Executors.newFixedThreadPool(20));
        server.start();
    }
}
