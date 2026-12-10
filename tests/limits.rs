//! The limits docs/scoping.md lists: what the guard refuses beyond the model's API, and what
//! goes around the hooks.

mod common;

use common::{Invoice, error, organization, user};
use laravel::db::{self, values};
use laravel::model::{create, row};
use laravel_organization::Error;
use laravel_organization::prelude::*;

fn unscoped(result: laravel::Result<()>) {
    let failure = result.expect_err("the guard let it through");
    assert!(
        matches!(
            error(&failure),
            Error::UnscopedQuery {
                model: "Invoice",
                ..
            }
        ),
        "{failure}"
    );
}

#[laravel::test(app = common::create)]
async fn raw_sql_of_a_scoped_table_needs_the_tenant_column_too() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let invoice = acme
        .execute(|| create!(Invoice { number: "A-1" }))
        .await
        .unwrap();
    let (id, organization_id) = (invoice.id, acme.id);

    acme.execute(|| async {
        unscoped(
            db::query!("SELECT number FROM invoices")
                .select()
                .await
                .map(drop),
        );
        unscoped(
            db::query!("SELECT number FROM invoices WHERE id = {id}")
                .select()
                .await
                .map(drop),
        );
        unscoped(
            db::query!("UPDATE invoices SET paid = TRUE WHERE id = {id}")
                .update()
                .await
                .map(drop),
        );
        unscoped(
            db::query!("DELETE FROM invoices WHERE id = {id}")
                .delete()
                .await
                .map(drop),
        );
        unscoped(db::table("invoices").count().await.map(drop));

        let numbers =
            db::query!("SELECT number FROM invoices WHERE organization_id = {organization_id}")
                .select()
                .await
                .unwrap();
        assert_eq!(numbers.len(), 1);
        Ok(())
    })
    .await
    .unwrap();
}

#[laravel::test(app = common::create)]
async fn a_scoped_models_reloads_by_key_fail_as_the_readme_says() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    acme.execute(|| async {
        let mut invoice = create!(Invoice { number: "A-1" }).await.unwrap();
        unscoped(invoice.fresh().await.map(drop));
        unscoped(invoice.refresh().await);
        unscoped(invoice.update_values(values! { paid: true }).await);

        // Reading it again through the scope works...
        let again = Invoice::scoped().find(invoice.id).await.unwrap().unwrap();
        assert_eq!(again.number, "A-1");
        Ok(())
    })
    .await
    .unwrap();
}

#[laravel::test(app = common::create)]
async fn upsert_of_a_scoped_table_needs_the_opt_out() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    let theirs = globex
        .execute(|| create!(Invoice { number: "G-1" }))
        .await
        .unwrap();

    // An upsert would overwrite the row it conflicts with, whichever organization's it is...
    let rows = || {
        row!([Invoice {
            id: theirs.id,
            organization_id: acme.id,
            number: "stolen"
        }])
    };
    let refused = acme
        .execute(|| Invoice::upsert(rows(), [Invoice::id], [Invoice::number]))
        .await;
    unscoped(refused.map(drop));
    let untouched = globex
        .execute(|| Invoice::scoped().pluck(Invoice::number))
        .await
        .unwrap();
    assert_eq!(untouched, ["G-1"]);

    let rows = row!([Invoice {
        organization_id: acme.id,
        number: "A-1"
    }]);
    without_organization_scope(Invoice::upsert(rows, [Invoice::id], [Invoice::number]))
        .await
        .unwrap();
}

/// `REPLACE` deletes the row it conflicts with, whichever organization's it is, as an upsert
/// overwrites it, so it's refused the same way. PostgreSQL has no `REPLACE`; the guard refuses it
/// before the database would.
#[laravel::test(app = common::create)]
async fn replace_into_a_scoped_table_is_refused_as_an_upsert_is() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    let theirs = globex
        .execute(|| create!(Invoice { number: "G-1" }))
        .await
        .unwrap();
    let (id, organization_id) = (theirs.id, acme.id);

    let replaced = acme
        .execute(|| {
            db::query!(
                "REPLACE INTO invoices (id, organization_id, number, paid, created_at, updated_at) VALUES ({id}, {organization_id}, 'stolen', FALSE, 0, 0)"
            )
            .insert()
        })
        .await;
    unscoped(replaced.map(drop));
}

/// A create that fails after its hooks, before its insert, leaves what they checked to the
/// task's next statement. A hook-less insert of the same table as that statement is still
/// refused where creates insert with `returning`; MySQL's don't, so there it gets through.
#[laravel::test(app = common::create)]
async fn an_insert_right_after_a_failed_create_gets_through_on_mysql_only() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    let inserted = acme
        .execute(|| async {
            assert!(Invoice::create().paid(true).await.is_err());
            Invoice::insert(row!([Invoice {
                organization_id: globex.id,
                number: "G-x"
            }]))
            .await
        })
        .await;
    let mysql = common::database_url().starts_with("mysql:");
    assert_eq!(inserted.is_ok(), mysql, "{inserted:?}");
}
