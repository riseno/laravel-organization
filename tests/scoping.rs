//! Scoped models: reads, writes and deletes touch only the current tenant's rows, no tenant
//! fails closed, crossing tenants takes an explicit opt-out, and every other path to another
//! organization's rows fails. With a database for each organization, their tables stay on it.

mod common;

use std::sync::Mutex;

use common::{
    Employee, Invoice, Note, Task, User, error, isolation, organization, per_organization, refused,
    user,
};
use laravel::auth::{Authenticatable, RememberToken};
use laravel::db;
use laravel::hash::PasswordHash;
use laravel::model::{create, model, update};
use laravel::queue::{Queueable, job};
use laravel::storage;
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;
use laravel_organization::{Error, OrganizationServiceProvider};

struct World {
    taylor: User,
    acme: Organization,
    globex: Organization,
    /// Globex's invoice, which code in Acme must not reach.
    theirs: Invoice,
}

async fn world() -> World {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    acme.execute(|| async {
        create!(Invoice { number: "A-1" }).await?;
        create!(Invoice { number: "A-2" }).await
    })
    .await
    .unwrap();
    let theirs = globex
        .execute(|| create!(Invoice { number: "G-1" }))
        .await
        .unwrap();
    World {
        taylor,
        acme,
        globex,
        theirs,
    }
}

fn numbers(invoices: &[Invoice]) -> Vec<&str> {
    invoices
        .iter()
        .map(|invoice| invoice.number.as_str())
        .collect()
}

#[laravel::test(app = common::create)]
async fn reads_see_only_the_current_organizations_rows() {
    let World { acme, globex, .. } = world().await;

    let ours = acme
        .execute(|| Invoice::scoped().order_by(Invoice::id).get())
        .await
        .unwrap();
    assert_eq!(numbers(&ours), ["A-1", "A-2"]);
    let theirs = globex.execute(|| Invoice::scoped().get()).await.unwrap();
    assert_eq!(numbers(&theirs), ["G-1"]);
    assert_eq!(acme.execute(|| Invoice::scoped().count()).await.unwrap(), 2);
}

#[laravel::test(app = common::create)]
async fn creates_fill_in_the_current_organization() {
    let World { acme, .. } = world().await;

    let invoice = acme
        .execute(|| create!(Invoice { number: "A-3" }))
        .await
        .unwrap();
    assert_eq!(invoice.organization_id, acme.id);
    let built = acme
        .execute(|| Invoice::create().number("A-4"))
        .await
        .unwrap();
    assert_eq!(built.organization_id, acme.id);
}

