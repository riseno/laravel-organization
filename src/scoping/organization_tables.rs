use futures_util::future::BoxFuture;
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
/// table the package knows, the user model's or one of its own. The guard reads a query's table,
/// not its model, so it would refuse the central model's queries too.
pub(crate) fn check(user_model: &str, user_table: &str) -> Result<(), String> {
    let central = [
        (user_model, user_table),
        (Organization::META.name, Organization::META.table),
        (Membership::META.name, Membership::META.table),
        (Invitation::META.name, Invitation::META.table),
        (Project::META.name, Project::META.table),
        (Domain::META.name, Domain::META.table),
        (Audit::META.name, Audit::META.table),
    ];
    collision(inventory::iter::<OrganizationTable>, &central)
}

fn collision<'a>(
    tables: impl IntoIterator<Item = &'a OrganizationTable>,
    central: &[(&str, &str)],
) -> Result<(), String> {
    for OrganizationTable { model, table, .. } in tables {
        if let Some((central, _)) = central
            .iter()
            .find(|(_, name)| name.eq_ignore_ascii_case(table))
        {
            return Err(format!(
                "`{model}` keeps its rows in each organization's database, in `{table}`, but the central `{central}` has a table of that name too, and the guard tells their queries apart by table, not by model, so it would refuse `{central}`'s as well. Rename one of the two: `{model}`'s with `#[model(table = \"..\")]` and a migration of each organization's database, run by `organization:migrate`."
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
        let central = [("User", "users"), ("Project", "projects")];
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
}
