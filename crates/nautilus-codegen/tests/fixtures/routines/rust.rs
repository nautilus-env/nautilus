use nautilus_client::{Client, P10rAddress, P10rMood, P10rPost, P10rPostCountArgs, TransactionOptions};
use nautilus_connector::PgExecutor;
use nautilus_core::FindManyArgs;
use nautilus_dialect::Sql;
use rust_decimal::Decimal;
use std::str::FromStr;
use time::{Date, Month, PrimitiveDateTime, Time};

const CLEANUP: &[&str] = &[
    "DO $$ DECLARE r record; BEGIN FOR r IN SELECT p.oid::regprocedure AS sig, p.prokind \
     FROM pg_proc p WHERE p.proname LIKE 'p10r\\_%' AND p.pronamespace = 'public'::regnamespace \
     LOOP EXECUTE format('DROP %s %s CASCADE', CASE r.prokind WHEN 'p' THEN 'PROCEDURE' \
     ELSE 'FUNCTION' END, r.sig); END LOOP; END $$",
    "DROP TABLE IF EXISTS p10r_posts CASCADE",
    "DROP TYPE IF EXISTS p10r_address CASCADE",
    "DROP TYPE IF EXISTS p10r_mood CASCADE",
];

const SETUP: &[&str] = &[
    "CREATE TYPE p10r_mood AS ENUM ('Happy', 'grumpy-ish')",
    "CREATE TYPE p10r_address AS (street text, zip integer)",
    "CREATE TABLE p10r_posts (id bigserial PRIMARY KEY, title text NOT NULL, \
     mood p10r_mood NOT NULL, score numeric(10, 2) NOT NULL, created_at timestamp(3) NOT NULL, \
     tags text[] NOT NULL, secret text)",
    "CREATE FUNCTION p10r_posts_by_mood(wanted p10r_mood, max_rows integer DEFAULT 10) \
     RETURNS SETOF p10r_posts LANGUAGE sql STABLE \
     AS $$ SELECT * FROM p10r_posts WHERE mood = wanted ORDER BY id LIMIT max_rows $$",
    "CREATE FUNCTION p10r_post(post_id bigint) RETURNS p10r_posts LANGUAGE sql \
     AS $$ SELECT * FROM p10r_posts WHERE id = post_id $$",
    "CREATE FUNCTION p10r_title(prefix text DEFAULT 'untitled') RETURNS text LANGUAGE sql \
     AS $$ SELECT prefix || '!' $$",
    "CREATE FUNCTION p10r_mood_of(post_id bigint) RETURNS p10r_mood LANGUAGE sql \
     AS $$ SELECT mood FROM p10r_posts WHERE id = post_id $$",
    "CREATE FUNCTION p10r_moods() RETURNS p10r_mood[] LANGUAGE sql \
     AS $$ SELECT array_agg(mood ORDER BY id) FROM p10r_posts $$",
    "CREATE FUNCTION p10r_total(extra numeric DEFAULT 0) RETURNS numeric LANGUAGE sql \
     AS $$ SELECT coalesce(sum(score), 0) + extra FROM p10r_posts $$",
    "CREATE FUNCTION p10r_later(at timestamp, days integer) RETURNS timestamp LANGUAGE sql \
     AS $$ SELECT at + make_interval(days => days) $$",
    "CREATE FUNCTION p10r_address(street text) RETURNS p10r_address LANGUAGE sql \
     AS $$ SELECT ROW(street, 12345)::p10r_address $$",
    "CREATE FUNCTION p10r_street(a p10r_address) RETURNS text LANGUAGE sql \
     AS $$ SELECT (a).street || '/' || coalesce((a).zip::text, '-') $$",
    "CREATE FUNCTION p10r_count(items text[], moods p10r_mood[] DEFAULT '{}') RETURNS integer \
     LANGUAGE sql \
     AS $$ SELECT coalesce(array_length(items, 1), 0) * 10 + coalesce(array_length(moods, 1), 0) $$",
    "CREATE FUNCTION p10r_find(x integer) RETURNS text LANGUAGE sql AS $$ SELECT 'int ' || x $$",
    "CREATE FUNCTION p10r_find(x text) RETURNS text LANGUAGE sql AS $$ SELECT 'text ' || x $$",
    "CREATE FUNCTION p10r_find(x integer, y integer) RETURNS text LANGUAGE sql \
     AS $$ SELECT 'two ' || (x + y) $$",
    "CREATE FUNCTION p10r_words(body text) RETURNS tsvector LANGUAGE sql \
     AS $$ SELECT to_tsvector('simple', body) $$",
    "CREATE FUNCTION p10r_nothing() RETURNS void LANGUAGE sql AS $$ SELECT 1 $$",
    "CREATE PROCEDURE p10r_add(new_title text, m p10r_mood DEFAULT 'Happy') LANGUAGE plpgsql \
     AS $$ BEGIN INSERT INTO p10r_posts (title, mood, score, created_at, tags) \
     VALUES (new_title, m, 1, '2026-01-01', '{}'); END; $$",
    "CREATE PROCEDURE p10r_add_and_commit(new_title text) LANGUAGE plpgsql \
     AS $$ BEGIN INSERT INTO p10r_posts (title, mood, score, created_at, tags) \
     VALUES (new_title, 'Happy', 1, '2026-01-01', '{}'); COMMIT; END; $$",
];

