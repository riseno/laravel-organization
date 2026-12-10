//! Each organization's and project's settings, by dot path and typed, and feature flags with the
//! organization or project as the scope.

mod common;

use common::{error, organization, user};
use laravel::feature::{self, HasFeatures, flag};
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_organization::Error;
use laravel_organization::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Default, PartialEq, Deserialize, Serialize)]
struct Billing {
    currency: String,
    seats: u32,
}

#[laravel::test(app = common::create)]
async fn settings_are_typed_values_at_dotted_keys() {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;

    assert_eq!(
        acme.settings().get::<String>("billing.currency").unwrap(),
        None
    );
    acme.settings_mut()
        .set("billing.currency", "EUR")
        .await
        .unwrap();
    acme.settings_mut().set("billing.seats", 5).await.unwrap();

    assert_eq!(
        acme.settings().get::<String>("billing.currency").unwrap(),
        Some("EUR".to_owned())
    );
    assert_eq!(acme.settings().get_or("billing.seats", 1_u32).unwrap(), 5);
    assert_eq!(
        acme.settings()
            .get_or("billing.plan", "free".to_owned())
            .unwrap(),
        "free"
    );
    let billing: Billing = acme.settings().get("billing").unwrap().unwrap();
    assert_eq!(
        billing,
        Billing {
            currency: "EUR".into(),
            seats: 5
        }
    );
    assert!(acme.settings().has("billing.seats"));

    // Kept in the `settings` column...
    let mut stored = Organization::find_or_fail(acme.id).await.unwrap();
    assert_eq!(
        stored.settings,
        json!({ "billing": { "currency": "EUR", "seats": 5 } })
    );
    stored
        .settings_mut()
        .forget("billing.currency")
        .await
        .unwrap();
    assert!(!stored.settings().has("billing.currency"));
    let stored = Organization::find_or_fail(acme.id).await.unwrap();
    assert_eq!(stored.settings, json!({ "billing": { "seats": 5 } }));
}

#[laravel::test(app = common::create)]
async fn a_setting_read_as_another_type_names_its_key() {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    acme.settings_mut()
        .set("billing.seats", "five")
        .await
        .unwrap();

    let failure = acme.settings().get::<u32>("billing.seats").unwrap_err();
    assert!(matches!(
        error(&failure),
        Error::InvalidSetting { key, .. } if key == "billing.seats"
    ));
}

#[laravel::test(app = common::create)]
async fn each_organization_and_project_has_its_own_settings() {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    let mut website = create!(acme.projects() { name: "Website" }).await.unwrap();

    acme.settings_mut().set("theme", "dark").await.unwrap();
    website.settings_mut().set("theme", "light").await.unwrap();

    assert!(!globex.settings().has("theme"));
    assert_eq!(
        acme.settings().get_or("theme", String::new()).unwrap(),
        "dark"
    );
    let website = acme
        .execute(|| Project::scoped().find_or_fail(website.id))
        .await
        .unwrap();
    assert_eq!(website.settings, json!({ "theme": "light" }));
}

#[flag(name = "new-billing")]
pub fn new_billing(organization: &Organization) -> bool {
    !organization.personal
}

#[flag]
pub fn beta_editor(_project: &Project) -> bool {
    false
}

#[laravel::test(app = common::create)]
async fn feature_flags_take_the_organization_as_their_scope() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let personal = create!(Organization {
        name: "Taylor's",
        owner_id: taylor.id,
        personal: true
    })
    .await
    .unwrap();

    assert!(acme.features().active(new_billing).await.unwrap());
    assert!(!personal.features().active(new_billing).await.unwrap());

    // Turning it off for Acme leaves the others as they were...
    acme.features().deactivate(new_billing).await.unwrap();
    let globex = organization("Globex", &taylor).await;
    assert!(!acme.features().active(new_billing).await.unwrap());
    assert!(globex.features().active(new_billing).await.unwrap());

    // By name, as an admin page does, and for the current organization...
    let by_name = feature::find("new-billing").unwrap();
    assert!(globex.features().active(by_name).await.unwrap());
    let current = globex
        .execute(|| async { Organization::current().features().active(new_billing).await })
        .await
        .unwrap();
    assert!(current);
    assert!(
        !Organization::current()
            .features()
            .active(new_billing)
            .await
            .unwrap()
    );
}

#[laravel::test(app = common::create)]
async fn a_project_has_flags_of_its_own() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let docs = create!(acme.projects() { name: "Docs" }).await.unwrap();

    website.features().activate(beta_editor).await.unwrap();
    assert!(website.features().active(beta_editor).await.unwrap());
    assert!(!docs.features().active(beta_editor).await.unwrap());
}

/// Reading settings needs only a shared reference; `settings_mut` changes them.
#[laravel::test(app = common::create)]
async fn settings_read_from_a_shared_reference() {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    acme.settings_mut().set("theme", "dark").await.unwrap();

    let theme = |organization: &Organization| -> String {
        organization
            .settings()
            .get_or("theme", String::new())
            .unwrap()
    };
    let shared = &acme;
    assert_eq!(theme(shared), "dark");
    assert!(shared.settings().has("theme"));
}

/// A copy of the organization read before another changed its settings, as another request's,
/// changes them as the database has them: what the other set stays, and what it forgets goes.
#[laravel::test(app = common::create)]
async fn a_copy_read_earlier_keeps_what_another_set() {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    let mut earlier = acme.clone();
    let mut website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let mut earlier_website = website.clone();

    acme.settings_mut().set("theme", "dark").await.unwrap();
    earlier.settings_mut().set("locale", "fr").await.unwrap();
    assert_eq!(earlier.settings, json!({ "theme": "dark", "locale": "fr" }));
    website.settings_mut().set("theme", "dark").await.unwrap();
    earlier_website
        .settings_mut()
        .set("locale", "fr")
        .await
        .unwrap();

    // `acme` hasn't seen the locale, and forgets it anyway...
    acme.settings_mut().forget("locale").await.unwrap();
    let stored = Organization::find_or_fail(acme.id).await.unwrap();
    assert_eq!(stored.settings, json!({ "theme": "dark" }));
    assert_eq!(acme.settings, stored.settings);
    let website = acme
        .execute(|| Project::scoped().find_or_fail(website.id))
        .await
        .unwrap();
    assert_eq!(website.settings, json!({ "theme": "dark", "locale": "fr" }));
}
