use std::collections::HashMap;
use std::ops::Deref;

use futures_util::future::BoxFuture;

use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::db::{Builder, Condition, QueryInfo, col};
use laravel::model::{Column, Model, ModelNotFound};
use laravel::routing::Params;
use laravel::routing::RouteModel;
use serde::Serialize;

use crate::{Error, OrganizationConfig, Project, http::current};

/// The level whose rows a scoped model's rows belong to.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Organization,
    Project,
}

impl Level {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Organization => "organization",
            Self::Project => "project",
        }
    }

    /// The current tenant's key at this level.
    pub(crate) fn current(self) -> Option<i64> {
        match self {
            Self::Organization => current::organization().map(|organization| organization.id),
            Self::Project => current::project().map(|project| project.id),
        }
    }

    pub(crate) fn none_current(self) -> Error {
        match self {
            Self::Organization => Error::NoCurrentOrganization,
            Self::Project => Error::NoCurrentProject,
        }
    }
}

/// The column that ties a scoped model's rows to their tenant.
#[doc(hidden)]
pub struct TenantColumn<M> {
    pub level: Level,
    pub column: Column<M, i64>,
}

/// A model whose rows belong to an organization or a project, which
/// [`#[belongs_to_organization]`](crate::belongs_to_organization) and
/// [`#[belongs_to_project]`](crate::belongs_to_project) implement.
///
/// Its queries start from [`scoped`](Self::scoped), creates fill in the current tenant, and an
/// unscoped query of its table, such as `Invoice::all()`, fails with
/// [`Error::UnscopedQuery`] instead of returning every tenant's rows.
pub trait BelongsToTenant: Model {
    #[doc(hidden)]
    const __TENANT: TenantColumn<Self>;

    #[doc(hidden)]
    fn __query() -> Builder<Self>;

    /// A query of the current tenant's rows. With no tenant current, running it fails with
    /// [`Error::NoCurrentOrganization`] or [`Error::NoCurrentProject`].
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// use laravel_organization::prelude::*;
    ///
    /// # #[belongs_to_organization]
    /// # #[model]
    /// # pub struct Invoice { pub id: i64, pub organization_id: i64, pub paid: bool }
    /// # async fn example() -> laravel::Result<()> {
    /// let unpaid = Invoice::scoped().filter(Invoice::paid.eq(false)).get().await?;
    /// let invoice = Invoice::scoped().find_or_fail(42).await?;
    /// # Ok(()) }
    /// ```
    fn scoped() -> Builder<Self> {
        Self::__query().filter(Self::tenant_scope())
    }

    /// The condition that keeps the current tenant's rows, for a relation's query or an eager
    /// load:
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, model};
    /// use laravel_organization::prelude::*;
    ///
    /// # #[model] pub struct User { pub id: i64, #[has_many] pub invoices: HasMany<Invoice> }
    /// # #[belongs_to_organization]
    /// # #[model]
    /// # pub struct Invoice { pub id: i64, pub organization_id: i64, pub user_id: i64 }
    /// # async fn example(user: User) -> laravel::Result<()> {
    /// let invoices = user.invoices().filter(Invoice::tenant_scope()).get().await?;
    /// # Ok(()) }
    /// ```
    #[must_use]
    fn tenant_scope() -> Condition {
        let TenantColumn { level, column } = Self::__TENANT;
        match level.current() {
            Some(id) => column.eq(id),
            // Matches no row, and the guard turns it into `NoCurrentOrganization`...
            None => column.expr().is_null(),
        }
    }

    /// A query of every tenant's rows, for code that means to read across organizations, such as
    /// an admin report.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// use laravel_organization::prelude::*;
    ///
    /// # #[belongs_to_organization]
    /// # #[model]
    /// # pub struct Invoice { pub id: i64, pub organization_id: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let count = Invoice::without_organization_scope().count().await?;
    /// # Ok(()) }
    /// ```
    fn without_organization_scope() -> Builder<Self> {
        // A condition on the tenant column that every row meets, which the guard lets through...
        Self::__query().filter(Self::__TENANT.column.expr().is_not_null())
    }
}

