//! Plans: seats and named limits, from a list of plans or a provider of the application's, and
//! where the package enforces them.

mod common;

use common::{error, organization, user};
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use laravel_organization::prelude::*;
use laravel_organization::{
    Error, OrganizationServiceProvider, Plan, PlanProvider, Unlimited, async_trait,
};

fn free_and_pro() -> Application {
    common::configure_with(OrganizationServiceProvider::new().plans([
        Plan::new("free").seats(2).max("projects", 1),
        Plan::new("pro").seats(10).max("projects", 3),
    ]))
    .create()
}

fn limit_reached(failure: &laravel::Error) -> (String, String, u64) {
    match error(failure) {
        Error::PlanLimitReached {
            plan,
            limit,
            allowed,
        } => (plan, limit, allowed),
        other => panic!("not a plan limit: {other}"),
    }
}

#[laravel::test(app = free_and_pro)]
async fn an_organization_is_on_the_first_plan_until_its_setting_names_another() {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;

    let plan = acme.plan().await.unwrap();
    assert_eq!(plan.name, "free");
    assert_eq!(plan.limit("projects"), Some(1));
    assert!(!plan.allows("projects", 2));

    acme.settings_mut().set("plan", "pro").await.unwrap();
    assert_eq!(acme.plan().await.unwrap().limit("seats"), Some(10));

    acme.settings_mut().set("plan", "enterprise").await.unwrap();
    let unknown = acme.plan().await.unwrap_err();
    assert!(matches!(error(&unknown), Error::UnknownPlan { plan, .. } if plan == "enterprise"));
}

#[laravel::test(app = free_and_pro)]
async fn projects_are_limited_by_the_plan() {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    let mut website = create!(acme.projects() { name: "Website" }).await.unwrap();

    let refused = create!(acme.projects() { name: "Docs" }).await.unwrap_err();
    assert_eq!(
        limit_reached(&refused),
        ("free".into(), "projects".into(), 1)
    );
    assert_eq!(refused.status().as_u16(), 403);
    assert_eq!(
        refused.to_string(),
        "The free plan allows no more projects: its limit is 1. Remove one, or upgrade the plan."
    );
    let debug = format!("{:?}", error(&refused));
    assert!(
        debug.contains("`Plan::new(..).max(\"projects\", ..)` in your `PlanProvider`"),
        "{debug}"
    );

    // A trashed project frees its place, and restoring it needs one again...
    website.trash().await.unwrap();
    create!(acme.projects() { name: "Docs" }).await.unwrap();
    let restore = website.restore().await.unwrap_err();
    assert_eq!(limit_reached(&restore).1, "projects");

    acme.settings_mut().set("plan", "pro").await.unwrap();
    website.restore().await.unwrap();
    create!(acme.projects() { name: "Blog" }).await.unwrap();
}

#[laravel::test(app = free_and_pro)]
async fn seats_are_the_plans_seats() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;
    let mut acme = organization("Acme", &taylor).await;

    acme.add_member(&dana, Role::Member).await.unwrap();
    let full = acme.add_member(&sam, Role::Member).await.unwrap_err();
    assert!(matches!(
        error(&full),
        Error::SeatLimitReached { seats: 2, .. }
    ));
    let link = acme.invite_link().create().await.unwrap();
    assert!(link.accept(&sam).await.is_err());

    acme.settings_mut().set("plan", "pro").await.unwrap();
    acme.add_member(&sam, Role::Member).await.unwrap();
}

#[laravel::test(app = free_and_pro)]
async fn an_application_checks_its_own_limits_with_authorize() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    let plan = acme.plan().await.unwrap();
    assert!(plan.authorize("invoices", 1_000).is_ok(), "no limit");
    let plan = plan.max("invoices", 10);
    let refused = plan.authorize("invoices", 11).unwrap_err();
    assert_eq!(
        limit_reached(&refused),
        ("free".into(), "invoices".into(), 10)
    );
}

/// The application's own provider, as one reading its billing tables would be.
struct Billing;

#[async_trait]
impl PlanProvider for Billing {
    async fn plan(&self, organization: &Organization) -> laravel::Result<Plan> {
        Ok(if organization.personal {
            Plan::new("personal").seats(1).max("projects", 0)
        } else {
            Unlimited.plan(organization).await?
        })
    }
}

fn billing() -> Application {
    common::configure_with(OrganizationServiceProvider::new().plans(Billing)).create()
}

