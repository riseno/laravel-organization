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

/// A client that doesn't lower the host, as a browser does, still names the organization by its
/// domain or its subdomain.
#[laravel::test(app = common::create)]
async fn a_host_in_capitals_names_its_organization(app: Application) {
    let dns = laravel_organization::dns::fake();
    let (taylor, acme) = taylor_and_acme().await;
    let mut domain = acme.domains().add("app.cased-acme.com").await.unwrap();
    dns.publish(domain.txt_record());
    domain.verify().await.unwrap();

    for host in ["App.Cased-Acme.COM", "ACME.example.test"] {
        dashboard(&app, host, &taylor)
            .await
            .assert_ok()
            .assert_json(names("acme"));
    }
}

/// Outside `IdentifyOrganization`, as in a `web` group middleware, `find_by_host` finds the
/// organization a host is for as the middleware's resolvers do, whatever its case, and none for
/// an unverified domain, the application's own host, `www`, a deeper or unknown subdomain or a
/// trashed organization's.
#[laravel::test(app = common::create)]
async fn find_by_host_names_the_organization_the_middleware_would() {
    let dns = laravel_organization::dns::fake();
    let (taylor, acme) = taylor_and_acme().await;
    let mut domain = acme.domains().add("app.hosted-acme.com").await.unwrap();
    dns.publish(domain.txt_record());
    domain.verify().await.unwrap();
    acme.domains().add("app.unverified-acme.com").await.unwrap();
    let mut globex = organization("Globex", &taylor).await;
    globex.trash().await.unwrap();

    for (host, found) in [
        ("App.Hosted-Acme.com", Some("acme")),
        ("ACME.example.test", Some("acme")),
        ("first.example.test", Some("first")),
        ("app.unverified-acme.com", None),
        ("example.test", None),
        ("www.example.test", None),
        ("app.acme.example.test", None),
        ("nobody.example.test", None),
        ("globex.example.test", None),
    ] {
        let organization = Organization::find_by_host(host).await.unwrap();
        assert_eq!(
            organization
                .map(|organization| organization.slug)
                .as_deref(),
            found,
            "{host}"
        );
    }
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

/// A user's check and the daily one at the same moment each read the domain before either keeps
/// what it found: only the one that changes it says so.
#[laravel::test(app = common::create)]
async fn a_domain_checked_twice_at_once_is_verified_and_unverified_once() {
    let dns = laravel_organization::dns::fake();
    let events = event::fake()
        .only::<DomainVerified>()
        .only::<DomainUnverified>();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let domain = acme.domains().add("app.twice-acme.com").await.unwrap();
    let copies = || async {
        let find = || async {
            acme.domains()
                .find("app.twice-acme.com")
                .await
                .unwrap()
                .unwrap()
        };
        (find().await, find().await)
    };

    dns.publish(domain.txt_record());
    let (mut first, mut second) = copies().await;
    assert!(first.verify().await.unwrap() && second.verify().await.unwrap());
    events.assert_dispatched_times::<DomainVerified>(1);

    dns.unpublish(&domain.txt_record().name);
    let (mut first, mut second) = copies().await;
    assert!(!first.verify().await.unwrap() && !second.verify().await.unwrap());
    events.assert_dispatched_times::<DomainUnverified>(1);
}

fn renamed_record() -> Application {
    let provider = laravel_organization::OrganizationServiceProvider::new()
        .verification_record("_reqit-verify", "reqit-verification=")
        .dns(laravel_organization::FakeDns::default());
    common::with_dns(provider).create()
}

/// An application's own record names are what a domain is told to publish, and a record under the
/// package's default names still verifies it, so a domain verified or pending before the names
/// changed keeps working.
#[laravel::test(app = renamed_record)]
async fn a_configured_record_verifies_a_domain_and_the_default_one_still_does(app: Application) {
    let dns = laravel_organization::dns::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    let mut new = acme.domains().add("app.new-acme.com").await.unwrap();
    let record = new.txt_record();
    assert_eq!(record.name, "_reqit-verify.app.new-acme.com");
    assert_eq!(record.value, format!("reqit-verification={}", new.token));
    dns.publish(record);
    assert!(new.verify().await.unwrap());

    let mut old = acme.domains().add("app.old-acme.com").await.unwrap();
    let default = |token: &str| laravel_organization::TxtRecord {
        name: "_laravel-organization.app.old-acme.com".into(),
        value: format!("laravel-organization-verification={token}"),
    };
    dns.publish(default("another-token"));
    assert!(!old.verify().await.unwrap());
    dns.publish(default(&old.token));
    assert!(old.verify().await.unwrap());
    app.command("organization:verify-domains")
        .await
        .assert_successful();
    let old = acme.domains().find("app.old-acme.com").await.unwrap();
    assert!(old.unwrap().verified());
}

fn record_from_env() -> Application {
    let provider = laravel_organization::OrganizationServiceProvider::new()
        .verification_record("_reqit-verify", "reqit-verification=");
    common::with_dns(provider)
        .with_env("ORGANIZATION_VERIFICATION_RECORD", "_staging-verify")
        .create()
}

/// The environment overrides the provider, one name at a time.
#[laravel::test(app = record_from_env)]
async fn the_environment_names_the_record_over_the_provider() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let record = acme
        .domains()
        .add("app.acme.com")
        .await
        .unwrap()
        .txt_record();
    assert_eq!(record.name, "_staging-verify.app.acme.com");
    assert!(record.value.starts_with("reqit-verification="));
}

/// A name server that takes a tenth of a second to find no record.
struct SlowDns;

#[laravel_organization::async_trait]
impl laravel_organization::Dns for SlowDns {
    async fn txt(&self, _name: &str) -> laravel::Result<Vec<String>> {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        Ok(Vec::new())
    }
}

fn slow_dns() -> Application {
    common::with_dns(laravel_organization::OrganizationServiceProvider::new().dns(SlowDns)).create()
}

/// The daily check looks domains up a few at a time, so slow lookups don't add up: 40 take a
/// tenth of a second each, four seconds one after another.
#[laravel::test(app = slow_dns)]
async fn the_daily_check_looks_domains_up_a_few_at_a_time(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    for n in 0..40 {
        acme.domains()
            .add(&format!("app{n}.slow-acme.com"))
            .await
            .unwrap();
    }

    let started = std::time::Instant::now();
    app.command("organization:verify-domains")
        .await
        .assert_successful();
    assert!(
        started.elapsed().as_secs_f64() < 1.5,
        "{:?}",
        started.elapsed()
    );
    let checked = laravel_organization::Domain::query()
        .filter(laravel_organization::Domain::checked_at.is_not_null())
        .count()
        .await
        .unwrap();
    assert_eq!(checked, 40);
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