/// A model whose rows belong to a project, which [`#[belongs_to_project]`](crate::belongs_to_project)
/// implements.
pub trait BelongsToProject: BelongsToTenant {
    /// A query of the rows of every project in the current organization.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// use laravel_organization::prelude::*;
    ///
    /// # #[belongs_to_project]
    /// # #[model]
    /// # pub struct Task { pub id: i64, pub project_id: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let tasks = Task::without_project_scope().get().await?;
    /// # Ok(()) }
    /// ```
    fn without_project_scope() -> Builder<Self> {
        if own_databases() {
            // The organization's own database has its projects' rows only...
            return Self::__query().filter(Self::__TENANT.column.expr().is_not_null());
        }
        let projects = Project::query()
            .filter(<Project as BelongsToTenant>::tenant_scope())
            .select_column(Project::id);
        Self::__query().filter(Self::__TENANT.column.is_in(projects))
    }
}

/// A scoped model's table, which the guard checks every query of, and an organization's export
/// and purge read and delete.
#[doc(hidden)]
#[derive(Debug)]
pub struct ScopedTable {
    pub model: &'static str,
    pub table: &'static str,
    pub key: &'static str,
    pub column: &'static str,
    pub level: Level,
    pub export: fn(i64) -> BoxFuture<'static, laravel::Result<serde_json::Value>>,
    pub purge: fn(i64) -> BoxFuture<'static, laravel::Result<u64>>,
}

/// The rows of a scoped model that belong to the organization, at either level: in its own
/// database, all of them.
fn rows_of<M: BelongsToTenant>(organization_id: i64) -> Builder<M> {
    let TenantColumn { level, column } = M::__TENANT;
    M::__query().filter(match level {
        Level::Organization => column.eq(organization_id),
        Level::Project if own_databases() => column.expr().is_not_null(),
        Level::Project => column.is_in(
            Project::query()
                .filter(Project::organization_id.eq(organization_id))
                .select_column(Project::id),
        ),
    })
}

/// Whether each organization has a database of its own.
fn own_databases() -> bool {
    laravel::context::Context::current().is_some()
        && laravel::config()
            .section::<OrganizationConfig>()
            .own_databases
}

/// The organization's rows of `M`, as its model serializes them.
#[doc(hidden)]
pub fn export<M: BelongsToTenant + Serialize>(
    organization_id: i64,
) -> BoxFuture<'static, laravel::Result<serde_json::Value>> {
    let rows = rows_of::<M>(organization_id).get();
    Box::pin(async move { Ok(serde_json::to_value(rows.await?)?) })
}

/// Deletes the organization's rows of `M`.
#[doc(hidden)]
pub fn purge<M: BelongsToTenant>(organization_id: i64) -> BoxFuture<'static, laravel::Result<u64>> {
    Box::pin(rows_of::<M>(organization_id).delete())
}

inventory::collect!(ScopedTable);

/// Fails a query that reads or changes a scoped model's table without its tenant column.
pub(crate) fn guard(query: &QueryInfo) -> laravel::Result<()> {
    if current::across_tenants() {
        return Ok(());
    }
    Ok(check(&query.sql, inventory::iter::<ScopedTable>)?)
}

fn check<'a>(sql: &str, tables: impl IntoIterator<Item = &'a ScopedTable>) -> Result<(), Error> {
    let sql = normalize(sql);
    let statement = sql.split(' ').next().unwrap_or_default();
    if statement == "insert" {
        return check_insert(&sql, tables);
    }
    let writes = matches!(statement, "update" | "delete");
    if !writes && !matches!(statement, "select" | "with") {
        return Ok(());
    }
    // A write's tenant column counts only in its condition, not in what it sets...
    let (changes, condition) = match sql.split_once(" where ") {
        Some((changes, condition)) if writes => (changes, condition),
        None if writes => (sql.as_str(), ""),
        _ => ("", sql.as_str()),
    };

    for table in tables {
        if occurrences(&sql, table.table).next().is_none() {
            continue;
        }
        if compares(changes, table, &["="]) {
            return Err(Error::CrossTenantWrite {
                model: table.model,
                level: table.level.name(),
            });
        }
        if compares(condition, table, &["is null"]) {
            return Err(table.level.none_current());
        }
        // A model's own update or delete, and MySQL's read of a row it just inserted, name only
        // the row's key, right after the model's hooks checked its tenant...
        if compares(condition, table, &["=", "in ", "in(", "is not null"])
            || (by_key(&sql, table) && current::take_checked_write(table.table))
        {
            continue;
        }
        return Err(unscoped(table));
    }
    Ok(())
}

