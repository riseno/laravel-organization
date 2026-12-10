//! Organizations and projects: slugs, owners, settings, soft deletes, and their events.

mod common;

use common::{Task, organization, user};
use laravel::event;
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;
use laravel_organization::{
    OrganizationCreated, OrganizationRestored, OrganizationTrashed, ProjectCreated,
    ProjectRestored, ProjectTrashed,
};

#[laravel::test(app = common::create)]
async fn an_organization_gets_a_unique_slug_from_its_name() {
    let taylor = user("Taylor").await;
    let first = organization("Acme Corp", &taylor).await;
    let second = organization("Acme Corp", &taylor).await;
    let named = create!(Organization {
        name: "Other",
        slug: "custom",
        owner_id: taylor.id
    })
    .await
    .unwrap();

    assert_eq!(first.slug, "acme-corp");
    assert_eq!(second.slug, "acme-corp-2");
    assert_eq!(named.slug, "custom");
    assert_eq!(first.settings, serde_json::json!({}));
    assert!(!first.personal);
    assert!(taylor.owns(&first));
}

#[laravel::test(app = common::create)]
async fn a_project_is_unique_within_its_organization_and_owned_by_the_organizations_owner() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let again = create!(acme.projects() { name: "Website" }).await.unwrap();
    let elsewhere = create!(globex.projects() { name: "Website" })
        .await
        .unwrap();

    assert_eq!(website.slug, "website");
    assert_eq!(again.slug, "website-2");
    assert_eq!(elsewhere.slug, "website");
    assert_eq!(website.owner_id, taylor.id);
    assert_eq!(website.organization_id, acme.id);
}

#[laravel::test(app = common::create)]
async fn a_project_in_the_current_organization_needs_no_organization() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    let project = acme
        .execute(|| async { create!(Project { name: "Docs" }).await })
        .await
        .unwrap();
    assert_eq!(project.organization_id, acme.id);

    let error = create!(Project { name: "Nowhere" }).await.unwrap_err();
    assert_eq!(
        common::error(&error),
        laravel_organization::Error::NoCurrentOrganization
    );
}

#[laravel::test(app = common::create)]
async fn trashing_keeps_the_rows_until_restored() {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    let mut website = create!(acme.projects() { name: "Website" }).await.unwrap();

    acme.trash().await.unwrap();
    assert!(acme.trashed());
    assert!(taylor.organizations().await.unwrap().is_empty());

    acme.restore().await.unwrap();
    assert!(!acme.trashed());
    assert_eq!(taylor.organizations().await.unwrap().len(), 1);

    website.trash().await.unwrap();
    assert!(website.trashed());
    website.restore().await.unwrap();
    assert!(!website.trashed());
}

#[laravel::test(app = common::create)]
async fn scoped_projects_leave_the_trashed_ones_out() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    create!(acme.projects() { name: "Website" }).await.unwrap();
    let mut docs = create!(acme.projects() { name: "Docs" }).await.unwrap();
    docs.trash().await.unwrap();
    create!(globex.projects() { name: "Shop" }).await.unwrap();

    let names = |projects: Vec<Project>| projects.into_iter().map(|project| project.name);
    let (scoped, with_trashed, only_trashed) = acme
        .execute(|| async {
            let ordered = |query: laravel::db::Builder<Project>| query.order_by(Project::id).get();
            Ok((
                ordered(Project::scoped()).await?,
                ordered(Project::with_trashed()).await?,
                ordered(Project::only_trashed()).await?,
            ))
        })
        .await
        .unwrap();
    assert!(names(scoped).eq(["Website"]));
    assert!(names(with_trashed).eq(["Website", "Docs"]));
    assert!(names(only_trashed).eq(["Docs"]));
}

#[laravel::test(app = common::create)]
async fn creating_and_trashing_dispatch_events() {
    let events = event::fake()
        .only::<OrganizationCreated>()
        .only::<ProjectCreated>()
        .only::<OrganizationTrashed>();
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    create!(acme.projects() { name: "Website" }).await.unwrap();
    acme.trash().await.unwrap();

    events
        .assert_dispatched_where::<OrganizationCreated>(|event| event.organization.slug == "acme");
    events.assert_dispatched_where::<ProjectCreated>(|event| event.project.slug == "website");
    events.assert_dispatched_times::<OrganizationTrashed>(1);
}

