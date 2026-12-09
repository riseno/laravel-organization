//! Policies with organization roles: the package's own, and an application's that checks them.

mod common;

use common::{Invoice, User, organization, user};
use laravel::auth::{Authorizable, policy};
use laravel::model::create;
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
