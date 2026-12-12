//! Policies with organization roles: the package's own, and an application's that checks them;
//! the permissions each role has, and the route middleware that asks for a role or a permission.

mod common;

use std::sync::{Arc, Mutex};

use common::{Invoice, User, organization, user};
use laravel::auth::{Authorizable, policy};
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_organization::OrganizationServiceProvider;
use laravel_organization::prelude::*;

/// An application's policy for its scoped model, by the role in the invoice's organization.
pub struct InvoicePolicy;

#[policy]
impl InvoicePolicy {
    pub async fn update(user: &User, invoice: &Invoice) -> laravel::Result<bool> {
        let organization = Organization::find_or_fail(invoice.organization_id).await?;
        user.has_role_in(&organization, Role::Admin).await
    }
}

#[laravel::test(app = common::create)]
async fn organization_abilities_follow_the_roles() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;
    let outsider = user("Lee").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Admin).await.unwrap();
    acme.add_member(&sam, Role::Member).await.unwrap();

    for (who, view, invite, delete) in [
        (&taylor, true, true, true),
        (&dana, true, true, false),
        (&sam, true, false, false),
        (&outsider, false, false, false),
    ] {
        assert_eq!(
            who.can(OrganizationPolicy::view, &acme).await.unwrap(),
            view,
            "{}",
            who.name
        );
        assert_eq!(
            who.can(OrganizationPolicy::invite, &acme).await.unwrap(),
            invite,
            "{}",
            who.name
        );
        assert_eq!(
            who.can(OrganizationPolicy::update, &acme).await.unwrap(),
            invite,
            "{}",
            who.name
        );
        assert_eq!(
            who.can(OrganizationPolicy::delete, &acme).await.unwrap(),
            delete,
            "{}",
            who.name
        );
        assert_eq!(
            who.can(OrganizationPolicy::transfer_ownership, &acme)
                .await
                .unwrap(),
            delete
        );
    }
    let denied = sam
        .authorize(OrganizationPolicy::manage_members, &acme)
        .await
        .unwrap_err();
    assert_eq!(denied.status().as_u16(), 403);
}

#[laravel::test(app = common::create)]
async fn project_abilities_follow_the_role_in_the_project() {
    let taylor = user("Taylor").await;
    let sam = user("Sam").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let docs = create!(acme.projects() { name: "Docs" }).await.unwrap();
    acme.add_member(&sam, Role::Member).await.unwrap();
    website.add_member(&sam, Role::Admin).await.unwrap();

    assert!(sam.can(ProjectPolicy::update, &website).await.unwrap());
    assert!(!sam.can(ProjectPolicy::update, &docs).await.unwrap());
    assert!(sam.can(ProjectPolicy::view, &docs).await.unwrap());
    assert!(taylor.can(ProjectPolicy::delete, &docs).await.unwrap());
}

#[laravel::test(app = common::create)]
async fn an_applications_policy_checks_organization_roles() {
    let taylor = user("Taylor").await;
    let sam = user("Sam").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&sam, Role::Member).await.unwrap();
    let invoice = acme
        .execute(|| create!(Invoice { number: "A-1" }))
        .await
        .unwrap();

    assert!(taylor.can(InvoicePolicy::update, &invoice).await.unwrap());
    assert!(!sam.can(InvoicePolicy::update, &invoice).await.unwrap());
}

const BILLING: Role = Role::custom("billing");

/// Admins may do anything, billing anything with invoices and the plan, members view invoices and
/// create tasks.
fn with_permissions() -> Application {
    common::configure_with(
        OrganizationServiceProvider::new()
            .roles([Role::Owner, Role::Admin, BILLING, Role::Member])
            .permissions(Role::Admin, ["*"])
            .permissions(BILLING, ["invoices:*", "plan:update"])
            .permissions(Role::Member, ["invoices:view", "tasks:create"]),
    )
    .create()
}

/// An application's policy for tasks in a project, by the permission the role there has.
pub struct TaskPolicy;

#[policy]
impl TaskPolicy {
    pub async fn create(user: &User, project: &Project) -> laravel::Result<bool> {
        user.has_permission_in(project, "tasks:create").await
    }
}