/// The SQL in lower case, without quotes around names and with single spaces, so the SQL that
/// each driver gets and SQL written by hand read the same.
fn normalize(sql: &str) -> String {
    sql.replace(['"', '`'], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// An insert gets its tenant from the model's `creating` hook, so one that no hook checked, such
/// as `Invoice::insert`, is refused while a tenant is current: the guard sees placeholders, not the
/// tenant they bind. An upsert would also change the rows it conflicts with, of any tenant.
fn check_insert<'a>(
    sql: &str,
    tables: impl IntoIterator<Item = &'a ScopedTable>,
) -> Result<(), Error> {
    let target = sql.strip_prefix("insert into ").unwrap_or_default();
    let Some(table) = tables.into_iter().find(|table| {
        target
            .strip_prefix(table.table)
            .is_some_and(|rest| !rest.starts_with(is_name))
    }) else {
        return Ok(());
    };
    if sql.contains(" on conflict ") || sql.contains(" on duplicate key update ") {
        return Err(unscoped(table));
    }
    // An insert that reads the row back itself uses up the hooks' check; MySQL's reads it back
    // by key next, which uses it up then...
    let checked = if sql.contains(" returning ") {
        current::take_checked_write(table.table)
    } else {
        current::has_checked_write(table.table)
    };
    if !checked && table.level.current().is_some() {
        return Err(Error::UnscopedInsert {
            model: table.model,
            table: table.table,
            column: table.column,
            level: table.level.name(),
        });
    }
    Ok(())
}

fn unscoped(table: &ScopedTable) -> Error {
    Error::UnscopedQuery {
        model: table.model,
        table: table.table,
        column: table.column,
        level: table.level.name(),
    }
}

/// Whether a character can be part of an unquoted name.
fn is_name(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// Where `name` appears in `sql` as a whole name, as `(before, after)`.
fn occurrences<'a>(sql: &'a str, name: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
    sql.match_indices(name).filter_map(move |(at, _)| {
        let (before, after) = (&sql[..at], &sql[at + name.len()..]);
        let whole = !before.ends_with(is_name) && !after.starts_with(is_name);
        whole.then_some((before, after))
    })
}

/// Whether `sql` compares the table's tenant column, qualified with the table or not, with one of
/// `operators`.
fn compares(sql: &str, table: &ScopedTable, operators: &[&str]) -> bool {
    occurrences(sql, table.column).any(|(before, after)| {
        let qualified = match before.strip_suffix('.') {
            Some(qualifier) => occurrences(qualifier, table.table).any(|(_, rest)| rest.is_empty()),
            None => true,
        };
        let after = after.trim_start();
        qualified && operators.iter().any(|operator| after.starts_with(operator))
    })
}

/// Whether the statement's only condition is the row's key, as a model's own update and delete
/// are, and MySQL's read of a row it just inserted.
fn by_key(sql: &str, table: &ScopedTable) -> bool {
    let Some((_, condition)) = sql.split_once(" where ") else {
        return false;
    };
    let Some(placeholder) = condition.strip_prefix(&format!("{}.{} = ", table.table, table.key))
    else {
        return false;
    };
    let placeholder = placeholder.strip_suffix(" limit 1").unwrap_or(placeholder);
    placeholder == "?"
        || placeholder.strip_prefix('$').is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// A scoped model bound from its route parameter within the current tenant, as a handler
/// argument. A key of another tenant's row is a `404`, as a missing row is:
///
/// ```no_run
/// # use laravel::model::model;
/// use laravel_organization::Scoped;
///
/// # #[laravel_organization::belongs_to_organization]
/// # #[model]
/// # pub struct Invoice { pub id: i64, pub organization_id: i64 }
/// // GET /invoices/{invoice}
/// pub async fn show(Scoped(invoice): Scoped<Invoice>) -> String {
///     format!("Invoice {}", invoice.id)
/// }
/// ```
///
/// It finds the row by the model's key, or by its `route_key` when that's a text column.
#[derive(Clone, Debug)]
pub struct Scoped<M>(pub M);

impl<M> Deref for Scoped<M> {
    type Target = M;

    fn deref(&self) -> &M {
        &self.0
    }
}

impl<S, M> FromRequestParts<S> for Scoped<M>
where
    S: Send + Sync,
    M: BelongsToTenant + RouteModel,
{
    type Rejection = laravel::Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> laravel::Result<Self> {
        let Params(params) =
            Params::<HashMap<String, String>>::from_request_parts(parts, state).await?;
        let not_found = || {
            laravel::Error::from(ModelNotFound {
                model: M::META.name,
                key: None,
            })
        };
        let value = params.get(M::PARAMETER).ok_or_else(not_found)?;
        let query = M::scoped();
        let query = if M::META.route_key == M::META.key.name() {
            let key = serde_json::from_str::<<M as Model>::Key>(value)
                .or_else(|_| serde_json::from_value(serde_json::Value::String(value.clone())))
                .map_err(|_| not_found())?;
            query.filter(M::META.key.eq(key))
        } else {
            query.filter(col(format!("{}.{}", M::META.table, M::META.route_key)).eq(value.as_str()))
        };
        query.first().await?.map(Self).ok_or_else(not_found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVOICES: ScopedTable = ScopedTable {
        model: "Invoice",
        table: "invoices",
        key: "id",
        column: "organization_id",
        level: Level::Organization,
        export: |_| unreachable!(),
        purge: |_| unreachable!(),
    };

    fn check(sql: &str) -> Result<(), Error> {
        super::check(sql, [&INVOICES])
    }

    #[test]
    fn a_query_of_another_table_passes() {
        assert_eq!(check("select `users`.`id` from `users`"), Ok(()));
        assert_eq!(check("select * from `invoices_archive`"), Ok(()));
    }

    #[test]
    fn a_read_needs_the_tenant_column() {
        let unscoped =
            check("select `invoices`.`id`, `invoices`.`organization_id` from `invoices`");
        assert!(matches!(
            unscoped,
            Err(Error::UnscopedQuery {
                model: "Invoice",
                ..
            })
        ));
        assert!(check("select * from `invoices` where `invoices`.`id` = ? limit 1").is_err());
        assert!(check("select * from `invoices` where `invoices`.`id` in (?)").is_err());
        assert_eq!(
            check("select * from `invoices` where `invoices`.`organization_id` = ?"),
            Ok(())
        );
        assert_eq!(
            check("select * from `invoices` where `organization_id` in (?, ?)"),
            Ok(())
        );
        assert_eq!(
            check("select count(*) from `invoices` where `invoices`.`organization_id` is not null"),
            Ok(())
        );
    }

    #[test]
    fn another_tables_tenant_column_doesnt_scope_this_one() {
        let joined = "select * from `invoices` inner join `projects` on `projects`.`id` = `invoices`.`project_id` where `projects`.`organization_id` = ?";
        assert!(check(joined).is_err());
    }

    #[test]
    fn no_current_tenant_fails_closed() {
        let none = check("select * from `invoices` where `invoices`.`organization_id` is null");
        assert_eq!(none, Err(Error::NoCurrentOrganization));
    }

    #[test]
    fn a_write_by_key_alone_needs_the_models_hooks() {
        // Without a context, no hook has checked the row...
        assert!(check("update `invoices` set `number` = ? where `invoices`.`id` = ?").is_err());
        assert!(check("delete from `invoices` where `invoices`.`id` = ?").is_err());
        assert!(check("update `invoices` set `number` = ?").is_err());
        assert!(check("delete from `invoices` where `invoices`.`number` = ?").is_err());
        assert_eq!(
            check("delete from `invoices` where `invoices`.`organization_id` = ?"),
            Ok(())
        );
        assert_eq!(
            check("insert into `invoices` (`number`) values (?)"),
            Ok(())
        );
    }

    #[test]
    fn a_write_cant_move_rows_to_another_tenant() {
        let moved = check(
            "update `invoices` set `organization_id` = ? where `invoices`.`organization_id` = ?",
        );
        assert!(matches!(moved, Err(Error::CrossTenantWrite { .. })));
    }

    #[test]
    fn sql_written_by_hand_reads_the_same() {
        assert!(check("SELECT * FROM invoices").is_err());
        assert!(check("select *\n  from invoices\n  where number = ?").is_err());
        assert!(check("UPDATE invoices SET paid = 1").is_err());
        assert!(check("DELETE FROM invoices WHERE id = 3").is_err());
        assert_eq!(
            check("SELECT * FROM invoices WHERE organization_id=$1"),
            Ok(())
        );
        assert_eq!(
            check("SELECT * FROM invoices i WHERE i.number = ? AND organization_id IN (1, 2)"),
            Ok(())
        );
        assert!(
            check("UPDATE invoices SET organization_id = 2 WHERE organization_id = 1").is_err()
        );
        assert_eq!(check("SELECT * FROM invoice_lines"), Ok(()));
        assert!(check("INSERT INTO invoices (id, number) VALUES (1, 'x') ON CONFLICT (id) DO UPDATE SET number = 'y'").is_err());
        assert_eq!(
            check("INSERT INTO invoice_lines (id) VALUES (1) ON CONFLICT (id) DO NOTHING"),
            Ok(())
        );
    }

    #[test]
    fn mysqls_read_of_an_inserted_row_needs_the_models_hooks() {
        // MySQL has no `returning`, so `create!` reads the row back by its key...
        let read_back = "select `invoices`.`id`, `invoices`.`organization_id` from `invoices` where `invoices`.`id` = ? limit 1";
        assert!(by_key(&normalize(read_back), &INVOICES));
        assert!(
            check(read_back).is_err(),
            "without the hooks' check, it's a `find`"
        );
        assert_eq!(
            check("insert into `invoices` (`number`, `organization_id`) values (?, ?)"),
            Ok(())
        );
    }

    #[test]
    fn an_upsert_would_change_any_tenants_rows() {
        for upsert in [
            "insert into `invoices` (`id`, `number`) values (?, ?) on conflict (`id`) do update set `number` = `excluded`.`number`",
            "insert into `invoices` (`id`, `number`) values (?, ?) on duplicate key update `number` = values(`number`)",
        ] {
            assert!(
                matches!(check(upsert), Err(Error::UnscopedQuery { .. })),
                "{upsert}"
            );
        }
    }

    #[test]
    fn the_sql_postgres_and_mysql_get_reads_the_same() {
        // As laravel-rust 0.3.0 writes it for each, captured from PostgreSQL 16 and MySQL 8.4...
        for scoped in [
            r#"select "invoices"."id", "invoices"."organization_id" from "invoices" where "invoices"."organization_id" = $1 and "invoices"."id" = $2 limit 1"#,
            r#"update "invoices" set "paid" = $1, "updated_at" = $2 where "invoices"."organization_id" = $3"#,
            r#"delete from "invoices" where "invoices"."organization_id" = $1 and "invoices"."id" = $2"#,
            r#"select count(*) as "aggregate" from "invoices" where "invoices"."organization_id" is not null"#,
            "select `invoices`.`id` from `invoices` where `invoices`.`organization_id` = ? and `invoices`.`id` = ? limit 1",
            "update `invoices` set `paid` = ?, `updated_at` = ? where `invoices`.`organization_id` = ?",
            "delete from `invoices` where `invoices`.`organization_id` = ? and `invoices`.`id` = ?",
        ] {
            assert_eq!(check(scoped), Ok(()), "{scoped}");
        }
        for unscoped in [
            r#"select "invoices"."id", "invoices"."organization_id" from "invoices""#,
            r#"update "invoices" set "paid" = $1, "updated_at" = $2 where "invoices"."id" = $3"#,
            "select `invoices`.`id`, `invoices`.`organization_id` from `invoices` where `invoices`.`id` in (?)",
            "delete from `invoices` where `invoices`.`id` = ?",
        ] {
            assert!(check(unscoped).is_err(), "{unscoped}");
        }
        let returning = r#"insert into "invoices" ("number", "organization_id") values ($1, $2) returning "id", "organization_id""#;
        assert_eq!(check(returning), Ok(()));
    }

    #[test]
    fn postgres_quoting_and_placeholders_read_the_same() {
        assert!(check(r#"SELECT * FROM "invoices""#).is_err());
        assert_eq!(
            check(r#"select * from "invoices" where "invoices"."organization_id" = $1"#),
            Ok(())
        );
        assert!(by_key(
            &normalize(r#"delete from "invoices" where "invoices"."id" = $1"#),
            &INVOICES
        ));
        assert!(!by_key(
            &normalize(r#"delete from "invoices" where "invoices"."id" = $1 or 1 = 1"#),
            &INVOICES
        ));
    }
}