#[laravel::test(app = common::create)]
async fn updates_and_deletes_touch_only_the_current_organization() {
    let World { acme, globex, .. } = world().await;

    acme.execute(|| async {
        let mut first = Invoice::scoped()
            .order_by(Invoice::id)
            .first()
            .await?
            .unwrap();
        update!(first { paid: true }).await?;
        let updated = update!(Invoice::scoped() { number: "A-x" }).await?;
        assert_eq!(updated, 2);
        first.delete().await?;
        assert_eq!(Invoice::scoped().delete().await?, 1);
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    let theirs = globex.execute(|| Invoice::scoped().get()).await.unwrap();
    assert_eq!(numbers(&theirs), ["G-1"]);
    assert!(!theirs[0].paid);
}

#[laravel::test(app = common::create)]
async fn no_current_organization_fails_closed() {
    world().await;

    let read = Invoice::scoped().get().await.unwrap_err();
    assert_eq!(error(&read), Error::NoCurrentOrganization);
    let count = Invoice::scoped().count().await.unwrap_err();
    assert_eq!(error(&count), Error::NoCurrentOrganization);
    let write = create!(Invoice { number: "X" }).await.unwrap_err();
    assert_eq!(error(&write), Error::NoCurrentOrganization);
}

#[laravel::test(app = common::create)]
async fn crossing_organizations_takes_an_explicit_opt_out() {
    let World {
        acme,
        globex,
        theirs,
        ..
    } = world().await;

    let every = acme
        .execute(|| Invoice::without_organization_scope().count())
        .await
        .unwrap();
    assert_eq!(every, 3);
    let every = without_organization_scope(Invoice::all()).await.unwrap();
    assert_eq!(every.len(), 3);

    // Inside the opt-out, a write may name another organization...
    let mut moved = theirs.clone();
    acme.execute(|| {
        without_organization_scope(async {
            update!(moved { paid: true }).await?;
            create!(Invoice {
                organization_id: globex.id,
                number: "G-2"
            })
            .await
        })
    })
    .await
    .unwrap();
    assert_eq!(
        globex.execute(|| Invoice::scoped().count()).await.unwrap(),
        2
    );
}

/// Globex's invoice, `id`, stays out of reach of each query right after `write`.
async fn out_of_reach<F: Future<Output = ()>>(id: i64, write: impl Fn() -> F) {
    write().await;
    refused(Invoice::find(id).await.map(drop));
    write().await;
    refused(
        update!(Invoice::query().filter(Invoice::id.eq(id)) { paid: true })
            .await
            .map(drop),
    );
    write().await;
    refused(
        Invoice::query()
            .filter(Invoice::id.eq(id))
            .delete()
            .await
            .map(drop),
    );
}

/// What a model's hooks checked lets through only the write right after them: a create that
/// fails after them, or a write inside the opt-out, leaves nothing for the next query.
#[laravel::test(app = common::create)]
async fn a_write_leaves_its_hooks_check_to_no_other_query() {
    let World { acme, theirs, .. } = world().await;
    let id = theirs.id;

    acme.execute(|| async {
        // Without its `number`, the create fails after its hooks, before its insert...
        out_of_reach(id, || async {
            assert!(Invoice::create().paid(true).await.is_err());
        })
        .await;
        out_of_reach(id, || async {
            let mut ours = Invoice::scoped().first().await.unwrap().unwrap();
            let was = ours.paid;
            without_organization_scope(update!(ours { paid: !was }))
                .await
                .unwrap();
        })
        .await;
        Ok(())
    })
    .await
    .unwrap();
    // ...and for an organization that isn't there, at its insert.
    out_of_reach(id, || async {
        let missing = create!(Invoice {
            organization_id: 0,
            number: "X-1"
        });
        assert!(missing.await.is_err());
    })
    .await;
}

#[laravel::test(app = common::create)]
async fn a_create_outside_any_organization_may_name_one() {
    let World { globex, .. } = world().await;

    let invoice = create!(Invoice {
        organization_id: globex.id,
        number: "G-2"
    })
    .await
    .unwrap();
    assert_eq!(invoice.organization_id, globex.id);
}

#[laravel::test(app = common::create)]
async fn relations_and_eager_loads_take_the_tenant_scope() {
    let World {
        taylor,
        acme,
        globex,
        ..
    } = world().await;
    acme.execute(|| {
        create!(Invoice {
            number: "A-mine",
            user_id: taylor.id
        })
    })
    .await
    .unwrap();
    globex
        .execute(|| {
            create!(Invoice {
                number: "G-mine",
                user_id: taylor.id
            })
        })
        .await
        .unwrap();

    let mine = acme
        .execute(|| taylor.invoices().filter(Invoice::tenant_scope()).get())
        .await
        .unwrap();
    assert_eq!(numbers(&mine), ["A-mine"]);

    let users = acme
        .execute(|| {
            User::query()
                .with(User::invoices.query(|invoices| invoices.filter(Invoice::tenant_scope())))
                .get()
        })
        .await
        .unwrap();
    assert_eq!(numbers(&users[0].invoices), ["A-mine"]);

    let forgot = acme.execute(|| taylor.invoices().get()).await.unwrap_err();
    assert!(matches!(
        error(&forgot),
        Error::UnscopedQuery {
            model: "Invoice",
            ..
        }
    ));
}

#[laravel::test(app = common::create)]
async fn project_models_see_only_the_current_projects_rows() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let docs = create!(acme.projects() { name: "Docs" }).await.unwrap();
    let elsewhere = create!(globex.projects() { name: "Website" })
        .await
        .unwrap();
    for (project, title) in [
        (&website, "Launch"),
        (&docs, "Write"),
        (&elsewhere, "Theirs"),
    ] {
        project.execute(|| create!(Task { title })).await.unwrap();
    }

    let tasks = website.execute(|| Task::scoped().get()).await.unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].title, "Launch");

    let in_acme = acme
        .execute(|| Task::without_project_scope().count())
        .await
        .unwrap();
    assert_eq!(in_acme, 2);

    let no_project = acme.execute(|| Task::scoped().get()).await.unwrap_err();
    assert_eq!(error(&no_project), Error::NoCurrentProject);
    let no_organization = Task::without_project_scope().get().await.unwrap_err();
    assert_eq!(error(&no_organization), Error::NoCurrentOrganization);
    let write = acme
        .execute(|| create!(Task { title: "Nowhere" }))
        .await
        .unwrap_err();
    assert_eq!(error(&write), Error::NoCurrentProject);
}

