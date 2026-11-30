package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.dsl.SortOrder;
import com.acme.db.model.Article;
import com.acme.db.model.Member;
import java.util.Arrays;
import java.util.List;
import java.util.Objects;
import java.util.stream.Stream;

public final class OmitE2e {
    private OmitE2e() {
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
            db.executeRaw("CREATE TABLE members (id INTEGER PRIMARY KEY, email TEXT NOT NULL, "
                + "display_name TEXT NOT NULL, password_hash TEXT NOT NULL, api_token TEXT, tags TEXT)");
            db.executeRaw("CREATE TABLE articles (id INTEGER PRIMARY KEY, title TEXT NOT NULL, "
                + "body TEXT NOT NULL, member_id INTEGER NOT NULL REFERENCES members(id))");

            Member ada = db.member().create(c -> c.id(1).email("ada@x.io").displayName("Ada")
                .passwordHash("h1").apiToken("t1").tags(List.of("a", "b")));
            expect(Arrays.asList(ada.displayName(), ada.passwordHash(), ada.apiToken(), ada.tags()),
                Arrays.asList("Ada", null, null, null), "create leaves @omit fields out");
            Member bob = db.member().create(c -> c.id(2).email("bob@x.io").displayName("Bob")
                .passwordHash("h2").tags(List.of()), o -> o.passwordHash(false).tags(false));
            expect(Arrays.asList(bob.passwordHash(), bob.tags()), Arrays.asList("h2", List.of()), "create with omit");
            List<Member> made = db.member().createMany(List.of(new com.acme.db.dsl.MemberDsl.CreateInput()
                .id(3).email("cy@x.io").displayName("Cy").passwordHash("h3")), o -> o.email());
            expect(made.get(0).email(), null, "createMany with omit");
            db.article().create(c -> c.id(10).memberId(1).title("a1").body("body 10"));
            db.article().create(c -> c.id(11).memberId(1).title("a2").body("body 11"));
            db.article().create(c -> c.id(20).memberId(2).title("b1").body("body 20"));

            List<Member> members = db.member().findMany(f -> f.orderBy(o -> o.id(SortOrder.ASC)));
            expect(members.stream().map(Member::passwordHash).toList(), Arrays.asList(null, null, null), "reads");
            expect(members.stream().map(Member::displayName).toList(), List.of("Ada", "Bob", "Cy"), "read fields");
            Member restored = db.member().findFirst(f -> f.where(w -> w.passwordHash("h1"))
                .omit(o -> o.passwordHash(false).apiToken(false).tags(false).displayName()));
            expect(Arrays.asList(restored.passwordHash(), restored.apiToken(), restored.tags(), restored.displayName()),
                Arrays.asList("h1", "t1", List.of("a", "b"), null), "omit brings back and leaves out");
            Member unique = db.member().findUnique(f -> f.where(w -> w.id(2)).omit(o -> o.passwordHash(false)));
            expect(unique.passwordHash(), "h2", "findUnique with omit");
            expect(db.member().findUniqueOrThrow(f -> f.where(w -> w.id(2))).passwordHash(), null, "findUnique");

            Member withPosts = db.member().findFirst(f -> f.where(w -> w.id(1)).include(i -> i.posts(p -> p
                .orderBy(o -> o.id(SortOrder.ASC))
                .omit(o -> o.body(false).memberId(false).title()))));
            expect(withPosts.posts().stream().map(a -> Arrays.asList(a.id(), a.title(), a.body(), a.memberId())).toList(),
                List.of(Arrays.asList(10, null, "body 10", 1), Arrays.asList(11, null, "body 11", 1)), "include omit");
            Member plainPosts = db.member().findFirst(f -> f.where(w -> w.id(1))
                .include(i -> i.posts(p -> p.orderBy(o -> o.id(SortOrder.ASC)))));
            expect(plainPosts.posts().stream().map(a -> Arrays.asList(a.id(), a.body(), a.memberId())).toList(),
                List.of(Arrays.asList(10, null, null), Arrays.asList(11, null, null)), "include grouping key");
            List<Article> authored = db.article().findMany(f -> f.orderBy(o -> o.id(SortOrder.ASC))
                .include(i -> i.member(m -> m.omit(o -> o.passwordHash(false)))));
            expect(authored.stream().map(a -> Arrays.asList(a.memberId(), a.member().id(), a.member().passwordHash())).toList(),
                List.of(Arrays.asList(null, 1, "h1"), Arrays.asList(null, 1, "h1"), Arrays.asList(null, 2, "h2")),
                "to-one include whose key is @omit");

            try (Stream<Member> stream = db.member().streamMany(f -> f.orderBy(o -> o.id(SortOrder.ASC))
                    .omit(o -> o.passwordHash(false)).chunkSize(1))) {
                expect(stream.map(Member::passwordHash).toList(), List.of("h1", "h2", "h3"), "stream");
            }

            List<Member> updated = db.member().update(u -> u.where(w -> w.id(3)).data(d -> d.apiToken("t3"))
                .omit(o -> o.apiToken(false)));
            expect(updated.get(0).apiToken(), "t3", "update with omit");
            expect(db.member().update(u -> u.where(w -> w.id(3)).data(d -> d.apiToken("t3b"))).get(0).apiToken(),
                null, "update");
            Member upserted = db.member().upsert(u -> u.where(w -> w.id(4))
                .create(c -> c.id(4).email("di@x.io").displayName("Di").passwordHash("h4"))
                .update(d -> d.displayName("Dee"))
                .omit(o -> o.passwordHash(false)));
            expect(upserted.passwordHash(), "h4", "upsert with omit");
            Member updatedWithPosts = db.member().upsert(u -> u.where(w -> w.id(1))
                .create(c -> c.id(1).email("ada@x.io").displayName("Ada").passwordHash("h1"))
                .update(d -> d.displayName("Adele"))
                .omit(o -> o.passwordHash(false))
                .include(i -> i.posts(p -> p.where(w -> w.id(10))).relationCount()));
            expect(updatedWithPosts.displayName(), "Adele", "upsert updated the row");
            expect(updatedWithPosts.passwordHash(), "h1", "upsert with include and omit");
            expect(updatedWithPosts.posts().stream().map(Article::id).toList(), List.of(10), "upsert with filtered posts");
            expect(updatedWithPosts.relationCount().posts().longValue(), 2L, "upsert with relation count");
            Article insertedWithMember = db.article().upsert(u -> u.where(w -> w.id(40))
                .create(c -> c.id(40).memberId(4).title("new article").body("new body"))
                .include(i -> i.member()));
            expect(insertedWithMember.member().id(), 4, "upsert with a to-one include on insert");
            Article deleted = db.article().delete(d -> d.where(w -> w.id(20)).omit(o -> o.body(false)));
            expect(Arrays.asList(deleted.body(), deleted.memberId()), Arrays.asList("body 20", null), "delete with omit");
            expect(db.article().deleteMany(d -> d.where(w -> w.id(11)).omit(o -> o.memberId(false))), 1L,
                "deleteMany ignores omit");
            System.out.println("omit=ok");
        }
    }
}
