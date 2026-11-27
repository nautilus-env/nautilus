package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.client.QueryEvent;
import com.acme.db.dsl.AccountDsl;
import io.opentelemetry.api.trace.Span;
import io.opentelemetry.api.trace.SpanContext;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Objects;
import java.util.function.Consumer;

public final class QueryEventsE2e {
    private static final String DDL = "CREATE TABLE accounts (id INTEGER PRIMARY KEY AUTOINCREMENT, "
        + "email TEXT NOT NULL UNIQUE, score INTEGER NOT NULL DEFAULT 7)";

    private QueryEventsE2e() {
    }

    private static void expect(Object actual, Object expected, String label) {
        if (!Objects.equals(actual, expected)) {
            throw new AssertionError(label + ": expected " + expected + ", got " + actual);
        }
    }

    private static List<String> operations(List<QueryEvent> events) {
        return events.stream().map(QueryEvent::operation).toList();
    }

    public static void main(String[] args) throws Exception {
        NautilusOptions options = new NautilusOptions();
        String enginePath = System.getenv("NAUTILUS_BIN");
        if (enginePath != null && !enginePath.isBlank()) {
            options.enginePath(enginePath);
        }

        List<QueryEvent> events = Collections.synchronizedList(new ArrayList<>());
        Consumer<QueryEvent> record = events::add;
        try (Nautilus db = new Nautilus(options)) {
            db.onQuery(record);
            db.executeRaw(DDL).join();
            expect(operations(events), List.of("executeRaw"), "a listener registered before connecting");
            expect(events.get(0).sql(), DDL, "the statement text");
            events.clear();

            db.account().create(new AccountDsl.CreateInput().email("a@x")).join();
            expect(events.size(), 1, "reported before the call returned");
            QueryEvent created = events.get(0);
            expect(created.operation(), "Insert", "operation");
            if (!created.sql().startsWith("INSERT INTO \"accounts\"")) {
                throw new AssertionError("insert text: " + created.sql());
            }
            expect(created.params().size(), 1, "one value");
            expect(created.params().get(0).asText(), "a@x", "the bound value");
            expect(created.success(), true, "success");
            expect(created.transactionId(), null, "outside a transaction");
            if (created.requestId() == null || created.startedAt() == null || created.durationMs() < 0) {
                throw new AssertionError("request, start and duration: " + created);
            }
            events.clear();

            Consumer<QueryEvent> broken = event -> {
                throw new IllegalStateException("a listener that fails");
            };
            db.onQuery(broken);
            expect(db.account().count().join(), 1L, "count");
            expect(operations(events), List.of("Count"), "the other listeners still run");
            db.offQuery(broken);
            events.clear();

            try {
                db.queryRaw("SELECT * FROM missing").join();
                throw new IllegalStateException("a missing table was read");
            } catch (RuntimeException error) {
                if (error instanceof IllegalStateException) {
                    throw error;
                }
            }
            expect(events.size(), 1, "a failed statement");
            expect(events.get(0).success(), false, "failure");
            events.clear();

            db.transaction(tx -> tx.account().create(new AccountDsl.CreateInput().email("b@x"))).join();
            expect(events.size(), 1, "one statement in the transaction");
            if (events.get(0).transactionId() == null) {
                throw new AssertionError("no transaction id: " + events.get(0));
            }
            events.clear();

            db.offQuery(record);
            db.account().count().join();
            expect(events, List.of(), "no events without listeners");
            db.onQuery(record);
            db.account().findMany().join();
            expect(operations(events), List.of("Query"), "listening again");

            Span.ACTIVE.set(() -> SpanContext.of(System.getenv("ASYNC_TRACE_ID"), "00f067aa0ba902b7", "vendor=1"));
            db.account().count().join();
            Span.ACTIVE.set(() -> SpanContext.of(System.getenv("SYNC_TRACE_ID"), "00f067aa0ba902b7", ""));
            db.metrics();
            Span.ACTIVE.remove();
        }
        System.out.println("query_events=ok");
    }
}
