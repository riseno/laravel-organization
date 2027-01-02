//! The current organization: each resolver, the order between them, the session switcher,
//! `current()`, what a guest or an outsider gets, routes before sign-in, and sessions scoped to
//! an organization.

mod common;

use common::{
    Invoice, Note, User, isolation, organization, per_organization, per_organization_servers, user,
};
use futures_util::FutureExt;
use futures_util::future::{join, join_all};
use laravel::auth::events::LoginThrottled;
use laravel::auth::{
    Auth, Authenticatable, Authenticate, Authenticated, RememberToken, RequestGuard,
};
use laravel::crypt::{Cipher, Encrypter};
use laravel::db::col;
use laravel::event::{self, Event};
use laravel::foundation::ApplicationBuilder;
use laravel::hash::{Password, PasswordHash};
use laravel::http::middleware::Throttle;
use laravel::http::{Json, Redirect, Request};
use laravel::model::{self, create, model, update};
use laravel::rate_limit::Limit;
use laravel::routing::Router;
use laravel::testing::prelude::*;
use laravel::validation::Valid;
use laravel_organization::prelude::*;
use laravel_organization::{
    MemberGuard, OrganizationConfig, OrganizationServiceProvider, OrganizationSwitched, Resolver,
    rls,
};
use serde::Serialize;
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

