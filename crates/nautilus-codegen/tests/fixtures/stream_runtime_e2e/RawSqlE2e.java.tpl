package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.model.Event;
import com.fasterxml.jackson.databind.JsonNode;
import java.math.BigDecimal;
import java.nio.charset.StandardCharsets;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.List;
import java.util.Objects;
import java.util.UUID;

public final class RawSqlE2e {
    private static final String PROVIDER = "__PROVIDER__";
    private static final String TABLE = "\"__TABLE__\"";
    private static final UUID LAUNCH = UUID.fromString("0190c5a4-7b1e-7c3a-9d4e-1f2a3b4c5d6e");
    private static final UUID LANDING = UUID.fromString("0190c5a4-7b1e-7c3a-9d4e-1f2a3b4c5d6f");
    private static final byte[] HI = "hi".getBytes(StandardCharsets.UTF_8);

    private RawSqlE2e() {
    }

    private static void expect(Object actual, Object expected, String label) {
        if (!Objects.equals(actual, expected)) {
            throw new AssertionError(label + ": expected " + expected + ", got " + actual);
        }
    }

    private static String ph(int n) {
        return PROVIDER.equals("postgresql") ? "$" + n : "?";
    }

    private static List<Integer> ids(List<JsonNode> rows) {
        return rows.stream().map(row -> row.get("id").asInt()).toList();
    }

    private static String ddl() {
        if (PROVIDER.equals("postgresql")) {
            return "CREATE TABLE " + TABLE + " (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, "
                + "at TIMESTAMP(3) NOT NULL, day DATE NOT NULL, amount DECIMAL(38, 18) NOT NULL, "
                + "payload BYTEA NOT NULL, ref UUID NOT NULL, big BIGINT NOT NULL)";
        }
        return "CREATE TABLE " + TABLE + " (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, "
            + "at DATETIME NOT NULL, day DATE NOT NULL, amount DECIMAL(10, 2) NOT NULL, "
            + "payload BLOB NOT NULL, ref TEXT NOT NULL, big BIGINT NOT NULL)";
    }

    public static void main(String[] args) {
        NautilusOptions options = new NautilusOptions();
        String enginePath = System.getenv("NAUTILUS_BIN");
        if (enginePath != null && !enginePath.isBlank()) {
            options.enginePath(enginePath);
        }

        try (Nautilus db = new Nautilus(options)) {
            db.executeRaw(ddl());
            try {
                checks(db);
            } finally {
                if (!PROVIDER.equals("sqlite")) {
                    db.executeRaw("DROP TABLE " + TABLE);
                }
            }
            System.out.println("raw_sql=ok");
        }
    }

