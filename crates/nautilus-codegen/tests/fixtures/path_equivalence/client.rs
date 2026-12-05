use super::{assert_user, fixture, input, user_value};
use nautilus_client::{
    Account, AccountCreateEntry, AccountCreateInput, AccountDeleteArgs, AccountUpdateArgs, AccountUpdateInput,
    AccountUpsertArgs, EngineMode, EventControl, EventPhase, Ticket, TicketCreateInput, User,
    UserCountArgs,
    UserCreateEventContext, UserUpdateArgs, UserUpdateEventContext, UserUpdateInput,
    UserUpsertArgs,
};
use nautilus_core::{FindManyArgs, FindUniqueArgs};
use serde_json::json;
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn json_composites_write_schema_keys_and_read_legacy_keys_in_every_mode() {
    use nautilus_client::{Address, Parcel, ParcelCreateInput};
    use nautilus_core::Value;

    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let (_state, client, _dir) = fixture().await;
        let client = client.with_engine_mode(mode);
        let parcels = Parcel::nautilus(&client);
        let address = Address {
            zip_code: 50123,
            delivery_note: Some("door".into()),
            self_: Some(7),
        };
        parcels
            .create(ParcelCreateInput {
                id: Some(1),
                address: Some(address.clone()),
            })
            .await
            .unwrap();
        let rows = client.query_raw(
            "SELECT json_extract(address, '$.zipCode') AS zip, json_extract(address, '$.deliveryNote') AS note, json_extract(address, '$.self') AS keyword FROM Parcel WHERE id = 1",
            vec![],
        ).await.unwrap();
        assert_eq!(rows[0]["zip"], json!(50123), "{mode:?}");
        assert_eq!(rows[0]["note"], json!("door"), "{mode:?}");
        assert_eq!(rows[0]["keyword"], json!(7), "{mode:?}");

        for (id, object) in [
            (2, r#"{"zipCode":50123,"deliveryNote":"door","self":7}"#),
            (3, r#"{"zip_code":50123,"delivery_note":"door","self_":7}"#),
        ] {
            client
                .execute_raw(
                    "INSERT INTO Parcel (id, address) VALUES (?, ?)",
                    vec![Value::I32(id), Value::String(object.into())],
                )
                .await
                .unwrap();
            let row = parcels
                .find_unique(FindUniqueArgs::new(Parcel::id().eq(id)))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.address, address, "{mode:?} id={id}");
        }
    }
}

#[tokio::test]
async fn mapped_enum_values_agree_in_direct_and_embedded_modes() {
    use nautilus_client::{Delivery, ListUpdate, Shipment, ShipmentCreateInput, ShipmentUpdateArgs, ShipmentUpdateInput};

    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let (_state, client, _dir) = fixture().await;
        let client = client.with_engine_mode(mode);
        let shipments = Shipment::nautilus(&client);
        let created = shipments.create(ShipmentCreateInput {
            id: Some(1),
            history: Some(vec![Delivery::READY, Delivery::SENT, Delivery::LOST]),
            ..Default::default()
        }).await.unwrap();
        assert_eq!(created.status, Delivery::READY, "{mode:?}");
        assert_eq!(created.history, [Delivery::READY, Delivery::SENT, Delivery::LOST], "{mode:?}");
        let rows = shipments.find_many(FindManyArgs {
            where_: Some(Shipment::status().eq(Delivery::READY)),
            ..Default::default()
        }).await.unwrap();
        assert_eq!(rows.len(), 1, "{mode:?}");

        let updated = shipments.update(ShipmentUpdateArgs {
            where_: Some(Shipment::id().eq(1).and(Shipment::status().eq(Delivery::READY))),
            data: ShipmentUpdateInput {
                status: Some(Delivery::SENT),
                history: Some(ListUpdate::Push(vec![Delivery::SENT])),
                ..Default::default()
            },
        }).await.unwrap();
        assert_eq!(updated[0].status, Delivery::SENT, "{mode:?}");
        assert_eq!(updated[0].history.last(), Some(&Delivery::SENT), "{mode:?}");
        assert_eq!(serde_json::to_value(Delivery::SENT).unwrap(), "SENT");
    }
}