/// A page without `IdentifyOrganization`, as an account page, reads the organization the session
/// keeps: the first with nothing switched to, then the one switched to, and none for a user in
/// no organization.
#[laravel::test(app = common::create)]
async fn a_page_without_the_middleware_reads_the_sessions_organization(app: Application) {
    let World {
        taylor,
        acme,
        globex,
    } = world().await;
    let dana = user("Dana").await;

    // The session keeps the fallback, as `IdentifyOrganization`'s resolver does...
    let first = app.get("/account").acting_as(&taylor).await;
    first
        .assert_ok()
        .assert_json(json!({ "organization": "acme" }))
        .assert_session_has("organization_id", acme.id);
    let switched = app
        .post(format!("/organizations/{}/switch", globex.slug))
        .with_cookies_from(&first)
        .acting_as(&taylor)
        .await;
    app.get("/account")
        .with_cookies_from(&switched)
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(json!({ "organization": "globex" }));
    app.get("/account")
        .acting_as(&dana)
        .await
        .assert_ok()
        .assert_json(json!({ "organization": null }));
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

/// Before sign-in, by each resolver but the session: no user, and no membership.
#[laravel::test(app = common::create)]
async fn a_guests_route_names_the_organization_without_a_user(app: Application) {
    let dns = laravel_organization::dns::fake();
    let World { acme, globex, .. } = world().await;
    let mut domain = globex.domains().add("app.globex.com").await.unwrap();
    dns.publish(domain.txt_record());
    assert!(domain.verify().await.unwrap());

    for (host, slug) in [("acme.example.test", "acme"), ("app.globex.com", "globex")] {
        app.get("/welcome")
            .header("host", host)
            .await
            .assert_ok()
            .assert_json(slugs(Some(slug), None));
    }
    app.get("/globex/welcome")
        .await
        .assert_json(slugs(Some("globex"), None));
    app.get("/welcome")
        .header("x-organization", "acme")
        .await
        .assert_json(slugs(Some("acme"), None));

    // Current, in views, the log context and scoped queries, as for members...
    acme.execute(|| create!(Invoice { number: "A-1" }))
        .await
        .unwrap();
    let acme_host = |path: &str| app.get(path).header("host", "acme.example.test");
    acme_host("/welcome/current").await.assert_see("Acme");
    acme_host("/welcome/view")
        .await
        .assert_see("Acme / no project");
    acme_host("/welcome/log-context")
        .await
        .assert_json_path("organization_id", acme.id);
    acme_host("/welcome/invoices")
        .await
        .assert_json(json!(["A-1"]));
    assert!(Organization::current().is_none());
}

#[laravel::test(app = common::create)]
async fn a_guests_route_refuses_what_names_no_organization(app: Application) {
    let World {
        mut acme,
        mut globex,
        ..
    } = world().await;
    let welcome = |host: &str| {
        app.get("/welcome")
            .header("host", host)
            .header("accept", "application/json")
    };

    welcome("example.test")
        .await
        .assert_not_found()
        .assert_see("This request doesn't name an organization");
    welcome("nope.example.test")
        .await
        .assert_not_found()
        .assert_see("No organization matches");
    globex.trash().await.unwrap();
    welcome("globex.example.test")
        .await
        .assert_not_found()
        .assert_see("No organization matches");
    acme.suspend().await.unwrap();
    welcome("acme.example.test")
        .await
        .assert_forbidden()
        .assert_see("Acme is suspended");
}

/// The session names the organization a user switched to, for members' routes alone: a guests'
/// route needs the host, path or header to name it.
#[laravel::test(app = common::create)]
async fn a_guests_route_doesnt_read_the_session(app: Application) {
    let World { taylor, globex, .. } = world().await;
    let switched = app
        .post(format!("/organizations/{}/switch", globex.slug))
        .acting_as(&taylor)
        .await;
    switched.assert_ok();

    app.get("/dashboard")
        .with_cookies_from(&switched)
        .acting_as(&taylor)
        .await
        .assert_json(slugs(Some("globex"), None));
    app.get("/welcome")
        .with_cookies_from(&switched)
        .acting_as(&taylor)
        .await
        .assert_not_found();
}

#[cfg(feature = "inertia")]
#[laravel::test(app = common::create)]
async fn a_guests_inertia_page_gets_the_organization(app: Application) {
    let World { acme, .. } = world().await;

    app.get("/welcome/page")
        .header("host", "acme.example.test")
        .header("x-inertia", "true")
        .await
        .assert_inertia()
        .equals(
            "organization",
            json!({ "id": acme.id, "name": "Acme", "slug": "acme", "personal": false }),
        );
}

/// Before sign-in, a header names no project: a visitor who guesses a project's slug learns
/// neither that it exists nor its name, on a login page or anywhere else.
#[laravel::test(app = common::create)]
async fn a_guests_route_takes_no_project_from_a_header(app: Application) {
    let World { acme, .. } = world().await;
    create!(acme.projects() { name: "Acquisition" })
        .await
        .unwrap();

    app.get("/welcome")
        .header("host", "acme.example.test")
        .header("x-project", "acquisition")
        .await
        .assert_ok()
        .assert_json(slugs(Some("acme"), None));
    app.get("/welcome/view")
        .header("host", "acme.example.test")
        .header("x-project", "acquisition")
        .await
        .assert_dont_see("Acquisition");
    #[cfg(feature = "inertia")]
    app.get("/welcome/page")
        .header("host", "acme.example.test")
        .header("x-project", "acquisition")
        .header("x-inertia", "true")
        .await
        .assert_inertia()
        .equals("project", serde_json::Value::Null);
}

fn with_rls() -> Application {
    common::configure_with(OrganizationServiceProvider::new().row_level_security()).create()
}

/// With row-level security, a guests' route runs in a transaction that sets its organization, as
/// a members' route does.
#[laravel::test(app = with_rls)]
async fn a_guests_route_sets_row_level_security(app: Application) {
    let World { acme, .. } = world().await;
    if !common::database_url().starts_with("postgres") {
        app.get("/welcome")
            .header("host", "acme.example.test")
            .await
            .assert_ok();
        return;
    }

    app.get("/welcome/rls")
        .header("host", "acme.example.test")
        .await
        .assert_ok()
        .assert_json(json!({ "setting": acme.id.to_string() }));
}

#[laravel::test(app = per_organization)]
async fn a_guests_route_runs_on_the_organizations_database(app: Application) {
    let World { acme, .. } = world().await;
    acme.execute(|| create!(Note { body: "Hello" }))
        .await
        .unwrap();

    app.get("/welcome/notes")
        .header("host", "acme.example.test")
        .await
        .assert_ok()
        .assert_json(json!(["Hello"]));
    app.get("/welcome/notes")
        .header("host", "globex.example.test")
        .await
        .assert_json(json!([]));
    app.get("/welcome/current")
        .header("host", "globex.example.test")
        .await
        .assert_see("Globex");
}

/// Requests at once on one server, to Acme and Globex, each run on their own organization's
/// database, though they take turns on one thread.
#[laravel::test(app = per_organization)]
async fn requests_at_once_each_run_on_their_organizations_database(app: Application) {
    let World { acme, globex, .. } = world().await;
    for organization in [&acme, &globex] {
        let body = format!("{}'s", organization.name);
        organization
            .execute(|| {
                create!(Note {
                    body: body.as_str()
                })
            })
            .await
            .unwrap();
    }
    let slug = |i: usize| ["acme", "globex"][i % 2];

    let answers = join_all((0..20).map(|i| {
        app.get("/welcome/notes")
            .header("host", format!("{}.example.test", slug(i)))
            .into_future()
    }))
    .await;

    for (i, answer) in answers.iter().enumerate() {
        let theirs = if i % 2 == 0 { "Acme's" } else { "Globex's" };
        answer.assert_ok().assert_json(json!([theirs]));
    }
}

/// The first request through `ScopeSession` binds the session to its organization, and a sign-in
/// that regenerates the session keeps it: the session is refused at another organization, the
/// sign-in there too, while a session of its own is bound there.
#[laravel::test(app = common::create)]
async fn a_scoped_session_is_its_organizations_alone(app: Application) {
    world().await;
    let signed_in = app
        .post("/welcome/sign-in")
        .header("host", "acme.example.test")
        .await;
    signed_in.assert_ok();

    app.get("/welcome/member")
        .header("host", "acme.example.test")
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_json(json!({ "organization": "acme", "member_id": 1 }));
    for request in [app.get("/welcome/member"), app.post("/welcome/sign-in")] {
        request
            .header("host", "globex.example.test")
            .header("accept", "application/json")
            .with_cookies_from(&signed_in)
            .await
            .assert_forbidden()
            .assert_see("This session is for another organization. Sign out, then sign in here.");
    }
    let theirs = app
        .post("/welcome/sign-in")
        .header("host", "globex.example.test")
        .await;
    app.get("/welcome/member")
        .header("host", "globex.example.test")
        .with_cookies_from(&theirs)
        .await
        .assert_json(json!({ "organization": "globex", "member_id": 1 }));

    // Without an organization to bind it to, it fails closed...
    app.get("/unidentified-session")
        .with_cookies_from(&signed_in)
        .await
        .assert_server_error();
}

/// Sessions in the central database are shared by the servers: a session bound to Acme on one
/// is Acme's on the other, and refused there in Globex, for sessions signed in on both at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scoped_session_is_its_organizations_alone_on_every_server() {
    const SESSIONS: usize = 10;
    // Servers share their key, which a test app makes its own of otherwise...
    let key = Encrypter::generate_key(Cipher::Aes256Cbc);
    let envs = [("SESSION_DRIVER", "database"), ("APP_KEY", key.as_str())];
    let servers = common::servers_on(2, per_organization_servers, &envs).await;
    let acme = servers
        .on(0, async || {
            let taylor = user("Taylor").await;
            organization("Globex", &taylor).await;
            organization("Acme", &taylor).await
        })
        .await;
    // Session `i` is signed in to Acme or Globex on one server, and asked for on the other...
    let ours = |i: usize| ["acme", "globex"][i % 2];
    let server = |i: usize| &servers.apps[i / 2 % 2];
    let other = |i: usize| &servers.apps[(i / 2 + 1) % 2];
    let host = |slug: &str| format!("{slug}.example.test");

    let signed_in = join_all((0..SESSIONS).map(|i| {
        server(i)
            .post("/welcome/sign-in")
            .header("host", host(ours(i)))
            .into_future()
    }))
    .await;
    let asked = join_all(signed_in.iter().enumerate().flat_map(|(i, session)| {
        [ours(i), ours(i + 1)].map(|slug| {
            other(i)
                .get("/welcome/member")
                .header("host", host(slug))
                .header("accept", "application/json")
                .with_cookies_from(session)
                .into_future()
        })
    }))
    .await;

    for (i, answers) in asked.chunks(2).enumerate() {
        answers[0]
            .assert_ok()
            .assert_json(json!({ "organization": ours(i), "member_id": 1 }));
        answers[1].assert_forbidden();
    }
    servers
        .on(1, async || {
            let sessions = laravel::db::table("sessions").count().await.unwrap();
            assert!(sessions >= SESSIONS as u64, "{sessions} sessions");
            let inside = acme
                .execute(|| laravel::db::table("sessions").count())
                .await;
            assert!(inside.is_err(), "Acme's database has no sessions table");
        })
        .await;
}

