package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.internal.ProtocolException;
import com.acme.db.model.Reading;
import java.time.LocalDate;
import java.time.OffsetDateTime;
import java.util.List;

public final class SpecialValuesE2e {
    private SpecialValuesE2e() {
    }

    private static void check(boolean condition, String message) {
        if (!condition) {
            throw new AssertionError(message);
        }
    }

    private static Reading read(Nautilus db, int id) {
        return db.reading().findUnique(find -> find.where(where -> where.id(id)));
    }

    public static void main(String[] args) {
        NautilusOptions options = new NautilusOptions().maxConnections(1);
        String enginePath = System.getenv("NAUTILUS_BIN");
        if (enginePath != null && !enginePath.isBlank()) {
            options.enginePath(enginePath);
        }

        try (Nautilus db = new Nautilus(options)) {
            db.executeRaw(
                "CREATE TABLE \"__TABLE__\" (id INTEGER PRIMARY KEY, ratio DOUBLE PRECISION, "
                    + "ratios DOUBLE PRECISION[] NOT NULL, weight REAL, amount NUMERIC, at TIMESTAMP, "
                    + "seen TIMESTAMPTZ, day DATE)");
            try {
                db.executeRaw(
                    "INSERT INTO \"__TABLE__\" (id, ratio, ratios, weight, amount, at, seen, day) VALUES "
                        + "(1, 'NaN', '{NaN,Infinity,-Infinity,1.5}', '-Infinity', NULL, 'infinity', '-infinity', 'infinity'), "
                        + "(2, NULL, '{}', NULL, NULL, NULL, NULL, '-infinity'), "
                        + "(3, NULL, '{}', NULL, NULL, '10000-01-01 00:00:00', '0044-03-15 12:00:00+00 BC', '10000-01-01'), "
                        + "(4, NULL, '{}', NULL, 'NaN', NULL, NULL, NULL)");

                Reading first = read(db, 1);
                check(first.ratio().isNaN(), "ratio " + first.ratio());
                check(first.weight() == Float.NEGATIVE_INFINITY, "weight " + first.weight());
                check(first.ratios().equals(List.of(Double.NaN, Double.POSITIVE_INFINITY, Double.NEGATIVE_INFINITY, 1.5)),
                    "ratios " + first.ratios());
                check(first.at().equals(OffsetDateTime.MAX), "at " + first.at());
                check(first.seen().equals(OffsetDateTime.MIN), "seen " + first.seen());
                check(first.day().equals(LocalDate.MAX), "day " + first.day());

                Reading second = read(db, 2);
                check(second.ratio() == null && second.weight() == null, "second " + second);
                check(second.day().equals(LocalDate.MIN), "second day " + second.day());

                Reading third = read(db, 3);
                check(third.at().getYear() == 10000, "at " + third.at());
                check(third.seen().getYear() == -43, "seen " + third.seen());
                check(third.day().equals(LocalDate.of(10000, 1, 1)), "day " + third.day());

                try {
                    read(db, 4);
                    throw new AssertionError("NaN has no BigDecimal");
                } catch (ProtocolException e) {
                    check(e.getMessage().startsWith("Reading.amount: \"NaN\""), e.getMessage());
                }
            } finally {
                db.executeRaw("DROP TABLE \"__TABLE__\"");
            }
            System.out.println("postgres_special_values=ok");
        }
    }
}
