use futures_util::future::BoxFuture;
use laravel::config::{Config, cache, features, queue, session, workflow};
use laravel::db::{Builder, QueryInfo};
use laravel::model::Model;
use serde::Serialize;

use crate::http::current;
use crate::models::membership::Membership;
use crate::scoping::isolation::central_name;
use crate::scoping::scope::{self, Level};
use crate::{Audit, Domain, Error, Invitation, Isolation, Organization, Project};

/// A table in each organization's database, which the guard of
/// [`DatabasePerOrganization`](crate::DatabasePerOrganization) keeps off the others: a model's
/// with [`#[in_organization_database]`](crate::in_organization_database), or a scoped model's.
#[doc(hidden)]
pub struct OrganizationTable {
    pub model: &'static str,
    pub table: &'static str,
    /// Every row, for an organization's export: a scoped model's are exported by its tenant
    /// column instead.
    pub export: Option<fn() -> BoxFuture<'static, laravel::Result<serde_json::Value>>>,
}

inventory::collect!(OrganizationTable);

/// The rows of an `#[in_organization_database]` model, as JSON.
#[doc(hidden)]
pub fn export<M: Model + Serialize>(
    rows: Builder<M>,
) -> BoxFuture<'static, laravel::Result<serde_json::Value>> {
    let rows = rows.get();
    Box::pin(async move { Ok(serde_json::to_value(rows.await?)?) })
}

/// The name of a connection made with `db::manager().connect(..)`, as an organization's
/// migrations run on, which names its database itself.
const ON_DEMAND: &str = "on-demand";

/// The words a table's name follows, qualified with its schema or not.
const BEFORE_TABLES: [&str; 5] = ["from", "join", "into", "update", "using"];

/// Fails a statement of an organization table that runs off the current organization's database:
/// on the central one outside any organization, and on any but its own inside one. A connection
/// made for the purpose, as the migrations' is, and `without_organization_scope` let it through.
pub(crate) fn guard(query: &QueryInfo, isolation: &dyn Isolation) -> laravel::Result<()> {
    if query.connection == ON_DEMAND || current::across_tenants() {
        return Ok(());
    }
    let sql = scope::normalize(&query.sql);
    let Some(table) = named(&sql, inventory::iter::<OrganizationTable>) else {
        return Ok(());
    };
    match current::organization() {
        Some(organization)
            if isolation.connection(&organization).as_deref() != Some(&query.connection) =>
        {
            Err(Error::NotInOrganizationDatabase { table: table.table }.into())
        }
        None if query.connection == central_name() => {
            Err(Level::Organization.none_current().into())
        }
        _ => Ok(()),
    }
}

/// The organization table that a statement, normalized, reads or changes: named after `from` and
/// the like, or qualifying a column, and not as another table's column, as a table `settings` is
/// in `organizations.settings` and `set settings = ?`.
// ponytail: a table in a list after a comma, as in `from users, members`, counts only where it
// qualifies a column; read the whole from list if hand-written SQL needs it.
fn named<'a>(
    sql: &str,
    tables: impl IntoIterator<Item = &'a OrganizationTable>,
) -> Option<&'a OrganizationTable> {
    let statement = scope::statement(sql);
    if !["select", "with", "insert", "replace", "update", "delete"].contains(&statement) {
        return None;
    }
    tables.into_iter().find(|table| {
        scope::occurrences(sql, table.table).any(|(before, after)| {
            // Its column, as `members.id`, or the word before it and its schema, as `from public.`...
            after.starts_with('.')
                || before
                    .rsplit(' ')
                    .nth(1)
                    .is_some_and(|word| BEFORE_TABLES.contains(&word))
        })
    })
}

/// What stops the application from starting: an organization table with the name of a central
/// table the package knows, the user model's, one of its own, or one of the framework's stores
/// the application uses. The guard reads a query's table, not its model, so it would refuse the
/// central model's or store's queries too.
pub(crate) fn check(config: &Config, user_model: &str, user_table: &str) -> Result<(), String> {
    let mut central: Vec<Central> = [
        (user_model, user_table),
        (Organization::META.name, Organization::META.table),
        (Membership::META.name, Membership::META.table),
        (Invitation::META.name, Invitation::META.table),
        (Project::META.name, Project::META.table),
        (Domain::META.name, Domain::META.table),
        (Audit::META.name, Audit::META.table),
    ]
    .into_iter()
    .map(|(model, table)| Central::model(model, table))
    .collect();
    central.extend(stores(config));
    collision(inventory::iter::<OrganizationTable>, &central)
}

