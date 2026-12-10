//! Scoped models: reads, writes and deletes touch only the current tenant's rows, no tenant
//! fails closed, crossing tenants takes an explicit opt-out, and every other path to another
//! organization's rows fails.

mod common;

use common::{Invoice, Task, User, error, organization, refused, user};
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use laravel_organization::Error;
use laravel_organization::prelude::*;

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