/// Every way a model's API reaches rows, run from Acme against Globex's invoice, must fail or
/// miss it.
#[laravel::test(app = common::create)]
async fn no_public_path_reaches_another_organizations_rows() {
    let World {
        acme,
        globex,
        theirs,
        ..
    } = world().await;
    let id = theirs.id;

    acme.execute(|| async {
        let unscoped = |result: laravel::Result<()>| {
            let failure = result.expect_err("reached Globex's invoice");
            assert!(
                matches!(
                    error(&failure),
                    Error::UnscopedQuery { .. } | Error::CrossTenantWrite { .. }
                ),
                "{failure}"
            );
        };

        // Reads that forget the scope...
        unscoped(Invoice::all().await.map(drop));
        unscoped(Invoice::find(id).await.map(drop));
        unscoped(Invoice::find_or_fail(id).await.map(drop));
        unscoped(Invoice::find_many([id]).await.map(drop));
        unscoped(
            Invoice::first_where(Invoice::number.eq("G-1"))
                .await
                .map(drop),
        );
        unscoped(Invoice::query().get().await.map(drop));
        unscoped(Invoice::query().count().await.map(drop));
        unscoped(Invoice::query().exists().await.map(drop));
        unscoped(Invoice::query().pluck(Invoice::number).await.map(drop));
        unscoped(
            Invoice::query()
                .filter(Invoice::id.eq(id))
                .first()
                .await
                .map(drop),
        );
        unscoped(theirs.fresh().await.map(drop));

        // ...and the scope itself doesn't find their row.
        assert!(Invoice::scoped().find(id).await.unwrap().is_none());
        assert!(
            !Invoice::scoped()
                .filter(Invoice::number.eq("G-1"))
                .exists()
                .await
                .unwrap()
        );

        // Writes through the model...
        let mut held = theirs.clone();
        unscoped(update!(held { paid: true }).await.map(drop));
        unscoped(theirs.clone().delete().await);
        unscoped(Invoice::destroy([id]).await.map(drop));
        unscoped(
            create!(Invoice {
                organization_id: globex.id,
                number: "G-2"
            })
            .await
            .map(drop),
        );

        // ...and through queries.
        unscoped(update!(Invoice::query() { paid: true }).await.map(drop));
        unscoped(
            update!(Invoice::query().filter(Invoice::id.eq(id)) { paid: true })
                .await
                .map(drop),
        );
        unscoped(
            Invoice::query()
                .filter(Invoice::id.eq(id))
                .delete()
                .await
                .map(drop),
        );
        unscoped(Invoice::query().delete().await.map(drop));
        unscoped(
            update!(Invoice::scoped() { organization_id: globex.id })
                .await
                .map(drop),
        );

        // A scoped write leaves their row alone.
        assert_eq!(
            update!(Invoice::scoped().filter(Invoice::id.eq(id)) { paid: true })
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            Invoice::scoped()
                .filter(Invoice::id.eq(id))
                .delete()
                .await
                .unwrap(),
            0
        );
        Ok(())
    })
    .await
    .unwrap();

    let untouched = globex.execute(|| Invoice::scoped().get()).await.unwrap();
    assert_eq!(numbers(&untouched), ["G-1"]);
    assert!(!untouched[0].paid);
}