async fn sql(client: &Client<PgExecutor>, statements: &[&str]) {
    for statement in statements {
        nautilus_client::execute_all(client.executor(), &Sql::new(*statement, vec![]))
            .await
            .unwrap();
    }
}

fn datetime(day: u8, hour: u8, minute: u8) -> PrimitiveDateTime {
    PrimitiveDateTime::new(
        Date::from_calendar_date(2026, Month::January, day).unwrap(),
        Time::from_hms(hour, minute, 0).unwrap(),
    )
}

fn decimal(text: &str) -> Decimal {
    Decimal::from_str(text).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn routines_are_called_in_process() {
    let client = Client::postgres(&std::env::var("NAUTILUS_TEST_POSTGRES_URL").unwrap())
        .await
        .unwrap();
    sql(&client, CLEANUP).await;
    sql(&client, SETUP).await;
    let result = checks(&client).await;
    sql(&client, CLEANUP).await;
    result.unwrap();
}

async fn checks(client: &Client<PgExecutor>) -> Result<(), Box<dyn std::error::Error>> {
    let functions = client.functions();
    let procedures = client.procedures();

    procedures.p10r_add("first").m(P10rMood::Grumpy).await?;
    procedures.p10r_add("second").await?;
    procedures.p10r_add_and_commit("third").await?;

    let grumpy = functions.p10r_posts_by_mood(P10rMood::Grumpy).await?;
    assert_eq!(grumpy.len(), 1);
    assert_eq!(grumpy[0].title, "first");
    assert_eq!(grumpy[0].mood, P10rMood::Grumpy);
    assert_eq!(grumpy[0].score, decimal("1.00"));
    assert_eq!(grumpy[0].created_at, datetime(1, 0, 0));
    assert_eq!(grumpy[0].tags, Vec::<String>::new());
    assert_eq!(grumpy[0].secret, None);
    let happy = functions.p10r_posts_by_mood(P10rMood::Happy).max_rows(1).await?;
    assert_eq!(happy.len(), 1);
    assert_eq!(happy[0].title, "second");

    let post = functions.p10r_post(grumpy[0].id).await?.expect("post");
    assert_eq!(post.title, "first");
    assert!(functions.p10r_post(-1).await?.is_none());

    assert_eq!(functions.p10r_title().await?.as_deref(), Some("untitled!"));
    assert_eq!(functions.p10r_title().prefix("hi").await?.as_deref(), Some("hi!"));
    assert_eq!(functions.p10r_title().prefix(Some("o")).await?.as_deref(), Some("o!"));
    assert_eq!(functions.p10r_title().prefix(None::<String>).await?, None);
    assert_eq!(
        functions.p10r_title().prefix("a").prefix("b").exec().await?.as_deref(),
        Some("b!")
    );

    assert_eq!(functions.p10r_mood_of(grumpy[0].id).await?, Some(P10rMood::Grumpy));
    assert_eq!(functions.p10r_mood_of(-1).await?, None);
    assert_eq!(functions.p10r_mood_of(None).await?, None);
    assert_eq!(
        functions.p10r_moods().await?,
        Some(vec![
            Some(P10rMood::Grumpy),
            Some(P10rMood::Happy),
            Some(P10rMood::Happy)
        ])
    );

    assert_eq!(functions.p10r_total().await?, Some(decimal("3.00")));
    assert_eq!(
        functions.p10r_total().extra(decimal("0.5")).await?,
        Some(decimal("3.50"))
    );
    assert_eq!(
        functions.p10r_later(datetime(1, 10, 30), 2).await?,
        Some(datetime(3, 10, 30))
    );

    assert_eq!(
        functions.p10r_address("Main").await?,
        Some(P10rAddress {
            street: "Main".to_string(),
            zip: Some(12345)
        })
    );
    let elm = P10rAddress {
        street: "Elm".to_string(),
        zip: None,
    };
    assert_eq!(functions.p10r_street(elm).await?.as_deref(), Some("Elm/-"));

    assert_eq!(functions.p10r_count(vec!["a", "b"]).await?, Some(20));
    assert_eq!(
        functions
            .p10r_count(vec!["a".to_string()])
            .moods(vec![P10rMood::Happy, P10rMood::Grumpy])
            .await?,
        Some(12)
    );
    assert_eq!(functions.p10r_count(None::<Vec<String>>).await?, Some(0));

    assert_eq!(functions.p10r_find(4).await?.as_deref(), Some("int 4"));
    assert_eq!(functions.p10r_find_text("x").await?.as_deref(), Some("text x"));
    assert_eq!(functions.p10r_find_two(1, 2).await?.as_deref(), Some("two 3"));
    assert_eq!(functions.p10r_find(None).await?, None);

    assert_eq!(
        functions.p10r_words("b a").await?.as_deref(),
        Some("'a':2 'b':1")
    );
    functions.p10r_nothing().await?;

    let rolled_back = client
        .transaction(TransactionOptions::default(), |tx| async move {
            tx.procedures().p10r_add("in tx").await?;
            let seen = tx
                .functions()
                .p10r_posts_by_mood(P10rMood::Happy)
                .max_rows(100)
                .await?;
            assert_eq!(seen.len(), 3);
            Err::<(), _>(nautilus_core::Error::Other("undo".into()).into())
        })
        .await;
    assert!(rolled_back.is_err());
    assert_eq!(
        functions
            .p10r_posts_by_mood(P10rMood::Happy)
            .max_rows(100)
            .await?
            .len(),
        2
    );

    let committed = client
        .transaction(TransactionOptions::default(), |tx| async move {
            tx.procedures().p10r_add_and_commit("nope").await?;
            Ok(())
        })
        .await;
    let error = committed.expect_err("COMMIT inside a transaction").to_string();
    assert!(error.contains("invalid transaction termination"), "{error}");

    let posts = P10rPost::nautilus(client);
    let happy = || functions.p10r_posts_by_mood(P10rMood::Happy).max_rows(100).source();
    let read = posts
        .find_many(FindManyArgs {
            source: Some(happy()),
            where_: Some(P10rPost::title().starts_with("s")),
            order_by: vec![P10rPost::id().asc()],
            ..Default::default()
        })
        .await?;
    assert_eq!(read.iter().map(|post| post.title.as_str()).collect::<Vec<_>>(), ["second"]);
    let counted = posts
        .count(P10rPostCountArgs {
            source: Some(happy()),
            ..Default::default()
        })
        .await?;
    assert_eq!(counted, 2);
    let first = posts
        .find_first(FindManyArgs {
            source: Some(functions.p10r_post(grumpy[0].id).source()),
            ..Default::default()
        })
        .await?;
    assert_eq!(first.map(|post| post.title).as_deref(), Some("first"));
    let missing = posts
        .find_first(FindManyArgs {
            source: Some(functions.p10r_post(-1).source()),
            ..Default::default()
        })
        .await?;
    assert!(missing.is_none(), "{missing:?}");
    let streamed = posts.stream_many(FindManyArgs {
        source: Some(happy()),
        ..Default::default()
    });
    let error = streamed.err().expect("stream_many refuses a source").to_string();
    assert!(error.contains("stream_many"), "{error}");
    Ok(())
}
