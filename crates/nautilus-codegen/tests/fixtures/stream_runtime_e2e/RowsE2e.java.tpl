package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.client.TransactionBatchOperation;
import com.acme.db.dsl.AuthorDsl;
import com.acme.db.dsl.SortOrder;
import com.acme.db.internal.JsonSupport;
import com.acme.db.model.Author;
import com.acme.db.model.Post;
import com.acme.db.model.PostProjection;
import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.node.ObjectNode;
import java.util.ArrayList;
import java.util.List;
import java.util.Objects;
import java.util.stream.Collectors;
import java.util.stream.Stream;

public final class RowsE2e {
    private RowsE2e() {
    }

    private static void expect(Object actual, Object expected, String label) {
        if (!Objects.equals(actual, expected)) {
            throw new AssertionError(label + ": expected " + expected + ", got " + actual);
        }
    }

    private static ObjectNode params(String json) throws Exception {
        ObjectNode params = (ObjectNode) JsonSupport.mapper().readTree(json);
        params.put("protocolVersion", JsonSupport.PROTOCOL_VERSION);
        return params;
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

            List<Author> authors = db.author().createMany(List.of(
                new AuthorDsl.CreateInput().id(1).name("Alice").email("alice@example.com"),
                new AuthorDsl.CreateInput().id(2).name("Bob").email(null),
                new AuthorDsl.CreateInput().id(3).name("Carol").email(null)
            ));
            expect(authors.stream().map(a -> a.id() + ":" + a.name() + ":" + a.email()).toList(),
                List.of("1:Alice:alice@example.com", "2:Bob:null", "3:Carol:null"), "createMany");

            Post first = db.post().create(c -> c.id(1).title("First").views(10).authorId(1));
            expect(List.of(first.id(), first.title(), first.views(), first.authorId()),
                List.of(1, "First", 10, 1), "create");
            db.post().create(c -> c.id(2).title("Second").views(25).authorId(1));
            db.post().create(c -> c.id(3).title("Third").views(5).authorId(2));
            db.post().create(c -> c.id(4).title("Orphan").views(0).authorId(null));

            List<Author> withPosts = db.author().findMany(f -> f
                .include(i -> i.posts(p -> p.orderBy(o -> o.id(SortOrder.ASC))))
                .orderBy(o -> o.id(SortOrder.ASC)));
            expect(withPosts.stream()
                    .map(a -> a.name() + "=" + a.posts().stream().map(Post::title).collect(Collectors.joining(",")))
                    .toList(),
                List.of("Alice=First,Second", "Bob=Third", "Carol="), "to-many include");

            List<Post> nested = db.post().findMany(f -> f
                .include(i -> i.author(a -> a.include(i2 -> i2.posts(p -> p.orderBy(o -> o.id(SortOrder.DESC))))))
                .orderBy(o -> o.id(SortOrder.ASC)));
            expect(nested.stream()
                    .map(p -> p.title() + "=" + (p.author() == null
                        ? "none"
                        : p.author().name()
                            + p.author().posts().stream().map(q -> ":" + q.id()).collect(Collectors.joining())))
                    .toList(),
                List.of("First=Alice:2:1", "Second=Alice:2:1", "Third=Bob:3", "Orphan=none"), "nested include");

            List<Post> chunked = db.post().findMany(f -> f.orderBy(o -> o.id(SortOrder.ASC)).chunkSize(3));
            expect(chunked.stream().map(Post::title).toList(),
                List.of("First", "Second", "Third", "Orphan"), "chunked findMany");

            List<PostProjection> projected = db.post().findManySelect(f -> f
                .select(s -> s.title())
                .orderBy(o -> o.id(SortOrder.ASC)));
            expect(projected.stream().map(PostProjection::title).toList(),
                List.of("First", "Second", "Third", "Orphan"), "projection");

            List<String> streamed = new ArrayList<>();
            try (Stream<Post> stream = db.post().streamMany(f -> f.orderBy(o -> o.id(SortOrder.ASC)).chunkSize(1))) {
                stream.forEach(p -> streamed.add(p.title()));
            }
            expect(streamed, List.of("First", "Second", "Third", "Orphan"), "streamMany");

            List<Post> updated = db.post().update(u -> u.where(w -> w.id(3)).data(d -> d.views(6)));
            expect(updated.stream().map(Post::views).toList(), List.of(6), "update");
            Post deleted = db.post().delete(d -> d.where(w -> w.id(4)));
            expect(deleted.title(), "Orphan", "delete");

            expect(db.post().findMany(f -> f.where(w -> w.viewsGt(1000))), List.of(), "empty result");

            expect(db.post().rawQuery("SELECT title, view_count FROM posts ORDER BY id").stream()
                    .map(JsonNode::toString).toList(),
                List.of("{\"title\":\"First\",\"view_count\":10}", "{\"title\":\"Second\",\"view_count\":25}",
                    "{\"title\":\"Third\",\"view_count\":6}"), "rawQuery");

            List<JsonNode> results = db.transactionBatch(List.of(
                new TransactionBatchOperation("query.create", params(
                    "{\"model\":\"Post\",\"data\":{\"id\":5,\"title\":\"Batched\",\"views\":1,\"authorId\":3}}")),
                new TransactionBatchOperation("query.count", params("{\"model\":\"Post\"}")),
                new TransactionBatchOperation("query.findMany", params(
                    "{\"model\":\"Author\",\"args\":{\"where\":{\"id\":3},\"include\":{\"posts\":true}}}"))
            ));
            expect(results.stream().map(JsonNode::toString).toList(), List.of(
                "{\"count\":1,\"data\":[{\"posts__id\":5,\"posts__title\":\"Batched\","
                    + "\"posts__view_count\":1,\"posts__author_id\":3}]}",
                "{\"count\":4}",
                "{\"data\":[{\"authors__id\":3,\"authors__name\":\"Carol\",\"authors__email\":null,"
                    + "\"posts_json\":[{\"id\":5,\"title\":\"Batched\",\"views\":1,\"authorId\":3}]}]}"
            ), "transactionBatch");

            System.out.println("rows=ok");
        }
    }
}
