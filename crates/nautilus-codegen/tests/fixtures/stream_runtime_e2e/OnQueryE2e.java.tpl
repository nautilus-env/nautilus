package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.client.QueryEvent;
import com.acme.db.e2e.listeners.QueryLog;
import com.acme.db.internal.NautilusException;
import java.util.List;
import java.util.Objects;
import java.util.function.Consumer;

public final class OnQueryE2e {
    private static final String DDL = "CREATE TABLE accounts (id INTEGER PRIMARY KEY AUTOINCREMENT, "
        + "email TEXT NOT NULL UNIQUE, score INTEGER NOT NULL DEFAULT 7)";

    private OnQueryE2e() {
    }

    private static void expect(Object actual, Object expected, String label) {
        if (!Objects.equals(actual, expected)) {
            throw new AssertionError(label + ": expected " + expected + ", got " + actual);
        }
    }

    private static NautilusOptions options(String... eventPackages) {
        NautilusOptions options = new NautilusOptions().eventPackages(eventPackages);
        String enginePath = System.getenv("NAUTILUS_BIN");
        if (enginePath != null && !enginePath.isBlank()) {
            options.enginePath(enginePath);
        }
        return options;
    }

    public static void main(String[] args) {
        try (Nautilus wrong = new Nautilus(options("com.acme.db.e2e.wrong"))) {
            throw new IllegalStateException("a listener with the wrong argument was registered");
        } catch (NautilusException error) {
            expect(
                error.getMessage(),
                "Query listener com.acme.db.e2e.wrong.WrongListener.log must accept exactly one QueryEvent argument",
                "the refusal"
            );
        }

        try (Nautilus db = new Nautilus(options("com.acme.db.e2e.listeners"))) {
            db.executeRaw(DDL);
            expect(QueryLog.STATIC, List.of("executeRaw"), "a static listener, on from the connection");
            expect(QueryLog.INSTANCE, List.of("executeRaw"), "an instance listener");
            expect(QueryLog.FAILED.get(), 1, "a listener that throws a checked exception");

            Consumer<QueryEvent> own = event -> {
            };
            db.onQuery(own);
            db.offQuery(own);
            db.account().count();
            expect(QueryLog.STATIC, List.of("executeRaw", "Count"), "still on without listeners of the client");

            try (Nautilus plain = new Nautilus(options())) {
                plain.account().count();
            }
            expect(QueryLog.STATIC.size(), 2, "a client that scans no package");
        }
        System.out.println("on_query=ok");
    }
}
