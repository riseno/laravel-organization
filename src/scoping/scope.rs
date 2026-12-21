use std::collections::HashMap;
use std::ops::Deref;
use std::panic::Location;

use futures_util::future::BoxFuture;

use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::db::{Builder, Condition, Driver, QueryInfo, col};
use laravel::model::{Column, Model, ModelNotFound};
use laravel::routing::Params;
use laravel::routing::RouteModel;
use serde::Serialize;

use crate::http::current::{self, Grant};
use crate::scoping::isolation::central_name;
use crate::{Error, OrganizationConfig, Project};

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
        if current::dispatched_in().is_some() {
            return Error::JobNotInOrganization;
        }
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
/// database, all of them, and on the central one, those of its projects, as every organization's
/// are there.
fn rows_of<M: BelongsToTenant>(organization_id: i64) -> Builder<M> {
    let TenantColumn { level, column } = M::__TENANT;
    let connection = M::META.connection.map_or_else(
        || laravel::db::manager().default_connection_name(),
        str::to_owned,
    );
    let own_database = own_databases() && connection != central_name();
    M::__query().filter(match level {
        Level::Organization => column.eq(organization_id),
        Level::Project if own_database => column.expr().is_not_null(),
        Level::Project => column.is_in(
            Project::query()
                .filter(Project::organization_id.eq(organization_id))
                .select_column(Project::id),
        ),
    })
}

/// Whether each organization has a database of its own.
pub(crate) fn own_databases() -> bool {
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
    // Every statement uses up what its task's hooks checked, inside the opt-out too...
    let grant = current::take_grant();
    if current::across_tenants() {
        return Ok(());
    }
    Ok(check(
        &query.sql,
        grant.as_ref(),
        query.location,
        query.driver,
        inventory::iter::<ScopedTable>.into_iter(),
    )?)
}

/// After a create's insert on MySQL, which has no `returning`, lets its read of the new row
/// through, the next statement, by key from the same call site.
pub(crate) fn inserted(query: &QueryInfo) {
    if returns_rows(query.driver) {
        return;
    }
    let sql = normalize(&query.sql, query.driver);
    if let Some(table) = inserted_into(&sql, inventory::iter::<ScopedTable>) {
        let at = query.location.to_string();
        current::grant(&Grant::ReadBack(table.table.to_owned(), at));
    }
}

/// Whether a create's insert reads its row back with `returning`, as on every database but
/// MySQL, the same as laravel-rust's `Driver::returns_inserted_rows`.
fn returns_rows(driver: Driver) -> bool {
    !matches!(driver, Driver::MySql)
}

fn check<'a>(
    sql: &str,
    grant: Option<&Grant>,
    at: &Location<'_>,
    driver: Driver,
    tables: impl Iterator<Item = &'a ScopedTable> + Clone,
) -> Result<(), Error> {
    let sql = normalize(sql, driver);
    check_normalized(&sql, grant, at, returns_rows(driver), tables)
}

fn check_normalized<'a>(
    sql: &str,
    grant: Option<&Grant>,
    at: &Location<'_>,
    returning: bool,
    tables: impl Iterator<Item = &'a ScopedTable> + Clone,
) -> Result<(), Error> {
    let statement = statement(sql);
    match statement {
        "insert" | "replace" => {
            check_insert(sql, grant, returning, tables.clone())?;
            // ...and what an `insert_using` reads, its select or `table`, as a query of its own...
            for read in ["select", "table"] {
                if let Some((before, _)) = occurrences(sql, read).next() {
                    let read = &sql[before.len()..];
                    check_normalized(read, None, at, returning, tables.clone())?;
                }
            }
            Ok(())
        }
        "update" | "delete" => {
            // A write's tenant column counts only in its condition, not in what it sets...
            let (changes, condition) = sql.split_once(" where ").unwrap_or((sql, ""));
            check_tables(sql, changes, condition, grant, statement, at, tables)
        }
        // A union, `intersect` or `except` reads each of its queries' rows, so each one needs the
        // scope...
        "select" | "with" | "table" | "values" => queries(sql).into_iter().try_for_each(|query| {
            check_tables(query, "", query, grant, statement, at, tables.clone())
        }),
        // A merge inserts, updates or deletes whichever rows it matches, as an upsert does...
        "merge" => tables
            .into_iter()
            .find(|table| names_table(sql, table.table))
            .map_or(Ok(()), |table| Err(unscoped(table))),
        _ => Ok(()),
    }
}