    private static void checks(Nautilus db) {
        for (Object[] row : new Object[][] {{1, "launch", LAUNCH}, {2, "landing", LANDING}}) {
            db.event().create(c -> c.id((Integer) row[0]).name((String) row[1]).ref((UUID) row[2])
                .at(OffsetDateTime.of(2026, 1, 2, 3, 4, 5, 0, ZoneOffset.UTC))
                .day(LocalDate.of(2026, 1, 2))
                .amount(new BigDecimal("12.50"))
                .payload(HI)
                .big(7L));
        }

        String where = "at = " + ph(1) + " AND day = " + ph(2) + " AND amount = " + ph(3)
            + " AND payload = " + ph(4) + " AND ref = " + ph(5) + " AND big = " + ph(6);
        List<JsonNode> rows = db.queryRaw("SELECT id, name FROM " + TABLE + " WHERE " + where + " AND name = " + ph(7),
            LocalDateTime.of(2026, 1, 2, 3, 4, 5), LocalDate.of(2026, 1, 2), new BigDecimal("12.50"), HI,
            LAUNCH, 7L, "launch");
        expect(ids(rows), List.of(1), "typed parameters");
        expect(rows.get(0).get("name").asText(), "launch", "name column");

        // An instant, whatever its offset, and a list bound as one parameter of each element's type.
        expect(ids(db.queryRaw("SELECT id FROM " + TABLE + " WHERE at = " + ph(1) + " AND at < " + ph(2)
                + " ORDER BY id",
            OffsetDateTime.of(2026, 1, 2, 5, 4, 5, 0, ZoneOffset.ofHours(2)), Instant.parse("2030-01-01T00:00:00Z"))),
            List.of(1, 2), "instants");
        if (PROVIDER.equals("postgresql")) {
            expect(ids(db.queryRaw("SELECT id FROM " + TABLE + " WHERE ref = ANY($1) ORDER BY id",
                List.of(LAUNCH, LANDING))), List.of(1, 2), "uuid array");
        }

        expect(db.executeRaw("UPDATE " + TABLE + " SET at = " + ph(1) + ", amount = " + ph(2) + ", big = " + ph(3)
                + " WHERE ref = " + ph(4),
            LocalDateTime.of(2027, 5, 6, 7, 8, 0), new BigDecimal("99.95"), -42L, LANDING), 1L, "typed update");
        Event landing = db.event().findUnique(f -> f.where(w -> w.id(2)));
        expect(landing.at().toInstant(), Instant.parse("2027-05-06T07:08:00Z"), "at written raw");
        expect(landing.amount().compareTo(new BigDecimal("99.95")), 0, "amount written raw");
        expect(landing.big(), -42L, "big written raw");
        expect(db.executeRaw("UPDATE " + TABLE + " SET name = name"), 2L, "matched rows");

        try {
            db.transaction(tx -> {
                expect(tx.executeRaw("UPDATE " + TABLE + " SET name = " + ph(1) + " WHERE id = " + ph(2), "renamed", 1),
                    1L, "update in a transaction");
                expect(ids(tx.queryRaw("SELECT id FROM " + TABLE + " WHERE name = " + ph(1), "renamed")), List.of(1),
                    "read in a transaction");
                throw new IllegalStateException("rollback probe");
            });
            throw new AssertionError("the transaction committed");
        } catch (IllegalStateException expected) {
            expect(expected.getMessage(), "rollback probe", "rollback");
        }
        expect(db.queryRaw("SELECT name FROM " + TABLE + " WHERE id = " + ph(1), 1).get(0).get("name").asText(),
            "launch", "rolled back");

        try {
            db.queryRaw("SELECT " + ph(1), List.of(LocalDate.of(2026, 1, 2), LAUNCH));
            throw new AssertionError("a list of two types was bound");
        } catch (IllegalArgumentException expected) {
            if (!expected.getMessage().contains("more than one type")) {
                throw expected;
            }
        }
        try {
            db.executeRaw("UPDATE " + TABLE + " SET name = " + ph(1), "same");
            throw new AssertionError("a duplicate name was written");
        } catch (RuntimeException expected) {
            if (!expected.getMessage().contains("nique")) {
                throw expected;
            }
        }

        // OffsetDateTime.toString() writes "03:04Z" when the seconds are zero.
        db.event().update(u -> u.where(w -> w.id(1))
            .data(d -> d.at(OffsetDateTime.of(2026, 1, 2, 3, 4, 0, 0, ZoneOffset.UTC))));
        expect(db.event().findUnique(f -> f.where(w -> w.id(1))).at().toInstant(),
            Instant.parse("2026-01-02T03:04:00Z"), "a time with zero seconds");

        if (PROVIDER.equals("postgresql")) {
            BigDecimal precise = new BigDecimal("1.234567890123456789");
            Event created = db.event().create(c -> c.id(3).name("precise").ref(LAUNCH)
                .at(OffsetDateTime.of(2026, 1, 2, 3, 4, 5, 0, ZoneOffset.UTC))
                .day(LocalDate.of(2026, 1, 2)).amount(precise).payload(HI).big(7L));
            expect(created.amount(), precise, "precise amount written with create");

            BigDecimal wide = new BigDecimal("12345678901234567890.123456789012345678");
            db.event().update(u -> u.where(w -> w.id(3)).data(d -> d.amount(wide)));
            expect(db.event().findMany(f -> f.where(w -> w.amount(wide))).stream()
                .map(Event::amount).toList(), List.of(wide), "wide amount written and filtered");
        }
    }
}
