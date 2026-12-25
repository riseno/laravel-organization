//! Invitations: by email and by link, accept, decline, expiry, revoke, seat limits, duplicates.

mod common;

use std::sync::{Arc, Mutex};

use common::{User, error, organization, user};
use laravel::db;
use laravel::event;
use laravel::mail;
use laravel::model::create;
use laravel::rate_limit::Limit;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_organization::prelude::*;
use laravel_organization::{
    Error, InvitationDeclined, InvitationKind, InvitationMail, InvitationRevoked, MemberInvited,
    MemberJoined, OrganizationServiceProvider, Plan,
};
use serde_json::json;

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
            && sent.mailable().inviter.as_deref() == Some("Taylor")
            && sent.html().is_some_and(|html| {
                html.contains(&invitation.url())
                    && html.contains("Taylor invited you to join Acme as admin.")
            })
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
        sent.mailable().inviter.is_none()
            && sent.html().is_some_and(|html| {
                html.contains(&format!("expires on {expires}."))
                    && html.contains("You've been invited to join Acme as member.")
            })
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

/// Codes looked up at most three times an hour by a user and five by an IP address, so a test
/// reaches both limits.
fn few_code_lookups() -> Application {
    common::configure_with(
        OrganizationServiceProvider::new()
            .invitation_code_limits(Limit::per_hour(3), Limit::per_hour(5)),
    )
    .create()
}

#[laravel::test(app = common::create)]
async fn a_code_is_found_in_any_case_and_joins_once_without_an_address(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let code = acme
        .invite_code()
        .as_role(Role::Admin)
        .metadata(json!({ "person_id": 7 }))
        .expires_in(2.days())
        .create()
        .await
        .unwrap();
    let shown = code.plain_text_token.clone();
    let (letters, digits) = shown.split_once('-').unwrap();
    assert!(
        letters.len() == 4
            && letters
                .chars()
                .all(|c| c.is_ascii_uppercase() && c != 'I' && c != 'O')
            && digits.len() == 4
            && digits.chars().all(|c| c.is_ascii_digit()),
        "{shown}"
    );
    assert_eq!((code.kind, code.is_link()), (InvitationKind::Code, false));

    // Whatever the case, dash and spaces it's typed with, by a guest too...
    let typed = format!(" {} {} ", letters.to_lowercase(), digits);
    app.get(format!("/codes/{}", typed.replace(' ', "%20")))
        .await
        .assert_ok()
        .assert_json(json!({
            "organization_id": acme.id,
            "role": "admin",
            "metadata": { "person_id": 7 },
        }));

    // Nana's address is no one's in particular, and the code is used up: it finds nothing after,
    // so its page names no organization...
    let nana = user("Nana").await;
    app.post(format!("/codes/{}/accept", shown.to_lowercase()))
        .acting_as(&nana)
        .await
        .assert_ok();
    assert_eq!(nana.role_in(&acme).await.unwrap(), Some(Role::Admin));
    let sam = user("Sam").await;
    let used = app
        .post(format!("/codes/{shown}/accept"))
        .acting_as(&sam)
        .await;
    used.assert_not_found();
    app.get(format!("/codes/{shown}")).await.assert_not_found();
    assert!(!sam.is_member_of(&acme).await.unwrap());
    let stored = Invitation::find(code.id).await.unwrap().unwrap();
    assert!(stored.accepted_at.is_some() && stored.uses == 1);

    // ...and it isn't a token: the token lookup, which counts no guesses, doesn't find it.
    for token in [shown.clone(), shown.replace('-', "")] {
        assert!(Invitation::find_by_token(&token).await.unwrap().is_none());
    }
}

