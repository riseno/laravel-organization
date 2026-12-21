//! The current organization: each resolver, the order between them, the session switcher,
//! `current()`, what a guest or an outsider gets, routes before sign-in, and sessions scoped to
//! an organization.

mod common;

use common::{
    Invoice, Note, User, isolation, organization, per_organization, per_organization_servers, user,
};
use futures_util::future::join_all;
use laravel::auth::{Authenticatable, Authenticate, Authenticated, RememberToken, RequestGuard};
use laravel::crypt::{Cipher, Encrypter};
use laravel::event;
use laravel::hash::PasswordHash;
use laravel::http::Request;
use laravel::model::{create, model};
use laravel::routing::Router;
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;
use laravel_organization::{
    OrganizationConfig, OrganizationServiceProvider, OrganizationSwitched, Resolver,
};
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

/// A member of an organization's own database, as stancl's tenant `users` renamed `members`, whom
/// the README's guard signs in.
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

/// The README's guard: the member whose key the session keeps for this organization, in its
/// database.
pub struct Members;

impl RequestGuard for Members {
    type User = Member;

    async fn user(&self, request: &mut Request) -> laravel::Result<Option<Member>> {
        let Some(organization) = Organization::current() else {
            return Ok(None);
        };
        match request
            .session()?
            .get::<i64>(&format!("members.{}", organization.id))
        {
            Some(id) => Member::find(id).await,
            None => Ok(None),
        }
    }
}

/// The README's sign-in, once the member's password checks out: their key, for this organization
/// alone, in a new session.
async fn sign_in(
    Current(organization): Current<Organization>,
    request: Request,
) -> laravel::Result<&'static str> {
    let session = request.session()?;
    session.regenerate()?;
    session.put(&format!("members.{}", organization.id), 1);
    Ok("signed in")
}

fn members_routes(route: &mut Router) {
    route
        .post("/members/sign-in", sign_in)
        .middleware((IdentifyOrganization::guests(), ScopeSession));
    route
        .get(
            "/members/me",
            |Authenticated(member): Authenticated<Member>| async move { member.email },
        )
        .middleware((
            IdentifyOrganization::guests(),
            ScopeSession,
            Authenticate::via::<Members>(),
        ));
    // A route of members that forgot `ScopeSession`, which the guard alone keeps to its own...
    route
        .get(
            "/members/profile",
            |Authenticated(member): Authenticated<Member>| async move { member.email },
        )
        .middleware((
            IdentifyOrganization::guests(),
            Authenticate::via::<Members>(),
        ));
}

/// Each organization's database with a member, and the README's guard on its routes.
fn with_members() -> Application {
    common::per_organization_with(OrganizationServiceProvider::new().isolation(isolation()))
        .with_routing(|routing, _| {
            routing.web(members_routes);
        })
        .with_services(|app| {
            app.instance(Members);
        })
        .create()
}

/// The README's members: signed in on Acme's host, the guard finds them in Acme's database, and
/// their session is refused on Globex's, whose member has the same key.
#[laravel::test(app = with_members)]
async fn a_member_of_the_organizations_database_is_signed_in_there_alone(app: Application) {
    let World { acme, globex, .. } = world().await;
    for (organization, email) in [(&acme, "dana@acme.test"), (&globex, "sam@globex.test")] {
        organization
            .execute(|| async {
                laravel::db::default_connection()?
                    .schema()
                    .create("members", |table| {
                        table.id();
                        table.string("email");
                        table.string("password");
                        table.string("remember_token").nullable();
                    })
                    .await?;
                laravel::db::table("members")
                    .insert(laravel::db::values! { email: email, password: "" })
                    .await
            })
            .await
            .unwrap();
    }
    let host = |slug: &str| format!("{slug}.example.test");
    let signed_in = app
        .post("/members/sign-in")
        .header("host", host("acme"))
        .await;

    app.get("/members/me")
        .header("host", host("acme"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_see("dana@acme.test");
    app.get("/members/me")
        .header("host", host("globex"))
        .header("accept", "application/json")
        .with_cookies_from(&signed_in)
        .await
        .assert_forbidden()
        .assert_dont_see("sam@globex.test");
    app.get("/members/me")
        .header("host", host("globex"))
        .header("accept", "application/json")
        .await
        .assert_unauthorized();
    app.get("/members/profile")
        .header("host", host("acme"))
        .with_cookies_from(&signed_in)
        .await
        .assert_see("dana@acme.test");
    app.get("/members/profile")
        .header("host", host("globex"))
        .header("accept", "application/json")
        .with_cookies_from(&signed_in)
        .await
        .assert_unauthorized()
        .assert_dont_see("sam@globex.test");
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