#[laravel::test(app = common::create)]
async fn route_binding_finds_rows_within_the_organization(app: Application) {
    let World {
        taylor,
        acme,
        theirs,
        ..
    } = world().await;
    let ours = acme
        .execute(|| Invoice::scoped().first())
        .await
        .unwrap()
        .unwrap();

    app.get(format!("/invoices/{}", ours.id))
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_see("A-1");
    app.get(format!("/invoices/{}", theirs.id))
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_not_found();
    app.get("/invoices")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(serde_json::json!(["A-1", "A-2"]));

    // Plain route model binding would find any organization's row, so the guard refuses it...
    app.get(format!("/bound/{}", theirs.id))
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_server_error();
}

#[derive(laravel::validation::Validate)]
struct NewInvoice {
    #[validate(unique(Invoice::number))]
    number: String,
}

/// The `unique` and `exists` rules read the table without the scope, so the guard refuses them.
#[laravel::test(app = common::create)]
async fn validation_rules_that_read_a_scoped_table_are_refused() {
    let World { acme, .. } = world().await;

    let checked = acme
        .execute(|| async {
            use laravel::validation::Validate;
            Ok(NewInvoice {
                number: "A-9".into(),
            }
            .validate()
            .await)
        })
        .await
        .unwrap();
    let refused = checked.expect_err("the unscoped `unique` query ran");
    assert!(
        refused.to_string().contains("without `organization_id`"),
        "{refused}"
    );
}

/// A union reads each of its queries' rows, and a join's condition compares columns, not the
/// tenant: neither scopes a query that forgot `scoped()`.
#[laravel::test(app = common::create)]
async fn a_union_or_a_join_doesnt_stand_in_for_the_scope() {
    let World { acme, .. } = world().await;

    acme.execute(|| async {
        let unscoped = |result: laravel::Result<Vec<Invoice>>| {
            let failure = result.expect_err("read every organization's invoices");
            assert!(
                matches!(error(&failure), Error::UnscopedQuery { .. }),
                "{failure}"
            );
        };
        unscoped(laravel::db::union([Invoice::query()]).get().await);
        unscoped(
            laravel::db::union([Invoice::scoped(), Invoice::query()])
                .get()
                .await,
        );
        unscoped(
            Invoice::query()
                .join(
                    "organizations",
                    Invoice::organization_id
                        .expr()
                        .eq(laravel::db::col("organizations.id")),
                )
                .get()
                .await,
        );

        // A union of scoped queries, and a scoped query's join, still run...
        let both = laravel::db::union([Invoice::scoped(), Invoice::scoped()])
            .get()
            .await
            .unwrap();
        assert_eq!(both.len(), 2);
        let joined = Invoice::scoped()
            .join(
                "organizations",
                Invoice::organization_id
                    .expr()
                    .eq(laravel::db::col("organizations.id")),
            )
            .get()
            .await
            .unwrap();
        assert_eq!(joined.len(), 2);
        Ok(())
    })
    .await
    .unwrap();
}

/// A model built by hand, rather than read through `scoped()`, says it's Acme's whatever row its
/// key is: its update and delete must still reach only Acme's rows.
#[laravel::test(app = common::create)]
async fn a_model_built_by_hand_cant_write_another_organizations_row() {
    let World {
        acme,
        globex,
        theirs,
        ..
    } = world().await;

    acme.execute(|| async {
        let ours = Invoice::scoped().first().await.unwrap().unwrap();
        let mut forged = Invoice {
            id: theirs.id,
            ..ours.clone()
        };
        let _ = update!(forged { paid: true }).await;
        let forged = Invoice {
            id: theirs.id,
            ..ours
        };
        let _ = forged.delete().await;
        Ok(())
    })
    .await
    .unwrap();

    let untouched = globex.execute(|| Invoice::scoped().get()).await.unwrap();
    assert_eq!(numbers(&untouched), ["G-1"]);
    assert!(!untouched[0].paid);
}

/// A scoped model whose table's name has capitals, which the guard reads in SQL it lowers.
#[belongs_to_organization]
#[model(table = "Ledgers")]
pub struct Ledger {
    pub id: i64,
    pub organization_id: i64,
    pub entry: String,
}

