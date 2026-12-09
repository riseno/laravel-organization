//! Configurable levels: an application's own level below projects, and organizations without
//! projects.

mod common;

use common::{Environment, error, organization, user};
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_organization::Error;
use laravel_organization::prelude::*;
use serde_json::json;

async fn environment(
    organization: &Organization,
    project: &Project,
    name: &str,
    owner: i64,
) -> Environment {
    let organization_id = organization.id;
    project
        .execute(|| {
            create!(Environment {
                organization_id,
                owner_id: owner,
                name,
                slug: name.to_lowercase()
            })
        })
        .await
        .unwrap()
        .unwrap()
}

#[laravel::test(app = common::create)]
async fn a_third_level_inherits_roles_and_takes_overrides() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let production = environment(&acme, &website, "Production", taylor.id).await;
    let staging = environment(&acme, &website, "Staging", taylor.id).await;
    acme.add_member(&dana, Role::Member).await.unwrap();

    // The organization's role, through the project...
    assert_eq!(dana.role_in(&production).await.unwrap(), Some(Role::Member));
    // ...the project's override, through to its environments...
    website.add_member(&dana, Role::Admin).await.unwrap();
    assert_eq!(dana.role_in(&production).await.unwrap(), Some(Role::Admin));
    // ...and the environment's own, in that environment only.
    production.add_member(&dana, Role::Member).await.unwrap();
    assert_eq!(dana.role_in(&production).await.unwrap(), Some(Role::Member));
    assert_eq!(dana.role_in(&staging).await.unwrap(), Some(Role::Admin));
    assert!(taylor.has_role_in(&production, Role::Owner).await.unwrap());

    let members = production.members().await.unwrap();
    let dana_here = members
        .iter()
        .find(|member| member.user_id == dana.id)
        .unwrap();
    assert_eq!((dana_here.role, dana_here.inherited), (Role::Member, false));
    let in_staging = staging.members().await.unwrap();
    let dana_there = in_staging
        .iter()
        .find(|member| member.user_id == dana.id)
        .unwrap();
    assert_eq!((dana_there.role, dana_there.inherited), (Role::Admin, true));

    production.remove_member(&dana).await.unwrap();
    assert_eq!(dana.role_in(&production).await.unwrap(), Some(Role::Admin));

    let outsider = user("Sam").await;
    let refused = production
        .add_member(&outsider, Role::Admin)
        .await
        .unwrap_err();
    assert!(matches!(error(&refused), Error::NotInOrganization { .. }));
}

#[laravel::test(app = common::create)]
async fn a_third_levels_rows_belong_to_the_current_project() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let docs = create!(acme.projects() { name: "Docs" }).await.unwrap();
    environment(&acme, &website, "Production", taylor.id).await;
    environment(&acme, &docs, "Preview", taylor.id).await;

    let names = website
        .execute(|| Environment::scoped().pluck(Environment::name))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(names, ["Production"]);
    let every = acme
        .execute(|| Environment::without_project_scope().count())
        .await
        .unwrap();
    assert_eq!(every, 2);
}

#[laravel::test(app = common::create)]
async fn a_third_level_resolves_within_the_current_project(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let docs = create!(acme.projects() { name: "Docs" }).await.unwrap();
    environment(&acme, &website, "Production", taylor.id).await;
    environment(&acme, &docs, "Preview", taylor.id).await;

    app.get("/acme/projects/website/environments/production")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_see("Production");
    // Docs' environment, named under Website, isn't found...
    app.get("/acme/projects/website/environments/preview")
        .acting_as(&taylor)
        .await
        .assert_not_found();
}

fn organizations_only() -> Application {
    common::organizations_only().create()
}

#[laravel::test(app = organizations_only)]
async fn organizations_work_without_projects(app: Application) {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Admin).await.unwrap();
    assert_eq!(dana.role_in(&acme).await.unwrap(), Some(Role::Admin));
    let link = acme.invite_link().create().await.unwrap();
    link.accept(&user("Sam").await).await.unwrap();

    // There's no projects table, and creating a project says why...
    assert!(db::table("projects").count().await.is_err());
    let refused = create!(acme.projects() { name: "Website" })
        .await
        .unwrap_err();
    assert_eq!(error(&refused), Error::ProjectsTurnedOff);

    // ...and a request that names a project is the organization's.
    app.get("/dashboard")
        .header("x-organization", "acme")
        .header("x-project", "website")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json(json!({ "organization": "acme", "project": null }));
}