/// A member of an organization's own database, as stancl's tenant `users` renamed `members`.
#[in_organization_database]
#[model]
#[derive(Authenticatable)]
pub struct Member {
    pub id: i64,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
}

/// A member kept to their organization in a shared database.
#[belongs_to_organization]
#[model]
#[derive(Authenticatable)]
pub struct Agent {
    pub id: i64,
    pub organization_id: i64,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
}

#[laravel::input]
#[validate(anyone)]
pub struct MemberLogin {
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    password: Password,
}

/// The application's own login page, where the framework sends every other guest.
#[laravel::auth::page(login)]
async fn central_login() -> &'static str {
    "the application's login"
}

async fn member_login<M>(
    auth: MemberAuth<M>,
    Valid(form): Valid<MemberLogin>,
) -> laravel::Result<Redirect>
where
    M: model::Model + Authenticatable<Id = <M as model::Model>::Key>,
{
    auth.attempt(&form.email, &form.password).await?;
    Ok(Redirect::intended(member_home, ()))
}

/// Two a minute, then with no limit of the package's.
async fn member_login_limits<M>(
    Params(limit): Params<String>,
    auth: MemberAuth<M>,
    Valid(form): Valid<MemberLogin>,
) -> laravel::Result<Redirect>
where
    M: model::Model + Authenticatable<Id = <M as model::Model>::Key>,
{
    let attempt = auth.attempt(&form.email, &form.password);
    match limit.as_str() {
        "none" => attempt.without_throttling().await?,
        _ => attempt.throttle(Limit::per_minute(2)).await?,
    };
    Ok(Redirect::to("/"))
}

