//! Plans: seats and named limits, from a list of plans or a provider of the application's, and
//! where the package enforces them.

mod common;

use common::{error, organization, user};
use laravel::model::create;
use laravel::testing::prelude::*;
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
    assert!(refused.to_string().contains("max(\"projects\""));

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