#[laravel::test(app = with_permissions)]
async fn a_member_has_the_permissions_of_their_role() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;
    let lee = user("Lee").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, BILLING).await.unwrap();
    acme.add_member(&sam, Role::Member).await.unwrap();

    for (who, permission, has) in [
        (&taylor, "anything:at:all", true),
        (&dana, "invoices:update", true),
        (&dana, "invoices:lines:delete", true),
        (&dana, "plan:update", true),
        (&dana, "tasks:create", false), // a member's, but not billing's: roles don't inherit
        (&dana, "invoices", false),
        (&sam, "invoices:view", true),
        (&sam, "invoices:update", false),
        (&lee, "invoices:view", false),
    ] {
        assert_eq!(
            who.has_permission_in(&acme, permission).await.unwrap(),
            has,
            "{} {permission}",
            who.name
        );
    }
    assert_eq!(taylor.permissions_in(&acme).await.unwrap(), ["*"]);
    assert_eq!(
        dana.permissions_in(&acme).await.unwrap(),
        ["invoices:*", "plan:update"]
    );
    assert!(lee.permissions_in(&acme).await.unwrap().is_empty());
}

#[laravel::test(app = with_permissions)]
async fn a_project_role_gives_its_permissions_there() {
    let taylor = user("Taylor").await;
    let sam = user("Sam").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let docs = create!(acme.projects() { name: "Docs" }).await.unwrap();
    acme.add_member(&sam, Role::Member).await.unwrap();
    website.add_member(&sam, Role::Admin).await.unwrap();

    assert!(
        sam.has_permission_in(&website, "invoices:update")
            .await
            .unwrap()
    );
    assert_eq!(sam.permissions_in(&website).await.unwrap(), ["*"]);
    assert!(
        !sam.has_permission_in(&docs, "invoices:update")
            .await
            .unwrap()
    );
    assert!(
        !sam.has_permission_in(&acme, "invoices:update")
            .await
            .unwrap()
    );
    assert_eq!(
        sam.permissions_in(&docs).await.unwrap(),
        ["invoices:view", "tasks:create"]
    );
    assert!(sam.can(TaskPolicy::create, &docs).await.unwrap());
}

#[laravel::test(app = common::create)]
async fn without_permissions_listed_only_the_owner_has_any() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    acme.add_member(&dana, Role::Admin).await.unwrap();

    assert!(
        taylor
            .has_permission_in(&acme, "invoices:update")
            .await
            .unwrap()
    );
    assert!(
        !dana
            .has_permission_in(&acme, "invoices:update")
            .await
            .unwrap()
    );
    assert!(dana.permissions_in(&acme).await.unwrap().is_empty());
    assert!(!dana.can(TaskPolicy::create, &website).await.unwrap());
}

/// Admins may manage tasks, and nobody but the owner may update invoices.
fn admins_with_tasks() -> Application {
    common::configure_with(OrganizationServiceProvider::new().permissions(Role::Admin, ["tasks:*"]))
        .create()
}

#[laravel::test(app = admins_with_tasks)]
async fn a_permission_only_the_owner_has_says_to_ask_the_owner(app: Application) {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Admin).await.unwrap();

    app.get("/acme/invoices/edit")
        .header("accept", "application/json")
        .acting_as(&dana)
        .await
        .assert_forbidden()
        .assert_json_path(
            "message",
            "This page needs the invoices:update permission in this organization, which only its owner has. Ask its owner.",
        );
}

/// The log lines of the package's own target, on this thread.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl tracing::Subscriber for Log {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if event.metadata().target() == "laravel_organization" {
            let mut line = format!("{} ", event.metadata().level());
            event.record(
                &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    line += &format!("{field}={value:?} ");
                },
            );
            self.0.lock().unwrap().push(line);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[laravel::test(app = with_permissions)]
async fn a_refusal_logs_what_the_developer_can_do(app: Application) {
    let taylor = user("Taylor").await;
    organization("Acme", &taylor).await;
    let log = Log::default();
    let _logging = tracing::subscriber::set_default(log.clone());

    app.get("/acme/unauthenticated")
        .header("accept", "application/json")
        .await
        .assert_status(401)
        .assert_json_path("message", "Sign in first.");
    app.get("/acme/unauthenticated")
        .header("accept", "application/json")
        .acting_as(&taylor)
        .await
        .assert_ok();

    let lines = log.0.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("DEBUG "), "{lines:?}");
    assert!(
        lines[0].contains("before `IdentifyOrganization`"),
        "{lines:?}"
    );
    assert!(lines[0].contains("Sign in first."), "{lines:?}");
}