/// A central table an organization's can't be named as: whose it is, and how to rename it.
struct Central {
    table: String,
    /// The central model or store, as "the central `User`" or "the database queue".
    owner: String,
    /// How to rename the central one, as "`DB_QUEUE_TABLE`", for a store.
    rename: Option<String>,
}

impl Central {
    fn model(model: &str, table: &str) -> Self {
        Self {
            table: table.to_owned(),
            owner: format!("the central `{model}`"),
            rename: None,
        }
    }

    fn store(owner: &str, table: &str, rename: &str) -> Self {
        Self {
            // A table qualified by its schema, as `queue.jobs`, is read as its name...
            table: table.rsplit('.').next().unwrap_or(table).to_owned(),
            owner: owner.to_owned(),
            rename: Some(rename.to_owned()),
        }
    }
}

/// The tables of the framework's database stores the application uses, which stay central: the
/// default queue connection's, failed jobs', batches', the default cache store's and its locks',
/// sessions', feature flags' and the default workflow store's.
fn stores(config: &Config) -> Vec<Central> {
    let mut tables: Vec<(&str, &str, &str)> = Vec::new();
    let queue = config.queue.connections.get(&config.queue.default);
    if let Some(queue::ConnectionConfig::Database(queue)) = queue {
        tables.push(("the database queue", &queue.table, "`DB_QUEUE_TABLE`"));
    }
    if let queue::FailedJobs::Database(failed) = &config.queue.failed {
        let rename = "`DB_QUEUE_FAILED_TABLE`";
        tables.push(("the failed jobs' store", &failed.table, rename));
    }
    let batches = &config.queue.batches;
    for table in [&batches.table, &batches.jobs_table] {
        let rename = "`config.queue.batches` in `with_config`";
        tables.push(("the queue's batch store", table, rename));
    }
    let caches = match config.cache.stores.get(&config.cache.default) {
        Some(cache::StoreConfig::Failover(failover)) => failover.stores.clone(),
        _ => vec![config.cache.default.clone()],
    };
    for name in caches {
        if let Some(cache::StoreConfig::Database(store)) = config.cache.stores.get(&name) {
            tables.push(("the database cache", &store.table, "`DB_CACHE_TABLE`"));
            let locks = "`DB_CACHE_LOCK_TABLE`";
            tables.push(("the database cache", &store.lock_table, locks));
        }
    }
    if config.session.driver == session::Driver::Database {
        let table = &config.session.table;
        tables.push(("the database session store", table, "`SESSION_TABLE`"));
    }
    if config.features.store == features::Store::Database {
        let table = &config.features.table;
        tables.push(("the feature flag store", table, "`DB_FEATURE_TABLE`"));
    }
    let workflow = config.workflow.stores.get(&config.workflow.default);
    if let Some(workflow::StoreConfig::Database(store)) = workflow {
        for table in [
            &store.runs_table,
            &store.steps_table,
            &store.waits_table,
            &store.resumes_table,
            &store.attributes_table,
        ] {
            tables.push(("the workflow store", table, "its `tables` in `with_config`"));
        }
    }
    tables
        .into_iter()
        .map(|(owner, table, rename)| Central::store(owner, table, rename))
        .collect()
}

