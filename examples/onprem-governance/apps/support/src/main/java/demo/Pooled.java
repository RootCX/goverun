package demo;

import com.fasterxml.jackson.databind.ObjectMapper;
import com.sun.net.httpserver.HttpExchange;
import java.io.IOException;
import java.sql.SQLException;
import java.util.HashMap;
import java.util.UUID;
import org.hibernate.SessionFactory;

final class Pooled {
    private static final ObjectMapper JSON = new ObjectMapper();
    record Operation(String op, String ticket, String target, String value) {}

    static void handle(HttpExchange exchange, SessionFactory sessions) throws IOException {
        var request = JSON.readValue(exchange.getRequestBody(), Operation.class);
        var ticket = exchange.getRequestHeaders().getFirst("X-RootCX-Ticket");
        var result = new HashMap<String, Object>();
        int status = 200;
        long started = System.nanoTime();
        try (var db = sessions.openSession()) {
            var tx = db.beginTransaction();
            if (request.op().equals("direct"))
                result.put("acquireMs", (System.nanoTime() - started) / 1e6);
            try {
                if (!request.op().equals("unbound") && !request.op().equals("unbound-write"))
                    db.createNativeQuery("select pooled.bind(:ticket)", Integer.class)
                        .setParameter("ticket", ticket == null ? request.ticket() : ticket).getSingleResult();
                var meta = db.createNativeQuery("select pg_backend_pid(), cast(pg_current_xact_id() as text)", Object[].class).getSingleResult();
                result.put("pid", meta[0]);
                result.put("xid", meta[1]);
                switch (request.op()) {
                    case "list", "unbound", "direct" -> result.put("rows", db.createQuery("select t.reference from Ticket t", String.class).list());
                    case "fault" -> db.createNativeQuery("select 1 / 0", Integer.class).getSingleResult();
                    case "write", "rollback", "unbound-write" -> result.put("changed", db.createMutationQuery("update Ticket set status=:value where id=:id")
                        .setParameter("value", request.value()).setParameter("id", UUID.fromString(request.target())).executeUpdate());
                    default -> throw new IllegalArgumentException("operation");
                }
                if (request.op().equals("rollback")) tx.rollback();
                else tx.commit();
            } catch (RuntimeException error) {
                if (tx.isActive()) tx.rollback();
                throw error;
            }
        } catch (RuntimeException error) {
            Throwable cause = error;
            while (cause.getCause() != null && !(cause instanceof SQLException)) cause = cause.getCause();
            String sqlState = cause instanceof SQLException sql ? sql.getSQLState() : "";
            status = request.op().equals("fault") && "22012".equals(sqlState) ? 409 : 503;
            if (status == 503) System.err.println("ORM error " + sqlState);
        }
        if (status == 200 && request.op().equals("direct")) {
            long finished = System.nanoTime();
            result.put("ormMs", (finished - started) / 1e6);
            try {
                Direct.describe(exchange.getRequestHeaders().getFirst("X-RootCX-Delegation"), result);
            } catch (InterruptedException error) {
                Thread.currentThread().interrupt();
                status = 503;
            } catch (IOException error) {
                System.err.println("Direct call failed: " + error.getClass().getSimpleName());
                status = 503;
            }
            result.put("serviceMs", (System.nanoTime() - finished) / 1e6);
        }
        byte[] response = JSON.writeValueAsBytes(status == 503 ? java.util.Map.of("error", "Unavailable") : result);
        exchange.sendResponseHeaders(status, response.length);
        try (var out = exchange.getResponseBody()) { out.write(response); }
    }
}