#[laravel::test(app = billing)]
async fn a_provider_of_the_applications_own_decides_each_plan() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let personal = create!(Organization {
        name: "Taylor's",
        owner_id: taylor.id,
        personal: true
    })
    .await
    .unwrap();

    assert_eq!(acme.plan().await.unwrap(), Plan::unlimited());
    create!(acme.projects() { name: "Website" }).await.unwrap();
    let refused = create!(personal.projects() { name: "Website" })
        .await
        .unwrap_err();
    assert_eq!(
        limit_reached(&refused),
        ("personal".into(), "projects".into(), 0)
    );
}

#[laravel::test(app = free_and_pro)]
async fn a_change_of_plan_counts_the_projects_there_are() {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    acme.settings_mut().set("plan", "pro").await.unwrap();
    let mut website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let mut docs = create!(acme.projects() { name: "Docs" }).await.unwrap();
    let blog = create!(acme.projects() { name: "Blog" }).await.unwrap();

    // Down to one project: the three there are count, whatever their places in the bigger plan...
    acme.settings_mut().set("plan", "free").await.unwrap();
    let refused = create!(acme.projects() { name: "Shop" }).await.unwrap_err();
    assert_eq!(
        limit_reached(&refused),
        ("free".into(), "projects".into(), 1)
    );
    website.trash().await.unwrap();
    docs.trash().await.unwrap();
    let refused = create!(acme.projects() { name: "Shop" }).await.unwrap_err();
    assert_eq!(limit_reached(&refused).1, "projects");

    // A deleted project frees its place too, and a trashed one takes one again to come back...
    blog.delete().await.unwrap();
    create!(acme.projects() { name: "Shop" }).await.unwrap();
    assert_eq!(
        limit_reached(&website.restore().await.unwrap_err()).1,
        "projects"
    );

    // Back up to three: the places the smaller plan used are taken, the rest are free...
    acme.settings_mut().set("plan", "pro").await.unwrap();
    website.restore().await.unwrap();
    docs.restore().await.unwrap();
    let refused = create!(acme.projects() { name: "Blog" }).await.unwrap_err();
    assert_eq!(
        limit_reached(&refused),
        ("pro".into(), "projects".into(), 3)
    );
}

#[laravel::test(app = free_and_pro)]
async fn trashing_or_restoring_with_update_keeps_to_the_plan_too() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let mut website = create!(acme.projects() { name: "Website" }).await.unwrap();

    update!(website {
        deleted_at: laravel::now()
    })
    .await
    .unwrap();
    create!(acme.projects() { name: "Docs" }).await.unwrap();
    let refused = update!(website {
        deleted_at: None::<Timestamp>
    })
    .await
    .unwrap_err();
    assert_eq!(
        limit_reached(&refused),
        ("free".into(), "projects".into(), 1)
    );
    assert!(website.trashed());
}

/// Three projects, and no limit for an organization whose `plan` setting says `unlimited`.
fn three_projects() -> OrganizationServiceProvider<common::User> {
    OrganizationServiceProvider::new()
        .plans([Plan::new("three").max("projects", 3), Plan::unlimited()])
}

/// Ten servers create a project each at once in an organization whose plan allows three, one of
/// which it has from before the plan had a limit, so it has no place in the plan: two are made,
/// and every create that lost the race for a place fails with `PlanLimitReached`, never at the
/// database. On PostgreSQL and MySQL all but two create inside a transaction, as a request with
/// row-level security does, which losing the race doesn't end. SQLite's transactions take their
/// lock at their first write, so one that read first fails once another server wrote: there,
/// none does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_creating_projects_at_once_keep_to_the_plan() {
    let servers = common::servers_with(10, three_projects).await;
    let acme = servers
        .on(0, async || {
            let taylor = user("Taylor").await;
            let mut acme = organization("Acme", &taylor).await;
            acme.settings_mut().set("plan", "unlimited").await.unwrap();
            create!(acme.projects() { name: "Legacy" }).await.unwrap();
            acme.settings_mut().set("plan", "three").await.unwrap();
            acme
        })
        .await;
    warm_up(&servers, &acme).await;

    let sqlite = common::database_url().starts_with("sqlite:");
    let creates: Vec<_> = (0..servers.apps.len())
        .map(|server| {
            let app = servers.apps[server].clone();
            let acme = acme.clone();
            tokio::spawn(async move {
                app.scope(async || {
                    let name = format!("Project {server}");
                    let create = async || create!(acme.projects() { name: name }).await;
                    let created = if server > 1 && !sqlite {
                        laravel::db::transaction(async |_| create().await).await
                    } else {
                        create().await
                    };
                    created.map(drop).map_err(|refused| limit_reached(&refused))
                })
                .await
            })
        })
        .collect();
    let mut made = 0;
    for create in creates {
        match create.await.unwrap() {
            Ok(()) => made += 1,
            Err(refused) => assert_eq!(refused, ("three".into(), "projects".into(), 3)),
        }
    }

    let projects = not_trashed(&servers, &acme).await;
    assert_eq!((made, projects), (2, 3));
}