/// The labels of `Delivery` sort as text in another order than the
/// declaration (`LOST`, `SENT`, `in transit`); every path sorts and pages by
/// the declaration.
#[tokio::test]
async fn enums_sort_by_declaration_in_every_mode() {
    use nautilus_client::{Delivery, Shipment, ShipmentCreateInput};

    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let (_state, client, _dir) = fixture().await;
        let client = client.with_engine_mode(mode);
        let shipments = Shipment::nautilus(&client);
        for (id, status) in [(1, Delivery::LOST), (2, Delivery::READY), (3, Delivery::SENT), (4, Delivery::READY)] {
            shipments.create(ShipmentCreateInput {
                id: Some(id),
                status: Some(status),
                history: Some(vec![]),
            }).await.unwrap();
        }
        let ids = |rows: Vec<Shipment>| rows.into_iter().map(|row| row.id).collect::<Vec<_>>();
        let ascending = shipments.find_many(FindManyArgs {
            order_by: vec![Shipment::status().asc(), Shipment::id().asc()],
            ..Default::default()
        }).await.unwrap();
        assert_eq!(ids(ascending), [2, 4, 3, 1], "{mode:?}");
        let descending = shipments.find_many(FindManyArgs {
            order_by: vec![Shipment::status().desc(), Shipment::id().asc()],
            ..Default::default()
        }).await.unwrap();
        assert_eq!(ids(descending), [1, 3, 2, 4], "{mode:?}");
        let page = shipments.find_many(FindManyArgs {
            order_by: vec![Shipment::status().asc(), Shipment::id().asc()],
            cursor: Some([("id".to_string(), nautilus_core::Value::I32(4))].into()),
            take: Some(2),
            ..Default::default()
        }).await.unwrap();
        assert_eq!(ids(page), [4, 3], "{mode:?}");
    }
}

#[tokio::test]
async fn generated_mutations_preserve_values_and_upsert_return_data_in_every_mode() {
    let mut transcripts = Vec::new();
    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let (_state, client, _dir) = fixture().await;
        assert_eq!(client.engine_mode(), EngineMode::Auto);
        let client = client.with_engine_mode(mode);
        let created = User::nautilus(&client).create(input()).await.unwrap();
        assert_user(&created);
        let mut transcript = vec![user_value(&created)];
        for return_data in [true, false] {
            let upserted = User::nautilus(&client)
                .upsert(UserUpsertArgs {
                    where_: Some(User::email().eq(created.email.clone())),
                    create: input(),
                    update: UserUpdateInput {
                        name: Some(Some("Updated".into())),
                        balance: Some(nautilus_client::NumericUpdate::Increment(
                            "0.25".parse().unwrap(),
                        )),
                        ..Default::default()
                    },
                    return_data,
                })
                .await
                .unwrap();
            assert_eq!(upserted.is_some(), return_data);
            transcript.push(
                upserted
                    .as_ref()
                    .map(user_value)
                    .unwrap_or(serde_json::Value::Null),
            );
        }
        let mut second = input();
        second.email = Some("second@example.com".into());
        let inserted = User::nautilus(&client)
            .upsert(UserUpsertArgs {
                where_: Some(User::email().eq("second@example.com")),
                create: second,
                return_data: true,
                ..Default::default()
            })
            .await
            .unwrap()
            .unwrap();
        assert!(inserted.id > created.id);
        let reloaded = User::nautilus(&client)
            .find_unique(FindUniqueArgs::new(User::id().eq(inserted.id)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user_value(&reloaded), user_value(&inserted));
        let mut inserted_value = user_value(&inserted);
        inserted_value.as_object_mut().unwrap().remove("id");
        transcript.push(inserted_value);
        let updated = User::nautilus(&client)
            .update(UserUpdateArgs {
                where_: Some(User::id().eq(1)),
                data: UserUpdateInput {
                    name: Some(None),
                    ..Default::default()
                },
            })
            .await
            .unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].name, None);
        assert_eq!(updated[0].balance, "1235.00".parse().unwrap());
        transcript.push(user_value(&updated[0]));
        match mode {
            EngineMode::Never => assert!(User::nautilus(&client)
                .count(UserCountArgs::default())
                .await
                .unwrap_err()
                .to_string()
                .contains("count queries require the embedded engine")),
            _ => assert_eq!(
                User::nautilus(&client)
                    .count(UserCountArgs::default())
                    .await
                    .unwrap(),
                2
            ),
        }
        transcripts.push(transcript);
    }
    assert_eq!(transcripts[0], transcripts[1], "Auto versus Always");
    assert_eq!(transcripts[0], transcripts[2], "Auto versus Never");
}

