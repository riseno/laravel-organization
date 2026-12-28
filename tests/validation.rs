//! The `unique` and `exists` rules within the current organization: another organization's rows
//! don't count, and a rule that forgets the scope fails instead of reading them. And the slug rule.

mod common;

use common::{Invoice, error, organization, user};
use laravel::auth::{Authenticate, Authenticated};
use laravel::db::{self, col, values};
use laravel::model::create;
use laravel::routing::Router;
use laravel::testing::prelude::*;
use laravel::validation::{DatabaseRules, Rule, Rules, Valid, ValidationError};
use laravel_organization::prelude::*;
use laravel_organization::{Error, OrganizationSlug};
use serde_json::json;

struct World {
    taylor: common::User,
    acme: Organization,
    globex: Organization,
}

async fn world() -> World {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    acme.execute(|| create!(Invoice { number: "1001" }))
        .await
        .unwrap();
    globex
        .execute(|| create!(Invoice { number: "2001" }))
        .await
        .unwrap();
    World {
        taylor,
        acme,
        globex,
    }
}

#[laravel::test(app = common::create)]
async fn unique_counts_only_the_current_organizations_rows(app: Application) {
    let World { taylor, .. } = world().await;
    let store = |number: &str| {
        app.post("/invoices")
            .header("x-organization", "acme")
            .acting_as(&taylor)
            .json(json!({ "number": number }))
    };

    store("1001")
        .await
        .assert_status(422)
        .assert_invalid_messages(&[("number", "taken")]);
    // Globex's number is free in Acme...
    store("2001").await.assert_ok().assert_see("2001");
}

#[laravel::test(app = common::create)]
async fn exists_finds_only_the_current_organizations_rows(app: Application) {
    let World {
        taylor,
        acme,
        globex,
    } = world().await;
    let ours = create!(acme.projects() { name: "Website" }).await.unwrap();
    let theirs = create!(globex.projects() { name: "Website" })
        .await
        .unwrap();
    let store = |project: i64| {
        app.post("/invoices")
            .header("x-organization", "acme")
            .acting_as(&taylor)
            .json(json!({ "number": "1002", "project_id": project }))
    };

    store(theirs.id)
        .await
        .assert_status(422)
        .assert_invalid(&["project_id"]);
    store(ours.id).await.assert_ok();
}

#[laravel::test(app = common::create)]
async fn the_rules_from_a_rules_function_keep_the_row_being_edited(app: Application) {
    let World { taylor, acme, .. } = world().await;
    let first = acme
        .execute(|| async {
            create!(Invoice { number: "1002" }).await?;
            Invoice::scoped()
                .filter(Invoice::number.eq("1001"))
                .first()
                .await
        })
        .await
        .unwrap()
        .unwrap();
    let update = |number: &str| {
        app.put(format!("/invoices/{}", first.id))
            .header("x-organization", "acme")
            .acting_as(&taylor)
            .json(json!({ "number": number }))
    };

    update("1001").await.assert_ok().assert_see("1001");
    update("1002")
        .await
        .assert_status(422)
        .assert_invalid(&["number"]);
    update("2001").await.assert_ok().assert_see("2001");
}

#[laravel::test(app = common::create)]
async fn a_rule_without_the_scope_fails_instead_of_reading_every_organization(app: Application) {
    let World { taylor, .. } = world().await;

    app.post("/unscoped-invoices")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .json(json!({ "number": "2001" }))
        .await
        .assert_status(500);
}

#[laravel::test(app = common::create)]
async fn the_rules_work_outside_a_request_and_fail_closed_without_a_tenant() {
    let World { acme, globex, .. } = world().await;
    let rules = || Rules::new().field("number", [Rule::unique_in_organization(Invoice::number)]);
    let input = json!({ "number": "1001" });
    let input = input.as_object().unwrap();

    let taken = acme
        .execute(|| async { Ok(rules().validate(input).await) })
        .await
        .unwrap();
    assert!(matches!(taken, Err(ValidationError::Invalid(_))));
    let free = globex
        .execute(|| async { Ok(rules().validate(input).await) })
        .await
        .unwrap();
    assert!(free.is_ok());

    let Err(ValidationError::Failed(no_tenant)) = rules().validate(input).await else {
        panic!("a rule with no organization current must fail");
    };
    assert_eq!(error(&no_tenant), Error::NoCurrentOrganization);
}