/// The queries of `sql`, normalized, that a union, `intersect` or `except` puts together, however
/// it's spaced, as `(..)union(..)`.
fn queries(sql: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = ["union", "intersect", "except"]
        .into_iter()
        .flat_map(|word| occurrences(sql, word).map(|(before, _)| before.len()))
        .collect();
    starts.sort_unstable();
    starts.push(sql.len());
    let mut start = 0;
    starts
        .into_iter()
        .map(|end| &sql[std::mem::replace(&mut start, end)..end])
        .collect()
}

/// Fails `sql`, a statement or one query of a union, if it reads or changes a scoped table
/// without its tenant column in `condition`, or sets the column in `changes`.
fn check_tables<'a>(
    sql: &str,
    changes: &str,
    condition: &str,
    grant: Option<&Grant>,
    statement: &str,
    at: &Location<'_>,
    tables: impl Iterator<Item = &'a ScopedTable>,
) -> Result<(), Error> {
    for table in tables {
        if !names_table(sql, table.table) {
            continue;
        }
        if tenant_column(changes, table).any(|after| after.starts_with('=')) {
            return Err(Error::CrossTenantWrite {
                model: table.model,
                level: table.level.name(),
            });
        }
        if tenant_column(condition, table).any(|after| after.starts_with("is null")) {
            return Err(table.level.none_current());
        }
        // A model's own update or delete, and MySQL's read of a row it just inserted, name only
        // the row's key, right after the model's hooks checked its tenant...
        if scopes(condition, table)
            || (by_key(sql, table)
                && grant.is_some_and(|grant| allows(grant, statement, table, at)))
        {
            continue;
        }
        return Err(unscoped(table));
    }
    Ok(())
}