fn collision<'a>(
    tables: impl IntoIterator<Item = &'a OrganizationTable>,
    central: &[Central],
) -> Result<(), String> {
    for OrganizationTable { model, table, .. } in tables {
        if let Some(Central { owner, rename, .. }) = central
            .iter()
            .find(|central| central.table.eq_ignore_ascii_case(table))
        {
            let rename = rename
                .as_ref()
                .map(|rename| format!(", or the central one with {rename}"))
                .unwrap_or_default();
            return Err(format!(
                "`{model}` keeps its rows in each organization's database, in `{table}`, but {owner} has a table of that name too, and the guard tells their queries apart by table, not by model, so it would refuse those of {owner} as well. Rename one of the two: `{model}`'s with `#[model(table = \"..\")]` and a migration of each organization's database, run by `organization:migrate`{rename}."
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEMBERS: OrganizationTable = OrganizationTable {
        model: "Member",
        table: "members",
        export: None,
    };

    fn named(sql: &str) -> Option<&'static str> {
        super::named(&scope::normalize(sql), [&MEMBERS]).map(|table| table.table)
    }

    #[test]
    fn a_statement_names_the_table_however_its_written() {
        for sql in [
            r#"select "members"."id", "members"."email" from "members""#,
            "select count(*) from `members` where `members`.`email` = ?",
            r#"insert into "members" ("email") values ($1) returning "id""#,
            "update `members` set `email` = ? where `members`.`id` = ?",
            "delete from members where id = 3",
            r#"select * from "public"."members""#,
            "select * from users inner join members on members.user_id = users.id",
            "(select * from members) union (select * from members)",
            "with recent as (select * from members) select * from recent",
            "DELETE FROM users USING members WHERE users.id = members.user_id",
        ] {
            assert_eq!(named(sql), Some("members"), "{sql}");
        }
    }

    #[test]
    fn another_tables_column_or_a_schema_change_isnt_a_statement_of_it() {
        for sql in [
            r#"select "teams"."id", "teams"."members" from "teams""#,
            "update `teams` set `members` = ? where `teams`.`id` = ?",
            r#"insert into "teams" ("name", "members") values ($1, $2)"#,
            "select * from members_archive",
            r#"create table "members" ("id" integer primary key)"#,
            "drop table members",
            r#"insert into "migrations" ("migration") values ($1)"#,
        ] {
            assert_eq!(named(sql), None, "{sql}");
        }
    }

    #[test]
    fn a_table_named_as_a_central_one_stops_the_boot() {
        let central = [
            Central::model("User", "users"),
            Central::model("Project", "projects"),
        ];
        let users = OrganizationTable {
            model: "Member",
            table: "users",
            export: None,
        };

        let refused = collision([&MEMBERS, &users], &central).unwrap_err();

        assert!(
            refused.starts_with("`Member` keeps its rows in each organization's database, in `users`, but the central `User`"),
            "{refused}"
        );
        assert_eq!(collision([&MEMBERS], &central), Ok(()));
        // The guard reads names in any case, so the refusal does too...
        let capitals = OrganizationTable {
            table: "Users",
            ..users
        };
        assert!(collision([&capitals], &central).is_err());
    }

    #[test]
    fn a_table_named_as_a_store_the_application_uses_stops_the_boot() {
        let tables = |env: &[(&str, &str)]| -> Vec<String> {
            let config = Config::from_env(&laravel::config::Env::from_iter(env.iter().copied()));
            stores(&config)
                .into_iter()
                .map(|store| store.table)
                .collect()
        };
        let jobs = OrganizationTable {
            model: "JobPosting",
            table: "jobs",
            export: None,
        };

        let on_redis = tables(&[("QUEUE_CONNECTION", "redis"), ("CACHE_STORE", "memory")]);
        assert!(!on_redis.contains(&"jobs".to_owned()), "{on_redis:?}");
        assert!(!on_redis.contains(&"cache".to_owned()), "{on_redis:?}");
        assert!(on_redis.contains(&"failed_jobs".to_owned()), "{on_redis:?}");
        let on_database = tables(&[
            ("QUEUE_CONNECTION", "database"),
            ("DB_QUEUE_TABLE", "queue.jobs"),
            ("CACHE_STORE", "database"),
            ("SESSION_DRIVER", "database"),
        ]);
        for table in ["jobs", "cache", "cache_locks", "sessions", "job_batches"] {
            assert!(
                on_database.contains(&table.to_owned()),
                "{table}: {on_database:?}"
            );
        }

        let config = Config::from_env(&laravel::config::Env::from_iter([(
            "QUEUE_CONNECTION",
            "database",
        )]));
        let refused = collision([&jobs], &stores(&config)).unwrap_err();
        assert!(
            refused.starts_with("`JobPosting` keeps its rows in each organization's database, in `jobs`, but the database queue has a table of that name too"),
            "{refused}"
        );
        assert!(
            refused.ends_with("or the central one with `DB_QUEUE_TABLE`."),
            "{refused}"
        );
    }
}
