package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.dsl.AuthorDsl;
import com.acme.db.dsl.SortOrder;
import com.acme.db.model.Author;
import java.util.List;
import java.util.Objects;
import java.util.function.Consumer;

public final class WhereConditionsE2e {
    private WhereConditionsE2e() {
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
            db.executeRaw("CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT)");
            db.executeRaw("CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT NOT NULL, "
                + "view_count INTEGER NOT NULL, author_id INTEGER REFERENCES authors(id))");
            db.author().createMany(List.of(
                new AuthorDsl.CreateInput().id(1).name("Alice").email("a@x.io"),
                new AuthorDsl.CreateInput().id(2).name("Bob").email(null),
                new AuthorDsl.CreateInput().id(3).name("Carol").email("c@x.io"),
                new AuthorDsl.CreateInput().id(4).name("Dan").email("d@x.io")
            ));

            expect(wire(w -> w.idGt(3).id(2)), "{\"id\":{\"gt\":3},\"AND\":[{\"id\":2}]}",
                "an equality after an operator");
            expect(wire(w -> w.id(2).idGt(3)), "{\"id\":2,\"AND\":[{\"id\":{\"gt\":3}}]}",
                "an operator after an equality");
            expect(wire(w -> w.idLt(2).idLt(4)), "{\"id\":{\"lt\":2},\"AND\":[{\"id\":{\"lt\":4}}]}",
                "the same operator twice");
            expect(wire(w -> w.idGt(1).idLt(4)), "{\"id\":{\"gt\":1,\"lt\":4}}",
                "two operators share the field's object");
            expect(wire(w -> w.not(n -> n.id(1)).not(n -> n.id(2))),
                "{\"NOT\":{\"id\":1},\"AND\":[{\"NOT\":{\"id\":2}}]}", "two negations");

            expect(ids(db, w -> w.idGt(3).id(2)), List.of(), "equality after an operator");
            expect(ids(db, w -> w.id(2).idGt(3)), List.of(), "operator after an equality");
            expect(ids(db, w -> w.idLt(2).idLt(4)), List.of(1), "same operator twice");
            expect(ids(db, w -> w.idGt(1).idLt(4)), List.of(2, 3), "two operators");
            expect(ids(db, w -> w.email(null).emailNot(null)), List.of(), "null equality and its negation");
            expect(ids(db, w -> w.not(n -> n.id(1)).not(n -> n.id(2))), List.of(3, 4), "two negations");
            expect(ids(db, w -> w.idGt(1).and(a -> a.idLt(4)).and(a -> a.idNot(3))), List.of(2), "and twice");
            System.out.println("where_conditions=ok");
        }
    }
}
