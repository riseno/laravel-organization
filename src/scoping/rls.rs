//! PostgreSQL row-level security, an opt-in second line of defense behind the guard: inside a
//! request, PostgreSQL itself refuses rows of other organizations than the request's.
//!
//! Turn it on for a scoped model's table in a migration, and for requests in `src/app.rs`:
//!
//! ```no_run
//! use laravel::db::Transaction;
//!
//! // database/migrations/2026_12_12_000000_secure_invoices.rs
//! pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
//!     laravel_organization::rls::enable(tx, "invoices").await
//! }
//! ```
//!
//! ```no_run
//! # use laravel::model::model;
//! # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
//! # impl laravel_organization::HasOrganizations for User {}
//! let provider = laravel_organization::OrganizationServiceProvider::<User>::new().row_level_security();
//! ```
//!
//! [`IdentifyOrganization`](struct@crate::IdentifyOrganization) then runs each request in a transaction
//! whose first statement sets `laravel_organization.organization_id` with
//! `set_config(.., true)`, which lasts until the transaction ends, as `SET LOCAL` does, so a
//! pooled connection goes back to the pool without a tenant. Jobs with
//! [`InOrganization`](struct@crate::InOrganization), and [`execute`](crate::Organization::execute)'s
//! work, run in one too. The policy lets every row through when no tenant is set, so other
//! commands and jobs, migrations and the purge work as before.

use laravel::db::{AssertSqlSafe, Driver, Transaction};

use crate::Error;
use crate::scoping::scope::{Level, ScopedTable};

/// The setting that holds the request's organization.
pub(crate) const SETTING: &str = "laravel_organization.organization_id";

/// Enables and forces row-level security on a scoped model's table, with a policy that keeps the
/// rows of the organization `laravel_organization.organization_id` names, and every row when it
/// names none. A project model's rows are its organization's projects'. Forcing it applies the
/// policy to the table's owner too, which is usually the application's role; superusers and roles
/// with `BYPASSRLS` still see everything. It does nothing on MySQL and SQLite, so one migration
/// serves every database.
///
/// ```no_run
/// # async fn migrate(tx: &mut laravel::db::Transaction<'_>) -> laravel::Result<()> {
/// laravel_organization::rls::enable(tx, "invoices").await
/// # }
/// ```
///
/// # Errors
///
/// [`Error::NotScoped`] for a table that no `#[belongs_to_organization]` or
/// `#[belongs_to_project]` model has, and the database's errors.
pub async fn enable(tx: &mut Transaction<'_>, table: &str) -> laravel::Result<()> {
    let scoped = scoped(table)?;
    if tx.driver() != Driver::Postgres {
        return Ok(());
    }
    let table = quote(scoped.table);
    let current = format!("nullif(current_setting('{SETTING}', true), '')::bigint");
    let rows = match scoped.level {
        Level::Organization => format!("{} = {current}", quote(scoped.column)),
        Level::Project => format!(
            "{} in (select id from projects where organization_id = {current})",
            quote(scoped.column)
        ),
    };
    let check = format!("({current} is null or {rows})");
    // Looked up rather than `drop policy if exists`, which logs a notice on every first run...
    let exists = !laravel::db::query!(
        tx,
        "select 1 from pg_policy where polrelid = to_regclass({table}) and polname = 'laravel_organization'"
    )
    .select()
    .await?
    .is_empty();
    let mut statements = vec![
        format!("alter table {table} enable row level security"),
        format!("alter table {table} force row level security"),
    ];
    if exists {
        statements.push(format!("drop policy laravel_organization on {table}"));
    }
    statements.push(format!(
        "create policy laravel_organization on {table} using {check} with check {check}"
    ));
    for statement in statements {
        tx.query(AssertSqlSafe(statement)).statement().await?;
    }
    Ok(())
}

/// Turns [`enable`]'s row-level security off again.
///
/// ```no_run
/// # async fn migrate(tx: &mut laravel::db::Transaction<'_>) -> laravel::Result<()> {
/// laravel_organization::rls::disable(tx, "invoices").await
/// # }
/// ```
///
/// # Errors
///
/// [`Error::NotScoped`] for a table that no scoped model has, and the database's errors.
pub async fn disable(tx: &mut Transaction<'_>, table: &str) -> laravel::Result<()> {
    let scoped = scoped(table)?;
    if tx.driver() != Driver::Postgres {
        return Ok(());
    }
    let table = quote(scoped.table);
    for statement in [
        format!("drop policy if exists laravel_organization on {table}"),
        format!("alter table {table} no force row level security"),
        format!("alter table {table} disable row level security"),
    ] {
        tx.query(AssertSqlSafe(statement)).statement().await?;
    }
    Ok(())
}

/// Runs `work`, a request's, a job's or `execute`'s, in a transaction that sets the organization
/// for the policies, on PostgreSQL; elsewhere, it just runs it. An error from `work` rolls the
/// transaction back.
pub(crate) async fn within<T>(
    organization_id: i64,
    work: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    if laravel::db::default_connection()?.driver() != Driver::Postgres {
        return work.await;
    }
    laravel::db::transaction(async |tx| {
        // An outer transaction's, as a request's around an `execute`, comes back after...
        let rows = laravel::db::query!(
            tx,
            "select current_setting('laravel_organization.organization_id', true) as setting"
        )
        .select()
        .await?;
        let outer: Option<String> = rows[0].try_get("setting")?;
        let id = organization_id.to_string();
        laravel::db::query!(
            tx,
            "select set_config('laravel_organization.organization_id', {id}, true)"
        )
        .select()
        .await?;
        let output = work.await?;
        // The transaction's end clears it, unless it's a savepoint of an outer one, which this
        // puts the outer's back for; a rollback puts it back itself...
        let outer = outer.unwrap_or_default();
        laravel::db::query!(
            tx,
            "select set_config('laravel_organization.organization_id', {outer}, true)"
        )
        .select()
        .await?;
        Ok(output)
    })
    .await
}

fn scoped(table: &str) -> Result<&'static ScopedTable, Error> {
    inventory::iter::<ScopedTable>
        .into_iter()
        .find(|scoped| scoped.table == table)
        .ok_or_else(|| Error::NotScoped {
            table: table.to_owned(),
        })
}

/// A table's or column's name, quoted for PostgreSQL.
fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
