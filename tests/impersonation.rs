//! Impersonation: an admin signs in as a member and back, as the policy allows, with a banner
//! meanwhile; and the audit log of it and the other sensitive actions.

mod common;

use common::{User, organization, user};
use laravel::event;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;
use laravel_organization::{Audit, ImpersonationStarted, ImpersonationStopped};

struct World {
    taylor: User,
    admin: User,
    dana: User,
    acme: Organization,
}

/// Acme, owned by Taylor, with Alex an admin and Dana a member.
async fn world() -> World {
    let taylor = user("Taylor").await;
    let admin = user("Alex").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&admin, Role::Admin).await.unwrap();
    acme.add_member(&dana, Role::Member).await.unwrap();
    World {
        taylor,
        admin,
        dana,
        acme,
    }
}

async fn audit_of(organization: &Organization) -> Vec<Audit> {
    organization
        .audit()
        .order_by(Audit::id)
        .get()
        .await
        .unwrap()
}

/// Inertia pages behind `IdentifyOrganization` get the impersonation while it lasts: who's signed
/// in as whom, and where, and nothing more.
#[cfg(feature = "inertia")]
#[laravel::test(app = common::create)]
async fn inertia_pages_get_the_impersonation(app: Application) {
    let World {
        admin, dana, acme, ..
    } = world().await;
    let page = |session: &laravel::testing::TestResponse| {
        app.get("/page")
            .header("x-organization", "acme")
            .header("x-inertia", "true")
            .with_cookies_from(session)
    };

    let started = app
        .post(format!("/impersonate/{}", dana.id))
        .header("x-organization", "acme")
        .acting_as(&admin)
        .await;
    page(&started).await.assert_inertia().equals(
        "impersonation",
        json!({ "impersonator_id": admin.id, "user_id": dana.id, "organization": acme.name }),
    );

    let left = app
        .post("/impersonation/leave")
        .with_cookies_from(&started)
        .await;
    page(&left).await.assert_inertia().missing("impersonation");
}

#[laravel::test(app = common::create)]
async fn an_admin_impersonates_a_member_and_leaves_again(app: Application) {
    let events = event::fake()
        .only::<ImpersonationStarted>()
        .only::<ImpersonationStopped>();
    let World {
        admin, dana, acme, ..
    } = world().await;

    let started = app
        .post(format!("/impersonate/{}", dana.id))
        .header("x-organization", "acme")
        .acting_as(&admin)
        .await;
    started.assert_ok();
    app.get("/me")
        .with_cookies_from(&started)
        .await
        .assert_see("Dana");
    let banner = app.get("/banner").with_cookies_from(&started).await;
    banner
        .assert_see("signed in as Dana in Acme")
        .assert_see("/impersonation/leave");

    let left = app
        .post("/impersonation/leave")
        .with_cookies_from(&started)
        .await;
    left.assert_redirect_to("/");
    app.get("/me")
        .with_cookies_from(&left)
        .await
        .assert_see("Alex");
    app.get("/banner")
        .with_cookies_from(&left)
        .await
        .assert_dont_see("signed in as");

    events.assert_dispatched_where::<ImpersonationStarted>(|event| {
        event.impersonator_id == admin.id
            && event.user_id == dana.id
            && event.organization.id == acme.id
    });
    events.assert_dispatched_times::<ImpersonationStopped>(1);
}

#[laravel::test(app = common::create)]
async fn the_policy_decides_who_may_be_impersonated(app: Application) {
    let World {
        taylor,
        admin,
        dana,
        acme,
    } = world().await;
    let outsider = user("Sam").await;
    let impersonate = |by: &User, member: &User| {
        app.post(format!("/impersonate/{}", member.id))
            .header("x-organization", "acme")
            .acting_as(by)
    };

    impersonate(&dana, &admin)
        .await
        .assert_forbidden()
        .assert_see("may not impersonate");
    impersonate(&admin, &taylor).await.assert_forbidden();
    impersonate(&admin, &admin).await.assert_forbidden();
    impersonate(&admin, &outsider).await.assert_forbidden();
    impersonate(&taylor, &admin).await.assert_ok();
    assert!(
        OrganizationPolicy::impersonate(&admin, &acme, &dana)
            .await
            .unwrap()
    );

    // While impersonating, Dana can't start another...
    let started = impersonate(&admin, &dana).await;
    app.post(format!("/impersonate/{}", admin.id))
        .header("x-organization", "acme")
        .with_cookies_from(&started)
        .await
        .assert_status(409);
    app.post("/impersonation/leave")
        .acting_as(&admin)
        .await
        .assert_status(409);
}

#[laravel::test(app = common::create)]
async fn impersonation_is_audited_with_the_actor_target_and_ip(app: Application) {
    let World {
        admin, dana, acme, ..
    } = world().await;

    let started = app
        .post(format!("/impersonate/{}", dana.id))
        .header("x-organization", "acme")
        .acting_as(&admin)
        .await;
    app.post("/impersonation/leave")
        .with_cookies_from(&started)
        .await;

    let entries = audit_of(&acme).await;
    let actions: Vec<_> = entries.iter().map(|entry| entry.action.as_str()).collect();
    assert_eq!(actions, ["impersonation.started", "impersonation.stopped"]);
    for entry in &entries {
        assert_eq!(entry.actor_id, Some(admin.id));
        assert_eq!(entry.target_id, Some(dana.id));
        assert_eq!(entry.ip.as_deref(), Some("127.0.0.1"));
    }
}

