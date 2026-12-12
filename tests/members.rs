//! Members and roles: joining, role changes, inheritance into projects with overrides, the
//! owner's protections, ownership transfer, custom roles, and their events.

mod common;

use common::{User, error, organization, user};
use laravel::db::{self, col, values};
use laravel::event;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;
use laravel_organization::{
    Error, MemberJoined, MemberRemoved, OrganizationServiceProvider, OrganizationTrashed,
    OwnershipTransferred, RoleChanged,
};

#[laravel::test(app = common::create)]
async fn members_join_change_roles_and_leave() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;

    assert_eq!(taylor.role_in(&acme).await.unwrap(), Some(Role::Owner));
    assert_eq!(dana.role_in(&acme).await.unwrap(), None);

    let member = acme.add_member(&dana, Role::Member).await.unwrap();
    assert_eq!((member.user_id, member.role), (dana.id, Role::Member));
    assert!(dana.is_member_of(&acme).await.unwrap());

    acme.update_role(&dana, Role::Admin).await.unwrap();
    assert_eq!(dana.role_in(&acme).await.unwrap(), Some(Role::Admin));

    let members = acme.members().await.unwrap();
    let roles: Vec<_> = members
        .iter()
        .map(|member| (member.user_id, member.role))
        .collect();
    assert_eq!(roles, [(taylor.id, Role::Owner), (dana.id, Role::Admin)]);
    assert_eq!(dana.organizations().await.unwrap().len(), 1);

    acme.remove_member(&dana).await.unwrap();
    assert!(!dana.is_member_of(&acme).await.unwrap());
    assert!(dana.organizations().await.unwrap().is_empty());
}

#[laravel::test(app = common::create)]
async fn adding_a_member_twice_or_removing_a_stranger_fails() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Member).await.unwrap();

    let twice = acme.add_member(&dana, Role::Admin).await.unwrap_err();
    assert!(matches!(error(&twice), Error::AlreadyAMember { .. }));
    let owner = acme.add_member(&taylor, Role::Member).await.unwrap_err();
    assert!(matches!(error(&owner), Error::AlreadyAMember { .. }));

    let stranger = user("Sam").await;
    let removed = acme.remove_member(&stranger).await.unwrap_err();
    assert!(matches!(error(&removed), Error::NotAMember));
    let updated = acme.update_role(&stranger, Role::Admin).await.unwrap_err();
    assert!(matches!(error(&updated), Error::NotAMember));
}

#[laravel::test(app = common::create)]
async fn the_owner_keeps_the_role_until_ownership_moves() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Member).await.unwrap();

    for result in [
        acme.update_role(&taylor, Role::Member).await.map(drop),
        acme.remove_member(&taylor).await,
    ] {
        assert!(matches!(
            error(&result.unwrap_err()),
            Error::OwnerCannotChange { .. }
        ));
    }
    let owner_role = acme.update_role(&dana, Role::Owner).await.unwrap_err();
    assert_eq!(error(&owner_role), Error::OwnerIsTransferred);
}

#[laravel::test(app = common::create)]
async fn ownership_transfers_to_a_member() {
    let events = event::fake().only::<OwnershipTransferred>();
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let mut acme = organization("Acme", &taylor).await;

    let stranger = acme.transfer_ownership(&dana).await.unwrap_err();
    assert!(matches!(error(&stranger), Error::NotAMember));

    acme.add_member(&dana, Role::Member).await.unwrap();
    acme.transfer_ownership(&dana).await.unwrap();

    assert!(dana.owns(&acme));
    assert_eq!(dana.role_in(&acme).await.unwrap(), Some(Role::Owner));
    assert_eq!(taylor.role_in(&acme).await.unwrap(), Some(Role::Admin));
    assert_eq!(acme.members().await.unwrap().len(), 2);
    events.assert_dispatched_where::<OwnershipTransferred>(|event| {
        event.from == taylor.id && event.to == dana.id
    });
}