#[laravel::test(app = common::create)]
async fn a_code_may_be_revoked_or_expire(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let dana = user("Dana").await;

    let mut revoked = acme.invite_code().create().await.unwrap();
    revoked.revoke().await.unwrap();
    assert_eq!(
        error(&revoked.accept(&dana).await.unwrap_err()),
        Error::InvitationClosed("revoked")
    );
    app.get(format!("/codes/{}", revoked.plain_text_token))
        .await
        .assert_not_found();

    let expiring = acme
        .invite_code()
        .expires_in(1.days())
        .create()
        .await
        .unwrap();
    app.travel(2.days());
    app.post(format!("/codes/{}/accept", expiring.plain_text_token))
        .acting_as(&dana)
        .await
        .assert_not_found();
    app.get("/codes/ZZZZ-0000")
        .header("accept", "application/json")
        .await
        .assert_not_found()
        .assert_json_path(
            "message",
            json!("No open code matches. Check it, or ask for a new one."),
        );
}

/// An invitation lapses when it expires open, not once it's accepted, declined or revoked;
/// `lapsed_since` finds those that lapsed after a time, as a daily job would.
#[laravel::test(app = common::create)]
async fn an_invitation_lapses_when_it_expires_unused(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    let code = |organization: &Organization, days: i64| {
        let pending = organization.invite_code().expires_in(days.days());
        async move { pending.create().await.unwrap() }
    };
    let (unused, later) = (code(&acme, 1).await, code(&acme, 3).await);
    let used = code(&acme, 1).await;
    used.accept(&user("Dana").await).await.unwrap();
    let mut revoked = code(&acme, 1).await;
    revoked.revoke().await.unwrap();
    let link = acme.invite_link().create().await.unwrap();
    code(&globex, 1).await;
    let lapsed = |condition| {
        let query = acme
            .invitations()
            .filter(condition)
            .order_by(Invitation::id);
        async move {
            let rows = query.get().await.unwrap();
            rows.iter()
                .map(|invitation| invitation.id)
                .collect::<Vec<_>>()
        }
    };

    assert!(lapsed(Invitation::is_lapsed()).await.is_empty());
    app.travel(2.days());
    let since = laravel::now().timestamp();
    assert_eq!(lapsed(Invitation::is_lapsed()).await, [unused.id]);
    app.travel(2.days());
    assert_eq!(lapsed(Invitation::is_lapsed()).await, [unused.id, later.id]);
    assert_eq!(lapsed(Invitation::lapsed_since(since)).await, [later.id]);
    let pending = lapsed(Invitation::is_pending()).await;
    assert_eq!(pending, [link.id], "the link's 7 days aren't up");
}

/// Each lookup counts against the user and against the IP address, found or not, so codes
/// can't be guessed by many users from one address nor by one user from many.
#[laravel::test(app = few_code_lookups)]
async fn code_lookups_are_limited_for_each_user_and_address(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let code = acme.invite_code().create().await.unwrap();
    let (dana, erin) = (user("Dana").await, user("Erin").await);
    let home = [192, 0, 2, 1];
    let guess = |who: &User, ip: [u8; 4]| {
        app.get("/codes/ABCD-1234")
            .acting_as(who)
            .with_ip(std::net::IpAddr::from(ip))
    };

    for _ in 0..3 {
        guess(&dana, home).await.assert_not_found();
    }
    guess(&dana, home).await.assert_status(429);
    // Erin, from the same address, has the two her refused fourth left of its five...
    guess(&erin, home).await.assert_not_found();
    guess(&erin, home).await.assert_not_found();
    guess(&erin, home).await.assert_status(429);

    // Another address has its own, and a lookup that finds the code counts too...
    let elsewhere = [198, 51, 100, 7];
    let frank = user("Frank").await;
    for _ in 0..3 {
        app.get(format!("/codes/{}", code.plain_text_token))
            .acting_as(&frank)
            .with_ip(std::net::IpAddr::from(elsewhere))
            .await
            .assert_ok();
    }
    guess(&frank, elsewhere).await.assert_status(429);
    // ...and a guest counts against its address alone.
    let guest = || {
        app.get("/codes/ABCD-1234")
            .with_ip(std::net::IpAddr::from(elsewhere))
    };
    guest().await.assert_not_found();
    guest().await.assert_not_found();
    guest().await.assert_status(429);
}

