package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.internal.HandshakeException;
import com.acme.db.internal.ProtocolException;
import com.acme.db.internal.RawSql;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.locks.LockSupport;

public final class EngineRestartE2e {
    private static final String SLOW_SQL =
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<1000000000) SELECT sum(x) FROM n";

    private static NautilusOptions options() {
        return new NautilusOptions().enginePath(System.getenv("NAUTILUS_BIN"));
    }

    private static ProcessHandle engine() {
        List<ProcessHandle> children = ProcessHandle.current().children().filter(ProcessHandle::isAlive).toList();
        if (children.size() != 1) throw new AssertionError("expected one engine, found " + children);
        return children.getFirst();
    }

    public static void main(String[] args) throws Exception {
        if ("1".equals(System.getenv("NAUTILUS_TEST_STARTUP_TIMEOUT"))) {
            try (Nautilus db = new Nautilus(options().connectTimeoutMs(100).rpcTimeoutMs(0L))) {
                throw new AssertionError("startup timeout was ignored");
            } catch (HandshakeException error) {
                if (!error.getMessage().contains("timed out")) throw error;
            }
            if (ProcessHandle.current().children().anyMatch(ProcessHandle::isAlive)) {
                throw new AssertionError("the startup timeout left an engine running");
            }
            System.out.println("engine_restart=ok");
            return;
        }

        try (Nautilus db = new Nautilus(options().rpcTimeoutMs(0L))) {
            AtomicInteger events = new AtomicInteger();
            db.onQuery(event -> events.incrementAndGet());
            ProcessHandle original = engine();
            try (var stream = db.streamRpc("query.queryRaw", RawSql.request(SLOW_SQL, new Object[0]))) {
                var pending = new CompletableFuture<Void>();
                Thread request = Thread.ofVirtual().start(() -> {
                    try {
                        db.queryRaw(SLOW_SQL);
                        pending.complete(null);
                    } catch (RuntimeException error) {
                        pending.completeExceptionally(error);
                    }
                });
                long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
                while (request.getState() != Thread.State.WAITING) {
                    if (pending.isDone() || System.nanoTime() > deadline) {
                        throw new AssertionError("request did not wait for a response");
                    }
                    LockSupport.parkNanos(TimeUnit.MILLISECONDS.toNanos(1));
                }
                original.destroyForcibly();
                try {
                    pending.get(5, TimeUnit.SECONDS);
                    throw new AssertionError("the interrupted operation succeeded");
                } catch (ExecutionException error) {
                    if (!(error.getCause() instanceof ProtocolException)) throw error;
                }
                try {
                    stream.findFirst();
                    throw new AssertionError("the interrupted stream succeeded");
                } catch (ProtocolException expected) {
                }
            }
            original.onExit().get(5, TimeUnit.SECONDS);
            if (ProcessHandle.current().children().anyMatch(ProcessHandle::isAlive)) {
                throw new AssertionError("the interrupted operation was replayed");
            }

            List<CompletableFuture<?>> requests = new ArrayList<>();
            for (int i = 0; i < 8; i++) {
                requests.add(CompletableFuture.runAsync(() -> {
                    if (db.queryRaw("SELECT 42 AS value").getFirst().get("value").asInt() != 42) {
                        throw new AssertionError("bad result after restart");
                    }
                }));
            }
            CompletableFuture.allOf(requests.toArray(CompletableFuture[]::new)).get(5, TimeUnit.SECONDS);
            if (engine().equals(original) || events.get() != 8) throw new AssertionError("restart lost events");
        }

        try (Nautilus db = new Nautilus(options().autoRestart(false))) {
            ProcessHandle original = engine();
            original.destroyForcibly();
            original.onExit().get(5, TimeUnit.SECONDS);
            try {
                db.queryRaw("SELECT 1");
                throw new AssertionError("restart explicitly disabled");
            } catch (ProtocolException expected) {
            }
        }
        System.out.println("engine_restart=ok");
    }
}