/// The application's own users' login on an organization's host: `{how}` is `kept` to commit
/// the request first, as the README says, `plain` not to.
async fn user_login(
    Params(how): Params<String>,
    auth: Auth<User>,
    Valid(form): Valid<MemberLogin>,
) -> laravel::Result<&'static str> {
    if how == "kept" {
        rls::commit_even_on_error();
    }
    auth.attempt(&form.email, &form.password).await?;
    Ok("signed in")
}

/// Every way 0.6.0's `attempt(..)` could be used as a future, which only has to compile.
#[allow(dead_code)]
async fn a_member_login_is_a_future(auth: &MemberAuth<Agent>, password: &Password) {
    fn argument(attempt: impl Future<Output = laravel::Result<Agent>> + Send) -> impl Send {
        attempt
    }
    fn returned<'a>(
        auth: &'a MemberAuth<Agent>,
        password: &'a Password,
    ) -> impl Future<Output = laravel::Result<Agent>> + Send + 'a {
        auth.attempt("dana@example.test", password)
    }
    let attempt = || auth.attempt("dana@example.test", password);

    let _ = attempt().await;
    let _ = Box::pin(attempt()).await;
    let pinned = std::pin::pin!(attempt());
    let _ = pinned.await;
    let _ = attempt().map(|result| result.is_ok()).await;
    let _ = join_all([attempt(), attempt()]).await;
    let _ = join(attempt(), attempt()).await;
    let _ = tokio::join!(attempt(), attempt());
    let _ = argument(attempt());
    let _ = returned(auth, password).await;
    let _ = attempt().into_future().await;
}

async fn member_logout<M>(auth: MemberAuth<M>) -> laravel::Result<&'static str>
where
    M: model::Model + Authenticatable<Id = <M as model::Model>::Key>,
{
    auth.logout()?;
    Ok("signed out")
}

async fn member_me<M: Authenticatable + Serialize>(
    Authenticated(member): Authenticated<M>,
) -> Json<M> {
    Json(member)
}

async fn member_home() -> &'static str {
    "home"
}

fn member_routes<M>(route: &mut Router)
where
    M: model::Model + Authenticatable<Id = <M as model::Model>::Key> + Serialize,
{
    route.get("/auth/login", central_login);
    route
        .middleware(IdentifyOrganization::guests())
        .group(|route| {
            route.post("/members/login", member_login::<M>);
            route.post("/members/login/{limit}", member_login_limits::<M>);
            route
                .post("/members/throttled/{limit}", member_login_limits::<M>)
                .middleware(Throttle::per_minute(3));
            route.post("/members/logout", member_logout::<M>);
            route.post("/users/login/{how}", user_login);
            route
                .post("/users/throttled/{how}", user_login)
                .middleware(Throttle::per_minute(5));
            // The guard alone, as code outside the package takes it...
            route
                .get("/members/guard", member_me::<M>)
                .middleware(Authenticate::via::<MemberGuard<M>>());
            route.middleware(AuthenticateMember).group(|route| {
                route.get("/members/me", member_me::<M>);
                route.get("/members/home", member_home);
            });
            route
                .get("/o/{organization}/members/me", member_me::<M>)
                .middleware(AuthenticateMember::redirect_guests_to(
                    "/o/{organization}/login",
                ));
        });
}

