//! The PostgreSQL inspector run by a role that holds no privilege on a table
//! of the schema it manages: the catalogs still describe the table, so the
//! diff sees its columns and primary key instead of proposing to add them. A
//! role that can use no schema on its `search_path` gets an error, where the
//! inspector used to read `public` and every unqualified `DROP … IF EXISTS`
//! went through without dropping anything.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::{DatabaseProvider, SchemaDiff, SchemaInspector};
use sqlx::AnyPool;

const SCHEMA: &str = r#"
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

model Account {
  id      Int           @id @default(autoincrement())
  email   VarChar(120)
  balance Decimal(10, 2)
  note    String?

  @@map("accounts")
}

model Membership {
  groupId Int
  userId  Int

  @@id([userId, groupId])
  @@map("memberships")
}
"#;

async fn execute(pool: &AnyPool, statements: &[String]) -> Result<(), sqlx::Error> {
    for statement in statements {
        sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
            .persistent(false)
            .execute(pool)
            .await?;
    }
    Ok(())
}

/// `url` with its user and password replaced and its `search_path` set.
fn url_for(url: &str, role: &str, search_path: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("a URL with a scheme");
    let host = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    let sep = if host.contains('?') { '&' } else { '?' };
    format!("{scheme}://{role}:{role}@{host}{sep}options=-c%20search_path%3D{search_path}")
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn a_role_without_privileges_still_sees_the_tables_it_manages()
-> Result<(), Box<dyn std::error::Error>> {
    sqlx::any::install_default_drivers();
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@localhost/nautilus_test".to_string());
    let id = std::process::id();
    let namespace = format!("nautilus_unprivileged_{id}");
    let role = format!("nautilus_reader_{id}");
    let admin = match AnyPool::connect(&url).await {
        Ok(admin) => admin,
        Err(error) if std::env::var_os("NAUTILUS_REQUIRE_E2E").is_some() => {
            return Err(error.into());
        }
        Err(_) => {
            eprintln!("skipping unprivileged inspection E2E test: cannot connect to PostgreSQL");
            return Ok(());
        }
    };
    let set_up = execute(
        &admin,
        &[
            format!("CREATE SCHEMA \"{namespace}\""),
            format!(
                "CREATE TABLE \"{namespace}\".\"accounts\" (\
                 \"id\" SERIAL PRIMARY KEY, \"email\" VARCHAR(120) NOT NULL, \
                 \"balance\" DECIMAL(10, 2) NOT NULL, \"note\" TEXT)"
            ),
            format!(
                "CREATE TABLE \"{namespace}\".\"memberships\" (\
                 \"groupId\" INTEGER NOT NULL, \"userId\" INTEGER NOT NULL, \
                 PRIMARY KEY (\"userId\", \"groupId\"))"
            ),
            format!("CREATE ROLE \"{role}\" LOGIN PASSWORD '{role}'"),
            format!("GRANT USAGE ON SCHEMA \"{namespace}\" TO \"{role}\""),
        ],
    )
    .await;

    let result = async {
        set_up?;
        let target = common::parse(SCHEMA)?;
        let role_url = url_for(&url, &role, &namespace);

        let live = SchemaInspector::new(DatabaseProvider::Postgres, &role_url)
            .inspect()
            .await?;
        let accounts = &live.tables[&TableName::new("accounts")];
        assert_eq!(
            accounts
                .columns
                .iter()
                .map(|column| (
                    column.name.as_str(),
                    column.col_type.as_str(),
                    column.nullable
                ))
                .collect::<Vec<_>>(),
            [
                ("id", "integer", false),
                ("email", "varchar(120)", false),
                ("balance", "decimal(10, 2)", false),
                ("note", "text", true),
            ],
            "a table the role holds no privilege on keeps its columns"
        );
        assert!(
            accounts.columns[0].auto_increment,
            "SERIAL owns its sequence"
        );
        assert_eq!(accounts.primary_key, ["id"]);
        assert_eq!(
            live.tables[&TableName::new("memberships")].primary_key,
            ["userId", "groupId"]
        );
        let drift = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "the declared tables are already there: {drift:?}"
        );

        execute(
            &admin,
            &[format!(
                "GRANT SELECT ON \"{namespace}\".\"accounts\" TO \"{role}\""
            )],
        )
        .await?;
        let live = SchemaInspector::new(DatabaseProvider::Postgres, &role_url)
            .inspect()
            .await?;
        assert_eq!(
            live.tables[&TableName::new("accounts")].primary_key,
            ["id"],
            "SELECT alone does not hide the primary key"
        );

        execute(
            &admin,
            &[format!(
                "REVOKE USAGE ON SCHEMA \"{namespace}\" FROM \"{role}\""
            )],
        )
        .await?;
        let error = SchemaInspector::new(DatabaseProvider::Postgres, &role_url)
            .inspect()
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!(
                "role \"{role}\" cannot use any schema on its search_path"
            )) && error.contains("GRANT USAGE ON SCHEMA"),
            "{error}"
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    for cleanup in [
        format!("DROP SCHEMA IF EXISTS \"{namespace}\" CASCADE"),
        format!("DROP OWNED BY \"{role}\""),
        format!("DROP ROLE IF EXISTS \"{role}\""),
    ] {
        let _ = execute(&admin, &[cleanup]).await;
    }
    admin.close().await;
    result
}