/// A table named with capitals is guarded as any other: its reads need the scope, and its
/// hook-less inserts are refused.
#[laravel::test(app = common::create)]
async fn a_table_named_with_capitals_is_guarded_too() {
    let World { acme, globex, .. } = world().await;
    globex
        .execute(|| create!(Ledger { entry: "Globex's" }))
        .await
        .unwrap();

    let (read, planted) = acme
        .execute(|| async {
            let read = Ledger::all().await.map(drop);
            let planted = db::table("Ledgers")
                .insert(db::values! { organization_id: globex.id, entry: "planted" })
                .await
                .map(drop);
            Ok((read, planted))
        })
        .await
        .unwrap();

    assert!(
        matches!(error(&read.unwrap_err()), Error::UnscopedQuery { .. }),
        "Acme read Globex's ledger"
    );
    assert!(
        matches!(error(&planted.unwrap_err()), Error::UnscopedInsert { .. }),
        "Acme planted a row in Globex's ledger"
    );
}

/// A suggestion, whose `invoices` column is named after another scoped model's table.
#[belongs_to_organization]
#[model]
pub struct Suggestion {
    pub id: i64,
    pub organization_id: i64,
    pub invoices: String,
}

/// A column named after a scoped table, as `suggestions.invoices`, doesn't make a query a read of
/// that table, which would need its scope too: a table is one only where a table goes. A read of
/// the invoices beside it, in a list, a join or a subquery, still needs theirs.
#[laravel::test(app = common::create)]
async fn a_column_named_after_a_scoped_table_isnt_a_read_of_it() {
    let World { acme, .. } = world().await;
    let id = acme.id;

    let (scoped, raw) = acme
        .execute(|| async {
            create!(Suggestion {
                invoices: "Send A-2 again"
            })
            .await?;
            let scoped = Suggestion::scoped().pluck(Suggestion::invoices).await?;
            let raw = db::query!(
                "SELECT suggestions.invoices FROM suggestions WHERE suggestions.organization_id = {id}"
            )
            .select()
            .await?;
            Ok((scoped, raw.len()))
        })
        .await
        .unwrap();
    assert_eq!(scoped, ["Send A-2 again"]);
    assert_eq!(raw, 1);

    for sql in [
        "SELECT suggestions.invoices FROM suggestions, invoices WHERE suggestions.organization_id = {}",
        "SELECT suggestions.invoices FROM suggestions JOIN \"invoices\" ON invoices.number = suggestions.invoices WHERE suggestions.organization_id = {}",
        "SELECT invoices FROM suggestions WHERE suggestions.organization_id = {} AND invoices IN (SELECT number FROM invoices)",
        "WITH recent AS (SELECT number FROM invoices) SELECT suggestions.invoices FROM suggestions, recent WHERE suggestions.organization_id = {}",
    ] {
        let sql = sql.replace("{}", &id.to_string());
        let read = acme
            .execute(|| async {
                let connection = db::default_connection()?;
                Ok(connection
                    .query(db::AssertSqlSafe(sql.clone()))
                    .select()
                    .await
                    .map(drop))
            })
            .await
            .unwrap()
            .expect_err(&sql);
        assert!(
            matches!(
                error(&read),
                Error::UnscopedQuery {
                    model: "Invoice",
                    ..
                }
            ),
            "{sql}: {read}"
        );
    }
}