#[laravel::test(app = common::create)]
async fn role_changes_transfers_and_removals_are_audited(app: Application) {
    let World {
        taylor,
        admin,
        dana,
        mut acme,
    } = world().await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();

    acme.update_role(&dana, Role::Admin).await.unwrap();
    website.add_member(&dana, Role::Member).await.unwrap();
    acme.transfer_ownership(&admin).await.unwrap();
    app.post(format!("/members/{}/remove", dana.id))
        .header("x-organization", "acme")
        .acting_as(&admin)
        .await
        .assert_ok();

    let entries = audit_of(&acme).await;
    let actions: Vec<_> = entries.iter().map(|entry| entry.action.as_str()).collect();
    assert_eq!(
        actions,
        [
            "role.changed",
            "role.changed",
            "ownership.transferred",
            "member.removed"
        ]
    );
    assert_eq!(entries[0].details["to"], "admin");
    assert_eq!(entries[1].details["level"], "project");
    assert_eq!(entries[2].target_id, Some(admin.id));
    assert_eq!(entries[2].details["from"], taylor.id);
    // Outside a request there's no actor; the removal came from Alex's request...
    assert_eq!(entries[0].actor_id, None);
    assert_eq!(entries[3].actor_id, Some(admin.id));
    assert_eq!(entries[3].ip.as_deref(), Some("127.0.0.1"));

    // The audit is a scoped model, exported with the rest...
    let export = acme.export().await.unwrap();
    assert_eq!(export["organization_audit"].as_array().unwrap().len(), 4);
}

#[laravel::test(app = common::create)]
async fn an_action_while_impersonating_names_the_impersonator(app: Application) {
    let World {
        taylor,
        admin,
        dana,
        acme,
    } = world().await;

    // Taylor, the owner, signs in as Alex, an admin, who removes Dana...
    let started = app
        .post(format!("/impersonate/{}", admin.id))
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await;
    app.post(format!("/members/{}/remove", dana.id))
        .header("x-organization", "acme")
        .with_cookies_from(&started)
        .await
        .assert_ok();

    let removal = audit_of(&acme)
        .await
        .into_iter()
        .find(|entry| entry.action == "member.removed")
        .unwrap();
    assert_eq!(removal.actor_id, Some(admin.id));
    assert_eq!(removal.details["impersonated_by"], taylor.id);
}

/// An admin of Acme signed in as Dana sees what Dana sees in Acme, and nothing of Dana's other
/// organizations, where the admin has no say: by header, path or switch.
#[laravel::test(app = common::create)]
async fn an_impersonation_reaches_its_organization_only(app: Application) {
    let World { admin, dana, .. } = world().await;
    let sam = user("Sam").await;
    let globex = organization("Globex", &sam).await;
    globex.add_member(&dana, Role::Member).await.unwrap();

    let started = app
        .post(format!("/impersonate/{}", dana.id))
        .header("x-organization", "acme")
        .acting_as(&admin)
        .await;
    started.assert_ok();

    app.get("/dashboard")
        .with_cookies_from(&started)
        .await
        .assert_ok()
        .assert_see("acme");
    app.get("/dashboard")
        .header("x-organization", "globex")
        .with_cookies_from(&started)
        .await
        .assert_forbidden();
    app.get("/globex/dashboard")
        .with_cookies_from(&started)
        .await
        .assert_forbidden();
    app.post("/organizations/globex/switch")
        .with_cookies_from(&started)
        .await
        .assert_forbidden();
}

/// An impersonation lasts while the policy still allows it: an admin who is demoted or removed
/// meanwhile loses it on their next request.
#[laravel::test(app = common::create)]
async fn an_impersonation_ends_with_the_admins_say(app: Application) {
    let World {
        admin, dana, acme, ..
    } = world().await;

    let started = app
        .post(format!("/impersonate/{}", dana.id))
        .header("x-organization", "acme")
        .acting_as(&admin)
        .await;
    started.assert_ok();
    acme.update_role(&admin, Role::Member).await.unwrap();

    app.get("/dashboard")
        .header("x-organization", "acme")
        .with_cookies_from(&started)
        .await
        .assert_forbidden();
}

/// Signed in as Dana, the admin can't change Dana's account, which would let them sign in as
/// Dana for good, everywhere: `ProtectFromImpersonation` closes those routes meanwhile.
#[laravel::test(app = common::create)]
async fn account_routes_are_closed_while_impersonating(app: Application) {
    let World { admin, dana, .. } = world().await;

    app.put("/user/password")
        .acting_as(&dana)
        .await
        .assert_ok()
        .assert_see("Dana");
    let started = app
        .post(format!("/impersonate/{}", dana.id))
        .header("x-organization", "acme")
        .acting_as(&admin)
        .await;
    started.assert_ok();
    app.put("/user/password")
        .with_cookies_from(&started)
        .await
        .assert_forbidden()
        .assert_see("signed in as someone else");

    let left = app
        .post("/impersonation/leave")
        .with_cookies_from(&started)
        .await;
    app.put("/user/password")
        .with_cookies_from(&left)
        .await
        .assert_ok()
        .assert_see("Alex");
}
