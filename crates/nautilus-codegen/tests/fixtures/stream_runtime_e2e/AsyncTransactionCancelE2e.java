package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.TimeUnit;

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
            System.out.println("transaction_cancel=ok");
        }
    }
}