#[tokio::test]
async fn create_and_stopped_update_events_match_direct_and_engine() {
    let mut transcripts = Vec::new();
    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let (_state, client, _dir) = fixture().await;
        let client = client.with_engine_mode(mode);
        let events = Arc::new(Mutex::new(Vec::new()));
        let before = Arc::clone(&events);
        client
            .events()
            .on_create::<UserCreateEventContext, User, _>("User", EventPhase::Before, move |ctx| {
                let before = Arc::clone(&before);
                Box::pin(async move {
                    before.lock().unwrap().push("before:create".to_string());
                    ctx.state.insert("marker".into(), json!("shared"));
                    Ok(EventControl::Continue)
                })
            });
        let after = Arc::clone(&events);
        client
            .events()
            .on_create::<UserCreateEventContext, User, _>("User", EventPhase::After, move |ctx| {
                let after = Arc::clone(&after);
                Box::pin(async move {
                    assert_eq!(ctx.state["marker"], "shared");
                    assert_user(ctx.result.as_ref().unwrap());
                    after.lock().unwrap().push("after:create".to_string());
                    Ok(EventControl::Continue)
                })
            });
        let stopped = Arc::clone(&events);
        client
            .events()
            .on_update_with_priority::<UserUpdateEventContext, Vec<User>, _>(
                "User",
                EventPhase::Before,
                2,
                move |_| {
                    let stopped = Arc::clone(&stopped);
                    Box::pin(async move {
                        stopped.lock().unwrap().push("stop:update".to_string());
                        Ok(EventControl::StopPropagation(Vec::new()))
                    })
                },
            );
        client
            .events()
            .on_update_with_priority::<UserUpdateEventContext, Vec<User>, _>(
                "User",
                EventPhase::Before,
                1,
                |_| Box::pin(async { panic!("lower priority hook ran after stop") }),
            );
        let created = User::nautilus(&client).create(input()).await.unwrap();
        let stopped = User::nautilus(&client)
            .update(UserUpdateArgs {
                where_: Some(User::id().eq(created.id)),
                data: UserUpdateInput {
                    name: Some(Some("Blocked".into())),
                    ..Default::default()
                },
            })
            .await
            .unwrap();
        assert!(stopped.is_empty());
        let reloaded = User::nautilus(&client)
            .find_unique(FindUniqueArgs::new(User::id().eq(created.id)))
            .await
            .unwrap()
            .unwrap();
        assert_user(&reloaded);
        let events = events.lock().unwrap().clone();
        assert_eq!(events, ["before:create", "after:create", "stop:update"]);
        transcripts.push(events);
    }
    assert_eq!(transcripts[0], transcripts[1]);
    assert_eq!(transcripts[0], transcripts[2]);
}

#[tokio::test]
async fn transaction_rollback_is_visible_in_direct_and_engine_reads() {
    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let (_state, client, _dir) = fixture().await;
        let client = client.with_engine_mode(mode);
        let result = client
            .transaction(
                nautilus_client::TransactionOptions::default(),
                |tx| async move {
                    let created = User::nautilus(&tx).create(input()).await?;
                    assert_user(&created);
                    let inside = User::nautilus(&tx)
                        .find_unique(FindUniqueArgs::new(User::id().eq(created.id)))
                        .await?;
                    assert!(inside.is_some());
                    Err::<(), _>(nautilus_connector::ConnectorError::from(
                        nautilus_core::Error::Other("rollback probe".into()),
                    ))
                },
            )
            .await;
        assert!(result.unwrap_err().to_string().contains("rollback probe"));
        assert!(
            User::nautilus(&client)
                .find_many(FindManyArgs::default())
                .await
                .unwrap()
                .is_empty(),
            "{mode:?}"
        );
    }
}

