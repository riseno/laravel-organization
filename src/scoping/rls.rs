//! PostgreSQL row-level security, an opt-in second line of defense behind the guard: the database
//! itself returns a table's rows to the organization a request, job or `execute` sets, and refuses
//! a query when none is set.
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
//! work, run in one too, and the package's purge and export set the organization they're for.
//! Code that reads or writes every organization's rows, as a scheduled command's read across
//! organizations or a data migration, runs inside [`bypass`]. A request that ends in an error
//! rolls its writes back, unless one that must stand, as a counted attempt, called
//! [`commit_even_on_error`].

use std::cell::Cell;

use laravel::db::{AssertSqlSafe, Driver, Transaction};
use laravel::http::Response;

use crate::Error;
use crate::scoping::scope::{Level, ScopedTable};

/// The setting that holds the request's organization.
pub(crate) const SETTING: &str = "laravel_organization.organization_id";

/// The setting that [`bypass`] turns on.
const BYPASS: &str = "laravel_organization.bypass";

/// The function the policies call for the organization a statement may reach, which fails the
/// statement when none is set, outside [`bypass`]: a policy alone would show such a statement no
/// row, which reads as an organization without any.
const ORGANIZATION: &str = "laravel_organization_id";

/// Enables and forces row-level security on a scoped model's table, with a policy that keeps the
/// rows of the organization `laravel_organization.organization_id` names, but inside [`bypass`].
/// A query of the table when it names none fails, saying where to run it, rather than come back
/// empty. A project model's rows are its organization's projects'. Forcing it applies the policy
/// to the table's owner too, which is usually the application's role; superusers and roles with
/// `BYPASSRLS` still see everything. It does nothing on MySQL and SQLite, so one migration serves
/// every database.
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
    let current = format!("{ORGANIZATION}('{}')", scoped.table.replace('\'', "''"));
    let rows = match scoped.level {
        Level::Organization => format!("{} = {current}", quote(scoped.column)),
        Level::Project => format!(
            "{} in (select id from projects where organization_id = {current})",
            quote(scoped.column)
        ),
    };
    let check = format!("(current_setting('{BYPASS}', true) = 'on' or {rows})");
    // Looked up rather than `drop policy if exists`, which logs a notice on every first run...
    let exists = !laravel::db::query!(
        tx,
        "select 1 from pg_policy where polrelid = to_regclass({table}) and polname = 'laravel_organization'"
    )
    .select()
    .await?
    .is_empty();
    let mut statements = vec![
        organization_function(),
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

/// The function the policies call with their table's name: the organization the setting names,
/// none inside [`bypass`], and an error that says what to do when neither is set.
fn organization_function() -> String {
    let message = "No organization is set for row-level security, which protects `%s`: run this inside `organization.execute(..)`, a request behind `IdentifyOrganization` or a job with `InOrganization`, with `row_level_security()` on the provider, or read and write across organizations inside `rls::bypass(|| ..)`.";
    format!(
        "create or replace function {ORGANIZATION}(protected text) returns bigint language plpgsql stable as $$
begin
    if current_setting('{BYPASS}', true) = 'on' then
        return null;
    end if;
    if coalesce(current_setting('{SETTING}', true), '') = '' then
        raise exception using errcode = 'insufficient_privilege', message = format('{message}', protected);
    end if;
    return current_setting('{SETTING}', true)::bigint;
end
$$"
    )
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

/// Runs `work` with every organization's rows in reach: past the policies [`enable`] gives tables,
/// in a transaction on PostgreSQL that tells them so, and past the package's guard, as
/// [`without_organization_scope`](crate::without_organization_scope) is. For code that reads or
/// writes across organizations, as a scheduled command's read of what's due in every one, or a
/// data migration:
///
/// ```no_run
/// use laravel_organization::rls;
/// # use laravel::model::model;
/// # #[laravel_organization::belongs_to_organization]
/// # #[model]
/// # pub struct Reminder { pub id: i64, pub organization_id: i64, pub due_at: laravel::time::Timestamp }
///
/// # async fn example() -> laravel::Result<()> {
/// let due = rls::bypass(|| {
///     Reminder::query()
///         .filter(Reminder::due_at.is_past())
///         .pluck(Reminder::organization_id)
/// })
/// .await?;
/// # Ok(()) }
/// ```
///
/// An [`execute`](crate::Organization::execute) inside it is held to its organization again. An
/// error from `work` rolls the transaction back. On MySQL and SQLite it runs `work` inside
/// `without_organization_scope` alone.
///
/// # Errors
///
/// `work`'s errors, and the database's.
pub async fn bypass<T, F>(work: impl FnOnce() -> F) -> laravel::Result<T>
where
    F: IntoFuture<Output = laravel::Result<T>>,
{
    let work = crate::without_organization_scope(async { work().await });
    if laravel::db::default_connection()?.driver() != Driver::Postgres {
        return work.await;
    }
    with_settings(None, true, work).await
}

/// Runs `work`, a request's, a job's, `execute`'s, a purge's or an export's, in a transaction that
/// sets the organization for the policies and turns [`bypass`] off for it, when the application
/// turned row-level security on, on PostgreSQL; else it just runs it. An error from `work` rolls
/// the transaction back.
pub(crate) async fn within<T>(
    organization_id: i64,
    work: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    if !crate::service_provider::tenancy().await?.rls
        || laravel::db::default_connection()?.driver() != Driver::Postgres
    {
        return work.await;
    }
    with_settings(Some(organization_id), false, work).await
}

tokio::task_local! {
    /// Whether the request's writes stand even if it fails, as [`commit_even_on_error`] asks.
    static KEPT: Cell<bool>;
}

/// Runs a request's `work` [`within`] its organization, rolling its writes back when it ends in
/// an error, as Laravel's `DB::transaction` does for an exception: a handler's or a later
/// middleware's `Err`, an abort or a panic, which the framework has already rendered as the
/// response. A response the handler returns commits, whatever its status, as does a request
/// that [`commit_even_on_error`] marked.
pub(crate) async fn within_request(
    organization_id: i64,
    work: impl Future<Output = Response>,
) -> laravel::Result<Response> {
    let mut failed = None;
    let committed = KEPT
        .scope(Cell::new(false), async {
            within(organization_id, async {
                let response = work.await;
                if response.error().is_none() || KEPT.with(Cell::get) {
                    return Ok(response);
                }
                failed = Some(response);
                // Discarded: it only rolls the transaction back...
                Err(laravel::abort(500))
            })
            .await
        })
        .await;
    failed.map_or(committed, Ok)
}

/// Commits the request's transaction even if the request then ends in an error, for a write that
/// must stand whatever the handler does next: a sign-in link claimed so it works once, a replay
/// row, a lockout counter. With
/// [`row_level_security`](crate::OrganizationServiceProvider::row_level_security), a request
/// behind [`IdentifyOrganization`](struct@crate::IdentifyOrganization) runs in a transaction that
/// an `Err` or an abort rolls back, so a refusal after the write would undo it.
///
/// ```no_run
/// use laravel::model::create;
/// use laravel_organization::rls;
/// # use laravel::model::model;
/// # #[laravel_organization::belongs_to_organization]
/// # #[model]
/// # pub struct LoginAttempt { pub id: i64, pub organization_id: i64, pub email: String }
///
/// # async fn example(email: String, password_matches: bool) -> laravel::Result<()> {
/// // POST /login
/// create!(LoginAttempt { email }).await?;
/// rls::commit_even_on_error();
/// if !password_matches {
///     // The attempt stays counted...
///     return Err(laravel::abort(422));
/// }
/// # Ok(()) }
/// ```
///
/// The request's writes are one transaction, so all of them stay, before the call and after:
/// call it once the write that must stand is done. They stay the request's organization's, which
/// the policies held them to, and it takes no other connection. A panic still rolls them back;
/// so does a failed `execute` or `db::transaction` inside the request, for what it wrote, and a
/// statement that fails aborts the transaction, which then can't commit: run one that may fail,
/// as an insert into a unique index, in a `db::transaction`. Outside such a request it does
/// nothing: a job's and an `execute`'s transaction commits when its work returns `Ok`, and on
/// MySQL and SQLite, or without row-level security, a request's writes stand anyway.
pub fn commit_even_on_error() {
    let _ = KEPT.try_with(|kept| kept.set(true));
}

/// Runs `work` in a transaction with the organization and the bypass set as given, then puts back
/// what an outer transaction had.
async fn with_settings<T>(
    organization_id: Option<i64>,
    bypass: bool,
    work: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    // Boxed, as `execute`'s is, since a command's or a purge's work can be a large future...
    let work = Box::pin(work);
    laravel::db::transaction(async |tx| {
        // An outer transaction's, as a request's around an `execute`, comes back after...
        let rows = laravel::db::query!(
            tx,
            "select current_setting('laravel_organization.organization_id', true) as organization, current_setting('laravel_organization.bypass', true) as bypass"
        )
        .select()
        .await?;
        let outer: (Option<String>, Option<String>) =
            (rows[0].try_get("organization")?, rows[0].try_get("bypass")?);
        let organization = organization_id.map(|id| id.to_string()).unwrap_or_default();
        let bypass = if bypass { "on" } else { "" };
        set(tx, &organization, bypass).await?;
        let output = work.await?;
        // The transaction's end clears them, unless it's a savepoint of an outer one, which this
        // puts the outer's back for; a rollback puts them back itself...
        set(
            tx,
            &outer.0.unwrap_or_default(),
            &outer.1.unwrap_or_default(),
        )
        .await?;
        Ok(output)
    })
    .await
}

async fn set(tx: &mut Transaction<'_>, organization: &str, bypass: &str) -> laravel::Result<()> {
    laravel::db::query!(
        tx,
        "select set_config('laravel_organization.organization_id', {organization}, true), set_config('laravel_organization.bypass', {bypass}, true)"
    )
    .select()
    .await?;
    Ok(())
}

/// Says, once a server starts with [`row_level_security`](crate::OrganizationServiceProvider::row_level_security)
/// on PostgreSQL, what keeps the policies from holding: a role they don't apply to, tables whose
/// policy is still one from before 0.4, which shows every row with no organization set, and
/// scoped tables with no policy.
/// In a task of its own, so a slow query doesn't hold the boot.
pub(crate) fn warn_when_it_cant_hold() {
    laravel::task::spawn(async {
        if let Ok(problems) = problems().await {
            for problem in problems {
                tracing::warn!(target: "laravel_organization", "{problem}");
            }
        }
    });
}

/// Refuses the boot of a server that requires row-level security, with
/// [`require_row_level_security`](crate::OrganizationServiceProvider::require_row_level_security)
/// or `ORGANIZATION_REQUIRE_RLS`, for what [`warn_when_it_cant_hold`] would warn of, and when it
/// can't tell.
pub(crate) async fn refuse_when_it_cant_hold() -> laravel::Result<()> {
    const SKIP: &str = "A command that runs as the database's owner, as `migrate`, starts with `ORGANIZATION_REQUIRE_RLS=false`.";
    let problems = problems().await.map_err(|error| {
        laravel::abort_with(
            500,
            format!(
                "The server doesn't start, as row-level security is required and couldn't be checked: {error}. {SKIP}"
            ),
        )
    })?;
    if problems.is_empty() {
        return Ok(());
    }
    Err(laravel::abort_with(
        500,
        format!(
            "{} The server doesn't start, as `require_row_level_security()` or `ORGANIZATION_REQUIRE_RLS` asks. {SKIP}",
            problems.join(" ")
        ),
    ))
}

async fn problems() -> laravel::Result<Vec<String>> {
    let connection = laravel::db::default_connection()?;
    if connection.driver() != Driver::Postgres {
        return Ok(Vec::new());
    }
    let mut problems = Vec::new();
    // The writer's role, and a reader's, which reads outside a transaction go to, and the tables
    // whose policy doesn't apply to it, as row-level security is off for them or not forced on
    // their owner, which `enable` leaves neither...
    let role = "select current_user::text as name, rolsuper or rolbypassrls as past, (select string_agg(format('`%s`', c.relname), ', ' order by c.relname) from pg_policy p join pg_class c on c.oid = p.polrelid where p.polname = 'laravel_organization' and not (c.relrowsecurity and (c.relforcerowsecurity or not pg_has_role(c.relowner, 'USAGE')))) as inert from pg_roles where rolname = current_user";
    let mut roles = vec![connection.query(role).use_write_connection()];
    if connection.configuration().read.is_some() {
        roles.push(connection.query(role));
    }
    for role in roles {
        let Some(role) = role.select().await?.into_iter().next() else {
            continue;
        };
        let name: String = role.try_get("name")?;
        let mut found = Vec::new();
        if role.try_get::<bool>("past")? {
            found.push(format!(
                "Row-level security doesn't apply to the database role `{name}`, a superuser or a role with BYPASSRLS, so it sees every organization's rows: connect the application as a role that's neither, and keep `{name}` for migrations and backups."
            ));
        }
        if let Some(tables) = role.try_get::<Option<String>>("inert")? {
            found.push(format!(
                "The policies of {tables} don't apply to the database role `{name}`, as row-level security is off for the table or not forced on its owner: run `rls::enable` for each table again, in a new migration."
            ));
        }
        for problem in found {
            if !problems.contains(&problem) {
                problems.push(problem);
            }
        }
    }
    let lenient = connection
        .query("select c.relname::text as name from pg_policy p join pg_class c on c.oid = p.polrelid where p.polname = 'laravel_organization' and pg_get_expr(p.polqual, p.polrelid) not like '%laravel_organization_id(%' order by 1")
        .select()
        .await?;
    if !lenient.is_empty() {
        let tables = lenient
            .iter()
            .map(|row| {
                row.try_get::<String>("name")
                    .map(|name| format!("`{name}`"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        problems.push(format!(
            "The policies of {} are still the ones from before laravel-organization 0.4, which show every row when no organization is set, where 0.4's refuse the query: run `rls::enable` for each table again, in a new migration.",
            tables.join(", ")
        ));
    }
    // ...and the scoped tables in the database that `enable` never ran for, but `projects`, which
    // the middleware reads before it sets the organization.
    let names = inventory::iter::<ScopedTable>
        .into_iter()
        .filter(|scoped| scoped.table != <crate::Project as laravel::model::Model>::META.table)
        .map(|scoped| format!("'{}'", scoped.table.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(", ");
    let unprotected: Option<String> = connection
        .query(AssertSqlSafe(format!("select string_agg(format('`%s`', name), ', ' order by name) as tables from (select distinct unnest(array[{names}]::text[]) as name) as scoped where to_regclass(quote_ident(name)) is not null and not exists (select 1 from pg_policy where polrelid = to_regclass(quote_ident(name)) and polname = 'laravel_organization')")))
        .select()
        .await?[0]
        .try_get("tables")?;
    if let Some(tables) = unprotected {
        problems.push(format!(
            "No row-level security policy protects {tables}, so only the guard keeps each organization to its own rows there: run `rls::enable` for each table, in a new migration."
        ));
    }
    Ok(problems)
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
