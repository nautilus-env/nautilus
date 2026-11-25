package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.dsl.SortOrder;
import com.acme.db.model.Author;
import com.acme.db.model.AuthorProjection;
import com.acme.db.model.AuthorRelationCount;
import com.acme.db.model.Post;
import com.acme.db.model.PostRelationCount;
import java.util.List;
import java.util.Objects;
import java.util.stream.Stream;

public final class RelationCountsE2e {
    private RelationCountsE2e() {
    }

    private static void expect(Object actual, Object expected, String label) {
        if (!Objects.equals(actual, expected)) {
            throw new AssertionError(label + ": expected " + expected + ", got " + actual);
        }
    }

    public static void main(String[] args) throws Exception {
        NautilusOptions options = new NautilusOptions();
        String enginePath = System.getenv("NAUTILUS_BIN");
        if (enginePath != null && !enginePath.isBlank()) {
            options.enginePath(enginePath);
        }

        try (Nautilus db = new Nautilus(options)) {
            db.author().rawQuery("CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL, "
                + "invited_by_id INTEGER REFERENCES authors(id))");
            db.post().rawQuery("CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT NOT NULL, "
                + "author_id INTEGER NOT NULL REFERENCES authors(id))");
            db.comment().rawQuery("CREATE TABLE comments (id INTEGER PRIMARY KEY, body TEXT NOT NULL, "
                + "post_id INTEGER NOT NULL REFERENCES posts(id))");
            db.author().create(c -> c.id(1).name("ada"));
            db.author().create(c -> c.id(2).name("bob").invitedById(1));
            db.author().create(c -> c.id(3).name("cy").invitedById(1));
            db.post().create(c -> c.id(10).title("a1").authorId(1));
            db.post().create(c -> c.id(11).title("a2").authorId(1));
            db.post().create(c -> c.id(20).title("b1").authorId(2));
            db.comment().create(c -> c.id(100).postId(10).body("nice"));
            db.comment().create(c -> c.id(101).postId(10).body("again"));
            db.comment().create(c -> c.id(102).postId(20).body("ok"));

            List<AuthorRelationCount> all = db.author()
                .findMany(f -> f.include(i -> i.relationCount()).orderBy(o -> o.id(SortOrder.ASC)))
                .stream().map(Author::relationCount).toList();
            expect(all, List.of(
                new AuthorRelationCount(2L, 2L),
                new AuthorRelationCount(0L, 1L),
                new AuthorRelationCount(0L, 0L)), "every relation");

            List<AuthorRelationCount> filtered = db.author()
                .findMany(f -> f.include(i -> i.relationCount(c -> c.invitedAuthors(w -> w.nameStartsWith("b"))))
                    .orderBy(o -> o.id(SortOrder.ASC)))
                .stream().map(Author::relationCount).toList();
            expect(filtered, List.of(
                new AuthorRelationCount(1L, null),
                new AuthorRelationCount(0L, null),
                new AuthorRelationCount(0L, null)), "filtered self relation");

            Author ada = db.author().findFirst(f -> f.where(w -> w.id(1))
                .include(i -> i.posts(p -> p.include(n -> n.relationCount()).orderBy(o -> o.id(SortOrder.ASC)))));
            expect(ada.posts().stream().map(Post::relationCount).toList(),
                List.of(new PostRelationCount(2L), new PostRelationCount(0L)), "counts of included posts");

            List<AuthorProjection> rows = db.author().findManySelect(f -> f
                .select(s -> s.name().relationCount(c -> c.posts()))
                .orderBy(o -> o.posts(r -> r.count(SortOrder.DESC)))
                .orderBy(o -> o.id(SortOrder.ASC)));
            expect(rows.stream().map(AuthorProjection::name).toList(), List.of("ada", "bob", "cy"), "ordered by count");
            expect(rows.stream().map(row -> row.relationCount().posts()).toList(), List.of(2L, 1L, 0L), "projected counts");
            expect(rows.get(0).hasRelationCount(), true, "projection has counts");

            List<Integer> ordered = db.post()
                .findMany(f -> f.orderBy(o -> o.comments(r -> r.count(SortOrder.DESC))).orderBy(o -> o.id(SortOrder.ASC)))
                .stream().map(Post::id).toList();
            expect(ordered, List.of(10, 20, 11), "posts by comment count");
            expect(db.post().findFirst(f -> f.where(w -> w.id(10))).relationCount(), null, "no counts asked");

            Author unique = db.author().findUnique(f -> f.where(w -> w.id(1)).include(i -> i.relationCount()));
            expect(unique.relationCount().invitedAuthors(), 2L, "findUnique");
            try (Stream<Author> stream = db.author().streamMany(f -> f
                    .include(i -> i.relationCount(c -> c.posts()))
                    .orderBy(o -> o.id(SortOrder.ASC))
                    .chunkSize(1))) {
                expect(stream.map(author -> author.relationCount().posts()).toList(), List.of(2L, 1L, 0L), "stream");
            }
            System.out.println("relation_counts=ok");
        }
    }
}
