//! The current organization: each resolver, the order between them, the session switcher,
//! `current()`, and what a guest or an outsider gets.

mod common;

use common::{User, organization, user};
use laravel::event;
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;
use laravel_organization::{OrganizationConfig, OrganizationSwitched, Resolver};
use serde_json::json;

struct World {
    taylor: User,
    acme: Organization,
    globex: Organization,
}

async fn world() -> World {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    World {
        taylor,
        acme,
        globex,
    }
}

fn slugs(organization: Option<&str>, project: Option<&str>) -> serde_json::Value {
    json!({ "organization": organization, "project": project })
}

#[laravel::test(app = common::create)]
async fn the_subdomain_names_the_organization(app: Application) {
    let World { taylor, .. } = world().await;

    app.get("/dashboard")
        .header("host", "globex.example.test")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(slugs(Some("globex"), None));
    app.get("/dashboard")
        .header("host", "nope.example.test")
        .acting_as(&taylor)
        .await
        .assert_not_found();
}

#[laravel::test(app = common::create)]
async fn a_custom_domain_names_the_organization(app: Application) {
    let World {
        taylor, mut globex, ..
    } = world().await;
    update!(globex {
        domain: "app.globex.com"
    })
    .await
    .unwrap();

    app.get("/dashboard")
        .header("host", "app.globex.com")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(slugs(Some("globex"), None));
}

#[laravel::test(app = common::create)]
async fn the_path_names_the_organization_and_project(app: Application) {
    let World { taylor, acme, .. } = world().await;
    create!(acme.projects() { name: "Website" }).await.unwrap();

    app.get("/acme/dashboard")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(slugs(Some("acme"), None));
    app.get("/acme/projects/website")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(slugs(Some("acme"), Some("website")));
    app.get("/acme/projects/missing")
        .acting_as(&taylor)
        .await
        .assert_not_found();
    // A project of another organization isn't found through this one...
    app.get("/globex/projects/website")
        .acting_as(&taylor)
        .await
        .assert_not_found();
}

#[laravel::test(app = common::create)]
async fn the_header_names_the_organization_for_api_clients(app: Application) {
    let World { taylor, acme, .. } = world().await;
    create!(acme.projects() { name: "Website" }).await.unwrap();

    app.get("/dashboard")
        .header("x-organization", "acme")
        .header("x-project", "website")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(slugs(Some("acme"), Some("website")));
}

#[laravel::test(app = common::create)]
async fn the_session_keeps_the_organization_switched_to(app: Application) {
    let events = event::fake().only::<OrganizationSwitched>();
    let World { taylor, globex, .. } = world().await;

    // With nothing switched to, the session falls back to the first organization...
    let first = app.get("/dashboard").acting_as(&taylor).await;
    first.assert_ok().assert_json(slugs(Some("acme"), None));

    let switched = app
        .post(format!("/organizations/{}/switch", globex.slug))
        .with_cookies_from(&first)
        .acting_as(&taylor)
        .await;
    switched
        .assert_ok()
        .assert_session_has("organization_id", globex.id);
    events.assert_dispatched_where::<OrganizationSwitched>(|event| {
        event.organization.id == globex.id
    });

    app.get("/dashboard")
        .with_cookies_from(&switched)
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(slugs(Some("globex"), None));
}

#[laravel::test(app = common::create)]
async fn the_session_prefers_the_personal_organization(app: Application) {
    let taylor = user("Taylor").await;
    organization("Acme", &taylor).await;
    create!(Organization {
        name: "Taylor's",
        owner_id: taylor.id,
        personal: true
    })
    .await
    .unwrap();

    app.get("/dashboard")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(slugs(Some("taylors"), None));
}

#[laravel::test(app = common::create)]
async fn switching_needs_membership(app: Application) {
    let World { globex, .. } = world().await;
    let dana = user("Dana").await;

    app.post(format!("/organizations/{}/switch", globex.slug))
        .acting_as(&dana)
        .await
        .assert_forbidden();
}

#[laravel::test(app = common::create)]
async fn resolvers_run_in_the_configured_order(app: Application) {
    let World { taylor, .. } = world().await;

    // The subdomain comes before the header by default...
    app.get("/dashboard")
        .header("host", "globex.example.test")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_json(slugs(Some("globex"), None));
    // ...and the path before the header.
    app.get("/globex/dashboard")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_json(slugs(Some("globex"), None));
}

