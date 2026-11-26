package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.dsl.AccountDsl;
import com.acme.db.model.Account;
import java.util.Arrays;
import java.util.List;
import java.util.Objects;

public final class CreateManyE2e {
    private CreateManyE2e() {
    }

    private static void expect(Object actual, Object expected, String label) {
        if (!Objects.equals(actual, expected)) {
            throw new AssertionError(label + ": expected " + expected + ", got " + actual);
        }
    }

    private static List<Object> fields(Account account) {
        return Arrays.asList(account.email(), account.nickname(), account.score());
    }

    public static void main(String[] args) throws Exception {
        NautilusOptions options = new NautilusOptions();
        String enginePath = System.getenv("NAUTILUS_BIN");
        if (enginePath != null && !enginePath.isBlank()) {
            options.enginePath(enginePath);
        }

        try (Nautilus db = new Nautilus(options)) {
            db.account().rawQuery("CREATE TABLE accounts (id INTEGER PRIMARY KEY AUTOINCREMENT, "
                + "email TEXT NOT NULL UNIQUE, nickname TEXT, score INTEGER NOT NULL DEFAULT 7)");

            List<Account> made = db.account().createMany(List.of(
                new AccountDsl.CreateInput().email("a@x"),
                new AccountDsl.CreateInput().email("b@x").nickname("bee"),
                new AccountDsl.CreateInput().email("c@x").score(3)));
            expect(made.stream().map(CreateManyE2e::fields).toList(), List.of(
                Arrays.asList("a@x", null, 7), Arrays.asList("b@x", "bee", 7), Arrays.asList("c@x", null, 3)),
                "rows that leave different fields to their defaults");

            made = db.account().createManySkipDuplicates(List.of(
                new AccountDsl.CreateInput().email("a@x"),
                new AccountDsl.CreateInput().email("d@x"),
                new AccountDsl.CreateInput().email("d@x").nickname("again")));
            expect(made.stream().map(CreateManyE2e::fields).toList(), List.of(Arrays.asList("d@x", null, 7)),
                "skip duplicates");
            made = db.account().createManySkipDuplicates(List.of(
                new AccountDsl.CreateInput().email("b@x"),
                new AccountDsl.CreateInput().email("e@x").score(1)), o -> o.nickname());
            expect(made.stream().map(Account::email).toList(), List.of("e@x"), "skip duplicates with omit");
            expect(db.account().count(), 5L, "rows stored");

            try {
                db.account().createMany(List.of(
                    new AccountDsl.CreateInput().email("f@x"), new AccountDsl.CreateInput().email("a@x")));
                throw new IllegalStateException("a duplicate was written without skipping duplicates");
            } catch (RuntimeException error) {
                if (error instanceof IllegalStateException) {
                    throw error;
                }
            }
            expect(db.account().count(), 5L, "a failed createMany writes nothing");
            System.out.println("create_many=ok");
        }
    }
}