/// A comment neither hides a read of a scoped table nor scopes it with a condition it holds, on
/// every database, and a comment's start inside a string is part of the string.
#[laravel::test(app = common::create)]
async fn a_comment_hides_no_read_of_a_scoped_table() {
    let World { acme, .. } = world().await;
    let id = acme.id.to_string();
    let read = |sql: String| {
        acme.execute(move || async move {
            let connection = db::default_connection()?;
            Ok(connection
                .query(db::AssertSqlSafe(sql))
                .select()
                .await
                .map(|rows| rows.len()))
        })
    };

    for sql in [
        "SELECT * FROM /* every organization's */ invoices",
        "SELECT *\nFROM\n  -- every organization's\n  invoices",
        "/* the report */ SELECT * FROM invoices",
        "SELECT * FROM invoices\n-- WHERE organization_id = {}\n",
        "SELECT * FROM invoices WHERE paid = paid /* AND organization_id = {} */",
        "SELECT*FROM invoices",
    ] {
        let sql = sql.replace("{}", &id);
        let refused = read(sql.clone()).await.unwrap().expect_err(&sql);
        assert!(
            matches!(
                error(&refused),
                Error::UnscopedQuery {
                    model: "Invoice",
                    ..
                }
            ),
            "{sql}: {refused}"
        );
    }
    let quoted = format!(
        "SELECT * FROM invoices WHERE number <> '-- /* kept' AND organization_id = {id} -- scoped"
    );
    let scoped = format!("SELECT * FROM invoices WHERE organization_id = {id}");
    assert_eq!(
        read(quoted).await.unwrap().unwrap(),
        read(scoped).await.unwrap().unwrap()
    );
}

/// Outside any organization, as a command without `execute` runs, an organization's table on the
/// central database fails closed, though the central database has a table of that name: here the
/// scoped `invoices`, which the central database of these tests has too.
#[laravel::test(app = per_organization)]
async fn an_organizations_table_isnt_read_on_the_central_database() {
    let acme = organization("Acme", &user("Taylor").await).await;
    let central_row = || {
        create!(Invoice {
            organization_id: acme.id,
            number: "Central"
        })
    };

    let created = central_row().await.unwrap_err();
    assert_eq!(error(&created), Error::NoCurrentOrganization);
    without_organization_scope(central_row()).await.unwrap();

    for read in [
        Invoice::all().await.map(drop).unwrap_err(),
        Employee::query().count().await.map(drop).unwrap_err(),
        db::table("employees").count().await.map(drop).unwrap_err(),
    ] {
        assert_eq!(error(&read), Error::NoCurrentOrganization);
    }
    // A table named with capitals too, which the central database has...
    let read = Ledger::query().count().await.map(drop).unwrap_err();
    assert_eq!(error(&read), Error::NoCurrentOrganization);
    // Whose message doesn't send the developer to the central database for every organization's...
    let message = error(&read).to_string();
    assert!(
        message.contains("or each organization's `execute` with a database for each"),
        "{message}"
    );
}

/// `make_current` makes an organization current, as for its jobs and log lines, but doesn't
/// switch the database, as stancl's `initialize` does: its tables' queries fail, with a message
/// that names it and says to use `execute`.
#[laravel::test(app = per_organization)]
async fn make_current_doesnt_switch_the_database() {
    let acme = organization("Acme", &user("Taylor").await).await;

    acme.make_current();
    let read = Employee::query().count().await.unwrap_err();
    Organization::forget_current();

    let refused = error(&read);
    assert_eq!(
        refused,
        Error::NotInOrganizationDatabase { table: "employees" }
    );
    let message = refused.to_string();
    assert!(
        message.contains("after `make_current()`, which doesn't switch databases")
            && message.contains("Run the code inside `organization.execute(..)`"),
        "{message}"
    );
    let ours = acme.execute(|| Employee::query().count()).await.unwrap();
    assert_eq!(ours, 0);
}

/// Inside an organization, its tables are on its own database alone: not on the central one,
/// inside `central`, nor on another organization's, as a model read there writes to.
#[laravel::test(app = per_organization)]
async fn inside_an_organization_its_tables_are_on_its_database_alone() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    let dana = acme
        .execute(|| {
            create!(Employee {
                email: "dana@acme.test"
            })
        })
        .await
        .unwrap();
    let not_here = Error::NotInOrganizationDatabase { table: "employees" };

    let ours = acme
        .execute(|| Employee::query().pluck(Employee::email))
        .await
        .unwrap();
    assert_eq!(ours, ["dana@acme.test"]);
    let inside_central = acme
        .execute(|| central(|| Employee::query().count()))
        .await
        .unwrap_err();
    assert_eq!(error(&inside_central), not_here);

    let acmes = format!("organization_{}", acme.id);
    let moved = globex
        .execute(|| async {
            let mut dana = dana.clone();
            update!(dana {
                email: "dana@globex.test"
            })
            .await
        })
        .await
        .unwrap_err();
    assert_eq!(error(&moved), not_here);
    let read = globex
        .execute(|| Employee::query().connection(acmes.as_str()).count())
        .await
        .unwrap_err();
    assert_eq!(error(&read), not_here);
    let theirs = globex.execute(|| Employee::query().count()).await.unwrap();
    assert_eq!(theirs, 0);
    let still = acme
        .execute(|| Employee::query().pluck(Employee::email))
        .await
        .unwrap();
    assert_eq!(still, ["dana@acme.test"]);
}