/// An IPv6 host has a whole /64 to itself and may send from any address in it, so the addresses
/// of a /64 count as one address, and another /64 as another.
#[laravel::test(app = few_code_lookups)]
async fn code_lookups_from_one_ipv6_network_count_as_one_address(app: Application) {
    let guess = |address: [u16; 8]| {
        app.get("/codes/ABCD-1234")
            .with_ip(std::net::IpAddr::from(address))
    };

    for host in 1..=5 {
        guess([0x2001, 0xdb8, 0, 1, 0, 0, 0, host])
            .await
            .assert_not_found();
    }
    guess([0x2001, 0xdb8, 0, 1, 0xffff, 0xabcd, 0, 9])
        .await
        .assert_status(429);
    guess([0x2001, 0xdb8, 0, 2, 0, 0, 0, 1])
        .await
        .assert_not_found();
}

/// A code is short enough to try them all, so the database keeps it keyed with `APP_KEY`: a copy
/// of the database's rows, as a backup's, doesn't give the codes away.
#[laravel::test(app = common::create)]
async fn a_codes_hash_needs_the_app_key() {
    use sha2::Digest;

    let acme = organization("Acme", &user("Taylor").await).await;
    let code = acme.invite_code().create().await.unwrap();

    let stored: String = db::table("invitations")
        .filter(db::col("id").eq(code.id))
        .value("token_hash")
        .await
        .unwrap()
        .unwrap();
    let typed = code.plain_text_token.replace('-', "");
    assert_ne!(stored, hex::encode(sha2::Sha256::digest(typed.as_bytes())));
    assert!(!stored.contains(&typed));
}

/// An `APP_KEY` an application had before, which it lists in `APP_PREVIOUS_KEYS`.
const PREVIOUS_KEY: &str = "base64:PkAv9wXg9hmd6qYW6lTMKxf47wKHJdBcVCpIDjNlLmI=";

fn after_a_key_rotation() -> Application {
    common::configure()
        .with_env("APP_PREVIOUS_KEYS", PREVIOUS_KEY)
        .create()
}

/// A code made before `APP_KEY` changed, kept under the old key, is still found with that key in
/// `APP_PREVIOUS_KEYS`.
#[laravel::test(app = after_a_key_rotation)]
async fn a_code_from_before_a_key_rotation_is_still_found(app: Application) {
    use hmac::{Hmac, KeyInit, Mac};
    use laravel::crypt::{Cipher, Encrypter};

    let acme = organization("Acme", &user("Taylor").await).await;
    let code = acme.invite_code().create().await.unwrap();
    let previous = Encrypter::new(PREVIOUS_KEY, Cipher::Aes256Cbc).unwrap();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(previous.key()).unwrap();
    mac.update(b"laravel_organization:code:");
    mac.update(code.plain_text_token.replace('-', "").as_bytes());
    let kept_before = hex::encode(mac.finalize().into_bytes());
    db::table("invitations")
        .filter(db::col("id").eq(code.id))
        .update(laravel::db::values! { token_hash: kept_before })
        .await
        .unwrap();

    app.get(format!("/codes/{}", code.plain_text_token))
        .await
        .assert_ok()
        .assert_json_path("organization_id", acme.id);
}

/// A copy of a code read before someone accepted it can't revoke or decline it after: the database
/// has it used, whatever the copy says.
#[laravel::test(app = common::create)]
async fn a_copy_read_before_a_code_was_used_cant_close_it_again() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let code = acme.invite_code().create().await.unwrap().invitation;
    let (mut revoking, mut declining) = (code.clone(), code.clone());

    code.accept(&user("Dana").await).await.unwrap();

    for refused in [revoking.revoke().await, declining.decline().await] {
        assert_eq!(
            error(&refused.unwrap_err()),
            Error::InvitationClosed("accepted")
        );
    }
    let stored = Invitation::find(code.id).await.unwrap().unwrap();
    assert!(stored.revoked_at.is_none() && stored.declined_at.is_none());
}
