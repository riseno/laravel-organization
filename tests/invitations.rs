//! Invitations: by email and by link, accept, decline, expiry, revoke, seat limits, duplicates.

mod common;

use std::sync::{Arc, Mutex};

use common::{User, error, organization, user};
use laravel::db;
use laravel::event;
use laravel::mail;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_organization::prelude::*;
use laravel_organization::{
    Error, InvitationDeclined, InvitationMail, InvitationRevoked, MemberInvited, MemberJoined,
    OrganizationServiceProvider, Plan,
};

#[laravel::test(app = common::create)]
async fn an_email_invitation_is_sent_and_accepted() {
    let mail = mail::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    let invitation = acme
        .invite("Dana@Example.com ")
        .as_role(Role::Admin)
        .invited_by(&taylor)
        .send()
        .await
        .unwrap();
    assert_eq!(invitation.email.as_deref(), Some("dana@example.com"));
    assert_eq!(invitation.role, Role::Admin);
    assert_eq!(invitation.invited_by, Some(taylor.id));
    assert!(
        invitation
            .url()
            .ends_with(&format!("/invitations/{}", invitation.plain_text_token))
    );
    mail.assert_sent_where::<InvitationMail>(|sent| {
        sent.has_to("dana@example.com")
            && sent.subject() == "You're invited to join Acme"
            && sent
                .html()
                .is_some_and(|html| html.contains(&invitation.url()) && html.contains("as admin"))
    });

    let dana = user("Dana").await;
    let found = Invitation::find_by_token_or_fail(&invitation.plain_text_token)
        .await
        .unwrap();
    let member = found.accept(&dana).await.unwrap();
    assert_eq!(member.role, Role::Admin);
    assert_eq!(dana.role_in(&acme).await.unwrap(), Some(Role::Admin));

    let again = Invitation::find_by_token_or_fail(&invitation.plain_text_token)
        .await
        .unwrap();
    assert!(again.accepted_at.is_some());
    assert_eq!(
        error(&again.accept(&dana).await.unwrap_err()),
        Error::InvitationClosed("accepted")
    );
}

#[laravel::test(app = common::create)]
async fn the_email_says_when_the_invitation_expires_to_the_minute_in_utc() {
    let mail = mail::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let invitation = acme
        .invite("dana@example.com")
        .expires_in(2.days())
        .send()
        .await
        .unwrap();

    let expires = invitation
        .expires_at
        .unwrap()
        .strftime("%Y-%m-%d %H:%M UTC");
    mail.assert_sent_where::<InvitationMail>(|sent| {
        sent.html()
            .is_some_and(|html| html.contains(&format!("expires on {expires}.")))
    });
}

#[laravel::test(app = common::create)]
async fn an_email_invitation_is_only_for_its_address() {
    let _mail = mail::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let invitation = acme.invite("dana@example.com").send().await.unwrap();

    let sam = user("Sam").await;
    let wrong = invitation.accept(&sam).await.unwrap_err();
    assert_eq!(
        error(&wrong),
        Error::WrongRecipient {
            email: "dana@example.com".into()
        }
    );
    assert!(!sam.is_member_of(&acme).await.unwrap());
}

