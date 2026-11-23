package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.internal.JsonSupport;
import com.acme.db.model.Host;
import java.time.Duration;
import java.time.LocalDate;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.util.List;

public final class ScalarTypesE2e {
    private static final long HOUR = 3_600_000_000L;

    private ScalarTypesE2e() {
    }

    private static void check(boolean condition, String message) {
        if (!condition) {
            throw new AssertionError(message);
        }
    }

    public static void main(String[] args) {
        NautilusOptions options = new NautilusOptions().maxConnections(1);
        String enginePath = System.getenv("NAUTILUS_BIN");
        if (enginePath != null && !enginePath.isBlank()) {
            options.enginePath(enginePath);
        }

        try (Nautilus db = new Nautilus(options)) {
            db.host().rawQuery(
                "CREATE TABLE \"__TABLE__\" (id INTEGER PRIMARY KEY, day DATE NOT NULL, clock TIME, "
                    + "at TIMESTAMPTZ NOT NULL, address INET NOT NULL, network CIDR, uptime INTERVAL NOT NULL, "
                    + "windows INTERVAL[] NOT NULL, seats SMALLINT NOT NULL, ratio REAL NOT NULL)");
            try {
                Host created = db.host().create(input -> input
                    .id(1)
                    .day(LocalDate.of(2026, 1, 2))
                    .clock(LocalTime.of(3, 4, 5))
                    .at(OffsetDateTime.parse("2026-01-02T05:04:05+02:00"))
                    .address("192.168.1.5/24")
                    .network("10.0.0.0/8")
                    .uptime(new JsonSupport.Interval(1, 2, 3 * HOUR))
                    .windows(List.of(JsonSupport.Interval.of(Duration.ofHours(1)), JsonSupport.Interval.parse("P1D")))
                    .seats((short) 7)
                    .ratio(0.1f));
                Host found = db.host().findUnique(find -> find.where(where -> where.id(1)));
                for (Host row : List.of(created, found)) {
                    check(row.day().equals(LocalDate.of(2026, 1, 2)), "day " + row.day());
                    check(LocalTime.of(3, 4, 5).equals(row.clock()), "clock " + row.clock());
                    check(row.at().toInstant().equals(OffsetDateTime.parse("2026-01-02T03:04:05Z").toInstant()), "at " + row.at());
                    check(row.address().equals("192.168.1.5/24"), "address " + row.address());
                    check("10.0.0.0/8".equals(row.network()), "network " + row.network());
                    check(row.uptime().equals(new JsonSupport.Interval(1, 2, 3 * HOUR)), "uptime " + row.uptime());
                    check(row.uptime().toString().equals("P1M2DT3H"), "uptime text " + row.uptime());
                    check(row.windows().equals(List.of(new JsonSupport.Interval(0, 0, HOUR), new JsonSupport.Interval(0, 1, 0))), "windows " + row.windows());
                    check(row.seats() == 7, "seats " + row.seats());
                    check(row.ratio() == 0.1f, "ratio " + row.ratio());
                }

                List<Host> filtered = db.host().findMany(find -> find.where(where -> where
                    .uptimeGt(JsonSupport.Interval.parse("PT2H"))
                    .addressIn(List.of("192.168.1.5/24"))
                    .dayGte(LocalDate.of(2026, 1, 1))
                    .ratio(0.1f)));
                check(filtered.size() == 1 && filtered.get(0).id() == 1, "filtered " + filtered);

                List<Host> updated = db.host().update(update -> update
                    .where(where -> where.id(1))
                    .data(data -> data.uptime(JsonSupport.Interval.parse("P-1D"))));
                check(updated.get(0).uptime().toString().equals("P-1D"), "updated " + updated);
                check(updated.get(0).uptime().timePart().isZero(), "time part " + updated.get(0).uptime().timePart());
            } finally {
                db.host().rawQuery("DROP TABLE \"__TABLE__\"");
            }
            System.out.println("postgres_scalars=ok");
        }
    }
}