#[laravel::test(app = common::create)]
async fn a_plain_rule_names_the_fix() {
    let World { acme, .. } = world().await;
    let input = json!({ "number": "1001" });

    let unscoped = acme
        .execute(|| async {
            Ok(Rules::new()
                .field("number", [Rule::unique(Invoice::number)])
                .validate(input.as_object().unwrap())
                .await)
        })
        .await
        .unwrap();
    let Err(ValidationError::Failed(unscoped)) = unscoped else {
        panic!("a plain `unique` of a scoped table must fail");
    };
    assert!(matches!(error(&unscoped), Error::UnscopedQuery { .. }));
    assert!(
        unscoped
            .to_string()
            .contains("Rule::unique_in_organization")
    );
}

/// `OrganizationSlug` passes the slugs an organization may be created with, and refuses the rest
/// with a message that says what a slug is.
#[laravel::test(app = common::create)]
async fn the_slug_rule_is_the_one_organizations_follow() {
    let taylor = user("Taylor").await;
    for slug in ["acme-inc", "acme2", "Acme", "acme_inc", "acme inc", "café"] {
        let input = json!({ "slug": slug });
        let rule = Rules::new()
            .field("slug", [Rule::custom(OrganizationSlug)])
            .validate(input.as_object().unwrap())
            .await;
        let created = create!(Organization {
            name: "Acme",
            slug,
            owner_id: taylor.id,
        })
        .await;
        assert_eq!(rule.is_ok(), created.is_ok(), "{slug:?}");
        if let Err(ValidationError::Invalid(errors)) = rule {
            assert!(
                errors
                    .to_string()
                    .contains("lowercase letters, digits and dashes"),
                "{errors}"
            );
        }
    }
}

#[laravel::input]
#[validate(authenticated)]
struct NewOrganization {
    #[validate(required, OrganizationSlug, unique(Organization::slug))]
    slug: String,
}

#[laravel::input]
#[validate(authenticated)]
struct NewProject {
    #[validate(required, OrganizationSlug)]
    slug: String,
}

async fn new_organization(slug: &str, owner: i64) -> laravel::Result<Organization> {
    create!(Organization {
        name: "Racer",
        slug: slug,
        owner_id: owner
    })
    .await
}

/// Creates the organization another request made between the `unique` rule and this insert.
async fn racing_organization(
    Authenticated(user): Authenticated<common::User>,
    Valid(input): Valid<NewOrganization>,
) -> laravel::Result<()> {
    new_organization(&input.slug, user.id).await?;
    new_organization(&input.slug, user.id).await?;
    Ok(())
}

/// Takes one custom domain twice: a unique violation that isn't a slug's.
async fn taken_domain(Authenticated(user): Authenticated<common::User>) -> laravel::Result<()> {
    for slug in ["globex", "initrode"] {
        let organization = new_organization(slug, user.id).await?;
        without_organization_scope(
            db::table("organizations")
                .filter(col("id").eq(organization.id))
                .update(values! { domain: "globex.test" }),
        )
        .await?;
    }
    Ok(())
}

async fn racing_project(Valid(input): Valid<NewProject>) -> laravel::Result<()> {
    let organization = Organization::query().first_or_fail().await?;
    for name in ["Racer", "Late"] {
        create!(Project {
            organization_id: organization.id,
            name: name,
            slug: input.slug.clone()
        })
        .await?;
    }
    Ok(())
}

fn racing_routes(route: &mut Router) {
    route.middleware(Authenticate).group(|route| {
        route.post("/organizations", racing_organization);
        route.post("/projects", racing_project);
        route.post("/domains", taken_domain);
    });
}

fn racing() -> Application {
    common::configure()
        .with_routing(|routing, _| {
            routing.web(racing_routes);
        })
        .create()
}

/// A slug taken between the form's check and the insert is refused as the check refuses it, not
/// with a `500`; another unique column's refusal stays one.
#[laravel::test(app = racing)]
async fn a_slug_taken_after_the_check_is_a_validation_error(app: Application) {
    let taylor = user("Taylor").await;
    let post = |path: &'static str, body| app.post(path).acting_as(&taylor).json(body);
    let taken = json!({
        "message": "The slug has already been taken.",
        "errors": { "slug": ["The slug has already been taken."] },
    });

    post("/organizations", json!({ "slug": "acme" }))
        .await
        .assert_status(422)
        .assert_json(taken.clone());
    // As the `unique` rule answers, now that the slug is there...
    post("/organizations", json!({ "slug": "acme" }))
        .await
        .assert_status(422)
        .assert_json(taken.clone());
    post("/projects", json!({ "slug": "website" }))
        .await
        .assert_status(422)
        .assert_json(taken);
    post("/domains", json!({})).await.assert_status(500);
    app.post("/organizations")
        .acting_as(&taylor)
        .form([("slug", "initech")])
        .await
        .assert_invalid(&["slug"]);
}