/// The app with its members' routes for `M`, and the application's own login page.
fn with_member_routes<M>(app: ApplicationBuilder) -> Application
where
    M: model::Model + Authenticatable<Id = <M as model::Model>::Key> + Serialize,
{
    app.with_auth(|auth, _| {
        auth.discover(env!("CARGO_CRATE_NAME"));
    })
    .with_routing(|routing, _| {
        routing.web(member_routes::<M>);
    })
    .create()
}

/// Each organization's database with its members.
fn with_members() -> Application {
    let provider = OrganizationServiceProvider::new().isolation(isolation());
    with_member_routes::<Member>(common::per_organization_with(provider.members::<Member>()))
}

/// A shared database, with each organization's agents.
fn with_agents() -> Application {
    let provider = OrganizationServiceProvider::new().members::<Agent>();
    with_member_routes::<Agent>(common::configure_with(provider))
}

/// Dana of Acme and Sam of Globex, whose passwords are `secret`, sign in to their organization
/// alone, and a guest goes to the organization's login page.
async fn members_sign_in_to_their_organization_alone(app: &Application) {
    let host = |slug: &str| format!("{slug}.example.test");
    let login = |slug: &str, email: &str, password: &str| {
        app.post("/members/login")
            .header("host", host(slug))
            .header("accept", "application/json")
            .json(json!({ "email": email, "password": password }))
    };

    // A guest goes to Acme's login, not the application's, and comes back after it...
    let guest = app.get("/members/me").header("host", host("acme")).await;
    guest.assert_redirect_to("http://acme.example.test/login");
    app.get("/members/me")
        .header("host", host("acme"))
        .header("accept", "application/json")
        .await
        .assert_unauthorized();
    login("acme", "dana@acme.test", "wrong")
        .await
        .assert_invalid(&["email"]);
    login("acme", "sam@globex.test", "secret")
        .await
        .assert_invalid(&["email"]);
    let dana = login("acme", "dana@acme.test", "secret")
        .with_cookies_from(&guest)
        .await;
    dana.assert_redirect_to("http://acme.example.test/members/me");
    // ...in a session of its own, so whoever gave her the guest's has no sign-in...
    app.get("/members/me")
        .header("host", host("acme"))
        .with_cookies_from(&guest)
        .await
        .assert_redirect_to("http://acme.example.test/login");

    app.get("/members/me")
        .header("host", host("acme"))
        .with_cookies_from(&dana)
        .await
        .assert_ok()
        .assert_see("dana@acme.test");
    app.get("/members/guard")
        .header("host", host("acme"))
        .with_cookies_from(&dana)
        .await
        .assert_ok()
        .assert_see("dana@acme.test");
    // Without `AuthenticateMember`'s refusal, her session still signs in nobody at Globex...
    app.get("/members/guard")
        .header("host", host("globex"))
        .header("accept", "application/json")
        .with_cookies_from(&dana)
        .await
        .assert_unauthorized();
    // Her session at Globex, whose member has her key in its own database, or its own number...
    app.get("/members/me")
        .header("host", host("globex"))
        .with_cookies_from(&dana)
        .await
        .assert_forbidden()
        .assert_see("This session is for another organization.")
        .assert_dont_see("sam@globex.test");
    login("globex", "sam@globex.test", "secret")
        .with_cookies_from(&dana)
        .await
        .assert_forbidden();

    // Signed out, the session ends, and Sam signs in to Globex with it...
    let signed_out = app
        .post("/members/logout")
        .header("host", host("acme"))
        .with_cookies_from(&dana)
        .await;
    signed_out.assert_ok();
    app.get("/members/me")
        .header("host", host("acme"))
        .with_cookies_from(&signed_out)
        .await
        .assert_redirect_to("http://acme.example.test/login");
    let sam = login("globex", "sam@globex.test", "secret")
        .with_cookies_from(&signed_out)
        .await;
    app.get("/members/me")
        .header("host", host("globex"))
        .with_cookies_from(&sam)
        .await
        .assert_ok()
        .assert_see("sam@globex.test");
}

