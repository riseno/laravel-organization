//! Inserts that run no hooks, `Model::insert` and `db::table(..).insert(..)`, can't have their
//! tenant filled in or checked, so the guard refuses them inside a tenant.

mod common;

use common::{Invoice, Task, error, organization, user};
use laravel::db::{self, values};
use laravel::model::{create, row};
use laravel_organization::Error;
use laravel_organization::prelude::*;

fn unscoped_insert(result: laravel::Result<u64>) -> bool {
    matches!(
        error(&result.unwrap_err()),
        Error::UnscopedInsert {
            model: "Invoice" | "Task",
            ..
        }
    )
}

#[laravel::test(app = common::create)]
async fn an_insert_without_hooks_is_refused_inside_an_organization() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    let model = acme
        .execute(|| {
            Invoice::insert(row!([Invoice {
                organization_id: globex.id,
                number: "G-1"
            }]))
        })
        .await;
    assert!(unscoped_insert(model));
    let table = acme
        .execute(|| {
            db::table("invoices").insert(values! {
                organization_id: globex.id,
                number: "G-1",
                paid: false,
            })
        })
        .await;
    assert!(unscoped_insert(table));

    let message = acme
        .execute(|| {
            Invoice::insert(row!([Invoice {
                organization_id: acme.id,
                number: "A-1"
            }]))
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("create!(Invoice { .. })"), "{message}");
    assert_eq!(
        without_organization_scope(Invoice::all())
            .await
            .unwrap()
            .len(),
        0
    );
}

#[laravel::test(app = common::create)]
async fn creates_still_fill_in_the_organization_one_or_many() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    let created = acme
        .execute(|| create!([Invoice { number: "A-1" }, Invoice { number: "A-2" }]))
        .await
        .unwrap();
    assert!(
        created
            .iter()
            .all(|invoice| invoice.organization_id == acme.id)
    );
    let again = acme
        .execute(|| create!(Invoice { number: "A-3" }))
        .await
        .unwrap();
    assert_eq!(again.organization_id, acme.id);
}

#[laravel::test(app = common::create)]
async fn an_insert_may_name_its_tenant_outside_one_or_on_purpose() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    // A seeder, outside any organization...
    Invoice::insert(row!([Invoice {
        organization_id: acme.id,
        number: "A-1"
    }]))
    .await
    .unwrap();
    // An import across organizations, inside the opt-out...
    acme.execute(|| {
        without_organization_scope(Invoice::insert(row!([Invoice {
            organization_id: globex.id,
            number: "G-1"
        }])))
    })
    .await
    .unwrap();

    assert_eq!(acme.execute(|| Invoice::scoped().count()).await.unwrap(), 1);
    assert_eq!(
        globex.execute(|| Invoice::scoped().count()).await.unwrap(),
        1
    );
}

#[laravel::test(app = common::create)]
async fn a_project_models_insert_is_refused_inside_a_project() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();

    let inserted = website
        .execute(|| {
            Task::insert(row!([Task {
                project_id: website.id,
                title: "Launch"
            }]))
        })
        .await
        .unwrap();
    assert!(unscoped_insert(inserted));
    let created = website
        .execute(|| create!(Task { title: "Launch" }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(created.project_id, website.id);
}

/// `insert_or_ignore` runs no hooks either, and writes `insert ignore` on MySQL and
/// `insert or ignore` on SQLite: it's refused as an upsert is, on every database.
#[laravel::test(app = common::create)]
async fn an_insert_or_ignore_is_refused_as_an_upsert_is() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    let planted = acme
        .execute(|| {
            db::table("invoices").insert_or_ignore(values! {
                organization_id: globex.id,
                number: "G-1",
                paid: false,
            })
        })
        .await;
    assert!(
        matches!(
            error(&planted.unwrap_err()),
            Error::UnscopedQuery {
                model: "Invoice",
                ..
            }
        ),
        "planted a row in Globex"
    );
    without_organization_scope(db::table("invoices").insert_or_ignore(values! {
        organization_id: globex.id,
        number: "G-1",
        paid: false,
    }))
    .await
    .unwrap();
}
