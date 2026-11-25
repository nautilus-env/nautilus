package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.dsl.AuthorDsl;
import com.acme.db.dsl.SortOrder;
import com.acme.db.model.Author;
import java.util.List;
import java.util.Objects;
import java.util.function.Consumer;

public final class IgnoreCaseE2e {
    private IgnoreCaseE2e() {
    }

    private static void expect(Object actual, Object expected, String label) {
        if (!Objects.equals(actual, expected)) {
            throw new AssertionError(label + ": expected " + expected + ", got " + actual);
        }
    }

    private static List<Integer> ids(Nautilus db, Consumer<AuthorDsl.Where> where) {
        return db.author()
            .findMany(f -> f.where(where).orderBy(o -> o.id(SortOrder.ASC)))
            .stream()
            .map(Author::id)
            .toList();
    }

    private static String wire(Consumer<AuthorDsl.Where> spec) {
        AuthorDsl.Where where = new AuthorDsl.Where();
        spec.accept(where);
        return where.node().toString();
    }

    public static void main(String[] args) throws Exception {
        NautilusOptions options = new NautilusOptions();
        String enginePath = System.getenv("NAUTILUS_BIN");
        if (enginePath != null && !enginePath.isBlank()) {
            options.enginePath(enginePath);
        }

        try (Nautilus db = new Nautilus(options)) {
            db.author().rawQuery("CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT)");
            db.post().rawQuery("CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT NOT NULL, "
                + "view_count INTEGER NOT NULL, author_id INTEGER REFERENCES authors(id))");
            db.author().createMany(List.of(
                new AuthorDsl.CreateInput().id(1).name("Alice").email("Alice@Example.COM"),
                new AuthorDsl.CreateInput().id(2).name("alice").email("alice@example.com"),
                new AuthorDsl.CreateInput().id(3).name("Bob").email(null),
                new AuthorDsl.CreateInput().id(4).name("Carol_100%").email("carol@x.io")
            ));

            expect(ids(db, w -> w.emailEqualsIgnoreCase("ALICE@EXAMPLE.COM")), List.of(1, 2), "equals");
            expect(ids(db, w -> w.nameContainsIgnoreCase("L_1")), List.of(4), "contains");
            expect(ids(db, w -> w.nameStartsWithIgnoreCase("AL")), List.of(1, 2), "startsWith");
            expect(ids(db, w -> w.nameEndsWithIgnoreCase("CE")), List.of(1, 2), "endsWith");
            expect(ids(db, w -> w.nameInIgnoreCase(List.of("ALICE", "BOB"))), List.of(1, 2, 3), "in");
            expect(ids(db, w -> w.nameNotInIgnoreCase(List.of("ALICE", "BOB"))), List.of(4), "notIn");
            expect(ids(db, w -> w.nameNotIgnoreCase("ALICE")), List.of(3, 4), "not");
            expect(ids(db, w -> w.email("alice@example.com")), List.of(2), "plain equality");

            expect(wire(w -> w.nameStartsWithIgnoreCase("A").nameNot("alice")),
                "{\"name\":{\"startsWith\":\"A\",\"mode\":\"insensitive\"},\"AND\":[{\"name\":{\"not\":\"alice\"}}]}",
                "the other mode goes into an AND");
            expect(wire(w -> w.nameNot("alice").nameStartsWithIgnoreCase("A").nameEndsWithIgnoreCase("E")),
                "{\"name\":{\"not\":\"alice\"},\"AND\":[{\"name\":{\"startsWith\":\"A\",\"mode\":\"insensitive\"}},"
                    + "{\"name\":{\"endsWith\":\"E\",\"mode\":\"insensitive\"}}]}",
                "each operator of the other mode in an AND");
            expect(ids(db, w -> w.nameStartsWithIgnoreCase("A").nameNot("alice")), List.of(1), "both modes");
            expect(ids(db, w -> w.nameNot("alice").nameStartsWithIgnoreCase("A")), List.of(1), "both modes, reversed");

            expect(db.author().count(c -> c.where(w -> w.emailEndsWithIgnoreCase(".IO"))), 1L, "count");
            System.out.println("ignore_case=ok");
        }
    }
}