/// A transfer from a copy another transfer made stale fails and changes nothing: it never brings
/// back a removed owner, nor takes the organization from the new one.
#[laravel::test(app = common::create)]
async fn a_transfer_from_a_stale_copy_fails_and_changes_nothing() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;
    let mut acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Admin).await.unwrap();
    acme.add_member(&sam, Role::Member).await.unwrap();
    let mut stale = acme.clone();
    acme.transfer_ownership(&dana).await.unwrap();
    let changed = Error::OwnershipChanged {
        organization: "Acme".to_owned(),
    };

    let again = stale.transfer_ownership(&sam).await.unwrap_err();
    assert_eq!(error(&again), changed);
    acme.remove_member(&taylor).await.unwrap();
    let late = stale.transfer_ownership(&sam).await.unwrap_err();
    assert_eq!(error(&late), changed);
    assert_eq!(stale.owner_id, taylor.id, "the copy stays as it was");

    let acme = Organization::find_or_fail(acme.id).await.unwrap();
    assert!(dana.owns(&acme));
    assert_eq!(taylor.role_in(&acme).await.unwrap(), None);
    assert_eq!(sam.role_in(&acme).await.unwrap(), Some(Role::Member));
}

/// A copy from before a transfer never removes the new owner, nor their overrides.
#[laravel::test(app = common::create)]
async fn a_stale_copy_doesnt_remove_the_new_owner() {
    let events = event::fake().only::<MemberRemoved>();
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let mut acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    acme.add_member(&dana, Role::Member).await.unwrap();
    website.add_member(&dana, Role::Admin).await.unwrap();
    let stale = acme.clone();
    acme.transfer_ownership(&dana).await.unwrap();

    let removed = stale.remove_member(&dana).await.unwrap_err();
    assert_eq!(error(&removed), Error::NotAMember);
    events.assert_not_dispatched::<MemberRemoved>();
    let overrides = db::table("memberships")
        .filter(col("user_id").eq(dana.id) & col("level").eq("project"))
        .count()
        .await
        .unwrap();
    assert_eq!(overrides, 1);
}

#[laravel::test(app = common::create)]
async fn projects_inherit_organization_roles_unless_overridden() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    let docs = create!(acme.projects() { name: "Docs" }).await.unwrap();
    acme.add_member(&dana, Role::Member).await.unwrap();
    acme.add_member(&sam, Role::Admin).await.unwrap();

    // Inherited...
    assert_eq!(dana.role_in(&website).await.unwrap(), Some(Role::Member));
    assert!(!dana.has_role_in(&website, Role::Admin).await.unwrap());
    assert!(taylor.has_role_in(&website, Role::Admin).await.unwrap());

    // ...overridden up and down in one project only...
    website.add_member(&dana, Role::Admin).await.unwrap();
    website.update_role(&sam, Role::Member).await.unwrap();
    assert!(dana.has_role_in(&website, Role::Admin).await.unwrap());
    assert_eq!(sam.role_in(&website).await.unwrap(), Some(Role::Member));
    assert_eq!(dana.role_in(&docs).await.unwrap(), Some(Role::Member));
    assert_eq!(sam.role_in(&docs).await.unwrap(), Some(Role::Admin));

    let members = website.members().await.unwrap();
    let dana_here = members
        .iter()
        .find(|member| member.user_id == dana.id)
        .unwrap();
    assert_eq!((dana_here.role, dana_here.inherited), (Role::Admin, false));
    let taylor_here = members
        .iter()
        .find(|member| member.user_id == taylor.id)
        .unwrap();
    assert_eq!(
        (taylor_here.role, taylor_here.inherited),
        (Role::Owner, true)
    );

    // ...and cleared back to the organization role.
    website.remove_member(&dana).await.unwrap();
    assert_eq!(dana.role_in(&website).await.unwrap(), Some(Role::Member));

    // Leaving the organization takes the overrides too.
    acme.remove_member(&sam).await.unwrap();
    assert_eq!(sam.role_in(&website).await.unwrap(), None);
}

