package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.dsl.PlayerDsl;
import com.acme.db.dsl.SortOrder;
import com.acme.db.dsl.TeamDsl;
import com.acme.db.enums.Role;
import com.acme.db.internal.JsonSupport;
import com.acme.db.model.Player;
import com.acme.db.model.Team;
import com.fasterxml.jackson.databind.node.ObjectNode;
import java.util.List;
import java.util.Objects;
import java.util.function.Consumer;

public final class ListFiltersE2e {
    private ListFiltersE2e() {
    }

    private static void expect(Object actual, Object expected, String label) {
        if (!Objects.equals(actual, expected)) {
            throw new AssertionError(label + ": expected " + expected + ", got " + actual);
        }
    }

    private static List<Integer> ids(Nautilus db, Consumer<PlayerDsl.Where> where) {
        return db.player()
            .findMany(f -> f.where(where).orderBy(o -> o.id(SortOrder.ASC)))
            .stream()
            .map(Player::id)
            .toList();
    }

    private static Player update(Nautilus db, int id, Consumer<PlayerDsl.UpdateInput> data) {
        List<Player> rows = db.player().update(u -> u.where(w -> w.id(id)).data(data));
        expect(rows.size(), 1, "updated rows");
        return rows.get(0);
    }

    public static void main(String[] args) throws Exception {
        NautilusOptions options = new NautilusOptions();
        String enginePath = System.getenv("NAUTILUS_BIN");
        if (enginePath != null && !enginePath.isBlank()) {
            options.enginePath(enginePath);
        }

        try (Nautilus db = new Nautilus(options)) {
            db.team().rawQuery("CREATE TABLE teams (id INTEGER PRIMARY KEY, name TEXT NOT NULL)");
            db.player().rawQuery("CREATE TABLE players (id INTEGER PRIMARY KEY, team_id INTEGER REFERENCES teams(id), "
                + "tags TEXT, roles TEXT, scores TEXT)");
            db.team().createMany(List.of(
                new TeamDsl.CreateInput().id(1).name("red"),
                new TeamDsl.CreateInput().id(2).name("blue")
            ));
            db.player().createMany(List.of(
                new PlayerDsl.CreateInput().id(1).teamId(1).tags(List.of("rust", "go"))
                    .roles(List.of(Role.ADMIN)).scores(List.of(1, 2)),
                new PlayerDsl.CreateInput().id(2).teamId(1).tags(List.of("python"))
                    .roles(List.of(Role.MEMBER, Role.ADMIN)).scores(List.of(3)),
                new PlayerDsl.CreateInput().id(3).teamId(2).tags(List.of()).roles(List.of()).scores(List.of())
            ));
            db.player().create(c -> c.id(4).teamId(2));

            expect(ids(db, w -> w.tagsHas("rust")), List.of(1), "has");
            expect(ids(db, w -> w.not(n -> n.tagsHas("rust"))), List.of(2, 3, 4), "not has");
            expect(ids(db, w -> w.tagsHasEvery(List.of("go", "rust"))), List.of(1), "hasEvery");
            expect(ids(db, w -> w.tagsHasSome(List.of("go", "python"))), List.of(1, 2), "hasSome");
            expect(ids(db, w -> w.tagsIsEmpty(true)), List.of(3, 4), "isEmpty");
            expect(ids(db, w -> w.tagsIsEmpty(false)), List.of(1, 2), "not isEmpty");
            expect(ids(db, w -> w.rolesHas(Role.MEMBER)), List.of(2), "enum has");
            expect(ids(db, w -> w.rolesHasEvery(List.of(Role.ADMIN, Role.MEMBER))), List.of(2), "enum hasEvery");
            expect(ids(db, w -> w.scoresHasSome(List.of(2, 3))), List.of(1, 2), "int hasSome");
            expect(ids(db, w -> w.tagsHas("go").tagsIsEmpty(false)), List.of(1), "two operators");
            ObjectNode some = JsonSupport.object();
            some.putObject("players").putObject("some").putObject("tags").put("has", "python");
            expect(db.team().findMany(f -> f.where(w -> w.raw(some))).stream().map(Team::id).toList(),
                List.of(1), "relation");
            expect(db.player().count(c -> c.where(w -> w.rolesIsEmpty(false))), 2L, "count");

            Player row = update(db, 1, d -> d.tagsPush("c").rolesPush(List.of(Role.MEMBER)).scoresPush(List.of(7, 8)));
            expect(row.tags(), List.of("rust", "go", "c"), "push one");
            expect(row.roles(), List.of(Role.ADMIN, Role.MEMBER), "push enum");
            expect(row.scores(), List.of(1, 2, 7, 8), "push list");
            expect(update(db, 4, d -> d.tagsPush("x")).tags(), List.of("x"), "push on a list never written");
            expect(update(db, 3, d -> d.tags(List.of("s"))).tags(), List.of("s"), "set");
            expect(db.player().updateMany(u -> u.where(w -> w.tagsHas("x")).data(d -> d.tagsPush("many"))), 1L, "updateMany");
            Player upserted = db.player().upsert(u -> u.where(w -> w.id(2)).create(c -> c.id(2))
                .update(d -> d.tagsPush(List.of("a", "b"))));
            expect(upserted.tags(), List.of("python", "a", "b"), "upsert");
            expect(ids(db, w -> w.tagsHas("many")), List.of(4), "pushed by updateMany");
            System.out.println("list_filters=ok");
        }
    }
}