/// The SQL in lower case, without comments, without quotes around names and with single spaces,
/// so the SQL that each driver gets and SQL written by hand read the same.
pub(super) fn normalize(sql: &str, driver: Driver) -> String {
    uncommented(sql, driver)
        .replace(['"', '`'], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// `sql` with each comment a space, read as `driver` reads it, so a comment neither hides a table
/// nor scopes a query with a condition it holds: `--` to the line's end, on MySQL only before a
/// space, MySQL's `#` too, and `/* */`, nested on PostgreSQL, but for MySQL's `/*! */` and
/// MariaDB's `/*M! */`, whose contents run. Quotes are read as the driver does, so a comment's
/// start inside them is kept, and a quoted name is spaced from a word it touches, as in
/// `from"invoices"` or SQLite's `from[invoices]`.
fn uncommented(sql: &str, driver: Driver) -> String {
    let (mysql, postgres) = (
        matches!(driver, Driver::MySql | Driver::MariaDb),
        driver == Driver::Postgres,
    );
    let bytes = sql.as_bytes();
    let byte = |at: usize| bytes.get(at).copied();
    let word_at = |at: usize| byte(at).is_some_and(|byte| is_name(byte.into()));
    let line_end = |at: usize| sql[at..].find('\n').map_or(sql.len(), |end| at + end);
    // Past the version a `/*!` may give, as `/*!80000`...
    let version_end = |at: usize| at + sql[at..].bytes().take_while(u8::is_ascii_digit).count();
    let mut uncommented = String::with_capacity(sql.len());
    let (mut at, mut kept) = (0, 0);
    // Inside MySQL's `/*! */`, which its `*/` ends...
    let mut running = false;
    while let Some(next) = byte(at) {
        let comment = match (next, byte(at + 1)) {
            (b'-', Some(b'-'))
                if !mysql
                    || byte(at + 2).is_none_or(|byte| {
                        byte.is_ascii_whitespace() || byte.is_ascii_control()
                    }) =>
            {
                Some(line_end(at))
            }
            (b'#', _) if mysql => Some(line_end(at)),
            (b'/', Some(b'*')) if mysql && byte(at + 2) == Some(b'!') => {
                running = true;
                Some(version_end(at + 3))
            }
            (b'/', Some(b'*')) if driver == Driver::MariaDb && sql[at + 2..].starts_with("M!") => {
                running = true;
                Some(version_end(at + 4))
            }
            (b'/', Some(b'*')) => Some(block_end(bytes, at, postgres)),
            (b'*', Some(b'/')) if running => {
                running = false;
                Some(at + 2)
            }
            _ => None,
        };
        if let Some(end) = comment {
            uncommented.push_str(&sql[kept..at]);
            uncommented.push(' ');
            (at, kept) = (end, end);
            continue;
        }
        let end = match next {
            // PostgreSQL's backslash escapes only in `E'..'`...
            b'\'' => {
                let escape = at.checked_sub(1).is_some_and(|prefix| {
                    bytes[prefix].eq_ignore_ascii_case(&b'e')
                        && !prefix.checked_sub(1).is_some_and(word_at)
                });
                Some(quoted(bytes, at, b'\'', mysql || postgres && escape))
            }
            b'"' => Some(quoted(bytes, at, b'"', mysql)),
            b'`' if !postgres => Some(quoted(bytes, at, b'`', false)),
            b'[' if driver == Driver::Sqlite => Some(quoted(bytes, at, b']', false)),
            b'$' if postgres
                && !at
                    .checked_sub(1)
                    .is_some_and(|before| word_at(before) || bytes[before] == b'$') =>
            {
                dollar_quoted(sql, at)
            }
            _ => None,
        };
        let Some(end) = end else {
            at += 1;
            continue;
        };
        // A name loses its quotes, so it's spaced from a word it touches, and SQLite's brackets
        // are taken off here...
        if matches!(next, b'"' | b'`' | b'[') {
            uncommented.push_str(&sql[kept..at]);
            if at.checked_sub(1).is_some_and(word_at) {
                uncommented.push(' ');
            }
            let name = &sql[at..end];
            if next == b'[' {
                uncommented.push_str(name.trim_start_matches('[').trim_end_matches(']'));
            } else {
                uncommented.push_str(name);
            }
            if word_at(end) {
                uncommented.push(' ');
            }
            kept = end;
        }
        at = end;
    }
    uncommented.push_str(&sql[kept..]);
    uncommented
}

/// Where the text that `bytes[at]` opens ends, past the `close` that ends it: a doubled `close`
/// is in it, and with `escapes`, one after a backslash.
fn quoted(bytes: &[u8], at: usize, close: u8, escapes: bool) -> usize {
    let mut at = at + 1;
    while let Some(&byte) = bytes.get(at) {
        if escapes && byte == b'\\' || byte == close && bytes.get(at + 1) == Some(&close) {
            at += 2;
        } else if byte == close {
            return at + 1;
        } else {
            at += 1;
        }
    }
    bytes.len()
}

/// Where the comment that `/*` at `at` opens ends, past its `*/`, with comments inside it
/// `nested`, as PostgreSQL's are.
fn block_end(bytes: &[u8], at: usize, nested: bool) -> usize {
    let (mut depth, mut at) = (0_usize, at);
    while at + 1 < bytes.len() {
        match (bytes[at], bytes[at + 1]) {
            (b'/', b'*') if nested || depth == 0 => {
                depth += 1;
                at += 2;
            }
            (b'*', b'/') => {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return at;
                }
            }
            _ => at += 1,
        }
    }
    bytes.len()
}

/// Where PostgreSQL's dollar-quoted text that `$` at `at` opens, as `$$..$$` or `$tag$..$tag$`,
/// ends, or `None` for a `$` that opens none, as a placeholder's.
fn dollar_quoted(sql: &str, at: usize) -> Option<usize> {
    let tag = &sql[at + 1..at + 1 + sql[at + 1..].find('$')?];
    if tag.starts_with(|character: char| character.is_ascii_digit())
        || !tag
            .chars()
            .all(|character| is_name(character) || !character.is_ascii())
    {
        return None;
    }
    let delimiter = &sql[at..at + tag.len() + 2];
    let body = at + delimiter.len();
    Some(
        sql[body..]
            .find(delimiter)
            .map_or(sql.len(), |end| body + end + delimiter.len()),
    )
}

/// What a statement, normalized, does: its first word, as `select` or `update`.
pub(super) fn statement(sql: &str) -> &str {
    // A union's queries are in parentheses, on every database but SQLite...
    let sql = sql.trim_start_matches(['(', ' ']);
    &sql[..sql
        .find(|character| !is_name(character))
        .unwrap_or(sql.len())]
}

/// Whether `grant` lets `statement`, by key alone, through for `table`, from `at`.
fn allows(grant: &Grant, statement: &str, table: &ScopedTable, at: &Location<'_>) -> bool {
    match (grant, statement) {
        (Grant::Update(granted), "update") | (Grant::Delete(granted), "delete") => {
            granted == table.table
        }
        (Grant::ReadBack(granted, from), "select") => {
            granted == table.table && *from == at.to_string()
        }
        _ => false,
    }
}

/// The scoped table that an insert's SQL, normalized, inserts into, by its name alone or qualified
/// with a schema, however the statement writes it: `insert into`, `insert ignore`, `insert or
/// replace`, `replace`.
fn inserted_into<'a>(
    sql: &str,
    tables: impl IntoIterator<Item = &'a ScopedTable>,
) -> Option<&'a ScopedTable> {
    const MODIFIERS: [&str; 10] = [
        "into",
        "or",
        "ignore",
        "replace",
        "abort",
        "fail",
        "rollback",
        "low_priority",
        "delayed",
        "high_priority",
    ];
    let target = sql
        .split(' ')
        .skip(1)
        .find(|word| !MODIFIERS.contains(word))?;
    let target = target.split('(').next()?;
    let name = target.rsplit_once('.').map_or(target, |(_, name)| name);
    tables.into_iter().find(|table| {
        table.table.eq_ignore_ascii_case(target) || table.table.eq_ignore_ascii_case(name)
    })
}