/// Members in each organization's database, both numbered 1, sign in to theirs alone, and a new
/// password signs a member out.
#[laravel::test(app = with_members)]
async fn a_member_of_the_organizations_database_signs_in_there_alone(app: Application) {
    let World { acme, globex, .. } = world().await;
    let secret = laravel::hash::make("secret").await.unwrap();
    for (organization, email) in [(&acme, "dana@acme.test"), (&globex, "sam@globex.test")] {
        let member = organization
            .execute(|| {
                create!(Member {
                    email: email,
                    password: secret.clone()
                })
            })
            .await
            .unwrap();
        assert_eq!(member.id, 1);
    }
    members_sign_in_to_their_organization_alone(&app).await;

    let dana = app
        .post("/members/login")
        .header("host", "acme.example.test")
        .json(json!({ "email": "dana@acme.test", "password": "secret" }))
        .await;
    let changed = laravel::hash::make("changed").await.unwrap();
    acme.execute(|| async {
        let mut dana = Member::find_or_fail(1).await?;
        update!(dana { password: changed }).await
    })
    .await
    .unwrap();
    app.get("/members/me")
        .header("host", "acme.example.test")
        .with_cookies_from(&dana)
        .await
        .assert_redirect_to("http://acme.example.test/login");
}

/// Agents in one table sign in to their organization alone, an agent moved to another is signed
/// out, and a guest of a route the path names goes to the path's login page.
#[laravel::test(app = with_agents)]
async fn a_member_signs_in_to_their_organization_alone_in_a_shared_database(app: Application) {
    let World { acme, globex, .. } = world().await;
    let secret = laravel::hash::make("secret").await.unwrap();
    for (organization, email) in [(&acme, "dana@acme.test"), (&globex, "sam@globex.test")] {
        organization
            .execute(|| {
                create!(Agent {
                    email: email,
                    password: secret.clone()
                })
            })
            .await
            .unwrap();
    }
    members_sign_in_to_their_organization_alone(&app).await;

    app.get("/o/acme/members/me")
        .await
        .assert_redirect_to("http://example.test/o/acme/login");
    let dana = app
        .post("/members/login")
        .header("host", "acme.example.test")
        .json(json!({ "email": "dana@acme.test", "password": "secret" }))
        .await;
    without_organization_scope(
        laravel::db::table("agents")
            .filter(laravel::db::col("email").eq("dana@acme.test"))
            .update(laravel::db::values! { organization_id: globex.id }),
    )
    .await
    .unwrap();
    app.get("/members/me")
        .header("host", "acme.example.test")
        .with_cookies_from(&dana)
        .await
        .assert_redirect_to("http://acme.example.test/login");
}

/// An agent of Acme and one of Globex, both `dana@example.test` with the password `secret`.
async fn two_danas() {
    let World { acme, globex, .. } = world().await;
    let secret = laravel::hash::make("secret").await.unwrap();
    for organization in [&acme, &globex] {
        organization
            .execute(|| {
                create!(Agent {
                    email: "dana@example.test",
                    password: secret.clone()
                })
            })
            .await
            .unwrap();
    }
}

async fn log_in(
    app: &Application,
    slug: &str,
    path: &str,
    email: &str,
    password: &str,
) -> laravel::testing::TestResponse {
    app.post(path)
        .header("host", format!("{slug}.example.test"))
        .header("accept", "application/json")
        .json(json!({ "email": email, "password": password }))
        .await
}

/// Five failed logins lock the email in that organization alone, whatever its case, and a right
/// password before then clears the count.
#[laravel::test(app = with_agents)]
async fn failed_member_logins_are_throttled_in_their_organization(app: Application) {
    two_danas().await;
    let throttled = event::fake().only::<LoginThrottled>();
    let email = "dana@example.test";
    let attempt = |slug: &'static str, email: &'static str, password: &'static str| {
        log_in(&app, slug, "/members/login", email, password)
    };

    for _ in 0..4 {
        attempt("acme", email, "wrong").await.assert_status(422);
    }
    attempt("acme", email, "secret").await.assert_status(302);
    for _ in 0..5 {
        attempt("acme", email, "wrong").await.assert_status(422);
    }
    throttled.assert_nothing_dispatched();
    let refused = attempt("acme", " DANA@example.test ", "secret").await;
    refused.assert_status(429);
    assert!(refused.text().contains("Too many login attempts."));
    throttled.assert_dispatched_times::<LoginThrottled>(1);
    attempt("globex", email, "secret").await.assert_status(302);
}

