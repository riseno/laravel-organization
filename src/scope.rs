use std::collections::HashMap;
use std::ops::Deref;

use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::db::{Builder, Condition, QueryInfo, col};
use laravel::model::{Column, Model, ModelNotFound};
use laravel::routing::Params;
use laravel::routing::RouteModel;

use crate::{Error, Project, current};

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
        let projects = Project::query()
            .filter(<Project as BelongsToTenant>::tenant_scope())
            .select_column(Project::id);
        Self::__query().filter(Self::__TENANT.column.is_in(projects))
    }
}

/// A scoped model's table, which the guard checks every query of.
#[doc(hidden)]
#[derive(Debug)]
pub struct ScopedTable {
    pub model: &'static str,
    pub table: &'static str,
    pub key: &'static str,
    pub column: &'static str,
    pub level: Level,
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
    // PostgreSQL quotes names with `"`, MySQL and SQLite with backticks...
    let sql = sql.replace('"', "`");
    let statement = sql
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let writes = matches!(statement.as_str(), "update" | "delete");
    // An insert gets its tenant from the model's `creating` hook...
    if !writes && !matches!(statement.as_str(), "select" | "with") {
        return Ok(());
    }
    // A write's tenant column counts only in its condition, not in what it sets...
    let (changes, condition) = match sql.split_once(" where ") {
        Some((changes, condition)) if writes => (changes, condition),
        None if writes => (sql.as_str(), ""),
        _ => ("", sql.as_str()),
    };

    for table in tables {
        if !sql.contains(&format!("`{}`", table.table)) {
            continue;
        }
        if compares(changes, table, &[" = "]) {
            return Err(Error::CrossTenantWrite {
                model: table.model,
                level: table.level.name(),
            });
        }
        if compares(condition, table, &[" is null"]) {
            return Err(table.level.none_current());
        }
        // A model's own update or delete names only its key, after its hooks checked its tenant...
        if compares(condition, table, &[" = ", " in ", " in(", " is not null"])
            || (writes && by_key(condition, table) && current::take_checked_write(table.table))
        {
            continue;
        }
        return Err(Error::UnscopedQuery {
            model: table.model,
            table: table.table,
            column: table.column,
            level: table.level.name(),
        });
    }
    Ok(())
}

/// Whether `sql` compares the table's tenant column, qualified with the table or not, with one of
/// `operators`.
fn compares(sql: &str, table: &ScopedTable, operators: &[&str]) -> bool {
    let column = format!("`{}`", table.column);
    let qualifier = format!("`{}`.", table.table);
    sql.match_indices(&column).any(|(at, _)| {
        let before = &sql[..at];
        let after = &sql[at + column.len()..];
        (!before.ends_with('.') || before.ends_with(&qualifier))
            && operators.iter().any(|operator| after.starts_with(operator))
    })
}

/// Whether the write's only condition is the row's key, as a model's own write is.
fn by_key(condition: &str, table: &ScopedTable) -> bool {
    condition
        .strip_prefix(&format!("`{}`.`{}` = ", table.table, table.key))
        .is_some_and(|placeholder| {
            placeholder == "?"
                || placeholder.strip_prefix('$').is_some_and(|number| {
                    !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
                })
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
    fn postgres_quoting_and_placeholders_read_the_same() {
        assert!(check(r#"SELECT * FROM "invoices""#).is_err());
        assert_eq!(
            check(r#"select * from "invoices" where "invoices"."organization_id" = $1"#),
            Ok(())
        );
        assert!(by_key(r#"`invoices`.`id` = $1"#, &INVOICES));
        assert!(!by_key(r#"`invoices`.`id` = $1 or 1 = 1"#, &INVOICES));
    }
}