#[laravel::test(app = common::create)]
async fn a_project_role_needs_the_organization_first() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();

    let outsider = website.add_member(&dana, Role::Admin).await.unwrap_err();
    assert!(matches!(error(&outsider), Error::NotInOrganization { .. }));
    let owner = website.add_member(&taylor, Role::Member).await.unwrap_err();
    assert!(matches!(error(&owner), Error::OwnerCannotChange { .. }));
}

#[laravel::test(app = common::create)]
async fn a_projects_owner_owns_it_without_owning_the_organization() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Member).await.unwrap();
    let website = create!(acme.projects() { name: "Website", owner_id: dana.id })
        .await
        .unwrap();

    assert_eq!(dana.role_in(&website).await.unwrap(), Some(Role::Owner));
    assert_eq!(dana.role_in(&acme).await.unwrap(), Some(Role::Member));
}

const BILLING: Role = Role::custom("billing");

fn app_with_billing() -> laravel::Application {
    common::configure_with(OrganizationServiceProvider::new().roles([
        Role::Owner,
        Role::Admin,
        BILLING,
        Role::Member,
    ]))
    .create()
}

#[laravel::test(app = app_with_billing)]
async fn an_application_lists_its_own_roles_highest_first() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;

    acme.add_member(&dana, BILLING).await.unwrap();
    assert_eq!(dana.role_in(&acme).await.unwrap(), Some(BILLING));
    assert!(dana.has_role_in(&acme, Role::Member).await.unwrap());
    assert!(!dana.has_role_in(&acme, Role::Admin).await.unwrap());

    let unknown = acme
        .update_role(&dana, Role::custom("auditor"))
        .await
        .unwrap_err();
    assert!(matches!(error(&unknown), Error::UnknownRole { .. }));
}

#[laravel::test(app = common::create)]
async fn a_custom_role_that_isnt_listed_is_refused() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    let refused = acme.add_member(&dana, BILLING).await.unwrap_err();
    assert!(error(&refused).to_string().contains("owner, admin, member"));
}

#[laravel::test(app = common::create)]
async fn a_role_taken_out_of_the_list_ranks_below_every_role() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&sam, Role::Member).await.unwrap();
    // Dana's row keeps a role the application has since taken out of its roles...
    let now = &laravel::now();
    db::table("memberships")
        .insert(values! {
            organization_id: acme.id, user_id: dana.id, level: "organization", tenant_id: acme.id,
            role: "billing", created_at: now, updated_at: now,
        })
        .await
        .unwrap();
    let log = common::Log::default();
    let _logging = tracing::subscriber::set_default(log.clone());

    let members = acme.members().await.unwrap();
    assert_eq!(members.len(), 3);
    assert_eq!(dana.role_in(&acme).await.unwrap(), Some(BILLING));
    assert!(!dana.has_role_in(&acme, Role::Member).await.unwrap());
    assert!(dana.permissions_in(&acme).await.unwrap().is_empty());
    assert_eq!(sam.role_in(&acme).await.unwrap(), Some(Role::Member));

    let lines = log.0.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "warned once for the role: {lines:?}");
    assert!(
        lines[0].starts_with("WARN ") && lines[0].contains("`billing`"),
        "{lines:?}"
    );

    acme.update_role(&dana, Role::Member).await.unwrap();
    assert_eq!(dana.role_in(&acme).await.unwrap(), Some(Role::Member));
}

#[laravel::test]
async fn roles_without_an_owner_stop_the_application_from_booting() {
    let error = common::configure_with(
        OrganizationServiceProvider::new().roles([Role::Admin, Role::Member]),
    )
    .create()
    .boot()
    .await
    .expect_err("booting should fail")
    .to_string();
    assert!(error.contains("must list Role::Owner"), "{error}");
}

