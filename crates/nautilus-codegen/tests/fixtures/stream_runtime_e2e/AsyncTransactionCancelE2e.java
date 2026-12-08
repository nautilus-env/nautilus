package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.client.QueryEvent;
import com.acme.db.client.TransactionBatchOperation;
import com.acme.db.client.TransactionOptions;
import com.acme.db.internal.JsonSupport;
import com.acme.db.internal.NautilusException;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;

public class AsyncTransactionCancelE2e {
    public static void main(String[] args) throws Exception {
        try (Nautilus db = new Nautilus(new NautilusOptions().maxConnections(1))) {
            db.executeRaw("CREATE TABLE Item (id INTEGER PRIMARY KEY)").join();
            db.transaction(tx -> tx.item().create(data -> data.id(1))).join();

            var inserted = new CompletableFuture<Void>();
            var callback = new CompletableFuture<Void>();
            var transaction = db.transaction(tx -> tx.item().create(data -> data.id(2)).thenCompose(item -> {
                inserted.complete(null);
                return callback;
            }));
            transaction.whenComplete((value, error) -> {
                if (error != null) inserted.completeExceptionally(error);
            });
            inserted.get(5, TimeUnit.SECONDS);
            if (!transaction.cancel(false)) {
                throw new AssertionError("pending transaction refused cancellation");
            }
            // With a one-connection pool this read needs the rollback to
            // release the connection, even while the callback is pending.
            if (db.item().findUnique(args2 -> args2.where(where -> where.id(2))).get(3, TimeUnit.SECONDS) != null) {
                throw new AssertionError("cancelled transaction persisted its write");
            }
            callback.complete(null);
            if (db.item().findUnique(args2 -> args2.where(where -> where.id(1))).join() == null) {
                throw new AssertionError("committed transaction lost its write");
            }

            var failure = new IllegalStateException("callback failed");
            try {
                db.transaction(tx -> CompletableFuture.failedFuture(new CompletionException(failure))).join();
                throw new AssertionError("transaction swallowed the callback error");
            } catch (CompletionException error) {
                if (error.getCause() != failure) throw error;
            }
            checkBatch(db);
            System.out.println("transaction_cancel=ok");
        }
    }

    private static TransactionBatchOperation create(int id) {
        return new TransactionBatchOperation("query.create", JsonSupport.object()
            .put("protocolVersion", JsonSupport.PROTOCOL_VERSION)
            .put("model", "Item")
            .set("data", JsonSupport.object().put("id", id)));
    }

    private static void checkBatch(Nautilus db) throws Exception {
        db.executeRaw("""
            CREATE TRIGGER slow_item BEFORE INSERT ON Item WHEN NEW.id = 4 BEGIN
                SELECT sum(i) FROM (WITH RECURSIVE seq(i) AS (
                    VALUES(1) UNION ALL SELECT i + 1 FROM seq WHERE i < 3000000
                ) SELECT i FROM seq);
            END
            """).join();

        var firstInsert = new CompletableFuture<Void>();
        Consumer<QueryEvent> listen = event -> {
            if (event.operation().equals("Insert") && event.success()) firstInsert.complete(null);
        };
        db.onQuery(listen);
        var batch = db.transactionBatch(List.of(create(3), create(4)), new TransactionOptions().timeoutMs(60_000));
        batch.whenComplete((value, error) -> {
            if (error != null) firstInsert.completeExceptionally(error);
        });
        firstInsert.get(5, TimeUnit.SECONDS);
        if (!batch.cancel(true) || !batch.isCancelled()) {
            throw new AssertionError("running batch refused cancellation");
        }
        db.offQuery(listen);
        if (db.item().count().get(25, TimeUnit.SECONDS) != 1L) {
            throw new AssertionError("cancelled batch persisted a write");
        }

        var committed = db.transactionBatch(List.of(create(5), create(6)));
        if (committed.get(5, TimeUnit.SECONDS).size() != 2 || committed.cancel(true)) {
            throw new AssertionError("committed batch did not return both results");
        }
        try {
            db.transactionBatch(List.of(create(7), create(6))).join();
            throw new AssertionError("batch accepted a duplicate id");
        } catch (CompletionException expected) {
            if (!(expected.getCause() instanceof NautilusException error)
                || !Integer.valueOf(3005).equals(error.code())
                || error.data().path("batchOperationIndex").asInt(-1) != 1
                || !error.data().path("batchOperationMethod").asText().equals("query.create")) {
                throw expected;
            }
        }
        if (db.item().count().join() != 3L) {
            throw new AssertionError("failed batch persisted a write");
        }
    }
}