/// `@omit` fields are `None` in every model result, whichever path answers
/// it, and a typed projection reads them.
#[tokio::test]
async fn omit_fields_are_none_in_model_results_in_every_mode() {
    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let (_state, client, _dir) = fixture().await;
        let client = client.with_engine_mode(mode);
        let accounts = Account::nautilus(&client);
        let hidden = |account: &Account| {
            (
                account.secret.clone(),
                account.note.clone(),
                account.tags.clone(),
            )
        };
        let created = accounts
            .create(AccountCreateInput {
                id: Some(1),
                login: Some("ada".into()),
                secret: Some("h1".into()),
                note: Some(Some("n1".into())),
                tags: Some(vec!["a".into()]),
            })
            .await
            .unwrap();
        assert_eq!((created.id, created.login.as_str()), (1, "ada"), "{mode:?}");
        assert_eq!(hidden(&created), (None, None, None), "create {mode:?}");
        let found = accounts.find_many(FindManyArgs::default()).await.unwrap();
        assert_eq!(
            found.iter().map(hidden).collect::<Vec<_>>(),
            [(None, None, None)],
            "find_many {mode:?}"
        );
        let unique = accounts
            .find_unique(FindUniqueArgs::new(Account::id().eq(1)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hidden(&unique), (None, None, None), "find_unique {mode:?}");
        let updated = accounts
            .update(AccountUpdateArgs {
                where_: Some(Account::id().eq(1)),
                data: AccountUpdateInput {
                    secret: Some("h2".into()),
                    ..Default::default()
                },
            })
            .await
            .unwrap();
        assert_eq!(hidden(&updated[0]), (None, None, None), "update {mode:?}");
        let upserted = accounts
            .upsert(AccountUpsertArgs {
                where_: Some(Account::id().eq(2)),
                create: AccountCreateInput {
                    id: Some(2),
                    login: Some("bob".into()),
                    secret: Some("h3".into()),
                    ..Default::default()
                },
                return_data: true,
                ..Default::default()
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hidden(&upserted), (None, None, None), "upsert {mode:?}");
        let projected = accounts
            .find_many_select(
                FindManyArgs {
                    order_by: vec![Account::id().asc()],
                    ..Default::default()
                },
                |columns| (columns.id(), columns.secret(), columns.note()),
            )
            .await
            .unwrap();
        assert_eq!(
            projected,
            vec![
                (1, "h2".to_string(), Some("n1".to_string())),
                (2, "h3".to_string(), None)
            ],
            "projection {mode:?}"
        );
        let deleted = accounts
            .delete(AccountDeleteArgs {
                where_: Some(Account::id().eq(2)),
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hidden(&deleted), (None, None, None), "delete {mode:?}");
    }
}

/// `create_many_skip_duplicates` returns the rows it created and leaves out
/// those that collide with a stored key or one of the same call, whichever
/// path answers it; without it, a duplicate fails the whole call.
#[tokio::test]
async fn create_many_skip_duplicates_returns_the_rows_created_in_every_mode() {
    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let (_state, client, _dir) = fixture().await;
        let client = client.with_engine_mode(mode);
        let accounts = Account::nautilus(&client);
        let entry = |id: i32, login: &str| AccountCreateEntry {
            id,
            login: login.into(),
            secret: "h".into(),
            note: None,
            tags: vec![],
        };
        let logins = |rows: &[Account]| {
            rows.iter()
                .map(|account| (account.id, account.login.clone()))
                .collect::<Vec<_>>()
        };

        let created = accounts
            .create_many(vec![entry(1, "ada"), entry(2, "bob")])
            .await
            .unwrap();
        assert_eq!(logins(&created), [(1, "ada".into()), (2, "bob".into())], "{mode:?}");
        let skipped = accounts
            .create_many_skip_duplicates(vec![entry(2, "again"), entry(3, "cy"), entry(3, "twice")])
            .await
            .unwrap();
        assert_eq!(logins(&skipped), [(3, "cy".into())], "{mode:?}");
        assert!(
            accounts
                .create_many(vec![entry(4, "dee"), entry(1, "ada")])
                .await
                .is_err(),
            "{mode:?}"
        );
        let stored = accounts
            .find_many(FindManyArgs {
                order_by: vec![Account::id().asc()],
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            logins(&stored),
            [(1, "ada".into()), (2, "bob".into()), (3, "cy".into())],
            "{mode:?}"
        );
    }
}

/// `query_raw` and `execute_raw` run on the client's own connection in every
/// mode, so inside a transaction they see and roll back its writes.
#[tokio::test]
async fn raw_sql_runs_on_the_clients_connection_in_every_mode() {
    use nautilus_core::Value;

    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let (_state, client, _dir) = fixture().await;
        let client = client.with_engine_mode(mode);
        let created = User::nautilus(&client).create(input()).await.unwrap();

        let changed = client
            .execute_raw(
                "UPDATE app_users SET display_name = ? WHERE user_id = ? AND joined_at = ?",
                vec![
                    Value::from("raw"),
                    Value::I32(created.id),
                    Value::DateTime(created.joined),
                ],
            )
            .await
            .unwrap();
        assert_eq!(changed, 1, "{mode:?}");
        let rows = client
            .query_raw(
                "SELECT user_id, display_name FROM app_users WHERE account_balance = ?",
                vec![Value::Decimal(created.balance)],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "{mode:?}");
        assert_eq!(rows[0]["user_id"], json!(created.id), "{mode:?}");
        assert_eq!(rows[0]["display_name"], json!("raw"), "{mode:?}");

        let result = client
            .transaction(
                nautilus_client::TransactionOptions::default(),
                |tx| async move {
                    let changed = tx
                        .execute_raw(
                            "UPDATE app_users SET display_name = ?",
                            vec![Value::from("inside")],
                        )
                        .await?;
                    assert_eq!(changed, 1);
                    let rows = tx
                        .query_raw("SELECT display_name FROM app_users", vec![])
                        .await?;
                    assert_eq!(rows[0]["display_name"], json!("inside"));
                    Err::<(), _>(nautilus_connector::ConnectorError::from(
                        nautilus_core::Error::Other("rollback probe".into()),
                    ))
                },
            )
            .await;
        assert!(result.unwrap_err().to_string().contains("rollback probe"));
        let rows = client
            .query_raw("SELECT display_name FROM app_users", vec![])
            .await
            .unwrap();
        assert_eq!(rows[0]["display_name"], json!("raw"), "{mode:?}");

        let error = client
            .execute_raw("UPDATE missing_table SET x = 1", vec![])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("missing_table"), "{mode:?}: {error}");
    }
}

