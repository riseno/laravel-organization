//! The current organization: each resolver, the order between them, the session switcher,
//! `current()`, and what a guest or an outsider gets.

mod common;

use common::{User, organization, user};
use laravel::event;
use laravel::model::create;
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
        .execute(|| async { Ok(Organization::current().map(|organization| organization.id)) })
        .await
        .unwrap();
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

/// The shared props name the organization and project, and leave their settings, which may hold
/// what only admins should see, out of every member's browser.
#[cfg(feature = "inertia")]
#[laravel::test(app = common::create)]
async fn inertia_props_leave_the_settings_out(app: Application) {
    let World {
        taylor, mut acme, ..
    } = world().await;
    acme.settings_mut()
        .set("billing.secret", "s3cret")
        .await
        .unwrap();
    let mut website = create!(acme.projects() { name: "Website" }).await.unwrap();
    website.settings_mut().set("token", "t0ken").await.unwrap();

    app.get("/page")
        .header("x-organization", "acme")
        .header("x-project", "website")
        .header("x-inertia", "true")
        .acting_as(&taylor)
        .await
        .assert_inertia()
        .equals(
            "organization",
            json!({ "id": acme.id, "name": "Acme", "slug": "acme", "personal": false }),
        )
        .equals(
            "project",
            json!({ "id": website.id, "name": "Website", "slug": "website" }),
        );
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

/// A route that names its organization binds it, so another resolver can't make a different one
/// current: otherwise a member of Acme, naming Acme by its subdomain or header, reaches Globex's
/// page by its path, past the membership check.
#[laravel::test(app = common::create)]
async fn the_route_names_the_current_organization_or_none(app: Application) {
    let taylor = user("Taylor").await;
    let sam = user("Sam").await;
    organization("Acme", &taylor).await;
    organization("Globex", &sam).await;

    app.get("/globex/settings")
        .header("host", "acme.example.test")
        .acting_as(&taylor)
        .await
        .assert_not_found();
    app.get("/acme/settings")
        .header("host", "acme.example.test")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_see("Acme");
}

#[laravel::test(app = header_first)]
async fn the_header_cant_name_another_organization_than_the_route(app: Application) {
    let taylor = user("Taylor").await;
    let sam = user("Sam").await;
    organization("Acme", &taylor).await;
    organization("Globex", &sam).await;

    app.get("/globex/settings")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_not_found();
}

/// The path decides before the header by default, and the header still has to name the route's
/// organization: a member of both naming Globex on Acme's route is told it's not found.
#[laravel::test(app = common::create)]
async fn a_header_naming_another_organization_than_the_route_is_a_404(app: Application) {
    let World { taylor, .. } = world().await;

    app.get("/acme/dashboard")
        .header("x-organization", "globex")
        .acting_as(&taylor)
        .await
        .assert_not_found();
    app.get("/acme/dashboard")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_json(slugs(Some("acme"), None));
}

fn path_first() -> Application {
    common::configure()
        .with_config(|config, _| {
            config.section_mut::<OrganizationConfig>().resolvers = vec![
                Resolver::Path,
                Resolver::Domain,
                Resolver::Subdomain,
                Resolver::Header,
                Resolver::Session,
            ];
        })
        .create()
}

/// Whatever the order, a domain or subdomain after the path that names another organization is a
/// `404` too, and the session, which only falls back, isn't compared.
#[laravel::test(app = path_first)]
async fn every_resolver_after_the_path_names_its_organization_or_none(app: Application) {
    let dns = laravel_organization::dns::fake();
    let World { taylor, globex, .. } = world().await;
    let mut domain = globex.domains().add("app.globex.com").await.unwrap();
    dns.publish(domain.txt_record());
    assert!(domain.verify().await.unwrap());

    for host in ["app.globex.com", "globex.example.test"] {
        app.get("/acme/dashboard")
            .header("host", host)
            .acting_as(&taylor)
            .await
            .assert_not_found();
    }
    app.get("/globex/dashboard")
        .header("host", "app.globex.com")
        .acting_as(&taylor)
        .await
        .assert_json(slugs(Some("globex"), None));
    // An unverified host names nothing, and the session would fall back to Acme, the first Taylor
    // joined...
    app.get("/globex/dashboard")
        .header("host", "app.unverified.com")
        .acting_as(&taylor)
        .await
        .assert_json(slugs(Some("globex"), None));
}

/// Someone who tries a slug they don't belong to learns nothing of the organization behind it,
/// not even its name: they're told what to do instead.
#[laravel::test(app = common::create)]
async fn an_outsider_isnt_told_the_organizations_name(app: Application) {
    let World { .. } = world().await;
    let sam = user("Sam").await;

    app.get("/acme/dashboard")
        .header("accept", "application/json")
        .acting_as(&sam)
        .await
        .assert_forbidden()
        .assert_dont_see("Acme")
        .assert_see("Ask its owner or an admin to invite you");
    app.post("/organizations/acme/switch")
        .header("accept", "application/json")
        .acting_as(&sam)
        .await
        .assert_forbidden()
        .assert_dont_see("Acme");
}