/// Ten servers restore a trashed project each at once, with one place left in the plan: one is
/// restored, and the others, whose restore looks again after losing the race, fail with
/// `PlanLimitReached`. All but two restore inside a transaction, as a request with row-level
/// security does, which losing the race doesn't end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_restoring_projects_at_once_keep_to_the_plan() {
    let servers = common::servers_with(10, three_projects).await;
    let (acme, trashed) = servers
        .on(0, async || {
            let taylor = user("Taylor").await;
            let acme = organization("Acme", &taylor).await;
            let mut trashed = Vec::new();
            while trashed.len() < servers.apps.len() {
                let name = format!("Project {}", trashed.len());
                let mut project = create!(acme.projects() { name: name }).await.unwrap();
                project.trash().await.unwrap();
                trashed.push(project);
            }
            create!(acme.projects() { name: "Api" }).await.unwrap();
            create!(acme.projects() { name: "App" }).await.unwrap();
            (acme, trashed)
        })
        .await;
    warm_up(&servers, &acme).await;

    let restores: Vec<_> = trashed
        .into_iter()
        .enumerate()
        .map(|(server, mut project)| {
            let app = servers.apps[server].clone();
            tokio::spawn(async move {
                app.scope(async || {
                    let restored = if server > 1 {
                        laravel::db::transaction(async |_| project.restore().await).await
                    } else {
                        project.restore().await
                    };
                    restored.map_err(|refused| limit_reached(&refused))
                })
                .await
            })
        })
        .collect();
    let mut restored = 0;
    for restore in restores {
        match restore.await.unwrap() {
            Ok(()) => restored += 1,
            Err(refused) => assert_eq!(refused, ("three".into(), "projects".into(), 3)),
        }
    }

    let projects = not_trashed(&servers, &acme).await;
    assert_eq!((restored, projects), (1, 3));
}

/// A create whose insert fails after its hook claimed a place, as one with a slug the
/// organization has does, leaves the claim: it holds the place for a minute, for a create still
/// on its way, then the next create takes it.
#[laravel::test(app = free_and_pro)]
async fn a_place_claimed_by_a_create_that_failed_is_free_again_a_minute_later(app: Application) {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    acme.settings_mut().set("plan", "pro").await.unwrap();
    create!(acme.projects() { name: "Website" }).await.unwrap();
    let taken = create!(acme.projects() { name: "Website 2", slug: "website" })
        .await
        .unwrap_err();
    assert!(laravel::db::is_unique_violation(&taken), "{taken}");
    create!(acme.projects() { name: "Docs" }).await.unwrap();

    let refused = create!(acme.projects() { name: "Blog" }).await.unwrap_err();
    assert_eq!(
        limit_reached(&refused),
        ("pro".into(), "projects".into(), 3)
    );
    app.travel(2.minutes());
    create!(acme.projects() { name: "Blog" }).await.unwrap();
    assert_eq!(acme.projects().count().await.unwrap(), 3);
}

/// How many of the organization's projects aren't trashed, as another server reads them.
async fn not_trashed(servers: &common::Servers, acme: &Organization) -> u64 {
    servers
        .on(1, async || {
            acme.projects()
                .filter(Project::deleted_at.is_null())
                .count()
                .await
                .unwrap()
        })
        .await
}

/// Has every server read the organization, so none is still opening its first connection when
/// the race starts.
async fn warm_up(servers: &common::Servers, acme: &Organization) {
    for server in 0..servers.apps.len() {
        servers
            .on(server, async || {
                Organization::find_or_fail(acme.id).await.unwrap()
            })
            .await;
    }
}
