//! Work that runs at the same time: requests for different organizations, the opt-out next to
//! scoped work, spawned tasks, and joins racing for the same seat or link.

mod common;

use std::time::Duration;

use common::{Invoice, error, organization, user};
use laravel::event;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_organization::prelude::*;
use laravel_organization::{
    Error, MemberJoined, OrganizationServiceProvider, PlanProvider, async_trait,
};
use serde_json::json;

async fn pause() {
    laravel::task::sleep(Duration::from_millis(20)).await;
}

#[laravel::test(app = common::create)]
async fn requests_for_two_organizations_at_once_each_see_their_own(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    acme.execute(|| create!(Invoice { number: "A-1" }))
        .await
        .unwrap();
    globex
        .execute(|| create!(Invoice { number: "G-1" }))
        .await
        .unwrap();

    let request = |slug: &'static str| {
        let app = &app;
        let taylor = &taylor;
        async move {
            app.get("/slow-invoices")
                .header("x-organization", slug)
                .acting_as(taylor)
                .await
                .assert_ok()
                .json()
        }
    };
    let (ours, theirs) = tokio::join!(request("acme"), request("globex"));

    assert_eq!(
        ours,
        json!({ "before": "acme", "after": "acme", "invoices": ["A-1"] })
    );
    assert_eq!(
        theirs,
        json!({ "before": "globex", "after": "globex", "invoices": ["G-1"] })
    );
    assert!(
        Organization::current().is_none(),
        "neither request leaks into the test"
    );
}

#[laravel::test(app = common::create)]
async fn the_opt_out_stays_inside_its_own_future() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    acme.execute(|| create!(Invoice { number: "A-1" }))
        .await
        .unwrap();

    let (across, beside) = acme
        .execute(|| async {
            tokio::join!(
                without_organization_scope(async {
                    pause().await;
                    Invoice::all().await
                }),
                async {
                    pause().await;
                    Invoice::all().await
                },
            )
        })
        .await;

    assert_eq!(across.unwrap().len(), 1);
    assert!(matches!(
        error(&beside.unwrap_err()),
        Error::UnscopedQuery { .. }
    ));
}

#[laravel::test(app = common::create)]
async fn a_task_spawned_inside_the_opt_out_is_scoped_again() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    let spawned = acme
        .execute(|| {
            without_organization_scope(async {
                laravel::task::spawn(async { Invoice::all().await })
                    .await
                    .unwrap()
            })
        })
        .await;
    assert!(matches!(
        error(&spawned.unwrap_err()),
        Error::UnscopedQuery { .. }
    ));
}

/// A task spawned with `laravel::task::spawn` shares its context, so it runs in the organization
/// that `execute` made current, as long as it runs before `execute` returns.
#[laravel::test(app = common::create)]
async fn a_task_spawned_inside_execute_runs_in_its_organization() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    acme.execute(|| create!(Invoice { number: "A-1" }))
        .await
        .unwrap();

    let (current, invoices) = acme
        .execute(|| async {
            laravel::task::spawn(async {
                let current = Organization::current().map(|organization| organization.id);
                (current, Invoice::scoped().pluck(Invoice::number).await)
            })
            .await
            .unwrap()
        })
        .await;
    assert_eq!(current, Some(acme.id));
    assert_eq!(invoices.unwrap(), ["A-1"]);
    assert!(Organization::current().is_none());
}

/// The owner and one member.
struct TwoSeats;

#[async_trait]
impl PlanProvider for TwoSeats {
    async fn seats(&self, _organization: &Organization) -> laravel::Result<Option<u64>> {
        Ok(Some(2))
    }
}

fn two_seats() -> Application {
    common::configure_with(OrganizationServiceProvider::new().plans(TwoSeats)).create()
}

#[laravel::test(app = two_seats)]
async fn two_people_racing_for_the_last_seat_leave_one_joined() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let link = acme.invite_link().create().await.unwrap();
    let dana = user("Dana").await;
    let sam = user("Sam").await;

    let (first, second) = tokio::join!(link.accept(&dana), link.accept(&sam));

    let joined = [&first, &second]
        .iter()
        .filter(|result| result.is_ok())
        .count();
    assert_eq!(joined, 1, "{first:?} {second:?}");
    let refused = first.err().or(second.err()).unwrap();
    assert!(matches!(
        error(&refused),
        Error::SeatLimitReached { seats: 2, .. }
    ));
    assert_eq!(acme.members().await.unwrap().len(), 2);
}

#[laravel::test(app = two_seats)]
async fn adding_two_members_at_once_respects_the_last_seat() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;

    let (first, second) = tokio::join!(
        acme.add_member(&dana, Role::Member),
        acme.add_member(&sam, Role::Member)
    );
    assert_eq!(
        [first.is_ok(), second.is_ok()]
            .iter()
            .filter(|ok| **ok)
            .count(),
        1
    );
    assert_eq!(acme.members().await.unwrap().len(), 2);
}

#[laravel::test(app = common::create)]
async fn a_link_accepted_twice_at_once_joins_once() {
    let events = event::fake().only::<MemberJoined>();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let link = acme.invite_link().create().await.unwrap();
    let dana = user("Dana").await;

    let (first, second) = tokio::join!(link.accept(&dana), link.accept(&dana));

    assert_eq!(
        [first.is_ok(), second.is_ok()]
            .iter()
            .filter(|ok| **ok)
            .count(),
        1
    );
    let refused = first.err().or(second.err()).unwrap();
    assert!(matches!(error(&refused), Error::AlreadyAMember { .. }));
    assert_eq!(acme.members().await.unwrap().len(), 2);
    events.assert_dispatched_times::<MemberJoined>(1);
    let used = Invitation::find_by_token(&link.plain_text_token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(used.uses, 1);
}

#[laravel::test(app = common::create)]
async fn an_email_invitation_accepted_twice_at_once_joins_once() {
    let _mail = laravel::mail::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let invitation = acme.invite("dana@example.com").send().await.unwrap();
    let dana = user("Dana").await;

    let (first, second) = tokio::join!(invitation.accept(&dana), invitation.accept(&dana));

    assert_eq!(
        [first.is_ok(), second.is_ok()]
            .iter()
            .filter(|ok| **ok)
            .count(),
        1
    );
    let refused = first.err().or(second.err()).unwrap();
    assert_eq!(error(&refused), Error::InvitationClosed("accepted"));
}
