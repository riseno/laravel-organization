//! Joining by email domain: only at an organization's verified domain, only with a verified
//! address, within the plan's seats, by hand or at sign-up.

mod common;

use common::{User, error, organization, user};
use laravel::event;
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;
use laravel_organization::{Error, MemberJoined, OrganizationServiceProvider, Plan};

/// A user at `email`, verified or not.
async fn person(name: &str, email: &str, verified: bool) -> User {
    let verified_at = verified.then(|| laravel::now().timestamp());
    create!(User {
        name,
        email,
        email_verified_at: verified_at,
        password: "password",
    })
    .await
    .unwrap()
}

/// Acme, owned by Taylor, with `domain` verified.
async fn acme_at(domain: &str) -> (User, Organization) {
    let dns = laravel_organization::dns::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let mut verified = acme.domains().add(domain).await.unwrap();
    dns.publish(verified.txt_record());
    assert!(verified.verify().await.unwrap());
    (taylor, acme)
}

#[laravel::test(app = common::create)]
async fn a_verified_address_at_the_domain_may_join() {
    let events = event::fake().only::<MemberJoined>();
    let (_, acme) = acme_at("join.acme.test").await;
    acme.auto_join("join.acme.test")
        .as_role(Role::Admin)
        .await
        .unwrap();
    let dana = person("Dana", "dana@Join.Acme.test", true).await;

    let joinable = dana.joinable_organizations().await.unwrap();
    assert_eq!(joinable.len(), 1);
    assert_eq!(joinable[0].id, acme.id);
    let member = dana.join(&acme).await.unwrap();
    assert_eq!(member.role, Role::Admin);
    assert_eq!(dana.role_in(&acme).await.unwrap(), Some(Role::Admin));
    assert!(dana.joinable_organizations().await.unwrap().is_empty());
    events.assert_dispatched_where::<MemberJoined>(|event| {
        event.user_id == dana.id && event.invitation.is_none()
    });

    let again = dana.join(&acme).await.unwrap_err();
    assert!(matches!(error(&again), Error::AlreadyAMember { .. }));
}

#[laravel::test(app = common::create)]
async fn others_may_not_join() {
    let (_, acme) = acme_at("closed.acme.test").await;
    let globex = organization("Globex", &user("Gil").await).await;

    // Not yet open, an unverified address, another domain, another organization...
    let dana = person("Dana", "dana@closed.acme.test", true).await;
    assert!(matches!(
        error(&dana.join(&acme).await.unwrap_err()),
        Error::CannotJoin { .. }
    ));
    acme.auto_join("closed.acme.test").await.unwrap();
    let unverified = person("Uma", "uma@closed.acme.test", false).await;
    assert_eq!(
        error(&unverified.join(&acme).await.unwrap_err()),
        Error::EmailNotVerified
    );
    let outsider = person("Sam", "sam@elsewhere.test", true).await;
    assert!(matches!(
        error(&outsider.join(&acme).await.unwrap_err()),
        Error::CannotJoin { .. }
    ));
    assert!(matches!(
        error(&dana.join(&globex).await.unwrap_err()),
        Error::CannotJoin { .. }
    ));

    acme.stop_auto_join("closed.acme.test").await.unwrap();
    assert!(dana.join(&acme).await.is_err());
}

#[laravel::test(app = common::create)]
async fn the_domain_must_be_verified_for_the_organization() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    // Anyone could claim gmail.com...
    acme.domains().add("gmail.test").await.unwrap();
    let refused = acme.auto_join("gmail.test").await.unwrap_err();
    assert!(matches!(error(&refused), Error::DomainNotVerified { .. }));
    assert!(!refused.to_string().contains("domains().add"), "{refused}");
    let debug = format!("{:?}", error(&refused));
    assert!(debug.contains("domains().add"), "{debug}");
    let missing = acme.auto_join("never.added.test").await.unwrap_err();
    assert!(matches!(error(&missing), Error::DomainNotFound { .. }));
}

#[laravel::test(app = common::create)]
async fn at_signup_joins_once_the_address_is_verified() {
    let (_, acme) = acme_at("signup.acme.test").await;
    acme.auto_join("signup.acme.test")
        .at_signup()
        .await
        .unwrap();

    // Signed up verified, as through a social login...
    let dana = person("Dana", "dana@signup.acme.test", true).await;
    assert_eq!(dana.role_in(&acme).await.unwrap(), Some(Role::Member));

    // Signed up unverified, then verified...
    let mut lee = person("Lee", "lee@signup.acme.test", false).await;
    assert_eq!(lee.role_in(&acme).await.unwrap(), None);
    update!(lee {
        email_verified_at: laravel::now().timestamp()
    })
    .await
    .unwrap();
    assert_eq!(lee.role_in(&acme).await.unwrap(), Some(Role::Member));
}

fn two_seats() -> Application {
    common::configure_with(OrganizationServiceProvider::new().plans([Plan::new("team").seats(2)]))
        .create()
}

#[laravel::test(app = two_seats)]
async fn joining_respects_the_plans_seats() {
    let (_, acme) = acme_at("full.acme.test").await;
    acme.auto_join("full.acme.test").at_signup().await.unwrap();

    let dana = person("Dana", "dana@full.acme.test", true).await;
    assert!(dana.is_member_of(&acme).await.unwrap());
    // The third seat isn't there: sign-up skips the join, and joining by hand is refused...
    let lee = person("Lee", "lee@full.acme.test", true).await;
    assert!(!lee.is_member_of(&acme).await.unwrap());
    assert!(matches!(
        error(&lee.join(&acme).await.unwrap_err()),
        Error::SeatLimitReached { .. }
    ));
}
