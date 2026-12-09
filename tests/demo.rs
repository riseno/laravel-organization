//! The example app, end to end: sign-up with a personal organization, an organization and a
//! project within the plan, an invitation link accepted by a second user, switching, and scoped
//! notes, unique in their organization.

#[path = "../examples/organization-demo/app.rs"]
mod app;

use laravel::testing::prelude::*;
use serde_json::{Value, json};

fn demo() -> Application {
    app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_URL", "http://demo.test"),
        ])
        .refresh_database()
        .create()
}

#[laravel::test(app = demo)]
async fn the_demo_walks_through_an_account(app: Application) {
    // Taylor signs up and gets a personal organization...
    let taylor = app
        .post("/signup")
        .json(json!({ "name": "Taylor Otwell", "email": "taylor@example.com", "password": "password1" }))
        .await;
    taylor
        .assert_ok()
        .assert_json_path("organizations.0.name", "Taylor's Organization")
        .assert_json_path("organizations.0.personal", true);

    // ...creates Acme, switches to it, and adds a project.
    let acme = app
        .post("/organizations")
        .with_cookies_from(&taylor)
        .json(json!({ "name": "Acme" }))
        .await;
    acme.assert_ok().assert_json_path("slug", "acme");
    app.post("/organizations/acme/switch")
        .with_cookies_from(&taylor)
        .await
        .assert_ok();
    app.post("/projects")
        .with_cookies_from(&taylor)
        .json(json!({ "name": "Website" }))
        .await
        .assert_ok()
        .assert_json_path("slug", "website");

    // The free plan has room for one project...
    app.post("/projects")
        .with_cookies_from(&taylor)
        .json(json!({ "name": "Docs" }))
        .await
        .assert_forbidden()
        .assert_json_path("message", "The free plan allows 1 projects. Remove one, or move the organization to a plan with a higher `projects` limit: `Plan::new(..).max(\"projects\", ..)` in your `PlanProvider`.");

    // Notes go to the current organization, each unique there.
    app.post("/notes")
        .with_cookies_from(&taylor)
        .json(json!({ "body": "Acme's plan" }))
        .await
        .assert_ok();
    app.post("/notes")
        .with_cookies_from(&taylor)
        .json(json!({ "body": "Acme's plan" }))
        .await
        .assert_status(422)
        .assert_invalid(&["body"]);

    // Taylor makes an invitation link, and Dana, signed up separately, accepts it.
    let link: Value = app
        .post("/invite-links")
        .with_cookies_from(&taylor)
        .await
        .assert_ok()
        .json();
    let token = link["token"].as_str().unwrap().to_owned();
    assert!(
        link["url"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/invitations/{token}"))
    );

    let dana = app
        .post("/signup")
        .json(json!({ "name": "Dana", "email": "dana@example.com", "password": "password2" }))
        .await;
    dana.assert_ok();
    app.post(format!("/invitations/{token}"))
        .with_cookies_from(&dana)
        .await
        .assert_ok()
        .assert_json_path("role", "member");
    let organizations: Value = app
        .get("/organizations")
        .with_cookies_from(&dana)
        .await
        .json();
    assert_eq!(organizations.as_array().unwrap().len(), 2);

    // In her personal organization, Dana sees none of Acme's notes, and may write the same...
    app.post("/notes")
        .with_cookies_from(&dana)
        .json(json!({ "body": "Dana's own" }))
        .await
        .assert_ok();
    app.post("/notes")
        .with_cookies_from(&dana)
        .json(json!({ "body": "Acme's plan" }))
        .await
        .assert_ok();
    let personal: Value = app
        .get("/notes")
        .with_cookies_from(&dana)
        .await
        .assert_ok()
        .json();
    assert_eq!(bodies(&personal), ["Dana's own", "Acme's plan"]);

    // ...until she switches to Acme.
    app.post("/organizations/acme/switch")
        .with_cookies_from(&dana)
        .await
        .assert_ok();
    let shared: Value = app
        .get("/notes")
        .with_cookies_from(&dana)
        .await
        .assert_ok()
        .json();
    assert_eq!(bodies(&shared), ["Acme's plan"]);

    // A member may not make invitation links.
    app.post("/invite-links")
        .with_cookies_from(&dana)
        .await
        .assert_forbidden();
}

fn bodies(notes: &Value) -> Vec<&str> {
    notes
        .as_array()
        .unwrap()
        .iter()
        .map(|note| note["body"].as_str().unwrap())
        .collect()
}