fn header_first() -> Application {
    common::configure()
        .with_config(|config, _| {
            config.section_mut::<OrganizationConfig>().resolvers =
                vec![Resolver::Header, Resolver::Subdomain];
        })
        .create()
}

#[laravel::test(app = header_first)]
async fn an_application_may_change_the_order(app: Application) {
    let World { taylor, .. } = world().await;

    app.get("/dashboard")
        .header("host", "globex.example.test")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_json(slugs(Some("acme"), None));
    // Without the session resolver, naming nothing is a 404.
    app.get("/dashboard")
        .acting_as(&taylor)
        .await
        .assert_not_found();
}

#[laravel::test]
async fn resolvers_come_from_the_environment() {
    let app = common::configure()
        .with_envs([("ORGANIZATION_RESOLVERS", "header, path")])
        .create();
    let resolvers = app
        .scope(async || {
            laravel::config()
                .section::<OrganizationConfig>()
                .resolvers
                .clone()
        })
        .await;
    assert_eq!(resolvers, [Resolver::Header, Resolver::Path]);
}

#[laravel::test(app = common::create)]
async fn guests_outsiders_and_trashed_organizations_are_turned_away(app: Application) {
    let World { mut globex, .. } = world().await;
    let dana = user("Dana").await;

    app.get("/acme/dashboard")
        .header("accept", "application/json")
        .await
        .assert_unauthorized();
    app.get("/acme/dashboard")
        .acting_as(&dana)
        .await
        .assert_forbidden();
    app.get("/nowhere/dashboard")
        .acting_as(&dana)
        .await
        .assert_not_found();

    let taylor = User::find_or_fail(globex.owner_id).await.unwrap();
    globex.trash().await.unwrap();
    app.get("/globex/dashboard")
        .acting_as(&taylor)
        .await
        .assert_not_found();
}

#[laravel::test(app = common::create)]
async fn current_is_the_resolved_organization(app: Application) {
    let World { taylor, acme, .. } = world().await;

    app.get("/current")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_see("Acme");
    assert!(Organization::current().is_none());

    acme.make_current();
    assert_eq!(
        Organization::current().map(|organization| organization.id),
        Some(acme.id)
    );
    Organization::forget_current();
    assert!(Organization::current().is_none());

    let inside = acme
        .execute(|| async { Organization::current().map(|organization| organization.id) })
        .await;
    assert_eq!(inside, Some(acme.id));
    assert!(
        Organization::current().is_none(),
        "execute puts back the one before"
    );
}

#[laravel::test(app = common::create)]
async fn views_get_the_organization_and_project(app: Application) {
    let World { taylor, acme, .. } = world().await;
    create!(acme.projects() { name: "Website" }).await.unwrap();

    app.get("/view")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_see("Acme / no project");
    app.get("/view")
        .header("x-organization", "acme")
        .header("x-project", "website")
        .acting_as(&taylor)
        .await
        .assert_see("Acme / Website");
}

#[cfg(feature = "inertia")]
#[laravel::test(app = common::create)]
async fn inertia_pages_get_them_as_shared_props(app: Application) {
    let World { taylor, .. } = world().await;

    app.get("/page")
        .header("x-organization", "acme")
        .header("x-inertia", "true")
        .acting_as(&taylor)
        .await
        .assert_inertia()
        .equals("organization.slug", "acme")
        .equals("project", serde_json::Value::Null);
}

#[laravel::test(app = common::create)]
async fn a_trashed_project_is_a_404(app: Application) {
    let World { taylor, acme, .. } = world().await;
    let mut website = create!(acme.projects() { name: "Website" }).await.unwrap();
    website.trash().await.unwrap();

    app.get("/acme/projects/website")
        .acting_as(&taylor)
        .await
        .assert_not_found();
    app.get("/dashboard")
        .header("x-organization", "acme")
        .header("x-project", "website")
        .acting_as(&taylor)
        .await
        .assert_not_found();

    website.restore().await.unwrap();
    app.get("/acme/projects/website")
        .acting_as(&taylor)
        .await
        .assert_ok();
}
