//! The `organization:create`, `organization:list` and `organization:keys` commands.

mod common;

use common::{User, organization, user};
use laravel::db::{self, col};
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;

#[laravel::test(app = common::create)]
async fn create_makes_an_organization_for_an_owner(app: Application) {
    let taylor = user("Taylor").await;

    app.command("organization:create \"Acme Corp\" --owner taylor@example.com")
        .await
        .assert_successful()
        .assert_error_output_contains("Created Acme Corp as `acme-corp`");
    app.command("organization:create Personal --owner TAYLOR@example.com --slug taylor --personal")
        .await
        .assert_successful();

    let organizations = taylor.organizations().await.unwrap();
    assert_eq!(organizations.len(), 2);
    assert!(
        organizations
            .iter()
            .any(|organization| organization.slug == "taylor" && organization.personal)
    );
}

#[laravel::test(app = common::create)]
async fn create_needs_a_known_owner(app: Application) {
    app.command("organization:create Acme --owner nobody@example.com")
        .await
        .assert_failed()
        .assert_error_output_contains("No user has the address nobody@example.com");
}

#[laravel::test(app = common::create)]
async fn create_finds_an_owner_stored_with_capitals(app: Application) {
    let dana = create!(User {
        name: "Dana",
        email: "Dana@Example.com",
        password: "password",
    })
    .await
    .unwrap();

    app.command("organization:create Acme --owner dana@example.com")
        .await
        .assert_successful();
    assert_eq!(dana.organizations().await.unwrap().len(), 1);
}

#[laravel::test(app = common::create)]
async fn list_shows_each_organization_with_its_owner_and_members(app: Application) {
    app.command("organization:list")
        .await
        .assert_successful()
        .assert_error_output_contains("No organizations yet");

    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Member).await.unwrap();
    let mut globex = organization("Globex", &dana).await;
    globex.trash().await.unwrap();

    app.command("organization:list")
        .await
        .assert_successful()
        .assert_output_contains("acme")
        .assert_output_contains("taylor@example.com")
        .assert_output_contains("2")
        .assert_output_missing("globex");
    app.command("organization:list --trashed")
        .await
        .assert_successful()
        .assert_output_contains("globex")
        .assert_output_contains("trashed");
}

/// The organization's key as the database keeps it.
async fn stored_key(organization: &Organization) -> Option<String> {
    db::table("organization_keys")
        .filter(col("organization_id").eq(organization.id))
        .value("key")
        .await
        .unwrap()
}

/// `organization:keys` gives each organization without a key, as one from before 0.4, its own,
/// and leaves the others' as they are.
#[laravel::test(app = common::create)]
async fn keys_gives_each_organization_from_before_its_key(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let mut globex = organization("Globex", &taylor).await;
    globex.trash().await.unwrap();
    let kept = stored_key(&acme).await;
    db::table("organization_keys")
        .filter(col("organization_id").eq(globex.id))
        .delete()
        .await
        .unwrap();

    app.command("organization:keys")
        .await
        .assert_successful()
        .assert_error_output_contains("Made 1 key.");

    assert!(stored_key(&globex).await.is_some());
    assert_eq!(stored_key(&acme).await, kept);
    app.command("organization:keys")
        .await
        .assert_successful()
        .assert_error_output_contains("Every organization has its key.");
}