/// Keeps what a `tracing` subscriber writes, to read it back.
#[derive(Clone, Default)]
struct CapturedLog(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLog {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// The values of `cuid()`, `cuid(2)`, `nanoid()` and `ulid()` defaults come
/// out of a create in every mode: from the engine, or from the client when it
/// writes without one.
#[tokio::test]
async fn generated_ids_fill_a_create_in_every_mode() {
    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let (_state, client, _dir) = fixture().await;
        let client = client.with_engine_mode(mode);
        let tickets = Ticket::nautilus(&client);
        let first = tickets
            .create(TicketCreateInput {
                name: Some("a".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let second = tickets
            .create(TicketCreateInput {
                name: Some("b".into()),
                stamp: Some(None),
                ..Default::default()
            })
            .await
            .unwrap();
        for ticket in [&first, &second] {
            assert!(
                ticket.id.len() == 25 && ticket.id.starts_with('c'),
                "{mode:?}: {}",
                ticket.id
            );
            assert_eq!(ticket.ref2.len(), 24, "{mode:?}: {}", ticket.ref2);
            assert_eq!(ticket.code.len(), 8, "{mode:?}: {}", ticket.code);
            assert_eq!(ticket.stamp.as_deref().map(str::len), Some(26), "{mode:?}");
            assert_eq!(ticket.label, "draft", "{mode:?}");
        }
        assert_ne!(first.id, second.id, "{mode:?}");

        let kept = tickets
            .create(TicketCreateInput {
                id: Some("mine".into()),
                code: Some("given".into()),
                name: Some("c".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!((kept.id.as_str(), kept.code.as_str()), ("mine", "given"), "{mode:?}");
    }
}

/// Every statement runs in a `nautilus::query` span in every mode, whether the
/// client sends it itself or through the in-process engine, with the fields
/// of the database conventions and a failure marked on the span.
#[tokio::test]
#[ignore = "run separately by the path equivalence harness to isolate tracing callsites"]
async fn every_statement_runs_in_a_statement_span_in_every_mode() {
    use futures::StreamExt;

    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let (_state, client, _dir) = fixture().await;
        let client = client.with_engine_mode(mode);
        let logs = CapturedLog::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);

        User::nautilus(&client).create(input()).await.unwrap();
        User::nautilus(&client)
            .find_many(FindManyArgs::default())
            .await
            .unwrap();
        let streamed: Vec<_> = User::nautilus(&client)
            .stream_many(FindManyArgs::default())
            .unwrap()
            .collect()
            .await;
        assert_eq!(streamed.len(), 1, "{mode:?}");
        client.query_raw("SELECT 1 AS one", vec![]).await.unwrap();
        assert!(client.query_raw("SELECT * FROM missing", vec![]).await.is_err());
        drop(guard);

        let log = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        let closed: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("nautilus::query: close"))
            .collect();
        assert_eq!(closed.len(), 5, "{mode:?}:\n{log}");
        for line in &closed {
            assert!(line.contains("db.system.name=\"sqlite\""), "{mode:?}: {line}");
        }
        for (index, (keyword, operation)) in [
            ("INSERT", "Insert"),
            ("SELECT", "Query"),
            ("SELECT", "Query"),
            ("SELECT", "queryRaw"),
            ("SELECT", "queryRaw"),
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                closed[index].contains(&format!("db.operation.name=\"{keyword}\""))
                    && closed[index].contains(&format!("nautilus.operation=\"{operation}\"")),
                "{mode:?}, statement {index}: {}",
                closed[index]
            );
        }
        assert!(closed[4].contains("otel.status_code=\"error\""), "{mode:?}: {}", closed[4]);
        assert!(!closed[3].contains("otel.status_code"), "{mode:?}: {}", closed[3]);
    }
}