#[laravel::test(app = common::create)]
async fn a_link_lets_several_people_join_until_it_expires(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let link = acme
        .invite_link()
        .as_role(Role::Member)
        .expires_in(2.days())
        .create()
        .await
        .unwrap();
    assert!(link.is_link());

    let dana = user("Dana").await;
    let sam = user("Sam").await;
    link.accept(&dana).await.unwrap();
    link.accept(&sam).await.unwrap();
    assert_eq!(acme.members().await.unwrap().len(), 3);
    let used = Invitation::find_by_token(&link.plain_text_token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(used.uses, 2);

    let twice = used.accept(&dana).await.unwrap_err();
    assert!(matches!(error(&twice), Error::AlreadyAMember { .. }));

    app.travel(3.days());
    let late = user("Late").await;
    assert_eq!(
        error(&used.accept(&late).await.unwrap_err()),
        Error::InvitationExpired
    );
}

#[laravel::test(app = common::create)]
async fn an_email_invitation_expires_after_the_configured_lifetime(app: Application) {
    let _mail = mail::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let invitation = acme.invite("dana@example.com").send().await.unwrap();

    app.travel(6.days());
    let pending = acme
        .invitations()
        .filter(Invitation::is_pending())
        .count()
        .await
        .unwrap();
    assert_eq!(pending, 1);
    app.travel(2.days());
    let dana = user("Dana").await;
    assert_eq!(
        error(&invitation.accept(&dana).await.unwrap_err()),
        Error::InvitationExpired
    );
    let pending = acme
        .invitations()
        .filter(Invitation::is_pending())
        .count()
        .await
        .unwrap();
    assert_eq!(pending, 0);
}

#[laravel::test(app = common::create)]
async fn an_invitation_may_be_declined_or_revoked() {
    let events = event::fake()
        .only::<MemberInvited>()
        .only::<InvitationDeclined>()
        .only::<InvitationRevoked>()
        .only::<MemberJoined>();
    let _mail = mail::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let dana = user("Dana").await;

    let mut declined = acme.invite("dana@example.com").send().await.unwrap();
    declined.decline().await.unwrap();
    assert_eq!(
        error(&declined.accept(&dana).await.unwrap_err()),
        Error::InvitationClosed("declined")
    );

    let mut revoked = acme.invite("dana@example.com").send().await.unwrap();
    revoked.revoke().await.unwrap();
    assert_eq!(
        error(&revoked.accept(&dana).await.unwrap_err()),
        Error::InvitationClosed("revoked")
    );
    assert_eq!(
        error(&revoked.revoke().await.unwrap_err()),
        Error::InvitationClosed("revoked")
    );

    let mut link = acme.invite_link().create().await.unwrap();
    assert_eq!(
        error(&link.decline().await.unwrap_err()),
        Error::LinkCannotBeDeclined
    );
    link.revoke().await.unwrap();
    assert_eq!(
        error(&link.accept(&dana).await.unwrap_err()),
        Error::InvitationClosed("revoked")
    );

    events.assert_dispatched_times::<MemberInvited>(3);
    events.assert_dispatched_times::<InvitationDeclined>(1);
    events.assert_dispatched_times::<InvitationRevoked>(2);
    events.assert_not_dispatched::<MemberJoined>();
}

#[laravel::test(app = common::create)]
async fn a_pending_invitation_or_a_member_cant_be_invited_again() {
    let _mail = mail::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    acme.invite("dana@example.com").send().await.unwrap();

    let duplicate = acme.invite("DANA@example.com").send().await.unwrap_err();
    assert!(matches!(error(&duplicate), Error::AlreadyInvited { .. }));

    let member = acme.invite("taylor@example.com").send().await.unwrap_err();
    assert!(matches!(error(&member), Error::AlreadyAMember { .. }));

    // Another organization may invite the same address.
    let globex = organization("Globex", &taylor).await;
    globex.invite("dana@example.com").send().await.unwrap();
}

/// Inviting asks whether the address is invited and how many are, without loading every pending
/// invitation.
#[laravel::test(app = common::create)]
async fn inviting_loads_no_pending_invitation() {
    let _mail = mail::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    acme.invite("dana@example.com").send().await.unwrap();
    let reads = Arc::new(Mutex::new(Vec::new()));
    let seen = reads.clone();
    db::listen(move |query| {
        if query.read && query.sql.contains("invitations") {
            seen.lock().unwrap().push(query.sql.clone());
        }
    });

    acme.invite("sam@example.com").send().await.unwrap();
    let reads = reads.lock().unwrap();
    assert!(!reads.is_empty());
    for sql in reads.iter() {
        let sql = sql.to_lowercase().replace(['`', '"'], "");
        // MySQL reads the invitation it inserted back by its key...
        let inserted = sql.contains("where invitations.id = ");
        assert!(
            sql.contains("count(") || sql.contains("exists") || inserted,
            "{sql}"
        );
    }
}

#[laravel::test(app = common::create)]
async fn a_member_with_a_capitalized_address_cant_be_invited_again() {
    let _mail = mail::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let dana = create!(User {
        name: "Dana",
        email: "Dana@Example.com",
        password: "password",
    })
    .await
    .unwrap();
    acme.add_member(&dana, Role::Member).await.unwrap();

    let again = acme.invite("dana@example.com").send().await.unwrap_err();
    assert!(
        matches!(error(&again), Error::AlreadyAMember { .. }),
        "{again}"
    );
}

#[laravel::test(app = common::create)]
async fn an_invitation_to_a_role_taken_out_of_the_list_cant_be_accepted() {
    let _mail = mail::fake();
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    let id = acme.invite("dana@example.com").send().await.unwrap().id;
    db::query!("UPDATE invitations SET role = 'auditor' WHERE id = {id}")
        .update()
        .await
        .unwrap();

    let invitation = Invitation::find_or_fail(id).await.unwrap();
    assert_eq!(invitation.role, Role::custom("auditor"));
    let refused = invitation.accept(&dana).await.unwrap_err();
    assert!(
        matches!(error(&refused), Error::UnknownRole { .. }),
        "{refused}"
    );
    assert!(!dana.is_member_of(&acme).await.unwrap());
}

#[laravel::test(app = common::create)]
async fn a_suspended_organization_cant_be_joined_by_invitation() {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let mut acme = organization("Acme", &taylor).await;
    let link = acme.invite_link().create().await.unwrap();
    acme.suspend().await.unwrap();

    let refused = link.accept(&dana).await.unwrap_err();
    assert!(
        matches!(error(&refused), Error::Suspended { .. }),
        "{refused}"
    );
    assert!(!dana.is_member_of(&acme).await.unwrap());
}

#[laravel::test(app = common::create)]
async fn an_unknown_token_is_a_404(app: Application) {
    let _ = &app;
    let missing = Invitation::find_by_token_or_fail("nope").await.unwrap_err();
    assert_eq!(missing.status().as_u16(), 404);
    assert!(Invitation::find_by_token("nope").await.unwrap().is_none());
}

fn three_seats() -> Application {
    common::configure_with(OrganizationServiceProvider::new().plans([Plan::new("team").seats(3)]))
        .create()
}

#[laravel::test(app = three_seats)]
async fn the_plans_seat_limit_refuses_more_members() {
    let _mail = mail::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let dana = user("Dana").await;
    acme.add_member(&dana, Role::Member).await.unwrap();

    // The owner, Dana and one invitation fill the three seats...
    let invitation = acme.invite("sam@example.com").send().await.unwrap();
    let full = acme.invite("lee@example.com").send().await.unwrap_err();
    assert!(matches!(
        error(&full),
        Error::SeatLimitReached { seats: 3, .. }
    ));

    // ...a link can't go past them either...
    let link = acme.invite_link().create().await.unwrap();
    let sam = user("Sam").await;
    invitation.accept(&sam).await.unwrap();
    let lee = user("Lee").await;
    let refused = link.accept(&lee).await.unwrap_err();
    assert!(matches!(error(&refused), Error::SeatLimitReached { .. }));
    assert!(!lee.is_member_of(&acme).await.unwrap());

    // ...nor can adding a member directly.
    let direct = acme.add_member(&lee, Role::Member).await.unwrap_err();
    assert!(matches!(error(&direct), Error::SeatLimitReached { .. }));
    assert!(error(&direct).to_string().contains("all 3 of its seats"));
}

#[laravel::test(app = common::create)]
async fn accepting_dispatches_member_joined_with_the_invitation() {
    let events = event::fake().only::<MemberJoined>();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let link = acme
        .invite_link()
        .as_role(Role::Admin)
        .create()
        .await
        .unwrap();
    let dana = user("Dana").await;
    link.accept(&dana).await.unwrap();

    events.assert_dispatched_where::<MemberJoined>(|event| {
        event.user_id == dana.id
            && event.role == Role::Admin
            && event
                .invitation
                .as_ref()
                .is_some_and(|invitation| invitation.id == link.id)
    });
}

/// Every text value of the tables an invitation could reach, to search for a secret.
async fn everything_stored() -> Vec<String> {
    let mut values = Vec::new();
    for table in [
        "organizations",
        "memberships",
        "invitations",
        "users",
        "jobs",
        "failed_jobs",
    ] {
        let rows = db::default_connection()
            .unwrap()
            .query(db::AssertSqlSafe(format!("SELECT * FROM {table}")))
            .select()
            .await
            .unwrap();
        for row in rows {
            for index in 0..row.len() {
                if let Ok(Some(text)) = row.try_get::<Option<String>>(index) {
                    values.push(text);
                }
            }
        }
    }
    values
}

#[laravel::test(app = common::create)]
async fn the_plain_token_is_nowhere_in_the_database() {
    let _mail = mail::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let invitation = acme.invite("dana@example.com").send().await.unwrap();
    let link = acme.invite_link().create().await.unwrap();

    let stored = everything_stored().await;
    let hashes = stored
        .iter()
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(
        hashes.count(),
        2,
        "each invitation keeps its token's SHA-256"
    );
    for token in [&invitation.plain_text_token, &link.plain_text_token] {
        assert_eq!(token.len(), 40);
        assert!(
            !stored.iter().any(|value| value.contains(token.as_str())),
            "the token is stored"
        );
    }
    // ...and the hash finds the invitation.
    let found = Invitation::find_by_token(&link.plain_text_token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.id, link.id);
    assert!(
        Invitation::find_by_token(&link.plain_text_token[1..])
            .await
            .unwrap()
            .is_none()
    );
}