/// A route picks its own limit, or none.
#[laravel::test(app = with_agents)]
async fn a_member_login_takes_another_limit_or_none(app: Application) {
    two_danas().await;
    let attempt = |path: &'static str| log_in(&app, "acme", path, "dana@example.test", "wrong");

    for _ in 0..2 {
        attempt("/members/login/two").await.assert_status(422);
    }
    attempt("/members/login/two").await.assert_status(429);
    for _ in 0..7 {
        attempt("/members/login/none").await.assert_status(422);
    }
}

fn with_agents_and_rls_and_a_database_cache() -> Application {
    let provider = OrganizationServiceProvider::new()
        .row_level_security()
        .members::<Agent>();
    with_member_routes::<Agent>(
        common::configure_with(provider).with_env("CACHE_STORE", "database"),
    )
}

/// A failed login counts though its request fails, when the `database` cache store writes the
/// count in the request's row-level security transaction.
#[laravel::test(app = with_agents_and_rls_and_a_database_cache)]
async fn a_member_login_counts_in_a_request_that_rolls_back(app: Application) {
    two_danas().await;
    let attempt = || log_in(&app, "acme", "/members/login", "dana@example.test", "wrong");

    for _ in 0..5 {
        attempt().await.assert_status(422);
    }
    attempt().await.assert_status(429);
}

/// Every way to write one address shares its count, so no variant gets attempts of its own, as it
/// would where the database's comparison ignores what's invisible.
#[laravel::test(app = with_agents)]
async fn a_member_logins_variants_share_its_count(app: Application) {
    two_danas().await;
    let attempt = |email: String| {
        let app = &app;
        async move { log_in(app, "acme", "/members/login", &email, "wrong").await }
    };
    let email = "dana@example.test";

    for _ in 0..5 {
        attempt(email.to_owned()).await.assert_status(422);
    }
    // Zero-width, soft hyphen, joiners, marks, selectors, tags and a character `deunicode`
    // doesn't know, all of which the `email` rule accepts...
    let invisible = [
        "\u{200b}",
        "\u{200c}",
        "\u{200d}",
        "\u{2060}",
        "\u{feff}",
        "\u{ad}",
        "\u{34f}",
        "\u{200e}",
        "\u{202e}",
        "\u{2064}",
        "\u{180e}",
        "\u{3164}",
        "\u{fe0f}",
        "\u{e0001}",
        "\u{e0100}",
        "\u{1d173}",
        "\u{e000}",
    ];
    for character in invisible {
        let variant = format!("da{character}na{character}@example.test");
        let status = attempt(variant).await.status();
        assert_eq!(status, 429, "{character:?}");
    }
}

/// A route's `Throttle` keeps counting with the package's limit off, or on, when the failed
/// login's request would roll its `database` cache write back.
#[laravel::test(app = with_agents_and_rls_and_a_database_cache)]
async fn a_route_throttle_counts_failed_member_logins(app: Application) {
    two_danas().await;
    for limit in ["none", "two"] {
        // Another login each time, so the package's own limit never refuses...
        let attempt = |number: u8| {
            let path = format!("/members/throttled/{limit}");
            let email = format!("{limit}{number}@example.test");
            let app = &app;
            async move { log_in(app, "acme", &path, &email, "wrong").await }
        };
        for number in 0..3 {
            attempt(number).await.assert_status(422);
        }
        attempt(3).await.assert_status(429);
        laravel::cache::flush().await.unwrap();
    }
}

fn with_agents_and_a_lockout_log() -> Application {
    let provider = OrganizationServiceProvider::new()
        .row_level_security()
        .members::<Agent>();
    let app = common::configure_with(provider).with_events(|events, _| {
        events.listen(async |event: Event<LoginThrottled>| {
            let password = laravel::hash::make("locked").await?;
            create!(Agent {
                email: format!("locked out: {}", event.login),
                password: password
            })
            .await?;
            laravel::Result::Ok(())
        });
    });
    with_member_routes::<Agent>(app)
}

/// What a `LoginThrottled` listener writes stands, though the refusal is an error.
#[laravel::test(app = with_agents_and_a_lockout_log)]
async fn a_lockout_listeners_write_stands(app: Application) {
    two_danas().await;
    let attempt = || log_in(&app, "acme", "/members/login", "dana@example.test", "wrong");
    for _ in 0..5 {
        attempt().await.assert_status(422);
    }
    attempt().await.assert_status(429);

    let acme = Organization::query()
        .filter(col("slug").eq("acme"))
        .first_or_fail()
        .await
        .unwrap();
    let agents = acme.execute(|| Agent::scoped().get()).await.unwrap();
    assert!(
        agents
            .iter()
            .any(|agent| agent.email == "locked out: dana@example.test")
    );
}