/// An insert gets its tenant from the model's `creating` hook, so one that no hook checked, such
/// as `Invoice::insert`, is refused while a tenant is current: the guard sees placeholders, not the
/// tenant they bind. An upsert, `insert ignore` or `replace` is refused outside the opt-out...
fn check_insert<'a>(
    sql: &str,
    grant: Option<&Grant>,
    returning: bool,
    tables: impl IntoIterator<Item = &'a ScopedTable>,
) -> Result<(), Error> {
    let Some(table) = inserted_into(sql, tables) else {
        return Ok(());
    };
    // ...as `insert into` alone does: the others skip, replace or change the rows they conflict
    // with, whichever tenant's they are...
    if !sql.starts_with("insert into ")
        || sql.contains(" on conflict ")
        || sql.contains(" on duplicate key update ")
    {
        return Err(unscoped(table));
    }
    // A create's insert reads its row back with `returning`, where the database can...
    let checked = matches!(grant, Some(Grant::Insert(granted)) if granted == table.table)
        && (sql.contains(" returning ") || !returning);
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

/// Where `name`, in any case, appears in `sql`, normalized, as a whole name, as `(before, after)`.
fn occurrences<'a>(sql: &'a str, name: &str) -> impl Iterator<Item = (&'a str, &'a str)> {
    // In lower case, as `sql` is, so a table named with capitals is found too...
    let name = name.to_ascii_lowercase();
    let found: Vec<_> = sql
        .match_indices(name.as_str())
        .filter_map(|(at, _)| {
            let (before, after) = (&sql[..at], &sql[at + name.len()..]);
            let whole = !before.ends_with(is_name) && !after.starts_with(is_name);
            whole.then_some((before, after))
        })
        .collect();
    found.into_iter()
}