#[laravel::test(app = common::create)]
async fn every_change_dispatches_its_event() {
    let events = event::fake()
        .only::<MemberJoined>()
        .only::<RoleChanged>()
        .only::<MemberRemoved>();
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();

    acme.add_member(&dana, Role::Member).await.unwrap();
    acme.update_role(&dana, Role::Admin).await.unwrap();
    website.add_member(&dana, Role::Member).await.unwrap();
    acme.remove_member(&dana).await.unwrap();

    events.assert_dispatched_where::<MemberJoined>(|event| {
        event.user_id == dana.id && event.invitation.is_none()
    });
    events.assert_dispatched_where::<RoleChanged>(|event| {
        event.level == "organization" && event.from == Role::Member && event.to == Role::Admin
    });
    events.assert_dispatched_where::<RoleChanged>(|event| {
        event.level == "project" && event.tenant_id == website.id && event.to == Role::Member
    });
    events.assert_dispatched_where::<MemberRemoved>(|event| event.user_id == dana.id);
}

#[laravel::test(app = common::create)]
async fn deleting_a_user_removes_their_memberships() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Member).await.unwrap();

    dana.delete().await.unwrap();
    assert_eq!(acme.members().await.unwrap().len(), 1);
}

fn with_personal_organizations() -> Application {
    common::configure()
        .with_env("ORGANIZATION_PERSONAL", "true")
        .create()
}

/// Deleting a user trashes the organizations they own, their personal one too, as Jetstream's
/// `DeleteUser` deletes their teams, so each can be restored until it's purged; their memberships
/// of the others go, and the members of theirs stay.
#[laravel::test(app = with_personal_organizations)]
async fn deleting_a_user_trashes_the_organizations_they_own() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;
    let personal = taylor.organizations().await.unwrap().remove(0);
    let acme = organization("Acme", &taylor).await;
    let mut before = organization("Before", &taylor).await;
    let globex = organization("Globex", &sam).await;
    acme.add_member(&dana, Role::Member).await.unwrap();
    globex.add_member(&taylor, Role::Admin).await.unwrap();
    before.trash().await.unwrap();
    let reload = async |organization: &Organization| {
        Organization::find_or_fail(organization.id).await.unwrap()
    };
    // As stored: the model's own keeps the clock's nanoseconds on Linux...
    let trashed_before = reload(&before).await.deleted_at;
    let events = event::fake().only::<OrganizationTrashed>();

    taylor.delete().await.unwrap();

    let mut acme = reload(&acme).await;
    assert!(reload(&personal).await.trashed() && acme.trashed());
    assert_eq!(
        reload(&before).await.deleted_at,
        trashed_before,
        "trashed once"
    );
    events.assert_dispatched_times::<OrganizationTrashed>(2);
    assert!(!reload(&globex).await.trashed());
    assert_eq!(globex.members().await.unwrap().len(), 1, "Sam alone");

    acme.restore().await.unwrap();
    assert!(dana.is_member_of(&acme).await.unwrap());
}

/// Whether Dana's user row is left, how many memberships, and whether Dana Co is trashed.
async fn left_of(dana: &User, dana_co: &Organization) -> (bool, u64, bool) {
    let user = User::find(dana.id).await.unwrap().is_some();
    let memberships = db::table("memberships")
        .filter(col("user_id").eq(dana.id))
        .count()
        .await
        .unwrap();
    let trashed = Organization::find_or_fail(dana_co.id)
        .await
        .unwrap()
        .trashed();
    (user, memberships, trashed)
}

/// A user's deletion that fails at the database leaves the package's part undone as a whole: their
/// memberships and organizations together. The user row is gone by then, as the framework's
/// `Deleted` comes after its commit, in a transaction too.
#[laravel::test(app = common::create)]
async fn a_user_deletion_that_fails_leaves_no_half() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Admin).await.unwrap();
    let dana_co = organization("Dana Co", &dana).await;
    db::manager().before_executing(|query| {
        let sql = query.sql.to_lowercase();
        if sql.starts_with("delete") && sql.contains("memberships") {
            return Err(laravel::Error::msg("the database went away"));
        }
        Ok(())
    });

    assert!(dana.clone().delete().await.is_err());
    assert_eq!(left_of(&dana, &dana_co).await, (false, 1, false));
}

