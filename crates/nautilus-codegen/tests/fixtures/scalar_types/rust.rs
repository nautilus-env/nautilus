use futures::FutureExt;
use nautilus_client::{
    Client, EngineMode, Host, HostCreateEntry, HostCreateInput, HostUpdateArgs, HostUpdateInput,
    ListUpdate,
};
use nautilus_connector::PgExecutor;
use nautilus_core::{Cidr, Expr, FindManyArgs, FindUniqueArgs, Inet, Interval, Value};
use nautilus_dialect::Sql;
use std::panic::AssertUnwindSafe;
use time::{Date, Month, OffsetDateTime, Time, UtcOffset};

const HOUR: i64 = 3_600_000_000;

async fn sql(client: &Client<PgExecutor>, text: &str) {
    nautilus_client::execute_all(
        client.executor(),
        &Sql::new(text, vec![]),
    )
    .await
    .unwrap();
}

fn day() -> Date {
    Date::from_calendar_date(2026, Month::January, 2).unwrap()
}

fn at() -> OffsetDateTime {
    day()
        .with_time(Time::from_hms(5, 4, 5).unwrap())
        .assume_offset(UtcOffset::from_hms(2, 0, 0).unwrap())
}

fn check(row: &Host) {
    assert_eq!(row.day, day());
    assert_eq!(row.clock, Some(Time::from_hms(3, 4, 5).unwrap()));
    assert_eq!(row.at, at());
    assert_eq!(row.at.offset(), UtcOffset::UTC, "read back in UTC");
    assert_eq!(row.address.as_str(), "192.168.1.5/24");
    assert_eq!(row.network.as_ref().map(Cidr::as_str), Some("10.0.0.0/8"));
    assert_eq!(row.uptime, Interval::new(1, 2, 3 * HOUR));
    assert_eq!(row.windows, vec![Interval::new(0, 0, HOUR), Interval::new(0, 1, 0)]);
    assert_eq!(row.ratios, vec![0.1f32, 0.25]);
    assert_eq!(row.seats, 7i16);
    assert_eq!(row.ratio, 0.1f32);
}

#[tokio::test]
async fn new_scalars_work_in_direct_and_embedded_modes() {
    let client = Client::postgres(&std::env::var("NAUTILUS_TEST_POSTGRES_URL").unwrap())
        .await
        .unwrap();
    sql(&client, "CREATE TABLE \"__TABLE__\" (id INTEGER PRIMARY KEY, day DATE NOT NULL, clock TIME, at TIMESTAMPTZ NOT NULL, address INET NOT NULL, network CIDR, uptime INTERVAL NOT NULL, windows INTERVAL[] NOT NULL, ratios REAL[] NOT NULL, seats SMALLINT NOT NULL, ratio REAL NOT NULL, ranks SMALLINT[], codes VARCHAR(4)[])").await;
    let result = AssertUnwindSafe(async {
        for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
            sql(&client, "TRUNCATE TABLE \"__TABLE__\"").await;
            let client = client.clone().with_engine_mode(mode);
            let host = Host::nautilus(&client);
            let created = host
                .create(HostCreateInput {
                    id: Some(1),
                    day: Some(day()),
                    clock: Some(Some(Time::from_hms(3, 4, 5).unwrap())),
                    at: Some(at()),
                    address: Some(Inet::new("192.168.1.5/24")),
                    network: Some(Some(Cidr::new("10.0.0.0/8"))),
                    uptime: Some(Interval::new(1, 2, 3 * HOUR)),
                    windows: Some(vec![Interval::new(0, 0, HOUR), Interval::new(0, 1, 0)]),
                    ratios: Some(vec![0.1, 0.25]),
                    seats: Some(7),
                    ratio: Some(0.1),
                    ranks: Some(vec![7, 8]),
                    codes: Some(vec!["ab".to_string()]),
                })
                .await
                .unwrap();
            check(&created);
            check(
                &host
                    .find_unique(FindUniqueArgs::new(Host::id().eq(1)))
                    .await
                    .unwrap()
                    .unwrap(),
            );

            let matching = host
                .find_many(FindManyArgs {
                    where_: Some(
                        Host::address()
                            .eq(Inet::new("192.168.1.5/24"))
                            .and(Host::ratio().eq(0.1f32))
                            .and(Host::day().eq(day()))
                            .and(
                                Expr::from(Host::uptime())
                                    .gt(Expr::param(Value::from(Interval::new(0, 0, 2 * HOUR)))),
                            ),
                    ),
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(matching.len(), 1, "{mode:?}");

            let listed = host
                .find_many(FindManyArgs {
                    where_: Some(
                        Host::ranks()
                            .has(8)
                            .and(Host::codes().has_some(vec!["zz".to_string(), "ab".to_string()]))
                            .and(!Host::ranks().has_every(vec![7, 9])),
                    ),
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(listed.len(), 1, "{mode:?}");

            let rows = host
                .create_many(vec![HostCreateEntry {
                    id: 2,
                    day: day(),
                    clock: None,
                    at: at(),
                    address: Inet::new("::1"),
                    network: None,
                    uptime: Interval::new(0, 0, -HOUR),
                    windows: vec![],
                    ratios: vec![0.5],
                    seats: -3,
                    ratio: 2.5,
                    ranks: vec![],
                    codes: vec![],
                }])
                .await
                .unwrap();
            assert_eq!(rows[0].address.as_str(), "::1");
            assert_eq!(rows[0].ratios, vec![0.5f32]);

            let updated = host
                .update(HostUpdateArgs {
                    where_: Some(Host::id().eq(2)),
                    data: HostUpdateInput {
                        uptime: Some(Interval::new(-1, 0, 0)),
                        ratios: Some(vec![0.1, 0.2].into()),
                        ranks: Some(ListUpdate::Push(vec![9])),
                        codes: Some(ListUpdate::Push(vec!["cd".to_string()])),
                        ..Default::default()
                    },
                })
                .await
                .unwrap();
            assert_eq!(updated[0].uptime, Interval::new(-1, 0, 0));
            assert_eq!(updated[0].ratios, vec![0.1f32, 0.2]);
            assert_eq!(updated[0].ranks, vec![9i16]);
            assert_eq!(updated[0].codes, vec!["cd".to_string()]);
            let pushed = host
                .count(nautilus_client::HostCountArgs {
                    where_: Some(Host::ranks().is_empty()),
                    ..Default::default()
                })
                .await;
            if mode != EngineMode::Never {
                assert_eq!(pushed.unwrap(), 0, "{mode:?}");
            }
        }
    })
    .catch_unwind()
    .await;
    sql(&client, "DROP TABLE \"__TABLE__\"").await;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