/// Whether `sql`, normalized, names `table` where a table goes: after `from`, `join`, `update`,
/// `into`, `using` or `table`, with its schema or not, as `public.invoices`, or in a list of tables
/// after a comma, as `from users, invoices`. Not as a column, as `suggestions.people` or `set
/// people = ?` are, nor as an alias, so a column named like a scoped table isn't a query of it.
pub(super) fn names_table(sql: &str, table: &str) -> bool {
    occurrences(sql, table).any(|(before, after)| !after.starts_with('.') && at_table(before))
}

/// Whether `before`, what comes before a name, puts the name where a table goes.
fn at_table(before: &str) -> bool {
    // A schema's or database's name before it is part of it...
    let before = match before.strip_suffix('.') {
        Some(qualifier) => qualifier.trim_end_matches(|character: char| {
            !character.is_whitespace() && !matches!(character, '(' | ',')
        }),
        None => before,
    }
    .trim_end();
    // ...as are parentheses around tables, as in `from (invoices join ..)`...
    if let Some(before) = before.strip_suffix('(') {
        return at_table(before);
    }
    if let Some(before) = before.strip_suffix(',') {
        return in_table_list(before);
    }
    let rest = before.trim_end_matches(is_name);
    match &before[rest.len()..] {
        "from" | "join" | "straight_join" | "update" | "into" | "using" | "table" => true,
        // ...and the words between, as `from only`, `update low_priority ignore`, SQLite's
        // `update or replace`...
        "only" | "ignore" | "low_priority" | "lateral" | "or" | "replace" | "rollback"
        | "abort" | "fail" => at_table(rest),
        _ => false,
    }
}

/// Whether the list that `before` ends with a comma of is one of tables, by its clause: one after
/// `from`, a join's `on` or `using`, and MySQL's `update` and `delete` of several tables, and not a
/// select's columns, an update's changes or an order's.
fn in_table_list(before: &str) -> bool {
    let spaced = before
        .replace('(', " ( ")
        .replace(')', " ) ")
        .replace(',', " , ");
    let words: Vec<&str> = spaced.split_whitespace().collect();
    let mut depth = 0_usize;
    for (at, word) in words.iter().enumerate().rev() {
        match *word {
            ")" => depth += 1,
            // A list in parentheses, as MySQL's `from (users, invoices)`...
            "(" if depth == 0 => return at_table(&words[..at].join(" ")),
            "(" => depth -= 1,
            _ if depth > 0 => {}
            "from" | "join" | "straight_join" | "on" | "using" | "update" | "delete" => {
                return true;
            }
            // ...but PostgreSQL's `with ordinality` and MySQL's `use index for order by (..)`...
            "with" if words.get(at + 1) != Some(&"ordinality") => return false,
            "by" if at < 2 || words[at - 2] != "for" => return false,
            "select" | "where" | "set" | "having" | "returning" | "values" | "limit" | "window" => {
                return false;
            }
            _ => {}
        }
    }
    false
}

/// What follows each mention of the table's tenant column in `sql`, unqualified or qualified with
/// the table's name.
fn tenant_column<'a>(sql: &'a str, table: &'a ScopedTable) -> impl Iterator<Item = &'a str> {
    occurrences(sql, table.column).filter_map(|(before, after)| {
        let qualified = match before.strip_suffix('.') {
            Some(qualifier) => occurrences(qualifier, table.table).any(|(_, rest)| rest.is_empty()),
            None => true,
        };
        qualified.then(|| after.trim_start())
    })
}

/// Whether `condition` keeps the table to a tenant's rows: it compares the tenant column with a
/// value, a list or a subquery, not with another column as a join does, or with `is not null`, as
/// the opt-out does.
fn scopes(condition: &str, table: &ScopedTable) -> bool {
    tenant_column(condition, table).any(|after| {
        let value = after.strip_prefix('=').map(str::trim_start);
        value.is_some_and(|value| {
            value.starts_with(['?', '$', '\'', '(', '-'])
                || value.starts_with(|character: char| character.is_ascii_digit())
        }) || ["in ", "in(", "is not null"]
            .iter()
            .any(|operator| after.starts_with(operator))
    })
}