fn with_a_failing_trashed_listener() -> Application {
    common::configure()
        .with_events(|events, _| {
            events.listen(
                async |_: event::Event<OrganizationTrashed>| -> laravel::Result<()> {
                    Err(laravel::Error::msg("billing is down"))
                },
            );
        })
        .create()
}

/// A listener of the organizations' trashing that fails, as a billing webhook may, does so once
/// the package's part is done: the deletion fails with its error, and leaves no half.
#[laravel::test(app = with_a_failing_trashed_listener)]
async fn a_failing_trashed_listener_leaves_no_half_deleted_user() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Member).await.unwrap();
    let dana_co = organization("Dana Co", &dana).await;

    let deleted = dana.clone().delete().await.unwrap_err();
    assert_eq!(deleted.to_string(), "billing is down");
    assert_eq!(left_of(&dana, &dana_co).await, (false, 0, true));
}

/// `with_users` gives each member's user beside their role, in the members' order, as Jetstream's
/// `$team->users` does.
#[laravel::test(app = common::create)]
async fn members_come_with_their_users() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();
    acme.add_member(&dana, Role::Member).await.unwrap();
    website.add_member(&dana, Role::Admin).await.unwrap();

    let named = |members: Vec<laravel_organization::MemberWithUser<User>>| {
        members
            .into_iter()
            .map(|member| (member.user.name.clone(), member.role, member.inherited))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        named(acme.members().with_users::<User>().await.unwrap()),
        [
            ("Taylor".to_owned(), Role::Owner, false),
            ("Dana".to_owned(), Role::Member, false)
        ]
    );
    assert_eq!(
        named(website.members().with_users().await.unwrap()),
        [
            ("Taylor".to_owned(), Role::Owner, true),
            ("Dana".to_owned(), Role::Admin, false)
        ]
    );
}

/// The users of more members than a query binds, 32,766 on SQLite and 65,535 on PostgreSQL and
/// MySQL, load too: members without a user are left out.
#[laravel::test(app = common::create)]
async fn the_users_of_seventy_thousand_members_load() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    acme.add_member(&dana, Role::Member).await.unwrap();
    let now = &laravel::now();
    let rows: Vec<_> = (0..70_000_i64)
        .map(|i| {
            values! {
                organization_id: acme.id, user_id: 1_000_000 + i, level: "organization",
                tenant_id: acme.id, role: "member", created_at: now, updated_at: now,
            }
        })
        .collect();
    for chunk in rows.chunks(1_000) {
        db::table("memberships")
            .insert(chunk.to_vec())
            .await
            .unwrap();
    }

    assert_eq!(acme.members().await.unwrap().len(), 70_002);
    let members = acme.members().with_users::<User>().await.unwrap();
    let names: Vec<_> = members.iter().map(|member| &member.user.name).collect();
    assert_eq!(names, ["Taylor", "Dana"]);
}

/// A role is a form field: a configured role's name, never the owner's, and nothing else, which
/// fails with Laravel's message for an unknown choice.
#[laravel::test(app = app_with_billing)]
async fn a_role_form_field_takes_the_configured_roles_but_the_owner(app: Application) {
    for role in ["admin", "member", "billing"] {
        app.post("/role-form")
            .json(json!({ "role": role }))
            .await
            .assert_ok()
            .assert_see(role);
    }
    for role in ["owner", "superuser"] {
        app.post("/role-form")
            .json(json!({ "role": role }))
            .await
            .assert_invalid_messages(&[("role", "The selected role is invalid.")]);
    }
    app.post("/role-form")
        .json(json!({ "role": "" }))
        .await
        .assert_invalid(&["role"]);
}
