//! A database for each organization: made and migrated with the organization, its requests and
//! `execute` on it, the package's own tables still central, `organization:migrate`, and dropped
//! with the purge.

mod common;

use common::{Note, User, organization, user};
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;
use laravel_organization::{DatabasePerOrganization, OrganizationServiceProvider, Plan, central};

/// Each test app's organizations' databases have names of their own, so tests running at once
/// on one server don't share them.
fn isolation() -> DatabasePerOrganization {
    let run = laravel::str::random(8).to_lowercase();
    DatabasePerOrganization::new()
        .migrations(common::tenant_migrations())
        .database(move |organization| format!("organization_test_{run}_{}", organization.id))
}

fn per_organization() -> Application {
    common::per_organization(OrganizationServiceProvider::new().isolation(isolation())).create()
}

/// With a plan, whose limits count the central tables from inside an organization.
fn per_organization_on_a_plan() -> Application {
    let provider = OrganizationServiceProvider::new()
        .isolation(isolation())
        .plans([Plan::new("team").seats(2).max("projects", 1)]);
    common::per_organization(provider).create()
}

#[laravel::test(app = per_organization)]
async fn each_organization_keeps_its_rows_in_its_own_database() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    acme.execute(|| create!(Note { body: "Acme's" }))
        .await
        .unwrap();
    globex
        .execute(|| create!(Note { body: "Globex's" }))
        .await
        .unwrap();

    // With the guard off, every row of each database is its organization's...
    let ours = acme
        .execute(|| Note::query().pluck(Note::body))
        .await
        .unwrap();
    assert_eq!(ours, ["Acme's"]);
    let theirs = globex.execute(|| Note::all()).await.unwrap();
    assert_eq!(theirs.len(), 1);
    // And the central database has none...
    assert!(Note::all().await.is_err());
}

#[laravel::test(app = per_organization)]
async fn a_request_runs_on_its_organizations_database(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    organization("Globex", &taylor).await;
    acme.execute(|| create!(Note { body: "Hello" }))
        .await
        .unwrap();
    let website = acme
        .execute(|| create!(acme.projects() { name: "Website" }))
        .await
        .unwrap();

    app.get("/notes")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(json!(["Hello"]));
    app.get("/notes")
        .header("x-organization", "globex")
        .acting_as(&taylor)
        .await
        .assert_json(json!([]));
    // The project is in Acme's database too...
    app.get(format!("/acme/projects/{}", website.slug))
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json_path("project", "website");
}

#[laravel::test(app = per_organization)]
async fn the_packages_own_tables_stay_central() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;

    let (members, invited, found) = acme
        .execute(|| async {
            acme.add_member(&dana, Role::Member).await?;
            let link = acme.invite_link().create().await?;
            // The users are central too, which the application's code reaches with `central`...
            let found = central(|| User::find(dana.id)).await?;
            assert!(
                User::find(dana.id).await.is_err(),
                "no users in Acme's database"
            );
            Ok::<_, laravel::Error>((acme.members().await?.len(), link.id, found))
        })
        .await
        .unwrap();

    assert_eq!(members, 2);
    assert!(found.is_some());
    assert!(Invitation::find(invited).await.unwrap().is_some());
    assert!(dana.is_member_of(&acme).await.unwrap());
}

#[laravel::test(app = per_organization)]
async fn organization_migrate_migrates_each_database(app: Application) {
    let taylor = user("Taylor").await;
    organization("Acme", &taylor).await;
    organization("Globex", &taylor).await;

    app.command("organization:migrate")
        .await
        .assert_successful()
        .assert_error_output_contains("Migrated Acme (`acme`): 0 migrations")
        .assert_error_output_contains("Migrated Globex (`globex`)");
    app.command("organization:migrate --organization acme")
        .await
        .assert_successful()
        .assert_error_output_missing("Globex");
}

#[laravel::test(app = common::create)]
async fn organization_migrate_has_nothing_to_do_with_a_shared_database(app: Application) {
    app.command("organization:migrate")
        .await
        .assert_successful()
        .assert_error_output_contains("share the database");
}

#[laravel::test(app = per_organization)]
async fn the_purge_drops_the_organizations_database() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    acme.execute(|| create!(Note { body: "Gone soon" }))
        .await
        .unwrap();
    let name = format!("organization_{}", acme.id);
    assert!(db::manager().configuration(&name).is_ok());

    acme.clone().purge().await.unwrap();

    assert!(db::manager().configuration(&name).is_err());
    assert!(Organization::find(acme.id).await.unwrap().is_none());
}

#[laravel::test(app = per_organization_on_a_plan)]
async fn the_plans_limits_count_the_central_tables() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;
    let acme = organization("Acme", &taylor).await;

    let (seat, last_seat, project, no_project) = acme
        .execute(|| async {
            Ok::<_, laravel::Error>((
                acme.add_member(&dana, Role::Member).await.is_ok(),
                acme.add_member(&sam, Role::Member).await.is_err(),
                create!(acme.projects() { name: "Website" }).await.is_ok(),
                create!(acme.projects() { name: "Docs" }).await.is_err(),
            ))
        })
        .await
        .unwrap();
    assert!(seat && last_seat && project && no_project);
}

/// Named by a slug, as an application may name them, an organization's database can't be put
/// outside its directory: a slug that would, as `../escaped`, is refused before it's made.
#[laravel::test(app = by_slug)]
async fn a_database_named_by_slug_stays_beside_the_others() {
    let taylor = user("Taylor").await;

    let escaped = create!(Organization {
        name: "Escaped",
        slug: "../escaped",
        owner_id: taylor.id
    })
    .await
    .unwrap_err();
    assert!(matches!(
        common::error(&escaped),
        laravel_organization::Error::InvalidSlug { .. }
    ));
    assert!(Organization::all().await.unwrap().is_empty());
}

/// Its organizations' databases named by slug alone, which no test here makes one with.
fn by_slug() -> Application {
    let isolation = DatabasePerOrganization::new()
        .migrations(common::tenant_migrations())
        .database(|organization| organization.slug.clone());
    common::per_organization(OrganizationServiceProvider::new().isolation(isolation)).create()
}