/// The guard leaves out what holds no organization's rows: with a shared database it isn't there,
/// so a query reaches the database, which has no such table.
#[laravel::test(app = common::create)]
async fn a_shared_database_has_no_guard_of_organization_tables() {
    let failure = Employee::query().count().await.unwrap_err();

    assert!(failure.downcast_ref::<Error>().is_none(), "{failure}");
}

/// The export reads the central database's scoped tables inside `without_organization_scope`,
/// which turns the guard off too, and the organization's from its own database, with every row of
/// its plain models' tables there; the purge drops that database.
#[laravel::test(app = per_organization)]
async fn the_export_and_the_purge_get_through() {
    storage::fake("local").unwrap();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    acme.execute(|| async {
        create!(Note { body: "Ours" }).await?;
        create!(Employee {
            email: "dana@acme.test"
        })
        .await
    })
    .await
    .unwrap();
    globex
        .execute(|| {
            create!(Employee {
                email: "sam@globex.test"
            })
        })
        .await
        .unwrap();

    let export = globex.execute(|| acme.export()).await.unwrap();
    acme.clone().purge().await.unwrap();

    assert_eq!(export["notes"][0]["body"], "Ours");
    let employees = export["employees"].as_array().unwrap();
    assert_eq!(employees.len(), 1, "{employees:?}");
    assert_eq!(employees[0]["email"], "dana@acme.test");
    assert!(Organization::find(acme.id).await.unwrap().is_none());
}

/// A user model whose table has an organization table's name, as a stancl/tenancy app's central
/// and tenant `users` may.
#[model(table = "employees")]
#[derive(Authenticatable)]
pub struct Staff {
    pub id: i64,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
}

impl HasOrganizations for Staff {}

#[tokio::test]
async fn an_organization_table_named_as_the_users_stops_the_boot() {
    let provider = OrganizationServiceProvider::<Staff>::new().isolation(isolation());

    let error = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", "sqlite::memory:")
        .with_providers(move |providers| {
            providers.add(provider);
        })
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string();

    assert!(
        error.contains("`Employee` keeps its rows in each organization's database, in `employees`, but the central `Staff` has a table of that name too"),
        "{error}"
    );
}

/// An organization's table named as one of the framework's central tables that the application
/// uses, as the database queue's `jobs`, stops it from starting, naming the variable that renames
/// the central one; a store it doesn't use, as the database cache with the memory store, doesn't.
#[tokio::test]
async fn an_organization_table_named_as_a_frameworks_store_stops_the_boot() {
    let boot = async |envs: &[(&str, &str)]| {
        common::per_organization_with(OrganizationServiceProvider::new().isolation(isolation()))
            .with_envs(envs.iter().copied())
            .create()
            .boot()
            .await
            .map_err(|error| error.to_string())
    };

    for (envs, store) in [
        (
            &[
                ("QUEUE_CONNECTION", "database"),
                ("DB_QUEUE_TABLE", "employees"),
            ][..],
            "the database queue has a table of that name too",
        ),
        (
            &[("DB_QUEUE_FAILED_TABLE", "employees")],
            "or the central one with `DB_QUEUE_FAILED_TABLE`",
        ),
        (
            &[
                ("CACHE_STORE", "database"),
                ("DB_CACHE_LOCK_TABLE", "employees"),
            ],
            "or the central one with `DB_CACHE_LOCK_TABLE`",
        ),
        (
            &[
                ("SESSION_DRIVER", "database"),
                ("SESSION_TABLE", "employees"),
            ],
            "or the central one with `SESSION_TABLE`",
        ),
        (
            &[
                ("FEATURE_STORE", "database"),
                ("DB_FEATURE_TABLE", "employees"),
            ],
            "or the central one with `DB_FEATURE_TABLE`",
        ),
    ] {
        let error = boot(envs).await.expect_err("booting should fail");
        assert!(
            error.contains(
                "`Employee` keeps its rows in each organization's database, in `employees`"
            ) && error.contains(store),
            "{error}"
        );
    }
    boot(&[("CACHE_STORE", "memory"), ("DB_CACHE_TABLE", "employees")])
        .await
        .unwrap();
}