#[laravel::test]
async fn permissions_the_roles_cant_have_stop_the_application_from_booting() {
    for (provider, expected) in [
        (
            OrganizationServiceProvider::new().permissions(BILLING, ["invoices:view"]),
            "`billing`",
        ),
        (
            OrganizationServiceProvider::new().permissions(Role::Owner, ["invoices:view"]),
            "every permission",
        ),
        (
            OrganizationServiceProvider::new().permissions(Role::Admin, ["invoices:"]),
            "`invoices:`",
        ),
    ] {
        let error = common::configure_with(provider)
            .create()
            .boot()
            .await
            .expect_err("booting should fail")
            .to_string();
        assert!(error.contains(expected), "{error}");
    }
}

#[laravel::test(app = with_permissions)]
async fn route_middleware_refuses_a_missing_role_or_permission_with_a_403_that_names_it(
    app: Application,
) {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, BILLING).await.unwrap();
    acme.add_member(&sam, Role::Member).await.unwrap();
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    create!(acme.projects() { name: "Docs" }).await.unwrap();
    website.add_member(&sam, Role::Admin).await.unwrap();

    let get = |uri: &'static str, who: &User| {
        app.get(uri)
            .header("accept", "application/json")
            .acting_as(who)
    };
    get("/acme/members", &taylor).await.assert_ok();
    get("/acme/members", &dana)
        .await
        .assert_forbidden()
        .assert_json_path(
            "message",
            "This page needs the admin role, or a higher one, in this organization. Ask its owner or an admin to give you that role.",
        );
    get("/acme/invoices/edit", &dana).await.assert_ok();
    get("/acme/invoices/edit", &sam)
        .await
        .assert_forbidden()
        .assert_json_path(
            "message",
            "This page needs the invoices:update permission in this organization, which your role doesn't have. Ask its owner or an admin for a role that has it.",
        );

    // In a project, by the role there: Sam's override in Website, Member in Docs...
    get("/acme/projects/website/settings", &sam)
        .await
        .assert_ok();
    get("/acme/projects/docs/settings", &sam)
        .await
        .assert_forbidden()
        .assert_see("in this project");
    get("/acme/projects/docs/tasks/new", &sam).await.assert_ok();
    get("/acme/projects/website/tasks/new", &dana)
        .await
        .assert_forbidden()
        .assert_see("the tasks:create permission in this project");

    // A role the application doesn't have is a mistake to fix, not a 403...
    get("/acme/audits", &taylor)
        .await
        .assert_status(500)
        .assert_see("`auditor` isn't one of the roles");

    // Without IdentifyOrganization, nothing is current to ask about...
    get("/acme/unidentified", &taylor)
        .await
        .assert_status(500)
        .assert_see("Put `IdentifyOrganization` on the route");
}

/// The route middleware checks the role `IdentifyOrganization` found, with no queries of its own.
#[laravel::test(app = with_permissions)]
async fn route_middleware_adds_no_queries(app: Application) {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Admin).await.unwrap();
    create!(acme.projects() { name: "Website" }).await.unwrap();
    let queries = Arc::new(Mutex::new(0));
    let counted = queries.clone();
    laravel::db::listen(move |_| *counted.lock().unwrap() += 1);

    let mut counts = Vec::new();
    for uri in [
        "/acme/dashboard",
        "/acme/members",
        "/acme/invoices/edit",
        "/acme/projects/website",
        "/acme/projects/website/settings",
        "/acme/projects/website/tasks/new",
    ] {
        *queries.lock().unwrap() = 0;
        app.get(uri).acting_as(&dana).await.assert_ok();
        counts.push(*queries.lock().unwrap());
    }
    let (organization, project) = (counts[0], counts[3]);
    assert_eq!(
        counts,
        [
            organization,
            organization,
            organization,
            project,
            project,
            project
        ]
    );
}
