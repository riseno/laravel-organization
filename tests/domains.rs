//! Custom domains: added with a TXT record to publish, verified through the `Dns` fake, checked
//! again daily, and only a verified one names its organization.

mod common;

use common::{User, error, organization, user};
use laravel::event;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;
use laravel_organization::{DomainUnverified, DomainVerified, Error};

async fn dashboard(app: &Application, host: &str, user: &User) -> TestResponse {
    app.get("/dashboard")
        .header("host", host)
        .acting_as(user)
        .await
}

/// Taylor, with their first organization, which the session falls back to when the host names
/// none, and Acme.
async fn taylor_and_acme() -> (User, Organization) {
    let taylor = user("Taylor").await;
    organization("First", &taylor).await;
    let acme = organization("Acme", &taylor).await;
    (taylor, acme)
}

fn names(organization: &str) -> serde_json::Value {
    json!({ "organization": organization, "project": null })
}

#[laravel::test(app = common::create)]
async fn a_domain_names_its_organization_once_its_record_is_verified(app: Application) {
    let dns = laravel_organization::dns::fake();
    let events = event::fake().only::<DomainVerified>();
    let (taylor, acme) = taylor_and_acme().await;

    let mut domain = acme.domains().add("App.Verified-Acme.com").await.unwrap();
    assert_eq!(domain.domain, "app.verified-acme.com");
    let record = domain.txt_record();
    assert_eq!(record.name, "_laravel-organization.app.verified-acme.com");
    assert!(
        record
            .value
            .starts_with("laravel-organization-verification=")
    );

    // Unverified, it names nothing, so the session decides...
    dashboard(&app, "app.verified-acme.com", &taylor)
        .await
        .assert_json(names("first"));
    assert!(!domain.verify().await.unwrap());

    dns.publish(record);
    assert!(domain.verify().await.unwrap());
    assert!(domain.verified() && domain.checked_at.is_some());
    dashboard(&app, "app.verified-acme.com", &taylor)
        .await
        .assert_ok()
        .assert_json(names("acme"));
    events.assert_dispatched_where::<DomainVerified>(|event| {
        event.organization.id == acme.id && event.domain.domain == "app.verified-acme.com"
    });

    assert_eq!(acme.domains().all().await.unwrap().len(), 1);
    acme.domains()
        .remove("app.verified-acme.com")
        .await
        .unwrap();
    dashboard(&app, "app.verified-acme.com", &taylor)
        .await
        .assert_json(names("first"));
}

#[laravel::test(app = common::create)]
async fn another_organizations_record_doesnt_verify_a_domain() {
    let dns = laravel_organization::dns::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    // Globex claims Acme's domain, and publishes its own record, which isn't Acme's...
    let theirs = globex.domains().add("app.contested.com").await.unwrap();
    let mut ours = acme.domains().add("app.contested.com").await.unwrap();
    dns.publish(theirs.txt_record());
    assert!(!ours.verify().await.unwrap());
    assert!(
        acme.domains()
            .verify("app.contested.com")
            .await
            .is_ok_and(|verified| !verified)
    );

    // Once Globex has it verified, Acme can't take it too...
    let mut theirs = theirs;
    assert!(theirs.verify().await.unwrap());
    dns.publish(ours.txt_record());
    let taken = ours.verify().await.unwrap_err();
    assert!(matches!(error(&taken), Error::DomainTaken { .. }));
}

#[laravel::test(app = common::create)]
async fn the_daily_check_unverifies_a_domain_whose_record_is_gone(app: Application) {
    let dns = laravel_organization::dns::fake();
    let events = event::fake().only::<DomainUnverified>();
    let (taylor, acme) = taylor_and_acme().await;
    let mut domain = acme.domains().add("app.lapsed-acme.com").await.unwrap();
    dns.publish(domain.txt_record());
    domain.verify().await.unwrap();

    app.command("organization:verify-domains")
        .await
        .assert_successful();
    assert!(
        acme.domains()
            .find("app.lapsed-acme.com")
            .await
            .unwrap()
            .unwrap()
            .verified()
    );

    dns.unpublish(&domain.txt_record().name);
    app.command("organization:verify-domains")
        .await
        .assert_successful();
    assert!(
        !acme
            .domains()
            .find("app.lapsed-acme.com")
            .await
            .unwrap()
            .unwrap()
            .verified()
    );
    events.assert_dispatched_times::<DomainUnverified>(1);
    dashboard(&app, "app.lapsed-acme.com", &taylor)
        .await
        .assert_json(names("first"));

    app.command("schedule:list")
        .await
        .assert_output_contains("organization:verify-domains");
}

#[laravel::test(app = common::create)]
async fn a_domain_must_be_a_host_name() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    for bad in ["https://acme.com", "acme", "acme.com/login"] {
        let refused = acme.domains().add(bad).await.unwrap_err();
        assert!(
            matches!(error(&refused), Error::InvalidDomain { .. }),
            "{bad}"
        );
    }
    let missing = acme.domains().verify("never.added.com").await.unwrap_err();
    assert!(matches!(error(&missing), Error::DomainNotFound { .. }));
}

/// Organizations that verify one domain at the same moment, as requests on several servers may,
/// each read that nobody has it before any of them keeps it: the database's unique column leaves
/// it verified for one, and the rest get `DomainTaken`.
#[laravel::test(app = common::create)]
async fn organizations_racing_to_verify_one_domain_leave_it_verified_for_one() {
    let dns = laravel_organization::dns::fake();
    let taylor = user("Taylor").await;
    let mut domains = Vec::new();
    for name in ["Acme", "Globex", "Initech", "Umbrella", "Hooli", "Stark"] {
        let racer = organization(name, &taylor).await;
        let domain = racer.domains().add("app.raced.com").await.unwrap();
        dns.publish(domain.txt_record());
        domains.push(domain);
    }

    let results =
        futures_util::future::join_all(domains.iter_mut().map(|domain| domain.verify())).await;
    let verified = results.iter().filter(|result| matches!(result, Ok(true)));
    assert_eq!(verified.count(), 1, "{results:?}");
    for failure in results.iter().filter_map(|result| result.as_ref().err()) {
        assert!(
            matches!(error(failure), Error::DomainTaken { .. }),
            "{failure}"
        );
    }
    assert_eq!(domains.iter().filter(|domain| domain.verified()).count(), 1);
    let stored = laravel_organization::Domain::query()
        .filter(laravel_organization::Domain::verified_at.is_not_null())
        .count()
        .await
        .unwrap();
    assert_eq!(stored, 1);
}