static FAILED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Adds an employee to the organization it was dispatched in.
#[derive(Queueable)]
pub struct AddEmployee {
    pub email: String,
}

#[job]
impl AddEmployee {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(self) -> laravel::Result<()> {
        create!(Employee { email: self.email }).await.map(drop)
    }
}

/// Counts the employees, without `InOrganization`, so it runs in no organization.
#[derive(Queueable)]
pub struct CountEmployees;

#[job]
impl CountEmployees {
    async fn handle(self) -> laravel::Result<()> {
        Employee::query().count().await.map(drop)
    }

    async fn failed(self, error: &laravel::Error) {
        FAILED.lock().unwrap().push(error.to_string());
    }
}

/// Two servers dispatch jobs inside Acme and Globex at once, and both servers' workers run them
/// at once, each on a worker that may never have served its organization: those with
/// `InOrganization` write to its database, and those without fail on the central one with the
/// fix. A connection made for the purpose, as a new organization's migrations run on, reads its
/// tables from inside another organization.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jobs_on_two_servers_reach_only_their_organizations_database() {
    const EACH: usize = 5;
    let servers = common::servers_on(
        2,
        common::per_organization_servers,
        &[("QUEUE_CONNECTION", "database")],
    )
    .await;
    let (acme, globex) = servers
        .on(0, async || {
            let taylor = user("Taylor").await;
            let acme = organization("Acme", &taylor).await;
            (acme, organization("Globex", &taylor).await)
        })
        .await;

    let dispatches: Vec<_> = (0..servers.apps.len())
        .flat_map(|server| [(server, acme.clone()), (server, globex.clone())])
        .map(|(server, organization)| {
            let app = servers.apps[server].clone();
            tokio::spawn(async move {
                app.scope(async || {
                    organization
                        .execute(|| async {
                            for i in 0..EACH {
                                let email = format!("{i}@{server}.{}.test", organization.slug);
                                AddEmployee { email }.dispatch().await?;
                            }
                            CountEmployees.dispatch().await
                        })
                        .await
                        .unwrap();
                })
                .await;
            })
        })
        .collect();
    for dispatch in dispatches {
        dispatch.await.unwrap();
    }
    let (first, second) = tokio::join!(
        servers.apps[0].command("queue:work --stop-when-empty"),
        servers.apps[1].command("queue:work --stop-when-empty"),
    );
    first.assert_successful();
    second.assert_successful();

    let failed = FAILED.lock().unwrap().clone();
    assert!(
        failed.len() == 4
            && failed
                .iter()
                .all(|error| error.contains("return `laravel_organization::InOrganization`")),
        "{failed:?}"
    );
    servers
        .on(1, async || {
            for organization in [&acme, &globex] {
                let employees = organization.execute(|| Employee::query().count()).await;
                assert_eq!(employees.unwrap(), 2 * EACH as u64, "{}", organization.name);
            }
            assert_eq!(db::table("failed_jobs").count().await.unwrap(), 4);
            // As a new organization's migrations run, from another organization's request too...
            let acmes = db::manager().configuration(&format!("organization_{}", acme.id));
            let employees = globex
                .execute(|| async {
                    let migrations = db::manager().connect(acmes?)?;
                    let employees = migrations.table("employees").count().await;
                    migrations.close().await;
                    employees
                })
                .await;
            assert_eq!(employees.unwrap(), 2 * EACH as u64);
        })
        .await;
}