#[laravel::test(app = common::create)]
async fn a_task_in_the_current_project_needs_no_project() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let task = website
        .execute(|| async { create!(Task { title: "Launch" }).await })
        .await
        .unwrap();
    assert_eq!(task.project_id, website.id);
}

fn personal_organizations() -> Application {
    common::configure()
        .with_env("ORGANIZATION_PERSONAL", "true")
        .create()
}

#[laravel::test(app = personal_organizations)]
async fn a_new_user_gets_a_personal_organization() {
    let dana = user("Dana Scully").await;

    let organizations = dana.organizations().await.unwrap();
    assert_eq!(organizations.len(), 1);
    assert_eq!(organizations[0].name, "Dana's Organization");
    assert!(organizations[0].personal);
    assert!(dana.owns(&organizations[0]));
}

#[laravel::test(app = common::create)]
async fn without_the_setting_a_new_user_has_no_organization() {
    let dana = user("Dana").await;
    assert!(dana.organizations().await.unwrap().is_empty());
}

#[laravel::test(app = common::create)]
async fn restoring_and_trashing_projects_dispatch_events() {
    let events = event::fake()
        .only::<OrganizationRestored>()
        .only::<ProjectTrashed>()
        .only::<ProjectRestored>();
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    let mut website = create!(acme.projects() { name: "Website" }).await.unwrap();

    website.trash().await.unwrap();
    website.restore().await.unwrap();
    acme.trash().await.unwrap();
    acme.restore().await.unwrap();

    events.assert_dispatched_where::<ProjectTrashed>(|event| {
        event.project.id == website.id && event.project.trashed()
    });
    events.assert_dispatched_where::<ProjectRestored>(|event| {
        event.project.id == website.id && !event.project.trashed()
    });
    events
        .assert_dispatched_where::<OrganizationRestored>(|event| event.organization.id == acme.id);
    events.assert_dispatched_times::<ProjectTrashed>(1);
}

/// A slug goes in URLs, subdomains, headers, channel names and file paths, so one given by hand,
/// at a create or a rename, is lowercase letters, digits and dashes; one made from a name is
/// transliterated to ASCII, then keeps only those.
#[laravel::test(app = common::create)]
async fn a_slug_is_lowercase_letters_digits_and_dashes() {
    let taylor = user("Taylor").await;
    let invalid = |result: laravel::Result<()>, slug: &str| {
        let failure = result.expect_err("took an invalid slug");
        assert_eq!(
            common::error(&failure),
            laravel_organization::Error::InvalidSlug { slug: slug.into() }
        );
        assert!(
            failure
                .to_string()
                .contains("lowercase letters, digits and dashes")
        );
    };
    for slug in [
        "../escaped",
        "Acme",
        "acme_inc",
        "acme.inc",
        "acme inc",
        "café",
        "",
    ] {
        let created = create!(Organization {
            name: "Acme",
            slug,
            owner_id: taylor.id
        });
        invalid(created.await.map(drop), slug);
    }

    let mut acme = organization("Acme", &taylor).await;
    invalid(update!(acme { slug: "a/b" }).await, "a/b");
    update!(acme { slug: "acme-2026" }).await.unwrap();
    let mut website = create!(acme.projects() { name: "Website" }).await.unwrap();
    invalid(
        create!(acme.projects() { name: "Docs", slug: "../docs" })
            .await
            .map(drop),
        "../docs",
    );
    invalid(update!(website { slug: "Web Site" }).await, "Web Site");
    update!(website { slug: "web-site" }).await.unwrap();

    // Made from a name, it's transliterated to ASCII first, as Laravel's `Str::slug` does...
    for (name, slug) in [
        ("Café Noir: the 2nd!", "cafe-noir-the-2nd"),
        ("Großbäckerei Müller", "grossbackerei-muller"),
        ("北京烤鸭", "bei-jing-kao-ya"),
        ("!!!", "organization"),
    ] {
        assert_eq!(organization(name, &taylor).await.slug, slug, "{name}");
    }
    let project = create!(acme.projects() { name: "Café" }).await.unwrap();
    assert_eq!(project.slug, "cafe");
}