/// Whether the statement's only condition is the row's key, as a model's own update and delete
/// are, and MySQL's read of a row it just inserted.
fn by_key(sql: &str, table: &ScopedTable) -> bool {
    let Some((_, condition)) = sql.split_once(" where ") else {
        return false;
    };
    let key = format!("{}.{} = ", table.table, table.key).to_ascii_lowercase();
    let Some(placeholder) = condition.strip_prefix(&key) else {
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
        check_on(Driver::Postgres, sql)
    }

    fn check_on(driver: Driver, sql: &str) -> Result<(), Error> {
        super::check(
            sql,
            None,
            Location::caller(),
            driver,
            [&INVOICES].into_iter(),
        )
    }

    fn normalize(sql: &str) -> String {
        super::normalize(sql, Driver::Postgres)
    }

    #[test]
    fn what_the_hooks_checked_lets_only_its_own_statement_through() {
        let update = "update `invoices` set `paid` = ? where `invoices`.`id` = ?";
        let delete = "delete from `invoices` where `invoices`.`id` = ?";
        let find = "select * from `invoices` where `invoices`.`id` = ? limit 1";
        let here = Location::caller();
        let granted = |sql, grant| {
            super::check(
                sql,
                Some(&grant),
                here,
                Driver::MySql,
                [&INVOICES].into_iter(),
            )
        };

        assert_eq!(granted(update, Grant::Update("invoices".into())), Ok(()));
        assert_eq!(granted(delete, Grant::Delete("invoices".into())), Ok(()));
        assert!(granted(update, Grant::Update("invoice_lines".into())).is_err());
        for grant in [
            Grant::Insert("invoices".into()),
            Grant::Update("invoices".into()),
            Grant::Delete("invoices".into()),
        ] {
            assert!(granted(find, grant).is_err());
        }
        assert!(granted(delete, Grant::Update("invoices".into())).is_err());
        assert!(granted(update, Grant::Insert("invoices".into())).is_err());

        // MySQL's read of the row its create inserted, from the create's call site only...
        let read_back = || Grant::ReadBack("invoices".into(), here.to_string());
        assert_eq!(granted(find, read_back()), Ok(()));
        assert!(granted(update, read_back()).is_err());
        let elsewhere = super::check(
            find,
            Some(&read_back()),
            Location::caller(),
            Driver::MySql,
            [&INVOICES].into_iter(),
        );
        assert!(elsewhere.is_err());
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
    fn each_query_of_a_union_needs_the_scope() {
        // In parentheses on PostgreSQL and MySQL, from subqueries on SQLite...
        for unscoped in [
            r#"(select * from "invoices") union (select * from "invoices")"#,
            "(select * from `invoices` where `invoices`.`organization_id` = ?) union (select * from `invoices`)",
            "select * from (select * from `invoices` where `invoices`.`organization_id` = ?) union all select * from (select * from `invoices`)",
        ] {
            assert!(
                matches!(check(unscoped), Err(Error::UnscopedQuery { .. })),
                "{unscoped}"
            );
        }
        assert_eq!(
            check(
                r#"(select * from "invoices" where "invoices"."organization_id" = $1) union (select * from "invoices" where "invoices"."organization_id" = $2)"#
            ),
            Ok(())
        );
        assert_eq!(
            check("(select * from `users`) union (select * from `users`)"),
            Ok(())
        );
    }

    #[test]
    fn comparing_the_tenant_column_with_another_column_isnt_the_scope() {
        let joined = "select * from `invoices` inner join `organizations` on `invoices`.`organization_id` = `organizations`.`id`";
        assert!(matches!(check(joined), Err(Error::UnscopedQuery { .. })));
        assert!(check("SELECT * FROM invoices WHERE organization_id = organization_id").is_err());
        assert_eq!(
            check(&format!("{joined} where `invoices`.`organization_id` = ?")),
            Ok(())
        );
        for value in ["= 7", "= '7'", "= -1", "= (select 7)", "in (?, ?)", "in(1)"] {
            assert_eq!(
                check(&format!(
                    "select * from invoices where organization_id {value}"
                )),
                Ok(()),
                "{value}"
            );
        }
    }

    #[test]
    fn an_insert_that_skips_or_replaces_conflicting_rows_is_refused() {
        for insert in [
            "insert ignore into `invoices` (`number`) values (?)",
            "insert or ignore into `invoices` (`number`) values (?)",
            "INSERT OR REPLACE INTO invoices (id, number) VALUES (1, 'x')",
            "REPLACE INTO invoices (id, number) VALUES (1, 'x')",
            "insert into public.invoices (id) values (1) on conflict (id) do nothing",
        ] {
            assert!(
                matches!(check(insert), Err(Error::UnscopedQuery { .. })),
                "{insert}"
            );
        }
        assert_eq!(
            inserted_into(
                &normalize(r#"insert into "public"."invoices" ("id") values ($1)"#),
                [&INVOICES]
            )
            .map(|table| table.table),
            Some("invoices")
        );
        assert!(
            inserted_into("insert into invoices_archive (id) values (1)", [&INVOICES]).is_none()
        );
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

    #[test]
    fn a_column_named_after_a_scoped_table_isnt_a_query_of_it() {
        for sql in [
            r#"select "suggestions"."id", "suggestions"."invoices" from "suggestions" where "suggestions"."organization_id" = $1"#,
            "select invoices from suggestions",
            "SELECT count(*) AS \"invoices\", max(id) AS `last` FROM suggestions",
            "select s.invoices from suggestions s where s.number in (select number from suggestions)",
            r#"select * from "suggestions" "invoices""#,
            "select invoices.id from suggestions invoices",
            "update `suggestions` set `invoices` = ?, `seen` = ? where `suggestions`.`id` = ?",
            "select * from suggestions order by suggestions.id, invoices",
            "select * from suggestions where invoices = ? group by kind, invoices",
            "insert into suggestions (organization_id, invoices) values (?, ?)",
            "select * from public.suggestions where coalesce(suggestions.invoices, invoices) = ?",
        ] {
            assert_eq!(check(sql), Ok(()), "{sql}");
        }
    }

    #[test]
    fn a_table_is_named_wherever_one_goes() {
        for sql in [
            "select * from suggestions, invoices",
            "select s.id from suggestions s, public.invoices i where s.organization_id = ?",
            "select * from (suggestions, invoices)",
            "select * from suggestions join (invoices) on true",
            "select x from suggestions a join b on a.id = b.id and b.y = (select 1), invoices",
            "select * from suggestions join b using (id), invoices",
            "select * from suggestions cross join lateral (select * from invoices) l",
            r#"select * from (select * from "invoices") as "recent""#,
            "with recent as (select * from invoices) select * from recent",
            "select suggestions.invoices from suggestions where exists (select 1 from invoices)",
            r#"SELECT * FROM "public"."invoices" AS "people""#,
            "select * from `app-db`.`invoices`",
            "select * from only invoices",
            "update low_priority ignore invoices set paid = 1",
            "UPDATE OR REPLACE invoices SET paid = 1",
            "update suggestions, invoices set suggestions.seen = 1",
            "delete suggestions, invoices from suggestions join invoices on invoices.id = suggestions.id",
            "delete from suggestions using invoices where invoices.id = suggestions.id",
            "update suggestions set seen = 1 from invoices where invoices.id = suggestions.id",
            "TABLE invoices",
            "MERGE INTO invoices USING suggestions ON invoices.id = suggestions.id WHEN MATCHED THEN DELETE",
            "merge into suggestions using (select * from invoices) i on true when matched then delete",
            "insert into archive (id, number) select id, number from invoices",
            "insert into archive (id) select id from suggestions where exists (select 1 from invoices)",
        ] {
            assert!(
                matches!(check(sql), Err(Error::UnscopedQuery { .. })),
                "{sql}"
            );
        }
        assert_eq!(
            check(
                "insert into archive (id) select id from invoices where invoices.organization_id = ?"
            ),
            Ok(())
        );
    }

    #[test]
    fn a_comment_hides_neither_a_table_nor_a_missing_scope() {
        for sql in [
            "select * from /* every organization's */ invoices",
            "select *\nfrom\n  -- every organization's\n  invoices",
            "/* the report */ select * from invoices",
            "-- the report\nselect * from invoices",
            "select * from invoices\n-- where organization_id = $1",
            "select * from invoices where id = 1 /* and organization_id = 1 */",
            "select * from invoices where id = 1 /* /* nested */ and organization_id = 1 */",
        ] {
            assert!(
                matches!(check(sql), Err(Error::UnscopedQuery { .. })),
                "{sql}"
            );
        }
        // ...nor is one's start inside quotes a comment...
        for sql in [
            "select * from invoices where note = '-- kept' and organization_id = $1",
            "select * from invoices where note = 'it''s /* kept' and organization_id = $1",
            r#"select "a--b", "c/*" from invoices where organization_id = $1"#,
            "select * from invoices where note = $$ -- kept $$ and organization_id = $1",
            "select * from invoices where note = $tag$ /* kept $tag$ and organization_id = $1",
            r"select * from invoices where note = E'it\'s -- kept' and organization_id = $1",
        ] {
            assert_eq!(check(sql), Ok(()), "{sql}");
        }
    }

    #[test]
    fn each_database_reads_its_own_comments_and_quotes() {
        // MySQL's `--` needs a space after it, and its `#` is one, where PostgreSQL's is an
        // operator...
        let unioned = "select * from suggestions where x = 1--1 union select * from invoices";
        assert!(check_on(Driver::MySql, unioned).is_err());
        assert_eq!(check_on(Driver::Postgres, unioned), Ok(()));
        let hashed = "select * from suggestions where x = 1 # 2 union select * from invoices";
        assert!(check_on(Driver::Postgres, hashed).is_err());
        assert_eq!(check_on(Driver::MySql, hashed), Ok(()));
        let commented = "select * from invoices # where organization_id = 1";
        assert!(check_on(Driver::MySql, commented).is_err());
        // ...MySQL runs what `/*! */` holds, and MariaDB what `/*M! */` does too...
        for driver in [Driver::MySql, Driver::MariaDb] {
            assert!(check_on(driver, "select * from /*!80000 invoices */").is_err());
            let scoped = "select * from invoices /*! where organization_id = 1 */";
            assert_eq!(check_on(driver, scoped), Ok(()));
        }
        assert!(check_on(Driver::MariaDb, "select * from /*M!100100 invoices */").is_err());
        // ...a backslash escapes a quote in MySQL's strings, but not in SQLite's...
        let escaped =
            r"select * from invoices where note = 'it\'s -- kept' and organization_id = ?";
        assert_eq!(check_on(Driver::MySql, escaped), Ok(()));
        let windows = r"select * from invoices where note = 'C:\' -- and organization_id = ?";
        assert!(check_on(Driver::Sqlite, windows).is_err());
        // ...and SQLite quotes a name in brackets too.
        assert!(check_on(Driver::Sqlite, "select * from[invoices]").is_err());
        let bracketed = "select [a--b] from invoices where organization_id = ?";
        assert_eq!(check_on(Driver::Sqlite, bracketed), Ok(()));
    }

    #[test]
    fn spacing_hides_no_table_and_no_query() {
        for sql in [
            "select*from invoices",
            r#"select * from"invoices""#,
            "(select * from invoices where organization_id = 1)union(select * from invoices)",
            "select * from invoices where organization_id = 1 except select * from invoices",
            "select * from suggestions intersect select * from invoices",
            "values ((select count(*) from invoices))",
            "insert into archive table invoices",
            r#"insert into archive ("select", id) select 1, id from invoices"#,
            "select * from unnest(array[1]) with ordinality as u, invoices",
            "select * from suggestions use index for order by (primary), invoices",
        ] {
            assert!(
                matches!(check(sql), Err(Error::UnscopedQuery { .. })),
                "{sql}"
            );
        }
    }
}