/// The README's line for the framework's own limits: `Auth`'s `attempt` and a `Throttle` count in
/// the request's transaction too, so a failed login counts once the request is committed first.
#[laravel::test(app = with_agents_and_rls_and_a_database_cache)]
async fn committing_first_keeps_the_frameworks_login_counts(app: Application) {
    organization("Acme", &user("Taylor").await).await;
    // Another login for each, so `Auth`'s own limit isn't what refuses the second...
    for (path, email) in [
        ("/users/login/kept", "dana@example.com"),
        ("/users/throttled/kept", "sam@example.com"),
    ] {
        for _ in 0..5 {
            log_in(&app, "acme", path, email, "wrong")
                .await
                .assert_status(422);
        }
        log_in(&app, "acme", path, email, "wrong")
            .await
            .assert_status(429);
    }
}

/// A shared database keeps a plain model's members in one table for every organization, which
/// would sign each in to all of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_shared_database_refuses_members_in_one_table() {
    let shared = |provider: OrganizationServiceProvider<User>| async {
        common::configure_with(provider)
            .create()
            .boot()
            .await
            .map_err(|error| error.to_string())
    };

    let refused = shared(OrganizationServiceProvider::new().members::<Member>())
        .await
        .unwrap_err();
    assert!(
        refused.contains("mark it `#[belongs_to_organization]`"),
        "{refused}"
    );
    shared(OrganizationServiceProvider::new().members::<Agent>())
        .await
        .unwrap();
}

/// The README's API guard: the user an `Authorization: Bearer` token names, here a key encrypted
/// with `APP_KEY`, where an application looks its tokens up.
pub struct ApiTokens;

impl RequestGuard for ApiTokens {
    type User = User;

    async fn user(&self, request: &mut Request) -> laravel::Result<Option<User>> {
        let id = request
            .bearer_token()
            .and_then(|token| laravel::crypt::decrypt_string(token).ok())
            .and_then(|id| id.parse::<i64>().ok());
        match id {
            Some(id) => User::find(id).await,
            None => Ok(None),
        }
    }
}

fn with_api_tokens() -> Application {
    common::configure()
        .with_routing(|routing, _| {
            routing.api(|route| {
                route
                    .middleware((Authenticate::via::<ApiTokens>(), IdentifyOrganization))
                    .group(|route| {
                        route.get("/invoices", common::invoices);
                    });
            });
        })
        .with_services(|app| {
            app.instance(ApiTokens);
        })
        .create()
}

/// Behind a bearer-token guard, with no session, the `X-Organization` header names the
/// organization and the token's user must be a member: their invoices, and no one else's.
#[laravel::test(app = with_api_tokens)]
async fn a_bearer_token_reaches_the_organization_its_header_names(app: Application) {
    let World {
        taylor,
        acme,
        globex,
    } = world().await;
    let dana = user("Dana").await;
    globex.add_member(&dana, Role::Member).await.unwrap();
    for (organization, number) in [(&acme, "A-1"), (&globex, "G-1")] {
        organization
            .execute(|| create!(Invoice { number: number }))
            .await
            .unwrap();
    }
    let token = |user: &User| laravel::crypt::encrypt_string(&user.id.to_string()).unwrap();
    let api = |token: Option<String>, slug: Option<&str>| {
        let mut request = app
            .get("/api/invoices")
            .header("accept", "application/json");
        if let Some(token) = token {
            request = request.token(token);
        }
        if let Some(slug) = slug {
            request = request.header("x-organization", slug);
        }
        request
    };

    api(Some(token(&taylor)), Some("acme"))
        .await
        .assert_ok()
        .assert_json(json!(["A-1"]));
    api(Some(token(&dana)), Some("globex"))
        .await
        .assert_ok()
        .assert_json(json!(["G-1"]));
    api(Some(token(&dana)), Some("acme"))
        .await
        .assert_forbidden();
    api(None, Some("acme")).await.assert_unauthorized();
    api(Some("forged".to_owned()), Some("acme"))
        .await
        .assert_unauthorized();
    // No header and no session to fall back on names no organization...
    api(Some(token(&taylor)), None).await.assert_not_found();
}
